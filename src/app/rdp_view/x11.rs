//! GPUI 0.2.2 does not expose native X11 handles.
use x11rb::{
    protocol::xproto::{AtomEnum, ConnectionExt as _},
    rust_connection::RustConnection,
};
pub(super) fn focused_window(connection: &RustConnection) -> Option<u32> {
    // GPUI cannot return a raw window handle on X11. Require our focused
    // client window, and never grab another process's pointer.
    let window = connection.get_input_focus().ok()?.reply().ok()?.focus;
    let pid = connection
        .intern_atom(true, b"_NET_WM_PID")
        .ok()?
        .reply()
        .ok()?
        .atom;
    let owner = connection
        .get_property(false, window, pid, AtomEnum::CARDINAL, 0, 1)
        .ok()?
        .reply()
        .ok()?;
    if owner.value32()?.next()? != std::process::id() {
        return None;
    }
    Some(window)
}
