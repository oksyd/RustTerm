//! Foreground-only raw mouse input. Leave legacy messages enabled for GPUI
//! buttons and wheels. Never recenter, inject input or install a global hook.
use super::Motion;
use crate::app::window_controls::native_handle;
use gpui::Window;
use rustrdp::RelativeMouse;
use std::{
    cell::{Cell, RefCell},
    ptr::{null, null_mut},
    rc::{Rc, Weak},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    UI::{
        Input::{
            GetRawInputData, GetRegisteredRawInputDevices, MOUSE_MOVE_ABSOLUTE, RAWINPUT,
            RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT, RIDEV_REMOVE, RIM_TYPEMOUSE,
            RegisterRawInputDevices,
        },
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            ClipCursor, GetClipCursor, GetCursorPos, GetForegroundWindow, WM_CANCELMODE, WM_INPUT,
            WM_KILLFOCUS, WM_NCDESTROY,
        },
    },
};

thread_local! {
    static ACTIVE: RefCell<Weak<State>> = const { RefCell::new(Weak::new()) };
}

struct State {
    hwnd: HWND,
    point: POINT,
    active: Cell<bool>,
    motion: RefCell<Motion>,
}

pub(super) struct Lock(Rc<State>);

const DEVICE_SIZE: u32 = size_of::<RAWINPUTDEVICE>() as u32;

fn available() -> bool {
    let mut count = 0;
    // Raw input registration is process-wide. Never replace a preexisting
    // mouse registration (or a page-wide generic desktop registration).
    if unsafe { GetRegisteredRawInputDevices(null_mut(), &mut count, DEVICE_SIZE) } != 0
        || count > 1024
    {
        return false;
    }
    if count == 0 {
        return true;
    }
    let mut devices = vec![RAWINPUTDEVICE::default(); count as usize];
    let result =
        unsafe { GetRegisteredRawInputDevices(devices.as_mut_ptr(), &mut count, DEVICE_SIZE) };
    result != u32::MAX
        && !devices
            .iter()
            .any(|device| device.usUsagePage == 1 && matches!(device.usUsage, 0 | 2))
}

fn register(hwnd: HWND) -> bool {
    let device = RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: 2,
        dwFlags: if hwnd.is_null() { RIDEV_REMOVE } else { 0 },
        hwndTarget: hwnd,
    };
    unsafe { RegisterRawInputDevices(&device, 1, DEVICE_SIZE) != 0 }
}

impl Lock {
    pub(super) fn new(window: &Window) -> Option<Self> {
        let hwnd = native_handle(window)?;
        let mut point = POINT::default();
        if !available() || unsafe { GetForegroundWindow() != hwnd || GetCursorPos(&mut point) == 0 }
        {
            return None;
        }
        let state = Rc::new(State {
            hwnd,
            point,
            active: Cell::new(false),
            motion: RefCell::default(),
        });
        // SAFETY: the subclass is local to this UI thread. Its id is only
        // compared, never dereferenced. The callback upgrades a weak reference.
        if unsafe { SetWindowSubclass(hwnd, Some(subclass), state.id(), 0) } == 0 {
            return None;
        }
        if !register(hwnd) {
            unsafe { RemoveWindowSubclass(hwnd, Some(subclass), state.id()) };
            return None;
        }
        let lock = Self(state);
        lock.0.active.set(true);
        ACTIVE.set(Rc::downgrade(&lock.0));
        let clip = RECT {
            left: point.x,
            top: point.y,
            right: point.x.checked_add(1)?,
            bottom: point.y.checked_add(1)?,
        };
        if unsafe { ClipCursor(&clip) } == 0 {
            return None;
        }
        Some(lock)
    }

    pub(super) fn poll(&self) -> Option<Vec<RelativeMouse>> {
        if !self.0.active.get()
            || unsafe { GetForegroundWindow() } != self.0.hwnd
            || !self.0.clipped()
        {
            return None;
        }
        self.0.motion.try_borrow_mut().ok()?.take()
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        self.0.release();
    }
}

impl State {
    fn id(&self) -> usize {
        std::ptr::from_ref(self) as usize
    }

    fn clipped(&self) -> bool {
        let mut clip = RECT::default();
        (unsafe { GetClipCursor(&mut clip) != 0 })
            && clip.left == self.point.x
            && clip.top == self.point.y
            && clip.right == self.point.x.saturating_add(1)
            && clip.bottom == self.point.y.saturating_add(1)
    }

    fn release(&self) {
        if self.active.replace(false) {
            if self.clipped() {
                unsafe { ClipCursor(null()) };
            }
            register(null_mut());
            unsafe { RemoveWindowSubclass(self.hwnd, Some(subclass), self.id()) };
        }
    }

    fn input(&self, data: LPARAM) {
        let mut raw = RAWINPUT::default();
        let mut bytes = size_of::<RAWINPUT>() as u32;
        // SAFETY: WM_INPUT supplies a valid HRAWINPUT for this callback only.
        let read = unsafe {
            GetRawInputData(
                data as _,
                RID_INPUT,
                std::ptr::from_mut(&mut raw).cast(),
                &mut bytes,
                size_of::<RAWINPUTHEADER>() as u32,
            )
        };
        if read == u32::MAX || raw.header.dwType != RIM_TYPEMOUSE {
            return;
        }
        let mouse = unsafe { raw.data.mouse };
        if mouse.usFlags & MOUSE_MOVE_ABSOLUTE == 0
            && let Ok(mut motion) = self.motion.try_borrow_mut()
        {
            motion.push(mouse.lLastX.into(), mouse.lLastY.into());
        }
    }
}

unsafe extern "system" fn subclass(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    if let Some(state) = ACTIVE.with_borrow(Weak::upgrade)
        && state.id() == id
        && state.hwnd == hwnd
        && state.active.get()
    {
        match message {
            WM_INPUT if wparam == 0 => state.input(lparam),
            WM_KILLFOCUS | WM_CANCELMODE | WM_NCDESTROY => state.release(),
            _ => {}
        }
    }
    // Foreground WM_INPUT still requires default processing for cleanup.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}
