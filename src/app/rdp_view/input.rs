use super::clipboard::{ClipboardRead, Feedback};
use super::*;
use crate::app::text_input::alt_gr_text;
use gpui::{
    ClipboardEntry, ClipboardItem, DispatchPhase, EntityInputHandler, KeyDownEvent, KeyUpEvent,
    Keystroke, Modifiers, ModifiersChangedEvent, MouseButton, MouseMoveEvent, ScrollDelta,
    ScrollEvent, UTF16Selection, point, px, size,
};
use rustterm::i18n::messages as i18n_key;

#[cfg(any(windows, test))]
pub(super) mod win32_wheel;

const MAX_TEXT_BYTES: usize = 64 * 1024;
const MAX_PASTE_REPEATS: usize = 32;
pub(super) const DESKTOP_MOUSE_BUTTONS: &[(MouseButton, RdpMouseButton)] = &[
    (MouseButton::Left, RdpMouseButton::Left),
    (MouseButton::Right, RdpMouseButton::Right),
    (MouseButton::Middle, RdpMouseButton::Middle),
    (
        MouseButton::Navigate(gpui::NavigationDirection::Back),
        RdpMouseButton::Back,
    ),
    (
        MouseButton::Navigate(gpui::NavigationDirection::Forward),
        RdpMouseButton::Forward,
    ),
];

#[derive(Debug, PartialEq, Eq)]
enum EndShortcut {
    Send,
    Consume,
}

fn toolbar_shortcut(event: &KeyDownEvent, fullscreen: bool, pressed_keys: &BTreeSet<u16>) -> bool {
    fullscreen
        && event.keystroke.key == "home"
        && event.keystroke.modifiers == (Modifiers::control() | Modifiers::alt())
        && alt_gr_text(&event.keystroke).is_none()
        && !event.is_held
        && !pressed_keys.contains(&0xe047)
}

fn end_shortcut(
    event: &KeyDownEvent,
    end_consumed: &mut bool,
    pressed_keys: &BTreeSet<u16>,
) -> Option<EndShortcut> {
    let key = &event.keystroke;
    if key.key != "end" {
        return None;
    }
    // RDS maps Ctrl+Alt+End to one secure-attention action. Once triggered,
    // repeats still belong to that action even if Ctrl or Alt is released first.
    if *end_consumed {
        return Some(EndShortcut::Consume);
    }
    if key.modifiers != (Modifiers::control() | Modifiers::alt())
        || alt_gr_text(key).is_some()
        || event.is_held
        || pressed_keys.contains(&0xe04f)
    {
        return None;
    }
    *end_consumed = true;
    Some(EndShortcut::Send)
}

fn release_end_shortcut(key: &str, end_consumed: &mut bool) -> bool {
    key == "end" && std::mem::take(end_consumed)
}

fn secure_attention_keys(held: &BTreeSet<u16>) -> impl Iterator<Item = (u16, bool)> + use<> {
    let control = !held.contains(&0x1d) && !held.contains(&0xe01d);
    let alt = !held.contains(&0x38) && !held.contains(&0xe038);
    let release_delete = !held.contains(&0xe053);
    [
        (0x1d, true, control),
        (0x38, true, alt),
        (0xe053, true, true),
        (0xe053, false, release_delete),
        (0x38, false, alt),
        (0x1d, false, control),
    ]
    .into_iter()
    .filter_map(|(key, pressed, send)| send.then_some((key, pressed)))
}

type ModifierState = (u16, fn(Modifiers) -> bool);
const MODIFIERS: [ModifierState; 4] = [
    (0x1d, |m| m.control),
    (0x38, |m| m.alt),
    (0x2a, |m| m.shift),
    (0xe05b, |m| m.platform),
];

fn captures_drag(buttons: &[RdpMouseButton], window_active: bool, input_enabled: bool) -> bool {
    !buttons.is_empty() && window_active && input_enabled
}

fn is_modifier(key: &str) -> bool {
    matches!(
        key,
        "control" | "ctrl" | "alt" | "altgr" | "shift" | "super" | "meta" | "cmd" | "fn"
    )
}

// Wayland uses Xwayland for non-text formats. A headless GPUI clipboard
// belongs to the app even if the process inherited a desktop's DISPLAY.
#[cfg(target_os = "linux")]
fn has_x11_clipboard(cx: &App) -> bool {
    matches!(cx.compositor_name(), "X11" | "Wayland")
}

fn read_native_clipboard(
    cx: &App,
    cancel: Arc<AtomicBool>,
    files: bool,
    sequence: Option<u32>,
) -> Task<file_clipboard::SelectionRead> {
    #[cfg(target_os = "linux")]
    if !has_x11_clipboard(cx) {
        return Task::ready(Err(file_clipboard::ReadError::Unavailable));
    }
    cx.background_executor()
        .spawn(async move { file_clipboard::read(cancel, files, sequence) })
}

fn clipboard_text(item: Option<ClipboardItem>) -> ClipboardRead {
    let Some(item) = item else {
        return Ok(None);
    };
    let mut text: Option<String> = None;
    for entry in item.into_entries() {
        let ClipboardEntry::String(entry) = entry else {
            continue;
        };
        let value = entry.into_text();
        let existing = text.as_ref().map_or(0, String::len);
        if value.len() > rustterm::rdp::MAX_CLIPBOARD_BYTES.saturating_sub(existing) {
            return Err(i18n_key::RDP_CLIPBOARD_TEXT_IS_LIMITED_TO_1_MIB);
        }
        if value.contains('\0') {
            return Err(i18n_key::RDP_CLIPBOARD_TEXT_CANNOT_CONTAIN_NUL_CHARACTERS);
        }
        if let Some(text) = &mut text {
            text.push_str(&value);
        } else {
            text = Some(value);
        }
    }
    Ok(text)
}

pub(super) fn copy_shortcut(key: &str, mods: Modifiers) -> bool {
    (mods == Modifiers::control() && matches!(key, "c" | "x" | "insert"))
        || (mods == (Modifiers::control() | Modifiers::shift()) && key == "c")
}

// X11 can repeat a press without marking it held. Forward the key normally,
// but only start a clipboard request on the first press.
pub(super) fn starts_remote_copy(event: &KeyDownEvent, pressed: &BTreeSet<u16>) -> bool {
    let key = &event.keystroke;
    !event.is_held
        && copy_shortcut(&key.key, key.modifiers)
        && scancode(&key.key).is_some_and(|code| !pressed.contains(&code))
}

pub(super) fn paste_shortcut(
    key: &str,
    mods: Modifiers,
    clipboard: bool,
) -> Option<RdpPasteShortcut> {
    if !clipboard {
        return None;
    }
    match key {
        "v" if mods == (Modifiers::control() | Modifiers::shift()) => {
            Some(RdpPasteShortcut::CtrlShiftV)
        }
        "v" if mods == Modifiers::control() => Some(RdpPasteShortcut::CtrlV),
        "insert" if mods == Modifiers::shift() => Some(RdpPasteShortcut::ShiftInsert),
        _ => None,
    }
}

pub(super) fn modifier_changes(
    previous: Modifiers,
    current: Modifiers,
    remote_keys: &BTreeSet<u16>,
    forward_presses: bool,
) -> [Option<(u16, bool)>; 4] {
    MODIFIERS.map(|(scancode, active)| {
        let pressed = active(current);
        let held = remote_keys.contains(&scancode);
        // A local shortcut or Unicode commit may deliberately release a key
        // that is still physically held. Only a new press may restore it here.
        ((!pressed && held) || (pressed && !held && !active(previous) && forward_presses))
            .then_some((scancode, pressed))
    })
}

pub(super) fn window_wheel_deltas(
    event: &ScrollEvent,
    remainder: &mut (f32, f32),
    _window: &Window,
) -> [(bool, i16); 2] {
    #[cfg(windows)]
    if let ScrollDelta::Lines(lines) = event.delta {
        return win32_wheel::deltas(
            win32_wheel::hwnd(_window),
            lines,
            win32_wheel::scroll_amount,
        );
    }
    wheel_deltas(event.delta, event.modifiers.shift && is_x11(), remainder)
}

fn wheel_deltas(
    delta: ScrollDelta,
    x11_shift: bool,
    remainder: &mut (f32, f32),
) -> [(bool, i16); 2] {
    // GPUI's Linux backend emits three lines per detent; Windows expects 120 units.
    let (horizontal, vertical) = match delta {
        // GPUI's X11 backend places physical Y in X when Shift is held. The
        // remote application receives Shift separately and interprets it there.
        ScrollDelta::Lines(delta) if x11_shift => (0., delta.x * 40.),
        ScrollDelta::Lines(delta) => (-delta.x * 40., delta.y * 40.),
        ScrollDelta::Pixels(delta) => (-f32::from(delta.x) * 3., f32::from(delta.y) * 3.),
    };
    // GPUI deltas move content; Windows horizontal wheel units point to the right.
    // Keep independent fractions, and let rustrdp split the signed 9-bit wire events.
    let take = |remainder: &mut f32, delta: f32| {
        *remainder += delta;
        let units = remainder
            .trunc()
            .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
        *remainder -= f32::from(units);
        units
    };
    [
        (false, take(&mut remainder.1, vertical)),
        (true, take(&mut remainder.0, horizontal)),
    ]
}

fn local_pan_delta(delta: ScrollDelta, horizontal: bool) -> (f32, f32) {
    let delta = delta.pixel_delta(px(40.));
    // GPUI already maps Shift+wheel onto x. The explicit pan chord chooses the
    // destination axis; it is not a second Shift conversion for remote input.
    let distance = if delta.y != px(0.) { delta.y } else { delta.x };
    if horizontal {
        (f32::from(distance), 0.)
    } else {
        (0., f32::from(distance))
    }
}

impl RdpView {
    #[cfg(not(target_os = "linux"))]
    pub(super) fn auxiliary_keyboard_focused(&self) -> bool {
        false
    }

    fn desktop_clipboard_focused(&self, window: &Window) -> bool {
        self.auxiliary_keyboard_focused()
            || (window.is_window_active() && self.focus.is_focused(window))
    }

    pub(super) fn release_input(&mut self) {
        self.relative.release();
        #[cfg(any(windows, target_os = "linux"))]
        self.touch.deactivate();
        #[cfg(windows)]
        if let super::control::KeyboardControl::Active(capture) = &self.control {
            capture.reset_system_shortcuts();
        }
        self.cancel_file_clipboard_read();
        // A consumed paste may still be waiting for the remote clipboard ACK
        // even when no physical key is held. Blur cancels that operation too.
        if let Some(sender) = &self.sender
            && let Err(error) = sender.try_send(RdpCommand::ReleaseAll)
            && error != rustterm::rdp::RdpError::Disconnected
        {
            self.window_state
                .record(error.diagnostic_code(), self.index);
            if error != rustterm::rdp::RdpError::InputBusy {
                sender.close();
            }
        }
        self.pressed_keys.clear();
        self.consumed_end = false;
        self.pressed_buttons.clear();
        self.wheel_remainder = (0., 0.);
        self.preedit.clear();
        self.preedit_selection = 0..0;
    }

    pub(super) fn reactivate_keyboard(&mut self, window: &Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "linux")]
        if self.reactivate_monitor_keyboard(cx) {
            return;
        }
        if !self.remote_input_enabled()
            || !window.is_window_active()
            || !self.focus.is_focused(window)
        {
            self.keyboard.reset_snapshot();
            return;
        }
        // Reactivation cleared the server's pressed keys. Start an ordered input
        // generation with the current locks and modifiers, without replaying text.
        self.release_input();
        let modifiers = window.modifiers();
        self.physical_modifiers = modifiers;
        if self.begin_keyboard_sync(window, cx) {
            self.sync_modifiers(modifiers, cx);
            #[cfg(windows)]
            self.notify_forwarded_modifiers();
        }
    }

    fn sync_modifiers(&mut self, modifiers: Modifiers, cx: &mut Context<Self>) -> bool {
        for (scancode, active) in MODIFIERS {
            let pressed = active(modifiers) && (scancode != 0xe05b || self.system_keys_via_gpui());
            if self.pressed_keys.contains(&scancode) != pressed {
                if !self.send(RdpCommand::Key { scancode, pressed }, cx) {
                    return false;
                }
                if pressed {
                    self.pressed_keys.insert(scancode);
                } else {
                    self.pressed_keys.remove(&scancode);
                }
            }
        }
        #[cfg(windows)]
        self.notify_forwarded_modifiers();
        true
    }

    pub(super) fn send_secure_attention(&mut self, cx: &mut Context<Self>) {
        for (scancode, pressed) in secure_attention_keys(&self.pressed_keys) {
            if !self.send(RdpCommand::Key { scancode, pressed }, cx) {
                break;
            }
        }
    }

    pub(super) fn modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.focus.is_focused(window) {
            return;
        }
        let modifiers = event.modifiers;
        let previous = std::mem::replace(&mut self.physical_modifiers, modifiers);
        if self.captures_keyboard() && !self.system_keys_via_gpui() {
            #[cfg(windows)]
            self.observe_native_gesture(previous, modifiers);
            if !self.preedit.is_empty() || !self.physical_buttons.is_empty() {
                self.release_gesture.interrupt();
            }
            if self.release_gesture.modifiers_changed(previous, modifiers) {
                self.release_control(cx);
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            if !modifiers.modified() && self.preedit.is_empty() && self.physical_buttons.is_empty()
            {
                self.release_gesture.reset();
            }
        }
        if self.has_native_capture() {
            self.poll_control(window, cx);
        }
        let forward_presses =
            self.remote_input_enabled() && window.is_window_active() && self.preedit.is_empty();
        for (scancode, pressed) in
            modifier_changes(previous, modifiers, &self.pressed_keys, forward_presses)
                .into_iter()
                .flatten()
        {
            if scancode == 0xe05b && pressed && !self.system_keys_via_gpui() {
                continue;
            }
            if !self.send(RdpCommand::Key { scancode, pressed }, cx) {
                break;
            }
            if pressed {
                self.pressed_keys.insert(scancode);
            } else {
                self.pressed_keys.remove(&scancode);
            }
        }
        #[cfg(windows)]
        self.notify_forwarded_modifiers();
        if self.remote_input_enabled() {
            self.refresh_keyboard_locks(window, cx);
        }
    }

    #[cfg(windows)]
    fn notify_forwarded_modifiers(&self) {
        if let super::control::KeyboardControl::Active(capture) = &self.control {
            capture.modifiers_forwarded(Modifiers {
                alt: self.pressed_keys.contains(&0x38),
                shift: self.pressed_keys.contains(&0x2a),
                control: self.pressed_keys.contains(&0x1d),
                ..Default::default()
            });
        }
    }

    fn modifiers_released(&mut self, modifiers: Modifiers, cx: &mut Context<Self>) -> bool {
        for (scancode, active) in MODIFIERS {
            if !active(modifiers)
                && self.pressed_keys.remove(&scancode)
                && !self.send(
                    RdpCommand::Key {
                        scancode,
                        pressed: false,
                    },
                    cx,
                )
            {
                return false;
            }
        }
        #[cfg(windows)]
        self.notify_forwarded_modifiers();
        true
    }

    pub(super) fn key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.window_state.is_locked() {
            return;
        }
        if self.menu_key_down(event, window, cx) {
            return;
        }
        if !self.focus.is_focused(window) {
            return;
        }
        let key = &event.keystroke;
        let mods = key.modifiers;
        if !is_modifier(&key.key) && !self.system_keys_via_gpui() {
            self.release_gesture.interrupt();
        }
        let paste = paste_shortcut(&key.key, mods, self.config.clipboard);
        if paste.is_some() {
            self.window_state.record("rdp-paste-shortcut", self.index);
        }
        if !self.preedit.is_empty() || self.window_state.prompts.is_busy() {
            if paste.is_some() {
                self.window_state.record(
                    if self.window_state.prompts.is_busy() {
                        "rdp-paste-blocked-prompt"
                    } else {
                        "rdp-paste-blocked-composition"
                    },
                    self.index,
                );
            }
            return;
        }
        if toolbar_shortcut(event, self.fullscreen, &self.pressed_keys)
            && self.surface_visible()
            && window.is_window_active()
            && !self.closed
        {
            // Keep Home repeats with this shortcut even if Ctrl and Alt are released first.
            self.menu_keys_down
                .insert(MenuKey::from(key.key.as_str()), mods);
            let resume = self.menu_control();
            self.release_control(cx);
            self.toolbar_focus.resume_remote = resume;
            self.toolbar_focus
                .handle(if self.can_switch_desktop() {
                    fullscreen::ToolbarButton::Session
                } else {
                    fullscreen::ToolbarButton::Actions
                })
                .focus(window, cx);
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        // Local workspace shortcuts are available only after releasing control.
        if !self.captures_keyboard() && mods.control && !mods.alt && !mods.platform {
            if let Some(command) = crate::app::pane::PaneCommand::from_key(key) {
                if let Some(action) = command.key_event(event, self.index, &self.window_state, cx) {
                    self.release_input();
                    cx.emit(action);
                }
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            if key.key == "tab" || (mods.shift && key.key == "b") {
                self.release_input();
                return; // Workspace handles tab order and the connection sidebar.
            }
        }
        if !self.remote_input_enabled() {
            if paste.is_some() {
                self.window_state.record("rdp-paste-inactive", self.index);
            }
            return;
        }
        if !self
            .keyboard
            .prioritize_initial_lock_edge(scancode(&key.key))
            && !self.refresh_keyboard_locks(window, cx)
        {
            return;
        }
        if mods.platform && !self.system_keys_via_gpui() {
            return;
        }
        if let Some(shortcut) = end_shortcut(event, &mut self.consumed_end, &self.pressed_keys) {
            if shortcut == EndShortcut::Send && self.sync_modifiers(mods, cx) {
                self.send_secure_attention(cx);
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if let Some(shortcut) = paste {
            if self.window_state.shortcuts.consume(event, window, cx) {
                self.start_clipboard_action(Some(shortcut), window, cx);
            }
            return;
        }
        if self.config.clipboard
            && starts_remote_copy(event, &self.pressed_keys)
            && !self.start_remote_copy(cx)
        {
            return;
        }
        if platform_composes(event) {
            self.sync_modifiers(Modifiers::none(), cx);
            return;
        }
        if let Some(text) = alt_gr_text(key) {
            // GPUI's Linux backends only forward text automatically when the
            // modifiers are a subset of Shift. Deliver AltGr text explicitly.
            self.commit_text(text, cx);
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        // Ordinary typing must reach the Windows keyboard/IME pipeline. Unicode
        // injection bypasses it, so even a remote Chinese IME receives Latin
        // text when the local desktop is using an English keyboard.
        let caps = self
            .keyboard
            .local
            .map_or_else(|| window.capslock().on, |locks| locks.caps_lock);
        if let Some((scancode, mods)) = key_scancode(key, window.modifiers(), caps) {
            // A picker can close on key-down. Repeat only a press that this
            // desktop received, never the local key that dismissed the picker.
            if (!event.is_held || self.pressed_keys.contains(&scancode))
                && self.sync_modifiers(mods, cx)
                && self.send(
                    RdpCommand::Key {
                        scancode,
                        pressed: true,
                    },
                    cx,
                )
            {
                self.pressed_keys.insert(scancode);
            }
            // Stops the platform from also delivering this as committed text.
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    pub(super) fn key_up(
        &mut self,
        event: &KeyUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.menu_key_up(event, window, cx) {
            return;
        }
        if release_end_shortcut(&event.keystroke.key, &mut self.consumed_end) {
            cx.stop_propagation();
        } else if let Some(scancode) = scancode(&event.keystroke.key)
            && self.pressed_keys.remove(&scancode)
        {
            self.send(
                RdpCommand::Key {
                    scancode,
                    pressed: false,
                },
                cx,
            );
            cx.stop_propagation();
        }
        self.modifiers_released(window.modifiers(), cx);
        if self.remote_input_enabled() {
            self.refresh_keyboard_locks(window, cx);
        }
        if !is_modifier(&event.keystroke.key)
            && !window.modifiers().modified()
            && self.preedit.is_empty()
            && self.physical_buttons.is_empty()
        {
            self.release_gesture.reset();
        }
    }

    pub(super) fn track_pointer_button(&mut self, button: RdpMouseButton, pressed: bool) {
        if pressed {
            if !self.physical_buttons.contains(&button) {
                self.physical_buttons.push(button);
            }
        } else {
            self.physical_buttons.retain(|held| *held != button);
        }
        self.update_release_gate();
    }

    pub(super) fn mouse_button(
        &mut self,
        button: RdpMouseButton,
        pressed: bool,
        position: Point<Pixels>,
        modifiers: Modifiers,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(target_os = "linux")]
        if self.touch.promoted(position, Some(pressed)) {
            return;
        }
        self.track_pointer_button(button, pressed);
        if pressed {
            self.interrupt_release_gesture();
        }
        if (!self.remote_input_enabled() || (self.relative.enabled && !self.relative.captured()))
            && pressed
        {
            return;
        }
        if !pressed && !self.pressed_buttons.contains(&button) {
            if self.remote_input_enabled() {
                self.refresh_keyboard_locks(window, cx);
            }
            if !modifiers.modified() && self.preedit.is_empty() && self.physical_buttons.is_empty()
            {
                self.release_gesture.reset();
            }
            return;
        }
        let Some((x, y)) = self.remote_position(position, !pressed) else {
            return;
        };
        if self.remote_input_enabled() && self.preedit.is_empty() {
            if !self.sync_modifiers(modifiers, cx) {
                cx.stop_propagation();
                return;
            }
        } else if !self.modifiers_released(modifiers, cx) {
            cx.stop_propagation();
            return;
        }
        let command = if self.relative.captured() {
            if !self.drain_relative(cx) {
                return;
            }
            RdpCommand::RelativeMouse(rustrdp::RelativeMouse::Button { button, pressed })
        } else {
            RdpCommand::MouseButton {
                button,
                pressed,
                x,
                y,
            }
        };
        if self.send(command, cx) {
            if !self.relative.enabled && self.cursor.move_to((x, y)) {
                cx.notify();
            }
            if pressed {
                if !self.pressed_buttons.contains(&button) {
                    self.pressed_buttons.push(button);
                }
            } else {
                self.pressed_buttons.retain(|held| *held != button);
                if self.remote_input_enabled() {
                    self.refresh_keyboard_locks(window, cx);
                }
            }
        }
        if !modifiers.modified() && self.preedit.is_empty() && self.physical_buttons.is_empty() {
            self.release_gesture.reset();
        }
        cx.stop_propagation();
    }

    pub(super) fn mouse_move(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        #[cfg(target_os = "linux")]
        if self.touch.promoted(position, None) {
            return;
        }
        if !self.relative.enabled
            && self.remote_input_enabled()
            && let Some((x, y)) = self.remote_position(position, !self.pressed_buttons.is_empty())
            && self.cursor.needs_local_move((x, y))
            && self.send(RdpCommand::Pointer { x, y }, cx)
            && self.cursor.move_to((x, y))
        {
            cx.notify();
        }
    }

    // Register during paint. GPUI's element mouse-move listener stops at its
    // hitbox, while a button accepted by the remote desktop owns the whole drag.
    pub(super) fn capture_pointer_drag(
        &self,
        desktop: gpui::Hitbox,
        window: &mut Window,
        cx: &Context<Self>,
    ) {
        let target = cx.weak_entity();
        window.on_mouse_event(move |event: &gpui::MouseUpEvent, phase, window, cx| {
            let Some(&(_, button)) = DESKTOP_MOUSE_BUTTONS
                .iter()
                .find(|(local, _)| *local == event.button)
            else {
                return;
            };
            let Some(target) = target.upgrade() else {
                return;
            };
            if !target.read(cx).physical_buttons.contains(&button) {
                return;
            }
            // Outside releases must reach us before other controls consume them.
            // Inside the desktop, let capture observers (e.g. the toolbar) run first.
            if phase == DispatchPhase::Capture && desktop.is_hovered_at(event.position, window) {
                return;
            }
            target.update(cx, |this, cx| {
                this.mouse_button(button, false, event.position, event.modifiers, window, cx);
                // The compositor's implicit grab ends on the last button up.
                // Typing during a drag hides hover, but does not move the pointer.
                if this.relative.enabled
                    && !this.relative.captured()
                    && this.physical_buttons.is_empty()
                    && phase == DispatchPhase::Bubble
                    && this.contains_desktop(event.position)
                {
                    this.lock_pointer(window, cx);
                }
            });
        });
        let target = cx.weak_entity();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || event.pressed_button.is_none() {
                return;
            }
            let Some(target) = target.upgrade() else {
                return;
            };
            let view = target.read(cx);
            if captures_drag(
                &view.pressed_buttons,
                window.is_window_active(),
                view.remote_input_enabled(),
            ) {
                target.update(cx, |this, cx| {
                    this.mouse_move(event.position, cx);
                    this.defer_native_cursor(window, cx);
                });
                cx.stop_propagation();
            }
        });
    }

    fn pan_desktop(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        if self.zoom != Zoom::Actual
            || !self.has_desktop()
            || !self.input_enabled()
            || self.relative.captured()
            || self.toolbar_position.is_pressed()
        {
            return;
        }
        #[cfg(target_os = "linux")]
        if self.monitor_windows.is_some() {
            return;
        }
        let Some(bounds) = self.bounds else {
            return;
        };
        let limits = self.pan_limits(bounds);
        let modifiers = event.modifiers;
        let (dx, dy) = if modifiers.control && modifiers.shift {
            local_pan_delta(event.delta, modifiers.alt)
        } else if !matches!(self.control, control::KeyboardControl::Released) {
            return;
        } else if modifiers == Modifiers::shift() {
            local_pan_delta(event.delta, true)
        } else if !modifiers.modified() {
            let delta = event.delta.pixel_delta(px(40.));
            // Only redirect discrete wheel ticks when the entire height fits.
            // Keep touchpad axes intact, even at the top or bottom edge.
            if limits.1 == 0. && delta.x == px(0.) && matches!(event.delta, ScrollDelta::Lines(_)) {
                (f32::from(delta.y), 0.)
            } else {
                (f32::from(delta.x), f32::from(delta.y))
            }
        } else {
            return;
        };
        let delta = (dx * self.device_scale, dy * self.device_scale);
        if self.pan.scroll(delta, limits) {
            self.pan_changed(cx);
        }
        cx.stop_propagation();
    }

    pub(super) fn scroll(
        &mut self,
        event: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.interrupt_release_gesture();
        if !event.modifiers.modified()
            && self.preedit.is_empty()
            && self.physical_buttons.is_empty()
        {
            self.release_gesture.reset();
        }
        if !self.captures_keyboard() {
            if window.is_window_active() {
                self.pan_desktop(event, cx);
            }
            return;
        }
        if !self.remote_input_enabled() {
            return;
        }
        let Some((x, y)) = self.remote_position(event.position, false) else {
            return;
        };
        if !self.sync_modifiers(event.modifiers, cx) {
            cx.stop_propagation();
            return;
        }
        if self.relative.enabled && !self.drain_relative(cx) {
            return;
        }
        for (horizontal, delta) in window_wheel_deltas(event, &mut self.wheel_remainder, window) {
            let command = if self.relative.captured() {
                RdpCommand::RelativeMouse(rustrdp::RelativeMouse::Wheel { horizontal, delta })
            } else {
                RdpCommand::Wheel {
                    horizontal,
                    delta,
                    x,
                    y,
                }
            };
            if delta != 0 && !self.send(command, cx) {
                break;
            }
        }
        cx.stop_propagation();
    }

    pub(super) fn start_remote_copy(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(revision) = self.begin_clipboard(cx) else {
            return false;
        };
        if !self.send(
            RdpCommand::Clipboard {
                revision,
                action: RdpClipboardAction::Cancel,
            },
            cx,
        ) {
            return false;
        }
        // Snapshot the host selection before forwarding the key. A late remote
        // format list must not overwrite a newer copy made on the host.
        let sequence = file_clipboard::sequence();
        let local = self.read_clipboard(cx);
        self.clipboard.expect_remote_copy(local);
        self.clipboard.remember_native_copy(sequence);
        self.file_export_snapshot = Some(self.capture_clipboard_snapshot(sequence, cx));
        true
    }

    pub(super) fn send_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.window_state
            .record("rdp-clipboard-send-click", self.index);
        if self.config.clipboard && self.input_enabled() {
            self.start_clipboard_action(None, window, cx);
        }
    }

    pub(super) fn cancel_file_clipboard_read(&mut self) {
        self.file_clipboard_read = None;
        self.clipboard.pending_paste = None;
        if matches!(self.clipboard.feedback, Some(Feedback::ReadingFiles)) {
            self.clipboard.feedback = None;
        }
    }

    pub(super) fn start_clipboard_action(
        &mut self,
        paste: Option<RdpPasteShortcut>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.window_state.is_locked() || !self.config.clipboard {
            return;
        }
        self.refresh_clipboard_ownership(cx);
        let sequence = file_clipboard::sequence();
        let files_enabled = self.config.clipboard_files;
        let native = file_clipboard::native_available(files_enabled);
        let auxiliary = self.auxiliary_keyboard_focused();
        if sequence.is_some() {
            self.clipboard.observe_native_copy(sequence);
        }
        let local = if native || (paste.is_some() && self.clipboard.owns_remote_files()) {
            Ok(self.clipboard.native_text())
        } else {
            self.read_clipboard(cx)
        };
        if let Some(shortcut) = paste {
            // Pasting within the remote desktop must leave its outstanding
            // copy request alive, even when its format list has not arrived.
            let remote = if auxiliary {
                self.clipboard.prefers_bridged_remote()
            } else {
                self.clipboard.prefers_remote(&local)
            };
            if remote {
                self.send(RdpCommand::PasteRemote(shortcut), cx);
                self.clipboard.feedback = None;
                cx.emit(PaneEvent::Activity);
                cx.notify();
                return;
            }
            if !auxiliary && self.clipboard.prefers_files(&local) {
                if self.clipboard.files_ready() {
                    if self.send(RdpCommand::PasteRemote(shortcut), cx) {
                        self.wait_for_remote_file_read(cx);
                    }
                } else if let Some(sender) = &self.sender {
                    // The picker publishes only the file list. Coalesce explicit
                    // paste gestures until this offer is acknowledged.
                    self.clipboard.pending_paste = Some(clipboard::PendingPaste {
                        source: clipboard::PasteSource::SelectedFiles(sequence),
                        application: self.applications.active,
                        input: sender.watch_paste_input(),
                        shortcuts: vec![shortcut],
                    });
                    self.clipboard.feedback = Some(Feedback::Waiting);
                }
                cx.emit(PaneEvent::Activity);
                cx.notify();
                return;
            }
        }
        let source = paste
            .and_then(|_| clipboard::PasteSource::capture_text(sequence, files_enabled, &local));
        if let Some(shortcut) = paste
            && let Some(pending) = &mut self.clipboard.pending_paste
            && Some(&pending.source) == source.as_ref()
            && pending.application == self.applications.active
            && !pending.input.is_cancelled()
        {
            // Keep the first publication alive while its clipboard formats are
            // being read or acknowledged. Every accepted gesture keeps its chord.
            if pending.shortcuts.len() < MAX_PASTE_REPEATS {
                pending.shortcuts.push(shortcut);
            } else {
                // Only this repeat was refused. The original offer can still be confirmed.
                self.clipboard.feedback =
                    Some(Feedback::Message(i18n_key::RDP_CLIPBOARD_PASTE_QUEUE_FULL));
                cx.emit(PaneEvent::Activity);
                cx.notify();
            }
            return;
        }
        let Some(revision) = self.begin_clipboard(cx) else {
            return;
        };
        let Some(sender) = &self.sender else { return };
        let input = sender.watch_paste_input();
        self.clipboard.pending_paste = source.map(|source| clipboard::PendingPaste {
            source,
            application: self.applications.active,
            input: input.clone(),
            shortcuts: Vec::new(),
        });
        let cancel = Arc::new(AtomicBool::new(false));
        let read_cancel = cancel.clone();
        let completion_cancel = cancel.clone();
        let pending = read_native_clipboard(cx, read_cancel, files_enabled, sequence);
        self.clipboard.feedback = Some(Feedback::ReadingFiles);
        let application = self.applications.active;
        #[cfg(windows)]
        let native_keys = self.native_key_generation();
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = pending.await;
            crate::app::interaction::update_origin(&this, cx, |this, window, cx| {
                if completion_cancel.load(Ordering::Relaxed)
                    || this.clipboard.revision() != revision
                {
                    return;
                }
                if input.is_cancelled()
                    || !this.input_enabled()
                    || !this.preedit.is_empty()
                    || this.applications.active != application
                    || if application.is_none() {
                        !this.desktop_clipboard_focused(window)
                    } else {
                        !window.is_window_active()
                    }
                {
                    this.cancel_file_clipboard_read();
                    return;
                }
                // Native Win shortcuts can switch the remote destination
                // while a slow clipboard owner is still serving the paste.
                #[cfg(windows)]
                if native_keys != this.native_key_generation() {
                    this.cancel_file_clipboard_read();
                    cx.emit(PaneEvent::Activity);
                    cx.notify();
                    return;
                }
                this.file_clipboard_read = None;
                let result = result.and_then(|(data, observed)| {
                    if this
                        .clipboard
                        .accept_read_sequence(observed, file_clipboard::sequence())
                    {
                        Ok(data)
                    } else {
                        Err(file_clipboard::ReadError::Changed)
                    }
                });
                let check_local_text = matches!(result, Ok(None));
                #[cfg(not(windows))]
                let check_local_text = check_local_text
                    || matches!(result, Err(file_clipboard::ReadError::Unavailable));
                if !auxiliary && check_local_text && this.read_clipboard(cx) != local {
                    this.clipboard.pending_paste = None;
                    this.clipboard.feedback = Some(Feedback::Message(
                        file_clipboard::ReadError::Changed.message(),
                    ));
                    cx.emit(PaneEvent::Activity);
                    cx.notify();
                    return;
                }
                match result {
                    #[cfg(any(target_os = "linux", windows))]
                    Ok(Some(file_clipboard::SelectionData::Files(files))) => {
                        this.clipboard.pending_paste = None;
                        this.publish_files(revision, files, paste, false, cx)
                    }
                    Ok(Some(file_clipboard::SelectionData::Content(content))) => {
                        if content.text.is_none() {
                            this.clipboard.pending_paste = None;
                        }
                        this.publish_content(revision, content, paste, cx)
                    }
                    Ok(None) if auxiliary => this.publish_clipboard(revision, Ok(None), paste, cx),
                    Ok(None) => this.finish_text_paste(revision, local, paste, cx),
                    // A missing Xwayland bridge must not disable ordinary text paste.
                    #[cfg(not(windows))]
                    Err(file_clipboard::ReadError::Unavailable)
                        if !auxiliary && matches!(local, Ok(Some(_))) =>
                    {
                        this.finish_text_paste(revision, local, paste, cx);
                    }
                    Err(error) => {
                        this.clipboard.pending_paste = None;
                        let message = error.message();
                        #[cfg(target_os = "linux")]
                        let message = if auxiliary
                            && matches!(
                                error,
                                file_clipboard::ReadError::Unavailable
                                    | file_clipboard::ReadError::Failed
                            ) {
                            i18n_key::RDP_AUXILIARY_CLIPBOARD_UNAVAILABLE
                        } else {
                            message
                        };
                        this.clipboard.feedback = Some(Feedback::Message(message));
                        cx.emit(PaneEvent::Activity);
                        cx.notify();
                    }
                }
            });
        });
        self.file_clipboard_read = Some(FileClipboardRead {
            cancel,
            _task: task,
        });
        cx.emit(PaneEvent::Activity);
        cx.notify();
    }

    pub(super) fn confirmed_pastes(&mut self, window: &Window, cx: &App) -> Vec<RdpPasteShortcut> {
        let Some(pending) = self.clipboard.pending_paste.take() else {
            return Vec::new();
        };
        if pending.shortcuts.is_empty()
            || pending.input.is_cancelled()
            || self.applications.active != pending.application
            || !self.input_enabled()
            || !self.preedit.is_empty()
            || (pending.application.is_none() && !self.desktop_clipboard_focused(window))
        {
            return Vec::new();
        }
        let current = match &pending.source {
            clipboard::PasteSource::SelectedFiles(sequence) => {
                self.remote_input_enabled()
                    && self.clipboard.files_ready()
                    && self.config.clipboard
                    && self.config.clipboard_files
                    && file_clipboard::sequence() == *sequence
                    && self.clipboard.prefers_files(&self.read_clipboard(cx))
            }
            clipboard::PasteSource::Sequence(number) => file_clipboard::sequence() == Some(*number),
            clipboard::PasteSource::Text(text) => {
                matches!(self.read_clipboard(cx), Ok(Some(current)) if current == *text)
            }
        };
        if current {
            pending.shortcuts
        } else {
            Vec::new()
        }
    }

    fn finish_text_paste(
        &mut self,
        revision: u64,
        local: ClipboardRead,
        paste: Option<RdpPasteShortcut>,
        cx: &mut Context<Self>,
    ) {
        if let Some(shortcut) = paste
            && self.clipboard.prefers_remote(&local)
        {
            if self.send(
                RdpCommand::Clipboard {
                    revision,
                    action: RdpClipboardAction::Cancel,
                },
                cx,
            ) {
                self.send(RdpCommand::PasteRemote(shortcut), cx);
            }
            self.clipboard.feedback = None;
            cx.emit(PaneEvent::Activity);
            cx.notify();
        } else {
            self.publish_clipboard(revision, local, paste, cx);
        }
    }

    fn publish_content(
        &mut self,
        revision: u64,
        content: rustrdp::ClipboardContent,
        paste: Option<RdpPasteShortcut>,
        cx: &mut Context<Self>,
    ) {
        self.clipboard.operation = Some(clipboard::Operation::Send(
            if content.png.is_some() || content.dib.is_some() {
                clipboard::ContentKind::Image
            } else {
                clipboard::ContentKind::Text
            },
        ));
        let action = if let Some(shortcut) = paste {
            RdpClipboardAction::PasteContent(content, shortcut)
        } else {
            RdpClipboardAction::SendContent(content)
        };
        self.publish_formats(revision, action, cx);
        cx.notify();
    }

    fn publish_formats(
        &mut self,
        revision: u64,
        action: RdpClipboardAction,
        cx: &mut Context<Self>,
    ) {
        let paste = matches!(
            action,
            RdpClipboardAction::PasteText(..) | RdpClipboardAction::PasteContent(..)
        );
        if self.send(RdpCommand::Clipboard { revision, action }, cx) {
            if paste {
                self.window_state
                    .record("rdp-clipboard-paste-queued", self.index);
            }
            self.clipboard.publish();
            cx.emit(PaneEvent::Activity);
        } else {
            self.clipboard.pending_paste = None;
        }
    }

    pub(super) fn publish_files(
        &mut self,
        revision: u64,
        files: rustterm::rdp::RdpClipboardFiles,
        paste: Option<RdpPasteShortcut>,
        selected: bool,
        cx: &mut Context<Self>,
    ) {
        if self.window_state.is_locked()
            || !self.config.clipboard
            || !self.config.clipboard_files
            || files.paths.is_empty()
        {
            return;
        }
        let action = if let Some(shortcut) = paste {
            RdpClipboardAction::PasteFiles(files, shortcut)
        } else {
            RdpClipboardAction::SendFiles(files)
        };
        if self.send(RdpCommand::Clipboard { revision, action }, cx) {
            let local = selected.then(|| self.read_clipboard(cx));
            self.clipboard.publish_files(local);
            self.clipboard
                .remember_native_copy(file_clipboard::sequence());
            cx.emit(PaneEvent::Activity);
            cx.notify();
        }
    }

    pub(super) fn cancel_file_transfer(&mut self, cx: &mut Context<Self>) {
        self.cancel_remote_file_receive(cx);
        let Some(revision) = self.begin_clipboard(cx) else {
            return;
        };
        if self.send(
            RdpCommand::Clipboard {
                revision,
                action: RdpClipboardAction::CancelFiles,
            },
            cx,
        ) {
            self.clipboard.feedback =
                Some(Feedback::Message(i18n_key::COMMON_FILE_TRANSFER_CANCELLED));
            cx.emit(PaneEvent::Activity);
            cx.notify();
        }
    }

    pub(super) fn toggle_audio_mute(&mut self, cx: &mut Context<Self>) {
        if !self.window_state.is_locked()
            && self.config.audio_output.local()
            && self.state == State::Connected
        {
            self.audio.muted = !self.audio.muted;
            self.sync_audio_mute(cx);
            cx.emit(PaneEvent::Activity);
            cx.notify();
        }
    }

    pub(super) fn begin_clipboard(&mut self, cx: &mut Context<Self>) -> Option<u64> {
        if self.window_state.is_locked() {
            return None;
        }
        self.cancel_remote_file_receive(cx);
        self.cancel_file_clipboard_read();
        let feedback_cleared = self.clipboard.feedback.is_some();
        let previous = self.clipboard.revision();
        let revision = self.clipboard.begin();
        cx.notify();
        // Cancel before a potentially blocking OS read. Keep the worker on the
        // old revision until the new action is known, so events produced during
        // the read cannot acquire ownership of the forthcoming local paste.
        if !self.send(
            RdpCommand::Clipboard {
                revision: previous,
                action: RdpClipboardAction::Cancel,
            },
            cx,
        ) {
            return None;
        }
        if feedback_cleared {
            cx.emit(PaneEvent::Activity);
        }
        Some(revision)
    }

    pub(super) fn read_clipboard(&self, cx: &App) -> ClipboardRead {
        if self.window_state.is_locked() {
            return Ok(None);
        }
        self.window_state
            .record("rdp-clipboard-read-start", self.index);
        let result = if self.auxiliary_keyboard_focused() || file_clipboard::native_available(true)
        {
            Ok(None) // Keep native file lists and image decoding off the UI thread.
        } else {
            clipboard_text(cx.read_from_clipboard())
        };
        self.window_state.record(
            match &result {
                Ok(Some(_)) => "rdp-clipboard-read-text",
                Ok(None) => "rdp-clipboard-read-empty",
                Err(_) => "rdp-clipboard-read-rejected",
            },
            self.index,
        );
        result
    }

    fn capture_clipboard_snapshot(
        &mut self,
        sequence: Option<u32>,
        cx: &Context<Self>,
    ) -> Task<Result<file_clipboard::export::Snapshot, file_clipboard::export::ExportError>> {
        if self.auxiliary_keyboard_focused() {
            self.clipboard.guard_auxiliary_text();
        }
        #[cfg(target_os = "linux")]
        if !has_x11_clipboard(cx) {
            return Task::ready(Err(file_clipboard::export::ExportError::Unavailable));
        }
        cx.background_executor()
            .spawn(async move { file_clipboard::export::Snapshot::capture_at(sequence) })
    }

    pub(super) fn receive_clipboard_offer(
        &mut self,
        revision: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let application_active = self.application_active();
        let explicit = self.clipboard.awaiting_copy_offer();
        let Some(eligible) = self.clipboard.remote_offer(revision) else {
            return;
        };
        let snapshot = if explicit {
            self.file_export_snapshot.take()
        } else {
            None
        };
        self.cancel_remote_file_receive(cx);
        if self.window_state.is_locked()
            || !eligible
            || !self.config.clipboard
            || (!self.visible && !application_active)
            || self.closed
            || self.state != State::Connected
            || self.menu.is_some()
            || self.window_state.prompts.is_busy()
            || (!self.focus.is_focused(window)
                && !self.desktop_clipboard_focused(window)
                && !application_active)
        {
            self.clipboard.cancel_export();
            return;
        }
        // Wayland may temporarily expose no text when our window is inactive.
        // In that case the retained native observer protects ownership instead.
        if self.clipboard.has_export()
            && !self.clipboard.auxiliary_text_guarded()
            && !self.auxiliary_keyboard_focused()
            && ((window.is_window_active() || application_active) || cx.compositor_name() == "X11")
            && self
                .clipboard
                .local_changed_since_copy(&self.read_clipboard(cx))
        {
            self.clipboard.cancel_export();
            return;
        }
        if explicit {
            self.file_export_snapshot = snapshot;
        } else if self.desktop_clipboard_focused(window) || application_active {
            let sequence = file_clipboard::sequence();
            let local = self.read_clipboard(cx);
            self.clipboard.capture_export(local, sequence);
            self.file_export_snapshot = Some(self.capture_clipboard_snapshot(sequence, cx));
        }
    }

    pub(super) fn sync_remote_clipboard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let application_active = self.application_active();
        if self.window_state.is_locked()
            || !self.config.clipboard
            || (!self.visible && !application_active)
            || self.closed
            || self.state != State::Connected
            || self.menu.is_some()
            || self.window_state.prompts.is_busy()
            || !(application_active
                || self.desktop_clipboard_focused(window)
                || (cx.compositor_name() == "X11" && self.focus.is_focused(window)))
            || !self.clipboard.export_ready()
            || self.content_publication.is_some()
            || self.clipboard.auxiliary_text_guarded()
            || self.auxiliary_keyboard_focused()
            || self.clipboard.remote_content.is_some()
        {
            return false;
        }
        let local = self.read_clipboard(cx);
        if let Some(text) = self
            .clipboard
            .take_export(&local, file_clipboard::sequence())
        {
            self.write_remote_text(text, cx);
            self.window_state
                .record("rdp-clipboard-received", self.index);
            return self.clipboard.feedback.take().is_some();
        }
        if matches!(self.clipboard.feedback, Some(Feedback::Requesting)) {
            self.clipboard.feedback = None;
            return true;
        }
        false
    }

    fn write_remote_text(&mut self, text: String, cx: &mut Context<Self>) {
        crate::app::clipboard::write(cx, ClipboardItem::new_string(text.clone()));
        self.clipboard.remote_copy(Ok(Some(text)));
        self.clipboard
            .remember_native_copy(file_clipboard::sequence());
    }

    fn publish_clipboard(
        &mut self,
        revision: u64,
        local: ClipboardRead,
        paste: Option<RdpPasteShortcut>,
        cx: &mut Context<Self>,
    ) {
        match local {
            Ok(Some(text)) => {
                let action = if let Some(shortcut) = paste {
                    RdpClipboardAction::PasteText(text, shortcut)
                } else {
                    RdpClipboardAction::SendText(text)
                };
                self.publish_formats(revision, action, cx);
            }
            result => {
                self.clipboard.pending_paste = None;
                if self.send(
                    RdpCommand::Clipboard {
                        revision,
                        action: RdpClipboardAction::Cancel,
                    },
                    cx,
                ) {
                    self.clipboard.feedback =
                        Some(Feedback::Message(result.err().unwrap_or(
                            i18n_key::RDP_THE_LOCAL_CLIPBOARD_CONTAINS_NO_TEXT,
                        )));
                    cx.emit(PaneEvent::Activity);
                }
            }
        }
        cx.notify();
    }

    pub(super) fn copy_clipboard(&mut self, cx: &mut Context<Self>) {
        if !self.config.clipboard || !self.input_enabled() {
            return;
        }
        // Until the new format list arrives even a late reply belongs to the
        // previous selection. begin_clipboard consumes the pending copy.
        let refresh = self.clipboard.awaiting_copy_offer();
        let Some(revision) = self.begin_clipboard(cx) else {
            return;
        };
        let sequence = file_clipboard::sequence();
        if refresh || (self.clipboard.remote_content.is_none() && self.clipboard.remote.is_none()) {
            let local = self.read_clipboard(cx);
            if self.send(
                RdpCommand::Clipboard {
                    revision,
                    action: RdpClipboardAction::RequestText,
                },
                cx,
            ) {
                self.clipboard.request_export(local, sequence);
                self.file_export_snapshot = Some(self.capture_clipboard_snapshot(sequence, cx));
                cx.emit(PaneEvent::Activity);
                cx.notify();
            }
            return;
        }
        if !self.send(
            RdpCommand::Clipboard {
                revision,
                action: RdpClipboardAction::Cancel,
            },
            cx,
        ) {
            return;
        }
        if let Some(copy) = self.clipboard.native_copy(
            sequence,
            self.auxiliary_keyboard_focused(),
            cx.compositor_name(),
        ) {
            self.file_export_snapshot = Some(self.capture_clipboard_snapshot(sequence, cx));
            self.publish_remote_content(revision, copy, cx);
        } else if let Some(text) = self.clipboard.remote.clone() {
            self.write_remote_text(text, cx);
            self.clipboard.feedback = Some(Feedback::Message(
                i18n_key::RDP_REMOTE_TEXT_COPIED_TO_THE_LOCAL_CLIPBOARD,
            ));
            cx.emit(PaneEvent::Activity);
            cx.notify();
        }
    }

    fn commit_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if text.is_empty() || text.len() > MAX_TEXT_BYTES {
            return;
        }
        if !self.sync_modifiers(Modifiers::default(), cx) {
            return;
        }
        let mut rest = text;
        while !rest.is_empty() {
            let mut end = rest.len().min(4096);
            while !rest.is_char_boundary(end) {
                end -= 1;
            }
            if !self.send(RdpCommand::Unicode(rest[..end].to_owned()), cx) {
                break;
            }
            rest = &rest[end..];
        }
    }
}

impl EntityInputHandler for RdpView {
    fn accepts_text_input(&self, _: &mut Window, cx: &mut Context<Self>) -> bool {
        self.keyboard.host_ime.accepts_text_input(cx)
    }

    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let bytes = utf16_range(&self.preedit, range);
        *adjusted = Some(
            self.preedit[..bytes.start].encode_utf16().count()
                ..self.preedit[..bytes.end].encode_utf16().count(),
        );
        Some(self.preedit[bytes].into())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.preedit_selection.clone(),
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        (!self.preedit.is_empty()).then(|| 0..self.preedit.encode_utf16().count())
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.preedit.clear();
        self.preedit_selection = 0..0;
        self.update_release_gate();
        if !window.modifiers().modified() && self.physical_buttons.is_empty() {
            self.release_gesture.reset();
        }
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let had_preedit = !self.preedit.is_empty();
        self.preedit.clear();
        self.preedit_selection = 0..0;
        if had_preedit {
            self.update_release_gate();
        }
        if self.remote_input_enabled() && self.focus.is_focused(window) {
            self.release_gesture.interrupt();
            self.commit_text(text, cx);
            if !window.modifiers().modified() && self.physical_buttons.is_empty() {
                self.release_gesture.reset();
            }
        }
        if had_preedit {
            cx.notify();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A preedit queued for a local field can arrive after focus changed.
        if !self.remote_input_enabled()
            || !self.focus.is_focused(window)
            || !self.accepts_text_input(window, cx)
        {
            return;
        }
        self.release_gesture.interrupt();
        if self.preedit.is_empty() && !text.is_empty() {
            self.release_input();
        }
        let bytes = range
            .map(|range| utf16_range(&self.preedit, range))
            .unwrap_or(0..self.preedit.len());
        if self.preedit.len() - bytes.len() + text.len() > 8192
            || text.chars().any(char::is_control)
        {
            return;
        }
        let start = self.preedit[..bytes.start].encode_utf16().count();
        self.preedit.replace_range(bytes, text);
        let length = text.encode_utf16().count();
        self.preedit_selection = selected
            .map(|range| {
                start + range.start.min(length)
                    ..start + range.end.min(length).max(range.start.min(length))
            })
            .unwrap_or(start + length..start + length);
        self.update_release_gate();
        if self.preedit.is_empty()
            && !window.modifiers().modified()
            && self.physical_buttons.is_empty()
        {
            self.release_gesture.reset();
        }
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        element: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(Bounds::new(
            point(element.left() + px(8.), element.bottom() - px(26.)),
            size(px(1.), px(20.)),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.preedit_selection.end)
    }
}

pub(super) fn utf16_range(text: &str, range: Range<usize>) -> Range<usize> {
    fn offset(text: &str, target: usize) -> usize {
        let mut units = 0;
        for (byte, ch) in text.char_indices() {
            if units >= target {
                return byte;
            }
            units += ch.len_utf16();
        }
        text.len()
    }
    let start = offset(text, range.start);
    start..offset(text, range.end).max(start)
}

/// Windows translates dead keys and AltGr after dispatch. Leave the event
/// unconsumed so only the final character reaches the remote session.
pub(super) fn platform_composes(event: &KeyDownEvent) -> bool {
    let key = &event.keystroke;
    let mods = key.modifiers;
    let plain = !mods.control && !mods.alt && !mods.platform;
    event.prefer_character_input
        && ((plain && key.key_char.is_some()) || alt_gr_text(key).is_some())
}

pub(super) fn key_scancode(
    key: &Keystroke,
    physical: Modifiers,
    caps: bool,
) -> Option<(u16, Modifiers)> {
    if alt_gr_text(key).is_some() {
        return None;
    }
    let mut modifiers = key.modifiers;
    // GPUI removes Shift from symbol keystrokes (Shift+1 becomes "!").
    // Restore it without changing local shortcut matching above.
    modifiers.shift |= physical.shift;
    let shortcut = modifiers.control || modifiers.alt || modifiers.platform;
    if !shortcut
        && key.key_char.as_deref().is_some_and(|text| {
            // Keep local layout/compose text on the Unicode path when the key
            // cannot reproduce it. GPUI may expose an ASCII key name for a
            // non-Latin layout.
            if text.len() != 1 || !text.is_ascii() {
                return true;
            }
            let character = text.as_bytes()[0];
            let shifted = if character.is_ascii_alphabetic() {
                if !key.key.eq_ignore_ascii_case(text) {
                    return true;
                }
                // Both ToUnicode and XKB include Caps Lock in the translated character.
                character.is_ascii_uppercase() ^ caps
            } else {
                b"~!@#$%^&*()_+{}|:\"<>?".contains(&character)
            };
            // GPUI names keypad operators (e.g. "add"); their symbols do
            // not require the Shift combination used on the main keyboard.
            key.key.len() == 1 && character != b' ' && shifted != modifiers.shift
        })
    {
        return None;
    }
    Some((scancode(&key.key)?, modifiers))
}

// The symbol can change between press and release when Shift or Alt changes.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum MenuKey {
    ScanCode(u16),
    Named(String),
}

impl From<&str> for MenuKey {
    fn from(key: &str) -> Self {
        scancode(key).map_or_else(|| Self::Named(key.to_owned()), Self::ScanCode)
    }
}

/// Set-1 scan codes; the high E0 byte marks extended RDP keys.
pub(super) fn scancode(key: &str) -> Option<u16> {
    Some(match key {
        "escape" => 0x01,
        "1" | "!" => 0x02,
        "2" | "@" => 0x03,
        "3" | "#" => 0x04,
        "4" | "$" => 0x05,
        "5" | "%" => 0x06,
        "6" | "^" => 0x07,
        "7" | "&" => 0x08,
        "8" | "*" => 0x09,
        "9" | "(" => 0x0a,
        "0" | ")" => 0x0b,
        "-" | "_" => 0x0c,
        "=" | "+" => 0x0d,
        "backspace" => 0x0e,
        "tab" => 0x0f,
        "q" => 0x10,
        "w" => 0x11,
        "e" => 0x12,
        "r" => 0x13,
        "t" => 0x14,
        "y" => 0x15,
        "u" => 0x16,
        "i" => 0x17,
        "o" => 0x18,
        "p" => 0x19,
        "[" | "{" => 0x1a,
        "]" | "}" => 0x1b,
        "enter" | "return" => 0x1c,
        "control" => 0x1d,
        "a" => 0x1e,
        "s" => 0x1f,
        "d" => 0x20,
        "f" => 0x21,
        "g" => 0x22,
        "h" => 0x23,
        "j" => 0x24,
        "k" => 0x25,
        "l" => 0x26,
        ";" | ":" => 0x27,
        "'" | "\"" => 0x28,
        "`" | "~" => 0x29,
        "shift" => 0x2a,
        "\\" | "|" => 0x2b,
        "z" => 0x2c,
        "x" => 0x2d,
        "c" => 0x2e,
        "v" => 0x2f,
        "b" => 0x30,
        "n" => 0x31,
        "m" => 0x32,
        "," | "<" => 0x33,
        "." | ">" => 0x34,
        "/" | "?" => 0x35,
        "divide" => 0xe035,
        "multiply" => 0x37,
        "alt" => 0x38,
        "space" | " " => 0x39,
        "capslock" => 0x3a,
        "f1" => 0x3b,
        "f2" => 0x3c,
        "f3" => 0x3d,
        "f4" => 0x3e,
        "f5" => 0x3f,
        "f6" => 0x40,
        "f7" => 0x41,
        "f8" => 0x42,
        "f9" => 0x43,
        "f10" => 0x44,
        "numlock" => 0x45,
        "scrolllock" | "scroll_lock" => 0x46,
        "kana_lock" => 0x70,
        "subtract" => 0x4a,
        "begin" => 0x4c,
        "add" => 0x4e,
        "decimal" => 0x53,
        "f11" => 0x57,
        "f12" => 0x58,
        "f13" => 0x64,
        "f14" => 0x65,
        "f15" => 0x66,
        "f16" => 0x67,
        "f17" => 0x68,
        "f18" => 0x69,
        "f19" => 0x6a,
        "f20" => 0x6b,
        "f21" => 0x6c,
        "f22" => 0x6d,
        "f23" => 0x6e,
        "f24" => 0x76,
        "home" => 0xe047,
        "up" => 0xe048,
        "pageup" => 0xe049,
        "left" => 0xe04b,
        "right" => 0xe04d,
        "end" => 0xe04f,
        "down" => 0xe050,
        "pagedown" => 0xe051,
        "insert" => 0xe052,
        "delete" => 0xe053,
        "printscreen" | "print" | "sys_req" => 0xe037,
        "super" | "cmd" => 0xe05b,
        "menu" => 0xe05d,
        "forward" => 0xe069,
        "back" => 0xe06a,
        _ => return None,
    })
}

fn is_x11() -> bool {
    #[cfg(target_os = "linux")]
    {
        gpui::guess_compositor() == "X11"
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn desktop_altgr_leaves_dead_keys_to_the_platform(app: &mut gpui::TestAppContext) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        view.update_in(cx, |view, _, _| {
            view.control = control::KeyboardControl::LocalShortcuts;
            assert!(view.remote_input_enabled());
        });
        super::super::test_support::check_altgr_dispatch(cx);
        view.read_with(cx, |view, _| assert!(view.pressed_keys.is_empty()));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn failed_host_paste_preserves_the_remote_drag_and_modifiers(app: &mut gpui::TestAppContext) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        let desktop = view.update_in(cx, |view, _, _| {
            view.control = control::KeyboardControl::LocalShortcuts;
            view.bounds.unwrap().center()
        });
        cx.simulate_mouse_down(desktop, MouseButton::Left, Modifiers::default());
        cx.simulate_modifiers_change(Modifiers::control());
        cx.update(|_, cx| {
            view.update(cx, |view, cx| {
                assert!(view.pressed_keys.contains(&0x1d));
                assert!(view.pressed_buttons.contains(&RdpMouseButton::Left));
                for item in [
                    None,
                    Some(ClipboardItem::new_string("invalid\0text".into())),
                ] {
                    let revision = view.begin_clipboard(cx).unwrap();
                    view.finish_text_paste(
                        revision,
                        clipboard_text(item),
                        Some(RdpPasteShortcut::CtrlV),
                        cx,
                    );
                    assert!(matches!(
                        view.clipboard.feedback,
                        Some(Feedback::Message(_))
                    ));
                    assert!(view.pressed_buttons.contains(&RdpMouseButton::Left));
                    assert!(view.pressed_keys.contains(&0x1d));
                }
            });
        });
        cx.simulate_mouse_up(desktop, MouseButton::Left, Modifiers::control());
        cx.simulate_modifiers_change(Modifiers::default());
        cx.update(|_, cx| {
            assert!(view.read(cx).pressed_keys.is_empty());
            assert!(view.read(cx).pressed_buttons.is_empty());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn saturated_paste_queue_still_accepts_confirmation_and_new_pastes(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        view.update_in(cx, |view, _, cx| {
            view.control = control::KeyboardControl::LocalShortcuts;
            cx.write_to_clipboard(ClipboardItem::new_string("copied".into()));
        });
        cx.simulate_keystrokes("ctrl-v");
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                let paste = Some(RdpPasteShortcut::CtrlV);
                let revision = view.clipboard.revision();
                for _ in 0..=MAX_PASTE_REPEATS {
                    view.start_clipboard_action(paste, window, cx);
                }
                assert_eq!(revision, view.clipboard.revision());
                assert_eq!(
                    view.clipboard
                        .pending_paste
                        .as_ref()
                        .unwrap()
                        .shortcuts
                        .len(),
                    MAX_PASTE_REPEATS
                );
                assert!(
                    view.clipboard
                        .feedback_text()
                        .unwrap()
                        .contains(tr(i18n_key::RDP_CLIPBOARD_PASTE_QUEUE_FULL))
                );
                view.handle_event(
                    RdpEvent::Clipboard {
                        revision,
                        event: RdpClipboardEvent::PasteSent,
                    },
                    window,
                    cx,
                );
                assert!(
                    view.clipboard.pending_paste.is_none(),
                    "accepted repeats stayed queued after confirmation"
                );
                assert!(view.clipboard.feedback_text().is_none());
                view.start_clipboard_action(paste, window, cx);
                assert_ne!(revision, view.clipboard.revision());
            });
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn a_publication_refused_before_queueing_drops_its_repeat_pastes(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string("copied".into()));
            view.update(cx, |view, cx| {
                for native in [false, true] {
                    view.start_clipboard_action(Some(RdpPasteShortcut::CtrlV), window, cx);
                    view.start_clipboard_action(Some(RdpPasteShortcut::CtrlShiftV), window, cx);
                    assert!(view.clipboard.pending_paste.is_some());
                    let sender = view.sender.take();
                    let revision = view.clipboard.revision();
                    if native {
                        view.publish_content(
                            revision,
                            rustrdp::ClipboardContent {
                                text: Some("copied".into()),
                                ..Default::default()
                            },
                            Some(RdpPasteShortcut::CtrlV),
                            cx,
                        );
                    } else {
                        view.publish_clipboard(
                            revision,
                            Ok(Some("copied".into())),
                            Some(RdpPasteShortcut::CtrlV),
                            cx,
                        );
                    }
                    assert!(view.clipboard.pending_paste.is_none());
                    view.sender = sender;
                }
            });
        });
    }

    #[test]
    fn only_a_fresh_fullscreen_ctrl_alt_home_focuses_the_connection_bar() {
        let chord = Modifiers::control() | Modifiers::alt();
        let mut event = KeyDownEvent {
            keystroke: Keystroke {
                key: "home".into(),
                key_char: None,
                modifiers: chord,
            },
            is_held: false,
            prefer_character_input: false,
        };
        assert!(toolbar_shortcut(&event, true, &BTreeSet::new()));
        assert!(!toolbar_shortcut(&event, false, &BTreeSet::new()));
        assert!(!toolbar_shortcut(&event, true, &BTreeSet::from([0xe047])));
        event.is_held = true;
        assert!(!toolbar_shortcut(&event, true, &BTreeSet::new()));
        event.is_held = false;
        for mods in [
            Modifiers::default(),
            chord | Modifiers::shift(),
            chord | Modifiers::super_key(),
        ] {
            event.keystroke.modifiers = mods;
            assert!(!toolbar_shortcut(&event, true, &BTreeSet::new()));
        }
        event.keystroke.modifiers = chord;
        event.keystroke.key_char = Some("@".into());
        assert!(!toolbar_shortcut(&event, true, &BTreeSet::new()));
    }

    #[test]
    fn desktop_security_shortcut_triggers_once_and_keeps_ordinary_end_input() {
        let ctrl_alt = Modifiers::control() | Modifiers::alt();
        let down = |key: &str, modifiers, is_held| KeyDownEvent {
            keystroke: Keystroke {
                key: key.into(),
                key_char: None,
                modifiers,
            },
            is_held,
            prefer_character_input: false,
        };
        let mut consumed = false;
        let held = BTreeSet::new();
        assert_eq!(
            end_shortcut(&down("end", ctrl_alt, false), &mut consumed, &held),
            Some(EndShortcut::Send)
        );
        for (mods, repeat) in [
            (ctrl_alt, true),
            (Modifiers::default(), true),
            (Modifiers::default(), false),
        ] {
            assert_eq!(
                end_shortcut(&down("end", mods, repeat), &mut consumed, &held),
                Some(EndShortcut::Consume)
            );
        }
        assert!(!release_end_shortcut("control", &mut consumed));
        assert!(!release_end_shortcut("alt", &mut consumed));
        assert!(release_end_shortcut("end", &mut consumed));
        assert!(!release_end_shortcut("end", &mut consumed));
        for (key, mods) in [
            ("end", Modifiers::default()),
            ("end", ctrl_alt | Modifiers::shift()),
            ("end", ctrl_alt | Modifiers::super_key()),
            ("1", ctrl_alt),
            ("delete", ctrl_alt),
        ] {
            assert_eq!(
                end_shortcut(&down(key, mods, false), &mut consumed, &held),
                None
            );
        }
        let mut text = down("end", ctrl_alt, false);
        text.keystroke.key_char = Some("@".into());
        assert_eq!(end_shortcut(&text, &mut consumed, &held), None);
        let end_held = BTreeSet::from([0xe04f]);
        for repeat in [true, false] {
            assert_eq!(
                end_shortcut(&down("end", ctrl_alt, repeat), &mut consumed, &end_held),
                None
            );
        }
        assert_eq!(
            end_shortcut(&down("end", ctrl_alt, false), &mut consumed, &held),
            Some(EndShortcut::Send)
        );
    }

    #[test]
    fn menu_and_keyboard_send_the_security_sequence_without_releasing_physical_keys() {
        assert_eq!(
            secure_attention_keys(&BTreeSet::new()).collect::<Vec<_>>(),
            [
                (0x1d, true),
                (0x38, true),
                (0xe053, true),
                (0xe053, false),
                (0x38, false),
                (0x1d, false)
            ],
        );
        for modifiers in [[0x1d, 0x38], [0xe01d, 0xe038]] {
            assert_eq!(
                secure_attention_keys(&BTreeSet::from(modifiers)).collect::<Vec<_>>(),
                [(0xe053, true), (0xe053, false)],
            );
        }
        assert_eq!(
            secure_attention_keys(&BTreeSet::from([0x1d, 0xe053])).collect::<Vec<_>>(),
            [(0x38, true), (0xe053, true), (0x38, false)],
        );
    }

    #[test]
    fn desktop_listens_for_both_navigation_buttons() {
        for (direction, expected) in [
            (gpui::NavigationDirection::Back, RdpMouseButton::Back),
            (gpui::NavigationDirection::Forward, RdpMouseButton::Forward),
        ] {
            let local = MouseButton::Navigate(direction);
            let mut bindings = DESKTOP_MOUSE_BUTTONS
                .iter()
                .filter(|(button, _)| *button == local);
            assert_eq!(bindings.next().map(|&(_, remote)| remote), Some(expected));
            assert!(bindings.next().is_none());
        }
    }

    #[test]
    fn desktop_drag_keeps_delivering_edge_positions_until_release() {
        use super::super::render::map_position;
        let desktop = Bounds::new(point(px(10.), px(10.)), size(px(100.), px(80.)));
        let mut positions = Vec::new();
        let down = [RdpMouseButton::Left].as_slice();
        for (x, y, buttons, active, enabled) in [
            (20., 20., &[][..], true, true),
            (90., 40., down, true, true),
            (115., 55., down, true, true),
            (130., 60., down, true, true),
            (60., 50., down, true, true),
            (130., 60., &[], true, true),
            (130., 60., down, false, true),
            (130., 60., down, true, false),
        ] {
            let position = point(px(x), px(y));
            let captured = captures_drag(buttons, active, enabled);
            if captured || desktop.contains(&position) {
                positions.push(map_position(
                    position,
                    desktop,
                    desktop,
                    (100, 80),
                    captured,
                ));
            }
        }
        assert_eq!(
            positions,
            [
                Some((10, 10)),
                Some((80, 30)),
                Some((99, 45)),
                Some((99, 50)),
                Some((50, 40))
            ]
        );
    }

    #[test]
    fn windows_wheel_forwards_physical_rotation_at_custom_and_page_scroll_settings() {
        for (setting, rotation) in [(6u32, 120i16), (1, -120), (7, 1), (u32::MAX, -30), (0, 60)] {
            // GPUI converts each Win32 wheel message to a line distance.
            let distance = (f32::from(rotation) / 120.) * setting as f32;
            let wparam = usize::from(rotation as u16) << 16;
            let deltas = |window, lines| win32_wheel::deltas(Some(window), lines, |_| setting);
            win32_wheel::dispatch(1, false, wparam, || {
                for lines in [point(0., distance), point(distance, 0.)] {
                    // GPUI maps the vertical movement to x when Shift is held.
                    assert_eq!(deltas(1, lines), [(false, rotation), (true, 0)]);
                }
                win32_wheel::dispatch(2, true, wparam, || {
                    assert_eq!(
                        deltas(2, point(-distance, 0.)),
                        [(false, 0), (true, rotation)]
                    );
                });
                assert_eq!(deltas(1, point(0., 0.)), [(false, rotation), (true, 0)]);
                assert_eq!(deltas(2, point(0., 0.)), [(false, 0), (true, 0)]);
            });
            let fallback = if setting == 0 { 0 } else { rotation };
            assert_eq!(
                deltas(1, point(-distance, distance)),
                [(false, fallback), (true, fallback)]
            );
        }
    }

    #[test]
    fn wheel_axes_keep_windows_direction_and_one_detent() {
        let mut remainder = (0., 0.);
        assert_eq!(
            wheel_deltas(ScrollDelta::Lines(point(0., 3.)), false, &mut remainder),
            [(false, 120), (true, 0)]
        );
        assert_eq!(
            wheel_deltas(ScrollDelta::Lines(point(-3., 0.)), false, &mut remainder),
            [(false, 0), (true, 120)]
        );
        assert_eq!(
            wheel_deltas(ScrollDelta::Lines(point(3., -3.)), false, &mut remainder),
            [(false, -120), (true, -120)]
        );
    }

    #[test]
    fn wheel_fractions_stay_on_their_axis_and_large_motion_is_not_clipped_to_wire_size() {
        let mut remainder = (0., 0.);
        assert_eq!(
            wheel_deltas(
                ScrollDelta::Pixels(point(px(-0.25), px(0.))),
                false,
                &mut remainder
            ),
            [(false, 0), (true, 0)]
        );
        assert_eq!(
            wheel_deltas(
                ScrollDelta::Pixels(point(px(0.), px(0.25))),
                false,
                &mut remainder
            ),
            [(false, 0), (true, 0)]
        );
        assert_eq!(
            wheel_deltas(
                ScrollDelta::Pixels(point(px(-0.25), px(0.))),
                false,
                &mut remainder
            ),
            [(false, 0), (true, 1)]
        );
        assert_eq!(remainder, (0.5, 0.75));
        assert_eq!(
            wheel_deltas(ScrollDelta::Lines(point(30., -30.)), false, &mut remainder),
            [(false, -1199), (true, -1199)]
        );
        assert_eq!(remainder, (-0.5, -0.25));
    }

    #[test]
    fn shifted_x11_wheel_sends_vertical_rotation_for_the_remote_shift_key() {
        let mut remainder = (0., 0.);
        for lines in [3., -3., 0.75] {
            // GPUI X11 emits (physical_y, 0) while Shift is held.
            let reported = ScrollDelta::Lines(point(lines, 0.));
            assert_eq!(
                wheel_deltas(reported, true, &mut remainder),
                [(false, (lines * 40.) as i16), (true, 0)]
            );
            assert_eq!(
                wheel_deltas(reported, false, &mut remainder),
                [(false, 0), (true, (-lines * 40.) as i16)]
            );
        }
    }

    #[test]
    fn local_pan_shortcut_chooses_one_axis_after_platform_shift_mapping() {
        let shifted = ScrollDelta::Lines(point(-3., 0.));
        assert_eq!(local_pan_delta(shifted, false), (0., -120.));
        assert_eq!(local_pan_delta(shifted, true), (-120., 0.));
        let diagonal = ScrollDelta::Pixels(point(px(10.), px(-10.)));
        assert_eq!(local_pan_delta(diagonal, false), (0., -10.));
        assert_eq!(local_pan_delta(diagonal, true), (-10., 0.));
    }

    #[test]
    fn modifier_only_events_forward_presses_and_releases_once() {
        for (modifiers, scancode) in [
            (
                Modifiers {
                    alt: true,
                    ..Modifiers::default()
                },
                0x38,
            ),
            (
                Modifiers {
                    shift: true,
                    ..Modifiers::default()
                },
                0x2a,
            ),
            (
                Modifiers {
                    control: true,
                    ..Modifiers::default()
                },
                0x1d,
            ),
            (
                Modifiers {
                    platform: true,
                    ..Modifiers::default()
                },
                0xe05b,
            ),
        ] {
            let mut remote_keys = BTreeSet::new();
            let press = modifier_changes(Modifiers::default(), modifiers, &remote_keys, true);
            assert_eq!(
                press.into_iter().flatten().collect::<Vec<_>>(),
                [(scancode, true)]
            );
            remote_keys.insert(scancode);
            assert!(
                modifier_changes(modifiers, modifiers, &remote_keys, true)
                    .into_iter()
                    .flatten()
                    .next()
                    .is_none()
            );
            let release = modifier_changes(modifiers, Modifiers::default(), &remote_keys, true);
            assert_eq!(
                release.into_iter().flatten().collect::<Vec<_>>(),
                [(scancode, false)]
            );
        }
    }

    #[test]
    fn local_shortcut_release_does_not_repress_a_remaining_modifier() {
        let control = Modifiers {
            control: true,
            ..Modifiers::default()
        };
        let chord = Modifiers {
            shift: true,
            ..control
        };
        // Ctrl+Shift+Enter has released all remote keys for the local zoom action.
        let remote_keys = BTreeSet::new();
        for (before, after) in [(chord, control), (control, Modifiers::default())] {
            assert!(
                modifier_changes(before, after, &remote_keys, true)
                    .into_iter()
                    .flatten()
                    .next()
                    .is_none()
            );
        }
        assert_eq!(
            modifier_changes(Modifiers::default(), control, &remote_keys, true)
                .into_iter()
                .flatten()
                .collect::<Vec<_>>(),
            [(0x1d, true)],
        );
    }

    #[test]
    fn disabled_modifier_input_releases_keys_without_delaying_new_presses() {
        let control = Modifiers {
            control: true,
            ..Modifiers::default()
        };
        let alt = Modifiers {
            alt: true,
            ..Modifiers::default()
        };
        let remote_keys = BTreeSet::from([0x1d]);
        // An inactive window or local IME composition may release Ctrl, but a
        // new Alt press is neither forwarded nor deferred until input resumes.
        assert_eq!(
            modifier_changes(control, alt, &remote_keys, false)
                .into_iter()
                .flatten()
                .collect::<Vec<_>>(),
            [(0x1d, false)],
        );
        assert!(
            modifier_changes(alt, alt, &BTreeSet::new(), true)
                .into_iter()
                .flatten()
                .next()
                .is_none()
        );
    }

    #[test]
    fn ime_ranges_preserve_utf8_and_surrogate_pairs() {
        let text = "中😀e\u{301}";
        assert_eq!(&text[utf16_range(text, 1..3)], "😀");
        assert_eq!(&text[utf16_range(text, 2..3)], "");
        assert_eq!(&text[utf16_range(text, 0..99)], text);
    }

    #[test]
    fn extended_function_and_navigation_keys_reach_the_remote_keyboard() {
        let plain = Modifiers::default();
        for (name, code) in [
            ("f13", 0x64),
            ("f14", 0x65),
            ("f15", 0x66),
            ("f16", 0x67),
            ("f17", 0x68),
            ("f18", 0x69),
            ("f19", 0x6a),
            ("f20", 0x6b),
            ("f21", 0x6c),
            ("f22", 0x6d),
            ("f23", 0x6e),
            ("f24", 0x76),
            ("begin", 0x4c),
            ("printscreen", 0xe037),
            ("back", 0xe06a),
            ("forward", 0xe069),
        ] {
            for modifiers in [plain, Modifiers::control() | Modifiers::shift()] {
                let key = Keystroke {
                    key: name.into(),
                    key_char: None,
                    modifiers,
                };
                assert_eq!(
                    key_scancode(&key, modifiers, false),
                    Some((code, modifiers)),
                    "{name}"
                );
                assert_eq!(scancode(&key.key), Some(code));
            }
        }
    }

    #[test]
    fn named_keypad_operators_reach_the_remote_keyboard_without_a_synthetic_shift() {
        for (name, text, code) in [
            ("divide", "/", 0xe035),
            ("multiply", "*", 0x37),
            ("subtract", "-", 0x4a),
            ("add", "+", 0x4e),
            ("decimal", ".", 0x53),
        ] {
            for modifiers in [
                Modifiers::default(),
                Modifiers::shift(),
                Modifiers::control(),
            ] {
                let key = Keystroke {
                    key: name.into(),
                    key_char: Some(text.into()),
                    modifiers,
                };
                assert_eq!(
                    key_scancode(&key, modifiers, false),
                    Some((code, modifiers)),
                    "{name}"
                );
                assert_eq!(scancode(&key.key), Some(code));
            }
        }
    }

    #[test]
    fn english_typing_reaches_remote_ime_as_keys_including_candidate_selection() {
        let plain = Modifiers::default();
        for (key, text, code) in [
            ("n", Some("n"), 0x31),
            ("i", Some("i"), 0x17),
            ("h", Some("h"), 0x23),
            ("a", Some("a"), 0x1e),
            ("o", Some("o"), 0x18),
            ("space", Some(" "), 0x39),
            ("1", Some("1"), 0x02),
            ("5", Some("5"), 0x06),
            (".", Some("."), 0x34),
            ("'", Some("'"), 0x28),
            ("enter", None, 0x1c),
            ("backspace", None, 0x0e),
            ("delete", None, 0xe053),
            ("f12", None, 0x58),
        ] {
            let key = Keystroke {
                key: key.into(),
                key_char: text.map(str::to_owned),
                modifiers: plain,
            };
            assert_eq!(key_scancode(&key, plain, false), Some((code, plain)));
        }
    }

    #[test]
    fn shifted_symbols_preserve_shift_and_release_the_same_key_after_shift_is_released() {
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        for (shifted, plain) in [
            ("!", "1"),
            ("@", "2"),
            ("#", "3"),
            ("$", "4"),
            ("%", "5"),
            ("^", "6"),
            ("&", "7"),
            ("*", "8"),
            ("(", "9"),
            (")", "0"),
            ("_", "-"),
            ("+", "="),
            ("{", "["),
            ("}", "]"),
            (":", ";"),
            ("\"", "'"),
            ("~", "`"),
            ("|", "\\"),
            ("<", ","),
            (">", "."),
            ("?", "/"),
        ] {
            // GPUI's symbol event omits Shift; Window still knows it is held.
            let key = Keystroke {
                key: shifted.into(),
                key_char: Some(shifted.into()),
                modifiers: Modifiers::default(),
            };
            let (code, modifiers) = key_scancode(&key, shift, false).unwrap();
            assert_eq!(modifiers, shift);
            let mut held = BTreeSet::from([code]);
            assert!(held.remove(&scancode(plain).unwrap()));
            assert_eq!(scancode(shifted), Some(code));
        }
    }

    #[test]
    fn synchronized_caps_lock_keeps_letters_on_the_remote_keyboard() {
        for shift in [false, true] {
            let text = if shift { "a" } else { "A" };
            let physical = Modifiers {
                shift,
                ..Default::default()
            };
            let key = Keystroke {
                key: "a".into(),
                key_char: Some(text.into()),
                modifiers: physical,
            };
            assert_eq!(key_scancode(&key, physical, true), Some((0x1e, physical)));
            assert_eq!(key_scancode(&key, physical, false), None);
        }
    }

    #[test]
    fn local_layout_text_and_altgr_keep_unicode_delivery() {
        let plain = Modifiers::default();
        for (key, text) in [
            ("n", "你"),
            ("q", "ๆ"),
            ("eacute", "é"),
            ("multiply", "×"),
            ("a", "A"),
            ("a", "abc"),
            ("!", "!"),
        ] {
            let key = Keystroke {
                key: key.into(),
                key_char: Some(text.into()),
                modifiers: plain,
            };
            assert_eq!(key_scancode(&key, plain, false), None);
        }
        let alt_gr = Modifiers {
            control: true,
            alt: true,
            ..plain
        };
        let key = Keystroke {
            key: "q".into(),
            key_char: Some("@".into()),
            modifiers: alt_gr,
        };
        assert_eq!(key_scancode(&key, alt_gr, false), None);
        assert_eq!(alt_gr_text(&key), Some("@"));

        let shift = Modifiers {
            shift: true,
            ..plain
        };
        // Caps Lock+Shift and layouts with shifted digits must retain their
        // committed text rather than becoming uppercase letters or US symbols.
        for key in ["a", "1"] {
            let key = Keystroke {
                key: key.into(),
                key_char: Some(key.into()),
                modifiers: shift,
            };
            assert_eq!(key_scancode(&key, shift, false), None);
        }
    }

    #[test]
    fn shifted_letters_and_shortcuts_keep_remote_modifiers() {
        for (modifiers, text) in [
            (
                Modifiers {
                    shift: true,
                    ..Modifiers::default()
                },
                Some("A"),
            ),
            (
                Modifiers {
                    control: true,
                    ..Modifiers::default()
                },
                None,
            ),
        ] {
            let key = Keystroke {
                key: "a".into(),
                key_char: text.map(str::to_owned),
                modifiers,
            };
            assert_eq!(
                key_scancode(&key, modifiers, false),
                Some((0x1e, modifiers))
            );
        }
    }

    #[test]
    fn clipboard_shortcuts_respect_remote_modifiers_and_sharing_setting() {
        let ctrl = Modifiers {
            control: true,
            ..Modifiers::default()
        };
        let ctrl_shift = Modifiers {
            shift: true,
            ..ctrl
        };
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        assert_eq!(
            paste_shortcut("v", ctrl, true),
            Some(RdpPasteShortcut::CtrlV)
        );
        assert_eq!(
            paste_shortcut("v", ctrl_shift, true),
            Some(RdpPasteShortcut::CtrlShiftV)
        );
        assert_eq!(
            paste_shortcut("insert", shift, true),
            Some(RdpPasteShortcut::ShiftInsert)
        );
        assert_eq!(paste_shortcut("v", ctrl, false), None);
        assert_eq!(paste_shortcut("v", ctrl_shift, false), None);
        assert_eq!(paste_shortcut("insert", shift, false), None);
        for mods in [ctrl, ctrl_shift] {
            assert_eq!(
                paste_shortcut("v", Modifiers { alt: true, ..mods }, true),
                None
            );
            assert_eq!(
                paste_shortcut(
                    "v",
                    Modifiers {
                        platform: true,
                        ..mods
                    },
                    true
                ),
                None
            );
        }
        assert!(copy_shortcut("c", ctrl));
        assert!(copy_shortcut("c", ctrl_shift));
        assert!(copy_shortcut("x", ctrl));
        assert!(copy_shortcut("insert", ctrl));
        assert!(!copy_shortcut("insert", ctrl_shift));
        assert!(!copy_shortcut("x", ctrl_shift));
        assert!(!copy_shortcut("c", ctrl | Modifiers::alt()));
        assert!(!copy_shortcut("c", shift));
        assert_eq!(paste_shortcut("c", ctrl, true), None);
        assert_eq!(paste_shortcut("v", Modifiers::default(), true), None);
    }

    #[test]
    fn local_clipboard_rejects_unsupported_text_before_retaining_a_snapshot() {
        assert_eq!(clipboard_text(None), Ok(None));
        assert_eq!(
            clipboard_text(Some(ClipboardItem::new_string("中文😀\nline two".into()))),
            Ok(Some("中文😀\nline two".into())),
        );
        assert_eq!(
            clipboard_text(Some(ClipboardItem::new_string("a\0b".into()))),
            Err(i18n_key::RDP_CLIPBOARD_TEXT_CANNOT_CONTAIN_NUL_CHARACTERS),
        );
        assert_eq!(
            clipboard_text(Some(ClipboardItem::new_string(
                "x".repeat(rustterm::rdp::MAX_CLIPBOARD_BYTES + 1)
            ))),
            Err(i18n_key::RDP_CLIPBOARD_TEXT_IS_LIMITED_TO_1_MIB),
        );
    }
}
