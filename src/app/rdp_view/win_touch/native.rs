//! The HWND implicitly captures every contact at DOWN. Handling its pointer
//! messages here also prevents DefWindowProc from promoting it to mouse input.
use super::{
    Contacts, NativeTouch, TouchPhase,
    pen::{NativePen, PenRoute},
};
mod stylus;
use gpui::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    Graphics::Gdi::ScreenToClient,
    System::SystemInformation::GetTickCount64,
    UI::{
        Input::Pointer::{
            GetPointerFrameTouchInfoHistory, GetPointerInfo, POINTER_FLAG_CANCELED,
            POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT, POINTER_FLAG_UP, POINTER_INFO,
            POINTER_TOUCH_INFO,
        },
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            PT_TOUCH, TOUCH_MASK_CONTACTAREA, TOUCH_MASK_ORIENTATION, TOUCH_MASK_PRESSURE,
            WM_CANCELMODE, WM_KILLFOCUS, WM_NCDESTROY, WM_POINTERCAPTURECHANGED, WM_POINTERDOWN,
            WM_POINTERENTER, WM_POINTERLEAVE, WM_POINTERUP, WM_POINTERUPDATE,
        },
    },
};

type SendFrame = dyn Fn(Instant, &[NativeTouch]) -> bool;

pub(in crate::app::rdp_view) struct TouchHook(Rc<State>);

struct State {
    hwnd: Cell<HWND>,
    closing: Cell<bool>,
    contacts: RefCell<Contacts>,
    hit: Box<dyn Fn(i32, i32) -> bool>,
    send: Box<SendFrame>,
    pen: RefCell<PenRoute>,
    send_pen: Box<dyn Fn(NativePen, bool) -> bool>,
}

impl TouchHook {
    pub(in crate::app::rdp_view) fn install(
        window: &Window,
        hit: impl Fn(i32, i32) -> bool + 'static,
        send: impl Fn(Instant, &[NativeTouch]) -> bool + 'static,
        send_pen: impl Fn(NativePen, bool) -> bool + 'static,
    ) -> Option<Self> {
        let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
        else {
            return None;
        };
        // SAFETY: GPUI owns this live HWND on our UI thread.
        unsafe { Self::from_handle(handle.hwnd.get() as HWND, hit, send, send_pen) }
    }

    unsafe fn from_handle(
        hwnd: HWND,
        hit: impl Fn(i32, i32) -> bool + 'static,
        send: impl Fn(Instant, &[NativeTouch]) -> bool + 'static,
        send_pen: impl Fn(NativePen, bool) -> bool + 'static,
    ) -> Option<Self> {
        let state = Rc::new(State {
            hwnd: Cell::new(hwnd),
            closing: Cell::new(false),
            contacts: RefCell::new(Contacts::default()),
            hit: Box::new(hit),
            send: Box::new(send),
            pen: RefCell::new(PenRoute::default()),
            send_pen: Box::new(send_pen),
        });
        // One strong reference per registration. Its unique id also allows two
        // split desktops sharing an HWND to route their own contacts.
        let data = Rc::into_raw(state.clone()) as usize;
        if unsafe { SetWindowSubclass(hwnd, Some(subclass), data, data) } == 0 {
            unsafe { drop(Rc::from_raw(data as *const State)) };
            return None;
        }
        Some(Self(state))
    }

    pub(in crate::app::rdp_view) fn cancel(&self) {
        self.0.cancel();
    }
}

impl Drop for TouchHook {
    fn drop(&mut self) {
        self.0.closing.set(true);
        self.0.cancel();
        if self.0.contacts.borrow().held.is_empty() && !self.0.pen.borrow().held() {
            self.0.detach(false);
        }
    }
}

impl State {
    fn finish_after_close(&self, id: u32, message: u32, in_contact: bool) -> bool {
        // The GPUI pane can disappear mid-touch. Finish consuming its native
        // sequence, keeping an unmatched MOVE or UP off the next pane.
        let mut contacts = self.contacts.borrow_mut();
        let owned = contacts.held.contains_key(&id);
        if message == WM_POINTERDOWN && owned {
            let mut info = POINTER_INFO::default();
            if unsafe { GetPointerInfo(id, &mut info) } != 0 && contacts.frame == Some(info.frameId)
            {
                return true;
            }
        }
        if matches!(
            message,
            WM_POINTERUP | WM_POINTERCAPTURECHANGED | WM_POINTERDOWN
        ) || (message == WM_POINTERLEAVE && !in_contact)
        {
            contacts.held.remove(&id);
        }
        if (contacts.held.is_empty() && !self.pen.borrow().held()) || message == WM_NCDESTROY {
            self.detach(message == WM_NCDESTROY);
        }
        owned
            && matches!(
                message,
                WM_POINTERUPDATE
                    | WM_POINTERUP
                    | WM_POINTERENTER
                    | WM_POINTERLEAVE
                    | WM_POINTERCAPTURECHANGED
            )
    }

    fn cancel(&self) {
        self.pen.borrow_mut().cancel(&*self.send_pen);
        self.contacts
            .borrow_mut()
            .cancel(Instant::now(), &*self.send);
    }

    fn detach(&self, destroying: bool) {
        let hwnd = self.hwnd.get();
        if hwnd.is_null() {
            return;
        }
        let id = self as *const Self as usize;
        if unsafe { RemoveWindowSubclass(hwnd, Some(subclass), id) } != 0 || destroying {
            self.hwnd.set(std::ptr::null_mut());
            unsafe { drop(Rc::from_raw(id as *const Self)) };
        }
    }

    fn pointers(&self, message: u32, id: u32) -> bool {
        let mut contacts = self.contacts.borrow_mut();
        let now = Instant::now();
        let mut info = POINTER_INFO::default();
        if unsafe { GetPointerInfo(id, &mut info) } != 0 {
            if info.pointerType != PT_TOUCH {
                return false;
            }
            if contacts.frame == Some(info.frameId) {
                return contacts.claimed.contains(&id);
            }
            if contacts.held.is_empty() {
                // Hidden panes share the HWND. Avoid reading and allocating the
                // entire digitizer history until a contact starts on this pane.
                if message != WM_POINTERDOWN {
                    return false;
                }
                let mut point = info.ptPixelLocation;
                if unsafe { ScreenToClient(self.hwnd.get(), &mut point) } == 0
                    || !(self.hit)(point.x, point.y)
                {
                    return false;
                }
            }
            if let Some((frames, columns)) = read_frames(id) {
                // The system may include a previously reported frame in history.
                // Read oldest first, preserving the sampling times of coalesced moves.
                let ticks = unsafe { GetTickCount64() } as u32;
                let frames = frames.chunks_exact(columns);
                let take = frames
                    .clone()
                    .position(|row| contacts.frame == Some(row[0].pointerInfo.frameId))
                    .unwrap_or(frames.len());
                for row in frames.take(take).rev() {
                    let sample = &row[0].pointerInfo;
                    let time = sample_time(now, ticks, sample.dwTime);
                    let points: Vec<_> = row.iter().filter_map(|touch| self.point(touch)).collect();
                    contacts.frame(sample.frameId, time, &points, &*self.hit, &*self.send);
                }
                return contacts.claimed.contains(&id);
            }
        }
        // No data to initiate a touch, but an outstanding release must never
        // remain pressed on the remote desktop if Win32 discarded its frame.
        if message == WM_POINTERUP {
            contacts.lose_capture(id, now, &*self.send)
        } else {
            contacts.held.contains_key(&id)
        }
    }

    fn enters(&self, id: u32) -> bool {
        if self.contacts.borrow().held.contains_key(&id) {
            return true;
        }
        let mut info = POINTER_INFO::default();
        // A contact-only panel can report the first DOWN in the frame for
        // ENTER. Claim it only after successful delivery; otherwise Windows
        // must still see the complete fallback sequence. Hover alone is local.
        (unsafe { GetPointerInfo(id, &mut info) } != 0)
            && info.pointerType == PT_TOUCH
            && info.pointerFlags & POINTER_FLAG_DOWN != 0
            && self.pointers(WM_POINTERDOWN, id)
    }

    fn point(&self, touch: &POINTER_TOUCH_INFO) -> Option<NativeTouch> {
        let info = &touch.pointerInfo;
        if info.hwndTarget != self.hwnd.get() || info.pointerType != PT_TOUCH {
            return None;
        }
        let flags = info.pointerFlags;
        let phase = if flags & POINTER_FLAG_CANCELED != 0 {
            TouchPhase::Cancel
        } else if flags & POINTER_FLAG_UP != 0 {
            TouchPhase::Up
        } else if flags & POINTER_FLAG_DOWN != 0 {
            TouchPhase::Down
        } else if flags & POINTER_FLAG_INCONTACT != 0 {
            TouchPhase::Update
        } else {
            return None;
        };
        let mut point = info.ptPixelLocation;
        if unsafe { ScreenToClient(self.hwnd.get(), &mut point) } == 0 {
            return None;
        }
        Some(NativeTouch {
            id: info.pointerId,
            x: point.x,
            y: point.y,
            phase,
            attributes: super::attributes(
                (info.ptPixelLocation.x, info.ptPixelLocation.y),
                (touch.touchMask & TOUCH_MASK_CONTACTAREA != 0).then_some([
                    touch.rcContact.left,
                    touch.rcContact.top,
                    touch.rcContact.right,
                    touch.rcContact.bottom,
                ]),
                (touch.touchMask & TOUCH_MASK_ORIENTATION != 0).then_some(touch.orientation),
                (touch.touchMask & TOUCH_MASK_PRESSURE != 0).then_some(touch.pressure),
            ),
        })
    }
}

fn read_frames(id: u32) -> Option<(Vec<POINTER_TOUCH_INFO>, usize)> {
    let (mut rows, mut columns) = (0, 0);
    // The zero-size query returns the two dimensions of this message's history.
    if unsafe { GetPointerFrameTouchInfoHistory(id, &mut rows, &mut columns, std::ptr::null_mut()) }
        == 0
        || rows == 0
        || columns == 0
    {
        return None;
    }
    // Bound a single history read. Win32 returns the newest complete frames
    // when a caller provides fewer rows than the available history.
    let width = columns as usize;
    let max_rows = 4096usize.checked_div(width)?;
    if max_rows == 0 {
        return None;
    }
    rows = rows.min(max_rows as u32);
    let mut data = vec![POINTER_TOUCH_INFO::default(); rows as usize * width];
    if unsafe { GetPointerFrameTouchInfoHistory(id, &mut rows, &mut columns, data.as_mut_ptr()) }
        == 0
        || columns as usize != width
        || rows == 0
    {
        return None;
    }
    data.truncate((rows as usize).saturating_mul(width));
    Some((data, width))
}

fn sample_time(now: Instant, ticks: u32, at: u32) -> Instant {
    // Both values use the system tick epoch. Zero is explicitly unspecified.
    let age_ms = ticks.wrapping_sub(at);
    if at == 0 || age_ms > i32::MAX as u32 {
        return now;
    }
    now.checked_sub(Duration::from_millis(u64::from(age_ms)))
        .unwrap_or(now)
}

unsafe extern "system" fn subclass(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    data: usize,
) -> LRESULT {
    if matches!(
        message,
        WM_POINTERDOWN
            | WM_POINTERUPDATE
            | WM_POINTERUP
            | WM_POINTERENTER
            | WM_POINTERLEAVE
            | WM_POINTERCAPTURECHANGED
            | WM_CANCELMODE
            | WM_KILLFOCUS
            | WM_NCDESTROY
    ) {
        // The registration retains State; keep it alive if dispatch drops the view.
        let ptr = data as *const State;
        unsafe { Rc::increment_strong_count(ptr) };
        let state = unsafe { Rc::from_raw(ptr) };
        let id = u32::from(wparam as u16);
        let pen = state.pen_message(message, id);
        let consumed = if state.closing.get() {
            let touch = state.finish_after_close(
                id,
                message,
                (wparam >> 16) as u32 & POINTER_FLAG_INCONTACT != 0,
            );
            touch || pen.unwrap_or(false)
        } else if let Some(handled) = pen {
            handled
        } else {
            match message {
                WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP => state.pointers(message, id),
                WM_POINTERCAPTURECHANGED => {
                    state
                        .contacts
                        .borrow_mut()
                        .lose_capture(id, Instant::now(), &*state.send)
                }
                WM_POINTERLEAVE if (wparam >> 16) as u32 & POINTER_FLAG_INCONTACT == 0 => state
                    .contacts
                    .borrow_mut()
                    .lose_capture(id, Instant::now(), &*state.send),
                WM_POINTERENTER => state.enters(id),
                WM_POINTERLEAVE => state.contacts.borrow().held.contains_key(&id),
                _ => {
                    state.cancel();
                    if message == WM_NCDESTROY {
                        state.detach(true);
                    }
                    false
                }
            }
        };
        if consumed {
            return 0;
        }
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::{
        Foundation::POINT,
        Graphics::Gdi::ClientToScreen,
        UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, PT_PEN, SendMessageW,
        },
    };

    #[test]
    fn win32_converts_screen_to_client_and_releases_only_the_contact_that_lost_capture() {
        for pane_closes_first in [false, true] {
            capture_lifecycle(pane_closes_first);
        }
    }

    fn capture_lifecycle(pane_closes_first: bool) {
        let window = unsafe {
            CreateWindowExW(
                0,
                windows_sys::w!("STATIC"),
                std::ptr::null(),
                0,
                0,
                0,
                100,
                100,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!window.is_null());
        let delivered = Rc::new(RefCell::new(Vec::new()));
        let recorded = delivered.clone();
        let hook = unsafe {
            TouchHook::from_handle(
                window,
                |x, _| x < 50,
                move |_, contacts| {
                    recorded.borrow_mut().push(contacts.to_vec());
                    true
                },
                |_, _| false,
            )
        }
        .unwrap();
        let point = |id, x, kind| {
            let mut screen = POINT { x, y: 12 };
            assert_ne!(unsafe { ClientToScreen(window, &mut screen) }, 0);
            hook.0.point(&POINTER_TOUCH_INFO {
                pointerInfo: POINTER_INFO {
                    pointerId: id,
                    pointerType: kind,
                    hwndTarget: window,
                    ptPixelLocation: screen,
                    pointerFlags: POINTER_FLAG_DOWN | POINTER_FLAG_INCONTACT,
                    ..Default::default()
                },
                ..Default::default()
            })
        };
        assert_eq!(point(1, 10, PT_PEN), None);
        let first = point(25, 10, PT_TOUCH).unwrap();
        let second = point(31, 20, PT_TOUCH).unwrap();
        assert_eq!((first.x, first.y), (10, 12));
        hook.0.contacts.borrow_mut().frame(
            1,
            Instant::now(),
            &[first, second],
            &*hook.0.hit,
            &*hook.0.send,
        );
        unsafe { SendMessageW(window, WM_POINTERCAPTURECHANGED, 25, 0) };
        assert_eq!(
            &delivered.borrow()[1],
            &[NativeTouch {
                phase: TouchPhase::Cancel,
                ..first
            }]
        );
        let registration = Rc::downgrade(&hook.0);
        if pane_closes_first {
            drop(hook);
            assert!(registration.upgrade().is_some());
            unsafe { SendMessageW(window, WM_POINTERUP, 31, 0) };
            assert!(registration.upgrade().is_none());
            assert_ne!(unsafe { DestroyWindow(window) }, 0);
        } else {
            assert_ne!(unsafe { DestroyWindow(window) }, 0);
            drop(hook);
            assert!(registration.upgrade().is_none());
        }
        assert_eq!(
            &delivered.borrow()[2],
            &[NativeTouch {
                phase: TouchPhase::Cancel,
                ..second
            }]
        );
        assert_eq!(delivered.borrow().len(), 3);
    }

    #[test]
    fn coalesced_sample_timing_preserves_age_across_tick_rollover() {
        let now = Instant::now();
        assert_eq!(
            now - sample_time(now, 5, u32::MAX - 9),
            Duration::from_millis(15)
        );
        assert_eq!(sample_time(now, 5, 0), now);
        assert_eq!(sample_time(now, 5, 6), now);
    }
}
