use super::State;
use std::sync::Arc;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            IsIconic, SIZE_MAXIMIZED, SIZE_MINIMIZED, SIZE_RESTORED, WM_DISPLAYCHANGE,
            WM_DPICHANGED, WM_NCDESTROY, WM_SIZE,
        },
    },
};

pub(super) fn observe(hwnd: HWND, state: &Arc<State>) {
    // A fresh state is registered on the HWND's UI thread. The subclass owns
    // one reference until WM_NCDESTROY, independent of any open session.
    let data = Arc::into_raw(state.clone()) as usize;
    if unsafe { SetWindowSubclass(hwnd, Some(window_message), data, data) } == 0 {
        unsafe { drop(Arc::from_raw(data as *const State)) };
        return;
    }
    state.set_visible(unsafe { IsIconic(hwnd) } == 0);
}

unsafe extern "system" fn window_message(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    if message == WM_SIZE {
        let size = wparam as u32;
        if matches!(size, SIZE_MINIMIZED | SIZE_RESTORED | SIZE_MAXIMIZED) {
            // SAFETY: the subclass owns this State. End the borrow before forwarding
            // the message, since a later handler may destroy the window.
            unsafe { &*(data as *const State) }.set_visible(size != SIZE_MINIMIZED);
        }
    } else if matches!(message, WM_DISPLAYCHANGE | WM_DPICHANGED) {
        // Wake the workspace after dispatch, outside the native callback. A
        // detached secondary screen need not resize or move this HWND.
        unsafe { &*(data as *const State) }
            .displays_changed
            .send_replace(());
    } else if message == WM_NCDESTROY {
        unsafe {
            RemoveWindowSubclass(hwnd, Some(window_message), id);
            drop(Arc::from_raw(data as *const State));
        }
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOWNOACTIVATE,
        ShowWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW,
    };

    struct TestWindow(HWND);

    impl TestWindow {
        fn new() -> Self {
            // SAFETY: the system STATIC class creates an independent window on this thread.
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    windows_sys::w!("STATIC"),
                    ptr::null(),
                    WS_OVERLAPPEDWINDOW,
                    0,
                    0,
                    120,
                    80,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null(),
                )
            };
            assert!(!hwnd.is_null());
            unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
            Self(hwnd)
        }
    }

    impl Drop for TestWindow {
        fn drop(&mut self) {
            unsafe { DestroyWindow(self.0) };
        }
    }

    #[test]
    fn changing_the_display_topology_wakes_the_workspace_without_a_window_resize() {
        use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;
        let window = TestWindow::new();
        let state = Arc::new(State::new());
        observe(window.0, &state);
        let events = state.displays_changed.subscribe();
        assert!(!events.has_changed().unwrap());
        unsafe { SendMessageW(window.0, WM_DISPLAYCHANGE, 32, 0) };
        assert!(events.has_changed().unwrap());
    }

    #[test]
    fn each_window_reports_native_minimize_and_restoration_to_its_own_consumers() {
        let first = TestWindow::new();
        let second = TestWindow::new();
        unsafe { ShowWindow(first.0, SW_MINIMIZE) };
        let first_state = Arc::new(State::new());
        let second_state = Arc::new(State::new());
        observe(first.0, &first_state);
        observe(second.0, &second_state);
        let mut updates = first_state.changes.subscribe();
        let other = second_state.changes.subscribe();
        assert!(
            !*updates.borrow_and_update(),
            "attached to an already minimized window"
        );
        for command in [SW_RESTORE, SW_MINIMIZE, SW_MAXIMIZE] {
            unsafe { ShowWindow(first.0, command) };
            assert!(
                updates.has_changed().unwrap(),
                "visibility did not wake on {command}"
            );
            assert_eq!(*updates.borrow_and_update(), command != SW_MINIMIZE);
            assert!(!other.has_changed().unwrap());
        }
        let lifetime = Arc::downgrade(&first_state);
        drop(first_state);
        drop(first);
        assert!(
            lifetime.upgrade().is_none(),
            "destroyed window retained its state"
        );
    }
}
