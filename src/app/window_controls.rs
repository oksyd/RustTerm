//! Native window handles and platform-specific caption operations.
use gpui::Window;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) use windows::{native_handle, start_resize};

#[cfg(target_os = "linux")]
pub(super) fn x11_handle(window: &Window) -> Option<u32> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Xcb(handle) => Some(handle.window.get()),
        RawWindowHandle::Xlib(handle) => u32::try_from(handle.window).ok(),
        _ => None,
    }
}

/// A fullscreen window must first leave fullscreen through GPUI, which owns
/// its saved styles and bounds. Maximizing/restoring is a separate operation.
pub fn toggle_size(window: &Window) -> bool {
    if window.is_fullscreen() {
        window.toggle_fullscreen();
        return true;
    }
    #[cfg(windows)]
    {
        windows::toggle_maximize(window)
    }
    #[cfg(not(windows))]
    {
        window.zoom_window();
        true
    }
}

pub fn start_move(window: &Window) -> bool {
    if window.is_fullscreen() {
        return true;
    }
    #[cfg(windows)]
    {
        windows::start_move(window)
    }
    #[cfg(not(windows))]
    {
        window.start_window_move();
        true
    }
}
