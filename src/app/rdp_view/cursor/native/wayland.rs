use super::Image;
use anyhow::{Result, bail};
use gpui::{Bounds, Pixels, Window, point, px};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use std::{collections::BTreeMap, io::ErrorKind, ptr::NonNull};
use wayland_backend::client::{Backend, ObjectId, WaylandError};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    protocol::{
        wl_buffer, wl_compositor, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1 as device, wp_cursor_shape_manager_v1 as manager,
};

pub(super) struct Cursor {
    connection: Connection,
    queue: EventQueue<State>,
    registry: wl_registry::WlRegistry,
    state: State,
    remote: Option<CursorSurface>,
    local: Option<CursorSurface>,
}

struct Seat {
    proxy: wl_seat::WlSeat,
    pointer: Option<wl_pointer::WlPointer>,
    serial: Option<u32>,
    installed: Installed,
}

#[derive(PartialEq)]
enum Installed {
    Local,
    Remote { hotspot: (i32, i32) },
    Hidden,
}

struct State {
    target: wl_surface::WlSurface,
    compositor: Option<wl_compositor::WlCompositor>,
    manager: Option<manager::WpCursorShapeManagerV1>,
    shm: Option<wl_shm::WlShm>,
    bounds: Option<Bounds<Pixels>>,
    seats: BTreeMap<u32, Seat>,
}

struct CursorSurface {
    surface: wl_surface::WlSurface,
    buffer: wl_buffer::WlBuffer,
    hotspot: (i32, i32),
}

impl CursorSurface {
    fn new(
        compositor: &wl_compositor::WlCompositor,
        shm: &wl_shm::WlShm,
        qh: &QueueHandle<State>,
        image: &Image,
    ) -> Result<Self> {
        let surface = compositor.create_surface(qh, ());
        let buffer = image
            .install(shm, &surface, qh, ())
            .inspect_err(|_| surface.destroy())?;
        Ok(Self {
            surface,
            buffer,
            hotspot: image.hotspot,
        })
    }

    fn show(&self, pointer: &wl_pointer::WlPointer, serial: u32) {
        pointer.set_cursor(serial, Some(&self.surface), self.hotspot.0, self.hotspot.1);
    }
}

impl Drop for CursorSurface {
    fn drop(&mut self) {
        self.surface.destroy();
        self.buffer.destroy();
    }
}

impl Image {
    pub(in crate::app::rdp_view) fn install<State, Key>(
        &self,
        shm: &wl_shm::WlShm,
        surface: &wl_surface::WlSurface,
        qh: &QueueHandle<State>,
        key: Key,
    ) -> Result<wl_buffer::WlBuffer>
    where
        State: Dispatch<wl_shm_pool::WlShmPool, ()> + Dispatch<wl_buffer::WlBuffer, Key> + 'static,
        Key: Send + Sync + 'static,
    {
        crate::app::wayland_bitmap::Argb8888 {
            pixels: &self.pixels,
            width: self.width,
            height: self.height,
            scale: self.scale,
        }
        .attach(shm, surface, qh, key)
    }
}

impl Cursor {
    pub fn new(window: &Window) -> Result<Self> {
        let RawDisplayHandle::Wayland(display) = window.display_handle()?.as_raw() else {
            bail!("cursor display is not Wayland");
        };
        let RawWindowHandle::Wayland(surface) = HasWindowHandle::window_handle(window)?.as_raw()
        else {
            bail!("cursor window is not Wayland");
        };
        // SAFETY: GPUI owns both handles. RdpView releases this cursor before
        // the window; the foreign connection never owns the shared display.
        unsafe { Self::from_handles(display.display, surface.surface) }
    }

    unsafe fn from_handles(
        display: NonNull<std::ffi::c_void>,
        surface: NonNull<std::ffi::c_void>,
    ) -> Result<Self> {
        // SAFETY: caller guarantees the lifetime and common display identity.
        let backend = unsafe { Backend::from_foreign_display(display.as_ptr().cast()) };
        let connection = Connection::from_backend(backend);
        // SAFETY: borrow GPUI's surface as an argument only, without replacing
        // its listener, registering ownership, or sending its destructor.
        let id = unsafe {
            ObjectId::from_ptr(wl_surface::WlSurface::interface(), surface.as_ptr().cast())
        }?;
        let target = wl_surface::WlSurface::from_id(&connection, id)?;
        let queue = connection.new_event_queue();
        let registry = connection.display().get_registry(&queue.handle(), ());
        let this = Self {
            connection,
            queue,
            registry,
            remote: None,
            local: None,
            state: State {
                target,
                compositor: None,
                manager: None,
                shm: None,
                bounds: None,
                seats: BTreeMap::new(),
            },
        };
        this.flush()?;
        Ok(this)
    }

    fn flush(&self) -> Result<()> {
        match self.connection.flush() {
            Err(WaylandError::Io(error)) if error.kind() == ErrorKind::WouldBlock => Ok(()),
            result => Ok(result?),
        }
    }

    pub fn poll(&mut self) -> Result<()> {
        // GPUI remains the sole display reader. Dispatch only our private
        // queue; never roundtrip or block the UI thread waiting for globals.
        self.queue.dispatch_pending(&mut self.state)?;
        self.flush()
    }

    pub fn prepare(&mut self, image: &Image) -> Result<bool> {
        let (Some(compositor), Some(shm)) = (&self.state.compositor, &self.state.shm) else {
            return Ok(false);
        };
        let qh = self.queue.handle();
        // Updating an attached surface changes the image, not pointer ownership.
        if let Some(remote) = &mut self.remote {
            let buffer = image.install(shm, &remote.surface, &qh, ())?;
            remote.buffer.destroy();
            remote.buffer = buffer;
            remote.hotspot = image.hotspot;
        } else {
            self.remote = Some(CursorSurface::new(compositor, shm, &qh, image)?);
        }
        self.flush()?;
        Ok(true)
    }

    pub fn set_bounds(&mut self, bounds: Option<Bounds<Pixels>>, _device_scale: f32) {
        self.state.bounds = bounds;
    }

    pub fn show(&mut self, hovered: bool) -> Result<bool> {
        if !hovered {
            self.suspend();
            return Ok(false);
        }
        let Some(remote) = &self.remote else {
            return Ok(false);
        };
        let mut active = false;
        for seat in self.state.seats.values_mut() {
            let (Some(pointer), Some(serial)) = (&seat.pointer, seat.serial) else {
                continue;
            };
            let desired = Installed::Remote {
                hotspot: remote.hotspot,
            };
            if seat.installed != desired {
                remote.show(pointer, serial);
                seat.installed = desired;
            }
            active = true;
        }
        self.flush()?;
        Ok(active)
    }

    pub fn hide(&mut self, hovered: bool) -> Result<()> {
        if !hovered {
            self.suspend();
            return Ok(());
        }
        for seat in self.state.seats.values_mut() {
            if seat.installed != Installed::Hidden
                && let (Some(pointer), Some(serial)) = (&seat.pointer, seat.serial)
            {
                pointer.set_cursor(serial, None, 0, 0);
                seat.installed = Installed::Hidden;
            }
        }
        self.flush()
    }

    pub fn suspend(&mut self) {
        self.state.bounds = None;
        // GPUI caches the last local style. Releasing remote input over the
        // same hitbox can leave that style unchanged and the pointer hidden.
        let qh = self.queue.handle();
        for seat in self.state.seats.values_mut() {
            if seat.installed == Installed::Local {
                continue;
            }
            let (Some(pointer), Some(serial)) = (&seat.pointer, seat.serial) else {
                continue;
            };
            if let Some(manager) = &self.state.manager {
                let device = manager.get_pointer(pointer, &qh, ());
                device.set_shape(serial, device::Shape::Default);
                device.destroy();
            } else {
                // Core Wayland needs a real cursor surface. Keep it separate
                // so resuming control can reuse the prepared remote image.
                if self.local.is_none()
                    && let (Some(compositor), Some(shm)) = (&self.state.compositor, &self.state.shm)
                {
                    self.local =
                        CursorSurface::new(compositor, shm, &qh, &Image::fallback_arrow()).ok();
                }
                let Some(local) = &self.local else {
                    continue;
                };
                local.show(pointer, serial);
            }
            seat.installed = Installed::Local;
        }
        let _ = self.flush();
    }
}

impl Drop for Cursor {
    fn drop(&mut self) {
        self.suspend();
        if let Some(manager) = self.state.manager.take() {
            manager.destroy();
        }
        for (_, seat) in std::mem::take(&mut self.state.seats) {
            if let Some(pointer) = seat.pointer {
                pointer.release();
            }
            seat.proxy.release();
        }
        self.remote.take();
        self.local.take();
        // These globals have no destructor at the versions we bind.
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
        let _ = self.flush();
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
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
            } => match interface.as_str() {
                "wl_compositor" if version >= 4 => {
                    state.compositor = Some(registry.bind(name, 4, qh, ()))
                }
                "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
                "wp_cursor_shape_manager_v1" => {
                    state.manager = Some(registry.bind(name, 1, qh, ()))
                }
                "wl_seat" if version >= 5 => {
                    state.seats.insert(
                        name,
                        Seat {
                            proxy: registry.bind(name, 5, qh, name),
                            pointer: None,
                            serial: None,
                            installed: Installed::Local,
                        },
                    );
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(seat) = state.seats.remove(&name) {
                    if let Some(pointer) = seat.pointer {
                        pointer.release();
                    }
                    seat.proxy.release();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, u32> for State {
    fn event(
        state: &mut Self,
        _: &wl_seat::WlSeat,
        event: wl_seat::Event,
        id: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
            && let Some(seat) = state.seats.get_mut(id)
        {
            if capabilities.contains(wl_seat::Capability::Pointer) {
                if seat.pointer.is_none() {
                    seat.pointer = Some(seat.proxy.get_pointer(qh, *id));
                }
            } else if let Some(pointer) = seat.pointer.take() {
                pointer.release();
                seat.serial = None;
                seat.installed = Installed::Local;
            }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, u32> for State {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(seat) = state.seats.get_mut(id) else {
            return;
        };
        match event {
            wl_pointer::Event::Enter {
                serial, surface, ..
            } => {
                seat.serial = (surface.id() == state.target.id()).then_some(serial);
                seat.installed = Installed::Local;
            }
            wl_pointer::Event::Leave { .. } => {
                seat.serial = None;
                seat.installed = Installed::Local;
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } if !state.bounds.is_some_and(|bounds| {
                bounds.contains(&point(px(surface_x as f32), px(surface_y as f32)))
            }) =>
            {
                seat.installed = Installed::Local;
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
wayland_client::delegate_noop!(State: ignore manager::WpCursorShapeManagerV1);
wayland_client::delegate_noop!(State: ignore device::WpCursorShapeDeviceV1);

#[cfg(test)]
mod tests;
