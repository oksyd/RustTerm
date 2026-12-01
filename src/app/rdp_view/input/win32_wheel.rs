//! GPUI scales Win32 wheel messages by local scroll preferences and maps
//! Shift+wheel onto the horizontal axis. RDP needs the original rotation.
use std::cell::Cell;

thread_local! {
    static WHEEL: Cell<Option<(usize, bool, i16)>> = const { Cell::new(None) };
}

pub(super) fn deltas(
    window: Option<usize>,
    lines: gpui::Point<f32>,
    scroll_amount: impl Fn(bool) -> u32,
) -> [(bool, i16); 2] {
    if let Some((source, horizontal, delta)) = WHEEL.get()
        && Some(source) == window
    {
        return if horizontal {
            [(false, 0), (true, delta)]
        } else {
            [(false, delta), (true, 0)]
        };
    }
    // With only a GPUI line distance (e.g. a synthetic event), undo the
    // local scroll multiplier. WHEEL_PAGESCROLL is UINT_MAX.
    let rotation = |distance: f32, horizontal| {
        if distance == 0. {
            return 0;
        }
        match scroll_amount(horizontal) {
            0 => 0,
            amount => (distance / amount as f32 * 120.).round() as i16,
        }
    };
    [
        (false, rotation(lines.y, false)),
        (true, rotation(-lines.x, true)),
    ]
}

pub(super) fn dispatch<T>(
    window: usize,
    horizontal: bool,
    wparam: usize,
    next: impl FnOnce() -> T,
) -> T {
    let previous = WHEEL.replace(Some((window, horizontal, (wparam >> 16) as i16)));
    let result = next();
    WHEEL.set(previous);
    result
}

#[cfg(windows)]
mod native {
    use gpui::Window;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        UI::{
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                SPI_GETWHEELSCROLLCHARS, SPI_GETWHEELSCROLLLINES, SystemParametersInfoW,
                WM_MOUSEHWHEEL, WM_MOUSEWHEEL, WM_NCDESTROY,
            },
        },
    };

    pub(in crate::app::rdp_view::input) fn hwnd(window: &Window) -> Option<usize> {
        match HasWindowHandle::window_handle(window).ok()?.as_raw() {
            RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as usize),
            _ => None,
        }
    }

    pub(in crate::app::rdp_view) fn install(window: &Window) {
        if let Some(window) = hwnd(window) {
            // SAFETY: GPUI owns this live HWND on the UI thread.
            unsafe { install_on_window(window as HWND) };
        }
    }

    unsafe fn install_on_window(window: HWND) {
        // The (callback, id) pair is unique per HWND. Opening more RDP tabs
        // on this window updates the same stateless subclass registration.
        unsafe { SetWindowSubclass(window, Some(wheel_message), 0, 0) };
    }

    unsafe extern "system" fn wheel_message(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        id: usize,
        _data: usize,
    ) -> LRESULT {
        let next = || unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
        match message {
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                super::dispatch(hwnd as usize, message == WM_MOUSEHWHEEL, wparam, next)
            }
            WM_NCDESTROY => {
                unsafe { RemoveWindowSubclass(hwnd, Some(wheel_message), id) };
                next()
            }
            _ => next(),
        }
    }

    pub(in crate::app::rdp_view::input) fn scroll_amount(horizontal: bool) -> u32 {
        let setting = if horizontal {
            SPI_GETWHEELSCROLLCHARS
        } else {
            SPI_GETWHEELSCROLLLINES
        };
        let mut amount = 3u32;
        // SAFETY: both SPI_GET actions write one UINT to the supplied pointer.
        unsafe { SystemParametersInfoW(setting, 0, (&raw mut amount).cast(), 0) };
        amount
    }

    #[cfg(test)]
    #[test]
    fn windows_wheel_subclass_preserves_message_axis_and_signed_rotation() {
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, SendMessageW,
        };

        unsafe extern "system" fn receive(
            hwnd: HWND,
            message: u32,
            wparam: WPARAM,
            lparam: LPARAM,
            _: usize,
            _: usize,
        ) -> LRESULT {
            if matches!(message, WM_MOUSEWHEEL | WM_MOUSEHWHEEL) {
                // Model GPUI delivering a horizontal line event for Shift+wheel.
                let [(_, vertical), (_, horizontal)] =
                    super::deltas(Some(hwnd as usize), gpui::point(3., 0.), |_| 3);
                return (u32::from(vertical as u16) | u32::from(horizontal as u16) << 16)
                    as LRESULT;
            }
            unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
        }

        // A private message-only window exercises actual Win32 dispatch without a desktop.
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
                HWND_MESSAGE,
                null_mut(),
                null_mut(),
                null(),
            );
            assert!(!hwnd.is_null());
            assert_ne!(SetWindowSubclass(hwnd, Some(receive), 0, 0), 0);
            install_on_window(hwnd);
            install_on_window(hwnd);
            for (message, delta, shift) in [(WM_MOUSEWHEEL, -30i16, 0), (WM_MOUSEHWHEEL, 120, 16)] {
                let wparam = (usize::from(delta as u16) << 16) | 4; // MK_SHIFT
                assert_eq!(
                    SendMessageW(hwnd, message, wparam, 0) as u32,
                    u32::from(delta as u16) << shift
                );
            }
            assert_ne!(DestroyWindow(hwnd), 0);
        }
    }
}

#[cfg(windows)]
pub(in crate::app::rdp_view) use native::install;
#[cfg(windows)]
pub(super) use native::{hwnd, scroll_amount};
