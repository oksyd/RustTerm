//! MS-RDPEGDI 2.2.2.2.1.1.2.13–15 and 2.2.2.2.1.2.5–6.
use super::{
    Arc, BTreeMap, Brush, Damage, Draw, Error, FieldsReader, Reader, Result, Source,
    cache::compact16,
};

// Default glyph cache layout in MS-RDPEGDI 3.1.1.1.2.
const CELLS: [(u16, u16); 10] = [
    (254, 4),
    (254, 4),
    (254, 8),
    (254, 8),
    (254, 16),
    (254, 32),
    (254, 64),
    (254, 128),
    (254, 256),
    (64, 256),
];

pub(crate) fn glyph_capability() -> [u8; 48] {
    let mut bytes = [0; 48];
    for (entry, (count, size)) in bytes
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(CELLS.into_iter().chain([(256, 256)]))
    {
        entry[..2].copy_from_slice(&count.to_le_bytes());
        entry[2..].copy_from_slice(&size.to_le_bytes());
    }
    bytes[44] = 3; // GLYPH_SUPPORT_ENCODE
    bytes
}

#[derive(Default)]
pub(super) struct Cache {
    cells: BTreeMap<(u8, u8), Arc<Glyph>>,
    fragments: BTreeMap<u8, Vec<u8>>,
    index: Text,
    fast: Text,
    single: Text,
}

pub(super) struct Glyph {
    bearing: [i16; 2],
    size: [u16; 2],
    data: Vec<u8>,
}
impl Glyph {
    pub(super) fn bit(&self, x: usize, y: usize) -> bool {
        self.data[y * usize::from(self.size[0]).div_ceil(8) + x / 8] & (0x80 >> (x % 8)) != 0
    }
}
fn signed(r: &mut Reader<'_>) -> Result<i16> {
    let byte = r.u8()?;
    let mut n = i16::from(byte & 63);
    if byte & 128 != 0 {
        n = n * 256 + i16::from(r.u8()?);
    }
    Ok(if byte & 64 != 0 { -n } else { n })
}
#[derive(Default)]
struct Text {
    id: u8,
    advance: u8,
    flags: u8,
    transparent: u8,
    brush: Brush,
    background: [i16; 4],
    opaque: [i16; 4],
    start: [i16; 2],
    bytes: Vec<u8>,
}

impl Text {
    fn read(&mut self, input: &mut FieldsReader<'_, '_>, fast: bool) -> Result<()> {
        input.byte(&mut self.id)?;
        if fast {
            if input.present() {
                self.advance = input.r.u8()?;
                self.flags = input.r.u8()?;
            }
        } else {
            input.byte(&mut self.flags)?;
            input.byte(&mut self.advance)?;
            input.byte(&mut self.transparent)?;
            // The original GlyphIndex fields have fixed two-byte coordinates.
            input.delta = false;
        }
        input.color(&mut self.brush.background)?;
        input.color(&mut self.brush.foreground)?;
        for coordinate in self.background.iter_mut().chain(&mut self.opaque) {
            input.coord(coordinate)?;
        }
        if !fast {
            self.brush.read_pattern(input)?;
        }
        for value in &mut self.start {
            input.coord(value)?;
        }
        input.variable(&mut self.bytes, false)?;
        if usize::from(self.id) >= CELLS.len() || input.flags != 0 || self.brush.style != 0 {
            return Err(Error::Invalid("glyph order fields"));
        }
        Ok(())
    }
    fn backdrop(&self, fast: bool) -> Result<Option<[i16; 4]>> {
        let mut rect = self.opaque;
        if fast {
            if rect[3] == i16::MIN {
                match rect[1] {
                    15 => rect = self.background,
                    13 => {
                        let right = rect[2];
                        rect = self.background;
                        rect[2] = right;
                    }
                    _ => return Err(Error::Invalid("glyph opaque flags")),
                }
            } else if rect == [0; 4] {
                return Ok(None);
            } else {
                for i in [0, 2] {
                    if rect[i] == 0 {
                        rect[i] = self.background[i];
                    }
                }
            }
        } else if self.transparent != 0 {
            return Ok(None);
        }
        Ok(Some(rect))
    }
    fn position(&self, fast: bool) -> [i32; 2] {
        std::array::from_fn(|i| {
            i32::from(if fast && self.start[i] == i16::MIN {
                self.background[i]
            } else {
                self.start[i]
            })
        })
    }
    fn explicit(&self) -> bool {
        self.advance == 0 && self.flags & 0x20 == 0
    }
}

fn intersect(clip: [i32; 4], rect: [i16; 4]) -> [i32; 4] {
    let [l, t, r, b] = rect.map(i32::from);
    [
        l.max(clip[0]),
        t.max(clip[1]),
        (r + 1).min(clip[2]),
        (b + 1).min(clip[3]),
    ]
}

fn region([l, t, r, b]: [i32; 4]) -> Option<Damage> {
    if l >= r || t >= b {
        return None;
    }
    Some(Damage {
        x: l as u16,
        y: t as u16,
        width: (r - l) as u16,
        height: (b - t) as u16,
    })
}

impl Cache {
    pub(super) fn insert(&mut self, mut body: Reader<'_>, flags: u16) -> Result<()> {
        let rev2 = flags & 0x20 != 0;
        let (id, count, unicode) = if rev2 {
            ((flags & 15) as u8, (flags >> 8) as u8, flags & 0x10 != 0)
        } else {
            // MS-RDPEGDI 2.2.2.2.1.2.5 specifies 0x0100. Both its 4.2.4
            // example and FreeRDP use 0x0010 for the same Unicode array.
            (body.u8()?, body.u8()?, flags & (0x0100 | 0x0010) != 0)
        };
        for _ in 0..count {
            self.store(id, &mut body, rev2)?;
        }
        if unicode {
            body.skip(usize::from(count) * 2)?;
        }
        body.finish()
    }
    fn store(&mut self, id: u8, body: &mut Reader<'_>, rev2: bool) -> Result<u8> {
        let &(slots, max) = CELLS
            .get(usize::from(id))
            .ok_or(Error::Invalid("glyph cache ID"))?;
        let (index, bearing, size) = if rev2 {
            (
                u16::from(body.u8()?),
                [signed(body)?, signed(body)?],
                [compact16(body)?, compact16(body)?],
            )
        } else {
            (
                body.u16_le()?,
                [body.u16_le()? as i16, body.u16_le()? as i16],
                [body.u16_le()?, body.u16_le()?],
            )
        };
        let length = (usize::from(size[0]).div_ceil(8) * usize::from(size[1])).next_multiple_of(4);
        if index >= slots || length > usize::from(max) {
            return Err(Error::Limit("glyph cache cell"));
        }
        let data = body.take(length)?.to_vec();
        self.cells.insert(
            (id, index as u8),
            Arc::new(Glyph {
                bearing,
                size,
                data,
            }),
        );
        Ok(index as u8)
    }
    pub(super) fn text(
        &mut self,
        kind: u8,
        input: &mut FieldsReader<'_, '_>,
        clip: [i32; 4],
        out: &mut Vec<Draw>,
        work: &mut usize,
    ) -> Result<()> {
        let fast = kind != 27;
        let text = match kind {
            19 => &mut self.fast,
            24 => &mut self.single,
            _ => &mut self.index,
        };
        text.read(input, fast)?;
        if let Some(rect) = text.backdrop(fast)?
            && let Some(area) = region(intersect(clip, rect))
        {
            out.push(Draw {
                tile: None,
                area,
                source: Source::Solid,
                sx: 0,
                sy: 0,
                rop: 0xf0,
                brush: text.brush,
            });
        }
        let inline = if kind == 24 {
            let mut bytes = Reader::new(&text.bytes);
            if text.bytes.len() == 1 {
                Some(bytes.u8()?)
            } else {
                let id = text.id;
                let raw = std::mem::take(&mut text.bytes);
                let mut r = Reader::new(&raw);
                let index = self.store(id, &mut r, true)?;
                r.skip(2)?;
                r.finish()?;
                self.single.bytes = vec![index];
                Some(index)
            }
        } else {
            None
        };
        let text = match kind {
            19 => &self.fast,
            24 => &self.single,
            _ => &self.index,
        };
        let mut run = Run {
            text,
            pen: text.position(fast),
            clip: intersect(clip, text.background),
            cells: &self.cells,
            out,
            remaining: work,
        };
        if let Some(index) = inline {
            return run.paint(index, 0);
        }
        let mut data = Reader::new(&text.bytes);
        let mut part = data.remaining();
        while !data.is_empty() {
            match data.u8()? {
                0xff => {
                    let size = part.len() - data.remaining_len() - 1;
                    let index = data.u8()?;
                    if size == 0 || usize::from(data.u8()?) != size {
                        return Err(Error::Invalid("glyph fragment size"));
                    }
                    self.fragments.insert(index, part[..size].to_vec());
                    part = data.remaining();
                }
                0xfe => {
                    let bytes = self
                        .fragments
                        .get(&data.u8()?)
                        .ok_or(Error::Invalid("glyph fragment miss"))?;
                    let mut fragment = Reader::new(bytes);
                    let origin = run.pen;
                    let offset = run.delta(&mut data)?;
                    while !fragment.is_empty() {
                        run.read(fragment.u8()?, &mut fragment)?;
                    }
                    if text.explicit() {
                        run.pen = origin;
                        run.advance(offset);
                    }
                    part = data.remaining();
                }
                index => run.read(index, &mut data)?,
            }
        }
        Ok(())
    }
}

struct Run<'a> {
    text: &'a Text,
    pen: [i32; 2],
    clip: [i32; 4],
    cells: &'a BTreeMap<(u8, u8), Arc<Glyph>>,
    out: &'a mut Vec<Draw>,
    remaining: &'a mut usize,
}
impl Run<'_> {
    fn advance(&mut self, value: i32) {
        let axis = usize::from(self.text.flags & 4 != 0);
        let sign = if self.text.flags & 8 != 0 { -1 } else { 1 };
        self.pen[axis] = self.pen[axis].saturating_add(sign * value);
    }
    fn delta(&self, data: &mut Reader<'_>) -> Result<i32> {
        if !self.text.explicit() {
            return Ok(0);
        }
        match data.u8()? {
            128 => Ok(i32::from(data.u16_le()?)),
            n @ 0..=127 => Ok(i32::from(n)),
            _ => Err(Error::Invalid("glyph advance")),
        }
    }
    fn read(&mut self, index: u8, data: &mut Reader<'_>) -> Result<()> {
        self.paint(index, self.delta(data)?)
    }
    fn paint(&mut self, index: u8, offset: i32) -> Result<()> {
        *self.remaining = self
            .remaining
            .checked_sub(16)
            .ok_or(Error::Limit("glyph run"))?;
        let glyph = self
            .cells
            .get(&(self.text.id, index))
            .ok_or(Error::Invalid("glyph cache miss"))?;
        self.advance(offset);
        let [w, h] = glyph.size.map(i32::from);
        let x = self.pen[0].saturating_add(i32::from(glyph.bearing[0]));
        let y = self.pen[1].saturating_add(i32::from(glyph.bearing[1]));
        let [l, t, r, b] = self.clip;
        if let Some(area) = region([
            l.max(x),
            t.max(y),
            r.min(x.saturating_add(w)),
            b.min(y.saturating_add(h)),
        ]) {
            self.out.push(Draw {
                tile: None,
                area,
                source: Source::Glyph(glyph.clone()),
                sx: (i32::from(area.x) - x) as usize,
                sy: (i32::from(area.y) - y) as usize,
                rop: 0xf0,
                brush: Brush {
                    foreground: self.text.brush.background,
                    ..Brush::default()
                },
            });
        }
        let step = if self.text.advance != 0 {
            i32::from(self.text.advance)
        } else if self.text.flags & 0x20 != 0 {
            if self.text.flags & 4 != 0 { h } else { w }
        } else {
            0
        };
        self.advance(step);
        Ok(())
    }
}
