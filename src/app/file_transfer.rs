//! SFTP browser for an already authenticated SSH session. All remote operations run
//! outside GPUI; only active transfers have a progress timer, and listings are virtualized.

use rustterm::i18n::messages as i18n_key;
mod actions;
mod drop_upload;
#[cfg(all(test, target_os = "linux"))]
mod interaction_tests;
mod listing;
mod navigation;
mod picker;
mod queue;
mod transfers;
use queue::TransferQueue;
use transfers::TransferPage;

use picker::{LocalTarget, TransferJob};

use crate::app::{
    download_location,
    interaction::{PromptGate, PromptPermit},
    terminal_view::TerminalView,
    text_input::{InputEvent, TextInput},
    transfer::{Direction, Highlight, Source},
    ui::{self, ButtonStyle, Icon, display_name, escaped_name, icon_button, text_button},
};
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, NavigationDirection, PromptLevel, Render,
    ScrollStrategy, Subscription, Task, UniformListScrollHandle, Window, div, prelude::*, px, rgb,
    uniform_list,
};
use rustterm::i18n::tr;
use rustterm::session::{
    DownloadLocation, SftpClient, SftpConflict, SftpConflictKind, SftpConflictPolicy, SftpDecision,
    SftpEntry, SftpError, SftpTransfer, SftpTransferOutcome, SftpTransferProgress,
    SftpTransferState, local_transfer_path,
};
use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    path::PathBuf,
    time::{Duration, Instant},
};

const MAX_TRANSFER_ROWS: usize = 128;
const ACTIVE_TRANSFERS: usize = 2;
const UPLOAD_REFRESH_INTERVAL: Duration = Duration::from_millis(500);
const FILE_ROW_HEIGHT: f32 = 28.;

#[derive(Clone, Copy, Debug)]
pub enum FileTransferEvent {
    Hide,
    Close,
    ToggleFollow,
    Updated,
}

enum RevealLocation {
    Local(DownloadLocation),
    Remote,
}

struct TransferRow {
    id: usize,
    batch: usize,
    name: String,
    local: LocalTarget,
    reveal: Option<RevealLocation>,
    // The requested path while the job is retryable, then the actual upload destination.
    remote: String,
    direction: Direction,
    transfer: Option<SftpTransfer>,
    progress: SftpTransferProgress,
    history_order: usize,
    cancel_requested: bool,
    policy: SftpConflictPolicy,
    retry: Option<SftpTransfer>,
}

impl TransferRow {
    fn status(&self) -> (String, u32) {
        if self.waiting_for_name() {
            (
                tr(i18n_key::SFTP_LOCAL_NAME_REQUIRED).to_owned(),
                ui::colors().warning,
            )
        } else if self.cancel_requested && !finished(&self.progress.state) {
            (
                tr(i18n_key::TERMINAL_CANCELLING).to_owned(),
                ui::colors().muted,
            )
        } else {
            match &self.progress.state {
                SftpTransferState::Queued => {
                    (tr(i18n_key::TERMINAL_QUEUED).to_owned(), ui::colors().muted)
                }
                SftpTransferState::Running => (self.progress_text(), ui::colors().accent),
                SftpTransferState::Conflict(_) => {
                    (tr(i18n_key::SFTP_CONFLICT).to_owned(), ui::colors().warning)
                }
                SftpTransferState::Completed(SftpTransferOutcome::Skipped) => {
                    (tr(i18n_key::SFTP_SKIPPED).to_owned(), ui::colors().muted)
                }
                SftpTransferState::Completed(SftpTransferOutcome::Transferred {
                    files,
                    skipped,
                    ..
                }) => (
                    if *skipped > 0 || *files > 1 {
                        transfer_counts(*files, *skipped)
                    } else {
                        tr(i18n_key::TERMINAL_COMPLETED).to_owned()
                    },
                    ui::colors().success,
                ),
                SftpTransferState::Cancelled => (
                    tr(i18n_key::TERMINAL_CANCELLED).to_owned(),
                    ui::colors().muted,
                ),
                SftpTransferState::Failed(error) => (
                    rustterm::trf!(i18n_key::SFTP_FAILED_ERROR, error = error),
                    ui::colors().danger,
                ),
            }
        }
    }

    fn progress_metric(&self) -> String {
        let p = &self.progress;
        if p.total_bytes == Some(p.bytes_done) {
            return tr(i18n_key::SFTP_FINISHING).into();
        }
        crate::app::transfer::progress(p.bytes_done, p.total_bytes)
    }

    fn progress_text(&self) -> String {
        let metric = self.progress_metric();
        let done = self.progress.bytes_done;
        let Some(total) = self.progress.total_bytes.filter(|total| *total > done) else {
            return metric;
        };
        let sent = format_bytes(done);
        let size = format_bytes(total);
        if sent == size {
            return rustterm::trf!(
                i18n_key::SFTP_REMAINING,
                percent = metric,
                size = format_bytes(total - done)
            );
        }
        format!("{metric} · {sent} / {size}")
    }

    fn new(id: usize, batch: usize, job: TransferJob, policy: SftpConflictPolicy) -> Self {
        Self {
            id,
            batch,
            name: job.name,
            local: job.local,
            reveal: None,
            remote: job.remote,
            direction: job.direction,
            transfer: None,
            progress: SftpTransferProgress {
                bytes_done: 0,
                total_bytes: None,
                state: SftpTransferState::Queued,
            },
            history_order: 0,
            cancel_requested: false,
            policy,
            retry: None,
        }
    }

    fn waiting_for_name(&self) -> bool {
        matches!(self.local, LocalTarget::NeedsName { .. })
            && matches!(self.progress.state, SftpTransferState::Queued)
    }

    fn finish_locally(&mut self, state: SftpTransferState, plans: &mut queue::TransferPlans) {
        self.update_progress(
            SftpTransferProgress {
                state,
                ..self.progress
            },
            plans,
        );
    }

    fn update_progress(
        &mut self,
        mut progress: SftpTransferProgress,
        plans: &mut queue::TransferPlans,
    ) -> Option<String> {
        // A stopped SSH transport also cancels the worker's token. Only an
        // explicit user cancellation should disappear from the failure list.
        if !self.cancel_requested && matches!(progress.state, SftpTransferState::Cancelled) {
            progress.state = SftpTransferState::Failed(SftpError::Disconnected.to_string());
        }
        if let SftpTransferState::Completed(SftpTransferOutcome::Transferred {
            name,
            needs_names,
            skipped,
            ..
        }) = &mut progress.state
        {
            if self.direction == Direction::Upload {
                if name != &self.name {
                    self.remote = remote_join(&remote_parent(&self.remote), name);
                }
                self.reveal = Some(RevealLocation::Remote);
            }
            let pending = std::mem::take(needs_names);
            if self.cancel_requested {
                *skipped += pending.len();
            } else {
                for (directory, entry) in pending.iter().cloned() {
                    plans.defer(
                        self.batch,
                        self.policy.clone(),
                        TransferJob::needs_name(directory, entry),
                    );
                }
            }
        }
        if finished(&progress.state)
            && let Some(transfer) = self.transfer.take()
        {
            if matches!(progress.state, SftpTransferState::Completed(_)) {
                if let Some(location) = transfer.download_location() {
                    self.reveal = Some(RevealLocation::Local(location.clone()));
                }
            } else if transfer.has_resume_data() {
                self.transfer = Some(transfer);
            }
        }
        self.progress = progress;
        if TransferPage::of(self) == TransferPage::History {
            self.history_order = plans.next_history_order();
        }
        matches!(self.reveal, Some(RevealLocation::Remote)).then(|| self.remote.clone())
    }

    fn uploaded_name(&self) -> Option<&str> {
        matches!(self.reveal, Some(RevealLocation::Remote)).then(|| self.displayed_name())
    }

    fn download_location(&self) -> Option<&DownloadLocation> {
        match &self.reveal {
            Some(RevealLocation::Local(location)) => Some(location),
            _ => None,
        }
    }

    fn path_labels(&self) -> [String; 2] {
        let local = self.download_location().map_or(
            match &self.local {
                LocalTarget::Ready(path)
                | LocalTarget::NeedsName {
                    directory: path, ..
                } => path.as_path(),
            },
            DownloadLocation::path,
        );
        let local = format!(
            "{} · {}",
            tr(i18n_key::SFTP_LOCAL_PATH),
            escaped_name(&local.to_string_lossy())
        );
        let remote = format!(
            "{} · {}",
            tr(i18n_key::TERMINAL_REMOTE_PATH),
            escaped_name(&self.remote)
        );
        match self.direction {
            Direction::Upload => [local, remote],
            Direction::Download => [remote, local],
        }
    }

    fn path_hint(&self) -> String {
        self.path_labels().join("\n")
    }

    fn displayed_name(&self) -> &str {
        match &self.progress.state {
            SftpTransferState::Completed(SftpTransferOutcome::Transferred { name, .. }) => {
                match self.direction {
                    Direction::Upload => self
                        .remote
                        .rsplit_once('/')
                        .map_or(&self.remote, |(_, name)| name),
                    Direction::Download => name,
                }
            }
            _ => &self.name,
        }
    }
}

enum NameAction {
    CreateDirectory {
        directory: String,
    },
    Rename {
        entry: SftpEntry,
        directory: String,
    },
    Download {
        id: usize,
        name: String,
        is_dir: bool,
    },
}

fn file_input_error(reason: &'static str) -> &'static str {
    match reason {
        i18n_key::REDIS_THIS_TEXT_CONTAINS_CONTROL_CHARACTERS_USE_ESCAPED_TEXT_TO_PRESERVE => {
            i18n_key::SFTP_INVALID_INPUT
        }
        _ => reason,
    }
}

impl NameAction {
    fn input(&self, cx: &mut Context<TextInput>) -> TextInput {
        let mut input = TextInput::new(i18n_key::TERMINAL_ENTER_A_NAME, false, cx);
        input.set_literal(false, cx);
        input.set_compact(true, cx);
        let initial = match self {
            Self::CreateDirectory { .. } => None,
            Self::Rename { entry, .. } => Some((&entry.name, entry.is_dir)),
            Self::Download { name, is_dir, .. } => Some((name, *is_dir)),
        };
        if let Some((name, is_dir)) = initial {
            input.set_filename(Some(name), is_dir, i18n_key::SFTP_INVALID_INPUT, cx);
        }
        input
    }
}

struct NameEditor {
    action: NameAction,
    input: Entity<TextInput>,
    _subscription: Subscription,
}

enum Mutation {
    CreateDirectory(String),
    Rename { old: String, new: String },
    Delete(Vec<SftpEntry>),
}

#[derive(Clone, Copy)]
enum SelectionAction {
    Download,
    CopyPaths,
}

pub struct FileTransferView {
    client: SftpClient,
    terminal: Entity<TerminalView>,
    prompts: PromptGate,
    focus: FocusHandle,
    path_input: Entity<TextInput>,
    path_error: Option<rustterm::i18n::Message>,
    _window_subscriptions: [Subscription; 3],
    _connection_task: Task<()>,
    directory: String,
    pending_directory: Option<String>,
    drop_target: Option<drop_upload::Target>,
    path_controls: FocusHandle,
    history: navigation::DirectoryHistory,
    search: listing::FileSearch,
    sort: ui::file_sort::FileSort,
    wide: bool,
    entries: Vec<SftpEntry>,
    selected: BTreeSet<usize>,
    anchor: Option<usize>,
    cursor: Option<usize>,
    first_click: Option<navigation::SavedEntry>,
    generation: usize,
    directory_ready: bool,
    mutating: bool,
    prompt_pending: bool,
    closed: bool,
    followed_directory: Option<String>,
    menu: Option<actions::OpenMenu>,
    menu_button: Option<gpui::Bounds<gpui::Pixels>>,
    menu_panel: Option<gpui::Bounds<gpui::Pixels>>,
    actions_focus: FocusHandle,
    editor: Option<NameEditor>,
    error: Option<rustterm::i18n::Message>,
    blocked_selection: Option<SelectionAction>,
    notice: Option<rustterm::i18n::Message>,
    listing_task: Option<(navigation::ListingSource, Task<()>)>,
    last_upload_refresh: Option<Instant>,
    mutation_task: Option<Task<()>>,
    progress_task: Option<Task<()>>,
    queue: TransferQueue,
    scroll: UniformListScrollHandle,
    transfer_lists: HashMap<TransferPage, transfers::TransferList>,
    transfer_page: TransferPage,
    transfers_collapsed: bool,
    revealed_transfer: Option<transfers::TransferReveal>,
    reviewing_conflict: Option<usize>,
    apply_conflict: Option<SftpConflict>,
}

impl EventEmitter<FileTransferEvent> for FileTransferView {}

impl FileTransferView {
    pub fn new(
        client: SftpClient,
        terminal: Entity<TerminalView>,
        prompts: PromptGate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let followed_directory = terminal.read(cx).sftp_follow().target().map(str::to_owned);
        let directory = ".".to_owned();
        let path_input = cx.new(|cx| navigation::path_input(&directory, cx));
        let connection_task = Self::watch_connection(client.clone(), cx);
        let actions_focus = cx.focus_handle();
        let path_controls = cx.focus_handle();
        let mut view = Self {
            _window_subscriptions: Self::bind_controls(
                &path_input,
                &path_controls,
                &actions_focus,
                window,
                cx,
            ),
            client,
            terminal,
            prompts,
            focus: cx.focus_handle(),
            path_input,
            path_error: None,
            _connection_task: connection_task,
            directory,
            pending_directory: None,
            drop_target: None,
            path_controls,
            history: Default::default(),
            search: listing::FileSearch::new(window, cx),
            sort: Default::default(),
            wide: false,
            entries: Vec::new(),
            selected: BTreeSet::new(),
            anchor: None,
            cursor: None,
            first_click: None,
            generation: 0,
            directory_ready: false,
            mutating: false,
            prompt_pending: false,
            closed: false,
            followed_directory,
            menu: None,
            menu_button: None,
            menu_panel: None,
            actions_focus,
            editor: None,
            error: None,
            blocked_selection: None,
            notice: None,
            listing_task: None,
            last_upload_refresh: None,
            mutation_task: None,
            progress_task: None,
            queue: TransferQueue::default(),
            scroll: UniformListScrollHandle::default(),
            transfer_lists: HashMap::new(),
            transfer_page: TransferPage::Queue,
            transfers_collapsed: false,
            revealed_transfer: None,
            reviewing_conflict: None,
            apply_conflict: None,
        };
        view.open_initial_directory(cx);
        view
    }

    fn watch_connection(connection: SftpClient, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            connection.closed().await;
            let _ = this.update(cx, |this, cx| {
                if !this.closed && !this.client.is_connected() {
                    this.detach_transport(cx);
                    this.error =
                        Some(i18n_key::CONNECTIONS_THE_SSH_CONNECTION_IS_DISCONNECTED.into());
                    cx.emit(FileTransferEvent::Updated);
                    cx.notify();
                }
            });
        })
    }

    fn detach_transport(&mut self, cx: &mut Context<Self>) {
        self.cancel_file_search(cx);
        self.first_click = None;
        self.reviewing_conflict = None;
        self.apply_conflict = None;
        self.drop_target = None;
        self.generation = self.generation.wrapping_add(1);
        self.listing_task = None;
        self.last_upload_refresh = None;
        self.mutation_task = None;
        self.directory_ready = false;
        self.mutating = false;
        self.prompt_pending = false;
        self.menu = None;
        self.editor = None;
        self.pending_directory = None;
        self.cancel_path_edit(cx);
        self.queue.poll(None);
    }

    /// The workspace only retains this browser across reconnects to the same
    /// account and route. Keep its listing until it can be refreshed by name.
    pub fn rebind(&mut self, client: SftpClient, cx: &mut Context<Self>) {
        if self.closed || self.client.is_connected() || !client.is_connected() {
            return;
        }
        // A fast reconnect can beat the previous connection's close notification.
        self.detach_transport(cx);
        self._connection_task = Self::watch_connection(client.clone(), cx);
        self.client = client;
        self.followed_directory = self
            .terminal
            .read(cx)
            .sftp_follow()
            .target()
            .map(str::to_owned);
        self.open_initial_directory(cx);
        cx.emit(FileTransferEvent::Updated);
        cx.notify();
    }

    fn bind_controls(
        path_input: &Entity<TextInput>,
        path_controls: &FocusHandle,
        actions_focus: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> [Subscription; 3] {
        let path_subscription = cx.subscribe_in(
            path_input,
            window,
            |this, _, event, window, cx| match event {
                InputEvent::Submit => this.submit_path(window, cx),
                InputEvent::Changed => {
                    this.cancel_path_lookup(cx);
                    if this.path_error.take().is_some() {
                        cx.notify();
                    }
                }
                InputEvent::Rejected(message) => {
                    this.cancel_path_lookup(cx);
                    this.path_error = Some(file_input_error(message).into());
                    cx.notify();
                }
            },
        );
        let path_blur = cx.on_focus_out(path_controls, window, |this, _, window, cx| {
            this.leave_path_controls(window, cx);
        });
        let actions_blur = cx.on_blur(actions_focus, window, |this, window, cx| {
            this.dismiss_menu(window, cx);
            this.leave_path_controls(window, cx);
        });
        [path_subscription, path_blur, actions_blur]
    }

    fn leave_path_controls(&mut self, window: &Window, cx: &mut Context<Self>) {
        // The panel menu borrows focus from the address bar. Check where
        // focus landed after dismissal, just as for a direct move away.
        if self.editing_path(cx)
            && window.is_window_active()
            && !self.panel_menu_open()
            && !self.path_controls.contains_focused(window, cx)
            && (self.owns_focus(window, cx)
                || self
                    .terminal
                    .read(cx)
                    .focus_handle()
                    .contains_focused(window, cx))
        {
            self.cancel_path_edit(cx);
            self.refresh_completed_uploads(cx);
        }
    }

    fn bind_name(
        input: &Entity<TextInput>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe_in(input, window, |this, input, event, window, cx| {
            match event {
                InputEvent::Submit => return this.submit_name(window, cx),
                InputEvent::Rejected(message) => {
                    input.update(cx, |input, cx| {
                        input.show_rejection(file_input_error(message), cx)
                    });
                }
                InputEvent::Changed => {}
            }
            this.error = None;
            cx.notify();
        })
    }

    pub fn rehost(&mut self, prompts: &PromptGate, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_file_search(cx);
        self.first_click = None;
        self.drop_target = None;
        self.prompts = prompts.clone();
        self.menu = None;
        self.menu_button = None;
        self.menu_panel = None;
        self._window_subscriptions = Self::bind_controls(
            &self.path_input,
            &self.path_controls,
            &self.actions_focus,
            window,
            cx,
        );
        self.search = listing::FileSearch::new(window, cx);
        if let Some(editor) = &mut self.editor {
            editor._subscription = Self::bind_name(&editor.input, window, cx);
        }
    }

    pub fn is_connected(&self) -> bool {
        self.client.is_connected()
    }

    fn last_browsed_directory(&self) -> Option<&str> {
        self.directory.starts_with('/').then_some(&self.directory)
    }

    pub fn set_width(&mut self, width: f32, cx: &mut Context<Self>) {
        let wide = listing::wide_listing(width);
        if wide != self.wide {
            self.wide = wide;
            cx.notify();
        }
    }

    fn follow_button(&self, cx: &Context<Self>) -> impl IntoElement {
        let follow = self.terminal.read(cx).sftp_follow();
        let dialog_open = self.prompts.is_blocked() || self.prompts.is_busy();
        let enabled = follow.next_choice().is_ok() && !dialog_open;
        let hint = if dialog_open {
            i18n_key::COMMON_FINISH_THE_OPEN_DIALOG_FIRST
        } else {
            follow.toggle_hint()
        };
        ui::icon_button_enabled(
            "follow-terminal",
            if follow.enabled {
                Icon::Link
            } else {
                Icon::Unlink
            },
            hint,
            enabled,
        )
        .debug_selector(|| "follow-terminal".into())
        .map(|button| self.keep_editor_focus(button, cx))
        .when(follow.enabled, |button| {
            button.bg(rgb(ui::colors().selected))
        })
        .when(self.wide, |button| {
            button
                .w_auto()
                .px_2()
                .gap_1()
                .text_size(px(11.))
                .child(tr(i18n_key::WORKSPACE_FOLLOW_TERMINAL))
        })
        .on_click(cx.listener(|_, _, _, cx| cx.emit(FileTransferEvent::ToggleFollow)))
    }

    pub fn followed_directory(&self) -> Option<&str> {
        self.followed_directory.as_deref()
    }

    pub fn follow_directory(&mut self, directory: Option<String>, cx: &mut Context<Self>) {
        self.pending_directory.clone_from(&directory);
        self.followed_directory = directory;
        self.navigate_pending(cx);
        cx.notify();
    }

    /// Includes the remote path and inline filename editor, not just the file list.
    pub fn owns_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    pub fn has_pending_input(&self, cx: &App) -> bool {
        self.search.query.read(cx).has_pending_input()
            || self.path_input.read(cx).has_pending_input()
            || self
                .editor
                .as_ref()
                .is_some_and(|editor| editor.input.read(cx).has_pending_input())
    }

    fn keep_editor_focus<E: InteractiveElement>(&self, control: E, cx: &App) -> E {
        if self.editing_path(cx) || self.editor.is_some() {
            ui::preserve_input_focus(control)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        } else {
            control
        }
    }

    pub fn apply_settings(&mut self, cx: &mut Context<Self>) {
        self.path_input.update(cx, |_, cx| cx.notify());
        if let Some(editor) = &self.editor {
            editor.input.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    pub fn append_close_warnings(&self, warnings: &mut Vec<&'static str>) {
        for direction in self.queue.pending_directions() {
            direction.append_warning(warnings);
        }
        if self.mutating {
            warnings.push(i18n_key::WORKSPACE_CLOSE_FILE_OPERATION);
        } else if self.editor.is_some() {
            warnings.push(i18n_key::WORKSPACE_CLOSE_FILENAME);
        }
    }

    pub fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closed || self.prompt_pending || self.prompts.is_busy() || self.prompts.is_blocked()
        {
            return;
        }
        if self.mutating || self.has_pending_input(cx) {
            self.error = Some(
                i18n_key::TERMINAL_A_FILE_OPERATION_IS_FINISHING_PLEASE_WAIT_BEFORE_CLOSING.into(),
            );
            cx.notify();
            return;
        }
        let mut warnings = Vec::new();
        self.append_close_warnings(&mut warnings);
        if warnings.is_empty() {
            self.finish_close(cx);
            return;
        }
        let Some(permit) = self.prompts.acquire() else {
            return;
        };
        self.prompt_pending = true;
        let generation = self.generation;
        let answer =
            window.prompt(
                PromptLevel::Warning,
                tr(i18n_key::WORKSPACE_DISCONNECT_FILE_SESSION),
                Some(&self.terminal.read(cx).operation_detail(
                    &warnings.into_iter().map(tr).collect::<Vec<_>>().join("\n"),
                )),
                &[tr(i18n_key::COMMON_CANCEL), tr(i18n_key::COMMON_DISCONNECT)],
                cx,
            );
        cx.spawn(async move |this, cx| {
            let confirmed = answer.await == Ok(1);
            let _ = this.update(cx, |this, cx| {
                if generation != this.generation {
                    return;
                }
                let confirmed = confirmed && permit.is_valid();
                drop(permit);
                this.prompt_pending = false;
                if confirmed {
                    this.finish_close(cx);
                }
                this.refresh_completed_uploads(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn finish_close(&mut self, cx: &mut Context<Self>) {
        self.cancel_all();
        self.closed = true;
        self.listing_task = None;
        self.progress_task = None;
        cx.emit(FileTransferEvent::Close);
    }

    fn selected_entries(&self) -> Vec<SftpEntry> {
        self.selected
            .iter()
            .filter_map(|index| self.entries.get(*index).cloned())
            .collect()
    }

    fn edit_selection(&mut self) -> &mut BTreeSet<usize> {
        // A rejection belongs to the attempted selection, even if the next one is the same size.
        self.blocked_selection = None;
        &mut self.selected
    }

    fn select_range(&mut self, fallback: usize, index: usize, modifiers: gpui::Modifiers) {
        let anchor = *self.anchor.get_or_insert(fallback);
        ui::file_selection::select_range(
            self.edit_selection(),
            anchor.min(index)..anchor.max(index) + 1,
            modifiers.control || modifiers.platform,
            |_, _| {},
        );
    }

    fn select_only(&mut self, index: Option<usize>) {
        *self.edit_selection() = index.into_iter().collect();
        self.cursor = index;
        self.anchor = index;
    }

    fn row_mouse_down(
        &mut self,
        index: usize,
        generation: usize,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let first = self.first_click.take();
        if generation != self.generation || self.listing_unavailable().is_some() {
            return;
        }
        let Some(entry) = self.entries.get(index) else {
            return;
        };
        cx.stop_propagation();
        let extend = event.modifiers.shift;
        let toggle = event.modifiers.control || event.modifiers.platform;
        if event.click_count == 2 && !extend && !toggle {
            // The pointer can stay still while a refresh or a scroll moves the rows.
            if !self.has_pending_input(cx)
                && self.selected.len() == 1
                && self.selected.contains(&index)
                && first.is_some_and(|saved| saved.matches(entry))
            {
                self.open_entry(index, window, cx);
            }
            return;
        }
        if event.click_count == 1 && !extend && !toggle {
            self.first_click = Some(navigation::SavedEntry::capture(entry));
        }
        self.finish_file_search(cx);
        self.focus_handle(cx).focus(window, cx);
        self.cursor = Some(index);
        if extend {
            self.select_range(index, index, event.modifiers);
        } else if toggle {
            let selected = self.edit_selection();
            if !selected.remove(&index) {
                selected.insert(index);
            }
            self.anchor = Some(index);
        } else {
            self.select_only(Some(index));
        }
        cx.notify();
    }

    fn primary_selection(&self) -> Option<usize> {
        self.cursor
            .filter(|i| self.selected.contains(i))
            .or_else(|| self.selected.first().copied())
    }

    fn selected_row(&self) -> Option<usize> {
        let current = self.primary_selection()?;
        // A batch can span many pages. Keep a visible member in view even
        // when the active end of the selection has scrolled offscreen.
        let visible = ui::visible_uniform_rows(&self.scroll, px(FILE_ROW_HEIGHT));
        if visible.contains(&current) {
            return Some(current);
        }
        self.selected
            .range(visible)
            .next()
            .copied()
            .or(Some(current))
    }

    // Search temporarily replaces the batch for Enter and the context menu.
    // Keep the batch intact for Escape and Ctrl/Shift-click.
    fn listing_selection(&self) -> (Option<usize>, usize) {
        if self.search.is_previewing() {
            let hit = self.search.current();
            (hit, usize::from(hit.is_some()))
        } else {
            (self.selected_row(), self.selected.len())
        }
    }

    fn activate_listing(&mut self, menu: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.listing_unavailable().is_some() {
            return;
        }
        let searching = self.search.is_previewing();
        let (index, count) = self.listing_selection();
        if searching && index.is_none() {
            return;
        }
        if let Some(row) = index
            && !ui::ensure_uniform_selection_visible(&self.scroll, row, px(FILE_ROW_HEIGHT), cx)
        {
            return;
        }
        if menu {
            let scroll = self.scroll.0.borrow().base_handle.clone();
            let y = index.map_or(px(12.), |i| {
                scroll.offset().y + px((i as f32 + 0.5) * FILE_ROW_HEIGHT)
            });
            let position = scroll.bounds().origin + gpui::point(px(12.), y);
            self.open_listing_menu(index, self.generation, position, window, cx);
        } else if let Some(row) = index {
            if searching {
                self.finish_file_search(cx);
                self.select_only(Some(row));
            }
            if count > 1 {
                self.download_selection(window, cx);
            } else {
                self.open_entry(row, window, cx);
            }
        }
    }

    fn open_entry(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.listing_unavailable().is_some() {
            return;
        }
        let Some(entry) = self.entries.get(index) else {
            return;
        };
        self.focus_handle(cx).focus(window, cx);
        if entry.is_symlink {
            self.open_symlink(entry.path.clone(), cx);
        } else if entry.is_dir {
            self.enter_directory(entry.path.clone(), cx);
        } else {
            self.download_selection(window, cx);
        }
    }

    fn begin_name(&mut self, rename: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.listing_unavailable().is_some() {
            return;
        }
        let action = if rename {
            if self.selected.len() != 1 {
                return;
            }
            let Some(entry) = self
                .selected
                .first()
                .and_then(|i| self.entries.get(*i))
                .cloned()
            else {
                return;
            };
            NameAction::Rename {
                entry,
                directory: self.directory.clone(),
            }
        } else {
            NameAction::CreateDirectory {
                directory: self.directory.clone(),
            }
        };
        self.edit_name(action, window, cx);
    }

    fn edit_name(&mut self, action: NameAction, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| action.input(cx));
        let subscription = Self::bind_name(&input, window, cx);
        input.read(cx).focus_handle().focus(window, cx);
        self.editor = Some(NameEditor {
            action,
            input,
            _subscription: subscription,
        });
        self.error = None;
        cx.notify();
    }

    fn submit_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closed
            || !self.client.is_connected()
            || self.mutating
            || self.prompt_pending
            || self.prompts.is_busy()
            || self.prompts.is_blocked()
        {
            return;
        }
        let Some(editor) = &self.editor else {
            return;
        };
        let input = editor.input.read(cx);
        if input.has_pending_input() || input.validation_message().is_some() {
            return;
        }
        let name = input.value().to_owned();
        input.focus_handle().focus(window, cx);
        let operation = match &editor.action {
            NameAction::Download { id, .. } => {
                self.submit_download_name(*id, &name, window, cx);
                return;
            }
            _ if self.loading() || !self.directory_ready => return,
            _ if !valid_remote_name(&name) => {
                self.error =
                    Some(i18n_key::TERMINAL_NAMES_MUST_NOT_BE_EMPTY_OR_OR_CONTAIN_OR_NUL.into());
                cx.notify();
                return;
            }
            NameAction::CreateDirectory { directory } => {
                Mutation::CreateDirectory(remote_join(directory, &name))
            }
            NameAction::Rename { entry, .. } if entry.name == name => {
                self.cancel_name(window, cx);
                return;
            }
            NameAction::Rename { entry, directory } => Mutation::Rename {
                old: entry.path.clone(),
                new: remote_join(directory, &name),
            },
        };
        editor
            .input
            .update(cx, |input, cx| input.set_read_only(true, cx));
        self.mutate(operation, cx);
    }

    fn cancel_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mutating {
            return;
        }
        self.close_name_editor(window, cx);
        self.refresh_completed_uploads(cx);
        cx.notify();
    }

    fn close_name_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor = None;
        self.error = None;
        self.focus_handle(cx).focus(window, cx);
    }

    fn confirm_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closed
            || !self.client.is_connected()
            || !self.directory_ready
            || self.loading()
            || self.mutating
            || self.prompt_pending
            || self.editor.is_some()
        {
            return;
        }
        let entries = self.selected_entries();
        if entries.is_empty() {
            return;
        }
        let Some(permit) = self.prompts.acquire() else {
            return;
        };
        let names = entries
            .iter()
            .take(5)
            .map(|entry| display_name(&entry.name))
            .collect::<Vec<_>>()
            .join("\n");
        let more = if entries.len() > 5 {
            rustterm::trf!(
                i18n_key::SFTP_ADDITIONAL_ITEM_COUNT,
                count = entries.len() - 5
            )
        } else {
            String::new()
        };
        let detail = rustterm::trf!(
            i18n_key::SFTP_NAMES_MORE_THIS_CANNOT_BE_UNDONE_ONLY_FILES_AND_EMPTY,
            directory = escaped_name(&self.directory).into_owned(),
            names = names,
            more = more
        );
        self.prompt_pending = true;
        let generation = self.generation;
        let answer = window.prompt(
            PromptLevel::Warning,
            &rustterm::trf!(
                i18n_key::SFTP_DELETE_SELECTED_CONFIRMATION,
                count = entries.len()
            ),
            Some(&self.terminal.read(cx).operation_detail(&detail)),
            &[
                gpui::PromptButton::cancel(tr(i18n_key::COMMON_CANCEL)),
                gpui::PromptButton::new(tr(i18n_key::COMMON_DELETE)),
            ],
            cx,
        );
        cx.spawn(async move |this, cx| {
            let confirmed = answer.await == Ok(1);
            let _ = this.update(cx, |this, cx| {
                if generation != this.generation {
                    return;
                }
                let confirmed = confirmed && permit.is_valid();
                drop(permit);
                this.prompt_pending = false;
                if confirmed && !this.closed && this.client.is_connected() {
                    this.mutate(Mutation::Delete(entries), cx);
                }
                this.refresh_completed_uploads(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn mutate(&mut self, operation: Mutation, cx: &mut Context<Self>) {
        if self.mutating || self.closed {
            return;
        }
        self.mutating = true;
        self.cancel_path_edit(cx);
        self.error = None;
        self.notice = None;
        let client = self.client.clone();
        let task = cx.background_executor().spawn(async move {
            let mut removed = BTreeSet::new();
            let result = match operation {
                Mutation::CreateDirectory(path) => client
                    .mkdir(&path)
                    .await
                    .map(|()| Some(path))
                    .map_err(|error| {
                        rustterm::i18n::Message::with_arg(
                            i18n_key::SFTP_COULD_NOT_CREATE_FOLDER_ERROR,
                            "error",
                            rustterm::i18n::Message::from_error(error),
                        )
                    }),
                Mutation::Rename { old, new } => client
                    .rename(&old, &new)
                    .await
                    .map(|()| Some(new))
                    .map_err(|error| {
                        rustterm::i18n::Message::with_arg(
                            i18n_key::SFTP_COULD_NOT_RENAME_ITEM_ERROR,
                            "error",
                            rustterm::i18n::Message::from_error(error),
                        )
                    }),
                Mutation::Delete(entries) => {
                    let mut failed = Vec::new();
                    for entry in entries {
                        if let Err(error) = client
                            .remove(&entry.path, entry.is_dir && !entry.is_symlink)
                            .await
                        {
                            failed.push(format!("{}: {error}", display_name(&entry.name)));
                        } else {
                            removed.insert(entry.path);
                        }
                    }
                    if failed.is_empty() {
                        Ok(None)
                    } else {
                        let mut errors = failed
                            .iter()
                            .take(5)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join("\n");
                        if failed.len() > 5 {
                            errors.push_str(&rustterm::trf!(
                                i18n_key::SFTP_ADDITIONAL_ITEM_COUNT,
                                count = failed.len() - 5,
                            ));
                        }
                        Err(rustterm::i18n::Message::with_arg(
                            i18n_key::SFTP_SOME_ITEMS_COULD_NOT_BE_DELETED_ERRORS,
                            "errors",
                            errors,
                        ))
                    }
                }
            };
            (result, removed)
        });
        let view = cx.weak_entity();
        let generation = self.generation;
        self.mutation_task = Some(TerminalView::complete_in_current_window(
            &self.terminal,
            task,
            cx,
            move |(result, removed), window, cx| {
                let _ = view.update(cx, |this, cx| {
                    if !this.closed && this.generation == generation {
                        // A partial delete still retires links to each removed destination.
                        this.queue.forget_uploads(&removed);
                        this.finish_mutation(result, window, cx);
                    }
                });
            },
        ));
        cx.notify();
    }

    fn finish_mutation(
        &mut self,
        result: Result<Option<String>, rustterm::i18n::Message>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mutating = false;
        match result {
            Ok(path) => {
                if let Some(editor) = self.editor.take() {
                    if let NameAction::Rename { entry, directory } = &editor.action
                        && let Some(new) = path.as_deref()
                    {
                        self.history.renamed(directory, entry, new);
                        self.queue.renamed(entry, new);
                    }
                    if editor.input.read(cx).focus_handle().is_focused(window) {
                        self.focus_handle(cx).focus(window, cx);
                    }
                }
                let selected = path.and_then(|path| path.rsplit('/').next().map(str::to_owned));
                self.refresh_directory_selecting(selected, cx);
                self.notice = Some(i18n_key::TERMINAL_FILE_OPERATION_COMPLETED.into());
            }
            Err(error) => {
                if let Some(editor) = &self.editor {
                    editor
                        .input
                        .update(cx, |input, cx| input.set_read_only(false, cx));
                } else {
                    // A multi-item delete can partially succeed.
                    self.refresh_directory(cx);
                }
                self.error = Some(error);
            }
        }
        cx.notify();
    }

    fn enqueue(&mut self, jobs: Vec<picker::TransferJob>, cx: &mut Context<Self>) {
        if self.closed || !self.client.is_connected() || jobs.is_empty() {
            return;
        }
        if !self.queue.enqueue(jobs, SftpConflictPolicy::ask()) {
            self.error = Some(rustterm::i18n::Message::with_arg(
                i18n_key::SFTP_QUEUE_FULL,
                "limit",
                MAX_TRANSFER_ROWS,
            ));
            return;
        }
        self.error = None;
        self.notice = None;
        self.drive_queue(self.queue.summary_batch, cx);
    }

    fn drive_queue(&mut self, target: Option<usize>, cx: &mut Context<Self>) {
        self.select_transfer_page(TransferPage::Queue, target);
        self.queue
            .poll(self.client.is_connected().then_some(&self.client));
        self.progress_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                let keep = this
                    .update(cx, |this, cx| this.poll_transfers(cx))
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));
        cx.emit(FileTransferEvent::Updated);
        cx.notify();
    }

    fn poll_transfers(&mut self, cx: &mut Context<Self>) -> bool {
        if self.closed {
            return false;
        }
        let changed = self
            .queue
            .poll(self.client.is_connected().then_some(&self.client));
        let conflict_changed = self.sync_conflict_review();
        self.refresh_completed_uploads(cx);
        if changed || conflict_changed {
            cx.emit(FileTransferEvent::Updated);
            cx.notify();
        }
        self.queue.has_work()
    }

    fn selection_error(&self, action: SelectionAction) -> Option<rustterm::i18n::Message> {
        match action {
            SelectionAction::Download => self.download_error(),
            // Multiple paths share a line-delimited clipboard format.
            SelectionAction::CopyPaths => (self.selected.len() > 1
                && self.selected.iter().any(|&i| {
                    self.entries
                        .get(i)
                        .is_some_and(|entry| entry.path.contains(['\r', '\n']))
                }))
            .then(|| i18n_key::SFTP_MULTILINE_PATH.into()),
        }
    }

    fn check_selection(&mut self, action: SelectionAction, cx: &mut Context<Self>) -> bool {
        if self.selection_error(action).is_none() {
            return true;
        }
        self.blocked_selection = Some(action);
        self.error = None;
        cx.notify();
        false
    }

    fn visible_error(&self) -> Option<rustterm::i18n::Message> {
        self.path_error
            .as_ref()
            .or(self.error.as_ref())
            .cloned()
            .or_else(|| {
                if self.search.is_previewing() {
                    return None;
                }
                self.selection_error(self.blocked_selection?)
            })
    }

    fn queue_prompt_permit(&self, cx: &App) -> Option<PromptPermit> {
        // Moving focus to a dialog cancels a paste or IME composition.
        if self.has_pending_input(cx) {
            return None;
        }
        self.prompts.acquire()
    }

    fn show_transfer_error(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.queue.rows.iter().find(|row| row.id == id) else {
            return;
        };
        let SftpTransferState::Failed(error) = &row.progress.state else {
            return;
        };
        let detail = row.path_hint();
        let Some(permit) = self.queue_prompt_permit(cx) else {
            return;
        };
        self.prompt_pending = true;
        let answer = ui::prompt::transfer_details(
            tr(i18n_key::TERMINAL_FILE_TRANSFER_FAILED),
            &detail,
            Some(error),
            window,
            cx,
        );
        cx.spawn(async move |this, cx| {
            let _ = answer.await;
            drop(permit);
            let _ = this.update(cx, |this, cx| {
                this.prompt_pending = false;
                this.refresh_completed_uploads(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn cancel_all(&mut self) {
        if self
            .editor
            .as_ref()
            .is_some_and(|editor| matches!(editor.action, NameAction::Download { .. }))
        {
            self.editor = None;
        }
        self.queue.cancel_all();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompt_pending
            || self.prompts.is_busy()
            || self.prompts.is_blocked()
            || self.has_pending_input(cx)
        {
            return;
        }
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        let command =
            (modifiers.control || modifiers.platform) && !modifiers.alt && !modifiers.shift;
        let list_focused = self.search.query.read(cx).focus_handle().is_focused(window);
        let path_focused = self.path_controls.contains_focused(window, cx);
        let browsing = list_focused || (path_focused && !self.editing_path(cx));
        if self.menu.is_none()
            && list_focused
            && ui::speed_search::handle_rejected_key(&self.search.query, event, window, cx)
        {
            return;
        }
        let searching = ui::speed_search::active(&self.search.query, window, cx);
        if crate::app::clipboard::copy_shortcut(&event.keystroke, command)
            && (self.menu.is_some() || (list_focused && !searching))
        {
            if !event.is_held {
                self.copy_selection(window, cx);
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if let Some(menu) = self.menu.as_ref() {
            self.menu_key_down(menu.target, event, window, cx);
            return;
        }
        if crate::app::text_input::alt_gr_text(&event.keystroke).is_some() {
            return;
        }
        if key == "escape" && ui::popup::command_key(event).is_none() {
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if key == "escape" {
            if searching {
                self.cancel_file_search(cx);
                cx.notify();
            } else if self.editor.is_some() {
                self.cancel_name(window, cx);
            } else if path_focused {
                self.cancel_path_edit(cx);
                self.focus_handle(cx).focus(window, cx);
            } else if list_focused && self.history.origin().is_some() {
                if !self.loading() {
                    self.travel(NavigationDirection::Back, window, cx);
                }
            } else {
                cx.emit(FileTransferEvent::Hide);
            }
        } else if browsing && opens_parent_folder(&event.keystroke) {
            if !event.is_held {
                self.visit_parent(window, cx);
            }
        } else if browsing && modifiers == gpui::Modifiers::alt() && matches!(key, "left" | "right")
        {
            if !event.is_held {
                self.travel(
                    if key == "left" {
                        NavigationDirection::Back
                    } else {
                        NavigationDirection::Forward
                    },
                    window,
                    cx,
                );
            }
        } else if command && key == "l" {
            self.begin_path_edit(window, cx);
        } else if list_focused
            && ((key == "menu" && !modifiers.modified())
                || (key == "f10" && modifiers == gpui::Modifiers::shift()))
        {
            if !event.is_held {
                self.activate_listing(true, window, cx);
            }
        } else if key == "f5"
            && modifiers == gpui::Modifiers::default()
            && (list_focused || path_focused)
        {
            if !event.is_held {
                self.refresh_directory(cx);
            }
        } else if list_focused && matches!(key, "enter" | "return") {
            if !event.is_held && !modifiers.modified() {
                self.activate_listing(false, window, cx);
            }
        } else if !list_focused || self.loading() || self.mutating {
            return;
        } else if searching {
            if modifiers.modified() || !ui::speed_search::navigation_key(key) {
                return;
            }
            let current = self.search.current();
            if ui::can_move_selection(event, current) {
                let index = ui::speed_search::destination(
                    key,
                    self.search.matches.rows(),
                    current,
                    ui::page_rows(&self.scroll, FILE_ROW_HEIGHT),
                );
                self.preview_match(index);
                cx.notify();
            }
        } else if key == "a" && command {
            let count = self.entries.len();
            self.edit_selection().extend(0..count);
            self.anchor = Some(0);
            self.cursor = count.checked_sub(1);
            cx.notify();
        } else if !modifiers.modified() || (modifiers.shift && !modifiers.alt) {
            let cursor = self.cursor.or_else(|| {
                ui::opposite_selection_edge(self.anchor?, self.selected.iter().copied())
            });
            let page = ui::page_rows(&self.scroll, FILE_ROW_HEIGHT);
            let Some(index) = ui::list_destination(key, cursor, self.entries.len(), page) else {
                return;
            };
            if ui::can_move_selection(event, self.cursor) {
                if modifiers.shift {
                    self.select_range(cursor.unwrap_or(0), index, modifiers);
                    self.cursor = Some(index);
                } else {
                    self.select_only(Some(index));
                }
                self.scroll
                    .scroll_to_item(index, ui::navigation_scroll(key));
                cx.notify();
            }
        } else {
            return;
        }
        cx.stop_propagation();
        window.prevent_default();
    }

    fn session_unavailable(&self) -> Option<&'static str> {
        if self.closed || !self.client.is_connected() {
            Some(i18n_key::CONNECTIONS_THE_SSH_CONNECTION_IS_DISCONNECTED)
        } else if self.prompt_pending || self.prompts.is_busy() || self.prompts.is_blocked() {
            Some(i18n_key::COMMON_FINISH_THE_OPEN_DIALOG_FIRST)
        } else if self.mutating {
            Some(i18n_key::COMMON_WAIT_FOR_THE_CURRENT_FILE_OPERATION_TO_FINISH)
        } else if self.editor.is_some() {
            Some(i18n_key::SFTP_FINISH_EDITING_BEFORE_CHANGING_FOLDERS)
        } else {
            None
        }
    }

    // Back and Forward require an idle session, even when the current
    // folder has disappeared. File actions also require a valid listing.
    fn busy_or_unavailable(&self) -> Option<&'static str> {
        self.session_unavailable()
            .or_else(|| self.loading().then_some(i18n_key::COMMON_LOADING_DIRECTORY))
    }

    fn can_visit_parent(&self, cx: &App) -> bool {
        self.busy_or_unavailable().is_none()
            && !self.has_pending_input(cx)
            && self
                .last_browsed_directory()
                .is_some_and(|path| path != "/")
    }

    fn visit_parent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_visit_parent(cx) {
            self.focus_handle(cx).focus(window, cx);
            self.navigate(remote_parent(&self.directory), cx);
        }
    }

    fn listing_unavailable(&self) -> Option<&'static str> {
        self.busy_or_unavailable().or_else(|| {
            (!self.directory_ready).then_some(i18n_key::COMMON_OPEN_A_REMOTE_DIRECTORY_FIRST)
        })
    }
}

impl Focusable for FileTransferView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        let input = if let Some(editor) = &self.editor {
            &editor.input
        } else {
            &self.search.query
        };
        input.read(cx).focus_handle()
    }
}

impl Drop for FileTransferView {
    fn drop(&mut self) {
        self.cancel_all();
    }
}

impl FileTransferView {
    fn directory_location(
        &self,
        window: &Window,
        rendering: ui::RenderPolicy,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let navigation_unavailable = self.session_unavailable();
        let active_search = ui::speed_search::active(&self.search.query, window, cx);
        let match_number = self
            .search
            .current()
            .and_then(|i| self.search.matches.rows().binary_search(&i).ok())
            .map_or(0, |i| i + 1);
        let editing_path = self.editing_path(cx);
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .gap_1()
            .when(self.wide && !editing_path, |bar| {
                bar.children(self.history_buttons(cx))
            })
            .child(
                ui::icon_button_enabled(
                    "remote-parent",
                    Icon::ChevronUp,
                    navigation_unavailable.unwrap_or(i18n_key::TERMINAL_PARENT_FOLDER),
                    self.can_visit_parent(cx),
                )
                .debug_selector(|| "sftp-parent".into())
                .map(|button| self.keep_editor_focus(button, cx))
                .on_click(cx.listener(|this, _, window, cx| this.visit_parent(window, cx))),
            )
            .child(
                div()
                    .id("remote-path-controls")
                    .track_focus(&self.path_controls)
                    .flex()
                    .items_center()
                    .flex_1()
                    .min_w_0()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .debug_selector(|| "sftp-address".into())
                            .flex_1()
                            .min_w_0()
                            .child(self.path_input.clone()),
                    )
                    .child(
                        ui::icon_button_enabled(
                            "remote-edit-path",
                            if editing_path {
                                Icon::Enter
                            } else {
                                Icon::Edit
                            },
                            navigation_unavailable.unwrap_or(if editing_path {
                                i18n_key::COMMON_GO
                            } else {
                                i18n_key::SFTP_EDIT_REMOTE_PATH
                            }),
                            navigation_unavailable.is_none(),
                        )
                        .debug_selector(|| "sftp-edit-path".into())
                        .map(ui::preserve_input_focus)
                        .on_click(ui::first_click(
                            cx,
                            |this, window, cx| {
                                if this.editing_path(cx) {
                                    this.submit_path(window, cx);
                                } else {
                                    this.begin_path_edit(window, cx);
                                }
                            },
                        )),
                    ),
            )
            .child(
                ui::icon_button_with_reason(
                    "remote-location",
                    Icon::Refresh,
                    i18n_key::TERMINAL_REFRESH_F5,
                    self.busy_or_unavailable(),
                )
                .debug_selector(|| "sftp-refresh".into())
                .map(|button| self.keep_editor_focus(button, cx))
                .on_click(cx.listener(|this, _, _, cx| this.refresh_directory(cx))),
            )
            .child(ui::speed_search::field(
                rendering,
                &self.search.query,
                active_search,
                match_number,
                self.search.matches.rows().len(),
                4.,
            ))
    }

    fn render_directory(
        &self,
        panel: gpui::Stateful<gpui::Div>,
        current: Option<usize>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let header = self
            .drop_header(cx)
            .unwrap_or_else(|| self.listing_header(cx));
        let listing = if self.entries.is_empty() {
            ui::empty_state(
                Icon::Folder,
                if self.loading() {
                    tr(i18n_key::TERMINAL_LOADING_FILES)
                } else if !self.directory_ready {
                    tr(i18n_key::TERMINAL_COULD_NOT_READ_THIS_DIRECTORY_CHANGE_THE_PATH_AND_TRY)
                } else {
                    tr(i18n_key::TERMINAL_THIS_DIRECTORY_IS_EMPTY)
                },
            )
            .id("sftp-empty-directory")
            .track_scroll(&self.scroll.0.borrow().base_handle)
            .flex_1()
        } else {
            ui::keep_uniform_selection_visible(&self.scroll, current, px(FILE_ROW_HEIGHT));
            div()
                .id("sftp-directory-entries")
                .relative()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .pr(px(ui::SCROLLBAR_WIDTH))
                .child(
                    uniform_list(
                        "remote-files",
                        self.entries.len(),
                        cx.processor(
                            |this, range: std::ops::Range<usize>, _, cx| -> Vec<AnyElement> {
                                range.map(|index| this.render_row(index, cx)).collect()
                            },
                        ),
                    )
                    .map(ui::preserve_scroll_axes)
                    .track_scroll(&self.scroll)
                    .w_full()
                    .h_full()
                    .min_w_0()
                    .min_h_0(),
                )
                .child(ui::scrollbars(
                    "sftp-files-scrollbar",
                    None,
                    Some(self.scroll.0.borrow().base_handle.clone()),
                ))
        };
        let generation = self.generation;
        let listing = self
            .drop_zone(listing, cx)
            .on_scroll(cx.listener(|this, _, _, _| this.first_click = None))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    // Rows and scrollbars consume their own presses.
                    if !event.modifiers.modified() && this.listing_unavailable().is_none() {
                        this.first_click = None;
                        this.finish_file_search(cx);
                        this.select_only(None);
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.open_listing_menu(None, generation, event.position, window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                }),
            );
        panel.child(header).child(listing)
    }

    fn directory_footer(
        &self,
        current: Option<usize>,
        selected: usize,
    ) -> impl IntoElement + use<> {
        let modified = (selected == 1 && !self.loading() && !self.mutating)
            .then(|| self.entries.get(current?)?.modified)
            .flatten();
        ui::dock_footer()
            .id("file-status")
            .debug_selector(move || format!("sftp-selected-count-{selected}"))
            .tooltip(ui::hint(tr(i18n_key::SFTP_FILE_LIST_HELP)))
            .child(div().flex_1().min_w_0().truncate().child(if self.mutating {
                tr(i18n_key::TERMINAL_PROCESSING_FILE_OPERATION).into()
            } else if self.loading() && !self.entries.is_empty() {
                tr(i18n_key::TERMINAL_LOADING_FILES).into()
            } else {
                rustterm::trf!(
                    i18n_key::SFTP_SELECTED_ITEM_COUNT,
                    count = self.entries.len(),
                    selected = selected
                )
            }))
            .when_some(modified, |bar, seconds| {
                bar.child(
                    div()
                        .debug_selector(|| "sftp-selection-modified".into())
                        .flex_shrink_0()
                        .child(format!(
                            "{} {}",
                            tr(i18n_key::SFTP_MODIFIED),
                            ui::file_sort::modified_time(Some(seconds), false)
                        )),
                )
            })
    }
}

impl Render for FileTransferView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A file double-click and a pending conflict button press both end on deactivation.
        let active = window.is_window_active();
        if !active {
            self.first_click = None;
        }
        let rendering = ui::RenderPolicy::for_window(window, cx);
        if self.drop_target.is_some() && (!cx.has_active_drag() || !self.accepts_drop(cx)) {
            self.end_drag(cx);
        }
        if self
            .menu
            .as_ref()
            .is_some_and(|menu| !menu.target.is_current(self))
        {
            self.dismiss_menu(window, cx);
        }
        self.navigate_pending(cx);
        self.refresh_completed_uploads(cx);
        let path_bar = ui::dock_toolbar()
            .child(self.directory_location(window, rendering, cx))
            .child(self.follow_button(cx))
            .child(
                icon_button(
                    "file-actions",
                    Icon::More,
                    i18n_key::WORKSPACE_MORE_FILE_ACTIONS,
                )
                .map(|button| self.keep_editor_focus(button, cx))
                .relative()
                .child(ui::popup::measure_button(cx, |this, bounds| {
                    this.menu_button.replace(bounds) != Some(bounds) && this.panel_menu_open()
                }))
                .when(self.panel_menu_open(), |d| d.bg(rgb(ui::colors().selected)))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_panel_menu(window, cx);
                })),
            );
        let mut panel = div()
            .id(("sftp-files", usize::from(active)))
            .child(ui::popup::measure_button(cx, |this, bounds| {
                this.menu_panel.replace(bounds) != Some(bounds) && this.panel_menu_open()
            }))
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(rgb(ui::colors().surface))
            .text_color(rgb(ui::colors().text))
            .text_size(px(12.))
            .track_focus(&self.focus)
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _, window, cx| {
                    this.travel(NavigationDirection::Back, window, cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _, window, cx| {
                    this.travel(NavigationDirection::Forward, window, cx);
                    cx.stop_propagation();
                }),
            )
            .capture_key_down(cx.listener(|this, event, window, cx| {
                if this.search.query.read(cx).focus_handle().is_focused(window) {
                    this.key_down(event, window, cx);
                }
            }))
            .on_key_down(cx.listener(|this, event, window, cx| {
                if !this.search.query.read(cx).focus_handle().is_focused(window) {
                    this.key_down(event, window, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    // Inputs stop propagation themselves. Clicking empty chrome or
                    // a toolbar action makes this dock the keyboard destination.
                    this.focus_handle(cx).focus(window, cx);
                    cx.stop_propagation();
                }),
            )
            .child(path_bar);
        if let Some(editor) = &self.editor {
            panel = panel.child(
                div()
                    .min_h(px(36.))
                    .py(px(4.))
                    .flex_shrink_0()
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .bg(rgb(ui::colors().surface))
                    .child(match editor.action {
                        NameAction::CreateDirectory { .. } => tr(i18n_key::TERMINAL_FOLDER_NAME),
                        NameAction::Rename { .. } => tr(i18n_key::TERMINAL_NEW_NAME),
                        NameAction::Download { .. } => tr(i18n_key::SFTP_LOCAL_NAME),
                    })
                    .child(div().flex_1().min_w_0().child(editor.input.clone()))
                    .child(
                        ui::text_button_enabled(
                            "commit-name",
                            i18n_key::COMMON_OK,
                            ButtonStyle::Primary,
                            !self.mutating && editor.input.read(cx).validation_message().is_none(),
                        )
                        .debug_selector(|| "sftp-commit-name".into())
                        .map(ui::preserve_input_focus)
                        .on_click(cx.listener(|this, _, window, cx| this.submit_name(window, cx))),
                    )
                    .child(
                        ui::text_button_enabled(
                            "cancel-name",
                            i18n_key::COMMON_CANCEL,
                            ButtonStyle::Neutral,
                            !self.mutating,
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.cancel_name(window, cx))),
                    ),
            );
        }
        let (current, selected) = self.listing_selection();
        panel = self.render_directory(panel, current, cx);
        if !self.queue.rows.is_empty() {
            panel = panel.child(self.render_transfers(cx));
        }
        let error = self.visible_error();
        if error.is_none() && !self.search.is_previewing() {
            self.blocked_selection = None;
        }
        if let Some(error) = error {
            panel = panel.child(
                ui::feedback(error.render(), true)
                    .id("sftp-error")
                    .debug_selector(|| "sftp-error".into())
                    .max_h(px(96.))
                    .overflow_y_scroll()
                    .map(ui::preserve_scroll_axes)
                    .map(|content| ui::scrollable(content, None)),
            );
        } else if let Some(notice) = &self.notice {
            panel = panel.child(
                div()
                    .px(px(10.))
                    .py(px(4.))
                    .flex_shrink_0()
                    .text_color(rgb(ui::colors().success))
                    .child(notice.render()),
            );
        }
        panel
            .child(self.directory_footer(current, selected))
            .when_some(self.menu.as_ref(), |p, menu| {
                p.child(self.render_file_actions(menu, rendering, cx))
            })
    }
}

fn transfer_counts(files: usize, skipped: usize) -> String {
    rustterm::trf!(
        i18n_key::SFTP_TRANSFER_COUNTS,
        files = files,
        skipped = skipped
    )
}

fn completed_batch_counts<'a>(
    states: impl Iterator<Item = &'a SftpTransferState>,
) -> Option<(usize, usize)> {
    let mut rows = 0;
    let mut totals = (0, 0);
    for state in states {
        let SftpTransferState::Completed(outcome) = state else {
            return None;
        };
        let (files, skipped) = outcome.counts();
        totals.0 += files;
        totals.1 += skipped;
        rows += 1;
    }
    (rows > 1).then_some(totals)
}

fn batch_download_folder<'a>(
    mut locations: impl Iterator<Item = &'a DownloadLocation>,
) -> Option<DownloadLocation> {
    let parent = locations.next()?.path().parent()?;
    let same_parent = |item: &DownloadLocation| item.path().parent() == Some(parent);
    (same_parent(locations.next()?) && locations.all(same_parent))
        .then(|| DownloadLocation::Directory(parent.to_owned()))
}

fn transfer_activity<'a>(states: impl Iterator<Item = &'a SftpTransferState>) -> (usize, usize) {
    let mut pending = 0;
    let mut failed = 0;
    for state in states {
        match state {
            SftpTransferState::Failed(_) => {
                pending += 1;
                failed += 1;
            }
            SftpTransferState::Queued
            | SftpTransferState::Running
            | SftpTransferState::Conflict(_) => pending += 1,
            SftpTransferState::Completed(_) | SftpTransferState::Cancelled => {}
        }
    }
    (pending, failed)
}

fn finished(state: &SftpTransferState) -> bool {
    matches!(
        state,
        SftpTransferState::Completed(_)
            | SftpTransferState::Cancelled
            | SftpTransferState::Failed(_)
    )
}

fn valid_remote_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['\0', '/'])
}

fn remote_join(directory: &str, name: &str) -> String {
    format!("{}/{name}", directory.trim_end_matches('/'))
}

fn opens_parent_folder(key: &gpui::Keystroke) -> bool {
    key.key == "up" && key.modifiers == gpui::Modifiers::alt()
}

fn remote_parent(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rsplit_once('/') {
        Some(("", _)) => "/".into(),
        Some((parent, _)) => parent.into(),
        None if path.starts_with('/') => "/".into(),
        None => ".".into(),
    }
}

pub(super) fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024. * 1024.))
    } else {
        format!("{:.1} GiB", bytes as f64 / (1024. * 1024. * 1024.))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn deletion_identifies_the_active_ssh_host_and_remote_files(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        files.update_in(cx, |view, window, cx| {
            view.directory = "/var/log".into();
            view.directory_ready = true;
            view.listing_task = None;
            view.entries = vec![SftpEntry {
                name: "service.log".into(),
                path: "/var/log/service.log".into(),
                is_dir: false,
                is_symlink: false,
                size: 0,
                modified: None,
            }];
            view.selected = BTreeSet::from([0]);
            view.confirm_delete(window, cx);
        });
        let (_, detail) = cx.cx.pending_prompt().unwrap();
        assert!(detail.contains("/var/log") && detail.contains("service.log"));
        assert!(detail.contains("Files · test@127.0.0.1:"), "{detail}");
        cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_CANCEL));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn typing_in_the_rename_editor_replaces_the_stem_or_the_whole_directory_name() {
        gpui_platform::headless().run(|cx| {
            for (name, is_dir, expected) in [
                ("报告.pdf", false, "summary.pdf"),
                ("backup.TAR.GZ", false, "summary.TAR.GZ"),
                (".profile", false, "summary"),
                ("logs.2026", true, "summary"),
            ] {
                let entry = SftpEntry {
                    name: name.into(),
                    path: format!("/{name}"),
                    is_dir,
                    is_symlink: false,
                    size: 0,
                    modified: None,
                };
                let action = NameAction::Rename {
                    entry,
                    directory: "/".into(),
                };
                let input = cx.new(|cx| action.input(cx));
                input.update(cx, |input, cx| input.insert_text("summary", cx));
                assert_eq!(input.read(cx).value(), expected);
            }
            cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
        });
    }

    #[test]
    fn cancelling_a_directory_download_does_not_enqueue_its_deferred_children() {
        let directory = PathBuf::from("destination");
        let entry = SftpEntry {
            name: "x:y".into(),
            path: "/remote/x:y".into(),
            is_dir: false,
            is_symlink: false,
            size: 0,
            modified: None,
        };
        let mut row = TransferRow::new(
            1,
            1,
            TransferJob {
                direction: Direction::Download,
                name: "remote".into(),
                remote: "/remote".into(),
                local: LocalTarget::Ready(directory.clone()),
            },
            SftpConflictPolicy::Rename,
        );
        row.cancel_requested = true;
        let mut queue = TransferQueue::default();
        let complete = SftpTransferProgress {
            bytes_done: 0,
            total_bytes: Some(0),
            state: SftpTransferState::Completed(SftpTransferOutcome::Transferred {
                name: "remote".into(),
                files: 0,
                skipped: 0,
                needs_names: vec![(directory, entry)].into(),
            }),
        };
        row.update_progress(complete.clone(), &mut queue.plans);
        assert!(!queue.publish_deferred_downloads());
        row.cancel_requested = false;
        row.update_progress(complete, &mut queue.plans);
        assert!(queue.publish_deferred_downloads());
        assert_eq!(queue.rows.len(), 1);
        assert_eq!(queue.rows[0].remote, "/remote/x:y");
    }

    #[test]
    fn interrupted_transfers_remain_visible_as_failures_but_explicit_cancellation_is_final() {
        for user_cancel in [false, true] {
            let mut row = TransferRow::new(
                7,
                2,
                TransferJob {
                    name: "build.zip".into(),
                    remote: "/out/build.zip".into(),
                    local: LocalTarget::Ready("build.zip".into()),
                    direction: Direction::Download,
                },
                SftpConflictPolicy::Rename,
            );
            row.cancel_requested = user_cancel;
            row.update_progress(
                SftpTransferProgress {
                    bytes_done: 128,
                    total_bytes: Some(1024),
                    state: SftpTransferState::Cancelled,
                },
                &mut queue::TransferPlans::default(),
            );
            assert_eq!(row.progress.bytes_done, 128);
            assert_eq!(
                transfer_activity([&row.progress.state].into_iter()),
                if user_cancel { (0, 0) } else { (1, 1) }
            );
        }
    }

    #[test]
    fn transfer_hint_distinguishes_paths_and_uses_the_final_destination() {
        let mut row = TransferRow::new(
            1,
            1,
            TransferJob {
                name: "data.csv".into(),
                remote: "/exports/daily/data.csv".into(),
                local: LocalTarget::Ready("downloads/data.csv".into()),
                direction: Direction::Download,
            },
            SftpConflictPolicy::Rename,
        );
        row.reveal = Some(RevealLocation::Local(DownloadLocation::File(
            "downloads/data (1).csv".into(),
        )));
        let paths = row.path_hint();
        assert!(
            paths.contains("/exports/daily/data.csv") && paths.contains("downloads/data (1).csv"),
            "{paths}"
        );
        row.reveal = None;
        row.direction = Direction::Upload;
        row.finish_locally(
            SftpTransferState::Completed(SftpTransferOutcome::Transferred {
                name: "data (2).csv".into(),
                files: 1,
                skipped: 0,
                needs_names: Default::default(),
            }),
            &mut queue::TransferPlans::default(),
        );
        let paths = row.path_hint();
        assert!(
            paths.contains("/exports/daily/data (2).csv") && paths.contains("downloads/data.csv"),
            "{paths}"
        );
        row.remote = "/exports/line\nbreak/data.csv".into();
        assert!(row.path_hint().contains(r"/exports/line\nbreak/"));
    }

    #[test]
    fn background_transfer_activity_excludes_finished_history_and_keeps_failures() {
        let skipped = SftpTransferState::Completed(SftpTransferOutcome::Skipped);
        let cancelled = SftpTransferState::Cancelled;
        let failed = SftpTransferState::Failed("interrupted".into());
        assert_eq!(
            transfer_activity([&skipped, &cancelled, &failed].into_iter()),
            (1, 1)
        );
        assert_eq!(
            transfer_activity(
                [
                    &skipped,
                    &SftpTransferState::Queued,
                    &failed,
                    &SftpTransferState::Running
                ]
                .into_iter()
            ),
            (3, 1)
        );
        assert_eq!(
            transfer_activity([&skipped, &cancelled].into_iter()),
            (0, 0)
        );
    }

    #[test]
    fn transfer_batch_counts_completed_files_and_skips_only_after_all_rows_finish() {
        let copied = SftpTransferState::Completed(SftpTransferOutcome::Transferred {
            name: "logs".into(),
            files: 8,
            skipped: 1,
            needs_names: Default::default(),
        });
        let skipped = SftpTransferState::Completed(SftpTransferOutcome::Skipped);
        assert_eq!(
            completed_batch_counts([&copied, &skipped].into_iter()),
            Some((8, 2))
        );
        assert_eq!(
            completed_batch_counts([&copied, &SftpTransferState::Queued].into_iter()),
            None
        );
    }

    #[test]
    fn a_completed_batch_opens_the_shared_destination_of_multiple_downloads() {
        let parent = Path::new("Downloads");
        let first = DownloadLocation::File(parent.join("report (1).pdf"));
        let second = DownloadLocation::Directory(parent.join("logs"));
        let other = DownloadLocation::File(Path::new("Documents").join("report.pdf"));
        assert_eq!(
            batch_download_folder([&first, &second].into_iter()),
            Some(DownloadLocation::Directory(parent.into()))
        );
        assert_eq!(batch_download_folder([&first].into_iter()), None);
        assert_eq!(batch_download_folder([&first, &other].into_iter()), None);
        assert_eq!(
            batch_download_folder([&first, &second, &other].into_iter()),
            None
        );
    }

    #[test]
    fn download_names_cannot_escape_the_selected_directory() {
        for name in [
            "",
            ".",
            "..",
            "/tmp/file",
            "../file",
            "a/b",
            "a/",
            "a/.",
            "bad\0name",
        ] {
            assert!(
                local_transfer_path(Path::new("/chosen"), name).is_err(),
                "unexpected filename: {name:?}"
            );
            assert!(
                !valid_remote_name(name),
                "unexpected remote filename: {name:?}"
            );
        }
        for name in ["报告 2026.txt", ".profile", "name with spaces", "a..b"] {
            assert!(valid_remote_name(name));
            assert_eq!(
                local_transfer_path(Path::new("/chosen"), name)
                    .unwrap()
                    .parent(),
                Some(Path::new("/chosen"))
            );
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn linux_download_names_preserve_colons_and_backslashes() {
        for name in ["backup:2026", "a\\b", "C:report", "..\\report"] {
            assert!(valid_remote_name(name));
            let target = local_transfer_path(Path::new("/chosen"), name).unwrap();
            assert_eq!(target.parent(), Some(Path::new("/chosen")));
            assert_eq!(target.file_name().unwrap(), name);
        }
    }

    #[test]
    fn file_list_backspace_never_opens_the_parent_folder() {
        for key in ["backspace", "alt-backspace", "up", "ctrl-alt-up"] {
            assert!(
                !opens_parent_folder(&gpui::Keystroke::parse(key).unwrap()),
                "{key}"
            );
        }
        assert!(opens_parent_folder(
            &gpui::Keystroke::parse("alt-up").unwrap()
        ));
    }

    #[test]
    fn parent_navigation_stays_at_the_remote_root() {
        assert_eq!(remote_parent("/"), "/");
        assert_eq!(remote_parent("/home/user/"), "/home");
        assert_eq!(remote_parent("/home"), "/");
        assert_eq!(remote_parent("."), ".");
        assert_eq!(remote_join("/", "file"), "/file");
        assert_eq!(remote_join("/home/user/", "file"), "/home/user/file");
    }

    #[test]
    fn filenames_show_control_characters_without_mutating_operation_paths() {
        let name = "report\n\u{202e}txt";
        assert_eq!(display_name(name), "report\\n\\u{202e}txt");
        assert!(valid_remote_name(name));
        assert_eq!(remote_join("/data", name), format!("/data/{name}"));
        assert!(display_name(&"x".repeat(10_000)).chars().count() <= 513);
    }
}
