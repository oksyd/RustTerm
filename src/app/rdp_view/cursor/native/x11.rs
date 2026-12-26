//! Hide only this window's pointer while the remote cursor is drawn in software.
//! XFixesHideCursor would affect the entire screen, including other applications.
use gpui::Window;
use x11rb::{
    connection::Connection,
    protocol::xproto::{ChangeWindowAttributesAux, ConnectionExt, CreateGCAux, Rectangle},
    rust_connection::RustConnection,
};

pub(super) struct Cursor {
    connection: RustConnection,
    window: u32,
    transparent: u32,
    hidden: bool,
}

impl Cursor {
    pub fn new(window: &Window) -> Option<Self> {
        let window = crate::app::window_controls::x11_handle(window)?;
        let (connection, _) = x11rb::connect(None).ok()?;
        let bitmap = connection.generate_id().ok()?;
        let gc = connection.generate_id().ok()?;
        let transparent = connection.generate_id().ok()?;
        connection.create_pixmap(1, bitmap, window, 1, 1).ok()?;
        connection
            .create_gc(gc, bitmap, &CreateGCAux::new().foreground(0))
            .ok()?;
        let pixel = Rectangle {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        };
        connection.poly_fill_rectangle(bitmap, gc, &[pixel]).ok()?;
        connection
            .create_cursor(transparent, bitmap, bitmap, 0, 0, 0, 0, 0, 0, 0, 0)
            .ok()?;
        connection.free_gc(gc).ok()?;
        connection.free_pixmap(bitmap).ok()?;
        Some(Self {
            connection,
            window,
            transparent,
            hidden: false,
        })
    }

    pub fn hide(&mut self, hidden: bool) {
        if hidden == self.hidden {
            return;
        }
        let cursor = if hidden {
            self.transparent
        } else {
            x11rb::NONE
        };
        let attrs = ChangeWindowAttributesAux::new().cursor(cursor);
        if self
            .connection
            .change_window_attributes(self.window, &attrs)
            .is_ok()
            && self.connection.flush().is_ok()
        {
            self.hidden = hidden;
        }
    }
}

impl Drop for Cursor {
    fn drop(&mut self) {
        self.hide(false);
    }
}
