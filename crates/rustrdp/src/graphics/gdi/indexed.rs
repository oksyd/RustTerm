//! MS-RDPEGDI 2.2.2.2.1.1.1.8 and 3.1.1.1.3. Raster operations act on
//! indices. Resolve them against the current palette only when presenting.
use super::{Arc, Damage, Error, Reader, Result};

type Color = [u8; 4];
type Palette = [Color; 256];
type Translation = [u8; 256];

// Keep a cached source's index in the RedOrPaletteIndex byte, exactly like
// brush and solid colors. A later MemBlt selects the source color table.
pub(super) const INDICES: Palette = {
    let mut table = [[0; 4]; 256];
    let mut i = 0;
    while i < 256 {
        table[i] = [0, 0, i as u8, 255];
        i += 1;
    }
    table
};

pub(super) trait Pixel: Copy {
    fn from_color(value: Color) -> Self;
    fn color(self) -> Color;
    fn copy_colors(target: &mut [Self], source: &[Color]);
}
impl Pixel for Color {
    fn from_color(value: Color) -> Self {
        value
    }
    fn color(self) -> Color {
        self
    }
    fn copy_colors(target: &mut [Self], source: &[Color]) {
        target.copy_from_slice(source)
    }
}
impl Pixel for u16 {
    fn from_color(value: Color) -> Self {
        u16::from(value[2])
    }
    fn color(self) -> Color {
        [0, 0, self as u8, 255]
    }
    fn copy_colors(target: &mut [Self], source: &[Color]) {
        for (out, pixel) in target.iter_mut().zip(source) {
            *out = Self::from_color(*pixel)
        }
    }
}

pub(super) fn present(
    area: Damage,
    stride: usize,
    indices: &[u16],
    pixels: &mut [Color],
    palette: &Palette,
) {
    for y in usize::from(area.y)..usize::from(area.y) + usize::from(area.height) {
        let start = y * stride + usize::from(area.x);
        let span = start..start + usize::from(area.width);
        for (&i, pixel) in indices[span.clone()].iter().zip(&mut pixels[span]) {
            if let Some(value) = palette.get(usize::from(i)) {
                *pixel = *value;
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Tables {
    slots: [Option<Entry>; 6],
}
struct Entry {
    colors: Palette,
    lookup: Option<Arc<Translation>>,
}
impl Tables {
    pub fn invalidate(&mut self) {
        for entry in self.slots.iter_mut().flatten() {
            entry.lookup = None;
        }
    }
    pub fn insert(&mut self, mut body: Reader<'_>) -> Result<()> {
        let entry = self
            .slots
            .get_mut(usize::from(body.u8()?))
            .ok_or(Error::Invalid("color table index"))?;
        if body.u16_le()? != 256 {
            return Err(Error::Invalid("color table size"));
        }
        let mut colors = [[0; 4]; 256];
        for color in &mut colors {
            color.copy_from_slice(body.take(4)?);
            color[3] = 255;
        }
        body.finish()?;
        *entry = Some(Entry {
            colors,
            lookup: None,
        });
        Ok(())
    }

    pub fn lookup(
        &mut self,
        id: u16,
        palette: &Palette,
        work: &mut usize,
    ) -> Result<Arc<Translation>> {
        let entry = self
            .slots
            .get_mut(usize::from(id))
            .and_then(Option::as_mut)
            .ok_or(Error::Invalid("bitmap color table miss"))?;
        if let Some(lookup) = &entry.lookup {
            return Ok(lookup.clone());
        }
        let mut translation = [0; 256];
        for (i, (index, &color)) in translation.iter_mut().zip(entry.colors.iter()).enumerate() {
            *index = if palette[i] == color {
                i as u8
            } else {
                *work = work
                    .checked_sub(256)
                    .ok_or(Error::Limit("palette translations"))?;
                nearest(palette, color)
            };
        }
        let lookup = Arc::new(translation);
        entry.lookup = Some(lookup.clone());
        Ok(lookup)
    }
}

fn nearest(palette: &Palette, color: Color) -> u8 {
    let mut best = 0;
    let mut score = u32::MAX;
    for (i, pixel) in palette.iter().enumerate() {
        let difference = (0..3)
            .map(|c| u32::from(pixel[c].abs_diff(color[c])).pow(2))
            .sum::<u32>();
        if difference < score {
            best = i as u8;
            score = difference;
            if score == 0 {
                break;
            }
        }
    }
    best
}
