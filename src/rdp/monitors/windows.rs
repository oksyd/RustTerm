use super::Display;
use windows_sys::Win32::{
    Foundation::{LPARAM, RECT},
    Graphics::Gdi::{
        DEVMODEW, DISPLAY_DEVICEW, DM_DISPLAYORIENTATION, ENUM_CURRENT_SETTINGS,
        EnumDisplayDevicesW, EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW, HDC,
        HMONITOR, MONITORINFOEXW,
    },
    UI::{
        HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
        WindowsAndMessaging::{EDD_GET_DEVICE_INTERFACE_NAME, MONITORINFOF_PRIMARY},
    },
};
fn monitor_info(monitor: HMONITOR) -> Option<MONITORINFOEXW> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: the common first field points to an initialized, correctly sized MONITORINFOEXW.
    (unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) } != 0).then_some(info)
}

pub fn device_name(adapter: &[u16; 32]) -> String {
    let mut device = DISPLAY_DEVICEW {
        cb: size_of::<DISPLAY_DEVICEW>() as u32,
        ..Default::default()
    };
    if !adapter.contains(&0) {
        return String::from_utf16_lossy(adapter);
    }
    // SAFETY: the input is terminated within its buffer; the OS fills device.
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

pub fn enumerate() -> Vec<(HMONITOR, MONITORINFOEXW)> {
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
    monitors
        .into_iter()
        .filter_map(|handle| Some((handle, monitor_info(handle)?)))
        .collect()
}

pub fn attached() -> Vec<Display> {
    enumerate()
        .into_iter()
        .map(|(monitor, info)| {
            let rect = info.monitorInfo.rcMonitor;
            let mut dpi = 96;
            let mut dpi_y = 96;
            let scale =
                if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y) }
                    >= 0
                {
                    (dpi * 100).div_ceil(96).clamp(100, 500)
                } else {
                    100
                };
            let name = String::from_utf16_lossy(
                &info.szDevice[..info
                    .szDevice
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(info.szDevice.len())],
            );
            let mut mode = DEVMODEW {
                dmSize: size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            let orientation = if unsafe {
                EnumDisplaySettingsW(info.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode)
            } != 0
                && mode.dmFields & DM_DISPLAYORIENTATION != 0
            {
                // DEVMODE reports rotation counterclockwise, MS-RDPEDISP clockwise.
                let turns = unsafe { mode.Anonymous1.Anonymous2.dmDisplayOrientation };
                ((4 - turns.min(3)) % 4 * 90) as u16
            } else {
                0
            };
            Display {
                id: device_name(&info.szDevice),
                name: name.trim_start_matches(r"\\.\").to_owned(),
                bounds: [rect.left, rect.top, rect.right, rect.bottom],
                scale,
                orientation,
                primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            }
        })
        .collect()
}
