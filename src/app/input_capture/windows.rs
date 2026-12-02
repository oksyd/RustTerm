//! Keep the Windows logo key and the keys pressed with it in the remote desktop.

use crate::app::interaction::PromptGate;
use rustterm::rdp::RdpCommand;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
};
use tokio_util::sync::CancellationToken;

const LEFT_LOGO: u8 = 0x5b;
const RIGHT_LOGO: u8 = 0x5c;
const RIGHT_ALT: u8 = 0xa5;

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
        // The same virtual key can identify different physical keys, including
        // the main and keypad Enter. Track the scan code through its release.
        let scancode = match vk {
            LEFT_LOGO | RIGHT_LOGO => 0xe000 | u16::from(vk),
            // VK_PACKET carries Unicode. Pause has a multibyte E1 sequence.
            0xe7 | 0x13 => return Route::Local,
            _ if (1..=0x7f).contains(&scan) => (if extended { 0xe000 } else { 0 }) | scan as u16,
            _ => return Route::Local,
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
}

impl State {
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
        already_down: impl FnOnce() -> bool,
    ) -> bool {
        // Windows may synthesize Left Ctrl alongside Right Alt for AltGr. The
        // local Ctrl+Alt release gesture must ignore both edges of Right Alt.
        if vk == RIGHT_ALT {
            self.interrupted.set(true);
        }
        let Ok(mut chord) = self.chord.try_borrow_mut() else {
            return false;
        };
        match chord.route(
            vk,
            scan,
            extended,
            pressed,
            !self.composing.get(),
            already_down,
        ) {
            Route::Local => false,
            Route::Suppress => true,
            Route::Remote(scancode, pressed) => {
                self.interrupted.set(true);
                if !(self.send)(RdpCommand::Key { scancode, pressed }) {
                    self.revoke();
                } else if pressed {
                    self.key_press_generation
                        .update(|generation| generation.wrapping_add(1));
                }
                true
            }
        }
    }
}

#[cfg(windows)]
mod native {
    use super::State;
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
        Foundation::{LPARAM, LRESULT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Input::KeyboardAndMouse::GetAsyncKeyState,
            WindowsAndMessaging::{
                CallNextHookEx, GetForegroundWindow, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT,
                LLKHF_EXTENDED, LLKHF_UP, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL,
            },
        },
    };

    // WH_KEYBOARD_LL callbacks run on the registering thread's message loop.
    thread_local! {
        static OWNER: RefCell<Option<Rc<State>>> = const { RefCell::new(None) };
    }

    unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code == HC_ACTION as i32 && lparam != 0 {
            let owner = OWNER
                .try_with(|owner| owner.try_borrow().ok()?.clone())
                .ok()
                .flatten();
            if let Some(owner) = owner
                // SAFETY: only compare the foreground HWND. Read key data only
                // while this guard owns the foreground RDP window.
                && owner.active_in(unsafe { GetForegroundWindow() } as usize)
            {
                // SAFETY: for HC_ACTION lParam points to this hook's event.
                let key = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
                if let Ok(vk) = u8::try_from(key.vkCode)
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
                // SAFETY: the handle belongs to this guard on this UI thread.
                unsafe { UnhookWindowsHookEx(std::mem::replace(&mut self.hook, null_mut())) };
            }
        }
    }
}
#[cfg(windows)]
pub(super) use native::Capture;

#[cfg(test)]
mod tests {
    use super::*;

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
