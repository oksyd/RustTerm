use super::*;
use gpui::{
    AnyElement, CursorStyle, DispatchPhase, HitboxBehavior, MouseButton, MouseMoveEvent,
    MouseUpEvent, canvas, div, px, rgb,
};
use std::time::Duration;

const BAR_WIDTH: f32 = 400.;
const BAR_PADDING: f32 = 8.;
const BAR_GAP: f32 = 6.;
const TRIGGER_WIDTH: f32 = 48.;
const TRIGGER_HEIGHT: f32 = 3.;
const TOUCH_TARGET: f32 = 40.;
pub(super) const MAX_BAR_HEIGHT: f32 = TOUCH_TARGET + 1.;
const METRICS_WIDTH: f32 = 138.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ToolbarButton {
    Pin,
    Session,
    Metrics,
    Actions,
    Minimize,
    Fullscreen,
}

impl ToolbarButton {
    const ORDER: [Self; 6] = [
        Self::Pin,
        Self::Session,
        Self::Metrics,
        Self::Actions,
        Self::Minimize,
        Self::Fullscreen,
    ];

    fn adjacent(
        self,
        backwards: bool,
        can_switch: bool,
        metrics_visible: bool,
        can_minimize: bool,
    ) -> Self {
        let count = Self::ORDER.len();
        let step = if backwards { count - 1 } else { 1 };
        let mut index = self as usize;
        loop {
            index = (index + step) % count;
            match Self::ORDER[index] {
                Self::Session if !can_switch => continue,
                Self::Metrics if !metrics_visible => continue,
                Self::Minimize if !can_minimize => continue,
                visible => return visible,
            }
        }
    }
}

pub(super) struct ToolbarFocus {
    handles: [FocusHandle; ToolbarButton::ORDER.len()],
    pub(super) windowed_actions: FocusHandle,
    pub(super) windowed_display: FocusHandle,
    pub(super) resume_remote: Option<control::ResumeControl>,
    pub(super) escape_pressed: bool,
    activation: Option<(ToolbarButton, String)>,
}

impl ToolbarFocus {
    pub(super) fn new(cx: &App) -> Self {
        Self {
            handles: std::array::from_fn(|_| cx.focus_handle()),
            windowed_actions: cx.focus_handle().tab_stop(true),
            windowed_display: cx.focus_handle().tab_stop(true),
            resume_remote: None,
            escape_pressed: false,
            activation: None,
        }
    }

    pub(super) fn reset_return(&mut self) {
        self.resume_remote = None;
        self.escape_pressed = false;
        self.activation = None;
    }

    pub(super) fn handle(&self, button: ToolbarButton) -> &FocusHandle {
        &self.handles[button as usize]
    }

    // The button moves with focus. Only the pane header uses the window's Tab order.
    pub(super) fn fullscreen_button(&self, fullscreen: bool) -> FocusHandle {
        self.handle(ToolbarButton::Fullscreen)
            .clone()
            .tab_stop(!fullscreen)
    }

    pub(super) fn focused(&self, window: &Window) -> Option<ToolbarButton> {
        ToolbarButton::ORDER
            .into_iter()
            .find(|&button| self.handle(button).is_focused(window))
    }
}

#[derive(Default)]
pub(super) struct ToolbarPosition {
    press: Option<TitlePress>,
    bounds: Bounds<Pixels>,
    handle_bounds: Bounds<Pixels>,
    pointer_in_trigger: bool,
    track_left: f32,
    travel: f32,
}

#[derive(Clone, Copy)]
enum TitlePress {
    Pending {
        origin: Point<Pixels>,
        offset_x: Pixels,
    },
    Dragging {
        offset_x: Pixels,
        preview: f32,
    },
    Cancelled,
}

impl ToolbarPosition {
    #[cfg(any(windows, target_os = "linux"))]
    pub(super) fn touch_bounds(&self) -> Bounds<Pixels> {
        self.bounds
    }

    pub(super) fn visible_controls_contain(&self, point: Point<Pixels>) -> bool {
        self.bounds.size.height > px(TRIGGER_HEIGHT) && self.bounds.contains(&point)
    }

    fn grab(&mut self, pointer: Point<Pixels>) {
        self.press = Some(TitlePress::Pending {
            origin: pointer,
            offset_x: pointer.x - self.bounds.left(),
        });
    }

    fn move_to(&mut self, pointer: Point<Pixels>) -> bool {
        // GPUI distinguishes a click from a drag at two logical pixels.
        let offset_x = match self.press {
            Some(TitlePress::Pending { origin, offset_x })
                if (pointer - origin).magnitude() > 2. =>
            {
                offset_x
            }
            Some(TitlePress::Dragging { offset_x, .. }) => offset_x,
            _ => return false,
        };
        if self.travel <= 0. {
            self.press = Some(TitlePress::Cancelled);
            return false;
        }
        let preview =
            ((f32::from(pointer.x - offset_x) - self.track_left) / self.travel).clamp(0., 1.);
        let changed = self.preview() != Some(preview);
        self.press = Some(TitlePress::Dragging { offset_x, preview });
        changed
    }

    fn preview(&self) -> Option<f32> {
        match self.press {
            Some(TitlePress::Dragging { preview, .. }) => Some(preview),
            _ => None,
        }
    }

    pub(super) fn cancel_press(&mut self) {
        // Consume the rest of the gesture locally, including the mouse-up.
        self.press = Some(TitlePress::Cancelled);
    }

    pub(super) fn release(&mut self) {
        self.press = None;
    }

    pub(super) fn is_pressed(&self) -> bool {
        self.press.is_some()
    }
}

impl RdpView {
    pub(in crate::app) fn fullscreen_bar_position(&self) -> f32 {
        self.toolbar_position
            .preview()
            .or_else(|| self.window_state.rdp_toolbar_position.get())
            .unwrap_or(0.5)
    }

    pub(in crate::app) fn set_fullscreen_bar_position(
        &mut self,
        fraction: f32,
        cx: &mut Context<Self>,
    ) {
        let position = (fraction != 0.5).then_some(fraction);
        if self.window_state.rdp_toolbar_position.replace(position) != position {
            cx.emit(PaneEvent::RdpToolbarMoved);
            cx.notify();
        }
    }

    pub(in crate::app) fn activate_from_switcher(
        &mut self,
        source: &gpui::Entity<Self>,
        cx: &mut Context<Self>,
    ) {
        // In the same window, repeats and key-up now go to the destination.
        self.menu_keys_down = source.update(cx, |view, _| std::mem::take(&mut view.menu_keys_down));
        self.show_fullscreen_bar(cx);
        self.hide_fullscreen_bar_later(cx);
    }

    pub(super) fn show_toolbar_metrics(&self, window: &Window) -> bool {
        self.toolbar_metrics
            && self.has_live_desktop()
            && window.viewport_size().width >= px(BAR_WIDTH)
    }

    fn render_toolbar_pin(&self, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        let (glyph, label) = if self.toolbar_pinned {
            (ui::Icon::PinFilled, i18n_key::RDP_UNPIN_CONNECTION_BAR)
        } else {
            (ui::Icon::Pin, i18n_key::RDP_PIN_CONNECTION_BAR)
        };
        ui::icon_button(("rdp-toolbar-pin", self.index), glyph, label)
            .debug_selector(|| "rdp-toolbar-pin".into())
            .track_focus(self.toolbar_focus.handle(ToolbarButton::Pin))
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.toolbar_pinned = !this.toolbar_pinned;
                this.display_changed(cx);
                this.hide_fullscreen_bar_later(cx);
            }))
    }

    fn render_toolbar_metrics(&self, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        let help = if self.ssh_latency.is_some() {
            i18n_key::RDP_TOOLBAR_SSH_METRICS_HELP
        } else {
            i18n_key::RDP_TOOLBAR_METRICS_HELP
        };
        let color = match self.live_metrics.latency_level() {
            cadence::LatencyLevel::Normal => ui::colors().muted,
            cadence::LatencyLevel::High => ui::colors().warning,
            cadence::LatencyLevel::Severe => ui::colors().danger,
        };
        div()
            .id(("rdp-toolbar-metrics", self.index))
            .debug_selector(|| "rdp-toolbar-metrics".into())
            .relative()
            .tab_index(0)
            .track_focus(self.toolbar_focus.handle(ToolbarButton::Metrics))
            .w(px(METRICS_WIDTH))
            .h(px(28.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(4.))
            .rounded(px(4.))
            .font_family(ui::MONOSPACE_FONT)
            .text_size(px(11.))
            .text_color(rgb(ui::colors().muted))
            .cursor_pointer()
            .hover(|style| {
                style
                    .bg(rgb(ui::colors().hover))
                    .text_color(rgb(ui::colors().text))
            })
            .focus(|style| style.bg(rgb(ui::colors().selected)))
            .when(
                self.menu_trigger() == Some(menu::Page::ConnectionInfo),
                |button| button.bg(rgb(ui::colors().selected)),
            )
            .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(tr(help).to_owned())).into())
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_color(rgb(color))
                    .child(self.live_metrics.rtt_label()),
            )
            .child("·")
            .child(
                div()
                    .debug_selector(|| "rdp-toolbar-fps".into())
                    .flex_shrink_0()
                    .child(self.live_metrics.fps_label()),
            )
            .child(self.menu_anchor(menu::Page::ConnectionInfo, cx))
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_menu(menu::Page::ConnectionInfo, window, cx)
            }))
    }

    fn render_session_title(&self, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        let can_switch = self.can_switch_desktop();
        let title = self.fullscreen_title();
        let tooltip_title = title.clone();
        let dragged = self.toolbar_position.preview().is_some();
        div()
            .id(("rdp-toolbar-handle", self.index))
            .debug_selector(|| "rdp-session-title".into())
            .relative()
            .flex_1()
            .min_w_0()
            .h(px(28.))
            .flex()
            .items_center()
            .gap(px(3.))
            .px(px(4.))
            .rounded(px(4.))
            .text_size(px(12.))
            .cursor(if dragged {
                CursorStyle::ClosedHand
            } else if can_switch {
                CursorStyle::PointingHand
            } else {
                CursorStyle::OpenHand
            })
            .tooltip(move |_, cx| {
                cx.new(|_| {
                    ui::Tooltip(format!(
                        "{}\n{}",
                        tooltip_title,
                        tr(if can_switch {
                            i18n_key::RDP_SWITCH_OR_MOVE_BAR
                        } else {
                            i18n_key::RDP_MOVE_CONNECTION_BAR
                        })
                    ))
                })
                .into()
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                    if this.pressed_buttons.is_empty() {
                        this.track_pointer_button(RdpMouseButton::Left, true, event.modifiers);
                        this.show_fullscreen_bar(cx);
                        this.toolbar_position.grab(event.position);
                    }
                    window.prevent_default();
                    cx.stop_propagation();
                }),
            )
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .child(div().truncate().line_height(px(14.)).child(title))
                    .when(
                        !self.captures_keyboard()
                            && self.input_enabled()
                            && self.has_live_desktop(),
                        |label| {
                            label.child(
                                div()
                                    .debug_selector(|| "rdp-control-hint".into())
                                    .truncate()
                                    .text_color(rgb(ui::colors().muted))
                                    .text_size(px(10.))
                                    .line_height(px(12.))
                                    .child(tr(self.control_badge())),
                            )
                        },
                    ),
            )
            .when(can_switch, |title| {
                title
                    .tab_index(0)
                    .track_focus(self.toolbar_focus.handle(ToolbarButton::Session))
                    .hover(|style| style.bg(rgb(ui::colors().hover)))
                    .focus(|style| style.bg(rgb(ui::colors().selected)))
                    .when(
                        self.menu.is_some() && self.menu_page == menu::Page::Sessions,
                        |title| title.bg(rgb(ui::colors().selected)),
                    )
                    .child(ui::icon(ui::Icon::ChevronDown).size(px(12.)))
                    .child(self.menu_anchor(menu::Page::Sessions, cx))
                    .on_click(cx.listener(|this, event: &gpui::ClickEvent, window, cx| {
                        // Pointer activation is resolved on release, after checking for a drag.
                        if event.is_keyboard() {
                            this.toggle_menu(menu::Page::Sessions, window, cx);
                        }
                    }))
            })
    }

    pub(super) fn return_from_toolbar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let resume = self.toolbar_focus.resume_remote.take();
        self.focus.focus(window, cx);
        if let Some(previous) = resume {
            self.resume_control(previous, window, cx);
        }
        self.hide_fullscreen_bar_later(cx);
    }

    pub(super) fn toolbar_navigation(
        &mut self,
        button: ToolbarButton,
        stroke: &gpui::Keystroke,
        held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = stroke.key.as_str();
        // Overlapping activation keys cancel both presses.
        let interrupted = !held && self.toolbar_focus.activation.take().is_some();
        if !ui::popup::accepts_modifiers(stroke) {
            return false;
        }
        let next = match key {
            "left" | "right" | "tab" => Some(button.adjacent(
                key == "left" || stroke.modifiers.shift,
                self.can_switch_desktop(),
                self.show_toolbar_metrics(window),
                window.window_controls().minimize,
            )),
            "home" => Some(ToolbarButton::Pin),
            "end" => Some(ToolbarButton::Fullscreen),
            "down" | "up" => {
                let page = match button {
                    ToolbarButton::Session => menu::Page::Sessions,
                    ToolbarButton::Metrics => menu::Page::ConnectionInfo,
                    ToolbarButton::Actions => menu::Page::Actions,
                    _ => return false,
                };
                if !held && !self.toolbar_focus.escape_pressed {
                    self.open_menu_with_arrow(page, key, window, cx);
                }
                None
            }
            "enter" | "space" => {
                if !held && !interrupted && !self.toolbar_focus.escape_pressed {
                    self.toolbar_focus.activation = Some((button, key.to_owned()));
                }
                None
            }
            "escape" => {
                // Finish on key-up so a held Escape cannot repeat into the remote application.
                self.toolbar_focus.escape_pressed |= !held;
                None
            }
            _ => return false,
        };
        if let Some(next) = next {
            self.toolbar_focus.handle(next).focus(window, cx);
        }
        window.prevent_default();
        cx.stop_propagation();
        true
    }

    // GPUI synthesizes a click on key-up on whichever button currently has focus.
    // Require the same local press, even when a menu was dismissed between events.
    fn check_toolbar_release(
        &mut self,
        event: &gpui::KeyUpEvent,
        window: &mut Window,
        _: &mut Context<Self>,
    ) {
        let key = &event.keystroke.key;
        if matches!(key.as_str(), "enter" | "space") {
            let pressed = self
                .toolbar_focus
                .activation
                .take_if(|(_, held)| held == key);
            if !window.is_window_active()
                || !pressed
                    .is_some_and(|(button, _)| self.toolbar_focus.handle(button).is_focused(window))
            {
                window.prevent_default();
            }
        }
    }

    pub(super) fn connection_layout(&self) -> (f32, f32) {
        // resize_dimensions subtracts the normal pane header. The floating bar
        // overlays the desktop and must never change remote resolution on hover.
        (
            self.layout_size.0,
            self.layout_size.1
                + if self.fullscreen {
                    ui::PANE_HEADER_HEIGHT
                } else {
                    0.
                },
        )
    }

    pub(super) fn show_fullscreen_bar(&mut self, cx: &mut Context<Self>) {
        self.toolbar_task = None;
        if !self.toolbar_visible {
            self.toolbar_position.pointer_in_trigger = false;
            self.toolbar_visible = true;
            cx.notify();
        }
    }

    pub(super) fn hide_fullscreen_bar_later(&mut self, cx: &mut Context<Self>) {
        if !self.fullscreen
            || self.toolbar_pinned
            || self.toolbar_hovered
            || self.toolbar_position.is_pressed()
        {
            return;
        }
        self.toolbar_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1200))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.fullscreen
                    && !this.toolbar_pinned
                    && !this.toolbar_hovered
                    && this.menu.is_none()
                    && !this.toolbar_position.is_pressed()
                {
                    this.toolbar_visible = false;
                    cx.notify();
                }
            });
        }));
    }

    pub(super) fn render_fullscreen_bar(
        &self,
        visible: bool,
        feedback: Option<AnyElement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.fullscreen {
            return None;
        }
        let index = self.index;
        #[cfg(any(windows, target_os = "linux"))]
        let touch = self.touch.capacity() > 0;
        #[cfg(not(any(windows, target_os = "linux")))]
        let touch = false;
        #[cfg(test)]
        let touch = touch || cx.has_global::<tests::Touchscreen>();
        let bar = div()
            .id(("rdp-fullscreen-bar", index))
            .relative()
            .min_w_0()
            .max_w_full();
        if !visible {
            if touch {
                // Windows promotes touches on local controls to normal button clicks.
                // Wait for release so the same tap cannot activate an expanded action.
                let tab = ui::icon_button(
                    ("rdp-toolbar-reveal", index),
                    ui::Icon::ChevronDown,
                    i18n_key::RDP_SHOW_CONNECTION_BAR,
                )
                .w(px(TRIGGER_WIDTH))
                .relative()
                .children(feedback)
                .h(px(TOUCH_TARGET))
                .tab_stop(false)
                .occlude()
                .rounded_t_none()
                .border_t_0()
                .border_color(rgb(ui::colors().border))
                .bg(rgb(ui::colors().raised))
                .active(|s| s.bg(rgb(ui::colors().selected)))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    this.show_fullscreen_bar(cx);
                    this.hide_fullscreen_bar_later(cx);
                    cx.stop_propagation();
                }));
                return Some(self.place_fullscreen_bar(tab, false, window, cx));
            }
            let tab = bar
                .w(px(TRIGGER_WIDTH))
                .h(px(TRIGGER_HEIGHT))
                .rounded_b(px(2.))
                .bg(rgb(ui::colors().muted))
                .border_b_1()
                .border_color(rgb(ui::colors().raised))
                .children(feedback)
                .child(self.toolbar_trigger(cx));
            return Some(self.place_fullscreen_bar(tab, false, window, cx));
        }
        let view = cx.weak_entity();
        let touch_button = |button: gpui::Stateful<gpui::Div>| button.size(px(TOUCH_TARGET));
        let touch_height = |button: gpui::Stateful<gpui::Div>| button.h(px(TOUCH_TARGET));
        let controls = div()
            .w(px(BAR_WIDTH))
            .max_w_full()
            .h(px(ui::PANE_HEADER_HEIGHT))
            .when(touch, |bar| bar.h(px(MAX_BAR_HEIGHT)))
            .px(px(BAR_PADDING))
            .flex()
            .items_center()
            .gap(px(BAR_GAP))
            .bg(rgb(ui::colors().raised))
            .border_1()
            .border_t_0()
            .border_color(rgb(ui::colors().border))
            .when(feedback.is_none(), |bar| bar.rounded_b(px(6.)))
            .when(self.window_state.rendering(cx).shadows(), |bar| {
                bar.shadow_sm()
            })
            .on_children_prepainted(move |children, _, cx| {
                if let [_, title, ..] = children.as_slice() {
                    let _ = view.update(cx, |this, _| this.toolbar_position.handle_bounds = *title);
                }
            })
            .id(ui::press_scope("rdp-floating-controls", window, cx))
            .capture_key_up(cx.listener(Self::check_toolbar_release))
            .child(self.render_toolbar_pin(cx).when(touch, touch_button))
            .child(self.render_session_title(cx).when(touch, touch_height))
            .when(self.show_toolbar_metrics(window), |bar| {
                bar.child(self.render_toolbar_metrics(cx).when(touch, touch_height))
            });
        let actions = div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(BAR_GAP))
            .child(
                self.render_menu_button(cx)
                    .when(touch, touch_button)
                    .track_focus(self.toolbar_focus.handle(ToolbarButton::Actions)),
            );
        let window_controls = div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .when(window.window_controls().minimize, |controls| {
                controls.child(
                    ui::icon_button(
                        ("rdp-toolbar-minimize", index),
                        ui::Icon::Minimize,
                        i18n_key::WORKSPACE_MINIMIZE,
                    )
                    .debug_selector(|| "rdp-toolbar-minimize".into())
                    .when(touch, touch_button)
                    .track_focus(self.toolbar_focus.handle(ToolbarButton::Minimize))
                    .on_click(cx.listener(|this, _, window, cx| {
                        #[cfg(target_os = "linux")]
                        this.minimize_monitor_windows(cx);
                        this.release_control(cx);
                        this.focus.focus(window, cx);
                        cx.emit(PaneEvent::MinimizeWindow);
                    })),
                )
            })
            .child(
                ui::icon_button(
                    ("rdp-toolbar-exit", index),
                    ui::Icon::ExitFullscreen,
                    i18n_key::WORKSPACE_EXIT_FULLSCREEN,
                )
                .debug_selector(|| "rdp-exit-fullscreen".into())
                .when(touch, touch_button)
                .track_focus(&self.toolbar_focus.fullscreen_button(self.fullscreen))
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(Self::fullscreen_button_clicked)),
            );
        let actions = actions
            .child(
                div()
                    .w(px(1.))
                    .h(px(16.))
                    .flex_shrink_0()
                    .bg(rgb(ui::colors().border)),
            )
            .child(window_controls);
        let bar = bar
            .flex()
            .flex_col()
            .w(px(BAR_WIDTH))
            .occlude()
            .cursor(CursorStyle::Arrow)
            .map(ui::popup::cancel_on_interrupt(cx, |this, _| {
                this.toolbar_focus.activation = None;
            }))
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .hover_listener_mode(gpui::HoverListenerMode::InputModalityIndependent)
            .on_hover(cx.listener(|this, hovered, _, cx| {
                this.toolbar_hovered = *hovered;
                if *hovered {
                    this.show_fullscreen_bar(cx);
                } else {
                    this.hide_fullscreen_bar_later(cx);
                }
            }))
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(controls.child(actions))
            .children(feedback)
            .child(self.toolbar_drag_listener(cx));
        Some(self.place_fullscreen_bar(bar, true, window, cx))
    }

    fn toolbar_track(&self, _window: &Window) -> gpui::Div {
        let track = div().absolute().top_0().left_0().right_0();
        #[cfg(any(windows, target_os = "linux"))]
        let track = {
            let scale = _window.scale_factor();
            let viewport = _window.viewport_size();
            let pixels = (
                (f32::from(viewport.width) * scale).round() as u32,
                (f32::from(viewport.height) * scale).round() as u32,
            );
            if let Some([left, top, right, _]) = self
                .physical_layout()
                .and_then(|layout| layout.primary_viewport(pixels))
            {
                // The middle of an irregular desktop may be a gap.
                track
                    .top(px(top as f32 / scale))
                    .left(px(left as f32 / scale))
                    .w(px((right - left) as f32 / scale))
            } else {
                track
            }
        };
        track
    }

    pub(super) fn tunnel_warning(&self, window: &Window) -> Option<gpui::Div> {
        if self.metrics_on_bar || self.menu.is_some() || !self.live_metrics.tunnel_warning() {
            return None;
        }
        // Paint over the desktop without intercepting remote input or moving the reveal tab.
        let (track, offset) = if self.fullscreen {
            (self.toolbar_track(window), TOUCH_TARGET)
        } else {
            (
                div().absolute().top_0().left_0().right_0(),
                ui::PANE_HEADER_HEIGHT,
            )
        };
        Some(
            track.flex().justify_center().pt(px(offset + 6.)).child(
                div()
                    .debug_selector(|| "rdp-tunnel-warning".into())
                    .px(px(10.))
                    .py(px(4.))
                    .rounded(px(5.))
                    .bg(rgb(ui::colors().raised))
                    .border_1()
                    .border_color(rgb(ui::colors().danger))
                    .text_color(rgb(ui::colors().danger))
                    .text_size(px(12.))
                    .child(self.live_metrics.warning_label()),
            ),
        )
    }

    fn place_fullscreen_bar(
        &self,
        bar: impl IntoElement,
        visible: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let view = cx.weak_entity();
        let spacer = |weight| {
            let mut spacer = div().w_0();
            spacer.style().flex_grow = Some(weight);
            spacer
        };
        let fraction = self.fullscreen_bar_position();
        self.toolbar_track(window)
            .flex()
            .on_children_prepainted(move |children, _, cx| {
                if let [leading, bar, trailing] = children.as_slice() {
                    let _ = view.update(cx, |this, _| {
                        let position = &mut this.toolbar_position;
                        position.bounds = *bar;
                        if !visible {
                            position.handle_bounds = Bounds::default();
                        }
                        position.track_left = f32::from(leading.left());
                        position.travel = f32::from(leading.size.width + trailing.size.width);
                    });
                }
            })
            .child(spacer(fraction))
            .child(bar)
            .child(spacer(1. - fraction))
            .into_any_element()
    }

    fn toolbar_trigger(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let view = cx.weak_entity();
        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |_, trigger, window, _| {
                let moving = view.clone();
                let trigger_id = trigger.id;
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    let Some(view) = moving.upgrade() else { return };
                    let inside = trigger_id.is_hovered(window);
                    if view.read(cx).toolbar_position.pointer_in_trigger == inside {
                        return;
                    }
                    view.update(cx, |this, cx| {
                        this.toolbar_position.pointer_in_trigger = inside;
                        if inside
                            && event.pressed_button.is_none()
                            && this.pressed_buttons.is_empty()
                        {
                            this.show_fullscreen_bar(cx);
                            this.hide_fullscreen_bar_later(cx);
                        }
                    });
                });
                let released = view.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        // The desktop may have captured every preceding drag move.
                        let inside = trigger.is_hovered_at(event.position, window);
                        let _ = released.update(cx, |this, _| {
                            this.toolbar_position.pointer_in_trigger = inside
                        });
                    }
                });
                window.on_mouse_event(move |_: &gpui::MouseExitEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = view.update(cx, |this, _| {
                            this.toolbar_position.pointer_in_trigger = false
                        });
                    }
                });
            },
        )
        .absolute()
        .inset_0()
    }

    fn toolbar_drag_listener(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let view = cx.weak_entity();
        canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                let moving = view.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    let Some(view) = moving.upgrade() else { return };
                    if !view.read(cx).toolbar_position.is_pressed() {
                        return;
                    }
                    view.update(cx, |this, cx| {
                        if event.pressed_button != Some(MouseButton::Left) {
                            this.finish_toolbar_drag(event.position, cx);
                        } else {
                            let position = &mut this.toolbar_position;
                            if position.move_to(event.position) {
                                cx.notify();
                            }
                        }
                    });
                    window.prevent_default();
                    cx.stop_propagation();
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                        return;
                    }
                    let Some(view) = view.upgrade() else { return };
                    if !view.read(cx).toolbar_position.is_pressed() {
                        return;
                    }
                    view.update(cx, |this, cx| {
                        let position = &mut this.toolbar_position;
                        position.move_to(event.position);
                        let clicked = matches!(position.press, Some(TitlePress::Pending { .. }))
                            && position.handle_bounds.contains(&event.position);
                        this.finish_toolbar_drag(event.position, cx);
                        if clicked && this.can_switch_desktop() {
                            this.toggle_menu(menu::Page::Sessions, window, cx);
                        }
                    });
                    window.prevent_default();
                    cx.stop_propagation();
                });
            },
        )
        .absolute()
        .inset_0()
    }

    fn finish_toolbar_drag(&mut self, pointer: Point<Pixels>, cx: &mut Context<Self>) {
        if let Some(fraction) = self.toolbar_position.preview() {
            self.set_fullscreen_bar_position(fraction, cx);
        }
        self.cancel_toolbar_drag();
        self.toolbar_hovered = self.toolbar_position.bounds.contains(&pointer);
        self.hide_fullscreen_bar_later(cx);
        cx.notify();
    }

    pub(super) fn cancel_toolbar_drag(&mut self) {
        if self.toolbar_position.is_pressed() {
            self.toolbar_position.release();
            self.track_pointer_button(RdpMouseButton::Left, false, self.physical_modifiers);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) struct Touchscreen;
    impl gpui::Global for Touchscreen {}

    #[cfg(not(windows))]
    #[gpui::test]
    fn typing_does_not_hide_the_fullscreen_bar_under_the_pointer(app: &mut gpui::TestAppContext) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|window, cx| {
            window.toggle_fullscreen();
            view.update(cx, |_, cx| cx.notify());
        });
        cx.run_until_parked();
        let bar = view.read_with(cx, |view, _| view.toolbar_position.bounds);
        let pointer = bar.origin + gpui::point(px(2.), px(6.));
        cx.simulate_mouse_move(pointer, None, gpui::Modifiers::default());
        assert!(view.read_with(cx, |view, _| view.toolbar_hovered));
        cx.simulate_keystrokes("a");
        cx.background_executor.advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-toolbar-pin").is_some());
        let desktop = view.read_with(cx, |view, _| view.bounds.unwrap().center());
        cx.simulate_mouse_move(desktop, None, gpui::Modifiers::default());
        cx.run_until_parked();
        cx.background_executor.advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-toolbar-pin").is_none());
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn pending_tunnel_probe_keeps_fps_visible(app: &mut gpui::TestAppContext) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        let (_tx, rx) = watch::channel(rustterm::session::SshLatency {
            pending_since: Some(cx.background_executor.now()),
            last_reply: None,
        });
        cx.background_executor.advance_clock(Duration::from_secs(3));
        view.update_in(cx, |view, window, cx| {
            window.toggle_fullscreen();
            view.ssh_latency = Some(rx);
            view.toolbar_pinned = true;
            cx.notify();
        });
        cx.run_until_parked();
        let metrics = cx.debug_bounds("rdp-toolbar-metrics").unwrap();
        let fps = cx
            .debug_bounds("rdp-toolbar-fps")
            .expect("FPS during a stall");
        assert!(fps.right() <= metrics.right());
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn a_stalled_tunnel_warns_over_a_static_desktop_without_revealing_the_toolbar(
        app: &mut gpui::TestAppContext,
    ) {
        use rustterm::session::SshLatency;
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        let start = cx.background_executor.now();
        let healthy = SshLatency {
            last_reply: Some((start, Duration::from_millis(24))),
            pending_since: None,
        };
        let (tx, rx) = watch::channel(healthy);
        cx.update(|window, cx| {
            window.toggle_fullscreen();
            view.update(cx, |view, cx| {
                view.ssh_latency = Some(rx);
                view.fullscreen = true;
                view.toolbar_visible = false;
                view.toolbar_pinned = false;
                cx.notify();
            });
        });
        let advance = |cx: &mut gpui::VisualTestContext, seconds| {
            cx.background_executor
                .advance_clock(Duration::from_secs(seconds));
            cx.run_until_parked();
        };
        advance(cx, 5);
        assert!(cx.debug_bounds("rdp-tunnel-warning").is_none());
        tx.send_replace(SshLatency {
            pending_since: Some(cx.background_executor.now()),
            ..healthy
        });
        advance(cx, 1);
        assert!(cx.debug_bounds("rdp-tunnel-warning").is_none());
        advance(cx, 2);
        assert!(cx.debug_bounds("rdp-tunnel-warning").is_some());
        assert!(cx.debug_bounds("rdp-toolbar-pin").is_none());
        cx.update(|window, cx| {
            let view = view.read(cx);
            assert!(view.focus.is_focused(window));
            assert!(view.live_metrics.rtt_label().contains('3'));
        });
        advance(cx, 1);
        cx.update(|_, cx| assert!(view.read(cx).live_metrics.rtt_label().contains('4')));
        tx.send_replace(SshLatency {
            last_reply: Some((cx.background_executor.now(), Duration::from_millis(32))),
            pending_since: None,
        });
        advance(cx, 1);
        cx.update(|window, cx| {
            let view = view.read(cx);
            assert_eq!(view.live_metrics.rtt_label(), "SSH 32 ms");
            // GPUI retains old debug bounds when both frame buffers drew a selector.
            assert!(view.tunnel_warning(window).is_none());
        });
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn a_hidden_bar_reports_severe_tunnel_delay_and_keeps_the_reveal_tab_clear(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        let (tx, rx) = watch::channel(Default::default());
        cx.update(|window, cx| {
            cx.set_global(Touchscreen);
            window.toggle_fullscreen();
            view.update(cx, |view, cx| {
                view.ssh_latency = Some(rx);
                view.fullscreen = true;
                view.toolbar_visible = false;
                view.toolbar_pinned = false;
                cx.notify();
            });
        });
        tx.send_replace(rustterm::session::SshLatency {
            last_reply: Some((cx.background_executor.now(), Duration::from_millis(523))),
            pending_since: None,
        });
        cx.background_executor.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        let warning = cx
            .debug_bounds("rdp-tunnel-warning")
            .expect("warn without a desktop update");
        cx.update(|_, cx| {
            let view = view.read(cx);
            assert_eq!(view.live_metrics.rtt_label(), "SSH 523 ms");
            assert!(warning.top() >= view.toolbar_position.bounds.bottom());
        });
        tx.send_replace(rustterm::session::SshLatency {
            last_reply: Some((cx.background_executor.now(), Duration::from_millis(23))),
            pending_since: None,
        });
        view.update_in(cx, |view, _, cx| {
            view.toolbar_pinned = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-toolbar-metrics").is_some());
        assert_eq!(
            view.read_with(cx, |view, _| view.live_metrics.rtt_label()),
            "SSH 23 ms"
        );
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn a_touchscreen_can_tap_the_hidden_bar_without_clicking_the_desktop(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|window, cx| {
            cx.set_global(Touchscreen);
            window.toggle_fullscreen();
            view.update(cx, |view, cx| {
                view.fullscreen = true;
                view.toolbar_visible = false;
                view.toolbar_pinned = false;
                view.control = control::KeyboardControl::Limited(Message::new(
                    i18n_key::RDP_THE_DESKTOP_DID_NOT_GRANT_EXCLUSIVE_KEYBOARD_CONTROL,
                ));
                cx.notify();
            });
        });
        let tab = cx.update(|_, cx| view.read(cx).toolbar_position.bounds);
        assert!(
            tab.size.width >= px(40.) && tab.size.height >= px(40.),
            "{tab:?}"
        );
        let tap = gpui::point(tab.center().x, tab.bottom() - px(2.));
        let outside = tap + gpui::point(px(0.), px(60.));
        let modifiers = gpui::Modifiers::default();
        cx.simulate_mouse_down(outside, MouseButton::Left, modifiers);
        cx.simulate_mouse_move(tap, MouseButton::Left, modifiers);
        cx.update(|_, cx| {
            let view = view.read(cx);
            assert_eq!(view.pressed_buttons.as_slice(), &[RdpMouseButton::Left]);
            let position = view.remote_position(tap, true).unwrap();
            assert!(!view.cursor.needs_local_move(position));
        });
        cx.simulate_mouse_up(tap, MouseButton::Left, modifiers);
        cx.update(|_, cx| {
            let view = view.read(cx);
            assert!(!view.toolbar_visible);
            assert!(view.pressed_buttons.is_empty());
        });
        cx.simulate_mouse_down(tap, MouseButton::Left, modifiers);
        cx.update(|_, cx| assert!(view.read(cx).pressed_buttons.is_empty()));
        cx.simulate_mouse_up(tap, MouseButton::Left, modifiers);
        cx.update(|_, cx| assert!(view.read(cx).toolbar_visible));
        for selector in [
            "rdp-toolbar-pin",
            "rdp-session-title",
            "rdp-toolbar-metrics",
            "rdp-toolbar-minimize",
            "rdp-exit-fullscreen",
        ] {
            let bounds = cx.debug_bounds(selector).unwrap();
            assert!(
                bounds.size.width >= px(40.) && bounds.size.height >= px(40.),
                "{selector}: {bounds:?}"
            );
        }
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn window_controls_follow_session_menus_in_both_rdp_headers(app: &mut gpui::TestAppContext) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        let enter = cx.debug_bounds("rdp-enter-fullscreen").unwrap();
        let menu_bounds = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| {
                view.read(cx)
                    .menu_anchors
                    .iter()
                    .flatten()
                    .copied()
                    .collect::<Vec<_>>()
            })
        };
        assert!(
            menu_bounds(cx)
                .iter()
                .all(|menu| menu.right() <= enter.left())
        );
        cx.simulate_click(enter.center(), gpui::Modifiers::default());
        let minimize = cx.debug_bounds("rdp-toolbar-minimize").unwrap();
        let exit = cx.debug_bounds("rdp-exit-fullscreen").unwrap();
        assert_eq!(
            menu_bounds(cx).len(),
            2,
            "a single desktop has metrics and More"
        );
        assert!(
            menu_bounds(cx)
                .iter()
                .all(|menu| menu.right() <= minimize.left())
        );
        assert!(minimize.right() <= exit.left());
        cx.simulate_click(exit.center(), gpui::Modifiers::default());
        cx.update(|window, _| assert!(!window.is_fullscreen()));
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn changing_display_mode_keeps_the_current_keyboard_owner(app: &mut gpui::TestAppContext) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.focus.focus(window, cx);
                view.control = control::KeyboardControl::Limited(Message::new(
                    i18n_key::RDP_THE_DESKTOP_DID_NOT_GRANT_EXCLUSIVE_KEYBOARD_CONTROL,
                ));
            });
        });
        for captured in [true, false] {
            if !captured {
                let ctrl = gpui::Modifiers::control();
                let alt = gpui::Modifiers::alt();
                for modifiers in [ctrl, ctrl | alt, alt] {
                    cx.simulate_modifiers_change(modifiers);
                    cx.update(|_, cx| assert!(view.read(cx).captures_keyboard()));
                }
                cx.simulate_modifiers_change(gpui::Modifiers::none());
                cx.update(|_, cx| assert!(!view.read(cx).captures_keyboard()));
            }
            for selector in ["rdp-enter-fullscreen", "rdp-exit-fullscreen"] {
                let position = cx.debug_bounds(selector).unwrap().center();
                cx.update(|_, cx| {
                    assert!(
                        view.read(cx).keeps_control_on_press(&gpui::MouseDownEvent {
                            position,
                            button: MouseButton::Left,
                            ..Default::default()
                        }),
                        "{selector} must pass the workspace capture check"
                    );
                });
                cx.simulate_click(position, gpui::Modifiers::default());
                cx.update(|_, cx| {
                    assert_eq!(view.read(cx).captures_keyboard(), captured, "{selector}")
                });
            }
        }
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn a_visible_pin_toggles_in_place_and_metrics_open_live_details(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|window, cx| {
            window.toggle_fullscreen();
            view.update(cx, |_, cx| cx.notify());
        });
        let pin = cx
            .debug_bounds("rdp-toolbar-pin")
            .expect("visible pin button");
        let title = cx.debug_bounds("rdp-session-title").unwrap();
        let metrics = cx
            .debug_bounds("rdp-toolbar-metrics")
            .expect("visible by default");
        assert!(pin.right() <= title.left() && title.right() <= metrics.left());
        cx.update(|_, cx| {
            view.update(cx, |view, _| {
                view.zoom = Zoom::Actual;
                assert!(!view.contains_desktop(pin.center()));
                for bounds in [pin, title] {
                    assert!(view.keeps_control_on_press(&gpui::MouseDownEvent {
                        position: bounds.center(),
                        button: MouseButton::Left,
                        ..Default::default()
                    }), "pinning or dragging the bar in the letterbox must preserve keyboard control");
                }
            });
        });
        // The adjacent pin toggles the bar without initiating a title drag.
        for expected in [true, false] {
            cx.simulate_click(pin.center(), gpui::Modifiers::default());
            cx.update(|_, cx| {
                let view = view.read(cx);
                assert_eq!(view.view_state().toolbar_pinned, expected);
                assert!(!view.toolbar_position.is_pressed());
            });
            assert_eq!(cx.debug_bounds("rdp-toolbar-pin").unwrap(), pin);
        }
        cx.simulate_click(metrics.center(), gpui::Modifiers::default());
        cx.update(|_, cx| {
            let view = view.read(cx);
            assert!(view.menu.is_some() && view.menu_page == menu::Page::ConnectionInfo);
        });
        cx.simulate_click(metrics.center(), gpui::Modifiers::default());
        cx.update(|_, cx| assert!(view.read(cx).menu.is_none()));
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn a_long_session_name_and_click_jitter_do_not_move_the_window_controls(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|window, cx| {
            window.toggle_fullscreen();
            view.update(cx, |view, cx| {
                view.toolbar_pinned = true;
                cx.notify();
            });
        });
        let exit = cx.debug_bounds("rdp-exit-fullscreen").unwrap();
        view.update(&mut cx.cx, |view, cx| {
            view.title = "Long remote desktop connection name ".repeat(8);
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("rdp-exit-fullscreen").unwrap(), exit);
        let handle = cx.update(|_, cx| view.read(cx).toolbar_position.handle_bounds.center());
        let modifiers = gpui::Modifiers::default();
        cx.simulate_mouse_down(handle, MouseButton::Left, modifiers);
        let jitter = handle + gpui::point(px(1.), px(0.));
        cx.simulate_mouse_move(jitter, MouseButton::Left, modifiers);
        cx.simulate_mouse_up(jitter, MouseButton::Left, modifiers);
        assert_eq!(cx.debug_bounds("rdp-exit-fullscreen").unwrap(), exit);
        cx.update(|_, cx| assert!(view.read(cx).menu.is_none()));
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn minimizing_from_the_connection_bar_releases_input_and_preserves_the_fullscreen_session(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|window, cx| {
            window.toggle_fullscreen();
            view.update(cx, |view, cx| {
                view.toolbar_pinned = true;
                view.control = control::KeyboardControl::Limited(Message::new(
                    i18n_key::RDP_THE_DESKTOP_DID_NOT_GRANT_EXCLUSIVE_KEYBOARD_CONTROL,
                ));
                view.pressed_keys.insert(0x1d);
                view.pressed_buttons.push(RdpMouseButton::Right);
                cx.notify();
            });
        });
        let mut events = cx.cx.events(&view);
        let minimize = cx
            .debug_bounds("rdp-toolbar-minimize")
            .expect("fullscreen minimize button");
        cx.simulate_click(minimize.center(), gpui::Modifiers::default());
        // The workspace handles this request on the native window. TestWindow's
        // platform minimize operation is unimplemented.
        assert!(
            std::iter::from_fn(|| events.try_recv().ok())
                .any(|e| matches!(e, PaneEvent::MinimizeWindow))
        );
        cx.update(|window, cx| {
            let view = view.read(cx);
            assert!(!view.captures_keyboard());
            assert!(view.pressed_keys.is_empty() && view.pressed_buttons.is_empty());
            assert!(view.focus.is_focused(window));
            assert!(window.is_fullscreen() && view.fullscreen && view.state == State::Connected);
        });
        cx.simulate_keystrokes("ctrl-alt-home tab");
        cx.update(|window, cx| {
            assert_eq!(
                view.read(cx).toolbar_focus.focused(window),
                Some(ToolbarButton::Minimize)
            )
        });
        let release = gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        };
        cx.simulate_event(release.clone());
        assert!(
            !std::iter::from_fn(|| events.try_recv().ok())
                .any(|e| matches!(e, PaneEvent::MinimizeWindow)),
            "a key released over the toolbar was pressed elsewhere"
        );
        cx.simulate_keystrokes("enter");
        cx.simulate_event(release);
        assert!(
            std::iter::from_fn(|| events.try_recv().ok())
                .any(|e| matches!(e, PaneEvent::MinimizeWindow))
        );
    }

    // The GPUI test window provides no native Windows input hook.
    #[cfg(not(windows))]
    #[gpui::test]
    fn only_the_small_edge_tab_reveals_the_bar_and_its_anchor_survives_title_changes(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|window, cx| {
            window.toggle_fullscreen();
            view.update(cx, |view, cx| {
                view.fullscreen = true;
                view.toolbar_visible = false;
                view.toolbar_pinned = false;
                view.set_fullscreen_bar_position(0.25, cx);
                cx.notify();
            });
        });
        let edge = cx.update(|_, cx| view.read(cx).toolbar_position.bounds.center());
        let beside = edge + gpui::point(px(32.), px(0.));
        cx.simulate_mouse_move(beside, None, gpui::Modifiers::default());
        cx.update(|_, cx| {
            assert!(
                !view.read(cx).toolbar_visible,
                "remote desktop owns the edge beside the tab"
            );
            view.update(cx, |view, cx| {
                view.title = "A much longer remote desktop connection name".into();
                cx.notify();
            });
        });
        cx.update(|_, cx| assert_eq!(view.read(cx).toolbar_position.bounds.center(), edge));
        cx.simulate_mouse_move(edge, None, gpui::Modifiers::default());
        cx.update(|_, cx| {
            let view = view.read(cx);
            assert!(view.toolbar_visible);
            assert!(view.toolbar_position.bounds.contains(&edge));
        });
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn a_remote_drag_releases_over_the_pinned_toolbar_without_activating_it(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|window, cx| {
            window.toggle_fullscreen();
            view.update(cx, |view, cx| {
                view.toolbar_pinned = true;
                view.control = control::KeyboardControl::Limited(Message::new(
                    i18n_key::RDP_THE_DESKTOP_DID_NOT_GRANT_EXCLUSIVE_KEYBOARD_CONTROL,
                ));
                cx.notify();
            });
        });
        let start = view.read_with(cx, |v, _| v.bounds.unwrap().center());
        let end = cx.debug_bounds("rdp-actions").unwrap().center();
        let modifiers = gpui::Modifiers::default();
        cx.simulate_mouse_down(start, MouseButton::Left, modifiers);
        cx.simulate_mouse_move(end, MouseButton::Left, modifiers);
        view.read_with(cx, |v, _| {
            assert_eq!(v.pressed_buttons.as_slice(), &[RdpMouseButton::Left]);
        });
        cx.simulate_mouse_up(end, MouseButton::Left, modifiers);
        view.read_with(cx, |v, _| {
            assert!(v.pressed_buttons.is_empty(), "the remote drag did not end");
            assert!(v.physical_buttons.is_empty());
            assert!(v.menu.is_none() && v.remote_input_enabled());
        });
        cx.simulate_click(end, modifiers);
        view.read_with(cx, |v, _| {
            assert!(v.menu_trigger() == Some(menu::Page::Actions))
        });
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn a_remote_drag_can_release_on_the_hidden_bar_then_reenter_to_reveal_it(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|window, cx| {
            window.toggle_fullscreen();
            view.update(cx, |view, cx| {
                view.fullscreen = true;
                view.toolbar_visible = false;
                view.toolbar_pinned = false;
                view.control = control::KeyboardControl::Limited(Message::new(
                    i18n_key::RDP_THE_DESKTOP_DID_NOT_GRANT_EXCLUSIVE_KEYBOARD_CONTROL,
                ));
                cx.notify();
            });
        });
        let edge = cx.update(|_, cx| {
            let strip = view.read(cx).toolbar_position.bounds;
            assert_eq!(strip.size.height, px(TRIGGER_HEIGHT));
            strip.center()
        });
        let outside = gpui::point(edge.x, edge.y + px(60.));
        let modifiers = gpui::Modifiers::default();
        cx.simulate_mouse_move(outside, None, modifiers);
        cx.simulate_mouse_down(outside, MouseButton::Left, modifiers);
        cx.update(|_, cx| {
            assert_eq!(
                view.read(cx).pressed_buttons.as_slice(),
                &[RdpMouseButton::Left]
            )
        });
        cx.simulate_mouse_move(edge, MouseButton::Left, modifiers);
        cx.update(|_, cx| {
            let view = view.read(cx);
            assert!(!view.toolbar_visible, "drag entered trigger");
            let remote_edge = view.remote_position(edge, true).unwrap();
            assert!(
                !view.cursor.needs_local_move(remote_edge),
                "desktop received drag motion"
            );
        });
        cx.simulate_keystrokes("w");
        cx.simulate_mouse_up(edge, MouseButton::Left, modifiers);
        cx.update(|_, cx| {
            assert!(
                view.read(cx).pressed_buttons.is_empty(),
                "desktop received button release"
            )
        });
        cx.simulate_mouse_move(edge + gpui::point(px(1.), px(0.)), None, modifiers);
        cx.update(|_, cx| assert!(!view.read(cx).toolbar_visible, "released inside trigger"));
        cx.simulate_mouse_down(edge, MouseButton::Left, modifiers);
        cx.update(|_, cx| {
            assert_eq!(
                view.read(cx).pressed_buttons.as_slice(),
                &[RdpMouseButton::Left]
            )
        });
        cx.simulate_mouse_up(edge, MouseButton::Left, modifiers);
        cx.simulate_event(gpui::MouseExitEvent {
            position: edge,
            ..Default::default()
        });
        cx.simulate_mouse_move(edge, None, modifiers);
        cx.update(|_, cx| assert!(view.read(cx).toolbar_visible, "deliberate reentry"));

        let handle = cx.update(|_, cx| view.read(cx).toolbar_position.handle_bounds.center());
        let destination = handle + gpui::point(px(80.), px(0.));
        cx.simulate_mouse_down(handle, MouseButton::Left, modifiers);
        cx.simulate_mouse_move(destination, MouseButton::Left, modifiers);
        cx.simulate_mouse_up(destination, MouseButton::Left, modifiers);
        cx.update(|_, cx| {
            let view = view.read(cx);
            assert_eq!(view.toolbar_position.handle_bounds.center(), destination);
            assert!(view.pressed_buttons.is_empty());
        });
    }

    #[test]
    fn tab_and_shift_tab_traverse_the_visible_actions_in_order_and_wrap() {
        use ToolbarButton::*;
        for can_switch in [true, false] {
            for metrics_visible in [true, false] {
                for can_minimize in [true, false] {
                    let mut order = vec![Pin];
                    if can_switch {
                        order.push(Session);
                    }
                    if metrics_visible {
                        order.push(Metrics);
                    }
                    order.push(Actions);
                    if can_minimize {
                        order.push(Minimize);
                    }
                    order.extend([Fullscreen, Pin]);
                    for [from, to] in order.array_windows() {
                        assert_eq!(
                            from.adjacent(false, can_switch, metrics_visible, can_minimize),
                            *to
                        );
                        assert_eq!(
                            to.adjacent(true, can_switch, metrics_visible, can_minimize),
                            *from
                        );
                    }
                }
            }
        }
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn fullscreen_metrics_follow_the_live_frame_without_moving_the_controls(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, session) = super::super::test_support::connected_desktop(app);
        view.update_in(cx, |view, window, cx| {
            window.toggle_fullscreen();
            view.toolbar_pinned = true;
            cx.notify();
        });
        cx.background_executor.advance_clock(Duration::from_secs(8));
        cx.run_until_parked();
        let metrics = cx
            .debug_bounds("rdp-toolbar-metrics")
            .expect("idle desktop");
        let pin = cx.debug_bounds("rdp-toolbar-pin").unwrap();
        let exit = cx.debug_bounds("rdp-exit-fullscreen").unwrap();
        session.frames.send_replace(None);
        for event in [RdpEvent::Connecting, RdpEvent::Connected] {
            view.update_in(cx, |view, window, cx| view.handle_event(event, window, cx));
            cx.run_until_parked();
            assert!(cx.debug_bounds("rdp-connection-state").is_some());
            assert!(
                cx.debug_bounds("rdp-toolbar-metrics").is_none(),
                "old desktop"
            );
        }
        session.paint_frame(&view, cx, 2, 44);
        assert_eq!(cx.debug_bounds("rdp-toolbar-metrics"), Some(metrics));
        view.update_in(cx, |view, window, cx| {
            view.toolbar_focus
                .handle(ToolbarButton::Metrics)
                .focus(window, cx);
            view.disconnect_if_running(cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-reconnect").is_some());
        assert!(
            cx.debug_bounds("rdp-toolbar-metrics").is_none(),
            "disconnected"
        );
        assert_eq!(cx.debug_bounds("rdp-toolbar-pin"), Some(pin));
        assert_eq!(cx.debug_bounds("rdp-exit-fullscreen"), Some(exit));
        cx.update(|window, cx| {
            assert_eq!(
                view.read(cx).toolbar_focus.focused(window),
                Some(ToolbarButton::Actions)
            );
        });
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn optional_metrics_yield_to_the_title_and_window_controls_in_a_narrow_pane(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|window, cx| {
            window.toggle_fullscreen();
            view.update(cx, |view, cx| {
                view.toolbar_pinned = true;
                cx.notify();
            });
        });
        assert!(cx.debug_bounds("rdp-toolbar-metrics").is_some());
        let exit = cx.debug_bounds("rdp-exit-fullscreen").unwrap();
        view.update(&mut cx.cx, |view, cx| {
            view.toolbar_metrics = false;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-toolbar-metrics").is_none());
        assert_eq!(cx.debug_bounds("rdp-exit-fullscreen").unwrap(), exit);
        view.update(&mut cx.cx, |view, cx| {
            view.toolbar_metrics = true;
            cx.notify();
        });
        cx.simulate_resize(gpui::size(px(260.), px(480.)));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("rdp-toolbar-metrics").is_none(),
            "{:?}",
            cx.update(|window, cx| (
                window.viewport_size(),
                view.read(cx).toolbar_position.bounds,
                view.read(cx).toolbar_position.handle_bounds
            ))
        );
        assert!(cx.debug_bounds("rdp-exit-fullscreen").unwrap().right() <= px(260.));
    }

    #[test]
    fn fullscreen_toolbar_tracks_the_grab_point_and_clamps_to_either_edge() {
        let mut position = ToolbarPosition::default();
        // The pane starts at 100, with 600 pixels of horizontal travel.
        assert_eq!(position.preview(), None);
        position.bounds.origin.x = px(400.);
        position.track_left = 100.;
        position.travel = 600.;
        let at = |x| gpui::point(px(x), px(12.));
        position.grab(at(427.));
        assert!(!position.move_to(at(427.)));
        assert!(position.move_to(at(577.)));
        assert_eq!(position.preview(), Some(0.75));
        assert!(position.move_to(at(-30.)));
        assert_eq!(position.preview(), Some(0.));
        assert!(position.move_to(at(980.)));
        assert_eq!(position.preview(), Some(1.));
        position.travel = 0.;
        assert!(!position.move_to(at(980.)));
        position.release();
        position.travel = 800.;
        assert!(!position.move_to(at(300.)));
        assert_eq!(position.preview(), None);
    }
}
