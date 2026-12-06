use super::*;
use gpui::{
    AnyElement, AvailableSpace, CursorStyle, KeyDownEvent, MouseButton, canvas, div, point, px,
    rgb, size,
};
use rustterm::i18n::messages as i18n_key;
use ui::Icon;

#[cfg(test)]
mod interaction_tests;

pub(super) struct OpenMenu {
    trigger: Page,
    pub(super) resume: Option<control::ResumeControl>,
    from_toolbar: bool,
    pressed_key: Option<String>,
}

impl OpenMenu {
    pub(super) fn cancel_menu_activation(&mut self) {
        self.pressed_key = None;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Page {
    Actions,
    ConnectionInfo,
    Display,
    Sessions,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Display,
    Release,
    Back,
    ToolbarMetrics,
    Dynamic,
    Fit,
    Actual,
    SendClipboard,
    SendFiles,
    CancelFiles,
    CopyRemote,
    MuteAudio,
    Microphone,
    SecureAttention,
    ConnectionInfo,
    KeyboardHelp,
    Disconnect,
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

const ACTIONS: [Action; 12] = [
    Action::Display,
    Action::Release,
    Action::SendClipboard,
    Action::SendFiles,
    Action::CancelFiles,
    Action::CopyRemote,
    Action::MuteAudio,
    Action::Microphone,
    Action::SecureAttention,
    Action::ConnectionInfo,
    Action::KeyboardHelp,
    Action::Disconnect,
];

impl Page {
    fn button_index(self) -> usize {
        match self {
            Self::Actions => 0,
            Self::Display => 1,
            Self::Sessions => 2,
            Self::ConnectionInfo => 3,
        }
    }

    fn actions(self, fullscreen: bool) -> &'static [Action] {
        match self {
            Self::Actions if fullscreen => &ACTIONS,
            Self::Actions => &ACTIONS[2..],
            Self::Display if fullscreen => {
                &[Action::Back, Action::Dynamic, Action::Fit, Action::Actual]
            }
            Self::Display => &[Action::Dynamic, Action::Fit, Action::Actual],
            Self::ConnectionInfo if fullscreen => &[Action::Back, Action::ToolbarMetrics],
            Self::ConnectionInfo => &[Action::Back],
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
    fn help(self) -> Option<&'static str> {
        match self {
            Self::Dynamic => Some(i18n_key::RDP_DISPLAY_DYNAMIC_HELP),
            Self::Fit => Some(i18n_key::RDP_SCALE_DESKTOP_TO_FIT_THE_PANE),
            Self::Actual => {
                Some(i18n_key::RDP_RELEASE_CONTROL_FIRST_CTRL_SHIFT_WHEEL_PANS_AT_100_ADD)
            }
            _ => None,
        }
    }
}

impl RdpView {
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
            menu.cancel_menu_activation();
            self.scroll_to_menu_selection();
            cx.notify();
        } else if self.fullscreen
            && self
                .toolbar_focus
                .handle(fullscreen::ToolbarButton::Metrics)
                .is_focused(window)
        {
            self.toolbar_focus
                .handle(fullscreen::ToolbarButton::Actions)
                .focus(window);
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
        ui::text_button(
            ("rdp-display", self.index),
            self.display_label(),
            ui::ButtonStyle::Neutral,
        )
        .tab_index(0)
        .flex_shrink_0()
        .whitespace_nowrap()
        .when(
            self.menu.is_some() && self.menu_page == Page::Display,
            |button| button.bg(rgb(ui::colors().selected)),
        )
        .child(ui::icon(Icon::ChevronDown).size(px(12.)))
        .child(self.menu_anchor(Page::Display, cx))
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(cx.listener(|this, _, window, cx| this.toggle_menu(Page::Display, window, cx)))
        .into_any_element()
    }

    pub(super) fn display_label(&self) -> &'static str {
        match self.zoom {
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
                    self.pan,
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
        if self.zoom == Zoom::Dynamic
            && matches!(self.last_resize, LastResize::Requested(size) if size != self.desktop_size)
        {
            text.push('\n');
            text.push_str(tr(i18n_key::RDP_DISPLAY_WAITING));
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

    pub(super) fn toggle_menu(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if !self.surface_visible()
            || !window.is_window_active()
            || self.closed
            || !self.preedit.is_empty()
            || self.window_state.prompts.is_busy()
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
            } else {
                let from_toolbar = self.fullscreen && self.toolbar_focus.focused(window).is_some();
                let resume = if from_toolbar {
                    self.toolbar_focus.resume_remote.take()
                } else {
                    self.menu_control()
                };
                self.release_control(cx);
                self.menu = Some(OpenMenu {
                    trigger: page,
                    resume,
                    from_toolbar,
                    pressed_key: None,
                });
            }
            self.open_menu_page(page, cx);
            cx.emit(PaneEvent::Focused(self.index));
            self.menu_focus.focus(window);
            cx.notify();
        }
    }

    fn menu_rows(&self) -> impl Iterator<Item = (usize, Action)> {
        self.menu_page
            .rows(
                self.fullscreen,
                self.menu_action_enabled(Action::CancelFiles),
            )
            .filter(|(_, action)| !self.fullscreen || self.menu_action_enabled(*action))
    }

    fn open_menu_page(&mut self, page: Page, cx: &Context<Self>) {
        // A newly received report or painted frame may precede the next toolbar tick.
        if page == Page::ConnectionInfo && self.metrics_task.is_some() {
            self.sample_live_metrics(cx);
        }
        let index = if page == Page::Sessions {
            self.current_session_row()
        } else {
            page.actions(self.fullscreen)
                .iter()
                .position(|action| self.menu_action_enabled(*action))
                .unwrap_or_default()
        };
        self.select_menu_item(page, index);
    }

    fn select_menu_item(&mut self, page: Page, index: usize) {
        if let Some(menu) = &mut self.menu {
            menu.cancel_menu_activation();
        }
        self.menu_page = page;
        self.menu_index = index;
        self.scroll_to_menu_selection();
    }

    fn scroll_to_menu_selection(&self) {
        if self.menu_page == Page::Sessions {
            self.menu_scroll.scroll_to_item(self.menu_index);
        } else if let Some(row) = self
            .menu_rows()
            .position(|(index, _)| index == self.menu_index)
        {
            // Windowed display has a separate summary above the choices.
            self.menu_scroll.scroll_to_item(
                row + usize::from(self.menu_page == Page::Display && !self.fullscreen),
            );
        }
    }

    fn back_to_actions(&mut self, cx: &mut Context<Self>) {
        let parent_item = if self.menu_page == Page::Display {
            Action::Display
        } else {
            Action::ConnectionInfo
        };
        let index = Page::Actions
            .actions(self.fullscreen)
            .iter()
            .position(|item| *item == parent_item)
            .unwrap_or_default();
        self.select_menu_item(Page::Actions, index);
        cx.notify();
    }

    pub(super) fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.return_from_menu(true, window, cx);
    }

    pub(super) fn return_from_menu(
        &mut self,
        restore: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.dismiss_menu(cx) else {
            return;
        };
        self.focus.focus(window);
        if restore && let Some(previous) = menu.resume {
            self.resume_control(previous, window, cx);
        }
    }

    fn dismiss_menu(&mut self, cx: &mut Context<Self>) -> Option<OpenMenu> {
        let menu = self.menu.take()?;
        self.hide_fullscreen_bar_later(cx);
        self.menu_page = Page::Actions;
        cx.emit(PaneEvent::Activity);
        cx.notify();
        Some(menu)
    }

    fn menu_action_enabled(&self, action: Action) -> bool {
        match action {
            Action::Display | Action::ToolbarMetrics => self.fullscreen,
            Action::Release => {
                self.fullscreen && self.menu.as_ref().is_some_and(|menu| menu.resume.is_some())
            }
            Action::Back => self.menu_trigger() == Some(Page::Actions),
            Action::SendFiles => {
                RdpConfig::SUPPORTS_CLIPBOARD_FILES
                    && self.state == State::Connected
                    && self.config.clipboard
                    && self.config.clipboard_files
            }
            Action::CancelFiles => {
                self.state == State::Connected
                    && (self.clipboard.has_file_offer()
                        || self
                            .incoming_files
                            .as_ref()
                            .is_some_and(|transfer| !transfer.ready())
                        || self
                            .file_transfer
                            .as_ref()
                            .is_some_and(|transfer| transfer.available))
            }
            Action::MuteAudio => self.state == State::Connected && self.config.audio_output,
            Action::Microphone => self.state == State::Connected && self.config.audio_input,
            Action::SecureAttention | Action::ConnectionInfo => self.state == State::Connected,
            Action::SendClipboard | Action::CopyRemote => {
                self.state == State::Connected && self.config.clipboard
            }
            Action::Dynamic => self.config.supports_window_resize(),
            Action::Fit | Action::Actual | Action::KeyboardHelp | Action::Disconnect => true,
        }
    }

    fn run_menu_action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.is_none()
            || !self.surface_visible()
            || !window.is_window_active()
            || self.closed
            || self.window_state.prompts.is_busy()
            || !self.menu_action_enabled(action)
        {
            return;
        }
        if matches!(action, Action::Display | Action::ConnectionInfo) {
            let page = if action == Action::Display {
                Page::Display
            } else {
                Page::ConnectionInfo
            };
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
            cx.notify();
            return;
        }
        let restore = !matches!(
            action,
            Action::SendFiles | Action::Disconnect | Action::Release
        );
        self.return_from_menu(restore, window, cx);
        match action {
            Action::Release => self.release_control(cx),
            Action::Dynamic | Action::Fit | Action::Actual => {
                if self.zoom == Zoom::Dynamic
                    && !matches!(action, Action::Dynamic)
                    && self.state == State::Connected
                    && !self.send(RdpCommand::CancelDesktopLayout, cx)
                {
                    return;
                }
                let zoom = match action {
                    Action::Dynamic => Zoom::Dynamic,
                    Action::Fit => Zoom::Fit,
                    _ => Zoom::Actual,
                };
                if self.zoom != zoom {
                    self.last_resize = LastResize::Cancelled;
                }
                self.zoom = zoom;
                self.pan = (0., 0.);
                self.restore_pan = None;
                self.display_changed(cx);
                self.request_resize(cx);
            }
            Action::SendClipboard => self.send_clipboard(window, cx),
            Action::SendFiles => self.choose_files(window, cx),
            Action::CancelFiles => self.cancel_file_transfer(cx),
            Action::CopyRemote => self.copy_clipboard(cx),
            Action::MuteAudio => self.toggle_audio_mute(cx),
            Action::Microphone => {
                let enabled = !self.microphone_enabled;
                if self.send(RdpCommand::SetMicrophoneEnabled(enabled), cx) {
                    self.microphone_enabled = enabled;
                }
            }
            Action::SecureAttention => self.send_secure_attention(cx),
            Action::Back | Action::ToolbarMetrics | Action::Display | Action::ConnectionInfo => {
                return;
            }
            Action::KeyboardHelp => {
                self.notice = Some(i18n_key::RDP_CONTROL_CLIPBOARD_HELP);
            }
            Action::Disconnect => self.disconnect_or_reconnect(cx),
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
        let Some(menu) = self.menu.as_mut() else {
            // A key held across dismissal still belongs to the menu until its
            // release. A fresh press also clears a release missed during blur.
            if !event.is_held {
                self.menu_keys_down.remove(key);
                return false;
            }
            if !self.menu_keys_down.contains(key) {
                return false;
            }
            window.prevent_default();
            cx.stop_propagation();
            return true;
        };
        if !event.is_held {
            self.menu_keys_down.insert(key.to_owned());
        }
        // Commit on key-up so holding the menu key cannot type into the desktop
        // or activate the parent menu after leaving the information page.
        let nested = self.menu_page != menu.trigger;
        let activate = matches!(key, "escape" | "enter" | "return" | "space")
            || (nested && matches!(key, "left" | "backspace"))
            || (key == "right"
                && matches!(
                    self.menu_page.actions(self.fullscreen).get(self.menu_index),
                    Some(Action::Display | Action::ConnectionInfo)
                ));
        if menu.pressed_key.is_none() && activate && !event.is_held {
            menu.pressed_key = Some(key.to_owned());
        } else if menu.pressed_key.is_none() && !activate {
            let enabled: Vec<_> = if self.menu_page == Page::Sessions {
                vec![true; self.session_rows()]
            } else {
                self.menu_page
                    .actions(self.fullscreen)
                    .iter()
                    .map(|action| self.menu_action_enabled(*action))
                    .collect()
            };
            if let Some(index) = ui::popup::next_index(event, self.menu_index, &enabled) {
                self.menu_index = index;
                self.scroll_to_menu_selection();
                cx.notify();
            }
        }
        window.prevent_default();
        cx.stop_propagation();
        true
    }

    pub(super) fn menu_key_up(
        &mut self,
        event: &gpui::KeyUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = &event.keystroke.key;
        let started_in_menu = self.menu_keys_down.remove(key);
        let Some(menu) = self.menu.as_mut() else {
            if started_in_menu {
                window.prevent_default();
                cx.stop_propagation();
            }
            return started_in_menu;
        };
        if menu.pressed_key.take_if(|pressed| pressed == key).is_some()
            && window.is_window_active()
            && self.menu_focus.is_focused(window)
        {
            if matches!(key.as_str(), "escape" | "left" | "backspace")
                && self.menu_page != menu.trigger
            {
                self.back_to_actions(cx);
            } else if key == "escape" {
                if self.fullscreen && (menu.from_toolbar || menu.trigger == Page::ConnectionInfo) {
                    let trigger = match menu.trigger {
                        Page::Sessions => fullscreen::ToolbarButton::Session,
                        Page::ConnectionInfo => fullscreen::ToolbarButton::Metrics,
                        _ => fullscreen::ToolbarButton::Actions,
                    };
                    self.toolbar_focus.resume_remote =
                        self.dismiss_menu(cx).and_then(|menu| menu.resume);
                    self.toolbar_focus.handle(trigger).focus(window);
                } else {
                    self.close_menu(window, cx);
                }
            } else if self.menu_page == Page::Sessions {
                self.activate_session_row(self.menu_index, window, cx);
            } else if let Some(&action) =
                self.menu_page.actions(self.fullscreen).get(self.menu_index)
            {
                self.run_menu_action(action, window, cx);
            }
        }
        window.prevent_default();
        cx.stop_propagation();
        true
    }

    pub(super) fn render_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let trigger = self.menu_trigger()?;
        let mut popup = div()
            .id(("rdp-actions-popup", self.index))
            .py(px(4.))
            .bg(rgb(ui::colors().raised))
            .border_1()
            .border_color(rgb(ui::colors().border))
            .rounded(px(3.))
            .shadow_md()
            .cursor(CursorStyle::Arrow)
            .occlude()
            .overflow_y_scroll()
            .map(ui::preserve_scroll_axes)
            .track_scroll(&self.menu_scroll)
            .track_focus(&self.menu_focus)
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation());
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
            }
            for (index, action) in self.menu_rows() {
                let (label, icon) = match action {
                    Action::Display => (self.display_label(), Icon::Desktop),
                    Action::Release => (i18n_key::RDP_RELEASE_KEYBOARD_CONTROL, Icon::Key),
                    Action::Back if self.menu_page == Page::ConnectionInfo => {
                        (i18n_key::RDP_CONNECTION_INFORMATION, Icon::ChevronLeft)
                    }
                    Action::Back => (self.display_label(), Icon::ChevronLeft),
                    Action::ToolbarMetrics => (i18n_key::RDP_SHOW_TOOLBAR_METRICS, Icon::Check),
                    Action::Dynamic => (
                        i18n_key::RDP_DISPLAY_DYNAMIC,
                        if self.zoom == Zoom::Dynamic {
                            Icon::Check
                        } else {
                            Icon::Desktop
                        },
                    ),
                    Action::Fit => (
                        i18n_key::RDP_DISPLAY_FIT,
                        if self.zoom == Zoom::Fit {
                            Icon::Check
                        } else {
                            Icon::Desktop
                        },
                    ),
                    Action::Actual => (
                        i18n_key::RDP_SCALE_100_PERCENT,
                        if self.zoom == Zoom::Actual {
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
                        if self.microphone_enabled {
                            i18n_key::RDP_PAUSE_MICROPHONE
                        } else {
                            i18n_key::RDP_RESUME_MICROPHONE
                        },
                        Icon::Key,
                    ),
                    Action::SecureAttention => (i18n_key::RDP_SEND_CTRL_ALT_DEL, Icon::Key),
                    Action::ConnectionInfo => (i18n_key::RDP_CONNECTION_INFORMATION, Icon::Desktop),
                    Action::KeyboardHelp => (i18n_key::RDP_RDP_KEYBOARD_SHORTCUTS, Icon::Key),
                    Action::Disconnect if self.is_running() => {
                        (i18n_key::COMMON_DISCONNECT, Icon::Disconnect)
                    }
                    Action::Disconnect => (i18n_key::COMMON_RECONNECT, Icon::Refresh),
                };
                let enabled = self.menu_action_enabled(action);
                popup = popup.child(
                    div()
                        .id(("rdp-menu-action", index))
                        .h(px(30.))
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
                            matches!(action, Action::SendClipboard | Action::KeyboardHelp),
                            |item| item.border_t_1().border_color(rgb(ui::colors().border)),
                        )
                        .when(index == self.menu_index, |item| {
                            item.bg(rgb(ui::colors().selected))
                        })
                        .when(enabled, |item| {
                            item.cursor_pointer().on_mouse_move(cx.listener(
                                move |this, _, _, cx| {
                                    if this.menu_index != index {
                                        this.menu_index = index;
                                        cx.notify();
                                    }
                                },
                            ))
                        })
                        .when_some(action.help(), |row, hint| {
                            row.tooltip(move |_, cx| {
                                cx.new(|_| ui::Tooltip(tr(hint).to_owned())).into()
                            })
                        })
                        .child(
                            ui::icon(icon)
                                .when(
                                    (action == Action::MuteAudio && !self.audio_muted)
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
                        .child(div().flex_1().min_w_0().truncate().child(tr(label)))
                        .when(
                            matches!(action, Action::Display | Action::ConnectionInfo),
                            |item| item.child(ui::icon(Icon::ChevronRight)),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.run_menu_action(action, window, cx);
                        })),
                );
            }
            if self.menu_page == Page::ConnectionInfo {
                popup = popup.child(self.connection_information());
            }
            if self.menu_page == Page::Display && self.fullscreen {
                popup = popup.child(self.display_summary());
            }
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
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation());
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
        let mut rows = Vec::new();
        if self.config.remote_app.is_none() {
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
                rustterm::trf!(i18n_key::RDP_FPS_FPS_MAXIMUM, fps = self.config.max_fps),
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
    fn only_display_choices_have_explanatory_tooltips() {
        for action in Page::Actions.actions(true) {
            assert_eq!(action.help(), None);
        }
        for action in Page::Display.actions(false) {
            assert!(action.help().is_some());
        }
    }
}
