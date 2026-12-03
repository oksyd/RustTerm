use super::*;
use gpui::{
    AnyElement, CursorStyle, DispatchPhase, HitboxBehavior, MouseButton, MouseMoveEvent,
    MouseUpEvent, canvas, div, px, rgb,
};
use std::time::Duration;

const BAR_MAX_WIDTH: f32 = 620.;
const BAR_PADDING: f32 = 8.;
const BAR_GAP: f32 = 6.;
const TRIGGER_HEIGHT: f32 = 3.;
const METRICS_WIDTH: f32 = 151.;

fn metrics_fit(available: f32, actions: f32, title_width: impl FnOnce() -> f32) -> bool {
    // There are two gaps between the name, the readout and the action group.
    let chrome = 2. * (BAR_PADDING + 1. + BAR_GAP) + actions;
    let remaining = available.min(BAR_MAX_WIDTH) - chrome - METRICS_WIDTH;
    remaining >= 180. || (remaining >= 28. && remaining >= title_width().ceil())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ToolbarButton {
    Pin,
    Release,
    Exit,
    Display,
    Actions,
}

impl ToolbarButton {
    const ORDER: [Self; 5] = [
        Self::Pin,
        Self::Release,
        Self::Exit,
        Self::Display,
        Self::Actions,
    ];

    fn adjacent(self, backwards: bool) -> Self {
        let count = Self::ORDER.len();
        let step = if backwards { count - 1 } else { 1 };
        Self::ORDER[(self as usize + step) % count]
    }
}

pub(super) struct ToolbarFocus {
    handles: [FocusHandle; ToolbarButton::ORDER.len()],
    pub(super) resume_remote: Option<control::ResumeControl>,
    pub(super) escape_pressed: bool,
}

impl ToolbarFocus {
    pub(super) fn new(cx: &App) -> Self {
        Self {
            handles: std::array::from_fn(|_| cx.focus_handle()),
            resume_remote: None,
            escape_pressed: false,
        }
    }

    pub(super) fn reset_return(&mut self) {
        self.resume_remote = None;
        self.escape_pressed = false;
    }

    pub(super) fn handle(&self, button: ToolbarButton) -> &FocusHandle {
        &self.handles[button as usize]
    }

    pub(super) fn focused(&self, window: &Window) -> Option<ToolbarButton> {
        ToolbarButton::ORDER
            .into_iter()
            .find(|&button| self.handle(button).is_focused(window))
    }
}

pub(super) struct ToolbarPosition {
    fraction: f32,
    grab_offset: Option<f32>,
    bounds: Bounds<Pixels>,
    handle_bounds: Bounds<Pixels>,
    pointer_in_trigger: bool,
    pub(super) metrics_fit: bool,
    track_left: f32,
    travel: f32,
}

impl Default for ToolbarPosition {
    fn default() -> Self {
        Self {
            fraction: 0.5,
            grab_offset: None,
            bounds: Bounds::default(),
            handle_bounds: Bounds::default(),
            pointer_in_trigger: false,
            metrics_fit: false,
            track_left: 0.,
            travel: 0.,
        }
    }
}

impl ToolbarPosition {
    pub(super) fn visible_controls_contain(&self, point: Point<Pixels>) -> bool {
        self.bounds.size.height > px(TRIGGER_HEIGHT) && self.bounds.contains(&point)
    }

    pub(super) fn drag_handle_hit(&self, point: Point<Pixels>, button: MouseButton) -> bool {
        button == MouseButton::Left
            && !self.handle_bounds.is_empty()
            && self.handle_bounds.contains(&point)
    }

    fn grab(&mut self, pointer: f32) {
        self.grab_offset = Some(pointer - f32::from(self.bounds.left()));
    }

    fn move_to(&mut self, pointer: f32) -> bool {
        let Some(offset) = self.grab_offset else {
            return false;
        };
        if self.travel <= 0. {
            return false;
        }
        let fraction = ((pointer - offset - self.track_left) / self.travel).clamp(0., 1.);
        std::mem::replace(&mut self.fraction, fraction) != fraction
    }

    pub(super) fn release(&mut self) {
        self.grab_offset = None;
    }

    pub(super) fn is_dragging(&self) -> bool {
        self.grab_offset.is_some()
    }
}

impl RdpView {
    pub(super) fn toolbar_navigation(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(button) = self.toolbar_focus.focused(window) else {
            return false;
        };
        let key = &event.keystroke;
        match key.key.as_str() {
            "tab" if !key.modifiers.modified() || key.modifiers == gpui::Modifiers::shift() => {
                self.toolbar_focus
                    .handle(button.adjacent(key.modifiers.shift))
                    .focus(window);
            }
            "escape" if !key.modifiers.modified() => {
                // Finish on key-up so a held Escape cannot repeat into the remote application.
                self.toolbar_focus.escape_pressed |= !event.is_held;
            }
            _ => return false,
        }
        window.prevent_default();
        cx.stop_propagation();
        true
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
            || self.toolbar_position.is_dragging()
        {
            return;
        }
        self.toolbar_task = Some(cx.spawn(async move |this, cx| {
            gpui::Timer::after(Duration::from_millis(1200)).await;
            let _ = this.update(cx, |this, cx| {
                if this.fullscreen
                    && !this.toolbar_pinned
                    && !this.toolbar_hovered
                    && this.menu.is_none()
                    && !this.toolbar_position.is_dragging()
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
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.fullscreen {
            return None;
        }
        let index = self.index;
        let view = cx.weak_entity();
        let title = self.title.clone();
        let controls = div()
            .max_w(px(BAR_MAX_WIDTH))
            .h(px(ui::PANE_HEADER_HEIGHT))
            .px(px(BAR_PADDING))
            .flex()
            .items_center()
            .gap(px(BAR_GAP))
            .bg(rgb(ui::colors().raised))
            .border_1()
            .border_color(rgb(ui::colors().border))
            .rounded_b(px(6.))
            .shadow_md()
            .on_children_prepainted(move |children, window, cx| {
                // Buttons keep their actual localized widths even when the name is clipped.
                if let [name, .., pin, _, _, _, more] = children.as_slice() {
                    let _ = view.update(cx, |this, cx| {
                        this.toolbar_position.handle_bounds =
                            if visible { *name } else { Bounds::default() };
                        let fits = metrics_fit(
                            this.layout_size.0,
                            (more.right() - pin.left()).into(),
                            || {
                                let run = window.text_style().to_run(this.title.len());
                                window
                                    .text_system()
                                    .layout_line(&this.title, px(12.), &[run], None)
                                    .width
                                    .into()
                            },
                        );
                        if std::mem::replace(&mut this.toolbar_position.metrics_fit, fits) != fits {
                            cx.notify();
                        }
                    });
                }
            })
            .id(("rdp-floating-controls", index))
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
            .child(
                div()
                    .id(("rdp-toolbar-handle", index))
                    .min_w(px(28.))
                    .max_w(px(260.))
                    .h_full()
                    .flex()
                    .items_center()
                    .tooltip(move |_, cx| {
                        cx.new(|_| {
                            ui::Tooltip(format!(
                                "{}\n{}",
                                title,
                                tr(i18n_key::RDP_MOVE_CONNECTION_BAR)
                            ))
                        })
                        .into()
                    })
                    .cursor(if self.toolbar_position.is_dragging() {
                        CursorStyle::ClosedHand
                    } else {
                        CursorStyle::OpenHand
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                            if this.pressed_buttons.is_empty() {
                                this.track_pointer_button(RdpMouseButton::Left, true);
                                this.show_fullscreen_bar(cx);
                                let position = &mut this.toolbar_position;
                                position.grab(f32::from(event.position.x));
                                cx.notify();
                            }
                            window.prevent_default();
                            cx.stop_propagation();
                        }),
                    )
                    .text_size(px(12.))
                    .child(div().truncate().child(self.title.clone())),
            )
            .when(self.toolbar_position.metrics_fit, |bar| {
                bar.child(
                    div()
                        .w(px(METRICS_WIDTH))
                        .flex_shrink_0()
                        .truncate()
                        .font_family(ui::MONOSPACE_FONT)
                        .text_size(px(11.))
                        .text_color(rgb(ui::colors().muted))
                        .child(format!(
                            "RTT {} · {} FPS",
                            self.live_metrics.rtt_label(),
                            self.live_metrics.fps_label()
                        )),
                )
            })
            .child(
                ui::icon_button(
                    ("rdp-toolbar-pin", index),
                    if self.toolbar_pinned {
                        ui::Icon::Unpin
                    } else {
                        ui::Icon::Pin
                    },
                    if self.toolbar_pinned {
                        i18n_key::RDP_UNPIN_CONNECTION_BAR
                    } else {
                        i18n_key::RDP_PIN_CONNECTION_BAR
                    },
                )
                .track_focus(self.toolbar_focus.handle(ToolbarButton::Pin))
                .when(self.toolbar_pinned, |d| d.bg(rgb(ui::colors().selected)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toolbar_pinned = !this.toolbar_pinned;
                    this.display_changed(cx);
                    this.hide_fullscreen_bar_later(cx);
                })),
            )
            .child(
                ui::icon_button(
                    ("rdp-toolbar-release", index),
                    ui::Icon::Key,
                    i18n_key::RDP_RELEASE_KEYBOARD_CONTROL,
                )
                .track_focus(self.toolbar_focus.handle(ToolbarButton::Release))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.release_control(cx);
                    this.focus.focus(window);
                })),
            )
            .child(
                ui::icon_button(
                    ("rdp-toolbar-exit", index),
                    ui::Icon::ExitFullscreen,
                    i18n_key::WORKSPACE_EXIT_FULLSCREEN,
                )
                .track_focus(self.toolbar_focus.handle(ToolbarButton::Exit))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.release_control(cx);
                    this.focus.focus(window);
                    window.toggle_fullscreen();
                    cx.emit(PaneEvent::Activity);
                    cx.notify();
                })),
            )
            .child(self.render_display_button(cx))
            .child(
                self.render_menu_button(cx)
                    .track_focus(self.toolbar_focus.handle(ToolbarButton::Actions)),
            );
        // The hidden strip keeps the same width and position as the visible bar.
        let bar = div()
            .id(("rdp-fullscreen-bar", index))
            .min_w_0()
            .when(visible, |bar| bar.occlude())
            .when(!visible, |strip| {
                strip.h(px(TRIGGER_HEIGHT)).overflow_hidden()
            })
            .child(controls.when(!visible, |controls| controls.invisible()))
            .when(visible, |bar| bar.child(self.toolbar_drag_listener(cx)))
            .when(!visible, |bar| bar.child(self.toolbar_trigger(cx)));
        let view = cx.weak_entity();
        let spacer = |weight| {
            let mut spacer = div().w_0();
            spacer.style().flex_grow = Some(weight);
            spacer
        };
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .flex()
                .on_children_prepainted(move |children, _, cx| {
                    if let [leading, bar, trailing] = children.as_slice() {
                        let _ = view.update(cx, |this, _| {
                            let position = &mut this.toolbar_position;
                            position.bounds = *bar;
                            position.track_left = f32::from(leading.left());
                            position.travel = f32::from(leading.size.width + trailing.size.width);
                        });
                    }
                })
                .child(spacer(self.toolbar_position.fraction))
                .child(bar)
                .child(spacer(1. - self.toolbar_position.fraction))
                .into_any_element(),
        )
    }

    fn toolbar_trigger(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let view = cx.weak_entity();
        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal).id,
            move |_, trigger, window, _| {
                let moving = view.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    let Some(view) = moving.upgrade() else { return };
                    let inside = trigger.is_hovered(window);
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
                window.on_mouse_event(move |_: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        // The desktop may have captured every preceding drag move.
                        let inside = trigger.is_hovered(window);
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
                    if !view.read(cx).toolbar_position.is_dragging() {
                        return;
                    }
                    view.update(cx, |this, cx| {
                        if event.pressed_button != Some(MouseButton::Left) {
                            this.finish_toolbar_drag(event.position, cx);
                        } else {
                            let position = &mut this.toolbar_position;
                            if position.move_to(f32::from(event.position.x)) {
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
                    if !view.read(cx).toolbar_position.is_dragging() {
                        return;
                    }
                    view.update(cx, |this, cx| {
                        let position = &mut this.toolbar_position;
                        position.move_to(f32::from(event.position.x));
                        this.finish_toolbar_drag(event.position, cx);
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
        self.cancel_toolbar_drag();
        self.toolbar_hovered = self.toolbar_position.bounds.contains(&pointer);
        self.hide_fullscreen_bar_later(cx);
        cx.notify();
    }

    pub(super) fn cancel_toolbar_drag(&mut self) {
        if self.toolbar_position.is_dragging() {
            self.toolbar_position.release();
            self.track_pointer_button(RdpMouseButton::Left, false);
            if !self.physical_modifiers.modified()
                && self.physical_buttons.is_empty()
                && self.preedit.is_empty()
            {
                self.release_gesture.reset();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The GPUI test window provides no native Windows input hook.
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
        let order = [Pin, Release, Exit, Display, Actions, Pin];
        for [from, to] in order.array_windows() {
            assert_eq!(from.adjacent(false), *to);
            assert_eq!(to.adjacent(true), *from);
        }
    }

    #[test]
    fn metrics_yield_to_the_name_and_localized_actions() {
        assert!(metrics_fit(480., 215., || 42.));
        assert!(!metrics_fit(480., 215., || 220.));
        assert!(metrics_fit(620., 215., || panic!(
            "room for the name at any length"
        )));
        assert!(!metrics_fit(540., 230., || 180.));
        assert!(!metrics_fit(320., 215., || panic!("no room for metrics")));
    }

    #[test]
    fn dragging_from_the_name_in_the_letterbox_keeps_keyboard_ownership() {
        assert!(!ToolbarPosition::default().drag_handle_hit(Point::default(), MouseButton::Left));
        let bar = ToolbarPosition {
            handle_bounds: Bounds::from_corners(
                gpui::point(px(150.), px(0.)),
                gpui::point(px(320.), px(36.)),
            ),
            ..Default::default()
        };
        let hit = gpui::point(px(180.), px(12.));
        assert!(bar.drag_handle_hit(hit, MouseButton::Left));
        assert!(!bar.drag_handle_hit(hit, MouseButton::Right));
        assert!(!bar.drag_handle_hit(gpui::point(px(350.), px(12.)), MouseButton::Left));
    }

    #[test]
    fn fullscreen_toolbar_tracks_the_grab_point_and_clamps_to_either_edge() {
        let mut position = ToolbarPosition::default();
        // The pane starts at 100, with 600 pixels of horizontal travel.
        assert_eq!(position.fraction, 0.5);
        position.bounds.origin.x = px(400.);
        position.track_left = 100.;
        position.travel = 600.;
        position.grab(427.);
        assert!(!position.move_to(427.));
        assert!(position.move_to(577.));
        assert_eq!(position.fraction, 0.75);
        assert!(position.move_to(-30.));
        assert_eq!(position.fraction, 0.);
        assert!(position.move_to(980.));
        assert_eq!(position.fraction, 1.);
        position.travel = 0.;
        assert!(!position.move_to(980.));
        position.release();
        position.travel = 800.;
        assert!(!position.move_to(300.));
        assert_eq!(position.fraction, 1.);
    }
}
