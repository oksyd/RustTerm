//! MS-RDPEGDI 2.2.2.2.1.1.1.4–5 and 2.2.2.2.1.1.2. Expand bounded
//! vector runs into clipped horizontal spans for the common raster engine.
use super::{Brush, Damage, Draw, Error, Fields, FieldsReader, Reader, Result, Source};

#[derive(Default)]
pub(super) struct Deltas {
    count: u8,
    data: Vec<u8>,
}

impl Deltas {
    pub(super) fn read(&mut self, input: &mut FieldsReader<'_, '_>, wide: bool) -> Result<()> {
        input.byte(&mut self.count)?;
        input.variable(&mut self.data, wide)?;
        input.finish()
    }
    // Packed 7-bit and 15-bit two's-complement values. Position components
    // accumulate, but explicitly specified widths and heights are absolute.
    pub(super) fn decode<const N: usize>(&self, mut previous: [i16; N]) -> Result<Vec<[i16; N]>> {
        let mut r = Reader::new(&self.data);
        let n = usize::from(self.count);
        let mask = r.take((n * N).div_ceil(8))?;
        let mut values = Vec::with_capacity(n);
        for k in 0..n {
            for (i, v) in previous.iter_mut().enumerate() {
                let bit = k * N + i;
                if mask[bit / 8] & (0x80 >> (bit % 8)) != 0 {
                    continue;
                }
                let b = r.u8()?;
                let high = i16::from((b << 1) as i8) >> 1;
                let delta = if b & 128 == 0 {
                    high
                } else {
                    (high << 8) | i16::from(r.u8()?)
                };
                *v = if i < 2 {
                    v.checked_add(delta)
                        .ok_or(Error::Invalid("vector coordinate"))?
                } else {
                    delta
                };
            }
            values.push(previous);
        }
        r.finish()?;
        Ok(values)
    }
}

#[derive(Default)]
pub(super) struct Multi {
    fields: Fields,
    deltas: Deltas,
}
impl Multi {
    pub(super) fn render(
        &mut self,
        kind: u8,
        input: &mut FieldsReader<'_, '_>,
        bounds: [i32; 4],
        size: (u16, u16),
        out: &mut Vec<Draw>,
    ) -> Result<()> {
        let base = match kind {
            15 => 0,
            16 => 1,
            17 => 2,
            _ => 10,
        };
        self.fields.read(input, base)?;
        self.deltas.read(input, true)?;
        for [x, y, w, h] in self.deltas.decode([0; 4])? {
            let (x, y) = (i32::from(x), i32::from(y));
            let rect = [
                bounds[0].max(x),
                bounds[1].max(y),
                bounds[2].min(x + i32::from(w)),
                bounds[3].min(y + i32::from(h)),
            ];
            let source = if base == 2 {
                Source::Screen
            } else {
                Source::Solid
            };
            out.extend(self.fields.clip(source, rect, size.0, size.1)?);
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Shape {
    points: [i16; 4],
    rop: u8,
    mode: u8,
    brush: Brush,
    deltas: Deltas,
}

impl Shape {
    fn read(&mut self, kind: u8, input: &mut FieldsReader<'_, '_>) -> Result<()> {
        if kind == 9 && input.present() {
            input.r.skip(2)?;
        }
        let n = if matches!(kind, 20..=22) { 2 } else { 4 };
        for coordinate in &mut self.points[..n] {
            input.coord(coordinate)?;
        }
        if kind == 9 {
            input.color(&mut self.brush.background)?;
        }
        input.byte(&mut self.rop)?;
        match kind {
            9 => {
                if input.present() && input.r.u8()? != 0 {
                    return Err(Error::Invalid("LineTo pen style"));
                }
                if input.present() && input.r.u8()? != 1 {
                    return Err(Error::Invalid("LineTo pen width"));
                }
            }
            22 => {
                if input.present() {
                    input.r.skip(2)?;
                }
            }
            _ => input.byte(&mut self.mode)?,
        }
        if matches!(kind, 21 | 26) {
            self.brush.read(input)?;
            self.brush.transparent = self.rop & 128 != 0;
        } else {
            input.color(&mut self.brush.foreground)?;
        }
        if n == 2 {
            self.deltas.read(input, false)?;
        }
        input.finish()
    }
    pub(super) fn render(
        &mut self,
        kind: u8,
        input: &mut FieldsReader<'_, '_>,
        clip: [i32; 4],
        out: &mut Vec<Draw>,
        work: &mut usize,
    ) -> Result<()> {
        self.read(kind, input)?;
        let rop = self.rop & 0x7f;
        if !(1..=16).contains(&rop) || self.mode > 2 {
            return Err(Error::Invalid("vector raster mode"));
        }
        // ROP2 is a one-based truth table for (pen, destination). Duplicate
        // both source columns in the ROP3 table so the source is irrelevant.
        let bits = rop - 1;
        let mut spans = Spans {
            brush: self.brush,
            rop: (bits & 3) * 5 + (bits & 12) * 20,
            clip,
            out,
            work,
        };
        let [x, y, r, b] = self.points;
        match kind {
            9 => spans.line([x, y], [r, b]),
            25 | 26 => spans.ellipse(self.points, self.mode != 0),
            _ => {
                let mut points = vec![[x, y]];
                points.extend(self.deltas.decode([x, y])?);
                if kind == 22 {
                    for [a, b] in points.array_windows() {
                        spans.line(*a, *b)?;
                    }
                    Ok(())
                } else {
                    spans.polygon(&points, self.mode)
                }
            }
        }
    }
}

struct Spans<'a> {
    brush: Brush,
    rop: u8,
    clip: [i32; 4],
    out: &'a mut Vec<Draw>,
    work: &'a mut usize,
}
impl Spans<'_> {
    fn charge(&mut self, n: usize) -> Result<()> {
        *self.work = self
            .work
            .checked_sub(n)
            .ok_or(Error::Limit("vector work"))?;
        Ok(())
    }
    fn span(&mut self, left: i32, end: i32, y: i32) -> Result<()> {
        let x = left.max(self.clip[0]);
        let end = end.min(self.clip[2]);
        if x >= end || y < self.clip[1] || y >= self.clip[3] {
            return Ok(());
        }
        if self.out.len() >= 65536 {
            return Err(Error::Limit("drawing primitives"));
        }
        let area = Damage {
            x: x as u16,
            y: y as u16,
            width: (end - x) as u16,
            height: 1,
        };
        self.out.push(Draw {
            tile: None,
            area,
            source: Source::Solid,
            sx: 0,
            sy: 0,
            rop: self.rop,
            brush: self.brush,
        });
        Ok(())
    }
    // LineTo excludes its end point. Adjacent Polyline segments therefore
    // visit common vertices exactly once even for XOR and invert operations.
    fn line(&mut self, start: [i16; 2], end: [i16; 2]) -> Result<()> {
        let [mut x, mut y] = start.map(i32::from);
        let [x2, y2] = end.map(i32::from);
        if y == y2 {
            return self.span(
                x.min(x2) + i32::from(x > x2),
                x.max(x2) + i32::from(x > x2),
                y,
            );
        }
        let dx = (x2 - x).abs();
        let dy = -(y2 - y).abs();
        self.charge(dx.max(-dy) as usize)?;
        let sx = (x2 - x).signum();
        let sy = (y2 - y).signum();
        let mut error = dx + dy;
        while x != x2 || y != y2 {
            self.span(x, x + 1, y)?;
            let twice = 2 * error;
            if twice >= dy {
                error += dy;
                x += sx;
            }
            if twice <= dx {
                error += dx;
                y += sy;
            }
        }
        Ok(())
    }
    fn polygon(&mut self, points: &[[i16; 2]], mode: u8) -> Result<()> {
        if points.len() < 3 || mode == 0 {
            return Err(Error::Invalid("polygon shape"));
        }
        let mut low = self.clip[3];
        let mut high = self.clip[1];
        for &[_, y] in points {
            low = low.min(i32::from(y));
            high = high.max(i32::from(y));
        }
        let range = low.max(self.clip[1])..high.min(self.clip[3]);
        self.charge(range.len() * points.len())?;
        let mut crossings = Vec::with_capacity(points.len());
        for y in range {
            crossings.clear();
            for (a, b) in points.iter().zip(points.iter().cycle().skip(1)) {
                let [x1, y1] = a.map(i64::from);
                let [x2, y2] = b.map(i64::from);
                let row = i64::from(y);
                if (y1 > row) == (y2 > row) {
                    continue;
                }
                let sign = (y2 - y1).signum();
                let dx = (x2 - x1) * (row - y1) * sign;
                let intersection = x1 - (-dx).div_euclid((y2 - y1).abs());
                crossings.push((intersection as i32, sign));
            }
            crossings.sort_unstable();
            let (mut left, mut winding) = (0, 0i64);
            for &(x, direction) in &crossings {
                if if mode == 1 {
                    winding & 1 != 0
                } else {
                    winding != 0
                } {
                    self.span(left, x, y)?;
                }
                left = x;
                winding += direction;
            }
        }
        Ok(())
    }
    fn ellipse(&mut self, rect: [i16; 4], filled: bool) -> Result<()> {
        let [l, t, r, b] = rect.map(i32::from);
        if l > r || t > b {
            return Err(Error::Invalid("ellipse bounds"));
        }
        let width = f64::from(r - l + 1);
        let height = f64::from(b - t + 1);
        let extent = |y: i32| {
            if y < t || y > b {
                return None;
            }
            let offset = f64::from(2 * y - t - b) / height;
            let radius = width * (1. - offset * offset).sqrt();
            let left = ((f64::from(l + r) - radius) * 0.5).ceil() as i32;
            Some(left.min((l + r).div_euclid(2)))
        };
        let range = t.max(self.clip[1])..(b + 1).min(self.clip[3]);
        self.charge(range.len())?;
        for y in range {
            let left = extent(y).ok_or(Error::Invalid("ellipse row"))?;
            let right = l + r - left + 1;
            if !filled && let (Some(prev), Some(next)) = (extent(y - 1), extent(y + 1)) {
                let edge = prev.max(next).max(left + 1);
                let other = l + r - edge + 1;
                if edge < other {
                    self.span(left, edge, y)?;
                    self.span(other, right, y)?;
                    continue;
                }
            }
            self.span(left, right, y)?;
        }
        Ok(())
    }
}
