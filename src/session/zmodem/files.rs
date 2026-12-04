//! Blocking filesystem operations for the ZMODEM session worker.
use crate::i18n::{messages as key, tr};
use anyhow::{Context as _, Result, bail, ensure};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio_util::sync::CancellationToken;

#[cfg(unix)]
#[path = "files/unix.rs"]
mod platform;
#[cfg(windows)]
#[path = "files/windows.rs"]
mod platform;
use platform::Directory;

const MAX_FILES: usize = 64;
const MAX_BATCH_BYTES: u64 = 4 << 30;

struct Source {
    path: PathBuf,
    name: Vec<u8>,
    file: File,
    size: u32,
    modified: SystemTime,
}

pub(super) struct Uploads {
    sources: Vec<Source>,
    total: u64,
}

impl Uploads {
    pub(super) fn new(paths: Vec<PathBuf>) -> Result<Self> {
        ensure!(
            (1..=MAX_FILES).contains(&paths.len()),
            "{}",
            crate::trf!(
                key::CONNECTIONS_SELECT_1_TO_LIMIT_FILES_PER_ZMODEM_BATCH,
                limit = MAX_FILES
            )
        );
        let mut sources = Vec::<Source>::with_capacity(paths.len());
        let mut total = 0;
        for path in paths {
            let basename = path
                .file_name()
                .context(tr(key::CONNECTIONS_AN_UPLOAD_FILE_HAS_NO_FILENAME))?;
            let name = platform::name_bytes(basename)?;
            validate_name(&name)?;
            ensure!(
                !sources.iter().any(|s| platform::same_name(&s.name, &name)),
                "{}",
                tr(key::CONNECTIONS_AN_UPLOAD_BATCH_CANNOT_CONTAIN_DUPLICATE_FILENAMES)
            );
            let parent = Directory::open(
                path.parent()
                    .context(tr(key::CONNECTIONS_THE_UPLOAD_PATH_HAS_NO_PARENT_DIRECTORY))?,
            )?;
            let file = parent.open_source(basename)?;
            let meta = file.metadata()?;
            let size = u32::try_from(meta.len()).context(tr(
                key::CONNECTIONS_EACH_ZMODEM_FILE_MUST_BE_SMALLER_THAN_4_GIB,
            ))?;
            total += u64::from(size);
            ensure!(
                total <= MAX_BATCH_BYTES,
                "{}",
                tr(key::CONNECTIONS_A_ZMODEM_BATCH_CANNOT_EXCEED_4_GIB)
            );
            sources.push(Source {
                path,
                name,
                file,
                size,
                modified: meta.modified()?,
            });
        }
        Ok(Self { sources, total })
    }

    pub(super) fn len(&self) -> usize {
        self.sources.len()
    }
    pub(super) fn total(&self) -> u64 {
        self.total
    }

    fn source(&self, index: usize) -> Result<&Source> {
        self.sources
            .get(index)
            .context("Invalid ZMODEM source file index")
    }

    pub(super) fn info(&self, index: usize) -> Result<(&[u8], u32, Option<u32>)> {
        let source = self.source(index)?;
        let modified = source
            .modified
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|elapsed| u32::try_from(elapsed.as_secs()).ok())
            .filter(|&seconds| seconds != 0);
        Ok((&source.name, source.size, modified))
    }

    pub(super) fn path(&self, index: usize) -> Result<&Path> {
        Ok(&self.source(index)?.path)
    }

    pub(super) fn read(&self, index: usize, offset: u32, buf: &mut [u8]) -> Result<usize> {
        let source = self.source(index)?;
        let remaining = source
            .size
            .checked_sub(offset)
            .context("ZMODEM read beyond end of file")?;
        let wanted = buf.len().min(remaining as usize);
        let n = platform::read_at(&source.file, &mut buf[..wanted], u64::from(offset))?;
        let meta = source.file.metadata()?;
        ensure!(
            (n != 0 || wanted == 0)
                && meta.len() == u64::from(source.size)
                && meta.modified()? == source.modified,
            "{}",
            tr(key::CONNECTIONS_ZMODEM_SOURCE_CHANGED)
        );
        Ok(n)
    }
}

fn validate_name(bytes: &[u8]) -> Result<()> {
    if bytes.is_empty()
        || bytes.len() > 255
        || bytes[0] == b'.'
        || bytes == b"-"
        || bytes
            .iter()
            .any(|&b| b < 0x20 || matches!(b, 0x7f | b'/' | b'\\'))
    {
        bail!(tr(key::CONNECTIONS_UNSAFE_OR_UNSUPPORTED_ZMODEM_FILENAME));
    }
    Ok(())
}

struct Incoming {
    file: File,
    advertised: Option<u32>,
    modified: Option<u32>,
    written: u64,
}

/// Drops after the staging directory handle closes (important on Windows).
struct Cleanup {
    destination: Directory,
    name: OsString,
}
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = self.destination.remove_dir(&self.name);
    }
}

pub(super) struct Downloads {
    active: Option<Incoming>,
    staging: Directory,
    cleanup: Cleanup,
    destination_path: PathBuf,
    names: Vec<OsString>,
    offers: usize,
    published: Vec<PathBuf>,
    received: u64,
}

impl Downloads {
    pub(super) fn new(path: PathBuf) -> Result<Self> {
        let destination = Directory::open(&path)?;
        let name = OsString::from(format!(
            ".rustterm-zmodem-{}",
            crate::config::Uuid::new_v4()
        ));
        let staging = destination.create_private_dir(&name)?;
        let cleanup = Cleanup { destination, name };
        Ok(Self {
            active: None,
            staging,
            cleanup,
            destination_path: path,
            names: Vec::new(),
            offers: 0,
            published: Vec::new(),
            received: 0,
        })
    }

    pub(super) fn begin(
        &mut self,
        name: &[u8],
        size: Option<u32>,
        modified: Option<u32>,
    ) -> Result<bool> {
        ensure!(self.active.is_none(), "Previous ZMODEM file is still open");
        ensure!(
            self.offers < MAX_FILES
                && self.received + u64::from(size.unwrap_or(0)) <= MAX_BATCH_BYTES,
            "{}",
            tr(key::CONNECTIONS_ZMODEM_RECEPTION_EXCEEDED_THE_LIMIT_OF_64_FILES_OR_4)
        );
        validate_name(name)?;
        let name = platform::local_name(name)?;
        self.offers += 1;
        if self.cleanup.destination.exists(&name)? {
            return Ok(false);
        }
        // Exclusive creation also detects duplicate names with the destination's case rules.
        let file = self.staging.create_file(&name)?;
        self.names.push(name);
        self.active = Some(Incoming {
            file,
            advertised: size,
            modified,
            written: 0,
        });
        Ok(true)
    }

    pub(super) fn write(&mut self, data: &[u8]) -> Result<()> {
        let current = self.active.as_mut().context("No active ZMODEM download")?;
        let end = current.written + data.len() as u64;
        ensure!(
            end <= u64::from(current.advertised.unwrap_or(u32::MAX)),
            "{}",
            tr(key::CONNECTIONS_ZMODEM_FILE_SIZE_MISMATCH)
        );
        ensure!(
            self.received + data.len() as u64 <= MAX_BATCH_BYTES,
            "{}",
            tr(key::CONNECTIONS_A_ZMODEM_BATCH_CANNOT_EXCEED_4_GIB)
        );
        current.file.write_all(data)?;
        current.written = end;
        self.received += data.len() as u64;
        Ok(())
    }

    pub(super) fn finish(&mut self) -> Result<PathBuf> {
        let current = self.active.as_ref().context("No active ZMODEM download")?;
        ensure!(
            current
                .advertised
                .is_none_or(|size| u64::from(size) == current.written),
            "{}",
            tr(key::CONNECTIONS_ZMODEM_FILE_SIZE_MISMATCH)
        );
        if let Some(seconds) = current.modified.filter(|&seconds| seconds != 0) {
            current
                .file
                .set_modified(UNIX_EPOCH + Duration::from_secs(u64::from(seconds)))?;
        }
        current.file.sync_all()?;
        self.active = None;
        let name = self.names.last().context("Missing ZMODEM filename")?;
        Ok(self.destination_path.join(name))
    }

    pub(super) fn publish(&mut self, cancel: &CancellationToken) -> Result<()> {
        ensure!(self.active.is_none(), "Incomplete ZMODEM download");
        ensure!(
            !self.names.is_empty(),
            "{}",
            tr(key::CONNECTIONS_THE_REMOTE_HOST_DID_NOT_SEND_ANY_FILES)
        );
        for name in &self.names[self.published.len()..] {
            ensure!(
                !cancel.is_cancelled(),
                "{}",
                tr(key::CONNECTIONS_ZMODEM_CANCELLED)
            );
            self.staging
                .publish(name, &self.cleanup.destination)
                .with_context(|| {
                    crate::trf!(
                        key::CONNECTIONS_CANNOT_SAVE_NAME_EXISTING_FILES_WILL_NOT_BE_OVERWRITTEN,
                        name = name.to_string_lossy()
                    )
                })?;
            self.published.push(self.destination_path.join(name));
        }
        self.cleanup.destination.sync()?;
        Ok(())
    }

    pub(super) fn published(&self) -> &[PathBuf] {
        &self.published
    }
}

impl Drop for Downloads {
    fn drop(&mut self) {
        drop(self.active.take());
        for name in &self.names {
            let _ = self.staging.remove_file(name);
        }
    }
}

#[cfg(test)]
mod tests;
