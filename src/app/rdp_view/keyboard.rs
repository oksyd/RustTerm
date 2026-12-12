use super::*;
use rustrdp::KeyboardLocks;

#[cfg(windows)]
mod ime;

#[derive(Default)]
pub(super) struct KeyboardState {
    /// Last host snapshot accepted during this period of keyboard ownership.
    pub(super) local: Option<KeyboardLocks>,
    /// Last Set Keyboard Indicators PDU from this session.
    pub(super) remote: Option<KeyboardLocks>,
    pub(super) remote_ime: Option<rustrdp::KeyboardIme>,
    #[cfg(windows)]
    ime_context: Option<ime::Context>,
    initial: Option<tokio::sync::oneshot::Sender<KeyboardLocks>>,
    #[cfg(target_os = "linux")]
    pub(super) observer: Option<crate::app::input_capture::linux_locks::Lease>,
}

impl KeyboardState {
    pub(super) fn acquire(&mut self, _host: &WindowState, _window: &Window) {
        #[cfg(target_os = "linux")]
        {
            self.observer = Some(_host.keyboard_source.acquire(_window));
        }
    }

    pub(super) fn release(&mut self) {
        self.reset_snapshot();
        #[cfg(windows)]
        {
            self.ime_context = None;
        }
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
                .get_or_insert_with(|| _host.keyboard_source.acquire(_window))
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

    fn needs_sync(&self, current: KeyboardLocks, native_capture: bool) -> bool {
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
    #[cfg(windows)]
    pub(super) fn sync_ime(&mut self, window: &Window) {
        if let Some(status) = self.keyboard.remote_ime
            && self.remote_input_enabled()
            && window.is_window_active()
            && self.focus.is_focused(window)
            && self.preedit.is_empty()
            && !self.window_state.prompts.is_busy()
            && let Some(hwnd) = crate::app::window_controls::native_handle(window)
        {
            ime::Context::sync(&mut self.keyboard.ime_context, hwnd, status);
        }
    }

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
        if !idle
            && !self
                .keyboard
                .initial
                .as_ref()
                .is_some_and(|waiter| !waiter.is_closed())
        {
            return true;
        }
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
