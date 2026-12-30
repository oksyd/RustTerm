use super::*;
use crate::app::input_capture::{CaptureStatus, InputCapture};
use crate::app::interaction::PromptPermit;
use rustterm::i18n::messages as i18n_key;
#[cfg(target_os = "linux")]
use std::time::Duration;

pub(super) enum KeyboardControl {
    Released,
    // No host input is captured. A plain left press may resume this same desktop.
    Suspended,
    LocalShortcuts,
    Pending(InputCapture),
    Active(InputCapture),
    Limited(Message),
}

pub(super) enum ResumeControl {
    Exclusive,
    LocalShortcuts,
    Limited(Message),
}

enum ControlWake {
    Revoked(tokio_util::sync::CancellationToken),
    #[cfg(target_os = "linux")]
    X11(watch::Receiver<Option<rustrdp::KeyboardLocks>>),
    #[cfg(target_os = "linux")]
    Wayland {
        setup_polls: u8,
    },
}

impl ControlWake {
    fn for_view(view: &RdpView) -> Option<Self> {
        if let KeyboardControl::Pending(capture) | KeyboardControl::Active(capture) = &view.control
            && let Some(revoked) = capture.revocation_signal()
        {
            return Some(Self::Revoked(revoked));
        }
        #[cfg(target_os = "linux")]
        {
            let lease = view.keyboard.observer.as_ref();
            if let Some(changes) = lease.and_then(|lease| lease.subscribe()) {
                return Some(Self::X11(changes));
            }
            if view.has_native_capture() || lease.is_some_and(|lease| lease.needs_dispatch()) {
                // The registry, seat capabilities, keyboard focus and
                // shortcut approval can each require a display round trip.
                return Some(Self::Wayland { setup_polls: 4 });
            }
        }
        None
    }

    async fn wait(&mut self, _executor: &gpui::BackgroundExecutor) -> bool {
        match self {
            Self::Revoked(signal) => signal.cancelled().await,
            #[cfg(target_os = "linux")]
            Self::X11(changes) => return changes.changed().await.is_ok(),
            #[cfg(target_os = "linux")]
            Self::Wayland { setup_polls } => {
                let delay = if *setup_polls > 0 {
                    *setup_polls -= 1;
                    Duration::from_millis(1)
                } else {
                    Duration::from_millis(50)
                };
                _executor.timer(delay).await;
            }
        }
        true
    }
}

#[cfg(any(windows, test))]
fn note_native_input(
    gesture: &mut crate::app::input_capture::release_gesture::ReleaseGesture,
    previous: Modifiers,
    chord_keys_held: bool,
    native_activity: bool,
) {
    // Captured system keys arrive outside GPUI. A completed tap invalidates a
    // release chord if that chord had already started.
    if chord_keys_held || (previous.modified() && native_activity) {
        gesture.interrupt();
    }
}

impl RdpView {
    pub fn captures_keyboard(&self) -> bool {
        !matches!(
            self.control,
            KeyboardControl::Released | KeyboardControl::Suspended
        )
    }

    pub fn contains_desktop(&self, position: Point<Pixels>) -> bool {
        self.surface_visible() && self.remote_position(position, false).is_some()
    }

    pub fn keeps_control_on_press(&self, event: &gpui::MouseDownEvent) -> bool {
        if self.config.remote_app.is_some() || !self.input_enabled() {
            return false;
        }
        let on_bar = self.fullscreen
            && self
                .toolbar_position
                .visible_controls_contain(event.position);
        if on_bar
            || (!self.fullscreen
                && self
                    .menu_anchors
                    .iter()
                    .flatten()
                    .chain(self.windowed_fullscreen_button.iter())
                    .any(|bounds| !bounds.is_empty() && bounds.contains(&event.position)))
        {
            return event.button == gpui::MouseButton::Left;
        }
        self.contains_desktop(event.position)
    }

    pub fn suspend_control(&mut self, cx: &mut Context<Self>) {
        // Releasing control reveals the bar. A title drag also pauses auto-hide.
        let had_control = self.captures_keyboard();
        let interrupted_drag = self.toolbar_position.is_pressed();
        // Blur, deactivation and hiding a tab can all report the same loss of focus.
        // None of them should undo an explicit release or keep a native lease alive.
        if had_control {
            let resume = !self.relative.enabled && !self.window_state.is_locked();
            self.release_control(cx);
            if resume {
                self.control = KeyboardControl::Suspended;
            }
        } else {
            self.release_notification_buttons(cx);
            self.cancel_toolbar_drag();
        }
        if had_control || interrupted_drag {
            self.hide_fullscreen_bar_later(cx);
        }
    }

    pub fn release_control(&mut self, cx: &mut Context<Self>) {
        self.release_notification_buttons(cx);
        if self.fullscreen {
            self.show_fullscreen_bar(cx);
        }
        let held = self.captures_keyboard();
        self.drop_control();
        if held {
            cx.emit(PaneEvent::Activity);
            cx.notify();
        }
    }

    pub(super) fn drop_control(&mut self) {
        if let Some(menu) = &mut self.menu {
            menu.resume = None;
        }
        self.toolbar_focus.reset_return();
        self.prompt_resume = None;
        self.keyboard.release();
        self.toolbar_position.release();
        self.cursor.suspend_native();
        self.control = KeyboardControl::Released;
        self.capture_task = None;
        self.release_gesture.reset();
        self.physical_buttons.clear();
        self.release_input();
    }

    pub(super) fn remote_input_enabled(&self) -> bool {
        // The compositor decides whether to forward system shortcuts. Ordinary
        // typing delivered to the focused desktop is independent of that grant.
        self.config.remote_app.is_none() && self.input_enabled() && self.captures_keyboard()
    }

    pub(super) fn system_keys_via_gpui(&self) -> bool {
        // The Windows backend sends both logo keys and their chords directly.
        cfg!(target_os = "linux") && matches!(self.control, KeyboardControl::Active(_))
    }

    pub(super) fn has_native_capture(&self) -> bool {
        matches!(
            self.control,
            KeyboardControl::Pending(_) | KeyboardControl::Active(_)
        )
    }

    #[cfg(windows)]
    pub(super) fn native_key_generation(&self) -> Option<u64> {
        match &self.control {
            KeyboardControl::Active(capture) => Some(capture.key_press_generation()),
            _ => None,
        }
    }

    #[cfg(windows)]
    pub(super) fn observe_native_gesture(&mut self, previous: Modifiers, current: Modifiers) {
        // AltGr may arrive as two presses, synthesized Ctrl then Right Alt.
        // Windowed local shortcuts have no low-level hook to identify it.
        if current.alt && super::keyboard::right_alt_pressed() {
            self.release_gesture.interrupt();
        }
        if let KeyboardControl::Active(capture) = &self.control {
            note_native_input(
                &mut self.release_gesture,
                previous,
                capture.chord_keys_held(),
                capture.take_gesture_interruption(),
            );
        }
    }

    pub(super) fn track_wheel(&mut self, modifiers: Modifiers) {
        self.release_gesture.interrupt();
        self.reset_release_if_idle(modifiers);
        if let KeyboardControl::Pending(capture) | KeyboardControl::Active(capture) =
            &mut self.control
        {
            capture.interrupt_release_gesture();
        }
    }

    pub(super) fn update_release_gate(&mut self) {
        let pointer_held = !self.physical_buttons.is_empty();
        let composing = !self.preedit.is_empty();
        if let KeyboardControl::Pending(capture) | KeyboardControl::Active(capture) =
            &mut self.control
        {
            capture.set_release_blocked(pointer_held, composing);
        }
        if pointer_held || composing {
            self.release_gesture.interrupt();
        }
    }

    pub(super) fn request_control(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.acquire_control(None, window, cx);
    }

    fn resumes_on_left_press(&self) -> bool {
        matches!(self.control, KeyboardControl::Suspended) && !self.relative.enabled
    }

    pub(super) fn accept_desktop_press(
        &mut self,
        button: RdpMouseButton,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.focus.focus(window, cx);
        if self.captures_keyboard() {
            return true;
        }
        let resume =
            self.resumes_on_left_press() && button == RdpMouseButton::Left && !modifiers.modified();
        self.track_pointer_button(button, true, modifiers);
        self.request_control(window, cx);
        resume && self.remote_input_enabled()
    }

    pub(super) fn menu_control(&self) -> Option<ResumeControl> {
        match &self.control {
            KeyboardControl::Pending(_) | KeyboardControl::Active(_) => {
                Some(ResumeControl::Exclusive)
            }
            KeyboardControl::LocalShortcuts => Some(ResumeControl::LocalShortcuts),
            KeyboardControl::Limited(reason) => Some(ResumeControl::Limited(reason.clone())),
            _ => None,
        }
    }

    pub(super) fn take_menu_control(&mut self, cx: &mut Context<Self>) -> Option<ResumeControl> {
        // A suspended desktop already has local input. Keep its first-click resume.
        let resume = self.menu_control()?;
        self.release_control(cx);
        Some(resume)
    }

    pub(super) fn resume_control(
        &mut self,
        previous: ResumeControl,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.acquire_control(Some(previous), window, cx);
    }

    pub(super) fn begin_local_prompt(
        &mut self,
        resume: Option<ResumeControl>,
        cx: &mut Context<Self>,
    ) -> Option<PromptPermit> {
        let permit = self.window_state.prompts.acquire()?;
        // The desktop menu has already released its input. Direct actions have not.
        if self.captures_keyboard() {
            self.release_control(cx);
        }
        self.prompt_resume = resume;
        Some(permit)
    }

    pub(super) fn resume_after_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Only renew existing control after GPUI returns focus to this desktop.
        if let Some(previous) = self.prompt_resume.take()
            && self.focus.is_focused(window)
            && !window.modifiers().modified()
        {
            self.resume_control(previous, window, cx);
        }
    }

    fn acquire_control(
        &mut self,
        previous: Option<ResumeControl>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.config.remote_app.is_some()
            || self.captures_keyboard()
            || !self.input_enabled()
            || !window.is_window_active()
        {
            return;
        }
        let Some(sender) = self.sender.clone() else {
            return;
        };
        if window.modifiers().modified() || !self.preedit.is_empty() {
            self.notice =
                Some(i18n_key::RDP_RELEASE_HELD_KEYS_THEN_CLICK_THE_REMOTE_DESKTOP_TO_TAKE);
            cx.notify();
            return;
        }
        self.focus.focus(window, cx);
        self.hide_fullscreen_bar_later(cx);
        self.clipboard.begin_control();
        self.physical_modifiers = window.modifiers();
        self.release_gesture.reset();
        if matches!(self.notice, Some(i18n_key::RDP_RELEASE_HELD_KEYS_THEN_CLICK_THE_REMOTE_DESKTOP_TO_TAKE
            | i18n_key::RDP_THE_DESKTOP_RELEASED_KEYBOARD_CONTROL_CLICK_THE_REMOTE_DESKTOP_TO)) {
            self.notice = None;
        }
        self.keyboard.acquire(&self.window_state, window);
        // Queue the snapshot before the Windows native hook can forward a key.
        if !self.begin_keyboard_sync(window, cx) {
            self.keyboard.release();
            return;
        }
        self.control = if !self.config.session.shortcuts.redirect(self.fullscreen) {
            KeyboardControl::LocalShortcuts
        } else if let Some(ResumeControl::Limited(reason)) = previous {
            KeyboardControl::Limited(reason)
        } else {
            match InputCapture::request(window, &sender, &self.window_state.prompts, cx) {
                Ok(capture) => KeyboardControl::Pending(capture),
                Err(error) => {
                    self.window_state
                        .record("rdp-keyboard-capture-unavailable", self.index);
                    KeyboardControl::Limited(Message::from_error(error))
                }
            }
        };
        self.update_release_gate();
        cx.emit(PaneEvent::Activity);
        cx.notify();
        if !self.poll_control(window, cx) {
            return;
        }
        let Some(mut wake) = ControlWake::for_view(self) else {
            return;
        };
        self.capture_task = Some(cx.spawn_in(window, async move |this, cx| {
            while wake.wait(cx.background_executor()).await {
                let keep = cx
                    .update(|window, cx| this.update(cx, |this, cx| this.poll_control(window, cx)));
                if !matches!(keep, Ok(Ok(true))) {
                    break;
                }
            }
        }));
    }

    pub(super) fn poll_control(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !window.is_window_active() || !self.focus.is_focused(window) {
            self.suspend_control(cx);
            return false;
        }
        if !self.input_enabled() {
            self.release_control(cx);
            return false;
        }
        if self.remote_input_enabled() && !self.refresh_keyboard_locks(window, cx) {
            return false;
        }
        let (previous, capture) = match &mut self.control {
            KeyboardControl::Pending(capture) => (CaptureStatus::Pending, capture),
            KeyboardControl::Active(capture) => (CaptureStatus::Active, capture),
            KeyboardControl::LocalShortcuts | KeyboardControl::Limited(_) => {
                return ControlWake::for_view(self).is_some();
            }
            _ => return false,
        };
        let status = capture.poll_status();
        if capture.take_release_request() {
            self.release_control(cx);
            return false;
        }
        match (previous, status) {
            (CaptureStatus::Pending, CaptureStatus::Active) if !capture.has_held_keys() => {
                self.control = match std::mem::replace(&mut self.control, KeyboardControl::Released)
                {
                    KeyboardControl::Pending(capture) => KeyboardControl::Active(capture),
                    state => state,
                };
                cx.emit(PaneEvent::Activity);
                cx.notify();
            }
            (_, CaptureStatus::Denied) => {
                self.capture_denied(previous, cx);
                return self.remote_input_enabled() && ControlWake::for_view(self).is_some();
            }
            _ => {}
        }
        true
    }

    fn capture_denied(&mut self, previous: CaptureStatus, cx: &mut Context<Self>) {
        if previous == CaptureStatus::Active {
            self.drop_control();
            self.notice = Some(
                i18n_key::RDP_THE_DESKTOP_RELEASED_KEYBOARD_CONTROL_CLICK_THE_REMOTE_DESKTOP_TO,
            );
        } else {
            // Keep the matching releases for ordinary keys already sent.
            self.control = KeyboardControl::Limited(Message::new(
                i18n_key::RDP_THE_DESKTOP_DID_NOT_GRANT_EXCLUSIVE_KEYBOARD_CONTROL,
            ));
        }
        cx.emit(PaneEvent::Activity);
        cx.notify();
    }

    pub(super) fn control_badge(&self) -> &'static str {
        match self.control {
            KeyboardControl::Suspended if self.resumes_on_left_press() => {
                i18n_key::RDP_KEYBOARD_SUSPENDED
            }
            KeyboardControl::Released | KeyboardControl::Suspended => i18n_key::RDP_KEYBOARD_LOCAL,
            KeyboardControl::LocalShortcuts => i18n_key::RDP_LOCAL_SHORTCUTS,
            KeyboardControl::Active(_) => i18n_key::RDP_KEYBOARD_REMOTE,
            KeyboardControl::Pending(_) | KeyboardControl::Limited(_) => {
                i18n_key::RDP_KEYBOARD_LIMITED
            }
        }
    }

    pub(super) fn control_status(&self) -> (&'static str, u32) {
        match &self.control {
            KeyboardControl::Suspended if self.resumes_on_left_press() => {
                (i18n_key::RDP_RESUME_ON_LEFT_PRESS, ui::colors().muted)
            }
            KeyboardControl::Released | KeyboardControl::Suspended => (
                i18n_key::RDP_CLICK_THE_REMOTE_DESKTOP_TO_TAKE_CONTROL,
                ui::colors().muted,
            ),
            KeyboardControl::Pending(_) => {
                (i18n_key::RDP_SYSTEM_SHORTCUTS_PENDING, ui::colors().warning)
            }
            KeyboardControl::Active(_) => (
                i18n_key::RDP_CONTROLLING_REMOTE_DESKTOP_CTRL_ALT_RELEASES,
                ui::colors().accent,
            ),
            KeyboardControl::LocalShortcuts => (
                i18n_key::RDP_SYSTEM_SHORTCUTS_STAY_LOCAL_CTRL_ALT_RELEASES,
                ui::colors().accent,
            ),
            KeyboardControl::Limited(_) => (
                i18n_key::RDP_SYSTEM_SHORTCUTS_STAY_LOCAL_CTRL_ALT_RELEASES,
                ui::colors().warning,
            ),
        }
    }

    pub(super) fn control_details(&self) -> String {
        match &self.control {
            KeyboardControl::LocalShortcuts=>tr(i18n_key::RDP_SYSTEM_SHORTCUTS_STAY_LOCAL_CTRL_ALT_RELEASES).to_owned(),
            KeyboardControl::Limited(reason) => format!(
                "{}\n{reason}",
                tr(i18n_key::RDP_EXCLUSIVE_KEYBOARD_CONTROL_IS_UNAVAILABLE_ORDINARY_INPUT_GOES_TO_THE)
            ),
            _ => tr(i18n_key::RDP_CONTROL_RELEASE_HELP).to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::input_capture::release_gesture::ReleaseGesture;

    #[gpui::test]
    fn control_hint_distinguishes_takeover_from_a_click_sent_to_the_desktop(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _connection) = super::super::test_support::connected_desktop(app);
        view.update(&mut cx.cx, |view, cx| {
            view.release_control(cx);
            let takeover = view.control_badge();
            view.control = KeyboardControl::LocalShortcuts;
            view.suspend_control(cx);
            assert_ne!(view.control_badge(), takeover);
        });
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn a_returning_desktop_accepts_the_first_drag_but_explicit_release_requires_a_click(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        let center = view.update(&mut cx.cx, |view, _| {
            view.config.session.shortcuts = rustterm::config::RdpShortcuts::Fullscreen;
            view.bounds.unwrap().center()
        });
        let left = gpui::MouseButton::Left;
        let mods = Modifiers::default();
        let pressed = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| {
                view.read(cx)
                    .pressed_buttons
                    .contains(&RdpMouseButton::Left)
            })
        };
        cx.simulate_mouse_down(center, left, mods);
        assert!(!pressed(cx), "first attachment must not click through");
        cx.simulate_mouse_up(center, left, mods);
        for tab_switch in [false, true] {
            assert!(cx.update(|_, cx| view.read(cx).captures_keyboard()));
            if tab_switch {
                view.update(&mut cx.cx, |view, cx| view.set_visible(false, cx));
                view.update(&mut cx.cx, |view, cx| view.set_visible(true, cx));
            } else {
                cx.deactivate_window();
                cx.update(|window, _| window.activate_window());
            }
            cx.run_until_parked();
            assert!(!cx.update(|_, cx| view.read(cx).captures_keyboard()));
            cx.simulate_mouse_down(center, left, mods);
            assert!(pressed(cx), "lost the start of the drag on return");
            let end = center + gpui::point(gpui::px(6.), gpui::px(3.));
            cx.simulate_mouse_move(end, left, mods);
            assert!(pressed(cx));
            cx.simulate_mouse_up(end, left, mods);
            assert!(!pressed(cx));
        }
        cx.simulate_modifiers_change(Modifiers::control());
        cx.simulate_modifiers_change(Modifiers::control() | Modifiers::alt());
        cx.simulate_modifiers_change(Modifiers::default());
        assert!(!cx.update(|_, cx| view.read(cx).captures_keyboard()));
        cx.deactivate_window();
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.simulate_mouse_down(center, left, mods);
        assert!(
            !pressed(cx),
            "a deliberate release must survive focus changes"
        );
        cx.simulate_mouse_up(center, left, mods);
        assert!(cx.update(|_, cx| view.read(cx).remote_input_enabled()));
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn locking_a_background_desktop_clears_permission_to_resume_on_press(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        let center = cx.update(|_, cx| view.read(cx).bounds.unwrap().center());
        cx.simulate_click(center, Modifiers::default());
        view.update(&mut cx.cx, |view, cx| {
            assert!(view.remote_input_enabled());
            view.set_visible(false, cx);
            view.set_locked(true, cx);
            view.set_locked(false, cx);
            view.set_visible(true, cx);
        });
        cx.run_until_parked();
        cx.simulate_mouse_down(center, gpui::MouseButton::Left, Modifiers::default());
        cx.update(|_, cx| {
            assert!(view.read(cx).remote_input_enabled());
            assert!(view.read(cx).pressed_buttons.is_empty());
        });
        cx.simulate_mouse_up(center, gpui::MouseButton::Left, Modifiers::default());
    }

    #[cfg(any(target_os = "linux", windows))]
    #[gpui::test]
    fn desktop_forwards_alt_shift_then_releases_on_a_standalone_ctrl_alt(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        view.update_in(cx, |view, window, cx| {
            view.config.session.shortcuts = rustterm::config::RdpShortcuts::Fullscreen;
            view.request_control(window, cx);
        });
        let alt = Modifiers::alt();
        let ctrl = Modifiers::control();
        cx.simulate_modifiers_change(alt);
        cx.simulate_modifiers_change(alt | Modifiers::shift());
        view.read_with(cx, |view, _| {
            assert!(view.pressed_keys.contains(&0x38));
            assert!(view.pressed_keys.contains(&0x2a));
        });
        cx.simulate_modifiers_change(Modifiers::none());
        view.read_with(cx, |view, _| {
            assert!(view.pressed_keys.is_empty());
            assert!(view.remote_input_enabled());
        });
        for modifiers in [ctrl, ctrl | alt, alt, Modifiers::none()] {
            cx.simulate_modifiers_change(modifiers);
        }
        view.read_with(cx, |view, _| {
            assert!(!view.captures_keyboard());
            assert!(view.pressed_keys.is_empty());
        });
    }

    #[cfg(any(target_os = "linux", windows))]
    #[gpui::test]
    fn late_host_preedit_cannot_take_over_a_focused_desktop(app: &mut gpui::TestAppContext) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        view.update_in(cx, |view, window, cx| {
            view.config.session.shortcuts = rustterm::config::RdpShortcuts::Fullscreen;
            view.request_control(window, cx);
            assert!(view.remote_input_enabled());
            gpui::EntityInputHandler::replace_and_mark_text_in_range(
                view, None, "ni", None, window, cx,
            );
            assert!(!view.input_composing(cx));
        });
    }

    #[cfg(any(target_os = "linux", windows))]
    #[gpui::test]
    fn server_ime_status_survives_release_but_does_not_enable_a_local_field(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        let status = rustrdp::KeyboardIme {
            open: true,
            conversion_mode: 9,
        };
        view.update_in(cx, |view, window, cx| {
            view.config.session.shortcuts = rustterm::config::RdpShortcuts::Fullscreen;
            view.handle_event(RdpEvent::KeyboardIme(status), window, cx);
        });
        for _ in 0..2 {
            view.update_in(cx, |view, window, cx| view.request_control(window, cx));
            cx.run_until_parked();
            view.update_in(cx, |view, window, cx| {
                assert!(view.remote_input_enabled());
                assert_eq!(view.keyboard.remote_ime, Some(status));
                assert_eq!(
                    gpui::EntityInputHandler::accepts_text_input(view, window, cx),
                    cfg!(windows)
                );
                view.release_control(cx);
                assert!(!gpui::EntityInputHandler::accepts_text_input(
                    view, window, cx
                ));
            });
            cx.run_until_parked();
        }
    }

    #[cfg(any(target_os = "linux", windows))]
    #[gpui::test]
    fn desktop_routes_typing_to_the_remote_ime_after_refocus(app: &mut gpui::TestAppContext) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        for _ in 0..2 {
            view.update_in(cx, |view, window, cx| {
                view.focus.focus(window, cx);
                view.config.session.shortcuts = rustterm::config::RdpShortcuts::Fullscreen;
                view.request_control(window, cx);
                assert!(view.remote_input_enabled());
            });
            cx.run_until_parked();
            cx.update(|window, cx| {
                let mut handler =
                    gpui::ElementInputHandler::new(view.read(cx).bounds.unwrap(), view.clone());
                assert!(
                    !gpui::InputHandler::accepts_text_input(&mut handler, window, cx),
                    "GPUI must not enable the host IME over the remote desktop"
                );
            });
            for (key, scan) in [("n", 0x31), ("i", 0x17), ("space", 0x39)] {
                let keystroke = gpui::Keystroke::parse(key).unwrap();
                cx.simulate_event(gpui::KeyDownEvent {
                    keystroke: keystroke.clone(),
                    is_held: false,
                    prefer_character_input: false,
                });
                view.read_with(cx, |view, _| assert!(view.pressed_keys.contains(&scan)));
                cx.simulate_event(gpui::KeyUpEvent { keystroke });
                view.read_with(cx, |view, _| assert!(view.pressed_keys.is_empty()));
            }
            cx.update(|window, cx| window.blur(cx));
            cx.run_until_parked();
            view.read_with(cx, |view, _| assert!(!view.remote_input_enabled()));
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn remote_keyboard_ownership_follows_the_live_desktop(app: &mut gpui::TestAppContext) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.config.session.shortcuts = rustterm::config::RdpShortcuts::Fullscreen;
                view.request_control(window, cx);
                assert!(view.remote_input_enabled());
                assert!(view.keyboard.observer.is_some());
                view.set_visible(false, cx);
                assert!(!view.captures_keyboard());
                assert!(view.keyboard.observer.is_none());
                view.set_visible(true, cx);
                view.request_control(window, cx);
                assert!(view.remote_input_enabled());
                view.disconnect_if_running(cx);
                assert!(!view.captures_keyboard());
                assert!(view.keyboard.observer.is_none());
            });
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn a_desktop_without_an_input_channel_cannot_take_the_host_keyboard(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.sender = None;
                view.request_control(window, cx);
                assert!(!view.captures_keyboard());
                assert!(view.keyboard.observer.is_none());
            });
        });
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn local_shortcuts_keep_ordinary_remote_input_without_an_exclusive_lease(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.config.session.shortcuts = rustterm::config::RdpShortcuts::Fullscreen;
                view.request_control(window, cx);
                assert!(view.remote_input_enabled());
                assert!(!view.has_native_capture());
                assert_eq!(view.control_badge(), i18n_key::RDP_LOCAL_SHORTCUTS);
                view.release_control(cx);
                assert!(!view.remote_input_enabled());
            })
        });
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn denying_system_shortcuts_preserves_ordinary_input_until_key_and_button_up(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        let desktop = view.update(&mut cx.cx, |view, _| {
            view.control = KeyboardControl::Limited(Message::new(
                i18n_key::RDP_THE_DESKTOP_DID_NOT_GRANT_EXCLUSIVE_KEYBOARD_CONTROL,
            ));
            view.bounds.unwrap().center()
        });
        let key = gpui::Keystroke::parse("a").unwrap();
        cx.simulate_mouse_down(desktop, gpui::MouseButton::Left, Modifiers::default());
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: key.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        view.update(&mut cx.cx, |view, cx| {
            assert!(view.pressed_keys.contains(&0x1e));
            assert!(view.pressed_buttons.contains(&RdpMouseButton::Left));
            // Feed the native permission result while ordinary input is live.
            view.capture_denied(CaptureStatus::Pending, cx);
            assert!(view.pressed_keys.contains(&0x1e));
            assert!(view.pressed_buttons.contains(&RdpMouseButton::Left));
            assert!(!view.system_keys_via_gpui());
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke: key });
        cx.simulate_mouse_up(desktop, gpui::MouseButton::Left, Modifiers::default());
        cx.update(|_, cx| {
            let view = view.read(cx);
            assert!(view.pressed_keys.is_empty());
            assert!(view.pressed_buttons.is_empty());
            assert!(view.remote_input_enabled());
        });
    }

    #[test]
    fn windows_logo_interrupts_only_the_current_ctrl_alt_release_gesture() {
        let none = Modifiers::default();
        let ctrl = Modifiers::control();
        let both = ctrl | Modifiers::alt();
        for (logo_at_start, logo_tapped_during, should_release) in [
            (false, false, true),
            (true, false, false),
            (false, true, false),
        ] {
            let mut gesture = ReleaseGesture::default();
            // A previous tap of Win is still pending when a fresh Ctrl press arrives.
            note_native_input(&mut gesture, none, logo_at_start, true);
            assert!(!gesture.modifiers_changed(none, ctrl));
            assert!(!gesture.modifiers_changed(ctrl, both));
            note_native_input(&mut gesture, both, false, logo_tapped_during);
            assert!(!gesture.modifiers_changed(both, ctrl));
            assert_eq!(gesture.modifiers_changed(ctrl, none), should_release);
        }
    }
}
