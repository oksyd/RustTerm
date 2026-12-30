use super::*;
use crate::app::transfer::{Activity, Source as TransferSource};
use gpui::{
    AnyElement, AvailableSpace, ClickEvent, CursorStyle, Div, KeyDownEvent, MouseButton, Stateful,
    canvas, div, point, px, rgb, size,
};
use rustterm::config::RdpSharedFolder;
use rustterm::i18n::messages as i18n_key;
use ui::Icon;

#[cfg(test)]
mod interaction_tests;

#[derive(Default)]
pub(super) struct SessionShares {
    enabled: bool,
    folders: Vec<(u32, RdpSharedFolder)>,
    selecting: bool,
}

#[derive(Clone, Copy)]
enum FilePicker {
    Clipboard,
    SharedFolder,
}

pub(super) struct OpenMenu {
    trigger: Page,
    transfer: Option<TransferSource>,
    pub(super) resume: Option<control::ResumeControl>,
    return_to_button: bool,
    pressed_key: Option<String>,
}

impl OpenMenu {
    fn cancel_row_activation(&mut self) {
        // A selection belongs to its row. Escape and Back belong to the page.
        self.pressed_key.take_if(|key| !is_back_key(key));
    }
}

fn is_back_key(key: &str) -> bool {
    matches!(key, "escape" | "left" | "backspace")
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Page {
    Actions,
    SharedFolders,
    ConnectionInfo,
    KeyboardHelp,
    Display,
    Sessions,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Display,
    Release,
    Back,
    ToolbarMetrics,
    Scale(Zoom),
    Monitors,
    VirtualMonitors,
    RefreshDesktop,
    #[cfg(feature = "rdp-enterprise")]
    SharingControl,
    SendClipboard,
    SendFiles,
    SharedFolders,
    ShareFolder,
    UnshareFolder(u32),
    CancelFiles,
    CopyRemote,
    MuteAudio,
    Microphone,
    RelativeMouse,
    SecureAttention,
    ConnectionInfo,
    KeyboardHelp,
    Disconnect,
    Reconnect,
}

fn popup_bounds(trigger: Page, pane: Bounds<Pixels>, button: Bounds<Pixels>) -> Bounds<Pixels> {
    let margin = px(4.).min(pane.size.width / 2.);
    let top = (button.bottom() - pane.top())
        .max(px(ui::PANE_HEADER_HEIGHT))
        .min(pane.size.height);
    let limits = Bounds::new(
        point(margin, top),
        size(
            pane.size.width - margin * 2.,
            (pane.size.height - top - px(4.)).max(px(0.)),
        ),
    );
    let width = px(300.).min(limits.size.width);
    let left = if trigger == Page::Sessions {
        button.left()
    } else {
        button.right() - width
    };
    ui::popup::fit(
        point(left - pane.left(), top),
        size(width, limits.size.height),
        limits,
    )
}

const ACTIONS: &[Action] = &[
    Action::Display,
    Action::Release,
    Action::SendClipboard,
    Action::SendFiles,
    Action::CancelFiles,
    Action::CopyRemote,
    Action::SharedFolders,
    Action::MuteAudio,
    Action::Microphone,
    Action::RelativeMouse,
    Action::SecureAttention,
    #[cfg(feature = "rdp-enterprise")]
    Action::SharingControl,
    Action::ConnectionInfo,
    Action::KeyboardHelp,
    Action::Disconnect,
    Action::Reconnect,
];

const DISPLAY_ACTIONS: [Action; 7] = [
    Action::Back,
    Action::Scale(Zoom::Dynamic),
    Action::Scale(Zoom::Fit),
    Action::Scale(Zoom::Actual),
    Action::Monitors,
    Action::VirtualMonitors,
    Action::RefreshDesktop,
];

impl Page {
    fn button_index(self) -> usize {
        match self {
            Self::Actions | Self::SharedFolders | Self::KeyboardHelp => 0,
            Self::Display => 1,
            Self::Sessions => 2,
            Self::ConnectionInfo => 3,
        }
    }

    fn actions(self, fullscreen: bool) -> &'static [Action] {
        match self {
            Self::Actions if fullscreen => ACTIONS,
            Self::Actions => &ACTIONS[2..],
            Self::SharedFolders => &[Action::Back, Action::ShareFolder],
            Self::Display if fullscreen => &DISPLAY_ACTIONS,
            Self::Display => &DISPLAY_ACTIONS[1..],
            Self::ConnectionInfo if fullscreen => &[Action::Back, Action::ToolbarMetrics],
            Self::ConnectionInfo | Self::KeyboardHelp => &[Action::Back],
            Self::Sessions => &[],
        }
    }

    fn rows(
        self,
        fullscreen: bool,
        can_cancel_files: bool,
    ) -> impl Iterator<Item = (usize, Action)> {
        // The selection index stays attached to its action when a transfer ends.
        self.actions(fullscreen)
            .iter()
            .copied()
            .enumerate()
            .filter(move |(_, action)| can_cancel_files || !matches!(action, Action::CancelFiles))
    }
}

impl Action {
    fn submenu(self) -> Option<Page> {
        match self {
            Self::Display => Some(Page::Display),
            Self::ConnectionInfo => Some(Page::ConnectionInfo),
            Self::KeyboardHelp => Some(Page::KeyboardHelp),
            Self::SharedFolders => Some(Page::SharedFolders),
            _ => None,
        }
    }

    fn help(self) -> Option<&'static str> {
        match self {
            Self::Scale(Zoom::Dynamic) => Some(i18n_key::RDP_DISPLAY_DYNAMIC_HELP),
            Self::RelativeMouse => Some(i18n_key::RDP_RELATIVE_MOUSE_HELP),
            Self::Monitors => Some(i18n_key::RDP_DISPLAY_MONITORS_HELP),
            Self::RefreshDesktop => Some(i18n_key::RDP_REFRESH_DESKTOP_HELP),
            Self::VirtualMonitors => Some(i18n_key::RDP_DISPLAY_VIRTUAL_HELP),
            Self::Scale(Zoom::Fit) => Some(i18n_key::RDP_SCALE_DESKTOP_TO_FIT_THE_PANE),
            Self::Scale(Zoom::Actual) => {
                Some(i18n_key::RDP_RELEASE_CONTROL_FIRST_CTRL_SHIFT_WHEEL_PANS_AT_100_ADD)
            }
            _ => None,
        }
    }
}

impl RdpView {
    pub(super) fn update_shared_folders(
        &mut self,
        enabled: bool,
        folders: Vec<(u32, RdpSharedFolder)>,
        cx: &mut Context<Self>,
    ) {
        let could_share = self.can_share_session_folder();
        let previous =
            (self.menu_page == Page::SharedFolders).then(|| self.menu_rows().collect::<Vec<_>>());
        self.shares.enabled = enabled && self.config.remote_app.is_none();
        self.shares.folders = folders;
        if !self.shares.enabled {
            self.shares.selecting = false;
        }
        if could_share != self.can_share_session_folder() {
            cx.emit(PaneEvent::Activity);
            cx.notify();
        }
        if self.menu.is_none() {
            return;
        }
        if let Some(previous) = previous {
            if self.shares.enabled {
                self.reconcile_folder_rows(&previous);
            } else {
                self.open_menu_page(Page::Actions, cx);
            }
        }
        cx.notify();
    }

    fn reconcile_folder_rows(&mut self, previous: &[(usize, Action)]) {
        let current: Vec<_> = self.menu_rows().collect();
        let position =
            |&(_, old): &(usize, Action)| current.iter().position(|&(_, action)| action == old);
        let old_row = previous.iter().position(|&(id, _)| id == self.menu_index);
        // Follow the drive ID and cancel any activation started before the refresh.
        let index = old_row
            .and_then(|row| position(&previous[row]))
            .map(|row| current[row])
            .filter(|&(_, action)| self.menu_action_enabled(action))
            .map_or(0, |(index, _)| index);
        self.set_menu_highlight(Page::SharedFolders, index);
        self.restore_menu_scroll(
            previous,
            current.len(),
            ui::metrics::ROW,
            old_row.zip(self.selected_menu_row()),
            position,
        );
    }

    pub(super) fn can_share_session_folder(&self) -> bool {
        self.menu_action_enabled(Action::ShareFolder)
    }

    pub(super) fn choose_session_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_share_session_folder() {
            self.choose_local_paths(FilePicker::SharedFolder, self.menu_control(), window, cx);
        }
    }

    fn choose_local_paths(
        &mut self,
        picker: FilePicker,
        resume: Option<control::ResumeControl>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::app::local_picker::{self, Purpose};
        if !self.input_enabled() {
            return;
        }
        let Some(permit) = self.begin_local_prompt(resume, cx) else {
            return;
        };
        let purpose = match picker {
            FilePicker::Clipboard => {
                self.clipboard.accepts_file_selection = true;
                Purpose::CopyToRemoteClipboard
            }
            FilePicker::SharedFolder => {
                self.shares.selecting = true;
                Purpose::ShareReadOnlyFolder
            }
        };
        let response = local_picker::pick(purpose, &self.title, window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let paths = response.await;
            let valid = permit.is_valid();
            drop(permit);
            crate::app::interaction::update_origin(&this, cx, |this, window, cx| {
                if this.window_state.handle != window.window_handle() {
                    return;
                }
                let current = match picker {
                    FilePicker::Clipboard => {
                        std::mem::take(&mut this.clipboard.accepts_file_selection)
                    }
                    FilePicker::SharedFolder => std::mem::take(&mut this.shares.selecting),
                };
                if !current || !valid || !this.input_enabled() {
                    this.prompt_resume = None;
                    return;
                }
                this.resume_after_prompt(window, cx);
                let Some(mut paths) = paths else { return };
                match picker {
                    FilePicker::Clipboard => {
                        if this.menu_action_enabled(Action::SendFiles)
                            && let Some(revision) = this.begin_clipboard(cx)
                        {
                            this.publish_files(revision, paths.into(), None, true, cx);
                        }
                    }
                    FilePicker::SharedFolder => {
                        if this.can_share_session_folder()
                            && let Some(path) = paths.pop()
                        {
                            this.send(RdpCommand::ShareFolder(path), cx);
                        }
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn menu_trigger(&self) -> Option<Page> {
        self.menu.as_ref().map(|menu| menu.trigger)
    }

    pub(super) fn sync_metrics_menu_anchor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_toolbar_metrics(window) {
            return;
        }
        self.menu_anchors[Page::ConnectionInfo.button_index()] = None;
        if let Some(menu) = &mut self.menu
            && menu.trigger == Page::ConnectionInfo
        {
            // Keep the live details open through a resize or a change of preference.
            menu.trigger = Page::Actions;
            menu.cancel_row_activation();
            // The actions menu adds a Back row above the details being read.
            let mut offset = self.menu_scroll.offset();
            if offset.y < px(0.) {
                offset.y -= px(ui::metrics::ROW);
                self.menu_scroll.set_offset(offset);
            }
            cx.notify();
        } else if self.fullscreen
            && self
                .toolbar_focus
                .handle(fullscreen::ToolbarButton::Metrics)
                .is_focused(window)
        {
            self.toolbar_focus
                .handle(fullscreen::ToolbarButton::Actions)
                .focus(window, cx);
        }
    }

    pub(super) fn menu_anchor(&self, page: Page, cx: &Context<Self>) -> impl IntoElement + use<> {
        self.button_bounds(
            move |view, bounds| view.menu_anchors[page.button_index()] = Some(bounds),
            cx,
        )
    }

    pub(super) fn button_bounds(
        &self,
        record: impl FnOnce(&mut Self, Bounds<Pixels>) + 'static,
        cx: &Context<Self>,
    ) -> gpui::Canvas<()> {
        let entity = cx.entity();
        canvas(
            move |bounds, _, cx| {
                entity.update(cx, |this, _| record(this, bounds));
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
    }

    pub(super) fn render_display_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let button = ui::text_button(
            ("rdp-display", self.index),
            self.display_label(),
            ui::ButtonStyle::Neutral,
        )
        .track_focus(&self.toolbar_focus.windowed_display)
        .flex_shrink_0()
        .whitespace_nowrap()
        .child(ui::icon(Icon::ChevronDown).size(px(12.)));
        self.menu_button(button, Page::Display, cx)
            .into_any_element()
    }

    pub(super) fn render_menu_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let button = ui::icon_button(
            ("rdp-menu", self.index),
            Icon::More,
            i18n_key::RDP_REMOTE_DESKTOP_ACTIONS,
        )
        .debug_selector(|| "rdp-actions".into());
        self.menu_button(button, Page::Actions, cx)
    }

    fn menu_button(&self, button: Stateful<Div>, page: Page, cx: &Context<Self>) -> Stateful<Div> {
        button
            .when(self.menu_trigger() == Some(page), |button| {
                button.bg(rgb(ui::colors().selected))
            })
            .child(self.menu_anchor(page, cx))
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                // The fullscreen bar handles arrows together with its other navigation.
                if !this.fullscreen
                    && !event.is_held
                    && let Some(key @ ("up" | "down")) = ui::popup::command_key(event)
                    && this
                        .menu_keys_down
                        .insert(key.into(), event.keystroke.modifiers)
                        .is_none()
                {
                    this.open_menu_with_arrow(page, key, window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.toggle_menu_from(page, event.is_keyboard(), window, cx);
            }))
    }

    pub(super) fn display_label(&self) -> &'static str {
        match self.zoom {
            Zoom::Dynamic if self.using_local_scaling() => i18n_key::RDP_DISPLAY_SCALED_SHORT,
            Zoom::Dynamic => i18n_key::RDP_DISPLAY_AUTO_SHORT,
            Zoom::Fit => i18n_key::RDP_DISPLAY_FIT_SHORT,
            Zoom::Actual => i18n_key::RDP_DISPLAY_ACTUAL_SHORT,
        }
    }

    fn display_details(&self) -> String {
        let scale = self
            .bounds
            .map(|bounds| {
                let desktop = render::desktop_bounds(
                    bounds,
                    self.desktop_size,
                    self.zoom,
                    self.pan_offset(bounds),
                    self.device_scale,
                );
                f32::from(desktop.size.width) / f32::from(self.desktop_size.0.max(1))
                    * self.device_scale
                    * 100.
            })
            .unwrap_or(100.);
        let mut text = rustterm::trf!(
            i18n_key::RDP_DISPLAY_CURRENT,
            width = self.desktop_size.0,
            height = self.desktop_size.1,
            scale = format!("{scale:.0}")
        );
        if let Some(status) = self.display_status() {
            text.push('\n');
            text.push_str(tr(status));
        }
        text
    }

    fn display_summary(&self) -> impl IntoElement + use<> {
        div()
            .p(px(10.))
            .text_size(px(11.))
            .text_color(rgb(ui::colors().muted))
            .child(self.display_details())
    }

    pub(in crate::app) fn show_transfer_actions(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(activity) = self.transfer_activity() else {
            return;
        };
        if self.menu_trigger() == Some(Page::Actions) {
            self.open_menu_page(Page::Actions, cx);
            self.menu_focus.focus(window, cx);
        } else {
            self.toggle_menu(Page::Actions, window, cx);
        }
        if let Some(menu) = &mut self.menu
            && menu.trigger == Page::Actions
        {
            menu.transfer = Some(activity.source);
            self.menu_scroll.scroll_to_item(0);
            cx.notify();
        }
    }

    fn menu_transfer(&self) -> Option<Activity> {
        let source = self.menu.as_ref()?.transfer?;
        self.transfer_activity()
            .filter(|activity| activity.source == source)
    }

    fn cancellable_transfer(&self) -> Option<TransferSource> {
        self.active_transfer()
            .map(|(source, _)| source)
            .or_else(|| {
                // Local offers can be withdrawn even between reads or before the first paste.
                self.clipboard
                    .has_file_offer()
                    .then_some(TransferSource::RdpSend(self.clipboard.revision()))
            })
    }

    pub(super) fn local_action_available(&self, window: &Window) -> bool {
        self.surface_visible()
            && window.is_window_active()
            && !self.closed
            && self.preedit.is_empty()
            && !self.window_state.prompts.is_busy()
    }

    pub(super) fn menu_accepts_activation(&self, window: &Window) -> bool {
        // A mouse release can arrive before Escape or Back is released.
        self.local_action_available(window)
            && self
                .menu
                .as_ref()
                .is_some_and(|menu| !menu.pressed_key.as_deref().is_some_and(is_back_key))
    }

    pub(super) fn toggle_menu(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_menu_from(page, false, window, cx);
    }

    fn toggle_menu_from(
        &mut self,
        page: Page,
        return_to_button: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.local_action_available(window)
            || (page == Page::Sessions && (!self.fullscreen || !self.can_switch_desktop()))
            || (page == Page::ConnectionInfo
                && (!self.fullscreen || !self.show_toolbar_metrics(window)))
        {
            return;
        }
        if self.menu_trigger() == Some(page) {
            self.close_menu(window, cx);
        } else {
            if let Some(menu) = &mut self.menu {
                menu.trigger = page;
                if !self.fullscreen {
                    menu.return_to_button = return_to_button;
                }
            } else {
                let (resume, return_to_button) =
                    if self.fullscreen && self.toolbar_focus.focused(window).is_some() {
                        let resume = self.toolbar_focus.resume_remote.take();
                        self.toolbar_focus.reset_return();
                        (resume, true)
                    } else {
                        (self.take_menu_control(cx), return_to_button)
                    };
                self.menu = Some(OpenMenu {
                    trigger: page,
                    transfer: None,
                    resume,
                    return_to_button,
                    pressed_key: None,
                });
            }
            self.open_menu_page(page, cx);
            cx.emit(PaneEvent::Focused(self.index));
            self.menu_focus.focus(window, cx);
            cx.notify();
        }
    }

    fn menu_rows(&self) -> impl Iterator<Item = (usize, Action)> {
        let folders = if self.menu_page == Page::SharedFolders {
            self.shares.folders.as_slice()
        } else {
            &[]
        };
        let first = self.menu_page.actions(self.fullscreen).len();
        self.menu_page
            .rows(
                self.fullscreen,
                self.menu_action_enabled(Action::CancelFiles),
            )
            .chain(
                folders
                    .iter()
                    .enumerate()
                    .map(move |(i, (id, _))| (first + i, Action::UnshareFolder(*id))),
            )
            .filter(|(_, action)| match action {
                // Keep distinct selection and hit-test identities across a disconnect.
                Action::Disconnect | Action::Reconnect => self.menu_action_enabled(*action),
                Action::SharedFolders => self.shares.enabled,
                Action::RefreshDesktop => self.can_refresh_desktop(),
                #[cfg(feature = "rdp-enterprise")]
                Action::SharingControl => self.sharing.is_some(),
                Action::Monitors => self.displays.ready,
                Action::RelativeMouse => self.relative.supported,
                Action::VirtualMonitors => self.displays.ready && self.config.monitor_count > 1,
                _ => true,
            })
            .filter(|(_, action)| !self.fullscreen || self.menu_action_enabled(*action))
    }

    fn open_menu_page(&mut self, page: Page, cx: &Context<Self>) {
        if page == Page::Actions {
            // Show live progress, but never retarget Cancel while the menu is open.
            let transfer = self.cancellable_transfer();
            if let Some(menu) = &mut self.menu {
                menu.transfer = transfer;
            }
        }
        // A newly received report or painted frame may precede the next toolbar tick.
        if page == Page::ConnectionInfo && self.metrics_task.is_some() {
            self.sample_live_metrics(cx);
        }
        let index = if page == Page::Sessions {
            // GPUI's scroll_to_item uses the preceding layout's viewport. Seed
            // the first frame too, before the switcher has been measured.
            let current = self.current_session_row();
            self.menu_scroll
                .set_offset(point(px(0.), px(-(current as f32) * switcher::ROW_HEIGHT)));
            current
        } else {
            // Pages share a scroll handle. Start at the summary, then reveal
            // the selected action only as far as the viewport requires.
            self.menu_scroll.set_offset(Default::default());
            page.actions(self.fullscreen)
                .iter()
                .copied()
                .enumerate()
                .filter(|&(_, action)| {
                    action != Action::CancelFiles && self.menu_action_enabled(action)
                })
                .min_by_key(|&(_, action)| action != Action::Scale(self.zoom))
                .map_or(0, |(index, _)| index)
        };
        self.select_menu_item(page, index);
    }

    pub(super) fn open_menu_with_arrow(
        &mut self,
        page: Page,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_menu_from(page, true, window, cx);
        if key != "up" || self.menu_trigger() != Some(page) {
            return;
        }
        let last = if self.menu_page == Page::Sessions {
            self.desktop_sessions.len().checked_sub(1)
        } else {
            self.menu_rows()
                .filter(|(_, action)| self.menu_action_enabled(*action))
                .map(|(index, _)| index)
                .last()
        };
        if let Some(index) = last {
            self.select_menu_item(self.menu_page, index);
        }
    }

    pub(super) fn select_menu_item(&mut self, page: Page, index: usize) {
        self.set_menu_highlight(page, index);
        self.scroll_to_menu_selection();
    }

    pub(super) fn set_menu_highlight(&mut self, page: Page, index: usize) {
        if let Some(menu) = &mut self.menu {
            if self.menu_page == page {
                menu.cancel_row_activation();
            } else {
                menu.pressed_key = None;
            }
        }
        self.menu_page = page;
        self.menu_index = index;
    }

    pub(super) fn hover_menu_item(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.menu_index == index {
            return;
        }
        self.set_menu_highlight(self.menu_page, index);
        cx.notify();
    }

    fn selected_menu_action(&self) -> Option<Action> {
        self.menu_rows()
            .find_map(|(index, action)| (index == self.menu_index).then_some(action))
    }

    fn selected_menu_row(&self) -> Option<usize> {
        if self.menu_page == Page::Sessions {
            return Some(self.menu_index);
        }
        let row = self
            .menu_rows()
            .position(|(index, _)| index == self.menu_index)?;
        let summary = (self.menu_page == Page::Display && !self.fullscreen)
            || (self.menu_page == Page::Actions && self.menu_transfer().is_some());
        Some(row + usize::from(summary))
    }

    fn scroll_to_menu_selection(&self) {
        if let Some(row) = self.selected_menu_row() {
            self.menu_scroll.scroll_to_item(row);
        }
    }

    // A live list follows the keyboard selection only while it is on screen.
    // Otherwise keep the visible rows in place, including a partial first row.
    pub(super) fn restore_menu_scroll<T>(
        &self,
        previous: &[T],
        count: usize,
        height: f32,
        selection: Option<(usize, usize)>,
        position: impl Fn(&T) -> Option<usize>,
    ) {
        let scroll = &self.menu_scroll;
        let follow = selection.filter(|&(old, _)| ui::row_fully_visible(scroll, old));
        let viewport = ui::RowViewport::read(scroll, height);
        let visible = &previous[viewport.anchor_rows(previous.len())];
        let offset = viewport.restore(count, visible.iter().map(position));
        scroll.set_offset(point(px(0.), px(-offset)));
        if let Some((_, index)) = follow {
            scroll.scroll_to_item(index);
        }
    }

    fn ensure_menu_selection_visible(&self, cx: &mut Context<Self>) -> bool {
        self.selected_menu_row()
            .is_some_and(|row| ui::popup::ensure_selection_visible(&self.menu_scroll, row, cx))
    }

    fn scroll_menu_details(&self, key: &str) -> bool {
        if !matches!(self.menu_page, Page::ConnectionInfo | Page::KeyboardHelp) {
            return false;
        }
        let scroll = &self.menu_scroll;
        let bottom = -scroll.max_offset().y;
        if bottom >= px(0.) {
            return false;
        }
        let mut offset = scroll.offset();
        // In fullscreen, Down first reaches the metrics toggle. Up walks back
        // through the controls once the information has scrolled to the top.
        let last = self
            .menu_page
            .actions(self.fullscreen)
            .len()
            .saturating_sub(1);
        offset.y = match key {
            "up" if offset.y < px(0.) => offset.y + px(24.),
            "down" if offset.y < px(0.) || self.menu_index == last => offset.y - px(24.),
            "end" => bottom,
            _ => return ui::prompt::page_body(scroll, key),
        }
        .clamp(bottom, px(0.));
        scroll.set_offset(offset);
        true
    }

    fn back_to_actions(&mut self, cx: &mut Context<Self>) {
        let index = Page::Actions
            .actions(self.fullscreen)
            .iter()
            .position(|item| item.submenu() == Some(self.menu_page))
            .unwrap_or_default();
        self.select_menu_item(Page::Actions, index);
        cx.notify();
    }

    pub(super) fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.return_from_menu(true, window, cx);
    }

    pub(super) fn finish_menu_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Without remote control the desktop cannot handle the next keystroke.
        if self
            .menu
            .as_ref()
            .is_some_and(|menu| menu.resume.is_none() && menu.return_to_button)
        {
            self.close_menu_to_trigger(window, cx);
        } else {
            self.close_menu(window, cx);
        }
    }

    pub(super) fn close_menu_to_trigger(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.dismiss_menu(cx) else {
            return;
        };
        if !self.menu_focus.is_focused(window) {
            return;
        }
        // A fullscreen change replaces the buttons while the menu is open.
        if !self.fullscreen {
            let button = match menu.trigger {
                Page::Display => &self.toolbar_focus.windowed_display,
                _ => &self.toolbar_focus.windowed_actions,
            };
            button.focus(window, cx);
            return;
        }
        let trigger = match menu.trigger {
            Page::Sessions if self.can_switch_desktop() => fullscreen::ToolbarButton::Session,
            Page::ConnectionInfo => fullscreen::ToolbarButton::Metrics,
            _ => fullscreen::ToolbarButton::Actions,
        };
        self.toolbar_focus.resume_remote = menu.resume;
        self.toolbar_focus.handle(trigger).focus(window, cx);
    }

    pub(super) fn return_from_menu(
        &mut self,
        restore: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<control::ResumeControl> {
        let menu = self.dismiss_menu(cx)?;
        self.focus.focus(window, cx);
        let previous = menu.resume?;
        if !restore {
            return Some(previous);
        }
        self.resume_control(previous, window, cx);
        None
    }

    fn dismiss_menu(&mut self, cx: &mut Context<Self>) -> Option<OpenMenu> {
        let menu = self.menu.take()?;
        self.hide_fullscreen_bar_later(cx);
        self.menu_page = Page::Actions;
        cx.emit(PaneEvent::Activity);
        cx.notify();
        Some(menu)
    }

    fn waits_for_first_frame(&self, action: Action) -> bool {
        matches!(
            action,
            Action::SendClipboard
                | Action::CopyRemote
                | Action::SendFiles
                | Action::ShareFolder
                | Action::SecureAttention
        ) && self.has_desktop()
            && !self.has_live_desktop()
    }

    fn disabled_action_reason(&self, action: Action) -> &'static str {
        if self.state != State::Connected {
            return i18n_key::RDP_DESKTOP_REQUIRED;
        }
        if self.waits_for_first_frame(action) {
            return i18n_key::RDP_WAITING_FOR_THE_FIRST_DESKTOP_FRAME;
        }
        match action {
            Action::SendFiles => i18n_key::RDP_ENABLE_CLIPBOARD_FILES,
            Action::SendClipboard | Action::CopyRemote => {
                i18n_key::RDP_SHARED_CLIPBOARD_IS_DISABLED_FOR_THIS_CONNECTION
            }
            Action::ShareFolder if self.shares.enabled => i18n_key::RDP_SHARE_LIMIT,
            Action::SharedFolders | Action::ShareFolder | Action::UnshareFolder(_) => {
                i18n_key::RDP_SHARING_UNAVAILABLE
            }
            Action::CancelFiles => i18n_key::RDP_NO_FILES_IN_PROGRESS,
            Action::MuteAudio => i18n_key::RDP_ENABLE_OUTPUT,
            Action::Microphone => i18n_key::RDP_ENABLE_INPUT,
            Action::RelativeMouse => i18n_key::RDP_RELATIVE_UNAVAILABLE,
            Action::Release => i18n_key::RDP_CONTROL_REQUIRED,
            _ => i18n_key::RDP_DISPLAY_UNAVAILABLE,
        }
    }

    fn menu_action_enabled(&self, action: Action) -> bool {
        if self.waits_for_first_frame(action) {
            return false;
        }
        match action {
            Action::Display | Action::ToolbarMetrics => self.fullscreen,
            Action::Release => {
                self.fullscreen && self.menu.as_ref().is_some_and(|menu| menu.resume.is_some())
            }
            Action::Back => self.menu_trigger() == Some(Page::Actions),
            Action::SharedFolders => self.state == State::Connected && self.shares.enabled,
            Action::ShareFolder => {
                self.menu_action_enabled(Action::SharedFolders)
                    && self.shares.folders.len() < rustrdp::MAX_DRIVES
            }
            Action::UnshareFolder(id) => {
                self.menu_action_enabled(Action::SharedFolders)
                    && self
                        .shares
                        .folders
                        .iter()
                        .any(|(current, _)| *current == id)
            }
            Action::SendFiles => {
                RdpConfig::SUPPORTS_CLIPBOARD_FILES
                    && self.state == State::Connected
                    && self.config.clipboard
                    && self.config.clipboard_files
            }
            Action::CancelFiles => {
                self.state == State::Connected
                    && self
                        .menu
                        .as_ref()
                        .and_then(|menu| menu.transfer)
                        .is_some_and(|source| self.cancellable_transfer() == Some(source))
            }
            Action::MuteAudio => self.state == State::Connected && self.config.audio_output.local(),
            Action::Microphone => self.state == State::Connected && self.config.audio_input,
            Action::RelativeMouse => self.state == State::Connected && self.relative.supported,
            #[cfg(feature = "rdp-enterprise")]
            Action::SharingControl => {
                self.state == State::Connected
                    && self.sharing.is_some_and(|s| s.joined && !s.paused)
            }
            Action::RefreshDesktop => self.can_refresh_desktop(),
            Action::SecureAttention | Action::ConnectionInfo => self.state == State::Connected,
            Action::SendClipboard | Action::CopyRemote => {
                self.state == State::Connected && self.config.clipboard
            }
            Action::Monitors | Action::VirtualMonitors => {
                self.displays.ready
                    && self.state == State::Connected
                    && !self.displays.switching()
                    && self.has_desktop()
                    && (action == Action::Monitors || self.config.monitor_count > 1)
            }
            Action::Scale(Zoom::Dynamic) => {
                !self.displays.switching()
                    && (self.follows_window() || (self.displays.ready && self.has_desktop()))
            }
            Action::Disconnect => self.is_running(),
            Action::Reconnect => self.can_retry_now(),
            Action::Scale(_) | Action::KeyboardHelp => true,
        }
    }

    fn run_menu_action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if !self.menu_accepts_activation(window) || !self.menu_action_enabled(action) {
            return;
        }
        if let Some(page) = action.submenu() {
            self.open_menu_page(page, cx);
            cx.notify();
            return;
        }
        if action == Action::Back {
            self.back_to_actions(cx);
            return;
        }
        if action == Action::ToolbarMetrics {
            self.toolbar_metrics = !self.toolbar_metrics;
            self.display_changed(cx);
            return;
        }
        let finish_now = match action {
            // The picker restores its opener. Return to the keyboard trigger
            // before opening it, but defer any remote control until it closes.
            Action::SendFiles | Action::ShareFolder => {
                self.menu.as_ref().is_some_and(|menu| menu.resume.is_none())
            }
            Action::RelativeMouse | Action::Disconnect | Action::Reconnect | Action::Release => {
                false
            }
            _ => true,
        };
        let deferred = if finish_now {
            self.finish_menu_selection(window, cx);
            None
        } else {
            self.return_from_menu(false, window, cx)
        };
        match action {
            Action::Release => self.release_control(cx),
            Action::RelativeMouse => {
                self.relative.enabled = !self.relative.enabled;
                self.notice = self
                    .relative
                    .enabled
                    .then_some(i18n_key::RDP_RELATIVE_MOUSE_HELP);
            }
            #[cfg(feature = "rdp-enterprise")]
            Action::SharingControl => {
                if let Some(status) = self.sharing {
                    self.send(RdpCommand::RequestInteraction(!status.interactive), cx);
                }
            }
            Action::RefreshDesktop => self.request_desktop_refresh(cx),
            Action::Monitors => self.select_local_displays(cx),
            Action::VirtualMonitors => self.request_virtual_layout(cx),
            Action::Scale(Zoom::Dynamic) if !self.follows_window() => {
                self.request_window_layout(cx)
            }
            Action::Scale(zoom) => {
                if self.zoom == Zoom::Dynamic
                    && zoom != Zoom::Dynamic
                    && self.state == State::Connected
                    && !self.send(RdpCommand::CancelDesktopLayout, cx)
                {
                    return;
                }
                if self.zoom != zoom || self.can_retry_viewport() {
                    self.displays.reset_viewport(LastResize::Cancelled);
                }
                self.zoom = zoom;
                self.display_changed(cx);
                self.request_resize(cx);
            }
            Action::SendClipboard => self.send_clipboard(window, cx),
            Action::SendFiles => {
                self.choose_local_paths(FilePicker::Clipboard, deferred, window, cx)
            }
            Action::ShareFolder => {
                self.choose_local_paths(FilePicker::SharedFolder, deferred, window, cx)
            }
            Action::UnshareFolder(id) => {
                self.send(RdpCommand::UnshareFolder(id), cx);
            }
            Action::CancelFiles => self.cancel_file_transfer(cx),
            Action::CopyRemote => self.copy_clipboard(cx),
            Action::MuteAudio => self.toggle_audio_mute(cx),
            Action::Microphone => {
                let pause = !self.audio.microphone_paused;
                if self.send(RdpCommand::SetMicrophoneEnabled(!pause), cx) {
                    self.audio.microphone_paused = pause;
                }
            }
            Action::SecureAttention => self.send_secure_attention(cx),
            Action::Back
            | Action::ToolbarMetrics
            | Action::Display
            | Action::SharedFolders
            | Action::KeyboardHelp
            | Action::ConnectionInfo => {
                return;
            }
            Action::Disconnect => self.confirm_disconnect(deferred, window, cx),
            Action::Reconnect => self.request_reconnect(cx),
        }
        cx.emit(PaneEvent::Activity);
        cx.notify();
    }

    pub(super) fn menu_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        // X11 can repeat KeyDown without marking it as held. Menu and toolbar
        // presses stay local until release, even after focus returns to the desktop.
        let menu_key = input::MenuKey::from(key);
        let started_here = self.menu_keys_down.get(&menu_key).copied();
        let held = event.is_held || started_here.is_some();
        if key == "escape" && !held && !modifiers.modified() && self.toolbar_position.is_pressed() {
            self.toolbar_position.cancel_press();
            self.menu_keys_down.insert(menu_key, modifiers);
            window.prevent_default();
            cx.stop_propagation();
            cx.notify();
            return true;
        }
        let Some(menu) = self.menu.as_mut() else {
            if self.fullscreen
                && started_here.is_none_or(|original| original == modifiers)
                && let Some(button) = self.toolbar_focus.focused(window)
            {
                // Keys without a toolbar action also start locally, even if they bubble.
                self.menu_keys_down.insert(menu_key, modifiers);
                return self.toolbar_navigation(button, &event.keystroke, held, window, cx);
            }
            if started_here.is_none() {
                return false;
            }
            window.prevent_default();
            cx.stop_propagation();
            return true;
        };
        window.prevent_default();
        cx.stop_propagation();
        let pending = menu.pressed_key.is_some();
        if held {
            // Releasing Ctrl+Alt while holding End must not select Disconnect.
            if started_here != Some(modifiers) {
                return true;
            }
        } else {
            self.menu_keys_down.insert(menu_key, modifiers);
            // Like GPUI buttons, require an uninterrupted confirmation. A
            // second key cancels the first press without taking its place.
            menu.cancel_row_activation();
        }
        if !ui::popup::accepts_modifiers(&event.keystroke) {
            return true;
        }
        // Commit on key-up so holding the menu key cannot type into the desktop
        // or activate the parent menu after leaving the information page.
        let back = key == "escape" || (self.menu_page != menu.trigger && is_back_key(key));
        let activate = back
            || matches!(key, "enter" | "return" | "space")
            || (key == "right"
                && self
                    .menu_page
                    .actions(self.fullscreen)
                    .get(self.menu_index)
                    .is_some_and(|action| action.submenu().is_some()));
        // Back cancels a pending selection even if its key is still held.
        if activate && !held && (back || !pending) {
            if (back || self.ensure_menu_selection_visible(cx))
                && let Some(menu) = &mut self.menu
            {
                menu.pressed_key = Some(key.to_owned());
            }
        } else if !activate && self.menu_accepts_activation(window) {
            // Moving the highlight cancels a held activation, just like pointer movement.
            self.navigate_menu(event, cx);
        }
        true
    }

    // Menu IDs survive capability changes, but a page is measured in rendered rows.
    fn page_menu(&self, key: &str) -> Option<usize> {
        let mut current = None;
        let mut enabled = Vec::new();
        for (row, (index, action)) in self.menu_rows().enumerate() {
            if index == self.menu_index {
                current = Some(row);
            }
            if self.menu_action_enabled(action) {
                enabled.push(row);
            }
        }
        let page = (f32::from(self.menu_scroll.bounds().size.height) / ui::metrics::ROW) as usize;
        let row = ui::speed_search::destination(key, &enabled, current, page)?;
        self.menu_rows().nth(row).map(|(index, _)| index)
    }

    fn navigate_menu(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if self.scroll_menu_details(&event.keystroke.key) {
            // Paging the details moves away from the pressed row without changing its highlight.
            if let Some(menu) = &mut self.menu {
                menu.cancel_row_activation();
            }
            cx.notify();
            return;
        }
        let next = if self.menu_page == Page::Sessions {
            self.next_session_row(event)
        } else if matches!(
            event.keystroke.key.as_str(),
            "pageup" | "page-up" | "pagedown" | "page-down"
        ) {
            self.page_menu(&event.keystroke.key)
        } else {
            let mut enabled = Vec::new();
            for (index, action) in self.menu_rows() {
                enabled.resize(index + 1, false);
                enabled[index] = self.menu_action_enabled(action);
            }
            ui::popup::next_index(event, self.menu_index, &enabled)
        };
        if let Some(index) = next {
            match event.keystroke.key.as_str() {
                "home" => self.menu_scroll.set_offset(Default::default()),
                "end" if self.fullscreen && self.menu_page == Page::Display => {
                    // Reveal the trailing summary first. The selection still takes
                    // priority if the viewport cannot fit both.
                    let bottom = -self.menu_scroll.max_offset().y;
                    self.menu_scroll.set_offset(point(px(0.), bottom));
                }
                _ => {}
            }
            self.select_menu_item(self.menu_page, index);
            cx.notify();
        }
    }

    pub(super) fn menu_key_up(
        &mut self,
        event: &gpui::KeyUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = &event.keystroke.key;
        let started_in_menu = self
            .menu_keys_down
            .remove(&input::MenuKey::from(key.as_str()))
            .is_some();
        let Some(menu) = self.menu.as_mut() else {
            if started_in_menu {
                if key == "escape"
                    && std::mem::take(&mut self.toolbar_focus.escape_pressed)
                    && self.fullscreen
                    && self.toolbar_focus.focused(window).is_some()
                {
                    self.return_from_toolbar(window, cx);
                }
                window.prevent_default();
                cx.stop_propagation();
            }
            return started_in_menu;
        };
        if menu.pressed_key.take_if(|pressed| pressed == key).is_some()
            && ui::popup::accepts_modifiers(&event.keystroke)
            && window.is_window_active()
            && self.menu_focus.is_focused(window)
        {
            if is_back_key(key) && self.menu_page != menu.trigger {
                self.back_to_actions(cx);
            } else if key == "escape" {
                // A mouse peek at live metrics should not take typing away
                // from the desktop. Keyboard navigation stays on the bar.
                if menu.return_to_button
                    || (menu.trigger == Page::ConnectionInfo && menu.resume.is_none())
                {
                    self.close_menu_to_trigger(window, cx);
                } else {
                    self.close_menu(window, cx);
                }
            } else if self.ensure_menu_selection_visible(cx) {
                if self.menu_page == Page::Sessions {
                    self.activate_session_row(self.menu_index, window, cx);
                } else if let Some(action) = self.selected_menu_action() {
                    self.run_menu_action(action, window, cx);
                }
            }
        }
        window.prevent_default();
        cx.stop_propagation();
        true
    }

    pub(super) fn render_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let trigger = self.menu_trigger()?;
        let cancel_row = |this: &mut Self, _: &Window| {
            if let Some(menu) = &mut this.menu {
                menu.cancel_row_activation();
            }
        };
        let mut popup = div()
            .when_some(
                self.selected_menu_row().filter(|_| {
                    !matches!(self.menu_page, Page::KeyboardHelp | Page::ConnectionInfo)
                }),
                |popup, row| ui::keep_selection_visible(popup, &self.menu_scroll, row, cx),
            )
            // GPUI keeps the mouse-down with the element ID until mouse-up.
            // Row positions are only meaningful inside the same menu page.
            .id(("rdp-actions-popup", self.menu_page as usize))
            .py(px(4.))
            .bg(rgb(ui::colors().raised))
            .border_1()
            .border_color(rgb(ui::colors().border))
            .rounded(px(3.))
            .when(self.window_state.rendering(cx).shadows(), |menu| {
                menu.shadow_md()
            })
            .cursor(CursorStyle::Arrow)
            .occlude()
            .overflow_y_scroll()
            .map(ui::preserve_scroll_axes)
            .track_scroll(&self.menu_scroll)
            .track_focus(&self.menu_focus)
            // The toolbar switches menus on mouse-up. A held key can be released first.
            .on_mouse_down_out(cx.listener(move |this, _, window, _| cancel_row(this, window)))
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .map(ui::popup::cancel_on_interrupt(cx, cancel_row));
        for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
            popup = popup
                .on_mouse_down(button, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(button, |_, _, cx| cx.stop_propagation());
        }
        if self.menu_page == Page::Sessions {
            popup = self.render_session_rows(popup, cx);
        } else {
            if self.menu_page == Page::Display && !self.fullscreen {
                popup = popup.child(self.display_summary());
            } else if self.menu_page == Page::Actions
                && let Some(activity) = self.menu_transfer()
            {
                let color = if activity.failed > 0 {
                    ui::colors().danger
                } else {
                    ui::colors().accent
                };
                popup = popup.child(
                    div()
                        .id("rdp-active-transfer")
                        .debug_selector(|| "rdp-active-transfer".into())
                        .h(px(32.))
                        .flex_shrink_0()
                        .px(px(10.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .border_b_1()
                        .border_color(rgb(ui::colors().border))
                        .text_size(px(11.))
                        .text_color(rgb(color))
                        .tooltip(ui::hint(activity.detail.clone()))
                        .child(ui::icon(activity.source.icon()))
                        .child(div().flex_1().min_w_0().truncate().child(activity.detail)),
                );
            }
            for (index, action) in self.menu_rows() {
                let (label, icon) = match action {
                    Action::Display => (self.display_label(), Icon::Desktop),
                    Action::Release => (i18n_key::RDP_RELEASE_KEYBOARD_CONTROL, Icon::Key),
                    Action::Back if self.menu_page == Page::ConnectionInfo => {
                        (i18n_key::RDP_CONNECTION_INFORMATION, Icon::ChevronLeft)
                    }
                    Action::Back if self.menu_page == Page::KeyboardHelp => {
                        (i18n_key::RDP_RDP_KEYBOARD_SHORTCUTS, Icon::ChevronLeft)
                    }
                    Action::Back if self.menu_page == Page::SharedFolders => {
                        (i18n_key::RDP_SESSION_FOLDERS, Icon::ChevronLeft)
                    }
                    Action::SharedFolders => (i18n_key::RDP_SESSION_FOLDERS, Icon::Folder),
                    Action::ShareFolder => (i18n_key::RDP_SHARE_SESSION_FOLDER, Icon::Plus),
                    Action::UnshareFolder(_) => (i18n_key::RDP_STOP_SHARING, Icon::Close),
                    Action::Back => (self.display_label(), Icon::ChevronLeft),
                    Action::ToolbarMetrics => (i18n_key::RDP_SHOW_TOOLBAR_METRICS, Icon::Check),
                    Action::Monitors => (
                        i18n_key::RDP_LOCAL_MONITORS,
                        if self.physical_layout.is_some() {
                            Icon::Check
                        } else {
                            Icon::Desktop
                        },
                    ),
                    Action::VirtualMonitors => (
                        i18n_key::RDP_VIRTUAL_MONITORS,
                        if self.physical_layout.is_none() && !self.follows_window() {
                            Icon::Check
                        } else {
                            Icon::Desktop
                        },
                    ),
                    Action::Scale(Zoom::Dynamic) if self.can_retry_viewport() => {
                        (i18n_key::RDP_DISPLAY_RETRY, Icon::Refresh)
                    }
                    Action::Scale(zoom) => (
                        match zoom {
                            Zoom::Dynamic => i18n_key::RDP_DISPLAY_DYNAMIC,
                            Zoom::Fit => i18n_key::RDP_DISPLAY_FIT,
                            Zoom::Actual => i18n_key::RDP_SCALE_100_PERCENT,
                        },
                        if self.zoom == zoom {
                            Icon::Check
                        } else {
                            Icon::Desktop
                        },
                    ),
                    Action::SendClipboard => (i18n_key::RDP_SEND_CLIPBOARD, Icon::ChevronUp),
                    Action::SendFiles => (i18n_key::RDP_SEND_FILES, Icon::File),
                    Action::CancelFiles => (i18n_key::RDP_CANCEL_FILE_TRANSFER, Icon::Close),
                    Action::CopyRemote => (i18n_key::RDP_COPY_FROM_REMOTE, Icon::ChevronDown),
                    Action::MuteAudio => (i18n_key::RDP_MUTE_REMOTE_AUDIO, Icon::Check),
                    Action::Microphone => (
                        if self.audio.microphone_paused {
                            i18n_key::RDP_RESUME_MICROPHONE
                        } else {
                            i18n_key::RDP_PAUSE_MICROPHONE
                        },
                        Icon::Key,
                    ),
                    #[cfg(feature = "rdp-enterprise")]
                    Action::SharingControl => (
                        if self.sharing.is_some_and(|s| s.interactive) {
                            i18n_key::RDP_SHARING_RELEASE
                        } else {
                            i18n_key::RDP_SHARING_REQUEST
                        },
                        Icon::Desktop,
                    ),
                    Action::RefreshDesktop => (i18n_key::RDP_REFRESH_DESKTOP, Icon::Refresh),
                    Action::SecureAttention => (i18n_key::RDP_SEND_CTRL_ALT_DEL, Icon::Key),
                    Action::RelativeMouse => (i18n_key::RDP_RELATIVE_MOUSE, Icon::Check),
                    Action::ConnectionInfo => (i18n_key::RDP_CONNECTION_INFORMATION, Icon::Desktop),
                    Action::KeyboardHelp => (i18n_key::RDP_RDP_KEYBOARD_SHORTCUTS, Icon::Key),
                    Action::Disconnect => (i18n_key::COMMON_DISCONNECT, Icon::Disconnect),
                    Action::Reconnect => (i18n_key::COMMON_RECONNECT, Icon::Refresh),
                };
                let enabled = self.menu_action_enabled(action);
                let folder = match action {
                    Action::UnshareFolder(id) => self
                        .shares
                        .folders
                        .iter()
                        .find(|(current, _)| *current == id)
                        .map(|(_, folder)| folder),
                    _ => None,
                };
                let caption = if let Some(folder) = folder {
                    let name = format!(
                        "{} · {}",
                        folder.name,
                        folder
                            .path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                    );
                    rustterm::trf!(i18n_key::RDP_STOP_SHARING, name = name)
                } else {
                    tr(label).to_owned()
                };
                popup = popup.child(
                    div()
                        .id(match action {
                            Action::UnshareFolder(id) => ("rdp-unshare-folder", id as usize),
                            _ => ("rdp-menu-action", index),
                        })
                        .h(px(ui::metrics::ROW))
                        .flex_shrink_0()
                        .px(px(10.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .text_size(px(11.))
                        .text_color(rgb(if enabled {
                            ui::colors().text
                        } else {
                            ui::colors().faint
                        }))
                        .when(
                            matches!(
                                action,
                                Action::SendClipboard | Action::KeyboardHelp | Action::Monitors
                            ),
                            |item| item.border_t_1().border_color(rgb(ui::colors().border)),
                        )
                        .when(index == self.menu_index, |item| {
                            item.bg(rgb(ui::colors().selected))
                        })
                        .when(enabled, |item| {
                            item.cursor_pointer()
                                .on_mouse_move(ui::popup::select_on_hover(
                                    cx,
                                    move |this, _, cx| {
                                        this.hover_menu_item(index, cx);
                                    },
                                ))
                                .on_click(ui::first_click(cx, move |this, window, cx| {
                                    this.run_menu_action(action, window, cx);
                                }))
                        })
                        .when(!enabled, |row| {
                            row.tooltip(ui::hint(tr(self.disabled_action_reason(action))))
                        })
                        .when_some(action.help().filter(|_| enabled), |row, hint| {
                            row.tooltip(move |_, cx| {
                                cx.new(|_| ui::Tooltip(tr(hint).to_owned())).into()
                            })
                        })
                        .when_some(folder.filter(|_| enabled), |row, folder| {
                            let path = folder.path.display().to_string();
                            row.tooltip(move |_, cx| cx.new(|_| ui::Tooltip(path.clone())).into())
                        })
                        .child(
                            ui::icon(icon)
                                .when(
                                    (action == Action::MuteAudio && !self.audio.muted)
                                        || (action == Action::RelativeMouse
                                            && !self.relative.enabled)
                                        || (action == Action::ToolbarMetrics
                                            && !self.toolbar_metrics),
                                    |icon| icon.opacity(0.),
                                )
                                .text_color(rgb(if enabled {
                                    ui::colors().muted
                                } else {
                                    ui::colors().faint
                                })),
                        )
                        .child(div().flex_1().min_w_0().truncate().child(caption))
                        .when(action.submenu().is_some(), |item| {
                            item.child(ui::icon(Icon::ChevronRight))
                        }),
                );
            }
            popup = match self.menu_page {
                Page::ConnectionInfo => popup.child(self.connection_information()),
                Page::KeyboardHelp => popup.child(shortcuts::reference()),
                Page::Display if self.fullscreen => popup.child(self.display_summary()),
                _ => popup,
            };
        }
        let entity = cx.entity();
        let index = trigger.button_index();
        let scroll = self.menu_scroll.clone();
        // The buttons have already been laid out in this frame, including any
        // drag or resize. Use the same coordinates for paint and hit testing.
        Some(
            canvas(
                move |pane, window, cx| {
                    let button = entity.read(cx).menu_anchors[index]?;
                    let bounds = popup_bounds(trigger, pane, button);
                    let mut popup = ui::scrollable(
                        popup.w(bounds.size.width).max_h(bounds.size.height),
                        Some(scroll),
                    )
                    .into_any_element();
                    popup.prepaint_as_root(
                        pane.origin + bounds.origin,
                        size(
                            AvailableSpace::Definite(bounds.size.width),
                            AvailableSpace::MaxContent,
                        ),
                        window,
                        cx,
                    );
                    Some(popup)
                },
                |_, popup, window, cx| {
                    if let Some(mut popup) = popup {
                        popup.paint(window, cx);
                    }
                },
            )
            .absolute()
            .inset_0()
            .into_any_element(),
        )
    }

    pub(super) fn render_menu_backdrop(&self, cx: &Context<Self>) -> Option<AnyElement> {
        self.menu.as_ref()?;
        let mut backdrop = div()
            .absolute()
            .top(px(if self.fullscreen {
                0.
            } else {
                ui::PANE_HEADER_HEIGHT
            }))
            .left_0()
            .right_0()
            .bottom_0()
            .cursor(CursorStyle::Arrow)
            .occlude()
            .on_scroll(|_, _, cx| cx.stop_propagation());
        for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
            backdrop = backdrop
                .on_mouse_down(
                    button,
                    cx.listener(|this, _, window, cx| {
                        this.close_menu(window, cx);
                        cx.stop_propagation();
                    }),
                )
                .on_mouse_up(button, |_, _, cx| cx.stop_propagation());
        }
        Some(backdrop.into_any_element())
    }

    fn connection_information(&self) -> impl IntoElement + use<> {
        let depth = self.negotiated_color_depth.map_or_else(
            || "—".to_owned(),
            |depth| rustterm::trf!(i18n_key::RDP_DEPTH_BIT, depth = depth),
        );
        let interval = self
            .config
            .frame_interval(self.sender.as_ref().and_then(RdpSender::display_interval));
        let fps = interval.as_secs_f64().recip().round() as u32;
        let mut rows = Vec::new();
        #[cfg(feature = "rdp-enterprise")]
        if let Some(status) = self.sharing {
            rows.push((i18n_key::RDP_PARTICIPANTS, status.participants.to_string()));
            rows.push((i18n_key::RDP_SHARING, sharing_text(status).to_owned()));
        }
        if self.config.remote_app.is_none() {
            if let Some(ssh) = self.live_metrics.ssh_detail() {
                rows.push((i18n_key::RDP_QUALITY_SSH_RTT, ssh));
            }
            rows.extend([
                (
                    i18n_key::RDP_QUALITY_NETWORK_RTT,
                    self.live_metrics.rtt_detail(),
                ),
                (
                    i18n_key::RDP_QUALITY_DESKTOP_FPS,
                    self.live_metrics.fps_detail(),
                ),
            ]);
        }
        rows.extend([
            (
                i18n_key::RDP_REMOTE_RESOLUTION,
                self.negotiated_color_depth.map_or_else(
                    || "—".to_owned(),
                    |_| format!("{} × {}", self.desktop_size.0, self.desktop_size.1),
                ),
            ),
            (i18n_key::RDP_NEGOTIATED_COLOR_DEPTH, depth),
            (
                i18n_key::RDP_REQUESTED_DESKTOP_SCALE,
                format!("{}%", self.desktop_scale),
            ),
            (
                i18n_key::RDP_LOCAL_REFRESH_LIMIT,
                rustterm::trf!(i18n_key::RDP_FPS_FPS_MAXIMUM, fps = fps),
            ),
        ]);
        if self.config.remote_app.is_none() {
            rows.extend([
                (
                    i18n_key::RDP_QUALITY_FRAME_P95,
                    cadence::Readout::gap_label(self.live_metrics.p95),
                ),
                (
                    i18n_key::RDP_QUALITY_FRAME_MAX,
                    cadence::Readout::gap_label(self.live_metrics.longest),
                ),
            ]);
        }
        if let Some(quality) = &self.quality {
            rows.extend(quality.rows());
        }
        if let Some(indicators) = self.remote_keyboard_indicators() {
            rows.push((i18n_key::RDP_REMOTE_KEYBOARD_LOCKS, indicators));
        }
        if let Some(status) = self.remote_ime_label() {
            rows.push((i18n_key::RDP_REMOTE_IME, status.into()));
        }
        if self.config.remote_app.is_none() {
            rows.push((
                i18n_key::RDP_QUALITY_NOTE,
                tr(i18n_key::RDP_QUALITY_DESKTOP_EXPLANATION).into(),
            ));
        } else if self.quality.is_some() {
            rows.push((
                i18n_key::RDP_QUALITY_NOTE,
                tr(i18n_key::RDP_QUALITY_EXPLANATION).into(),
            ));
        }
        rows.push((
            i18n_key::RDP_CLIPBOARD_CONTENT,
            tr(if self.config.clipboard {
                i18n_key::RDP_CLIPBOARD_ENABLED
            } else {
                i18n_key::RDP_SHARED_CLIPBOARD_IS_DISABLED_FOR_THIS_CONNECTION
            })
            .into(),
        ));
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(10.))
            .children(rows.into_iter().map(|(label, value)| {
                let value = gpui::StyledText::new(value);
                let cell = div().text_color(rgb(ui::colors().text));
                #[cfg(all(test, not(windows)))]
                let cell = interaction_tests::observe_metric(cell, label, &value);
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .text_size(px(11.))
                    .child(div().text_color(rgb(ui::colors().muted)).child(tr(label)))
                    .child(cell.child(value))
            }))
    }

    fn remote_ime_label(&self) -> Option<&'static str> {
        let ime = self.keyboard.remote_ime?;
        Some(tr(if !ime.active() {
            i18n_key::COMMON_OFF
        } else if ime.conversion_mode & 1 != 0 {
            i18n_key::RDP_IME_NATIVE
        } else {
            i18n_key::RDP_IME_ALPHANUMERIC
        }))
    }

    fn remote_keyboard_indicators(&self) -> Option<String> {
        let locks = self.keyboard.remote?;
        let active: Vec<_> = [
            (locks.caps_lock, "Caps Lock"),
            (locks.num_lock, "Num Lock"),
            (locks.scroll_lock, "Scroll Lock"),
            (locks.kana_lock, "Kana Lock"),
        ]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect();
        Some(if active.is_empty() {
            tr(i18n_key::RDP_KEYBOARD_LOCKS_OFF).to_owned()
        } else {
            active.join(" · ")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustterm::rdp::monitors::{Display, PhysicalLayout};

    fn pair_of_displays() -> [Display; 2] {
        ["left", "right"].map(|name| {
            let x = if name == "left" { -1280 } else { 0 };
            Display {
                id: name.into(),
                name: name.into(),
                primary: x == 0,
                bounds: [x, 0, x + 1280, 720],
                scale: 100,
                orientation: 0,
            }
        })
    }

    #[gpui::test]
    fn monitor_switch_waits_for_the_negotiated_frame_and_rejects_without_disconnect(
        app: &mut gpui::TestAppContext,
    ) {
        let (desktop, cx, _session) = super::super::test_support::connected_desktop(app);
        let layout = Arc::new(PhysicalLayout::resolve(&pair_of_displays(), &[]).unwrap());
        cx.update(|window, cx| {
            desktop.update(cx, |view, cx| {
                assert!(!view.menu_action_enabled(Action::Monitors));
                view.handle_event(RdpEvent::DisplayControlReady(true), window, cx);
                assert!(view.menu_action_enabled(Action::Monitors));
                // A single-monitor report from the previous activation is not
                // evidence against a resize-only response for the next layout.
                view.handle_event(
                    RdpEvent::ServerMonitorLayout(vec![[0, 0, 128, 96]]),
                    window,
                    cx,
                );
                view.request_local_layout(layout.clone(), cx);
                assert!(!view.menu_action_enabled(Action::Monitors));
                view.handle_event(RdpEvent::MonitorLayoutSubmitted, window, cx);
                assert!(view.physical_layout.is_none());
                view.desktop_size = (2560, 720);
                view.apply_monitor_layout(cx);
                assert_eq!(view.physical_layout.as_ref(), Some(&layout));
                assert!(view.menu_action_enabled(Action::Scale(Zoom::Dynamic)));
                view.device_scale = 1.;
                view.layout_size = (1280., 720. + ui::PANE_HEADER_HEIGHT);
                view.request_window_layout(cx);
                assert!(view.displays.switching());
                view.handle_event(RdpEvent::MonitorLayoutRejected, window, cx);
                assert_eq!(view.physical_layout.as_ref(), Some(&layout));
                assert!(view.state == State::Connected);
                view.request_window_layout(cx);
                assert!(view.displays.switching());
                view.handle_event(RdpEvent::MonitorLayoutSubmitted, window, cx);
                view.desktop_size = (1280, 720);
                view.apply_monitor_layout(cx);
                assert!(view.physical_layout.is_none());
                assert_eq!(view.zoom, Zoom::Dynamic);
                assert!(view.config.local_monitors.is_none());
            });
        });
    }

    #[gpui::test]
    fn same_size_monitor_reorder_waits_for_the_server_to_identify_the_new_primary(
        app: &mut gpui::TestAppContext,
    ) {
        let (desktop, cx, _session) = super::super::test_support::connected_desktop(app);
        let displays = pair_of_displays();
        let before = Arc::new(PhysicalLayout::resolve(&displays, &[]).unwrap());
        let after =
            Arc::new(PhysicalLayout::resolve(&displays, &["left".into(), "right".into()]).unwrap());
        cx.update(|window, cx| {
            desktop.update(cx, |view, cx| {
                view.desktop_size = (2560, 720);
                view.physical_layout = Some(before.clone());
                view.handle_event(RdpEvent::DisplayControlReady(true), window, cx);
                view.handle_event(
                    RdpEvent::ServerMonitorLayout(after.client_rects().collect()),
                    window,
                    cx,
                );
                view.request_local_layout(after.clone(), cx);
                view.handle_event(RdpEvent::MonitorLayoutSubmitted, window, cx);
                assert_eq!(view.physical_layout.as_ref(), Some(&before));
                view.handle_event(
                    RdpEvent::ServerMonitorLayout(before.client_rects().collect()),
                    window,
                    cx,
                );
                assert_eq!(view.physical_layout.as_ref(), Some(&before));
                view.handle_event(
                    RdpEvent::ServerMonitorLayout(after.client_rects().collect()),
                    window,
                    cx,
                );
                assert_eq!(view.physical_layout.as_ref(), Some(&after));
                view.handle_event(RdpEvent::DisplayControlReady(false), window, cx);
                assert!(!view.menu_action_enabled(Action::Monitors));
            });
        });
    }

    #[gpui::test]
    fn remote_ime_tracks_server_changes_and_expires_with_the_connection(
        app: &mut gpui::TestAppContext,
    ) {
        let (desktop, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|window, cx| {
            desktop.update(cx, |view, cx| {
                assert_eq!(view.remote_ime_label(), None);
                for (open, conversion_mode, expected) in [
                    (true, 9, i18n_key::RDP_IME_NATIVE),
                    (true, 0, i18n_key::RDP_IME_ALPHANUMERIC),
                    (true, 0x101, i18n_key::COMMON_OFF),
                    (false, 1, i18n_key::COMMON_OFF),
                ] {
                    let ime = rustrdp::KeyboardIme {
                        open,
                        conversion_mode,
                    };
                    view.handle_event(RdpEvent::KeyboardIme(ime), window, cx);
                    assert_eq!(view.remote_ime_label(), Some(tr(expected)));
                }
                view.handle_event(RdpEvent::Connecting, window, cx);
                assert_eq!(view.remote_ime_label(), None);
            });
        });
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn connection_information_tracks_server_indicators_independently_of_host_locks(
        app: &mut gpui::TestAppContext,
    ) {
        let (desktop, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|window, cx| {
            desktop.update(cx, |view, cx| {
                let local = rustrdp::KeyboardLocks {
                    scroll_lock: true,
                    ..Default::default()
                };
                view.keyboard.local = Some(local);
                assert_eq!(view.remote_keyboard_indicators(), None);
                let remote = rustrdp::KeyboardLocks {
                    caps_lock: true,
                    num_lock: true,
                    ..Default::default()
                };
                view.handle_event(RdpEvent::KeyboardIndicators(remote), window, cx);
                assert_eq!(
                    view.remote_keyboard_indicators().as_deref(),
                    Some("Caps Lock · Num Lock")
                );
                assert_eq!(view.keyboard.local, Some(local));
                view.handle_event(RdpEvent::KeyboardIndicators(Default::default()), window, cx);
                assert_eq!(
                    view.remote_keyboard_indicators().as_deref(),
                    Some(tr(i18n_key::RDP_KEYBOARD_LOCKS_OFF))
                );
                view.handle_event(RdpEvent::Connecting, window, cx);
                assert_eq!(view.remote_keyboard_indicators(), None);
            })
        });
    }

    #[test]
    fn connection_bar_menus_follow_the_trigger_and_fit_their_own_pane() {
        let pane = Bounds::new(
            gpui::point(px(180.), px(40.)),
            gpui::size(px(1000.), px(600.)),
        );
        let button = |right: f32, pane: Bounds<Pixels>| {
            Bounds::new(
                gpui::point(pane.left() + px(right - 24.), pane.top() + px(5.)),
                gpui::size(px(24.), px(26.)),
            )
        };
        for (right, expected_left) in [(520., 220.), (648., 348.), (70., 4.), (999., 696.)] {
            let popup = popup_bounds(Page::Actions, pane, button(right, pane));
            assert_eq!(popup.left(), px(expected_left));
            assert_eq!(popup.top(), px(ui::PANE_HEADER_HEIGHT));
            assert_eq!(popup.size.width, px(300.));
        }
        for (right, expected_left) in [(520., 496.), (648., 624.), (999., 696.)] {
            let popup = popup_bounds(Page::Sessions, pane, button(right, pane));
            assert_eq!(popup.left(), px(expected_left));
        }
        let narrow = Bounds::new(pane.origin, gpui::size(px(160.), px(50.)));
        let popup = popup_bounds(Page::Actions, narrow, button(120., narrow));
        assert_eq!(popup.left(), px(4.));
        assert_eq!(popup.right(), px(156.));
        assert!(popup.bottom() <= narrow.size.height);
    }

    #[test]
    fn action_menu_only_shows_cancel_while_files_can_be_cancelled() {
        let cancel = |can_cancel| {
            Page::Actions
                .rows(false, can_cancel)
                .position(|(_, action)| matches!(action, Action::CancelFiles))
        };
        assert!(cancel(true).is_some());
        assert_eq!(cancel(false), None);

        let copy = |can_cancel| {
            Page::Actions
                .rows(false, can_cancel)
                .enumerate()
                .find_map(|(row, (selection, action))| {
                    matches!(action, Action::CopyRemote).then_some((row, selection))
                })
                .unwrap()
        };
        let (active_row, selected) = copy(true);
        assert_eq!(copy(false), (active_row - 1, selected));
    }

    #[test]
    fn display_and_pointer_choices_have_explanatory_tooltips() {
        for action in Page::Actions.actions(true) {
            assert_eq!(action.help().is_some(), *action == Action::RelativeMouse);
        }
        for action in Page::Display.actions(false) {
            assert!(action.help().is_some());
        }
    }
}
