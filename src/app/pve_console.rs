mod input;

use super::{interaction::WindowState, pane::PaneEvent, rdp_view::retire_images, ui};
use gpui::{
    App, Bounds, Context, EventEmitter, FocusHandle, Focusable, KeyDownEvent, KeyUpEvent,
    Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    RenderImage, ScrollEvent, Subscription, Task, Window, canvas, div, point, prelude::*, px, rgb,
    size,
};
use rustterm::{
    i18n::tr,
    pve::{
        PveClient, Vm,
        console::{Console, Display, Frame, Input},
    },
};
use std::{collections::BTreeMap, sync::Arc};

pub struct PveConsoleView {
    index: usize,
    pub(in crate::app) split: bool,
    vm: Vm,
    client: Arc<PveClient>,
    state: WindowState,
    session: Console,
    display: Display,
    focus: FocusHandle,
    visible: bool,
    locked: bool,
    image: Option<Arc<RenderImage>>,
    pending_image: bool,
    area: Option<Bounds<Pixels>>,
    keys: BTreeMap<String, u32>,
    physical_modifiers: Modifiers,
    modifiers: Modifiers,
    buttons: u8,
    pointer: (u16, u16),
    scroll: (f32, f32),
    _subscriptions: Vec<Subscription>,
    watcher: Option<Task<()>>,
}

impl EventEmitter<PaneEvent> for PveConsoleView {}
impl Focusable for PveConsoleView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl PveConsoleView {
    pub fn new(
        index: usize,
        client: Arc<PveClient>,
        vm: Vm,
        state: WindowState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (session, mut frames) = Console::open(client.clone(), vm.clone());
        let display = frames.borrow_and_update().clone();
        let focus = cx.focus_handle();
        let locked = state.is_locked();
        let watcher = cx.spawn(async move |this, cx| {
            while frames.changed().await.is_ok() {
                let display = frames.borrow_and_update().clone();
                if this
                    .update(cx, |this: &mut Self, cx| {
                        let status_changed = !matches!(
                            (&this.display, &display),
                            (Display::Frame(_), Display::Frame(_))
                        );
                        this.display = display;
                        this.pending_image = true;
                        if status_changed {
                            cx.emit(PaneEvent::Activity);
                        }
                        if this.visible || status_changed {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        if locked {
            session.send(Input::Visible(false));
        }
        let mut view = Self {
            index,
            split: false,
            client,
            vm,
            state,
            session,
            display,
            focus,
            locked,
            visible: true,
            image: None,
            pending_image: true,
            area: None,
            keys: BTreeMap::new(),
            physical_modifiers: Modifiers::none(),
            modifiers: Modifiers::default(),
            buttons: 0,
            pointer: (0, 0),
            scroll: (0., 0.),
            _subscriptions: Vec::new(),
            watcher: Some(watcher),
        };
        view.bind_window(window, cx);
        view
    }

    fn bind_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._subscriptions = vec![
            cx.on_focus(&self.focus, window, |this, _, cx| {
                cx.emit(PaneEvent::Focused(this.index))
            }),
            cx.on_blur(&self.focus, window, |this: &mut Self, _, _| this.release()),
            cx.observe_window_activation(window, |this: &mut Self, window, _| {
                if !window.is_window_active() {
                    this.release();
                }
            }),
            cx.on_release_in(window, |this: &mut Self, window, _| {
                this.session.close();
                retire_images(window, this.image.take().into_iter().collect());
            }),
        ];
    }

    pub(in crate::app) fn leave_window(&mut self, window: &mut Window) {
        self.release();
        retire_images(window, self.image.take().into_iter().collect());
        self.pending_image = true;
        self.area = None;
    }

    pub(in crate::app) fn rehost(
        &mut self,
        state: &WindowState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state = state.clone();
        self.bind_window(window, cx);
        cx.notify();
    }

    pub fn matches_target(&self, client: &Arc<PveClient>, vm_id: u32) -> bool {
        Arc::ptr_eq(&self.client, client) && self.vm.id == vm_id
    }
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }
    pub fn is_running(&self) -> bool {
        matches!(self.display, Display::Connecting | Display::Frame(_))
    }
    pub fn status_text(&self) -> String {
        match &self.display {
            Display::Connecting => tr("pve-console-connecting").into(),
            Display::Frame(_) => tr("pve-console-connected").into(),
            Display::Closed => tr("pve-console-closed").into(),
            Display::Failed(error) => error.clone(),
        }
    }
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.release();
        self.session.close();
        self.watcher.take();
        self.display = Display::Closed;
        self.pending_image = true;
        cx.notify();
    }
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        self.visibility_changed(cx);
    }
    pub fn set_locked(&mut self, locked: bool, cx: &mut Context<Self>) {
        if self.locked == locked {
            return;
        }
        self.locked = locked;
        self.visibility_changed(cx);
    }
    fn visibility_changed(&mut self, cx: &mut Context<Self>) {
        let active = self.visible && !self.locked;
        if !active {
            self.release();
        }
        self.session.send(Input::Visible(active));
        cx.notify();
    }
    fn interactive(&self) -> bool {
        self.visible
            && !self.locked
            && self.state.content_visible()
            && !self.state.prompts.is_busy()
            && matches!(self.display, Display::Frame(_))
    }
    fn accepts_keyboard(&self, window: &Window) -> bool {
        // Windows reports a modifier snapshot before GPUI activates the window.
        window.is_window_active() && self.focus.is_focused(window) && self.interactive()
    }
    fn release(&mut self) {
        for symbol in std::mem::take(&mut self.keys).into_values() {
            self.session.send(Input::Key(symbol, false));
        }
        self.physical_modifiers = Modifiers::none();
        self.sync_modifiers(Modifiers::none());
        if self.buttons != 0 {
            self.buttons = 0;
            self.session
                .send(Input::Pointer(self.pointer.0, self.pointer.1, 0));
        }
        self.scroll = (0., 0.);
    }
    fn sync_modifiers(&mut self, next: Modifiers) {
        let old = std::mem::replace(&mut self.modifiers, next);
        for (before, after, symbol) in [
            (old.control, next.control, 0xffe3),
            (old.alt, next.alt, 0xffe9),
            (old.shift, next.shift, 0xffe1),
            (old.platform, next.platform, 0xffeb),
        ] {
            if before != after {
                self.session.send(Input::Key(symbol, after));
            }
        }
    }
    fn key(&mut self, key: &Keystroke, down: bool, window: &Window) {
        if !self.accepts_keyboard(window) {
            return;
        }
        self.state.note_input();
        self.physical_modifiers = key.modifiers;
        let symbol = if down {
            let (modifiers, symbol) = input::press(key);
            self.sync_modifiers(modifiers);
            if let Some(sym) = symbol {
                self.keys.insert(key.key.clone(), sym);
            }
            symbol
        } else {
            self.sync_modifiers(self.modifiers & key.modifiers);
            self.keys.remove(&key.key)
        };
        if let Some(symbol) = symbol {
            self.session.send(Input::Key(symbol, down));
        }
    }
    fn secure_attention(&mut self, window: &Window) {
        if !self.accepts_keyboard(window) {
            return;
        }
        self.state.note_input();
        let held = self.modifiers;
        self.sync_modifiers(Modifiers {
            control: true,
            alt: true,
            ..held
        });
        self.session.send(Input::Key(0xffff, true));
        self.session.send(Input::Key(0xffff, false));
        self.sync_modifiers(held);
    }
    fn coordinates(&self, point: Point<Pixels>, clamp: bool) -> Option<(u16, u16)> {
        let area = self.area?;
        let Display::Frame(frame) = &self.display else {
            return None;
        };
        input::position(
            (
                area.origin.x.into(),
                area.origin.y.into(),
                area.size.width.into(),
                area.size.height.into(),
            ),
            (frame.width, frame.height),
            (point.x.into(), point.y.into()),
            clamp,
        )
    }
    fn mouse(&mut self, point: Point<Pixels>, button: Option<(u8, bool)>) {
        if !self.interactive() {
            return;
        }
        let Some((x, y)) = self.coordinates(point, self.buttons != 0) else {
            return;
        };
        self.state.note_input();
        self.pointer = (x, y);
        if let Some((mask, down)) = button {
            if down {
                self.buttons |= mask;
            } else {
                self.buttons &= !mask;
            }
            self.session.send(Input::Pointer(x, y, self.buttons));
        } else {
            self.session.motion(x, y, self.buttons);
        }
    }
    fn wheel(&mut self, event: &ScrollEvent) {
        if !self.interactive() {
            return;
        }
        let Some((x, y)) = self.coordinates(event.position, false) else {
            return;
        };
        self.state.note_input();
        self.pointer = (x, y);
        let delta = event.delta.pixel_delta(px(32.));
        self.scroll.0 += f32::from(delta.x) / 32.;
        self.scroll.1 += f32::from(delta.y) / 32.;
        for (axis, positive, negative) in
            [(&mut self.scroll.1, 8, 16), (&mut self.scroll.0, 32, 64)]
        {
            let steps = axis.trunc().clamp(-16., 16.) as i32;
            *axis = axis.fract();
            for _ in 0..steps.unsigned_abs() {
                self.session.send(Input::Pointer(
                    x,
                    y,
                    self.buttons | if steps > 0 { positive } else { negative },
                ));
                self.session.send(Input::Pointer(x, y, self.buttons));
            }
        }
    }
    fn load_image(frame: &Frame) -> Option<Arc<RenderImage>> {
        let buffer = image::RgbaImage::from_raw(
            frame.width.into(),
            frame.height.into(),
            frame.bgra.clone(),
        )?;
        Some(Arc::new(RenderImage::new([image::Frame::new(buffer)])))
    }
}

impl Render for PveConsoleView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut root = div()
            .size_full()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .bg(rgb(ui::colors().bg))
            .text_color(rgb(ui::colors().text));
        if self.locked || self.state.is_locked() {
            return root;
        }
        let unavailable = (!self.interactive()).then_some(match self.display {
            Display::Connecting => "pve-console-connecting",
            Display::Closed | Display::Failed(_) => "pve-console-closed",
            Display::Frame(_) => "common-finish-the-current-dialog-first",
        });
        let name = self.vm.label_with_id();
        let bar = div()
            .when(self.split, |d| {
                d.child(super::workspace::pane_grip(self.index))
            })
            .w_full()
            .flex()
            .items_center()
            .px_3()
            .py_1()
            .gap_2()
            .bg(rgb(ui::colors().surface))
            .border_b_1()
            .border_color(rgb(ui::colors().border))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .line_clamp(1)
                    .text_ellipsis()
                    .text_sm()
                    .id("pve-console-name")
                    .tooltip(ui::hint(name.clone()))
                    .child(name),
            )
            .child(
                ui::text_button_with_reason(
                    "pve-console-sas",
                    "pve-console-secure-attention",
                    ui::ButtonStyle::Neutral,
                    unavailable,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.focus.focus(window, cx);
                    this.secure_attention(window);
                })),
            )
            .child(
                ui::text_button(
                    "pve-console-fullscreen",
                    if window.is_fullscreen() {
                        "pve-console-exit-fullscreen"
                    } else {
                        "pve-console-fullscreen"
                    },
                    ui::ButtonStyle::Neutral,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    window.toggle_fullscreen();
                    this.focus.focus(window, cx);
                })),
            );
        root = root.child(bar);
        if self.pending_image {
            retire_images(window, self.image.take().into_iter().collect());
            self.image = match &self.display {
                Display::Frame(frame) => Self::load_image(frame),
                _ => None,
            };
            self.pending_image = false;
        }
        let Display::Frame(frame) = &self.display else {
            let status = self.status_text();
            let failed = matches!(self.display, Display::Failed(_));
            return root.child(
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .text_sm()
                    .child(status.clone())
                    .when(failed, |el| el.child(ui::copy_error_button(status))),
            );
        };
        let desktop = (frame.width, frame.height);
        let image = self.image.clone();
        let entity = cx.entity();
        let mut viewport = div()
            .id("pve-console-screen")
            .flex_1()
            .min_h_0()
            .w_full()
            .bg(rgb(0))
            .on_mouse_move(
                cx.listener(|this, event: &MouseMoveEvent, _, _| this.mouse(event.position, None)),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                this.wheel(event);
                cx.stop_propagation();
            }));
        for (button, mask) in [
            (MouseButton::Left, 1),
            (MouseButton::Middle, 2),
            (MouseButton::Right, 4),
        ] {
            viewport = viewport
                .on_mouse_down(
                    button,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        this.focus.focus(window, cx);
                        this.mouse(event.position, Some((mask, true)));
                        cx.stop_propagation();
                    }),
                )
                .on_mouse_up(
                    button,
                    cx.listener(move |this, event: &MouseUpEvent, _, cx| {
                        this.mouse(event.position, Some((mask, false)));
                        cx.stop_propagation();
                    }),
                )
                .on_mouse_up_out(
                    button,
                    cx.listener(move |this, event: &MouseUpEvent, _, _| {
                        if this.buttons & mask != 0 {
                            this.mouse(event.position, Some((mask, false)));
                        }
                    }),
                );
        }
        root.on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            this.key(&event.keystroke, true, window);
            cx.stop_propagation();
        }))
        .on_key_up(cx.listener(|this, event: &KeyUpEvent, window, cx| {
            this.key(&event.keystroke, false, window);
            cx.stop_propagation();
        }))
        .on_modifiers_changed(cx.listener(
            |this, event: &gpui::ModifiersChangedEvent, window, _| {
                if this.accepts_keyboard(window) {
                    let previous = std::mem::replace(&mut this.physical_modifiers, event.modifiers);
                    this.sync_modifiers(input::changed_modifiers(
                        previous,
                        event.modifiers,
                        this.modifiers,
                    ));
                }
            },
        ))
        .child(
            viewport.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, cx| {
                        let (x, y, w, h) = input::fit(
                            (bounds.size.width.into(), bounds.size.height.into()),
                            desktop,
                        );
                        let area =
                            Bounds::new(bounds.origin + point(px(x), px(y)), size(px(w), px(h)));
                        entity.update(cx, |this, _| this.area = Some(area));
                        if let Some(image) = image {
                            let _ =
                                window.paint_image(area, area, Default::default(), image, 0, false);
                        }
                    },
                )
                .size_full(),
            ),
        )
    }
}
