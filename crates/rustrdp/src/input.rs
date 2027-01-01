//! MS-RDPBCGR §2.2.8.1: bounded fast-path and slow-path client input.
use std::collections::BTreeSet;

use crate::{ConnectionInfo, Error, Result, wire};

mod concurrent;
pub(crate) use concurrent::SessionInput;
pub use concurrent::{EncodedInput, InputController, InputGeneration};

const MAX_PACKET_EVENTS: usize = u8::MAX as usize;
const CONTROL: [u16; 2] = [0x1d, 0xe01d];
const SHIFT: [u16; 2] = [0x2a, 0x36];

/// Logical button independent of the client's native window system.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MouseButton {
    /// Primary button.
    Left,
    /// Secondary button.
    Right,
    /// Middle or wheel button.
    Middle,
    /// Back button. Absolute events require extended mouse support.
    Back,
    /// Forward button. Absolute events require extended mouse support.
    Forward,
}

/// Server IME state from MS-RDPBCGR §2.2.8.2.2.1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyboardIme {
    /// Whether the server opened its input method.
    pub open: bool,
    /// Raw IME_CMODE flags. Hosts should only apply the modes they support.
    pub conversion_mode: u32,
}

impl KeyboardIme {
    /// IME_CMODE_NOCONVERSION explicitly disables conversion even on an open IME.
    pub fn active(self) -> bool {
        self.open && self.conversion_mode & 0x100 == 0
    }
}

/// Toggle-key state shared by input synchronization and keyboard LED reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyboardLocks {
    /// Scroll Lock is on.
    pub scroll_lock: bool,
    /// Num Lock is on.
    pub num_lock: bool,
    /// Caps Lock is on.
    pub caps_lock: bool,
    /// Kana Lock is on.
    pub kana_lock: bool,
}

impl KeyboardLocks {
    pub(crate) fn from_flags(flags: u16) -> Self {
        Self {
            scroll_lock: flags & 1 != 0,
            num_lock: flags & 2 != 0,
            caps_lock: flags & 4 != 0,
            kana_lock: flags & 8 != 0,
        }
    }

    fn flags(self) -> u8 {
        u8::from(self.scroll_lock)
            | (u8::from(self.num_lock) << 1)
            | (u8::from(self.caps_lock) << 2)
            | (u8::from(self.kana_lock) << 3)
    }
}

/// Mouse input while the client has locked the local pointer. The remote
/// host owns pointer acceleration and position. See MS-RDPBCGR 2.2.8.1.1.3.1.1.7.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelativeMouse {
    /// Signed movement since the previous sample, in native device units.
    Move {
        /// Positive to the right.
        dx: i16,
        /// Positive downwards.
        dy: i16,
    },
    /// Change a button at the current remote position.
    Button {
        /// Button to update.
        button: MouseButton,
        /// True for button-down, false for button-up.
        pressed: bool,
    },
    /// Ordinary wheel input without an absolute move.
    Wheel {
        /// True for horizontal scrolling.
        horizontal: bool,
        /// Signed Windows wheel units, 120 per notch.
        delta: i16,
    },
}

/// One local input operation in remote desktop coordinates.
///
/// Coordinates are clamped to the current desktop. Keyboard events preserve
/// press/release ordering; use [`Input::ReleaseAll`] on local focus loss.
#[derive(Clone, Debug)]
pub enum Input {
    /// Synchronize the host toggle keys on acquiring keyboard focus.
    ///
    /// A synchronization resets the server's pressed state. While a key or
    /// button is held, the latest snapshot waits for its release. A new key
    /// press can change the operating system's toggles and invalidates a
    /// deferred snapshot; sample again when input is idle. Focus loss cancels
    /// deferred synchronization through [`Input::ReleaseAll`].
    Synchronize(KeyboardLocks),
    /// Set-1 scan code, optionally prefixed by E0 or E1.
    Key {
        /// Scan code in the low byte; optional prefix in the high byte.
        scancode: u16,
        /// True for key-down (including repeat), false for key-up.
        pressed: bool,
    },
    /// Text or IME commit, at most 4096 UTF-8 bytes, requiring Unicode support.
    /// Each character is encoded as UTF-16 key-down and key-up events.
    Unicode(String),
    /// Send a temporary Ctrl+V chord while preserving already held keys.
    ///
    /// This only encodes keyboard input. The caller must first publish the
    /// clipboard and wait for the server to accept it. Held Shift, Alt and
    /// Windows modifiers are temporarily released and then restored; keys
    /// introduced by the chord are released before returning.
    Paste,
    /// Send Ctrl+Shift+V with the same clipboard and held-key guarantees as
    /// [`Input::Paste`]. Applications such as terminals use this shortcut.
    PasteWithShift,
    /// Send Shift+Insert, preserving physical keys held across the gesture.
    PasteWithShiftInsert,
    /// Send a relative mouse event when [`ConnectionInfo::relative_mouse`] allows it.
    RelativeMouse(RelativeMouse),
    /// Move the remote pointer.
    Pointer {
        /// Horizontal coordinate in remote desktop pixels.
        x: u16,
        /// Vertical coordinate in remote desktop pixels.
        y: u16,
    },
    /// Move the pointer and change a button's pressed state.
    MouseButton {
        /// Button to update.
        button: MouseButton,
        /// True for button-down, false for button-up.
        pressed: bool,
        /// Horizontal coordinate in remote desktop pixels.
        x: u16,
        /// Vertical coordinate in remote desktop pixels.
        y: u16,
    },
    /// Signed Windows wheel units: 120 per notch.
    Wheel {
        /// True for horizontal scrolling; requires negotiated support.
        horizontal: bool,
        /// Signed rotation; positive values scroll up or right.
        delta: i16,
        /// Horizontal coordinate in remote desktop pixels.
        x: u16,
        /// Vertical coordinate in remote desktop pixels.
        y: u16,
    },
    /// Release all keys and buttons tracked by the session, once each.
    ReleaseAll,
}

#[derive(Default)]
pub(crate) struct InputState {
    keys: BTreeSet<u16>,
    buttons: BTreeSet<MouseButton>,
    pending_locks: Option<KeyboardLocks>,
    position: (u16, u16),
    wheel_positioned: bool,
    relative: bool,
}

#[derive(Clone, Copy)]
enum KeyAction {
    Press,
    Repeat,
    Release,
}

enum Event {
    Synchronize(KeyboardLocks),
    Key {
        code: u8,
        extended: u8,
        action: KeyAction,
    },
    Unicode {
        code: u16,
        released: bool,
    },
    Relative {
        flags: u16,
        dx: i16,
        dy: i16,
    },
    Mouse {
        extended: bool,
        flags: u16,
        x: u16,
        y: u16,
    },
}

impl InputState {
    pub fn position(&self) -> (u16, u16) {
        self.position
    }

    pub fn keep_awake(
        &mut self,
        position: (u16, u16),
        info: &ConnectionInfo,
    ) -> Result<Vec<Vec<u8>>> {
        // Never turn a held button/modifier into a drag or application gesture.
        if self.relative || !self.keys.is_empty() || !self.buttons.is_empty() {
            return Ok(Vec::new());
        }
        if info.width == 0 || info.height == 0 {
            return Err(Error::Invalid("input dimensions"));
        }
        let (x, y) = (
            position.0.min(info.width - 1),
            position.1.min(info.height - 1),
        );
        let nearby = if info.width > 1 {
            (if x + 1 < info.width { x + 1 } else { x - 1 }, y)
        } else if info.height > 1 {
            (x, if y + 1 < info.height { y + 1 } else { y - 1 })
        } else {
            return Ok(Vec::new());
        };
        // Actual motion matters: compositors may ignore a repeated coordinate.
        // One packet preserves the move/restore ordering without interleaving
        // user input or leaving a synthetic key/button pressed on cancellation.
        let events = [nearby, (x, y)].map(|(x, y)| Event::Mouse {
            extended: false,
            flags: 0x0800,
            x,
            y,
        });
        let movement = packet(&events, info)?;
        self.wheel_positioned = false;
        Ok(vec![movement])
    }

    pub fn encode(&mut self, input: Input, info: &ConnectionInfo) -> Result<Vec<Vec<u8>>> {
        self.encode_with_motion(&input, info, &[])
    }

    fn encode_with_motion(
        &mut self,
        input: &Input,
        info: &ConnectionInfo,
        preceding: &[(u16, u16)],
    ) -> Result<Vec<Vec<u8>>> {
        let packets = self.encode_packets(input, info, preceding)?;
        // An ordered absolute move already establishes the position for the next
        // rotation. Keys and buttons can trigger a server-side pointer warp.
        if !packets.is_empty() {
            self.wheel_positioned = matches!(input, Input::Pointer { .. } | Input::Wheel { .. });
        }
        Ok(packets)
    }

    fn encode_packets(
        &mut self,
        input: &Input,
        info: &ConnectionInfo,
        preceding: &[(u16, u16)],
    ) -> Result<Vec<Vec<u8>>> {
        if info.width == 0 || info.height == 0 {
            return Err(Error::Invalid("input dimensions"));
        }
        let mut events = Vec::new();
        match *input {
            Input::Synchronize(locks) => self.pending_locks = Some(locks),
            Input::Key { scancode, pressed } => {
                if !matches!(scancode >> 8, 0 | 0xe0 | 0xe1) {
                    return Err(Error::Invalid("keyboard scan code"));
                }
                let action = match pressed {
                    true if self.keys.insert(scancode) => {
                        self.pending_locks = None;
                        KeyAction::Press
                    }
                    true => KeyAction::Repeat,
                    false if self.keys.remove(&scancode) => KeyAction::Release,
                    false => return Ok(Vec::new()),
                };
                events.push(key(scancode, action));
            }
            Input::Unicode(ref text) => return unicode_packets(text, info),
            Input::Paste => self.paste(0x2f, &[CONTROL], &mut events),
            Input::PasteWithShift => self.paste(0x2f, &[CONTROL, SHIFT], &mut events),
            Input::PasteWithShiftInsert => self.paste(0xe052, &[SHIFT], &mut events),
            Input::RelativeMouse(mouse) => {
                if !info.relative_mouse {
                    return Err(Error::Unsupported("relative mouse"));
                }
                match mouse {
                    RelativeMouse::Move { dx, dy } => events.push(Event::Relative {
                        flags: 0x0800,
                        dx,
                        dy,
                    }),
                    RelativeMouse::Button { button, pressed } => {
                        if self.set_button(button, pressed) {
                            events.push(relative_button(button, pressed));
                        }
                    }
                    RelativeMouse::Wheel { horizontal, delta } => {
                        check_wheel(horizontal, info)?;
                        wheel(horizontal, delta, &mut events);
                    }
                }
                self.relative = true;
            }
            Input::Pointer { x, y } => {
                if preceding.is_empty() {
                    let event = self.move_to(x, y, info);
                    return Ok(vec![packet(&[event], info)?]);
                }
                events.reserve_exact(preceding.len() + 1);
                events.extend(preceding.iter().map(|&(x, y)| self.move_to(x, y, info)));
                events.push(self.move_to(x, y, info));
            }
            Input::MouseButton {
                button,
                pressed,
                x,
                y,
            } => {
                if !absolute_button_supported(button, info) {
                    return Err(Error::Unsupported("extended mouse buttons"));
                }
                let changed = self.set_button(button, pressed);
                let previous = self.position;
                let movement = self.move_to(x, y, info);
                // Button events carry their own coordinates (MS-RDPBCGR
                // 2.2.8.1.1.3.1.1.3/.4). A repeated button state at a new
                // pixel is still a move.
                if previous != self.position {
                    events.push(movement);
                }
                if changed {
                    events.push(mouse_button(button, pressed, self.position));
                }
            }
            Input::Wheel {
                horizontal,
                delta,
                x,
                y,
            } => {
                check_wheel(horizontal, info)?;
                // MS-RDPBCGR 2.2.8.1.1.3.1.1.3: servers SHOULD ignore wheel
                // coordinates. An ordered MOVE establishes the pointer position.
                let previous = self.position;
                let movement = self.move_to(x, y, info);
                if !self.wheel_positioned || self.position != previous || delta == 0 {
                    events.push(movement);
                }
                wheel(horizontal, delta, &mut events);
            }
            Input::ReleaseAll => {
                self.pending_locks = None;
                // MS-RDPBCGR 2.2.8.1.1.3.1.1.1 and 2.2.8.1.2.2.1 require
                // Pause's E1 Ctrl and Num Lock releases in that order.
                const PAUSE: [u16; 2] = [0xe11d, 0x45];
                if PAUSE.iter().all(|code| self.keys.contains(code)) {
                    for code in PAUSE {
                        self.keys.remove(&code);
                        events.push(key(code, KeyAction::Release));
                    }
                }
                events.extend(
                    std::mem::take(&mut self.keys)
                        .into_iter()
                        .map(|code| key(code, KeyAction::Release)),
                );
                // Pointer mode and negotiated capabilities can change while held.
                for button in std::mem::take(&mut self.buttons) {
                    let absolute = absolute_button_supported(button, info);
                    if info.relative_mouse && (self.relative || !absolute) {
                        events.push(relative_button(button, false));
                    } else if absolute {
                        events.push(mouse_button(button, false, self.position));
                    }
                }
                self.relative = false;
            }
        }
        // MS-RDPBCGR 3.2.5.8.1.1: syncing with all keys/buttons up avoids
        // replaying a held character, hotkey or drag after the state reset.
        if let Some(locks) = self.pending_locks
            && self.keys.is_empty()
            && self.buttons.is_empty()
        {
            self.pending_locks = None;
            events.push(Event::Synchronize(locks));
        }
        events
            .chunks(MAX_PACKET_EVENTS)
            .map(|events| packet(events, info))
            .collect()
    }

    fn set_button(&mut self, button: MouseButton, pressed: bool) -> bool {
        if pressed {
            self.buttons.insert(button)
        } else {
            self.buttons.remove(&button)
        }
    }

    fn move_to(&mut self, x: u16, y: u16, info: &ConnectionInfo) -> Event {
        self.relative = false;
        self.position = (x.min(info.width - 1), y.min(info.height - 1));
        Event::Mouse {
            extended: false,
            flags: 0x0800,
            x: self.position.0,
            y: self.position.1,
        }
    }

    fn paste(&self, scancode: u16, modifiers: &[[u16; 2]], events: &mut Vec<Event>) {
        use KeyAction::{Press, Release, Repeat};
        const ALT: [u16; 2] = [0x38, 0xe038];
        const LOGO: [u16; 2] = [0xe05b, 0xe05c];
        let incompatible = [CONTROL, SHIFT, ALT, LOGO]
            .into_iter()
            .filter(|pair| !modifiers.contains(pair))
            .flatten()
            .filter(|code| self.keys.contains(code));
        let synthetic = modifiers
            .iter()
            .filter(|pair| !pair.iter().any(|code| self.keys.contains(code)))
            .map(|pair| pair[0]);
        events.extend(incompatible.clone().map(|code| key(code, Release)));
        events.extend(synthetic.clone().map(|code| key(code, Press)));
        // Repeating a physically held target key keeps its real key-up paired.
        if self.keys.contains(&scancode) {
            events.push(key(scancode, Repeat));
        } else {
            events.extend([key(scancode, Press), key(scancode, Release)]);
        }
        events.extend(synthetic.rev().map(|code| key(code, Release)));
        events.extend(incompatible.map(|code| key(code, Press)));
    }
}

fn unicode_packets(text: &str, info: &ConnectionInfo) -> Result<Vec<Vec<u8>>> {
    if !info.unicode_input {
        return Err(Error::Unsupported("Unicode input"));
    }
    if text.len() > 4096 {
        return Err(Error::Limit("input text"));
    }
    let mut events = Vec::with_capacity((text.len() * 2).min(MAX_PACKET_EVENTS));
    let mut packets = Vec::new();
    for character in text.chars() {
        let mut buffer = [0; 2];
        let units = character.encode_utf16(&mut buffer);
        // Reactivation can revoke unwritten PDUs. Finish each character's UTF-16
        // key-down and key-up events within the same PDU.
        if events.len() + units.len() * 2 > MAX_PACKET_EVENTS {
            packets.push(packet(&events, info)?);
            events.clear();
        }
        for released in [false, true] {
            events.extend(units.iter().map(|&code| Event::Unicode { code, released }));
        }
    }
    if !events.is_empty() {
        packets.push(packet(&events, info)?);
    }
    Ok(packets)
}

fn key(scancode: u16, action: KeyAction) -> Event {
    let extended = match scancode >> 8 {
        0xe0 => 2,
        0xe1 => 4,
        _ => 0,
    };
    Event::Key {
        code: scancode as u8,
        extended,
        action,
    }
}

fn check_wheel(horizontal: bool, info: &ConnectionInfo) -> Result<()> {
    if horizontal && !info.horizontal_wheel {
        return Err(Error::Unsupported("horizontal mouse wheel"));
    }
    Ok(())
}

fn wheel(horizontal: bool, delta: i16, events: &mut Vec<Event>) {
    let mut remaining = i32::from(delta);
    while remaining != 0 {
        // Two WHEEL_DELTA detents fit in the signed 9-bit field.
        // Split oversized rotations on a detent boundary so an
        // ordinary wheel does not produce fractional wheel events.
        let rotation = if (-256..=255).contains(&remaining) {
            remaining
        } else {
            remaining.signum() * 240
        };
        remaining -= rotation;
        events.push(Event::Mouse {
            extended: false,
            flags: (if horizontal { 0x0400 } else { 0x0200 }) | (rotation as u16 & 0x01ff),
            x: 0,
            y: 0,
        });
    }
}

// MS-RDPBCGR 2.2.7.1.6: MOUSEX only gates absolute extended events.
// TS_RELPOINTER_EVENT (2.2.8.1.1.3.1.1.7) includes all five buttons.
fn absolute_button_supported(button: MouseButton, info: &ConnectionInfo) -> bool {
    info.mouse_extended || !matches!(button, MouseButton::Back | MouseButton::Forward)
}

fn button_flags(button: MouseButton, pressed: bool) -> (bool, u16) {
    let (extended, flag) = match button {
        MouseButton::Left => (false, 0x1000),
        MouseButton::Right => (false, 0x2000),
        MouseButton::Middle => (false, 0x4000),
        MouseButton::Back => (true, 1),
        MouseButton::Forward => (true, 2),
    };
    (extended, flag | if pressed { 0x8000 } else { 0 })
}

fn relative_button(button: MouseButton, pressed: bool) -> Event {
    Event::Relative {
        flags: button_flags(button, pressed).1,
        dx: 0,
        dy: 0,
    }
}

fn mouse_button(button: MouseButton, pressed: bool, (x, y): (u16, u16)) -> Event {
    let (extended, flags) = button_flags(button, pressed);
    Event::Mouse {
        extended,
        flags,
        x,
        y,
    }
}

fn packet(events: &[Event], info: &ConnectionInfo) -> Result<Vec<u8>> {
    if info.fastpath_input {
        fast_path(events)
    } else {
        slow_path(events, info)
    }
}

fn fast_path(events: &[Event]) -> Result<Vec<u8>> {
    let count = u8::try_from(events.len()).map_err(|_| Error::Limit("input event count"))?;
    let event_bytes: usize = events
        .iter()
        .map(|event| match event {
            Event::Synchronize(_) => 1,
            Event::Key { .. } => 2,
            Event::Unicode { .. } => 3,
            Event::Mouse { .. } | Event::Relative { .. } => 7,
        })
        .sum();
    let short_length = 2 + usize::from(count > 15) + event_bytes;
    let length = short_length + usize::from(short_length >= 128);
    let mut packet = Vec::with_capacity(length);
    packet.push(if count <= 15 { count << 2 } else { 0 });
    wire::put_per_length(&mut packet, length)?;
    if count > 15 {
        packet.push(count);
    }
    for event in events {
        match *event {
            Event::Synchronize(locks) => packet.push(0x60 | locks.flags()),
            Event::Key {
                code,
                extended,
                action,
            } => {
                let release = u8::from(matches!(action, KeyAction::Release));
                packet.extend_from_slice(&[extended | release, code]);
            }
            Event::Unicode { code, released } => {
                packet.push(0x80 | u8::from(released));
                packet.extend_from_slice(&code.to_le_bytes());
            }
            Event::Relative { flags, dx, dy } => {
                packet.push(0xa0); // FASTPATH_INPUT_EVENT_MOUSEREL
                packet.extend_from_slice(&flags.to_le_bytes());
                packet.extend_from_slice(&dx.to_le_bytes());
                packet.extend_from_slice(&dy.to_le_bytes());
            }
            Event::Mouse {
                extended,
                flags,
                x,
                y,
            } => {
                packet.push(if extended { 0x40 } else { 0x20 });
                for value in [flags, x, y] {
                    packet.extend_from_slice(&value.to_le_bytes());
                }
            }
        }
    }
    Ok(packet)
}

fn slow_path(events: &[Event], info: &ConnectionInfo) -> Result<Vec<u8>> {
    let count = u16::try_from(events.len()).map_err(|_| Error::Limit("input event count"))?;
    let mut body = Vec::with_capacity(4 + events.len() * 12);
    body.extend_from_slice(&count.to_le_bytes());
    body.extend_from_slice(&[0, 0]);
    for event in events {
        let (kind, flags, first, second) = match *event {
            Event::Synchronize(locks) => (0, 0, u16::from(locks.flags()), 0),
            Event::Key {
                code,
                extended,
                action,
            } => (
                4_u16,
                (u16::from(extended) << 7)
                    | match action {
                        KeyAction::Press => 0,
                        KeyAction::Repeat => 0x4000,
                        KeyAction::Release => 0xc000,
                    },
                u16::from(code),
                0,
            ),
            Event::Unicode { code, released } => (5, if released { 0x8000 } else { 0 }, code, 0),
            Event::Relative { flags, dx, dy } => (0x8004, flags, dx as u16, dy as u16),
            Event::Mouse {
                extended,
                flags,
                x,
                y,
            } => (if extended { 0x8002 } else { 0x8001 }, flags, x, y),
        };
        body.extend_from_slice(&[0; 4]);
        for value in [kind, flags, first, second] {
            body.extend_from_slice(&value.to_le_bytes());
        }
    }
    wire::share_data(info.user_id, info.io_channel_id, info.share_id, 28, &body)
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        pub(super) static RELEASE_CANDIDATE_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    #[test]
    fn dragging_and_scrolling_preserve_reactivation_releases_without_revisiting_held_input() {
        for fast in [true, false] {
            let info = info(fast);
            let controller = SessionInput::new(&info);
            controller.resume(&info);
            for scancode in [0x1d, 0x2a] {
                controller
                    .encode(Input::Key {
                        scancode,
                        pressed: true,
                    })
                    .unwrap();
            }
            controller
                .encode_local(
                    Input::MouseButton {
                        button: MouseButton::Left,
                        pressed: true,
                        x: 1,
                        y: 1,
                    },
                    &info,
                )
                .unwrap();
            RELEASE_CANDIDATE_VISITS.set(0);
            let (drag, hover) = controller
                .encode_pointer_motion(&[(2, 3)], (4, 5))
                .unwrap()
                .unwrap();
            assert!(!hover);
            assert_eq!(decode_activity(&drag.packets[0], fast), [(2, 3), (4, 5)]);
            let wheel = controller
                .encode_local(
                    Input::Wheel {
                        horizontal: false,
                        delta: 120,
                        x: 4,
                        y: 5,
                    },
                    &info,
                )
                .unwrap();
            assert!(!wheel.is_empty());
            let visits = RELEASE_CANDIDATE_VISITS.get();

            // The release packet might still be queued when its generation is revoked.
            controller.encode(Input::ReleaseAll).unwrap();
            controller.suspend();
            assert!(!drag.generation.is_valid());
            let recovered = controller.release_after_activation(&info).unwrap();
            assert_eq!(
                recovered,
                [packet(
                    &[
                        key(0x1d, KeyAction::Release),
                        key(0x2a, KeyAction::Release),
                        mouse_button(MouseButton::Left, false, (4, 5)),
                    ],
                    &info
                )
                .unwrap()]
            );
            assert_eq!(visits, 0);
        }
    }
    fn info(fastpath_input: bool) -> ConnectionInfo {
        ConnectionInfo {
            user_id: 1001,
            server_id: 1002,
            io_channel_id: 1003,
            share_id: 1,
            width: 320,
            height: 200,
            color_depth: 32,
            channels: vec![],
            fastpath_input,
            unicode_input: true,
            relative_mouse: false,
            mouse_extended: true,
            horizontal_wheel: true,
            vc_chunk_size: 1600,
            surface_commands: 0,
            nscodec: false,
            frame_acknowledgements: false,
            refresh_rect_supported: false,
            rail_support: 0,
            reconnecting: false,
            suppress_output_supported: false,
            message_channel_id: None,
            multitransport_flags: 0,
        }
    }

    #[test]
    fn relative_mouse_preserves_signed_motion_buttons_and_wheel_without_absolute_warps() {
        for fast in [true, false] {
            let mut info = info(fast);
            info.mouse_extended = false;
            let mut state = InputState::default();
            let movement = Input::RelativeMouse(RelativeMouse::Move {
                dx: -32768,
                dy: 32767,
            });
            assert!(matches!(
                state.encode(movement.clone(), &info),
                Err(Error::Unsupported(_))
            ));
            info.relative_mouse = true;
            for (event, flags, dx, dy) in [
                (movement, 0x0800u16, i16::MIN, i16::MAX),
                (
                    Input::RelativeMouse(RelativeMouse::Button {
                        button: MouseButton::Back,
                        pressed: true,
                    }),
                    0x8001,
                    0,
                    0,
                ),
                (
                    Input::RelativeMouse(RelativeMouse::Wheel {
                        horizontal: false,
                        delta: 120,
                    }),
                    0x0278,
                    0,
                    0,
                ),
                (Input::ReleaseAll, 1, 0, 0),
            ] {
                let packets = state.encode(event, &info).unwrap();
                assert_eq!(packets.len(), 1);
                let wheel = flags == 0x0278;
                let mut expected = if fast {
                    vec![4, 9, if wheel { 0x20 } else { 0xa0 }]
                } else {
                    vec![1, 0, 0, 0, 0, 0, 0, 0, if wheel { 1 } else { 4 }, 0x80]
                };
                expected.extend(flags.to_le_bytes());
                expected.extend(dx.to_le_bytes());
                expected.extend(dy.to_le_bytes());
                assert!(packets[0].ends_with(&expected), "{:?}", packets[0]);
            }
        }
    }

    #[test]
    fn relative_mouse_side_button_release_uses_only_current_capabilities() {
        let mut peer = info(true);
        peer.relative_mouse = true;
        peer.mouse_extended = false;
        for still_relative in [true, false] {
            let controller = SessionInput::new(&peer);
            controller.resume(&peer);
            controller
                .encode(Input::RelativeMouse(RelativeMouse::Button {
                    button: MouseButton::Forward,
                    pressed: true,
                }))
                .unwrap();
            controller.encode(Input::Pointer { x: 1, y: 2 }).unwrap();
            let release = controller.encode(Input::ReleaseAll).unwrap().unwrap();
            assert_eq!(release.packets, [vec![4, 9, 0xa0, 2, 0, 0, 0, 0, 0]]);
            controller.suspend();
            let mut next = peer.clone();
            next.relative_mouse = still_relative;
            let replay = controller.release_after_activation(&next).unwrap();
            if still_relative {
                assert_eq!(replay, release.packets);
            } else {
                assert!(replay.is_empty());
            }
        }
    }

    #[test]
    fn relative_mouse_reactivation_releases_revoked_clicks_without_repositioning() {
        let mut peer = info(true);
        peer.relative_mouse = true;
        let controller = SessionInput::new(&peer);
        controller.resume(&peer);
        controller
            .encode(Input::RelativeMouse(RelativeMouse::Button {
                button: MouseButton::Left,
                pressed: true,
            }))
            .unwrap();
        // The transport might discard this release with the invalid generation.
        controller.encode(Input::ReleaseAll).unwrap();
        controller.suspend();
        assert_eq!(
            controller.release_after_activation(&peer).unwrap(),
            [vec![4, 9, 0xa0, 0, 0x10, 0, 0, 0, 0]]
        );
    }

    #[test]
    fn keyboard_lock_snapshot_encodes_each_indicator_on_both_paths() {
        for mask in 0..16u8 {
            let locks = KeyboardLocks {
                scroll_lock: mask & 1 != 0,
                num_lock: mask & 2 != 0,
                caps_lock: mask & 4 != 0,
                kana_lock: mask & 8 != 0,
            };
            for fast in [true, false] {
                let info = info(fast);
                let controller = SessionInput::new(&info);
                assert!(
                    controller
                        .encode(Input::Synchronize(locks))
                        .unwrap()
                        .is_none()
                );
                controller.resume(&info);
                let batch = controller
                    .encode(Input::Synchronize(locks))
                    .unwrap()
                    .unwrap();
                assert_eq!(batch.packets.len(), 1);
                let packet = &batch.packets[0];
                if fast {
                    assert_eq!(packet, &[4, 3, 0x60 | mask]);
                } else {
                    assert_eq!(
                        &packet[packet.len() - 16..],
                        &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, mask, 0, 0, 0]
                    );
                }
            }
        }
    }

    #[test]
    fn pending_lock_snapshot_waits_for_released_input_and_is_cancelled_on_blur() {
        let info = info(true);
        let mut state = InputState::default();
        let button = |pressed| Input::MouseButton {
            button: MouseButton::Left,
            pressed,
            x: 0,
            y: 0,
        };
        let key = |pressed| Input::Key {
            scancode: 0x3a,
            pressed,
        };
        let locks = KeyboardLocks {
            caps_lock: true,
            ..Default::default()
        };
        state.encode(key(true), &info).unwrap();
        state.encode(button(true), &info).unwrap();
        assert!(
            state
                .encode(Input::Synchronize(KeyboardLocks::default()), &info)
                .unwrap()
                .is_empty()
        );
        assert!(
            state
                .encode(Input::Synchronize(locks), &info)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            state.encode(key(false), &info).unwrap(),
            [vec![4, 4, 1, 0x3a]]
        );
        assert_eq!(
            state.encode(button(false), &info).unwrap(),
            [vec![8, 10, 0x20, 0, 0x10, 0, 0, 0, 0, 0x64]]
        );
        state.encode(key(true), &info).unwrap();
        state.encode(Input::Synchronize(locks), &info).unwrap();
        assert_eq!(
            state.encode(Input::ReleaseAll, &info).unwrap(),
            [vec![4, 4, 1, 0x3a]]
        );

        state.encode(button(true), &info).unwrap();
        state.encode(Input::Synchronize(locks), &info).unwrap();
        state.encode(key(true), &info).unwrap();
        state.encode(key(false), &info).unwrap();
        assert_eq!(
            state.encode(button(false), &info).unwrap(),
            [vec![4, 9, 0x20, 0, 0x10, 0, 0, 0, 0]]
        );
    }

    #[test]
    fn only_unmodified_absolute_moves_can_replace_unsent_hover_in_either_wire_format() {
        for fast in [true, false] {
            let info = info(fast);
            let controller = SessionInput::new(&info);
            controller.resume(&info);
            let mut reference = InputState::default();
            let pointer = || Input::Pointer { x: 12, y: 8 };
            let shift = |pressed| Input::Key {
                scancode: 0x2a,
                pressed,
            };
            let button = |pressed| Input::MouseButton {
                button: MouseButton::Left,
                pressed,
                x: 12,
                y: 8,
            };
            for (input, hover) in [
                (pointer(), true),
                (shift(true), false),
                (pointer(), false),
                (shift(false), false),
                (button(true), false),
                (pointer(), false),
                (button(false), false),
                (pointer(), true),
            ] {
                let expected = reference.encode(input.clone(), &info).unwrap();
                let (batch, is_hover) = controller.encode_with_hover(input).unwrap().unwrap();
                assert_eq!(is_hover, hover);
                assert_eq!(batch.packets, expected);
            }
        }
    }

    #[test]
    fn slow_path_scancodes_report_the_previous_key_state_for_repeats_and_releases() {
        let info = info(false);
        let controller = SessionInput::new(&info);
        controller.resume(&info);
        let send = |input| {
            let packets = controller.encode(input).unwrap().unwrap().packets;
            decode_scancodes(&packets, false)
                .into_iter()
                .map(|(_, flags)| flags)
                .collect::<Vec<_>>()
        };
        let arrow = |pressed| Input::Key {
            scancode: 0xe04d,
            pressed,
        };
        assert_eq!(send(arrow(true)), [0x0100]);
        assert_eq!(send(arrow(true)), [0x4100]);
        assert_eq!(send(arrow(false)), [0xc100]);
        assert!(send(arrow(false)).is_empty());
        assert_eq!(send(arrow(true)), [0x0100]);
        assert_eq!(send(Input::ReleaseAll), [0xc100]);

        let held_v = Input::Key {
            scancode: 0x2f,
            pressed: true,
        };
        assert_eq!(send(held_v), [0]);
        assert_eq!(send(Input::Paste), [0, 0x4000, 0xc000]);
        assert_eq!(send(Input::PasteWithShift), [0, 0, 0x4000, 0xc000, 0xc000]);
        assert_eq!(send(Input::ReleaseAll), [0xc000]);
    }

    fn decode_keys(packets: &[Vec<u8>], fast: bool) -> Vec<(u16, bool)> {
        let release = if fast { 1 } else { 0x8000 };
        decode_scancodes(packets, fast)
            .into_iter()
            .map(|(code, flags)| (code, flags & release == 0))
            .collect()
    }

    fn decode_scancodes(packets: &[Vec<u8>], fast: bool) -> Vec<(u16, u16)> {
        let mut keys = Vec::new();
        for packet in packets {
            if fast {
                let mut reader = wire::Reader::new(packet);
                let header = reader.u8().unwrap();
                assert_eq!(wire::per_length(&mut reader).unwrap(), packet.len());
                let count = (header >> 2) & 15;
                let count = if count == 0 {
                    reader.u8().unwrap()
                } else {
                    count
                };
                for _ in 0..count {
                    let flags = reader.u8().unwrap();
                    let code = u16::from(reader.u8().unwrap());
                    assert_eq!(flags & !7, 0);
                    let prefix = if flags & 2 != 0 {
                        0xe000
                    } else if flags & 4 != 0 {
                        0xe100
                    } else {
                        0
                    };
                    keys.push((prefix | code, u16::from(flags)));
                }
                reader.finish().unwrap();
            } else {
                let mut indication = packet.clone();
                indication[7] = 0x68;
                let mut reader = wire::Reader::new(wire::mcs_indication(&indication).unwrap().2);
                reader.skip(18).unwrap();
                let count = reader.u16_le().unwrap();
                reader.skip(2).unwrap();
                for _ in 0..count {
                    reader.skip(4).unwrap();
                    assert_eq!(reader.u16_le().unwrap(), 4);
                    let flags = reader.u16_le().unwrap();
                    let code = reader.u16_le().unwrap();
                    assert_eq!(reader.u16_le().unwrap(), 0);
                    let prefix = if flags & 0x100 != 0 {
                        0xe000
                    } else if flags & 0x200 != 0 {
                        0xe100
                    } else {
                        0
                    };
                    keys.push((prefix | code, flags));
                }
                reader.finish().unwrap();
            }
        }
        keys
    }

    fn decode_activity(packet: &[u8], fast: bool) -> Vec<(u16, u16)> {
        let mut slow = packet.to_vec();
        let body = if fast {
            let mut reader = wire::Reader::new(packet);
            assert_eq!(reader.u8().unwrap(), 2 << 2);
            assert_eq!(wire::per_length(&mut reader).unwrap(), packet.len());
            &packet[2..]
        } else {
            slow[7] = 0x68;
            let body = wire::mcs_indication(&slow).unwrap().2;
            let mut reader = wire::Reader::new(body);
            reader.skip(18).unwrap();
            assert_eq!(reader.u16_le().unwrap(), 2);
            assert_eq!(reader.u16_le().unwrap(), 0);
            &body[22..]
        };
        let mut reader = wire::Reader::new(body);
        let positions = (0..2)
            .map(|_| {
                if fast {
                    assert_eq!(reader.u8().unwrap(), 0x20);
                } else {
                    assert_eq!(reader.u32_le().unwrap(), 0);
                    assert_eq!(reader.u16_le().unwrap(), 0x8001);
                }
                // Exactly MOVE, with no key, click, wheel or lock-state changes.
                assert_eq!(reader.u16_le().unwrap(), 0x0800);
                (reader.u16_le().unwrap(), reader.u16_le().unwrap())
            })
            .collect();
        reader.finish().unwrap();
        positions
    }

    #[test]
    fn buffered_motion_respects_modifiers_clamps_each_point_and_rejects_oversize_batches() {
        for fast in [true, false] {
            let info = info(fast);
            let controller = SessionInput::new(&info);
            controller.resume(&info);
            let _ = controller
                .encode(Input::Key {
                    scancode: 0x2a,
                    pressed: true,
                })
                .unwrap();
            let (batch, hover) = controller
                .encode_pointer_motion(&[(400, 500)], (3, 4))
                .unwrap()
                .unwrap();
            assert!(!hover);
            assert_eq!(batch.packets.len(), 1);
            assert_eq!(
                decode_activity(&batch.packets[0], fast),
                [(319, 199), (3, 4)]
            );
            assert!(matches!(
                controller.encode_pointer_motion(&[(0, 0); 255], (2, 3)),
                Err(Error::Limit(_))
            ));
            assert_eq!(controller.position(), (3, 4));
        }
    }

    #[test]
    fn stationary_mouse_input_preserves_wire_events_without_scheduling_cursor_motion() {
        for fast in [true, false] {
            let info = info(fast);
            let controller = SessionInput::new(&info);
            controller.resume(&info);
            let button = |pressed, x, y| Input::MouseButton {
                button: MouseButton::Left,
                pressed,
                x,
                y,
            };
            let send = |input| controller.encode(input).unwrap().unwrap();
            let moved = send(button(true, 3, 4));
            assert!(moved.pointer_changed);
            assert_eq!(controller.take_pointer(), Some((3, 4)));
            let wheel = || Input::Wheel {
                horizontal: false,
                delta: 30,
                x: 3,
                y: 4,
            };
            for input in [wheel(), wheel(), button(false, 3, 4)] {
                let stationary = send(input);
                assert!(!stationary.packets.is_empty());
                assert!(!stationary.pointer_changed);
                assert_eq!(controller.take_pointer(), None);
            }
            let repeated = send(button(false, 3, 4));
            assert!(repeated.packets.is_empty());
            let moved = send(button(false, 7, 8));
            let movement = Event::Mouse {
                extended: false,
                flags: 0x0800,
                x: 7,
                y: 8,
            };
            assert_eq!(moved.packets, [packet(&[movement], &info).unwrap()]);
            assert!(moved.pointer_changed);
            controller.server_position((9, 10));
            assert_eq!(controller.take_pointer(), None);
            let moved_back = send(button(true, 7, 8));
            assert!(moved_back.pointer_changed);
            assert_eq!(controller.take_pointer(), Some((7, 8)));
            assert!(send(Input::Pointer { x: 20, y: 30 }).pointer_changed);
            let returned = send(Input::Pointer { x: 7, y: 8 });
            assert!(!returned.packets.is_empty());
            assert!(!returned.pointer_changed);
            assert_eq!(controller.take_pointer(), None);
        }
    }

    #[test]
    fn pending_motion_reconciles_with_the_display_across_resize_and_reactivation() {
        let info = info(true);
        let controller = SessionInput::new(&info);
        controller.resume(&info);
        let point = |x, y| controller.encode(Input::Pointer { x, y }).unwrap().unwrap();
        assert!(point(5, 5).pointer_changed);
        assert_eq!(controller.take_pointer(), Some((5, 5)));
        assert!(point(9, 6).pointer_changed);
        controller.resize(4, 5);
        assert_eq!(controller.take_pointer(), None);
        assert!(!point(9, 6).pointer_changed);

        assert!(point(1, 2).pointer_changed);
        controller.suspend();
        let resized = ConnectionInfo {
            width: 4,
            height: 5,
            ..info
        };
        controller.release_after_activation(&resized).unwrap();
        controller.resume(&resized);
        assert_eq!(controller.take_pointer(), None);
        assert!(point(1, 2).pointer_changed);
        assert_eq!(controller.take_pointer(), Some((1, 2)));
    }

    #[test]
    fn button_transitions_at_the_last_pointer_pixel_do_not_inject_another_move() {
        for fast in [true, false] {
            let info = info(fast);
            let controller = SessionInput::new(&info);
            controller.resume(&info);
            for button in [MouseButton::Left, MouseButton::Back] {
                controller
                    .encode(Input::Pointer { x: 319, y: 199 })
                    .unwrap();
                for pressed in [true, false] {
                    let input = Input::MouseButton {
                        button,
                        pressed,
                        x: 500,
                        y: 199,
                    };
                    let batch = controller.encode(input).unwrap().unwrap();
                    let click = mouse_button(button, pressed, (319, 199));
                    assert_eq!(batch.packets, [packet(&[click], &info).unwrap()]);
                }
                let batch = controller
                    .encode(Input::MouseButton {
                        button,
                        pressed: true,
                        x: 17,
                        y: 11,
                    })
                    .unwrap()
                    .unwrap();
                let movement = Event::Mouse {
                    extended: false,
                    flags: 0x0800,
                    x: 17,
                    y: 11,
                };
                let click = mouse_button(button, true, (17, 11));
                assert_eq!(batch.packets, [packet(&[movement, click], &info).unwrap()]);
                controller.encode(Input::ReleaseAll).unwrap();
            }
        }
    }

    #[test]
    fn keep_awake_encodes_real_motion_and_restore_in_one_packet_for_both_input_paths() {
        for fast in [true, false] {
            let mut state = InputState::default();
            for (width, height, origin, expected) in [
                (320, 200, (10, 20), [(11, 20), (10, 20)]),
                (320, 200, (319, 199), [(318, 199), (319, 199)]),
                (320, 200, (u16::MAX, u16::MAX), [(318, 199), (319, 199)]),
                (1, 2, (0, 0), [(0, 1), (0, 0)]),
                (1, 2, (0, 1), [(0, 0), (0, 1)]),
            ] {
                let info = ConnectionInfo {
                    width,
                    height,
                    ..info(fast)
                };
                let packets = state.keep_awake(origin, &info).unwrap();
                assert_eq!(packets.len(), 1);
                assert_eq!(decode_activity(&packets[0], fast), expected);
                assert_eq!(state.position(), (0, 0));
            }
        }
    }

    #[test]
    fn keep_awake_skips_held_keys_and_buttons_without_releasing_them() {
        for fast in [true, false] {
            let info = info(fast);
            for input in [
                Input::Key {
                    scancode: 0x1d,
                    pressed: true,
                },
                Input::MouseButton {
                    button: MouseButton::Left,
                    pressed: true,
                    x: 3,
                    y: 4,
                },
            ] {
                let mut state = InputState::default();
                state.encode(input, &info).unwrap();
                let before = (state.keys.clone(), state.buttons.clone(), state.position);
                assert!(state.keep_awake((7, 8), &info).unwrap().is_empty());
                assert_eq!(
                    (state.keys.clone(), state.buttons.clone(), state.position),
                    before
                );
                assert!(!state.encode(Input::ReleaseAll, &info).unwrap().is_empty());
                assert_eq!(state.keep_awake((7, 8), &info).unwrap().len(), 1);
            }
        }
    }

    #[test]
    fn paste_releases_only_synthetic_keys_in_both_input_paths() {
        for fast in [false, true] {
            let info = info(fast);
            let mut state = InputState::default();
            assert_eq!(
                decode_keys(&state.encode(Input::Paste, &info).unwrap(), fast),
                [(0x1d, true), (0x2f, true), (0x2f, false), (0x1d, false)],
            );
            assert!(state.encode(Input::ReleaseAll, &info).unwrap().is_empty());

            state
                .encode(
                    Input::Key {
                        scancode: 0xe01d,
                        pressed: true,
                    },
                    &info,
                )
                .unwrap();
            assert_eq!(
                decode_keys(&state.encode(Input::Paste, &info).unwrap(), fast),
                [(0x2f, true), (0x2f, false)],
            );
            assert_eq!(
                decode_keys(&state.encode(Input::ReleaseAll, &info).unwrap(), fast),
                [(0xe01d, false)],
            );
        }
    }

    #[test]
    fn shifted_paste_preserves_the_physical_modifiers_and_delivers_one_v() {
        for fast in [false, true] {
            let info = info(fast);
            for (held, expected) in [
                (
                    &[][..],
                    &[
                        (0x1d, true),
                        (0x2a, true),
                        (0x2f, true),
                        (0x2f, false),
                        (0x2a, false),
                        (0x1d, false),
                    ][..],
                ),
                (&[0x1d, 0x36], &[(0x2f, true), (0x2f, false)]),
                (&[0xe01d, 0x2a], &[(0x2f, true), (0x2f, false)]),
                (
                    &[0xe01d, 0x38, 0xe05c, 0x2f],
                    &[
                        (0x38, false),
                        (0xe05c, false),
                        (0x2a, true),
                        (0x2f, true),
                        (0x2a, false),
                        (0x38, true),
                        (0xe05c, true),
                    ],
                ),
            ] {
                let mut state = InputState::default();
                for &scancode in held {
                    state
                        .encode(
                            Input::Key {
                                scancode,
                                pressed: true,
                            },
                            &info,
                        )
                        .unwrap();
                }
                let packets = state.encode(Input::PasteWithShift, &info).unwrap();
                assert_eq!(decode_keys(&packets, fast), expected);
                let releases = state.encode(Input::ReleaseAll, &info).unwrap();
                let mut expected_releases: Vec<_> =
                    held.iter().map(|&code| (code, false)).collect();
                expected_releases.sort_unstable();
                assert_eq!(decode_keys(&releases, fast), expected_releases);
            }
        }
    }

    #[test]
    fn shift_insert_preserves_the_insert_key_and_only_adds_missing_modifiers() {
        for fast in [false, true] {
            let info = info(fast);
            let mut state = InputState::default();
            assert_eq!(
                decode_keys(
                    &state.encode(Input::PasteWithShiftInsert, &info).unwrap(),
                    fast
                ),
                [(0x2a, true), (0xe052, true), (0xe052, false), (0x2a, false)]
            );
            for scancode in [0xe01d, 0x36, 0xe052] {
                state
                    .encode(
                        Input::Key {
                            scancode,
                            pressed: true,
                        },
                        &info,
                    )
                    .unwrap();
            }
            let packets = state.encode(Input::PasteWithShiftInsert, &info).unwrap();
            assert_eq!(
                decode_keys(&packets, fast),
                [(0xe01d, false), (0xe052, true), (0xe01d, true)]
            );
            let releases = state.encode(Input::ReleaseAll, &info).unwrap();
            assert_eq!(
                decode_keys(&releases, fast),
                [(0x36, false), (0xe01d, false), (0xe052, false)]
            );
        }
    }

    #[test]
    fn paste_preserves_held_v_modifiers_buttons_and_pointer() {
        for fast in [false, true] {
            let info = info(fast);
            for held_control in [false, true] {
                let mut state = InputState::default();
                for scancode in [0x2a, 0x36, 0x38, 0xe038, 0xe05b, 0xe05c, 0x2f, 0x1e] {
                    state
                        .encode(
                            Input::Key {
                                scancode,
                                pressed: true,
                            },
                            &info,
                        )
                        .unwrap();
                }
                if held_control {
                    state
                        .encode(
                            Input::Key {
                                scancode: 0xe01d,
                                pressed: true,
                            },
                            &info,
                        )
                        .unwrap();
                }
                state
                    .encode(
                        Input::MouseButton {
                            button: MouseButton::Left,
                            pressed: true,
                            x: 30,
                            y: 20,
                        },
                        &info,
                    )
                    .unwrap();
                let original = state.keys.clone();
                let mut remote_keys = original.clone();
                let mut paste_presses = 0;
                for (scancode, pressed) in
                    decode_keys(&state.encode(Input::Paste, &info).unwrap(), fast)
                {
                    if pressed {
                        if scancode == 0x2f {
                            assert!(remote_keys.contains(&0x1d) || remote_keys.contains(&0xe01d));
                            assert!(
                                [0x2a, 0x36, 0x38, 0xe038, 0xe05b, 0xe05c]
                                    .iter()
                                    .all(|key| !remote_keys.contains(key))
                            );
                            paste_presses += 1;
                        }
                        remote_keys.insert(scancode);
                    } else {
                        assert!(remote_keys.remove(&scancode));
                    }
                }
                assert_eq!(paste_presses, 1);
                assert_eq!(remote_keys, original);
                assert_eq!(state.keys, original);
                assert_eq!(state.buttons, BTreeSet::from([MouseButton::Left]));
                assert_eq!(state.position(), (30, 20));
                assert!(!state.encode(Input::ReleaseAll, &info).unwrap().is_empty());
                assert!(state.encode(Input::ReleaseAll, &info).unwrap().is_empty());
            }
        }
    }

    #[test]
    fn fast_path_preserves_the_microsoft_move_and_variable_header_boundaries() {
        let mut state = InputState::default();
        let info = ConnectionInfo {
            width: 800,
            height: 600,
            ..info(true)
        };
        let packets = state
            .encode(Input::Pointer { x: 683, y: 367 }, &info)
            .unwrap();
        // MS-RDPBCGR 4.7, using the unencrypted header for an external TLS transport.
        assert_eq!(packets, [vec![4, 9, 0x20, 0, 8, 0xab, 2, 0x6f, 1]]);

        // One move followed by wheel events. Exercise both sides of the
        // four-bit event count and of the one-byte packet length.
        for (count, header) in [
            (15i16, &[60, 107][..]),
            (16, &[0, 115, 16]),
            (17, &[0, 122, 17]),
            (18, &[0, 0x80, 130, 18]),
        ] {
            let packets = InputState::default()
                .encode(
                    Input::Wheel {
                        horizontal: false,
                        delta: (count - 1) * 240,
                        x: 683,
                        y: 367,
                    },
                    &info,
                )
                .unwrap();
            let packet = &packets[0];
            assert_eq!(&packet[..header.len()], header);
            assert_eq!(
                &packet[header.len()..header.len() + 7],
                &[0x20, 0, 8, 0xab, 2, 0x6f, 1]
            );
            assert_eq!(
                &packet[header.len() + 7..],
                [0x20, 0xf0, 2, 0, 0, 0, 0].repeat(count as usize - 1)
            );
        }
    }

    #[test]
    fn unicode_surrogates_and_releases_keep_their_order() {
        let packets = InputState::default()
            .encode(Input::Unicode("😀".into()), &info(true))
            .unwrap();
        assert_eq!(
            packets,
            vec![vec![
                16, 14, 0x80, 0x3d, 0xd8, 0x80, 0, 0xde, 0x81, 0x3d, 0xd8, 0x81, 0, 0xde
            ]]
        );
    }
    #[test]
    fn a_revoked_input_generation_can_only_interrupt_text_between_characters() {
        for fast in [false, true] {
            let info = info(fast);
            for prefix in ["a".repeat(126), "a".repeat(127)] {
                let session = SessionInput::new(&info);
                session.resume(&info);
                let batch = session
                    .encode(Input::Unicode(format!("{prefix}😀中")))
                    .unwrap()
                    .unwrap();
                let [first, next] = batch.packets.as_slice() else {
                    panic!("expected two input packets");
                };
                let encode = |text| {
                    InputState::default()
                        .encode(Input::Unicode(text), &info)
                        .unwrap()
                };
                // The writer can finish the first PDU, then discard the next on reactivation.
                session.suspend();
                assert!(!batch.generation.is_valid());
                assert_eq!(first, &encode(prefix)[0]);
                assert_eq!(next, &encode("😀中".into())[0]);
            }
        }
    }
    #[test]
    fn interrupted_pause_releases_extended_ctrl_before_num_lock() {
        for fast in [false, true] {
            let info = info(fast);
            let session = SessionInput::new(&info);
            session.resume(&info);
            for scancode in [0xe11d, 0x45] {
                session
                    .encode(Input::Key {
                        scancode,
                        pressed: true,
                    })
                    .unwrap();
            }
            let release = session.encode(Input::ReleaseAll).unwrap().unwrap();
            let expected = [(0xe11d, false), (0x45, false)];
            assert_eq!(decode_keys(&release.packets, fast), expected);

            // Reactivation can discard the original release before it is written.
            session.suspend();
            let retry = session.release_after_activation(&info).unwrap();
            assert_eq!(decode_keys(&retry, fast), expected);
        }
    }

    #[test]
    fn blur_releases_extended_keys_and_buttons_once() {
        let mut state = InputState::default();
        let info = info(true);
        state
            .encode(
                Input::Key {
                    scancode: 0xe01d,
                    pressed: true,
                },
                &info,
            )
            .unwrap();
        state
            .encode(
                Input::MouseButton {
                    button: MouseButton::Back,
                    pressed: true,
                    x: 900,
                    y: 900,
                },
                &info,
            )
            .unwrap();
        assert_eq!(state.position(), (319, 199));
        assert_eq!(
            state.encode(Input::ReleaseAll, &info).unwrap(),
            vec![vec![8, 11, 3, 0x1d, 0x40, 1, 0, 0x3f, 1, 0xc7, 0]]
        );
        assert!(state.encode(Input::ReleaseAll, &info).unwrap().is_empty());
    }
    #[test]
    fn large_pastes_are_split_into_bounded_slow_path_pdus() {
        let packets = InputState::default()
            .encode(Input::Unicode("x".repeat(4096)), &info(false))
            .unwrap();
        assert_eq!(packets.len(), 33);
        let mut total = 0;
        for packet in packets {
            let mut mcs = wire::Reader::new(wire::x224_payload(&packet).unwrap());
            assert_eq!(mcs.u8().unwrap(), 0x64);
            mcs.skip(5).unwrap();
            let length = wire::per_length(&mut mcs).unwrap();
            let mut share = wire::Reader::new(mcs.take(length).unwrap());
            share.skip(18).unwrap();
            let count = usize::from(share.u16_le().unwrap());
            assert!(count <= 255);
            assert_eq!(share.remaining_len(), 2 + count * 12);
            total += count;
        }
        assert_eq!(total, 8192);
    }

    #[test]
    fn stationary_scroll_sends_only_rotation_until_the_pointer_needs_positioning() {
        for fast in [true, false] {
            let info = info(fast);
            let controller = SessionInput::new(&info);
            controller.resume(&info);
            let scroll = |horizontal, x, y, needs_move| {
                let batch = controller
                    .encode(Input::Wheel {
                        horizontal,
                        delta: 30,
                        x,
                        y,
                    })
                    .unwrap()
                    .unwrap();
                let mut expected = Vec::new();
                if needs_move {
                    expected.push(Event::Mouse {
                        extended: false,
                        flags: 0x0800,
                        x,
                        y,
                    });
                }
                expected.push(Event::Mouse {
                    extended: false,
                    flags: (if horizontal { 0x0400 } else { 0x0200 }) | 30,
                    x: 0,
                    y: 0,
                });
                assert_eq!(batch.packets, [packet(&expected, &info).unwrap()]);
            };
            scroll(false, 0, 0, true);
            scroll(true, 0, 0, false);
            scroll(false, 3, 4, true);
            scroll(false, 3, 4, false);
            controller.encode(Input::Pointer { x: 8, y: 9 }).unwrap();
            scroll(true, 8, 9, false);
            controller.encode(Input::Pointer { x: 9, y: 10 }).unwrap();
            scroll(false, 8, 9, true);
            controller.server_position((8, 9));
            scroll(true, 8, 9, true);
            controller.keep_awake((0, 0), &info).unwrap();
            scroll(true, 8, 9, true);
            controller.resize(200, 160);
            scroll(false, 8, 9, true);
            controller.suspend();
            controller.release_after_activation(&info).unwrap();
            controller.resume(&info);
            scroll(false, 8, 9, true);
        }
    }

    #[test]
    fn discarded_input_preserves_the_position_for_stationary_vertical_scroll() {
        for fast in [true, false] {
            let info = ConnectionInfo {
                horizontal_wheel: false,
                ..info(fast)
            };
            let controller = SessionInput::new(&info);
            controller.resume(&info);
            let wheel = |horizontal| Input::Wheel {
                horizontal,
                delta: 30,
                x: 3,
                y: 4,
            };
            let rotation_only = [packet(
                &[Event::Mouse {
                    extended: false,
                    flags: 0x021e,
                    x: 0,
                    y: 0,
                }],
                &info,
            )
            .unwrap()];
            let vertical = || controller.encode(wheel(false)).unwrap().unwrap().packets;
            let positioned = vertical();
            assert!(matches!(
                controller.encode(wheel(true)),
                Err(Error::Unsupported(_))
            ));
            assert_eq!(vertical(), rotation_only);
            for ignored in [
                Input::ReleaseAll,
                Input::Unicode(String::new()),
                Input::Key {
                    scancode: 0x1d,
                    pressed: false,
                },
            ] {
                assert!(
                    controller
                        .encode(ignored)
                        .unwrap()
                        .unwrap()
                        .packets
                        .is_empty()
                );
                assert_eq!(vertical(), rotation_only);
            }
            controller
                .encode(Input::Key {
                    scancode: 0x1d,
                    pressed: true,
                })
                .unwrap();
            assert_eq!(vertical(), positioned);
            assert!(controller.keep_awake((3, 4), &info).unwrap().is_empty());
            assert_eq!(vertical(), rotation_only);
        }
    }

    #[test]
    fn horizontal_wheel_encodes_signed_detents_and_sub_detents_on_both_paths() {
        for fast in [true, false] {
            let info = info(fast);
            let mut state = InputState::default();
            let wheel = |delta| Input::Wheel {
                horizontal: true,
                delta,
                x: 0,
                y: 0,
            };
            // Establish the cursor position before the stationary rotations.
            state.encode(wheel(120), &info).unwrap();
            // MS-RDPBCGR 2.2.8.1.1.3.1.1.3 and 2.2.8.1.2.2.3.
            for (delta, [low, high]) in [
                (-120, [0x88, 0x05]),
                (120, [0x78, 0x04]),
                (-30, [0xe2, 0x05]),
                (30, [0x1e, 0x04]),
            ] {
                let packets = state.encode(wheel(delta), &info).unwrap();
                let [packet] = packets.as_slice() else {
                    panic!("expected one mouse input PDU");
                };
                if fast {
                    assert_eq!(packet, &[4, 9, 0x20, low, high, 0, 0, 0, 0]);
                } else {
                    let mut mcs = wire::Reader::new(wire::x224_payload(packet).unwrap());
                    assert_eq!(mcs.u8().unwrap(), 0x64);
                    mcs.skip(5).unwrap();
                    let length = wire::per_length(&mut mcs).unwrap();
                    let share = mcs.take(length).unwrap();
                    assert_eq!(share[14], 0x1c); // PDUTYPE2_INPUT
                    assert_eq!(
                        &share[18..],
                        &[1, 0, 0, 0, 0, 0, 0, 0, 1, 0x80, low, high, 0, 0, 0, 0]
                    );
                    mcs.finish().unwrap();
                }
            }
        }
    }

    #[test]
    fn wheel_bursts_preserve_whole_detents_and_the_high_resolution_remainder() {
        for fast in [true, false] {
            let info = info(fast);
            for horizontal in [true, false] {
                for (delta, rotations) in [
                    (360, &[240_i16, 120][..]),
                    (-360, &[-240, -120]),
                    (257, &[240, 17]),
                    (-257, &[-240, -17]),
                    (255, &[255]),
                    (-256, &[-256]),
                    (30, &[30]),
                ] {
                    let actual = InputState::default()
                        .encode(
                            Input::Wheel {
                                horizontal,
                                delta,
                                x: 3,
                                y: 5,
                            },
                            &info,
                        )
                        .unwrap();
                    let mut expected = vec![Event::Mouse {
                        extended: false,
                        flags: 0x0800,
                        x: 3,
                        y: 5,
                    }];
                    expected.extend(rotations.iter().map(|&rotation| Event::Mouse {
                        extended: false,
                        flags: (if horizontal { 0x0400 } else { 0x0200 })
                            | (rotation as u16 & 0x01ff),
                        x: 0,
                        y: 0,
                    }));
                    assert_eq!(actual, [packet(&expected, &info).unwrap()]);
                }
            }
        }
    }

    #[test]
    fn wheel_rotation_is_split_without_losing_units() {
        for delta in [i16::MIN, -360, 360, i16::MAX] {
            let packets = InputState::default()
                .encode(
                    Input::Wheel {
                        horizontal: false,
                        delta,
                        x: 0,
                        y: 0,
                    },
                    &info(false),
                )
                .unwrap();
            let mut total = 0i32;
            for packet in packets {
                let mut mcs = wire::Reader::new(wire::x224_payload(&packet).unwrap());
                mcs.skip(6).unwrap();
                let length = wire::per_length(&mut mcs).unwrap();
                let mut share = wire::Reader::new(mcs.take(length).unwrap());
                share.skip(18).unwrap();
                let count = share.u16_le().unwrap();
                share.skip(2).unwrap();
                for _ in 0..count {
                    share.skip(6).unwrap();
                    let flags = share.u16_le().unwrap();
                    share.skip(4).unwrap();
                    if flags & 0x200 != 0 {
                        let magnitude = i32::from(flags & 0x1ff);
                        total += if flags & 0x100 != 0 {
                            magnitude - 512
                        } else {
                            magnitude
                        };
                    }
                }
            }
            assert_eq!(total, i32::from(delta));
        }
    }

    #[test]
    fn unnegotiated_mouse_extensions_do_not_change_input_state() {
        let mut connection = info(true);
        connection.mouse_extended = false;
        connection.horizontal_wheel = false;
        let mut state = InputState::default();
        assert!(matches!(
            state.encode(
                Input::MouseButton {
                    button: MouseButton::Back,
                    pressed: true,
                    x: 42,
                    y: 42,
                },
                &connection
            ),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            state.encode(
                Input::Wheel {
                    horizontal: true,
                    delta: 120,
                    x: 42,
                    y: 42,
                },
                &connection
            ),
            Err(Error::Unsupported(_))
        ));
        assert_eq!(state.position(), (0, 0));
        assert!(
            state
                .encode(Input::ReleaseAll, &connection)
                .unwrap()
                .is_empty()
        );
    }
}
