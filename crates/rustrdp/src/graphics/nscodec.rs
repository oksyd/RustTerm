use std::borrow::Cow;

use crate::{Error, Result, wire::Reader};

#[cfg(test)]
thread_local! {
    pub(super) static CONVERTED_PIXELS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static CHROMA_SAMPLES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static LITERAL_WRITES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// MS-RDPNSC 2.2.2 and 3.1.8.4. The caller validates the bitmap against its
// dimension and decoded-byte limits before entering this codec.
pub(crate) struct Planes<'a> {
    width: usize,
    height: usize,
    luma_stride: usize,
    chroma_stride: usize,
    subsampled: bool,
    loss: u8,
    luma: Cow<'a, [u8]>,
    orange: Cow<'a, [u8]>,
    green: Cow<'a, [u8]>,
    alpha: Option<Cow<'a, [u8]>>,
}

impl<'a> Planes<'a> {
    pub(crate) fn parse(data: &'a [u8], width: usize, height: usize) -> Result<Self> {
        if width == 0 || height == 0 {
            return Err(Error::Invalid("NSCodec bitmap dimensions"));
        }
        let area = |width: usize, height: usize| {
            width
                .checked_mul(height)
                .ok_or(Error::Limit("NSCodec bitmap dimensions"))
        };
        let pixel_count = area(width, height)?;
        area(pixel_count, 4)?;
        let mut input = Reader::new(data);
        let lengths = [
            input.u32_le()? as usize,
            input.u32_le()? as usize,
            input.u32_le()? as usize,
            input.u32_le()? as usize,
        ];
        let loss = input.u8()?;
        let subsampled = match input.u8()? {
            0 => false,
            1 => true,
            _ => return Err(Error::Invalid("NSCodec subsampling level")),
        };
        input.skip(2)?;
        if !(1..=7).contains(&loss) {
            return Err(Error::Invalid("NSCodec color loss level"));
        }
        let luma_stride = if subsampled {
            width
                .checked_add(7)
                .ok_or(Error::Limit("NSCodec padded width"))?
                & !7
        } else {
            width
        };
        let chroma_stride = if subsampled { luma_stride / 2 } else { width };
        let chroma_height = if subsampled {
            height.div_ceil(2)
        } else {
            height
        };
        let luma_size = area(luma_stride, height)?;
        let chroma_size = area(chroma_stride, chroma_height)?;
        let expected = [luma_size, chroma_size, chroma_size, pixel_count];
        for (index, (&length, &size)) in lengths.iter().zip(&expected).enumerate() {
            if length > size || (length == 0 && index != 3) {
                return Err(Error::Invalid("NSCodec plane length"));
            }
        }
        // Validate all input slices before allocating decoded planes. Each RLE
        // decoder is confined to its own declared plane, including the raw tail.
        let encoded = [
            input.take(lengths[0])?,
            input.take(lengths[1])?,
            input.take(lengths[2])?,
            input.take(lengths[3])?,
        ];
        input.finish()?;
        let luma = plane(encoded[0], luma_size)?;
        let orange = plane(encoded[1], chroma_size)?;
        let green = plane(encoded[2], chroma_size)?;
        let alpha = if encoded[3].is_empty() {
            None
        } else {
            Some(plane(encoded[3], pixel_count)?)
        };
        Ok(Self {
            width,
            height,
            luma_stride,
            chroma_stride,
            subsampled,
            loss,
            luma,
            orange,
            green,
            alpha,
        })
    }

    pub(super) fn owned_bytes(&self) -> usize {
        [&self.luma, &self.orange, &self.green]
            .into_iter()
            .chain(self.alpha.iter())
            .map(|plane| match plane {
                Cow::Borrowed(_) => 0,
                Cow::Owned(bytes) => bytes.capacity(),
            })
            .sum()
    }

    pub(super) fn bottom_up_bitmap(&self) -> Result<Vec<u8>> {
        let size = self.width * self.height * 4;
        let mut pixels = Vec::new();
        pixels
            .try_reserve_exact(size)
            .map_err(|_| Error::Limit("NSCodec bitmap allocation"))?;
        pixels.resize(size, 0);
        for (y, row) in pixels.chunks_exact_mut(self.width * 4).enumerate() {
            self.write_bitmap_row(y, row.as_chunks_mut::<4>().0);
        }
        Ok(pixels)
    }

    pub(super) fn write_bitmap_row(&self, y: usize, targets: &mut [[u8; 4]]) {
        self.write_row(self.height - 1 - y, targets);
    }

    // ClearCodec indexes rows top-down. Legacy Surface Bits reverses the row
    // before subsampled chroma lookup. Alpha uses the unpadded bitmap width.
    pub(crate) fn write_row(&self, y: usize, targets: &mut [[u8; 4]]) {
        #[cfg(test)]
        CONVERTED_PIXELS.update(|count| count + targets.len());
        if self.subsampled {
            self.convert_row::<2>(y, targets);
        } else {
            self.convert_row::<1>(y, targets);
        }
    }

    fn convert_row<const GROUP: usize>(&self, y: usize, targets: &mut [[u8; 4]]) {
        let chroma_row = y / GROUP * self.chroma_stride;
        let luma = &self.luma[y * self.luma_stride..];
        let alpha = self.alpha.as_ref().map(|plane| &plane[y * self.width..]);
        let recover = |value: u8| i16::from(value.wrapping_shl(u32::from(self.loss - 1)) as i8);
        for (column, group) in targets.chunks_mut(GROUP).enumerate() {
            #[cfg(test)]
            CHROMA_SAMPLES.update(|count| count + 1);
            let co = recover(self.orange[chroma_row + column]);
            let cg = recover(self.green[chroma_row + column]);
            // MS-RDPNSC 3.1.8.4: each subsampled pair shares its inverse
            // YCoCg chroma contribution; luma and alpha remain per pixel.
            let offsets = [-co - cg, cg, co - cg];
            for (i, target) in group.iter_mut().enumerate() {
                let x = column * GROUP + i;
                let y_value = i16::from(luma[x]);
                let [b, g, r] = offsets.map(|offset| (y_value + offset).clamp(0, 255) as u8);
                *target = [b, g, r, alpha.map_or(255, |plane| plane[x])];
            }
        }
    }
}

fn plane(data: &[u8], size: usize) -> Result<Cow<'_, [u8]>> {
    if data.len() == size {
        return Ok(Cow::Borrowed(data));
    }
    if size <= 4 || data.len() >= size {
        return Err(Error::Invalid("NSCodec plane length"));
    }
    // MS-RDPNSC 3.1.8.1: the last four values are always unencoded,
    // even when they match the literal immediately before them.
    let (segments, tail) = data.split_last_chunk::<4>().ok_or(Error::Truncated)?;
    let mut input = Reader::new(segments);
    let mut decoded = Vec::new();
    decoded
        .try_reserve_exact(size)
        .map_err(|_| Error::Limit("NSCodec plane allocation"))?;
    let prefix = size - 4;
    while !input.is_empty() {
        let bytes = input.remaining();
        let literals = bytes
            .array_windows::<2>()
            .position(|[a, b]| a == b)
            .unwrap_or(bytes.len());
        if literals != 0 {
            if literals > prefix - decoded.len() {
                return Err(Error::Invalid("NSCodec plane length"));
            }
            #[cfg(test)]
            LITERAL_WRITES.update(|writes| writes + 1);
            decoded.extend_from_slice(input.take(literals)?);
            if input.is_empty() {
                break;
            }
        }
        let value = input.take(2)?[0];
        let factor = input.u8()?;
        let count = if factor == 255 {
            input.u32_le()? as usize
        } else {
            usize::from(factor) + 2
        };
        if count < 2 || count > prefix - decoded.len() {
            return Err(Error::Invalid("NSCodec RLE run length"));
        }
        decoded.resize(decoded.len() + count, value);
    }
    if decoded.len() != prefix {
        return Err(Error::Truncated);
    }
    decoded.extend_from_slice(tail);
    Ok(Cow::Owned(decoded))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(data: &[u8], width: usize, height: usize) -> Result<Vec<u8>> {
        Planes::parse(data, width, height)?.bottom_up_bitmap()
    }

    fn bitmap(planes: [&[u8]; 4], loss: u8, subsampled: u8) -> Vec<u8> {
        let mut encoded = Vec::new();
        for plane in planes {
            encoded.extend_from_slice(&(plane.len() as u32).to_le_bytes());
        }
        encoded.extend_from_slice(&[loss, subsampled, 0, 0]);
        for plane in planes {
            encoded.extend_from_slice(plane);
        }
        encoded
    }

    #[test]
    fn microsoft_protocol_example_decodes_exactly() {
        // MS-RDPNSC section 4: 15x10 image, all four planes RLE compressed.
        // https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdpnsc/e4d67d59-b541-4546-9a1b-1966da6cfee4
        let wire = include_bytes!("fixtures/nscodec.bin");
        let expected: Vec<u8> = include_bytes!("fixtures/nscodec.bgra")
            .chunks_exact(15 * 4)
            .rev()
            .flatten()
            .copied()
            .collect();
        assert_eq!(decode(wire, 15, 10).unwrap(), expected);
    }

    #[test]
    fn raw_planes_preserve_alpha_and_flip_rows() {
        let encoded = bitmap(
            [
                &[10, 20, 30, 40],
                &[1, 0, 255, 2],
                &[0, 1, 255, 254],
                &[11, 22, 33, 44],
            ],
            1,
            0,
        );
        assert_eq!(
            decode(&encoded, 2, 2).unwrap(),
            [
                32, 29, 30, 33, 40, 38, 44, 44, 9, 10, 11, 11, 19, 21, 19, 22
            ]
        );
    }

    #[test]
    fn all_color_loss_levels_restore_signed_chroma_and_clamp() {
        for loss in 1..=7 {
            let encoded = bitmap(
                [&[128], &[1 << (7 - loss)], &[3 << (7 - loss)], &[]],
                loss,
                0,
            );
            assert_eq!(decode(&encoded, 1, 1).unwrap(), [128, 64, 255, 255]);
        }
        let encoded = bitmap([&[128], &[2], &[1], &[]], 7, 0);
        assert_eq!(decode(&encoded, 1, 1).unwrap(), [192, 192, 0, 255]);
    }

    #[test]
    fn odd_subsampled_dimensions_ignore_padding_and_use_packed_alpha() {
        let encoded = bitmap(
            [
                &[
                    10, 20, 30, 222, 222, 222, 222, 222, 40, 50, 60, 222, 222, 222, 222, 222, 70,
                    80, 90, 222, 222, 222, 222, 222,
                ],
                &[1, 2, 222, 222, 3, 4, 222, 222],
                &[0, 0, 222, 222, 0, 0, 222, 222],
                &[1, 2, 3, 4, 5, 6, 7, 8, 9],
            ],
            1,
            1,
        );
        assert_eq!(
            decode(&encoded, 3, 3).unwrap(),
            [
                67, 70, 73, 7, 77, 80, 83, 8, 86, 90, 94, 9, 39, 40, 41, 4, 49, 50, 51, 5, 58, 60,
                62, 6, 9, 10, 11, 1, 19, 20, 21, 2, 28, 30, 32, 3
            ]
        );
    }

    #[test]
    fn clipped_rows_recover_only_the_chroma_samples_their_pixels_use() {
        let luma = [10, 20, 30, 40, 50, 99, 99, 99];
        let alpha = [1, 2, 3, 4, 5];
        let expected = [
            [9, 12, 7, 1],
            [19, 22, 17, 2],
            [33, 25, 37, 3],
            [43, 35, 47, 4],
            [48, 48, 56, 5],
        ];
        for (sub, y, co, cg) in [
            (
                0,
                &luma[..5],
                &[255, 255, 2, 2, 4][..],
                &[2, 2, 251, 251, 254][..],
            ),
            (1, &luma[..], &[255, 2, 4, 99][..], &[2, 251, 254, 99][..]),
        ] {
            let wire = bitmap([y, co, cg, &alpha], 1, sub);
            let planes = Planes::parse(&wire, 5, 1).unwrap();
            for visible in [0usize, 1, 2, 3, 4, 5] {
                let mut pixels = [[0; 4]; 5];
                CHROMA_SAMPLES.set(0);
                planes.write_row(0, &mut pixels[..visible]);
                assert_eq!(pixels[..visible], expected[..visible]);
                assert_eq!(CHROMA_SAMPLES.get(), visible.div_ceil(1 << sub));
            }
        }
    }

    #[test]
    fn rle_literals_short_and_long_runs_preserve_the_raw_tail() {
        assert_eq!(
            plane(&[7, 7, 2, 8, 8, 9, 10, 11], 9).unwrap().as_ref(),
            &[7, 7, 7, 7, 8, 8, 9, 10, 11]
        );
        let mut expected = vec![42; 256];
        expected.extend_from_slice(&[1, 2, 3, 4]);
        assert_eq!(
            plane(&[42, 42, 255, 0, 1, 0, 0, 1, 2, 3, 4], 260)
                .unwrap()
                .as_ref(),
            expected
        );
        assert_eq!(
            plane(&[42, 42, 254, 1, 2, 3, 4], 260).unwrap().as_ref(),
            expected
        );
    }

    #[test]
    fn mixed_luma_plane_copies_literal_spans_around_short_and_long_runs() {
        let mut encoded: Vec<u8> = (0..32).collect();
        encoded.extend([80, 80, 10]);
        encoded.extend(32..64);
        encoded.extend([90, 90, 255, 0, 1, 0, 0]);
        encoded.extend([9, 9, 9, 7, 7]); // Last literal matches the start of the raw tail.

        let mut luma: Vec<u8> = (0..32).collect();
        luma.extend([80; 12]);
        luma.extend(32..64);
        luma.extend([90; 256]);
        luma.extend([9, 9, 9, 7, 7]);
        let chroma = vec![0; luma.len()];
        let stream = bitmap([&encoded, &chroma, &chroma, &[]], 1, 0);
        LITERAL_WRITES.set(0);
        let pixels = decode(&stream, luma.len(), 1).unwrap();
        let expected: Vec<_> = luma.into_iter().map(|v| [v, v, v, 255]).collect();
        assert_eq!(pixels, expected.as_flattened());
        assert_eq!(LITERAL_WRITES.get(), 3);
    }

    #[test]
    fn malformed_rle_cannot_overrun_planes_or_borrow_the_next_plane() {
        for encoded in [
            &[1, 1, 255, 255, 255, 255, 255, 0, 0, 0, 0][..],
            &[1, 1, 255, 0, 0, 0, 0, 0, 0, 0, 0],
            &[1, 1, 9, 0, 0, 0, 0],
            &[1, 1, 6, 1, 2, 3],
            &[1, 1, 6, 1, 2, 3, 4, 99],
        ] {
            assert!(plane(encoded, 12).is_err());
        }
        assert!(plane(&[1, 2, 3], 4).is_err());
    }

    #[test]
    fn truncated_and_invalid_streams_are_rejected() {
        let wire = include_bytes!("fixtures/nscodec.bin");
        for end in 0..wire.len() {
            assert!(decode(&wire[..end], 15, 10).is_err(), "prefix {end}");
        }
        for (offset, value) in [(16, 0), (16, 8), (17, 2)] {
            let mut invalid = wire.to_vec();
            invalid[offset] = value;
            assert!(decode(&invalid, 15, 10).is_err());
        }
        for length in [0u32, u32::MAX] {
            let mut invalid = wire.to_vec();
            invalid[..4].copy_from_slice(&length.to_le_bytes());
            assert!(decode(&invalid, 15, 10).is_err());
        }
        let mut trailing = wire.to_vec();
        trailing.push(0);
        assert!(decode(&trailing, 15, 10).is_err());
        assert!(decode(wire, 0, 10).is_err());
        assert!(decode(wire, 15, 0).is_err());
        assert!(decode(wire, usize::MAX, 2).is_err());
        assert!(decode(wire, usize::MAX / 2, 1).is_err());
    }
}
