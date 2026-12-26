#[cfg(test)]
mod interaction_tests;
mod model;
mod render;

use super::{
    text_input::{InputEvent, TextInput},
    ui,
};
use gpui::{
    App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, Global, KeyDownEvent,
    PromptLevel, PromptResponse, ScrollHandle, ScrollStrategy, UniformListScrollHandle, Window,
};
use model::{Directory, PickerMode, Place};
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

    fn selects_sources(&self) -> bool {
        matches!(
            self.mode(),
            PickerMode::Files | PickerMode::FilesAndDirectories
        )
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
    } else if purpose.selects_sources() {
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
    ResolvingInput,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowAction {
    Toggle,
    Open,
    Range { additive: bool },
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
    path_input: Entity<TextInput>,
    filename: Option<Entity<TextInput>>,
    editing: bool,
    directory: Option<Arc<Directory>>,
    crumbs: Vec<(String, PathBuf)>,
    crumb_scroll: ScrollHandle,
    scroll: UniformListScrollHandle,
    cursor: Option<usize>,
    sort: FileSort,
    listing_state: ListingState,
    needs_refresh: bool,
    generation: u64,
    error: Option<String>,
    menu: Option<usize>,
    locations_button: Option<gpui::Bounds<gpui::Pixels>>,
    panel_bounds: Option<gpui::Bounds<gpui::Pixels>>,
    hint: Option<render::PickerHint>,
    places: Vec<Place>,
    places_scroll: ScrollHandle,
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
        let input = |placeholder, value: &str, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut input = TextInput::new(placeholder, false, cx);
                input.set_inline_literal(cx);
                input.set_borderless(true, cx);
                input.set_value(value, cx);
                input
            })
        };
        let query = ui::speed_search::input(cx);
        cx.subscribe(&query, |this: &mut Self, _, event, cx| {
            if matches!(event, InputEvent::Changed) {
                this.update_matches(cx);
            }
        })
        .detach();
        cx.observe(&query, |_, _, cx| cx.notify()).detach();
        cx.on_blur(&query.read(cx).focus_handle(), window, |this, _, cx| {
            this.clear_search(cx)
        })
        .detach();
        let path_input = input(key::PICKER_EDIT_PATH, "", cx);
        let filename = if let Purpose::SaveFile(name) | Purpose::SaveRdp(name) = &purpose {
            Some(input(key::PICKER_FILENAME, name, cx))
        } else {
            None
        };
        if let Some(field) = &filename {
            cx.on_focus(
                &field.read(cx).focus_handle(),
                window,
                |this: &mut Self, _, cx| {
                    this.stop_editing_path();
                    this.control = Control::Name;
                    cx.notify();
                },
            )
            .detach();
            cx.subscribe(field, |this, _, event, cx| {
                if matches!(event, InputEvent::Changed) {
                    this.stop_editing_path();
                    cx.notify();
                }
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
            path_input,
            filename,
            editing: false,
            directory: None,
            crumbs: Vec::new(),
            crumb_scroll: ScrollHandle::new(),
            scroll: UniformListScrollHandle::new(),
            cursor: None,
            sort: FileSort::default(),
            listing_state: ListingState::Idle,
            needs_refresh: false,
            generation: 0,
            error: None,
            menu: None,
            locations_button: None,
            panel_bounds: None,
            hint: None,
            places: Vec::new(),
            places_scroll: ScrollHandle::new(),
        };
        let mode = picker.purpose.mode();
        picker.load(
            async move { Directory::initial(last.as_deref(), mode) },
            None,
            window,
            cx,
        );
        picker
    }

    fn load(
        &mut self,
        read: impl Future<Output = io::Result<Directory>> + Send + 'static,
        submitted: Option<String>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.listing_state = if submitted.is_some() {
            ListingState::ResolvingInput
        } else {
            ListingState::Browsing
        };
        self.error = None;
        self.menu = None;
        let previous = self.directory.clone();
        let previous_cursor = self.cursor;
        let offset = (-f32::from(self.scroll.0.borrow().base_handle.offset().y)).max(0.);
        let sort = self.sort;
        let task = cx.background_executor().spawn(async move {
            let mut dir = read.await?;
            let mut cursor = dir.initial_cursor(previous.as_deref());
            if sort != FileSort::default() {
                cursor = dir.sort(sort, cursor);
            }
            let restored = previous
                .as_deref()
                .and_then(|old| dir.restore(old, previous_cursor, (offset / ROW_HEIGHT) as usize));
            Ok::<_, io::Error>((dir, cursor, restored))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            crate::app::interaction::update_origin(&this, cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                this.listing_state = ListingState::Idle;
                if submitted
                    .as_deref()
                    .is_some_and(|s| s != this.path_input.read(cx).value())
                {
                    cx.notify();
                    return;
                }
                match result {
                    Ok((dir, cursor, restored)) => {
                        if let Some((cursor, top)) = restored {
                            this.cursor = cursor;
                            let mut scroll = this.scroll.0.borrow_mut();
                            scroll.deferred_scroll_to_item = None;
                            let y = top as f32 * ROW_HEIGHT + offset % ROW_HEIGHT;
                            scroll
                                .base_handle
                                .set_offset(gpui::point(gpui::px(0.), gpui::px(-y)));
                        } else {
                            this.crumbs = model::breadcrumbs(&dir.path);
                            this.crumb_scroll
                                .scroll_to_item(this.crumbs.len().saturating_sub(1));
                            this.cursor = cursor;
                            this.scroll
                                .scroll_to_item_strict(cursor.unwrap_or(0), ScrollStrategy::Top);
                            if let Some(field) = &this.filename
                                && let Some(path) = dir.selection().first()
                                && let Some(name) = path.file_name().and_then(|s| s.to_str())
                            {
                                field.update(cx, |f, cx| f.set_value(name, cx));
                            }
                        }
                        this.directory = Some(Arc::new(dir));
                        this.needs_refresh = false;
                        this.update_matches(cx);
                        if this.editing && submitted.is_some() {
                            this.focus_control(Control::List, window, cx);
                        }
                    }
                    Err(err) => this.error = Some(err.to_string()),
                }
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
            None,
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
        if !self.editing {
            self.focus_control(Control::List, window, cx);
        }
        self.scroll.scroll_to_item_strict(
            self.cursor.unwrap_or(0),
            if self.cursor.is_some() {
                ScrollStrategy::Center
            } else {
                ScrollStrategy::Top
            },
        );
        cx.notify();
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
                input.set_value(current.to_string_lossy(), cx);
            }
            input.select_all(cx);
        });
        self.editing = true;
        self.path_input.read(cx).focus_handle().focus(window, cx);
        cx.notify();
    }

    fn submit_path(&mut self, window: &Window, cx: &mut Context<Self>) {
        let path = self.path_input.read(cx).value().to_owned();
        let submitted = Some(path.clone());
        let current = self.directory.as_ref().map(|d| d.path.clone());
        let mode = self.purpose.mode();
        self.load(
            async move {
                let current = current.unwrap_or_else(|| model::initial_directory(mode));
                Directory::open(&model::resolve_path(&current, &path)?, mode)
            },
            submitted,
            window,
            cx,
        );
    }

    fn stop_editing_path(&mut self) {
        if self.listing_state == ListingState::ResolvingInput {
            self.generation = self.generation.wrapping_add(1);
            self.listing_state = ListingState::Idle;
        }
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
            self.menu = Some(0);
            self.places_scroll.scroll_to_top_of_item(0);
            let places = cx.background_executor().spawn(async { model::places() });
            cx.spawn(async move |this, cx| {
                let places = places.await;
                let _ = this.update(cx, |this, cx| {
                    this.places = places;
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn activate_place(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(place) = self.places.get(index) {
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
        self.cursor = Some(index);
        if self.purpose.mode() == PickerMode::SaveFile && !entry.is_dir {
            if let Some(field) = &self.filename {
                field.update(cx, |input, cx| input.set_value(&entry.name, cx));
            }
        } else if let RowAction::Range { additive } = action {
            dir.select_range(index, additive, None);
        } else {
            dir.toggle(index);
        }
        self.focus_control(Control::List, window, cx);
        self.error = None;
        cx.notify();
    }

    // Source pickers have no local destination. Defer collecting their potentially
    // large selections until confirmation.
    fn local_target(&self, cx: &App) -> Result<Option<PathBuf>, &'static str> {
        if self.listing_state != ListingState::Idle {
            return Err(key::TERMINAL_LOADING_FILES);
        }
        if self.needs_refresh {
            return Err(key::TERMINAL_COULD_NOT_READ_THIS_DIRECTORY_CHANGE_THE_PATH_AND_TRY);
        }
        let Some(dir) = self.directory.as_ref().filter(|_| !self.editing) else {
            return Err(key::PICKER_CONFIRM_PATH_FIRST);
        };
        if let Some(field) = &self.filename {
            return model::save_target(&dir.path, field.read(cx).value())
                .map(Some)
                .map_err(|_| key::SFTP_INVALID_LOCAL_NAME);
        }
        if dir.selected_count() == 0 {
            return Err(key::COMMON_SELECT_AT_LEAST_ONE_ITEM);
        }
        Ok(dir.selected_directory().map(Path::to_owned))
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
        } else if self.purpose.selects_sources() {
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
        self.focus_control(controls[next], window, cx);
    }

    fn clear_search(&mut self, cx: &mut Context<Self>) {
        self.matches.clear();
        let query = self.query.read(cx);
        if !query.value().is_empty() || query.is_composing() {
            self.query.update(cx, |input, cx| input.clear(cx));
        }
    }

    fn update_matches(&mut self, cx: &App) {
        self.matches.clear();
        let query = self.query.read(cx).value();
        if !query.is_empty()
            && let Some(dir) = &self.directory
        {
            let names = (0..dir.len())
                .filter_map(|i| dir.row(i))
                .map(|entry| ui::escaped_name(&entry.name));
            self.matches = ui::speed_search::matching_names(names, query);
            self.reveal_match(ui::speed_search::nearest_match(&self.matches, self.cursor));
        }
    }

    fn reveal_match(&mut self, index: Option<usize>) {
        if let Some(index) = index {
            self.cursor = Some(index);
            self.scroll.scroll_to_item(index, ScrollStrategy::Center);
        }
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        let name = self
            .filename
            .as_ref()
            .filter(|f| f.read(cx).focus_handle().is_focused(window));
        if self.path_input.read(cx).is_composing()
            || name.is_some_and(|f| f.read(cx).is_composing())
            || self.query.read(cx).is_composing()
        {
            return;
        }
        let simple = !k.modifiers.alt && !k.modifiers.control && !k.modifiers.platform;
        let command =
            !k.modifiers.alt && !k.modifiers.shift && (k.modifiers.control || k.modifiers.platform);
        let searching = ui::speed_search::active(&self.query, window, cx);
        match k.key.as_str() {
            "enter" | "return" | "escape" if simple && event.is_held => {}
            "space"
                if simple
                    && event.is_held
                    && (self.menu.is_some() || (!self.editing && name.is_none() && !searching)) => {
            }
            "l" if command => self.edit_path(window, cx),
            "escape" if simple && self.menu.is_some() => self.menu = None,
            "escape" if simple && searching => self.clear_search(cx),
            "escape" if simple && self.editing => {
                self.error = None;
                self.focus_control(Control::List, window, cx);
            }
            "escape" if simple => cx.emit(PromptResponse(0)),
            _ if self.menu.is_some() => {
                let index = self.menu.unwrap_or_default();
                if let Some(next) =
                    ui::popup::next_index(event, index, &vec![true; self.places.len()])
                {
                    self.menu = Some(next);
                    self.places_scroll.scroll_to_item(next);
                } else if simple && matches!(k.key.as_str(), "enter" | "return" | "space") {
                    self.activate_place(index, window, cx);
                }
            }
            "tab" if simple => self.tab(k.modifiers.shift, window, cx),
            "f5" if !k.modifiers.modified() => {
                if !event.is_held {
                    self.refresh(window, cx);
                }
            }
            "enter" | "return" if simple && self.editing => self.submit_path(window, cx),
            "enter" | "return" if simple && name.is_some() => self.accept(cx),
            _ if self.editing || name.is_some() => return,
            key if simple && searching && ui::speed_search::navigation_key(key) => {
                self.reveal_match(ui::speed_search::destination(
                    key,
                    &self.matches,
                    self.cursor,
                    ui::page_rows(&self.scroll, ROW_HEIGHT),
                ));
            }
            "enter" | "return" if simple && searching => {
                if let Some(i) = self
                    .cursor
                    .filter(|i| self.matches.binary_search(i).is_ok())
                {
                    self.choose(i, RowAction::Open, window, cx);
                }
            }
            _ if searching => return,
            "up" if self.control == Control::List && k.modifiers == gpui::Modifiers::alt() => {
                if !event.is_held
                    && self.listing_state == ListingState::Idle
                    && let Some(parent) = self.directory.as_ref().and_then(|dir| dir.path.parent())
                {
                    self.navigate(parent.to_owned(), window, cx);
                }
            }
            "v" if command => {
                self.edit_path(window, cx);
                if let Some(text) = crate::app::clipboard::SelectionBuffer::Clipboard.read_text(cx)
                {
                    self.path_input
                        .update(cx, |input, cx| input.insert_text(&text, cx));
                }
            }
            "enter" | "return" | "space" if simple => match self.control {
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
                        self.choose(i, action, window, cx)
                    }
                }
                _ => {}
            },
            _ if self.control == Control::List && self.move_cursor(k) => {}
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    fn move_cursor(&mut self, key: &gpui::Keystroke) -> bool {
        let modifiers = key.modifiers;
        let extend = modifiers.shift && self.purpose.selects_sources();
        let additive = modifiers.control || modifiers.platform;
        if !self.listing_ready() || modifiers.alt || (additive && !extend) {
            return false;
        }
        let Some(dir) = self.directory.as_mut().map(Arc::make_mut) else {
            return false;
        };
        let page = ui::page_rows(&self.scroll, ROW_HEIGHT);
        let Some(index) = ui::list_destination(&key.key, self.cursor, dir.len(), page) else {
            return false;
        };
        if extend {
            dir.select_range(index, additive, self.cursor);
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
