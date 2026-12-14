//! Associate the main Windows window with the configuration directory it owns.
use sha2::{Digest, Sha256};
use std::{
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM},
    UI::{
        Input::KeyboardAndMouse::IsWindowEnabled,
        WindowsAndMessaging::{
            EnumWindows, GetLastActivePopup, GetPropW, IsIconic, IsWindowVisible, RemovePropW,
            SW_RESTORE, SetForegroundWindow, SetPropW, ShowWindowAsync,
        },
    },
};

fn property(directory: &Path) -> Option<Vec<u16>> {
    let directory = directory.canonicalize().ok()?;
    let mut digest = Sha256::new();
    for unit in directory.as_os_str().encode_wide() {
        digest.update(unit.to_le_bytes());
    }
    let digest = digest.finalize();
    Some(
        format!("RustTerm.Workspace.{}\0", hex::encode(digest))
            .encode_utf16()
            .collect(),
    )
}

pub(super) struct Registration {
    window: HWND,
    property: Vec<u16>,
}

impl Registration {
    pub(super) fn new(window: HWND, directory: &Path) -> Option<Self> {
        let property = property(directory)?;
        // SAFETY: the owning UI thread supplies its live HWND; Windows copies the property name.
        (unsafe { SetPropW(window, property.as_ptr(), window) } != 0)
            .then(|| Self { window, property })
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: the workspace removes its registration before closing the native window.
        unsafe { RemovePropW(self.window, self.property.as_ptr()) };
    }
}

fn find(property: &[u16]) -> Option<HWND> {
    struct Search<'a> {
        property: &'a [u16],
        found: HWND,
    }

    unsafe extern "system" fn visit(hwnd: HWND, parameter: LPARAM) -> i32 {
        // SAFETY: EnumWindows calls synchronously with our live, exclusive Search pointer.
        let search = unsafe { &mut *(parameter as *mut Search<'_>) };
        if unsafe { GetPropW(hwnd, search.property.as_ptr()) } == hwnd {
            search.found = hwnd;
            return 0;
        }
        1
    }

    let mut search = Search {
        property,
        found: ptr::null_mut(),
    };
    unsafe { EnumWindows(Some(visit), (&raw mut search) as LPARAM) };
    (!search.found.is_null()).then_some(search.found)
}

pub(super) fn activate(directory: &Path) -> bool {
    let Some(property) = property(directory) else {
        return false;
    };
    // A second click can arrive between acquisition of the configuration lock
    // and creation of the first window. Older running releases have no marker.
    let deadline = Instant::now() + Duration::from_secs(3);
    let main = loop {
        if let Some(hwnd) = find(&property) {
            break hwnd;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(75));
    };
    // SAFETY: the OS validates these cross-process HWNDs. Leave maximized and
    // fullscreen windows in place; a native modal dialog keeps its input focus.
    unsafe {
        if IsIconic(main) != 0 {
            ShowWindowAsync(main, SW_RESTORE);
        }
        let popup = GetLastActivePopup(main);
        let target = if IsWindowEnabled(main) == 0 && IsWindowVisible(popup) != 0 {
            popup
        } else {
            main
        };
        // Windows may flash the taskbar button instead under its foreground rules.
        SetForegroundWindow(target);
        GetPropW(main, property.as_ptr()) == main
    }
}

#[cfg(test)]
mod tests;
