//! An explicit per-desktop pointer lock. Only native relative samples enter
//! the protocol. GPUI coordinates are never subtracted or recentred.
use super::*;
use rustrdp::RelativeMouse;
use std::time::Duration;

#[cfg(target_os = "linux")]
mod wayland;
#[cfg(windows)]
mod windows;
#[cfg(target_os = "linux")]
mod x11;

#[derive(Default)]
pub(super) struct RelativeInput {
    pub(super) supported: bool,
    pub(super) enabled: bool,
    capture: Option<Capture>,
    task: Option<Task<()>>,
}

enum Capture {
    #[cfg(all(test, target_os = "linux"))]
    Test(Vec<RelativeMouse>),
    #[cfg(target_os = "linux")]
    Wayland(wayland::Lock),
    #[cfg(target_os = "linux")]
    X11(x11::Lock),
    #[cfg(windows)]
    Windows(windows::Lock),
}

impl Capture {
    fn start(window: &Window, cx: &App) -> Option<Self> {
        if cx.is_test() {
            // A GPUI test window has no native handle or compositor connection.
            return None;
        }
        #[cfg(target_os = "linux")]
        match gpui::guess_compositor() {
            "Wayland" => wayland::Lock::new(window).map(Self::Wayland),
            "X11" => x11::Lock::new(window).map(Self::X11),
            _ => None,
        }
        #[cfg(windows)]
        return windows::Lock::new(window).map(Self::Windows);
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            let _ = window;
            None
        }
    }

    fn poll(&mut self) -> Option<Vec<RelativeMouse>> {
        match self {
            #[cfg(all(test, target_os = "linux"))]
            Self::Test(events) => Some(std::mem::take(events)),
            #[cfg(target_os = "linux")]
            Self::Wayland(lock) => lock.poll(),
            #[cfg(target_os = "linux")]
            Self::X11(lock) => lock.poll(),
            #[cfg(windows)]
            Self::Windows(lock) => lock.poll(),
            #[cfg(not(any(windows, target_os = "linux")))]
            _ => None,
        }
    }
}

impl RelativeInput {
    pub(super) fn captured(&self) -> bool {
        self.capture.is_some()
    }

    pub(super) fn release(&mut self) {
        self.task = None;
        self.capture = None;
    }
}

impl RdpView {
    pub(super) fn lock_pointer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.relative.enabled
            || self.relative.captured()
            || !self.captures_keyboard()
            || !self.input_enabled()
            || !window.is_window_active()
            || !self.focus.is_focused(window)
        {
            return;
        }
        let Some(lock) = Capture::start(window, cx) else {
            self.fail_pointer_lock(cx);
            return;
        };
        if self.notice == Some(i18n_key::RDP_RELATIVE_MOUSE_FAILED) {
            self.notice = None;
        }
        self.cursor.suspend_native();
        self.relative.capture = Some(lock);
        self.relative.task = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(4))
                    .await;
                let keep = cx.update(|window, cx| {
                    this.update(cx, |view, cx| {
                        if !window.is_window_active()
                            || !view.focus.is_focused(window)
                            || !view.input_enabled()
                            || !view.captures_keyboard()
                        {
                            view.release_control(cx);
                            return false;
                        }
                        view.drain_relative(cx)
                    })
                });
                if !matches!(keep, Ok(Ok(true))) {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn fail_pointer_lock(&mut self, cx: &mut Context<Self>) {
        self.release_control(cx);
        self.relative.enabled = false;
        self.notice = Some(i18n_key::RDP_RELATIVE_MOUSE_FAILED);
        cx.notify();
    }

    pub(super) fn drain_relative(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(capture) = self.relative.capture.as_mut() else {
            return false;
        };
        let Some(events) = capture.poll() else {
            self.fail_pointer_lock(cx);
            return false;
        };
        if self.remote_input_enabled() {
            for event in events {
                // X11's pointer grab supplies its own buttons. Wayland and
                // Windows continue using the normal GPUI button/wheel path.
                match event {
                    RelativeMouse::Button { button, pressed } => {
                        self.track_pointer_button(button, pressed, self.physical_modifiers);
                    }
                    RelativeMouse::Wheel { .. } => self.track_wheel(self.physical_modifiers),
                    _ => {}
                }
                if !self.send(RdpCommand::RelativeMouse(event), cx) {
                    self.release_control(cx);
                    return false;
                }
            }
        }
        true
    }
}

#[derive(Default)]
struct Motion {
    remainder: (f64, f64),
    events: Vec<RelativeMouse>,
    overflow: bool,
}

impl Motion {
    fn push(&mut self, dx: f64, dy: f64) {
        let (x, y) = (dx + self.remainder.0, dy + self.remainder.1);
        self.remainder = (x.fract(), y.fract());
        let (mut x, mut y) = (x as i32, y as i32);
        while x != 0 || y != 0 {
            if self.events.len() >= 256 {
                self.overflow = true;
                return;
            }
            let dx = x.clamp(i16::MIN.into(), i16::MAX.into()) as i16;
            let dy = y.clamp(i16::MIN.into(), i16::MAX.into()) as i16;
            self.events.push(RelativeMouse::Move { dx, dy });
            x -= i32::from(dx);
            y -= i32::from(dy);
        }
    }

    fn take(&mut self) -> Option<Vec<RelativeMouse>> {
        (!self.overflow).then(|| std::mem::take(&mut self.events))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn x11_relative_click_and_scroll_leave_the_next_ctrl_alt_ready(app: &mut gpui::TestAppContext) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        let left = |pressed| RelativeMouse::Button {
            button: RdpMouseButton::Left,
            pressed,
        };
        let wheel = RelativeMouse::Wheel {
            horizontal: false,
            delta: 120,
        };
        let input = |cx: &mut gpui::VisualTestContext, events| {
            view.update(&mut cx.cx, |view, cx| {
                view.relative.capture = Some(Capture::Test(events));
                assert!(view.drain_relative(cx));
            });
        };
        let ctrl = Modifiers::control();
        let both = ctrl | Modifiers::alt();
        for events in [vec![wheel], vec![left(true), left(false)]] {
            view.update(&mut cx.cx, |view, _| {
                view.control = control::KeyboardControl::LocalShortcuts;
                view.relative.enabled = true;
            });
            // Dragging across Ctrl+Alt, or scrolling during it, cancels that chord.
            let (before, during) = events.split_at(events.len() - 1);
            input(cx, before.to_vec());
            cx.simulate_modifiers_change(ctrl);
            cx.simulate_modifiers_change(both);
            input(cx, during.to_vec());
            cx.simulate_modifiers_change(Modifiers::none());
            view.read_with(cx, |view, _| assert!(view.captures_keyboard()));

            input(cx, events);
            for modifiers in [ctrl, both, Modifiers::none()] {
                cx.simulate_modifiers_change(modifiers);
            }
            view.read_with(cx, |view, _| {
                assert!(!view.captures_keyboard());
                assert!(!view.relative.captured());
            });
        }
    }

    #[test]
    fn relative_mouse_preserves_fractional_samples_sign_and_large_displacements() {
        let mut motion = Motion::default();
        motion.push(-0.75, 0.25);
        assert!(motion.take().unwrap().is_empty());
        motion.push(-0.25, 0.75);
        motion.push(-32769., 32768.);
        assert_eq!(
            motion.take().unwrap(),
            [
                RelativeMouse::Move { dx: -1, dy: 1 },
                RelativeMouse::Move {
                    dx: -32768,
                    dy: 32767
                },
                RelativeMouse::Move { dx: -1, dy: 1 },
            ]
        );
        motion.push(f64::MAX, 0.);
        assert!(motion.take().is_none());
    }
}
