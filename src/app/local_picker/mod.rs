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
};
use ui::file_sort::{Column, FileSort};

const ROW_HEIGHT: f32 = 36.;

pub(super) enum Purpose {
    UploadFiles,
    OpenRdp,
    SaveRdp(String),
    UploadItems,
    CopyToRemoteClipboard,
    ShareReadOnlyFolder,
    DownloadDirectory,
    SaveFile(String),
}

impl Purpose {
    fn mode(&self) -> PickerMode {
        match self {
            Self::UploadFiles => PickerMode::Files,
            Self::UploadItems | Self::CopyToRemoteClipboard => PickerMode::FilesAndDirectories,
            Self::DownloadDirectory | Self::ShareReadOnlyFolder => PickerMode::Directory,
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

pub(super) fn pick(
    purpose: Purpose,
    connection: &str,
    window: &mut Window,
    cx: &mut App,
) -> impl Future<Output = Option<Vec<PathBuf>>> + use<> {
    let key = match purpose {
        Purpose::OpenRdp => key::RDP_FILE_IMPORT,
        Purpose::SaveRdp(_) => key::RDP_FILE_EXPORT,
        Purpose::UploadFiles | Purpose::UploadItems => key::PICKER_UPLOAD_TO,
        Purpose::CopyToRemoteClipboard => key::PICKER_COPY_TO_REMOTE_CLIPBOARD,
        Purpose::ShareReadOnlyFolder => key::PICKER_SHARE_READ_ONLY,
        Purpose::DownloadDirectory | Purpose::SaveFile(_) => key::PICKER_DOWNLOAD_FROM,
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
    let view = cx.new(|cx| Picker::new(purpose, title, output.clone(), last, window, cx));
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
    Ready,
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
    title: String,
    output: Rc<RefCell<Option<Vec<PathBuf>>>>,
    focus: FocusHandle,
    control: Control,
    path_input: Entity<TextInput>,
    filename: Option<Entity<TextInput>>,
    editing: bool,
    directory: Option<Directory>,
    crumbs: Vec<(String, PathBuf)>,
    crumb_scroll: ScrollHandle,
    scroll: UniformListScrollHandle,
    cursor: Option<usize>,
    sort: FileSort,
    listing_state: ListingState,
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
            title,
            output,
            focus: cx.focus_handle(),
            control: Control::List,
            path_input,
            filename,
            editing: false,
            directory: None,
            crumbs: Vec::new(),
            crumb_scroll: ScrollHandle::new(),
            scroll: UniformListScrollHandle::new(),
            cursor: None,
            sort: FileSort::default(),
            listing_state: ListingState::Ready,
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
            window,
            cx,
        );
        picker
    }

    fn load(
        &mut self,
        read: impl Future<Output = io::Result<Directory>> + Send + 'static,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.listing_state = if self.editing {
            ListingState::ResolvingInput
        } else {
            ListingState::Browsing
        };
        self.error = None;
        self.menu = None;
        let submitted = self
            .editing
            .then(|| self.path_input.read(cx).value().to_owned());
        let sort = self.sort;
        let task = cx.background_executor().spawn(async move {
            let mut dir = read.await?;
            let mut cursor = (0..dir.len()).find(|&i| dir.is_selected(i));
            if sort != FileSort::default() {
                cursor = dir.sort(sort, cursor);
            }
            Ok::<_, io::Error>((dir, cursor))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                this.listing_state = ListingState::Ready;
                if submitted
                    .as_deref()
                    .is_some_and(|s| s != this.path_input.read(cx).value())
                {
                    cx.notify();
                    return;
                }
                match result {
                    Ok((dir, cursor)) => {
                        this.crumbs = model::breadcrumbs(&dir.path);
                        this.crumb_scroll
                            .scroll_to_item(this.crumbs.len().saturating_sub(1));
                        this.cursor = cursor;
                        this.scroll
                            .scroll_to_item_strict(this.cursor.unwrap_or(0), ScrollStrategy::Top);
                        if let Some(field) = &this.filename
                            && let Some(path) = dir.selection().first()
                            && let Some(name) = path.file_name().and_then(|s| s.to_str())
                        {
                            field.update(cx, |f, cx| f.set_value(name, cx));
                        }
                        this.directory = Some(dir);
                        if this.editing && submitted.is_some() {
                            this.leave_path(window);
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
        self.load(async move { Directory::browse(&path, mode) }, window, cx);
    }

    fn sort_files(&mut self, column: Column, window: &mut Window, cx: &mut Context<Self>) {
        if self.listing_state != ListingState::Ready {
            return;
        }
        let Some(dir) = &mut self.directory else {
            return;
        };
        self.generation = self.generation.wrapping_add(1);
        self.sort.select(column);
        self.cursor = dir.sort(self.sort, self.cursor);
        if !self.editing {
            self.leave_path(window);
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
        self.path_input.read(cx).focus(window);
        cx.notify();
    }

    fn submit_path(&mut self, window: &Window, cx: &mut Context<Self>) {
        let path = self.path_input.read(cx).value().to_owned();
        let current = self.directory.as_ref().map(|d| d.path.clone());
        let mode = self.purpose.mode();
        self.load(
            async move {
                let current = current.unwrap_or_else(|| model::initial_directory(mode));
                Directory::open(&model::resolve_path(&current, &path)?, mode)
            },
            window,
            cx,
        );
    }

    fn stop_editing_path(&mut self) {
        if self.listing_state == ListingState::ResolvingInput {
            self.generation = self.generation.wrapping_add(1);
            self.listing_state = ListingState::Ready;
        }
        self.editing = false;
    }

    fn leave_path(&mut self, window: &mut Window) {
        self.stop_editing_path();
        self.control = Control::List;
        self.focus.focus(window);
    }

    fn open_places(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_path(window);
        self.control = Control::Places;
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
            self.leave_path(window);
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
        if self.listing_state != ListingState::Ready {
            return;
        }
        let Some(dir) = &mut self.directory else {
            return;
        };
        let Some(entry) = dir.row(index) else {
            return;
        };
        if action == RowAction::Open && entry.is_dir {
            let path = entry.path.clone();
            self.leave_path(window);
            self.navigate(path, window, cx);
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
        self.leave_path(window);
        self.error = None;
        cx.notify();
    }

    fn accept_unavailable(&self, cx: &App) -> Option<&'static str> {
        if self.listing_state != ListingState::Ready {
            return Some(key::TERMINAL_LOADING_FILES);
        }
        let Some(dir) = self.directory.as_ref().filter(|_| !self.editing) else {
            return Some(key::PICKER_CONFIRM_PATH_FIRST);
        };
        if let Some(field) = &self.filename {
            return model::save_target(&dir.path, field.read(cx).value())
                .err()
                .map(|_| key::SFTP_INVALID_LOCAL_NAME);
        }
        (dir.selected_count() == 0 && self.purpose.mode() != PickerMode::Directory)
            .then_some(key::COMMON_SELECT_AT_LEAST_ONE_ITEM)
    }

    fn accept(&mut self, cx: &mut Context<Self>) {
        if self.accept_unavailable(cx).is_some() {
            return;
        }
        let Some(dir) = &self.directory else {
            return;
        };
        let paths = if let Some(field) = &self.filename {
            match model::save_target(&dir.path, field.read(cx).value()) {
                Ok(target) => vec![target],
                Err(error) => {
                    self.error = Some(error.to_string());
                    cx.notify();
                    return;
                }
            }
        } else {
            dir.selection()
        };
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
        if self.accept_unavailable(cx).is_none() {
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
        self.leave_path(window);
        self.control = controls[next];
        match self.control {
            Control::Path => self.edit_path(window, cx),
            Control::Name => {
                if let Some(field) = &self.filename {
                    field.read(cx).focus(window);
                }
            }
            _ => {}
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
        {
            return;
        }
        let simple = !k.modifiers.alt && !k.modifiers.control && !k.modifiers.platform;
        let command =
            !k.modifiers.alt && !k.modifiers.shift && (k.modifiers.control || k.modifiers.platform);
        match k.key.as_str() {
            "l" if command => self.edit_path(window, cx),
            "escape" if simple => {
                if self.menu.take().is_none() {
                    if self.editing {
                        self.error = None;
                        self.leave_path(window);
                    } else {
                        cx.emit(PromptResponse(0));
                    }
                }
            }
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
            "enter" | "return" if simple && self.editing => self.submit_path(window, cx),
            "enter" | "return" if simple && name.is_some() => self.accept(cx),
            _ if self.editing || name.is_some() => return,
            "v" if command => {
                self.edit_path(window, cx);
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.path_input
                        .update(cx, |input, cx| input.insert_text(&text, cx));
                }
            }
            "enter" | "return" | "space" if simple => match self.control {
                Control::Places => self.open_places(window, cx),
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
        if self.listing_state != ListingState::Ready || modifiers.alt || (additive && !extend) {
            return false;
        }
        let Some(dir) = &mut self.directory else {
            return false;
        };
        let height = self.scroll.0.borrow().base_handle.bounds().size.height;
        let page = (f32::from(height) / ROW_HEIGHT) as usize;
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
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
