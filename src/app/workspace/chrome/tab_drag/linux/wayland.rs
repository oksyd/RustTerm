//! Observe compositor pointer focus after the implicit button grab ends.
//! GPUI caches a window's last *motion* but a fresh wl_pointer.enter alone
//! already identifies a new window and the exact insertion location.
use super::*;
use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use wayland_backend::client::Backend;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_pointer, wl_registry, wl_seat, wl_shm,
        wl_shm_pool, wl_surface,
    },
};

pub(in crate::app::workspace::chrome::tab_drag) struct Pointer {
    connection: Connection,
    queue: EventQueue<State>,
    registry: wl_registry::WlRegistry,
    state: State,
    next: u64,
    preview: Option<Preview>,
}
struct Seat {
    seat: wl_seat::WlSeat,
    available: bool,
    pointer: Option<wl_pointer::WlPointer>,
    enter: Option<u32>,
}

#[derive(Default)]
struct State {
    seats: HashMap<u32, Seat>,
    enabled: bool,
    focus: Option<(u32, usize, Point<Pixels>)>,
    fence: u64,
    ready: bool,
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
}

/// The compositor moves this surface even when the pointer is outside all of
/// our windows. The original implicit button grab and its release stay intact.
struct Preview {
    source: usize,
    scale: i32,
    image: Option<PreviewImage>,
    surface: Option<(wl_surface::WlSurface, wl_buffer::WlBuffer)>,
    installed: Option<(u32, u32)>,
    painted: bool,
}

impl Drop for Preview {
    fn drop(&mut self) {
        if let Some((surface, buffer)) = self.surface.take() {
            surface.destroy();
            buffer.destroy();
        }
    }
}

impl Pointer {
    pub(super) fn new(window: &Window) -> Option<Self> {
        let RawDisplayHandle::Wayland(display) = window.display_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: GPUI owns this display. The observer is released by the
        // app-quit callback while the display is alive and never owns its fd.
        let connection = Connection::from_backend(unsafe {
            Backend::from_foreign_display(display.display.as_ptr().cast())
        });
        let queue = connection.new_event_queue();
        let registry = connection.display().get_registry(&queue.handle(), ());
        connection.flush().ok()?;
        Some(Self {
            connection,
            queue,
            registry,
            state: State::default(),
            next: 0,
            preview: None,
        })
    }
    pub(super) fn begin(&mut self, window: &Window) {
        self.enable(true);
        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return;
        };
        let RawWindowHandle::Wayland(handle) = handle.as_raw() else {
            return;
        };
        self.preview = Some(Preview {
            source: handle.surface.as_ptr() as usize,
            scale: 1,
            image: None,
            surface: None,
            installed: None,
            painted: false,
        });
    }
    pub(super) fn show_preview(&mut self, image: &PreviewImage, scale: f32) -> bool {
        let Some(preview) = self.preview.as_mut() else {
            return false;
        };
        preview.scale = scale.ceil().max(1.) as i32;
        preview.image = Some(PreviewImage {
            width: image.width,
            height: image.height,
            pixels: image.pixels.clone(),
        });
        self.preview()
    }
    pub(super) fn preview(&mut self) -> bool {
        if self.queue.dispatch_pending(&mut self.state).is_err() {
            return false;
        }
        let _ = self.connection.flush();
        let Some(preview) = &mut self.preview else {
            return false;
        };
        let Some((seat_id, source, _)) = self.state.focus else {
            return false;
        };
        if source != preview.source {
            return false;
        }
        let Some((pointer, serial)) = self
            .state
            .seats
            .get(&seat_id)
            .and_then(|seat| seat.pointer.as_ref().zip(seat.enter))
        else {
            return false;
        };
        if preview.surface.is_none() {
            let (Some(compositor), Some(shm), Some(image)) =
                (&self.state.compositor, &self.state.shm, &preview.image)
            else {
                return false;
            };
            let qh = self.queue.handle();
            let surface = compositor.create_surface(&qh, ());
            let bitmap = crate::app::wayland_bitmap::Argb8888 {
                pixels: &image.pixels,
                width: image.width,
                height: image.height,
                scale: preview.scale,
            };
            match bitmap.attach(shm, &surface, &qh, ()) {
                Ok(buffer) => {
                    preview.surface = Some((surface, buffer));
                    preview.image = None;
                }
                Err(_) => {
                    surface.destroy();
                    self.hide_preview();
                    return false;
                }
            }
        }
        if let Some((surface, _)) = &preview.surface
            && preview.installed != Some((seat_id, serial))
        {
            pointer.set_cursor(serial, Some(surface), 0, 0);
            preview.installed = Some((seat_id, serial));
            let _ = self.connection.flush();
        }
        true
    }
    pub(super) fn after_paint(&mut self) {
        // GPUI submits its drag cursor after the first drag frame. Reclaim
        // it once after that frame; ordinary motion needs no redraw or upload.
        if let Some(preview) = &mut self.preview
            && !preview.painted
            && preview.installed.is_some()
        {
            preview.painted = true;
            preview.installed = None;
            self.preview();
        }
    }
    pub(super) fn hide_preview(&mut self) {
        if self.preview.take().is_some() {
            let _ = self.connection.flush();
        }
    }
    pub(super) fn enable(&mut self, enabled: bool) {
        let _ = self.queue.dispatch_pending(&mut self.state);
        self.state.enabled = enabled;
        self.state.ready = false;
        self.state.focus = None;
        for (&id, seat) in &mut self.state.seats {
            seat.configure(id, enabled, &self.connection, &self.queue.handle());
        }
        let _ = self.connection.flush();
    }
    pub(super) fn after_release(&mut self) -> Option<u64> {
        self.queue.dispatch_pending(&mut self.state).ok()?;
        self.next = self.next.wrapping_add(1).max(1);
        self.connection
            .display()
            .sync(&self.queue.handle(), self.next);
        self.connection.flush().ok()?;
        Some(self.next)
    }
    pub(super) fn focus_after(&mut self, fence: u64) -> Option<Option<(usize, Point<Pixels>)>> {
        self.queue.dispatch_pending(&mut self.state).ok()?;
        self.connection.flush().ok()?;
        (self.state.ready && self.state.fence >= fence)
            .then(|| self.state.focus.map(|(_, id, pt)| (id, pt)))
    }
}
impl Drop for Pointer {
    fn drop(&mut self) {
        for (_, seat) in self.state.seats.drain() {
            seat.release();
        }
        self.hide_preview();
        // These globals have no destructor at the bound versions.
        for id in self
            .state
            .compositor
            .take()
            .map(|p| p.id())
            .into_iter()
            .chain(self.state.shm.take().map(|p| p.id()))
            .chain(std::iter::once(self.registry.id()))
        {
            let _ = self.connection.backend().destroy_object(&id);
        }
        let _ = self.connection.flush();
    }
}
impl Seat {
    fn configure(
        &mut self,
        id: u32,
        enabled: bool,
        connection: &Connection,
        qh: &QueueHandle<State>,
    ) {
        if self.available && enabled && self.pointer.is_none() {
            self.pointer = Some(self.seat.get_pointer(qh, id));
            // Any initial enter is queued before this callback.
            connection.display().sync(qh, 0u64);
        } else if (!enabled || !self.available)
            && let Some(p) = self.pointer.take()
        {
            p.release();
            self.enter = None;
        }
    }
    fn release(self) {
        if let Some(pointer) = self.pointer {
            pointer.release();
        }
        self.seat.release();
    }
}
impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        s: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == "wl_compositor" && version >= 4 => {
                s.compositor = Some(registry.bind(name, 4, qh, ()));
            }
            wl_registry::Event::Global {
                name, interface, ..
            } if interface == "wl_shm" => {
                s.shm = Some(registry.bind(name, 1, qh, ()));
            }
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == "wl_seat" && version >= 5 => {
                s.seats.insert(
                    name,
                    Seat {
                        seat: registry.bind(name, 5, qh, name),
                        available: false,
                        pointer: None,
                        enter: None,
                    },
                );
            }
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(seat) = s.seats.remove(&name) {
                    seat.release();
                }
                if s.focus.is_some_and(|(id, _, _)| id == name) {
                    s.focus = None;
                }
            }
            _ => {}
        }
    }
}
impl Dispatch<wl_seat::WlSeat, u32> for State {
    fn event(
        s: &mut Self,
        _: &wl_seat::WlSeat,
        event: wl_seat::Event,
        id: &u32,
        c: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
            && let Some(seat) = s.seats.get_mut(id)
        {
            seat.available = capabilities.contains(wl_seat::Capability::Pointer);
            seat.configure(*id, s.enabled, c, qh);
        }
    }
}
impl Dispatch<wl_pointer::WlPointer, u32> for State {
    fn event(
        s: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
                ..
            } => {
                if let Some(seat) = s.seats.get_mut(id) {
                    seat.enter = Some(serial);
                }
                s.focus = Some((
                    *id,
                    surface.id().as_ptr() as usize,
                    point(px(surface_x as f32), px(surface_y as f32)),
                ))
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                if let Some((seat, _, pos)) = &mut s.focus
                    && seat == id
                {
                    *pos = point(px(surface_x as f32), px(surface_y as f32));
                }
            }
            wl_pointer::Event::Leave { .. } if s.focus.is_some_and(|(seat, _, _)| seat == *id) => {
                if let Some(seat) = s.seats.get_mut(id) {
                    seat.enter = None;
                }
                s.focus = None
            }
            _ => {}
        }
    }
}
wayland_client::delegate_noop!(State: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(State: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(State: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(State: ignore wl_buffer::WlBuffer);
impl Dispatch<wl_callback::WlCallback, u64> for State {
    fn event(
        s: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        serial: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if *serial == 0 {
            s.ready = true;
        } else {
            s.fence = *serial;
        }
    }
}
