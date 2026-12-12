//! MS-RDPEGDI 2.2.2.2.1 and 3.2.5.1. One drawing history per desktop.
use super::{Damage, Graphics, bitmap};
use crate::{Error, Limits, Result, wire::Reader};
use std::{collections::BTreeMap, sync::Arc};

mod brush;
mod cache;
mod glyph;
mod nine_grid;
mod save;
pub(crate) use glyph::glyph_capability;
pub(crate) use nine_grid::nine_grid_capability;
mod offscreen;
mod vector;
pub(crate) use offscreen::offscreen_capability;
#[cfg(test)]
mod tests;
pub(crate) use cache::prepare_keys;

// TS_BITMAPCACHE_CAPABILITYSET, revision 1. Entries are allocated on demand.
const CACHES: [(u16, u16); 3] = [(600, 256), (300, 1024), (262, 4096)];

pub(crate) fn advertise(depth: u16, orders: &mut [u8; 84], cache: &mut [u8; 36], persistent: bool) {
    if depth <= 8 {
        return;
    }
    // MS-RDPBCGR 2.2.7.1.3: use negotiation indices, not the order IDs.
    // PatBlt includes OpaqueRect.
    orders[32..37].fill(1);
    orders[72..76].copy_from_slice(&save::SIZE.to_le_bytes());
    for index in [8, 11, 15, 16, 17, 18, 19, 20, 21, 22, 24, 25, 26, 27] {
        orders[32 + index] = 1;
    }
    if persistent {
        cache[0] = 1;
        cache[3] = CACHES.len() as u8;
        for (cell, (count, _)) in cache[4..].as_chunks_mut::<4>().0.iter_mut().zip(CACHES) {
            cell[..2].copy_from_slice(&count.to_le_bytes());
        }
        cache[15] = 0x80; // Cache 2 is persistent.
        return;
    }
    for (cell, (count, pixels)) in cache[24..].as_chunks_mut::<4>().0.iter_mut().zip(CACHES) {
        cell[..2].copy_from_slice(&count.to_le_bytes());
        cell[2..].copy_from_slice(&(pixels * depth.div_ceil(8)).to_le_bytes());
    }
}

#[derive(Default)]
pub(super) struct State {
    last: Option<u8>,
    bounds: [i16; 4],
    dst: Fields,
    pat: Fields,
    scr: Fields,
    opaque: Fields,
    mem: Fields,
    mem3: Fields,
    brushes: brush::Cache,
    save: save::Store,
    grid: nine_grid::Cache,
    glyphs: glyph::Cache,
    multi: [vector::Multi; 4],
    shapes: BTreeMap<u8, vector::Shape>,
    surfaces: offscreen::Surfaces,
    cache: BTreeMap<(u8, u16), Arc<Image>>,
}

#[derive(Default, Clone, Copy)]
struct Fields {
    rect: [i16; 4],
    rop: u8,
    src: [i16; 2],
    cache_id: u16,
    index: u16,
    brush: Brush,
}

#[derive(Default, Clone, Copy)]
struct Brush {
    foreground: [u8; 3],
    background: [u8; 3],
    origin: [u8; 2],
    style: u8,
    transparent: bool,
    pattern: [u8; 8],
}

#[derive(Clone)]
struct Image {
    key: Option<(u64, u16)>,
    width: usize,
    height: usize,
    pixels: Vec<[u8; 4]>,
}

enum Source {
    Solid,
    Screen,
    Cached(Arc<Image>),
    Glyph(Arc<glyph::Glyph>),
    Save(save::Region),
    Grid(Arc<nine_grid::Transform>),
}

struct Draw {
    tile: Option<brush::Tile>,
    area: Damage,
    source: Source,
    sx: usize,
    sy: usize,
    rop: u8,
    brush: Brush,
}

impl Graphics {
    pub(crate) fn orders(&mut self, data: &[u8], slow: bool, depth: u16) -> Result<bool> {
        if depth <= 8 {
            return Err(Error::Unsupported("indexed drawing orders"));
        }
        let state = self.orders.get_or_insert_with(Box::default);
        let mut r = Reader::new(data);
        if slow {
            r.skip(2)?;
        }
        let count = usize::from(r.u16_le()?);
        if slow {
            r.skip(2)?;
        }
        if count > 4096 {
            return Err(Error::Limit("drawing orders per update"));
        }
        let mut draws = Vec::new();
        let mut remaining = self.limits.max_bitmap_bytes.saturating_mul(2);
        let mut work = 16 * 1024 * 1024usize;
        for _ in 0..count {
            let control = r.u8()?;
            if state
                .grid
                .consume(control, &mut r, self.limits, &mut remaining)?
            {
                continue;
            }
            match control & 3 {
                1 => {
                    let start = draws.len();
                    let (w, h) = state.surfaces.dimensions(self.width, self.height)?;
                    state.primary(&mut r, control, w, h, &mut draws, &mut work)?;
                    if draws.len() > 65536 {
                        return Err(Error::Limit("drawing primitives"));
                    }
                    // MS-RDPEGDI 3.2.5.1.1.1.3: do not substitute a solid
                    // color for a missing cached brush or a hollow fill.
                    if draws[start..].iter_mut().any(|d| !state.brushes.bind(d)) {
                        draws.truncate(start);
                        continue;
                    }
                    for draw in &draws[start..] {
                        let pixels = usize::from(draw.area.width) * usize::from(draw.area.height);
                        remaining = remaining
                            .checked_sub(pixels)
                            .ok_or(Error::Limit("drawing pixels"))?;
                    }
                    if draws.len() > start
                        && let Some(target) = state.surfaces.target(&mut remaining)?
                    {
                        for draw in draws.drain(start..) {
                            draw.paint(&mut target.pixels, target.width, &mut state.save);
                        }
                    }
                }
                3 => state.secondary(&mut r, depth, self.limits, &mut remaining, &self.palette)?,
                2 => state.surfaces.alternate(
                    &mut r,
                    control >> 2,
                    self.limits,
                    depth,
                    &mut remaining,
                )?,
                _ => return Err(Error::Unsupported("drawing order control")),
            }
        }
        r.finish()?;
        if draws.is_empty() {
            return Ok(false);
        }
        self.restore_pointer();
        let mut changed = false;
        for draw in draws {
            let area = draw.area;
            let stride = usize::from(self.width);
            if !draw.paint(
                self.pixels.as_chunks_mut::<4>().0,
                stride,
                &mut self.orders.get_or_insert_with(Box::default).save,
            ) {
                continue;
            }
            changed = true;
            if let Some(indices) = self.indices.as_deref_mut() {
                for row in usize::from(area.y)..usize::from(area.y) + usize::from(area.height) {
                    let start = row * stride + usize::from(area.x);
                    indices[start..start + usize::from(area.width)].fill(256);
                }
            }

            #[cfg(feature = "graphics")]
            self.record_overwrite(area, None);
            self.damage.add(area);
        }
        self.draw_layers();
        Ok(changed)
    }
}

impl State {
    pub(super) fn reset_history(&mut self) {
        *self = Self {
            cache: std::mem::take(&mut self.cache),
            ..Self::default()
        };
    }

    fn secondary(
        &mut self,
        r: &mut Reader<'_>,
        desktop_depth: u16,
        limits: Limits,
        remaining: &mut usize,
        palette: &[[u8; 4]; 256],
    ) -> Result<()> {
        // The wire length is the entire order minus 13 bytes, including the
        // six-byte header. It is signed for short secondary orders.
        let length = i32::from(r.u16_le()? as i16) + 7;
        let flags = r.u16_le()?;
        let kind = r.u8()?;
        let mut body = Reader::new(r.take(
            usize::try_from(length).map_err(|_| Error::Invalid("secondary order length"))?,
        )?);
        if kind == 7 {
            return self.brushes.insert(body, desktop_depth, palette);
        }
        if kind == 3 {
            return self.glyphs.insert(body, flags);
        }
        let cache::Header {
            cache,
            index,
            w,
            h,
            depth,
            size,
            key,
        } = cache::Header::read(&mut body, kind, flags, desktop_depth)?;
        let (slots, max_pixels) = *CACHES
            .get(usize::from(cache))
            .ok_or(Error::Invalid("bitmap cache ID"))?;
        let pixels = usize::from(w) * usize::from(h);
        if index >= slots
            || pixels == 0
            || pixels > usize::from(max_pixels)
            || pixels * 4 > limits.max_bitmap_bytes
        {
            return Err(Error::Limit("bitmap cache cell"));
        }
        *remaining = remaining
            .checked_sub(pixels)
            .ok_or(Error::Limit("cached bitmap pixels"))?;
        let width = usize::from(w);
        let height = usize::from(h);
        let encoding = if matches!(kind, 2 | 5) {
            1 | (flags & 0x400)
        } else {
            0
        };
        let bitmap = bitmap::cache_entry(body.take(size)?, width, height, depth, encoding)?;
        body.finish()?;
        let mut image = Image {
            key,
            width,
            height,
            pixels: vec![[0; 4]; pixels],
        };
        for (row, line) in image.pixels.chunks_exact_mut(width).enumerate() {
            bitmap.paint_row(row, line, None, &[[0; 4]; 256]);
        }
        self.cache.insert((cache, index), Arc::new(image));
        Ok(())
    }

    fn primary(
        &mut self,
        r: &mut Reader<'_>,
        control: u8,
        width: u16,
        height: u16,
        draws: &mut Vec<Draw>,
        work: &mut usize,
    ) -> Result<()> {
        if control & 8 != 0 {
            self.last = Some(r.u8()?);
        }
        // MS-RDPEGDI 2.2.2.2.1.1.2 initializes the order type to PatBlt.
        let kind = self.last.unwrap_or(1);
        let bytes = match kind {
            0 | 2 | 7 | 8 | 10 | 11 | 15 | 20 | 22 | 25 => 1u8,
            1 | 9 | 13 | 16..=19 | 21 | 24 | 26 => 2,
            14 | 27 => 3,
            _ => return Err(Error::Unsupported("primary drawing order")),
        };
        let mut flags = 0u32;
        for i in 0..bytes.saturating_sub(control >> 6) {
            flags |= u32::from(r.u8()?) << (8 * i);
        }
        let bounds = self.read_bounds(control, r, width, height)?;
        let mut input = FieldsReader {
            flags,
            delta: control & 16 != 0,
            r,
        };
        if matches!(kind, 7 | 8) {
            let destination = if control & 4 == 0 {
                bounds
            } else {
                let [x, y, right, bottom] = self.bounds.map(i32::from);
                [x, y, right + 1, bottom + 1]
            };
            return self
                .grid
                .draw(kind == 8, &mut input, destination, bounds, draws);
        }
        if kind == 11 {
            draws.extend(self.save.read(&mut input, bounds)?);
            return Ok(());
        }
        if matches!(kind, 19 | 24 | 27) {
            return self.glyphs.text(kind, &mut input, bounds, draws, work);
        }
        if matches!(kind, 9 | 20..=22 | 25 | 26) {
            return self
                .shapes
                .entry(kind)
                .or_default()
                .render(kind, &mut input, bounds, draws, work);
        }
        if (15..=18).contains(&kind) {
            return self.multi[usize::from(kind - 15)].render(
                kind,
                &mut input,
                bounds,
                (width, height),
                draws,
            );
        }
        let fields = match kind {
            0 => &mut self.dst,
            1 => &mut self.pat,
            2 => &mut self.scr,
            10 => &mut self.opaque,
            13 => &mut self.mem,
            14 => &mut self.mem3,
            _ => return Err(Error::Unsupported("primary drawing order")),
        };
        fields.read(&mut input, kind)?;
        input.finish()?;
        let source = match kind {
            2 => Source::Screen,
            13 | 14 if fields.cache_id as u8 == 0xff => {
                Source::Cached(self.surfaces.get(fields.index)?.clone())
            }
            13 | 14 => {
                let id = fields.cache_id as u8;
                let slot = if fields.index == 0x7fff {
                    CACHES
                        .get(usize::from(id))
                        .ok_or(Error::Invalid("bitmap cache ID"))?
                        .0
                        - 1
                } else {
                    fields.index
                };
                let image = self
                    .cache
                    .get(&(id, slot))
                    .ok_or(Error::Invalid("bitmap cache miss"))?;
                Source::Cached(image.clone())
            }
            _ => Source::Solid,
        };
        draws.extend(fields.clip(source, bounds, width, height)?);
        Ok(())
    }
    fn read_bounds(
        &mut self,
        control: u8,
        r: &mut Reader<'_>,
        width: u16,
        height: u16,
    ) -> Result<[i32; 4]> {
        let mut bounds = [0, 0, i32::from(width), i32::from(height)];
        if control & 4 != 0 {
            if control & 0x20 == 0 {
                let mask = r.u8()?;
                for (i, coord) in self.bounds.iter_mut().enumerate() {
                    if mask & (1 << i) != 0 {
                        *coord = r.u16_le()? as i16;
                    } else if mask & (0x10 << i) != 0 {
                        *coord = delta(*coord, r)?;
                    }
                }
            }
            let [x, y, right, bottom] = self.bounds.map(i32::from);
            bounds = [
                x.max(0),
                y.max(0),
                bounds[2].min(right + 1),
                bounds[3].min(bottom + 1),
            ];
        }
        Ok(bounds)
    }
}

fn delta(value: i16, r: &mut Reader<'_>) -> Result<i16> {
    value
        .checked_add(i16::from(r.u8()? as i8))
        .ok_or(Error::Invalid("drawing coordinate"))
}

struct FieldsReader<'a, 'b> {
    flags: u32,
    delta: bool,
    r: &'a mut Reader<'b>,
}
impl FieldsReader<'_, '_> {
    fn finish(&self) -> Result<()> {
        if self.flags != 0 {
            return Err(Error::Invalid("drawing order fields"));
        }
        Ok(())
    }
    fn present(&mut self) -> bool {
        let flag = self.flags & 1;
        self.flags >>= 1;
        flag != 0
    }
    fn color(&mut self, value: &mut [u8; 3]) -> Result<()> {
        if self.present() {
            value.copy_from_slice(self.r.take(3)?);
        }
        Ok(())
    }
    fn variable(&mut self, value: &mut Vec<u8>, wide: bool) -> Result<()> {
        if self.present() {
            let size = if wide {
                usize::from(self.r.u16_le()?)
            } else {
                usize::from(self.r.u8()?)
            };
            *value = self.r.take(size)?.to_vec();
        }
        Ok(())
    }
    fn byte(&mut self, value: &mut u8) -> Result<()> {
        if self.present() {
            *value = self.r.u8()?;
        }
        Ok(())
    }
    fn coord(&mut self, value: &mut i16) -> Result<()> {
        if self.present() {
            *value = if self.delta {
                delta(*value, self.r)?
            } else {
                self.r.u16_le()? as i16
            };
        }
        Ok(())
    }
}

impl Fields {
    fn read(&mut self, input: &mut FieldsReader<'_, '_>, kind: u8) -> Result<()> {
        if matches!(kind, 13 | 14) && input.present() {
            self.cache_id = input.r.u16_le()?;
        }
        for value in &mut self.rect {
            input.coord(value)?;
        }
        if kind == 10 {
            for value in &mut self.brush.foreground {
                input.byte(value)?;
            }
            self.rop = 0xf0;
        } else {
            input.byte(&mut self.rop)?;
        }
        if matches!(kind, 2 | 13 | 14) {
            for value in &mut self.src {
                input.coord(value)?;
            }
        }
        if matches!(kind, 1 | 14) {
            self.brush.read(input)?;
        }
        if matches!(kind, 13 | 14) && input.present() {
            self.index = input.r.u16_le()?;
        }
        Ok(())
    }

    fn clip(
        self,
        source: Source,
        bounds: [i32; 4],
        width: u16,
        height: u16,
    ) -> Result<Option<Draw>> {
        let [x, y, w, h] = self.rect.map(i32::from);
        let left = bounds[0].max(x);
        let top = bounds[1].max(y);
        let right = bounds[2].min(x + w);
        let bottom = bounds[3].min(y + h);
        if left >= right || top >= bottom {
            return Ok(None);
        }
        let [sx, sy] = self.src.map(i32::from);
        let (sx, sy, sw, sh) = match &source {
            Source::Solid => (0, 0, i32::MAX, i32::MAX),
            Source::Glyph(_) | Source::Save(_) | Source::Grid(_) => {
                return Err(Error::Invalid("blit source"));
            }
            Source::Screen => (sx, sy, i32::from(width), i32::from(height)),
            // MS-RDPEGDI 2.2.2.2.1.1.2.9: cached sources use an inverted Y.
            Source::Cached(image) => (
                sx,
                image.height as i32 - h - sy,
                image.width as i32,
                image.height as i32,
            ),
        };
        let sx = sx + left - x;
        let sy = sy + top - y;
        if sx < 0 || sy < 0 || sx + (right - left) > sw || sy + (bottom - top) > sh {
            return Err(Error::Invalid("drawing source bounds"));
        }
        let area = Damage {
            x: left as u16,
            y: top as u16,
            width: (right - left) as u16,
            height: (bottom - top) as u16,
        };
        Ok(Some(Draw {
            tile: None,
            area,
            source,
            sx: sx as usize,
            sy: sy as usize,
            rop: self.rop,
            brush: self.brush,
        }))
    }
}

impl Brush {
    fn read(&mut self, input: &mut FieldsReader<'_, '_>) -> Result<()> {
        input.color(&mut self.background)?;
        input.color(&mut self.foreground)?;
        self.read_pattern(input)
    }
    fn read_pattern(&mut self, input: &mut FieldsReader<'_, '_>) -> Result<()> {
        for c in &mut self.origin {
            input.byte(c)?;
        }
        input.byte(&mut self.style)?;
        input.byte(&mut self.pattern[0])?;
        if input.present() {
            self.pattern[1..].copy_from_slice(input.r.take(7)?);
        }
        if self.style == 2 && self.pattern[0] > 5 {
            return Err(Error::Invalid("brush hatch"));
        }
        if !matches!(self.style, 0..=3 | 0x81 | 0x83..=0x86) {
            return Err(Error::Unsupported("drawing brush"));
        }
        Ok(())
    }

    fn background_at(&self, x: usize, y: usize) -> bool {
        let row = y.wrapping_sub(usize::from(self.origin[1])) & 7;
        let col = x.wrapping_sub(usize::from(self.origin[0])) & 7;
        if self.style == 2 {
            // MS-RDPEGDI 2.2.2.2.1.1.2.3, Figures 2–7.
            return match self.pattern[0] {
                0 => row != 0,
                1 => col != 0,
                2 => col != row,
                3 => col + row != 7,
                4 => row != 0 && col != 0,
                _ => col != row && col + row != 7,
            };
        }
        self.style == 3 && self.pattern[7 - row] & (0x80 >> col) != 0
    }
    fn color(self, x: usize, y: usize) -> [u8; 4] {
        let [r, g, b] = if self.background_at(x, y) {
            self.background
        } else {
            self.foreground
        };
        [b, g, r, 255]
    }
}

impl Draw {
    fn paint(self, pixels: &mut [[u8; 4]], stride: usize, save: &mut save::Store) -> bool {
        let area = self.area;
        if let Source::Grid(transform) = &self.source {
            transform.paint(area, pixels, stride);
            return true;
        }
        if let Source::Save(region) = &self.source {
            return save.transfer(region, area, [self.sx, self.sy], pixels, stride);
        }
        let (x, y, w, h) = (
            usize::from(area.x),
            usize::from(area.y),
            usize::from(area.width),
            usize::from(area.height),
        );
        let screen = matches!(self.source, Source::Screen);
        for i in 0..h {
            let row = if screen && y > self.sy { h - 1 - i } else { i };
            let start = (y + row) * stride + x;
            let src = (self.sy + row) * stride + self.sx;
            if let Source::Glyph(glyph) = &self.source {
                let color = self.brush.color(0, 0);
                for col in 0..w {
                    if glyph.bit(self.sx + col, self.sy + row) {
                        pixels[start + col] = color;
                    }
                }
            } else if self.rop == 0xcc && screen {
                pixels.copy_within(src..src + w, start);
            } else if self.rop == 0xcc
                && let Source::Cached(image) = &self.source
            {
                let from = (self.sy + row) * image.width + self.sx;
                pixels[start..start + w].copy_from_slice(&image.pixels[from..from + w]);
            } else if self.rop == 0xf0 && self.brush.style == 0 {
                pixels[start..start + w].fill(self.brush.color(0, 0));
            } else {
                for j in 0..w {
                    let col = if screen && x > self.sx { w - 1 - j } else { j };
                    let source = match &self.source {
                        Source::Solid | Source::Glyph(_) | Source::Save(_) | Source::Grid(_) => {
                            [0; 4]
                        }
                        Source::Screen => pixels[src + col],
                        Source::Cached(image) => {
                            image.pixels[(self.sy + row) * image.width + self.sx + col]
                        }
                    };
                    if self.brush.transparent && self.brush.background_at(x + col, y + row) {
                        continue;
                    }
                    let p = if let Some(tile) = &self.tile {
                        let ox = (x + col).wrapping_sub(usize::from(self.brush.origin[0])) & 7;
                        let oy = (y + row).wrapping_sub(usize::from(self.brush.origin[1])) & 7;
                        tile[oy * 8 + ox]
                    } else {
                        self.brush.color(x + col, y + row)
                    };
                    pixels[start + col] = raster(self.rop, p, source, pixels[start + col]);
                }
            }
        }
        true
    }
}

// ROP3 is a truth table indexed by (pattern, source, destination) bits.
fn raster(rop: u8, pattern: [u8; 4], source: [u8; 4], destination: [u8; 4]) -> [u8; 4] {
    let [p, s, d] = [pattern, source, destination].map(u32::from_le_bytes);
    let mut value = 0xff00_0000;
    let mut terms = rop;
    while terms != 0 {
        let index = terms.trailing_zeros();
        let mask = |word: u32, bit| if index & bit != 0 { word } else { !word };
        value |= mask(p, 4) & mask(s, 2) & mask(d, 1);
        terms &= terms - 1;
    }
    value.to_le_bytes()
}
