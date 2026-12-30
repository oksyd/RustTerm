//! Single-owner terminal actors with bounded local PTY, SSH, and Telnet transports.
//! Hiding only suppresses snapshots; disconnecting freezes a readable archive;
//! closing releases the actor and its retained history.

use crate::network::{Prepared, Route};
use crate::session::state::LifecycleEvent;

use crate::i18n::messages as i18n_key;

mod actor;
mod budget;
mod protection;
pub use protection::{SessionProtection, ShellAction};
mod exec;
#[cfg(target_os = "linux")]
mod local;
#[cfg(windows)]
#[path = "local/windows.rs"]
mod local;
mod resources;
mod sftp;
mod ssh;
mod state;
pub(crate) mod telnet;
mod transport;
mod zmodem;

pub use crate::network::{FailureKind, VpnRoute};
pub use crate::terminal::SelectionKind;
pub use local::LocalOptions;
pub use resources::{
    DiskUsage, MemoryUsage, NetworkUsage, ResourceClient, ResourceError, ResourceSnapshot,
};
pub use sftp::{
    FileColumn, FileKey, FileNameKey, FileSort, SftpClient, SftpConflict, SftpConflictKind,
    SftpConflictPolicy, SftpDecision, SftpEntry, SftpError, SftpTransfer, SftpTransferOutcome,
    SftpTransferProgress, SftpTransferState, local_transfer_path, sftp_filename_parts,
};
pub use ssh::{
    DiscoveredService, DiscoveryStatus, ForwardController, ForwardRegistry, ForwardSettings,
    ForwardState, ForwardStatus, HostKeyChallenge, SshAuth, SshLatency, SshOptions,
};
pub(crate) use ssh::{SshRoute, connect_desktop_tunnel, connect_tunnel};
pub use telnet::TelnetOptions;
pub use zmodem::{
    Direction as ZmodemDirection, Progress as ZmodemProgress, Selection as ZmodemSelection,
    ZmodemPhase, ZmodemStatus,
};

use crate::terminal::{MAX_COLUMNS, MAX_ROWS, Snapshot, Terminal};
use anyhow::Result;
use state::Shared;
use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::SystemTime,
};
use tokio::{
    runtime::Runtime,
    sync::{mpsc, oneshot},
};
use unicode_segmentation::UnicodeSegmentation;

const COMMAND_CAPACITY: usize = 64;
pub const MAX_INPUT_BYTES: usize = 64 * 1024;

pub struct AuthenticationPrompt {
    pub label: String,
    pub echo: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthenticationService {
    Ssh,
    Pve,
}

pub struct AuthenticationChallenge {
    pub service: AuthenticationService,
    pub host: String,
    pub username: String,
    pub name: String,
    pub instructions: String,
    pub prompts: Vec<AuthenticationPrompt>,
    pub reply: oneshot::Sender<Vec<crate::config::Secret>>,
    pub cancelled: tokio_util::sync::CancellationToken,
}

/// A published local download that can be shown in the system file manager.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadLocation {
    File(std::path::PathBuf),
    Directory(std::path::PathBuf),
}

impl DownloadLocation {
    pub fn path(&self) -> &std::path::Path {
        match self {
            Self::File(path) | Self::Directory(path) => path,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostKeyFingerprint {
    pub algorithm: String,
    pub fingerprint: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionState {
    Connecting,
    WaitingHostKey {
        review_id: uuid::Uuid,
        previous: Vec<HostKeyFingerprint>,
        is_jump: bool,
        host: String,
        port: u16,
        algorithm: String,
        fingerprint: String,
    },
    WaitingAuthentication,
    Connected,
    Closing,
    Disconnected {
        exit_code: Option<u32>,
    },
    Failed {
        kind: FailureKind,
        message: String,
    },
}
impl SessionState {
    pub fn is_running(&self) -> bool {
        matches!(
            self,
            Self::Connecting
                | Self::WaitingHostKey { .. }
                | Self::WaitingAuthentication
                | Self::Connected
                | Self::Closing
        )
    }
}

/// May contain secrets typed into an interactive program. Keep out of debug logs.
pub enum Command {
    /// Committed text only. Control keys and pasted content have separate paths.
    Text(String),
    /// One printable, possibly composed, character typed with Alt.
    MetaText(String),
    Key {
        key: String,
        ctrl: bool,
        alt: bool,
        shift: bool,
    },
    Paste(String),
    /// Approval belongs to the session shown when the preview opened.
    ReviewedPaste {
        run: uuid::Uuid,
        text: String,
    },
    InsertCommandDraft {
        id: u64,
    },
    Mouse {
        button: u8,
        column: u16,
        row: u16,
        pressed: bool,
        motion: bool,
        shift: bool,
        alt: bool,
        ctrl: bool,
    },
    Resize {
        columns: u16,
        rows: u16,
    },
    Scroll(i32),
    ScrollFractional(f64),
    /// Scroll a mouse-unaware alternate-screen application, if it still owns the terminal.
    AlternateScroll(i32),
    /// Absolute viewport distance from the live terminal bottom, in rows.
    ScrollTo(usize),
    ScrollToBottom,
    NavigateCommand {
        previous: bool,
        failed_only: bool,
    },
    SelectCommandOutput {
        id: Option<u64>,
    },
    RevealCommand {
        id: u64,
    },
    ToggleCommandFold {
        id: u64,
    },
    RevealCommandBlock {
        id: u64,
    },
    SelectCommandBlock {
        id: u64,
    },
    BeginSelection {
        column: u16,
        row: u16,
        kind: SelectionKind,
    },
    BeginSelectionAt {
        position: crate::terminal::SelectionPoint,
        kind: SelectionKind,
        extend: bool,
    },
    UpdateSelectionAt(crate::terminal::SelectionPoint),
    DragSelection(crate::terminal::SelectionPointer),
    UpdateSelection {
        column: u16,
        row: u16,
    },
    ClearSelection,
    SelectAll,
    Search {
        query: String,
        case_sensitive: bool,
    },
    SearchScoped {
        query: String,
        case_sensitive: bool,
        scope: crate::terminal::SearchScope,
    },
    /// The search panel can change or clear its query without leaving the reading position.
    BeginSearchNavigation,
    FinishSearchNavigation {
        restore_position: bool,
    },
    CancelSearch,
    NextMatch {
        backwards: bool,
    },
    SelectSearchMatch {
        query_id: u64,
        index: usize,
    },
    SelectSearchMarker {
        query_id: u64,
        line_id: u64,
    },
    SetHighlight(bool),
    SetSelectionHighlight(bool),
    SetWordDelimiters(String),
    SetTheme(crate::config::Theme),
    SetHistoryBudget {
        lines: usize,
        bytes: usize,
    },
    Focus(bool),
    TrustHostKey {
        review_id: uuid::Uuid,
        accept: bool,
    },
}

impl Command {
    pub fn is_terminal_input(&self) -> bool {
        matches!(
            self,
            Self::Text(_)
                | Self::MetaText(_)
                | Self::Key { .. }
                | Self::Paste(_)
                | Self::ReviewedPaste { .. }
                | Self::InsertCommandDraft { .. }
                | Self::AlternateScroll(_)
                | Self::Mouse { .. }
        )
    }

    pub fn navigates_commands(&self) -> bool {
        matches!(
            self,
            Self::NavigateCommand { .. }
                | Self::RevealCommand { .. }
                | Self::RevealCommandBlock { .. }
        )
    }

    pub fn selects_text(&self) -> bool {
        matches!(
            self,
            Self::BeginSelection { .. }
                | Self::BeginSelectionAt { .. }
                | Self::UpdateSelectionAt(..)
                | Self::DragSelection(..)
                | Self::UpdateSelection { .. }
                | Self::SelectAll
                | Self::SelectCommandOutput { .. }
                | Self::SelectCommandBlock { .. }
        )
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SendError {
    #[error("{}", crate::i18n::tr(i18n_key::CONNECTIONS_PRODUCTION_BLOCKED))]
    Protected,
    #[error("{}", crate::i18n::tr(i18n_key::TERMINAL_PRODUCTION_PASTE_REVIEW))]
    PasteReviewRequired,
    #[error("{}", crate::i18n::tr(i18n_key::TERMINAL_INVALID_SHELL_ACTION))]
    InvalidShellAction,
    #[error("{}", crate::i18n::tr(i18n_key::TERMINAL_INVALID_TEXT_INPUT))]
    InvalidText,
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::CONNECTIONS_THE_SESSION_INPUT_QUEUE_IS_FULL_PLEASE_RETRY_LATER)
    )]
    Busy,
    #[error("{}", crate::i18n::tr(i18n_key::CONNECTIONS_THE_SESSION_IS_CLOSED))]
    Closed,
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::CONNECTIONS_THE_SESSION_IS_NOT_CONNECTED)
    )]
    NotConnected,
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::CONNECTIONS_A_SINGLE_INPUT_OR_QUERY_EXCEEDS_THE_64_KIB_LIMIT)
    )]
    TooLarge,
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::CONNECTIONS_TERMINAL_SIZE_MUST_BE_2_TO_500_COLUMNS_AND_1)
    )]
    InvalidSize,
    #[error("{}", crate::i18n::tr(i18n_key::SETTINGS_WORD_DELIMITERS_INVALID))]
    InvalidWordDelimiters,
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::CONNECTIONS_NO_HOST_KEY_IS_WAITING_FOR_CONFIRMATION)
    )]
    NoHostKeyPrompt,
    #[error(
        "{}",
        crate::i18n::tr(
            i18n_key::CONNECTIONS_FILE_TRANSFER_IS_USING_THE_TERMINAL_CHANNEL_FINISH_OR_CANCEL
        )
    )]
    TransferBusy,
    #[error(
        "{}",
        crate::i18n::tr(
            i18n_key::CONNECTIONS_THE_FILE_TRANSFER_REQUEST_HAS_ENDED_OR_WAS_ALREADY_HANDLED
        )
    )]
    NoTransfer,
}

/// Completion of one admitted resize in the terminal actor.
///
/// This confirms the core grid has been resized, not that a new snapshot has
/// been published or that the PTY/SSH peer has received the size change.
#[derive(Clone, Debug)]
pub struct ResizeReceipt(Arc<AtomicBool>);

impl ResizeReceipt {
    /// Remains false if the actor closes before processing this resize.
    pub fn is_complete(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

enum ActorCommand {
    User(Command),
    Shell(String),
    CopySelection {
        read: fn(&Terminal) -> Option<String>,
        reply: oneshot::Sender<Option<String>>,
    },
    CopyCommandBlock {
        id: u64,
        part: crate::terminal::BlockCopy,
        reply: oneshot::Sender<Option<String>>,
    },
    Resize {
        columns: u16,
        rows: u16,
        receipt: ResizeReceipt,
    },
    ZmodemStart {
        id: u64,
        selection: ZmodemSelection,
    },
    ZmodemCancel {
        id: u64,
    },
}

pub struct Session {
    commands: mpsc::Sender<ActorCommand>,
    shared: Arc<Shared>,
    protection: SessionProtection,
}
impl Session {
    fn create(
        columns: u16,
        rows: u16,
        history: usize,
    ) -> Result<(Self, Terminal, mpsc::Receiver<ActorCommand>)> {
        Self::create_with_protection(columns, rows, history, SessionProtection::Standard)
    }

    fn create_with_protection(
        columns: u16,
        rows: u16,
        history: usize,
        protection: SessionProtection,
    ) -> Result<(Self, Terminal, mpsc::Receiver<ActorCommand>)> {
        validate_size(columns, rows)?;
        let mut terminal = Terminal::new(columns, rows, history);
        terminal.set_command_output_cache(protection.cache_command_output(true));
        let shared = Shared::new(&terminal);
        budget::register(&shared);
        let (commands, receiver) = mpsc::channel(COMMAND_CAPACITY);
        Ok((
            Self {
                commands,
                shared,
                protection,
            },
            terminal,
            receiver,
        ))
    }
    pub fn spawn_local(
        options: LocalOptions,
        columns: u16,
        rows: u16,
        history: usize,
    ) -> Result<Self> {
        let runtime = runtime()?;
        let (handle, terminal, commands) = Self::create(columns, rows, history)?;
        runtime.spawn(local::run(
            options,
            terminal,
            columns,
            rows,
            commands,
            handle.shared.clone(),
        ));
        Ok(handle)
    }
    pub fn spawn_ssh(options: SshOptions, columns: u16, rows: u16, history: usize) -> Result<Self> {
        anyhow::ensure!(
            !options.host.trim().is_empty() && options.port > 0 && !options.username.is_empty(),
            crate::i18n::tr(i18n_key::CONNECTIONS_SSH_HOST_PORT_AND_USERNAME_ARE_REQUIRED)
        );
        let runtime = runtime()?;
        let (handle, terminal, commands) = Self::create_with_protection(
            columns,
            rows,
            history,
            options.production_protection.into(),
        )?;
        runtime.spawn(crate::connection_progress::Progress::inherit(ssh::run(
            options,
            terminal,
            columns,
            rows,
            commands,
            handle.shared.clone(),
        )));
        Ok(handle)
    }
    pub fn spawn_telnet(
        options: TelnetOptions,
        columns: u16,
        rows: u16,
        history: usize,
    ) -> Result<Self> {
        Self::spawn_telnet_with_ssh(options, None, columns, rows, history)
    }
    pub fn spawn_telnet_with_ssh(
        options: TelnetOptions,
        ssh: Option<SshOptions>,
        columns: u16,
        rows: u16,
        history: usize,
    ) -> Result<Self> {
        let route = ssh.map_or(Route::Direct, Route::Ssh);
        Self::spawn_telnet_routed(options, route, columns, rows, history)
    }
    pub fn spawn_telnet_profile(
        config: crate::config::TelnetConfig,
        ssh: Option<SshOptions>,
        columns: u16,
        rows: u16,
        history: usize,
    ) -> Result<Self> {
        let (config, route) = Prepared::resolve(config, ssh)
            .map_err(|_| anyhow::anyhow!(crate::i18n::tr(i18n_key::CONNECTIONS_INVALID_SSH_ROUTE)))?
            .into_parts();
        let options = TelnetOptions {
            host: config.host,
            port: config.port,
            timeout_secs: config.timeout_secs,
        };
        Self::spawn_telnet_routed(options, route, columns, rows, history)
    }
    fn spawn_telnet_routed(
        mut options: TelnetOptions,
        route: Route<SshOptions>,
        columns: u16,
        rows: u16,
        history: usize,
    ) -> Result<Self> {
        options.host = crate::config::known_hosts::normalize_host(&options.host)?;
        anyhow::ensure!(
            options.port > 0,
            crate::i18n::tr(i18n_key::CONNECTIONS_TELNET_PORT_IS_REQUIRED)
        );
        let runtime = runtime()?;
        let (handle, terminal, commands) = Self::create(columns, rows, history)?;
        handle.shared.local_echo.store(true, Ordering::Release);
        runtime.spawn(crate::connection_progress::Progress::inherit(telnet::run(
            options,
            route,
            terminal,
            columns,
            rows,
            commands,
            handle.shared.clone(),
        )));
        Ok(handle)
    }
    pub fn protection(&self) -> SessionProtection {
        self.protection
    }

    /// A preference for future completions, independent of input backpressure.
    pub fn set_command_output_cache(&self, enabled: bool) {
        self.shared.cache_command_output.store(
            self.protection.cache_command_output(enabled),
            Ordering::Release,
        );
    }

    pub fn send_shell_action(&self, action: ShellAction) -> std::result::Result<(), SendError> {
        if !self.protection.allows_enhancements() {
            return Err(SendError::Protected);
        }
        self.check_input()?;
        let command = action.command().ok_or(SendError::InvalidShellAction)?;
        if command.len() > MAX_INPUT_BYTES {
            return Err(SendError::TooLarge);
        }
        self.enqueue(ActorCommand::Shell(command))
    }

    /// Nonblocking admission. Errors mean that the command was not accepted.
    pub fn send(&self, command: Command) -> std::result::Result<(), SendError> {
        if self.shared.actor_stop.is_cancelled() {
            return Err(SendError::Closed);
        }
        if let Command::Resize { columns, rows } = command {
            return self.resize(columns, rows).map(|_| ());
        }
        if let Command::TrustHostKey { review_id, accept } = command {
            let (_, reply) = self
                .shared
                .trust
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take_if(|(pending, _)| *pending == review_id)
                .ok_or(SendError::NoHostKeyPrompt)?;
            return reply.send(accept).map_err(|_| SendError::NoHostKeyPrompt);
        }
        if command.is_terminal_input() || matches!(command, Command::Focus(_)) {
            self.check_input()?;
        }
        match &command {
            Command::SetWordDelimiters(text) if !crate::terminal::valid_word_delimiters(text) => {
                return Err(SendError::InvalidWordDelimiters);
            }
            Command::Text(text)
            | Command::MetaText(text)
            | Command::Paste(text)
            | Command::ReviewedPaste { text, .. }
            | Command::Key { key: text, .. }
            | Command::Search { query: text, .. }
            | Command::SearchScoped { query: text, .. }
                if text.len() > MAX_INPUT_BYTES =>
            {
                return Err(SendError::TooLarge);
            }
            Command::Text(text) | Command::MetaText(text) | Command::Key { key: text, .. }
                if text.chars().any(char::is_control) =>
            {
                return Err(SendError::InvalidText);
            }
            // Meta adds ESC on the wire. Never accept a whole escape sequence as one key.
            Command::MetaText(text) if text.graphemes(true).take(2).count() != 1 => {
                return Err(SendError::InvalidText);
            }
            Command::Paste(text) if self.protection.requires_paste_review(text) => {
                return Err(SendError::PasteReviewRequired);
            }
            Command::ReviewedPaste { run, .. } if *run != self.id() => {
                return Err(SendError::PasteReviewRequired);
            }
            _ => {}
        }
        self.enqueue(ActorCommand::User(command))
    }

    fn check_input(&self) -> std::result::Result<(), SendError> {
        if self.shared.io_stop.is_cancelled() || self.state() != SessionState::Connected {
            return Err(SendError::NotConnected);
        }
        if self.zmodem_status().is_some_and(|s| s.is_active()) {
            return Err(SendError::TransferBusy);
        }
        Ok(())
    }

    fn enqueue(&self, command: ActorCommand) -> std::result::Result<(), SendError> {
        let tracked = command.tracks_input();
        if tracked {
            self.shared
                .unacknowledged_inputs
                .fetch_add(1, Ordering::AcqRel);
        }
        let result = self.commands.try_send(command).map_err(map_send_error);
        if tracked && result.is_err() {
            self.shared.input_completed();
        }
        result
    }

    /// Nonblocking resize admission in the same FIFO as input and view commands.
    /// Errors mean the resize was not accepted; the receipt identifies only this
    /// invocation, including when another resize requests identical dimensions.
    pub fn resize(&self, columns: u16, rows: u16) -> std::result::Result<ResizeReceipt, SendError> {
        if self.shared.actor_stop.is_cancelled() {
            return Err(SendError::Closed);
        }
        validate_size(columns, rows)?;
        let receipt = ResizeReceipt(Arc::new(AtomicBool::new(false)));
        self.commands
            .try_send(ActorCommand::Resize {
                columns,
                rows,
                receipt: receipt.clone(),
            })
            .map_err(map_send_error)?;
        Ok(receipt)
    }

    /// Request a view of the actor's current grid without waiting for transport
    /// capacity. This samples state; use command receipts for FIFO barriers.
    pub fn request_snapshot(&self) -> bool {
        if self.shared.actor_stop.is_cancelled() {
            return false;
        }
        if self.shared.snapshot_pending.swap(true, Ordering::AcqRel) {
            return false;
        }
        self.shared.snapshot_notify.notify_one();
        true
    }
    /// The actor's latest search counts. No grid snapshot is needed for hidden runs.
    pub fn search_status(&self) -> Option<Arc<crate::terminal::SearchStatus>> {
        self.shared
            .search
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.shared.snapshot.borrow().clone()
    }
    /// Observe completed snapshots without polling. Publications coalesce to the
    /// newest frame and do not change the terminal's data revision.
    pub fn subscribe_snapshots(&self) -> tokio::sync::watch::Receiver<Arc<Snapshot>> {
        self.shared.snapshot.subscribe()
    }
    /// Observe the latest completed command, including while snapshots are hidden.
    /// The initial value is retained state, not a new completion event.
    pub fn subscribe_command_completions(
        &self,
    ) -> tokio::sync::watch::Receiver<Option<crate::terminal::ShellCommand>> {
        self.shared.command_completion.subscribe()
    }

    pub fn command_history(&self) -> Arc<[crate::terminal::ShellCommand]> {
        self.shared
            .command_history
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
    /// Latest directory reported by the shell, including while the view is hidden.
    pub fn current_directory(&self) -> Option<String> {
        self.shared
            .shell_state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .current_directory
            .clone()
    }
    /// Whether the live shell accepts a draft without executing it.
    pub fn can_insert_command(&self) -> bool {
        !self.shared.io_stop.is_cancelled()
            && !self.is_read_only()
            && self.state() == SessionState::Connected
            && self
                .shared
                .shell_state
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .can_insert_command
    }
    /// A docked command list can cover the terminal and suspend grid snapshots.
    pub fn alternate_screen(&self) -> bool {
        // Freezing an archive restores its main grid and keeps the last alternate frame separately.
        !self.is_read_only()
            && self
                .shared
                .shell_state
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .alternate_screen
    }

    pub fn id(&self) -> uuid::Uuid {
        self.shared.id
    }
    pub fn created_at(&self) -> SystemTime {
        self.shared.created_at
    }
    pub fn ended_at(&self) -> Option<SystemTime> {
        *self
            .shared
            .ended_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }
    pub fn final_alt_snapshot(&self) -> Option<Arc<Snapshot>> {
        self.shared
            .final_alternate
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    pub fn state(&self) -> SessionState {
        self.shared.current_state()
    }
    /// File operations share this session's authenticated SSH connection, but use
    /// independent channels so browsing and transfers do not consume shell bytes.
    pub fn forward_statuses(&self) -> Vec<ForwardStatus> {
        self.shared
            .forwarding
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|forwarding| forwarding.statuses())
            .unwrap_or_default()
    }
    pub fn forwarding(&self) -> Option<ForwardController> {
        self.shared
            .forwarding
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    pub fn set_forward_enabled(
        &self,
        index: usize,
        enabled: bool,
    ) -> std::result::Result<(), SendError> {
        if self.shared.io_stop.is_cancelled() {
            return Err(SendError::NotConnected);
        }
        self.shared
            .forwarding
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .ok_or(SendError::NotConnected)?
            .set_enabled(index, enabled)
    }
    pub fn sftp(&self) -> Option<SftpClient> {
        if self.shared.io_stop.is_cancelled() || self.state() != SessionState::Connected {
            return None;
        }
        self.shared
            .sftp
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|client| client.is_connected())
            .cloned()
    }
    pub fn resources(&self) -> Option<ResourceClient> {
        if self.shared.io_stop.is_cancelled() || self.state() != SessionState::Connected {
            return None;
        }
        self.shared
            .resources
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
    pub fn zmodem_status(&self) -> Option<ZmodemStatus> {
        self.shared
            .zmodem
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    pub fn accept_zmodem(
        &self,
        id: u64,
        selection: ZmodemSelection,
    ) -> std::result::Result<(), SendError> {
        if self.shared.io_stop.is_cancelled() {
            return Err(SendError::Closed);
        }
        if !self
            .zmodem_status()
            .is_some_and(|s| s.id == id && s.phase == ZmodemPhase::Waiting)
        {
            return Err(SendError::NoTransfer);
        }
        self.commands
            .try_send(ActorCommand::ZmodemStart { id, selection })
            .map_err(map_send_error)
    }
    pub fn cancel_zmodem(&self, id: u64) -> std::result::Result<(), SendError> {
        if !self
            .zmodem_status()
            .is_some_and(|s| s.id == id && s.is_active())
        {
            return Err(SendError::NoTransfer);
        }
        self.commands
            .try_send(ActorCommand::ZmodemCancel { id })
            .map_err(map_send_error)
    }
    pub fn dismiss_zmodem(&self, id: u64) {
        let mut status = self.shared.zmodem.lock().unwrap_or_else(|e| e.into_inner());
        if status
            .as_ref()
            .is_some_and(|s| s.id == id && !s.is_active())
        {
            *status = None;
            self.shared.changed();
        }
    }
    pub fn revision(&self) -> u64 {
        *self.shared.revision.borrow()
    }
    /// Received terminal output batches, excluding focus, resize and other UI changes.
    pub fn output_revision(&self) -> u64 {
        self.shared.output_revision.load(Ordering::Acquire)
    }
    /// Observe output, connection and transfer changes without requesting snapshots.
    /// Subscribe before reading session state so a concurrent change remains pending.
    pub fn subscribe_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.shared.revision.subscribe()
    }
    pub fn snapshot_count(&self) -> u64 {
        self.shared.snapshot_count.load(Ordering::Acquire)
    }
    /// Copy the selection in command order. Dropping the receipt discards the result.
    pub fn copy_selection(
        &self,
    ) -> std::result::Result<oneshot::Receiver<Option<String>>, SendError> {
        self.selection_text(Terminal::selected_text)
    }

    /// Automatic whole-history selection must not allocate a second copy of the scrollback.
    pub fn selection_for_paste(
        &self,
    ) -> std::result::Result<oneshot::Receiver<Option<String>>, SendError> {
        self.selection_text(|terminal| terminal.selected_text_bounded(MAX_INPUT_BYTES))
    }

    pub fn selection_search_query(
        &self,
    ) -> std::result::Result<oneshot::Receiver<Option<String>>, SendError> {
        self.selection_text(Terminal::selection_search_query)
    }

    fn selection_text(
        &self,
        read: fn(&Terminal) -> Option<String>,
    ) -> std::result::Result<oneshot::Receiver<Option<String>>, SendError> {
        if self.shared.actor_stop.is_cancelled() {
            return Err(SendError::Closed);
        }
        let (sender, receiver) = oneshot::channel();
        self.commands
            .try_send(ActorCommand::CopySelection {
                read,
                reply: sender,
            })
            .map_err(map_send_error)?;
        Ok(receiver)
    }
    pub fn copy_command_block(
        &self,
        id: u64,
        part: crate::terminal::BlockCopy,
    ) -> std::result::Result<oneshot::Receiver<Option<String>>, SendError> {
        if self.shared.actor_stop.is_cancelled() {
            return Err(SendError::Closed);
        }
        let (reply, receiver) = oneshot::channel();
        self.commands
            .try_send(ActorCommand::CopyCommandBlock { id, part, reply })
            .map_err(map_send_error)?;
        Ok(receiver)
    }
    pub fn is_read_only(&self) -> bool {
        self.shared.read_only.load(Ordering::Acquire)
    }
    pub fn is_evicted(&self) -> bool {
        self.shared.evicted.load(Ordering::Acquire)
    }
    /// Visible sessions have priority when reserving scrollback history.
    pub fn is_visible(&self) -> bool {
        self.shared.visible.load(Ordering::Acquire)
    }
    pub fn set_visible(&self, visible: bool) {
        if self.shared.visible.swap(visible, Ordering::AcqRel) != visible {
            budget::rebalance();
        }
    }
    /// Set the global history capacity target; upstream cache memory is additional.
    pub fn set_global_history_budget(bytes: usize) {
        budget::set_global(bytes);
    }
    /// Assigned history capacity target, not a measurement of allocated memory.
    pub fn allocated_history_budget(&self) -> usize {
        self.shared.allocated_budget.load(Ordering::Acquire)
    }
    /// Disconnect transport and retain a frozen, searchable, selectable terminal.
    pub fn disconnect(&self) {
        if !self.shared.io_stop.is_cancelled() {
            // Record intent before waking workers; late handshake events cannot
            // revive the connection, and accepted input loss remains reportable.
            self.shared.transition(LifecycleEvent::Closing);
            self.shared.io_stop.cancel();
            self.shared
                .trust
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
        }
    }
    /// Release both transport and archive. This operation never joins on the UI.
    pub fn close(&self) {
        // Release is part of the lifecycle, so late worker failures cannot
        // overwrite an intentional close even before cancellation is observed.
        self.shared.transition(LifecycleEvent::Released);
        self.shared.actor_stop.cancel();
        self.disconnect();
        budget::rebalance();
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}
impl ActorCommand {
    fn tracks_input(&self) -> bool {
        match self {
            Self::User(
                Command::Text(text)
                | Command::MetaText(text)
                | Command::Paste(text)
                | Command::ReviewedPaste { text, .. }
                | Command::Key { key: text, .. },
            ) => !text.is_empty(),
            Self::User(Command::InsertCommandDraft { .. }) | Self::Shell(_) => true,
            Self::User(Command::AlternateScroll(lines)) => *lines != 0,
            _ => false,
        }
    }
}
fn validate_size(columns: u16, rows: u16) -> std::result::Result<(), SendError> {
    if !(2..=MAX_COLUMNS).contains(&columns) || !(1..=MAX_ROWS).contains(&rows) {
        Err(SendError::InvalidSize)
    } else {
        Ok(())
    }
}
fn map_send_error<T>(error: mpsc::error::TrySendError<T>) -> SendError {
    match error {
        mpsc::error::TrySendError::Full(_) => SendError::Busy,
        mpsc::error::TrySendError::Closed(_) => SendError::Closed,
    }
}
pub(crate) fn runtime() -> Result<&'static Runtime> {
    static RUNTIME: OnceLock<std::result::Result<Runtime, String>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("rustterm-session")
                .enable_all()
                .build()
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(|e| anyhow::anyhow!(e.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paste_reviewed_for_a_previous_run_cannot_reach_its_replacement() {
        let (first, _, _queue) =
            Session::create_with_protection(80, 24, 10, SessionProtection::Production).unwrap();
        let reviewed_run = first.id();
        first.close();
        let (replacement, _, mut queue) =
            Session::create_with_protection(80, 24, 10, SessionProtection::Production).unwrap();
        replacement.shared.transition(LifecycleEvent::Connected);
        assert_ne!(reviewed_run, replacement.id());
        assert_eq!(
            replacement.send(Command::ReviewedPaste {
                run: reviewed_run,
                text: "first\nsecond".into()
            }),
            Err(SendError::PasteReviewRequired)
        );
        assert!(queue.try_recv().is_err());
    }

    #[test]
    fn meta_input_accepts_one_composed_key_but_not_a_sequence() {
        let (session, _, mut commands) =
            Session::create_with_protection(80, 24, 10, SessionProtection::Production).unwrap();
        session.shared.transition(LifecycleEvent::Connected);
        assert_eq!(
            session.send(Command::MetaText("[201~".into())),
            Err(SendError::InvalidText)
        );
        assert!(commands.try_recv().is_err());
        session.send(Command::MetaText("e\u{301}".into())).unwrap();
        assert!(commands.try_recv().is_ok());
    }

    #[test]
    fn text_cannot_submit_commands_or_send_control_sequences_as_ordinary_typing() {
        let (session, _terminal, mut receiver) =
            Session::create_with_protection(80, 24, 10, SessionProtection::Production).unwrap();
        session.shared.transition(LifecycleEvent::Connected);
        for text in ["first\nsecond", "first\r", "\x1b[201~", "cmd\x03"] {
            for command in [
                Command::Text(text.into()),
                Command::MetaText(text.into()),
                Command::Key {
                    key: text.into(),
                    ctrl: false,
                    alt: true,
                    shift: false,
                },
            ] {
                assert_eq!(session.send(command), Err(SendError::InvalidText));
            }
        }
        assert!(receiver.try_recv().is_err());
        session.send(Command::Text("输入".into())).unwrap();
        assert!(receiver.try_recv().is_ok());
    }

    #[test]
    fn files_can_rebind_only_while_the_authenticated_session_accepts_channels() {
        let shared = Shared::new(&Terminal::new(80, 24, 10));
        let (client, channels) = SftpClient::new(shared.io_stop.clone());
        *shared.sftp.lock().unwrap() = Some(client);
        let (commands, _receiver) = mpsc::channel(1);
        let session = Session {
            protection: Default::default(),
            commands,
            shared,
        };
        assert!(session.sftp().is_none());
        session.shared.transition(LifecycleEvent::Connected);
        assert!(session.sftp().is_some());
        drop(channels);
        assert!(session.sftp().is_none());
    }

    #[test]
    fn closing_does_not_report_input_loss_but_disconnect_keeps_the_warning() {
        use std::{
            future::Future,
            pin::pin,
            task::{Context, Wake, Waker},
        };
        struct InputLossOnCancel(Arc<Shared>);
        impl Wake for InputLossOnCancel {
            fn wake(self: Arc<Self>) {
                // Run the worker's notification synchronously when cancellation
                // wakes it, exercising the close race without scheduling or sleeps.
                self.0.report_input_loss();
            }
        }
        for close in [true, false] {
            let shared = Shared::new(&Terminal::new(80, 24, 10));
            shared.transition(LifecycleEvent::Connected);
            let (commands, _receiver) = mpsc::channel(1);
            let session = Session {
                protection: Default::default(),
                commands,
                shared: shared.clone(),
            };
            session.send(Command::Text("pending".into())).unwrap();
            let waker = Waker::from(Arc::new(InputLossOnCancel(shared.clone())));
            let mut cancellation = pin!(shared.io_stop.cancelled());
            assert!(
                cancellation
                    .as_mut()
                    .poll(&mut Context::from_waker(&waker))
                    .is_pending()
            );
            if close {
                session.close();
                assert_eq!(session.state(), SessionState::Closing);
                assert!(!shared.input_loss_reported());
            } else {
                session.disconnect();
                assert!(matches!(
                    session.state(),
                    SessionState::Failed {
                        kind: FailureKind::Write,
                        ..
                    }
                ));
                assert!(shared.input_loss_reported());
            }
        }
    }

    #[test]
    fn rejected_input_is_not_counted_as_an_accepted_submission() {
        let terminal = Terminal::new(80, 24, 10);
        let shared = Shared::new(&terminal);
        shared.transition(LifecycleEvent::Connected);
        let (commands, _receiver) = mpsc::channel(1);
        let session = Session {
            protection: Default::default(),
            commands,
            shared: shared.clone(),
        };
        session.send(Command::Text("first".into())).unwrap();
        assert_eq!(
            session.send(Command::Text("second".into())),
            Err(SendError::Busy)
        );
        assert_eq!(shared.unacknowledged_inputs.load(Ordering::Acquire), 1);
        shared.io_stop.cancel();
        assert_eq!(
            session.send(Command::Text("third".into())),
            Err(SendError::NotConnected)
        );
        assert_eq!(shared.unacknowledged_inputs.load(Ordering::Acquire), 1);
    }
}
