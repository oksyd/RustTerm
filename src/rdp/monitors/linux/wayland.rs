use super::Output;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::{
    collections::BTreeMap,
    io::ErrorKind,
    time::{Duration, Instant},
};
use wayland_backend::client::WaylandError;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop,
    protocol::{wl_callback, wl_output, wl_registry},
};
use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1};

#[derive(Default)]
struct Panel {
    connector: String,
    name: String,
    current_mode: [i32; 2],
    position: Option<[i32; 2]>,
    logical_size: Option<[i32; 2]>,
    orientation: u16,
    scale: i32,
}

impl Panel {
    fn into_output(self, single: bool) -> Option<Output> {
        let mut pixels = self.current_mode;
        if self.orientation == 90 || self.orientation == 270 {
            pixels.swap(0, 1);
        }
        let [x, y] = self.position.or(single.then_some([0, 0]))?;
        let [w, h] = self
            .logical_size
            .or_else(|| single.then(|| pixels.map(|size| size / self.scale.max(1))))?;
        if w <= 0 || h <= 0 || self.connector.is_empty() {
            return None;
        }
        // wl_output.scale is an integer buffer scale; xdg-output logical size
        // also describes fractional compositor scaling.
        let scale = (100. * f64::from(pixels[0]) / f64::from(w))
            .round()
            .clamp(100., 500.) as u32;
        Some(Output {
            name: if self.name.is_empty() {
                self.connector.clone()
            } else {
                self.name
            },
            id: self.connector,
            pixels,
            logical: [x, y, w, h],
            scale,
            orientation: self.orientation,
            // Core Wayland has no primary-output designation. In automatic
            // selection arrange() prefers the output at the logical origin.
            primary: false,
        })
    }
}

#[derive(Default)]
struct State {
    globals: BTreeMap<u32, u32>,
    manager: Option<(u32, u32)>,
    panels: BTreeMap<u32, Panel>,
    done: bool,
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => {
                if interface == wl_output::WlOutput::interface().name {
                    state.globals.insert(name, version);
                } else if interface == zxdg_output_manager_v1::ZxdgOutputManagerV1::interface().name
                {
                    state.manager = Some((name, version));
                }
            }
            wl_registry::Event::GlobalRemove { name } => {
                state.globals.remove(&name);
                state.panels.remove(&name);
                if state.manager.is_some_and(|(id, _)| id == name) {
                    state.manager = None;
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_output::WlOutput, u32> for State {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(panel) = state.panels.get_mut(id) else {
            return;
        };
        match event {
            wl_output::Event::Mode {
                flags: WEnum::Value(flags),
                width,
                height,
                ..
            } if flags.contains(wl_output::Mode::Current) => {
                panel.current_mode = [width, height];
            }
            wl_output::Event::Geometry {
                transform: WEnum::Value(transform),
                ..
            } => {
                // Wayland counts counterclockwise turns, RDP clockwise.
                panel.orientation = ((4 - (transform as u16 % 4)) % 4) * 90;
            }
            wl_output::Event::Scale { factor } => panel.scale = factor,
            wl_output::Event::Name { name } => panel.connector = name,
            wl_output::Event::Description { description } => panel.name = description,
            _ => {}
        }
    }
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, u32> for State {
    fn event(
        state: &mut Self,
        _: &zxdg_output_v1::ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(panel) = state.panels.get_mut(id) else {
            return;
        };
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => panel.position = Some([x, y]),
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                panel.logical_size = Some([width, height])
            }
            zxdg_output_v1::Event::Name { name } => panel.connector = name,
            zxdg_output_v1::Event::Description { description } => panel.name = description,
            _ => {}
        }
    }
}

delegate_noop!(State: ignore zxdg_output_manager_v1::ZxdgOutputManagerV1);
impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.done = true;
    }
}

fn roundtrip(
    conn: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    deadline: Instant,
) -> Option<()> {
    state.done = false;
    conn.display().sync(&queue.handle(), ());
    loop {
        queue.dispatch_pending(state).ok()?;
        if state.done {
            return Some(());
        }
        let interest = match conn.flush() {
            Ok(()) => PollFlags::IN,
            Err(WaylandError::Io(error)) if error.kind() == ErrorKind::WouldBlock => {
                PollFlags::IN | PollFlags::OUT
            }
            Err(_) => return None,
        };
        let timeout = Timespec::try_from(deadline.checked_duration_since(Instant::now())?).ok()?;
        let Some(read) = queue.prepare_read() else {
            continue;
        };
        let mut fds = [PollFd::new(conn, interest)];
        if poll(&mut fds, Some(&timeout)).ok()? == 0 {
            return None;
        }
        if fds[0].revents().contains(PollFlags::IN) {
            read.read().ok()?;
        } else if !fds[0].revents().contains(PollFlags::OUT) {
            return None;
        }
    }
}

pub(super) fn outputs() -> Option<(Vec<Output>, Connection)> {
    // A WAYLAND_SOCKET is a one-shot descriptor owned by the application.
    // Enumeration uses a dedicated connection to the named desktop socket.
    if std::env::var_os("WAYLAND_SOCKET").is_some() {
        return None;
    }
    let conn = Connection::connect_to_env().ok()?;
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let registry = conn.display().get_registry(&qh, ());
    let mut state = State::default();
    let deadline = Instant::now() + Duration::from_millis(500);
    roundtrip(&conn, &mut queue, &mut state, deadline)?;
    let manager = state.manager.map(|(id, version)| {
        registry.bind::<zxdg_output_manager_v1::ZxdgOutputManagerV1, _, _>(
            id,
            version.min(3),
            &qh,
            (),
        )
    });
    for (&id, &version) in &state.globals {
        let output = registry.bind::<wl_output::WlOutput, _, _>(id, version.min(4), &qh, id);
        state.panels.insert(id, Panel::default());
        if let Some(manager) = &manager {
            manager.get_xdg_output(&output, &qh, id);
        }
    }
    roundtrip(&conn, &mut queue, &mut state, deadline)?;
    let single = state.globals.len() == 1;
    let outputs = state
        .panels
        .into_values()
        .map(|p| p.into_output(single))
        .collect::<Option<Vec<_>>>()?;
    Some((outputs, conn))
}
