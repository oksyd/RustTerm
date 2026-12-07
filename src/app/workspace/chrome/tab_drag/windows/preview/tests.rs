use super::*;
use windows_sys::Win32::{
    Foundation::RECT,
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint},
    UI::{
        Input::KeyboardAndMouse::GetActiveWindow,
        WindowsAndMessaging::{
            GWL_EXSTYLE, GetWindowLongW, GetWindowRect, IsWindow, IsWindowVisible, WindowFromPoint,
        },
    },
};

#[test]
fn native_tab_preview_follows_the_pointer_without_stealing_focus_or_drops() {
    let image = PreviewImage {
        width: 40,
        height: 24,
        pixels: vec![255; 40 * 24 * 4],
    };
    // SAFETY: thread-local query without arguments.
    let active = unsafe { GetActiveWindow() };
    let preview = Preview::at(&image, 1., POINT { x: 16, y: 20 }).unwrap();
    let hwnd = preview.hwnd;
    // Two desktop positions are independent of the bounds of any GPUI window.
    for pointer in [POINT { x: 16, y: 20 }, POINT { x: 142, y: 83 }] {
        preview.move_to(pointer);
        let mut bounds = RECT::default();
        // SAFETY: the preview owns a live HWND, and `bounds` is writable.
        unsafe {
            assert_ne!(IsWindowVisible(hwnd), 0);
            assert_ne!(GetWindowRect(hwnd, &mut bounds), 0);
            assert_eq!(bounds.left, pointer.x + 12);
            assert_eq!(bounds.top, pointer.y + 12);
            assert_eq!(bounds.right - bounds.left, image.width as i32);
            assert_eq!(bounds.bottom - bounds.top, image.height as i32);
            assert_ne!(
                GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT,
                0
            );
            assert_ne!(
                WindowFromPoint(POINT {
                    x: bounds.left + 1,
                    y: bounds.top + 1
                }),
                hwnd
            );
            assert_eq!(GetActiveWindow(), active);
        }
    }
    // The edge of the actual monitor (which may have negative desktop coordinates)
    // must leave room for the whole label and the pointer's drop target.
    let mut monitor = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: GetMonitorInfoW fills a correctly sized local structure.
    assert_ne!(
        unsafe {
            GetMonitorInfoW(
                MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTONEAREST),
                &mut monitor,
            )
        },
        0
    );
    let corner = POINT {
        x: monitor.rcMonitor.right - 1,
        y: monitor.rcMonitor.bottom - 1,
    };
    preview.move_to(corner);
    let mut bounds = RECT::default();
    // SAFETY: the preview and the destination rectangle are valid.
    assert_ne!(unsafe { GetWindowRect(hwnd, &mut bounds) }, 0);
    assert_eq!(bounds.right, corner.x - 12);
    assert_eq!(bounds.bottom, corner.y - 12);
    drop(preview);
    // SAFETY: IsWindow accepts a previously destroyed handle.
    assert_eq!(unsafe { IsWindow(hwnd) }, 0);
}
