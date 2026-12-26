//! Suppress IME candidates for the focused password field only.

#[cfg(target_os = "linux")]
use crate::app::input_capture::linux_locks::{Lease, Source};

#[cfg(windows)]
use windows_sys::Win32::{
    Foundation::HWND,
    UI::{
        Input::Ime::{HIMC, ImmAssociateContext, ImmGetContext, ImmReleaseContext},
        WindowsAndMessaging::IsWindow,
    },
};

pub(super) const ENABLED: bool = cfg!(any(windows, target_os = "linux"));

pub(super) struct Guard {
    #[cfg(target_os = "linux")]
    _wayland: Option<WaylandGuard>,
    #[cfg(windows)]
    restore: Option<(HWND, HIMC)>,
}

impl Guard {
    pub(super) fn new(_window: &gpui::Window, _cx: &gpui::App) -> Self {
        Self {
            #[cfg(target_os = "linux")]
            _wayland: Source::password(_window, _cx).map(|lease| WaylandGuard::new(lease, _cx)),
            #[cfg(windows)]
            restore: crate::app::window_controls::native_handle(_window).and_then(Self::detach),
        }
    }

    #[cfg(windows)]
    fn detach(hwnd: HWND) -> Option<(HWND, HIMC)> {
        // SAFETY: GPUI owns this HWND on the current UI thread. Disassociate
        // the context without changing its (possibly thread-shared) open state.
        let previous = unsafe { ImmAssociateContext(hwnd, std::ptr::null_mut()) };
        (!previous.is_null()).then_some((hwnd, previous))
    }
}

#[cfg(target_os = "linux")]
struct WaylandGuard {
    _lease: std::rc::Rc<Lease>,
    _dispatch: gpui::Task<()>,
}

#[cfg(target_os = "linux")]
impl WaylandGuard {
    fn new(lease: Lease, cx: &gpui::App) -> Self {
        let lease = std::rc::Rc::new(lease);
        let weak = std::rc::Rc::downgrade(&lease);
        // GPUI owns the display socket. Drain only our pending events while
        // waiting for text-input enter, without blocking the UI or reading keys.
        let dispatch = cx.spawn(async move |cx| {
            let mut delay = 1;
            while weak
                .upgrade()
                .is_some_and(|lease| lease.waiting_for_password_focus())
            {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(delay))
                    .await;
                delay = (delay * 2).min(50);
            }
        });
        Self {
            _lease: lease,
            _dispatch: dispatch,
        }
    }
}

#[cfg(windows)]
impl Drop for Guard {
    fn drop(&mut self) {
        let Some((hwnd, previous)) = self.restore else {
            return;
        };
        // SAFETY: the field drops on the window's thread. Restore only our
        // own detachment, leaving a newer owner's association intact.
        unsafe {
            if IsWindow(hwnd) == 0 {
                return;
            }
            let current = ImmGetContext(hwnd);
            if current.is_null() {
                ImmAssociateContext(hwnd, previous);
            } else {
                ImmReleaseContext(hwnd, current);
            }
        }
    }
}

#[cfg(all(windows, test))]
#[test]
fn password_focus_detaches_and_restores_only_the_original_window_context() {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::UI::{
        Input::Ime::{ImmCreateContext, ImmDestroyContext},
        WindowsAndMessaging::{CreateWindowExW, DestroyWindow},
    };

    // SAFETY: this hidden window and private context are created, used and
    // disposed of on this thread. No user's keyboard layout is changed.
    unsafe {
        let hwnd = CreateWindowExW(
            0,
            windows_sys::w!("STATIC"),
            null(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            null_mut(),
            null(),
        );
        assert!(!hwnd.is_null());
        let private = ImmCreateContext();
        if private.is_null() {
            // Windows installations without IME support have no context.
            DestroyWindow(hwnd);
            return;
        }
        let original = ImmAssociateContext(hwnd, private);
        let guard = Guard {
            restore: Guard::detach(hwnd),
        };
        assert!(ImmGetContext(hwnd).is_null());
        drop(guard);
        let restored = ImmGetContext(hwnd);
        assert_eq!(restored, private);
        ImmReleaseContext(hwnd, restored);
        ImmAssociateContext(hwnd, original);
        ImmDestroyContext(private);
        DestroyWindow(hwnd);
    }
}
