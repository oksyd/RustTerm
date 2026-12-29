use crate::i18n::messages as i18n_key;

use super::conflicts::{Collision, ConflictItem};
use super::{
    CHUNK, CLEANUP_TIMEOUT, ClientInner, Connection, MAX_ENTRIES, MAX_LIST_BYTES, REQUEST_TIMEOUT,
    SftpConflictKind, SftpConflictPolicy, SftpDecision, SftpError, SftpTransferOutcome,
    TransferState, bounded, ensure_absent, join_remote, list_directory, local_transfer_path,
    open_regular_file, pipeline, remote_parent, remote_temporary, sftp_filename_parts,
    validate_target,
};
use futures_util::future::join_all;
use russh_sftp::{
    client::{RawSftpSession, error::Error as ProtocolError},
    protocol::{FileAttributes, OpenFlags, StatusCode},
};
use std::collections::{BTreeMap, VecDeque};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

const MAX_DEPTH: usize = 64;

pub(super) struct TransferPlan {
    local: PathBuf,
    remote: String,
    upload: bool,
    policy: SftpConflictPolicy,
    // Only one run may own the checkpoints. Keep its transport weakly for cleanup.
    running: tokio::sync::Mutex<std::sync::Weak<ClientInner>>,
    manifest: Mutex<Option<Arc<Manifest>>>,
    checkpoints: Mutex<BTreeMap<usize, Checkpoint>>,
    completed: Mutex<BTreeMap<usize, u64>>,
}

pub(super) struct Manifest {
    jobs: Vec<Job>,
    skipped: usize,
    needs_names: Arc<[(PathBuf, super::SftpEntry)]>,
}

struct Job {
    local: PathBuf,
    remote: String,
    directory: bool,
    replace: bool,
    size: u64,
}

// Only independent, single-block files share a window. Directory creation,
// replacements and larger transfers retain their position in the manifest.
const SIBLINGS: usize = 4;

fn batch_size(jobs: &[Job]) -> usize {
    for (count, job) in jobs.iter().take(SIBLINGS).enumerate() {
        if job.directory
            || job.replace
            || job.size > CHUNK as u64
            || jobs[..count].iter().any(|prior| {
                prior.local.parent() != job.local.parent()
                    || remote_parent(&prior.remote) != remote_parent(&job.remote)
                    || prior.remote.eq_ignore_ascii_case(&job.remote)
                    || prior
                        .local
                        .as_os_str()
                        .eq_ignore_ascii_case(job.local.as_os_str())
            })
        {
            return count.max(1);
        }
    }
    jobs.len().min(SIBLINGS)
}

impl Collision {
    fn inspect(
        local: &Path,
        local_attrs: &std::fs::Metadata,
        remote: &str,
        remote_attrs: &FileAttributes,
        upload: bool,
    ) -> Self {
        let remote_type = remote_attrs.file_type();
        let local = ConflictItem {
            path: local.to_string_lossy().as_ref().into(),
            size: local_attrs.is_file().then_some(local_attrs.len()),
            modified: local_attrs
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs()),
        };
        let remote = ConflictItem {
            path: remote.into(),
            size: remote_attrs.size.filter(|_| remote_type.is_file()),
            modified: remote_attrs.mtime.map(u64::from),
        };
        if upload {
            Self {
                kind: SftpConflictKind::classify(
                    local_attrs.is_dir(),
                    remote_type.is_dir(),
                    remote_type.is_file(),
                ),
                incoming: local,
                existing: remote,
            }
        } else {
            Self {
                kind: SftpConflictKind::classify(
                    remote_type.is_dir(),
                    local_attrs.is_dir(),
                    local_attrs.is_file(),
                ),
                incoming: remote,
                existing: local,
            }
        }
    }
}

#[derive(Default)]
struct TreeScan {
    pending: VecDeque<(PathBuf, String, usize)>,
    descendants: usize,
    jobs: Vec<Job>,
    skipped: usize,
    needs_names: Vec<(PathBuf, super::SftpEntry)>,
    name_bytes: usize,
}

impl TreeScan {
    fn account_names(&mut self, bytes: usize) -> Result<(), SftpError> {
        self.name_bytes = self.name_bytes.saturating_add(bytes);
        if self.name_bytes > MAX_LIST_BYTES {
            return Err(failure(
                i18n_key::SFTP_THE_TRANSFER_CONTAINS_TOO_MANY_LONG_FILENAMES,
            ));
        }
        Ok(())
    }

    fn check_child(&mut self, depth: usize) -> Result<(), SftpError> {
        // Count every discovered entry, including skipped and in-flight siblings.
        // The transfer root occupies the remaining slot.
        self.descendants += 1;
        if depth > MAX_DEPTH || self.descendants >= MAX_ENTRIES {
            return Err(failure(
                i18n_key::SFTP_THE_DIRECTORY_TREE_EXCEEDS_THE_TRANSFER_LIMIT_10_000_ENTRIES,
            ));
        }
        Ok(())
    }

    async fn children(
        &mut self,
        raw: &RawSftpSession,
        job: &Job,
        upload: bool,
        depth: usize,
        after_prompt: bool,
    ) -> Result<(), SftpError> {
        // A sibling may have been replaced while the user chose a conflict
        // action. Recheck the source itself before following its path.
        if after_prompt {
            let directory = if upload {
                tokio::fs::symlink_metadata(&job.local).await?.is_dir()
            } else {
                let attrs = raw.lstat(job.remote.as_str()).await?.attrs;
                attrs.is_dir() && !attrs.is_symlink()
            };
            if !directory {
                return Err(failure(
                    i18n_key::SFTP_A_TRANSFER_SOURCE_CHANGED_TYPE_RESTART_THE_TRANSFER,
                ));
            }
        }
        if upload {
            let mut entries = tokio::fs::read_dir(&job.local).await?;
            while let Some(entry) = entries.next_entry().await? {
                self.check_child(depth)?;
                let name = entry
                    .file_name()
                    .into_string()
                    .map_err(|_| failure(i18n_key::SFTP_A_FILENAME_IS_NOT_VALID_UTF_8))?;
                self.pending
                    .push_back((entry.path(), join_remote(&job.remote, &name)?, depth));
            }
        } else {
            for entry in list_directory(raw, &job.remote).await? {
                self.check_child(depth)?;
                match local_transfer_path(&job.local, &entry.name) {
                    Ok(child) => self.pending.push_back((child, entry.path, depth)),
                    Err(_) if entry.is_symlink => return Err(failure(i18n_key::SFTP_DIRECTORY_TRANSFERS_DO_NOT_FOLLOW_SYMBOLIC_LINKS_OR_SPECIAL_FILES)),
                    Err(_) => {
                        self.account_names(job.local.as_os_str().len() + entry.path.len() + entry.name.len())?;
                        self.needs_names.push((job.local.clone(), entry));
                    }
                }
            }
        }
        Ok(())
    }
}

enum Checkpoint {
    Upload {
        temporary: String,
        identity: LocalIdentity,
        offset: u64,
    },
    Download {
        temporary: tempfile::NamedTempFile,
        identity: RemoteIdentity,
        offset: u64,
    },
}

impl Checkpoint {
    fn offset_mut(&mut self) -> &mut u64 {
        match self {
            Self::Upload { offset, .. } | Self::Download { offset, .. } => offset,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LocalIdentity {
    size: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}
impl LocalIdentity {
    fn new(metadata: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            size: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            device: metadata.dev(),
            #[cfg(unix)]
            inode: metadata.ino(),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct RemoteIdentity {
    size: Option<u64>,
    modified: Option<u32>,
}
impl From<&FileAttributes> for RemoteIdentity {
    fn from(value: &FileAttributes) -> Self {
        Self {
            size: value.size,
            modified: value.mtime,
        }
    }
}

fn failure(message: &'static str) -> SftpError {
    SftpError::Remote(crate::i18n::tr(message).into())
}

impl TransferPlan {
    pub(super) fn new(
        local: PathBuf,
        remote: String,
        upload: bool,
        policy: SftpConflictPolicy,
    ) -> Self {
        Self {
            local,
            remote,
            upload,
            policy,
            running: Default::default(),
            manifest: Mutex::new(None),
            checkpoints: Mutex::new(BTreeMap::new()),
            completed: Mutex::new(BTreeMap::new()),
        }
    }

    pub(super) fn has_resume_data(&self) -> bool {
        !self
            .checkpoints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
            || !self
                .completed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
    }

    pub(super) fn has_replacements(&self) -> bool {
        self.manifest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|plan| plan.jobs.iter().any(|job| job.replace))
    }

    pub(super) fn for_retry(self: &Arc<Self>) -> Arc<Self> {
        // Before planning finishes there are no checkpoints or authorized paths.
        // Never carry a batch choice into a new attempt after a disconnect.
        if matches!(self.policy, SftpConflictPolicy::Ask(_))
            && self
                .manifest
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none()
        {
            return Arc::new(Self::new(
                self.local.clone(),
                self.remote.clone(),
                self.upload,
                SftpConflictPolicy::ask(),
            ));
        }
        self.clone()
    }

    pub(super) async fn run(
        &self,
        raw: &RawSftpSession,
        client: &Arc<ClientInner>,
        state: &TransferState,
    ) -> Result<SftpTransferOutcome, SftpError> {
        let mut running = self.running.try_lock().map_err(|_| SftpError::Busy)?;
        *running = Arc::downgrade(client);
        let existing = self
            .manifest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let manifest = match existing {
            Some(manifest) => manifest,
            None => {
                let manifest = Arc::new(self.prepare(raw, state, Duration::from_secs(600)).await?);
                *self.manifest.lock().unwrap_or_else(|e| e.into_inner()) = Some(manifest.clone());
                manifest
            }
        };
        let jobs = &manifest.jobs;
        let total = jobs
            .iter()
            .try_fold(0u64, |sum, job| sum.checked_add(job.size))
            .ok_or_else(|| failure(i18n_key::CONNECTIONS_THE_FILE_IS_TOO_LARGE))?;
        state.begin(Some(total));
        let mut remaining = jobs.as_slice();
        while !remaining.is_empty() {
            if state.cancel.is_cancelled() {
                return Err(SftpError::Cancelled);
            }
            let first = jobs.len() - remaining.len();
            let (batch, next) = remaining.split_at(batch_size(remaining));
            remaining = next;
            if let [job] = batch {
                self.run_job(raw, &client.stop, state, first, job, pipeline::WINDOW)
                    .await?;
                continue;
            }
            // Divide the data budget even if a file has grown since inspection.
            let window = pipeline::WINDOW / batch.len();
            let transfers = batch.iter().enumerate().map(|(index, job)| {
                self.run_job(raw, &client.stop, state, first + index, job, window)
            });
            // Every started file owns its checkpoint until it settles. A failed
            // sibling must never drop a pending rename or a successful result.
            for result in join_all(transfers).await {
                result?;
            }
        }
        state.finish_bytes();
        let Some(root) = jobs.first() else {
            return Ok(SftpTransferOutcome::Skipped);
        };
        let name = if self.upload {
            root.remote
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_owned()
        } else {
            state.download_location.get_or_init(|| {
                if root.directory {
                    crate::session::DownloadLocation::Directory(root.local.clone())
                } else {
                    crate::session::DownloadLocation::File(root.local.clone())
                }
            });
            root.local
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        };
        Ok(SftpTransferOutcome::Transferred {
            name,
            files: jobs.iter().filter(|job| !job.directory).count(),
            skipped: manifest.skipped,
            needs_names: manifest.needs_names.clone(),
        })
    }

    async fn run_job(
        &self,
        raw: &RawSftpSession,
        stop: &CancellationToken,
        state: &TransferState,
        id: usize,
        job: &Job,
        window: usize,
    ) -> Result<(), SftpError> {
        if let Some(done) = self
            .completed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .copied()
        {
            return state.advance(done);
        }
        let done = if job.directory {
            self.ensure_directory(raw, state, job).await?;
            0
        } else {
            let checkpoint = self
                .checkpoints
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            let (result, checkpoint) = if self.upload {
                self.upload_file(raw, stop, state, job, checkpoint, window)
                    .await
            } else {
                self.download_file(raw, state, job, checkpoint, window)
                    .await
            };
            if let Some(checkpoint) = checkpoint {
                self.checkpoints
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(id, checkpoint);
            }
            result?
        };
        self.completed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, done);
        Ok(())
    }

    async fn ensure_directory(
        &self,
        raw: &RawSftpSession,
        state: &TransferState,
        job: &Job,
    ) -> Result<(), SftpError> {
        if self.upload {
            match remote_metadata(raw, &job.remote).await? {
                Some(attrs) if attrs.is_dir() && !attrs.is_symlink() => {}
                Some(_) => {
                    return Err(failure(
                        i18n_key::SFTP_A_TRANSFER_DESTINATION_CHANGED_TYPE_REFRESH_AND_TRY_AGAIN,
                    ));
                }
                None => {
                    bounded(
                        &state.cancel,
                        REQUEST_TIMEOUT,
                        raw.mkdir(
                            job.remote.clone(),
                            FileAttributes {
                                permissions: Some(0o700),
                                ..FileAttributes::empty()
                            },
                        ),
                    )
                    .await?;
                }
            }
        } else {
            match tokio::fs::symlink_metadata(&job.local).await {
                Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
                Ok(_) => {
                    return Err(failure(
                        i18n_key::SFTP_A_TRANSFER_DESTINATION_CHANGED_TYPE_REFRESH_AND_TRY_AGAIN,
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    tokio::fs::create_dir(&job.local).await?;
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    pub(super) async fn prepare(
        &self,
        raw: &RawSftpSession,
        state: &TransferState,
        timeout: Duration,
    ) -> Result<Manifest, SftpError> {
        let mut scan = TreeScan::default();
        scan.pending
            .push_back((self.local.clone(), self.remote.clone(), 0));
        let mut deadline = tokio::time::Instant::now() + timeout;
        while let Some((local, _, depth)) = scan.pending.front() {
            let depth = *depth;
            let count = scan
                .pending
                .iter()
                .take(pipeline::WINDOW)
                .take_while(|(path, _, _)| path.parent() == local.parent())
                .count();
            // Read sibling metadata concurrently. Drain the batch in listing order
            // before asking questions so no pending request waits for user input.
            let checks = join_all(
                scan.pending
                    .drain(..count)
                    .map(|(local, remote, _)| self.inspect(raw, local, remote)),
            );
            let results = bounded(
                &state.cancel,
                deadline.saturating_duration_since(tokio::time::Instant::now()),
                async { Ok::<_, SftpError>(checks.await) },
            )
            .await?;
            let mut after_prompt = false;
            for result in results {
                let (mut job, collision) = result?;
                if let Some(collision) = collision {
                    after_prompt |= matches!(self.policy, SftpConflictPolicy::Ask(_));
                    if !self
                        .resolve_collision(raw, state, &mut deadline, &mut job, collision)
                        .await?
                    {
                        scan.skipped += 1;
                        continue;
                    }
                }
                scan.account_names(job.remote.len() + job.local.as_os_str().len())?;
                if job.directory {
                    bounded(
                        &state.cancel,
                        deadline.saturating_duration_since(tokio::time::Instant::now()),
                        scan.children(raw, &job, self.upload, depth + 1, after_prompt),
                    )
                    .await?;
                }
                scan.jobs.push(job);
            }
        }
        Ok(Manifest {
            jobs: scan.jobs,
            skipped: scan.skipped,
            needs_names: scan.needs_names.into(),
        })
    }

    async fn resolve_collision(
        &self,
        raw: &RawSftpSession,
        state: &TransferState,
        deadline: &mut tokio::time::Instant,
        job: &mut Job,
        collision: Collision,
    ) -> Result<bool, SftpError> {
        // Time waiting for this user or an earlier question is not server latency.
        let waiting = tokio::time::Instant::now();
        let choice = self.policy.resolve(collision, state).await?;
        *deadline += waiting.elapsed();
        match choice {
            SftpDecision::Skip => return Ok(false),
            SftpDecision::KeepBoth => {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if self.upload {
                    job.remote = bounded(
                        &state.cancel,
                        remaining,
                        unique_remote(raw, &job.remote, job.directory),
                    )
                    .await?;
                } else {
                    job.local = bounded(
                        &state.cancel,
                        remaining,
                        unique_local(&job.local, job.directory),
                    )
                    .await?;
                }
            }
            SftpDecision::Replace => job.replace = true,
            SftpDecision::Merge => {}
        }
        Ok(true)
    }

    async fn inspect(
        &self,
        raw: &RawSftpSession,
        local: PathBuf,
        remote: String,
    ) -> Result<(Job, Option<Collision>), SftpError> {
        let (directory, size, collision) = if self.upload {
            let source = tokio::fs::symlink_metadata(&local).await?;
            if !source.is_dir() && !source.is_file() {
                return Err(failure(i18n_key::SFTP_DIRECTORY_TRANSFERS_DO_NOT_FOLLOW_SYMBOLIC_LINKS_OR_SPECIAL_FILES));
            }
            let collision = remote_metadata(raw, &remote)
                .await?
                .map(|attrs| Collision::inspect(&local, &source, &remote, &attrs, self.upload));
            (source.is_dir(), source.len(), collision)
        } else {
            let source = raw.lstat(remote.clone()).await?.attrs;
            regular_or_directory(&source)?;
            let collision = match tokio::fs::symlink_metadata(&local).await {
                Ok(attrs) => Some(Collision::inspect(
                    &local,
                    &attrs,
                    &remote,
                    &source,
                    self.upload,
                )),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            };
            (source.is_dir(), source.size.unwrap_or(0), collision)
        };
        Ok((
            Job {
                local,
                remote,
                directory,
                replace: false,
                size: if directory { 0 } else { size },
            },
            collision,
        ))
    }

    async fn upload_file(
        &self,
        raw: &RawSftpSession,
        stop: &CancellationToken,
        state: &TransferState,
        job: &Job,
        previous: Option<Checkpoint>,
        window: usize,
    ) -> (Result<u64, SftpError>, Option<Checkpoint>) {
        let mut checkpoint = previous;
        let result = async {
            let path = job.local.clone();
            let file = tokio::task::spawn_blocking(move || open_regular_file(&path))
                .await
                .map_err(|e| SftpError::Remote(e.to_string()))??;
            let identity = LocalIdentity::new(&file.metadata()?);
            let (temporary, offset, created) = match &checkpoint {
                Some(Checkpoint::Upload {
                    temporary,
                    identity: before,
                    offset,
                }) if *before == identity => (temporary.clone(), *offset, false),
                Some(_) => {
                    return Err(failure(
                        i18n_key::SFTP_THE_SOURCE_CHANGED_SINCE_THE_INTERRUPTED_TRANSFER_RESTART_THE_TRANSFER,
                    ));
                }
                None => (remote_temporary(&job.remote)?, 0, true),
            };
            if offset > identity.size {
                return Err(failure(
                    i18n_key::SFTP_THE_PARTIAL_FILE_IS_LONGER_THAN_ITS_SOURCE_RESTART_THE,
                ));
            }
            let flags = OpenFlags::WRITE
                | if created {
                    OpenFlags::CREATE | OpenFlags::EXCLUDE
                } else {
                    OpenFlags::empty()
                };
            if state.cancel.is_cancelled() {
                return Err(SftpError::Cancelled);
            }
            let handle = bounded(
                stop,
                REQUEST_TIMEOUT,
                raw.open(
                    temporary.clone(),
                    flags,
                    FileAttributes {
                        permissions: Some(0o600),
                        ..FileAttributes::empty()
                    },
                ),
            )
            .await?
            .handle;
            if !created {
                let partial = raw.fstat(handle.clone()).await?.attrs;
                if partial.size.is_none_or(|size| size < offset) {
                    return Err(failure(
                        i18n_key::SFTP_THE_PARTIAL_UPLOAD_CHANGED_ON_THE_SERVER_RESTART_THE_TRANSFER,
                    ));
                }
                raw.fsetstat(
                    handle.clone(),
                    FileAttributes {
                        size: Some(offset),
                        ..FileAttributes::empty()
                    },
                )
                .await?;
            }
            let confirmed = checkpoint
                .insert(Checkpoint::Upload {
                    temporary: temporary.clone(),
                    identity: identity.clone(),
                    offset,
                })
                .offset_mut();
            let mut input = tokio::fs::File::from_std(file);
            input.seek(io::SeekFrom::Start(offset)).await?;
            if let Err(error) =
                pipeline::upload(raw, &handle, &mut input, state, window, confirmed).await
            {
                // CLOSE follows every queued WRITE on this channel. A retry
                // truncates the temporary file to the acknowledged prefix.
                let _ = bounded(stop, CLEANUP_TIMEOUT, raw.close(handle)).await;
                return Err(error);
            }
            let offset = *confirmed;
            if LocalIdentity::new(&input.metadata().await?) != identity {
                return Err(failure(
                    i18n_key::SFTP_THE_SOURCE_CHANGED_WHILE_IT_WAS_BEING_UPLOADED_RESTART_THE,
                ));
            }
            bounded(stop, REQUEST_TIMEOUT, raw.close(handle)).await?;
            let replace = job.replace;
            if !replace {
                bounded(
                    &state.cancel,
                    REQUEST_TIMEOUT,
                    ensure_absent(raw, &job.remote),
                )
                .await?;
            }
            bounded(
                stop,
                REQUEST_TIMEOUT,
                commit_remote(raw, &temporary, &job.remote, replace),
            )
            .await?;
            checkpoint = None;
            Ok(offset)
        }
        .await;
        (result, checkpoint)
    }

    async fn download_file(
        &self,
        raw: &RawSftpSession,
        state: &TransferState,
        job: &Job,
        previous: Option<Checkpoint>,
        window: usize,
    ) -> (Result<u64, SftpError>, Option<Checkpoint>) {
        let mut checkpoint = previous;
        let result = async {
            let attrs = bounded(
                &state.cancel,
                REQUEST_TIMEOUT,
                raw.lstat(job.remote.clone()),
            )
            .await?
            .attrs;
            regular_or_directory(&attrs)?;
            if attrs.is_dir() {
                return Err(failure(
                    i18n_key::SFTP_A_TRANSFER_SOURCE_CHANGED_TYPE_RESTART_THE_TRANSFER,
                ));
            }
            let handle = bounded(
                &state.cancel,
                REQUEST_TIMEOUT,
                raw.open(job.remote.clone(), OpenFlags::READ, FileAttributes::empty()),
            )
            .await?
            .handle;
            let identity = RemoteIdentity::from(
                &bounded(&state.cancel, REQUEST_TIMEOUT, raw.fstat(handle.clone()))
                    .await?
                    .attrs,
            );
            let offset = match &checkpoint {
                Some(Checkpoint::Download {
                    identity: before,
                    offset,
                    ..
                }) if *before == identity
                    && identity.modified.is_some()
                    && identity.size.is_some_and(|size| *offset <= size) =>
                {
                    *offset
                }
                Some(_) => {
                    return Err(failure(
                        i18n_key::SFTP_THE_SOURCE_CHANGED_OR_CANNOT_BE_VERIFIED_RESTART_THE_TRANSFER,
                    ));
                }
                None => {
                    let parent = job.local.parent().unwrap_or(Path::new("."));
                    let temporary = tempfile::Builder::new()
                        .prefix(".rustterm-download-")
                        .suffix(".part")
                        .tempfile_in(parent)?;
                    checkpoint = Some(Checkpoint::Download {
                        temporary,
                        identity: identity.clone(),
                        offset: 0,
                    });
                    0
                }
            };
            let Some(Checkpoint::Download {
                temporary,
                offset: confirmed,
                ..
            }) = &mut checkpoint else {
                return Err(SftpError::Local(std::io::Error::other("invalid download checkpoint")));
            };
            let mut output = tokio::fs::File::from_std(temporary.as_file().try_clone()?);
            output.set_len(offset).await?;
            output.seek(io::SeekFrom::Start(offset)).await?;
            let copied = async {
                pipeline::download(
                    raw, &handle, &mut output, state, window, confirmed, identity.size,
                )
                .await?;
                bounded(&state.cancel, REQUEST_TIMEOUT, output.sync_all()).await?;
                let after = raw.fstat(handle.clone()).await?.attrs;
                if RemoteIdentity::from(&after) != identity {
                    return Err(failure(
                        i18n_key::SFTP_THE_REMOTE_FILE_CHANGED_WHILE_DOWNLOADING_RESTART_THE_TRANSFER,
                    ));
                }
                bounded(&state.cancel, REQUEST_TIMEOUT, raw.close(handle)).await?;
                Ok::<_, SftpError>(())
            }
            .await;
            if copied.is_err() {
                let _ = tokio::time::timeout(CLEANUP_TIMEOUT, output.flush()).await;
            }
            drop(output);
            copied?;
            let offset = *confirmed;
            if state.cancel.is_cancelled() {
                return Err(SftpError::Cancelled);
            }
            let Some(Checkpoint::Download { temporary, .. }) = checkpoint.take() else {
                return Err(SftpError::Local(std::io::Error::other("invalid download checkpoint")));
            };
            let target = job.local.clone();
            let replace = job.replace;
            let committed = tokio::task::spawn_blocking(move || {
                let replace = replace && match std::fs::symlink_metadata(&target) {
                    Ok(attrs) if attrs.is_file() => true,
                    Ok(_) => return Err(failure(i18n_key::SFTP_OVERWRITE_CANNOT_REPLACE_FOLDERS_SYMBOLIC_LINKS_OR_SPECIAL_FILES)),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => false,
                    Err(error) => return Err(error.into()),
                };
                if replace {
                    temporary
                        .persist(target)
                        .map_err(|e| SftpError::Local(e.error))?;
                } else {
                    temporary
                        .persist_noclobber(target)
                        .map_err(|e| SftpError::Local(e.error))?;
                }
                Ok::<_, SftpError>(())
            })
            .await
            .map_err(|e| SftpError::Remote(e.to_string()))?;
            committed?;
            Ok(offset)
        }
        .await;
        (result, checkpoint)
    }

    pub(super) fn cleanup_paths(&self) -> Vec<String> {
        self.checkpoints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter_map(|checkpoint| match checkpoint {
                Checkpoint::Upload { temporary, .. } => Some(temporary.clone()),
                _ => None,
            })
            .collect()
    }
}

async fn remote_metadata(
    raw: &RawSftpSession,
    path: &str,
) -> Result<Option<FileAttributes>, SftpError> {
    match raw.lstat(path).await {
        Ok(attrs) => Ok(Some(attrs.attrs)),
        Err(ProtocolError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

impl Drop for TransferPlan {
    fn drop(&mut self) {
        let paths = self.cleanup_paths();
        let Some(client) = self
            .running
            .get_mut()
            .upgrade()
            .filter(|client| !client.stop.is_cancelled())
        else {
            return;
        };
        if paths.is_empty() {
            return;
        }
        if let Ok(runtime) = crate::session::runtime() {
            runtime.spawn(async move {
                let cancel = client.stop.child_token();
                if let Ok(mut connection) = Connection::open(&client, &cancel).await {
                    for path in paths {
                        let _ =
                            bounded(&cancel, CLEANUP_TIMEOUT, connection.raw.remove(path)).await;
                    }
                    connection.shutdown().await;
                }
            });
        }
    }
}
fn regular_or_directory(attrs: &FileAttributes) -> Result<(), SftpError> {
    if attrs.is_symlink()
        || attrs.permissions.is_some_and(|mode| {
            mode & 0o170000 != 0 && mode & 0o170000 != 0o100000 && mode & 0o170000 != 0o040000
        })
    {
        Err(failure(
            i18n_key::SFTP_DIRECTORY_TRANSFERS_DO_NOT_FOLLOW_SYMBOLIC_LINKS_OR_SPECIAL_FILES,
        ))
    } else {
        Ok(())
    }
}
fn numbered_name(name: &str, directory: bool, index: usize) -> String {
    let (stem, extension) = sftp_filename_parts(name, directory);
    format!("{stem} ({index}){extension}")
}

async fn unique_remote(
    raw: &RawSftpSession,
    path: &str,
    directory: bool,
) -> Result<String, SftpError> {
    let name = path.rsplit('/').next().unwrap_or_default();
    let parent = &path[..path.len() - name.len()];
    for index in 1..=1000 {
        let candidate = format!("{parent}{}", numbered_name(name, directory, index));
        validate_target(&candidate)?;
        if remote_metadata(raw, &candidate).await?.is_none() {
            return Ok(candidate);
        }
    }
    Err(failure(
        i18n_key::SFTP_TOO_MANY_CONFLICTING_FILENAMES_CHOOSE_ANOTHER_DESTINATION,
    ))
}
async fn unique_local(path: &Path, directory: bool) -> Result<PathBuf, SftpError> {
    let name = path
        .file_name()
        .ok_or_else(|| failure(i18n_key::CONNECTIONS_CHOOSE_A_COMPLETE_LOCAL_FILENAME))?;
    // Keep native filename units intact, including non-UTF-8 local names.
    let display = name.to_string_lossy();
    let suffix = sftp_filename_parts(&display, directory).1;
    let mut stem = name;
    let mut extensions = Vec::new();
    for _ in suffix.bytes().filter(|&byte| byte == b'.') {
        let component = Path::new(stem);
        if let (Some(base), Some(extension)) = (component.file_stem(), component.extension()) {
            extensions.push(extension);
            stem = base;
        }
    }
    for index in 1..=1000 {
        let mut candidate = stem.to_os_string();
        candidate.push(format!(" ({index})"));
        for extension in extensions.iter().rev() {
            candidate.push(".");
            candidate.push(extension);
        }
        let candidate = path.with_file_name(candidate);
        match tokio::fs::symlink_metadata(&candidate).await {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(candidate),
            Err(error) => return Err(error.into()),
            Ok(_) => {}
        }
    }
    Err(failure(
        i18n_key::SFTP_TOO_MANY_CONFLICTING_FILENAMES_CHOOSE_ANOTHER_DESTINATION,
    ))
}

async fn commit_remote(
    raw: &RawSftpSession,
    source: &str,
    target: &str,
    replace: bool,
) -> Result<(), SftpError> {
    if replace && let Some(attrs) = remote_metadata(raw, target).await? {
        if !attrs.file_type().is_file() {
            return Err(failure(
                i18n_key::SFTP_OVERWRITE_CANNOT_REPLACE_FOLDERS_SYMBOLIC_LINKS_OR_SPECIAL_FILES,
            ));
        }
    } else {
        raw.rename(source, target).await?;
        return Ok(());
    }
    atomic_rename(raw, source, target)
        .await
        .map_err(rename_error)
}

async fn atomic_rename(
    raw: &RawSftpSession,
    source: &str,
    target: &str,
) -> Result<(), ProtocolError> {
    // The OpenSSH extension is atomic. Never remove the original as a fallback.
    let mut payload = Vec::new();
    for name in [source, target] {
        payload.extend_from_slice(&(name.len() as u32).to_be_bytes());
        payload.extend_from_slice(name.as_bytes());
    }
    match raw.extended("posix-rename@openssh.com", payload).await? {
        russh_sftp::protocol::Packet::Status(status) if status.status_code == StatusCode::Ok => {
            Ok(())
        }
        russh_sftp::protocol::Packet::Status(status) => Err(ProtocolError::Status(status)),
        _ => Err(ProtocolError::UnexpectedPacket),
    }
}

fn rename_error(error: ProtocolError) -> SftpError {
    match error {
        ProtocolError::Status(status) if status.status_code == StatusCode::OpUnsupported => {
            failure(
                i18n_key::SFTP_THIS_SERVER_DOES_NOT_SUPPORT_ATOMIC_OVERWRITE_CHOOSE_RENAME_INSTEAD,
            )
        }
        ProtocolError::UnexpectedPacket => {
            failure(i18n_key::SFTP_THE_SERVER_RETURNED_AN_INVALID_RENAME_RESPONSE)
        }
        error => error.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sibling_batches_require_distinct_names_in_the_same_source_and_destination() {
        let file = |local: &str, remote: &str| Job {
            local: local.into(),
            remote: remote.into(),
            directory: false,
            replace: false,
            size: 1,
        };
        for (local, remote) in [
            ("docs/b", "/other/b"),
            ("other/b", "/docs/b"),
            ("docs/b", "/docs/a"),
            ("docs/a", "/docs/b"),
        ] {
            let jobs = [file("docs/a", "/docs/a"), file(local, remote)];
            assert_eq!(batch_size(&jobs), 1, "{local} {remote}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn local_identity_changes_with_source_replacement() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("source");
        std::fs::write(&path, b"abc").unwrap();
        let before = LocalIdentity::new(&std::fs::metadata(&path).unwrap());
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, b"changed").unwrap();
        assert_ne!(
            before,
            LocalIdentity::new(&std::fs::metadata(path).unwrap())
        );
    }
    #[tokio::test]
    async fn numbered_copy_keeps_the_extension_and_advances_past_existing_copies() {
        let dir = tempfile::tempdir().unwrap();
        for (original, first, second) in [
            ("report.pdf", "report (1).pdf", "report (2).pdf"),
            ("备份.TAR.GZ", "备份 (1).TAR.GZ", "备份 (2).TAR.GZ"),
            (".env", ".env (1)", ".env (2)"),
        ] {
            let path = dir.path().join(original);
            std::fs::write(&path, b"keep").unwrap();
            std::fs::write(dir.path().join(first), b"keep too").unwrap();
            assert_eq!(
                unique_local(&path, false).await.unwrap(),
                dir.path().join(second)
            );
        }
    }

    #[tokio::test]
    async fn renamed_download_never_reuses_a_symlink_destination() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("report");
        std::fs::write(&path, b"keep").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&path, directory.path().join("report (1)")).unwrap();
        #[cfg(not(unix))]
        std::fs::write(directory.path().join("report (1)"), b"keep too").unwrap();
        assert_eq!(
            unique_local(&path, false).await.unwrap(),
            directory.path().join("report (2)")
        );
        assert_eq!(std::fs::read(path).unwrap(), b"keep");
    }
}
