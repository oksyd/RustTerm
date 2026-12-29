//! Bounded range requests with a single ordered writer outside the protocol loop.

use super::{RdpError, Result};
use rustrdp::{ClipboardFile, ClipboardFileRequest, MAX_CLIPBOARD_FILES};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
use tempfile::TempDir;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

#[cfg(target_os = "linux")]
#[path = "downloads/linux.rs"]
mod platform;
#[cfg(windows)]
#[path = "downloads/windows.rs"]
mod platform;

pub(super) const CHUNK_BYTES: u32 = 256 * 1024;
const WINDOW: usize = 4;
const WRITE_BYTES: usize = 64 * 1024;

type Range = (u32, u64, u32);

struct PendingRange {
    range: Range,
    response: Option<(ClipboardFileRequest, Vec<u8>)>,
}

pub(super) enum Next {
    Requests(Vec<Range>),
    Ready {
        directory: Arc<TempDir>,
        paths: Vec<PathBuf>,
    },
}

pub(super) struct Completed {
    pub offer_id: u64,
    pub bytes_received: u64,
    pub total_bytes: u64,
    pub result: Result<Next>,
}

struct Active {
    generation: u64,
    offer_id: u64,
    cancel: CancellationToken,
    pending: Option<Vec<ClipboardFile>>,
    staging: Option<Staging>,
    ranges: BTreeMap<u64, PendingRange>,
    received: u64,
    total: u64,
}

impl Active {
    fn stage(&mut self, staging: Staging) -> Next {
        self.received = staging.received;
        let Some(first) = staging.request() else {
            return Next::Ready {
                paths: staging.paths,
                directory: Arc::new(staging.directory),
            };
        };
        // Only the current file can have outstanding reads. A short first
        // range leaves the following requests and their responses intact.
        let mut requests = Vec::new();
        let ranges = std::iter::successors(Some(first), |&(_, offset, length)| {
            staging.request_at(offset + u64::from(length))
        });
        for range in ranges.take(WINDOW) {
            self.ranges.entry(range.1).or_insert_with(|| {
                requests.push(range);
                PendingRange {
                    range,
                    response: None,
                }
            });
        }
        self.staging = Some(staging);
        Next::Requests(requests)
    }

    fn take_write(&mut self) -> Option<(Staging, ClipboardFileRequest, Vec<u8>)> {
        let offset = self.staging.as_ref()?.offset;
        let (request, data) = self.ranges.get_mut(&offset)?.response.take()?;
        self.ranges.remove(&offset);
        Some((self.staging.take()?, request, data))
    }
}

pub(super) struct Downloads {
    cache: Option<PathBuf>,
    jobs: JoinSet<Result<Option<Staging>>>,
    running: Option<u64>,
    generation: u64,
    active: Option<Active>,
}

impl Downloads {
    pub fn new(cache: Option<PathBuf>) -> Self {
        Self {
            cache,
            jobs: JoinSet::new(),
            running: None,
            generation: 0,
            active: None,
        }
    }

    pub fn active_offer(&self) -> Option<u64> {
        self.active.as_ref().map(|active| active.offer_id)
    }

    pub fn is_busy(&self) -> bool {
        !self.jobs.is_empty()
    }

    pub fn begin(&mut self, offer_id: u64, files: Vec<ClipboardFile>) -> Result<()> {
        let total = validate_metadata(&files)?;
        let generation = self
            .generation
            .checked_add(1)
            .ok_or(RdpError::Limit("clipboard download generation"))?;
        self.cancel();
        self.generation = generation;
        self.active = Some(Active {
            generation,
            offer_id,
            cancel: CancellationToken::new(),
            pending: Some(files),
            staging: None,
            ranges: BTreeMap::new(),
            received: 0,
            total,
        });
        self.start_pending();
        Ok(())
    }

    pub fn accept(&mut self, request: ClipboardFileRequest, data: Vec<u8>) -> Result<()> {
        let active = self.active.as_mut().ok_or(RdpError::FileCancelled)?;
        if active.offer_id != request.offer_id || active.cancel.is_cancelled() {
            return Err(RdpError::FileCancelled);
        }
        let slot = active
            .ranges
            .get_mut(&request.offset)
            .ok_or(RdpError::FileDownload)?;
        if slot.response.is_some()
            || slot.range != (request.index, request.offset, request.length)
            || data.is_empty()
            || data.len() > request.length as usize
        {
            return Err(RdpError::FileDownload);
        }
        slot.response = Some((request, data));
        self.start_write();
        Ok(())
    }

    fn start_write(&mut self) {
        let Some(active) = &mut self.active else {
            return;
        };
        let Some((staging, request, data)) = active.take_write() else {
            return;
        };
        self.running = Some(active.generation);
        self.jobs
            .spawn_blocking(move || staging.write(request, data).map(Some));
    }

    pub fn cancel(&mut self) {
        if let Some(active) = self.active.take() {
            active.cancel.cancel();
            if let Some(staging) = active.staging {
                self.clean(active.generation, staging);
            }
        }
    }

    pub async fn next(&mut self) -> Option<Completed> {
        loop {
            let joined = self.jobs.join_next().await?;
            let generation = self.running.take()?;
            let result = joined.unwrap_or(Err(RdpError::FileDownload));
            if self
                .active
                .as_ref()
                .is_none_or(|active| active.generation != generation)
            {
                if let Ok(Some(staging)) = result {
                    self.clean(generation, staging);
                }
                self.start_pending();
                continue;
            }
            let active = self.active.as_mut()?;
            let result = match result {
                Ok(Some(staging)) => Ok(active.stage(staging)),
                Ok(None) => Err(RdpError::FileCancelled),
                Err(error) => Err(error),
            };
            let completed = Completed {
                offer_id: active.offer_id,
                bytes_received: active.received,
                total_bytes: active.total,
                result,
            };
            if matches!(&completed.result, Ok(Next::Requests(_))) {
                self.start_write();
            } else {
                self.active.take();
            }
            return Some(completed);
        }
    }

    fn start_pending(&mut self) {
        if !self.jobs.is_empty() {
            return;
        }
        let Some(active) = self.active.as_mut() else {
            return;
        };
        let Some(files) = active.pending.take() else {
            return;
        };
        let cancel = active.cancel.clone();
        let cache = self.cache.clone();
        self.running = Some(active.generation);
        self.jobs.spawn_blocking(move || {
            check_cancelled(&cancel)?;
            let parent = cache_directory(cache.as_deref())?;
            Staging::prepare(&parent, files, cancel).map(Some)
        });
    }

    fn clean(&mut self, generation: u64, staging: Staging) {
        self.running = Some(generation);
        self.jobs.spawn_blocking(move || {
            drop(staging);
            Ok(None)
        });
    }
}

impl Drop for Downloads {
    fn drop(&mut self) {
        if let Some(active) = &self.active {
            active.cancel.cancel();
        }
    }
}

struct Staging {
    // Windows must close all descendants before TempDir removes the directory.
    file: Option<File>,
    root: platform::Directory,
    directory: TempDir,
    files: Vec<ClipboardFile>,
    paths: Vec<PathBuf>,
    index: usize,
    offset: u64,
    received: u64,
    cancel: CancellationToken,
}

impl Staging {
    fn prepare(
        parent: &Path,
        files: Vec<ClipboardFile>,
        cancel: CancellationToken,
    ) -> Result<Self> {
        check_cancelled(&cancel)?;
        validate_metadata(&files)?;
        let (directory, root) = platform::prepare_root(parent, &files)?;
        let files_path = platform::files_path(directory.path());
        let paths = files
            .iter()
            .map(|file| {
                file.name
                    .split_once('\\')
                    .map_or(file.name.as_str(), |(root, _)| root)
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|name| files_path.join(name))
            .collect();
        let mut staging = Self {
            directory,
            root,
            files,
            paths,
            file: None,
            index: 0,
            offset: 0,
            received: 0,
            cancel,
        };
        staging.advance()?;
        Ok(staging)
    }

    fn advance(&mut self) -> Result<()> {
        self.file = None;
        while let Some(description) = self.files.get(self.index) {
            check_cancelled(&self.cancel)?;
            let mut parts: Vec<_> = description.name.split('\\').collect();
            let leaf = parts.pop().ok_or(RdpError::FileSelection)?;
            if description.directory {
                parts.push(leaf);
                self.root.create_dir(&parts)?;
                self.index += 1;
                continue;
            }
            let file = self.root.create_file(&parts, leaf)?;
            if description.size != 0 {
                self.file = Some(file);
                return Ok(());
            }
            self.index += 1;
        }
        check_cancelled(&self.cancel)
    }

    fn request(&self) -> Option<Range> {
        self.request_at(self.offset)
    }

    fn request_at(&self, offset: u64) -> Option<Range> {
        let size = self.files.get(self.index)?.size;
        // A short response leaves only the gap before the next in-flight range.
        let chunk = u64::from(CHUNK_BYTES);
        (offset < size).then(|| {
            (
                self.index as u32,
                offset,
                (size - offset).min(chunk - offset % chunk) as u32,
            )
        })
    }

    fn validate_response(&self, request: &ClipboardFileRequest, length: usize) -> Result<()> {
        check_cancelled(&self.cancel)?;
        if self.request() != Some((request.index, request.offset, request.length))
            || length == 0
            || length > request.length as usize
        {
            return Err(RdpError::FileDownload);
        }
        Ok(())
    }

    fn write(mut self, request: ClipboardFileRequest, data: Vec<u8>) -> Result<Self> {
        self.validate_response(&request, data.len())?;
        let file = self.file.as_mut().ok_or(RdpError::FileDownload)?;
        let mut written = 0;
        while written < data.len() {
            check_cancelled(&self.cancel)?;
            let end = data.len().min(written + WRITE_BYTES);
            match file.write(&data[written..end]) {
                Ok(0) => return Err(RdpError::FileDownload),
                Ok(count) => written += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(file_error(error)),
            }
        }
        self.offset += written as u64;
        self.received += written as u64;
        if self.offset == self.files[self.index].size {
            self.index += 1;
            self.offset = 0;
            self.advance()?;
        }
        check_cancelled(&self.cancel)?;
        Ok(self)
    }
}

pub(super) fn validate_metadata(files: &[ClipboardFile]) -> Result<u64> {
    if files.is_empty() || files.len() > MAX_CLIPBOARD_FILES {
        return Err(RdpError::FileSelection);
    }
    let mut names = BTreeMap::new();
    let mut total = 0u64;
    for file in files {
        if file.name.encode_utf16().count() > 259
            || file.size > i64::MAX as u64
            || (file.directory && file.size != 0)
            || names.insert(file.name.to_lowercase(), file).is_some()
        {
            return Err(RdpError::FileSelection);
        }
        for part in file.name.split('\\') {
            if !crate::windows_filename::valid_component(part)
                || part.chars().any(char::is_control)
                || (cfg!(target_os = "linux") && part.len() > 255)
                || part.encode_utf16().count() > 255
            {
                return Err(RdpError::FileSelection);
            }
        }
        total = total
            .checked_add(file.size)
            .ok_or(RdpError::FileSelection)?;
    }
    let mut ancestors = BTreeMap::new();
    for file in files {
        for (offset, _) in file.name.match_indices('\\') {
            let parent = &file.name[..offset];
            let key = parent.to_lowercase();
            if names
                .get(&key)
                .is_some_and(|entry| !entry.directory || entry.name != parent)
                || ancestors
                    .insert(key, parent)
                    .is_some_and(|previous| previous != parent)
            {
                return Err(RdpError::FileSelection);
            }
        }
    }
    Ok(total)
}

fn cache_directory(cache: Option<&Path>) -> Result<PathBuf> {
    let cache = cache
        .filter(|path| path.is_absolute())
        .ok_or(RdpError::FileDownload)?;
    crate::config::ensure_directory(cache).map_err(|_| RdpError::FileDownload)?;
    let parent = cache.join("rdp-clipboard");
    crate::config::ensure_directory(&parent).map_err(|error| match error {
        crate::config::ConfigError::Io(error) => file_error(error),
        _ => RdpError::FileDownload,
    })?;
    Ok(parent)
}

fn check_cancelled(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() {
        Err(RdpError::FileCancelled)
    } else {
        Ok(())
    }
}

fn file_error(error: io::Error) -> RdpError {
    if matches!(
        error.kind(),
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded
    ) {
        RdpError::FileSpace
    } else {
        RdpError::FileDownload
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn clipboard_staging_uses_the_selected_private_cache() {
        let directory = tempfile::tempdir().unwrap();
        let cache = directory.path().join("profile/cache");
        let staging = cache_directory(Some(&cache)).unwrap();
        assert_eq!(staging, cache.join("rdp-clipboard"));
        #[cfg(unix)]
        for path in [&cache, &staging] {
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        assert!(cache_directory(None).is_err());
        assert!(cache_directory(Some(Path::new("relative"))).is_err());
        #[cfg(unix)]
        {
            fs::set_permissions(&cache, fs::Permissions::from_mode(0o777)).unwrap();
            assert!(cache_directory(Some(&cache)).is_err());
        }
    }

    fn description(name: &str, size: u64) -> ClipboardFile {
        ClipboardFile {
            directory: false,
            name: name.into(),
            size,
        }
    }

    fn ranges(next: Next) -> Vec<(u32, u64, u32)> {
        let Next::Requests(ranges) = next else {
            panic!("download was published before all ranges were written")
        };
        ranges
    }

    #[tokio::test]
    async fn out_of_order_ranges_fill_short_reads_before_publishing() {
        let cache = tempfile::tempdir().unwrap();
        let mut downloads = Downloads::new(Some(cache.path().join("cache")));
        let chunk = u64::from(CHUNK_BYTES);
        let length = 4 * chunk + 3;
        downloads
            .begin(
                9,
                vec![description("file", length), description("second", 1)],
            )
            .unwrap();
        let next = downloads.next().await.unwrap();
        let initial = ranges(next.result.unwrap());
        assert_eq!(
            initial,
            (0..4)
                .map(|n| (0, n * chunk, CHUNK_BYTES))
                .collect::<Vec<_>>()
        );
        let request = |id, (index, offset, length)| ClipboardFileRequest {
            id,
            offer_id: 9,
            index,
            offset,
            length,
        };
        let bytes = CHUNK_BYTES as usize;
        for i in [3, 1] {
            downloads
                .accept(request(i as u64, initial[i]), vec![i as u8; bytes])
                .unwrap();
        }
        assert!(downloads.accept(request(1, initial[1]), vec![1]).is_err());
        assert!(!downloads.is_busy());
        downloads
            .accept(request(4, initial[0]), vec![0; bytes - 2])
            .unwrap();
        downloads
            .accept(request(2, initial[2]), vec![2; bytes])
            .unwrap();
        let short = downloads.next().await.unwrap();
        assert_eq!(short.bytes_received, chunk - 2);
        assert_eq!(ranges(short.result.unwrap()), [(0, chunk - 2, 2)]);
        downloads
            .accept(request(5, (0, chunk - 2, 2)), vec![0; 2])
            .unwrap();
        let refill = downloads.next().await.unwrap();
        assert_eq!(ranges(refill.result.unwrap()), [(0, 4 * chunk, 3)]);
        downloads
            .accept(request(6, (0, 4 * chunk, 3)), vec![4; 3])
            .unwrap();
        for n in 2..=4 {
            let next = downloads.next().await.unwrap();
            assert_eq!(next.bytes_received, n * chunk);
            assert!(ranges(next.result.unwrap()).is_empty());
        }
        let second = downloads.next().await.unwrap();
        assert_eq!(ranges(second.result.unwrap()), [(1, 0, 1)]);
        downloads.accept(request(7, (1, 0, 1)), vec![5]).unwrap();
        let done = downloads.next().await.unwrap();
        assert_eq!(done.bytes_received, length + 1);
        let Next::Ready {
            directory: _directory,
            paths,
        } = done.result.unwrap()
        else {
            panic!("expected completed files")
        };
        let data = fs::read(&paths[0]).unwrap();
        assert_eq!(data.len() as u64, length);
        for (n, part) in data.chunks(bytes).enumerate() {
            assert!(part.iter().all(|byte| *byte == n as u8));
        }
        assert_eq!(fs::read(&paths[1]).unwrap(), [5]);
    }

    #[tokio::test]
    async fn replacing_an_offer_discards_buffered_ranges_and_late_replies() {
        let cache = tempfile::tempdir().unwrap();
        let mut downloads = Downloads::new(Some(cache.path().join("cache")));
        let files = || vec![description("same", u64::from(CHUNK_BYTES) + 1)];
        downloads.begin(1, files()).unwrap();
        let initial = ranges(downloads.next().await.unwrap().result.unwrap());
        let (index, offset, length) = initial[1];
        let old = ClipboardFileRequest {
            id: 2,
            offer_id: 1,
            index,
            offset,
            length,
        };
        downloads.accept(old, vec![42]).unwrap();
        downloads.begin(2, files()).unwrap();
        let new = downloads.next().await.unwrap();
        assert_eq!(new.offer_id, 2);
        assert_eq!(ranges(new.result.unwrap()), initial);
        assert_eq!(downloads.accept(old, vec![9]), Err(RdpError::FileCancelled));
        downloads
            .accept(
                ClipboardFileRequest {
                    id: 4,
                    offer_id: 2,
                    ..old
                },
                vec![24],
            )
            .unwrap();
        downloads.cancel();
        assert!(downloads.next().await.is_none());
    }

    #[tokio::test]
    async fn remote_file_offer_becomes_pasteable_after_the_last_chunk() {
        let cache = tempfile::tempdir().unwrap();
        let mut downloads = Downloads::new(Some(cache.path().join("cache")));
        downloads
            .begin(
                9,
                vec![description("资料\\报告.txt", 4), description("空.txt", 0)],
            )
            .unwrap();
        let pending = downloads.next().await.unwrap();
        assert_eq!(
            (
                pending.offer_id,
                pending.bytes_received,
                pending.total_bytes
            ),
            (9, 0, 4)
        );
        let first = ranges(pending.result.unwrap());
        assert_eq!(first, [(0, 0, 4)]);
        let (index, offset, length) = first[0];
        downloads
            .accept(
                ClipboardFileRequest {
                    id: 1,
                    offer_id: 9,
                    index,
                    offset,
                    length,
                },
                b"da".to_vec(),
            )
            .unwrap();
        let partial = downloads.next().await.unwrap();
        assert_eq!(partial.bytes_received, 2);
        let remaining = ranges(partial.result.unwrap());
        assert_eq!(remaining, [(0, 2, 2)]);
        let (index, offset, length) = remaining[0];
        downloads
            .accept(
                ClipboardFileRequest {
                    id: 2,
                    offer_id: 9,
                    index,
                    offset,
                    length,
                },
                b"ta".to_vec(),
            )
            .unwrap();
        let complete = downloads.next().await.unwrap();
        assert_eq!(complete.bytes_received, 4);
        let Next::Ready { directory, paths } = complete.result.unwrap() else {
            panic!("expected completed files")
        };
        drop(downloads);
        let root = platform::files_path(directory.path());
        assert_eq!(paths, [root.join("空.txt"), root.join("资料")]);
        assert_eq!(fs::read(&paths[0]).unwrap(), b"");
        assert_eq!(fs::read(paths[1].join("报告.txt")).unwrap(), b"data");
        let path = directory.path().to_owned();
        drop(directory);
        assert!(!path.exists());
    }

    #[test]
    fn directory_tree_stages_privately_and_exports_only_roots() {
        let parent = tempfile::tempdir().unwrap();
        let files = vec![
            ClipboardFile {
                name: "tree".into(),
                size: 0,
                directory: true,
            },
            description("tree\\nested\\data", 3),
            ClipboardFile {
                name: "tree\\empty".into(),
                size: 0,
                directory: true,
            },
        ];
        let mut staging = Staging::prepare(parent.path(), files, CancellationToken::new()).unwrap();
        assert_eq!(staging.request(), Some((1, 0, 3)));
        let request = request(&staging);
        staging = staging.write(request, b"abc".to_vec()).unwrap();
        assert!(staging.request().is_none());
        assert_eq!(
            staging.paths,
            vec![platform::files_path(staging.directory.path()).join("tree")]
        );
        assert_eq!(
            fs::read(staging.paths[0].join("nested/data")).unwrap(),
            b"abc"
        );
        assert!(staging.paths[0].join("empty").is_dir());
        let path = staging.directory.path().to_owned();
        drop(staging);
        assert!(!path.exists());
        for parent_entry in [
            description("tree", 0),
            ClipboardFile {
                name: "TREE".into(),
                size: 0,
                directory: true,
            },
        ] {
            assert_eq!(
                validate_metadata(&[parent_entry, description("tree\\data", 1)]),
                Err(RdpError::FileSelection)
            );
        }
    }

    fn request(staging: &Staging) -> ClipboardFileRequest {
        let (index, offset, length) = staging.request().unwrap();
        ClipboardFileRequest {
            id: 1,
            offer_id: 7,
            index,
            offset,
            length,
        }
    }

    #[test]
    fn sequential_files_are_private_and_zero_length_files_need_no_request() {
        let parent = tempfile::tempdir().unwrap();
        let mut staging = Staging::prepare(
            parent.path(),
            vec![description("empty", 0), description("中文.txt", 4)],
            CancellationToken::new(),
        )
        .unwrap();
        let directory = staging.directory.path().to_owned();
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(staging.request(), Some((1, 0, 4)));
        let requested = request(&staging);
        staging = staging.write(requested, b"test".to_vec()).unwrap();
        assert!(staging.request().is_none());
        assert_eq!(staging.received, 4);
        assert_eq!(fs::read(&staging.paths[0]).unwrap(), b"");
        assert_eq!(fs::read(&staging.paths[1]).unwrap(), b"test");
        #[cfg(unix)]
        for path in &staging.paths {
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        drop(staging);
        assert!(!directory.exists());
    }

    #[test]
    fn hostile_names_duplicate_names_and_size_overflow_are_rejected() {
        for name in [
            "",
            ".",
            "..",
            "../escape",
            "/absolute",
            "folder\\..\\file",
            "nul\0name",
            "line\nname",
            "folder\\NUL.txt",
            "COM¹.bin",
        ] {
            assert_eq!(
                validate_metadata(&[description(name, 0)]),
                Err(RdpError::FileSelection)
            );
        }
        assert_eq!(
            validate_metadata(&[description("A", 1), description("a", 1)]),
            Err(RdpError::FileSelection)
        );
        assert_eq!(
            validate_metadata(&[description("huge", u64::MAX)]),
            Err(RdpError::FileSelection)
        );
        assert_eq!(
            validate_metadata(&[
                description("a", i64::MAX as u64),
                description("b", i64::MAX as u64),
                description("c", 2)
            ]),
            Err(RdpError::FileSelection)
        );
    }

    #[test]
    fn responses_must_make_progress_within_the_outstanding_range() {
        let parent = tempfile::tempdir().unwrap();
        let staging = Staging::prepare(
            parent.path(),
            vec![description("data", u64::from(CHUNK_BYTES) + 4)],
            CancellationToken::new(),
        )
        .unwrap();
        let requested = request(&staging);
        assert_eq!(requested.length, CHUNK_BYTES);
        assert_eq!(
            staging.validate_response(&requested, 0),
            Err(RdpError::FileDownload)
        );
        assert_eq!(
            staging.validate_response(&requested, CHUNK_BYTES as usize + 1),
            Err(RdpError::FileDownload)
        );
        assert_eq!(
            staging.validate_response(
                &ClipboardFileRequest {
                    offset: 1,
                    ..requested
                },
                CHUNK_BYTES as usize
            ),
            Err(RdpError::FileDownload)
        );
        assert_eq!(
            staging.validate_response(
                &ClipboardFileRequest {
                    index: 1,
                    ..requested
                },
                CHUNK_BYTES as usize
            ),
            Err(RdpError::FileDownload)
        );
        let mut staging = staging
            .write(requested, vec![b'x'; CHUNK_BYTES as usize])
            .unwrap();
        assert_eq!(staging.request(), Some((0, u64::from(CHUNK_BYTES), 4)));
        let requested = request(&staging);
        staging = staging.write(requested, b"tail".to_vec()).unwrap();
        assert!(staging.request().is_none());
        assert_eq!(
            fs::metadata(&staging.paths[0]).unwrap().len(),
            u64::from(CHUNK_BYTES) + 4
        );
    }

    #[test]
    fn cancelled_staging_is_removed_before_any_further_write() {
        let parent = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        let staging = Staging::prepare(
            parent.path(),
            vec![description("partial", 4)],
            cancel.clone(),
        )
        .unwrap();
        let directory = staging.directory.path().to_owned();
        let requested = request(&staging);
        cancel.cancel();
        assert!(matches!(
            staging.write(requested, vec![0; 4]),
            Err(RdpError::FileCancelled)
        ));
        assert!(!directory.exists());
        assert_eq!(
            file_error(io::ErrorKind::StorageFull.into()),
            RdpError::FileSpace
        );
    }
}
