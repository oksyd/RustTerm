use crate::i18n::messages as i18n_key;

use super::{ConfigError, Result};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};

const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

/// Move legacy diagnostics across filesystems without overwriting newer logs.
pub(super) fn migrate_file(source: &Path, destination: &Path) -> Result<()> {
    if destination.try_exists()? {
        return Ok(());
    }
    let Some(contents) = read_optional(source)? else {
        return Ok(());
    };
    if create_if_absent(destination, contents.as_bytes())? {
        fs::remove_file(source)?;
    }
    Ok(())
}

/// Publish only a complete file. A concurrent creator keeps its original contents.
pub(crate) fn create_if_absent(destination: &Path, contents: &[u8]) -> Result<bool> {
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    ensure_directory(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(contents)?;
    temporary.as_file().sync_all()?;
    match temporary.persist_noclobber(destination) {
        Ok(_) => {
            #[cfg(unix)]
            fs::File::open(parent)?.sync_all()?;
            Ok(true)
        }
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error.error.into()),
    }
}

/// Holds an exclusive lock until the owner finishes its transaction.
#[derive(Debug)]
pub(crate) struct FileLock(fs::File);

impl FileLock {
    pub(crate) fn try_acquire(file: fs::File) -> std::result::Result<Self, fs::TryLockError> {
        file.try_lock()?;
        Ok(Self(file))
    }

    #[cfg(all(test, unix))]
    pub(crate) fn inherited_descriptor(&self) -> fs::File {
        self.0.try_clone().unwrap()
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // A concurrent fork can keep a duplicate open until exec. Closing our
        // descriptor alone would leave the next transaction locked out.
        let _ = self.0.unlock();
    }
}

/// Exclusively owns a configuration directory for the lifetime of this guard.
pub struct ConfigLock {
    _lock: FileLock,
}

impl ConfigLock {
    pub fn acquire(directory: impl AsRef<Path>) -> Result<Self> {
        let directory = directory.as_ref();
        ensure_directory(directory)?;
        let path = directory.join("instance.lock");
        check_existing_file(&path)?;
        let mut options = fs::OpenOptions::new();
        options.create(true).read(true).write(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
        }
        let file = options.open(&path)?;
        check_file(&path, &file.metadata()?)?;
        let lock = FileLock::try_acquire(file).map_err(|error| match error {
            fs::TryLockError::WouldBlock => ConfigError::AlreadyRunning,
            fs::TryLockError::Error(error) => ConfigError::Io(error),
        })?;
        Ok(Self { _lock: lock })
    }
}

pub(crate) fn read_optional(path: &Path) -> Result<Option<String>> {
    read_optional_bytes(path)?
        .map(|bytes| {
            String::from_utf8(bytes).map_err(|_| {
                super::invalid(i18n_key::CONNECTIONS_THE_CONFIGURATION_FILE_IS_NOT_VALID_UTF_8)
            })
        })
        .transpose()
}

pub(super) fn read_optional_bytes(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.is_file()
                || metadata.file_type().is_symlink()
                || metadata.len() > MAX_FILE_BYTES
            {
                return Err(ConfigError::Permissions(path.to_owned()));
            }
            check_owner(path, &metadata)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    check_owner(parent, &fs::metadata(parent)?)?;
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // NONBLOCK also avoids hanging if a file was replaced by a FIFO after lstat.
        options.custom_flags(
            (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
        );
    }
    let file = options.open(path)?;
    check_file(path, &file.metadata()?)?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(super::invalid(
            i18n_key::CONNECTIONS_THE_CONFIGURATION_FILE_IS_TOO_LARGE,
        ));
    }
    Ok(Some(bytes))
}

pub(crate) fn write_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    if contents.len() as u64 > MAX_FILE_BYTES {
        return Err(super::invalid(
            i18n_key::CONNECTIONS_THE_CONFIGURATION_FILE_IS_TOO_LARGE,
        ));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    ensure_directory(parent)?;
    check_existing_file(path)?;
    // Open before the rename so an open failure cannot be mistaken for a failed commit.
    #[cfg(unix)]
    let directory = fs::File::open(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temporary
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    temporary.write_all(contents)?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(path)
        .map_err(|e| ConfigError::Io(e.error))?;
    #[cfg(unix)]
    directory.sync_all().map_err(ConfigError::CommitUncertain)?;
    Ok(())
}

fn check_existing_file(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => check_file(path, &metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn check_file(path: &Path, metadata: &fs::Metadata) -> Result<()> {
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > MAX_FILE_BYTES {
        return Err(ConfigError::Permissions(path.to_owned()));
    }
    check_owner(path, metadata)
}

pub(crate) fn ensure_directory(directory: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(directory)?;
    check_owner(directory, &fs::metadata(directory)?)
}

fn check_owner(path: &Path, metadata: &fs::Metadata) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.uid() != rustix::process::geteuid().as_raw() || metadata.mode() & 0o022 != 0 {
            return Err(ConfigError::Permissions(path.to_owned()));
        }
    }
    #[cfg(not(unix))]
    let _ = (path, metadata);
    Ok(())
}

#[cfg(all(test, unix))]
#[test]
fn config_lock_can_be_reacquired_while_an_inherited_descriptor_is_open() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("git-sync");
    let prepare = ConfigLock::acquire(&directory).unwrap();
    let inherited = prepare._lock.inherited_descriptor();
    drop(prepare);

    let _apply = ConfigLock::acquire(&directory).unwrap();
    drop(inherited);
    assert!(matches!(
        ConfigLock::acquire(&directory),
        Err(ConfigError::AlreadyRunning)
    ));
}
