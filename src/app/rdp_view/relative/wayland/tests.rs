use super::*;
use std::{io::Write, os::unix::net::UnixStream};
use wayland_client::protocol::wl_compositor::WlCompositor;

struct Host;
delegate_noop!(Host: ignore wl_registry::WlRegistry);
delegate_noop!(Host: ignore WlCompositor);
delegate_noop!(Host: ignore WlSurface);

// A socket peer exercises libwayland's event decoding and the actual lock
// lifecycle, with no compositor, live pointer or permission dialog.
fn event(socket: &mut UnixStream, id: u32, opcode: u32, payload: &[u32]) {
    let header = [id, ((payload.len() as u32 + 2) << 18) | opcode];
    let packet = header
        .iter()
        .chain(payload)
        .flat_map(|v| v.to_ne_bytes())
        .collect::<Vec<_>>();
    socket.write_all(&packet).unwrap();
}

fn read(lock: &mut Lock) -> Option<Vec<RelativeMouse>> {
    lock.connection.prepare_read().unwrap().read().unwrap();
    lock.poll()
}

#[test]
fn relative_mouse_wayland_requires_a_lock_and_uses_only_unaccelerated_samples() {
    let (client, mut socket) = UnixStream::pair().unwrap();
    let host = Connection::from_socket(client).unwrap();
    let queue = host.new_event_queue::<Host>();
    let handle = queue.handle();
    let registry = host.display().get_registry(&handle, ());
    let compositor = registry.bind::<WlCompositor, _, _>(1, 4, &handle, ());
    let surface = compositor.create_surface(&handle, ());
    let surface_id = surface.id().protocol_id();
    let mut lock = Lock::from_surface(host.clone(), surface.clone()).unwrap();
    assert!(Lock::from_surface(host.clone(), surface).is_none());
    for (name, interface, version) in [
        (2, "wl_seat", 5),
        (3, "zwp_relative_pointer_manager_v1", 1),
        (4, "zwp_pointer_constraints_v1", 1),
    ] {
        let mut payload = vec![name, interface.len() as u32 + 1];
        let mut string = interface.as_bytes().to_vec();
        string.resize((string.len() + 1).next_multiple_of(4), 0);
        payload.extend(
            string
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(u32::from_ne_bytes),
        );
        payload.push(version);
        event(&mut socket, lock.registry.id().protocol_id(), 0, &payload);
    }
    assert!(read(&mut lock).unwrap().is_empty());
    let seat = lock.state.seats[0].1.id().protocol_id();
    event(&mut socket, seat, 0, &[1]);
    assert!(read(&mut lock).unwrap().is_empty());
    let pointer = lock.state.seats[0].2.as_ref().unwrap().id().protocol_id();
    event(&mut socket, pointer, 0, &[1, surface_id, 0, 0]);
    assert!(read(&mut lock).unwrap().is_empty());
    let (constraint, raw, _) = lock.state.pair.as_ref().unwrap();
    let constraint = constraint.id().protocol_id();
    let raw = raw.id().protocol_id();
    let sample = [0, 1000, 200 * 256, 300 * 256, (-2i32 * 256) as u32, 3 * 256];
    event(&mut socket, raw, 0, &sample);
    assert!(read(&mut lock).unwrap().is_empty());
    event(&mut socket, constraint, 0, &[]);
    event(&mut socket, raw, 0, &sample);
    assert_eq!(
        read(&mut lock).unwrap(),
        [RelativeMouse::Move { dx: -2, dy: 3 }]
    );
    event(&mut socket, constraint, 1, &[]);
    assert!(read(&mut lock).is_none());
    drop(lock);
    assert!(!OWNED.get());
}
