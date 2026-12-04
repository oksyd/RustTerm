//! SFTP browser for an already authenticated SSH session. All remote operations run
//! outside GPUI; only active transfers have a progress timer, and listings are virtualized.

use rustterm::i18n::messages as i18n_key;
mod actions;
mod icons;
mod listing;
mod navigation;
mod preview;

use actions::FileMenu;
pub(super) use icons::sample_icon;

use crate::app::{
    interaction::PromptGate,
    terminal_view::TerminalView,
    text_input::{InputEvent, TextInput},
    ui::{self, ButtonStyle, Icon, icon_button, text_button},
};
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, PathPromptOptions, PromptLevel, Render,
    ScrollStrategy, Subscription, Task, Timer, UniformListScrollHandle, Window, div, prelude::*,
    px, rgb, uniform_list,
};
use rustterm::config::SftpIconTheme;
use rustterm::i18n::tr;
use rustterm::session::{
    SftpClient, SftpConflictPolicy, SftpEntry, SftpError, SftpTransfer, SftpTransferOutcome,
    SftpTransferProgress, SftpTransferState, sftp_filename_parts,
};
use std::{
    collections::BTreeSet,
    path::{Component, Path, PathBuf},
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
    local: PathBuf,
    remote: String,
    direction: Direction,
    transfer: Option<SftpTransfer>,
    progress: SftpTransferProgress,
    cancel_requested: bool,
    policy: SftpConflictPolicy,
    retry: Option<SftpTransfer>,
}

impl TransferRow {
    fn update_progress(&mut self, progress: SftpTransferProgress) -> bool {
        let uploaded = self.direction == Direction::Upload
            && matches!(
                progress.state,
                SftpTransferState::Completed(SftpTransferOutcome::Transferred { .. })
            );
        if matches!(progress.state, SftpTransferState::Completed(_)) {
            self.transfer = None;
        }
        self.progress = progress;
        uploaded
    }

    fn displayed_name(&self) -> &str {
        match &self.progress.state {
            SftpTransferState::Completed(SftpTransferOutcome::Transferred { name, .. }) => name,
            _ => &self.name,
        }
    }
}

enum NameAction {
    CreateDirectory { directory: String },
    Rename { entry: SftpEntry, directory: String },
}

impl NameAction {
    fn input(&self, cx: &mut Context<TextInput>) -> TextInput {
        let mut input = TextInput::new(i18n_key::TERMINAL_ENTER_A_NAME, false, cx);
        input.set_compact(true, cx);
        if let Self::Rename { entry, .. } = self {
            input.set_value(&entry.name, cx);
            let end = sftp_filename_parts(input.value(), entry.is_dir).0.len();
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
    icon_theme: SftpIconTheme,
    client: SftpClient,
    terminal: Entity<TerminalView>,
    prompts: PromptGate,
    focus: FocusHandle,
    path_input: Entity<TextInput>,
    _path_subscription: Subscription,
    _connection_task: Task<()>,
    directory: String,
    pending_directory: Option<String>,
    path_controls: FocusHandle,
    _path_blur: Subscription,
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
    native_pending: bool,
    closed: bool,
    followed_directory: Option<String>,
    menu: Option<FileMenu>,
    actions_focus: FocusHandle,
    _actions_blur: Subscription,
    editor: Option<NameEditor>,
    error: Option<rustterm::i18n::Message>,
    notice: Option<rustterm::i18n::Message>,
    listing_task: Option<Task<()>>,
    mutation_task: Option<Task<()>>,
    progress_task: Option<Task<()>>,
    transfers: Vec<TransferRow>,
    next_transfer: usize,
    refresh_after_upload: bool,
    scroll: UniformListScrollHandle,
    transfer_scroll: UniformListScrollHandle,
    conflict_policy: SftpConflictPolicy,
    last_download_directory: Option<PathBuf>,
    preview: Option<preview::TextPreview>,
}

impl EventEmitter<FileTransferEvent> for FileTransferView {}

impl FileTransferView {
    pub fn new(
        client: SftpClient,
        terminal: Entity<TerminalView>,
        icon_theme: SftpIconTheme,
        prompts: PromptGate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let followed_directory = terminal.read(cx).sftp_follow().target().map(str::to_owned);
        let path_input = cx.new(|cx| navigation::path_input(".", cx));
        let path_subscription = cx.subscribe_in(
            &path_input,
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
        let path_controls = cx.focus_handle();
        let path_blur = cx.on_focus_out(&path_controls, window, |this, _, _, cx| {
            this.cancel_path_edit(cx);
            this.refresh_completed_uploads(cx);
        });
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
        let actions_blur = cx.on_focus_out(&actions_focus, window, |this, _, _, cx| {
            if this.menu.take().is_some() {
                cx.notify();
            }
        });
        let mut view = Self {
            icon_theme,
            client,
            terminal,
            prompts,
            focus: cx.focus_handle(),
            path_input,
            _path_subscription: path_subscription,
            _connection_task: connection_task,
            directory: ".".into(),
            pending_directory: None,
            path_controls,
            _path_blur: path_blur,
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
            native_pending: false,
            closed: false,
            followed_directory,
            menu: None,
            actions_focus,
            _actions_blur: actions_blur,
            editor: None,
            error: None,
            notice: None,
            listing_task: None,
            mutation_task: None,
            progress_task: None,
            transfers: Vec::new(),
            next_transfer: 0,
            refresh_after_upload: false,
            scroll: UniformListScrollHandle::default(),
            transfer_scroll: UniformListScrollHandle::default(),
            conflict_policy: SftpConflictPolicy::Rename,
            last_download_directory: None,
            preview: None,
        };
        view.navigate(
            view.followed_directory
                .clone()
                .unwrap_or_else(|| ".".into()),
            cx,
        );
        view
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
            || self.native_pending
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

    pub fn apply_settings(&mut self, theme: SftpIconTheme, cx: &mut Context<Self>) {
        self.icon_theme = theme;
        self.path_input.update(cx, |_, cx| cx.notify());
        if let Some(editor) = &self.editor {
            editor.input.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    pub fn has_active_transfers(&self) -> bool {
        self.active_transfer_count() > 0
    }

    pub fn transfer_count(&self) -> usize {
        self.transfers.len()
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

    pub fn has_failed_transfers(&self) -> bool {
        self.transfers
            .iter()
            .any(|row| matches!(row.progress.state, SftpTransferState::Failed(_)))
    }

    pub fn has_pending_name(&self) -> bool {
        self.editor.is_some()
    }

    pub fn is_busy(&self) -> bool {
        self.mutating || self.has_active_transfers()
    }

    pub fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closed || self.native_pending || self.prompts.is_busy() || self.prompts.is_blocked()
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
        self.native_pending = true;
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
                this.native_pending = false;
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

    fn open_entry(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.closed || self.loading || self.mutating || self.native_pending {
            return;
        }
        let Some(entry) = self.entries.get(index).cloned() else {
            return;
        };
        if entry.is_symlink {
            self.generation = self.generation.wrapping_add(1);
            let generation = self.generation;
            self.loading = true;
            self.error = None;
            self.notice = None;
            self.editor = None;
            let client = self.client.clone();
            let task = cx.background_executor().spawn(async move {
                client
                    .is_dir(&entry.path)
                    .await
                    .map(|is_dir| (entry, is_dir))
            });
            self.listing_task = Some(cx.spawn(async move |this, cx| {
                let result = task.await;
                let _ = this.update(cx, |this, cx| {
                    if this.closed || generation != this.generation {
                        return;
                    }
                    this.loading = false;
                    match result {
                        Ok((entry, true)) => this.enter_directory(entry.path, cx),
                        Ok((entry, false)) => this.download_entries(vec![entry], cx),
                        Err(error) => {
                            this.error = Some(rustterm::i18n::Message::with_arg(
                                i18n_key::TERMINAL_COULD_NOT_OPEN_ITEM_ERROR,
                                "error",
                                rustterm::i18n::Message::from_error(error),
                            ));
                        }
                    }
                    this.refresh_completed_uploads(cx);
                    cx.notify();
                });
            }));
            cx.notify();
        } else if entry.is_dir {
            self.enter_directory(entry.path, cx);
        } else {
            self.download_entries(vec![entry], cx);
        }
        self.focus(window, cx);
    }

    fn begin_name(&mut self, rename: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.client.is_connected()
            || !self.directory_ready
            || self.loading
            || self.mutating
            || self.native_pending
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
        let input = cx.new(|cx| action.input(cx));
        let subscription = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::Submit) {
                this.submit_name(window, cx);
            }
        });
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
            || !self.directory_ready
            || self.loading
            || self.mutating
            || self.native_pending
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
        if !valid_remote_name(&name) {
            self.error =
                Some(i18n_key::TERMINAL_NAMES_MUST_NOT_BE_EMPTY_OR_OR_CONTAIN_OR_NUL.into());
            cx.notify();
            return;
        }
        let Some(editor) = self.editor.take() else {
            return;
        };
        let operation = match editor.action {
            NameAction::CreateDirectory { directory } => {
                Mutation::CreateDirectory(remote_join(&directory, &name))
            }
            NameAction::Rename { entry, directory } => {
                if entry.name == name {
                    self.focus(window, cx);
                    self.refresh_completed_uploads(cx);
                    cx.notify();
                    return;
                }
                Mutation::Rename {
                    old: entry.path,
                    new: remote_join(&directory, &name),
                }
            }
        };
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
            || self.native_pending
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
        self.native_pending = true;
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
                this.native_pending = false;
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

    fn choose_upload(&mut self, cx: &mut Context<Self>) {
        if !self.client.is_connected()
            || !self.directory_ready
            || self.loading
            || self.mutating
            || self.native_pending
        {
            return;
        }
        let Some(permit) = self.prompts.acquire() else {
            return;
        };
        self.native_pending = true;
        let directory = self.directory.clone();
        let response = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: true,
            prompt: Some(tr(i18n_key::SFTP_SELECT_FILES_OR_FOLDERS_TO_UPLOAD).into()),
        });
        cx.spawn(async move |this, cx| {
            let response = response.await;
            let _ = this.update(cx, |this, cx| {
                let valid = permit.is_valid();
                drop(permit);
                this.native_pending = false;
                if !valid {
                    cx.notify();
                    return;
                }
                match response {
                    Ok(Ok(Some(paths))) => {
                        if paths.len() > MAX_TRANSFER_ROWS {
                            this.error = Some(rustterm::i18n::Message::with_arg(
                                i18n_key::SFTP_SELECT_AT_MOST_LIMIT_FILES_AT_A_TIME_UPLOAD_LARGER,
                                "limit",
                                MAX_TRANSFER_ROWS,
                            ));
                            this.refresh_completed_uploads(cx);
                            cx.notify();
                            return;
                        }
                        let mut jobs = Vec::new();
                        for local in paths {
                            let Some(name) = local
                                .file_name()
                                .and_then(|name| name.to_str())
                                .filter(|name| valid_remote_name(name))
                                .map(str::to_owned)
                            else {
                                this.error =
                                    Some(i18n_key::TERMINAL_A_SELECTED_FILE_HAS_AN_UNSUPPORTED_NAME_RENAME_IT_AND.into());
                                this.refresh_completed_uploads(cx);
                                cx.notify();
                                return;
                            };
                            jobs.push((
                                Direction::Upload,
                                local,
                                remote_join(&directory, &name),
                                name,
                            ));
                        }
                        this.enqueue(jobs, cx);
                    }
                    Ok(Ok(None)) => {}
                    _ => this.error = Some(i18n_key::COMMON_COULD_NOT_OPEN_THE_FILE_PICKER_PLEASE_TRY_AGAIN.into()),
                }
                this.refresh_completed_uploads(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn download_selected(&mut self, cx: &mut Context<Self>) {
        self.download_entries(self.selected_entries(), cx);
    }

    fn download_entries(&mut self, entries: Vec<SftpEntry>, cx: &mut Context<Self>) {
        if !self.client.is_connected()
            || !self.directory_ready
            || self.loading
            || self.mutating
            || self.native_pending
            || entries.is_empty()
        {
            return;
        }
        if entries
            .iter()
            .any(|entry| entry.is_symlink || !valid_component(&entry.name))
        {
            self.error = Some(
                i18n_key::SFTP_DIRECTORY_TRANSFERS_DO_NOT_FOLLOW_SYMBOLIC_LINKS_OR_SPECIAL_FILES
                    .into(),
            );
            cx.notify();
            return;
        }
        if entries.len() > MAX_TRANSFER_ROWS {
            self.error = Some(rustterm::i18n::Message::with_arg(
                i18n_key::SFTP_SELECT_AT_MOST_LIMIT_FILES_AT_A_TIME_DOWNLOAD_LARGER,
                "limit",
                MAX_TRANSFER_ROWS,
            ));
            cx.notify();
            return;
        }
        let Some(permit) = self.prompts.acquire() else {
            return;
        };
        self.native_pending = true;
        if let [entry] = entries.as_slice()
            && !entry.is_dir
        {
            let entry = entry.clone();
            let directory = download_start_directory(
                self.last_download_directory.as_deref(),
                dirs::download_dir,
                dirs::home_dir,
            );
            let response = cx.prompt_for_new_path(&directory, Some(&entry.name));
            cx.spawn(async move |this, cx| {
                let response = response.await;
                let _ = this.update(cx, |this, cx| {
                    let valid = permit.is_valid();
                    drop(permit);
                    this.native_pending = false;
                    if !valid {
                        cx.notify();
                        return;
                    }
                    match response {
                        Ok(Ok(Some(local))) => {
                            this.last_download_directory = local.parent().map(Path::to_owned);
                            let name = local
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned();
                            this.enqueue(vec![(Direction::Download, local, entry.path, name)], cx);
                        }
                        Ok(Ok(None)) => {}
                        _ => {
                            this.error = Some(
                                i18n_key::TERMINAL_COULD_NOT_OPEN_THE_SAVE_DIALOG_PLEASE_TRY_AGAIN
                                    .into(),
                            )
                        }
                    }
                    this.refresh_completed_uploads(cx);
                    cx.notify();
                });
            })
            .detach();
        } else {
            let response = cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some(tr(i18n_key::TERMINAL_SELECT_A_DOWNLOAD_FOLDER).into()),
            });
            cx.spawn(async move |this, cx| {
                let response = response.await;
                let _ = this.update(cx, |this, cx| {
                    let valid = permit.is_valid();
                    drop(permit);
                    this.native_pending = false;
                    if !valid {
                        cx.notify();
                        return;
                    }
                    match response {
                        Ok(Ok(Some(paths))) => {
                            if let Some(directory) = paths.into_iter().next() {
                                this.last_download_directory = Some(directory.clone());
                                this.enqueue(
                                    entries
                                        .into_iter()
                                        .map(|entry| {
                                            (
                                                Direction::Download,
                                                directory.join(&entry.name),
                                                entry.path,
                                                entry.name,
                                            )
                                        })
                                        .collect(),
                                    cx,
                                );
                            }
                        }
                        Ok(Ok(None)) => {}
                        _ => this.error = Some(
                            i18n_key::TERMINAL_COULD_NOT_OPEN_THE_FOLDER_PICKER_PLEASE_TRY_AGAIN
                                .into(),
                        ),
                    }
                    this.refresh_completed_uploads(cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn enqueue(&mut self, jobs: Vec<(Direction, PathBuf, String, String)>, cx: &mut Context<Self>) {
        if self.closed || jobs.is_empty() {
            return;
        }
        let active = self
            .transfers
            .iter()
            .filter(|row| !finished(&row.progress.state))
            .count();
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
        for (direction, local, remote, name) in jobs {
            let id = self.next_transfer;
            self.next_transfer = self.next_transfer.wrapping_add(1);
            self.transfers.push(TransferRow {
                id,
                batch,
                name,
                local,
                remote,
                direction,
                transfer: None,
                progress: SftpTransferProgress {
                    bytes_done: 0,
                    total_bytes: None,
                    state: SftpTransferState::Queued,
                },
                cancel_requested: false,
                policy: self.conflict_policy,
                retry: None,
            });
        }
        self.advance_queue();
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
            let result = if let Some(previous) = &row.retry {
                previous.retry(&self.client)
            } else {
                match row.direction {
                    Direction::Upload => {
                        self.client
                            .upload_tree(row.local.clone(), row.remote.clone(), row.policy)
                    }
                    Direction::Download => {
                        self.client
                            .download_tree(row.remote.clone(), row.local.clone(), row.policy)
                    }
                }
            };
            match result {
                Ok(transfer) => {
                    row.retry = None;
                    let progress = transfer.progress();
                    row.transfer = Some(transfer);
                    self.refresh_after_upload |= row.update_progress(progress);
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
                    self.refresh_after_upload |= row.update_progress(progress);
                    changed = true;
                }
            }
        }
        changed |= self.advance_queue();
        let active = self.has_active_transfers();
        if !active {
            self.refresh_completed_uploads(cx);
        }
        if changed {
            cx.emit(FileTransferEvent::Updated);
            cx.notify();
        }
        active
    }

    fn refresh_completed_uploads(&mut self, cx: &mut Context<Self>) {
        if self.closed
            || !self.refresh_after_upload
            || self.has_active_transfers()
            || self.mutating
            || self.native_pending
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
        let detail = format!("{}\n\n{}", display_name(&row.name), error);
        let Some(permit) = self.prompts.acquire() else {
            return;
        };
        self.native_pending = true;
        let answer = window.prompt(
            PromptLevel::Warning,
            tr(i18n_key::TERMINAL_FILE_TRANSFER_FAILED),
            Some(&detail),
            &[tr(i18n_key::COMMON_CLOSE)],
            cx,
        );
        cx.spawn(async move |this, cx| {
            let _ = answer.await;
            drop(permit);
            let _ = this.update(cx, |this, cx| {
                this.native_pending = false;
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
        if self.native_pending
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
        } else if self.native_pending || self.prompts.is_busy() || self.prompts.is_blocked() {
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
        self.advance_queue();
        self.progress_task = Some(cx.spawn(async move |this, cx| {
            loop {
                Timer::after(Duration::from_millis(100)).await;
                if !this
                    .update(cx, |this, cx| this.poll_transfers(cx))
                    .unwrap_or(false)
                {
                    break;
                }
            }
        }));
        cx.emit(FileTransferEvent::Updated);
        cx.notify();
    }

    fn render_transfer(&self, row: &TransferRow, cx: &mut Context<Self>) -> AnyElement {
        let id = row.id;
        let name = escaped_name(row.displayed_name()).into_owned();
        let (state, color) = if row.cancel_requested && !finished(&row.progress.state) {
            (
                tr(i18n_key::TERMINAL_CANCELLING).to_owned(),
                ui::colors().muted,
            )
        } else {
            match &row.progress.state {
                SftpTransferState::Queued => {
                    (tr(i18n_key::TERMINAL_QUEUED).to_owned(), ui::colors().muted)
                }
                SftpTransferState::Running => (
                    match row.progress.total_bytes {
                        Some(total) => format!(
                            "{} / {}",
                            format_bytes(row.progress.bytes_done),
                            format_bytes(total)
                        ),
                        None => format_bytes(row.progress.bytes_done),
                    },
                    ui::colors().accent,
                ),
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
                    .child(name.clone())
                    .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(name.clone())).into()),
            )
            .child(
                div()
                    .max_w(px(320.))
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(rgb(color))
                    .child(state),
            )
            .when(
                !finished(&row.progress.state) && !row.cancel_requested,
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
                    .child(
                        if matches!(editor.action, NameAction::CreateDirectory { .. }) {
                            tr(i18n_key::TERMINAL_FOLDER_NAME)
                        } else {
                            tr(i18n_key::TERMINAL_NEW_NAME)
                        },
                    )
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
        if let Some(last) = self.transfers.last() {
            let batch_counts = completed_batch_counts(
                self.transfers
                    .iter()
                    .rev()
                    .take_while(|row| row.batch == last.batch)
                    .map(|row| &row.progress.state),
            );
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

fn download_start_directory(
    last: Option<&Path>,
    downloads: impl FnOnce() -> Option<PathBuf>,
    home: impl FnOnce() -> Option<PathBuf>,
) -> PathBuf {
    last.filter(|p| p.is_dir())
        .map(Path::to_owned)
        .or_else(|| downloads().filter(|p| p.is_dir()))
        .or_else(home)
        .unwrap_or_else(|| PathBuf::from("."))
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

fn valid_component(name: &str) -> bool {
    if name.contains('\0') {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(components.next(), Some(Component::Normal(component)) if component == name)
        && components.next().is_none()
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

fn display_name(name: &str) -> String {
    if let Some((end, _)) = name.char_indices().nth(512) {
        format!("{}…", escaped_name(&name[..end]))
    } else {
        escaped_name(name).into_owned()
    }
}

pub(super) fn escaped_name(name: &str) -> std::borrow::Cow<'_, str> {
    let escape = |ch: char| {
        ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    if !name.chars().any(escape) {
        return name.into();
    }
    let mut display = String::with_capacity(name.len());
    for ch in name.chars() {
        if escape(ch) {
            display.extend(ch.escape_default());
        } else {
            display.push(ch);
        }
    }
    display.into()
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
    fn downloads_prefer_the_last_existing_folder_then_the_system_downloads() {
        let root = tempfile::tempdir().unwrap();
        let system = root.path().join("Downloads");
        let chosen = root.path().join("project");
        std::fs::create_dir(&system).unwrap();
        std::fs::create_dir(&chosen).unwrap();
        let start = |last| {
            download_start_directory(last, || Some(system.clone()), || Some(root.path().into()))
        };
        assert_eq!(start(None), system);
        assert_eq!(start(Some(chosen.as_path())), chosen);
        std::fs::remove_dir(&chosen).unwrap();
        assert_eq!(start(Some(chosen.as_path())), system);
        std::fs::remove_dir(&system).unwrap();
        assert_eq!(start(None), root.path());
    }

    #[test]
    fn transfer_batch_counts_completed_files_and_skips_only_after_all_rows_finish() {
        let copied = SftpTransferState::Completed(SftpTransferOutcome::Transferred {
            name: "logs".into(),
            files: 8,
            skipped: 1,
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
            assert!(!valid_component(name), "unexpected filename: {name:?}");
            assert!(
                !valid_remote_name(name),
                "unexpected remote filename: {name:?}"
            );
        }
        for name in ["报告 2026.txt", ".profile", "name with spaces", "a..b"] {
            assert!(valid_component(name));
            assert!(valid_remote_name(name));
            assert_eq!(
                Path::new("/chosen").join(name).parent(),
                Some(Path::new("/chosen"))
            );
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn linux_download_names_preserve_colons_and_backslashes() {
        for name in ["backup:2026", "a\\b", "C:report", "..\\report"] {
            assert!(valid_remote_name(name));
            assert!(valid_component(name));
            let target = Path::new("/chosen").join(name);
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
        assert!(valid_component(name));
        assert_eq!(remote_join("/data", name), format!("/data/{name}"));
        assert!(display_name(&"x".repeat(10_000)).chars().count() <= 513);
    }
}
