use super::*;
use x11rb::{
    connection::Connection,
    protocol::xproto::{AtomEnum, ConnectionExt},
    rust_connection::RustConnection,
};

mod preview;

pub(in crate::app::workspace::chrome::tab_drag) struct Pointer {
    connection: RustConnection,
    root: u32,
    pid: u32,
    preview: Option<preview::Overlay>,
}

impl Pointer {
    pub(super) fn new() -> Option<Self> {
        let (connection, screen) = x11rb::connect(None).ok()?;
        let root = connection.setup().roots.get(screen)?.root;
        let pid = connection
            .intern_atom(false, b"_NET_WM_PID")
            .ok()?
            .reply()
            .ok()?
            .atom;
        Some(Self {
            connection,
            root,
            pid,
            preview: None,
        })
    }

    pub(super) fn begin_preview(&mut self, image: &PreviewImage, scale: f32) -> bool {
        self.end_preview();
        self.preview = preview::open(&self.connection, self.root, image, scale).ok();
        self.preview_visible()
    }

    pub(super) fn preview_visible(&self) -> bool {
        self.preview.is_some()
    }

    pub(super) fn end_preview(&mut self) {
        if let Some(overlay) = self.preview.take() {
            let _ = self.connection.destroy_window(overlay.window);
            let _ = self.connection.flush();
        }
    }

    pub(super) fn target(&self, strips: &HashMap<WindowId, Strip>) -> Option<NativeTarget> {
        // Walk the actual pointer child (including WM decorations), so a
        // different application's overlapping window never accepts a tab.
        let pointer = self
            .connection
            .query_pointer(self.root)
            .ok()?
            .reply()
            .ok()?;
        if let Some(overlay) = &self.preview {
            let _ = overlay.follow(&self.connection, &pointer);
            let _ = self.connection.flush();
        }
        let mut xid = pointer.child;
        for _ in 0..12 {
            if xid == 0 {
                break;
            }
            let where_ = self.connection.query_pointer(xid).ok()?;
            let pid = self
                .connection
                .get_property(false, xid, self.pid, AtomEnum::CARDINAL, 0, 1)
                .ok()?;
            let class = self
                .connection
                .get_property(false, xid, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 64)
                .ok()?;
            let where_ = where_.reply().ok()?;
            let pid = pid.reply().ok()?;
            let class = class.reply().ok()?;
            if pid.value32().and_then(|mut p| p.next()) == Some(std::process::id()) {
                let name = std::str::from_utf8(class.value.split(|b| *b == 0).next()?).ok()?;
                let strip = if name == "io.rustterm.RustTerm" {
                    strips
                        .values()
                        .find(|s| s.handle.downcast::<Workspace>().is_some())
                } else {
                    let id = name
                        .strip_prefix("io.rustterm.RustTerm.tab-")?
                        .parse::<u64>()
                        .ok()?;
                    strips
                        .values()
                        .find(|s| s.handle.window_id().as_u64() == id)
                }?;
                return Some(NativeTarget::Workspace(
                    strip.handle.window_id(),
                    point(
                        px(f32::from(where_.win_x) / strip.scale),
                        px(f32::from(where_.win_y) / strip.scale),
                    ),
                ));
            }
            xid = where_.child;
        }
        Some(NativeTarget::Outside)
    }
}
