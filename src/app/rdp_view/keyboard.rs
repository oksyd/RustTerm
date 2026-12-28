use super::*;
use rustrdp::KeyboardLocks;

#[cfg(windows)]
mod ime;

/// A server IME notification belongs to the session. Its native input
/// context belongs only to the currently focused desktop or RemoteApp.
#[derive(Default)]
pub(super) struct HostIme {
    #[cfg(windows)]
    requested: Option<rustrdp::KeyboardIme>,
    #[cfg(windows)]
    context: Option<ime::Context>,
}

impl HostIme {
    pub(super) fn accepts_text_input(&self, _cx: &App) -> bool {
        // Keep scan codes on the remote keyboard by default. X11 routes keys
        // through XIM before GPUI receives them.
        #[cfg(target_os = "linux")]
        return _cx.compositor_name() == "X11";
        #[cfg(windows)]
        return self.requested.is_some();
        #[cfg(not(any(target_os = "linux", windows)))]
        true
    }

    #[cfg(windows)]
    pub(super) fn prepare<T: 'static>(
        &mut self,
        status: Option<rustrdp::KeyboardIme>,
        window: &mut Window,
        cx: &mut Context<T>,
        binding: fn(&mut T) -> &mut Self,
    ) {
        let active = status.filter(|ime| ime.active() && window.is_window_active());
        if self.requested == active {
            return;
        }
        self.requested = active;
        let Some(status) = active else {
            self.context = None;
            return;
        };
        // GPUI associates IMM after painting the focused input handler. A
        // synchronous call on mouse-down would see the previous association.
        cx.on_next_frame(window, move |view, window, _| {
            let ime = binding(view);
            if ime.requested == Some(status)
                && window.is_window_active()
                && let Some(hwnd) = crate::app::window_controls::native_handle(window)
            {
                ime::Context::sync(&mut ime.context, hwnd, status);
            }
        });
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn host_layout_uses_known_xkb_ids_without_guessing_unrecognized_variants() {
    assert_eq!(xkb_layout("English (US)"), 0x0409);
    assert_eq!(xkb_layout("English (Dvorak)"), 0x10409);
    assert_eq!(xkb_layout("German"), 0x0407);
    assert_eq!(xkb_layout("Unknown"), 0);
}

#[derive(Default)]
pub(super) struct KeyboardState {
    /// Last host snapshot accepted during this period of keyboard ownership.
    pub(super) local: Option<KeyboardLocks>,
    /// Last Set Keyboard Indicators PDU from this session.
    pub(super) remote: Option<KeyboardLocks>,
    pub(super) remote_ime: Option<rustrdp::KeyboardIme>,
    pub(super) host_ime: HostIme,
    initial: Option<tokio::sync::oneshot::Sender<KeyboardLocks>>,
    #[cfg(target_os = "linux")]
    pub(super) observer: Option<crate::app::input_capture::linux_locks::Lease>,
}

impl KeyboardState {
    pub(super) fn acquire(&mut self, _host: &WindowState, _window: &Window) {
        #[cfg(target_os = "linux")]
        {
            self.observer = Some(_host.keyboard_source.observe(_window));
        }
    }

    pub(super) fn release(&mut self) {
        self.reset_snapshot();
        self.host_ime = HostIme::default();
        #[cfg(target_os = "linux")]
        {
            self.observer = None;
        }
    }

    pub(super) fn clear_remote(&mut self) {
        self.remote = None;
        self.remote_ime = None;
    }

    pub(super) fn reset_snapshot(&mut self) {
        self.initial = None;
        self.local = None;
    }

    pub(super) fn prioritize_initial_lock_edge(&mut self, scancode: Option<u16>) -> bool {
        // An asynchronous first snapshot can already include this physical toggle.
        // Deliver its make/break first; the subsequent idle snapshot is absolute.
        matches!(scancode, Some(0x3a | 0x45 | 0x46 | 0x70)) && self.initial.take().is_some()
    }

    pub(super) fn snapshot(
        &mut self,
        _host: &WindowState,
        _window: &Window,
    ) -> Option<KeyboardLocks> {
        #[cfg(target_os = "linux")]
        {
            self.observer
                .get_or_insert_with(|| _host.keyboard_source.observe(_window))
                .snapshot()
        }
        #[cfg(windows)]
        {
            crate::app::input_capture::keyboard_locks()
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            None
        }
    }

    pub(super) fn needs_sync(&self, current: KeyboardLocks, native_capture: bool) -> bool {
        let Some(previous) = self.local else {
            return true;
        };
        if cfg!(target_os = "linux") {
            // GPUI filters these two XKB keysyms. Scroll and Kana use real scan codes.
            previous.caps_lock != current.caps_lock || previous.num_lock != current.num_lock
        } else {
            // The Windows HWND handler already forwarded the four physical lock keys.
            !native_capture && previous != current
        }
    }
}

impl RdpView {
    pub(super) fn begin_keyboard_sync(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        self.keyboard.reset_snapshot();
        self.update_keyboard_locks(window, cx, true)
    }

    pub(super) fn refresh_keyboard_locks(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.update_keyboard_locks(window, cx, false)
    }

    fn update_keyboard_locks(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
        acquiring: bool,
    ) -> bool {
        if self.config.remote_app.is_some()
            || !self.input_enabled()
            || !window.is_window_active()
            || !self.focus.is_focused(window)
        {
            return true;
        }
        let idle = self.pressed_keys.is_empty()
            && self.pressed_buttons.is_empty()
            && (acquiring || !self.physical_modifiers.modified())
            && self.preedit.is_empty();
        // Drain native focus events even during a held click or composition.
        // Only sending an unsolicited lock update requires an idle keyboard.
        let snapshot = self.keyboard.snapshot(&self.window_state, window);
        if let Some(locks) = snapshot {
            // A key may already be held in the UI while its make is behind the
            // initial snapshot in the ordered worker queue.
            let delivered = self
                .keyboard
                .initial
                .take()
                .is_some_and(|pending| pending.send(locks).is_ok());
            if !delivered {
                if !idle {
                    return true;
                }
                if self.keyboard.needs_sync(locks, self.has_native_capture())
                    && !self.send(RdpCommand::SynchronizeKeyboard(locks), cx)
                {
                    return false;
                }
            }
            self.keyboard.local = Some(locks);
        } else {
            #[cfg(target_os = "linux")]
            if acquiring
                && idle
                && self
                    .keyboard
                    .observer
                    .as_ref()
                    .is_some_and(|o| o.can_observe())
            {
                let (notify, snapshot) = tokio::sync::oneshot::channel();
                if !self.send(RdpCommand::AwaitKeyboardSnapshot(snapshot), cx) {
                    return false;
                }
                self.keyboard.initial = Some(notify);
            }
        }
        true
    }
}

#[cfg(windows)]
pub(super) fn right_alt_pressed() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_RMENU};
    // SAFETY: read the same UI thread keyboard state as GPUI's modifier event.
    unsafe { GetKeyState(i32::from(VK_RMENU)) < 0 }
}

/// Snapshot on the UI thread. A connection worker may use a different Windows HKL.
pub(super) fn layout(cx: &App) -> rustrdp::KeyboardLayout {
    let name = cx.keyboard_layout().id();
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardLayout, GetKeyboardType};
        let layout = u32::from_str_radix(name, 16).unwrap_or_default();
        // SAFETY: these APIs only read keyboard information for the current thread.
        let (language, kind, subtype, keys) = unsafe {
            (
                GetKeyboardLayout(0) as usize as u16,
                GetKeyboardType(0),
                GetKeyboardType(1),
                GetKeyboardType(2),
            )
        };
        rustrdp::KeyboardLayout {
            layout,
            language,
            kind: if (1..=8).contains(&kind) {
                kind as u32
            } else {
                4
            },
            subtype: subtype as u32,
            function_keys: if keys > 0 { keys as u32 } else { 12 },
        }
    }
    #[cfg(not(windows))]
    {
        let layout = xkb_layout(name);
        rustrdp::KeyboardLayout {
            layout,
            language: layout as u16,
            ..Default::default()
        }
    }
}

// XKB reports the active layout's full display name, not its two-letter group.
// Map only known equivalents. Unknown variants preserve the account default.
#[cfg(not(windows))]
fn xkb_layout(name: &str) -> u32 {
    match name {
        "English (US)" => 0x0409,
        "English (UK)" => 0x0809,
        "English (Dvorak)" => 0x10409,
        "English (US, intl., with dead keys)" => 0x20409,
        "Chinese" => 0x0804,
        "Japanese" => 0x0411,
        "Korean" => 0x0412,
        "German" => 0x0407,
        "German (Switzerland)" => 0x0807,
        "French" => 0x040c,
        "French (Canada)" => 0x1009,
        "French (Switzerland)" => 0x100c,
        "Spanish" => 0x040a,
        "Spanish (Latin American)" => 0x080a,
        "Portuguese" => 0x0816,
        "Portuguese (Brazil)" => 0x10416,
        "Italian" => 0x0410,
        "Russian" => 0x0419,
        "Ukrainian" => 0x0422,
        "Polish" => 0x0415,
        "Dutch" => 0x0413,
        "Swedish" => 0x041d,
        "Danish" => 0x0406,
        "Norwegian" => 0x0414,
        "Finnish" => 0x040b,
        "Hungarian" => 0x040e,
        "Czech" => 0x0405,
        "Greek" => 0x0408,
        "Turkish" => 0x041f,
        "Hebrew" => 0x040d,
        "Arabic" => 0x0401,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_scroll_and_kana_edges_cancel_the_pending_snapshot_but_letters_wait() {
        for scancode in [0x46, 0x70] {
            let (send, mut receive) = tokio::sync::oneshot::channel();
            let mut keyboard = KeyboardState {
                initial: Some(send),
                ..Default::default()
            };
            assert!(!keyboard.prioritize_initial_lock_edge(Some(0x1e)));
            assert!(keyboard.prioritize_initial_lock_edge(Some(scancode)));
            assert!(matches!(
                receive.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Closed)
            ));
            assert!(keyboard.needs_sync(KeyboardLocks::default(), false));
        }
    }
}
