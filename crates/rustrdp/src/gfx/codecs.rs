use crate::{Error, Limits, Result};

use super::{Rect, Surface, avc::Avc};

#[derive(Default)]
pub(super) struct Codecs {
    avc: Option<Avc>,
    factory: Option<crate::Avc420Factory>,
}

impl Codecs {
    pub(super) fn new(factory: Option<crate::Avc420Factory>) -> Self {
        Self { avc: None, factory }
    }

    pub(super) fn take_avc_audit(&mut self) -> (u64, u64) {
        self.avc.as_mut().map_or((0, 0), Avc::take_audit)
    }
}

pub(super) fn decode(
    surface: &mut Surface,
    codec: u16,
    rect: Rect,
    data: &[u8],
    limits: Limits,
    clear: &mut super::clear::Decoder,
    rfx: &mut super::rfx::Decoder,
) -> Result<()> {
    let size = rect.width() * rect.height() * 4;
    if size == 0 {
        return Err(Error::Invalid("empty graphics bitmap"));
    }
    if size > limits.max_bitmap_bytes || data.len() > limits.max_channel_message {
        return Err(Error::Limit("graphics bitmap"));
    }
    match codec {
        0 => {
            if data.len() != size {
                return Err(Error::Invalid("uncompressed graphics bitmap length"));
            }
            put_rgb(surface, rect, data, rect.width());
        }
        3 => {
            rfx.decode(data, |x, y, pixels, regions| {
                let left = usize::from(rect.left) + usize::from(x) * 64;
                let top = usize::from(rect.top) + usize::from(y) * 64;
                if left >= usize::from(rect.right) || top >= usize::from(rect.bottom) {
                    return Ok(());
                }
                let tile = Rect {
                    left: left as u16,
                    top: top as u16,
                    right: (left + 64).min(usize::from(rect.right)) as u16,
                    bottom: (top + 64).min(usize::from(rect.bottom)) as u16,
                };
                for region in regions {
                    let region = Rect {
                        left: rect.left.saturating_add(region.left),
                        top: rect.top.saturating_add(region.top),
                        right: rect.left.saturating_add(region.right),
                        bottom: rect.top.saturating_add(region.bottom),
                    };
                    if let Some(part) = tile.intersect(region) {
                        let source = tile_pixels(part, left, top, pixels)?;
                        put_rgb(surface, part, source, 64);
                    }
                }
                Ok(())
            })?;
        }
        8 => {
            let pixels = clear.decode(data, rect.width() as u16, rect.height() as u16)?;
            if pixels.len() != size {
                return Err(Error::Invalid("ClearCodec bitmap dimensions"));
            }
            put_rgb(surface, rect, &pixels, rect.width());
        }
        10 => {
            crate::graphics::planar::decode_to_surface(
                data,
                rect.width(),
                rect.height(),
                surface.rows_mut(rect),
            )?;
            surface.dirty(rect);
        }
        11 | 14 | 15 => {
            if surface.codecs.avc.is_none() {
                surface.codecs.avc = Some(Avc::with_platform(
                    surface.width,
                    surface.height,
                    limits,
                    surface.codecs.factory,
                )?);
            }
            let decoder = surface
                .codecs
                .avc
                .as_mut()
                .ok_or(Error::Invalid("graphics AVC decoder"))?;
            let regions = decoder.decode(
                codec,
                data,
                &mut surface.pixels,
                surface.width,
                surface.height,
            )?;
            for region in regions {
                surface.dirty(region);
            }
        }
        12 => {
            let alpha = super::alpha::decode(data, rect.width() as u16, rect.height() as u16)?;
            for (pixels, values) in surface.rows_mut(rect).zip(alpha.chunks_exact(rect.width())) {
                for (pixel, &value) in pixels.as_chunks_mut::<4>().0.iter_mut().zip(values) {
                    pixel[3] = value;
                }
            }
            // Alpha leaves desktop RGB intact (MS-RDPEGFX 3.3.5.1).
            surface.refresh_mapping();
        }
        _ => return Err(Error::Unsupported("graphics bitmap codec")),
    }
    Ok(())
}

// MS-RDPEGFX 3.3.5.1: WIRE_TO_SURFACE_1 color updates leave the alpha channel in place.
fn put_rgb(surface: &mut Surface, rect: Rect, pixels: &[u8], stride: usize) {
    const RGB: u32 = 0x00ff_ffff;
    surface.put_changed(
        rect,
        pixels,
        stride,
        |target, source| {
            target != source
                && target
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(source.as_chunks::<4>().0)
                    .any(|(to, from)| {
                        (u32::from_le_bytes(*to) ^ u32::from_le_bytes(*from)) & RGB != 0
                    })
        },
        |target, source| {
            for (to, from) in target
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(source.as_chunks::<4>().0)
            {
                // Packed pixels let the compiler blend successive BGRA values in SIMD lanes.
                let alpha = u32::from_le_bytes(*to) & !RGB;
                *to = (alpha | (u32::from_le_bytes(*from) & RGB)).to_le_bytes();
            }
        },
    );
}

pub(super) fn tile_pixels(rect: Rect, left: usize, top: usize, pixels: &[u8]) -> Result<&[u8]> {
    if usize::from(rect.left) < left
        || usize::from(rect.top) < top
        || usize::from(rect.right) > left + 64
        || usize::from(rect.bottom) > top + 64
        || pixels.len() != 64 * 64 * 4
    {
        return Err(Error::Invalid("graphics tile bounds"));
    }
    if rect.width() == 0 || rect.height() == 0 {
        return Ok(&[]);
    }
    let source = ((usize::from(rect.top) - top) * 64 + usize::from(rect.left) - left) * 4;
    Ok(&pixels[source..])
}
