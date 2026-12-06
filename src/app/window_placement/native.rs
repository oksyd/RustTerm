use rustterm::{
    config::WindowPlacement,
    rdp::monitors::windows::{device_name, enumerate},
};
use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    Graphics::Gdi::{
        GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFOEXW, MonitorFromWindow,
    },
    UI::{
        HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI},
        WindowsAndMessaging::{
            GetWindowPlacement, IsIconic, SW_SHOWMAXIMIZED, SW_SHOWNORMAL, SetWindowPlacement,
            WINDOWPLACEMENT,
        },
    },
};

fn monitor_info(monitor: HMONITOR) -> Option<MONITORINFOEXW> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: the common first field points to an initialized, correctly sized MONITORINFOEXW.
    (unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) } != 0).then_some(info)
}

fn placement(hwnd: HWND) -> Option<WINDOWPLACEMENT> {
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    // SAFETY: hwnd belongs to the UI thread and placement is a writable structure of the specified size.
    (unsafe { GetWindowPlacement(hwnd, &mut placement) } != 0).then_some(placement)
}

pub(super) struct Snapshot {
    adapter: [u16; 32],
    dpi: u32,
    offset: [i32; 2],
    size: [i32; 2],
    maximized: bool,
}

impl Snapshot {
    pub(super) fn saved(&self) -> WindowPlacement {
        WindowPlacement {
            display: device_name(&self.adapter),
            dpi: self.dpi,
            offset: self.offset,
            size: self.size,
            maximized: self.maximized,
        }
    }
}

pub(super) fn snapshot(hwnd: HWND) -> Option<Snapshot> {
    // SAFETY: all queries use the live main window, without retaining the handle.
    let (minimized, dpi, monitor) = unsafe {
        (
            IsIconic(hwnd) != 0,
            GetDpiForWindow(hwnd),
            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
        )
    };
    if minimized || dpi == 0 {
        return None;
    }
    let info = monitor_info(monitor)?;
    let placement = placement(hwnd)?;
    let normal = placement.rcNormalPosition;
    let origin = info.monitorInfo.rcMonitor;
    // WINDOWPLACEMENT uses workspace coordinates, already adjusted for taskbars.
    // Subtract the monitor origin to retain an offset relative to its work area.
    Some(Snapshot {
        adapter: info.szDevice,
        dpi,
        offset: [normal.left - origin.left, normal.top - origin.top],
        size: [normal.right - normal.left, normal.bottom - normal.top],
        maximized: placement.showCmd == SW_SHOWMAXIMIZED as u32,
    })
}

pub(super) fn restore(hwnd: HWND, saved: &WindowPlacement) -> bool {
    let preferred = enumerate()
        .into_iter()
        .find(|(_, info)| device_name(&info.szDevice) == saved.display);
    let display_found = preferred.is_some();
    let Some((monitor, info)) = preferred.or_else(|| {
        // SAFETY: the new window supplies the fallback monitor when the original display is gone.
        let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        Some((monitor, monitor_info(monitor)?))
    }) else {
        return false;
    };
    let work = info.monitorInfo.rcWork;
    let origin = info.monitorInfo.rcMonitor;
    let (mut dpi, mut dpi_y) = (0, 0);
    // SAFETY: monitor is connected and both out parameters are valid.
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y) } < 0 {
        return false;
    }
    let Some([x, y, width, height]) = saved.fit(
        display_found,
        dpi,
        [work.right - work.left, work.bottom - work.top],
    ) else {
        return false;
    };
    let Some(mut next) = placement(hwnd) else {
        return false;
    };
    next.flags = 0;
    next.showCmd = if saved.maximized {
        SW_SHOWMAXIMIZED
    } else {
        SW_SHOWNORMAL
    } as u32;
    let (left, top) = (origin.left + x, origin.top + y);
    next.rcNormalPosition = RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    };
    // SAFETY: hwnd and its target placement remain valid for the duration of the call.
    unsafe { SetWindowPlacement(hwnd, &next) != 0 }
}

pub(super) fn screen_bounds(hwnd: HWND) -> Option<[i32; 4]> {
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let rect = monitor_info(monitor)?.monitorInfo.rcMonitor;
    Some([rect.left, rect.top, rect.right, rect.bottom])
}

/// GPUI owns fullscreen styles and the windowed restore rectangle. Only adjust
/// the borderless window after GPUI has completed that transition.
pub(super) fn fullscreen_bounds(hwnd: HWND, bounds: [i32; 4]) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
    };
    let [l, t, r, b] = bounds;
    let position = || unsafe {
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            l,
            t,
            r - l,
            b - t,
            SWP_NOZORDER | SWP_NOACTIVATE,
        ) != 0
    };
    let at_target = || {
        let mut rect = RECT::default();
        (unsafe { GetWindowRect(hwnd, &mut rect) != 0 })
            && [rect.left, rect.top, rect.right, rect.bottom] == bounds
    };
    if !position() {
        return false;
    }
    // Moving onto a display at another DPI can synchronously apply its
    // DPI-suggested rectangle. The window now has the new DPI, so settle once.
    at_target() || (position() && at_target())
}

pub(super) fn fullscreen_region(
    hwnd: HWND,
    layout: Option<&rustterm::rdp::monitors::PhysicalLayout>,
) -> bool {
    use windows_sys::Win32::Graphics::Gdi::{
        CombineRgn, CreateRectRgn, DeleteObject, RGN_ERROR, RGN_OR, SetWindowRgn,
    };
    let Some(layout) = layout else {
        return unsafe { SetWindowRgn(hwnd, std::ptr::null_mut(), 1) != 0 };
    };
    // A rectangular bounding window alone could cover an unselected display
    // inside a staggered/L-shaped selection. Only selected screen pixels belong to RDP.
    let region = unsafe { CreateRectRgn(0, 0, 0, 0) };
    if region.is_null() {
        return false;
    }
    let built = layout.client_rects().all(|[l, t, r, b]| {
        let part = unsafe { CreateRectRgn(l, t, r, b) };
        if part.is_null() {
            return false;
        }
        let ok = unsafe { CombineRgn(region, region, part, RGN_OR) != RGN_ERROR };
        unsafe { DeleteObject(part) };
        ok
    });
    if built && unsafe { SetWindowRgn(hwnd, region, 1) != 0 } {
        true // Windows owns the region after a successful transfer.
    } else {
        unsafe { DeleteObject(region) };
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, IsZoomed, SW_MINIMIZE, SW_RESTORE, ShowWindow,
        WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    };

    struct TestWindow(HWND);

    impl Drop for TestWindow {
        fn drop(&mut self) {
            unsafe { DestroyWindow(self.0) };
        }
    }

    #[test]
    fn fullscreen_spans_selected_monitor_pixels_and_leaves_the_gap_for_other_windows() {
        use rustterm::rdp::monitors::{Display, PhysicalLayout};
        use windows_sys::Win32::Graphics::Gdi::{
            CreateRectRgn, DeleteObject, GetWindowRgn, PtInRegion, RGN_ERROR,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowRect, WS_POPUP};
        let display = |name: &str, bounds, primary| Display {
            id: name.into(),
            name: name.into(),
            bounds,
            primary,
            orientation: 0,
            scale: 100,
        };
        let layout = PhysicalLayout::resolve(
            &[
                display("left", [0, 200, 200, 400], false),
                display("right", [200, 0, 400, 400], true),
            ],
            &[],
        )
        .unwrap();
        let window = TestWindow(unsafe {
            CreateWindowExW(
                0,
                windows_sys::w!("STATIC"),
                windows_sys::w!(""),
                WS_POPUP,
                30,
                30,
                230,
                220,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        });
        assert!(!window.0.is_null());
        assert!(fullscreen_region(window.0, Some(&layout)));
        assert!(fullscreen_bounds(window.0, layout.bounds()));
        let mut bounds = RECT::default();
        assert_ne!(unsafe { GetWindowRect(window.0, &mut bounds) }, 0);
        assert_eq!(
            [bounds.left, bounds.top, bounds.right, bounds.bottom],
            layout.bounds()
        );
        let shape = unsafe { CreateRectRgn(0, 0, 0, 0) };
        assert!(!shape.is_null());
        assert_ne!(unsafe { GetWindowRgn(window.0, shape) }, RGN_ERROR);
        assert_ne!(unsafe { PtInRegion(shape, 40, 240) }, 0);
        assert_ne!(unsafe { PtInRegion(shape, 240, 40) }, 0);
        assert_eq!(unsafe { PtInRegion(shape, 40, 40) }, 0);
        assert!(fullscreen_region(window.0, None));
        assert_eq!(unsafe { GetWindowRgn(window.0, shape) }, RGN_ERROR);
        unsafe { DeleteObject(shape) };
    }

    #[test]
    fn maximized_window_restores_its_normal_rectangle_and_ignores_minimize() {
        // Use a real top-level window so the OS owns its restore rectangle.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                windows_sys::w!("STATIC"),
                windows_sys::w!(""),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                51,
                62,
                420,
                300,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null());
        let window = TestWindow(hwnd);
        let normal = snapshot(window.0).unwrap().saved();
        assert!(!normal.maximized);
        let maximized = WindowPlacement {
            maximized: true,
            ..normal.clone()
        };
        assert!(restore(window.0, &maximized));
        assert_ne!(unsafe { IsZoomed(window.0) }, 0);
        assert_eq!(snapshot(window.0).unwrap().saved(), maximized);
        unsafe { ShowWindow(window.0, SW_MINIMIZE) };
        assert!(snapshot(window.0).is_none());
        unsafe { ShowWindow(window.0, SW_RESTORE) };
        assert!(restore(window.0, &normal));
        assert_eq!(snapshot(window.0).unwrap().saved(), normal);
    }
}
