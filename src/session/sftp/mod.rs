//! Bounded SFTP work on independent channels of an authenticated SSH connection.
//!
//! Public futures may be polled by any executor. All protocol and filesystem I/O
//! runs on the session runtime. No password or private key is retained here.

use crate::i18n::messages as i18n_key;
use futures_util::{StreamExt, stream::FuturesOrdered};

mod conflicts;
mod local_path;
mod order;
mod pipeline;
mod workflows;
pub use conflicts::{SftpConflict, SftpConflictKind, SftpConflictPolicy, SftpDecision};
pub use local_path::local_transfer_path;
pub use order::{FileColumn, FileKey, FileSort};

use russh::{Channel, ChannelMsg, client};
use russh_sftp::{
    client::{Config, RawSftpSession, error::Error as ProtocolError},
    protocol::{FileAttributes, OpenFlags, SftpHandle, StatusCode},
};
use std::{
    cmp::Ordering,
    future::Future,
    io,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex, OnceLock},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf},
    sync::{Semaphore, mpsc, oneshot},
};
use tokio_util::sync::CancellationToken;

const CHUNK: usize = 32 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const OPERATION_TIMEOUT: Duration = Duration::from_secs(45);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(3);
const DIRECTORY_WINDOW: usize = 8;
const MAX_ENTRIES: usize = 10_000;
const MAX_LIST_BYTES: usize = 4 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 16 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum SftpError {
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::CONNECTIONS_THE_SSH_CONNECTION_IS_DISCONNECTED)
    )]
    Disconnected,
    #[error("{}", crate::i18n::tr(i18n_key::CONNECTIONS_SFTP_OPERATION_CANCELLED))]
    Cancelled,
    #[error("{}", crate::i18n::tr(i18n_key::CONNECTIONS_SFTP_OPERATION_TIMED_OUT))]
    Timeout,
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::CONNECTIONS_SFTP_IS_BUSY_PLEASE_RETRY_LATER)
    )]
    Busy,
    #[error("{}", crate::trf!(i18n_key::CONNECTIONS_INVALID_PATH_ERROR, error = .0))]
    InvalidPath(String),
    #[error("{}", crate::trf!(i18n_key::CONNECTIONS_SFTP_ERROR, error = .0))]
    MissingPath(String),
    #[error("{}", crate::trf!(i18n_key::CONNECTIONS_SFTP_ERROR, error = .0))]
    Remote(String),
    #[error("{}", crate::trf!(i18n_key::CONNECTIONS_LOCAL_FILE_ERROR, error = .0.to_string()))]
    Local(#[from] io::Error),
}

// Only a failed path lookup confirms absence. READDIR and CLOSE operate
// on a handle, so their status cannot invalidate a directory in history.
fn lookup_error(error: ProtocolError) -> SftpError {
    if matches!(&error, ProtocolError::Status(status) if status.status_code == StatusCode::NoSuchFile)
    {
        SftpError::MissingPath(error.to_string())
    } else {
        error.into()
    }
}

impl From<ProtocolError> for SftpError {
    fn from(error: ProtocolError) -> Self {
        match error {
            ProtocolError::Timeout => Self::Timeout,
            other => Self::Remote(other.to_string()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SftpEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub modified: Option<u64>,
}

/// Shared display order for local and remote listings. The original spelling
/// breaks ties so that case-sensitive names remain distinct across refreshes.
#[derive(PartialEq, Eq)]
pub struct FileNameKey<'a>(pub &'a str);

impl Ord for FileNameKey<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        // Compare digit runs by magnitude without parsing into a bounded integer.
        fn number<'a>(s: &mut &'a str) -> (usize, &'a str, usize) {
            let len = s.bytes().take_while(u8::is_ascii_digit).count();
            let (digits, rest) = s.split_at(len);
            *s = rest;
            let significant = digits.trim_start_matches('0');
            (significant.len(), significant, len)
        }

        let (mut left, mut right) = (self.0, other.0);
        while let (Some(a), Some(b)) = (left.chars().next(), right.chars().next()) {
            let order = if a.is_ascii_digit() && b.is_ascii_digit() {
                number(&mut left).cmp(&number(&mut right))
            } else {
                left = &left[a.len_utf8()..];
                right = &right[b.len_utf8()..];
                if a == b {
                    continue;
                }
                a.to_lowercase().cmp(b.to_lowercase())
            };
            if !order.is_eq() {
                return order;
            }
        }
        left.cmp(right).then_with(|| self.0.cmp(other.0))
    }
}

impl PartialOrd for FileNameKey<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Split a remote basename for display, editing and conflict naming on any client OS.
pub fn sftp_filename_parts(name: &str, directory: bool) -> (&str, &str) {
    if !directory
        && let Some((stem, extension)) = name.rsplit_once('.')
        && !stem.is_empty()
        && !extension.is_empty()
    {
        let stem = if let Some((base, tar)) = stem.rsplit_once('.')
            && !base.is_empty()
            && tar.eq_ignore_ascii_case("tar")
            && ["gz", "xz", "bz2", "zst"]
                .iter()
                .any(|ext| extension.eq_ignore_ascii_case(ext))
        {
            base
        } else {
            stem
        };
        return name.split_at(stem.len());
    }
    (name, "")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SftpTransferOutcome {
    Skipped,
    Transferred {
        name: String,
        files: usize,
        skipped: usize,
        /// Children that require an explicit local basename on this platform.
        needs_names: Arc<[(PathBuf, SftpEntry)]>,
    },
}

impl SftpTransferOutcome {
    fn single(name: String) -> Self {
        Self::Transferred {
            name,
            files: 1,
            skipped: 0,
            needs_names: Default::default(),
        }
    }

    pub fn counts(&self) -> (usize, usize) {
        match self {
            Self::Skipped => (0, 1),
            Self::Transferred { files, skipped, .. } => (*files, *skipped),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SftpTransferState {
    Queued,
    Running,
    Conflict(SftpConflict),
    Completed(SftpTransferOutcome),
    Cancelled,
    Failed(String),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SftpTransferProgress {
    pub bytes_done: u64,
    pub total_bytes: Option<u64>,
    pub state: SftpTransferState,
}
struct TransferState {
    download_location: OnceLock<super::DownloadLocation>,
    progress: Mutex<SftpTransferProgress>,
    cancel: CancellationToken,
}
/// Dropping a clone never cancels a transfer. Cancellation is explicit.
#[derive(Clone)]
pub struct SftpTransfer(Arc<TransferState>, Option<Arc<workflows::TransferPlan>>);
impl SftpTransfer {
    /// The actual published destination, including a conflict rename.
    pub fn download_location(&self) -> Option<&super::DownloadLocation> {
        self.0.download_location.get()
    }
    pub fn progress(&self) -> SftpTransferProgress {
        self.0
            .progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    pub fn cancel(&self) {
        self.0.cancel.cancel();
    }
    /// An interrupted tree can reuse partial files or skip completed children.
    pub fn has_resume_data(&self) -> bool {
        self.1.as_ref().is_some_and(|plan| plan.has_resume_data())
    }
    pub fn has_replacements(&self) -> bool {
        self.1.as_ref().is_some_and(|plan| plan.has_replacements())
    }
    pub fn retry(&self, client: &SftpClient) -> Result<Self, SftpError> {
        if matches!(
            self.progress().state,
            SftpTransferState::Queued | SftpTransferState::Running | SftpTransferState::Conflict(_)
        ) {
            return Err(SftpError::Busy);
        }
        let plan = self.1.as_ref().ok_or(SftpError::Busy)?.for_retry();
        client.start_transfer(PathBuf::new(), String::new(), false, Some(plan))
    }
}

pub(super) struct OpenRequest {
    pub reply: oneshot::Sender<Result<OpenedChannel, SftpError>>,
    pub cancel: CancellationToken,
}

pub(super) struct OpenedChannel(Option<Channel<client::Msg>>);
impl OpenedChannel {
    pub(super) fn new(channel: Channel<client::Msg>) -> Self {
        Self(Some(channel))
    }

    fn into_stream(mut self) -> russh::ChannelStream<client::Msg> {
        self.0.take().expect("opened SSH channel").into_stream()
    }
}
impl Drop for OpenedChannel {
    fn drop(&mut self) {
        // A reply can be dropped after a successful send but before reception.
        // Channel itself has no close-on-drop guard; ChannelStream does.
        if let Some(channel) = self.0.take() {
            drop(channel.into_stream());
        }
    }
}

struct ClientInner {
    open: mpsc::Sender<OpenRequest>,
    stop: CancellationToken,
    operations: Arc<Semaphore>,
    transfers: Arc<Semaphore>,
}
#[derive(Clone)]
pub struct SftpClient(Arc<ClientInner>);

enum Request {
    List(String, FileSort),
    Canonicalize(String),
    IsDirectory(String),
    Mkdir(String),
    Rename(String, String),
    Remove(String, bool),
}
enum Response {
    Entries(Vec<SftpEntry>),
    Path(String),
    IsDirectory(bool),
    Done,
}

impl SftpClient {
    pub fn is_connected(&self) -> bool {
        !self.0.stop.is_cancelled() && !self.0.open.is_closed()
    }

    pub async fn closed(&self) {
        tokio::select! {
            _ = self.0.stop.cancelled() => {},
            _ = self.0.open.closed() => {},
        }
    }

    pub fn upload_tree(
        &self,
        local: PathBuf,
        remote: String,
        policy: SftpConflictPolicy,
    ) -> Result<SftpTransfer, SftpError> {
        validate_target(&remote)?;
        let plan = Arc::new(workflows::TransferPlan::new(local, remote, true, policy));
        self.start_transfer(PathBuf::new(), String::new(), false, Some(plan))
    }
    pub fn download_tree(
        &self,
        remote: String,
        local: PathBuf,
        policy: SftpConflictPolicy,
    ) -> Result<SftpTransfer, SftpError> {
        validate_path(&remote)?;
        validate_local_target(&local)?;
        let plan = Arc::new(workflows::TransferPlan::new(local, remote, false, policy));
        self.start_transfer(PathBuf::new(), String::new(), false, Some(plan))
    }
    pub(super) fn new(stop: CancellationToken) -> (Self, mpsc::Receiver<OpenRequest>) {
        let (open, receive) = mpsc::channel(4);
        (
            Self(Arc::new(ClientInner {
                open,
                stop,
                operations: Arc::new(Semaphore::new(4)),
                transfers: Arc::new(Semaphore::new(2)),
            })),
            receive,
        )
    }

    pub async fn list_dir(&self, path: &str) -> Result<Vec<SftpEntry>, SftpError> {
        self.list_dir_sorted(path, FileSort::default()).await
    }

    /// Apply the requested order once on the session worker, after closing the handle.
    pub async fn list_dir_sorted(
        &self,
        path: &str,
        sort: FileSort,
    ) -> Result<Vec<SftpEntry>, SftpError> {
        validate_path(path)?;
        match self.request(Request::List(path.into(), sort)).await? {
            Response::Entries(entries) => Ok(entries),
            _ => Err(SftpError::Remote(
                "unexpected response to list request".into(),
            )),
        }
    }
    pub async fn canonicalize(&self, path: &str) -> Result<String, SftpError> {
        validate_path(path)?;
        match self.request(Request::Canonicalize(path.into())).await? {
            Response::Path(path) => Ok(path),
            _ => Err(SftpError::Remote(
                "unexpected response to realpath request".into(),
            )),
        }
    }
    /// Follows symbolic links and reports whether the target is a directory.
    pub async fn is_dir(&self, path: &str) -> Result<bool, SftpError> {
        validate_path(path)?;
        match self.request(Request::IsDirectory(path.into())).await? {
            Response::IsDirectory(is_dir) => Ok(is_dir),
            _ => Err(SftpError::Remote(
                "unexpected response to stat request".into(),
            )),
        }
    }
    pub async fn mkdir(&self, path: &str) -> Result<(), SftpError> {
        validate_target(path)?;
        self.request(Request::Mkdir(path.into())).await.map(|_| ())
    }
    /// SFTP v3 RENAME refuses an existing destination. Do not replace this with
    /// the OpenSSH POSIX rename extension, which deliberately overwrites files.
    pub async fn rename(&self, old: &str, new: &str) -> Result<(), SftpError> {
        validate_target(old)?;
        validate_target(new)?;
        self.request(Request::Rename(old.into(), new.into()))
            .await
            .map(|_| ())
    }
    /// Removes one file/symlink or one empty directory, never recursively.
    pub async fn remove(&self, path: &str, is_dir: bool) -> Result<(), SftpError> {
        validate_target(path)?;
        self.request(Request::Remove(path.into(), is_dir))
            .await
            .map(|_| ())
    }

    async fn request(&self, request: Request) -> Result<Response, SftpError> {
        let permit = self
            .0
            .operations
            .clone()
            .try_acquire_owned()
            .map_err(|_| SftpError::Busy)?;
        if self.0.stop.is_cancelled() {
            return Err(SftpError::Disconnected);
        }
        let cancel = self.0.stop.child_token();
        // A dropped UI request cancels its worker, which still awaits cleanup.
        let _cancel_on_drop = cancel.clone().drop_guard();
        let inner = self.0.clone();
        let (send, receive) = oneshot::channel();
        super::runtime()
            .map_err(|e| SftpError::Remote(e.to_string()))?
            .spawn(async move {
                let _permit = permit;
                let result = async {
                    let mut connection = Connection::open(&inner, &cancel).await?;
                    let result = bounded(
                        &cancel,
                        OPERATION_TIMEOUT,
                        execute_request(&connection.raw, request),
                    )
                    .await;
                    connection.shutdown().await;
                    result
                }
                .await;
                let _ = send.send(result);
            });
        receive.await.map_err(|_| SftpError::Disconnected)?
    }

    pub fn upload(&self, local: PathBuf, remote: String) -> Result<SftpTransfer, SftpError> {
        validate_target(&remote)?;
        self.transfer(local, remote, true)
    }
    pub fn download(&self, remote: String, local: PathBuf) -> Result<SftpTransfer, SftpError> {
        validate_path(&remote)?;
        validate_local_target(&local)?;
        self.transfer(local, remote, false)
    }
    fn transfer(
        &self,
        local: PathBuf,
        remote: String,
        upload: bool,
    ) -> Result<SftpTransfer, SftpError> {
        self.start_transfer(local, remote, upload, None)
    }
    fn start_transfer(
        &self,
        local: PathBuf,
        remote: String,
        upload: bool,
        plan: Option<Arc<workflows::TransferPlan>>,
    ) -> Result<SftpTransfer, SftpError> {
        if self.0.stop.is_cancelled() {
            return Err(SftpError::Disconnected);
        }
        let permit = self
            .0
            .transfers
            .clone()
            .try_acquire_owned()
            .map_err(|_| SftpError::Busy)?;
        let operation = self
            .0
            .operations
            .clone()
            .try_acquire_owned()
            .map_err(|_| SftpError::Busy)?;
        let state = Arc::new(TransferState {
            download_location: OnceLock::new(),
            progress: Mutex::new(SftpTransferProgress {
                bytes_done: 0,
                total_bytes: None,
                state: SftpTransferState::Queued,
            }),
            cancel: self.0.stop.child_token(),
        });
        let transfer = SftpTransfer(state.clone(), plan.clone());
        let inner = self.0.clone();
        super::runtime()
            .map_err(|e| SftpError::Remote(e.to_string()))?
            .spawn(async move {
                let (_permit, _operation) = (permit, operation);
                state.set_status(SftpTransferState::Running);
                let result = async {
                    let mut connection = Connection::open(&inner, &state.cancel).await?;
                    let result = if let Some(plan) = &plan {
                        plan.run(&connection.raw, &inner, &state).await
                    } else if upload {
                        upload_file(&connection.raw, &inner.stop, &state, local, &remote)
                            .await
                            .map(|()| {
                                SftpTransferOutcome::single(
                                    remote.rsplit('/').next().unwrap_or_default().into(),
                                )
                            })
                    } else {
                        let name = local
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned();
                        download_file(&connection.raw, &state, &remote, local.clone())
                            .await
                            .map(|()| {
                                state
                                    .download_location
                                    .get_or_init(|| super::DownloadLocation::File(local));
                                SftpTransferOutcome::single(name)
                            })
                    };
                    connection.shutdown().await;
                    result
                }
                .await;
                let outcome = match result {
                    Ok(outcome) => SftpTransferState::Completed(outcome),
                    Err(SftpError::Cancelled) => SftpTransferState::Cancelled,
                    Err(error) => SftpTransferState::Failed(error.to_string()),
                };
                state.set_status(outcome);
            });
        Ok(transfer)
    }
}

impl TransferState {
    fn set_status(&self, status: SftpTransferState) {
        self.progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .state = status;
    }

    fn begin(&self, total: Option<u64>) {
        let mut progress = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        progress.bytes_done = 0;
        progress.total_bytes = total;
    }

    // Each file credits its resumed prefix once and then only newly confirmed bytes.
    fn advance(&self, bytes: u64) -> Result<(), SftpError> {
        if bytes == 0 {
            return Ok(());
        }
        let mut progress = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        progress.bytes_done = progress.bytes_done.checked_add(bytes).ok_or_else(|| {
            SftpError::Remote(crate::i18n::tr(i18n_key::CONNECTIONS_THE_FILE_IS_TOO_LARGE).into())
        })?;
        if progress
            .total_bytes
            .is_some_and(|total| progress.bytes_done > total)
        {
            progress.total_bytes = None;
        }
        Ok(())
    }

    fn finish_bytes(&self) {
        let mut progress = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        progress.total_bytes = Some(progress.bytes_done);
    }
}

async fn bounded<T, E: Into<SftpError>>(
    cancel: &CancellationToken,
    timeout: Duration,
    future: impl Future<Output = Result<T, E>>,
) -> Result<T, SftpError> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(SftpError::Cancelled),
        result = tokio::time::timeout(timeout, future) => result.map_err(|_| SftpError::Timeout)?.map_err(Into::into),
    }
}

struct Connection {
    raw: RawSftpSession,
    stop: CancellationToken,
    ended: Option<oneshot::Receiver<()>>,
}
impl Connection {
    async fn open(inner: &ClientInner, cancel: &CancellationToken) -> Result<Self, SftpError> {
        let (reply, receive) = oneshot::channel();
        inner
            .open
            .try_send(OpenRequest {
                reply,
                cancel: cancel.clone(),
            })
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => SftpError::Busy,
                mpsc::error::TrySendError::Closed(_) => SftpError::Disconnected,
            })?;
        let mut channel = bounded(cancel, REQUEST_TIMEOUT, async {
            receive.await.map_err(|_| SftpError::Disconnected)?
        })
        .await?;
        bounded(cancel, REQUEST_TIMEOUT, async {
            let channel = channel.0.as_mut().expect("opened SSH channel");
            channel
                .request_subsystem(true, "sftp")
                .await
                .map_err(|e| SftpError::Remote(e.to_string()))?;
            loop {
                match channel.wait().await {
                    Some(ChannelMsg::Success) => return Ok::<_, SftpError>(()),
                    Some(ChannelMsg::WindowAdjusted { .. }) => {}
                    _ => {
                        return Err(SftpError::Remote(
                            crate::i18n::tr(
                                i18n_key::CONNECTIONS_THE_SERVER_REFUSED_THE_SFTP_SUBSYSTEM,
                            )
                            .into(),
                        ));
                    }
                }
            }
        })
        .await?;
        let stop = inner.stop.child_token();
        let (ended, receive_ended) = oneshot::channel();
        let stream = TrackedStream {
            stream: channel.into_stream(),
            cancelled: Box::pin(stop.clone().cancelled_owned()),
            ended: Some(ended),
        };
        let raw = RawSftpSession::new_with_config(
            stream,
            Config {
                max_packet_len: 256 * 1024,
                max_write_packet_len: CHUNK as u32,
                request_timeout_secs: REQUEST_TIMEOUT.as_secs(),
                ..Config::default()
            },
        );
        let mut connection = Self {
            raw,
            stop,
            ended: Some(receive_ended),
        };
        match bounded(cancel, REQUEST_TIMEOUT, connection.raw.init()).await {
            Ok(version) if version.version == 3 => Ok(connection),
            result => {
                connection.shutdown().await;
                Err(result.err().unwrap_or_else(|| {
                    SftpError::Remote(
                        crate::i18n::tr(i18n_key::CONNECTIONS_THE_SERVER_DID_NOT_NEGOTIATE_SFTP_V3)
                            .into(),
                    )
                }))
            }
        }
    }
    async fn shutdown(&mut self) {
        let _ = self.raw.close_session();
        // Wake both library tasks even if the remote channel stops consuming.
        self.stop.cancel();
        if let Some(ended) = self.ended.take() {
            let _ = tokio::time::timeout(CLEANUP_TIMEOUT, ended).await;
        }
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

async fn list_directory(raw: &RawSftpSession, path: &str) -> Result<Vec<SftpEntry>, SftpError> {
    list_directory_sorted(raw, path, FileSort::default()).await
}

async fn list_directory_sorted(
    raw: &RawSftpSession,
    path: &str,
    sort: FileSort,
) -> Result<Vec<SftpEntry>, SftpError> {
    let handle = raw.opendir(path).await.map_err(lookup_error)?.handle;
    let result = read_directory(raw, &handle, path).await;
    // Release the handle on validation and READDIR errors too. A failed CLOSE
    // must not hide the original reason that the listing could not be read.
    let closed = raw.close(handle).await;
    let mut entries = result?;
    closed?;
    sort.sort_entries(&mut entries);
    Ok(entries)
}

async fn read_directory(
    raw: &RawSftpSession,
    handle: &SftpHandle,
    path: &str,
) -> Result<Vec<SftpEntry>, SftpError> {
    let mut entries = Vec::new();
    let mut bytes = 0usize;
    // One NAME and EOF fit in the first round trip. Don't speculate beyond
    // that pair until the directory has proved large enough.
    let mut pages = 0usize;
    loop {
        let window = pages.clamp(2, DIRECTORY_WINDOW);
        let mut reads: FuturesOrdered<_> =
            (0..window).map(|_| raw.readdir(handle.clone())).collect();
        // Consume in request order. Returning at EOF or an error drops later
        // reads before CLOSE. russh-sftp discards their replies by request ID.
        while let Some(reply) = reads.next().await {
            let page = match reply {
                Ok(page) => page,
                Err(ProtocolError::Status(status)) if status.status_code == StatusCode::Eof => {
                    return Ok(entries);
                }
                Err(error) => return Err(error.into()),
            };
            if page.files.is_empty() {
                return Err(SftpError::Remote(crate::i18n::tr(i18n_key::CONNECTIONS_THE_SERVER_RETURNED_AN_EMPTY_DIRECTORY_PAGE_WITHOUT_ENDING_THE).into()));
            }
            for entry in page.files {
                if entry.filename == "." || entry.filename == ".." {
                    continue;
                }
                let entry_path = join_remote(path, &entry.filename)?;
                bytes = bytes.saturating_add(entry.filename.len() + entry_path.len());
                if entries.len() == MAX_ENTRIES || bytes > MAX_LIST_BYTES {
                    return Err(SftpError::Remote(
                        crate::i18n::tr(
                            i18n_key::CONNECTIONS_THE_DIRECTORY_EXCEEDS_10_000_ENTRIES_OR_4_MIB_OF,
                        )
                        .into(),
                    ));
                }
                entries.push(SftpEntry {
                    name: entry.filename,
                    path: entry_path,
                    is_dir: entry.attrs.is_dir(),
                    is_symlink: entry.attrs.is_symlink(),
                    size: entry.attrs.size.unwrap_or(0),
                    modified: entry.attrs.mtime.map(u64::from),
                });
            }
        }
        pages += window;
    }
}

async fn execute_request(raw: &RawSftpSession, request: Request) -> Result<Response, SftpError> {
    match request {
        Request::Canonicalize(path) => {
            let response = raw.realpath(path).await.map_err(lookup_error)?;
            let path = response
                .files
                .into_iter()
                .next()
                .ok_or_else(|| {
                    SftpError::Remote(
                        crate::i18n::tr(i18n_key::CONNECTIONS_THE_SERVER_RETURNED_AN_EMPTY_PATH)
                            .into(),
                    )
                })?
                .filename;
            validate_path(&path)?;
            Ok(Response::Path(path))
        }
        Request::List(path, sort) => list_directory_sorted(raw, &path, sort)
            .await
            .map(Response::Entries),
        Request::IsDirectory(path) => {
            Ok(Response::IsDirectory(raw.stat(path).await?.attrs.is_dir()))
        }
        Request::Mkdir(path) => {
            raw.mkdir(path, FileAttributes::empty()).await?;
            Ok(Response::Done)
        }
        Request::Rename(old, new) => {
            ensure_absent(raw, &new).await?;
            raw.rename(old, new).await?;
            Ok(Response::Done)
        }
        Request::Remove(path, is_dir) => {
            // Always unlink a symlink, including a link to a directory.
            let metadata = raw.lstat(path.clone()).await?.attrs;
            if is_dir && !metadata.is_symlink() {
                raw.rmdir(path).await?;
            } else {
                raw.remove(path).await?;
            }
            Ok(Response::Done)
        }
    }
}

async fn ensure_absent(raw: &RawSftpSession, path: &str) -> Result<(), SftpError> {
    match raw.lstat(path).await {
        Err(ProtocolError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {
            Ok(())
        }
        Err(error) => Err(error.into()),
        Ok(_) => Err(SftpError::Remote(crate::trf!(
            i18n_key::CONNECTIONS_THE_DESTINATION_ALREADY_EXISTS_AND_WILL_NOT_BE_OVERWRITTEN_PATH,
            path = path
        ))),
    }
}

async fn upload_file(
    raw: &RawSftpSession,
    stop: &CancellationToken,
    state: &TransferState,
    local: PathBuf,
    remote: &str,
) -> Result<(), SftpError> {
    let (file, total) = bounded(&state.cancel, REQUEST_TIMEOUT, async {
        tokio::task::spawn_blocking(move || {
            let file = open_regular_file(&local)?;
            let total = file.metadata()?.len();
            Ok::<_, io::Error>((file, total))
        })
        .await
        .map_err(|e| SftpError::Remote(e.to_string()))?
        .map_err(SftpError::from)
    })
    .await?;
    let mut local = tokio::fs::File::from_std(file);
    state.begin(Some(total));
    bounded(&state.cancel, REQUEST_TIMEOUT, ensure_absent(raw, remote)).await?;
    let temporary = remote_temporary(remote)?;
    let mut created = false;
    let mut handle = None;
    if state.cancel.is_cancelled() {
        return Err(SftpError::Cancelled);
    }
    let result: Result<(), SftpError> = async {
        // Creation is allowed to finish before cancellation cleanup: otherwise a
        // late OPEN response could create a file after REMOVE has completed.
        let opened = bounded(
            stop,
            REQUEST_TIMEOUT,
            raw.open(
                temporary.clone(),
                OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                FileAttributes {
                    permissions: Some(0o600),
                    ..FileAttributes::empty()
                },
            ),
        )
        .await?;
        created = true;
        handle = Some(opened.handle.clone());
        let mut offset = 0u64;
        pipeline::upload(
            raw,
            &opened.handle,
            &mut local,
            state,
            pipeline::WINDOW,
            &mut offset,
        )
        .await?;
        state.finish_bytes();
        bounded(stop, REQUEST_TIMEOUT, raw.close(opened.handle)).await?;
        handle = None;
        bounded(&state.cancel, REQUEST_TIMEOUT, ensure_absent(raw, remote)).await?;
        // Once the commit request is issued, wait for its acknowledgement even
        // if the user cancels. Never claim cancellation after a successful rename.
        bounded(stop, REQUEST_TIMEOUT, raw.rename(temporary.clone(), remote)).await?;
        Ok(())
    }
    .await;
    if let Err(error) = result {
        if let Some(handle) = handle {
            let _ = bounded(stop, CLEANUP_TIMEOUT, raw.close(handle)).await;
        }
        if created {
            match bounded(stop, CLEANUP_TIMEOUT, raw.remove(temporary.clone())).await {
                Ok(_) => {}
                Err(cleanup) => {
                    return Err(SftpError::Remote(crate::trf!(
                        i18n_key::CONNECTIONS_ERROR_TEMPORARY_FILE_CLEANUP_WAS_NOT_CONFIRMED_TEMPORARY_CLEANUP_CHECK,
                        error = error.to_string(),
                        temporary = temporary,
                        cleanup = cleanup.to_string(),
                        remote = remote
                    )));
                }
            }
        } else {
            return Err(SftpError::Remote(crate::trf!(
                i18n_key::CONNECTIONS_ERROR_TEMPORARY_FILE_CREATION_WAS_NOT_CONFIRMED_CHECK_TEMPORARY,
                error = error.to_string(),
                temporary = temporary
            )));
        }
        return Err(error);
    }
    Ok(())
}

async fn download_file(
    raw: &RawSftpSession,
    state: &TransferState,
    remote: &str,
    local: PathBuf,
) -> Result<(), SftpError> {
    let opened = bounded(
        &state.cancel,
        REQUEST_TIMEOUT,
        raw.open(remote, OpenFlags::READ, FileAttributes::empty()),
    )
    .await?
    .handle;
    let attrs = bounded(&state.cancel, REQUEST_TIMEOUT, raw.fstat(opened.clone()))
        .await?
        .attrs;
    if attrs.is_dir() {
        return Err(SftpError::Remote(
            crate::i18n::tr(i18n_key::CONNECTIONS_A_DIRECTORY_CANNOT_BE_DOWNLOADED_AS_A_FILE)
                .into(),
        ));
    }
    if attrs
        .permissions
        .is_some_and(|mode| mode & 0o170000 != 0 && mode & 0o170000 != 0o100000)
    {
        return Err(SftpError::Remote(
            crate::i18n::tr(i18n_key::SFTP_ONLY_REGULAR_FILES_CAN_BE_DOWNLOADED).into(),
        ));
    }
    state.begin(attrs.size);
    let target = local.clone();
    let temporary = bounded(&state.cancel, REQUEST_TIMEOUT, async {
        tokio::task::spawn_blocking(move || create_download_temp(&target))
            .await
            .map_err(|e| SftpError::Remote(e.to_string()))?
            .map_err(SftpError::from)
    })
    .await?;
    let mut output = tokio::fs::File::from_std(temporary.as_file().try_clone()?);
    let result = receive_file(raw, state, &opened, &mut output, attrs.size).await;
    if let Err(error) = result {
        // A cancelled tokio file write can still be finishing in its blocking
        // worker. Drain it before removing the temporary file, including Windows.
        let _ = tokio::time::timeout(CLEANUP_TIMEOUT, output.flush()).await;
        drop(output);
        let path = temporary.path().to_owned();
        if let Err(cleanup) = temporary.close() {
            return Err(SftpError::Remote(crate::trf!(
                i18n_key::CONNECTIONS_ERROR_LOCAL_TEMPORARY_FILE_CLEANUP_FAILED_PATH_CLEANUP,
                error = error.to_string(),
                path = path.display().to_string(),
                cleanup = cleanup.to_string()
            )));
        }
        return Err(error);
    }
    drop(output);
    if state.cancel.is_cancelled() {
        let path = temporary.path().to_owned();
        return match temporary.close() {
            Ok(()) => Err(SftpError::Cancelled),
            Err(error) => Err(SftpError::Remote(crate::trf!(
                i18n_key::CONNECTIONS_OPERATION_CANCELLED_LOCAL_TEMPORARY_FILE_CLEANUP_FAILED_PATH_ERROR,
                path = path.display().to_string(),
                error = error.to_string()
            ))),
        };
    }
    // Commit is not cancelled mid-flight: persist_noclobber may already have
    // published the file. Its result is the authoritative completion result.
    tokio::task::spawn_blocking(move || match temporary.persist_noclobber(local) {
        Ok(_) => Ok(()),
        Err(error) => {
            let original = error.error;
            let temporary = error.file;
            let path = temporary.path().to_owned();
            temporary.close().map_err(|cleanup| {
                SftpError::Remote(crate::trf!(
                    i18n_key::CONNECTIONS_ERROR_LOCAL_TEMPORARY_FILE_CLEANUP_FAILED_PATH_CLEANUP,
                    error = original.to_string(),
                    path = path.display().to_string(),
                    cleanup = cleanup.to_string()
                ))
            })?;
            Err(SftpError::Local(original))
        }
    })
    .await
    .map_err(|e| SftpError::Remote(e.to_string()))??;
    Ok(())
}

async fn receive_file(
    raw: &RawSftpSession,
    state: &TransferState,
    opened: &SftpHandle,
    output: &mut tokio::fs::File,
    size: Option<u64>,
) -> Result<(), SftpError> {
    let mut offset = 0u64;
    pipeline::download(
        raw,
        opened,
        output,
        state,
        pipeline::WINDOW,
        &mut offset,
        size,
    )
    .await?;
    state.finish_bytes();
    bounded(&state.cancel, REQUEST_TIMEOUT, raw.close(opened)).await?;
    bounded(&state.cancel, REQUEST_TIMEOUT, output.sync_all()).await?;
    Ok(())
}

fn open_regular_file(path: &Path) -> io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            crate::i18n::tr(i18n_key::CONNECTIONS_ONLY_REGULAR_FILES_CAN_BE_UPLOADED),
        ));
    }
    Ok(file)
}
fn create_download_temp(target: &Path) -> io::Result<tempfile::NamedTempFile> {
    // symlink_metadata also detects dangling links. Persist performs the final
    // atomic no-overwrite check, so a target created during transfer is safe.
    match std::fs::symlink_metadata(target) {
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                crate::i18n::tr(
                    i18n_key::CONNECTIONS_THE_DOWNLOAD_DESTINATION_ALREADY_EXISTS_AND_WILL_NOT_BE_OVERWRITTEN,
                ),
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    tempfile::Builder::new()
        .prefix(".rustterm-download-")
        .suffix(".part")
        .tempfile_in(
            target
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new(".")),
        )
}
fn validate_path(path: &str) -> Result<(), SftpError> {
    if path.is_empty() || path.len() > MAX_PATH_BYTES || path.contains('\0') {
        return Err(SftpError::InvalidPath(
            crate::i18n::tr(i18n_key::CONNECTIONS_THE_PATH_IS_EMPTY_CONTAINS_NUL_OR_EXCEEDS_16_KIB)
                .into(),
        ));
    }
    Ok(())
}
fn validate_name(name: &str) -> Result<(), SftpError> {
    validate_path(name)?;
    if name == "." || name == ".." || name.contains('/') {
        return Err(SftpError::InvalidPath(
            crate::i18n::tr(
                i18n_key::CONNECTIONS_A_DIRECTORY_ENTRY_CONTAINS_A_PATH_SEPARATOR_OR_A_SPECIAL,
            )
            .into(),
        ));
    }
    Ok(())
}
fn validate_target(path: &str) -> Result<(), SftpError> {
    validate_path(path)?;
    validate_name(path.rsplit('/').next().unwrap_or_default())
}
fn validate_local_target(path: &Path) -> Result<(), SftpError> {
    if path.file_name().is_none() {
        return Err(SftpError::InvalidPath(
            crate::i18n::tr(i18n_key::CONNECTIONS_CHOOSE_A_COMPLETE_LOCAL_FILENAME).into(),
        ));
    }
    Ok(())
}
fn join_remote(directory: &str, name: &str) -> Result<String, SftpError> {
    validate_name(name)?;
    let joined = format!("{}/{name}", directory.trim_end_matches('/'));
    validate_path(&joined)?;
    Ok(joined)
}
fn remote_parent(target: &str) -> &str {
    target
        .rsplit_once('/')
        .map(|(directory, _)| directory)
        .unwrap_or(".")
}
fn remote_temporary(target: &str) -> Result<String, SftpError> {
    validate_target(target)?;
    join_remote(
        remote_parent(target),
        &format!(".rustterm-upload-{}.part", uuid::Uuid::new_v4()),
    )
}

/// The library owns two internal tasks. Cancellation wakes blocked reads/writes;
/// the completion receiver observes both halves releasing the underlying stream.
struct TrackedStream<S> {
    stream: S,
    cancelled: Pin<Box<dyn Future<Output = ()> + Send>>,
    ended: Option<oneshot::Sender<()>>,
}
impl<S> Drop for TrackedStream<S> {
    fn drop(&mut self) {
        if let Some(ended) = self.ended.take() {
            let _ = ended.send(());
        }
    }
}
impl<S: AsyncRead + Unpin> AsyncRead for TrackedStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.cancelled.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into()));
        }
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}
impl<S: AsyncWrite + Unpin> AsyncWrite for TrackedStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.cancelled.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into()));
        }
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.cancelled.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into()));
        }
        Pin::new(&mut self.stream).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.cancelled.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into()));
        }
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[test]
    fn numbered_names_keep_distinct_spellings_and_compare_long_runs_without_overflow() {
        let names = [
            "报告2-1",
            "报告2-01",
            "报告2-10",
            "报告99999999999999999999",
            "报告100000000000000000000",
        ];
        assert!(names.map(FileNameKey).is_sorted());
        assert!(FileNameKey("log2") < FileNameKey("log02"));
        assert_ne!(
            FileNameKey("LOG2").cmp(&FileNameKey("log2")),
            Ordering::Equal
        );
    }

    // SFTP handles are opaque and need not be UTF-8, even for text paths.
    fn test_handle(path: &str) -> SftpHandle {
        [b"\xff\0".as_slice(), path.as_bytes()].concat().into()
    }

    fn handle_path(handle: SftpHandle) -> String {
        String::from_utf8(handle.as_bytes().strip_prefix(b"\xff\0").unwrap().to_vec()).unwrap()
    }

    #[test]
    fn remote_names_follow_posix_path_rules() {
        for name in ["", ".", "..", "../secret", "/root", "a/b", "\0"] {
            assert!(join_remote("/home/test", name).is_err(), "{name:?}");
        }
        for name in ["backup:2026", "a\\b", "C:report", "..\\report"] {
            assert_eq!(
                join_remote("/home/test", name).unwrap(),
                format!("/home/test/{name}")
            );
            assert!(validate_target(&format!("/home/test/{name}")).is_ok());
        }
        assert_eq!(join_remote("/", "文件.txt").unwrap(), "/文件.txt");
        assert_eq!(join_remote("relative", "file").unwrap(), "relative/file");
    }

    async fn listing_with_replies(
        mut respond: impl FnMut(russh_sftp::protocol::Packet) -> Vec<russh_sftp::protocol::Packet>,
    ) -> Result<Vec<SftpEntry>, SftpError> {
        use russh_sftp::protocol::{File, Handle, Name, Packet, Version};
        use tokio_util::bytes::Bytes;

        let (stream, mut peer) = tokio::io::duplex(4096);
        let raw = RawSftpSession::new(stream);
        let client = async {
            raw.init().await.unwrap();
            let result = list_directory(&raw, "/dir").await;
            // Late READDIR replies must not affect the next operation.
            assert_eq!(
                raw.realpath(".").await.unwrap().files[0]
                    .filename
                    .as_bytes(),
                b"/dir"
            );
            raw.close_session().unwrap();
            result
        };
        let server = async {
            let mut closed = false;
            while let Ok(length) = peer.read_u32().await {
                let mut packet = vec![0; length as usize];
                peer.read_exact(&mut packet).await.unwrap();
                let responses = match Packet::try_from(&mut Bytes::from(packet)).unwrap() {
                    Packet::Init(_) => vec![Packet::Version(Version::new())],
                    Packet::OpenDir(p) => vec![Packet::Handle(Handle {
                        id: p.id,
                        handle: test_handle("dir"),
                    })],
                    Packet::RealPath(p) if closed => vec![Packet::Name(Name {
                        id: p.id,
                        files: vec![File::dummy("/dir")],
                    })],
                    request => {
                        closed = matches!(request, Packet::Close(_));
                        respond(request)
                    }
                };
                for response in responses {
                    peer.write_all(&Bytes::try_from(response).unwrap())
                        .await
                        .unwrap();
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(server, client).1
        })
        .await
        .expect("directory listing blocked on a speculative READDIR")
    }

    #[tokio::test]
    async fn directory_read_ahead_preserves_pages_and_errors_before_an_early_eof_reply() {
        use russh_sftp::protocol::{File, Name, Packet};
        for fail in [false, true] {
            let mut first = None;
            let mut sent_eof = false;
            let result = listing_with_replies(|request| match request {
                Packet::ReadDir(p) if first.is_none() && !sent_eof => {
                    first = Some(p.id);
                    vec![]
                }
                Packet::ReadDir(p) if !sent_eof => {
                    sent_eof = true;
                    let id = first.take().unwrap();
                    let page = if fail {
                        Packet::error(id, StatusCode::PermissionDenied)
                    } else {
                        Packet::Name(Name {
                            id,
                            files: vec![File::dummy("report")],
                        })
                    };
                    vec![Packet::error(p.id, StatusCode::Eof), page]
                }
                Packet::Close(p) if sent_eof => vec![Packet::Status(ok_status(p.id))],
                other => panic!("unexpected request {other:?}"),
            })
            .await;
            if fail {
                assert!(
                    matches!(result, Err(SftpError::Remote(message)) if message.starts_with(&StatusCode::PermissionDenied.to_string()))
                );
            } else {
                assert_eq!(result.unwrap()[0].path, "/dir/report");
            }
        }
    }

    #[tokio::test]
    async fn directory_close_does_not_wait_for_reads_past_eof_or_failure() {
        use russh_sftp::protocol::{File, Name, Packet};
        for (pages, status) in [
            (0, StatusCode::Eof),
            (0, StatusCode::PermissionDenied),
            (2, StatusCode::Eof),
        ] {
            let mut reads = 0;
            let mut late = None;
            let result = listing_with_replies(|request| match request {
                Packet::ReadDir(p) => {
                    reads += 1;
                    if reads <= pages {
                        vec![Packet::Name(Name {
                            id: p.id,
                            files: vec![File::dummy(format!("entry{reads}"))],
                        })]
                    } else if reads == pages + 1 {
                        vec![Packet::error(p.id, status)]
                    } else {
                        assert!(
                            late.replace(p.id).is_none(),
                            "small listing issued redundant reads"
                        );
                        vec![]
                    }
                }
                Packet::Close(p) => {
                    let mut replies = Vec::new();
                    if let Some(id) = late {
                        replies.push(Packet::error(id, StatusCode::Eof));
                    }
                    replies.push(Packet::Status(ok_status(p.id)));
                    replies
                }
                other => panic!("unexpected request {other:?}"),
            })
            .await;
            if status == StatusCode::Eof {
                assert_eq!(result.unwrap().len(), pages);
            } else {
                assert!(
                    matches!(result, Err(SftpError::Remote(message)) if message.starts_with(&status.to_string()))
                );
            }
        }
    }

    #[tokio::test]
    async fn directory_handles_close_after_listing_errors_without_hiding_the_cause() {
        use russh_sftp::protocol::{File, Handle, Name, Status};

        struct ListingServer(Arc<Mutex<Vec<String>>>);
        impl russh_sftp::server::Handler for ListingServer {
            type Error = StatusCode;

            fn unimplemented(&self) -> Self::Error {
                StatusCode::OpUnsupported
            }

            async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
                match path.as_str() {
                    "/gone" => return Err(StatusCode::NoSuchFile),
                    "/private" => return Err(StatusCode::PermissionDenied),
                    _ => {}
                }
                Ok(Handle {
                    id,
                    handle: test_handle(&path),
                })
            }

            async fn readdir(&mut self, id: u32, path: SftpHandle) -> Result<Name, Self::Error> {
                let path = handle_path(path);
                let files = match path.as_str() {
                    "/read-failure" => return Err(StatusCode::PermissionDenied),
                    "/lost-handle" => return Err(StatusCode::NoSuchFile),
                    "/empty-page" => Vec::new(),
                    "/invalid-name" => vec![File::dummy("../outside")],
                    _ => return Err(StatusCode::Eof),
                };
                Ok(Name { id, files })
            }

            async fn close(&mut self, id: u32, handle: SftpHandle) -> Result<Status, Self::Error> {
                let handle = handle_path(handle);
                let fail = matches!(handle.as_str(), "/read-failure" | "/close-failure");
                self.0.lock().unwrap().push(handle);
                if fail {
                    Err(StatusCode::Failure)
                } else {
                    Ok(ok_status(id))
                }
            }
        }

        let closed = Arc::new(Mutex::new(Vec::new()));
        let (client_stream, server_stream) = tokio::io::duplex(4096);
        let server = tokio::spawn(russh_sftp::server::run(
            server_stream,
            ListingServer(closed.clone()),
        ));
        let raw = RawSftpSession::new(client_stream);
        tokio::time::timeout(Duration::from_secs(2), async {
            raw.init().await.unwrap();
            assert!(matches!(list_directory(&raw, "/gone").await, Err(SftpError::MissingPath(_))));
            assert!(matches!(list_directory(&raw, "/private").await, Err(SftpError::Remote(_))));
            assert!(matches!(list_directory(&raw, "/lost-handle").await, Err(SftpError::Remote(_))));
            assert!(list_directory(&raw, "/empty-directory").await.unwrap().is_empty());
            let error = list_directory(&raw, "/read-failure").await.unwrap_err();
            assert!(matches!(error, SftpError::Remote(message) if message.starts_with(&StatusCode::PermissionDenied.to_string())));
            assert!(list_directory(&raw, "/empty-page").await.is_err());
            assert!(matches!(list_directory(&raw, "/invalid-name").await, Err(SftpError::InvalidPath(_))));
            let error = list_directory(&raw, "/close-failure").await.unwrap_err();
            assert!(matches!(error, SftpError::Remote(message) if message.starts_with(&StatusCode::Failure.to_string())));
            assert_eq!(
                *closed.lock().unwrap(),
                ["/lost-handle", "/empty-directory", "/read-failure", "/empty-page", "/invalid-name", "/close-failure"]
            );
            raw.close_session().unwrap();
            server.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn listing_accepts_colons_and_backslashes_in_remote_names() {
        let remote = Arc::new(MemoryRemote::default());
        for name in ["normal", "backup:2026", "a\\b"] {
            remote
                .directories
                .lock()
                .unwrap()
                .insert(format!("/home/test/{name}"));
        }
        let (client_stream, server_stream) = tokio::io::duplex(4096);
        let server = tokio::spawn(russh_sftp::server::run(
            server_stream,
            TestSftp {
                remote,
                listed: false,
            },
        ));
        let client = RawSftpSession::new(client_stream);
        tokio::time::timeout(Duration::from_secs(2), async {
            client.init().await.unwrap();
            let Response::Entries(entries) = execute_request(
                &client,
                Request::List("/home/test".into(), FileSort::default()),
            )
            .await
            .unwrap() else {
                panic!("expected a directory listing");
            };
            assert_eq!(
                entries
                    .iter()
                    .map(|entry| entry.name.as_str())
                    .collect::<Vec<_>>(),
                ["a\\b", "backup:2026", "normal"]
            );
            for entry in entries {
                assert_eq!(entry.path, format!("/home/test/{}", entry.name));
                assert!(entry.is_dir);
            }
            client.close_session().unwrap();
            server.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn symlink_targets_are_resolved_on_demand_without_changing_link_operations() {
        use std::sync::atomic::Ordering;

        let remote = Arc::new(MemoryRemote::default());
        remote
            .directories
            .lock()
            .unwrap()
            .insert("/home/test/target-dir".into());
        remote
            .files
            .lock()
            .unwrap()
            .insert("/home/test/target-file".into(), b"original".to_vec());
        for (name, target) in [
            ("dir-link", "target-dir"),
            ("file-link", "target-file"),
            ("dangling", "missing"),
        ] {
            remote
                .links
                .lock()
                .unwrap()
                .insert(format!("/home/test/{name}"), format!("/home/test/{target}"));
        }
        let (client_stream, server_stream) = tokio::io::duplex(4096);
        let server = tokio::spawn(russh_sftp::server::run(
            server_stream,
            TestSftp {
                remote: remote.clone(),
                listed: false,
            },
        ));
        let client = RawSftpSession::new(client_stream);
        tokio::time::timeout(Duration::from_secs(2), async {
            client.init().await.unwrap();
            let Response::Entries(entries) = execute_request(
                &client,
                Request::List("/home/test".into(), FileSort::default()),
            )
            .await
            .unwrap() else {
                panic!("expected a directory listing");
            };
            for name in ["dir-link", "file-link", "dangling"] {
                let entry = entries.iter().find(|entry| entry.name == name).unwrap();
                assert!(entry.is_symlink);
                assert!(!entry.is_dir);
                assert_eq!(entry.path, format!("/home/test/{name}"));
            }
            assert_eq!(remote.stats.load(Ordering::Relaxed), 0);
            assert!(matches!(
                execute_request(&client, Request::IsDirectory("/home/test/dir-link".into()))
                    .await
                    .unwrap(),
                Response::IsDirectory(true)
            ));
            assert!(matches!(
                execute_request(&client, Request::IsDirectory("/home/test/file-link".into()))
                    .await
                    .unwrap(),
                Response::IsDirectory(false)
            ));
            assert!(matches!(
                execute_request(&client, Request::IsDirectory("/home/test/dangling".into())).await,
                Err(SftpError::Remote(_))
            ));
            assert_eq!(remote.stats.load(Ordering::Relaxed), 3);
            execute_request(
                &client,
                Request::Rename(
                    "/home/test/dir-link".into(),
                    "/home/test/renamed-link".into(),
                ),
            )
            .await
            .unwrap();
            assert_eq!(
                remote.links.lock().unwrap().get("/home/test/renamed-link"),
                Some(&"/home/test/target-dir".to_owned())
            );
            execute_request(
                &client,
                Request::Remove("/home/test/renamed-link".into(), true),
            )
            .await
            .unwrap();
            execute_request(
                &client,
                Request::Remove("/home/test/dangling".into(), false),
            )
            .await
            .unwrap();
            assert!(
                remote
                    .directories
                    .lock()
                    .unwrap()
                    .contains("/home/test/target-dir")
            );
            assert_eq!(
                remote.files.lock().unwrap().get("/home/test/target-file"),
                Some(&b"original".to_vec())
            );
            assert!(
                !remote
                    .links
                    .lock()
                    .unwrap()
                    .contains_key("/home/test/renamed-link")
            );
            assert!(
                !remote
                    .links
                    .lock()
                    .unwrap()
                    .contains_key("/home/test/dangling")
            );
            client.close_session().unwrap();
            server.await.unwrap();
        })
        .await
        .unwrap();
    }
    #[test]
    fn download_commit_never_overwrites_and_cleans_temporary() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("result");
        let temporary = create_download_temp(&target).unwrap();
        let temporary_path = temporary.path().to_owned();
        std::fs::write(&target, b"existing").unwrap();
        let error = temporary.persist_noclobber(&target).unwrap_err();
        drop(error);
        assert_eq!(std::fs::read(&target).unwrap(), b"existing");
        assert!(!temporary_path.exists());
        assert!(create_download_temp(&target).is_err());
    }

    fn running_transfer() -> TransferState {
        TransferState {
            download_location: OnceLock::new(),
            progress: Mutex::new(SftpTransferProgress {
                bytes_done: 0,
                total_bytes: None,
                state: SftpTransferState::Running,
            }),
            cancel: CancellationToken::new(),
        }
    }

    async fn next_collision(state: &TransferState) -> SftpConflict {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let SftpTransferState::Conflict(conflict) = &state.progress.lock().unwrap().state
                    && conflict.is_pending()
                {
                    return conflict.clone();
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("expected an unanswered conflict")
    }

    #[tokio::test]
    async fn collision_choices_are_limited_to_similar_destinations_and_cancel_cleanly() {
        let item = |path: &'static str| conflicts::ConflictItem {
            path: path.into(),
            size: None,
            modified: None,
        };
        let collision = |kind, name| conflicts::Collision {
            kind,
            incoming: item("source"),
            existing: item(name),
        };
        let policy = SftpConflictPolicy::ask();
        let state = running_transfer();
        let (decision, _) = tokio::join!(
            policy.resolve(collision(SftpConflictKind::File, "notes.txt"), &state),
            async {
                let conflict = next_collision(&state).await;
                assert!(!conflict.answer(SftpDecision::Merge, false));
                assert!(conflict.answer(SftpDecision::Skip, true));
                assert!(!conflict.answer(SftpDecision::Replace, true));
            }
        );
        assert_eq!(decision.unwrap(), SftpDecision::Skip);
        let folder = policy.resolve(collision(SftpConflictKind::Directory, "logs"), &state);
        tokio::select! {
            biased;
            _ = folder => panic!("skipping files must not discard a complete directory"),
            prompt = next_collision(&state) => {
                assert_eq!(prompt.kind, SftpConflictKind::Directory);
                assert!(!prompt.answer(SftpDecision::Replace, true));
            }
        }
        let state = running_transfer();
        let next = SftpConflictPolicy::ask();
        let (result, pending) = tokio::join!(
            bounded(
                &state.cancel,
                Duration::from_secs(3),
                next.resolve(collision(SftpConflictKind::Incompatible, "link"), &state)
            ),
            async {
                let pending = next_collision(&state).await;
                assert!(!pending.answer(SftpDecision::Replace, true));
                state.cancel.cancel();
                pending
            }
        );
        assert!(matches!(result, Err(SftpError::Cancelled)));
        assert!(!pending.answer(SftpDecision::KeepBoth, false));
    }

    async fn transfer_session(
        remote: Arc<MemoryRemote>,
    ) -> (RawSftpSession, tokio::task::JoinHandle<()>) {
        let (stream, peer) = tokio::io::duplex(8192);
        let server = tokio::spawn(russh_sftp::server::run(
            peer,
            TestSftp {
                remote,
                listed: false,
            },
        ));
        let raw = RawSftpSession::new(stream);
        raw.init().await.unwrap();
        (raw, server)
    }

    #[tokio::test]
    async fn directory_transfer_inspects_and_writes_siblings_before_the_first_reply() {
        use russh_sftp::protocol::{Handle, Packet, Version};
        use tokio_util::bytes::Bytes;

        let (stream, mut peer) = tokio::io::duplex(8192);
        let raw = RawSftpSession::new(stream);
        let dir = tempfile::tempdir().unwrap();
        for name in ["one", "two"] {
            std::fs::write(dir.path().join(name), b"sample").unwrap();
        }
        let plan = workflows::TransferPlan::new(
            dir.path().to_owned(),
            "/docs".into(),
            true,
            SftpConflictPolicy::ask(),
        );
        let transfer = async {
            let (client, _requests) = SftpClient::new(CancellationToken::new());
            let state = running_transfer();
            raw.init().await.unwrap();
            let done = plan.run(&raw, &client.0, &state).await.unwrap();
            assert_eq!(done.counts(), (2, 0));
            assert_eq!(state.progress.lock().unwrap().bytes_done, 12);
            raw.close_session().unwrap();
        };
        let server = async {
            let mut held = None;
            let mut children = Vec::new();
            let mut writes = Vec::new();
            let mut published = Vec::new();
            while let Ok(size) = peer.read_u32().await {
                let mut message = vec![0; size as usize];
                peer.read_exact(&mut message).await.unwrap();
                let reply = match Packet::try_from(&mut Bytes::from(message)).unwrap() {
                    Packet::Init(_) => Packet::Version(Version::new()),
                    Packet::Lstat(p) => {
                        if p.path.as_bytes() != b"/docs" && children.len() < 2 {
                            children.push(p.path.as_bytes().to_vec());
                            if children.len() == 1 {
                                held = Some(Packet::error(p.id, StatusCode::NoSuchFile));
                                continue;
                            }
                        }
                        Packet::error(p.id, StatusCode::NoSuchFile)
                    }
                    Packet::MkDir(p) => Packet::Status(ok_status(p.id)),
                    Packet::Open(p) => Packet::Handle(Handle {
                        id: p.id,
                        handle: test_handle(std::str::from_utf8(p.filename.as_bytes()).unwrap()),
                    }),
                    Packet::Write(p) => {
                        assert_eq!(p.data, b"sample");
                        writes.push(handle_path(p.handle));
                        if writes.len() == 1 {
                            held = Some(Packet::Status(ok_status(p.id)));
                            continue;
                        }
                        Packet::Status(ok_status(p.id))
                    }
                    Packet::Close(p) => Packet::Status(ok_status(p.id)),
                    Packet::Rename(p) => {
                        published.push(p.newpath.as_bytes().to_vec());
                        Packet::Status(ok_status(p.id))
                    }
                    other => panic!("unexpected request {other:?}"),
                };
                peer.write_all(&Bytes::try_from(reply).unwrap())
                    .await
                    .unwrap();
                if (children.len() == 2 && writes.is_empty() || writes.len() == 2)
                    && let Some(first) = held.take()
                {
                    peer.write_all(&Bytes::try_from(first).unwrap())
                        .await
                        .unwrap();
                }
            }
            children.sort();
            published.sort();
            assert_eq!(children, [b"/docs/one".to_vec(), b"/docs/two".to_vec()]);
            assert_eq!(published, children);
            assert_eq!(writes.len(), 2);
            assert_ne!(writes[0], writes[1]);
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(transfer, server)
        })
        .await
        .expect("expected sibling requests while the first reply was withheld");
    }

    #[tokio::test]
    async fn small_sibling_failures_preserve_completed_files_for_retry() {
        for upload in [false, true] {
            let remote = Arc::new(MemoryRemote::default());
            let (raw, server) = transfer_session(remote.clone()).await;
            let (client, _requests) = SftpClient::new(CancellationToken::new());
            let dir = tempfile::tempdir().unwrap();
            let local = dir.path().join("docs");
            if upload {
                std::fs::create_dir(&local).unwrap();
                *remote.fail_write_offset.lock().unwrap() = Some(0);
            } else {
                remote.directories.lock().unwrap().insert("/docs".into());
                *remote.fail_read_offset.lock().unwrap() = Some(0);
            }
            for i in 0..5 {
                if upload {
                    std::fs::write(local.join(i.to_string()), [i; 6]).unwrap();
                } else {
                    remote
                        .files
                        .lock()
                        .unwrap()
                        .insert(format!("/docs/{i}"), vec![i; 6]);
                }
            }
            let plan = workflows::TransferPlan::new(
                local.clone(),
                "/docs".into(),
                upload,
                SftpConflictPolicy::Rename,
            );
            let interrupted = running_transfer();
            assert!(plan.run(&raw, &client.0, &interrupted).await.is_err());
            // Drain the four active siblings, but never start a new batch on error.
            assert_eq!(interrupted.progress.lock().unwrap().bytes_done, 18);
            let retry = running_transfer();
            assert_eq!(
                plan.run(&raw, &client.0, &retry).await.unwrap().counts(),
                (5, 0)
            );
            let progress = retry.progress.into_inner().unwrap();
            assert_eq!((progress.bytes_done, progress.total_bytes), (30, Some(30)));
            for i in 0..5 {
                assert_eq!(std::fs::read(local.join(i.to_string())).unwrap(), [i; 6]);
                assert_eq!(remote.files.lock().unwrap()[&format!("/docs/{i}")], [i; 6]);
            }
            assert_eq!(std::fs::read_dir(&local).unwrap().count(), 5);
            assert_eq!(remote.files.lock().unwrap().len(), 5);
            raw.close_session().unwrap();
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn cancelled_sibling_writes_keep_only_resumable_temporaries() {
        let remote = Arc::new(MemoryRemote::default());
        let (raw, server) = transfer_session(remote.clone()).await;
        let (client, _requests) = SftpClient::new(CancellationToken::new());
        let dir = tempfile::tempdir().unwrap();
        for name in ["a", "b", "c"] {
            std::fs::write(dir.path().join(name), name).unwrap();
        }
        let plan = workflows::TransferPlan::new(
            dir.path().to_owned(),
            "/docs".into(),
            true,
            SftpConflictPolicy::Rename,
        );
        remote
            .pause_write
            .store(true, std::sync::atomic::Ordering::Release);
        let state = running_transfer();
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(plan.run(&raw, &client.0, &state), async {
                remote.write_started.notified().await;
                state.cancel.cancel();
                remote.resume_write.notify_one();
            })
        })
        .await
        .unwrap();
        assert!(matches!(result, Err(SftpError::Cancelled)));
        let paths = plan.cleanup_paths();
        assert!(!paths.is_empty());
        {
            let files = remote.files.lock().unwrap();
            assert_eq!(files.len(), paths.len());
            assert!(paths.iter().all(|path| files.contains_key(path)));
        }
        let retry = running_transfer();
        plan.run(&raw, &client.0, &retry).await.unwrap();
        assert_eq!(retry.progress.lock().unwrap().bytes_done, 3);
        {
            let files = remote.files.lock().unwrap();
            assert_eq!(files.len(), 3);
            for name in ["a", "b", "c"] {
                assert_eq!(files[&format!("/docs/{name}")], name.as_bytes());
            }
        }
        raw.close_session().unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn directory_manifest_rechecks_sibling_directories_after_conflict_prompts() {
        let remote = Arc::new(MemoryRemote::default());
        remote.directories.lock().unwrap().extend([
            "/docs".into(),
            "/docs/a".into(),
            "/docs/b".into(),
        ]);
        let (raw, server) = transfer_session(remote.clone()).await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("a")).unwrap();
        let plan = workflows::TransferPlan::new(
            dir.path().to_owned(),
            "/docs".into(),
            false,
            SftpConflictPolicy::ask(),
        );
        let state = running_transfer();
        let (result, ()) =
            tokio::join!(plan.prepare(&raw, &state, Duration::from_secs(5)), async {
                let root = next_collision(&state).await;
                assert!(root.answer(SftpDecision::Merge, false));
                let first = next_collision(&state).await;
                assert_eq!(first.incoming.path.as_ref(), "/docs/a");
                remote.directories.lock().unwrap().remove("/docs/b");
                remote
                    .links
                    .lock()
                    .unwrap()
                    .insert("/docs/b".into(), "/other".into());
                assert!(first.answer(SftpDecision::Merge, false));
            });
        assert!(matches!(result, Err(SftpError::Remote(_))));
        raw.close_session().unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn waiting_for_a_collision_decision_does_not_consume_the_scan_timeout() {
        let remote = Arc::new(MemoryRemote::default());
        remote
            .files
            .lock()
            .unwrap()
            .insert("/report.txt".into(), b"old".to_vec());
        let (raw, server) = transfer_session(remote).await;
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("report.txt");
        std::fs::write(&local, b"new").unwrap();
        let plan = workflows::TransferPlan::new(
            local,
            "/report.txt".into(),
            true,
            SftpConflictPolicy::ask(),
        );
        let state = running_transfer();
        let budget = Duration::from_millis(250);
        let (result, accepted) = tokio::join!(plan.prepare(&raw, &state, budget), async {
            let conflict = next_collision(&state).await;
            tokio::time::sleep(budget + Duration::from_millis(40)).await;
            conflict.answer(SftpDecision::KeepBoth, false)
        });
        assert!(
            accepted,
            "the file decision expired while waiting for the user"
        );
        assert!(result.is_ok());
        raw.close_session().unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn upload_approval_requires_a_regular_file_at_commit_time() {
        let remote = Arc::new(MemoryRemote::default());
        let (raw, server) = transfer_session(remote.clone()).await;
        let (client, _requests) = SftpClient::new(CancellationToken::new());
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("report.txt");
        std::fs::write(&source, b"new").unwrap();
        for path in ["/file", "/folder", "/link", "/unknown"] {
            remote
                .files
                .lock()
                .unwrap()
                .insert(path.into(), b"old".to_vec());
            let plan = workflows::TransferPlan::new(
                source.clone(),
                path.into(),
                true,
                SftpConflictPolicy::ask(),
            );
            let state = running_transfer();
            let (result, ()) = tokio::join!(plan.run(&raw, &client.0, &state), async {
                let prompt = next_collision(&state).await;
                assert_eq!(prompt.kind, SftpConflictKind::File);
                assert_eq!(prompt.incoming.path.as_ref(), source.to_string_lossy());
                assert_eq!(prompt.incoming.size, Some(3));
                assert!(prompt.incoming.modified.is_some());
                assert_eq!(prompt.existing.path.as_ref(), path);
                assert_eq!(prompt.existing.modified, Some(1));
                match path {
                    "/folder" => {
                        remote.files.lock().unwrap().remove(path);
                        remote.directories.lock().unwrap().insert(path.into());
                    }
                    "/link" => {
                        remote.files.lock().unwrap().remove(path);
                        remote
                            .links
                            .lock()
                            .unwrap()
                            .insert(path.into(), "/file".into());
                    }
                    "/unknown" => {
                        remote.omitted_modes.lock().unwrap().insert(path.into());
                    }
                    _ => {}
                }
                assert!(prompt.answer(SftpDecision::Replace, false));
            });
            assert_eq!(result.is_ok(), path == "/file", "{path}: {result:?}");
        }
        {
            let files = remote.files.lock().unwrap();
            assert_eq!(files["/file"], b"new");
            assert_eq!(files["/unknown"], b"old");
            assert!(!files.contains_key("/link") && !files.contains_key("/folder"));
        }
        raw.close_session().unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn interactive_downloads_require_file_consent_after_a_folder_merge() {
        let remote = Arc::new(MemoryRemote::default());
        remote.directories.lock().unwrap().insert("/docs".into());
        remote.files.lock().unwrap().extend([
            ("/docs/a.txt".into(), b"new a".to_vec()),
            ("/docs/b.txt".into(), b"new b".to_vec()),
        ]);
        let (raw, server) = transfer_session(remote).await;
        let (client, _requests) = SftpClient::new(CancellationToken::new());
        let dir = tempfile::tempdir().unwrap();
        for file in ["a.txt", "b.txt"] {
            std::fs::write(dir.path().join(file), b"old").unwrap();
        }
        let state = running_transfer();
        let plan = workflows::TransferPlan::new(
            dir.path().to_owned(),
            "/docs".into(),
            false,
            SftpConflictPolicy::ask(),
        );
        let outcome = tokio::time::timeout(Duration::from_secs(5), async {
            let (result, ()) = tokio::join!(plan.run(&raw, &client.0, &state), async {
                let folder = next_collision(&state).await;
                assert_eq!(folder.kind, SftpConflictKind::Directory);
                assert_eq!(folder.incoming.path.as_ref(), "/docs");
                assert_eq!(folder.incoming.modified, None);
                assert_eq!(folder.incoming.size, None);
                assert_eq!(folder.existing.size, None);
                assert!(folder.answer(SftpDecision::Merge, true));
                for _ in 0..2 {
                    let conflict = next_collision(&state).await;
                    assert_eq!(conflict.kind, SftpConflictKind::File);
                    let path = std::path::Path::new(conflict.existing.path.as_ref());
                    let name = path.file_name().unwrap().to_string_lossy();
                    assert_eq!(conflict.incoming.path.as_ref(), format!("/docs/{name}"));
                    assert_eq!(conflict.incoming.size, Some(5));
                    assert_eq!(conflict.incoming.modified, Some(1));
                    assert_eq!(conflict.existing.size, Some(3));
                    assert!(conflict.existing.modified.is_some());
                    assert_eq!(std::fs::read(path).unwrap(), b"old");
                    let action = if path.ends_with("a.txt") {
                        SftpDecision::Replace
                    } else {
                        SftpDecision::KeepBoth
                    };
                    assert!(conflict.answer(action, false));
                }
            });
            result.unwrap()
        })
        .await
        .unwrap();
        assert_eq!(outcome.counts(), (2, 0));
        assert!(plan.has_replacements());
        assert_eq!(std::fs::read(dir.path().join("a.txt")).unwrap(), b"new a");
        assert_eq!(std::fs::read(dir.path().join("b.txt")).unwrap(), b"old");
        assert_eq!(
            std::fs::read(dir.path().join("b (1).txt")).unwrap(),
            b"new b"
        );
        raw.close_session().unwrap();
        server.await.unwrap();
    }

    // Withhold the first reply until the next request arrives. A stop-and-wait
    // client cannot finish. A client consuming replies out of order corrupts data.
    async fn reordered_transfer(upload: bool) {
        use russh_sftp::protocol::{Attrs, Data, Handle, Packet, Version};
        use tokio_util::bytes::Bytes;

        let (stream, mut peer) = tokio::io::duplex(8192);
        let raw = RawSftpSession::new(stream);
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("sample");
        let bytes: Vec<_> = (0..CHUNK * 20 + 17).map(|i| (i % 251) as u8).collect();
        let state = running_transfer();
        let transfer = async {
            raw.init().await.unwrap();
            if upload {
                std::fs::write(&local, &bytes).unwrap();
                upload_file(
                    &raw,
                    &CancellationToken::new(),
                    &state,
                    local.clone(),
                    "/sample",
                )
                .await
                .unwrap();
            } else {
                download_file(&raw, &state, "/sample", local.clone())
                    .await
                    .unwrap();
                assert_eq!(std::fs::read(&local).unwrap(), bytes);
            }
            assert_eq!(
                state.progress.lock().unwrap().bytes_done,
                bytes.len() as u64
            );
            raw.close_session().unwrap();
        };
        let server = async {
            let mut held = None;
            let mut swapped = false;
            let mut written = Vec::new();
            while let Ok(length) = peer.read_u32().await {
                let mut packet = vec![0; length as usize];
                peer.read_exact(&mut packet).await.unwrap();
                let request = Packet::try_from(&mut Bytes::from(packet)).unwrap();
                let chunk = matches!(request, Packet::Read(_) | Packet::Write(_));
                let reply = match request {
                    Packet::Init(_) => Packet::Version(Version::new()),
                    Packet::Lstat(p) => Packet::error(p.id, StatusCode::NoSuchFile),
                    Packet::Open(p) => Packet::Handle(Handle {
                        id: p.id,
                        handle: test_handle("sample"),
                    }),
                    Packet::Fstat(p) => Packet::Attrs(Attrs {
                        id: p.id,
                        attrs: FileAttributes {
                            size: Some(bytes.len() as u64),
                            ..FileAttributes::empty()
                        },
                    }),
                    Packet::Write(p) => {
                        assert_eq!(p.offset as usize, written.len());
                        written.extend(p.data);
                        Packet::Status(ok_status(p.id))
                    }
                    Packet::Read(p) if p.offset < bytes.len() as u64 => {
                        // Force the client to repair a gap before consuming the next block.
                        let start = p.offset as usize;
                        let max = if start == 0 { 11 } else { p.len as usize };
                        Packet::Data(Data {
                            id: p.id,
                            data: bytes[start..bytes.len().min(start + max)].to_vec(),
                        })
                    }
                    Packet::Read(p) => Packet::error(p.id, StatusCode::Eof),
                    Packet::Close(p) => Packet::Status(ok_status(p.id)),
                    Packet::Rename(p) => Packet::Status(ok_status(p.id)),
                    other => panic!("unexpected request {other:?}"),
                };
                let encoded = Bytes::try_from(reply).unwrap();
                if chunk && !swapped && held.is_none() {
                    held = Some(encoded);
                    continue;
                }
                peer.write_all(&encoded).await.unwrap();
                if let Some(first) = held.take() {
                    assert_eq!(state.progress.lock().unwrap().bytes_done, 0);
                    peer.write_all(&first).await.unwrap();
                    swapped = true;
                }
            }
            assert!(swapped);
            if upload {
                assert_eq!(written, bytes);
            }
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(server, transfer)
        })
        .await
        .expect("expected a second chunk before the first reply");
    }

    #[tokio::test]
    async fn pipelined_download_repairs_short_reads_and_orders_data() {
        reordered_transfer(false).await;
    }

    #[tokio::test]
    async fn pipelined_upload_waits_for_contiguous_acknowledgements() {
        reordered_transfer(true).await;
    }

    #[tokio::test]
    async fn pipelined_download_never_checkpoints_a_failed_local_write() {
        let remote = Arc::new(MemoryRemote::default());
        remote
            .files
            .lock()
            .unwrap()
            .insert("/sample".into(), vec![1; CHUNK * 2]);
        let (raw, server) = transfer_session(remote).await;
        let local = tempfile::NamedTempFile::new().unwrap();
        let mut output = tokio::fs::File::open(local.path()).await.unwrap();
        let state = running_transfer();
        let mut confirmed = 0;
        let result = pipeline::download(
            &raw,
            &test_handle("/sample"),
            &mut output,
            &state,
            pipeline::WINDOW,
            &mut confirmed,
            Some(CHUNK as u64 * 2),
        )
        .await;
        assert!(matches!(result, Err(SftpError::Local(_))));
        assert_eq!(confirmed, 0);
        assert_eq!(state.progress.lock().unwrap().bytes_done, 0);
        raw.close_session().unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn downloads_read_to_eof_despite_zero_or_stale_size_hints() {
        let remote = Arc::new(MemoryRemote::default());
        let (client_stream, server_stream) = tokio::io::duplex(4096);
        let server = tokio::spawn(russh_sftp::server::run(
            server_stream,
            TestSftp {
                remote: remote.clone(),
                listed: false,
            },
        ));
        let client = RawSftpSession::new(client_stream);
        let directory = tempfile::tempdir().unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            client.init().await.unwrap();
            for (index, (reported, length)) in [
                (0, CHUNK + 7),
                (3, CHUNK + 7),
                (CHUNK as u64 * 2, 7),
                (0, 0),
            ]
            .into_iter()
            .enumerate()
            {
                let path = format!("/home/test/source-{index}");
                let bytes: Vec<_> = (0..length).map(|offset| (offset % 251) as u8).collect();
                remote
                    .files
                    .lock()
                    .unwrap()
                    .insert(path.clone(), bytes.clone());
                remote
                    .reported_sizes
                    .lock()
                    .unwrap()
                    .insert(path.clone(), reported);
                let target = directory.path().join(format!("download-{index}"));
                let state = running_transfer();
                download_file(&client, &state, &path, target.clone())
                    .await
                    .unwrap();
                assert_eq!(std::fs::read(target).unwrap(), bytes);
                let progress = state.progress.lock().unwrap();
                assert_eq!(progress.bytes_done, length as u64);
                assert_eq!(progress.total_bytes, Some(length as u64));
            }
            client.close_session().unwrap();
            server.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn uploads_read_to_eof_when_sources_grow_after_metadata_capture() {
        use std::sync::atomic::Ordering;

        let remote = Arc::new(MemoryRemote::default());
        let (client_stream, server_stream) = tokio::io::duplex(4096);
        let server = tokio::spawn(russh_sftp::server::run(
            server_stream,
            TestSftp {
                remote: remote.clone(),
                listed: false,
            },
        ));
        let client = Arc::new(RawSftpSession::new(client_stream));
        let directory = tempfile::tempdir().unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            client.init().await.unwrap();
            for length in [0, CHUNK + 3] {
                let source = directory.path().join(format!("source-{length}"));
                let mut bytes = vec![b'a'; length];
                std::fs::write(&source, &bytes).unwrap();
                if length == 0 {
                    remote.pause_create.store(true, Ordering::Release);
                } else {
                    remote.pause_write.store(true, Ordering::Release);
                }
                let state = Arc::new(running_transfer());
                let upload_client = client.clone();
                let upload_state = state.clone();
                let upload_source = source.clone();
                let target = format!("/home/test/upload-{length}");
                let upload_target = target.clone();
                let task = tokio::spawn(async move {
                    upload_file(
                        &upload_client,
                        &CancellationToken::new(),
                        &upload_state,
                        upload_source,
                        &upload_target,
                    )
                    .await
                });
                if length == 0 {
                    remote.create_started.notified().await;
                } else {
                    remote.write_started.notified().await;
                }
                bytes.extend_from_slice(b"grown after the size hint");
                std::fs::write(&source, &bytes).unwrap();
                if length == 0 {
                    remote.resume_create.notify_one();
                } else {
                    remote.resume_write.notify_one();
                }
                task.await.unwrap().unwrap();
                assert_eq!(remote.files.lock().unwrap().get(&target), Some(&bytes));
                let progress = state.progress.lock().unwrap();
                assert_eq!(progress.bytes_done, bytes.len() as u64);
                assert_eq!(progress.total_bytes, Some(bytes.len() as u64));
            }
            assert!(
                !remote
                    .files
                    .lock()
                    .unwrap()
                    .keys()
                    .any(|path| path.contains(".rustterm-upload-"))
            );
            client.close_session().unwrap();
            server.await.unwrap();
        })
        .await
        .unwrap();
    }
    #[test]
    fn dropping_transfer_clone_does_not_cancel() {
        let transfer = SftpTransfer(
            Arc::new(TransferState {
                download_location: OnceLock::new(),
                progress: Mutex::new(SftpTransferProgress {
                    bytes_done: 0,
                    total_bytes: None,
                    state: SftpTransferState::Queued,
                }),
                cancel: CancellationToken::new(),
            }),
            None,
        );
        drop(transfer.clone());
        assert!(!transfer.0.cancel.is_cancelled());
        transfer.cancel();
        assert!(transfer.0.cancel.is_cancelled());
    }

    struct MemorySshClient;

    impl client::Handler for MemorySshClient {
        type Error = russh::Error;

        async fn check_server_key(
            &mut self,
            _: &russh::keys::PublicKeyOrCertificate,
        ) -> Result<bool, Self::Error> {
            Ok(true)
        }
    }

    async fn memory_ssh_connection(
        remote: Arc<MemoryRemote>,
    ) -> (
        client::Handle<MemorySshClient>,
        tokio::task::JoinHandle<Result<(), russh::Error>>,
    ) {
        use russh::{
            keys::{Algorithm, PrivateKey},
            server,
        };
        let host = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        let config = crate::session::ssh::test_server_config(host);
        let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
        let handler = TestSsh {
            channels: Default::default(),
            remote,
        };
        let server = tokio::spawn(async move {
            server::run_stream(config, server_stream, handler)
                .await
                .unwrap()
                .await
        });
        let mut handle = client::connect_stream(
            Arc::new(client::Config::default()),
            client_stream,
            MemorySshClient,
        )
        .await
        .unwrap();
        assert!(
            handle
                .authenticate_password("test", "test")
                .await
                .unwrap()
                .success()
        );
        (handle, server)
    }

    #[tokio::test]
    async fn abandoned_open_replies_close_confirmed_ssh_channels() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let remote = Arc::new(MemoryRemote::default());
            let (handle, server) = memory_ssh_connection(remote.clone()).await;
            for abandoned in ["dropped", "cancelled", "already closed"] {
                let channel = OpenedChannel::new(handle.channel_open_session().await.unwrap());
                let (reply, receive) = oneshot::channel();
                let cancel = CancellationToken::new();
                let request = OpenRequest {
                    reply,
                    cancel: cancel.clone(),
                };
                if abandoned == "already closed" {
                    drop(receive);
                    assert!(request.reply.send(Ok(channel)).is_err());
                } else {
                    assert!(request.reply.send(Ok(channel)).is_ok());
                    if abandoned == "cancelled" {
                        cancel.cancel();
                        let result = bounded(&cancel, REQUEST_TIMEOUT, async {
                            receive.await.map_err(|_| SftpError::Disconnected)?
                        })
                        .await;
                        assert!(matches!(result, Err(SftpError::Cancelled)));
                    } else {
                        drop(receive);
                    }
                }
                remote.channel_closed.notified().await;
                assert!(!handle.is_closed());
            }
            handle
                .disconnect(russh::Disconnect::ByApplication, "", "")
                .await
                .unwrap();
            // russh reports a locally initiated client shutdown as Disconnect.
            assert!(matches!(handle.await, Err(russh::Error::Disconnect)));
            server.await.unwrap().unwrap();
        })
        .await
        .unwrap();
    }

    /// An actual SSH transport plus SFTP v3 packets, backed by a tiny in-memory
    /// filesystem. This checks the public executor bridge and shell isolation.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn authenticated_connection_supports_sftp_without_reauth_or_shell_interference() {
        use crate::session::{Command, Session, SessionState, SshAuth, SshOptions};
        use russh::{
            keys::{Algorithm, PrivateKey},
            server,
        };
        use std::sync::atomic::Ordering;

        let remote = Arc::new(MemoryRemote::default());
        let host = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let config = crate::session::ssh::test_server_config(host.clone());
        let server_remote = remote.clone();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let handler = TestSsh {
                channels: Default::default(),
                remote: server_remote,
            };
            let connection = server::run_stream(config, stream, handler).await.unwrap();
            let _ = connection.await;
        });
        let directory = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        let known_hosts = directory.path().join("hosts.toml");
        let public = host.public_key();
        crate::config::KnownHosts::trust_and_save(
            &known_hosts,
            "127.0.0.1",
            port,
            public.algorithm().as_ref(),
            &public.to_openssh().unwrap(),
        )
        .unwrap();
        let session = Session::spawn_ssh(
            SshOptions {
                host: "127.0.0.1".into(),
                port,
                username: "test".into(),
                auth: SshAuth::Password("test".into()),
                vpn: None,
                known_hosts_path: known_hosts,
                timeout_secs: 5,
                keepalive_secs: 0,
                keepalive_max: 2,
                shell_integration: false,
                production_protection: false,
                jump_hosts: Vec::new(),
                forwards: Vec::new(),
                auto_forward: Default::default(),
                forwarding_registry: None,
                authentication: None,
            },
            80,
            24,
            10,
        )
        .unwrap();
        wait_for(|| matches!(session.state(), SessionState::Connected)).await;
        let client = session.sftp().unwrap();
        // No Tokio reactor is entered on this caller's thread.
        let background_client = client.clone();
        let background = std::thread::spawn(move || {
            assert!(tokio::runtime::Handle::try_current().is_err());
            without_runtime(background_client.canonicalize("."))
        });
        let canonical = tokio::task::spawn_blocking(move || background.join().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(canonical, "/home/test");

        client.mkdir("/home/test/sub").await.unwrap();
        assert!(
            client
                .list_dir("/home/test")
                .await
                .unwrap()
                .iter()
                .any(|e| e.name == "sub" && e.is_dir)
        );
        let source = directory.path().join("source");
        let bytes: Vec<u8> = (0..(CHUNK * 2 + 7)).map(|n| (n % 251) as u8).collect();
        std::fs::write(&source, &bytes).unwrap();
        let upload = client
            .upload(source.clone(), "/home/test/sub/a".into())
            .unwrap();
        wait_transfer(&upload).await;
        assert_eq!(
            upload.progress().state,
            SftpTransferState::Completed(SftpTransferOutcome::single("a".into()))
        );
        assert_eq!(upload.progress().bytes_done, bytes.len() as u64);
        assert_eq!(
            remote.files.lock().unwrap().get("/home/test/sub/a"),
            Some(&bytes)
        );
        let duplicate = client
            .upload(source.clone(), "/home/test/sub/a".into())
            .unwrap();
        wait_transfer(&duplicate).await;
        assert!(matches!(
            duplicate.progress().state,
            SftpTransferState::Failed(_)
        ));
        let skipped = client
            .upload_tree(
                source.clone(),
                "/home/test/sub/a".into(),
                SftpConflictPolicy::Skip,
            )
            .unwrap();
        wait_transfer(&skipped).await;
        assert_eq!(
            skipped.progress().state,
            SftpTransferState::Completed(SftpTransferOutcome::Skipped)
        );
        assert!(
            client
                .rename("/home/test/sub/a", "/home/test/sub/a")
                .await
                .is_err()
        );
        client
            .rename("/home/test/sub/a", "/home/test/sub/b")
            .await
            .unwrap();

        let target = directory.path().join("download");
        let download = client
            .download("/home/test/sub/b".into(), target.clone())
            .unwrap();
        wait_transfer(&download).await;
        assert_eq!(
            download.progress().state,
            SftpTransferState::Completed(SftpTransferOutcome::single("download".into()))
        );
        assert_eq!(std::fs::read(&target).unwrap(), bytes);
        assert_eq!(
            download.download_location(),
            Some(&super::super::DownloadLocation::File(target.clone()))
        );
        let duplicate = client
            .download("/home/test/sub/b".into(), target.clone())
            .unwrap();
        wait_transfer(&duplicate).await;
        assert!(matches!(
            duplicate.progress().state,
            SftpTransferState::Failed(_)
        ));
        assert_eq!(std::fs::read(&target).unwrap(), bytes);

        std::fs::write(&target, "updated locally").unwrap();
        let uploaded = client
            .upload_tree(
                target,
                "/home/test/sub/b".into(),
                SftpConflictPolicy::Overwrite,
            )
            .unwrap();
        wait_transfer(&uploaded).await;
        assert!(matches!(
            uploaded.progress().state,
            SftpTransferState::Completed(_)
        ));
        assert_eq!(
            remote.files.lock().unwrap()["/home/test/sub/b"],
            b"updated locally"
        );

        remote.pause_write.store(true, Ordering::Release);
        let cancelled = client
            .upload(source, "/home/test/cancelled".into())
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), remote.write_started.notified())
            .await
            .unwrap();
        cancelled.cancel();
        remote.resume_write.notify_one();
        wait_transfer(&cancelled).await;
        assert_eq!(cancelled.progress().state, SftpTransferState::Cancelled);
        assert!(
            !remote
                .files
                .lock()
                .unwrap()
                .keys()
                .any(|p| p.contains(".rustterm-upload-") || p.ends_with("/cancelled"))
        );
        session
            .send(Command::Text("shell-still-works".into()))
            .unwrap();
        wait_for(|| remote.shell_input.lock().unwrap().as_slice() == b"shell-still-works").await;
        assert_eq!(remote.authentications.load(Ordering::Acquire), 1);
        assert!(matches!(session.state(), SessionState::Connected));
        assert!(client.remove("/home/test/sub", true).await.is_err());
        client.remove("/home/test/sub/b", false).await.unwrap();
        client.remove("/home/test/sub", true).await.unwrap();
        session.disconnect();
        wait_for(|| matches!(session.state(), SessionState::Disconnected { .. })).await;
        assert!(client.canonicalize(".").await.is_err());
        session.close();
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
    }

    async fn wait_for(mut condition: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !condition() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("SFTP test condition timed out");
    }
    async fn wait_transfer(transfer: &SftpTransfer) {
        wait_for(|| {
            !matches!(
                transfer.progress().state,
                SftpTransferState::Queued | SftpTransferState::Running
            )
        })
        .await;
    }
    fn without_runtime<F: Future>(future: F) -> F::Output {
        struct ThreadWaker(std::thread::Thread);
        impl std::task::Wake for ThreadWaker {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
            fn wake_by_ref(self: &Arc<Self>) {
                self.0.unpark();
            }
        }
        let waker = std::task::Waker::from(Arc::new(ThreadWaker(std::thread::current())));
        let mut context = Context::from_waker(&waker);
        let mut future = std::pin::pin!(future);
        loop {
            if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
                return value;
            }
            std::thread::park();
        }
    }
    #[cfg(windows)]
    #[tokio::test]
    async fn windows_directory_downloads_copy_valid_children_and_resolve_incompatible_subtrees_separately()
     {
        let remote = Arc::new(MemoryRemote::default());
        remote
            .directories
            .lock()
            .unwrap()
            .extend(["/logs".into(), "/logs/NUL".into()]);
        remote.files.lock().unwrap().extend([
            ("/logs/normal.txt".into(), b"normal".to_vec()),
            ("/logs/daily:report".into(), b"report".to_vec()),
            ("/logs/NUL/inner.txt".into(), b"inside".to_vec()),
        ]);
        let (client_stream, server_stream) = tokio::io::duplex(8192);
        let server = tokio::spawn(russh_sftp::server::run(
            server_stream,
            TestSftp {
                remote,
                listed: false,
            },
        ));
        let raw = RawSftpSession::new(client_stream);
        let (client, _requests) = SftpClient::new(CancellationToken::new());
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("logs");
        std::fs::create_dir(&original).unwrap();
        std::fs::write(original.join("normal.txt"), b"original").unwrap();
        let download = |local, remote| {
            workflows::TransferPlan::new(local, remote, false, SftpConflictPolicy::Rename)
        };
        raw.init().await.unwrap();
        let outcome = download(original.clone(), "/logs".into())
            .run(&raw, &client.0, &running_transfer())
            .await
            .unwrap();
        assert_eq!(outcome.counts(), (1, 0));
        assert_eq!(
            std::fs::read(original.join("normal.txt")).unwrap(),
            b"original"
        );
        let actual = dir.path().join("logs (1)");
        assert_eq!(std::fs::read(actual.join("normal.txt")).unwrap(), b"normal");
        let SftpTransferOutcome::Transferred { needs_names, .. } = outcome else {
            panic!("expected a directory download");
        };
        assert_eq!(needs_names.len(), 2);
        for (parent, entry) in needs_names.iter() {
            assert_eq!(parent, &actual);
            let (name, relative, bytes) = match entry.path.as_str() {
                "/logs/NUL" => ("archive", "archive/inner.txt", b"inside".as_slice()),
                "/logs/daily:report" => ("daily.txt", "daily.txt", b"report".as_slice()),
                other => panic!("unexpected pending name: {other}"),
            };
            let outcome = download(
                local_transfer_path(parent, name).unwrap(),
                entry.path.clone(),
            )
            .run(&raw, &client.0, &running_transfer())
            .await
            .unwrap();
            assert_eq!(outcome.counts(), (1, 0));
            assert_eq!(std::fs::read(actual.join(relative)).unwrap(), bytes);
        }
        raw.close_session().unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn abandoned_resumed_upload_cleans_up_on_the_transport_that_last_ran_it() {
        let remote = Arc::new(MemoryRemote::default());
        let (stream, server_stream) = tokio::io::duplex(8192);
        let server = tokio::spawn(russh_sftp::server::run(
            server_stream,
            TestSftp {
                remote: remote.clone(),
                listed: false,
            },
        ));
        let raw = RawSftpSession::new(stream);
        raw.init().await.unwrap();
        let (first, _old) = SftpClient::new(CancellationToken::new());
        let (second, mut requests) = SftpClient::new(CancellationToken::new());
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("data");
        std::fs::write(&source, vec![42; CHUNK * 2]).unwrap();
        let plan =
            workflows::TransferPlan::new(source, "/data".into(), true, SftpConflictPolicy::Rename);
        for client in [&first, &second] {
            *remote.fail_write_offset.lock().unwrap() = Some(CHUNK as u64);
            assert!(
                plan.run(&raw, &client.0, &running_transfer())
                    .await
                    .is_err()
            );
            assert_eq!(plan.cleanup_paths().len(), 1);
            first.0.stop.cancel();
        }
        drop(plan);
        let cleanup = tokio::time::timeout(Duration::from_secs(2), requests.recv())
            .await
            .expect("the latest SFTP transport should receive a cleanup request")
            .unwrap();
        let _ = cleanup.reply.send(Err(SftpError::Disconnected));
        raw.close_session().unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn recursive_transfers_resume_confirmed_offsets_and_preserve_conflicts() {
        let remote = Arc::new(MemoryRemote::default());
        let (client_stream, server_stream) = tokio::io::duplex(8192);
        let server = tokio::spawn(russh_sftp::server::run(
            server_stream,
            TestSftp {
                remote: remote.clone(),
                listed: false,
            },
        ));
        let raw = RawSftpSession::new(client_stream);
        let (client, _requests) = SftpClient::new(CancellationToken::new());
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source");
        std::fs::create_dir_all(source.join("nested")).unwrap();
        let contents = vec![0x7d; CHUNK * 2 + 17];
        std::fs::write(source.join("nested/data.bin"), &contents).unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            raw.init().await.unwrap();
            *remote.fail_write_offset.lock().unwrap() = Some(CHUNK as u64);
            let plan = workflows::TransferPlan::new(
                source,
                "/target".into(),
                true,
                SftpConflictPolicy::Rename,
            );
            assert!(!plan.has_resume_data());
            let interrupted = running_transfer();
            assert!(plan.run(&raw, &client.0, &interrupted).await.is_err());
            assert!(plan.has_resume_data());
            assert_eq!(
                interrupted.progress.lock().unwrap().bytes_done,
                CHUNK as u64
            );
            {
                // A later WRITE landed beyond the failed range. A retry
                // must not treat the remote file length as a checkpoint.
                let path = plan.cleanup_paths().pop().unwrap();
                let mut files = remote.files.lock().unwrap();
                let partial = files.get_mut(&path).unwrap();
                assert_eq!(partial.len(), contents.len());
                partial[CHUNK..2 * CHUNK].fill(0);
            }
            assert!(
                !remote
                    .files
                    .lock()
                    .unwrap()
                    .contains_key("/target/nested/data.bin")
            );
            plan.run(&raw, &client.0, &running_transfer())
                .await
                .unwrap();
            assert_eq!(
                remote.files.lock().unwrap()["/target/nested/data.bin"],
                contents
            );
            let destination = directory.path().join("download");
            let download = workflows::TransferPlan::new(
                destination.clone(),
                "/target".into(),
                false,
                SftpConflictPolicy::Rename,
            );
            *remote.fail_read_offset.lock().unwrap() = Some(CHUNK as u64);
            assert!(
                download
                    .run(&raw, &client.0, &running_transfer())
                    .await
                    .is_err()
            );
            assert!(download.has_resume_data());
            assert!(!destination.join("nested/data.bin").exists());
            // A different source must not be appended to a retained local partial.
            remote
                .files
                .lock()
                .unwrap()
                .get_mut("/target/nested/data.bin")
                .unwrap()
                .push(1);
            assert!(
                download
                    .run(&raw, &client.0, &running_transfer())
                    .await
                    .is_err()
            );
            remote
                .files
                .lock()
                .unwrap()
                .get_mut("/target/nested/data.bin")
                .unwrap()
                .pop();
            download
                .run(&raw, &client.0, &running_transfer())
                .await
                .unwrap();
            assert_eq!(
                std::fs::read(destination.join("nested/data.bin")).unwrap(),
                contents
            );
            let rename = workflows::TransferPlan::new(
                destination.clone(),
                "/target".into(),
                false,
                SftpConflictPolicy::Rename,
            );
            rename
                .run(&raw, &client.0, &running_transfer())
                .await
                .unwrap();
            assert_eq!(
                std::fs::read(directory.path().join("download (1)/nested/data.bin")).unwrap(),
                contents
            );
            std::fs::write(destination.join("nested/more.TAR.GZ"), b"new").unwrap();
            let partial = workflows::TransferPlan::new(
                destination.clone(),
                "/target".into(),
                true,
                SftpConflictPolicy::Skip,
            );
            *remote.fail_write_offset.lock().unwrap() = Some(0);
            assert!(
                partial
                    .run(&raw, &client.0, &running_transfer())
                    .await
                    .is_err()
            );
            for _ in 0..2 {
                assert_eq!(
                    partial
                        .run(&raw, &client.0, &running_transfer())
                        .await
                        .unwrap(),
                    SftpTransferOutcome::Transferred {
                        name: "target".into(),
                        files: 1,
                        skipped: 1,
                        needs_names: Default::default(),
                    }
                );
            }
            for upload in [true, false] {
                let copy = workflows::TransferPlan::new(
                    destination.join("nested/more.TAR.GZ"),
                    "/target/nested/more.TAR.GZ".into(),
                    upload,
                    SftpConflictPolicy::Rename,
                );
                let state = running_transfer();
                assert_eq!(
                    copy.run(&raw, &client.0, &state).await.unwrap(),
                    SftpTransferOutcome::Transferred {
                        name: "more (1).TAR.GZ".into(),
                        files: 1,
                        skipped: 0,
                        needs_names: Default::default(),
                    }
                );
                assert_eq!(
                    state.download_location.get().cloned(),
                    (!upload).then(|| crate::session::DownloadLocation::File(
                        destination.join("nested/more (1).TAR.GZ")
                    ))
                );
            }
            assert_eq!(
                remote.files.lock().unwrap()["/target/nested/more (1).TAR.GZ"],
                b"new"
            );
            assert_eq!(
                std::fs::read(destination.join("nested/more (1).TAR.GZ")).unwrap(),
                b"new"
            );
            std::fs::remove_file(destination.join("nested/more.TAR.GZ")).unwrap();
            let mixed_download = workflows::TransferPlan::new(
                destination.clone(),
                "/target".into(),
                false,
                SftpConflictPolicy::Skip,
            );
            let state = running_transfer();
            assert_eq!(
                mixed_download.run(&raw, &client.0, &state).await.unwrap(),
                SftpTransferOutcome::Transferred {
                    name: "download".into(),
                    files: 1,
                    skipped: 2,
                    needs_names: Default::default(),
                }
            );
            assert_eq!(
                state.download_location.get(),
                Some(&crate::session::DownloadLocation::Directory(
                    destination.clone()
                ))
            );
            assert_eq!(
                std::fs::read(destination.join("nested/more.TAR.GZ")).unwrap(),
                b"new"
            );
            raw.close_session().unwrap();
            server.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[derive(Default)]
    struct MemoryRemote {
        files: Mutex<std::collections::BTreeMap<String, Vec<u8>>>,
        omitted_modes: Mutex<std::collections::BTreeSet<String>>,
        reported_sizes: Mutex<std::collections::BTreeMap<String, u64>>,
        directories: Mutex<std::collections::BTreeSet<String>>,
        links: Mutex<std::collections::BTreeMap<String, String>>,
        stats: std::sync::atomic::AtomicUsize,
        authentications: std::sync::atomic::AtomicUsize,
        shell_input: Mutex<Vec<u8>>,
        pause_write: std::sync::atomic::AtomicBool,
        pause_create: std::sync::atomic::AtomicBool,
        fail_write_offset: Mutex<Option<u64>>,
        fail_read_offset: Mutex<Option<u64>>,
        create_started: tokio::sync::Notify,
        resume_create: tokio::sync::Notify,
        write_started: tokio::sync::Notify,
        resume_write: tokio::sync::Notify,
        channel_closed: tokio::sync::Notify,
    }
    struct TestSsh {
        channels: std::collections::HashMap<russh::ChannelId, Channel<russh::server::Msg>>,
        remote: Arc<MemoryRemote>,
    }
    impl russh::server::Handler for TestSsh {
        type Error = russh::Error;
        async fn auth_password(
            &mut self,
            user: &str,
            password: &str,
        ) -> Result<russh::server::Auth, Self::Error> {
            self.remote
                .authentications
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(if user == "test" && password == "test" {
                russh::server::Auth::Accept
            } else {
                russh::server::Auth::reject()
            })
        }
        async fn channel_open_session(
            &mut self,
            channel: Channel<russh::server::Msg>,
            reply: russh::server::ChannelOpenHandle,
            _: &mut russh::server::Session,
        ) -> Result<(), Self::Error> {
            self.channels.insert(channel.id(), channel);
            reply.accept().await;
            Ok(())
        }
        async fn channel_close(
            &mut self,
            channel: russh::ChannelId,
            _: &mut russh::server::Session,
        ) -> Result<(), Self::Error> {
            self.channels.remove(&channel);
            self.remote.channel_closed.notify_one();
            Ok(())
        }
        async fn pty_request(
            &mut self,
            channel: russh::ChannelId,
            _: &str,
            _: u32,
            _: u32,
            _: u32,
            _: u32,
            _: &[(russh::Pty, u32)],
            session: &mut russh::server::Session,
        ) -> Result<(), Self::Error> {
            session.channel_success(channel)
        }
        async fn shell_request(
            &mut self,
            channel: russh::ChannelId,
            session: &mut russh::server::Session,
        ) -> Result<(), Self::Error> {
            self.channels.remove(&channel);
            session.channel_success(channel)
        }
        async fn subsystem_request(
            &mut self,
            channel: russh::ChannelId,
            name: &str,
            session: &mut russh::server::Session,
        ) -> Result<(), Self::Error> {
            if name != "sftp" {
                return session.channel_failure(channel);
            }
            session.channel_success(channel)?;
            let stream = self.channels.remove(&channel).unwrap().into_stream();
            russh_sftp::server::run(
                stream,
                TestSftp {
                    remote: self.remote.clone(),
                    listed: false,
                },
            )
            .await;
            Ok(())
        }
        async fn data(
            &mut self,
            channel: russh::ChannelId,
            data: &[u8],
            session: &mut russh::server::Session,
        ) -> Result<(), Self::Error> {
            // SFTP data is consumed by the channel stream. Only the shell's
            // marker is observed here; never echo binary SFTP framing.
            if data == b"shell-still-works" {
                self.remote
                    .shell_input
                    .lock()
                    .unwrap()
                    .extend_from_slice(data);
                session.data(channel, data.to_vec())?;
            }
            Ok(())
        }
    }
    struct TestSftp {
        remote: Arc<MemoryRemote>,
        listed: bool,
    }
    fn ok_status(id: u32) -> russh_sftp::protocol::Status {
        russh_sftp::protocol::Status {
            id,
            status_code: StatusCode::Ok,
            error_message: String::new(),
            language_tag: String::new(),
        }
    }
    impl russh_sftp::server::Handler for TestSftp {
        type Error = StatusCode;
        fn unimplemented(&self) -> Self::Error {
            StatusCode::OpUnsupported
        }
        async fn realpath(
            &mut self,
            id: u32,
            _: String,
        ) -> Result<russh_sftp::protocol::Name, Self::Error> {
            Ok(russh_sftp::protocol::Name {
                id,
                files: vec![russh_sftp::protocol::File::dummy("/home/test")],
            })
        }
        async fn lstat(
            &mut self,
            id: u32,
            path: String,
        ) -> Result<russh_sftp::protocol::Attrs, Self::Error> {
            let attrs = if let Some(bytes) = self.remote.files.lock().unwrap().get(&path) {
                FileAttributes {
                    size: Some(bytes.len() as u64),
                    permissions: (!self.remote.omitted_modes.lock().unwrap().contains(&path))
                        .then_some(0o100600),
                    mtime: Some(1),
                    ..FileAttributes::empty()
                }
            } else if self.remote.directories.lock().unwrap().contains(&path) {
                FileAttributes {
                    permissions: Some(0o40700),
                    ..FileAttributes::empty()
                }
            } else if self.remote.links.lock().unwrap().contains_key(&path) {
                FileAttributes {
                    permissions: Some(0o120777),
                    ..FileAttributes::empty()
                }
            } else {
                return Err(StatusCode::NoSuchFile);
            };
            Ok(russh_sftp::protocol::Attrs { id, attrs })
        }
        async fn stat(
            &mut self,
            id: u32,
            path: String,
        ) -> Result<russh_sftp::protocol::Attrs, Self::Error> {
            self.remote
                .stats
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let target = self
                .remote
                .links
                .lock()
                .unwrap()
                .get(&path)
                .cloned()
                .unwrap_or(path);
            self.lstat(id, target).await
        }
        async fn fstat(
            &mut self,
            id: u32,
            handle: SftpHandle,
        ) -> Result<russh_sftp::protocol::Attrs, Self::Error> {
            let handle = handle_path(handle);
            let mut result = self.lstat(id, handle.clone()).await?;
            if let Some(size) = self.remote.reported_sizes.lock().unwrap().get(&handle) {
                result.attrs.size = Some(*size);
            }
            Ok(result)
        }
        async fn fsetstat(
            &mut self,
            id: u32,
            handle: SftpHandle,
            attrs: FileAttributes,
        ) -> Result<russh_sftp::protocol::Status, Self::Error> {
            let handle = handle_path(handle);
            if let Some(size) = attrs.size {
                self.remote
                    .files
                    .lock()
                    .unwrap()
                    .get_mut(&handle)
                    .ok_or(StatusCode::NoSuchFile)?
                    .truncate(size as usize);
            }
            Ok(ok_status(id))
        }
        async fn open(
            &mut self,
            id: u32,
            filename: String,
            flags: OpenFlags,
            _: FileAttributes,
        ) -> Result<russh_sftp::protocol::Handle, Self::Error> {
            if flags.contains(OpenFlags::CREATE)
                && self
                    .remote
                    .pause_create
                    .swap(false, std::sync::atomic::Ordering::AcqRel)
            {
                self.remote.create_started.notify_one();
                self.remote.resume_create.notified().await;
            }
            let mut files = self.remote.files.lock().unwrap();
            if flags.contains(OpenFlags::CREATE) {
                assert!(flags.contains(OpenFlags::EXCLUDE));
                if files.contains_key(&filename) {
                    return Err(StatusCode::Failure);
                }
                files.insert(filename.clone(), Vec::new());
            } else if !files.contains_key(&filename) {
                return Err(StatusCode::NoSuchFile);
            }
            Ok(russh_sftp::protocol::Handle {
                id,
                handle: test_handle(&filename),
            })
        }
        async fn close(
            &mut self,
            id: u32,
            handle: SftpHandle,
        ) -> Result<russh_sftp::protocol::Status, Self::Error> {
            handle_path(handle);
            Ok(ok_status(id))
        }
        async fn read(
            &mut self,
            id: u32,
            handle: SftpHandle,
            offset: u64,
            len: u32,
        ) -> Result<russh_sftp::protocol::Data, Self::Error> {
            let handle = handle_path(handle);
            let mut fail = self.remote.fail_read_offset.lock().unwrap();
            if *fail == Some(offset) {
                *fail = None;
                return Err(StatusCode::Failure);
            }
            drop(fail);
            let files = self.remote.files.lock().unwrap();
            let bytes = files.get(&handle).ok_or(StatusCode::NoSuchFile)?;
            let offset = offset as usize;
            if offset >= bytes.len() {
                return Err(StatusCode::Eof);
            }
            assert!(len as usize <= CHUNK);
            Ok(russh_sftp::protocol::Data {
                id,
                data: bytes[offset..bytes.len().min(offset + len as usize)].to_vec(),
            })
        }
        async fn write(
            &mut self,
            id: u32,
            handle: SftpHandle,
            offset: u64,
            data: Vec<u8>,
        ) -> Result<russh_sftp::protocol::Status, Self::Error> {
            let handle = handle_path(handle);
            if self
                .remote
                .pause_write
                .swap(false, std::sync::atomic::Ordering::AcqRel)
            {
                self.remote.write_started.notify_one();
                self.remote.resume_write.notified().await;
            }
            assert!(data.len() <= CHUNK);
            let mut files = self.remote.files.lock().unwrap();
            let bytes = files.get_mut(&handle).ok_or(StatusCode::NoSuchFile)?;
            assert_eq!(offset as usize, bytes.len());
            bytes.extend(data);
            let mut fail = self.remote.fail_write_offset.lock().unwrap();
            if *fail == Some(offset) {
                *fail = None;
                return Err(StatusCode::Failure);
            }
            Ok(ok_status(id))
        }
        async fn extended(
            &mut self,
            id: u32,
            request: String,
            data: Vec<u8>,
        ) -> Result<russh_sftp::protocol::Packet, Self::Error> {
            if request != "posix-rename@openssh.com" {
                return Err(StatusCode::OpUnsupported);
            }
            let mut fields = data.as_slice();
            let mut path = || {
                let length = u32::from_be_bytes(fields[..4].try_into().unwrap()) as usize;
                let value = std::str::from_utf8(&fields[4..4 + length])
                    .unwrap()
                    .to_owned();
                fields = &fields[4 + length..];
                value
            };
            let source = path();
            let target = path();
            let mut files = self.remote.files.lock().unwrap();
            let bytes = files.remove(&source).ok_or(StatusCode::NoSuchFile)?;
            files.insert(target, bytes);
            Ok(russh_sftp::protocol::Packet::Status(ok_status(id)))
        }
        async fn rename(
            &mut self,
            id: u32,
            old: String,
            new: String,
        ) -> Result<russh_sftp::protocol::Status, Self::Error> {
            let mut files = self.remote.files.lock().unwrap();
            let mut links = self.remote.links.lock().unwrap();
            if files.contains_key(&new)
                || links.contains_key(&new)
                || self.remote.directories.lock().unwrap().contains(&new)
            {
                return Err(StatusCode::Failure);
            }
            if let Some(target) = links.remove(&old) {
                links.insert(new, target);
                return Ok(ok_status(id));
            }
            let bytes = files.remove(&old).ok_or(StatusCode::NoSuchFile)?;
            files.insert(new, bytes);
            Ok(ok_status(id))
        }
        async fn remove(
            &mut self,
            id: u32,
            path: String,
        ) -> Result<russh_sftp::protocol::Status, Self::Error> {
            if self.remote.links.lock().unwrap().remove(&path).is_none() {
                self.remote
                    .files
                    .lock()
                    .unwrap()
                    .remove(&path)
                    .ok_or(StatusCode::NoSuchFile)?;
            }
            Ok(ok_status(id))
        }
        async fn mkdir(
            &mut self,
            id: u32,
            path: String,
            _: FileAttributes,
        ) -> Result<russh_sftp::protocol::Status, Self::Error> {
            if !self.remote.directories.lock().unwrap().insert(path) {
                return Err(StatusCode::Failure);
            }
            Ok(ok_status(id))
        }
        async fn rmdir(
            &mut self,
            id: u32,
            path: String,
        ) -> Result<russh_sftp::protocol::Status, Self::Error> {
            if self
                .remote
                .files
                .lock()
                .unwrap()
                .keys()
                .any(|p| p.starts_with(&format!("{path}/")))
            {
                return Err(StatusCode::Failure);
            }
            if !self.remote.directories.lock().unwrap().remove(&path) {
                return Err(StatusCode::NoSuchFile);
            }
            Ok(ok_status(id))
        }
        async fn opendir(
            &mut self,
            id: u32,
            path: String,
        ) -> Result<russh_sftp::protocol::Handle, Self::Error> {
            self.listed = false;
            Ok(russh_sftp::protocol::Handle {
                id,
                handle: test_handle(&path),
            })
        }
        async fn readdir(
            &mut self,
            id: u32,
            path: SftpHandle,
        ) -> Result<russh_sftp::protocol::Name, Self::Error> {
            let path = handle_path(path);
            if self.listed {
                return Err(StatusCode::Eof);
            }
            self.listed = true;
            let prefix = format!("{path}/");
            let mut files = vec![
                russh_sftp::protocol::File::dummy("."),
                russh_sftp::protocol::File::dummy(".."),
            ];
            for directory in self.remote.directories.lock().unwrap().iter() {
                if let Some(name) = directory.strip_prefix(&prefix)
                    && !name.contains('/')
                {
                    files.push(russh_sftp::protocol::File::new(
                        name,
                        FileAttributes {
                            permissions: Some(0o40700),
                            ..FileAttributes::empty()
                        },
                    ));
                }
            }
            for path in self.remote.links.lock().unwrap().keys() {
                if let Some(name) = path.strip_prefix(&prefix)
                    && !name.contains('/')
                {
                    files.push(russh_sftp::protocol::File::new(
                        name,
                        FileAttributes {
                            permissions: Some(0o120777),
                            ..FileAttributes::empty()
                        },
                    ));
                }
            }
            for (path, content) in self.remote.files.lock().unwrap().iter() {
                if let Some(name) = path.strip_prefix(&prefix)
                    && !name.contains('/')
                {
                    files.push(russh_sftp::protocol::File::new(
                        name,
                        FileAttributes {
                            permissions: Some(0o100600),
                            size: Some(content.len() as u64),
                            mtime: Some(1),
                            ..FileAttributes::empty()
                        },
                    ));
                }
            }
            Ok(russh_sftp::protocol::Name { id, files })
        }
    }
}
