//! Borrow the GPUI connection without replacing its listeners or dispatching
//! its queue. Only the pointer focused on this exact surface can be locked.
use super::Motion;
use gpui::Window;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use rustrdp::RelativeMouse;
use std::{
    cell::Cell,
    time::{Duration, Instant},
};
use wayland_backend::client::{Backend, ObjectId, WaylandError};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop,
    protocol::{wl_pointer, wl_registry, wl_seat, wl_surface::WlSurface},
};
use wayland_protocols::wp::{
    pointer_constraints::zv1::client::{
        zwp_locked_pointer_v1 as locked, zwp_pointer_constraints_v1 as constraints,
    },
    relative_pointer::zv1::client::{
        zwp_relative_pointer_manager_v1 as manager, zwp_relative_pointer_v1 as relative,
    },
};

thread_local! {
    // A second constraint on an already constrained pointer is a fatal
    // Wayland protocol error. All locks belong to the GPUI window thread.
    static OWNED: Cell<bool> = const { Cell::new(false) };
}

pub(super) struct Lock {
    state: State,
    queue: EventQueue<State>,
    connection: Connection,
    registry: wl_registry::WlRegistry,
    started: Instant,
}

struct State {
    surface: WlSurface,
    seats: Vec<(u32, wl_seat::WlSeat, Option<wl_pointer::WlPointer>)>,
    manager: Option<manager::ZwpRelativePointerManagerV1>,
    constraints: Option<constraints::ZwpPointerConstraintsV1>,
    pair: Option<(
        locked::ZwpLockedPointerV1,
        relative::ZwpRelativePointerV1,
        u32,
    )>,
    active: bool,
    revoked: bool,
    motion: Motion,
}

impl Lock {
    pub(super) fn new(window: &Window) -> Option<Self> {
        let RawDisplayHandle::Wayland(display) = window.display_handle().ok()?.as_raw() else {
            return None;
        };
        let RawWindowHandle::Wayland(handle) =
            HasWindowHandle::window_handle(window).ok()?.as_raw()
        else {
            return None;
        };
        // SAFETY: GPUI owns both handles. We use a private event queue and
        // borrow the surface only as a request argument until release_input.
        let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
        let connection = Connection::from_backend(backend);
        let id =
            unsafe { ObjectId::from_ptr(WlSurface::interface(), handle.surface.as_ptr().cast()) }
                .ok()?;
        let surface = WlSurface::from_id(&connection, id).ok()?;
        Self::from_surface(connection, surface)
    }

    fn from_surface(connection: Connection, surface: WlSurface) -> Option<Self> {
        if OWNED.replace(true) {
            return None;
        }
        let queue = connection.new_event_queue();
        let registry = connection.display().get_registry(&queue.handle(), ());
        Some(Self {
            connection,
            queue,
            registry,
            started: Instant::now(),
            state: State {
                surface,
                seats: Vec::new(),
                manager: None,
                constraints: None,
                pair: None,
                active: false,
                revoked: false,
                motion: Motion::default(),
            },
        })
    }

    pub(super) fn poll(&mut self) -> Option<Vec<RelativeMouse>> {
        self.queue.dispatch_pending(&mut self.state).ok()?;
        match self.connection.flush() {
            Ok(()) => {}
            Err(WaylandError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(_) => return None,
        }
        if self.state.revoked
            || (!self.state.active && self.started.elapsed() >= Duration::from_secs(2))
        {
            return None;
        }
        self.state.motion.take()
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        if let Some((pointer, relative, _)) = self.state.pair.take() {
            pointer.destroy();
            relative.destroy();
        }
        for (_, seat, pointer) in self.state.seats.drain(..) {
            if let Some(pointer) = pointer {
                pointer.release();
            }
            seat.release();
        }
        if let Some(manager) = self.state.manager.take() {
            manager.destroy();
        }
        if let Some(constraints) = self.state.constraints.take() {
            constraints.destroy();
        }
        let _ = self
            .connection
            .backend()
            .destroy_object(&self.registry.id());
        let _ = self.connection.flush();
        OWNED.set(false);
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        handle: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => {
                if interface == manager::ZwpRelativePointerManagerV1::interface().name
                    && state.manager.is_none()
                {
                    state.manager = Some(registry.bind(name, 1, handle, ()));
                } else if interface == constraints::ZwpPointerConstraintsV1::interface().name
                    && state.constraints.is_none()
                {
                    state.constraints = Some(registry.bind(name, 1, handle, ()));
                } else if interface == wl_seat::WlSeat::interface().name && version >= 5 {
                    state
                        .seats
                        .push((name, registry.bind(name, 5, handle, name), None));
                }
            }
            wl_registry::Event::GlobalRemove { name }
                if state.seats.iter().any(|seat| seat.0 == name) =>
            {
                state.revoked = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, u32> for State {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        id: &u32,
        _: &Connection,
        handle: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
            && let Some((_, _, pointer)) = state.seats.iter_mut().find(|seat| seat.0 == *id)
        {
            if capabilities.contains(wl_seat::Capability::Pointer) {
                pointer.get_or_insert_with(|| seat.get_pointer(handle, *id));
            } else if pointer.is_some() {
                state.revoked = true;
            }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, u32> for State {
    fn event(
        state: &mut Self,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        id: &u32,
        _: &Connection,
        handle: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter { surface, .. }
                if surface.id() == state.surface.id() && state.pair.is_none() && !state.revoked =>
            {
                if let (Some(manager), Some(constraints)) = (&state.manager, &state.constraints) {
                    let raw = manager.get_relative_pointer(pointer, handle, ());
                    let lock = constraints.lock_pointer(
                        &state.surface,
                        pointer,
                        None,
                        constraints::Lifetime::Oneshot,
                        handle,
                        (),
                    );
                    state.pair = Some((lock, raw, *id));
                } else {
                    state.revoked = true;
                }
            }
            wl_pointer::Event::Leave { .. }
                if state.pair.as_ref().is_some_and(|pair| pair.2 == *id) =>
            {
                state.revoked = true
            }
            _ => {}
        }
    }
}

impl Dispatch<locked::ZwpLockedPointerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &locked::ZwpLockedPointerV1,
        event: locked::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            locked::Event::Locked => state.active = true,
            locked::Event::Unlocked => state.revoked = true,
            _ => {}
        }
    }
}

impl Dispatch<relative::ZwpRelativePointerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &relative::ZwpRelativePointerV1,
        event: relative::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.active
            && let relative::Event::RelativeMotion {
                dx_unaccel,
                dy_unaccel,
                ..
            } = event
        {
            state.motion.push(dx_unaccel, dy_unaccel);
        }
    }
}

delegate_noop!(State: ignore manager::ZwpRelativePointerManagerV1);
delegate_noop!(State: ignore constraints::ZwpPointerConstraintsV1);

#[cfg(test)]
mod tests;
