use std::borrow::Cow;

use crate::{Error, Result, wire::Reader};

#[cfg(test)]
thread_local! {
    pub(super) static COMBINED_PIXELS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static CHROMA_SAMPLES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static DELTA_DECODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    #[cfg(feature = "graphics")]
    static EXPANDED_PLANE_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(feature = "graphics")]
pub(crate) fn decode_to_surface<'a>(
    data: &[u8],
    width: usize,
    height: usize,
    rows: impl Iterator<Item = &'a mut [u8]>,
) -> Result<()> {
    // MS-RDPEGFX 3.3.5.1: color updates preserve the surface's separate alpha channel.
    let planes = Planes::read(data, width, height, false)?;
    for (y, row) in rows.enumerate() {
        planes.write_row(y, row.as_chunks_mut::<4>().0, false);
    }
    Ok(())
}

// MS-RDPEGDI 2.2.2.5.1 and 3.1.9: validated color planes in wire row order.
pub(super) struct Planes<'a> {
    width: usize,
    height: usize,
    chroma_width: usize,
    loss: u8,
    subsampled: bool,
    alpha: Option<Cow<'a, [u8]>>,
    red_or_luma: Cow<'a, [u8]>,
    green_or_co: Cow<'a, [u8]>,
    blue_or_cg: Cow<'a, [u8]>,
}

impl<'a> Planes<'a> {
    pub(super) fn parse(data: &'a [u8], width: usize, height: usize) -> Result<Self> {
        Self::read(data, width, height, true)
    }

    fn read(data: &'a [u8], width: usize, height: usize, keep_alpha: bool) -> Result<Self> {
        width
            .checked_mul(height)
            .and_then(|n| n.checked_mul(4))
            .filter(|n| *n > 0)
            .ok_or(Error::Invalid("planar bitmap dimensions"))?;
        let mut input = Reader::new(data);
        let format = input.u8()?;
        if format & 0xc0 != 0 {
            return Err(Error::Invalid("planar bitmap flags"));
        }
        let loss = format & 7;
        let subsampled = format & 8 != 0;
        if subsampled && loss == 0 {
            return Err(Error::Invalid("chroma subsampling without YCoCg"));
        }
        let rle = format & 0x10 != 0;
        let alpha = if format & 0x20 != 0 {
            None
        } else if keep_alpha {
            Some(plane(&mut input, width, height, rle)?)
        } else {
            if rle {
                rle_segments(&mut input, width, height, |_, _, _, _| {})?;
            } else {
                input.skip(width * height)?;
            }
            None
        };
        let (chroma_width, chroma_height) = if subsampled {
            (width.div_ceil(2), height.div_ceil(2))
        } else {
            (width, height)
        };
        let red_or_luma = plane(&mut input, width, height, rle)?;
        let green_or_co = plane(&mut input, chroma_width, chroma_height, rle)?;
        let blue_or_cg = plane(&mut input, chroma_width, chroma_height, rle)?;
        if !rle && input.remaining_len() == 1 {
            input.skip(1)?;
        }
        if !input.is_empty() {
            return Err(Error::Invalid("trailing planar bitmap data"));
        }
        Ok(Self {
            width,
            height,
            chroma_width,
            loss,
            subsampled,
            alpha,
            red_or_luma,
            green_or_co,
            blue_or_cg,
        })
    }

    /// Classic bitmap rows are bottom-up and include alpha when present.
    pub(super) fn write_bitmap_row(&self, y: usize, pixels: &mut [[u8; 4]]) {
        self.write_row(self.height - 1 - y, pixels, true);
    }

    fn write_row(&self, y: usize, pixels: &mut [[u8; 4]], copy_alpha: bool) {
        #[cfg(test)]
        COMBINED_PIXELS.update(|count| count + pixels.len());
        if self.subsampled {
            self.write_ycocg_row::<2>(y, pixels, copy_alpha);
        } else if self.loss != 0 {
            self.write_ycocg_row::<1>(y, pixels, copy_alpha);
        } else {
            for (x, pixel) in pixels.iter_mut().enumerate() {
                let source = y * self.width + x;
                let color = [
                    self.blue_or_cg[source],
                    self.green_or_co[source],
                    self.red_or_luma[source],
                ];
                self.store_pixel(source, color, pixel, copy_alpha);
            }
        }
    }

    fn write_ycocg_row<const GROUP: usize>(
        &self,
        y: usize,
        pixels: &mut [[u8; 4]],
        copy_alpha: bool,
    ) {
        let chroma_row = (y / GROUP) * self.chroma_width;
        // MS-RDPEGDI 3.1.9.1.3: a subsampled chroma pair covers a 2x2 block.
        for (column, group) in pixels.chunks_mut(GROUP).enumerate() {
            let chroma = chroma_row + column;
            let offsets =
                chroma_offsets(self.green_or_co[chroma], self.blue_or_cg[chroma], self.loss);
            for (i, pixel) in group.iter_mut().enumerate() {
                let source = y * self.width + column * GROUP + i;
                let luma = i16::from(self.red_or_luma[source]);
                let color = offsets.map(|offset| (luma + offset).clamp(0, 255) as u8);
                self.store_pixel(source, color, pixel, copy_alpha);
            }
        }
    }

    fn store_pixel(&self, source: usize, color: [u8; 3], pixel: &mut [u8; 4], copy_alpha: bool) {
        pixel[..3].copy_from_slice(&color);
        if copy_alpha {
            pixel[3] = self.alpha.as_ref().map_or(255, |plane| plane[source]);
        }
    }
}

fn chroma_offsets(co: u8, cg: u8, loss: u8) -> [i16; 3] {
    #[cfg(test)]
    CHROMA_SAMPLES.update(|count| count + 1);
    // Recover the two's-complement nine-bit chroma before the inverse matrix.
    // CLL >= 1 makes both values even, so division by two is exact.
    let recover = |value: u8| {
        let bits = (i16::from(value) << loss) & 0x1ff;
        (if bits & 0x100 == 0 {
            bits
        } else {
            bits - 0x200
        }) / 2
    };
    let co = recover(co);
    let cg = recover(cg);
    // Apply the Microsoft R/B interchange required for RDP bitmap YCoCg
    // by MS-RDPEGDI 3.1.9.1.2, then store the corrected color as BGR.
    [co - cg, cg, -co - cg]
}

fn plane<'a>(
    input: &mut Reader<'a>,
    width: usize,
    height: usize,
    rle: bool,
) -> Result<Cow<'a, [u8]>> {
    let count = width
        .checked_mul(height)
        .ok_or(Error::Limit("planar bitmap size"))?;
    if !rle {
        return Ok(Cow::Borrowed(input.take(count)?));
    }
    #[cfg(all(test, feature = "graphics"))]
    EXPANDED_PLANE_BYTES.update(|bytes| bytes + count);
    let mut plane = Vec::with_capacity(count);
    rle_segments(input, width, height, |y, raw, last, run| {
        if y == 0 {
            plane.extend_from_slice(raw);
            plane.resize(plane.len() + run, last);
            return;
        }
        for &byte in raw {
            plane.push(plane[plane.len() - width].wrapping_add(delta(byte)));
        }
        if run > 0 {
            // MS-RDPEGDI 3.1.9.2: a repeated delta refers to the matching
            // columns of the preceding scanline, including zero-delta runs.
            let start = plane.len();
            let above = start - width;
            plane.extend_from_within(above..above + run);
            if last != 0 {
                let delta = delta(last);
                for value in &mut plane[start..] {
                    *value = value.wrapping_add(delta);
                }
            }
        }
    })?;
    Ok(Cow::Owned(plane))
}

fn rle_segments(
    input: &mut Reader<'_>,
    width: usize,
    height: usize,
    mut visit: impl FnMut(usize, &[u8], u8, usize),
) -> Result<()> {
    for y in 0..height {
        let mut remaining = width;
        let mut last = 0;
        while remaining != 0 {
            let control = input.u8()?;
            let mut raw = usize::from(control >> 4);
            let mut run = usize::from(control & 15);
            if run == 1 || run == 2 {
                run = run * 16 + raw;
                raw = 0;
            }
            if raw + run == 0 || raw + run > remaining {
                return Err(Error::Invalid("planar RLE scanline length"));
            }
            remaining -= raw + run;
            let raw = input.take(raw)?;
            if let Some(&byte) = raw.last() {
                last = byte;
            }
            visit(y, raw, last, run);
        }
    }
    Ok(())
}

fn delta(encoded: u8) -> u8 {
    #[cfg(test)]
    DELTA_DECODES.update(|count| count + 1);
    if encoded & 1 == 0 {
        encoded >> 1
    } else {
        (encoded >> 1).wrapping_add(1).wrapping_neg()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(data: &[u8], width: usize, height: usize) -> Result<Vec<u8>> {
        let planes = Planes::parse(data, width, height)?;
        let mut pixels = vec![0; width * height * 4];
        for (y, row) in pixels.chunks_exact_mut(width * 4).enumerate() {
            planes.write_bitmap_row(y, row.as_chunks_mut::<4>().0);
        }
        Ok(pixels)
    }

    #[test]
    fn raw_plane_uses_the_packet_bytes_and_leaves_the_next_plane_unread() {
        let packet = [1, 2, 3, 4, 5];
        let mut input = Reader::new(&packet);
        let decoded = plane(&mut input, 2, 2, false).unwrap();
        assert_eq!(&decoded[..], &packet[..4]);
        assert_eq!(decoded.as_ptr(), packet.as_ptr());
        assert_eq!(input.remaining(), &[5]);
    }

    #[test]
    fn raw_planes_are_bgra_and_bottom_up() {
        assert_eq!(
            decode(&[0x20, 10, 11, 20, 21, 30, 31, 0], 1, 2).unwrap(),
            [31, 21, 11, 255, 30, 20, 10, 255]
        );
    }

    #[cfg(feature = "graphics")]
    #[test]
    fn surface_rle_validates_alpha_without_expanding_it() {
        let data = [
            0x10, 0x13, 40, 0x04, // alpha, then unchanged on the second scanline
            0x13, 9, 0x04, // red
            0x13, 8, 0x04, // green
            0x13, 7, 0x04, // blue
        ];
        let paint = |data: &[u8], surface: &mut [[u8; 16]; 2]| {
            decode_to_surface(data, 4, 2, surface.iter_mut().map(|row| row.as_mut_slice()))
        };
        let mut surface = [[19; 16]; 2];
        EXPANDED_PLANE_BYTES.set(0);
        paint(&data, &mut surface).unwrap();
        assert_eq!(
            surface.as_flattened().as_chunks::<4>().0,
            &[[7, 8, 9, 19]; 8]
        );
        assert_eq!(EXPANDED_PLANE_BYTES.get(), 3 * 8);
        assert_eq!(
            decode(&data, 4, 2).unwrap().as_chunks::<4>().0,
            &[[7, 8, 9, 40]; 8]
        );

        let mut invalid = data;
        invalid[3] = 0x05;
        let before = surface;
        assert!(paint(&invalid, &mut surface).is_err());
        assert_eq!(surface, before);
    }

    #[test]
    fn rle_delta_and_extended_runs() {
        // The three scanlines of MS-RDPEGDI 3.1.9.2.1, including signed wraparound.
        let mut input = Reader::new(&[
            0x13, 0xff, 0x20, 0xfe, 0xfd, 0x60, 0x01, 0x7d, 0xf5, 0xc2, 0x9a, 0x38, 0x60, 0x01,
            0x67, 0x8b, 0xa3, 0x78, 0xaf,
        ]);
        assert_eq!(
            plane(&mut input, 6, 3, true).unwrap().as_ref(),
            [
                255, 255, 255, 255, 254, 253, 254, 192, 132, 96, 75, 25, 253, 140, 62, 14, 135, 193
            ]
        );
        let mut input = Reader::new(&[0x10, 42, 0x01]);
        assert_eq!(plane(&mut input, 17, 1, true).unwrap().as_ref(), [42; 17]);
    }

    #[test]
    fn repeated_deltas_apply_to_distinct_columns_without_decoding_each_pixel() {
        let first: Vec<u8> = (0..47).map(|x| (x * 17) as u8).collect();
        let mut wire = Vec::new();
        for literals in first.chunks(15) {
            wire.push((literals.len() as u8) << 4);
            wire.extend(literals);
        }
        wire.extend([0xf2, 0x10, 2, 0xe2, 0x10, 3, 0xe2]);
        // A 47-pixel zero run copies the previous row. The following rows
        // each have one literal delta and a 46-pixel continuation of it.
        let expected: Vec<u8> = [0, 0, 1, 255]
            .into_iter()
            .flat_map(|offset| first.iter().map(move |&value| value.wrapping_add(offset)))
            .collect();
        DELTA_DECODES.set(0);
        let mut reader = Reader::new(&wire);
        assert_eq!(plane(&mut reader, 47, 4, true).unwrap().as_ref(), expected);
        reader.finish().unwrap();
        let decodes = DELTA_DECODES.get();
        assert!(
            decodes <= 4,
            "{decodes} delta decodes for two literal deltas and their runs"
        );
    }

    #[test]
    fn invalid_planes_are_rejected() {
        assert!(decode(&[0x30, 0], 1, 1).is_err());
        assert!(decode(&[0x30, 0x20, 1, 2], 1, 1).is_err());
        assert!(decode(&[0x20, 1, 2], 1, 1).is_err());
        assert_eq!(decode(&[0x21], 1, 1), Err(Error::Truncated));
        assert!(matches!(
            decode(&[0x28, 0, 0, 0], 1, 1),
            Err(Error::Invalid(_))
        ));
        assert!(decode(&[0x60, 0, 0, 0], 1, 1).is_err());
        assert!(decode(&[0x20, 0, 0, 0, 0, 0], 1, 1).is_err());
        assert!(decode(&[0x20], 0, 1).is_err());
        assert!(decode(&[0x20], usize::MAX, 2).is_err());
    }

    #[test]
    fn ycocg_recovers_signed_chroma_and_clamps_without_changing_alpha() {
        let data = [
            0x01, 17, 34, 51, 68, // alpha
            100, 100, 0, 250, // luma
            10, 246, 127, 128, // Co / 2, in two's complement
            5, 251, 128, 127, // Cg / 2
        ];
        assert_eq!(
            decode(&data, 4, 1).unwrap(),
            [
                105, 105, 85, 17, 95, 95, 115, 34, 255, 0, 1, 51, 0, 255, 251, 68,
            ]
        );
        // Co=128 and Cg=-128 survive every specified loss level exactly.
        for loss in 1..=7 {
            let data = [0x20 | loss, 128, 1 << (7 - loss), 3 << (7 - loss)];
            assert_eq!(decode(&data, 1, 1).unwrap(), [255, 64, 128, 255]);
        }
    }

    #[test]
    fn subsampled_bitmap_recovers_chroma_once_per_visible_pair() {
        use crate::{Limits, graphics::Graphics};

        // Five columns and three bottom-up scanlines, clipped to the top-left 3x2.
        let mut packet: Vec<_> = [1u16, 1, 0, 0, 4, 2, 5, 3, 32, 0x401, 43]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect();
        packet.push(0x09);
        packet.extend(1..=15); // alpha
        packet.extend(50..65); // luma
        packet.extend([1, 255, 0, 253, 4, 0]); // Co
        packet.extend([254, 3, 0, 2, 255, 0]); // Cg
        let mut graphics = Graphics::new(3, 2, Limits::default()).unwrap();
        CHROMA_SAMPLES.set(0);
        graphics.bitmap_update(&packet).unwrap();
        assert_eq!(
            graphics.pixels().as_chunks::<4>().0,
            [
                [55, 62, 61, 11],
                [56, 63, 62, 12],
                [67, 61, 59, 13],
                [58, 53, 56, 6],
                [59, 54, 57, 7],
                [53, 60, 55, 8],
            ],
        );
        assert_eq!(CHROMA_SAMPLES.get(), 4);
    }

    #[test]
    fn odd_chroma_planes_expand_before_bottom_up_conversion() {
        let raw = [
            0x29, 10, 20, 30, 40, 50, 60, 70, 80, 90, // 3x3 luma, bottom up
            1, 2, 3, 4, // 2x2 Co plane
            0, 0, 0, 0, // 2x2 Cg plane
        ];
        let expected = [
            73, 70, 67, 255, 83, 80, 77, 255, 94, 90, 86, 255, 41, 40, 39, 255, 51, 50, 49, 255,
            62, 60, 58, 255, 11, 10, 9, 255, 21, 20, 19, 255, 32, 30, 28, 255,
        ];
        assert_eq!(decode(&raw, 3, 3).unwrap(), expected);
        let rle = [
            0x39, 0x30, 10, 20, 30, 0x30, 60, 60, 60, 0x30, 60, 60, 60, 0x20, 1, 2, 0x20, 4, 4,
            0x20, 0, 0, 0x20, 0, 0,
        ];
        assert_eq!(decode(&rle, 3, 3).unwrap(), expected);
        #[cfg(feature = "graphics")]
        for data in [&raw[..], &rle[..]] {
            let mut surface = [[19u8; 12]; 3];
            CHROMA_SAMPLES.set(0);
            decode_to_surface(data, 3, 3, surface.iter_mut().map(|row| row.as_mut_slice()))
                .unwrap();
            for (row, bitmap_row) in surface
                .iter()
                .zip(expected.as_chunks::<12>().0.iter().rev())
            {
                for (pixel, bitmap_pixel) in row
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(bitmap_row.as_chunks::<4>().0)
                {
                    assert_eq!(&pixel[..3], &bitmap_pixel[..3]);
                    assert_eq!(pixel[3], 19);
                }
            }
            assert_eq!(CHROMA_SAMPLES.get(), 6);
        }
        assert!(decode(&raw[..raw.len() - 1], 3, 3).is_err());
        assert!(decode(&rle[..rle.len() - 1], 3, 3).is_err());
    }
}
