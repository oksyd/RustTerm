use super::*;
mod preview;
pub(super) use preview::Preview;
use windows_sys::Win32::{
    Foundation::POINT,
    Graphics::Gdi::ScreenToClient,
    UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, GetCursorPos, WindowFromPoint},
};

pub(super) fn handle(_window: &Window) -> usize {
    #[cfg(not(test))]
    {
        crate::app::window_controls::native_handle(_window).unwrap_or_default() as usize
    }
    #[cfg(test)]
    {
        0
    } // GPUI test windows have no HWND.
}

pub(super) fn target(
    strips: &HashMap<WindowId, Strip>,
) -> Option<Option<(WindowId, Point<Pixels>)>> {
    if strips.values().all(|strip| strip.native == 0) {
        return None;
    }
    let mut cursor = POINT::default();
    // SAFETY: USER32 finds the window physically under the cursor even while
    // GPUI holds capture on the source HWND. No window ownership is taken.
    unsafe {
        if GetCursorPos(&mut cursor) == 0 {
            return Some(None);
        }
        let hwnd = GetAncestor(WindowFromPoint(cursor), GA_ROOT);
        let Some(strip) = strips
            .values()
            .find(|s| !hwnd.is_null() && s.native == hwnd as usize)
        else {
            return Some(None);
        };
        if ScreenToClient(hwnd, &mut cursor) == 0 {
            return Some(None);
        }
        Some(Some((
            strip.handle.window_id(),
            point(
                px(cursor.x as f32 / strip.scale),
                px(cursor.y as f32 / strip.scale),
            ),
        )))
    }
}
