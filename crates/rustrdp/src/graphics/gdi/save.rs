//! MS-RDPEGDI 2.2.2.2.1.1.2.12. The 480 × 480 Save Bitmap is addressed
//! in columns of 20 pixels. Linear storage makes crossing tile rows implicit.
use super::{Brush, Damage, Draw, Error, FieldsReader, Result, Source};

pub(super) const SIZE: u32 = 480 * 480;
const GRANULARITY: usize = 20;

#[derive(Default)]
pub(super) struct Store {
    offset: u32,
    rect: [i16; 4],
    operation: u8,
    pixels: Vec<[u8; 4]>,
}
pub(super) struct Region {
    offset: usize,
    width: usize,
    restore: bool,
}
impl Store {
    pub(super) fn read(
        &mut self,
        input: &mut FieldsReader<'_, '_>,
        bounds: [i32; 4],
    ) -> Result<Option<Draw>> {
        if input.present() {
            self.offset = input.r.u32_le()?;
        }
        for v in &mut self.rect {
            input.coord(v)?;
        }
        input.byte(&mut self.operation)?;
        input.finish()?;
        let [l, t, r, b] = self.rect.map(i32::from);
        if r < l || b < t || self.operation > 1 {
            return Err(Error::Invalid("save bitmap rectangle"));
        }
        let width = (r - l + 1) as usize;
        let height = (b - t + 1) as usize;
        let offset = self.offset as usize;
        if !offset.is_multiple_of(GRANULARITY)
            || offset > SIZE as usize
            || width > (SIZE as usize - offset) / height.next_multiple_of(GRANULARITY)
        {
            return Err(Error::Limit("save bitmap capacity"));
        }
        let x = l.max(bounds[0]);
        let y = t.max(bounds[1]);
        let right = (r + 1).min(bounds[2]);
        let bottom = (b + 1).min(bounds[3]);
        if x >= right || y >= bottom {
            return Ok(None);
        }
        let area = Damage {
            x: x as u16,
            y: y as u16,
            width: (right - x) as u16,
            height: (bottom - y) as u16,
        };
        Ok(Some(Draw {
            area,
            source: Source::Save(Region {
                offset,
                width,
                restore: self.operation == 1,
            }),
            sx: (x - l) as usize,
            sy: (y - t) as usize,
            brush: Brush::default(),
            tile: None,
            rop: 0,
        }))
    }
    pub(super) fn transfer<P: super::indexed::Pixel>(
        &mut self,
        region: &Region,
        area: Damage,
        start: [usize; 2],
        surface: &mut [P],
        stride: usize,
    ) -> bool {
        if self.pixels.is_empty() {
            self.pixels.resize(SIZE as usize, [0, 0, 0, 255]);
        }
        for y in 0..usize::from(area.height) {
            let row = start[1] + y;
            let base = region.offset
                + ((row / GRANULARITY) * region.width + start[0]) * GRANULARITY
                + row % GRANULARITY;
            let dest = (usize::from(area.y) + y) * stride + usize::from(area.x);
            for x in 0..usize::from(area.width) {
                let saved = &mut self.pixels[base + x * GRANULARITY];
                if region.restore {
                    surface[dest + x] = P::from_color(*saved);
                } else {
                    *saved = surface[dest + x].color();
                }
            }
        }
        region.restore
    }
}
