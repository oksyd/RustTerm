#[cfg(test)]
mod interaction_tests;
mod model;
mod navigation;
mod render;

use super::{
    text_input::{InputEvent, TextInput},
    ui,
};
use gpui::NavigationDirection::{Back, Forward};
use gpui::{
    App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, Global, KeyDownEvent,
    PromptLevel, PromptResponse, ScrollHandle, ScrollStrategy, UniformListScrollHandle, Window,
};
use model::{Directory, PickerMode, Place};
use navigation::{FolderHistory, Visit};
use rustterm::i18n::{messages as key, tr};
use std::{
    cell::RefCell,
    io,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};
use ui::file_sort::{Column, FileSort};

const ROW_HEIGHT: f32 = 36.;
type LocalTarget = Result<Option<PathBuf>, &'static str>;

pub(super) enum Purpose {
    UploadFiles,
    OpenRdp,
    SaveRdp(String),
    UploadItems(String),
    CopyToRemoteClipboard,
    ShareReadOnlyFolder,
    DownloadDirectory,
    DownloadItems(usize),
    SaveFile(String),
}

impl Purpose {
    fn mode(&self) -> PickerMode {
        match self {
            Self::UploadFiles => PickerMode::Files,
            Self::UploadItems(_) | Self::CopyToRemoteClipboard => PickerMode::FilesAndDirectories,
            Self::DownloadDirectory | Self::DownloadItems(_) | Self::ShareReadOnlyFolder => {
                PickerMode::Directory
            }
            Self::OpenRdp => PickerMode::RdpFile,
            Self::SaveFile(_) | Self::SaveRdp(_) => PickerMode::SaveFile,
        }
    }

    fn file_target(&self, dir: &Directory, mut path: PathBuf) -> LocalTarget {
        let export = matches!(self, Self::SaveRdp(_));
        if export {
            if path.extension().is_none() {
                path.set_extension("rdp");
            }
            if !crate::app::is_rdp_file(&path) {
                return Err(key::RDP_FILE_EXTENSION);
            }
        }
        // SFTP can prompt before replacing a regular file, never a directory.
        if dir
            .entry_at(&path)
            .is_some_and(|entry| entry.is_dir || export)
        {
            return Err(key::RDP_FILE_EXISTS);
        }
        Ok(Some(path))
    }
}

#[derive(Default)]
struct PickerHistory {
    upload: Option<PathBuf>,
    download: Option<PathBuf>,
    share: Option<PathBuf>,
    rdp: Option<PathBuf>,
}

impl Global for PickerHistory {}

pub(super) fn capacity_error(required: usize, available: usize) -> Option<rustterm::i18n::Message> {
    (required > available).then(|| {
        rustterm::i18n::Message::with_args(
            key::PICKER_OVER_CAPACITY,
            vec![
                ("selected", required.into()),
                ("available", available.into()),
            ],
        )
    })
}

pub(super) fn pick(
    purpose: Purpose,
    connection: &str,
    window: &mut Window,
    cx: &mut App,
) -> impl Future<Output = Option<Vec<PathBuf>>> + use<> {
    pick_with_capacity(purpose, connection, None, window, cx)
}

pub(super) fn pick_with_capacity(
    purpose: Purpose,
    connection: &str,
    capacity: Option<Entity<usize>>,
    window: &mut Window,
    cx: &mut App,
) -> impl Future<Output = Option<Vec<PathBuf>>> + use<> {
    let key = match purpose {
        Purpose::OpenRdp => key::RDP_FILE_IMPORT,
        Purpose::SaveRdp(_) => key::RDP_FILE_EXPORT,
        Purpose::UploadFiles | Purpose::UploadItems(_) => key::PICKER_UPLOAD_TO,
        Purpose::CopyToRemoteClipboard => key::PICKER_COPY_TO_REMOTE_CLIPBOARD,
        Purpose::ShareReadOnlyFolder => key::PICKER_SHARE_READ_ONLY,
        Purpose::DownloadDirectory | Purpose::DownloadItems(_) | Purpose::SaveFile(_) => {
            key::PICKER_DOWNLOAD_FROM
        }
    };
    let title = rustterm::trf!(key, connection = connection);
    let history = cx.default_global::<PickerHistory>();
    let last = if matches!(purpose, Purpose::OpenRdp | Purpose::SaveRdp(_)) {
        &history.rdp
    } else if matches!(purpose, Purpose::ShareReadOnlyFolder) {
        &history.share
    } else if purpose.mode().selects_sources() {
        &history.upload
    } else {
        &history.download
    }
    .clone();
    let output = Rc::new(RefCell::new(None));
    let view = cx.new(|cx| {
        let mut picker = Picker::new(purpose, title, output.clone(), last, window, cx);
        if let Some(available) = capacity {
            cx.observe(&available, |picker, _, cx| {
                picker.clear_hint(cx);
                cx.notify();
            })
            .detach();
            picker.capacity = Some(available);
        }
        picker
    });
    // GPUI builds the prompt synchronously; only this parent window gets the picker.
    cx.set_prompt_builder(move |_, _, _, _, handle, window, cx| {
        ui::prompt::register_cancel(&view, 0, window, cx);
        handle.with_view(view.clone(), window, cx)
    });
    let response = window.prompt(
        PromptLevel::Info,
        "",
        None,
        &[tr(key::COMMON_CANCEL), tr(key::COMMON_OK)],
        cx,
    );
    ui::prompt::install(cx);
    async move {
        if response.await.ok() == Some(1) {
            output.borrow_mut().take()
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Control {
    Places,
    Path,
    List,
    Name,
    Cancel,
    Accept,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListingState {
    Idle,
    Browsing,
    ResolvingInput { filename_edited: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowAction {
    Toggle,
    Open,
    Range { additive: bool },
}

// A drive list and its in-flight scan belong to a single opening of the menu.
#[derive(Default)]
struct PlacesMenu {
    loading: Option<gpui::Task<()>>,
    entries: Vec<Place>,
    current: Option<usize>,
    cursor: usize,
    scroll: ScrollHandle,
}

struct Picker {
    purpose: Purpose,
    capacity: Option<Entity<usize>>,
    title: String,
    output: Rc<RefCell<Option<Vec<PathBuf>>>>,
    focus: FocusHandle,
    control: Control,
    query: Entity<TextInput>,
    matches: Vec<usize>,
    awaiting_first_match: bool,
    path_input: Entity<TextInput>,
    filename: Option<Entity<TextInput>>,
    editing: bool,
    directory: Option<Arc<Directory>>,
    history: FolderHistory,
    crumbs: Vec<(String, PathBuf)>,
    crumb_scroll: ScrollHandle,
    scroll: UniformListScrollHandle,
    cursor: Option<usize>,
    first_click: Option<(u64, usize)>,
    sort: FileSort,
    listing_state: ListingState,
    needs_refresh: bool,
    generation: u64,
    error: Option<String>,
    menu: Option<PlacesMenu>,
    locations_button: Option<gpui::Bounds<gpui::Pixels>>,
    panel_bounds: Option<gpui::Bounds<gpui::Pixels>>,
    hint: Option<render::PickerHint>,
}

impl Picker {
    fn new(
        purpose: Purpose,
        title: String,
        output: Rc<RefCell<Option<Vec<PathBuf>>>>,
        last: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = |placeholder, filename: Option<&str>, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut input = TextInput::new(placeholder, false, cx);
                input.set_borderless(true, cx);
                if let Some(name) = filename {
                    input.set_inline_literal(cx);
                    input.set_filename(Some(name), false, key::SFTP_INVALID_LOCAL_NAME, cx);
                } else {
                    input.set_local_path(cx);
                }
                input
            })
        };
        let query = ui::speed_search::input(cx);
        cx.subscribe(&query, |this: &mut Self, _, event, cx| {
            if matches!(event, InputEvent::Changed) {
                this.awaiting_first_match = true;
                this.update_matches(cx);
            }
        })
        .detach();
        cx.observe(&query, |_, _, cx| cx.notify()).detach();
        cx.on_blur(&query.read(cx).focus_handle(), window, |this, _, cx| {
            this.clear_search(cx)
        })
        .detach();
        let path_input = input(key::PICKER_EDIT_PATH, None, cx);
        let filename = if let Purpose::SaveFile(name) | Purpose::SaveRdp(name) = &purpose {
            Some(input(key::PICKER_FILENAME, Some(name), cx))
        } else {
            None
        };
        if let Some(field) = &filename {
            cx.on_focus(
                &field.read(cx).focus_handle(),
                window,
                |this: &mut Self, window, cx| {
                    this.control = Control::Name;
                    if this.path_changed(cx) {
                        this.submit_path(Control::Name, window, cx);
                    } else {
                        this.stop_editing_path();
                    }
                    cx.notify();
                },
            )
            .detach();
        }
        for field in std::iter::once(&path_input).chain(&filename) {
            cx.subscribe(field, |this: &mut Self, field, event, cx| {
                let path = field == this.path_input;
                if path {
                    this.error = None;
                    if matches!(event, InputEvent::Changed) {
                        // A corrected address can be submitted before the old lookup finishes.
                        this.cancel_path_lookup();
                    }
                } else if let ListingState::ResolvingInput { filename_edited } =
                    &mut this.listing_state
                    && matches!(event, InputEvent::Changed | InputEvent::Rejected(_))
                {
                    *filename_edited = true;
                }
                if let InputEvent::Rejected(reason) = event {
                    let message = match *reason {
                        key::REDIS_TEXT_IS_LIMITED_TO_64_KIB => *reason,
                        _ if path => key::PICKER_INVALID_PATH,
                        _ => key::SFTP_INVALID_LOCAL_NAME,
                    };
                    field.update(cx, |input, cx| input.show_rejection(message, cx));
                }
                cx.notify();
            })
            .detach();
        }
        let mut picker = Self {
            purpose,
            capacity: None,
            title,
            output,
            focus: cx.focus_handle(),
            control: Control::List,
            query,
            matches: Vec::new(),
            awaiting_first_match: false,
            path_input,
            filename,
            editing: false,
            directory: None,
            history: FolderHistory::default(),
            crumbs: Vec::new(),
            crumb_scroll: ScrollHandle::new(),
            scroll: UniformListScrollHandle::new(),
            cursor: None,
            first_click: None,
            sort: FileSort::default(),
            listing_state: ListingState::Idle,
            needs_refresh: false,
            generation: 0,
            error: None,
            menu: None,
            locations_button: None,
            panel_bounds: None,
            hint: None,
        };
        let mode = picker.purpose.mode();
        picker.load(
            async move { Directory::initial(last.as_deref(), mode) },
            Visit::Browse,
            window,
            cx,
        );
        picker
    }

    fn load(
        &mut self,
        read: impl Future<Output = io::Result<Directory>> + Send + 'static,
        mut visit: Visit,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.listing_state = if matches!(visit, Visit::Input { .. }) {
            ListingState::ResolvingInput {
                filename_edited: false,
            }
        } else {
            ListingState::Browsing
        };
        self.error = None;
        self.menu = None;
        let previous = self.directory.clone();
        let previous_cursor = self.cursor;
        let viewport = ui::RowViewport::read(&self.scroll.0.borrow().base_handle, ROW_HEIGHT);
        let sort = self.sort;
        let history = self.history.candidates(&visit);
        let explicit_folder =
            self.purpose.mode().needs_destination() && matches!(visit, Visit::Input { .. });
        let task = cx.background_executor().spawn(async move {
            let mut dir = read.await?;
            let mut cursor = dir.initial_cursor(previous.as_deref());
            if sort != FileSort::default() {
                cursor = dir.sort(sort, cursor);
            }
            let restored = previous
                .as_deref()
                .filter(|_| !explicit_folder)
                .and_then(|old| dir.refresh_position(old, previous_cursor, viewport, sort));
            let position = restored.or_else(|| {
                // Returning to a parent should reveal the folder just left,
                // even when a typed path bypassed the old cursor.
                history
                    .iter()
                    .rev()
                    .find_map(|item| item.restore(&dir, sort))
                    .filter(|(row, _)| cursor.is_none() || *row == cursor)
            });
            Ok::<_, io::Error>((dir, restored.is_some(), position.unwrap_or((cursor, None))))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            crate::app::interaction::update_origin(&this, cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                let loading = std::mem::replace(&mut this.listing_state, ListingState::Idle);
                // Accept a submitted address only while it still matches. An earlier
                // browse must not change the base of a new relative address.
                let stale = match (&visit, &result) {
                    (
                        Visit::Input {
                            text: submitted, ..
                        },
                        _,
                    ) => this.entered_path(cx) != Some(submitted.as_str()),
                    (_, Ok((dir, ..))) if this.editing => this
                        .directory
                        .as_ref()
                        .is_some_and(|old| old.path != dir.path),
                    _ => false,
                };
                if stale {
                    cx.notify();
                    return;
                }
                match result {
                    Ok((dir, refreshed, (cursor, offset))) => {
                        if !refreshed {
                            this.crumbs = model::breadcrumbs(&dir.path);
                            this.crumb_scroll
                                .scroll_to_item(this.crumbs.len().saturating_sub(1));
                            // An explicitly entered file is ready for review. Keep any
                            // filename edits made while its directory was loading.
                            if let Visit::Input { next, .. } = &mut visit
                                && let Some(name) = dir.save_filename()
                                && let Some(field) = &this.filename
                                && matches!(
                                    loading,
                                    ListingState::ResolvingInput {
                                        filename_edited: false
                                    }
                                )
                                && !field.read(cx).has_pending_input()
                            {
                                field.update(cx, |f, cx| {
                                    f.set_filename(
                                        Some(name),
                                        false,
                                        key::SFTP_INVALID_LOCAL_NAME,
                                        cx,
                                    )
                                });
                                if *next == Control::List {
                                    *next = Control::Name;
                                }
                            }
                        }
                        this.cursor = cursor;
                        if let Some(y) = offset {
                            let mut scroll = this.scroll.0.borrow_mut();
                            scroll.deferred_scroll_to_item = None;
                            scroll
                                .base_handle
                                .set_offset(gpui::point(gpui::px(0.), gpui::px(-y)));
                        } else {
                            this.reveal_cursor();
                        }
                        if let Some(old) = &this.directory {
                            this.history.arrived(
                                old,
                                previous_cursor,
                                viewport,
                                sort,
                                &dir.path,
                                &visit,
                            );
                        }
                        this.directory = Some(Arc::new(dir));
                        this.needs_refresh = false;
                        if let Visit::Input { next, .. } = visit {
                            this.focus_control(next, window, cx);
                        }
                    }
                    Err(err) => {
                        this.error = Some(err.to_string());
                        if let Visit::Input { refresh, .. } = visit {
                            this.needs_refresh |= refresh;
                            this.control = Control::Path;
                            this.path_input.read(cx).focus_handle().focus(window, cx);
                        } else if !this.needs_refresh
                            && this.purpose.mode().needs_destination()
                            && let Some(dir) = &mut this.directory
                        {
                            // A failed visit leaves the old listing visible. Its parent
                            // or a previous check must not become the new destination.
                            Arc::make_mut(dir).clear_destination();
                        }
                    }
                }
                this.update_matches(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn navigate(&mut self, path: PathBuf, window: &Window, cx: &mut Context<Self>) {
        let mode = self.purpose.mode();
        self.load(
            async move { Directory::browse(&path, mode) },
            Visit::Browse,
            window,
            cx,
        );
    }

    fn refresh(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.listing_state == ListingState::Idle
            && let Some(dir) = &self.directory
        {
            // Keep the snapshot for restoring checks on retry. Once a refresh
            // starts, its paths are not actionable until a listing succeeds.
            self.needs_refresh = true;
            self.navigate(dir.path.clone(), window, cx);
        }
    }

    fn listing_ready(&self) -> bool {
        self.listing_state == ListingState::Idle && !self.needs_refresh
    }

    fn sort_files(&mut self, column: Column, window: &mut Window, cx: &mut Context<Self>) {
        if !self.listing_ready() {
            return;
        }
        let Some(dir) = self.directory.as_mut().map(Arc::make_mut) else {
            return;
        };
        self.generation = self.generation.wrapping_add(1);
        self.sort.select(column);
        self.cursor = dir.sort(self.sort, self.cursor);
        if self.query.read(cx).focus_handle().is_focused(window) {
            self.update_matches(cx);
        } else if !matches!(self.control, Control::Path | Control::Name) {
            self.focus_control(Control::List, window, cx);
        }
        self.reveal_cursor();
        cx.notify();
    }

    fn reveal_cursor(&self) {
        self.scroll.scroll_to_item_strict(
            self.cursor.unwrap_or(0),
            if self.cursor.is_some() {
                ScrollStrategy::Center
            } else {
                ScrollStrategy::Top
            },
        );
    }

    fn edit_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.control = Control::Path;
        let current = self
            .directory
            .as_ref()
            .map(|dir| dir.path.as_path())
            .unwrap_or(Path::new(""));
        self.path_input.update(cx, |input, cx| {
            if !self.editing {
                input.set_exact_line(current.to_str(), key::PICKER_INVALID_PATH, cx);
            }
            input.select_all(cx);
        });
        self.editing = true;
        self.path_input.read(cx).focus_handle().focus(window, cx);
        cx.notify();
    }

    // Pending and rejected edits still expose the last committed address.
    // It must not authorize navigation, even for a lookup already in flight.
    fn entered_path<'a>(&self, cx: &'a App) -> Option<&'a str> {
        let path = self.path_input.read(cx);
        path.submission_blocker().is_none().then(|| path.value())
    }

    fn path_changed(&self, cx: &App) -> bool {
        // Leaving a typed address must still submit it, even if "." points here.
        self.editing
            && self
                .directory
                .as_ref()
                .zip(self.entered_path(cx))
                .is_none_or(|(dir, text)| dir.path.as_os_str() != text)
    }

    // A changed address still has the old listing underneath it. Resolve the
    // address before handing focus to the list, without replaying the click.
    fn resolve_changed_path(
        &mut self,
        next: Control,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.path_changed(cx) {
            return false;
        }
        if !matches!(self.listing_state, ListingState::ResolvingInput { .. }) {
            self.submit_path(next, window, cx);
        }
        true
    }

    fn submit_path(&mut self, next: Control, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.entered_path(cx).map(str::to_owned) else {
            self.control = Control::Path;
            self.path_input.read(cx).focus_handle().focus(window, cx);
            return;
        };
        // A refresh keeps the original address and must never fall back to
        // treating a vanished directory as a new filename in Save As.
        let (target, refresh) = match &self.directory {
            Some(dir) => match model::resolve_path(&dir.path, &path) {
                Ok(target) if target == dir.path => (Some(Ok(dir.path.clone())), true),
                target => (Some(target), false),
            },
            None => (None, false),
        };
        let submitted = Visit::Input {
            text: path.clone(),
            next,
            refresh,
        };
        let mode = self.purpose.mode();
        self.load(
            async move {
                let target = target.unwrap_or_else(|| {
                    model::resolve_path(&model::initial_directory(mode), &path)
                })?;
                if refresh {
                    Directory::browse(&target, mode)
                } else {
                    Directory::open(&target, mode)
                }
            },
            submitted,
            window,
            cx,
        );
    }

    fn cancel_path_lookup(&mut self) {
        if matches!(self.listing_state, ListingState::ResolvingInput { .. }) {
            self.generation = self.generation.wrapping_add(1);
            self.listing_state = ListingState::Idle;
        }
    }

    fn stop_editing_path(&mut self) {
        self.cancel_path_lookup();
        self.editing = false;
    }

    fn focus_control(&mut self, control: Control, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_editing_path();
        self.control = control;
        match control {
            Control::List => {
                self.clear_search(cx);
                self.query.read(cx).focus_handle().focus(window, cx);
            }
            Control::Path => self.edit_path(window, cx),
            Control::Name => {
                if let Some(field) = &self.filename {
                    field.read(cx).focus_handle().focus(window, cx);
                }
            }
            _ => self.focus.focus(window, cx),
        }
    }

    fn open_places(&mut self, cx: &mut Context<Self>) {
        // The picker captures menu keys. Keep the active edit intact until a place is chosen.
        if self.menu.take().is_none() {
            let places = cx.background_executor().spawn(async { model::places() });
            let loading = cx.spawn(async move |this, cx| {
                let places = places.await;
                let _ = this.update(cx, |this, cx| {
                    this.show_places(places);
                    cx.notify();
                });
            });
            self.menu = Some(PlacesMenu {
                loading: Some(loading),
                ..Default::default()
            });
        }
        cx.notify();
    }

    fn show_places(&mut self, entries: Vec<Place>) {
        let current = self.directory.as_ref().and_then(|dir| {
            entries
                .iter()
                .enumerate()
                .filter(|(_, place)| dir.path.starts_with(&place.path))
                .max_by_key(|(_, place)| place.path.components().count())
                .map(|(i, _)| i)
        });
        self.menu = Some(PlacesMenu {
            entries,
            current,
            cursor: current.unwrap_or_default(),
            ..Default::default()
        });
    }

    fn activate_place(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(place) = self.menu.as_ref().and_then(|menu| menu.entries.get(index)) {
            let path = place.path.clone();
            self.focus_control(Control::List, window, cx);
            self.navigate(path, window, cx);
        }
    }

    fn choose(
        &mut self,
        index: usize,
        action: RowAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.listing_ready() {
            return;
        }
        let Some(dir) = self.directory.as_mut().map(Arc::make_mut) else {
            return;
        };
        let Some(entry) = dir.row(index) else {
            return;
        };
        if action == RowAction::Open && entry.is_dir {
            let path = entry.path.clone();
            self.focus_control(Control::List, window, cx);
            self.navigate(path, window, cx);
            return;
        }
        if action == RowAction::Open && self.purpose.mode() == PickerMode::RdpFile {
            dir.select(index);
            self.accept(cx);
            return;
        }
        if action == RowAction::Open
            && self.purpose.mode() != PickerMode::SaveFile
            && dir.is_selected(index)
        {
            if dir.selected_count() == 1 {
                self.accept(cx);
            } else if self.can_accept(cx) {
                // Confirm the entire batch explicitly, never via an individual row.
                self.focus_control(Control::Accept, window, cx);
                cx.notify();
            }
            return;
        }
        let mut focus = Control::List;
        if let Some(field) = &self.filename
            && !entry.is_dir
        {
            let name = entry.path.file_name().and_then(|name| name.to_str());
            field.update(cx, |input, cx| {
                input.set_filename(name, false, key::SFTP_INVALID_LOCAL_NAME, cx)
            });
            dir.select(index);
            if action == RowAction::Open {
                focus = Control::Name;
            }
        } else if let RowAction::Range { additive } = action {
            dir.select_range(self.cursor.unwrap_or(index), index, additive);
        } else {
            dir.toggle(index);
        }
        self.cursor = Some(index);
        self.focus_control(focus, window, cx);
        self.error = None;
        cx.notify();
    }

    // Source pickers have no local destination. Defer collecting their potentially
    // large selections until confirmation.
    fn local_target(&self, cx: &App) -> LocalTarget {
        if self.listing_state != ListingState::Idle {
            return Err(key::TERMINAL_LOADING_FILES);
        }
        if self.needs_refresh {
            return Err(key::TERMINAL_COULD_NOT_READ_THIS_DIRECTORY_CHANGE_THE_PATH_AND_TRY);
        }
        let Some(dir) = self.directory.as_ref().filter(|_| !self.editing) else {
            return Err(key::PICKER_CONFIRM_PATH_FIRST);
        };
        if self.purpose.mode().needs_destination() {
            let folder = dir
                .destination_folder()
                .ok_or(key::PICKER_FOLDER_UNAVAILABLE)?;
            let Some(field) = &self.filename else {
                return Ok(Some(folder.to_owned()));
            };
            let field = field.read(cx);
            if let Some(reason) = field.submission_blocker() {
                return Err(reason);
            }
            let target = model::save_target(folder, field.value())
                .map_err(|_| key::SFTP_INVALID_LOCAL_NAME)?;
            return self.purpose.file_target(dir, target);
        }
        if dir.selected_count() == 0 {
            return Err(key::COMMON_SELECT_AT_LEAST_ONE_ITEM);
        }
        Ok(None)
    }

    fn capacity_error(&self, cx: &App) -> Option<rustterm::i18n::Message> {
        let slots = *self.capacity.as_ref()?.read(cx);
        let required = match self.purpose {
            Purpose::DownloadItems(count) => count,
            Purpose::SaveFile(_) => 1,
            _ => self.directory.as_ref()?.selected_count(),
        };
        capacity_error(required, slots)
    }

    fn can_accept(&self, cx: &App) -> bool {
        self.local_target(cx).is_ok() && self.capacity_error(cx).is_none()
    }

    fn accept(&mut self, cx: &mut Context<Self>) {
        let (Ok(target), None) = (self.local_target(cx), self.capacity_error(cx)) else {
            return;
        };
        let Some(dir) = &self.directory else {
            return;
        };
        let paths = target.map_or_else(|| dir.selection(), |path| vec![path]);
        if paths.is_empty() {
            return;
        }
        let history = cx.default_global::<PickerHistory>();
        if matches!(self.purpose, Purpose::OpenRdp | Purpose::SaveRdp(_)) {
            history.rdp = Some(dir.path.clone());
        } else if matches!(self.purpose, Purpose::ShareReadOnlyFolder) {
            history.share = Some(dir.path.clone());
        } else if self.purpose.mode().selects_sources() {
            history.upload = Some(dir.path.clone());
        } else {
            history.download = if self.purpose.mode() == PickerMode::Directory {
                paths.first().cloned()
            } else {
                Some(dir.path.clone())
            };
        }
        *self.output.borrow_mut() = Some(paths);
        cx.emit(PromptResponse(1));
    }

    fn tab(&mut self, reverse: bool, window: &mut Window, cx: &mut Context<Self>) {
        let mut controls = vec![Control::Places, Control::Path, Control::List];
        if self.filename.is_some() {
            controls.push(Control::Name);
        }
        controls.push(Control::Cancel);
        if self.can_accept(cx) {
            controls.push(Control::Accept);
        }
        let current = if self
            .filename
            .as_ref()
            .is_some_and(|f| f.read(cx).focus_handle().is_focused(window))
        {
            Control::Name
        } else {
            self.control
        };
        let pos = controls
            .iter()
            .position(|slot| *slot == current)
            .unwrap_or(0);
        let next = if reverse {
            (pos + controls.len() - 1) % controls.len()
        } else {
            (pos + 1) % controls.len()
        };
        if !self.resolve_changed_path(controls[next], window, cx) {
            self.focus_control(controls[next], window, cx);
        }
    }

    fn clear_search(&mut self, cx: &mut Context<Self>) {
        self.matches.clear();
        self.awaiting_first_match = false;
        // End the edit even when a paste hasn't delivered any text yet.
        self.query.update(cx, |input, cx| input.clear(cx));
    }

    fn update_matches(&mut self, cx: &App) {
        self.matches.clear();
        let query = self.query.read(cx).value();
        // A query typed during navigation belongs to the incoming listing.
        if self.listing_ready()
            && !query.is_empty()
            && let Some(dir) = &self.directory
        {
            let names = (0..dir.len())
                .filter_map(|i| dir.row(i))
                .map(|entry| ui::escaped_name(&entry.name));
            self.matches = ui::speed_search::matching_names(names, query);
            // Once a query has matched, refresh restores the cursor by file
            // identity. Losing that file must not select another search hit.
            if self.awaiting_first_match
                && let Some(row) = ui::speed_search::nearest_match(&self.matches, self.cursor)
            {
                self.awaiting_first_match = false;
                self.reveal_match(Some(row));
            }
        }
    }

    fn reveal_match(&mut self, index: Option<usize>) {
        if let Some(index) = index {
            self.cursor = Some(index);
            self.scroll.scroll_to_item(index, ScrollStrategy::Center);
        }
    }

    fn choose_with_keyboard(
        &mut self,
        index: usize,
        action: RowAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if ui::ensure_uniform_selection_visible(&self.scroll, index, gpui::px(ROW_HEIGHT), cx) {
            self.choose(index, action, window, cx);
        }
    }

    fn set_all(&mut self, checked: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.listing_ready()
            || self.editing
            || ui::speed_search::active(&self.query, window, cx)
        {
            return;
        }
        if let Some(dir) = self.directory.as_mut() {
            Arc::make_mut(dir).set_all(checked);
            self.focus_control(Control::List, window, cx);
            self.clear_hint(cx);
            cx.notify();
        }
    }

    fn filename_pending(&self, cx: &App) -> bool {
        self.filename
            .as_ref()
            .is_some_and(|f| f.read(cx).has_pending_input())
    }

    fn has_pending_input(&self, cx: &App) -> bool {
        self.path_input.read(cx).has_pending_input()
            || self.query.read(cx).has_pending_input()
            || self.filename_pending(cx)
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_pending_input(cx) {
            return;
        }
        let k = &event.keystroke;
        let name = self
            .filename
            .as_ref()
            .filter(|f| f.read(cx).focus_handle().is_focused(window));
        let plain = ui::popup::command_key(event).is_some();
        let command =
            !k.modifiers.alt && !k.modifiers.shift && (k.modifiers.control || k.modifiers.platform);
        let searching = ui::speed_search::active(&self.query, window, cx);
        match k.key.as_str() {
            "enter" | "return" | "escape" if !plain => {}
            "space"
                if !plain
                    && (self.menu.is_some() || (!self.editing && name.is_none() && !searching)) => {
            }
            "l" if command => self.edit_path(window, cx),
            "escape" if self.menu.is_some() => self.menu = None,
            "escape" if searching => self.clear_search(cx),
            "escape" if self.editing => {
                self.error = None;
                self.focus_control(Control::List, window, cx);
            }
            "escape" => cx.emit(PromptResponse(0)),
            _ if self.menu.is_some() => {
                if let Some(menu) = self.menu.as_mut().filter(|m| !m.entries.is_empty()) {
                    let index = menu.cursor;
                    if let Some(next) =
                        ui::popup::next_index(event, index, &vec![true; menu.entries.len()])
                    {
                        menu.cursor = next;
                        menu.scroll.scroll_to_item(next);
                    } else if matches!(k.key.as_str(), "enter" | "return" | "space")
                        && ui::popup::ensure_selection_visible(&menu.scroll, index, cx)
                    {
                        self.activate_place(index, window, cx);
                    }
                }
            }
            _ if searching && ui::speed_search::blocks_activation(&self.query, event, cx) => {}
            "tab" if plain => self.tab(k.modifiers.shift, window, cx),
            "f5" if !k.modifiers.modified() => {
                if !event.is_held {
                    self.refresh(window, cx);
                }
            }
            "enter" | "return" if name.is_some() => self.accept(cx),
            "enter" | "return" if self.editing => self.submit_path(Control::List, window, cx),
            _ if self.editing || name.is_some() => return,
            "left" | "right"
                if self.control == Control::List && k.modifiers == gpui::Modifiers::alt() =>
            {
                if !event.is_held {
                    self.travel(if k.key == "left" { Back } else { Forward }, window, cx);
                }
            }
            "up" if self.control == Control::List && k.modifiers == gpui::Modifiers::alt() => {
                if !event.is_held
                    && self.listing_state == ListingState::Idle
                    && let Some(parent) = self.directory.as_ref().and_then(|dir| dir.path.parent())
                {
                    let parent = parent.to_owned();
                    self.clear_search(cx);
                    self.navigate(parent, window, cx);
                }
            }
            key if plain && searching && ui::speed_search::navigation_key(key) => {
                if ui::can_move_selection(event, self.cursor) {
                    self.reveal_match(ui::speed_search::destination(
                        key,
                        &self.matches,
                        self.cursor,
                        ui::page_rows(&self.scroll, ROW_HEIGHT),
                    ));
                }
            }
            "enter" | "return" if searching => {
                if let Some(i) = self
                    .cursor
                    .filter(|i| self.matches.binary_search(i).is_ok())
                {
                    self.choose_with_keyboard(i, RowAction::Open, window, cx);
                }
            }
            _ if searching => return,
            _ if self.control == Control::List
                && crate::app::clipboard::copy_shortcut(k, command) =>
            {
                if !event.is_held
                    && self.listing_ready()
                    && let Some(paths) = self
                        .directory
                        .as_deref()
                        .and_then(Directory::checked_paths_text)
                {
                    crate::app::clipboard::write(cx, gpui::ClipboardItem::new_string(paths));
                }
            }
            "a" if command
                && self.control == Control::List
                && self.purpose.mode().selects_sources() =>
            {
                if !event.is_held {
                    self.set_all(true, window, cx);
                }
            }
            "v" if command => {
                self.edit_path(window, cx);
                self.path_input
                    .update(cx, |input, cx| input.paste(window, cx));
            }
            _ if self.control == Control::List && TextInput::is_paste_shortcut(k) => {
                // A pending terminal copy belongs to the search field. Do not
                // consult the previous system clipboard while waiting for it.
                if crate::app::clipboard::SelectionBuffer::Clipboard.copy_pending(cx) {
                    return;
                }
                if !event.is_held
                    && let Some(item) = cx.read_from_clipboard()
                {
                    let field = if item
                        .entries()
                        .iter()
                        .any(|entry| matches!(entry, gpui::ClipboardEntry::ExternalPaths(_)))
                    {
                        self.edit_path(window, cx);
                        &self.path_input
                    } else {
                        &self.query
                    };
                    field.update(cx, |input, cx| input.paste_item(Some(item), cx));
                }
            }
            "enter" | "return" | "space" => match self.control {
                Control::Places => self.open_places(cx),
                Control::Cancel => cx.emit(PromptResponse(0)),
                Control::Accept => self.accept(cx),
                Control::List => {
                    if let Some(i) = self.cursor {
                        let action = if k.key == "space" {
                            RowAction::Toggle
                        } else {
                            RowAction::Open
                        };
                        self.choose_with_keyboard(i, action, window, cx)
                    }
                }
                _ => {}
            },
            _ if self.control == Control::List && self.move_cursor(event) => {}
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    fn move_cursor(&mut self, event: &KeyDownEvent) -> bool {
        let key = &event.keystroke;
        let modifiers = key.modifiers;
        let extend = modifiers.shift && self.purpose.mode().selects_sources();
        let additive = modifiers.control || modifiers.platform;
        if !self.listing_ready() || modifiers.alt || (additive && !extend) {
            return false;
        }
        let Some(dir) = self.directory.as_mut() else {
            return false;
        };
        let page = ui::page_rows(&self.scroll, ROW_HEIGHT);
        let cursor = self.cursor.or_else(|| dir.navigation_cursor());
        let Some(index) = ui::list_destination(&key.key, cursor, dir.len(), page) else {
            return false;
        };
        if !ui::can_move_selection(event, self.cursor) {
            return true;
        }
        if extend {
            Arc::make_mut(dir).select_range(cursor.unwrap_or(0), index, additive);
        }
        self.cursor = Some(index);
        self.scroll.scroll_to_item(index, ScrollStrategy::Center);
        true
    }
}

impl EventEmitter<PromptResponse> for Picker {}
impl Focusable for Picker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.query.read(cx).focus_handle()
    }
}
