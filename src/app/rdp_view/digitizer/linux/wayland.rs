//! GPUI retains the display and surface. Only dispatch our own input queue.
use super::{Fingers, Input, Tool};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use std::{collections::BTreeMap, rc::Rc};
use wayland_backend::client::{Backend, ObjectId, WaylandError};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    protocol::{wl_registry, wl_seat, wl_surface, wl_touch},
};
use wayland_protocols::wp::tablet::zv2::client::{
    zwp_tablet_manager_v2::ZwpTabletManagerV2 as Manager,
    zwp_tablet_pad_dial_v2::ZwpTabletPadDialV2 as Dial,
    zwp_tablet_pad_group_v2::{self as group, ZwpTabletPadGroupV2 as Group},
    zwp_tablet_pad_ring_v2::ZwpTabletPadRingV2 as Ring,
    zwp_tablet_pad_strip_v2::ZwpTabletPadStripV2 as Strip,
    zwp_tablet_pad_v2::{self as pad, ZwpTabletPadV2 as Pad},
    zwp_tablet_seat_v2::{self as ts, ZwpTabletSeatV2 as TabletSeat},
    zwp_tablet_tool_v2::{self as tool, ZwpTabletToolV2 as Stylus},
    zwp_tablet_v2::{self as tablet, ZwpTabletV2 as Tablet},
};

pub(super) struct Listener {
    connection: Connection,
    queue: EventQueue<State>,
    registry: wl_registry::WlRegistry,
    state: State,
}
struct State {
    input: Rc<Input>,
    target: wl_surface::WlSurface,
    seat: Option<(u32, wl_seat::WlSeat)>,
    touch: Option<wl_touch::WlTouch>,
    fingers: Fingers,
    shapes: BTreeMap<u32, (f64, f64, f64)>,
    manager: Option<Manager>,
    tablet_seat: Option<TabletSeat>,
    tablets: BTreeMap<u32, Tablet>,
    tools: BTreeMap<u32, (Stylus, Tool)>,
}

impl Listener {
    pub(super) fn new(window: &gpui::Window, input: Rc<Input>) -> Option<Self> {
        let RawDisplayHandle::Wayland(display) = window.display_handle().ok()?.as_raw() else {
            return None;
        };
        let RawWindowHandle::Wayland(surface) =
            HasWindowHandle::window_handle(window).ok()?.as_raw()
        else {
            return None;
        };
        // SAFETY: both handles belong to the owning GPUI window. This listener
        // is removed before the pane changes windows or releases the window.
        unsafe { Self::from_handles(display.display, surface.surface, input) }
    }
    unsafe fn from_handles(
        display: std::ptr::NonNull<std::ffi::c_void>,
        surface: std::ptr::NonNull<std::ffi::c_void>,
        input: Rc<Input>,
    ) -> Option<Self> {
        // SAFETY: borrow the live display and use the surface only for identity.
        let connection = Connection::from_backend(unsafe {
            Backend::from_foreign_display(display.as_ptr().cast())
        });
        let id = unsafe {
            ObjectId::from_ptr(wl_surface::WlSurface::interface(), surface.as_ptr().cast())
        }
        .ok()?;
        let target = wl_surface::WlSurface::from_id(&connection, id).ok()?;
        let queue = connection.new_event_queue();
        let registry = connection.display().get_registry(&queue.handle(), ());
        let mut this = Self {
            connection,
            queue,
            registry,
            state: State {
                input,
                target,
                seat: None,
                touch: None,
                fingers: Default::default(),
                shapes: Default::default(),
                manager: None,
                tablet_seat: None,
                tablets: Default::default(),
                tools: Default::default(),
            },
        };
        this.poll().then_some(this)
    }
    pub(super) fn poll(&mut self) -> bool {
        if self.queue.dispatch_pending(&mut self.state).is_err() {
            return false;
        }
        match self.connection.flush() {
            Err(WaylandError::Io(e)) => e.kind() == std::io::ErrorKind::WouldBlock,
            result => result.is_ok(),
        }
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        self.state.clear_seat();
        if let Some(manager) = self.state.manager.take() {
            manager.destroy();
        }
        let _ = self
            .connection
            .backend()
            .destroy_object(&self.registry.id());
        let _ = self.connection.flush();
    }
}
impl State {
    fn clear_seat(&mut self) {
        self.input.reset();
        self.fingers = Fingers::default();
        self.shapes.clear();
        if let Some(touch) = self.touch.take() {
            touch.release();
        }
        for (_, (tool, _)) in std::mem::take(&mut self.tools) {
            tool.destroy();
        }
        for (_, tablet) in std::mem::take(&mut self.tablets) {
            tablet.destroy();
        }
        if let Some(seat) = self.tablet_seat.take() {
            seat.destroy();
        }
        if let Some((_, seat)) = self.seat.take() {
            seat.release();
        }
    }
    fn update_shape(&mut self, id: u32) {
        if let Some(&(major, minor, angle)) = self.shapes.get(&id)
            && major > 0.
            && minor > 0.
        {
            self.fingers.shape(id, major, minor, angle, &self.input);
        }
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
            } if interface == "wl_seat" && version >= 5 && state.seat.is_none() => {
                state.seat = Some((name, registry.bind(name, version.min(8), qh, ())));
            }
            wl_registry::Event::Global {
                name, interface, ..
            } if interface == "zwp_tablet_manager_v2" && state.manager.is_none() => {
                state.manager = Some(registry.bind(name, 1, qh, ()));
            }
            wl_registry::Event::GlobalRemove { name }
                if state.seat.as_ref().is_some_and(|s| s.0 == name) =>
            {
                state.clear_seat()
            }
            _ => {}
        }
        if let (Some(manager), Some((_, seat)), None) =
            (&state.manager, &state.seat, &state.tablet_seat)
        {
            state.tablet_seat = Some(manager.get_tablet_seat(seat, qh, ()));
        }
    }
}
impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Touch) {
                state.touch.get_or_insert_with(|| seat.get_touch(qh, ()));
            } else if let Some(t) = state.touch.take() {
                state.cancel_touch();
                t.release();
            }
        }
    }
}
impl State {
    fn cancel_touch(&mut self) {
        self.fingers = Fingers::default();
        self.shapes.clear();
        self.input
            .contacts
            .borrow_mut()
            .cancel(std::time::Instant::now(), &*self.input.send);
        self.input.contacts.replace(Default::default());
    }
}
impl Dispatch<wl_touch::WlTouch, ()> for State {
    fn event(
        state: &mut Self,
        touch: &wl_touch::WlTouch,
        event: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.touch.as_ref() != Some(touch) {
            return;
        }
        let input = &state.input;
        match event {
            wl_touch::Event::Down {
                surface, id, x, y, ..
            } if state.target == surface => state.fingers.down(id as u32, x, y, input),
            wl_touch::Event::Motion { id, x, y, .. } => {
                state.fingers.motion(id as u32, x, y, input)
            }
            wl_touch::Event::Up { id, .. } => {
                state.shapes.remove(&(id as u32));
                state.fingers.up(id as u32, input);
            }
            wl_touch::Event::Shape { id, major, minor }
                if state.fingers.points.contains_key(&(id as u32)) =>
            {
                let shape = state.shapes.entry(id as u32).or_default();
                shape.0 = major;
                shape.1 = minor;
                state.update_shape(id as u32);
            }
            wl_touch::Event::Orientation { id, orientation }
                if state.fingers.points.contains_key(&(id as u32)) =>
            {
                state.shapes.entry(id as u32).or_default().2 = orientation;
                state.update_shape(id as u32);
            }
            wl_touch::Event::Frame => state.fingers.finish(input),
            wl_touch::Event::Cancel => state.cancel_touch(),
            _ => {}
        }
    }
}
wayland_client::delegate_noop!(State:ignore Manager);
impl Dispatch<TabletSeat, ()> for State {
    wayland_client::event_created_child!(State,TabletSeat,[
        ts::EVT_TABLET_ADDED_OPCODE=>(Tablet,()),
        ts::EVT_TOOL_ADDED_OPCODE=>(Stylus,()),
        ts::EVT_PAD_ADDED_OPCODE=>(Pad,()),
    ]);
    fn event(
        state: &mut Self,
        _: &TabletSeat,
        event: ts::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ts::Event::TabletAdded { id } => {
                state.tablets.insert(id.id().protocol_id(), id);
            }
            ts::Event::ToolAdded { id } => {
                state
                    .tools
                    .insert(id.id().protocol_id(), (id, Tool::default()));
            }
            ts::Event::PadAdded { id } => id.destroy(),
            _ => {}
        }
    }
}
impl Dispatch<Tablet, ()> for State {
    fn event(
        state: &mut Self,
        tablet: &Tablet,
        event: tablet::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let tablet::Event::Removed = event {
            state.tablets.remove(&tablet.id().protocol_id());
            tablet.destroy();
        }
    }
}
impl Dispatch<Stylus, ()> for State {
    fn event(
        state: &mut Self,
        tool: &Stylus,
        event: tool::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = tool.id().protocol_id();
        let Some((_, p)) = state.tools.get_mut(&id) else {
            return;
        };
        use tool::Event as E;
        match event {
            E::Type {
                tool_type: WEnum::Value(kind),
            } => {
                p.attributes.eraser = kind == tool::Type::Eraser;
                p.attributes.inverted = p.attributes.eraser;
            }
            E::ProximityIn { surface, .. } => p.enter(surface == state.target),
            E::ProximityOut => p.enter(false),
            E::Down { .. } => p.down = true,
            E::Up => p.down = false,
            E::Motion { x, y } => p.position = state.input.position(x, y),
            E::Tilt { tilt_x, tilt_y } => p.tilt(tilt_x, tilt_y),
            E::Pressure { pressure } => p.pressure(pressure),
            E::Rotation { degrees } => {
                p.attributes.rotation = Some(degrees.round().rem_euclid(360.) as u16)
            }
            E::Button {
                button: 0x14b | 0x14c,
                state: WEnum::Value(value),
                ..
            } => p.attributes.barrel = value == tool::ButtonState::Pressed,
            E::Frame { .. } => p.finish(id, &state.input),
            E::Removed => {
                state
                    .input
                    .pens
                    .borrow_mut()
                    .leave(id, true, &*state.input.pen);
                state.tools.remove(&id);
                tool.destroy();
            }
            _ => {}
        }
    }
}

// Pad buttons are not pen input. Register the child interfaces so queued
// creation events can be retired safely even when a pad is unplugged.
impl Dispatch<Pad, ()> for State {
    wayland_client::event_created_child!(State,Pad,[pad::EVT_GROUP_OPCODE=>(Group,())]);
    fn event(
        _: &mut Self,
        _: &Pad,
        event: pad::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let pad::Event::Group { pad_group } = event {
            pad_group.destroy();
        }
    }
}
impl Dispatch<Group, ()> for State {
    wayland_client::event_created_child!(State,Group,[
        group::EVT_RING_OPCODE=>(Ring,()),group::EVT_STRIP_OPCODE=>(Strip,()),group::EVT_DIAL_OPCODE=>(Dial,())
    ]);
    fn event(
        _: &mut Self,
        _: &Group,
        event: group::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            group::Event::Ring { ring } => ring.destroy(),
            group::Event::Strip { strip } => strip.destroy(),
            group::Event::Dial { dial } => dial.destroy(),
            _ => {}
        }
    }
}
wayland_client::delegate_noop!(State:ignore Ring);
wayland_client::delegate_noop!(State:ignore Strip);
wayland_client::delegate_noop!(State:ignore Dial);

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::RefCell,
        io::{Read, Write},
        os::unix::net::UnixStream,
        ptr::NonNull,
    };
    use wayland_client::protocol::wl_compositor;
    struct Ui;
    wayland_client::delegate_noop!(Ui:ignore wl_registry::WlRegistry);
    wayland_client::delegate_noop!(Ui:ignore wl_compositor::WlCompositor);
    wayland_client::delegate_noop!(Ui:ignore wl_surface::WlSurface);
    fn request(peer: &mut UnixStream) -> (u32, u16, u32) {
        let mut header = [0; 8];
        peer.read_exact(&mut header).unwrap();
        let id = u32::from_ne_bytes(header[..4].try_into().unwrap());
        let word = u32::from_ne_bytes(header[4..].try_into().unwrap());
        let mut data = vec![0; (word >> 16) as usize - 8];
        peer.read_exact(&mut data).unwrap();
        (
            id,
            word as u16,
            u32::from_ne_bytes(*data.last_chunk().unwrap()),
        )
    }
    fn send(peer: &mut UnixStream, id: u32, event: u16, data: &[u32]) {
        let len = (8 + data.len() * 4) as u32;
        let msg = [id, (len << 16) | u32::from(event)]
            .iter()
            .chain(data)
            .flat_map(|w| w.to_ne_bytes())
            .collect::<Vec<_>>();
        peer.write_all(&msg).unwrap();
    }
    #[test]
    fn foreign_display_touch_uses_only_the_target_window_and_does_not_take_ownership() {
        let (app, mut peer) = UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let conn = Connection::from_socket(app).unwrap();
        let q = conn.new_event_queue::<Ui>();
        let reg = conn.display().get_registry(&q.handle(), ());
        let comp = reg.bind::<wl_compositor::WlCompositor, _, _>(1, 4, &q.handle(), ());
        let target = comp.create_surface(&q.handle(), ());
        let local = comp.create_surface(&q.handle(), ());
        let samples = Rc::new(RefCell::new(Vec::new()));
        let output = samples.clone();
        let input = Rc::new(Input::new(
            |_, _| true,
            move |_, frame| {
                output.borrow_mut().extend_from_slice(frame);
                true
            },
            |_, _| false,
        ));
        let mut listener = unsafe {
            Listener::from_handles(
                NonNull::new(conn.backend().display_ptr().cast()).unwrap(),
                NonNull::new(target.id().as_ptr().cast()).unwrap(),
                input,
            )
        }
        .unwrap();
        for _ in 0..4 {
            request(&mut peer);
        }
        let (display, opcode, registry) = request(&mut peer);
        assert_eq!((display, opcode), (1, 1));
        send(
            &mut peer,
            registry,
            0,
            &[
                2,
                8,
                u32::from_ne_bytes(*b"wl_s"),
                u32::from_ne_bytes(*b"eat\0"),
                7,
            ],
        );
        let pump = |listener: &mut Listener| {
            conn.prepare_read().unwrap().read().unwrap();
            assert!(listener.poll());
        };
        pump(&mut listener);
        let (_, _, seat) = request(&mut peer);
        send(&mut peer, seat, 0, &[4]);
        pump(&mut listener);
        let (id, opcode, touch) = request(&mut peer);
        assert_eq!((id, opcode), (seat, 2));
        for (id, surface) in [(22, &local), (8, &target)] {
            send(
                &mut peer,
                touch,
                0,
                &[3, 1, surface.id().protocol_id(), id, 30 * 256, 40 * 256],
            );
        }
        send(&mut peer, touch, 3, &[]);
        pump(&mut listener);
        let point = samples.borrow()[0];
        assert_eq!((point.id, point.x, point.y), (8, 30, 40));
        assert_eq!(samples.borrow().len(), 1);
        send(&mut peer, touch, 4, &[]);
        pump(&mut listener);
        assert_eq!(samples.borrow()[1].phase, rustrdp::TouchPhase::Cancel);
        drop(listener);
        assert!(target.is_alive() && local.is_alive());
    }
}
