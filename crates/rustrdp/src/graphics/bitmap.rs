use crate::{Error, Limits, Result, wire::Reader};

use super::{nscodec, planar, rle};

/// TS_BITMAP_DATA_EX, shared by surface commands and bitmap cache revision 3.
pub(super) struct Extended<'a> {
    pub width: u16,
    pub height: u16,
    pub depth: u16,
    codec: u8,
    data: &'a [u8],
}
impl<'a> Extended<'a> {
    pub fn read(input: &mut Reader<'a>) -> Result<Self> {
        let depth = u16::from(input.u8()?);
        let flags = input.u8()?;
        input.skip(1)?;
        let codec = input.u8()?;
        let width = input.u16_le()?;
        let height = input.u16_le()?;
        let length = input.u32_le()? as usize;
        if flags & !1 != 0 {
            return Err(Error::Invalid("surface bitmap flags"));
        }
        if flags & 1 != 0 {
            // TS_COMPRESSED_BITMAP_HEADER_EX contains only identifiers/timestamps.
            input.skip(24)?;
        }
        let data = input.take(length)?;

        Ok(Self {
            width,
            height,
            depth,
            codec,
            data,
        })
    }
    pub fn pixels(self, nscodec: bool) -> Result<Pixels<'a>> {
        let Self {
            width,
            height,
            depth,
            codec,
            data,
        } = self;
        // Dimensions and decoded size checked by the consuming order.
        let width = usize::from(width);
        let height = usize::from(height);
        let bytes = width * height * 4;
        let pixels = match codec {
            0 => {
                if !matches!(depth, 8 | 15 | 16 | 24 | 32) {
                    return Err(Error::Unsupported("surface bitmap color depth"));
                }
                // Unencoded surface scan lines are packed, without TS_BITMAP_DATA padding.
                let stride = width * usize::from(depth.div_ceil(8));
                if data.len() != stride * height {
                    return Err(Error::Invalid("raw surface bitmap length"));
                }
                Pixels::Raw {
                    data,
                    stride,
                    depth,
                }
            }
            // MS-RDPNSC 3.1.8 permits RGB24 and ARGB32 images in a 32-bpp session.
            1 if nscodec && matches!(depth, 24 | 32) => {
                let planes = nscodec::Planes::parse(data, width, height)?;
                // Narrow, padded RLE planes can exceed the bitmap's share of
                // the update budget. Retain packed pixels in that case.
                if planes.owned_bytes() > bytes {
                    Pixels::Bgra(planes.bottom_up_bitmap()?)
                } else {
                    Pixels::NsCodec(Box::new(planes))
                }
            }
            1 if !nscodec => return Err(Error::Unsupported("unnegotiated NSCodec")),
            1 => return Err(Error::Invalid("NSCodec color depth")),
            _ => return Err(Error::Unsupported("surface bitmap codec")),
        };

        Ok(pixels)
    }
}

pub(super) struct Bitmap<'a> {
    pub left: usize,
    pub top: usize,
    pub visible_width: usize,
    pub visible_height: usize,
    pub width: usize,
    pub pixels: Pixels<'a>,
}

pub(super) enum Pixels<'a> {
    Solid {
        value: u32,
        depth: u16,
    },
    Raw {
        data: &'a [u8],
        stride: usize,
        depth: u16,
    },
    Interleaved {
        data: Vec<u32>,
        depth: u16,
    },
    // Keep raw rectangle descriptors compact in multi-rectangle updates.
    Planar(Box<planar::Planes<'a>>),
    NsCodec(Box<nscodec::Planes<'a>>),
    Bgra(Vec<u8>),
}

struct Encoded<'a> {
    left: usize,
    top: usize,
    visible_width: usize,
    visible_height: usize,
    width: usize,
    height: usize,
    depth: u16,
    raw_stride: Option<usize>,
    data: &'a [u8],
}

pub(super) fn update(data: &[u8], limits: Limits) -> Result<Vec<Bitmap<'_>>> {
    if data.len() > limits.max_pdu {
        return Err(Error::Limit("bitmap update"));
    }
    let mut input = Reader::new(data);
    if input.u16_le()? != 1 {
        return Err(Error::Invalid("bitmap update type"));
    }
    let count = usize::from(input.u16_le()?);
    if count > input.remaining_len() / 18 {
        return Err(Error::Truncated);
    }
    let mut encoded = Vec::with_capacity(count);
    let mut decoded_size = 0usize;
    for _ in 0..count {
        let left = usize::from(input.u16_le()?);
        let top = usize::from(input.u16_le()?);
        let right = usize::from(input.u16_le()?);
        let bottom = usize::from(input.u16_le()?);
        let width = usize::from(input.u16_le()?);
        let height = usize::from(input.u16_le()?);
        let depth = input.u16_le()?;
        let flags = input.u16_le()?;
        let length = usize::from(input.u16_le()?);
        if width == 0
            || height == 0
            || right < left
            || bottom < top
            || right - left + 1 > width
            || bottom - top + 1 > height
        {
            return Err(Error::Invalid("bitmap rectangle"));
        }
        if width > usize::from(limits.max_width) || height > usize::from(limits.max_height) {
            return Err(Error::Limit("bitmap dimensions"));
        }
        if !matches!(depth, 8 | 15 | 16 | 24 | 32) {
            return Err(Error::Unsupported("bitmap color depth"));
        }
        if flags & !0x0401 != 0 {
            return Err(Error::Invalid("bitmap flags"));
        }
        let size = width
            .checked_mul(height)
            .and_then(|n| n.checked_mul(4))
            .ok_or(Error::Limit("bitmap size"))?;
        decoded_size = decoded_size
            .checked_add(size)
            .ok_or(Error::Limit("bitmap update size"))?;
        if decoded_size > limits.max_bitmap_bytes {
            return Err(Error::Limit("bitmap update size"));
        }
        let mut block = Encoded::read(input.take(length)?, width, height, depth, flags)?;
        block.left = left;
        block.top = top;
        block.visible_width = right - left + 1;
        block.visible_height = bottom - top + 1;
        encoded.push(block);
    }
    if !input.is_empty() {
        return Err(Error::Invalid("trailing bitmap update data"));
    }
    encoded.into_iter().map(Encoded::decode).collect()
}

impl<'a> Encoded<'a> {
    fn read(bytes: &'a [u8], width: usize, height: usize, depth: u16, flags: u16) -> Result<Self> {
        let compressed = flags & 1 != 0;
        let mut payload = Reader::new(bytes);
        if compressed && flags & 0x0400 == 0 {
            let first_row = payload.u16_le()?;
            let body_size = usize::from(payload.u16_le()?);
            payload.skip(4)?;
            if first_row != 0 || body_size != payload.remaining_len() {
                return Err(Error::Invalid("bitmap compression header"));
            }
        }
        let data = payload.remaining();
        let raw_stride = if compressed {
            None
        } else {
            // TS_BITMAP_DATA pads bottom-up scan lines to a multiple of four bytes.
            let stride = (width * usize::from(depth.div_ceil(8))).next_multiple_of(4);
            if data.len() != stride * height {
                return Err(Error::Invalid("raw bitmap length"));
            }
            Some(stride)
        };

        Ok(Self {
            left: 0,
            top: 0,
            visible_width: width,
            visible_height: height,
            width,
            height,
            depth,
            raw_stride,
            data,
        })
    }

    fn decode(self) -> Result<Bitmap<'a>> {
        let pixels = if let Some(stride) = self.raw_stride {
            Pixels::Raw {
                data: self.data,
                stride,
                depth: self.depth,
            }
        } else if self.depth == 32 {
            Pixels::Planar(Box::new(planar::Planes::parse(
                self.data,
                self.width,
                self.height,
            )?))
        } else {
            rle::decode(self.data, self.width, self.height, self.depth)?
        };
        Ok(Bitmap {
            left: self.left,
            top: self.top,
            visible_width: self.visible_width,
            visible_height: self.visible_height,
            width: self.width,
            pixels,
        })
    }
}

pub(super) fn cache_entry(
    bytes: &[u8],
    width: usize,
    height: usize,
    depth: u16,
    flags: u16,
) -> Result<Bitmap<'_>> {
    Encoded::read(bytes, width, height, depth, flags)?.decode()
}

impl Bitmap<'_> {
    pub(super) fn indexed(&self) -> bool {
        matches!(
            self.pixels,
            Pixels::Raw { depth: 8, .. }
                | Pixels::Solid { depth: 8, .. }
                | Pixels::Interleaved { depth: 8, .. }
        )
    }

    /// Paint only the visible prefix of a row, after the whole update has been validated.
    pub(super) fn paint_row(
        &self,
        y: usize,
        pixels: &mut [[u8; 4]],
        mut indices: Option<&mut [u16]>,
        palette: &[[u8; 4]; 256],
    ) {
        if !self.indexed()
            && let Some(indices) = indices.as_deref_mut()
        {
            indices.fill(256);
        }
        match &self.pixels {
            Pixels::Solid { value, depth } => {
                pixels.fill(color(*value, *depth, palette));
                if *depth == 8
                    && let Some(indices) = indices
                {
                    indices.fill(*value as u16);
                }
            }
            Pixels::Planar(planes) => planes.write_bitmap_row(y, pixels),
            Pixels::NsCodec(planes) => planes.write_bitmap_row(y, pixels),
            Pixels::Bgra(data) => {
                let start = y * self.width * 4;
                let row = pixels.as_flattened_mut();
                row.copy_from_slice(&data[start..start + row.len()]);
            }
            Pixels::Interleaved { data, depth } => {
                let start = data.len() - (y + 1) * self.width;
                write_values(
                    pixels,
                    indices,
                    *depth,
                    palette,
                    data[start..].iter().copied(),
                );
            }
            Pixels::Raw {
                data,
                stride,
                depth,
            } => {
                let start = data.len() - (y + 1) * stride;
                let row = &data[start..start + stride];
                match depth {
                    32 => super::copy_opaque_pixels(pixels, row.as_chunks::<4>().0),
                    24 => {
                        for (pixel, &[b, g, r]) in pixels.iter_mut().zip(row.as_chunks::<3>().0) {
                            *pixel = [b, g, r, 255];
                        }
                    }
                    8 => write_values(
                        pixels,
                        indices,
                        *depth,
                        palette,
                        row.iter().copied().map(u32::from),
                    ),
                    _ => write_values(
                        pixels,
                        indices,
                        *depth,
                        palette,
                        row.as_chunks::<2>()
                            .0
                            .iter()
                            .map(|&p| u32::from(u16::from_le_bytes(p))),
                    ),
                }
            }
        }
    }
}

fn write_values(
    pixels: &mut [[u8; 4]],
    indices: Option<&mut [u16]>,
    depth: u16,
    palette: &[[u8; 4]; 256],
    values: impl Iterator<Item = u32>,
) {
    if depth == 8
        && let Some(indices) = indices
    {
        for ((pixel, index), value) in pixels.iter_mut().zip(indices).zip(values) {
            *index = u16::from(value as u8);
            *pixel = palette[*index as usize];
        }
    } else {
        for (pixel, value) in pixels.iter_mut().zip(values) {
            *pixel = color(value, depth, palette);
        }
    }
}

pub(super) fn color(value: u32, depth: u16, palette: &[[u8; 4]; 256]) -> [u8; 4] {
    let expand5 = |n: u32| ((n << 3) | (n >> 2)) as u8;
    match depth {
        8 => palette[value as u8 as usize],
        15 => [
            expand5(value & 31),
            expand5((value >> 5) & 31),
            expand5((value >> 10) & 31),
            255,
        ],
        16 => {
            let green = (value >> 5) & 63;
            [
                expand5(value & 31),
                ((green << 2) | (green >> 4)) as u8,
                expand5((value >> 11) & 31),
                255,
            ]
        }
        _ => [value as u8, (value >> 8) as u8, (value >> 16) as u8, 255],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphics::{Graphics, tests::bitmap};

    #[test]
    fn complete_interleaved_runs_fill_only_visible_pixels_without_expanding_the_rectangle() {
        for depth in [8u16, 15, 16, 24] {
            for (width, header, value) in [
                (4u16, &[0x68][..], 1u32),
                (16, &[0x60, 0], 1),
                (256, &[0xf3, 0, 2], 1),
                (256, &[0xf0, 0, 2], 0),
            ] {
                let mut data = header.to_vec();
                if value != 0 {
                    data.extend_from_slice(&value.to_le_bytes()[..usize::from(depth.div_ceil(8))]);
                }
                let packet = bitmap(1, 0, width, 2, depth, 0x401, &data);
                let mut graphics = Graphics::new(2, 2, Limits::default()).unwrap();
                graphics.bitmap_update(&packet).unwrap();
                let painted = color(value, depth, &graphics.palette);
                assert_eq!(
                    graphics.pixels().as_chunks::<4>().0,
                    [[0, 0, 0, 255], painted].repeat(2)
                );
                if depth == 8 {
                    let mut palette = [2, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0];
                    palette[8 + value as usize * 3] = 123;
                    assert!(graphics.palette_update(&palette).unwrap());
                    assert_eq!(
                        graphics.pixels().as_chunks::<4>().0,
                        [[0, 0, 0, 255], [0, 0, 123, 255]].repeat(2)
                    );
                }
                let images = update(&packet, Limits::default()).unwrap();
                assert!(
                    matches!(images[0].pixels, Pixels::Solid { value: v, depth: d } if v == value && d == depth)
                );
                data.push(0xfe);
                let malformed = bitmap(1, 0, width, 2, depth, 0x401, &data);
                assert!(graphics.bitmap_update(&malformed).is_err());
            }
        }
    }

    #[test]
    fn complete_interleaved_literal_paints_borrowed_packed_rows_bottom_up() {
        // At 24 bpp these three-pixel rows have nine bytes and no padding.
        let mut data = vec![0x86];
        data.extend(1..=18);
        let packet = bitmap(0, 0, 3, 2, 24, 0x401, &data);
        let mut graphics = Graphics::new(2, 2, Limits::default()).unwrap();
        graphics.bitmap_update(&packet).unwrap();
        assert_eq!(
            graphics.pixels().as_chunks::<4>().0,
            [
                [10, 11, 12, 255],
                [13, 14, 15, 255],
                [1, 2, 3, 255],
                [4, 5, 6, 255],
            ]
        );
        let images = update(&packet, Limits::default()).unwrap();
        assert!(
            matches!(images[0].pixels, Pixels::Raw { data: rows, stride: 9, depth: 24 }
            if std::ptr::eq(rows.as_ptr(), packet[packet.len() - 18..].as_ptr()))
        );
    }

    #[test]
    fn clipped_planar_bitmap_combines_only_pixels_painted_on_the_desktop() {
        let mut graphics = Graphics::new(3, 2, Limits::default()).unwrap();
        // The encoded bitmap is 4x3. Its destination shows three columns,
        // of which only two fit on this desktop. The bottom row is also clipped.
        let mut packet: Vec<_> = [1u16, 1, 1, 0, 3, 2, 4, 3, 32, 0x401, 49]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect();
        packet.push(0); // Raw A, R, G, B planes in bottom-up row order.
        for base in [192u8, 64, 32, 0] {
            packet.extend((0..12).map(|index| base + index));
        }
        planar::COMBINED_PIXELS.set(0);
        graphics.bitmap_update(&packet).unwrap();
        assert_eq!(
            graphics.pixels().as_chunks::<4>().0,
            [
                [0, 0, 0, 255],
                [8, 40, 72, 200],
                [9, 41, 73, 201],
                [0, 0, 0, 255],
                [4, 36, 68, 196],
                [5, 37, 69, 197]
            ]
        );
        assert_eq!(planar::COMBINED_PIXELS.get(), 4);
    }

    #[test]
    fn truncated_offscreen_plane_rejects_the_whole_bitmap_update() {
        let mut graphics = Graphics::new(1, 1, Limits::default()).unwrap();
        graphics.take_damage();
        let mut packet: Vec<_> = [1u16, 2].into_iter().flat_map(u16::to_le_bytes).collect();
        // The visible rectangle is valid. The second rectangle's last RLE
        // plane is incomplete, even though its destination is off screen.
        for (x, planes) in [
            (0, &[0x20, 1, 2, 3][..]),
            (1, &[0x30, 0x10, 1, 0x10, 2, 0x10]),
        ] {
            for field in [x, 0, x, 0, 1, 1, 32, 0x401, planes.len() as u16] {
                packet.extend(field.to_le_bytes());
            }
            packet.extend(planes);
        }
        assert_eq!(graphics.bitmap_update(&packet), Err(Error::Truncated));
        assert_eq!(graphics.pixels(), &[0, 0, 0, 255]);
        assert_eq!(graphics.take_damage(), None);
    }

    #[test]
    fn raw_bitmap_keeps_wire_rows_until_painted() {
        let mut packet: Vec<_> = [1u16, 1, 0, 0, 0, 1, 1, 2, 24, 0, 8]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect();
        let start = packet.len();
        packet.extend([1, 2, 3, 88, 4, 5, 6, 99]);
        let images = update(&packet, Limits::default()).unwrap();
        let Pixels::Raw { data, .. } = images[0].pixels else {
            panic!("expected borrowed raw pixels");
        };
        assert_eq!(data.as_ptr(), packet[start..].as_ptr());
    }

    #[test]
    fn raw_and_interleaved_rows_paint_only_the_visible_colors_at_each_depth() {
        let mut graphics = Graphics::new(2, 2, Limits::default()).unwrap();
        let palette = [2, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 255, 0, 0, 0, 0, 255];
        let black = [0, 0, 0, 255];
        let expected = [[0, 0, 255, 255], black, [255, 0, 0, 255], black];
        for (depth, blue, red) in [
            (8u16, &[2][..], &[1][..]),
            (15, &[31, 0], &[0, 124]),
            (16, &[31, 0], &[0, 248]),
            (24, &[255, 0, 0], &[0, 0, 255]),
            (32, &[255, 0, 0, 9], &[0, 0, 255, 25]),
        ] {
            let blank = vec![0; red.len()];
            let rows = [[blue, &blank].concat(), [red, &blank].concat()];
            for compressed in [false, true] {
                if compressed && depth == 32 {
                    continue; // 32-bpp compression uses Planar rather than Interleaved RLE.
                }
                let mut data = Vec::new();
                if compressed {
                    data.push(0x84); // Four literal pixels.
                    data.extend(rows.concat());
                } else {
                    for row in &rows {
                        data.extend(row);
                        data.resize(data.len().next_multiple_of(4), 0xcc);
                    }
                }
                let flags = if compressed { 0x401 } else { 0 };
                let mut update: Vec<_> = [1, 1, 0, 0, 0, 1, 2, 2, depth, flags, data.len() as u16]
                    .into_iter()
                    .flat_map(u16::to_le_bytes)
                    .collect();
                update.extend(data);
                graphics.palette_update(&palette).unwrap();
                graphics.bitmap_update(&update).unwrap();
                assert_eq!(graphics.pixels(), expected.as_flattened(), "{depth} bpp");
                let changed = graphics
                    .palette_update(&[2, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 255, 0])
                    .unwrap();
                assert_eq!(changed, depth == 8);
            }
        }
    }
}
