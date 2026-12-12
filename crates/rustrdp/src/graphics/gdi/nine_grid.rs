//! MS-RDPEGDI 2.2.1.2, 2.2.2.2.1.3.4–5 and 4.4. A streamed bitmap and
//! its layout are published as one immutable entry once both are complete.
use super::{
    Arc, BTreeMap, Damage, Draw, Error, FieldsReader, Limits, Reader, Result, Source,
    vector::Deltas,
};
use crate::graphics::planar::Planes;

const ENTRIES: u16 = 256;
const FIRST: u8 = 0x0a;
const NEXT: u8 = 0x0e;
const CREATE: u8 = 0x12;
const TILE: u32 = 2;
const ALPHA: u32 = 4;
const KEY: u32 = 8;
const FLIP: u32 = 16;
const TRUE_SIZE: u32 = 32;

fn kilobytes(limits: Limits) -> u16 {
    (limits.max_bitmap_bytes / 1024).min(2560) as u16
}

pub(crate) fn nine_grid_capability(limits: Limits, orders: &mut [u8; 84]) -> Option<[u8; 8]> {
    let kb = kilobytes(limits);
    if kb == 0 {
        return None;
    }
    orders[32 + 7] = 1;
    orders[32 + 9] = 1;
    let mut caps = [0; 8];
    caps[0] = 2;
    caps[4..6].copy_from_slice(&kb.to_le_bytes());
    caps[6..].copy_from_slice(&ENTRIES.to_le_bytes());
    Some(caps)
}

#[derive(Default)]
pub(super) struct Cache {
    entries: BTreeMap<u16, Arc<Grid>>,
    stream: Option<Stream>,
    pending: Option<Layout>,
    orders: [Order; 2],
}

struct Stream {
    width: usize,
    height: usize,
    size: usize,
    compressed: bool,
    bytes: Vec<u8>,
}

struct Layout {
    id: u16,
    width: usize,
    height: usize,
    flags: u32,
    borders: [usize; 4],
    key: [u8; 3],
}

struct Grid {
    layout: Layout,
    pixels: Vec<[u8; 4]>,
}

#[derive(Default)]
struct Order {
    source: [i16; 4],
    id: u16,
    clips: Deltas,
}

impl Cache {
    pub(super) fn consume(
        &mut self,
        control: u8,
        r: &mut Reader<'_>,
        limits: Limits,
        remaining: &mut usize,
    ) -> Result<bool> {
        // 3.2.5.1.3.1.4 describes Stream then Create, 3.3.5.1.3.1.4 the
        // reverse. In both sequences the blocks must be consecutive.
        let expected = if let Some(stream) = &self.stream {
            Some(if stream.bytes.len() == stream.size {
                CREATE
            } else {
                NEXT
            })
        } else {
            self.pending.as_ref().map(|_| FIRST)
        };
        if expected.is_some_and(|next| next != control) {
            return Err(Error::Invalid("NineGrid stream sequence"));
        }
        let capacity = usize::from(kilobytes(limits)) * 1024;
        match control {
            FIRST => self.stream = Some(Stream::first(r, capacity)?),
            NEXT => self
                .stream
                .as_mut()
                .ok_or(Error::Invalid("NineGrid stream start"))?
                .next(r)?,
            CREATE => self.pending = Some(Layout::read(r, capacity)?),
            _ => return Ok(false),
        }
        if self.pending.is_some()
            && self
                .stream
                .as_ref()
                .is_some_and(|s| s.bytes.len() == s.size)
        {
            self.publish(capacity, remaining)?;
        }
        Ok(true)
    }

    fn publish(&mut self, capacity: usize, remaining: &mut usize) -> Result<()> {
        let (Some(layout), Some(stream)) = (self.pending.take(), self.stream.take()) else {
            return Err(Error::Invalid("NineGrid incomplete entry"));
        };
        if (stream.width, stream.height) != (layout.width, layout.height) {
            return Err(Error::Invalid("NineGrid stream dimensions"));
        }
        let count = layout.width * layout.height;
        let stored: usize = self
            .entries
            .iter()
            .filter(|(id, _)| **id != layout.id)
            .map(|(_, grid)| grid.pixels.len())
            .sum();
        if count + stored > capacity / 4 {
            return Err(Error::Limit("NineGrid cache size"));
        }
        *remaining = remaining
            .checked_sub(count)
            .ok_or(Error::Limit("NineGrid pixels"))?;
        let pixels = stream.decode()?;
        self.entries
            .insert(layout.id, Arc::new(Grid { layout, pixels }));
        Ok(())
    }

    pub(super) fn draw(
        &mut self,
        multi: bool,
        input: &mut FieldsReader<'_, '_>,
        destination: [i32; 4],
        bounds: [i32; 4],
        draws: &mut Vec<Draw>,
    ) -> Result<()> {
        let order = &mut self.orders[usize::from(multi)];
        for coord in &mut order.source {
            input.coord(coord)?;
        }
        if input.present() {
            order.id = input.r.u16_le()?;
        }
        if multi {
            order.clips.read(input, true)?;
        } else {
            input.finish()?;
        }
        let grid = self
            .entries
            .get(&order.id)
            .ok_or(Error::Invalid("NineGrid cache miss"))?;
        let transform = Arc::new(Transform::new(grid, order.source, destination)?);
        if multi {
            for rect in order.clips.decode([0; 4])? {
                let [x, y, w, h] = rect.map(i32::from);
                draws.extend(transform.clip([
                    bounds[0].max(x),
                    bounds[1].max(y),
                    bounds[2].min(x + w),
                    bounds[3].min(y + h),
                ]));
            }
        } else {
            draws.extend(transform.clip(bounds));
        }
        Ok(())
    }
}

fn dimensions(r: &mut Reader<'_>, capacity: usize) -> Result<(usize, usize)> {
    let width = usize::from(r.u16_le()?);
    let height = usize::from(r.u16_le()?);
    if width == 0 || height == 0 || width * height > capacity / 4 {
        return Err(Error::Limit("NineGrid dimensions"));
    }
    Ok((width, height))
}

impl Stream {
    fn first(r: &mut Reader<'_>, capacity: usize) -> Result<Self> {
        let flags = r.u8()?;
        if flags & !7 != 0 || r.u8()? != 32 || r.u16_le()? != 1 {
            return Err(Error::Invalid("NineGrid stream format"));
        }
        let (width, height) = dimensions(r, capacity)?;
        let size = if flags & 4 != 0 {
            r.u32_le()? as usize
        } else {
            usize::from(r.u16_le()?)
        };
        let compressed = flags & 2 != 0;
        if size == 0 || size > capacity || (!compressed && size != width * height * 4) {
            return Err(Error::Invalid("NineGrid stream size"));
        }
        let mut stream = Self {
            width,
            height,
            size,
            compressed,
            bytes: Vec::with_capacity(size),
        };
        stream.block(r, flags)?;
        Ok(stream)
    }

    fn next(&mut self, r: &mut Reader<'_>) -> Result<()> {
        let flags = r.u8()?;
        if flags & !3 != 0 || (flags & 2 != 0) != self.compressed || r.u16_le()? != 1 {
            return Err(Error::Invalid("NineGrid continuation format"));
        }
        self.block(r, flags)
    }

    fn block(&mut self, r: &mut Reader<'_>, flags: u8) -> Result<()> {
        let n = usize::from(r.u16_le()?);
        let left = self.size - self.bytes.len();
        if n == 0 || n > 4096 || n > left || (flags & 1 != 0) != (n == left) {
            return Err(Error::Invalid("NineGrid stream block"));
        }
        self.bytes.extend_from_slice(r.take(n)?);
        Ok(())
    }

    fn decode(self) -> Result<Vec<[u8; 4]>> {
        let mut pixels = vec![[0; 4]; self.width * self.height];
        if self.compressed {
            let planes = Planes::parse(&self.bytes, self.width, self.height)?;
            for (y, row) in pixels.chunks_exact_mut(self.width).enumerate() {
                planes.write_bitmap_row(y, row);
            }
        } else {
            for (row, bottom_up) in pixels
                .chunks_exact_mut(self.width)
                .zip(self.bytes.as_chunks::<4>().0.rchunks_exact(self.width))
            {
                row.copy_from_slice(bottom_up);
            }
        }
        Ok(pixels)
    }
}

impl Layout {
    fn read(r: &mut Reader<'_>, capacity: usize) -> Result<Self> {
        if r.u8()? != 32 {
            return Err(Error::Invalid("NineGrid bitmap depth"));
        }
        let id = r.u16_le()?;
        let (width, height) = dimensions(r, capacity)?;
        let flags = r.u32_le()?;
        let mut borders = [0; 4];
        for b in &mut borders {
            *b = usize::from(r.u16_le()?);
        }
        if id >= ENTRIES
            || flags & !63 != 0
            || borders[0] + borders[1] > width
            || borders[2] + borders[3] > height
        {
            return Err(Error::Invalid("NineGrid layout"));
        }
        let rgb = r.take(4)?;
        Ok(Self {
            id,
            width,
            height,
            flags,
            borders,
            key: [rgb[2], rgb[1], rgb[0]],
        })
    }
}

pub(super) struct Transform {
    grid: Arc<Grid>,
    x: Axis,
    y: Axis,
}

struct Axis {
    source: usize,
    length: usize,
    dest: i32,
    extent: usize,
    start: usize,
    end: usize,
}

impl Axis {
    fn new(src: [i16; 2], limit: usize, dest: [i32; 2], borders: [usize; 2]) -> Result<Self> {
        let [start, end] = borders;
        if src[0] < 0 || src[1] <= src[0] || src[1] as usize > limit {
            return Err(Error::Invalid("NineGrid source clip"));
        }
        let source = src[0] as usize;
        let length = src[1] as usize - source;
        if start + end > length {
            return Err(Error::Invalid("NineGrid source borders"));
        }
        Ok(Self {
            source,
            length,
            dest: dest[0],
            extent: (dest[1] - dest[0]).max(0) as usize,
            start,
            end,
        })
    }

    fn sample(&self, coordinate: usize, flags: u32) -> Option<usize> {
        let pos = (coordinate as i32 - self.dest) as usize;
        let center = self.length - self.start - self.end;
        let offset = if flags & TRUE_SIZE != 0 || pos < self.start {
            pos
        } else if self.extent - pos <= self.end {
            self.length - (self.extent - pos)
        } else if center == 0 {
            return None;
        } else if flags & TILE != 0 {
            self.start + (pos - self.start) % center
        } else {
            self.start + (pos - self.start) * center / (self.extent - self.start - self.end)
        };
        if offset >= self.length {
            return None;
        }
        Some(
            self.source
                + if flags & FLIP != 0 {
                    self.length - 1 - offset
                } else {
                    offset
                },
        )
    }
}

impl Transform {
    fn new(grid: &Arc<Grid>, src: [i16; 4], dest: [i32; 4]) -> Result<Self> {
        let layout = &grid.layout;
        let [left, right, top, bottom] = layout.borders;
        let sides = if layout.flags & FLIP != 0 {
            [right, left]
        } else {
            [left, right]
        };
        let x = Axis::new([src[0], src[2]], layout.width, [dest[0], dest[2]], sides)?;
        let y = Axis::new(
            [src[1], src[3]],
            layout.height,
            [dest[1], dest[3]],
            [top, bottom],
        )?;
        Ok(Self {
            grid: grid.clone(),
            x,
            y,
        })
    }

    fn clip(self: &Arc<Self>, [x, y, right, bottom]: [i32; 4]) -> Option<Draw> {
        if right <= x || bottom <= y {
            return None;
        }
        let area = Damage {
            x: x as u16,
            y: y as u16,
            width: (right - x) as u16,
            height: (bottom - y) as u16,
        };
        Some(Draw {
            area,
            tile: None,
            source: Source::Grid(self.clone()),
            sx: 0,
            sy: 0,
            rop: 0xcc,
            brush: Default::default(),
        })
    }

    pub(super) fn paint(&self, area: Damage, pixels: &mut [[u8; 4]], stride: usize) {
        let layout = &self.grid.layout;
        let flags = layout.flags;
        let (x0, y0) = (usize::from(area.x), usize::from(area.y));
        for y in y0..y0 + usize::from(area.height) {
            let Some(row) = self.y.sample(y, flags & !FLIP) else {
                continue;
            };
            for x in x0..x0 + usize::from(area.width) {
                let Some(col) = self.x.sample(x, flags) else {
                    continue;
                };
                let src = self.grid.pixels[row * layout.width + col];
                let dst = &mut pixels[y * stride + x];
                if flags & KEY != 0 && src[..3] == layout.key {
                    continue;
                }
                if flags & ALPHA != 0 {
                    // AC_SRC_ALPHA carries premultiplied color channels.
                    let inverse = 255 - u16::from(src[3]);
                    for channel in 0..3 {
                        let background = (u16::from(dst[channel]) * inverse + 127) / 255;
                        dst[channel] = src[channel].saturating_add(background as u8);
                    }
                } else {
                    *dst = src;
                }
                dst[3] = 255;
            }
        }
    }
}
