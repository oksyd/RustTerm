//! The HWND calls these closures outside GPUI's render cycle. Read a snapshot
//! of the displayed pane without re-entering the GPUI window from its subclass.
use super::super::{
    RdpCommand, RdpSender, RdpView, Window, WindowState,
    digitizer::{NativePen, NativeTouch, TouchHook},
};
use super::{ContactIds, Surface};
use gpui::{Bounds, Pixels};
use std::{cell::RefCell, rc::Rc, time::Instant};
use tokio_util::sync::CancellationToken;
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, NID_EXTERNAL_PEN, NID_INTEGRATED_PEN, NID_READY, SM_DIGITIZER,
    SM_MAXIMUMTOUCHES,
};

#[derive(Default)]
struct Target {
    surface: Option<Surface>,
    session: Option<(CancellationToken, RdpSender)>,
    ids: ContactIds,
    pen_ready: u8,
}

impl Target {
    fn hit(&self, window: &WindowState, x: i32, y: i32) -> bool {
        window.content_visible()
            && !window.prompts.is_busy()
            && self
                .session
                .as_ref()
                .is_some_and(|(channel, _)| !channel.is_cancelled())
            && self
                .surface
                .is_some_and(|surface| surface.position(x, y, false).is_some())
    }

    fn send_pen(&self, window: &WindowState, p: NativePen, captured: bool) -> bool {
        let (Some(surface), Some((channel, sender))) = (self.surface, &self.session) else {
            return false;
        };
        if p.slot >= self.pen_ready || channel.is_cancelled() {
            return false;
        }
        let release = matches!(
            p.phase,
            rustrdp::PenPhase::Leave | rustrdp::PenPhase::Cancel
        );
        if !release && (!window.content_visible() || window.prompts.is_busy()) {
            return false;
        }
        let Some((x, y)) = surface.position(p.x, p.y, captured) else {
            return false;
        };
        let command = RdpCommand::Pen {
            channel: channel.clone(),
            frame: rustrdp::PenFrame {
                device_id: p.slot,
                x,
                y,
                phase: p.phase,
                captured_at: p.captured_at,
                attributes: p.attributes,
            },
        };
        match sender.try_send(command) {
            Ok(()) => {
                if !release {
                    window.note_input();
                }
                true
            }
            Err(rustterm::rdp::RdpError::InputBusy) => true,
            Err(_) => false,
        }
    }

    fn send(
        &mut self,
        window: &WindowState,
        capacity: u8,
        captured_at: Instant,
        points: &[NativeTouch],
    ) -> bool {
        let (Some(surface), Some((channel, sender))) = (self.surface, &self.session) else {
            return false;
        };
        let cancel = points
            .iter()
            .all(|p| p.phase == rustrdp::TouchPhase::Cancel);
        if channel.is_cancelled()
            || (!cancel && (!window.content_visible() || window.prompts.is_busy()))
        {
            return false;
        }
        let contacts = self.ids.map(surface, points, capacity);
        if contacts.is_empty() {
            return false;
        }
        let frame = rustrdp::TouchFrame {
            captured_at,
            contacts,
        };
        if let Err(error) = sender.try_send(RdpCommand::Touch {
            frame,
            channel: channel.clone(),
        }) {
            self.ids.0.clear();
            // Overflow already queues a release. Keep ownership of this
            // gesture so Windows cannot turn a dropped swipe into a click.
            return error == rustterm::rdp::RdpError::InputBusy;
        }
        if !cancel {
            window.note_input();
        }
        true
    }
}

pub(in crate::app::rdp_view) struct DesktopTouch {
    hook: Option<TouchHook>,
    target: Rc<RefCell<Target>>,
    capacity: u8,
    pen: bool,
}

impl DesktopTouch {
    pub(in crate::app::rdp_view) fn new(
        window: &Window,
        state: &WindowState,
        desktop: bool,
        _cx: &gpui::App,
    ) -> Self {
        #[cfg(windows)]
        let capacity = if desktop {
            // SM_MAXIMUMTOUCHES is the aggregate contact count for all attached digitizers.
            unsafe { GetSystemMetrics(SM_MAXIMUMTOUCHES) }.clamp(0, i32::from(u8::MAX)) as u8
        } else {
            0
        };
        let target: Rc<RefCell<Target>> = Default::default();
        #[cfg(windows)]
        let digitizer = if desktop {
            (unsafe { GetSystemMetrics(SM_DIGITIZER) }) as u32
        } else {
            0
        };
        #[cfg(target_os = "linux")]
        let (capacity, pen) = if desktop {
            TouchHook::capabilities(_cx)
        } else {
            (0, false)
        };
        #[cfg(windows)]
        let pen =
            digitizer & NID_READY != 0 && digitizer & (NID_INTEGRATED_PEN | NID_EXTERNAL_PEN) != 0;
        let pen_target = target.clone();
        let pen_window = state.clone();
        let hit = target.clone();
        let input = target.clone();
        let display = state.clone();
        let activity = state.clone();
        let hook = (capacity > 0 || pen)
            .then(|| {
                TouchHook::install(
                    window,
                    #[cfg(target_os = "linux")]
                    _cx,
                    move |x, y| hit.borrow().hit(&display, x, y),
                    move |at, contacts| input.borrow_mut().send(&activity, capacity, at, contacts),
                    move |sample, captured| {
                        pen_target.borrow().send_pen(&pen_window, sample, captured)
                    },
                )
            })
            .flatten();
        Self {
            capacity: if hook.is_some() { capacity } else { 0 },
            pen: pen && hook.is_some(),
            hook,
            target,
        }
    }

    pub(in crate::app::rdp_view) fn rehost(
        &mut self,
        window: &Window,
        state: &WindowState,
        desktop: bool,
        _cx: &gpui::App,
    ) {
        self.deactivate();
        let next = Self::new(window, state, desktop, _cx);
        {
            let mut target = self.target.borrow_mut();
            let mut moved = next.target.borrow_mut();
            moved.session = target.session.take();
            moved.pen_ready = target.pen_ready;
        }
        *self = next;
    }

    pub(in crate::app::rdp_view) fn capacity(&self) -> u8 {
        self.capacity
    }

    pub(in crate::app::rdp_view) fn has_pen(&self) -> bool {
        self.pen
    }

    pub(in crate::app::rdp_view) fn set_channel(
        &self,
        channel: Option<CancellationToken>,
        pen: u8,
        sender: Option<&RdpSender>,
    ) {
        self.deactivate();
        let mut target = self.target.borrow_mut();
        target.pen_ready = pen;
        target.session = channel.zip(sender.cloned());
    }

    #[cfg(target_os = "linux")]
    pub(in crate::app::rdp_view) fn promoted(
        &self,
        position: gpui::Point<Pixels>,
        pressed: Option<bool>,
    ) -> bool {
        let Some(surface) = self.target.borrow().surface else {
            return false;
        };
        let pixel = |p: Pixels| (f32::from(p) * surface.scale).floor() as i32;
        self.hook
            .as_ref()
            .is_some_and(|hook| hook.promoted(pixel(position.x), pixel(position.y), pressed))
    }

    pub(in crate::app::rdp_view) fn deactivate(&self) {
        if let Some(hook) = &self.hook {
            hook.cancel();
        }
        let mut target = self.target.borrow_mut();
        target.ids.0.clear();
        target.surface = None;
    }
}

impl RdpView {
    pub(in crate::app::rdp_view) fn sync_touch_surface(
        &self,
        viewport: Bounds<Pixels>,
        window: &Window,
    ) {
        if self.touch.hook.is_none() {
            return;
        }
        if self.remote_input_enabled()
            && self.focus.is_focused(window)
            && window.is_window_active()
            && self.preedit.is_empty()
            && !self.images.is_empty()
            && !self.toolbar_position.is_pressed()
        {
            let surface = Surface {
                viewport,
                image_size: self.image_size,
                zoom: self.zoom,
                pan: self.pan_offset(viewport),
                scale: window.scale_factor(),
                toolbar: self
                    .fullscreen
                    .then(|| self.toolbar_position.touch_bounds()),
            };
            let changed = self.touch.target.borrow().surface.is_some_and(|old| {
                // A contact remains owned when the local toolbar appears over it.
                Surface {
                    toolbar: surface.toolbar,
                    ..old
                } != surface
            });
            if changed {
                self.touch.deactivate();
            }
            self.touch.target.borrow_mut().surface = Some(surface);
            #[cfg(target_os = "linux")]
            if self.touch.target.borrow().session.is_some()
                && let Some(hook) = &self.touch.hook
            {
                hook.activate(window);
            }
        } else {
            self.touch.deactivate();
        }
    }
}
