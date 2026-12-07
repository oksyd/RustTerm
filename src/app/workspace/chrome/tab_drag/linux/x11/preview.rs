use crate::app::workspace::chrome::tab_drag::preview::{PreviewImage, offset_in_axis};
use anyhow::{Context, Result};
use x11rb::{
    connection::Connection,
    image::{Image, PixelLayout},
    protocol::{
        randr::ConnectionExt as _,
        shape::{ConnectionExt as _, SK, SO},
        xproto::{
            AtomEnum, ClipOrdering, ConfigureWindowAux, ConnectionExt as _, CreateGCAux,
            CreateWindowAux, GcontextWrapper, PixmapWrapper, PropMode, QueryPointerReply,
            Rectangle, WindowClass, WindowWrapper,
        },
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

pub(super) struct Overlay {
    pub(super) window: u32,
    width: i32,
    height: i32,
    gap: (i32, i32),
    monitors: Vec<[i32; 4]>,
}

impl Overlay {
    pub(super) fn follow(&self, conn: &RustConnection, pointer: &QueryPointerReply) -> Result<()> {
        let (x, y) = (i32::from(pointer.root_x), i32::from(pointer.root_y));
        let Some(&[left, top, right, bottom]) = self
            .monitors
            .iter()
            .find(|&&[l, t, r, b]| (l..r).contains(&x) && (t..b).contains(&y))
        else {
            return Ok(());
        };
        let x = offset_in_axis(x, self.gap.0, self.width, left, right);
        let y = offset_in_axis(y, self.gap.1, self.height, top, bottom);
        conn.configure_window(self.window, &ConfigureWindowAux::new().x(x).y(y))?;
        Ok(())
    }
}

fn monitors(conn: &RustConnection, root: u32) -> Result<Vec<[i32; 4]>> {
    let geometry = conn.get_geometry(root)?;
    let mut regions: Vec<_> = conn
        .randr_get_monitors(root, true)
        .ok()
        .and_then(|request| request.reply().ok())
        .into_iter()
        .flat_map(|r| r.monitors)
        .map(|m| {
            let (x, y) = (i32::from(m.x), i32::from(m.y));
            [x, y, x + i32::from(m.width), y + i32::from(m.height)]
        })
        .collect();
    // Older RandR servers may report only the virtual screen.
    let root = geometry.reply()?;
    regions.push([0, 0, i32::from(root.width), i32::from(root.height)]);
    Ok(regions)
}

pub(super) fn open(
    conn: &RustConnection,
    root: u32,
    badge: &PreviewImage,
    scale: f32,
) -> Result<Overlay> {
    let setup = conn.setup();
    let screen = setup
        .roots
        .iter()
        .find(|s| s.root == root)
        .context("X11 root screen")?;
    let visual = screen
        .allowed_depths
        .iter()
        .flat_map(|d| &d.visuals)
        .find(|v| v.visual_id == screen.root_visual)
        .context("X11 root visual")?;
    let layout = PixelLayout::from_visual_type(*visual)?;
    let (width, height) = (badge.width.try_into()?, badge.height.try_into()?);
    let mut image = Image::allocate_native(width, height, screen.root_depth, setup)?;
    let shape = paint(badge, &mut image, layout);
    let pixmap = PixmapWrapper::create_pixmap(conn, screen.root_depth, root, width, height)?;
    let gc = GcontextWrapper::create_gc(conn, pixmap.pixmap(), &CreateGCAux::new())?;
    for request in image.put(conn, pixmap.pixmap(), gc.gcontext(), 0, 0)? {
        request.check()?;
    }
    let window = WindowWrapper::create_window(
        conn,
        screen.root_depth,
        root,
        0,
        0,
        width,
        height,
        0,
        WindowClass::INPUT_OUTPUT,
        screen.root_visual,
        &CreateWindowAux::new()
            .override_redirect(1)
            .background_pixmap(pixmap.pixmap()),
    )?;
    let id = window.window();
    let wm_type = conn.intern_atom(false, b"_NET_WM_WINDOW_TYPE")?;
    let dnd = conn.intern_atom(false, b"_NET_WM_WINDOW_TYPE_DND")?;
    conn.change_property32(
        PropMode::REPLACE,
        id,
        wm_type.reply()?.atom,
        AtomEnum::ATOM,
        &[dnd.reply()?.atom],
    )?;
    // An empty input region keeps the original implicit button grab and lets
    // QueryPointer see the target beneath the badge when windows overlap.
    conn.shape_rectangles(SO::SET, SK::INPUT, ClipOrdering::UNSORTED, id, 0, 0, &[])?
        .check()?;
    conn.shape_rectangles(
        SO::SET,
        SK::BOUNDING,
        ClipOrdering::Y_SORTED,
        id,
        0,
        0,
        &shape,
    )?
    .check()?;
    let overlay = Overlay {
        window: id,
        width: i32::from(width),
        height: i32::from(height),
        gap: ((scale * 12.).round() as i32, (scale * 16.).round() as i32),
        monitors: monitors(conn, root)?,
    };
    overlay.follow(conn, &conn.query_pointer(root)?.reply()?)?;
    conn.map_window(id)?.check()?;
    window.into_window();
    Ok(overlay)
}

fn paint(badge: &PreviewImage, image: &mut Image<'_>, layout: PixelLayout) -> Vec<Rectangle> {
    let mut shape: Vec<Rectangle> = Vec::new();
    for (y, row) in badge
        .pixels
        .chunks_exact(usize::from(image.width()) * 4)
        .enumerate()
    {
        for (x, &[blue, green, red, alpha]) in row.as_chunks::<4>().0.iter().enumerate() {
            let alpha = u32::from(alpha);
            if alpha < 128 {
                continue;
            }
            // A Shape window also works without a compositing manager. Restore
            // straight color at the edge where translucent pixels become opaque.
            let channel = |v: u8| (u32::from(v) * u32::from(u16::MAX) / alpha) as u16;
            image.put_pixel(
                x as u16,
                y as u16,
                layout.encode((channel(red), channel(green), channel(blue))),
            );
            if let Some(run) = shape.last_mut()
                && run.y == y as i16
                && i32::from(run.x) + i32::from(run.width) == x as i32
            {
                run.width += 1;
            } else {
                shape.push(Rectangle {
                    x: x as i16,
                    y: y as i16,
                    width: 1,
                    height: 1,
                });
            }
        }
    }
    shape
}
