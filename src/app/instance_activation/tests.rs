use super::*;
use std::{
    process::Command,
    ptr,
    time::{Duration, Instant},
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, IsIconic, IsZoomed, MSG, PM_REMOVE,
    PeekMessageW, SW_MAXIMIZE, SW_MINIMIZE, ShowWindow, WS_OVERLAPPEDWINDOW,
};

struct NativeWindow(HWND);

impl NativeWindow {
    fn minimized() -> Self {
        // SAFETY: STATIC is a system class and the creating thread owns the window.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                windows_sys::w!("STATIC"),
                ptr::null(),
                WS_OVERLAPPEDWINDOW,
                10,
                10,
                300,
                200,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        assert!(!hwnd.is_null());
        unsafe {
            ShowWindow(hwnd, SW_MINIMIZE);
        }
        assert_ne!(unsafe { IsIconic(hwnd) }, 0);
        Self(hwnd)
    }
}

impl Drop for NativeWindow {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

#[test]
fn repeated_launch_restores_the_window_for_its_configuration() {
    const CHILD_PROFILE: &str = "RUSTTERM_TEST_ACTIVATION_DIRECTORY";
    if let Some(directory) = std::env::var_os(CHILD_PROFILE) {
        assert!(activate(Path::new(&directory)));
        return;
    }
    let profile = tempfile::tempdir().unwrap();
    let other_profile = tempfile::tempdir().unwrap();
    let main = NativeWindow::minimized();
    let other = NativeWindow::minimized();
    let registered = Registration::new(main.0, profile.path()).unwrap();
    let _other = Registration::new(other.0, other_profile.path()).unwrap();
    let test_mod = module_path!().split_once("::").unwrap().1;
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("{test_mod}::repeated_launch_restores_the_window_for_its_configuration"),
        ])
        .env(CHILD_PROFILE, profile.path().join("."))
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut msg = MSG::default();
    loop {
        // SAFETY: pump messages on the thread that owns the two test windows.
        unsafe {
            while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
        }
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "second launch failed");
            if unsafe { IsIconic(main.0) } == 0 {
                break;
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the matching window was not restored");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_ne!(unsafe { IsIconic(other.0) }, 0);
    unsafe { ShowWindow(main.0, SW_MAXIMIZE) };
    assert!(activate(profile.path()));
    assert_ne!(unsafe { IsZoomed(main.0) }, 0);
    drop(registered);
    assert!(find(&property(profile.path()).unwrap()).is_none());
}
