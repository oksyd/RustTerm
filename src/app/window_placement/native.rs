use rustterm::config::WindowPlacement;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, RECT},
    Graphics::Gdi::{
        DISPLAY_DEVICEW, EnumDisplayDevicesW, EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR,
        MONITOR_DEFAULTTONEAREST, MONITORINFOEXW, MonitorFromWindow,
    },
    UI::{
        HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI},
        WindowsAndMessaging::{
            EDD_GET_DEVICE_INTERFACE_NAME, GetWindowPlacement, IsIconic, SW_SHOWMAXIMIZED,
            SW_SHOWNORMAL, SetWindowPlacement, WINDOWPLACEMENT,
        },
    },
};

fn monitor_info(monitor: HMONITOR) -> Option<MONITORINFOEXW> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: the common first field points to an initialized, correctly sized MONITORINFOEXW.
    (unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) } != 0).then_some(info)
}

fn device_name(adapter: &[u16; 32]) -> String {
    let mut device = DISPLAY_DEVICEW {
        cb: size_of::<DISPLAY_DEVICEW>() as u32,
        ..Default::default()
    };
    // SAFETY: adapter comes from MONITORINFOEXW and is nul terminated. The OS fills device.
    let found = unsafe {
        EnumDisplayDevicesW(
            adapter.as_ptr(),
            0,
            &mut device,
            EDD_GET_DEVICE_INTERFACE_NAME,
        )
    };
    let name: &[u16] = if found != 0 && device.DeviceID[0] != 0 {
        &device.DeviceID
    } else {
        adapter
    };
    let len = name.iter().position(|n| *n == 0).unwrap_or(name.len());
    String::from_utf16_lossy(&name[..len])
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

unsafe extern "system" fn collect_monitor(
    monitor: HMONITOR,
    _: HDC,
    _: *mut RECT,
    data: LPARAM,
) -> i32 {
    // SAFETY: EnumDisplayMonitors invokes this callback synchronously with the live vector below.
    unsafe { &mut *(data as *mut Vec<HMONITOR>) }.push(monitor);
    1
}

pub(super) fn restore(hwnd: HWND, saved: &WindowPlacement) -> bool {
    let mut monitors: Vec<HMONITOR> = Vec::new();
    // SAFETY: the callback only appends monitor handles during this synchronous enumeration.
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(collect_monitor),
            (&raw mut monitors) as LPARAM,
        )
    };
    let preferred = monitors.into_iter().find_map(|monitor| {
        let info = monitor_info(monitor)?;
        (device_name(&info.szDevice) == saved.display).then_some((monitor, info))
    });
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
