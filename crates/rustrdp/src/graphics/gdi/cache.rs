//! MS-RDPEGDI 2.2.2.2.1.2.2–3. Only the negotiated large tile cache persists.
use super::{CACHES, Image};
use crate::{
    BitmapOrigin, CachedBitmap, ConnectionInfo, Error, Limits, Result, graphics::Graphics,
    wire::Reader,
};
use std::{collections::BTreeSet, sync::Arc};

const PERSISTENT_ID: u8 = 2;

pub(crate) fn prepare_keys(
    entries: &mut Vec<CachedBitmap>,
    info: &ConnectionInfo,
    limits: Limits,
    enabled: bool,
) -> Vec<u64> {
    let (count, max_pixels) = CACHES[usize::from(PERSISTENT_ID)];
    let mut keys = Vec::new();
    let mut seen = BTreeSet::new();
    entries.retain(|entry| {
        let BitmapOrigin::Classic(depth) = entry.origin else {
            return true;
        };
        if !enabled
            || depth != info.color_depth
            || keys.len() >= usize::from(count)
            || entry.pixels.len() > usize::from(max_pixels) * 4
            || limits.frame_bytes(entry.width, entry.height).ok() != Some(entry.pixels.len())
            || !seen.insert(entry.key)
        {
            return false;
        }
        keys.push(entry.key);
        true
    });
    keys
}

impl Graphics {
    pub(crate) fn restore_classic_bitmaps(&mut self, entries: &mut Vec<CachedBitmap>) {
        let mut slot = 0;
        entries.retain(|entry| {
            let BitmapOrigin::Classic(depth) = entry.origin else {
                return true;
            };
            let state = self.orders.get_or_insert_with(Box::default);
            let image = Image {
                width: usize::from(entry.width),
                height: usize::from(entry.height),
                pixels: entry.pixels.as_chunks::<4>().0.to_vec(),
                key: Some((entry.key, depth)),
            };
            state.cache.insert((PERSISTENT_ID, slot), Arc::new(image));
            slot += 1;
            false
        });
    }

    pub(crate) fn take_classic_bitmaps(&mut self) -> Vec<CachedBitmap> {
        let Some(state) = self.orders.take() else {
            return Vec::new();
        };
        state
            .cache
            .into_values()
            .filter_map(|image| {
                let (key, depth) = image.key?;
                let image = Arc::into_inner(image)?;
                Some(CachedBitmap {
                    key,
                    origin: BitmapOrigin::Classic(depth),
                    width: image.width as u16,
                    height: image.height as u16,
                    pixels: image.pixels.into_flattened(),
                })
            })
            .collect()
    }
}

pub(super) struct Header {
    pub cache: u8,
    pub index: u16,
    pub w: u16,
    pub h: u16,
    pub depth: u16,
    pub size: usize,
    pub key: Option<(u64, u16)>,
}

impl Header {
    pub fn read(body: &mut Reader<'_>, kind: u8, flags: u16, desktop_depth: u16) -> Result<Self> {
        match kind {
            0 | 2 => {
                let cache = body.u8()?;
                body.skip(1)?;
                let w = u16::from(body.u8()?);
                let h = u16::from(body.u8()?);
                let depth = match (body.u8()?, desktop_depth) {
                    (16, 15) => 15,
                    (bits @ (16 | 24 | 32), _) => u16::from(bits),
                    _ => return Err(Error::Unsupported("cached bitmap depth")),
                };
                let size = usize::from(body.u16_le()?);
                let index = body.u16_le()?;
                Ok(Self {
                    cache,
                    w,
                    h,
                    depth,
                    size,
                    index,
                    key: None,
                })
            }
            4 | 5 => {
                let cache = (flags & 7) as u8;
                let depth = match (flags >> 3) & 15 {
                    4 if desktop_depth == 15 => 15,
                    4 => 16,
                    5 => 24,
                    6 => 32,
                    _ => return Err(Error::Unsupported("revision 2 bitmap depth")),
                };
                let key = if flags & 0x100 != 0 {
                    let lo = u64::from(body.u32_le()?);
                    let hi = u64::from(body.u32_le()?);
                    (cache == PERSISTENT_ID && flags & 0x800 == 0)
                        .then_some((lo | (hi << 32), desktop_depth))
                } else {
                    None
                };
                let w = compact16(body)?;
                let h = if flags & 0x80 != 0 {
                    w
                } else {
                    compact16(body)?
                };
                let size = compact32(body)?;
                let mut index = compact16(body)?;
                if flags & 0x800 != 0 {
                    if index != 0x7fff {
                        return Err(Error::Invalid("cache waiting list index"));
                    }
                    index = CACHES
                        .get(usize::from(cache))
                        .ok_or(Error::Invalid("bitmap cache ID"))?
                        .0
                        - 1;
                }
                Ok(Self {
                    cache,
                    w,
                    h,
                    depth,
                    size,
                    index,
                    key,
                })
            }
            _ => Err(Error::Unsupported("secondary drawing order")),
        }
    }
}

pub(super) fn compact16(body: &mut Reader<'_>) -> Result<u16> {
    let value = u16::from(body.u8()?);
    if value & 128 != 0 {
        Ok(((value & 127) << 8) | u16::from(body.u8()?))
    } else {
        Ok(value)
    }
}

fn compact32(body: &mut Reader<'_>) -> Result<usize> {
    let first = body.u8()?;
    let mut n = usize::from(first & 63);
    for _ in 0..(first >> 6) {
        n = (n << 8) | usize::from(body.u8()?);
    }
    Ok(n)
}
