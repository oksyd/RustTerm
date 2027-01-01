//! MS-RDPEGDI 2.2.2.2.1.2.2–3 and 2.2.2.2.1.2.8. Only the negotiated large tile cache persists.
use super::{CACHES, Image, bitmap};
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

pub(super) struct Entry<'a> {
    pub cache: u8,
    pub index: u16,
    pub w: u16,
    pub h: u16,
    pub key: Option<(u64, u16)>,
    data: Data<'a>,
}

enum Data<'a> {
    Classic {
        bytes: &'a [u8],
        depth: u16,
        encoding: u16,
    },
    Extended(bitmap::Extended<'a>),
}

impl<'a> Entry<'a> {
    pub fn read(mut body: Reader<'a>, kind: u8, flags: u16, desktop_depth: u16) -> Result<Self> {
        let mut entry = match kind {
            0 | 2 => {
                let cache = body.u8()?;
                body.skip(1)?;
                let w = u16::from(body.u8()?);
                let h = u16::from(body.u8()?);
                let depth = match (body.u8()?, desktop_depth) {
                    // xrdp may report the RGB555 depth in place of its storage width.
                    (15 | 16, 15) => 15,
                    (bits @ (8 | 16 | 24 | 32), _) => u16::from(bits),
                    _ => return Err(Error::Unsupported("cached bitmap depth")),
                };
                let size = usize::from(body.u16_le()?);
                let index = body.u16_le()?;
                let encoding = if kind == 2 { 1 | (flags & 0x400) } else { 0 };
                let data = Data::Classic {
                    bytes: body.take(size)?,
                    depth,
                    encoding,
                };
                Self {
                    cache,
                    index,
                    w,
                    h,
                    key: None,
                    data,
                }
            }
            4 | 5 | 8 => Self::modern(&mut body, kind, flags, desktop_depth)?,
            _ => return Err(Error::Unsupported("secondary drawing order")),
        };
        body.finish()?;
        if matches!(kind, 4 | 5 | 8) && flags & 0x800 != 0 {
            // MS-RDPEGDI 2.2.2.2.1.2.3 and .8 require receivers to ignore
            // cacheIndex for CBR2/CBR3_DO_NOT_CACHE and use the final slot.
            entry.index = last_slot(entry.cache)?;
            entry.key = None;
        }
        Ok(entry)
    }

    fn modern(body: &mut Reader<'a>, kind: u8, flags: u16, desktop_depth: u16) -> Result<Self> {
        let cache = (flags & 7) as u8;
        let depth = match (flags >> 3) & 15 {
            3 => 8,
            4 => 16,
            5 => 24,
            6 => 32,
            _ => return Err(Error::Unsupported("bitmap cache depth")),
        };
        let index = if kind == 8 { body.u16_le()? } else { 0 };
        let key = if kind == 8 || flags & 0x100 != 0 {
            let lo = u64::from(body.u32_le()?);
            let hi = u64::from(body.u32_le()?);
            (cache == PERSISTENT_ID).then_some((lo | hi << 32, desktop_depth))
        } else {
            None
        };
        if kind == 8 {
            let mut bitmap = bitmap::Extended::read(body)?;
            if bitmap.depth != depth {
                return Err(Error::Invalid("revision 3 bitmap depth"));
            }
            if depth == 16 && desktop_depth == 15 {
                bitmap.depth = 15;
            }
            return Ok(Self {
                cache,
                index,
                w: bitmap.width,
                h: bitmap.height,
                key,
                data: Data::Extended(bitmap),
            });
        }
        let depth = if depth == 16 && desktop_depth == 15 {
            15
        } else {
            depth
        };
        let w = compact16(body)?;
        let h = if flags & 0x80 != 0 {
            w
        } else {
            compact16(body)?
        };
        let size = compact32(body)?;
        let index = compact16(body)?;
        let encoding = if kind == 5 { 1 | (flags & 0x400) } else { 0 };
        let data = Data::Classic {
            bytes: body.take(size)?,
            depth,
            encoding,
        };
        Ok(Self {
            cache,
            index,
            w,
            h,
            key,
            data,
        })
    }

    pub fn decode(self, nscodec: bool) -> Result<bitmap::Bitmap<'a>> {
        let width = usize::from(self.w);
        let height = usize::from(self.h);
        match self.data {
            Data::Classic {
                bytes,
                depth,
                encoding,
            } => bitmap::cache_entry(bytes, width, height, depth, encoding),
            Data::Extended(bitmap) => Ok(bitmap::Bitmap {
                left: 0,
                top: 0,
                width,
                visible_width: width,
                visible_height: height,
                pixels: bitmap.pixels(nscodec)?,
            }),
        }
    }
}

pub(super) fn last_slot(cache: u8) -> Result<u16> {
    CACHES
        .get(usize::from(cache))
        .map(|(slots, _)| slots - 1)
        .ok_or(Error::Invalid("bitmap cache ID"))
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
