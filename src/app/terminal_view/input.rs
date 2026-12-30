use super::{PADDING, SessionTool, TerminalView, context_menu::Action};
use crate::app::{
    pane::{PaneCommand, PaneEvent},
    text_input::alt_gr_text,
};
use gpui::{
    Bounds, Context, DispatchPhase, KeyDownEvent, Modifiers, MouseButton, MouseMoveEvent,
    MouseUpEvent, PinchEvent, Pixels, Point, ScrollDelta, ScrollEvent, TouchPhase, Window, px,
};
use rustterm::{
    session::{Command, SessionState},
    terminal::{SelectionKind, SelectionPoint, SelectionPointer},
};

pub(super) fn local_selection_kind(
    clicks: usize,
    modifiers: Modifiers,
    mouse_reporting: bool,
    archived: bool,
) -> Option<SelectionKind> {
    let enclosed = modifiers.alt && !modifiers.control && !modifiers.platform;
    // Reserve the first click too: a double-click must never send half a gesture
    // to an application that enabled terminal mouse reporting.
    if mouse_reporting && !modifiers.shift && !archived && !enclosed {
        return None;
    }
    Some(match clicks {
        2 if enclosed => SelectionKind::Enclosed,
        2 => SelectionKind::Word,
        3.. => SelectionKind::Line,
        _ => SelectionKind::Character,
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Motion {
    Scroll(f64),
    Selection(SelectionPointer),
}

#[derive(Default)]
pub(super) struct FrameMotion {
    pending: Option<Motion>,
    scheduled: bool,
}

impl FrameMotion {
    pub(super) fn has_pending_scroll(&self) -> bool {
        matches!(self.pending, Some(Motion::Scroll(_)))
    }

    pub(super) fn discard(&mut self) {
        self.pending = None;
    }

    fn push(&mut self, next: Motion) -> Option<Motion> {
        match (self.pending, next) {
            (Some(Motion::Scroll(previous)), Motion::Scroll(delta))
                if previous.signum() == delta.signum() =>
            {
                self.pending = Some(Motion::Scroll(previous + delta));
                None
            }
            (Some(Motion::Selection(_)), Motion::Selection(_)) => {
                self.pending = Some(next);
                None
            }
            _ => self.pending.replace(next),
        }
    }
}

pub(super) struct SelectionDrag {
    origin: SelectionPoint,
    pointer_origin: Point<Pixels>,
    pub(super) pointer: Point<Pixels>,
    click: SelectionFinish,
    last_update: Option<(SelectionPoint, u64)>,
    pub(super) scroll: DragScroll,
}

impl SelectionDrag {
    fn new(
        origin: SelectionPoint,
        position: Point<Pixels>,
        kind: SelectionKind,
        intent: SelectionIntent,
    ) -> Self {
        Self {
            origin,
            pointer_origin: position,
            pointer: position,
            click: match (intent, kind) {
                (SelectionIntent::Preserve, _) => SelectionFinish::Keep,
                (SelectionIntent::New, SelectionKind::Character) => SelectionFinish::Anchor,
                _ => SelectionFinish::Copy,
            },
            last_update: None,
            scroll: DragScroll::default(),
        }
    }

    pub(super) fn scroll_distance(
        &self,
        pointer: Point<Pixels>,
        bounds: Bounds<Pixels>,
        line_height: Pixels,
    ) -> f32 {
        // Start within two rows of the edge: maximized windows cannot rely on
        // reaching a position outside the screen. Reserve the middle half of
        // even a small pane for selection without scrolling.
        let band = (f32::from(line_height).max(1.) * 2.)
            .min(f32::from(bounds.size.height) / 4.)
            .max(1.);
        let movement = f32::from(pointer.y - self.pointer_origin.y);
        if movement < -2. && pointer.y < bounds.top() + px(band) {
            f32::from(bounds.top() + px(band) - pointer.y) / band * 6.
        } else if movement > 2. && pointer.y > bounds.bottom() - px(band) {
            f32::from(bounds.bottom() - px(band) - pointer.y) / band * 6.
        } else {
            0.
        }
    }

    fn update(&mut self, motion: SelectionMotion, point: SelectionPoint, version: u64) -> bool {
        // A word or line is already selected on press. Only a real drag or
        // explicit scroll may extend it, even if output moves under the pointer.
        if self.last_update.is_none()
            && motion != SelectionMotion::Scroll
            && ((point == self.origin && self.click != SelectionFinish::Keep)
                || (self.pointer - self.pointer_origin).magnitude() <= 2.)
        {
            return false;
        }
        let update = (point, version);
        // Scroll needs the same cell in the new viewport. Release retries
        // the final extent even when the previous move hit a full queue.
        if motion == SelectionMotion::Move && self.last_update == Some(update) {
            return false;
        }
        self.last_update = Some(update);
        true
    }

    fn finish(&self) -> SelectionFinish {
        if self.last_update.is_some() {
            SelectionFinish::Copy
        } else {
            self.click
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SelectionMotion {
    Move,
    Release,
    Scroll,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectionFinish {
    Keep,
    Anchor,
    Copy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SelectionIntent {
    New,
    Extend,
    Preserve,
}

pub(super) fn selection_intent(
    focused: bool,
    selected: bool,
    clicks: usize,
    modifiers: Modifiers,
    mouse_reporting: bool,
) -> SelectionIntent {
    if clicks == 1 && !modifiers.control && !modifiers.alt && !modifiers.platform {
        if modifiers.shift {
            // In a mouse-reporting app, Shift already means "select locally".
            return if mouse_reporting {
                SelectionIntent::New
            } else {
                SelectionIntent::Extend
            };
        }
        if !focused && selected {
            return SelectionIntent::Preserve;
        }
    }
    SelectionIntent::New
}

fn selection_pointer(x: f32, y: f32, cell_width: f32, line_height: f32) -> SelectionPointer {
    SelectionPointer {
        column: x / cell_width.max(1.),
        row: y / line_height.max(1.),
    }
}

#[derive(Default)]
pub(super) struct DragScroll {
    last: Option<std::time::Instant>,
    direction: i32,
    remainder: f32,
}

impl DragScroll {
    /// Distance beyond the viewport in line heights; positive scrolls upward.
    pub(super) fn step(&mut self, distance: f32, now: std::time::Instant) -> i32 {
        let direction = if distance > 0. {
            1
        } else if distance < 0. {
            -1
        } else {
            0
        };
        let previous = self.last.replace(now);
        if direction == 0 || direction != self.direction {
            self.direction = direction;
            self.remainder = 0.;
            return 0;
        }
        let Some(previous) = previous else {
            return 0;
        };
        // Fractional lines make speed independent of frame rate. Limit catch-up
        // after a stalled frame so a short drag cannot skip a screenful.
        let seconds = now
            .saturating_duration_since(previous)
            .as_secs_f32()
            .min(0.1);
        let speed = (4. + 2. * distance * distance).min(120.);
        self.remainder += seconds * speed;
        let lines = self.remainder.floor() as i32;
        self.remainder -= lines as f32;
        direction * lines
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum WheelTarget {
    History,
    Selection,
    Mouse,
    Alternate,
    Font,
}

#[derive(Default)]
pub(super) enum WheelState {
    #[default]
    Idle,
    Scroll {
        target: WheelTarget,
        remainder: Point<f32>,
    },
    Pinch {
        initial: f32,
        scale: f32,
    },
}

impl WheelState {
    fn pinch(&mut self, event: &PinchEvent, font_size: f32) -> f32 {
        if event.phase == TouchPhase::Started {
            *self = Self::Pinch {
                initial: font_size,
                scale: 1.,
            };
        }
        let Self::Pinch { initial, scale } = self else {
            return font_size;
        };
        // GPUI's Windows backend sends scale ratios. Wayland and X11 send
        // differences between successive scales relative to the gesture start.
        if cfg!(target_os = "linux") {
            *scale += event.delta;
        } else {
            *scale *= 1. + event.delta;
        }
        let size = if event.phase == TouchPhase::Cancelled {
            *initial
        } else {
            // Match Ctrl+wheel's whole-point steps from the configured size.
            let steps = (*initial * (*scale - 1.)).round();
            (*initial + steps).clamp(8., 40.)
        };
        if matches!(event.phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            *self = Self::Idle;
        }
        size
    }

    fn zoom(&mut self, delta: ScrollDelta, font_size: f32) -> f32 {
        // Keep touchpad sensitivity independent of the current font metrics.
        // A mouse wheel event can contain several lines; change one point at
        // a time instead of multiplying by the system's scroll-line setting.
        let steps = self.steps(
            delta,
            Point {
                x: px(40.),
                y: px(40.),
            },
            WheelTarget::Font,
        );
        (font_size + steps.y.signum() as f32).clamp(8., 40.)
    }

    fn steps(
        &mut self,
        delta: ScrollDelta,
        cell: Point<Pixels>,
        target: WheelTarget,
    ) -> Point<i32> {
        let mut remainder = match *self {
            Self::Scroll {
                target: previous,
                remainder,
            } if previous == target => remainder,
            _ => Point::default(),
        };
        let delta = match delta {
            ScrollDelta::Lines(delta) => delta,
            ScrollDelta::Pixels(delta) => Point {
                x: f32::from(delta.x) / f32::from(cell.x),
                y: f32::from(delta.y) / f32::from(cell.y),
            },
        };
        let take = |remainder: &mut f32, delta: f32| {
            // A partial step must not eat the first step in the opposite direction.
            if *remainder * delta < 0. {
                *remainder = 0.;
            }
            let total = (*remainder + delta).clamp(-100., 100.);
            let steps = total.trunc() as i32;
            *remainder = total - steps as f32;
            steps
        };
        let steps = Point {
            x: if target == WheelTarget::Mouse {
                take(&mut remainder.x, delta.x)
            } else {
                // Local history has no horizontal axis.
                0
            },
            y: take(&mut remainder.y, delta.y),
        };
        *self = Self::Scroll { target, remainder };
        steps
    }
}

impl TerminalView {
    pub(super) fn set_font_size(&mut self, size: f32) {
        // An explicit zoom starts a new gesture, even if the size is already at its limit.
        self.wheel = WheelState::default();
        self.font_size = size;
    }

    fn zoom_shortcut(
        &mut self,
        key: &gpui::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mods = key.modifiers;
        if !mods.control || mods.alt || mods.platform {
            return false;
        }
        self.set_font_size(match key.key.as_str() {
            "+" | "=" | "add" => (self.font_size + 1.).min(40.),
            "-" | "subtract" => (self.font_size - 1.).max(8.),
            "0" => self.settings.font_size,
            _ => return false,
        });
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
        true
    }

    fn is_find_shortcut(&self, key: &gpui::Keystroke) -> bool {
        crate::app::interaction::shortcut_action(&self.settings.shortcuts, key)
            == Some(rustterm::config::ShortcutAction::Search)
    }

    pub(super) fn context_shortcut(&self, key: &gpui::Keystroke) -> Option<Action> {
        if self.is_find_shortcut(key) {
            return Some(Action::Find);
        }
        let mods = key.modifiers;
        if mods.alt || mods.platform {
            return None;
        }
        match (mods.control, mods.shift, key.key.as_str()) {
            (true, true, "c" | "C") | (true, false, "insert") => Some(Action::Copy),
            (true, true, "v" | "V") | (false, true, "insert") => Some(Action::Paste),
            (true, true, "a" | "A") => Some(Action::SelectAll),
            (false, true, "end") if self.snapshot.as_ref().is_some_and(|s| !s.alternate_screen) => {
                Some(Action::Bottom)
            }
            _ => None,
        }
    }

    fn history_page(&self, key: &str) -> Option<Command> {
        let snapshot = self.snapshot.as_ref().filter(|s| !s.alternate_screen)?;
        let page = i32::from(snapshot.rows.saturating_sub(1).max(1));
        match key {
            "pageup" | "page-up" => Some(Command::Scroll(page)),
            "pagedown" | "page-down" => Some(Command::Scroll(-page)),
            _ => None,
        }
    }

    fn history_scroll(&self, key: &gpui::Keystroke) -> Option<Command> {
        let snapshot = self.snapshot.as_ref().filter(|s| !s.alternate_screen)?;
        if !key.modifiers.shift && !snapshot.is_read_only {
            return None;
        }
        match key.key.as_str() {
            "up" if snapshot.is_read_only => Some(Command::Scroll(1)),
            "down" if snapshot.is_read_only => Some(Command::Scroll(-1)),
            "home" => Some(Command::ScrollTo(usize::MAX)),
            "end" => Some(Command::ScrollToBottom),
            key => self.history_page(key),
        }
    }

    pub(super) fn search_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.search_origin.is_none()
            || self.menu.is_some()
            || !self.visible
            || !self.window_state.visibility.is_visible()
            || !window.is_window_active()
            || self.chrome_blocked(cx)
        {
            return;
        }
        if self.is_find_shortcut(&event.keystroke) {
            if self.window_state.shortcuts.consume(event, window, cx) {
                self.open_search(window, cx);
            }
            return;
        }
        if let Some(command @ PaneCommand::NewTab) = PaneCommand::from_key(&event.keystroke) {
            self.dispatch_pane_command(command, event, window, cx);
            return;
        }
        let key = &event.keystroke;
        if self.zoom_shortcut(key, window, cx) {
            return;
        }
        let modifiers = key.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        let input_focused = self.search_input.read(cx).focus_handle().is_focused(window);
        match key.key.as_str() {
            "escape" if !modifiers.shift => {
                self.finish_search(Some(window), cx);
                self.focus.focus(window, cx);
                cx.notify();
            }
            "f3" => self.next_match(modifiers.shift, cx),
            "up" | "down" if input_focused && !modifiers.shift => {
                self.next_match(key.key == "up", cx);
            }
            "enter" | "return" if input_focused => {
                // A held Enter may have started in the editor's Paste menu.
                if !event.is_held || self.search_enter_pressed {
                    self.search_enter_pressed = true;
                    self.next_match(modifiers.shift, cx);
                }
            }
            key if input_focused && key != "tab" => {
                // Paging moves the viewport. Editing the query or moving its
                // caret takes precedence over a pending terminal selection.
                let Some(page) = self.history_page(key) else {
                    self.search_seed = super::search::Seed::Idle;
                    return;
                };
                self.send(page, cx);
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn deliver_motion(&mut self, motion: Motion, cx: &mut Context<Self>) -> bool {
        let command = match motion {
            Motion::Scroll(delta) => Command::ScrollFractional(delta),
            Motion::Selection(pointer) => Command::DragSelection(pointer),
        };
        self.send_input(command, cx)
    }

    pub(super) fn flush_motion(&mut self, cx: &mut Context<Self>) -> bool {
        self.frame_motion
            .pending
            .take()
            .is_none_or(|motion| self.deliver_motion(motion, cx))
    }

    fn stage_motion(&mut self, motion: Motion, cx: &mut Context<Self>) {
        if let Some(prior) = self.frame_motion.push(motion) {
            self.deliver_motion(prior, cx);
        }
    }

    fn schedule_motion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.frame_motion.scheduled {
            self.frame_motion.scheduled = true;
            cx.on_next_frame(window, |this, _, cx| {
                this.frame_motion.scheduled = false;
                this.flush_motion(cx);
            });
            cx.notify();
        }
    }

    pub(super) fn release_input(&mut self) {
        if let Some(menu) = &mut self.menu {
            menu.pressed = None;
        }
        if let Some(preview) = &mut self.paste_preview {
            preview.interrupt_actions();
        }
        self.pending_paste.take();
        self.frame_motion.discard();
        self.link_press = None;
        self.link_pointer = None;
        self.wheel = WheelState::default();
        self.preedit = Default::default();
        self.selection_drag = None;
        let buttons = std::mem::take(&mut self.mouse_buttons);
        let Some(run) = self.runs.get(self.viewed_run) else {
            return;
        };
        for (button, pressed) in (0..).zip(buttons) {
            if !pressed {
                continue;
            }
            let _ = run.send(Command::Mouse {
                button,
                column: self.last_mouse.0,
                row: self.last_mouse.1,
                pressed: false,
                motion: false,
                shift: false,
                alt: false,
                ctrl: false,
            });
        }
    }

    fn dispatch_pane_command(
        &self,
        command: PaneCommand,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(action) = command.key_event(event, self.index, &self.window_state, cx) {
            cx.emit(action);
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.visible
            || !window.is_window_active()
            || !self.focus.is_focused(window)
            || self.window_state.prompts.is_busy()
            || self.window_state.prompts.is_blocked()
        {
            return;
        }
        if self.composing() || self.paste_preview.is_some() {
            return;
        }
        if let Some(action) = self.context_shortcut(&event.keystroke) {
            if self.window_state.shortcuts.consume(event, window, cx) {
                self.run_terminal_action(action, None, window, cx);
            }
            return;
        }
        let key = &event.keystroke;
        let mods = key.modifiers;
        if mods.platform {
            return;
        }
        if let Some(text) = alt_gr_text(key) {
            // Let the platform compose AltGr dead keys and send only the final text.
            if event.prefer_character_input {
                return;
            }
            self.commit_text(text, window, cx);
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        if let Some(text) = meta_input(key) {
            self.send(Command::MetaText(text.to_owned()), cx);
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        if !mods.control
            && !mods.alt
            && ((mods.shift && key.key == "f10") || (!mods.shift && key.key == "menu"))
        {
            self.open_keyboard_context_menu(window, cx);
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        if !mods.control
            && !mods.alt
            && let Some(command) = self.history_scroll(key)
        {
            self.scroll_viewport(command, cx);
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        if let Some(command) = PaneCommand::from_key(key) {
            self.dispatch_pane_command(command, event, window, cx);
            return;
        }
        if mods.control && mods.shift && !mods.alt {
            match key.key.to_ascii_lowercase().as_str() {
                "up" | "down"
                    if !self.show_final_alternate
                        && self.snapshot.as_ref().is_some_and(|snapshot| {
                            !snapshot.alternate_screen && !snapshot.shell.commands.is_empty()
                        }) =>
                {
                    self.navigate_command(key.key == "up", false, cx);
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                "s" => {
                    if self.window_state.shortcuts.consume(event, window, cx) {
                        cx.emit(PaneEvent::Tool(SessionTool::Files));
                    }
                    return;
                }
                _ => {}
            }
        }
        if mods.control && !mods.alt && key.key == "tab" {
            // The workspace handles both directions, including Ctrl+Shift+Tab.
            return;
        }
        if self.zoom_shortcut(key, window, cx) {
            return;
        }
        let special = matches!(
            key.key.as_str(),
            "enter"
                | "return"
                | "backspace"
                | "delete"
                | "escape"
                | "tab"
                | "up"
                | "down"
                | "left"
                | "right"
                | "home"
                | "end"
                | "pageup"
                | "page-up"
                | "pagedown"
                | "page-down"
                | "insert"
        ) || (key.key.starts_with('f')
            && key.key[1..]
                .parse::<u8>()
                .is_ok_and(|n| (1..=12).contains(&n)));
        if special || mods.control || mods.alt {
            self.send(
                Command::Key {
                    key: key.key.clone(),
                    ctrl: mods.control,
                    alt: mods.alt,
                    shift: mods.shift,
                },
                cx,
            );
            cx.stop_propagation();
        }
        // Ordinary text (including IME commits) goes exclusively through EntityInputHandler.
    }

    pub(super) fn accepts_text_input(&self, window: &Window) -> bool {
        self.visible
            && self.window_state.visibility.is_visible()
            && window.is_window_active()
            && self.focus.is_focused(window)
            && !self.paste_preview.is_some()
            && !self.window_state.prompts.is_busy()
            && !self.window_state.prompts.is_blocked()
            && self.can_send_input()
    }

    pub(super) fn can_send_input(&self) -> bool {
        !self.show_final_alternate
            && self.viewed_run + 1 == self.runs.len()
            && self
                .runs
                .get(self.viewed_run)
                .is_some_and(|run| run.state() == SessionState::Connected && !run.is_read_only())
    }

    pub(super) fn commit_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.accepts_text_input(window) && !text.is_empty() {
            // An IME can commit a whole snippet or just the Enter key.
            if matches!(text, "\r" | "\n") && !self.production_protected() {
                self.send(
                    Command::Key {
                        key: "enter".into(),
                        ctrl: false,
                        alt: false,
                        shift: false,
                    },
                    cx,
                );
            } else if text.chars().any(char::is_control) {
                self.paste_text(text.to_owned(), window, cx);
            } else {
                self.send(Command::Text(text.to_owned()), cx);
            }
        }
    }

    pub(super) fn begin_selection_with_intent(
        &mut self,
        position: Point<Pixels>,
        kind: SelectionKind,
        intent: SelectionIntent,
        cx: &mut Context<Self>,
    ) {
        if self.chrome_blocked(cx) || self.show_final_alternate {
            return;
        }
        if self.mouse_position(position).is_none() {
            return;
        }
        let Some(point) = self.selection_position(position) else {
            return;
        };
        self.link_pointer = None;
        if intent != SelectionIntent::Preserve
            && !self.start_selection_at(point, kind, intent == SelectionIntent::Extend, cx)
        {
            self.selection_drag = None;
            return;
        }
        self.wheel = WheelState::default();
        self.selection_drag = Some(SelectionDrag::new(point, position, kind, intent));
    }

    fn start_selection_at(
        &mut self,
        position: SelectionPoint,
        kind: SelectionKind,
        extend: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        self.primary_copy_task.take();
        self.flush_motion(cx);
        self.send_input(
            Command::BeginSelectionAt {
                position,
                kind,
                extend,
            },
            cx,
        )
    }

    pub fn drag_selection(
        &mut self,
        position: Point<Pixels>,
        released: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was_scrolling = self.selection_scroll_distance() != 0.;
        let Some(drag) = &mut self.selection_drag else {
            return;
        };
        drag.pointer = position;
        let scrolling = !released && self.selection_scroll_distance() != 0.;
        if !scrolling && let Some(drag) = &mut self.selection_drag {
            drag.scroll = DragScroll::default();
        }
        if scrolling != was_scrolling {
            self.poll_wake.notify_one();
        }
        let motion = if released {
            SelectionMotion::Release
        } else {
            SelectionMotion::Move
        };
        if let Some(pointer) = self.selection_endpoint(motion, cx) {
            // A link click keeps Find focused. Once it becomes a drag,
            // the terminal selection owns the next copy shortcut.
            if self.link_press.take().is_some() {
                self.focus.focus(window, cx);
            }
            self.stage_motion(Motion::Selection(pointer), cx);
            if !released {
                self.schedule_motion(window, cx);
            }
        }
        if released && let Some(drag) = self.selection_drag.take() {
            let delivered = self.flush_motion(cx);
            match drag.finish() {
                SelectionFinish::Copy if delivered => {
                    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                    self.copy_primary(cx);
                }
                // BeginSelectionAt cleared the old range. Keep the invisible
                // press boundary so a later Shift+click can extend from it.
                SelectionFinish::Anchor => self.search_seed = super::search::Seed::Idle,
                SelectionFinish::Copy | SelectionFinish::Keep => {}
            }
        }
    }

    /// Register during canvas paint. Element-level move handlers stop at the
    /// hitbox, but a selection belongs to its originating pane until release.
    pub(super) fn capture_selection_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.weak_entity();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture {
                return;
            }
            let Some(view) = view.upgrade() else {
                return;
            };
            if view.read(cx).selection_drag.is_none() {
                return;
            }
            view.update(cx, |this, cx| {
                if event.pressed_button != Some(MouseButton::Left)
                    || !this.visible
                    || !window.is_window_active()
                    || this.chrome_blocked(cx)
                {
                    this.release_input();
                    cx.notify();
                    return;
                }
                if let Some(press) = &mut this.link_press {
                    press.update(event.position, event.modifiers);
                }
                this.drag_selection(event.position, false, window, cx);
                window.prevent_default();
                cx.stop_propagation();
            });
        });
        let view = cx.weak_entity();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                return;
            }
            let Some(view) = view.upgrade() else {
                return;
            };
            if view.read(cx).selection_drag.is_none() {
                return;
            }
            view.update(cx, |this, cx| {
                if !this.visible || !window.is_window_active() || this.chrome_blocked(cx) {
                    this.release_input();
                    cx.notify();
                    return;
                }
                this.drag_selection(event.position, true, window, cx);
                this.finish_link(event.position, event.modifiers, cx);
                window.prevent_default();
                cx.stop_propagation();
            });
        });
    }

    pub(super) fn scroll_selection(&mut self, lines: i32, cx: &mut Context<Self>) {
        // Keep any partial row that was already visible when the drag began.
        self.scroll_viewport(Command::ScrollFractional(f64::from(lines)), cx);
    }

    pub(super) fn scroll_viewport(&mut self, command: Command, cx: &mut Context<Self>) {
        // Resolve a deferred press in the old viewport, then extend at the
        // same screen position in the scrolled viewport.
        let endpoint = self.selection_endpoint(SelectionMotion::Scroll, cx);
        self.flush_motion(cx);
        if self.send_input(command, cx)
            && let Some(pointer) = endpoint
        {
            self.send_input(Command::DragSelection(pointer), cx);
        }
    }

    fn selection_endpoint(
        &mut self,
        motion: SelectionMotion,
        cx: &mut Context<Self>,
    ) -> Option<SelectionPointer> {
        let position = self.selection_drag.as_ref()?.pointer;
        let pointer = self.selection_pointer(position)?;
        let snapshot = self.snapshot.as_ref()?;
        let point = pointer.hit(snapshot)?;
        let drag = self.selection_drag.as_mut()?;
        let begin = (drag.finish() == SelectionFinish::Keep).then_some(drag.origin);
        if !drag.update(motion, point, snapshot.version) {
            return None;
        }
        if let Some(position) = begin
            && !self.start_selection_at(position, SelectionKind::Character, false, cx)
        {
            self.selection_drag = None;
            return None;
        }
        Some(pointer)
    }

    fn selection_position(&self, position: Point<Pixels>) -> Option<SelectionPoint> {
        self.selection_pointer(position)?
            .hit(self.snapshot.as_ref()?)
    }

    fn selection_pointer(&self, position: Point<Pixels>) -> Option<SelectionPointer> {
        let bounds = self.bounds?;
        Some(selection_pointer(
            f32::from(position.x - bounds.left() - px(PADDING) - self.gutter_width()),
            f32::from(position.y - bounds.top() - px(PADDING)),
            f32::from(self.cell_width),
            f32::from(self.line_height),
        ))
    }

    pub(super) fn selection_contains(&self, position: Point<Pixels>) -> bool {
        self.mouse_position(position)
            .and_then(|(column, row)| {
                self.snapshot
                    .as_ref()?
                    .lines
                    .get(usize::from(row))?
                    .cells
                    .get(usize::from(column))
            })
            .is_some_and(|cell| cell.selected)
    }

    pub(super) fn mouse_position(&self, position: Point<Pixels>) -> Option<(u16, u16)> {
        let bounds = self.bounds?;
        let x: f32 = (position.x - bounds.left() - px(PADDING) - self.gutter_width()).into();
        let y: f32 = (position.y - bounds.top() - px(PADDING)).into();
        let width: f32 = self.cell_width.into();
        let height: f32 = self.line_height.into();
        let snapshot = self.snapshot.as_ref()?;
        if x < 0. || y < 0. {
            return None;
        }
        let (column, row) = (
            (x / width) as u16,
            (y / height + snapshot.scroll_fraction) as u16,
        );
        (column < snapshot.columns
            && usize::from(row) < snapshot.lines.len()
            && y < height * f32::from(snapshot.rows))
        .then_some((column, row))
    }

    // Application mouse coordinates refer to the live grid, never scrollback.
    pub(super) fn reports_mouse(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|s| s.mouse_reporting && s.display_offset == 0)
    }

    pub(super) fn mouse(
        &mut self,
        position: Point<Pixels>,
        button: u8,
        pressed: bool,
        motion: bool,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) {
        // GPUI reports a held button even when the drag began in another pane.
        let releasing_capture = !pressed && !motion;
        let index = usize::from(button);
        if releasing_capture || (motion && pressed) {
            let Some(held) = self.mouse_buttons.get_mut(index) else {
                return;
            };
            if !*held {
                return;
            }
            *held = pressed;
        }
        let coordinates = if self.reports_mouse() && (!modifiers.shift || releasing_capture) {
            self.mouse_position(position)
        } else {
            None
        };
        // A press sent before scrolling still needs its matching release.
        let Some((column, row)) =
            coordinates.or_else(|| releasing_capture.then_some(self.last_mouse))
        else {
            return;
        };
        if motion && self.last_mouse == (column, row) {
            return;
        }
        self.flush_motion(cx);
        if self.send_input(
            Command::Mouse {
                button,
                column,
                row,
                pressed,
                motion,
                shift: modifiers.shift && !releasing_capture,
                alt: modifiers.alt,
                ctrl: modifiers.control,
            },
            cx,
        ) {
            self.last_mouse = (column, row);
            if pressed
                && !motion
                && let Some(held) = self.mouse_buttons.get_mut(index)
            {
                *held = true;
            }
        }
    }

    pub(super) fn capture_pinch(
        &self,
        hitbox: gpui::Hitbox,
        window: &mut Window,
        cx: &Context<Self>,
    ) {
        let view = cx.weak_entity();
        window.on_mouse_event(move |event: &PinchEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let Some(view) = view.upgrade() else { return };
            // Only the start needs a hit test. GPUI suppresses hover after typing.
            if event.phase == TouchPhase::Started {
                if !hitbox.is_hovered_at(event.position, window) || view.read(cx).chrome_blocked(cx)
                {
                    return;
                }
            } else if !matches!(view.read(cx).wheel, WheelState::Pinch { .. }) {
                return;
            }
            view.update(cx, |this, cx| {
                if event.phase == TouchPhase::Started {
                    this.flush_motion(cx);
                }
                let size = this.wheel.pinch(event, this.font_size);
                this.apply_zoom(size, cx);
            });
        });
    }

    fn apply_zoom(&mut self, size: f32, cx: &mut Context<Self>) {
        if size != self.font_size {
            self.font_size = size;
            cx.notify();
        }
        cx.stop_propagation();
    }

    // While reading Find results, hovering and scrolling stay local until the
    // user clicks back into the terminal.
    pub(super) fn reading_search_results(&self, window: &Window) -> bool {
        self.search_origin.is_some() && !self.focus.is_focused(window)
    }

    pub(super) fn scroll(
        &mut self,
        event: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.modifiers.control && !event.modifiers.alt && !event.modifiers.platform {
            self.flush_motion(cx);
            let size = self.wheel.zoom(event.delta, self.font_size);
            self.apply_zoom(size, cx);
            // Zoom belongs to the pane, including when a remote application
            // has enabled mouse reporting or alternate-screen scrolling.
            return;
        }
        // Even sub-cell deltas belong to this canvas.
        cx.stop_propagation();
        let selecting = self.selection_drag.is_some();
        let local = selecting || event.modifiers.shift || self.reading_search_results(window);
        let target = if !local && self.reports_mouse() {
            WheelTarget::Mouse
        } else if let Some(snapshot) = &self.snapshot
            && snapshot.alternate_screen
        {
            if local || !snapshot.modes.alternate_scroll || snapshot.is_read_only {
                self.wheel = WheelState::default();
                return;
            }
            WheelTarget::Alternate
        } else if selecting {
            // Accumulate touchpad pixels into text rows during selection.
            WheelTarget::Selection
        } else {
            WheelTarget::History
        };
        if target == WheelTarget::History
            && let ScrollDelta::Pixels(delta) = event.delta
        {
            self.wheel = WheelState::default();
            let lines = f64::from(f32::from(delta.y) / f32::from(self.line_height).max(1.));
            if lines.is_finite() && lines != 0. {
                self.stage_motion(Motion::Scroll(lines), cx);
                self.schedule_motion(window, cx);
            }
            return;
        }
        let steps = self.wheel.steps(
            event.delta,
            Point {
                x: self.cell_width,
                y: self.line_height,
            },
            target,
        );
        if target == WheelTarget::Mouse {
            for (steps, positive, negative) in [(steps.y, 64, 65), (steps.x, 66, 67)] {
                for _ in 0..steps.unsigned_abs() {
                    self.mouse(
                        event.position,
                        if steps > 0 { positive } else { negative },
                        true,
                        false,
                        event.modifiers,
                        cx,
                    );
                }
            }
        } else if steps.y != 0 {
            match target {
                WheelTarget::Alternate => self.send(Command::AlternateScroll(steps.y), cx),
                WheelTarget::Selection => self.scroll_selection(steps.y, cx),
                _ => self.send(Command::Scroll(steps.y), cx),
            }
        }
    }
}

fn meta_input(key: &gpui::Keystroke) -> Option<&str> {
    if !key.modifiers.alt || key.modifiers.control || key.modifiers.platform {
        return None;
    }
    let text = key.key_char.as_deref()?;
    if text.is_empty() || text.chars().any(char::is_control) {
        return None;
    }
    // The normalized shortcut key loses layout, Caps Lock and keypad text.
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{captured_input, connected_pair, terminal, wait_for_terminal};
    use super::*;
    use gpui::EntityInputHandler;
    use rustterm::terminal::SelectionSide;

    fn set_mouse_mode(
        view: &gpui::Entity<TerminalView>,
        cx: &mut gpui::VisualTestContext,
        mut peer: &std::net::TcpStream,
        data: &[u8],
        ready: fn(&rustterm::terminal::Modes) -> bool,
    ) {
        use std::io::Write;
        peer.write_all(data).unwrap();
        wait_for_terminal(view, cx, "mouse mode", |view, _| {
            !view.resize.is_pending() && view.snapshot.as_ref().is_some_and(|s| ready(&s.modes))
        });
    }

    fn enable_mouse_drag(
        view: &gpui::Entity<TerminalView>,
        cx: &mut gpui::VisualTestContext,
        peer: &std::net::TcpStream,
    ) -> [Point<Pixels>; 3] {
        set_mouse_mode(view, cx, peer, b"\x1b[?1002h\x1b[?1006h", |m| {
            m.mouse_drag && m.sgr_mouse
        });
        view.read_with(cx, |view, _| {
            let bounds = view.bounds.unwrap();
            let cell = view.cell_origin(bounds, 1, 2);
            let y = cell.y + view.line_height * 0.5;
            [
                gpui::point(bounds.left() + px(2.), y),
                gpui::point(cell.x + view.cell_width * 0.5, y),
                gpui::point(cell.x + view.cell_width * 3.5, y),
            ]
        })
    }

    #[gpui::test]
    fn mouse_reporting_only_drags_when_the_press_reached_the_application(
        app: &mut gpui::TestAppContext,
    ) {
        use std::io::Read;
        let sent = super::super::test_support::capture_terminal_input(app, |view, cx, mut peer| {
            let [gutter, start, end] = enable_mouse_drag(view, cx, peer);
            for origin in [gutter, start] {
                cx.simulate_mouse_down(origin, MouseButton::Left, Modifiers::default());
                cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
                cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::shift());
            }
            // A different application enabling mouse reporting must not inherit the drag.
            cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
            // Let the peer receive the press before it disables drag reporting.
            const EXPECTED: &[u8] = b"\x1b[<0;3;2M\x1b[<32;6;2M\x1b[<0;6;2m\x1b[<0;3;2M";
            let mut received = [0; EXPECTED.len()];
            peer.read_exact(&mut received).unwrap();
            assert_eq!(&received, EXPECTED);
            set_mouse_mode(view, cx, peer, b"\x1b[?1002l", |m| !m.mouse_drag);
            set_mouse_mode(view, cx, peer, b"\x1b[?1003h", |m| m.mouse_motion);
            cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
            cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
            cx.simulate_mouse_move(end, None, Modifiers::default());
        });
        assert_eq!(sent, b"\x1b[<35;6;2M");
    }

    #[gpui::test]
    fn mouse_reporting_keeps_the_first_drag_after_a_second_click(app: &mut gpui::TestAppContext) {
        let sent = super::super::test_support::capture_terminal_input(app, |view, cx, peer| {
            let [_, start, end] = enable_mouse_drag(view, cx, peer);
            cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
            cx.simulate_mouse_down(start, MouseButton::Right, Modifiers::default());
            cx.simulate_mouse_up(start, MouseButton::Right, Modifiers::default());
            cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
            cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        });
        assert_eq!(
            sent,
            b"\x1b[<0;3;2M\x1b[<2;3;2M\x1b[<2;3;2m\x1b[<32;6;2M\x1b[<0;6;2m"
        );
    }

    #[gpui::test]
    fn mouse_reporting_releases_all_held_buttons_on_blur(app: &mut gpui::TestAppContext) {
        let sent = super::super::test_support::capture_terminal_input(app, |view, cx, peer| {
            let [_, start, _] = enable_mouse_drag(view, cx, peer);
            cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
            cx.simulate_mouse_down(start, MouseButton::Middle, Modifiers::default());
            cx.update(|window, cx| window.blur(cx));
            cx.run_until_parked();
            cx.update(|window, cx| view.read(cx).focus.clone().focus(window, cx));
        });
        let releases = sent.strip_prefix(b"\x1b[<0;3;2M\x1b[<1;3;2M").unwrap();
        assert!(
            releases == b"\x1b[<0;3;2m\x1b[<1;3;2m" || releases == b"\x1b[<1;3;2m\x1b[<0;3;2m",
            "unexpected releases: {releases:?}"
        );
    }

    #[gpui::test]
    fn navigation_keys_reach_the_shell_while_connected(app: &mut gpui::TestAppContext) {
        let sent = captured_input(app, |cx| {
            cx.simulate_keystrokes("up down pageup pagedown home end")
        });
        assert_eq!(sent, b"\x1b[A\x1b[B\x1b[5~\x1b[6~\x1b[H\x1b[F");
    }

    #[gpui::test]
    fn navigation_keys_scroll_read_only_history_after_disconnect(app: &mut gpui::TestAppContext) {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let (view, ref mut cx, mut peer) = super::super::test_support::focused_terminal(app, &dir);
        peer.write_all(&b"output\r\n".repeat(180)).unwrap();
        wait_for_terminal(&view, cx, "scrollback", |view, _| {
            let s = view.snapshot.as_ref().unwrap();
            s.history_size > usize::from(s.rows)
        });
        view.update_in(cx, |view, _, cx| view.disconnect(cx));
        wait_for_terminal(&view, cx, "read-only history", |view, _| {
            view.snapshot.as_ref().unwrap().is_read_only
        });
        let (page, top) = view.read_with(cx, |view, _| {
            let s = view.snapshot.as_ref().unwrap();
            (usize::from(s.rows - 1), s.history_size)
        });
        for (key, offset) in [
            ("pageup", page),
            ("pagedown", 0),
            ("up", 1),
            ("down", 0),
            ("home", top),
            ("end", 0),
        ] {
            cx.simulate_keystrokes(key);
            assert!(
                cx.debug_bounds("terminal-dismiss-notice").is_none(),
                "{key}"
            );
            wait_for_terminal(&view, cx, key, |view, _| {
                view.snapshot.as_ref().unwrap().display_offset == offset
            });
        }
    }

    #[gpui::test]
    fn entering_history_finishes_a_live_drag_at_its_last_live_cell(app: &mut gpui::TestAppContext) {
        use std::io::Write;
        let sent = super::super::test_support::capture_terminal_input(app, |view, cx, mut peer| {
            peer.write_all(&b"output\r\n".repeat(120)).unwrap();
            let [_, start, end] = enable_mouse_drag(view, cx, peer);
            cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
            cx.simulate_keystrokes("shift-pageup");
            wait_for_terminal(view, cx, "history", |view, _| {
                view.snapshot.as_ref().unwrap().display_offset > 0
            });
            cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
        });
        assert_eq!(sent, b"\x1b[<0;3;2M\x1b[<0;3;2m");
    }

    #[gpui::test]
    fn scrolling_and_selecting_history_do_not_operate_the_live_mouse_grid(
        app: &mut gpui::TestAppContext,
    ) {
        let sent = super::super::test_support::capture_terminal_input(app, |view, cx, peer| {
            set_mouse_mode(
                view,
                cx,
                peer,
                format!("{}\x1b[?1003h\x1b[?1006h", "output\r\n".repeat(120)).as_bytes(),
                |m| m.mouse_motion && m.sgr_mouse,
            );
            let [start, end] = view.read_with(cx, |view, _| {
                let origin = view.cell_origin(view.bounds.unwrap(), 1, 0);
                [0.2, 5.8]
                    .map(|x| origin + gpui::point(view.cell_width * x, view.line_height * 0.5))
            });
            cx.simulate_keystrokes("shift-pageup");
            wait_for_terminal(view, cx, "history", |view, _| {
                view.snapshot.as_ref().unwrap().display_offset > 1
            });
            let offset =
                view.read_with(cx, |view, _| view.snapshot.as_ref().unwrap().display_offset);
            cx.simulate_mouse_move(start, None, Modifiers::none());
            cx.simulate_event(ScrollEvent {
                position: start,
                delta: ScrollDelta::Lines(gpui::point(0., -1.)),
                ..Default::default()
            });
            cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
            wait_for_terminal(view, cx, "selection in history", |view, _| {
                let frame = view.snapshot.as_ref().unwrap();
                frame.display_offset == offset - 1 && frame.has_selection
            });
            cx.simulate_mouse_down(end, MouseButton::Right, Modifiers::none());
            cx.simulate_mouse_up(end, MouseButton::Right, Modifiers::none());
            cx.run_until_parked();
            let copy = cx
                .debug_bounds("terminal-context-workspace-copy-selection")
                .unwrap();
            cx.simulate_click(copy.center(), Modifiers::none());
            wait_for_terminal(view, cx, "copy from history", |_, cx| {
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref()
                    == Some("output")
            });
            cx.simulate_keystrokes("shift-end");
            wait_for_terminal(view, cx, "live grid", |view, _| {
                view.snapshot.as_ref().unwrap().display_offset == 0
            });
            cx.simulate_click(end, Modifiers::none());
        });
        assert_eq!(sent, b"\x1b[<0;6;2M\x1b[<0;6;2m");
    }

    #[gpui::test]
    fn clicking_output_during_find_composition_keeps_input_in_the_query(
        app: &mut gpui::TestAppContext,
    ) {
        let sent = super::super::test_support::capture_terminal_input(app, |view, cx, peer| {
            cx.simulate_keystrokes("ctrl-shift-f");
            cx.simulate_input("error X");
            cx.simulate_keystrokes("shift-left");
            let [_, hit, _] = enable_mouse_drag(view, cx, peer);
            let query = view.read_with(cx, |view, _| view.search_input.clone());
            query.update_in(cx, |input, window, cx| {
                input.replace_and_mark_text_in_range(None, "cuo", None, window, cx);
            });
            for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
                cx.simulate_mouse_down(hit, button, Modifiers::none());
                cx.simulate_mouse_up(hit, button, Modifiers::none());
                cx.run_until_parked();
                cx.update(|window, cx| {
                    assert!(
                        query.read(cx).focus_handle().is_focused(window),
                        "{button:?}"
                    );
                    assert!(query.read(cx).is_composing(), "{button:?}");
                });
            }
            cx.simulate_input("错");
            query.read_with(cx, |input, _| assert_eq!(input.value(), "error 错"));
            cx.simulate_click(hit, Modifiers::none());
        });
        assert_eq!(sent, b"\x1b[<0;3;2M\x1b[<0;3;2m");
    }

    #[gpui::test]
    fn hovering_find_results_stays_local_until_terminal_focus_returns(
        app: &mut gpui::TestAppContext,
    ) {
        let sent = super::super::test_support::capture_terminal_input(app, |view, cx, peer| {
            cx.simulate_keystrokes("ctrl-shift-f");
            set_mouse_mode(view, cx, peer, b"\x1b[?1003h\x1b[?1006h", |m| {
                m.mouse_motion && m.sgr_mouse
            });
            let [start, end] = view.read_with(cx, |view, _| {
                [2, 5].map(|column| {
                    let cell = view.cell_origin(view.bounds.unwrap(), 1, column);
                    cell + gpui::point(view.cell_width * 0.5, view.line_height * 0.5)
                })
            });
            cx.simulate_mouse_move(end, None, Modifiers::none());
            cx.simulate_click(start, Modifiers::none());
            cx.simulate_mouse_move(end, None, Modifiers::none());
        });
        assert_eq!(sent, b"\x1b[<0;3;2M\x1b[<0;3;2m\x1b[<35;6;2M");
    }

    #[gpui::test]
    fn scrolling_find_results_stays_local_until_terminal_focus_returns(
        app: &mut gpui::TestAppContext,
    ) {
        let sent = super::super::test_support::capture_terminal_input(app, |view, cx, peer| {
            cx.simulate_keystrokes("ctrl-shift-f");
            cx.simulate_input("hit");
            set_mouse_mode(
                view,
                cx,
                peer,
                format!("{}hit\x1b[?1002h\x1b[?1006h", "line\r\n".repeat(100)).as_bytes(),
                |m| m.mouse_drag && m.sgr_mouse,
            );
            wait_for_terminal(view, cx, "searchable scrollback", |view, _| {
                view.snapshot
                    .as_ref()
                    .is_some_and(|s| s.history_size > 3 && s.search.matches == 1)
            });
            let position = view.read_with(cx, |view, _| view.bounds.unwrap().center());
            let wheel = |lines| ScrollEvent {
                position,
                delta: ScrollDelta::Lines(gpui::point(0., lines)),
                ..Default::default()
            };
            cx.simulate_event(wheel(3.));
            wait_for_terminal(view, cx, "three earlier rows", |view, _| {
                view.snapshot.as_ref().unwrap().display_offset == 3
            });
            set_mouse_mode(view, cx, peer, b"\x1b[?1002l\x1b[?1049h\x1b[?1007h", |m| {
                !m.mouse_drag && m.alternate_scroll
            });
            cx.simulate_event(wheel(1.));
            cx.simulate_click(position, Modifiers::none());
            cx.simulate_event(wheel(-1.));
        });
        assert_eq!(sent, b"\x1b[B");
    }

    #[gpui::test]
    fn a_local_selection_owns_the_wheel_until_mouse_up(app: &mut gpui::TestAppContext) {
        let sent = super::super::test_support::capture_terminal_input(app, |view, cx, peer| {
            enable_mouse_drag(view, cx, peer);
            let drag = |cx: &mut gpui::VisualTestContext| {
                let position = view.read_with(cx, |view, _| {
                    view.cell_origin(view.bounds.unwrap(), 1, 2)
                        + gpui::point(view.cell_width * 0.25, view.line_height * 0.5)
                });
                cx.simulate_mouse_down(
                    position,
                    MouseButton::Left,
                    Modifiers {
                        shift: true,
                        ..Default::default()
                    },
                );
                view.read_with(cx, |view, _| {
                    assert!(
                        view.selection_drag.is_some(),
                        "local press at {:?}, hit {:?}, alternate={}",
                        position,
                        view.selection_position(position),
                        view.snapshot.as_ref().unwrap().alternate_screen
                    );
                });
                cx.simulate_event(ScrollEvent {
                    position,
                    delta: ScrollDelta::Lines(gpui::point(0., 1.)),
                    ..Default::default()
                });
                cx.simulate_mouse_up(position, MouseButton::Left, Modifiers::default());
            };
            drag(cx);
            set_mouse_mode(
                view,
                cx,
                peer,
                b"\x1b[?1002l\x1b[?1049h\x1b[?1007h\x1b[2;1Heditor",
                |m| !m.mouse_drag && m.alternate_scroll,
            );
            drag(cx);
        });
        assert!(sent.is_empty(), "remote input during local drag: {sent:?}");
    }

    #[gpui::test]
    fn consecutive_shift_drags_copy_separate_ranges_in_mouse_reporting_apps(
        app: &mut gpui::TestAppContext,
    ) {
        let sent = super::super::test_support::capture_terminal_input(app, |view, cx, peer| {
            set_mouse_mode(
                view,
                cx,
                peer,
                b"\x1b[H\x1b[2Jalpha beta\x1b[?1002h\x1b[?1006h",
                |m| m.mouse_drag && m.sgr_mouse,
            );
            for (from, to, expected) in [(0.2, 4.8, "alpha"), (6.2, 9.8, "beta")] {
                let [start, end] = view.read_with(cx, |view, _| {
                    let origin = view.cell_origin(view.bounds.unwrap(), 0, 0);
                    [from, to]
                        .map(|x| origin + gpui::point(view.cell_width * x, view.line_height * 0.5))
                });
                cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::shift());
                cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::shift());
                cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::shift());
                let clipboard =
                    |cx: &gpui::App| cx.read_from_clipboard().and_then(|item| item.text());
                let previous = cx.read(clipboard);
                cx.simulate_keystrokes("ctrl-shift-c");
                wait_for_terminal(view, cx, expected, |_, cx| clipboard(cx) != previous);
                assert_eq!(cx.read(clipboard).as_deref(), Some(expected));
            }
        });
        assert!(
            sent.is_empty(),
            "local drags reached the application: {sent:?}"
        );
    }

    #[gpui::test]
    fn shift_click_extends_a_plain_click_without_selecting_on_press(
        app: &mut gpui::TestAppContext,
    ) {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let (view, ref mut cx, mut peer) = super::super::test_support::focused_terminal(app, &dir);
        peer.write_all(b"alpha beta").unwrap();
        wait_for_terminal(&view, cx, "output", |view, _| {
            view.snapshot.as_ref().unwrap().lines[0].cells[9].text == "a"
        });
        let [start, end, middle] = view.read_with(cx, |view, _| {
            let origin = view.cell_origin(view.bounds.unwrap(), 0, 0);
            [0.2, 4.8, 2.8]
                .map(|x| origin + gpui::point(view.cell_width * x, view.line_height * 0.5))
        });
        cx.simulate_click(start, Modifiers::none());
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert!(!view.snapshot.as_ref().unwrap().has_selection)
        });
        for (point, expected) in [(end, "alpha"), (middle, "alp")] {
            cx.simulate_click(point, Modifiers::shift());
            cx.simulate_keystrokes("ctrl-shift-c");
            wait_for_terminal(&view, cx, expected, |_, cx| {
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref()
                    == Some(expected)
            });
        }
    }

    #[gpui::test]
    async fn paging_during_a_selection_keeps_the_endpoint_under_the_pointer(
        app: &mut gpui::TestAppContext,
    ) {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let (view, ref mut cx, mut peer) = super::super::test_support::focused_terminal(app, &dir);
        let rows = view.read_with(cx, |view, _| view.snapshot.as_ref().unwrap().rows);
        write!(
            peer,
            "头部A\r\n中段B\r\n末尾C\r\nDlive\r\n{}",
            "x\r\n".repeat(usize::from(rows) - 2)
        )
        .unwrap();
        wait_for_terminal(&view, cx, "three earlier lines", |view, _| {
            view.snapshot.as_ref().unwrap().history_size == 3
        });
        let position = view.read_with(cx, |view, _| {
            view.cell_origin(view.bounds.unwrap(), 0, 1)
                + gpui::point(view.cell_width * 0.25, view.line_height * 0.5)
        });
        for (key, offset) in [
            ("shift-pageup", 3),
            ("shift-pagedown", 0),
            ("shift-home", 3),
            ("shift-end", 0),
        ] {
            cx.simulate_mouse_down(position, MouseButton::Left, Modifiers::none());
            cx.simulate_keystrokes(key);
            cx.simulate_mouse_up(position, MouseButton::Left, Modifiers::none());
            let copy = view.read_with(cx, |view, _| view.runs[0].copy_selection().unwrap());
            assert_eq!(
                copy.await.unwrap().as_deref(),
                Some("部A\n中段B\n末尾C\nD"),
                "{key}"
            );
            wait_for_terminal(&view, cx, key, |view, _| {
                view.snapshot.as_ref().unwrap().display_offset == offset
            });
        }
    }

    #[gpui::test]
    fn wheel_extends_a_stationary_selection_before_release_and_copy(
        app: &mut gpui::TestAppContext,
    ) {
        use std::io::Write;
        let sent = super::super::test_support::capture_terminal_input(app, |view, cx, mut peer| {
            wait_for_terminal(view, cx, "resize", |view, _| !view.resize.is_pending());
            write!(
                peer,
                "{}Aone\r\nBtwo\r\nCthree\r\nDfour\r\nx\r\nx\r\nx\r\nx",
                "line\r\n".repeat(90)
            )
            .unwrap();
            wait_for_terminal(view, cx, "scrollback", |view, _| {
                let frame = view.snapshot.as_ref().unwrap();
                frame.history_size >= 3
                    && frame.lines[usize::from(frame.rows) - 5].cells[0].text == "D"
            });
            let position = view.read_with(cx, |view, _| {
                let row = usize::from(view.snapshot.as_ref().unwrap().rows) - 5;
                let cell = view.cell_origin(view.bounds.unwrap(), row, 1);
                cell + gpui::point(view.cell_width * 0.25, view.line_height * 0.5)
            });
            enable_mouse_drag(view, cx, peer);
            cx.simulate_mouse_down(
                position,
                MouseButton::Left,
                Modifiers {
                    shift: true,
                    ..Default::default()
                },
            );
            cx.simulate_event(ScrollEvent {
                position,
                delta: ScrollDelta::Lines(gpui::point(0., 3.)),
                ..Default::default()
            });
            wait_for_terminal(view, cx, "selection before release", |view, _| {
                let frame = view.snapshot.as_ref().unwrap();
                frame.display_offset == 3 && frame.has_selection
            });
            cx.simulate_mouse_up(position, MouseButton::Left, Modifiers::default());
            cx.simulate_keystrokes("ctrl-shift-c");
            wait_for_terminal(view, cx, "copy", |_, cx| cx.read_from_clipboard().is_some());
            assert_eq!(
                cx.update(|_, cx| cx.read_from_clipboard().unwrap().text())
                    .as_deref(),
                Some("one\nBtwo\nCthree\nD")
            );
            set_mouse_mode(view, cx, peer, b"\x1b[?1002l", |m| !m.mouse_drag);
            let line = view.read_with(cx, |view, _| view.line_height);
            view.update(cx, |view, cx| {
                view.send(Command::ScrollFractional(0.25), cx)
            });
            wait_for_terminal(view, cx, "partial scroll", |view, _| {
                view.snapshot.as_ref().unwrap().display_offset == 4
            });
            cx.simulate_mouse_down(position, MouseButton::Left, Modifiers::default());
            for _ in 0..4 {
                cx.simulate_event(ScrollEvent {
                    position,
                    delta: ScrollDelta::Pixels(gpui::point(px(0.), line * -0.5)),
                    ..Default::default()
                });
            }
            cx.simulate_mouse_up(position, MouseButton::Left, Modifiers::default());
            wait_for_terminal(view, cx, "touchpad scroll", |view, _| {
                view.snapshot.as_ref().unwrap().display_offset == 2
            });
            view.read_with(cx, |view, _| {
                assert_eq!(view.snapshot.as_ref().unwrap().scroll_fraction, 0.75)
            });
            cx.simulate_keystrokes("ctrl-shift-c");
            wait_for_terminal(view, cx, "copy after touchpad release", |_, cx| {
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref()
                    == Some("one\nBtwo\nC")
            });
            // At the live bottom a partial row disappears. Copy both before
            // releasing and on a fast release before the next rendered frame.
            for release_now in [false, true] {
                if release_now {
                    view.update(cx, |view, cx| {
                        view.send(Command::ScrollFractional(1.25), cx)
                    });
                    wait_for_terminal(view, cx, "partial row", |view, _| {
                        view.snapshot.as_ref().unwrap().scroll_fraction == 0.75
                    });
                }
                cx.update(|_, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(String::new()));
                });
                cx.simulate_mouse_down(position, MouseButton::Left, Modifiers::none());
                cx.simulate_event(ScrollEvent {
                    position,
                    delta: ScrollDelta::Pixels(gpui::point(px(0.), line * -3.)),
                    ..Default::default()
                });
                if release_now {
                    cx.simulate_mouse_up(position, MouseButton::Left, Modifiers::none());
                } else {
                    wait_for_terminal(view, cx, "bottom of scrollback", |view, _| {
                        view.snapshot.as_ref().unwrap().display_offset == 0
                    });
                }
                cx.simulate_keystrokes("ctrl-shift-c");
                wait_for_terminal(view, cx, "copy at scroll boundary", |_, cx| {
                    cx.read_from_clipboard()
                        .and_then(|item| item.text())
                        .is_some_and(|text| !text.is_empty())
                });
                assert_eq!(
                    cx.update(|_, cx| cx.read_from_clipboard().unwrap().text())
                        .as_deref(),
                    Some("three\nD")
                );
                if !release_now {
                    cx.simulate_mouse_up(position, MouseButton::Left, Modifiers::none());
                }
            }
        });
        assert!(sent.is_empty());
    }

    #[gpui::test]
    fn paste_shortcuts_send_once_per_press(app: &mut gpui::TestAppContext) {
        let sent = captured_input(app, |cx| {
            for (shortcut, text) in [("ctrl-shift-v", "a"), ("shift-insert", "b")] {
                cx.update(|_, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.into()))
                });
                for is_held in [false, true, true, false] {
                    cx.simulate_event(KeyDownEvent {
                        keystroke: gpui::Keystroke::parse(shortcut).unwrap(),
                        is_held,
                        prefer_character_input: false,
                    });
                }
            }
            cx.simulate_event(KeyDownEvent {
                keystroke: gpui::Keystroke::parse("tab").unwrap(),
                is_held: true,
                prefer_character_input: false,
            });
        });
        assert_eq!(sent, b"aabb\t");
    }

    #[gpui::test]
    fn held_paste_shortcuts_do_not_duplicate_commands_after_review_takes_focus(
        app: &mut gpui::TestAppContext,
    ) {
        let sent = super::super::test_support::capture_terminal_input(app, |pane, cx, _| {
            for shortcut in ["shift-insert", "ctrl-shift-v"] {
                let script = "first\nsecond\n";
                cx.update(|_, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(script.into()))
                });
                let keystroke = gpui::Keystroke::parse(shortcut).unwrap();
                for is_held in [false, true, true] {
                    cx.simulate_event(KeyDownEvent {
                        keystroke: keystroke.clone(),
                        is_held,
                        prefer_character_input: false,
                    });
                    cx.run_until_parked();
                }
                cx.simulate_event(gpui::KeyUpEvent { keystroke });
                pane.read_with(cx, |view, cx| {
                    let review = view.paste_preview.as_ref().unwrap();
                    assert_eq!(review.input.read(cx).value(), script, "{shortcut}");
                });
                cx.update(|_, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string("edited".into()))
                });
                cx.simulate_keystrokes("ctrl-a");
                cx.simulate_keystrokes(shortcut);
                pane.read_with(cx, |view, cx| {
                    let review = view.paste_preview.as_ref().unwrap();
                    assert_eq!(review.input.read(cx).value(), "edited", "{shortcut}");
                });
                cx.simulate_keystrokes("escape");
                cx.run_until_parked();
            }
        });
        assert!(sent.is_empty());
    }

    #[gpui::test]
    fn closing_find_or_paste_review_keeps_held_keys_out_of_the_shell(
        app: &mut gpui::TestAppContext,
    ) {
        let sent = super::super::test_support::capture_terminal_input(app, |pane, cx, _| {
            for review in [false, true] {
                for key in ["escape", "enter", "backspace"] {
                    pane.update_in(cx, |view, window, cx| {
                        if review {
                            view.paste_text("first\nsecond\n".into(), window, cx);
                            assert!(view.paste_preview.is_some());
                        } else {
                            view.open_search(window, cx);
                            assert!(view.search_origin.is_some());
                        }
                    });
                    cx.run_until_parked();
                    let keystroke = gpui::Keystroke::parse(key).unwrap();
                    for is_held in [false, true, true] {
                        cx.simulate_event(KeyDownEvent {
                            keystroke: keystroke.clone(),
                            is_held,
                            prefer_character_input: false,
                        });
                        if !is_held && key != "escape" {
                            cx.simulate_keystrokes("escape");
                        }
                        cx.run_until_parked();
                        cx.update(|window, cx| assert!(pane.read(cx).focus.is_focused(window)));
                    }
                    cx.simulate_event(gpui::KeyUpEvent { keystroke });
                }
            }
            cx.simulate_keystrokes("escape enter");
        });
        assert_eq!(sent, b"\x1b\r\n");
    }

    #[gpui::test]
    fn search_escape_cancels_unfinished_edits_before_closing_find(app: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (session, _peer) = connected_pair();
        let (pane, ref mut cx) = terminal(app, session, &dir);
        let query = pane.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.open_search(window, cx);
            view.search_input.clone()
        });
        cx.run_until_parked();
        cx.simulate_input("error X");
        cx.simulate_keystrokes("shift-left");
        query.update_in(cx, |input, window, cx| {
            input.replace_and_mark_text_in_range(None, "cuo", None, window, cx);
            assert!(input.is_composing());
        });
        cx.simulate_keystrokes("escape");
        cx.simulate_event(KeyDownEvent {
            keystroke: gpui::Keystroke::parse("escape").unwrap(),
            is_held: true,
            prefer_character_input: false,
        });
        cx.update(|window, cx| {
            assert!(
                pane.read(cx).search_origin.is_some(),
                "Escape closed Find during IME"
            );
            let input = query.read(cx);
            assert!(input.focus_handle().is_focused(window));
            assert!(!input.is_composing());
            assert_eq!(input.value(), "error X");
            assert_eq!(input.selected_text(), Some("X"));
        });
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-v");
        cx.run_until_parked();
        assert!(query.read_with(cx, |input, _| input.is_pasting()));
        cx.simulate_keystrokes("escape");
        cx.update(|_, cx| copy.publish("late".into(), cx));
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(
                pane.read(cx).search_origin.is_some(),
                "Escape closed Find during paste"
            );
            let input = query.read(cx);
            assert!(input.focus_handle().is_focused(window));
            assert!(!input.is_pasting());
            assert_eq!(input.value(), "error X");
            assert_eq!(input.selected_text(), Some("X"));
        });
        cx.simulate_keystrokes("escape");
        cx.update(|window, cx| {
            assert!(pane.read(cx).search_origin.is_none());
            assert!(pane.read(cx).focus.is_focused(window));
        });
    }

    #[gpui::test]
    fn search_scope_click_keeps_the_in_progress_ime_replacement(app: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (first, _first_peer) = connected_pair();
        let (second, _second_peer) = connected_pair();
        let (pane, ref mut cx) = terminal(app, first, &dir);
        let query = pane.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.reconnect(second, cx);
            view.choose_run(1, window, cx);
            view.open_search(window, cx);
            view.search_input.clone()
        });
        for (width, retained) in [(920., true), (352., false)] {
            cx.simulate_resize(gpui::size(px(width), px(500.)));
            cx.run_until_parked();
            cx.simulate_keystrokes("ctrl-a");
            cx.simulate_input("error X");
            cx.simulate_keystrokes("shift-left");
            query.update_in(cx, |input, window, cx| {
                assert_eq!(input.selected_text(), Some("X"));
                input.replace_and_mark_text_in_range(None, "cuo", None, window, cx);
                assert!(input.is_composing());
            });
            cx.run_until_parked();
            let scope = cx.debug_bounds("search-retained-runs").unwrap();
            cx.simulate_click(scope.center(), Default::default());
            cx.run_until_parked();
            assert_eq!(
                pane.read_with(cx, |view, _| view.search_scope.includes_history()),
                retained
            );
            query.update_in(cx, |input, window, cx| {
                assert!(input.focus_handle().is_focused(window));
                assert!(input.is_composing(), "lost composition at {width}px");
                input.replace_text_in_range(None, "错", window, cx);
                assert_eq!(input.value(), "error 错");
            });
        }
    }

    #[gpui::test]
    fn search_bar_preserves_the_query_selection(app: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (session, _peer) = connected_pair();
        let (view, ref mut cx) = terminal(app, session, &dir);
        cx.simulate_resize(gpui::size(px(920.), px(460.)));
        view.update_in(cx, |v, window, cx| {
            window.activate_window();
            v.open_search(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("errorX");
        cx.simulate_keystrokes("shift-left");
        for button in [
            "terminal-search-icon",
            "terminal-search-case",
            "terminal-search-prev",
            "terminal-search-next",
        ] {
            let center = cx.debug_bounds(button).unwrap().center();
            cx.simulate_click(center, Default::default());
            cx.run_until_parked();
            cx.update(|window, cx| {
                let field = view.read(cx).search_input.read(cx);
                assert!(field.focus_handle().is_focused(window), "{button}");
                assert_eq!(field.selected_text(), Some("X"));
            });
        }
        cx.simulate_input("500");
        cx.update(|_, cx| {
            let v = view.read(cx);
            assert!(v.search_case);
            assert_eq!(v.search_input.read(cx).value(), "error500");
        });
        cx.simulate_keystrokes("shift-left");
        cx.update(|window, cx| window.focus_next(cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        assert!(!view.read_with(cx, |v, _| v.search_case));
        cx.run_until_parked();
        cx.simulate_input("3");
        view.read_with(cx, |v, cx| {
            assert_eq!(v.search_input.read(cx).value(), "error503")
        });
        let shell = view.read_with(cx, |v, _| v.bounds.unwrap().center());
        cx.simulate_click(shell, Default::default());
        cx.run_until_parked();
        assert!(cx.update(|window, cx| view.read(cx).focus.is_focused(window)));
        let icon = cx.debug_bounds("terminal-search-icon").unwrap().center();
        cx.simulate_click(icon, Default::default());
        cx.simulate_input("!");
        assert_eq!(
            view.read_with(cx, |v, cx| v.search_input.read(cx).value().to_owned()),
            "error503!"
        );
    }

    #[test]
    fn frame_motion_respects_scroll_boundaries_and_copies_the_release_endpoint() {
        let mut term = rustterm::terminal::Terminal::new(16, 2, 8);
        term.feed(b"one\r\ntwo\r\nthree\r\nabcdef");
        let mut motion = FrameMotion::default();
        let mut emitted = Vec::new();
        for delta in [-1., -2., 0.25, 0.5] {
            emitted.extend(motion.push(Motion::Scroll(delta)));
        }
        emitted.extend(motion.pending.take());
        assert_eq!(emitted, [Motion::Scroll(-3.), Motion::Scroll(0.75)]);
        for m in emitted {
            if let Motion::Scroll(delta) = m {
                term.scroll_fractional(delta);
            }
        }
        assert_eq!(term.snapshot().scroll_fraction, 0.25);
        term.scroll_fractional(-1.);
        term.begin_selection_at(
            SelectionPoint::new(0, 1, SelectionSide::Left),
            SelectionKind::Character,
            false,
        );
        for col in [1, 4, 2] {
            assert!(
                motion
                    .push(Motion::Selection(SelectionPointer {
                        column: col as f32 + 0.75,
                        row: 1.,
                    }))
                    .is_none()
            );
        }
        let Some(Motion::Selection(released)) = motion.pending.take() else {
            panic!("release lost")
        };
        term.drag_selection(released);
        assert_eq!(term.selected_text().as_deref(), Some("abc"));
    }

    #[test]
    fn focus_click_preserves_a_range_while_double_click_shift_and_drag_have_their_normal_meaning() {
        let plain = Modifiers::default();
        assert_eq!(
            selection_intent(false, true, 1, plain, false),
            SelectionIntent::Preserve
        );
        assert_eq!(
            selection_intent(false, true, 2, plain, false),
            SelectionIntent::New
        );
        assert_eq!(
            selection_intent(true, true, 1, plain, false),
            SelectionIntent::New
        );
        assert_eq!(
            selection_intent(false, false, 1, plain, false),
            SelectionIntent::New
        );
        let shift = Modifiers {
            shift: true,
            ..plain
        };
        assert_eq!(
            selection_intent(false, true, 1, shift, false),
            SelectionIntent::Extend
        );
        assert_eq!(
            selection_intent(true, false, 1, shift, false),
            SelectionIntent::Extend
        );
        let origin = gpui::point(px(10.), px(10.));
        let cell = SelectionPoint::new(1, 0, SelectionSide::Left);
        let mut drag = SelectionDrag::new(
            cell,
            origin,
            SelectionKind::Character,
            SelectionIntent::Preserve,
        );
        assert!(!drag.update(SelectionMotion::Move, cell, 1));
        drag.pointer = origin + gpui::point(px(1.), px(0.));
        assert!(!drag.update(SelectionMotion::Move, cell, 2));
        assert_eq!(drag.finish(), SelectionFinish::Keep);
        drag.pointer = origin + gpui::point(px(0.), px(10.));
        assert!(drag.update(SelectionMotion::Move, cell, 2));
        assert_eq!(drag.finish(), SelectionFinish::Copy);
        let click =
            SelectionDrag::new(cell, origin, SelectionKind::Character, SelectionIntent::New);
        assert_eq!(click.finish(), SelectionFinish::Anchor);
        let shift_click = SelectionDrag::new(
            cell,
            origin,
            SelectionKind::Character,
            SelectionIntent::Extend,
        );
        assert_eq!(shift_click.finish(), SelectionFinish::Copy);
    }

    #[test]
    fn pointer_hit_testing_uses_glyph_midpoints_including_wide_characters_and_wrap_padding() {
        use SelectionSide::{Left, Right};
        use rustterm::terminal::Terminal;
        let mut terminal = Terminal::new(8, 4, 30);
        terminal.feed("a中😀e\u{301}".as_bytes());
        let snapshot = terminal.snapshot();
        for (x, column, side) in [
            (4., 0, Left),
            (5., 0, Right),
            (19., 1, Left),
            (20., 2, Right),
            (39., 3, Left),
            (40., 4, Right),
        ] {
            assert_eq!(
                selection_pointer(x, 1., 10., 20.).hit(&snapshot),
                Some(SelectionPoint::new(column, 0, side))
            );
        }
        terminal.begin_selection_at(
            selection_pointer(20., 1., 10., 20.).hit(&snapshot).unwrap(),
            SelectionKind::Character,
            false,
        );
        terminal.drag_selection(selection_pointer(56., 1., 10., 20.));
        assert_eq!(terminal.selected_text().as_deref(), Some("😀e\u{301}"));
        terminal.feed(b"\x1bc1234567");
        terminal.feed("中".as_bytes());
        assert_eq!(
            selection_pointer(79., 1., 10., 20.).hit(&terminal.snapshot()),
            Some(SelectionPoint::new(6, 0, Right))
        );
    }

    #[test]
    fn fractional_scroll_hit_testing_tracks_the_partially_visible_rows() {
        let mut terminal = rustterm::terminal::Terminal::new(16, 3, 20);
        terminal.feed(b"zero\r\none\r\ntwo\r\nthree\r\nfour");
        terminal.scroll_fractional(0.5);
        let snapshot = terminal.snapshot();
        for (y, row) in [(0., 0), (9., 0), (10., 1), (30., 2), (59., 3)] {
            assert_eq!(
                selection_pointer(0., y, 8., 20.)
                    .hit(&snapshot)
                    .unwrap()
                    .row,
                row
            );
        }
        let start = selection_pointer(0., 59., 8., 20.).hit(&snapshot).unwrap();
        let end = selection_pointer(32., 59., 8., 20.).hit(&snapshot).unwrap();
        terminal.begin_selection_at(start, SelectionKind::Character, false);
        terminal.update_selection_at(end);
        assert_eq!(terminal.selected_text().as_deref(), Some("four"));
    }

    #[test]
    fn drag_scroll_is_reachable_inside_the_window_and_does_not_start_on_click_or_horizontal_selection()
     {
        use gpui::{point, size};
        let bounds = Bounds::new(point(px(50.), px(100.)), size(px(500.), px(400.)));
        let origin = point(px(200.), px(300.));
        let drag = SelectionDrag::new(
            SelectionPoint::new(10, 10, SelectionSide::Left),
            origin,
            SelectionKind::Character,
            SelectionIntent::New,
        );
        let distance = |y| drag.scroll_distance(point(origin.x, px(y)), bounds, px(20.));
        assert_eq!(distance(300.), 0.);
        let near = distance(139.);
        let edge = distance(100.);
        let outside = distance(40.);
        assert!(
            near > 0.,
            "edge scrolling must start before the pointer leaves a maximized window"
        );
        assert!(edge > near && outside > edge);
        assert_eq!(distance(461.), -near);
        assert_eq!(distance(500.), -edge);
        assert_eq!(distance(560.), -outside);
        for kind in [
            SelectionKind::Character,
            SelectionKind::Word,
            SelectionKind::Line,
        ] {
            let origin = point(px(200.), px(490.));
            let drag = SelectionDrag::new(
                SelectionPoint::new(10, 19, SelectionSide::Left),
                origin,
                kind,
                SelectionIntent::New,
            );
            assert_eq!(drag.scroll_distance(origin, bounds, px(20.)), 0.);
            assert_eq!(
                drag.scroll_distance(point(px(400.), origin.y), bounds, px(20.)),
                0.
            );
            assert_eq!(
                drag.scroll_distance(point(origin.x, px(489.)), bounds, px(20.)),
                0.
            );
            assert_eq!(
                drag.scroll_distance(point(origin.x, px(480.)), bounds, px(20.)),
                0.,
                "moving inward must not scroll outward"
            );
            assert!(drag.scroll_distance(point(origin.x, px(495.)), bounds, px(20.)) < 0.);
        }
    }

    #[test]
    fn drag_autoscroll_tracks_distance_and_elapsed_time_without_catching_up_after_a_pause() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let travel = |distance, interval: u64| {
            let mut scroll = DragScroll::default();
            assert_eq!(scroll.step(distance, start), 0);
            (1..=960 / interval)
                .map(|tick| scroll.step(distance, start + Duration::from_millis(tick * interval)))
                .sum::<i32>()
        };
        let near = travel(0.1, 16);
        let far = travel(6., 16);
        assert!((3..=5).contains(&near), "near edge: {near}");
        assert!(far > near * 5 && far <= 120);
        assert!((far - travel(6., 8)).abs() <= 1);
        assert_eq!(travel(-6., 16), -far);

        let mut scroll = DragScroll::default();
        assert_eq!(scroll.step(100., start), 0);
        assert!((1..=12).contains(&scroll.step(100., start + Duration::from_secs(30))));
        assert_eq!(scroll.step(-100., start + Duration::from_secs(31)), 0);
        assert_eq!(scroll.step(0., start + Duration::from_secs(32)), 0);
        assert_eq!(scroll.step(100., start + Duration::from_secs(33)), 0);
    }

    #[test]
    fn enclosed_selection_keeps_the_entire_alt_gesture_local() {
        let alt = Modifiers {
            alt: true,
            ..Modifiers::default()
        };
        for mouse_reporting in [false, true] {
            for archived in [false, true] {
                for shift in [false, true] {
                    let modifiers = Modifiers { shift, ..alt };
                    for (clicks, kind) in [
                        (1, SelectionKind::Character),
                        (2, SelectionKind::Enclosed),
                        (3, SelectionKind::Line),
                    ] {
                        assert_eq!(
                            local_selection_kind(clicks, modifiers, mouse_reporting, archived),
                            Some(kind),
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn selection_gestures_preserve_words_lines_and_application_mouse_input() {
        for (clicks, kind) in [
            (1, SelectionKind::Character),
            (2, SelectionKind::Word),
            (3, SelectionKind::Line),
        ] {
            let plain = Modifiers::default();
            assert_eq!(
                local_selection_kind(clicks, plain, false, false),
                Some(kind)
            );
            assert_eq!(local_selection_kind(clicks, plain, true, true), Some(kind));
            assert_eq!(local_selection_kind(clicks, plain, true, false), None);
            assert_eq!(
                local_selection_kind(
                    clicks,
                    Modifiers {
                        shift: true,
                        ..plain
                    },
                    true,
                    false
                ),
                Some(kind),
            );
        }
        for modifiers in [
            Modifiers {
                alt: true,
                control: true,
                ..Modifiers::default()
            },
            Modifiers {
                alt: true,
                platform: true,
                ..Modifiers::default()
            },
        ] {
            assert_eq!(local_selection_kind(2, modifiers, true, false), None);
            assert_eq!(
                local_selection_kind(2, modifiers, false, false),
                Some(SelectionKind::Word)
            );
        }
    }

    #[test]
    fn multi_click_release_at_a_row_boundary_copies_only_the_pressed_text() {
        let mut terminal = rustterm::terminal::Terminal::new(20, 3, 16);
        terminal.feed(b"alpha\r\nbeta");
        let press = gpui::point(px(10.), px(19.5));
        for kind in [SelectionKind::Word, SelectionKind::Line] {
            let mut drag = SelectionDrag::new(
                SelectionPoint::new(1, 0, SelectionSide::Left),
                press,
                kind,
                SelectionIntent::New,
            );
            terminal.begin_selection(1, 0, kind);
            for (y, expected) in [(20.5, "alpha"), (28., "alpha\nbeta")] {
                drag.pointer = gpui::point(press.x, px(y));
                if drag.update(
                    SelectionMotion::Release,
                    SelectionPoint::new(1, 1, SelectionSide::Left),
                    terminal.snapshot().version,
                ) {
                    terminal.update_selection(1, 1);
                }
                assert_eq!(drag.finish(), SelectionFinish::Copy);
                assert_eq!(terminal.selected_text().as_deref(), Some(expected));
            }
        }
    }

    #[test]
    fn a_stationary_press_stays_empty_when_output_scrolls_under_the_pointer() {
        let mut terminal = rustterm::terminal::Terminal::new(20, 2, 16);
        terminal.feed(b"alpha\r\nlive");
        terminal.begin_selection(1, 0, SelectionKind::Character);
        let position = gpui::point(px(10.), px(10.));
        let mut drag = SelectionDrag::new(
            SelectionPoint::new(1, 0, SelectionSide::Left),
            position,
            SelectionKind::Character,
            SelectionIntent::New,
        );
        terminal.feed(b"\r\nnext");
        if drag.update(
            SelectionMotion::Release,
            SelectionPoint::new(1, 0, SelectionSide::Left),
            terminal.snapshot().version,
        ) {
            terminal.update_selection(1, 0);
        }
        assert!(!terminal.snapshot().has_selection);
        assert_eq!(terminal.selected_text(), None);
        assert_eq!(drag.finish(), SelectionFinish::Anchor);
    }

    #[test]
    fn selection_drag_coalesces_cell_motion_without_losing_scroll_or_output_updates() {
        let origin = gpui::point(px(20.), px(30.));
        let moved = gpui::point(px(40.), px(30.));
        let mut drag = SelectionDrag::new(
            SelectionPoint::new(2, 3, SelectionSide::Left),
            origin,
            SelectionKind::Character,
            SelectionIntent::New,
        );
        assert!(!drag.update(
            SelectionMotion::Move,
            SelectionPoint::new(2, 3, SelectionSide::Left),
            1
        ));
        assert!(!drag.update(
            SelectionMotion::Move,
            SelectionPoint::new(2, 3, SelectionSide::Left),
            2
        ));
        assert_eq!(drag.finish(), SelectionFinish::Anchor);
        drag.pointer = moved;
        assert!(drag.update(
            SelectionMotion::Move,
            SelectionPoint::new(4, 3, SelectionSide::Left),
            2
        ));
        assert_eq!(drag.finish(), SelectionFinish::Copy);
        assert!(!drag.update(
            SelectionMotion::Move,
            SelectionPoint::new(4, 3, SelectionSide::Left),
            2
        ));
        assert!(drag.update(
            SelectionMotion::Move,
            SelectionPoint::new(4, 3, SelectionSide::Left),
            3
        ));
        assert!(drag.update(
            SelectionMotion::Scroll,
            SelectionPoint::new(4, 3, SelectionSide::Left),
            3
        ));
        assert!(!drag.update(
            SelectionMotion::Move,
            SelectionPoint::new(4, 3, SelectionSide::Left),
            3
        ));
    }

    #[test]
    fn selection_drag_ignores_click_jitter_without_delaying_word_or_enclosed_selection() {
        let origin = gpui::point(px(29.5), px(39.5));
        let mut drag = SelectionDrag::new(
            SelectionPoint::new(2, 3, SelectionSide::Left),
            origin,
            SelectionKind::Character,
            SelectionIntent::New,
        );
        let jitter = gpui::point(px(30.5), px(40.5));
        drag.pointer = jitter;
        assert!(!drag.update(
            SelectionMotion::Move,
            SelectionPoint::new(3, 4, SelectionSide::Left),
            1
        ));
        assert_eq!(drag.finish(), SelectionFinish::Anchor);
        drag.pointer = gpui::point(px(33.), px(39.5));
        assert!(drag.update(
            SelectionMotion::Move,
            SelectionPoint::new(3, 3, SelectionSide::Left),
            1
        ));
        assert_eq!(drag.finish(), SelectionFinish::Copy);
        // Once dragging, returning to the starting cell is an intentional selection.
        drag.pointer = origin;
        assert!(drag.update(
            SelectionMotion::Move,
            SelectionPoint::new(2, 3, SelectionSide::Left),
            1
        ));
        for kind in [
            SelectionKind::Word,
            SelectionKind::Enclosed,
            SelectionKind::Line,
        ] {
            let mut drag = SelectionDrag::new(
                SelectionPoint::new(2, 3, SelectionSide::Left),
                origin,
                kind,
                SelectionIntent::New,
            );
            assert!(!drag.update(
                SelectionMotion::Release,
                SelectionPoint::new(2, 3, SelectionSide::Left),
                1
            ));
            assert_eq!(drag.finish(), SelectionFinish::Copy);
        }
    }

    #[test]
    fn meta_input_preserves_layout_caps_lock_and_keypad_text() {
        let mut key = gpui::Keystroke {
            modifiers: Modifiers {
                alt: true,
                ..Modifiers::default()
            },
            key: "c".into(),
            key_char: Some("C".into()),
        };
        assert_eq!(meta_input(&key), Some("C"));
        key.key_char = Some("ç".into());
        assert_eq!(meta_input(&key), Some("ç"));
        key.key = "decimal".into();
        key.key_char = Some(",".into());
        assert_eq!(meta_input(&key), Some(","));
        key.key = "left".into();
        key.key_char = None;
        assert!(meta_input(&key).is_none());
        key.key_char = Some("\r".into());
        assert!(meta_input(&key).is_none());
        key.key_char = Some("@".into());
        key.modifiers.control = true;
        assert!(meta_input(&key).is_none());
        key.modifiers.control = false;
        key.modifiers.platform = true;
        assert!(meta_input(&key).is_none());
        key.modifiers.platform = false;
        key.modifiers.alt = false;
        assert!(meta_input(&key).is_none());
    }

    #[test]
    fn wheel_keeps_fractional_axes_independent() {
        let mut wheel = WheelState::default();
        let cell = Point {
            x: px(8.),
            y: px(16.),
        };
        let delta = ScrollDelta::Pixels(Point {
            x: px(4.),
            y: px(-4.),
        });
        assert_eq!(
            wheel.steps(delta, cell, WheelTarget::Mouse),
            Point { x: 0, y: 0 }
        );
        assert_eq!(
            wheel.steps(delta, cell, WheelTarget::Mouse),
            Point { x: 1, y: 0 }
        );
        assert_eq!(
            wheel.steps(delta, cell, WheelTarget::Mouse),
            Point { x: 0, y: 0 }
        );
        assert_eq!(
            wheel.steps(delta, cell, WheelTarget::Mouse),
            Point { x: 1, y: -1 }
        );
    }

    #[test]
    fn local_history_never_turns_horizontal_input_into_vertical_scroll() {
        let mut wheel = WheelState::default();
        let cell = Point {
            x: px(8.),
            y: px(16.),
        };
        let horizontal = ScrollDelta::Lines(Point { x: 2., y: 0. });
        assert_eq!(
            wheel.steps(horizontal, cell, WheelTarget::History),
            Point { x: 0, y: 0 }
        );
        let fractional = ScrollDelta::Lines(Point { x: 0.75, y: 0.75 });
        assert_eq!(
            wheel.steps(fractional, cell, WheelTarget::History),
            Point { x: 0, y: 0 }
        );
        // Switching between mouse reporting and local history starts a fresh
        // accumulator instead of forwarding a prior mode's partial gesture.
        assert_eq!(
            wheel.steps(fractional, cell, WheelTarget::Mouse),
            Point { x: 0, y: 0 }
        );
        assert_eq!(
            wheel.steps(fractional, cell, WheelTarget::Mouse),
            Point { x: 1, y: 1 }
        );
        assert_eq!(
            wheel.steps(fractional, cell, WheelTarget::History),
            Point { x: 0, y: 0 }
        );
    }

    #[test]
    fn alternate_scroll_does_not_reuse_history_or_mouse_gestures() {
        let mut wheel = WheelState::default();
        let cell = Point {
            x: px(8.),
            y: px(16.),
        };
        let fractional = ScrollDelta::Lines(Point { x: 0.75, y: 0.75 });
        assert_eq!(
            wheel.steps(fractional, cell, WheelTarget::History),
            Point { x: 0, y: 0 }
        );
        assert_eq!(
            wheel.steps(fractional, cell, WheelTarget::Alternate),
            Point { x: 0, y: 0 }
        );
        assert_eq!(
            wheel.steps(fractional, cell, WheelTarget::Alternate),
            Point { x: 0, y: 1 }
        );
        assert_eq!(
            wheel.steps(fractional, cell, WheelTarget::Mouse),
            Point { x: 0, y: 0 }
        );
        assert_eq!(
            wheel.steps(fractional, cell, WheelTarget::History),
            Point { x: 0, y: 0 }
        );
    }

    #[gpui::test]
    fn keypad_zoom_stays_local_in_the_terminal_and_find(app: &mut gpui::TestAppContext) {
        let sent = super::super::test_support::capture_terminal_input(app, |pane, cx, _| {
            let initial = pane.read_with(cx, |view, _| view.font_size);
            cx.simulate_keystrokes("ctrl-add");
            pane.read_with(cx, |view, _| assert_eq!(view.font_size, initial + 1.));
            cx.simulate_keystrokes("ctrl-shift-f");
            cx.simulate_keystrokes("ctrl-subtract");
            cx.update(|window, cx| {
                let view = pane.read(cx);
                assert!(view.search_input.read(cx).focus_handle().is_focused(window));
                assert_eq!(view.font_size, initial);
            });
            cx.simulate_keystrokes("escape");
        });
        assert!(sent.is_empty());
    }

    #[gpui::test]
    fn pinch_after_typing_zooms_only_the_terminal_and_cancels_cleanly(
        app: &mut gpui::TestAppContext,
    ) {
        use gpui::TouchPhase::*;
        let sent = super::super::test_support::capture_terminal_input(app, |view, cx, _peer| {
            let position = view.read_with(cx, |v, _| v.bounds.unwrap().center());
            cx.simulate_keystrokes("a");
            view.update(&mut cx.cx, |v, _| v.set_font_size(16.));
            let mut pinch = |phase, delta| {
                cx.simulate_event(gpui::PinchEvent {
                    position,
                    delta,
                    phase,
                    ..Default::default()
                });
                view.read_with(cx, |v, _| v.font_size)
            };
            assert_eq!(pinch(Started, 0.), 16.);
            for _ in 0..10 {
                pinch(Moved, 0.01);
            }
            assert_eq!(pinch(Ended, 0.), 18.);
            pinch(Started, 0.);
            assert_eq!(pinch(Moved, -0.5), 9.);
            assert_eq!(pinch(Cancelled, 0.), 18.);
            pinch(Started, 0.);
            assert_eq!(pinch(Moved, 2.), 40.);
            let back_to_thirty_percent = if cfg!(target_os = "linux") {
                -2.7
            } else {
                -0.9
            };
            assert_eq!(pinch(Moved, back_to_thirty_percent), 8.);
            assert_eq!(pinch(Ended, 0.), 8.);
        });
        assert_eq!(sent, b"a");
    }

    #[test]
    fn pinch_without_movement_preserves_fractional_font_sizes() {
        let mut wheel = WheelState::default();
        let mut size = 13.5;
        for phase in [TouchPhase::Started, TouchPhase::Ended] {
            size = wheel.pinch(
                &PinchEvent {
                    phase,
                    ..Default::default()
                },
                size,
            );
            assert_eq!(size, 13.5);
        }
    }

    #[test]
    fn reversing_wheel_zoom_responds_to_the_first_full_step() {
        let mut wheel = WheelState::default();
        let pixels = |y| ScrollDelta::Pixels(gpui::point(px(0.), px(y)));
        assert_eq!(wheel.zoom(pixels(60.), 14.), 15.);
        assert_eq!(wheel.zoom(pixels(-40.), 15.), 14.);
    }

    #[test]
    fn wheel_zoom_handles_mouse_touchpad_and_font_limits() {
        let mut wheel = WheelState::default();
        let lines = |y| ScrollDelta::Lines(Point { x: 0., y });
        assert_eq!(wheel.zoom(lines(3.), 13.), 14.);
        assert_eq!(wheel.zoom(lines(-3.), 13.), 12.);
        assert_eq!(wheel.zoom(lines(3.), 40.), 40.);
        assert_eq!(wheel.zoom(lines(-3.), 8.), 8.);
        assert_eq!(
            wheel.zoom(ScrollDelta::Lines(Point { x: 3., y: 0. }), 13.),
            13.
        );
        let pixels = ScrollDelta::Pixels(Point {
            x: px(0.),
            y: px(10.),
        });
        for _ in 0..3 {
            assert_eq!(wheel.zoom(pixels, 13.), 13.);
        }
        assert_eq!(wheel.zoom(pixels, 13.), 14.);
    }

    #[test]
    fn wheel_zoom_does_not_share_partial_gestures_with_terminal_scrolling() {
        let cell = Point {
            x: px(8.),
            y: px(16.),
        };
        let delta = ScrollDelta::Lines(Point { x: 0., y: 0.75 });
        for target in [
            WheelTarget::History,
            WheelTarget::Mouse,
            WheelTarget::Alternate,
        ] {
            let mut wheel = WheelState::default();
            assert_eq!(wheel.steps(delta, cell, target).y, 0);
            assert_eq!(wheel.zoom(delta, 13.), 13.);
            assert_eq!(wheel.steps(delta, cell, target).y, 0);
            assert_eq!(wheel.steps(delta, cell, target).y, 1);
        }
    }

    #[gpui::test]
    fn native_altgr_sends_only_the_composed_text_to_the_terminal(app: &mut gpui::TestAppContext) {
        let sent = captured_input(app, |cx| {
            let mut keystroke = gpui::Keystroke::parse("ctrl-alt-7").unwrap();
            keystroke.key_char = Some("`".into());
            cx.simulate_event(KeyDownEvent {
                keystroke,
                is_held: false,
                prefer_character_input: true,
            });
            cx.simulate_input("è");
        });
        assert_eq!(sent, "è".as_bytes());
    }

    #[test]
    fn alt_gr_preserves_the_text_payload_instead_of_the_shortcut_key() {
        let mut key = gpui::Keystroke {
            modifiers: Modifiers {
                control: true,
                alt: true,
                shift: true,
                ..Modifiers::default()
            },
            key: "t".into(),
            key_char: Some("Þ".into()),
        };
        // The normalized shortcut key can name a local action, while the text
        // payload is the actual character produced by the keyboard layout.
        assert_eq!(alt_gr_text(&key), Some("Þ"));
        key.key = "left".into();
        key.key_char = None;
        assert_eq!(alt_gr_text(&key), None); // Keep Ctrl+Alt+Left as protocol input.
        key.key = "a".into();
        key.key_char = Some("A".into());
        key.modifiers.control = false;
        key.modifiers.alt = false;
        assert_eq!(alt_gr_text(&key), None); // GPUI commits ordinary text once.
        key.modifiers.control = true;
        key.modifiers.alt = true;
        key.modifiers.platform = true;
        assert_eq!(alt_gr_text(&key), None); // Desktop shortcuts remain local.
    }
}
