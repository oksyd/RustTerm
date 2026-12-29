//! Texture geometry shared by the remote desktop and VM console.
use gpui::{Bounds, Pixels, Point, RenderImage, Window, point};
use std::sync::Arc;

// The atlas samples linearly without per-image UV clamping. Repeat the outer
// texels so magnification cannot sample another tile. GPUI consumes BGRA.
pub(in crate::app) fn padded_bgra(
    dimensions: gpui::Size<u16>,
    mut append_row: impl FnMut(u16, &mut Vec<u8>),
) -> Option<image::RgbaImage> {
    let width = u32::from(dimensions.width) + 2;
    let height = u32::from(dimensions.height) + 2;
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    let last = dimensions.height - 1;
    for y in std::iter::once(0)
        .chain(0..=last)
        .chain(std::iter::once(last))
    {
        let start = pixels.len();
        pixels.extend_from_slice(&[0; 4]);
        append_row(y, &mut pixels);
        pixels.copy_within(start + 4..start + 8, start);
        pixels.extend_from_within(pixels.len() - 4..);
    }
    image::RgbaImage::from_raw(width, height, pixels)
}

// An image may have been painted in a synchronous draw that GPUI has not yet
// submitted. In particular, Blade queues atlas uploads until submission and
// reuses texture IDs after drop_image. Removing an image immediately can make
// those queued uploads target a different texture. Keep every retired batch
// alive through an intervening submission, including consecutive redraws.
pub(in crate::app) fn retire_images(window: &Window, images: Vec<Arc<RenderImage>>) {
    if images.is_empty() {
        return;
    }
    window.on_next_frame(move |window, _| {
        // GPUI presents a pending draw after these callbacks even when the
        // window is clean. The following callback runs after that submission.
        window.on_next_frame(move |window, _| {
            for image in images {
                let _ = window.drop_image(image);
            }
        });
    });
}

pub(in crate::app) fn tile_bounds(
    region: Bounds<u16>,
    desktop: Bounds<Pixels>,
    dimensions: (u16, u16),
    device_scale: f32,
) -> Bounds<Pixels> {
    // Transform shared edges from desktop coordinates, rather than accumulating
    // rounded tile widths: neighboring tiles must meet at fractional fit scales.
    let map = |point: Point<u16>| {
        let logical = desktop.origin
            + gpui::point(
                desktop.size.width * (f32::from(point.x) / f32::from(dimensions.0)),
                desktop.size.height * (f32::from(point.y) / f32::from(dimensions.1)),
            );
        (logical * device_scale).map(|coordinate| coordinate.round()) / device_scale
    };
    Bounds::from_corners(map(region.origin), map(region.bottom_right()))
}

pub(in crate::app) fn padded_tile_bounds(
    core: Bounds<Pixels>,
    dimensions: gpui::Size<u16>,
) -> Bounds<Pixels> {
    let gutter = point(
        core.size.width / f32::from(dimensions.width),
        core.size.height / f32::from(dimensions.height),
    );
    Bounds::from_corners(core.origin - gutter, core.bottom_right() + gutter)
}

pub(in crate::app) fn paint_tile(
    window: &mut Window,
    core: Bounds<Pixels>,
    dimensions: gpui::Size<u16>,
    image: Arc<RenderImage>,
) -> anyhow::Result<()> {
    // GPUI crops the atlas entry to the visible subtexture before snapping
    // the destination. A fractional gutter must not take up a screen pixel.
    window.paint_image(
        core,
        padded_tile_bounds(core, dimensions),
        Default::default(),
        image,
        0,
        false,
    )
}
