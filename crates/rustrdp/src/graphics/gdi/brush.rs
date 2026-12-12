//! The mono and color TS_CACHE_BRUSH namespaces each have 64 slots.
//! Queued draws retain their selected tile even if a later order reuses a slot.
use super::{Arc, BTreeMap, Draw, Error, Reader, Result, bitmap};
pub(super) type Tile = Arc<[[u8; 4]; 64]>;

#[derive(Default)]
pub(super) struct Cache {
    mono: BTreeMap<u8, [u8; 8]>,
    color: BTreeMap<u8, (u8, Tile)>,
}
impl Cache {
    pub(super) fn insert(
        &mut self,
        mut body: Reader<'_>,
        depth: u16,
        palette: &[[u8; 4]; 256],
    ) -> Result<()> {
        let id = body.u8()?;
        let format = body.u8()?;
        if id >= 64 || body.take(2)? != [8, 8] {
            return Err(Error::Invalid("brush cache cell"));
        }
        body.skip(1)?;
        let length = usize::from(body.u8()?);
        let length = if format == 6 && length == 0 {
            256
        } else {
            length
        };
        let data = body.take(length)?;
        body.finish()?;
        if format == 1 {
            let rows = data
                .try_into()
                .map_err(|_| Error::Invalid("mono brush height"))?;
            self.mono.insert(id, rows);
        } else {
            let tile = decode(data, format, depth, palette)?;
            self.color.insert(id, (format, tile));
        }
        Ok(())
    }
    pub(super) fn bind(&self, draw: &mut Draw) -> bool {
        let brush = &mut draw.brush;
        let index = brush.pattern[0];
        match brush.style {
            // BS_NULL is hollow. A ROP that ignores the pattern (such as
            // SRCCOPY in a Mem3Blt) still transfers its source.
            1 if draw.rop & 15 != draw.rop >> 4 => return false,
            0x81 => {
                let Some(pattern) = self.mono.get(&index) else {
                    return false;
                };
                brush.style = 3;
                brush.pattern = *pattern;
            }
            0x83..=0x86 => {
                let Some((format, tile)) = self.color.get(&index) else {
                    return false;
                };
                if *format != brush.style & 15 {
                    return false;
                }
                draw.tile = Some(tile.clone());
            }
            _ => {}
        }
        true
    }
}

fn decode(data: &[u8], format: u8, desktop: u16, palette: &[[u8; 4]; 256]) -> Result<Tile> {
    let depth: u16 = match format {
        3 => 8,
        4 if desktop == 15 => 15,
        4 => 16,
        5 => 24,
        6 => 32,
        _ => return Err(Error::Invalid("color brush format")),
    };
    let bytes = usize::from(depth.div_ceil(8));
    let (indices, colors) = if data.len() == 16 + 4 * bytes {
        data.split_at(16)
    } else if data.len() == 64 * bytes {
        data.split_at(0)
    } else {
        return Err(Error::Invalid("color brush size"));
    };
    let mut tile = [[0; 4]; 64];
    for i in 0..64 {
        let id = if indices.is_empty() {
            i
        } else {
            usize::from(indices[i / 4] >> (6 - 2 * (i % 4)) & 3)
        };
        let mut word = [0; 4];
        word[..bytes].copy_from_slice(&colors[id * bytes..(id + 1) * bytes]);
        tile[i ^ 56] = bitmap::color(u32::from_le_bytes(word), depth, palette);
    }
    Ok(Arc::new(tile))
}
