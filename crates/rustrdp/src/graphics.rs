//! Bounded bitmap decoding and software pointer composition.

mod bitmap;
mod damage;
pub(crate) mod gdi;
pub(crate) mod nscodec;
pub(crate) mod planar;
mod pointer;
mod rle;
mod surface;
#[cfg(feature = "graphics")]
mod video;

use std::{collections::BTreeMap, sync::Arc};

use crate::{Error, Limits, Result, wire::Reader};
pub use pointer::Shape as PointerShape;
use pointer::Shape;

pub(crate) use surface::FrameMarker;

pub(crate) type SurfaceCallback<'a> = dyn FnMut(FrameMarker, &mut Graphics) -> Result<()> + 'a;

pub use damage::Damage;
pub(crate) use damage::DamageRegions;

/// Distinct key spaces used by MS-RDPEGFX and MS-RDPEGDI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BitmapOrigin {
    /// Graphics Pipeline Extension cache.
    #[default]
    Graphics,
    /// Classic revision 2 bitmap cache 2, tagged with the negotiated desktop depth.
    Classic(u16),
}

/// One persistent desktop bitmap. Its cache key is opaque and server supplied.
/// Pixel contents can contain sensitive desktop data.
#[derive(Default)]
pub struct CachedBitmap {
    /// The cache type is part of the key space.
    pub origin: BitmapOrigin,
    /// Server cache key, unchanged between export and import.
    pub key: u64,
    /// Width in pixels.
    pub width: u16,
    /// Height in pixels.
    pub height: u16,
    /// Top-down, tightly packed BGRA pixels.
    pub pixels: Vec<u8>,
}

/// A pointer update, with its transport header already removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PointerKind {
    Default,
    Hidden,
    Position,
    Color,
    Cached,
    New,
    Large,
}

/// The current server-selected cursor image.
#[derive(Clone)]
pub enum Pointer {
    /// Use the platform's default arrow.
    Default,
    /// Hide the cursor.
    Hidden,
    /// Render this cached shape at the local pointer position.
    Custom(Arc<Shape>),
}

impl PartialEq for Pointer {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Default, Self::Default) | (Self::Hidden, Self::Hidden) => true,
            (Self::Custom(a), Self::Custom(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}
impl Eq for Pointer {}

/// Cursor metadata that can be rendered independently of desktop frames.
#[derive(Clone, PartialEq, Eq)]
pub struct PointerState {
    /// Server-selected image or visibility.
    pub image: Pointer,
    /// Most recently tracked desktop position.
    pub position: (u16, u16),
    /// Changes only when the server requests a pointer position or clips it on resize.
    pub position_revision: u64,
}

#[derive(Default)]
struct Underlay {
    left: usize,
    top: usize,
    width: usize,
    pixels: Vec<u8>,
}

#[cfg(feature = "graphics")]
struct PresentedSurface {
    id: u16,
    target: (u16, u16),
    output: crate::gfx::Rect,
    // Surface-local pixels subsequently overwritten on the desktop.
    overwritten: DamageRegions,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OpenFrame {
    Surface(u32),
    #[cfg(feature = "graphics")]
    Pipeline(u32),
}

/// A top-down, packed BGRA desktop, with optional software pointer composition.
///
/// Obtain this read-only view from [`crate::Session::graphics`]. Its dimensions
/// and pixels remain valid until the session processes another update. Copy only
/// when the renderer needs ownership beyond that point; reading the view itself
/// does not allocate or schedule a redraw.
pub struct Graphics {
    width: u16,
    height: u16,
    limits: Limits,
    pixels: Vec<u8>,
    damage: DamageRegions,
    orders: Option<Box<gdi::State>>,
    frame: Option<OpenFrame>,
    palette: [[u8; 4]; 256],
    indices: Option<Vec<u16>>,
    #[cfg(feature = "graphics")]
    presented_surfaces: Vec<PresentedSurface>,
    #[cfg(all(test, feature = "graphics"))]
    pub(crate) composed_pixels: usize,
    #[cfg(all(test, feature = "graphics"))]
    pub(crate) composed_spans: usize,
    pointer: Pointer,
    pointer_x: u16,
    pointer_y: u16,
    pointer_composition: bool,
    pointer_position_revision: u64,
    pointer_cache: BTreeMap<u16, Arc<Shape>>,
    pointer_cache_bytes: usize,
    underlay: Underlay,
    #[cfg(feature = "graphics")]
    video: video::Layers,
}

impl Graphics {
    pub(crate) fn new(width: u16, height: u16, limits: Limits) -> Result<Self> {
        let mut pixels = Vec::new();
        reset_framebuffer(&mut pixels, width, height, limits)?;
        Ok(Self {
            width,
            height,
            limits,
            pixels,
            damage: DamageRegions::desktop(width, height),
            orders: None,
            frame: None,
            palette: [[0, 0, 0, 255]; 256],
            indices: None,
            #[cfg(feature = "graphics")]
            presented_surfaces: Vec::new(),
            #[cfg(all(test, feature = "graphics"))]
            composed_pixels: 0,
            #[cfg(all(test, feature = "graphics"))]
            composed_spans: 0,
            pointer: Pointer::Default,
            pointer_x: 0,
            pointer_y: 0,
            pointer_composition: true,
            pointer_position_revision: 0,
            pointer_cache: BTreeMap::new(),
            pointer_cache_bytes: 0,
            underlay: Underlay::default(),
            #[cfg(feature = "graphics")]
            video: video::Layers::default(),
        })
    }

    pub(crate) fn resize(&mut self, width: u16, height: u16) -> Result<()> {
        reset_framebuffer(&mut self.pixels, width, height, self.limits)?;
        self.width = width;
        self.height = height;
        self.frame = None;
        if let Some(orders) = self.orders.as_mut() {
            orders.reset_history();
        }
        self.damage = DamageRegions::desktop(width, height);
        self.indices = None;
        #[cfg(feature = "graphics")]
        self.presented_surfaces.clear();
        #[cfg(feature = "graphics")]
        {
            self.video = video::Layers::default();
        }
        self.underlay.pixels.clear();
        if self.pointer_x >= width || self.pointer_y >= height {
            self.pointer_position_revision = self.pointer_position_revision.wrapping_add(1);
        }
        self.pointer_x = self.pointer_x.min(width - 1);
        self.pointer_y = self.pointer_y.min(height - 1);
        self.draw_pointer();
        Ok(())
    }

    /// Desktop width in pixels.
    pub fn width(&self) -> u16 {
        self.width
    }
    /// Desktop height in pixels.
    pub fn height(&self) -> u16 {
        self.height
    }
    /// Packed top-down BGRA pixels, with a row stride of `width() * 4` bytes.
    /// The buffer length is exactly `width() * height() * 4` bytes.
    pub fn pixels(&self) -> &[u8] {
        #[cfg(feature = "graphics")]
        if let Some(pixels) = &self.video.pixels {
            return pixels;
        }
        &self.pixels
    }
    /// Whether the renderer should hide its local pointer over the remote image.
    ///
    /// When composition is enabled, the pointer is included in [`Self::pixels`].
    /// Otherwise the renderer must draw [`Self::pointer`] separately.
    /// This also returns `true` when the server explicitly hides the pointer.
    /// A server request for the system default pointer returns `false`.
    pub fn hide_local_pointer(&self) -> bool {
        !matches!(self.pointer, Pointer::Default)
    }

    /// Current pointer metadata, retaining cached shape storage without copying pixels.
    pub fn pointer(&self) -> PointerState {
        PointerState {
            image: self.pointer.clone(),
            position: (self.pointer_x, self.pointer_y),
            position_revision: self.pointer_position_revision,
        }
    }

    pub(crate) fn set_pointer_composition(&mut self, enabled: bool) {
        if self.pointer_composition == enabled {
            return;
        }
        self.restore_pointer();
        self.pointer_composition = enabled;
        self.draw_pointer();
    }

    pub(crate) fn pointer_position(&self) -> (u16, u16) {
        (self.pointer_x, self.pointer_y)
    }

    /// Accumulated desktop changes since the previous frame callback or
    /// [explicit damage read](crate::Session::take_graphics_damage). During a
    /// frame callback these regions belong to the frame at its END marker.
    pub fn damage_regions(&self) -> &[Damage] {
        self.damage.regions()
    }

    pub(crate) fn take_damage(&mut self) -> Option<Damage> {
        let bounds = self.damage_bounds();
        self.clear_damage();
        bounds
    }

    pub(crate) fn damage_bounds(&self) -> Option<Damage> {
        self.damage.bounds()
    }

    pub(crate) fn clear_damage(&mut self) {
        self.damage.clear();
    }

    pub(crate) fn frame_in_progress(&self) -> bool {
        self.frame.is_some()
    }

    pub(crate) fn cancel_frame(&mut self) {
        self.frame = None;
    }

    #[cfg(feature = "graphics")]
    pub(crate) fn close_graphics_channel(&mut self) {
        if matches!(self.frame, Some(OpenFrame::Pipeline(_))) {
            self.frame = None;
        }
        self.presented_surfaces.clear();
    }

    #[cfg(feature = "graphics")]
    pub(crate) fn begin_frame(&mut self, id: u32) -> Result<()> {
        if self.frame.is_some() {
            return Err(Error::Invalid("overlapping graphics frames"));
        }
        self.frame = Some(OpenFrame::Pipeline(id));
        Ok(())
    }

    #[cfg(feature = "graphics")]
    pub(crate) fn end_frame(&mut self, id: u32) -> Result<()> {
        if self.frame != Some(OpenFrame::Pipeline(id)) {
            return Err(Error::Invalid("graphics frame identifier"));
        }
        self.frame = None;
        Ok(())
    }

    #[cfg(feature = "graphics")]
    pub(crate) fn resize_output(&mut self, width: u16, height: u16) -> Result<()> {
        let frame = self.frame;
        self.resize(width, height)?;
        self.frame = frame;
        Ok(())
    }

    #[cfg(feature = "graphics")]
    pub(crate) fn has_presented_surface(&self, id: u16) -> bool {
        self.presented_surfaces
            .iter()
            .any(|surface| surface.id == id)
    }

    #[cfg(feature = "graphics")]
    pub(crate) fn forget_surface(&mut self, id: u16) {
        self.presented_surfaces.retain(|surface| surface.id != id);
    }

    #[cfg(feature = "graphics")]
    fn record_overwrite(&mut self, area: Damage, source: Option<u16>) {
        let rect = crate::gfx::Rect::from(area);
        for surface in &mut self.presented_surfaces {
            if Some(surface.id) != source
                && let Some(overlap) = surface.output.intersect(rect)
            {
                surface.overwritten.add(Damage {
                    x: overlap.left - surface.output.left,
                    y: overlap.top - surface.output.top,
                    ..Damage::from(overlap)
                });
            }
        }
    }

    #[cfg(feature = "graphics")]
    pub(crate) fn compose(
        &mut self,
        id: u16,
        pixels: &[u8],
        surface_width: usize,
        damage: &mut DamageRegions,
        output: &crate::gfx::OutputMapping,
    ) -> bool {
        let origin = output.origin;
        if origin.0 >= usize::from(self.width) || origin.1 >= usize::from(self.height) {
            self.forget_surface(id);
            return false;
        }
        let (left, top) = (origin.0 as u16, origin.1 as u16);
        let visible = crate::gfx::Rect {
            left: 0,
            top: 0,
            right: output.target.0.min(self.width - left),
            bottom: output.target.1.min(self.height - top),
        };
        let mapping = crate::gfx::Rect {
            left,
            top,
            right: left + visible.right,
            bottom: top + visible.bottom,
        };
        // MS-RDPEGFX 3.3.5.12 requires the complete mapped image at END.
        // Restore its overwritten pixels along with the new drawing orders.
        let full = Damage::from(visible);
        let mut scaled_damage = output.scale.as_ref().map(|scale| scale.project(damage));
        let damage = scaled_damage.as_mut().unwrap_or(damage);
        let regions = if let Some(surface) = self.presented_surfaces.iter_mut().find(|surface| {
            surface.id == id && surface.output == mapping && surface.target == output.target
        }) {
            for &rect in surface.overwritten.regions() {
                damage.add(rect);
            }
            surface.overwritten.clear();
            damage.regions()
        } else {
            self.forget_surface(id);
            self.presented_surfaces.push(PresentedSurface {
                id,
                target: output.target,
                output: mapping,
                overwritten: DamageRegions::default(),
            });
            std::slice::from_ref(&full)
        };
        let mut regions = regions
            .iter()
            .filter_map(|&region| crate::gfx::Rect::from(region).intersect(visible))
            .peekable();
        if regions.peek().is_none() {
            return false;
        }
        self.restore_pointer();
        let desktop_width = usize::from(self.width);
        for rect in regions {
            let x = origin.0 + usize::from(rect.left);
            let y = origin.1 + usize::from(rect.top);
            let width = rect.width();
            let height = rect.height();
            // Consecutive scanlines are contiguous in both buffers only at full width.
            let (spans, span_len) =
                if output.scale.is_none() && width == surface_width && width == desktop_width {
                    (1, width * height)
                } else {
                    (height, width)
                };
            for row in 0..spans {
                #[cfg(test)]
                {
                    self.composed_spans += 1;
                    self.composed_pixels += span_len;
                }
                let destination = (y + row) * desktop_width + x;
                let dst =
                    &mut self.pixels.as_chunks_mut::<4>().0[destination..destination + span_len];
                let src = pixels.as_chunks::<4>().0;
                let sx = usize::from(rect.left);
                let sy = usize::from(rect.top) + row;
                if let Some(scale) = &output.scale {
                    scale.row(src, surface_width, sx, sy, dst);
                } else {
                    let source = sy * surface_width + sx;
                    copy_opaque_pixels(dst, &src[source..source + span_len]);
                }
                if let Some(indices) = &mut self.indices {
                    indices[destination..destination + span_len].fill(256);
                }
            }
            let area = Damage {
                x: x as u16,
                y: y as u16,
                ..Damage::from(rect)
            };
            self.record_overwrite(area, Some(id));
            self.damage.add(area);
        }
        self.draw_layers();
        true
    }

    fn mark_damage(&mut self, x: usize, y: usize, width: usize, height: usize) {
        let right = x.saturating_add(width).min(usize::from(self.width));
        let bottom = y.saturating_add(height).min(usize::from(self.height));
        if x < right && y < bottom {
            self.damage.add(Damage {
                x: x as u16,
                y: y as u16,
                width: (right - x) as u16,
                height: (bottom - y) as u16,
            });
        }
    }

    /// Decodes TS_UPDATE_BITMAP_DATA, including updateType and rectangle count.
    /// Invalid updates leave the framebuffer and pointer unchanged.
    pub(crate) fn bitmap_update(&mut self, data: &[u8]) -> Result<bool> {
        let images = bitmap::update(data, self.limits)?;
        Ok(self.apply_bitmaps(images))
    }

    fn apply_bitmaps<'a>(&mut self, images: impl IntoIterator<Item = bitmap::Bitmap<'a>>) -> bool {
        let mut changed = false;
        let desktop_width = usize::from(self.width);
        let desktop_height = usize::from(self.height);
        for image in images {
            let width = image
                .visible_width
                .min(desktop_width.saturating_sub(image.left));
            let height = image
                .visible_height
                .min(desktop_height.saturating_sub(image.top));
            if width == 0 || height == 0 {
                continue;
            }
            if !changed {
                self.restore_pointer();
            }
            if image.indexed() && self.indices.is_none() {
                self.indices = Some(vec![256; desktop_width * desktop_height]);
            }
            for y in 0..height {
                let destination = (image.top + y) * desktop_width + image.left;
                let row = destination..destination + width;
                image.paint_row(
                    y,
                    &mut self.pixels.as_chunks_mut::<4>().0[row.clone()],
                    self.indices.as_mut().map(|indices| &mut indices[row]),
                    &self.palette,
                );
            }
            let area = Damage {
                x: image.left as u16,
                y: image.top as u16,
                width: width as u16,
                height: height as u16,
            };
            #[cfg(feature = "graphics")]
            self.record_overwrite(area, None);
            self.damage.add(area);
            changed = true;
        }
        if changed {
            self.draw_layers();
        }
        changed
    }

    /// Decodes TS_UPDATE_PALETTE_DATA, including updateType and padding.
    pub(crate) fn palette_update(&mut self, data: &[u8]) -> Result<bool> {
        let mut input = Reader::new(data);
        if input.u16_le()? != 2 {
            return Err(Error::Invalid("palette update type"));
        }
        input.skip(2)?;
        let count = input.u32_le()? as usize;
        if count == 0 || count > 256 {
            return Err(Error::Invalid("palette entry count"));
        }
        let entries = input.take(count * 3)?;
        if !input.is_empty() {
            return Err(Error::Invalid("trailing palette data"));
        }
        // Index 256 denotes a direct-color pixel and never changes with the palette.
        let mut changed_entries = [false; 257];
        for (i, (target, rgb)) in self
            .palette
            .iter_mut()
            .zip(entries.as_chunks::<3>().0.iter())
            .enumerate()
        {
            let color = [rgb[2], rgb[1], rgb[0], 255];
            changed_entries[i] = *target != color;
            *target = color;
        }
        if !changed_entries.contains(&true) {
            return Ok(false);
        }
        if let Some(orders) = &mut self.orders {
            orders.palette_changed();
        }
        let Some(indices) = &self.indices else {
            return Ok(false);
        };
        let width = usize::from(self.width);
        let updated = |&index: &u16| changed_entries[usize::from(index)];
        let cursor = &self.underlay;
        let repaint_cursor = !cursor.pixels.is_empty()
            && (0..cursor.pixels.len() / (4 * cursor.width)).any(|y| {
                let start = (cursor.top + y) * width + cursor.left;
                indices[start..start + cursor.width].iter().any(updated)
            });
        #[cfg(feature = "graphics")]
        let repaint_cursor = repaint_cursor || self.video.pixels.is_some();
        if repaint_cursor {
            self.restore_pointer();
        }
        let mut changed = false;
        if let Some(indices) = &self.indices {
            for (y, (indices, pixels)) in indices
                .chunks_exact(width)
                .zip(self.pixels.as_chunks_mut::<4>().0.chunks_exact_mut(width))
                .enumerate()
            {
                let mut left = width;
                let mut end = 0;
                for (x, &index) in indices
                    .iter()
                    .enumerate()
                    .filter(|(_, index)| updated(index))
                {
                    pixels[x] = self.palette[usize::from(index)];
                    left = left.min(x);
                    end = x + 1;
                }
                if end > left {
                    self.damage.add(Damage {
                        x: left as u16,
                        y: y as u16,
                        width: (end - left) as u16,
                        height: 1,
                    });
                    changed = true;
                }
            }
        }
        if repaint_cursor {
            self.draw_layers();
        }
        Ok(changed)
    }

    /// Applies a pointer update and reports changes to pixels or cursor visibility.
    pub(crate) fn pointer_update(&mut self, kind: PointerKind, data: &[u8]) -> Result<bool> {
        let pointer = match kind {
            PointerKind::Default | PointerKind::Hidden => {
                if !data.is_empty() {
                    return Err(Error::Invalid("system pointer payload"));
                }
                if kind == PointerKind::Default {
                    Pointer::Default
                } else {
                    Pointer::Hidden
                }
            }
            PointerKind::Position => {
                let mut input = Reader::new(data);
                let x = input.u16_le()?;
                let y = input.u16_le()?;
                if !input.is_empty() {
                    return Err(Error::Invalid("pointer position length"));
                }
                self.pointer_position_revision = self.pointer_position_revision.wrapping_add(1);
                return self.move_pointer(x, y);
            }
            PointerKind::Cached => {
                let mut input = Reader::new(data);
                let index = input.u16_le()?;
                if !input.is_empty() {
                    return Err(Error::Invalid("cached pointer length"));
                }
                let shape = self
                    .pointer_cache
                    .get(&index)
                    .ok_or(Error::Invalid("uncached pointer index"))?;
                Pointer::Custom(Arc::clone(shape))
            }
            PointerKind::Color | PointerKind::New | PointerKind::Large => {
                let (index, shape) = Shape::decode(kind, data, self.limits, &self.palette)?;
                Pointer::Custom(self.cache_pointer(index, shape)?)
            }
        };
        if self.pointer == pointer {
            return Ok(false);
        }
        self.restore_pointer();
        self.pointer = pointer;
        self.draw_pointer();
        Ok(self.pointer_composition)
    }

    fn cache_pointer(&mut self, index: u16, shape: Shape) -> Result<Arc<Shape>> {
        let previous = self.pointer_cache.get(&index);
        // Compare decoded shapes so indexed colors reflect the current palette.
        if let Some(cached) = previous
            && **cached == shape
        {
            return Ok(Arc::clone(cached));
        }
        let previous_size = previous.map_or(0, |shape| shape.bytes());
        let cache_bytes = (self.pointer_cache_bytes - previous_size)
            .checked_add(shape.bytes())
            .filter(|size| *size <= self.limits.max_bitmap_bytes)
            .ok_or(Error::Limit("pointer cache allocation"))?;
        let shape = Arc::new(shape);
        self.pointer_cache.insert(index, Arc::clone(&shape));
        self.pointer_cache_bytes = cache_bytes;
        Ok(shape)
    }

    pub(crate) fn move_pointer(&mut self, x: u16, y: u16) -> Result<bool> {
        if (self.pointer_x, self.pointer_y) == (x, y) {
            return Ok(false);
        }
        self.restore_pointer();
        self.pointer_x = x;
        self.pointer_y = y;
        self.draw_pointer();
        Ok(self.pointer_composition && matches!(self.pointer, Pointer::Custom(_)))
    }

    fn draw_layers(&mut self) {
        #[cfg(feature = "graphics")]
        self.video
            .compose(&self.pixels, self.width, self.damage.regions());
        self.draw_pointer();
    }

    fn restore_pointer(&mut self) {
        let underlay = &mut self.underlay;
        if underlay.pixels.is_empty() {
            return;
        }
        let pixels = &mut self.pixels;
        #[cfg(feature = "graphics")]
        let pixels = self.video.pixels.as_mut().unwrap_or(pixels);
        for (y, row) in underlay.pixels.chunks_exact(underlay.width * 4).enumerate() {
            let offset = ((underlay.top + y) * usize::from(self.width) + underlay.left) * 4;
            pixels[offset..offset + row.len()].copy_from_slice(row);
        }
        let (left, top, width, height) = (
            underlay.left,
            underlay.top,
            underlay.width,
            underlay.pixels.len() / (underlay.width * 4),
        );
        // Retain the cursor-sized allocation across mouse moves.
        underlay.pixels.clear();
        self.mark_damage(left, top, width, height);
    }

    fn draw_pointer(&mut self) {
        if !self.pointer_composition {
            return;
        }
        let Pointer::Custom(shape) = &self.pointer else {
            return;
        };
        let origin_x = i32::from(self.pointer_x) - i32::from(shape.hotspot_x);
        let origin_y = i32::from(self.pointer_y) - i32::from(shape.hotspot_y);
        let left = origin_x.max(0) as usize;
        let top = origin_y.max(0) as usize;
        let right = (origin_x + shape.width as i32)
            .min(i32::from(self.width))
            .max(0) as usize;
        let bottom = (origin_y + shape.height as i32)
            .min(i32::from(self.height))
            .max(0) as usize;
        if right <= left || bottom <= top {
            return;
        }
        let underlay = &mut self.underlay;
        underlay.left = left;
        underlay.top = top;
        underlay.width = right - left;
        let pixels = &mut underlay.pixels;
        pixels.clear();
        pixels.reserve((right - left) * (bottom - top) * 4);
        let target = &mut self.pixels;
        #[cfg(feature = "graphics")]
        let target = self.video.pixels.as_mut().unwrap_or(target);
        for y in top..bottom {
            let row = (y * usize::from(self.width) + left) * 4;
            pixels.extend_from_slice(&target[row..row + (right - left) * 4]);
            for x in left..right {
                let source =
                    (y as i32 - origin_y) as usize * shape.width + (x as i32 - origin_x) as usize;
                let destination = (y * usize::from(self.width) + x) * 4;
                shape.composite_pixel(source, &mut target[destination..destination + 4]);
            }
        }
        self.mark_damage(left, top, right - left, bottom - top);
    }
}

// The displayed desktop is opaque; leave the pipeline's source alpha intact.
fn copy_opaque_pixels(target: &mut [[u8; 4]], source: &[[u8; 4]]) {
    for (pixel, &bgra) in target.iter_mut().zip(source) {
        *pixel = (u32::from_le_bytes(bgra) | 0xff00_0000).to_le_bytes();
    }
}

fn reset_framebuffer(pixels: &mut Vec<u8>, width: u16, height: u16, limits: Limits) -> Result<()> {
    const BLACK: [u8; 4] = [0, 0, 0, 255];
    let bytes = limits.frame_bytes(width, height)?;
    if pixels.len() == bytes {
        pixels.as_chunks_mut::<4>().0.fill(BLACK);
    } else {
        let count = bytes / 4;
        let mut buffer = Vec::new();
        buffer
            .try_reserve_exact(count)
            .map_err(|_| Error::Limit("framebuffer allocation"))?;
        buffer.resize(count, BLACK);
        *pixels = buffer.into_flattened();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn bitmap(
        left: u16,
        top: u16,
        width: u16,
        height: u16,
        depth: u16,
        flags: u16,
        data: &[u8],
    ) -> Vec<u8> {
        let mut update = Vec::new();
        for value in [
            1,
            1,
            left,
            top,
            left + width - 1,
            top + height - 1,
            width,
            height,
            depth,
            flags,
            data.len() as u16,
        ] {
            update.extend_from_slice(&value.to_le_bytes());
        }
        update.extend_from_slice(data);
        update
    }

    fn color_pointer(hotspot_x: u16, width: u16, xor: &[u8], and: &[u8]) -> Vec<u8> {
        let mut update = Vec::new();
        for value in [
            0,
            hotspot_x,
            0,
            width,
            1,
            and.len() as u16,
            xor.len() as u16,
        ] {
            update.extend_from_slice(&value.to_le_bytes());
        }
        update.extend_from_slice(xor);
        update.extend_from_slice(and);
        update
    }

    #[test]
    fn resetting_equal_pixel_counts_reuses_storage_and_clears_the_desktop() {
        let limits = Limits {
            max_width: 4,
            ..Limits::default()
        };
        let mut graphics = Graphics::new(4, 2, limits).unwrap();
        let buffer = graphics.pixels().as_ptr();
        for (width, height) in [(4, 2), (2, 4)] {
            graphics.take_damage();
            graphics
                .bitmap_update(&bitmap(1, 1, 1, 1, 24, 0, &[5, 9, 20, 0]))
                .unwrap();
            graphics.resize(width, height).unwrap();
            assert_eq!(graphics.pixels().as_ptr(), buffer);
            assert_eq!((graphics.width(), graphics.height()), (width, height));
            assert!(
                graphics
                    .pixels()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|p| *p == [0, 0, 0, 255])
            );
            assert_eq!(
                graphics.take_damage(),
                Some(Damage {
                    x: 0,
                    y: 0,
                    width,
                    height
                })
            );
        }
        graphics
            .bitmap_update(&bitmap(0, 0, 1, 1, 24, 0, &[5, 9, 20, 0]))
            .unwrap();
        assert!(graphics.resize(8, 1).is_err());
        assert_eq!((graphics.width(), graphics.height()), (2, 4));
        assert_eq!(&graphics.pixels()[..4], &[5, 9, 20, 255]);
    }

    #[test]
    fn damage_accumulates_clipped_updates_and_resets_after_resize() {
        let mut graphics = Graphics::new(8, 5, Limits::default()).unwrap();
        assert_eq!(
            graphics.take_damage(),
            Some(Damage {
                x: 0,
                y: 0,
                width: 8,
                height: 5
            })
        );
        assert_eq!(graphics.take_damage(), None);
        graphics
            .bitmap_update(&bitmap(1, 1, 1, 1, 24, 0, &[1, 2, 3, 0]))
            .unwrap();
        graphics
            .bitmap_update(&bitmap(6, 4, 3, 2, 24, 0, &[0; 24]))
            .unwrap();
        assert_eq!(
            graphics.damage_regions(),
            &[
                Damage {
                    x: 1,
                    y: 1,
                    width: 1,
                    height: 1
                },
                Damage {
                    x: 6,
                    y: 4,
                    width: 2,
                    height: 1
                },
            ]
        );
        assert_eq!(
            graphics.take_damage(),
            Some(Damage {
                x: 1,
                y: 1,
                width: 7,
                height: 4
            })
        );
        assert_eq!(graphics.take_damage(), None);
        assert!(
            !graphics
                .bitmap_update(&bitmap(8, 0, 1, 1, 24, 0, &[0; 4]))
                .unwrap()
        );
        assert_eq!(graphics.take_damage(), None);
        graphics
            .bitmap_update(&bitmap(7, 4, 1, 1, 24, 0, &[0; 4]))
            .unwrap();
        graphics.resize(3, 2).unwrap();
        assert_eq!(
            graphics.take_damage(),
            Some(Damage {
                x: 0,
                y: 0,
                width: 3,
                height: 2
            })
        );
    }

    #[test]
    fn pointer_damage_covers_old_and_new_clipped_bounds() {
        let mut graphics = Graphics::new(8, 2, Limits::default()).unwrap();
        graphics.take_damage();
        let shape = color_pointer(1, 2, &[255; 6], &[0; 2]);
        graphics.pointer_update(PointerKind::Color, &shape).unwrap();
        assert_eq!(
            graphics.take_damage(),
            Some(Damage {
                x: 0,
                y: 0,
                width: 1,
                height: 1
            })
        );
        graphics.move_pointer(4, 1).unwrap();
        assert_eq!(
            graphics.damage_regions(),
            &[
                Damage {
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1
                },
                Damage {
                    x: 3,
                    y: 1,
                    width: 2,
                    height: 1
                },
            ]
        );
        assert_eq!(
            graphics.take_damage(),
            Some(Damage {
                x: 0,
                y: 0,
                width: 5,
                height: 2
            })
        );
        assert!(
            !graphics
                .bitmap_update(&bitmap(8, 0, 1, 1, 24, 0, &[0; 4]))
                .unwrap()
        );
        assert_eq!(graphics.take_damage(), None);
        graphics.move_pointer(12, 1).unwrap();
        assert_eq!(
            graphics.take_damage(),
            Some(Damage {
                x: 3,
                y: 1,
                width: 2,
                height: 1
            })
        );
        assert!(graphics.pointer_update(PointerKind::Hidden, &[]).unwrap());
        assert_eq!(graphics.take_damage(), None);
        assert!(graphics.pointer_update(PointerKind::Default, &[]).unwrap());
        assert_eq!(graphics.take_damage(), None);
    }

    #[test]
    fn raw_bitmaps_respect_padding_orientation_and_clipping() {
        let mut graphics = Graphics::new(2, 2, Limits::default()).unwrap();
        let update = bitmap(
            1,
            0,
            2,
            2,
            24,
            0,
            &[1, 2, 3, 4, 5, 6, 0, 0, 10, 20, 30, 40, 50, 60, 0, 0],
        );
        assert!(graphics.bitmap_update(&update).unwrap());
        assert_eq!(&graphics.pixels()[4..8], &[10, 20, 30, 255]);
        assert_eq!(&graphics.pixels()[12..16], &[1, 2, 3, 255]);
        assert!(
            !graphics
                .bitmap_update(&bitmap(5, 0, 1, 1, 24, 0, &[1, 2, 3, 0]))
                .unwrap()
        );
    }

    #[test]
    fn compressed_bitmaps_decode_through_the_update_header() {
        let mut graphics = Graphics::new(2, 1, Limits::default()).unwrap();
        graphics
            .bitmap_update(&bitmap(0, 0, 2, 1, 16, 0x401, &[0x82, 0, 0xf8, 0xe0, 7]))
            .unwrap();
        assert_eq!(graphics.pixels(), &[0, 0, 255, 255, 0, 255, 0, 255]);
        graphics
            .bitmap_update(&bitmap(
                0,
                0,
                2,
                1,
                32,
                0x401,
                &[0x30, 0x20, 1, 2, 0x20, 3, 4, 0x20, 5, 6],
            ))
            .unwrap();
        assert_eq!(graphics.pixels(), &[5, 3, 1, 255, 6, 4, 2, 255]);
        graphics
            .bitmap_update(&bitmap(0, 0, 2, 1, 32, 0x401, &[0x29, 100, 110, 10, 5]))
            .unwrap();
        assert_eq!(graphics.pixels(), &[105, 105, 85, 255, 115, 115, 95, 255]);
    }

    #[test]
    fn indexed_pixels_follow_palette_changes() {
        let mut graphics = Graphics::new(1, 1, Limits::default()).unwrap();
        graphics
            .bitmap_update(&bitmap(0, 0, 1, 1, 8, 0, &[1, 0, 0, 0]))
            .unwrap();
        graphics.take_damage();
        assert!(
            graphics
                .palette_update(&[2, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 1, 2, 3])
                .unwrap()
        );
        assert_eq!(graphics.pixels(), &[3, 2, 1, 255]);
        assert_eq!(
            graphics.take_damage(),
            Some(Damage {
                x: 0,
                y: 0,
                width: 1,
                height: 1
            })
        );
        assert!(
            !graphics
                .palette_update(&[2, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 1, 2, 3])
                .unwrap()
        );
        assert_eq!(graphics.take_damage(), None);
    }

    #[test]
    fn palette_updates_redraw_only_visible_indexed_colors_and_their_cursor_underlay() {
        let mut graphics = Graphics::new(320, 200, Limits::default()).unwrap();
        graphics
            .bitmap_update(&bitmap(200, 120, 3, 1, 8, 0, &[1, 2, 1, 0]))
            .unwrap();
        graphics
            .bitmap_update(&bitmap(202, 120, 1, 1, 24, 0, &[9, 8, 7, 0]))
            .unwrap();
        graphics
            .pointer_update(PointerKind::Color, &color_pointer(0, 1, &[255; 4], &[0, 0]))
            .unwrap();
        graphics.take_damage();

        // A complete TS_UPDATE_PALETTE_DATA changes only entry 1.
        let mut update = vec![2, 0, 0, 0, 0, 1, 0, 0];
        update.resize(8 + 256 * 3, 0);
        update[11..14].copy_from_slice(&[1, 2, 3]);
        assert!(graphics.palette_update(&update).unwrap());
        let spot = Damage {
            x: 200,
            y: 120,
            width: 1,
            height: 1,
        };
        assert_eq!(graphics.take_damage(), Some(spot));
        let offset = (120 * 320 + 200) * 4;
        assert_eq!(
            &graphics.pixels()[offset..offset + 12],
            &[3, 2, 1, 255, 0, 0, 0, 255, 9, 8, 7, 255]
        );

        graphics.move_pointer(200, 120).unwrap();
        graphics.take_damage();
        update[17] = 10; // Entry 3 is unused.
        assert!(!graphics.palette_update(&update).unwrap());
        assert_eq!(graphics.take_damage(), None);

        update[11] = 20;
        assert!(graphics.palette_update(&update).unwrap());
        assert_eq!(graphics.take_damage(), Some(spot));
        assert_eq!(&graphics.pixels()[offset..offset + 4], &[255; 4]);
        graphics.move_pointer(0, 0).unwrap();
        assert_eq!(&graphics.pixels()[offset..offset + 4], &[3, 2, 20, 255]);
    }

    #[test]
    fn separate_pointer_motion_preserves_desktop_pixels_and_damage() {
        let mut graphics = Graphics::new(3, 1, Limits::default()).unwrap();
        graphics
            .bitmap_update(&bitmap(
                0,
                0,
                3,
                1,
                24,
                0,
                &[10, 20, 30, 40, 50, 60, 70, 80, 90, 0, 0, 0],
            ))
            .unwrap();
        let background = graphics.pixels().to_vec();
        graphics
            .pointer_update(PointerKind::Color, &color_pointer(0, 1, &[255; 4], &[0, 0]))
            .unwrap();
        assert_ne!(graphics.pixels(), background);
        graphics.set_pointer_composition(false);
        assert_eq!(graphics.pixels(), background);
        graphics.take_damage();
        for x in [1, 2, 0, 2] {
            assert!(!graphics.move_pointer(x, 0).unwrap());
            assert_eq!(graphics.pixels(), background);
            assert_eq!(graphics.take_damage(), None);
            assert_eq!(graphics.pointer().position, (x, 0));
            assert_eq!(graphics.pointer().position_revision, 0);
        }
        graphics
            .pointer_update(PointerKind::Position, &[1, 0, 0, 0])
            .unwrap();
        assert_eq!(graphics.pointer().position_revision, 1);
        assert_eq!(graphics.pointer().position, (1, 0));
        assert_eq!(graphics.take_damage(), None);
        graphics.set_pointer_composition(true);
        assert_eq!(&graphics.pixels()[4..8], &[255; 4]);
    }

    #[test]
    fn external_pointer_composition_matches_legacy_alpha_and_xor_pixels() {
        for (alpha, color, mask) in [
            (false, [255; 4], 0),
            (false, [255; 4], 0x80),
            (false, [0; 4], 0x80),
            (true, [100, 120, 140, 128], 0),
            (true, [255; 4], 0x80),
            (true, [0; 4], 0),
        ] {
            let mut graphics = Graphics::new(1, 1, Limits::default()).unwrap();
            graphics
                .bitmap_update(&bitmap(0, 0, 1, 1, 24, 0, &[20, 40, 60, 0]))
                .unwrap();
            let background = graphics.pixels().to_vec();
            let mut data = if alpha {
                32u16.to_le_bytes().to_vec()
            } else {
                Vec::new()
            };
            data.extend(color_pointer(0, 1, &color, &[mask, 0]));
            graphics
                .pointer_update(
                    if alpha {
                        PointerKind::New
                    } else {
                        PointerKind::Color
                    },
                    &data,
                )
                .unwrap();
            let expected = graphics.pixels().to_vec();
            let Pointer::Custom(shape) = graphics.pointer().image else {
                panic!("decoded cursor missing");
            };
            graphics.set_pointer_composition(false);
            let mut overlay = background.clone();
            shape.composite(&mut overlay).unwrap();
            assert_eq!(overlay, expected);
            assert_eq!(graphics.pixels(), background);
            assert!(shape.composite(&mut [0; 3]).is_err());

            let mut overlay = background.clone();
            shape.composite_overlay(&mut overlay).unwrap();
            let a = u32::from(overlay[3]);
            let mut blended = background.clone();
            for channel in 0..3 {
                blended[channel] = ((u32::from(overlay[channel]) * a
                    + u32::from(background[channel]) * (255 - a)
                    + 127)
                    / 255) as u8;
            }
            assert_eq!(blended, expected);
            assert_eq!(
                shape.requires_background(),
                mask != 0 && (!alpha || color[3] == 255) && color[..3] != [0; 3]
            );
            if color == [0; 4] {
                assert_eq!(overlay[3], 0, "unchanged desktop must not be repainted");
            }
            assert!(shape.composite_overlay(&mut [0; 3]).is_err());
        }
    }

    #[test]
    fn pointer_restore_tracks_bitmap_updates_and_visibility() {
        let mut graphics = Graphics::new(2, 1, Limits::default()).unwrap();
        let shape = color_pointer(0, 1, &[255, 255, 255, 0], &[0, 0]);
        assert!(!graphics.hide_local_pointer());
        graphics.pointer_update(PointerKind::Color, &shape).unwrap();
        assert!(graphics.hide_local_pointer());
        assert_eq!(&graphics.pixels()[..4], &[255; 4]);
        graphics
            .bitmap_update(&bitmap(0, 0, 1, 1, 24, 0, &[1, 2, 3, 0]))
            .unwrap();
        assert_eq!(&graphics.pixels()[..4], &[255; 4]);
        graphics.move_pointer(1, 0).unwrap();
        assert_eq!(graphics.pixels(), &[1, 2, 3, 255, 255, 255, 255, 255]);
        graphics.pointer_update(PointerKind::Hidden, &[]).unwrap();
        assert!(graphics.hide_local_pointer());
        assert_eq!(&graphics.pixels()[4..], &[0, 0, 0, 255]);
        graphics
            .pointer_update(PointerKind::Cached, &[0, 0])
            .unwrap();
        assert_eq!(&graphics.pixels()[4..], &[255; 4]);
        graphics.pointer_update(PointerKind::Default, &[]).unwrap();
        assert!(!graphics.hide_local_pointer());
        assert_eq!(&graphics.pixels()[4..], &[0, 0, 0, 255]);
    }

    #[test]
    fn pointer_hotspot_clipping_and_xor_restore_are_exact() {
        let mut graphics = Graphics::new(1, 1, Limits::default()).unwrap();
        graphics
            .bitmap_update(&bitmap(0, 0, 1, 1, 24, 0, &[1, 2, 3, 0]))
            .unwrap();
        let shape = color_pointer(1, 2, &[0, 0, 0, 255, 255, 255], &[0xc0, 0]);
        graphics.pointer_update(PointerKind::Color, &shape).unwrap();
        assert_eq!(graphics.pixels(), &[254, 253, 252, 255]);
        graphics.move_pointer(2, 0).unwrap();
        assert_eq!(graphics.pixels(), &[1, 2, 3, 255]);
    }

    #[test]
    fn repeated_pointer_definitions_keep_the_displayed_cursor_and_can_reselect_it() {
        let xor = [1, 2, 3, 4, 5, 6];
        let definition = color_pointer(0, 2, &xor, &[0, 0]);
        for compose in [true, false] {
            let mut graphics = Graphics::new(3, 1, Limits::default()).unwrap();
            graphics.set_pointer_composition(compose);
            graphics.move_pointer(1, 0).unwrap();
            graphics
                .pointer_update(PointerKind::Color, &definition)
                .unwrap();
            let selected = graphics.pointer();
            let pixels = graphics.pixels().to_vec();
            graphics.take_damage();
            assert!(
                !graphics
                    .pointer_update(PointerKind::Color, &definition)
                    .unwrap()
            );
            assert!(graphics.pointer() == selected);
            assert_eq!(graphics.take_damage(), None);
            assert_eq!(graphics.pixels(), pixels);

            graphics.pointer_update(PointerKind::Hidden, &[]).unwrap();
            graphics
                .pointer_update(PointerKind::Color, &definition)
                .unwrap();
            assert!(graphics.pointer() == selected);
            assert_eq!(graphics.pixels(), pixels);

            let shifted = color_pointer(1, 2, &xor, &[0, 0]);
            graphics
                .pointer_update(PointerKind::Color, &shifted)
                .unwrap();
            assert!(graphics.pointer() != selected);
            if compose {
                assert_eq!(&graphics.pixels()[..8], &[1, 2, 3, 255, 4, 5, 6, 255]);
            }
        }
    }

    #[test]
    fn redefining_an_indexed_cursor_uses_the_current_palette() {
        let mut graphics = Graphics::new(1, 1, Limits::default()).unwrap();
        let mut definition = 8u16.to_le_bytes().to_vec();
        definition.extend(color_pointer(0, 1, &[1, 0], &[0, 0]));
        graphics
            .pointer_update(PointerKind::New, &definition)
            .unwrap();
        let first = graphics.pointer();
        assert_eq!(graphics.pixels(), &[0, 0, 0, 255]);
        graphics
            .palette_update(&[2, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 1, 2, 3])
            .unwrap();
        graphics
            .pointer_update(PointerKind::New, &definition)
            .unwrap();
        assert!(graphics.pointer() != first);
        assert_eq!(graphics.pixels(), &[3, 2, 1, 255]);
    }

    #[test]
    fn pointer_moves_reuse_background_storage_and_repeated_shapes_do_not_redraw() {
        let mut graphics = Graphics::new(3, 1, Limits::default()).unwrap();
        let shape = color_pointer(0, 1, &[255, 255, 255, 0], &[0, 0]);
        graphics.pointer_update(PointerKind::Color, &shape).unwrap();
        let allocation = graphics.underlay.pixels.as_ptr();
        assert!(
            !graphics
                .pointer_update(PointerKind::Cached, &[0, 0])
                .unwrap()
        );
        assert!(!graphics.move_pointer(0, 0).unwrap());
        for x in [1, 2, 4, 0] {
            assert!(graphics.move_pointer(x, 0).unwrap());
            assert_eq!(graphics.underlay.pixels.as_ptr(), allocation);
            for pixel in 0..3 {
                let expected = if pixel == usize::from(x) {
                    [255; 4]
                } else {
                    [0, 0, 0, 255]
                };
                assert_eq!(&graphics.pixels()[pixel * 4..pixel * 4 + 4], &expected);
            }
        }
        assert!(graphics.pointer_update(PointerKind::Hidden, &[]).unwrap());
        assert!(!graphics.pointer_update(PointerKind::Hidden, &[]).unwrap());
        assert!(graphics.pointer_update(PointerKind::Default, &[]).unwrap());
        assert!(!graphics.pointer_update(PointerKind::Default, &[]).unwrap());
    }

    #[test]
    fn alpha_pointer_accepts_absent_and_mask() {
        let mut graphics = Graphics::new(1, 1, Limits::default()).unwrap();
        graphics
            .bitmap_update(&bitmap(0, 0, 1, 1, 24, 0, &[20, 40, 60, 0]))
            .unwrap();
        let mut shape = 32u16.to_le_bytes().to_vec();
        shape.extend(color_pointer(0, 1, &[100, 120, 140, 128], &[]));
        graphics.pointer_update(PointerKind::New, &shape).unwrap();
        assert_eq!(graphics.pixels(), &[60, 80, 100, 255]);
    }

    #[test]
    fn malformed_updates_leave_desktop_unchanged() {
        let mut graphics = Graphics::new(1, 1, Limits::default()).unwrap();
        graphics.take_damage();
        let update = bitmap(0, 0, 1, 1, 24, 0, &[1, 2, 3, 0]);
        let shape = color_pointer(0, 1, &[255, 255, 255, 0], &[0, 0]);
        for end in 0..update.len() {
            assert!(graphics.bitmap_update(&update[..end]).is_err());
            assert_eq!(graphics.pixels(), &[0, 0, 0, 255]);
            assert_eq!(graphics.take_damage(), None);
        }
        let mut multiple = update.clone();
        multiple[2..4].copy_from_slice(&2u16.to_le_bytes());
        multiple.extend_from_slice(&update[4..update.len() - 1]);
        assert!(graphics.bitmap_update(&multiple).is_err());
        assert_eq!(graphics.pixels(), &[0, 0, 0, 255]);
        assert_eq!(graphics.take_damage(), None);
        for end in 0..shape.len() {
            assert!(
                graphics
                    .pointer_update(PointerKind::Color, &shape[..end])
                    .is_err()
            );
            assert_eq!(graphics.pixels(), &[0, 0, 0, 255]);
            assert_eq!(graphics.take_damage(), None);
        }
        assert!(
            graphics
                .pointer_update(PointerKind::Cached, &[1, 0])
                .is_err()
        );
        assert!(graphics.resize(0, 1).is_err());
        assert_eq!((graphics.width(), graphics.height()), (1, 1));
        assert_eq!(graphics.take_damage(), None);
    }
}
