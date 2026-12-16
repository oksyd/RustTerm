//! SFTP browser for an already authenticated SSH session. All remote operations run
//! outside GPUI; only active transfers have a progress timer, and listings are virtualized.

use rustterm::i18n::messages as i18n_key;
mod actions;
mod listing;
mod navigation;
mod picker;
mod preview;

use actions::FileMenu;
use picker::{LocalTarget, TransferJob};

use crate::app::{
    download_location,
    interaction::PromptGate,
    terminal_view::TerminalView,
    text_input::{InputEvent, TextInput},
    ui::{self, ButtonStyle, Icon, display_name, escaped_name, icon_button, text_button},
};
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, PromptLevel, Render, ScrollStrategy, Subscription,
    Task, Timer, UniformListScrollHandle, Window, div, prelude::*, px, rgb, uniform_list,
};
use rustterm::i18n::tr;
use rustterm::session::{
    DownloadLocation, SftpClient, SftpConflictPolicy, SftpEntry, SftpError, SftpTransfer,
    SftpTransferOutcome, SftpTransferProgress, SftpTransferState, local_transfer_path,
    sftp_filename_parts,
};
use std::{
    collections::{BTreeSet, VecDeque},
    path::{Path, PathBuf},
    time::Duration,
};

const MAX_TRANSFER_ROWS: usize = 128;
const ACTIVE_TRANSFERS: usize = 2;
const FILE_ROW_HEIGHT: f32 = 28.;

#[derive(Clone, Copy, Debug)]
pub enum FileTransferEvent {
    Hide,
    Close,
    ToggleFollow,
    Updated,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    Upload,
    Download,
}

struct TransferRow {
    id: usize,
    batch: usize,
    name: String,
    local: LocalTarget,
    download_location: Option<DownloadLocation>,
    remote: String,
    direction: Direction,
    transfer: Option<SftpTransfer>,
    progress: SftpTransferProgress,
    cancel_requested: bool,
    policy: SftpConflictPolicy,
    retry: Option<SftpTransfer>,
}

impl TransferRow {
    fn progress_text(&self) -> String {
        match self.progress.total_bytes {
            Some(total) => format!(
                "{} / {}",
                format_bytes(self.progress.bytes_done),
                format_bytes(total)
            ),
            None => format_bytes(self.progress.bytes_done),
        }
    }

    fn new(id: usize, batch: usize, job: TransferJob, policy: SftpConflictPolicy) -> Self {
        Self {
            id,
            batch,
            name: job.name,
            local: job.local,
            download_location: None,
            remote: job.remote,
            direction: job.direction,
            transfer: None,
            progress: SftpTransferProgress {
                bytes_done: 0,
                total_bytes: None,
                state: SftpTransferState::Queued,
            },
            cancel_requested: false,
            policy,
            retry: None,
        }
    }

    fn waiting_for_name(&self) -> bool {
        matches!(self.local, LocalTarget::NeedsName { .. })
            && matches!(self.progress.state, SftpTransferState::Queued)
    }

    fn update_progress(
        &mut self,
        mut progress: SftpTransferProgress,
        deferred: &mut VecDeque<(usize, SftpConflictPolicy, TransferJob)>,
    ) -> bool {
        if let SftpTransferState::Completed(SftpTransferOutcome::Transferred {
            needs_names,
            skipped,
            ..
        }) = &mut progress.state
        {
            let pending = std::mem::take(needs_names);
            if self.cancel_requested {
                *skipped += pending.len();
            } else {
                deferred.extend(pending.iter().cloned().map(|(directory, entry)| {
                    (
                        self.batch,
                        self.policy,
                        TransferJob::needs_name(directory, entry),
                    )
                }));
            }
        }
        let uploaded = self.direction == Direction::Upload
            && matches!(
                progress.state,
                SftpTransferState::Completed(SftpTransferOutcome::Transferred { .. })
            );
        if matches!(progress.state, SftpTransferState::Completed(_)) {
            self.download_location = self
                .transfer
                .as_ref()
                .and_then(SftpTransfer::download_location)
                .cloned();
            self.transfer = None;
        }
        self.progress = progress;
        uploaded
    }

    fn path_hint(&self) -> String {
        let local = self.download_location.as_ref().map_or_else(
            || match &self.local {
                LocalTarget::Ready(path)
                | LocalTarget::NeedsName {
                    directory: path, ..
                } => path.as_path(),
            },
            DownloadLocation::path,
        );
        let renamed;
        let remote = if self.direction == Direction::Upload && self.displayed_name() != self.name {
            renamed = remote_join(&remote_parent(&self.remote), self.displayed_name());
            &renamed
        } else {
            &self.remote
        };
        let local = format!(
            "{} · {}",
            tr(i18n_key::SFTP_LOCAL_PATH),
            escaped_name(&local.to_string_lossy())
        );
        let remote = format!(
            "{} · {}",
            tr(i18n_key::TERMINAL_REMOTE_PATH),
            escaped_name(remote)
        );
        match self.direction {
            Direction::Upload => format!("{local}\n{remote}"),
            Direction::Download => format!("{remote}\n{local}"),
        }
    }

    fn displayed_name(&self) -> &str {
        match &self.progress.state {
            SftpTransferState::Completed(SftpTransferOutcome::Transferred { name, .. }) => name,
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

impl NameAction {
    fn input(&self, cx: &mut Context<TextInput>) -> TextInput {
        let mut input = TextInput::new(i18n_key::TERMINAL_ENTER_A_NAME, false, cx);
        input.set_compact(true, cx);
        let initial = match self {
            Self::CreateDirectory { .. } => None,
            Self::Rename { entry, .. } => Some((&entry.name, entry.is_dir)),
            Self::Download { name, is_dir, .. } => Some((name, *is_dir)),
        };
        if let Some((name, is_dir)) = initial {
            input.set_value(name, cx);
            let end = sftp_filename_parts(input.value(), is_dir).0.len();
            input.select_prefix(end, cx);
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

pub struct FileTransferView {
    client: SftpClient,
    terminal: Entity<TerminalView>,
    prompts: PromptGate,
    focus: FocusHandle,
    path_input: Entity<TextInput>,
    _window_subscriptions: [Subscription; 3],
    _connection_task: Task<()>,
    directory: String,
    pending_directory: Option<String>,
    path_controls: FocusHandle,
    history: navigation::DirectoryHistory,
    search: listing::FileSearch,
    sort: listing::FileSort,
    wide: bool,
    entries: Vec<SftpEntry>,
    selected: BTreeSet<usize>,
    anchor: Option<usize>,
    cursor: Option<usize>,
    generation: usize,
    loading: bool,
    directory_ready: bool,
    mutating: bool,
    prompt_pending: bool,
    closed: bool,
    followed_directory: Option<String>,
    menu: Option<FileMenu>,
    menu_button: Option<gpui::Bounds<gpui::Pixels>>,
    menu_panel: Option<gpui::Bounds<gpui::Pixels>>,
    actions_focus: FocusHandle,
    editor: Option<NameEditor>,
    error: Option<rustterm::i18n::Message>,
    notice: Option<rustterm::i18n::Message>,
    listing_task: Option<Task<()>>,
    mutation_task: Option<Task<()>>,
    progress_task: Option<Task<()>>,
    transfers: Vec<TransferRow>,
    deferred_downloads: VecDeque<(usize, SftpConflictPolicy, TransferJob)>,
    next_transfer: usize,
    summary_batch: Option<usize>,
    refresh_after_upload: bool,
    scroll: UniformListScrollHandle,
    transfer_scroll: UniformListScrollHandle,
    conflict_policy: SftpConflictPolicy,
    preview: Option<preview::TextPreview>,
}

impl EventEmitter<FileTransferEvent> for FileTransferView {}

impl FileTransferView {
    pub fn new(
        client: SftpClient,
        terminal: Entity<TerminalView>,
        last_browsed: Option<String>,
        prompts: PromptGate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let followed_directory = terminal.read(cx).sftp_follow().target().map(str::to_owned);
        let directory = last_browsed.unwrap_or_else(|| ".".into());
        let path_input = cx.new(|cx| navigation::path_input(&directory, cx));
        let connection = client.clone();
        let connection_task = cx.spawn(async move |this, cx| {
            connection.closed().await;
            let _ = this.update(cx, |this, cx| {
                if !this.closed {
                    this.cancel_path_edit(cx);
                    this.directory_ready = false;
                    this.error =
                        Some(i18n_key::CONNECTIONS_THE_SSH_CONNECTION_IS_DISCONNECTED.into());
                    cx.emit(FileTransferEvent::Updated);
                    cx.notify();
                }
            });
        });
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
            _connection_task: connection_task,
            directory,
            pending_directory: None,
            path_controls,
            history: Default::default(),
            search: listing::FileSearch::new(window, cx),
            sort: Default::default(),
            wide: false,
            entries: Vec::new(),
            selected: BTreeSet::new(),
            anchor: None,
            cursor: None,
            generation: 0,
            loading: false,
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
            notice: None,
            listing_task: None,
            mutation_task: None,
            progress_task: None,
            transfers: Vec::new(),
            deferred_downloads: VecDeque::new(),
            next_transfer: 0,
            summary_batch: None,
            refresh_after_upload: false,
            scroll: UniformListScrollHandle::default(),
            transfer_scroll: UniformListScrollHandle::default(),
            conflict_policy: SftpConflictPolicy::Rename,
            preview: None,
        };
        view.open_initial_directory(cx);
        view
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
                InputEvent::Changed => {}
                InputEvent::Rejected(message) => {
                    this.error = Some((*message).into());
                    cx.notify();
                }
            },
        );
        let path_blur = cx.on_focus_out(path_controls, window, |this, _, _, cx| {
            this.cancel_path_edit(cx);
            this.refresh_completed_uploads(cx);
        });
        let actions_blur = cx.on_focus_out(actions_focus, window, |this, _, _, cx| {
            if this.menu.take().is_some() {
                cx.notify();
            }
        });
        [path_subscription, path_blur, actions_blur]
    }

    fn bind_name(
        input: &Entity<TextInput>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe_in(input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::Submit) {
                this.submit_name(window, cx);
            }
        })
    }

    pub fn rehost(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    pub fn last_browsed_directory(&self) -> Option<&str> {
        self.directory.starts_with('/').then_some(&self.directory)
    }

    pub fn focus(&self, window: &mut Window, cx: &App) {
        self.focus_handle(cx).focus(window);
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

    fn navigate_pending(&mut self, cx: &mut Context<Self>) {
        if self.closed
            || self.loading
            || self.mutating
            || self.prompt_pending
            || self.prompts.is_blocked()
            || self.prompts.is_busy()
            || self.preview.is_some()
            || self.editor.is_some()
            || self.editing_path(cx)
            || self.input_composing(cx)
            || self.menu.is_some()
        {
            return;
        }
        if let Some(path) = self.pending_directory.take()
            && (!self.directory_ready || path != self.directory)
        {
            self.navigate(path, cx);
        }
    }

    /// Includes the remote path and inline filename editor, not just the file list.
    pub fn owns_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    pub fn input_composing(&self, cx: &App) -> bool {
        self.search.query.read(cx).is_composing()
            || self.path_input.read(cx).is_composing()
            || self
                .editor
                .as_ref()
                .is_some_and(|editor| editor.input.read(cx).is_composing())
    }

    pub fn apply_settings(&mut self, cx: &mut Context<Self>) {
        self.path_input.update(cx, |_, cx| cx.notify());
        if let Some(editor) = &self.editor {
            editor.input.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    pub fn has_active_transfers(&self) -> bool {
        self.active_transfer_count() > 0
    }

    pub(in crate::app) fn transfer_activity(&self) -> Option<crate::app::transfer::Activity> {
        use crate::app::transfer::{Activity, Source, progress};
        let (count, failed) =
            transfer_activity(self.transfers.iter().map(|row| &row.progress.state));
        if count == 0 {
            return None;
        }
        let mut detail = String::new();
        let mut metric = None;
        if let Some(row) = self.active_transfers().next() {
            detail = if row.waiting_for_name() {
                tr(i18n_key::SFTP_LOCAL_NAME_REQUIRED).to_owned()
            } else if row.cancel_requested {
                tr(i18n_key::TERMINAL_CANCELLING).to_owned()
            } else {
                let direction = match row.direction {
                    Direction::Upload => "↑",
                    Direction::Download => "↓",
                };
                let name = ui::escaped_name(&row.name);
                if matches!(row.progress.state, SftpTransferState::Running) {
                    metric = Some(progress(row.progress.bytes_done, row.progress.total_bytes));
                    format!("{direction} {name} · {}", row.progress_text())
                } else {
                    format!("{direction} {name} · {}", tr(i18n_key::TERMINAL_QUEUED))
                }
            };
        }
        if failed > 0 {
            if !detail.is_empty() {
                detail.push_str(" · ");
            }
            detail.push_str(&rustterm::trf!(
                i18n_key::SFTP_FAILED_TRANSFER_COUNT,
                count = failed
            ));
        }
        Some(Activity {
            source: Source::Sftp,
            count,
            failed,
            detail,
            metric,
        })
    }

    pub(in crate::app) fn reveal_transfers(&self) {
        let index = self
            .transfers
            .iter()
            .position(|row| matches!(row.progress.state, SftpTransferState::Failed(_)))
            .or_else(|| {
                self.transfers
                    .iter()
                    .position(|row| !finished(&row.progress.state))
            });
        if let Some(index) = index {
            self.transfer_scroll
                .scroll_to_item(index, gpui::ScrollStrategy::Top);
        }
    }

    pub fn active_transfer_count(&self) -> usize {
        self.active_transfers().count()
    }

    fn active_transfers(&self) -> impl Iterator<Item = &TransferRow> {
        self.transfers
            .iter()
            .filter(|row| !finished(&row.progress.state))
    }

    pub fn append_close_warnings(&self, warnings: &mut Vec<&'static str>) {
        for row in self.active_transfers() {
            let key = match row.direction {
                Direction::Upload => i18n_key::WORKSPACE_CLOSE_UPLOADS,
                Direction::Download => i18n_key::WORKSPACE_CLOSE_DOWNLOADS,
            };
            if !warnings.contains(&key) {
                warnings.push(key);
            }
        }
        if self.mutating {
            warnings.push(i18n_key::WORKSPACE_CLOSE_FILE_OPERATION);
        }
        if self.editor.is_some() {
            warnings.push(i18n_key::WORKSPACE_CLOSE_FILENAME);
        }
    }

    pub fn has_pending_name(&self) -> bool {
        self.editor.is_some()
    }

    pub fn is_busy(&self) -> bool {
        self.mutating || self.has_active_transfers()
    }

    pub fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closed || self.prompt_pending || self.prompts.is_busy() || self.prompts.is_blocked()
        {
            return;
        }
        if self.mutating || self.input_composing(cx) {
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
        let answer = window.prompt(
            PromptLevel::Warning,
            tr(i18n_key::WORKSPACE_DISCONNECT_FILE_SESSION),
            Some(&warnings.into_iter().map(tr).collect::<Vec<_>>().join("\n")),
            &[tr(i18n_key::COMMON_CANCEL), tr(i18n_key::COMMON_DISCONNECT)],
            cx,
        );
        cx.spawn(async move |this, cx| {
            let confirmed = answer.await == Ok(1);
            let _ = this.update(cx, |this, cx| {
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

    fn row_mouse_down(
        &mut self,
        index: usize,
        generation: usize,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.loading || self.mutating || generation != self.generation {
            return;
        }
        self.clear_file_search(cx);
        self.focus(window, cx);
        self.cursor = Some(index);
        if event.modifiers.shift {
            let anchor = self.anchor.unwrap_or(index);
            if !event.modifiers.control && !event.modifiers.platform {
                self.selected.clear();
            }
            self.selected.extend(anchor.min(index)..=anchor.max(index));
        } else if event.modifiers.control || event.modifiers.platform {
            if !self.selected.remove(&index) {
                self.selected.insert(index);
            }
            self.anchor = Some(index);
        } else {
            self.selected.clear();
            self.selected.insert(index);
            self.anchor = Some(index);
        }
        if event.click_count == 2
            && !event.modifiers.shift
            && !event.modifiers.control
            && !event.modifiers.platform
        {
            self.open_entry(index, window, cx);
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn await_listing<T: 'static>(
        &mut self,
        task: Task<T>,
        cx: &mut Context<Self>,
        ready: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let generation = self.generation;
        let view = cx.weak_entity();
        self.loading = true;
        self.error = None;
        self.notice = None;
        self.listing_task = Some(TerminalView::complete_in_current_window(
            &self.terminal,
            task,
            cx,
            move |result, window, cx| {
                let _ = view.update(cx, |this, cx| {
                    if this.closed || generation != this.generation {
                        return;
                    }
                    this.loading = false;
                    ready(this, result, window, cx);
                    cx.notify();
                });
            },
        ));
        cx.notify();
    }

    fn open_entry(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.closed || self.loading || self.mutating || self.prompt_pending {
            return;
        }
        let Some(entry) = self.entries.get(index).cloned() else {
            return;
        };
        self.focus(window, cx);
        if entry.is_symlink {
            self.generation = self.generation.wrapping_add(1);
            self.editor = None;
            let client = self.client.clone();
            let task = cx.background_executor().spawn(async move {
                client
                    .is_dir(&entry.path)
                    .await
                    .map(|is_dir| (entry, is_dir))
            });
            self.await_listing(task, cx, |this, result, window, cx| {
                match result {
                    Ok((entry, true)) => this.enter_directory(entry.path, cx),
                    Ok((entry, false)) => this.download_entries(vec![entry], window, cx),
                    Err(error) => {
                        this.error = Some(rustterm::i18n::Message::with_arg(
                            i18n_key::TERMINAL_COULD_NOT_OPEN_ITEM_ERROR,
                            "error",
                            rustterm::i18n::Message::from_error(error),
                        ));
                    }
                }
                this.refresh_completed_uploads(cx);
            });
        } else if entry.is_dir {
            self.enter_directory(entry.path, cx);
        } else {
            self.download_entries(vec![entry], window, cx);
        }
    }

    fn begin_name(&mut self, rename: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.client.is_connected()
            || !self.directory_ready
            || self.loading
            || self.mutating
            || self.prompt_pending
        {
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
        input.read(cx).focus(window);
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
        if editor.input.read(cx).is_composing() {
            return;
        }
        let name = editor.input.read(cx).value().to_owned();
        let operation = match &editor.action {
            NameAction::Download { id, .. } => {
                self.submit_download_name(*id, &name, window, cx);
                return;
            }
            _ if self.loading || !self.directory_ready => return,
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
        self.editor = None;
        self.focus(window, cx);
        self.mutate(operation, cx);
    }

    fn cancel_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor = None;
        self.focus(window, cx);
        self.refresh_completed_uploads(cx);
        cx.notify();
    }

    fn confirm_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closed
            || !self.client.is_connected()
            || !self.directory_ready
            || self.loading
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
        let answer = window.prompt(
            PromptLevel::Warning,
            &rustterm::trf!(
                i18n_key::SFTP_DELETE_SELECTED_CONFIRMATION,
                count = entries.len()
            ),
            Some(&detail),
            &[
                gpui::PromptButton::cancel(tr(i18n_key::COMMON_CANCEL)),
                gpui::PromptButton::new(tr(i18n_key::COMMON_DELETE)),
            ],
            cx,
        );
        cx.spawn(async move |this, cx| {
            let confirmed = answer.await == Ok(1);
            let _ = this.update(cx, |this, cx| {
                let confirmed = confirmed && permit.is_valid();
                drop(permit);
                this.prompt_pending = false;
                if confirmed && !this.closed {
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
            match operation {
                Mutation::CreateDirectory(path) => {
                    client.mkdir(&path).await.map(|()| None).map_err(|error| {
                        rustterm::i18n::Message::with_arg(
                            i18n_key::SFTP_COULD_NOT_CREATE_FOLDER_ERROR,
                            "error",
                            rustterm::i18n::Message::from_error(error),
                        )
                    })
                }
                Mutation::Rename { old, new } => client
                    .rename(&old, &new)
                    .await
                    .map(|()| new.rsplit('/').next().map(str::to_owned))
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
            }
        });
        self.mutation_task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.mutating = false;
                if this.closed {
                    return;
                }
                match result {
                    Ok(selected) => {
                        this.refresh_directory_selecting(selected, cx);
                        this.notice = Some(i18n_key::TERMINAL_FILE_OPERATION_COMPLETED.into())
                    }
                    Err(error) => {
                        this.refresh_directory(cx);
                        this.error = Some(error);
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn enqueue(
        &mut self,
        jobs: Vec<picker::TransferJob>,
        policy: SftpConflictPolicy,
        cx: &mut Context<Self>,
    ) {
        if self.closed || jobs.is_empty() {
            return;
        }
        let active = self.active_transfer_count();
        if jobs.len() + active > MAX_TRANSFER_ROWS {
            self.error = Some(rustterm::i18n::Message::with_arg(
                i18n_key::SFTP_AT_MOST_LIMIT_FILES_CAN_BE_SCHEDULED_AT_ONCE_WAIT,
                "limit",
                MAX_TRANSFER_ROWS,
            ));
            return;
        }
        if self.transfers.len() + jobs.len() > MAX_TRANSFER_ROWS {
            self.transfers.retain(|row| !finished(&row.progress.state));
        }
        self.error = None;
        self.notice = None;
        let batch = self.next_transfer;
        self.summary_batch = Some(batch);
        for job in jobs {
            self.push_transfer(job, batch, policy);
        }
        self.drive_queue(cx);
    }

    fn push_transfer(&mut self, job: TransferJob, batch: usize, policy: SftpConflictPolicy) {
        let id = self.next_transfer;
        self.next_transfer = self.next_transfer.wrapping_add(1);
        self.transfers
            .push(TransferRow::new(id, batch, job, policy));
    }

    fn drive_queue(&mut self, cx: &mut Context<Self>) {
        self.advance_queue();
        self.publish_deferred_downloads();
        self.progress_task = Some(cx.spawn(async move |this, cx| {
            loop {
                Timer::after(Duration::from_millis(100)).await;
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

    fn advance_queue(&mut self) -> bool {
        let mut slots = ACTIVE_TRANSFERS.saturating_sub(
            self.transfers
                .iter()
                .filter(|row| row.transfer.is_some() && !finished(&row.progress.state))
                .count(),
        );
        let mut changed = false;
        for row in &mut self.transfers {
            if slots == 0 {
                break;
            }
            if row.transfer.is_some() || !matches!(row.progress.state, SftpTransferState::Queued) {
                continue;
            }
            let LocalTarget::Ready(local) = &row.local else {
                continue;
            };
            let result = if let Some(previous) = &row.retry {
                previous.retry(&self.client)
            } else {
                match row.direction {
                    Direction::Upload => {
                        self.client
                            .upload_tree(local.clone(), row.remote.clone(), row.policy)
                    }
                    Direction::Download => {
                        self.client
                            .download_tree(row.remote.clone(), local.clone(), row.policy)
                    }
                }
            };
            match result {
                Ok(transfer) => {
                    row.retry = None;
                    let progress = transfer.progress();
                    row.transfer = Some(transfer);
                    self.refresh_after_upload |=
                        row.update_progress(progress, &mut self.deferred_downloads);
                    slots -= 1;
                }
                // Another channel may still be releasing its permit. Keep the item queued
                // instead of turning a short-lived limit into a failed user transfer.
                Err(SftpError::Busy) => break,
                Err(error) => row.progress.state = SftpTransferState::Failed(error.to_string()),
            }
            changed = true;
        }
        changed
    }

    fn poll_transfers(&mut self, cx: &mut Context<Self>) -> bool {
        if self.closed {
            return false;
        }
        let mut changed = false;
        for row in &mut self.transfers {
            if finished(&row.progress.state) {
                continue;
            }
            if let Some(transfer) = &row.transfer {
                let progress = transfer.progress();
                if progress != row.progress {
                    self.refresh_after_upload |=
                        row.update_progress(progress, &mut self.deferred_downloads);
                    changed = true;
                }
            }
        }
        changed |= self.advance_queue();
        changed |= self.publish_deferred_downloads();
        let active = self.active_transfers().any(|row| !row.waiting_for_name());
        if !active {
            self.refresh_completed_uploads(cx);
        }
        if changed {
            cx.emit(FileTransferEvent::Updated);
            cx.notify();
        }
        active
    }

    fn publish_deferred_downloads(&mut self) -> bool {
        if self.deferred_downloads.is_empty() {
            return false;
        }
        let slots = MAX_TRANSFER_ROWS.saturating_sub(self.active_transfer_count());
        let count = slots.min(self.deferred_downloads.len());
        if count == 0 {
            return false;
        }
        if self.transfers.len() + count > MAX_TRANSFER_ROWS {
            self.transfers.retain(|row| {
                if finished(&row.progress.state) {
                    if Some(row.batch) == self.summary_batch {
                        self.summary_batch = None;
                    }
                    return false;
                }
                true
            });
        }
        for _ in 0..count {
            if let Some((batch, policy, job)) = self.deferred_downloads.pop_front() {
                self.push_transfer(job, batch, policy);
            }
        }
        true
    }

    fn refresh_completed_uploads(&mut self, cx: &mut Context<Self>) {
        if self.closed
            || !self.refresh_after_upload
            || self.active_transfers().any(|row| !row.waiting_for_name())
            || self.mutating
            || self.prompt_pending
            || self.loading
            || self.editor.is_some()
            || self.preview.is_some()
            || self.editing_path(cx)
        {
            return;
        }
        self.refresh_after_upload = false;
        let error = self.error.take();
        let notice = self.notice.take();
        self.refresh_directory(cx);
        self.error = error;
        self.notice = notice;
    }

    fn show_transfer_error(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.transfers.iter().find(|row| row.id == id) else {
            return;
        };
        let SftpTransferState::Failed(error) = &row.progress.state else {
            return;
        };
        let detail = row.path_hint();
        let Some(permit) = self.prompts.acquire() else {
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

    fn cancel_transfer(&mut self, id: usize, cx: &mut Context<Self>) {
        if let Some(row) = self.transfers.iter_mut().find(|row| row.id == id) {
            row.cancel_requested = true;
            if let Some(transfer) = &row.transfer {
                transfer.cancel();
            } else {
                row.progress.state = SftpTransferState::Cancelled;
            }
        }
        cx.emit(FileTransferEvent::Updated);
        cx.notify();
    }

    fn cancel_all(&mut self) {
        self.deferred_downloads.clear();
        if self
            .editor
            .as_ref()
            .is_some_and(|editor| matches!(editor.action, NameAction::Download { .. }))
        {
            self.editor = None;
        }
        for row in &mut self.transfers {
            if !finished(&row.progress.state) {
                row.cancel_requested = true;
                if let Some(transfer) = &row.transfer {
                    transfer.cancel();
                } else {
                    row.progress.state = SftpTransferState::Cancelled;
                }
            }
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompt_pending
            || self.prompts.is_busy()
            || self.prompts.is_blocked()
            || self.input_composing(cx)
        {
            return;
        }
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        if self.menu.is_some() {
            match key {
                "escape" => {
                    self.menu = None;
                    self.focus(window, cx);
                    cx.notify();
                }
                "down" if !modifiers.modified() => window.focus_next(),
                "up" if !modifiers.modified() => window.focus_prev(),
                _ => return,
            }
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        if self.preview.is_some() {
            if key == "escape" {
                self.close_preview(window, cx);
            }
            cx.stop_propagation();
            return;
        }
        let list_focused = self.search.query.read(cx).focus_handle().is_focused(window);
        let searching = list_focused && !self.search.query.read(cx).value().is_empty();
        if crate::app::text_input::alt_gr_text(&event.keystroke).is_some() {
            return;
        }
        if key == "escape" {
            if searching {
                self.clear_file_search(cx);
                cx.notify();
            } else if self.editor.is_some() {
                self.cancel_name(window, cx);
            } else if self.path_controls.contains_focused(window, cx) {
                self.cancel_path_edit(cx);
                self.focus(window, cx);
            } else if list_focused && self.history.origin().is_some() {
                if !event.is_held && !self.loading {
                    self.return_directory(cx);
                }
            } else if !event.is_held {
                cx.emit(FileTransferEvent::Hide);
            }
        } else if (modifiers.control || modifiers.platform) && key == "l" {
            self.begin_path_edit(window, cx);
        } else if list_focused
            && ((key == "menu" && modifiers == gpui::Modifiers::default())
                || (key == "f10" && modifiers == gpui::Modifiers::shift()))
        {
            if !event.is_held {
                let index = self
                    .cursor
                    .filter(|i| self.selected.contains(i))
                    .or_else(|| self.selected.first().copied());
                let scroll = self.scroll.0.borrow().base_handle.clone();
                let y = index.map_or(px(12.), |i| {
                    scroll.offset().y + px((i as f32 + 0.5) * FILE_ROW_HEIGHT)
                });
                let position = scroll.bounds().origin + gpui::point(px(12.), y);
                self.open_listing_menu(index, self.generation, position, window, cx);
            }
        } else if searching {
            if modifiers != gpui::Modifiers::default() || self.loading || self.mutating {
                return;
            }
            match key {
                "up" | "down" => {
                    let index = ui::speed_search::next_match(
                        &self.search.matches,
                        self.cursor.unwrap_or(usize::MAX),
                        key == "up",
                    );
                    self.select_match(index);
                    cx.notify();
                }
                "enter" => {
                    if !event.is_held
                        && let Some(index) = self
                            .cursor
                            .filter(|i| self.search.matches.binary_search(i).is_ok())
                    {
                        self.clear_file_search(cx);
                        self.open_entry(index, window, cx);
                    }
                }
                _ => return,
            }
        } else if list_focused && !self.loading && !self.mutating {
            match key {
                "enter" if event.is_held => {}
                "f5" => self.refresh_directory(cx),
                _ if opens_parent_folder(&event.keystroke) => {
                    self.navigate(remote_parent(&self.directory), cx)
                }
                "enter" => {
                    if let Some(index) = self
                        .cursor
                        .filter(|index| self.selected.contains(index))
                        .or_else(|| self.selected.first().copied())
                    {
                        self.open_entry(index, window, cx);
                    }
                }
                "a" if modifiers.control || modifiers.platform => {
                    self.selected.extend(0..self.entries.len());
                    self.anchor = Some(0);
                    self.cursor = self.entries.len().checked_sub(1);
                    cx.notify();
                }
                "up" | "down" | "home" | "end" | "pageup" | "page-up" | "pagedown"
                | "page-down"
                    if !self.entries.is_empty() =>
                {
                    let current = self.cursor.unwrap_or(0);
                    let page = (f32::from(self.scroll.0.borrow().base_handle.bounds().size.height)
                        / FILE_ROW_HEIGHT)
                        .floor()
                        .max(1.) as usize;
                    let Some(index) =
                        ui::list_destination(key, self.cursor, self.entries.len(), page)
                    else {
                        return;
                    };
                    if !modifiers.shift {
                        self.selected.clear();
                        self.anchor = Some(index);
                        self.selected.insert(index);
                    } else {
                        let anchor = self.anchor.unwrap_or(current);
                        self.anchor = Some(anchor);
                        if !modifiers.control && !modifiers.platform {
                            self.selected.clear();
                        }
                        self.selected.extend(anchor.min(index)..=anchor.max(index));
                    }
                    self.cursor = Some(index);
                    self.scroll.scroll_to_item(index, ScrollStrategy::Center);
                    cx.notify();
                }
                _ => {
                    let Some(action) = actions::FileAction::for_list_key(key) else {
                        return;
                    };
                    action.activate(self, window, cx);
                }
            }
        } else {
            return;
        }
        cx.stop_propagation();
        window.prevent_default();
    }

    fn unavailable_reason(&self, needs_directory: bool) -> Option<&'static str> {
        if self.closed || !self.client.is_connected() {
            Some(i18n_key::CONNECTIONS_THE_SSH_CONNECTION_IS_DISCONNECTED)
        } else if self.prompt_pending || self.prompts.is_busy() || self.prompts.is_blocked() {
            Some(i18n_key::COMMON_FINISH_THE_OPEN_DIALOG_FIRST)
        } else if self.mutating {
            Some(i18n_key::COMMON_WAIT_FOR_THE_CURRENT_FILE_OPERATION_TO_FINISH)
        } else if self.editor.is_some() {
            Some(i18n_key::SFTP_FINISH_EDITING_BEFORE_CHANGING_FOLDERS)
        } else if self.preview.is_some() {
            Some(i18n_key::SFTP_CLOSE_PREVIEW_BEFORE_BROWSING)
        } else if needs_directory && self.loading {
            Some(i18n_key::COMMON_LOADING_DIRECTORY)
        } else if needs_directory && !self.directory_ready {
            Some(i18n_key::COMMON_OPEN_A_REMOTE_DIRECTORY_FIRST)
        } else {
            None
        }
    }

    fn render_conflict_policy(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut row = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .flex_wrap()
            .gap_2()
            .px_2()
            .py_1()
            .text_size(px(11.))
            .text_color(rgb(ui::colors().muted))
            .child(tr(i18n_key::SFTP_EXISTING_FILES));
        for (id, label, policy) in [
            (
                "conflict-rename",
                i18n_key::TERMINAL_RENAME,
                SftpConflictPolicy::Rename,
            ),
            (
                "conflict-skip",
                i18n_key::SFTP_SKIP,
                SftpConflictPolicy::Skip,
            ),
            (
                "conflict-overwrite",
                i18n_key::SFTP_OVERWRITE,
                SftpConflictPolicy::Overwrite,
            ),
        ] {
            row = row.child(
                text_button(id, label, ButtonStyle::Neutral)
                    .tab_index(0)
                    .when(self.conflict_policy == policy, |d| {
                        d.bg(rgb(ui::colors().selected))
                            .text_color(rgb(ui::colors().accent))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.prompts.is_blocked() {
                            this.conflict_policy = policy;
                            cx.notify();
                        }
                    })),
            );
        }
        row.into_any_element()
    }

    fn retry_transfer(&mut self, id: usize, resume: bool, cx: &mut Context<Self>) {
        if self.closed || self.prompts.is_blocked() {
            return;
        }
        let Some(row) = self.transfers.iter_mut().find(|row| {
            row.id == id
                && matches!(
                    row.progress.state,
                    SftpTransferState::Failed(_) | SftpTransferState::Cancelled
                )
        }) else {
            return;
        };
        row.retry = if resume {
            row.transfer.take()
        } else {
            row.transfer = None;
            None
        };
        row.progress = SftpTransferProgress {
            bytes_done: 0,
            total_bytes: None,
            state: SftpTransferState::Queued,
        };
        row.cancel_requested = false;
        self.drive_queue(cx);
    }

    fn reveal_download_button(
        id: impl Into<gpui::ElementId>,
        location: &DownloadLocation,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let location = location.clone();
        icon_button(id, Icon::Folder, download_location::label(&location))
            .tab_index(0)
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.closed && !this.prompts.is_blocked() {
                    download_location::show_from(&location, cx, |this, error| {
                        this.error = Some(error)
                    });
                }
            }))
    }

    fn render_transfer(&self, row: &TransferRow, cx: &mut Context<Self>) -> AnyElement {
        let id = row.id;
        let name = escaped_name(row.displayed_name()).into_owned();
        let detail = row.path_hint();
        let (state, color) = if row.waiting_for_name() {
            (
                tr(i18n_key::SFTP_LOCAL_NAME_REQUIRED).to_owned(),
                ui::colors().warning,
            )
        } else if row.cancel_requested && !finished(&row.progress.state) {
            (
                tr(i18n_key::TERMINAL_CANCELLING).to_owned(),
                ui::colors().muted,
            )
        } else {
            match &row.progress.state {
                SftpTransferState::Queued => {
                    (tr(i18n_key::TERMINAL_QUEUED).to_owned(), ui::colors().muted)
                }
                SftpTransferState::Running => (row.progress_text(), ui::colors().accent),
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
        };
        div()
            .id(("transfer", id))
            .w_full()
            .min_w_0()
            .h(px(28.))
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(10.))
            .child(div().w(px(32.)).text_color(rgb(ui::colors().muted)).child(
                if row.direction == Direction::Upload {
                    tr(i18n_key::TERMINAL_UPLOAD)
                } else {
                    tr(i18n_key::TERMINAL_DOWNLOAD)
                },
            ))
            .child(
                div()
                    .id(("transfer-name", id))
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(name)
                    .tooltip(ui::hint(detail)),
            )
            .child(
                div()
                    .max_w(gpui::relative(0.5))
                    .min_w_0()
                    .truncate()
                    .id(("transfer-state", id))
                    .tooltip(ui::hint(state.clone()))
                    .text_color(rgb(color))
                    .child(state),
            )
            .when_some(row.download_location.as_ref(), |d, location| {
                d.child(Self::reveal_download_button(
                    ("show-download", id),
                    location,
                    cx,
                ))
            })
            .when(row.waiting_for_name(), |d| {
                d.child(
                    icon_button(
                        ("name-download", id),
                        Icon::Edit,
                        i18n_key::SFTP_NAME_DOWNLOAD,
                    )
                    .tab_index(0)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.edit_download_name(id, window, cx)
                    })),
                )
                .child(
                    icon_button(("skip-download", id), Icon::Close, i18n_key::SFTP_SKIP)
                        .tab_index(0)
                        .on_click(cx.listener(move |this, _, _, cx| this.skip_download(id, cx))),
                )
            })
            .when(
                !finished(&row.progress.state) && !row.cancel_requested && !row.waiting_for_name(),
                |d| {
                    d.child(
                        icon_button(
                            ("cancel-transfer", id),
                            Icon::Stop,
                            i18n_key::TERMINAL_CANCEL_TRANSFER,
                        )
                        .tab_index(0)
                        .on_click(cx.listener(move |this, _, _, cx| this.cancel_transfer(id, cx))),
                    )
                },
            )
            .when(
                matches!(
                    row.progress.state,
                    SftpTransferState::Failed(_) | SftpTransferState::Cancelled
                ),
                |d| {
                    d.child(
                        icon_button(
                            ("retry-transfer", id),
                            Icon::Resume,
                            i18n_key::SFTP_RESUME_INTERRUPTED_TRANSFER,
                        )
                        .tab_index(0)
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.retry_transfer(id, true, cx)),
                        ),
                    )
                    .child(
                        icon_button(
                            ("restart-transfer", id),
                            Icon::Refresh,
                            i18n_key::SFTP_RESTART_TRANSFER,
                        )
                        .tab_index(0)
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.retry_transfer(id, false, cx)),
                        ),
                    )
                },
            )
            .when(
                matches!(row.progress.state, SftpTransferState::Failed(_)),
                |d| {
                    d.child(
                        icon_button(
                            ("transfer-error", id),
                            Icon::Warning,
                            i18n_key::TERMINAL_VIEW_ERROR,
                        )
                        .tab_index(0)
                        .on_click(cx.listener(
                            move |this, _, window, cx| this.show_transfer_error(id, window, cx),
                        )),
                    )
                },
            )
            .into_any_element()
    }
}

impl Focusable for FileTransferView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        let input = if let Some(preview) = &self.preview {
            &preview.input
        } else if let Some(editor) = &self.editor {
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

impl Render for FileTransferView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.menu.is_some_and(|menu| !menu.is_current(self)) {
            self.menu = None;
            if self.actions_focus.contains_focused(window, cx) {
                self.focus(window, cx);
            }
        }
        self.navigate_pending(cx);
        let navigation_unavailable = self.unavailable_reason(false);
        let selected = self.selected.len();
        let active_search = ui::speed_search::active(&self.search.query, window, cx);
        let match_number = self
            .cursor
            .and_then(|i| self.search.matches.binary_search(&i).ok())
            .map_or(0, |i| i + 1);
        let editing_path = self.editing_path(cx);
        let location = div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .gap_1()
            .child(
                ui::icon_button_enabled(
                    "remote-parent",
                    Icon::ChevronUp,
                    navigation_unavailable.unwrap_or(i18n_key::TERMINAL_PARENT_FOLDER),
                    navigation_unavailable.is_none(),
                )
                .on_click(
                    cx.listener(|this, _, _, cx| this.navigate(remote_parent(&this.directory), cx)),
                ),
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
                    .child(div().flex_1().min_w_0().child(self.path_input.clone()))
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
                        .on_click(cx.listener(|this, _, window, cx| {
                            if this.editing_path(cx) {
                                this.submit_path(window, cx);
                            } else {
                                this.begin_path_edit(window, cx);
                            }
                        })),
                    ),
            )
            .child(
                ui::icon_button_enabled(
                    "remote-location",
                    Icon::Refresh,
                    navigation_unavailable.unwrap_or(i18n_key::TERMINAL_REFRESH_F5),
                    navigation_unavailable.is_none(),
                )
                .on_click(cx.listener(|this, _, _, cx| this.refresh_directory(cx))),
            )
            .child(ui::speed_search::field(
                &self.search.query,
                active_search,
                match_number,
                self.search.matches.len(),
                4.,
            ));
        let path_bar = ui::dock_toolbar()
            .child(location)
            .child(self.follow_button(cx))
            .child(
                icon_button(
                    "file-actions",
                    Icon::More,
                    i18n_key::WORKSPACE_MORE_FILE_ACTIONS,
                )
                .relative()
                .child(ui::popup::measure_button(cx, |this, bounds| {
                    this.menu_button.replace(bounds) != Some(bounds)
                        && this.menu == Some(FileMenu::Panel)
                }))
                .when(self.menu == Some(FileMenu::Panel), |d| {
                    d.bg(rgb(ui::colors().selected))
                })
                .on_click(cx.listener(|this, _, window, cx| {
                    this.menu = Some(FileMenu::Panel);
                    this.actions_focus.focus(window);
                    cx.notify();
                })),
            );
        let header = self.listing_header(cx);
        let mut panel = div()
            .id("sftp-files")
            .child(ui::popup::measure_button(cx, |this, bounds| {
                this.menu_panel.replace(bounds) != Some(bounds)
                    && this.menu == Some(FileMenu::Panel)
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
                    this.focus(window, cx);
                    cx.stop_propagation();
                }),
            )
            .child(path_bar);
        if self.preview.is_some() {
            return panel
                .child(self.render_preview(cx))
                .when_some(self.menu, |p, menu| {
                    p.child(self.render_file_actions(menu, cx))
                });
        }
        if let Some(editor) = &self.editor {
            panel = panel.child(
                div()
                    .h(px(36.))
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
                        text_button("commit-name", i18n_key::COMMON_OK, ButtonStyle::Primary)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.submit_name(window, cx)),
                            ),
                    )
                    .child(
                        text_button("cancel-name", i18n_key::COMMON_CANCEL, ButtonStyle::Neutral)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.cancel_name(window, cx)),
                            ),
                    ),
            );
        }
        let listing = if self.entries.is_empty() {
            ui::empty_state(
                Icon::Folder,
                if self.loading {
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
                    .track_scroll(self.scroll.clone())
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
        panel = panel.child(header).child(listing.on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                this.open_listing_menu(None, generation, event.position, window, cx);
                window.prevent_default();
                cx.stop_propagation();
            }),
        ));
        if !self.transfers.is_empty() {
            let batch = self
                .transfers
                .iter()
                .filter(|row| Some(row.batch) == self.summary_batch);
            let batch_counts = completed_batch_counts(batch.clone().map(|row| &row.progress.state));
            let folder = batch_counts.and_then(|_| {
                batch_download_folder(batch.filter_map(|row| row.download_location.as_ref()))
            });
            panel = panel.child(
                div()
                    .h(px(26.))
                    .flex_shrink_0()
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_t_1()
                    .border_color(rgb(ui::colors().border))
                    .bg(rgb(ui::colors().surface))
                    .text_size(px(11.))
                    .child(div().flex_1().min_w_0().truncate().child(
                        if let Some((files, skipped)) = batch_counts {
                            rustterm::trf!(
                                i18n_key::SFTP_LATEST_BATCH,
                                result = transfer_counts(files, skipped)
                            )
                        } else {
                            rustterm::trf!(
                                i18n_key::SFTP_TRANSFER_ITEM_COUNT,
                                count = self.transfers.len()
                            )
                        },
                    ))
                    .when_some(folder.as_ref(), |header, location| {
                        header.child(Self::reveal_download_button(
                            "show-download-batch",
                            location,
                            cx,
                        ))
                    })
                    .when(
                        self.transfers
                            .iter()
                            .any(|row| !finished(&row.progress.state) && !row.cancel_requested),
                        |header| {
                            header.child(
                                icon_button(
                                    "cancel-all-transfers",
                                    Icon::Stop,
                                    i18n_key::TERMINAL_CANCEL_ALL_UNFINISHED_TRANSFERS,
                                )
                                .tab_index(0)
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.cancel_all();
                                        cx.emit(FileTransferEvent::Updated);
                                        cx.notify();
                                    },
                                )),
                            )
                        },
                    ),
            );
            panel = panel.child(
                div()
                    .relative()
                    .min_w_0()
                    .h(px((self.transfers.len().min(4) * 28) as f32))
                    .flex_shrink_0()
                    .pr(px(ui::SCROLLBAR_WIDTH))
                    .child(
                        uniform_list(
                            "file-transfers",
                            self.transfers.len(),
                            cx.processor(
                                |this, range: std::ops::Range<usize>, _, cx| -> Vec<AnyElement> {
                                    range
                                        .map(|index| {
                                            this.render_transfer(&this.transfers[index], cx)
                                        })
                                        .collect()
                                },
                            ),
                        )
                        .map(ui::preserve_scroll_axes)
                        .w_full()
                        .min_w_0()
                        .h_full()
                        .track_scroll(self.transfer_scroll.clone()),
                    )
                    .child(ui::scrollbars(
                        "sftp-transfers-scrollbar",
                        None,
                        Some(self.transfer_scroll.0.borrow().base_handle.clone()),
                    )),
            );
        }
        if let Some(error) = &self.error {
            panel = panel.child(
                ui::feedback(error.render(), true)
                    .id("sftp-error")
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
            .child(
                ui::dock_footer()
                    .id("file-status")
                    .tooltip(|_, cx| {
                        cx.new(|_| {
                            ui::Tooltip(
                                tr(i18n_key::SFTP_DOUBLE_CLICK_TO_OPEN_F4_TO_PREVIEW_CTRL_SHIFT_TO)
                                    .into(),
                            )
                        })
                        .into()
                    })
                    .child(div().flex_1().min_w_0().truncate().child(if self.mutating {
                        tr(i18n_key::TERMINAL_PROCESSING_FILE_OPERATION).into()
                    } else if self.loading && !self.entries.is_empty() {
                        tr(i18n_key::TERMINAL_LOADING_FILES).into()
                    } else {
                        rustterm::trf!(
                            i18n_key::SFTP_SELECTED_ITEM_COUNT,
                            count = self.entries.len(),
                            selected = selected
                        )
                    })),
            )
            .when_some(self.menu, |p, menu| {
                p.child(self.render_file_actions(menu, cx))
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
            SftpTransferState::Queued | SftpTransferState::Running => pending += 1,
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

    #[cfg(target_os = "linux")]
    #[test]
    fn typing_in_the_rename_editor_replaces_the_stem_or_the_whole_directory_name() {
        gpui::Application::headless().run(|cx| {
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
        let mut deferred = VecDeque::new();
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
        row.update_progress(complete.clone(), &mut deferred);
        assert!(deferred.is_empty());
        row.cancel_requested = false;
        row.update_progress(complete, &mut deferred);
        assert_eq!(deferred.len(), 1);
        assert_eq!(deferred[0].2.remote, "/remote/x:y");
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
        row.download_location = Some(DownloadLocation::File("downloads/data (1).csv".into()));
        let paths = row.path_hint();
        assert!(
            paths.contains("/exports/daily/data.csv") && paths.contains("downloads/data (1).csv"),
            "{paths}"
        );
        row.download_location = None;
        row.direction = Direction::Upload;
        row.progress.state = SftpTransferState::Completed(SftpTransferOutcome::Transferred {
            name: "data (2).csv".into(),
            files: 1,
            skipped: 0,
            needs_names: Default::default(),
        });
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
