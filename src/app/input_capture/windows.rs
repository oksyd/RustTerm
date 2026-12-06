//! Route captured Windows shortcuts to the foreground remote desktop.

use crate::app::interaction::PromptGate;
use gpui::Modifiers;
use rustterm::rdp::RdpCommand;
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeSet, VecDeque},
};
use tokio_util::sync::CancellationToken;

const LEFT_LOGO: u8 = 0x5b;
const RIGHT_LOGO: u8 = 0x5c;
const RIGHT_ALT: u8 = 0xa5;
const TAB: u8 = 0x09;

// One virtual key can represent different physical keys, e.g. both Enter keys.
// Only the scan code identifies a make/break pair across layout changes.
fn physical_scancode(vk: u8, scan: u32, extended: bool) -> Option<u16> {
    match vk {
        LEFT_LOGO | RIGHT_LOGO => Some(0xe000 | u16::from(vk)),
        0xe7 | 0x13 => None, // VK_PACKET carries Unicode; Pause has a multibyte E1 sequence.
        _ if (1..=0x7f).contains(&scan) => Some((if extended { 0xe000 } else { 0 }) | scan as u16),
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Route {
    Local,
    Suppress,
    Remote(u16, bool),
}

#[derive(Default)]
struct LogoChord {
    // Only keys whose make was consumed are ours until their matching break.
    owned: BTreeSet<u16>,
}

impl LogoChord {
    fn logo_held(&self) -> bool {
        self.owned.contains(&0xe05b) || self.owned.contains(&0xe05c)
    }

    fn route(
        &mut self,
        vk: u8,
        scan: u32,
        extended: bool,
        pressed: bool,
        allow_new: bool,
        already_down: impl FnOnce() -> bool,
    ) -> Route {
        let logo = matches!(vk, LEFT_LOGO | RIGHT_LOGO);
        let Some(scancode) = physical_scancode(vk, scan, extended) else {
            return Route::Local;
        };
        if !pressed {
            return if self.owned.remove(&scancode) {
                Route::Remote(scancode, false)
            } else {
                Route::Local
            };
        }
        if self.owned.contains(&scancode) {
            return if logo {
                Route::Suppress
            } else {
                Route::Remote(scancode, true)
            };
        }
        if !allow_new || (!logo && !self.logo_held()) || already_down() {
            return Route::Local;
        }
        self.owned.insert(scancode);
        Route::Remote(scancode, true)
    }
}

// The low-level hook sees a shortcut before GPUI dispatches its modifiers.
// Deliver its physical key edges only after those modifiers have reached RDP.
#[derive(Default)]
struct SystemShortcuts {
    keys: BTreeSet<u8>,
    pending: VecDeque<ShortcutEvent>,
    held: BTreeSet<u16>,
    remote_down: BTreeSet<u16>,
    discard_held: BTreeSet<u16>,
    forwarded: Modifiers,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShortcutEvent {
    Modifiers(Modifiers),
    Key(u16, bool),
}

impl SystemShortcuts {
    fn modifiers(&self) -> Modifiers {
        let control = self.keys.contains(&0xa2) || self.keys.contains(&0xa3);
        Modifiers {
            control,
            alt: self.keys.contains(&0xa4) || (self.keys.contains(&RIGHT_ALT) && !control),
            shift: self.keys.contains(&0xa0) || self.keys.contains(&0xa1),
            ..Default::default()
        }
    }

    fn reserved(&self, vk: u8, scan: u16) -> bool {
        let mods = self.modifiers();
        if mods.control && self.keys.contains(&RIGHT_ALT) {
            return false; // AltGr belongs to the keyboard layout.
        }
        match (vk, scan) {
            (TAB, 0x0f) | (0x20, 0x39) | (0x73, 0x3e) => mods.alt, // Tab, Space, F4
            (0x1b, 0x01) => mods.alt || mods.control,              // Escape
            _ => false,
        }
    }

    fn observe_modifier(&mut self, vk: u8, pressed: bool) {
        if !(0xa0..=0xa5).contains(&vk) {
            return;
        }
        let previous = self.modifiers();
        if pressed {
            self.keys.insert(vk);
        } else {
            self.keys.remove(&vk);
        }
        let current = self.modifiers();
        if previous != current {
            self.pending.push_back(ShortcutEvent::Modifiers(current));
        }
    }

    fn pending_key(&self) -> bool {
        self.pending
            .iter()
            .any(|edge| matches!(edge, ShortcutEvent::Key(..)))
    }
}

struct State {
    hwnd: usize,
    send: Box<dyn Fn(RdpCommand) -> bool>,
    prompts: PromptGate,
    epoch: u64,
    revoked: CancellationToken,
    composing: Cell<bool>,
    interrupted: Cell<bool>,
    key_press_generation: Cell<u64>,
    chord: RefCell<LogoChord>,
    shortcuts: RefCell<SystemShortcuts>,
    lock_keys: RefCell<BTreeSet<u16>>,
}

impl State {
    fn modifiers_forwarded(&self, current: Modifiers) {
        let mut shortcuts = self.shortcuts.borrow_mut();
        if self.revoked.is_cancelled() || self.composing.get() {
            return;
        }
        if shortcuts.forwarded == current {
            if !current.modified() && !shortcuts.modifiers().modified() && !shortcuts.pending_key()
            {
                shortcuts.pending.clear();
            }
            return;
        }
        shortcuts.forwarded = current;
        if let Some(index) = shortcuts
            .pending
            .iter()
            .position(|edge| *edge == ShortcutEvent::Modifiers(current))
        {
            // GPUI can coalesce modifier notifications. Skip shortcuts whose
            // modifiers were never forwarded, while finishing every owned key.
            for _ in 0..=index {
                if let Some(ShortcutEvent::Key(scan, false)) = shortcuts.pending.pop_front()
                    && shortcuts.remote_down.remove(&scan)
                    && !self.send_key(scan, false)
                {
                    return;
                }
            }
        }
        self.flush_shortcuts(&mut shortcuts);
    }

    fn flush_shortcuts(&self, shortcuts: &mut SystemShortcuts) {
        while let Some(ShortcutEvent::Key(scan, pressed)) = shortcuts.pending.front().copied() {
            shortcuts.pending.pop_front();
            if pressed {
                shortcuts.remote_down.insert(scan);
            } else if !shortcuts.remote_down.remove(&scan) {
                continue;
            }
            if !self.send_key(scan, pressed) {
                break;
            }
        }
    }

    fn reset_system_shortcuts(&self) {
        self.lock_keys.borrow_mut().clear();
        let mut shortcuts = self.shortcuts.borrow_mut();
        let mut discard_held = std::mem::take(&mut shortcuts.discard_held);
        discard_held.append(&mut shortcuts.held);
        // ReleaseAll cleared the remote. Consume breaks for keys still held
        // locally without delivering them to a new recipient.
        *shortcuts = SystemShortcuts {
            discard_held,
            ..Default::default()
        };
    }

    fn lock_key(&self, scancode: u16, pressed: bool, already_down: bool) -> bool {
        let mut held = self.lock_keys.borrow_mut();
        if pressed {
            if held.contains(&scancode) {
                return true;
            }
            if already_down || self.composing.get() {
                return false;
            }
            held.insert(scancode);
        } else if !held.remove(&scancode) {
            return false;
        }
        drop(held);
        self.send_key(scancode, pressed);
        true
    }

    fn send_key(&self, scancode: u16, pressed: bool) -> bool {
        self.interrupted.set(true);
        if !(self.send)(RdpCommand::Key { scancode, pressed }) {
            self.revoke();
            return false;
        }
        if pressed {
            self.key_press_generation
                .update(|generation| generation.wrapping_add(1));
        }
        true
    }

    fn new(hwnd: usize, prompts: &PromptGate, send: impl Fn(RdpCommand) -> bool + 'static) -> Self {
        Self {
            hwnd,
            send: Box::new(send),
            prompts: prompts.clone(),
            epoch: prompts.lock_epoch(),
            revoked: CancellationToken::new(),
            composing: Cell::new(false),
            interrupted: Cell::new(false),
            key_press_generation: Cell::new(0),
            chord: RefCell::default(),
            shortcuts: RefCell::default(),
            lock_keys: RefCell::default(),
        }
    }

    fn active_in(&self, foreground: usize) -> bool {
        if !self.revoked.is_cancelled()
            && (self.hwnd != foreground
                || self.prompts.is_busy()
                || self.epoch != self.prompts.lock_epoch())
        {
            self.revoke();
        }
        !self.revoked.is_cancelled()
    }

    fn revoke(&self) {
        if !self.revoked.is_cancelled() {
            (self.send)(RdpCommand::ReleaseAll);
            self.revoked.cancel();
        }
    }

    fn route(
        &self,
        vk: u8,
        scan: u32,
        extended: bool,
        pressed: bool,
        already_down: impl Fn() -> bool,
    ) -> bool {
        // Windows may synthesize Left Ctrl alongside Right Alt for AltGr. The
        // local Ctrl+Alt release gesture must ignore both edges of Right Alt.
        if vk == RIGHT_ALT {
            self.interrupted.set(true);
        }
        let Ok(mut chord) = self.chord.try_borrow_mut() else {
            return false;
        };
        let Ok(mut shortcuts) = self.shortcuts.try_borrow_mut() else {
            return false;
        };
        // Use only physical make/break pairs of the system shortcut keys;
        // pause, Unicode input, and extended keypad keys keep their normal route.
        let shortcut_scancode = physical_scancode(vk, scan, extended);
        if let Some(key) = shortcut_scancode
            && shortcuts.discard_held.contains(&key)
        {
            if !pressed {
                shortcuts.discard_held.remove(&key);
            }
            return true;
        }
        if shortcuts.pending.len() >= 128 {
            // Non-forwarded modifier history alone must never evict capture
            // (e.g. input methods that consume modifier messages).
            if !shortcuts.held.is_empty() || shortcuts.pending_key() {
                self.revoke();
                return false;
            }
            shortcuts.pending.clear();
            let current = shortcuts.modifiers();
            if current != shortcuts.forwarded {
                shortcuts
                    .pending
                    .push_back(ShortcutEvent::Modifiers(current));
            }
        }
        if let Some(key) = shortcut_scancode
            && (shortcuts.held.contains(&key)
                || (pressed
                    && !self.composing.get()
                    && !chord.logo_held()
                    && !chord.owned.contains(&key)
                    && shortcuts.reserved(vk, key)
                    && (!shortcuts.pending.is_empty()
                        || shortcuts.forwarded == shortcuts.modifiers())
                    && !already_down()))
        {
            if pressed {
                shortcuts.held.insert(key);
            } else {
                shortcuts.held.remove(&key);
            }
            shortcuts
                .pending
                .push_back(ShortcutEvent::Key(key, pressed));
            self.interrupted.set(true);
            self.flush_shortcuts(&mut shortcuts);
            return true;
        }
        match chord.route(
            vk,
            scan,
            extended,
            pressed,
            !self.composing.get(),
            already_down,
        ) {
            Route::Local => {
                if !self.composing.get() {
                    shortcuts.observe_modifier(vk, pressed);
                }
                false
            }
            Route::Suppress => true,
            Route::Remote(scancode, pressed) => {
                self.send_key(scancode, pressed);
                true
            }
        }
    }
}

#[cfg(windows)]
mod native {
    use super::{State, physical_scancode};
    use crate::app::interaction::PromptGate;
    use anyhow::{Context as _, Result, ensure};
    use gpui::Window;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use rustterm::{
        i18n::{Message, messages as key},
        rdp::RdpSender,
    };
    use std::{
        cell::RefCell,
        ptr::{null, null_mut},
        rc::Rc,
    };
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, GetKeyboardState, VK_CAPITAL, VK_KANA, VK_NUMLOCK, VK_SCROLL,
            },
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                CallNextHookEx, GetForegroundWindow, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT,
                LLKHF_EXTENDED, LLKHF_UP, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL,
                WM_KEYDOWN, WM_KEYUP, WM_NCDESTROY, WM_SYSKEYDOWN, WM_SYSKEYUP,
            },
        },
    };

    // WH_KEYBOARD_LL callbacks run on the registering thread's message loop.
    thread_local! {
        static OWNER: RefCell<Option<Rc<State>>> = const { RefCell::new(None) };
    }

    fn current_owner() -> Option<Rc<State>> {
        OWNER
            .try_with(|owner| owner.try_borrow().ok()?.clone())
            .ok()
            .flatten()
    }

    pub(in crate::app::input_capture) fn keyboard_locks() -> Option<rustrdp::KeyboardLocks> {
        let mut keys = [0u8; 256];
        // SAFETY: the current UI thread owns the input queue and the output has 256 entries.
        (unsafe { GetKeyboardState(keys.as_mut_ptr()) } != 0).then(|| {
            let on = |key: u16| keys[usize::from(key)] & 1 != 0;
            rustrdp::KeyboardLocks {
                scroll_lock: on(VK_SCROLL),
                num_lock: on(VK_NUMLOCK),
                caps_lock: on(VK_CAPITAL),
                kana_lock: on(VK_KANA),
            }
        })
    }

    fn is_lock_key(vk: u16) -> bool {
        matches!(vk, VK_CAPITAL | VK_NUMLOCK | VK_SCROLL | VK_KANA)
    }

    fn lock_scancode(vk: u16, lparam: LPARAM) -> Option<u16> {
        if !is_lock_key(vk) {
            return None;
        }
        // Windows marks Num Lock extended, but its RDP make code is plain 0x45.
        let extended = lparam & (1 << 24) != 0 && vk != VK_NUMLOCK;
        physical_scancode(vk as u8, ((lparam >> 16) & 0xff) as u32, extended)
    }

    unsafe extern "system" fn lock_message(
        hwnd: HWND,
        message: u32,
        vk: WPARAM,
        key: LPARAM,
        id: usize,
        _: usize,
    ) -> LRESULT {
        if message == WM_NCDESTROY {
            if let Some(owner) = current_owner()
                && Rc::as_ptr(&owner) as usize == id
            {
                owner.revoke();
            }
            // SAFETY: this subclass is running on its live HWND's thread.
            unsafe { RemoveWindowSubclass(hwnd, Some(lock_message), id) };
        } else if matches!(message, WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP)
            && let Some(scan) = u16::try_from(vk).ok().and_then(|vk| lock_scancode(vk, key))
            && let Some(owner) = current_owner()
            && Rc::as_ptr(&owner) as usize == id
            && owner.active_in(unsafe { GetForegroundWindow() } as usize)
            && owner.lock_key(
                scan,
                matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN),
                key & (1 << 30) != 0,
            )
            // GPUI handles Caps Lock solely as a modifier notification. Keep
            // its cached Caps Lock state current for subsequent text input.
            && vk != usize::from(VK_CAPITAL)
        {
            return 0;
        }
        // SAFETY: forward all unowned messages unchanged through the window's subclass chain.
        unsafe { DefSubclassProc(hwnd, message, vk, key) }
    }

    unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code == HC_ACTION as i32
            && lparam != 0
            && let Some(owner) = current_owner()
            // SAFETY: only compare the foreground HWND. Read key data only
            // while this guard owns the foreground RDP window.
            && owner.active_in(unsafe { GetForegroundWindow() } as usize)
        {
            // SAFETY: for HC_ACTION lParam points to this hook's event.
            let key = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
            if let Ok(vk) = u8::try_from(key.vkCode)
                // Lock keys must reach the UI queue to update the host toggle state.
                && !is_lock_key(u16::from(vk))
                && owner.route(
                    vk,
                    key.scanCode,
                    key.flags & LLKHF_EXTENDED != 0,
                    key.flags & LLKHF_UP == 0,
                    // Windows has not updated the asynchronous key state for
                    // this event yet. A previously delivered make stays local.
                    || unsafe { GetAsyncKeyState(i32::from(vk)) } < 0,
                )
            {
                return 1;
            }
        }
        // SAFETY: the original hook arguments are valid. hhk is ignored.
        unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
    }

    pub(in crate::app::input_capture) struct Capture {
        hook: HHOOK,
        state: Rc<State>,
    }

    impl Capture {
        pub(in crate::app::input_capture) fn request(
            window: &Window,
            sender: &RdpSender,
            prompts: &PromptGate,
        ) -> Result<Self> {
            let unavailable =
                || Message::new(key::RDP_THE_DESKTOP_DID_NOT_GRANT_EXCLUSIVE_KEYBOARD_CONTROL);
            let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(window)?.as_raw()
            else {
                anyhow::bail!(unavailable());
            };
            let hwnd = handle.hwnd.get() as usize;
            // SAFETY: the HWND is only compared with the live GPUI window's handle.
            ensure!(
                !prompts.is_blocked()
                    && !prompts.is_busy()
                    && unsafe { GetForegroundWindow() } as usize == hwnd,
                unavailable()
            );
            let sender = sender.clone();
            let state = Rc::new(State::new(hwnd, prompts, move |cmd| {
                sender.try_send(cmd).is_ok()
            }));
            ensure!(
                OWNER.with_borrow(Option::is_none),
                Message::new(key::RDP_KEYBOARD_CAPTURE_ALREADY_REQUESTED)
            );
            // SAFETY: this callback lives in the current executable and its UI
            // thread dispatches messages throughout the lifetime of the guard.
            let hook = unsafe {
                let module = GetModuleHandleW(null());
                SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), module, 0)
            };
            if hook.is_null() {
                return Err(std::io::Error::last_os_error()).context(unavailable());
            }
            // GPUI omits raw lock-key edges. Dispatch them from the foreground HWND
            // in queue order, after earlier modifier messages and the OS lock update.
            let id = Rc::as_ptr(&state) as usize;
            if unsafe { SetWindowSubclass(hwnd as HWND, Some(lock_message), id, 0) } == 0 {
                unsafe { UnhookWindowsHookEx(hook) };
                anyhow::bail!(unavailable());
            }
            OWNER.set(Some(state.clone()));
            Ok(Self { hook, state })
        }

        pub(in crate::app::input_capture) fn poll_status(
            &self,
        ) -> crate::app::input_capture::CaptureStatus {
            // SAFETY: the returned HWND is only compared, never dereferenced.
            if self
                .state
                .active_in(unsafe { GetForegroundWindow() } as usize)
            {
                crate::app::input_capture::CaptureStatus::Active
            } else {
                crate::app::input_capture::CaptureStatus::Denied
            }
        }

        pub(in crate::app::input_capture) fn chord_keys_held(&self) -> bool {
            !self.state.chord.borrow().owned.is_empty()
                || !self.state.shortcuts.borrow().held.is_empty()
                || !self.state.lock_keys.borrow().is_empty()
        }

        pub(in crate::app::input_capture) fn modifiers_forwarded(&self, current: gpui::Modifiers) {
            self.state.modifiers_forwarded(current);
        }

        pub(in crate::app::input_capture) fn reset_system_shortcuts(&self) {
            self.state.reset_system_shortcuts();
        }

        pub(in crate::app::input_capture) fn take_gesture_interruption(&self) -> bool {
            self.state.interrupted.replace(false)
        }

        pub(in crate::app::input_capture) fn key_press_generation(&self) -> u64 {
            self.state.key_press_generation.get()
        }

        pub(in crate::app::input_capture) fn revocation_signal(
            &self,
        ) -> tokio_util::sync::CancellationToken {
            self.state.revoked.clone()
        }

        pub(in crate::app::input_capture) fn set_composing(&self, composing: bool) {
            self.state.composing.set(composing);
        }

        pub(in crate::app::input_capture) fn release(&mut self) {
            if !self.hook.is_null() {
                self.state.revoked.cancel();
                OWNER.set(None);
                let id = Rc::as_ptr(&self.state) as usize;
                // SAFETY: the handle belongs to this guard on this UI thread.
                unsafe {
                    RemoveWindowSubclass(self.state.hwnd as HWND, Some(lock_message), id);
                    UnhookWindowsHookEx(std::mem::replace(&mut self.hook, null_mut()));
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SetKeyboardState, VK_PAUSE};

        #[test]
        fn snapshot_reads_toggle_bits_from_the_ui_queue() {
            // SetKeyboardState affects only the calling thread's keyboard table.
            // Give the test its own queue so no runner input state needs restoring.
            std::thread::spawn(|| {
                let mut keys = [0; 256];
                assert_ne!(unsafe { GetKeyboardState(keys.as_mut_ptr()) }, 0);
                for mask in 0u8..16 {
                    for (index, key) in [VK_SCROLL, VK_NUMLOCK, VK_CAPITAL, VK_KANA]
                        .into_iter()
                        .enumerate()
                    {
                        let on = (mask >> index) & 1;
                        keys[usize::from(key)] = if on == 1 { 1 } else { 0x80 };
                    }
                    assert_ne!(unsafe { SetKeyboardState(keys.as_ptr()) }, 0);
                    assert_eq!(
                        keyboard_locks(),
                        Some(rustrdp::KeyboardLocks {
                            scroll_lock: mask & 1 != 0,
                            num_lock: mask & 2 != 0,
                            caps_lock: mask & 4 != 0,
                            kana_lock: mask & 8 != 0,
                        })
                    );
                }
            })
            .join()
            .unwrap();
        }

        #[test]
        fn windows_lock_messages_use_rdp_scan_codes_and_leave_pause_to_its_own_handler() {
            for (key, scan, expected) in [
                (VK_NUMLOCK, 0x145, Some(0x45)),
                (VK_PAUSE, 0x45, None),
                (VK_SCROLL, 0x46, Some(0x46)),
                (VK_CAPITAL, 0x3a, Some(0x3a)),
                (VK_KANA, 0x70, Some(0x70)),
                (VK_KANA, 0, None),
            ] {
                assert_eq!(lock_scancode(key, scan << 16), expected);
            }
        }
    }
}
#[cfg(windows)]
pub(super) use native::{Capture, keyboard_locks};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captured_lock_keys_forward_one_physical_pair_without_toggling_on_repeats() {
        let events = std::rc::Rc::new(RefCell::new(Vec::new()));
        let keys = events.clone();
        let capture = State::new(1, &PromptGate::default(), move |cmd| {
            if let RdpCommand::Key { scancode, pressed } = cmd {
                keys.borrow_mut().push((scancode, pressed));
            }
            true
        });
        for scan in [0x3a, 0x45, 0x46, 0x70] {
            assert!(!capture.lock_key(scan, true, true));
            assert!(!capture.lock_key(scan, false, true));
            assert!(capture.lock_key(scan, true, false));
            assert!(capture.lock_key(scan, true, true));
            assert!(capture.lock_key(scan, false, true));
            assert!(!capture.lock_key(scan, false, true));
            assert_eq!(*events.borrow(), [(scan, true), (scan, false)]);
            events.borrow_mut().clear();
        }
        capture.composing.set(true);
        assert!(!capture.lock_key(0x70, true, false));
        assert!(events.borrow().is_empty());
        capture.composing.set(false);
        assert!(capture.lock_key(0x70, true, false));
        capture.composing.set(true);
        assert!(capture.lock_key(0x70, false, true));
        capture.composing.set(false);
        assert!(capture.lock_key(0x45, true, false));
        capture.reset_system_shortcuts();
        assert!(!capture.lock_key(0x45, true, true));
        assert!(!capture.lock_key(0x45, false, true));
    }

    #[test]
    fn captured_task_switch_waits_for_alt_and_shift_on_the_remote() {
        use std::rc::Rc;
        let delivered = Rc::new(RefCell::new(Vec::new()));
        let events = delivered.clone();
        let capture = State::new(1, &PromptGate::default(), move |cmd| {
            if let RdpCommand::Key { scancode, pressed } = cmd {
                events.borrow_mut().push((scancode, pressed));
            }
            true
        });
        // Low-level hooks can see the whole gesture before GPUI dispatches
        // even the first modifier. Neither Tab edge may overtake its modifiers.
        assert!(!capture.route(0xa4, 0x38, false, true, || false));
        assert!(!capture.route(0xa0, 0x2a, false, true, || false));
        assert!(capture.route(9, 0x0f, false, true, || false));
        assert!(!capture.route(0xa0, 0x2a, false, false, || true));
        assert!(capture.route(9, 0x0f, false, false, || true));
        assert!(capture.route(9, 0x0f, false, true, || false));
        assert!(capture.route(9, 0x0f, false, true, || true));
        assert!(capture.route(9, 0x0f, false, false, || true));
        assert!(!capture.route(0xa4, 0x38, false, false, || true));
        assert!(delivered.borrow().is_empty());
        // An earlier mouse/key event may also sync the still-idle remote
        // modifiers before the queued keyboard messages reach the view.
        capture.modifiers_forwarded(Modifiers::none());
        for (alt, shift, scancode, pressed) in [
            (true, false, 0x38, true),
            (true, true, 0x2a, true),
            (true, false, 0x2a, false),
            (false, false, 0x38, false),
        ] {
            delivered.borrow_mut().push((scancode, pressed));
            capture.modifiers_forwarded(Modifiers {
                alt,
                shift,
                ..Default::default()
            });
        }
        assert_eq!(
            *delivered.borrow(),
            [
                (0x38, true),
                (0x2a, true),
                (0x0f, true),
                (0x2a, false),
                (0x0f, false),
                (0x0f, true),
                (0x0f, true),
                (0x0f, false),
                (0x38, false),
            ]
        );
    }

    #[test]
    fn composition_and_coalesced_modifiers_leave_each_remote_tab_released() {
        use std::rc::Rc;
        let delivered = Rc::new(RefCell::new(Vec::new()));
        let events = delivered.clone();
        let capture = State::new(1, &PromptGate::default(), move |cmd| {
            if let RdpCommand::Key { scancode, pressed } = cmd {
                events.borrow_mut().push((scancode, pressed));
            }
            true
        });
        capture.composing.set(true);
        for _ in 0..70 {
            assert!(!capture.route(0xa4, 0x38, false, true, || false));
            assert!(!capture.route(0xa4, 0x38, false, false, || true));
        }
        capture.composing.set(false);
        assert!(capture.active_in(1));
        assert!(!capture.route(0xa4, 0x38, false, true, || false));
        capture.modifiers_forwarded(Modifiers::alt());
        assert!(capture.route(TAB, 0x0f, false, true, || false));
        assert_eq!(delivered.borrow().as_slice(), [(0x0f, true)]);
        assert!(!capture.route(0xa0, 0x2a, false, true, || false));
        assert!(capture.route(TAB, 0x0f, false, false, || true));
        assert!(!capture.route(0xa0, 0x2a, false, false, || true));
        assert!(!capture.route(0xa4, 0x38, false, false, || true));
        // GPUI reported Alt-up without ever forwarding Shift.
        capture.modifiers_forwarded(Modifiers::none());
        assert_eq!(delivered.borrow().as_slice(), [(0x0f, true), (0x0f, false)]);
    }

    #[test]
    fn plain_keys_and_altgr_stay_with_normal_input() {
        for (ctrl, alt) in [(false, 0), (true, RIGHT_ALT)] {
            let capture = State::new(1, &PromptGate::default(), |_| {
                panic!("unexpected remote input")
            });
            if ctrl {
                assert!(!capture.route(0xa2, 0x1d, false, true, || false));
            }
            if alt != 0 {
                assert!(!capture.route(alt, 0x38, alt == RIGHT_ALT, true, || false));
            }
            for (key, scan) in [(TAB, 0x0f), (0x1b, 0x01), (0x20, 0x39), (0x73, 0x3e)] {
                assert!(!capture.route(key, scan, false, true, || false));
                assert!(!capture.route(key, scan, false, false, || true));
            }
        }
    }

    #[test]
    fn captured_system_shortcuts_stay_in_the_remote_desktop() {
        for (ctrl, alt, shift, vk, scan) in [
            (true, true, false, TAB, 0x0f),
            (false, true, false, 0x1b, 0x01), // Alt+Esc switches windows
            (true, false, false, 0x1b, 0x01), // Ctrl+Esc opens Start
            (true, false, true, 0x1b, 0x01),  // Ctrl+Shift+Esc opens Task Manager
            (false, true, false, 0x73, 0x3e), // Alt+F4 closes a window
            (false, true, false, 0x20, 0x39), // Alt+Space opens the window menu
        ] {
            let delivered = std::rc::Rc::new(RefCell::new(Vec::new()));
            let events = delivered.clone();
            let capture = State::new(1, &PromptGate::default(), move |cmd| {
                if let RdpCommand::Key { scancode, pressed } = cmd {
                    events.borrow_mut().push((scancode, pressed));
                }
                true
            });
            for (down, modifier, code) in
                [(ctrl, 0xa2, 0x1d), (alt, 0xa4, 0x38), (shift, 0xa0, 0x2a)]
            {
                if down {
                    assert!(!capture.route(modifier, code, false, true, || false));
                }
            }
            assert!(
                capture.route(vk, scan, false, true, || false),
                "shortcut {vk:#x}"
            );
            assert!(capture.route(vk, scan, false, false, || true));
            assert!(delivered.borrow().is_empty());
            capture.modifiers_forwarded(Modifiers {
                alt,
                shift,
                control: ctrl,
                ..Default::default()
            });
            assert_eq!(
                delivered.borrow().as_slice(),
                [(scan as u16, true), (scan as u16, false)]
            );
        }
    }

    #[test]
    fn release_all_discards_each_held_shortcut_through_its_own_break() {
        let deliveries = std::rc::Rc::new(Cell::new(0));
        let count = deliveries.clone();
        let capture = State::new(1, &PromptGate::default(), move |_| {
            count.set(count.get() + 1);
            true
        });
        assert!(!capture.route(0xa4, 0x38, false, true, || false));
        assert!(capture.route(TAB, 0x0f, false, true, || false));
        assert!(capture.route(0x73, 0x3e, false, true, || false));
        capture.reset_system_shortcuts();
        capture.modifiers_forwarded(Modifiers::alt());
        assert!(capture.route(TAB, 0x0f, false, true, || true));
        // A layout or remapper may change the VK during a hold. Its physical
        // break still belongs to the shortcut that consumed the make.
        assert!(capture.route(0x41, 0x0f, false, false, || true));
        assert!(!capture.route(TAB, 0x0f, false, true, || false));
        assert!(capture.route(0x73, 0x3e, false, true, || true));
        assert!(capture.route(0x73, 0x3e, false, false, || true));
        assert!(!capture.route(0x73, 0x3e, false, true, || false));
        assert_eq!(deliveries.get(), 0);
    }

    #[test]
    fn changing_from_win_to_alt_while_tab_is_held_keeps_tab_with_its_original_owner() {
        let capture = State::new(1, &PromptGate::default(), |_| true);
        assert!(capture.route(LEFT_LOGO, 0, true, true, || false));
        assert!(capture.route(TAB, 0x0f, false, true, || false));
        assert!(capture.route(LEFT_LOGO, 0, true, false, || false));
        assert!(!capture.route(0xa4, 0x38, false, true, || false));
        capture.modifiers_forwarded(Modifiers::alt());
        assert!(capture.route(TAB, 0x0f, false, true, || false));
        assert!(capture.route(TAB, 0x0f, false, false, || false));
        assert!(!capture.route(0xa4, 0x38, false, false, || true));
        capture.modifiers_forwarded(Modifiers::none());
        assert!(!capture.route(TAB, 0x0f, false, true, || false));
    }

    #[test]
    fn windows_logo_capture_keeps_altgr_local_and_interrupts_the_release_gesture() {
        let capture = State::new(1, &PromptGate::default(), |_| {
            panic!("unexpected remote input")
        });
        for pressed in [true, false] {
            assert!(!capture.route(0xa5, 0x38, true, pressed, || false));
            assert!(capture.interrupted.replace(false));
        }
    }

    #[test]
    fn windows_logo_capture_revokes_once_on_focus_loss_prompt_or_queue_failure() {
        use std::rc::Rc;

        for cause in ["focus", "prompt", "queue"] {
            let prompts = PromptGate::default();
            let delivered = Rc::new(RefCell::new(Vec::new()));
            let events = delivered.clone();
            let capture = State::new(1, &prompts, move |cmd| {
                let accepted = !matches!(cmd, RdpCommand::Key { scancode: 0x1e, .. });
                events.borrow_mut().push(cmd);
                accepted
            });
            assert!(capture.active_in(1));
            let revoked = capture.revoked.clone();
            assert!(!revoked.is_cancelled());
            assert!(capture.route(LEFT_LOGO, 0, false, true, || false));
            let _prompt = (cause == "prompt").then(|| prompts.acquire().unwrap());
            if cause == "queue" {
                assert!(capture.route(0x41, 0x1e, false, true, || false));
            }
            assert!(!capture.active_in(if cause == "focus" { 2 } else { 1 }));
            assert!(!capture.active_in(1));
            assert!(revoked.is_cancelled());
            assert_eq!(capture.key_press_generation.get(), 1);
            let delivered = delivered.borrow();
            assert!(matches!(
                delivered.first(),
                Some(RdpCommand::Key {
                    scancode: 0xe05b,
                    pressed: true
                })
            ));
            assert!(matches!(delivered.last(), Some(RdpCommand::ReleaseAll)));
            assert_eq!(
                delivered
                    .iter()
                    .filter(|cmd| matches!(cmd, RdpCommand::ReleaseAll))
                    .count(),
                1
            );
        }
    }

    #[test]
    fn windows_logo_chords_keep_both_sides_and_release_keys_in_physical_order() {
        use Route::*;
        let mut chord = LogoChord::default();
        let mut key =
            |vk, scan, extended, down| chord.route(vk, scan, extended, down, true, || false);
        assert_eq!(key(0x41, 0x1e, false, true), Local);
        assert_eq!(key(0x5b, 0x5b, true, true), Remote(0xe05b, true));
        assert_eq!(key(0x5b, 0x5b, true, true), Suppress);
        assert_eq!(key(0x5c, 0x5c, true, true), Remote(0xe05c, true));
        assert_eq!(key(0x5b, 0x5b, true, false), Remote(0xe05b, false));
        assert_eq!(key(0x27, 0x4d, true, true), Remote(0xe04d, true));
        assert_eq!(key(0x27, 0x4d, true, true), Remote(0xe04d, true));
        assert_eq!(key(0x5c, 0x5c, true, false), Remote(0xe05c, false));
        assert_eq!(key(0x27, 0x4d, true, false), Remote(0xe04d, false));
        assert_eq!(key(0x41, 0x1e, false, false), Local);
    }

    #[test]
    fn windows_logo_chords_leave_preexisting_input_and_ime_with_the_local_owner() {
        use Route::*;
        let mut chord = LogoChord::default();
        assert_eq!(chord.route(0x5b, 0, false, true, true, || true), Local);
        assert_eq!(chord.route(0x5b, 0, false, false, true, || false), Local);
        assert_eq!(chord.route(0x5c, 0, false, true, false, || false), Local);
        assert_eq!(
            chord.route(0x5c, 0, false, true, true, || false),
            Remote(0xe05c, true)
        );
        assert_eq!(chord.route(0xa2, 0x1d, false, true, true, || true), Local);
        assert_eq!(chord.route(0xa2, 0x1d, false, false, true, || false), Local);
        assert_eq!(chord.route(0x41, 0x1e, false, true, false, || false), Local);
        assert_eq!(chord.route(0xe7, 0x61, false, true, true, || false), Local);
        assert_eq!(
            chord.route(0x5c, 0, false, false, false, || false),
            Remote(0xe05c, false)
        );
    }

    #[test]
    fn windows_logo_chords_distinguish_main_and_keypad_enter() {
        use Route::*;
        let mut chord = LogoChord::default();
        assert_eq!(
            chord.route(LEFT_LOGO, 0, true, true, true, || false),
            Remote(0xe05b, true)
        );
        for (extended, pressed, expected) in [
            (false, true, 0x1c),
            (true, true, 0xe01c),
            (true, false, 0xe01c),
            (false, false, 0x1c),
        ] {
            assert_eq!(
                chord.route(0x0d, 0x1c, extended, pressed, true, || false),
                Remote(expected, pressed)
            );
        }
    }
}
