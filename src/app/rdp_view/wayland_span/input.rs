use super::{Span, State};
use crate::app::{
    input_capture::{KeyboardIndicators, PhysicalReleaseGesture},
    rdp_view::input::{copy_shortcut, paste_shortcut},
};
use gpui::Modifiers;
use rustterm::rdp::{RdpCommand, RdpMouseButton, RdpPasteShortcut};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum,
    protocol::{wl_keyboard, wl_pointer, wl_registry, wl_seat, wl_surface},
};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1 as manager,
    zwp_keyboard_shortcuts_inhibitor_v1 as inhibitor,
};

mod device;
use device::{Axis, scancode};

pub(in crate::app::rdp_view) enum SpanEvent {
    Exit,
    Input(RdpCommand),
    Copy,
    Paste(RdpPasteShortcut),
    SecureAttention,
}

#[derive(Default)]
pub(super) struct Input {
    seat: Option<(u32, wl_seat::WlSeat)>,
    manager: Option<(u32, manager::ZwpKeyboardShortcutsInhibitManagerV1)>,
    inhibition: Option<inhibitor::ZwpKeyboardShortcutsInhibitorV1>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pub(super) keyboard_output: Option<u32>,
    pub(super) pointer: Option<wl_pointer::WlPointer>,
    pub(super) serial: Option<u32>,
    pub(super) surface: Option<wl_surface::WlSurface>,
    pub(super) clipboard: bool,
    pub(super) position: Option<(u16, u16)>,
    buttons: BTreeSet<u32>,
    axes: [Axis; 2],
    keys: BTreeSet<u32>,
    sent: BTreeSet<u32>,
    gesture: PhysicalReleaseGesture,
    indicators: KeyboardIndicators,
    last_locks: Option<rustrdp::KeyboardLocks>,
    pending_blur: bool,
    repeat_settings: Option<(Duration, Duration)>,
    repeating: Option<(u32, Instant)>,
}

impl Span {
    pub(in crate::app::rdp_view) fn reactivate_keyboard(&mut self) -> Vec<RdpCommand> {
        let input = &mut self.state.input;
        input.restore_keyboard(input.indicators.snapshot())
    }
}

impl Input {
    pub(super) fn global(
        &mut self,
        registry: &wl_registry::WlRegistry,
        name: u32,
        interface: &str,
        version: u32,
        qh: &QueueHandle<State>,
    ) {
        if interface == wl_seat::WlSeat::interface().name && version >= 5 && self.seat.is_none() {
            self.seat = Some((name, registry.bind(name, version.min(8), qh, ())));
        } else if interface == manager::ZwpKeyboardShortcutsInhibitManagerV1::interface().name
            && self.manager.is_none()
        {
            self.manager = Some((name, registry.bind(name, 1, qh, ())));
        }
    }

    pub(super) fn global_remove(&mut self, name: u32) -> bool {
        if self.manager.as_ref().is_some_and(|m| m.0 == name) {
            self.end_inhibition();
            self.manager = None;
        }
        self.seat.as_ref().is_some_and(|s| s.0 == name)
    }

    pub(super) fn is_available(&self) -> bool {
        self.keyboard.is_some() && self.pointer.is_some()
    }

    pub(super) fn repeat_after(&self) -> Option<Duration> {
        self.repeating
            .map(|(_, time)| time.saturating_duration_since(Instant::now()))
    }

    pub(super) fn repeat(&mut self, events: &mut Vec<SpanEvent>) {
        if std::mem::take(&mut self.pending_blur) {
            self.release(events);
        }
        if let Some((key, time)) = self.repeating
            && let Some((_, interval)) = self.repeat_settings
            && Instant::now() >= time
            && let Some(scancode) = scancode(key)
        {
            events.push(SpanEvent::Input(RdpCommand::Key {
                scancode,
                pressed: true,
            }));
            self.repeating = Some((key, Instant::now() + interval));
        }
    }

    fn release(&mut self, events: &mut Vec<SpanEvent>) {
        self.sent.clear();
        self.keys.clear();
        self.buttons.clear();
        self.gesture.reset();
        self.repeating = None;
        self.last_locks = None;
        events.push(SpanEvent::Input(RdpCommand::ReleaseAll));
    }

    fn restore_keyboard(&mut self, locks: Option<rustrdp::KeyboardLocks>) -> Vec<RdpCommand> {
        // RDP reactivation discards input state. Holding a text key across it
        // must not replay that text or restart repeat on the new desktop.
        self.repeating = None;
        self.buttons.clear();
        self.sent
            .retain(|code| matches!(code, 29 | 42 | 54 | 56 | 97 | 100 | 125 | 126));
        self.last_locks = locks;
        let mut commands = vec![RdpCommand::ReleaseAll];
        commands.extend(locks.map(RdpCommand::SynchronizeKeyboard));
        commands.extend(
            self.sent
                .iter()
                .filter_map(|&key| scancode(key))
                .map(|scancode| RdpCommand::Key {
                    scancode,
                    pressed: true,
                }),
        );
        commands
    }

    fn end_inhibition(&mut self) {
        if let Some(inhibitor) = self.inhibition.take() {
            inhibitor.destroy();
        }
    }

    fn enter(
        &mut self,
        surface: &wl_surface::WlSurface,
        keys: &[u8],
        events: &mut Vec<SpanEvent>,
        qh: &QueueHandle<State>,
    ) {
        let (codes, _) = keys.as_chunks::<4>();
        let held: Vec<_> = codes
            .iter()
            .map(|bytes| u32::from_ne_bytes(*bytes))
            .collect();
        if !self.sent.iter().all(|key| held.contains(key)) {
            self.release(events);
        }
        self.pending_blur = false;
        self.keys = held.iter().copied().collect();
        self.gesture.prime(&held);
        self.indicators.focus(true);
        self.last_locks = None;
        self.end_inhibition();
        if let (Some((_, mgr)), Some((_, seat))) = (&self.manager, &self.seat) {
            self.inhibition = Some(mgr.inhibit_shortcuts(surface, seat, qh, ()));
        }
    }

    fn modifiers(&self) -> Modifiers {
        Modifiers {
            control: self.sent.contains(&29) || self.sent.contains(&97),
            alt: self.sent.contains(&56) || self.sent.contains(&100),
            shift: self.sent.contains(&42) || self.sent.contains(&54),
            platform: self.sent.contains(&125) || self.sent.contains(&126),
            ..Default::default()
        }
    }

    fn key(&mut self, key: u32, pressed: bool, events: &mut Vec<SpanEvent>) {
        let changed = if pressed {
            self.keys.insert(key)
        } else {
            self.keys.remove(&key)
        };
        if !changed {
            return;
        }
        if !self.buttons.is_empty() {
            self.gesture.interrupt();
        }
        let release_chord = self.gesture.key_changed(key, pressed);
        if !pressed {
            if self.repeating.is_some_and(|r| r.0 == key) {
                self.repeating = None;
            }
            if self.sent.remove(&key)
                && let Some(scancode) = scancode(key)
            {
                events.push(SpanEvent::Input(RdpCommand::Key {
                    scancode,
                    pressed: false,
                }));
            }
            if release_chord && self.buttons.is_empty() {
                events.push(SpanEvent::Exit);
            }
            return;
        }

        self.repeating = None;
        let mods = self.modifiers();
        if mods == (Modifiers::control() | Modifiers::alt()) && !self.keys.contains(&100) {
            match key {
                102 | 119 => {
                    events.push(SpanEvent::Exit);
                    return;
                }
                107 => {
                    events.push(SpanEvent::SecureAttention);
                    return;
                }
                _ => {}
            }
        }
        if key == 119 {
            // MS-RDPBCGR 2.2.8.1.1.3.1.1.1: Pause is a complete sequence with
            // EXTENDED1 on Ctrl, never a standalone Ctrl or a NumLock toggle.
            for pressed in [true, false] {
                for scancode in [0xe11d, 0x45] {
                    events.push(SpanEvent::Input(RdpCommand::Key { scancode, pressed }));
                }
            }
            return;
        }
        let symbol = match key {
            46 => "c",
            45 => "x",
            47 => "v",
            110 => "insert",
            _ => "",
        };
        if let Some(shortcut) = paste_shortcut(symbol, mods, self.clipboard) {
            events.push(SpanEvent::Paste(shortcut));
            return;
        }
        if self.clipboard && copy_shortcut(symbol, mods) {
            events.push(SpanEvent::Copy);
        }
        if let Some(scancode) = scancode(key) {
            self.sent.insert(key);
            events.push(SpanEvent::Input(RdpCommand::Key {
                scancode,
                pressed: true,
            }));
            if self.indicators.key_repeats(key)
                && let Some((delay, _)) = self.repeat_settings
            {
                self.repeating = Some((key, Instant::now() + delay));
            }
        }
    }

    fn pointer_left(&mut self, events: &mut Vec<SpanEvent>) {
        if let Some((x, y)) = self.position {
            for code in std::mem::take(&mut self.buttons) {
                if let Some(button) = mouse_button(code) {
                    events.push(SpanEvent::Input(RdpCommand::MouseButton {
                        button,
                        pressed: false,
                        x,
                        y,
                    }));
                }
            }
        }
        self.surface = None;
        self.serial = None;
        self.position = None;
        self.axes = Default::default();
    }
}

fn mouse_button(code: u32) -> Option<RdpMouseButton> {
    Some(match code {
        0x110 => RdpMouseButton::Left,
        0x111 => RdpMouseButton::Right,
        0x112 => RdpMouseButton::Middle,
        0x113 | 0x116 => RdpMouseButton::Back,
        0x114 | 0x115 => RdpMouseButton::Forward,
        _ => return None,
    })
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            let input = &mut state.input;
            if caps.contains(wl_seat::Capability::Keyboard) {
                input
                    .keyboard
                    .get_or_insert_with(|| seat.get_keyboard(qh, ()));
            } else if let Some(keyboard) = input.keyboard.take() {
                keyboard.release();
                input.end_inhibition();
                input.keyboard_output = None;
                input.indicators.focus(false);
                input.release(&mut state.events);
            }
            if caps.contains(wl_seat::Capability::Pointer) {
                input
                    .pointer
                    .get_or_insert_with(|| seat.get_pointer(qh, ()));
            } else if let Some(pointer) = input.pointer.take() {
                pointer.release();
                input.pointer_left(&mut state.events);
            }
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for State {
    fn event(
        state: &mut Self,
        keyboard: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if state.input.keyboard.as_ref() != Some(keyboard) {
            return;
        }
        match event {
            wl_keyboard::Event::Keymap { format, fd, size } => {
                state.input.indicators.keymap(format, fd, size)
            }
            wl_keyboard::Event::Enter { surface, keys, .. } => {
                if let Some(screen) = state.screens.iter().find(|s| s.surface == surface) {
                    state.input.keyboard_output = Some(screen.output);
                    state.input.enter(&surface, &keys, &mut state.events, qh)
                }
            }
            wl_keyboard::Event::Leave { .. } => {
                state.input.pending_blur = true;
                state.input.keyboard_output = None;
                state.input.indicators.focus(false);
                state.input.end_inhibition();
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                let input = &mut state.input;
                input
                    .indicators
                    .modifiers(mods_depressed, mods_latched, mods_locked, group);
                if let Some(locks) = input.indicators.snapshot()
                    && input.last_locks != Some(locks)
                {
                    input.last_locks = Some(locks);
                    state
                        .events
                        .push(SpanEvent::Input(RdpCommand::SynchronizeKeyboard(locks)));
                }
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(s),
                ..
            } if state.input.indicators.focused => match s {
                wl_keyboard::KeyState::Pressed => state.input.key(key, true, &mut state.events),
                wl_keyboard::KeyState::Released => state.input.key(key, false, &mut state.events),
                _ => {}
            },
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                state.input.repeating = None;
                state.input.repeat_settings = (rate > 0 && delay >= 0).then(|| {
                    (
                        Duration::from_millis(delay as u64),
                        Duration::from_secs_f64(1. / f64::from(rate)),
                    )
                });
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for State {
    fn event(
        state: &mut Self,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if state.input.pointer.as_ref() != Some(pointer) {
            return;
        }
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } if state.is_our_surface(&surface) => {
                state.input.serial = Some(serial);
                state.input.surface = Some(surface);
                state.pointer_motion(surface_x, surface_y);
                state.apply_pointer(qh);
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => state.pointer_motion(surface_x, surface_y),
            wl_pointer::Event::Leave { .. } => state.input.pointer_left(&mut state.events),
            wl_pointer::Event::Button {
                button: code,
                state: WEnum::Value(s),
                ..
            } => {
                let (Some((x, y)), Some(button)) = (state.input.position, mouse_button(code))
                else {
                    return;
                };
                let pressed = match s {
                    wl_pointer::ButtonState::Pressed => true,
                    wl_pointer::ButtonState::Released => false,
                    _ => return,
                };
                let changed = if pressed {
                    state.input.buttons.insert(code)
                } else {
                    state.input.buttons.remove(&code)
                };
                if changed {
                    state.input.gesture.interrupt();
                    state.events.push(SpanEvent::Input(RdpCommand::MouseButton {
                        button,
                        pressed,
                        x,
                        y,
                    }));
                }
            }
            wl_pointer::Event::Axis { axis, value, .. } => {
                if let Some(axis) = state.input.axis(axis) {
                    axis.distance += value;
                }
            }
            wl_pointer::Event::AxisDiscrete { axis, discrete } => {
                if let Some(axis) = state.input.axis(axis) {
                    axis.units = Some(discrete.saturating_mul(120));
                }
            }
            wl_pointer::Event::AxisValue120 { axis, value120 } => {
                if let Some(axis) = state.input.axis(axis) {
                    axis.units = Some(value120);
                }
            }
            wl_pointer::Event::Frame => {
                if let Some((x, y)) = state.input.position {
                    for (idx, axis) in state.input.axes.iter_mut().enumerate() {
                        let horizontal = idx == 1;
                        let delta = axis.take(if horizontal { 1. } else { -1. });
                        if delta != 0 {
                            state.input.gesture.interrupt();
                            state.events.push(SpanEvent::Input(RdpCommand::Wheel {
                                horizontal,
                                delta,
                                x,
                                y,
                            }));
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

impl Input {
    fn axis(&mut self, axis: WEnum<wl_pointer::Axis>) -> Option<&mut Axis> {
        self.position?;
        match axis {
            WEnum::Value(wl_pointer::Axis::VerticalScroll) => Some(&mut self.axes[0]),
            WEnum::Value(wl_pointer::Axis::HorizontalScroll) => Some(&mut self.axes[1]),
            _ => None,
        }
    }
}

impl State {
    fn pointer_motion(&mut self, x: f64, y: f64) {
        self.input.position = self
            .input
            .surface
            .as_ref()
            .and_then(|surface| self.remote_position(surface, x, y));
        if let Some((x, y)) = self.input.position {
            self.events
                .push(SpanEvent::Input(RdpCommand::Pointer { x, y }));
        }
    }
}

wayland_client::delegate_noop!(State: ignore manager::ZwpKeyboardShortcutsInhibitManagerV1);
impl Dispatch<inhibitor::ZwpKeyboardShortcutsInhibitorV1, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &inhibitor::ZwpKeyboardShortcutsInhibitorV1,
        event: inhibitor::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.input.inhibition.as_ref() == Some(proxy)
            && matches!(event, inhibitor::Event::Inactive)
        {
            state.input.release(&mut state.events);
            state.input.end_inhibition();
        }
    }
}

#[cfg(test)]
mod tests;
