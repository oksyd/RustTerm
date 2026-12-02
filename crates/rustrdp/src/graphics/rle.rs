use super::bitmap::Pixels;
use crate::{Error, Result, wire::Reader};

// MS-RDPBCGR 2.2.9.1.1.3.1.2.4. Pixels stay in the wire color space until
// decoding completes, since XOR prediction operates on packed pixel values.
pub(super) fn decode(data: &[u8], width: usize, height: usize, bpp: u16) -> Result<Pixels<'_>> {
    let count = width
        .checked_mul(height)
        .ok_or(Error::Limit("bitmap size"))?;
    let mut input = Reader::new(data);
    let mut pixels = Vec::new();
    let white = match bpp {
        8 => 0xff,
        15 => 0x7fff,
        16 => 0xffff,
        24 => 0xff_ffff,
        _ => return Err(Error::Unsupported("interleaved bitmap depth")),
    };
    let bytes = usize::from(bpp.div_ceil(8));
    let mut foreground = white;
    let mut previous_background = false;
    let mut first_row = true;
    while !input.is_empty() {
        if first_row && pixels.len() >= width {
            first_row = false;
            previous_background = false;
        }
        let header = input.u8()?;
        let code = if header < 0xc0 {
            header >> 5
        } else if header < 0xf0 {
            header >> 4
        } else {
            header
        };
        let length = match code {
            2 | 13 => {
                let short = usize::from(header & if code == 2 { 31 } else { 15 });
                if short == 0 {
                    usize::from(input.u8()?) + 1
                } else {
                    short * 8
                }
            }
            0..=4 | 12 | 14 => {
                let mask = if code <= 4 { 31 } else { 15 };
                let short = usize::from(header & mask);
                if short == 0 {
                    usize::from(input.u8()?) + usize::from(mask) + 1
                } else {
                    short
                }
            }
            0xf0..=0xf4 | 0xf6..=0xf8 => usize::from(input.u16_le()?),
            0xf9 | 0xfa => 8,
            0xfd | 0xfe => 1,
            _ => return Err(Error::Invalid("interleaved RLE order")),
        };
        let dither = matches!(code, 14 | 0xf8);
        let output_length = if dither { length * 2 } else { length };
        if length == 0 || output_length > count.saturating_sub(pixels.len()) {
            return Err(Error::Invalid("interleaved RLE run length"));
        }
        if pixels.is_empty() {
            // A complete color/background run or literal image needs no scanline
            // history. Keep its color or packed wire pixels until desktop clipping.
            if length == count {
                let complete = match code {
                    0 | 0xf0 => Some(Pixels::Solid {
                        value: 0,
                        depth: bpp,
                    }),
                    3 | 0xf3 => Some(Pixels::Solid {
                        value: pixel(&mut input, bytes)?,
                        depth: bpp,
                    }),
                    4 | 0xf4 => Some(Pixels::Raw {
                        data: input.take(count * bytes)?,
                        stride: width * bytes,
                        depth: bpp,
                    }),
                    _ => None,
                };
                if let Some(complete) = complete {
                    input.finish()?;
                    return Ok(complete);
                }
            }
            pixels
                .try_reserve_exact(count)
                .map_err(|_| Error::Limit("bitmap allocation"))?;
        }
        let background = matches!(code, 0 | 0xf0);
        match code {
            0 | 0xf0 => {
                if previous_background {
                    pixels.push(predecessor(&pixels, width) ^ foreground);
                }
                append_predicted_run(
                    &mut pixels,
                    width,
                    length - usize::from(previous_background),
                    0,
                );
            }
            1 | 12 | 0xf1 | 0xf6 => {
                if matches!(code, 12 | 0xf6) {
                    foreground = pixel(&mut input, bytes)?;
                }
                append_predicted_run(&mut pixels, width, length, foreground);
            }
            2 | 13 | 0xf2 | 0xf7 | 0xf9 | 0xfa => {
                if matches!(code, 13 | 0xf7) {
                    foreground = pixel(&mut input, bytes)?;
                }
                let masks: &[u8] = match code {
                    0xf9 => &[0x03],
                    0xfa => &[0x05],
                    _ => input.take(length.div_ceil(8))?,
                };
                append_image(&mut pixels, width, length, masks, foreground);
            }
            3 | 0xf3 => {
                let color = pixel(&mut input, bytes)?;
                pixels.resize(pixels.len() + length, color);
            }
            4 | 0xf4 => {
                let literals = input.take(length * bytes)?;
                match bytes {
                    1 => pixels.extend(literals.iter().copied().map(u32::from)),
                    2 => pixels.extend(
                        literals
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .map(|&p| u32::from(u16::from_le_bytes(p))),
                    ),
                    _ => pixels.extend(
                        literals
                            .as_chunks::<3>()
                            .0
                            .iter()
                            .map(|&[b, g, r]| u32::from_le_bytes([b, g, r, 0])),
                    ),
                }
            }
            14 | 0xf8 => {
                let a = pixel(&mut input, bytes)?;
                let b = pixel(&mut input, bytes)?;
                let start = pixels.len();
                #[cfg(test)]
                tests::REPEAT_COPIES.update(|count| count + 1);
                pixels.extend_from_slice(&[a, b]);
                repeat_to(&mut pixels, start, start + output_length);
            }
            0xfd => pixels.push(white),
            0xfe => pixels.push(0),
            _ => return Err(Error::Invalid("bitmap RLE opcode")),
        }
        previous_background = background;
    }
    if pixels.len() != count {
        return Err(Error::Truncated);
    }
    Ok(Pixels::Interleaved {
        data: pixels,
        depth: bpp,
    })
}

fn append_image(
    pixels: &mut Vec<u32>,
    width: usize,
    mut length: usize,
    masks: &[u8],
    foreground: u32,
) {
    for group in masks.chunk_by(|a, b| a == b) {
        let count = length.min(group.len() * 8);
        let mask = group[0];
        if mask == 0 || mask == 255 {
            // All bits select the same operation as a background or foreground run.
            append_predicted_run(pixels, width, count, if mask == 0 { 0 } else { foreground });
        } else {
            for bit in 0..count {
                let xor = if mask & (1 << (bit % 8)) == 0 {
                    0
                } else {
                    foreground
                };
                pixels.push(predecessor(pixels, width) ^ xor);
            }
        }
        length -= count;
    }
}

fn append_predicted_run(pixels: &mut Vec<u32>, width: usize, length: usize, xor: u32) {
    let end = pixels.len() + length;
    if pixels.len() < width {
        pixels.resize(end.min(width), xor);
    }
    let source = pixels.len().saturating_sub(width);
    // Applying the same XOR twice restores the original scanline. Seed the
    // alternating scanline once; both runs can then copy their repeating unit.
    if xor != 0 {
        for _ in 0..width.min(end - pixels.len()) {
            pixels.push(predecessor(pixels, width) ^ xor);
        }
    }
    repeat_to(pixels, source, end);
}

// Grow the repeated suffix by copying all already-decoded repetitions at once.
fn repeat_to(pixels: &mut Vec<u32>, source: usize, end: usize) {
    while pixels.len() < end {
        let count = (end - pixels.len()).min(pixels.len() - source);
        #[cfg(test)]
        tests::REPEAT_COPIES.update(|count| count + 1);
        pixels.extend_from_within(source..source + count);
    }
}

fn predecessor(pixels: &[u32], width: usize) -> u32 {
    #[cfg(test)]
    tests::PIXEL_PREDICTIONS.update(|count| count + 1);
    pixels
        .len()
        .checked_sub(width)
        .map_or(0, |index| pixels[index])
}

fn pixel(input: &mut Reader<'_>, bytes: usize) -> Result<u32> {
    #[cfg(test)]
    tests::SINGLE_COLOR_READS.update(|count| count + 1);
    let mut value = 0;
    for (shift, byte) in input.take(bytes)?.iter().enumerate() {
        value |= u32::from(*byte) << (shift * 8);
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        pub(super) static PIXEL_PREDICTIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        pub(super) static SINGLE_COLOR_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        pub(super) static REPEAT_COPIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    fn decode(data: &[u8], width: usize, height: usize, bpp: u16) -> Result<Vec<u32>> {
        Ok(match super::decode(data, width, height, bpp)? {
            Pixels::Solid { value, .. } => vec![value; width * height],
            Pixels::Interleaved { data, .. } => data,
            Pixels::Raw { data, .. } => data
                .chunks_exact(usize::from(bpp.div_ceil(8)))
                .map(|pixel| {
                    let mut bytes = [0; 4];
                    bytes[..pixel.len()].copy_from_slice(pixel);
                    u32::from_le_bytes(bytes)
                })
                .collect(),
            _ => panic!("unexpected interleaved bitmap representation"),
        })
    }

    #[test]
    fn long_dithered_runs_repeat_the_color_pair_across_odd_scanlines_in_blocks() {
        // One white pixel followed by 255 pairs fills a 7 x 73 bitmap.
        let stream = [0xfd, 0xf8, 255, 0, 1, 2, 3, 4, 5, 6];
        REPEAT_COPIES.set(0);
        let pixels = decode(&stream, 7, 73, 24).unwrap();
        assert_eq!(pixels[0], 0xff_ffff);
        assert_eq!(pixels[1..], [0x03_0201, 0x06_0504].repeat(255));
        assert!(
            REPEAT_COPIES.get() <= 9,
            "appended the color pair in {} copies",
            REPEAT_COPIES.get()
        );
    }

    #[test]
    fn color_image_payloads_decode_in_bulk_and_seed_the_next_scanline() {
        for (bpp, white) in [(8u16, 0xff), (15, 0x7fff), (16, 0xffff), (24, 0xff_ffff)] {
            let bytes = usize::from(bpp.div_ceil(8));
            for (header, width) in [(&[0x83][..], 3u16), (&[0x80, 0], 32), (&[0xf4, 1, 1], 257)] {
                let mut stream = header.to_vec();
                let mut expected = Vec::new();
                for i in 0..width {
                    let color = (u32::from(i) * 0x3519) & white;
                    stream.extend_from_slice(&color.to_le_bytes()[..bytes]);
                    expected.push(color);
                }
                assert!(matches!(
                    decode(&stream[..stream.len() - 1], usize::from(width), 1, bpp),
                    Err(Error::Truncated)
                ));
                stream.push(0xf1);
                stream.extend_from_slice(&width.to_le_bytes());
                let predicted: Vec<_> = expected.iter().map(|color| color ^ white).collect();
                expected.extend(predicted);
                SINGLE_COLOR_READS.set(0);
                assert_eq!(
                    decode(&stream, usize::from(width), 2, bpp).unwrap(),
                    expected
                );
                assert_eq!(
                    SINGLE_COLOR_READS.get(),
                    0,
                    "literal pixels must share a payload read"
                );
            }
        }
    }

    #[test]
    fn background_runs_repeat_the_previous_scanline_in_blocks() {
        // The long run starts one pixel into the second scanline. The final
        // consecutive background order inserts exactly one foreground pixel.
        let stream = [0x85, 1, 2, 3, 4, 77, 0xf0, 122, 0, 0x01];
        let mut expected = vec![1, 2, 3, 4];
        expected.extend([77, 2, 3, 4].repeat(31));
        expected[127] ^= 255;
        PIXEL_PREDICTIONS.set(0);
        assert_eq!(decode(&stream, 4, 32, 8).unwrap(), expected);
        assert_eq!(
            PIXEL_PREDICTIONS.get(),
            1,
            "only the foreground pixel requires a scalar prediction"
        );

        // Consecutive runs on the first scanline insert the foreground. The
        // run starting the second scanline simply copies that first line.
        assert_eq!(
            decode(&[0x01, 0x03, 0x04], 4, 2, 8).unwrap(),
            [0, 255, 0, 0, 0, 255, 0, 0]
        );
    }

    #[test]
    fn foreground_runs_repeat_two_scanlines_after_xor_prediction() {
        // One literal into the second scanline, switch to a new foreground
        // across 30 more scanlines, then keep that foreground for the last pixel.
        let stream = [0x85, 1, 2, 3, 4, 77, 0xf6, 122, 0, 15, 0x21];
        let mut expected = vec![1, 2, 3, 4];
        expected.extend([77, 13, 12, 11, 66, 2, 3, 4].repeat(15));
        expected.extend([77, 13, 12, 11]);
        PIXEL_PREDICTIONS.set(0);
        assert_eq!(decode(&stream, 4, 32, 8).unwrap(), expected);
        assert!(
            PIXEL_PREDICTIONS.get() <= 5,
            "the long run needs at most one scanline of XOR predictions"
        );

        // Start a new foreground partway through the first scanline; the
        // missing predecessor is zero for just the rest of that scanline.
        assert_eq!(
            decode(&[0x81, 100, 0xc8, 7], 3, 3, 8).unwrap(),
            [100, 7, 7, 99, 0, 0, 100, 7, 7]
        );
    }

    #[test]
    fn literal_background_and_foreground_prediction() {
        assert_eq!(
            decode(&[0x82, 10, 20, 0x02], 2, 2, 8).unwrap(),
            [10, 20, 10, 20]
        );
        assert_eq!(decode(&[0xc2, 7, 0x22], 2, 2, 8).unwrap(), [7, 7, 0, 0]);
    }

    #[test]
    fn uniform_image_masks_share_scanline_prediction_across_mixed_masks() {
        let width = 7usize;
        let height = 46;
        let length = width * height - 1;
        let mut masks = vec![0; 16];
        masks.extend([0b0101_1010; 2]);
        masks.extend([255; 23]);
        // The final byte contributes only its low bit. The trailing white
        // order must be read separately after the final mask.
        let mut stream = vec![0xf7];
        stream.extend_from_slice(&(length as u16).to_le_bytes());
        stream.push(0x37);
        stream.extend_from_slice(&masks);
        stream.push(0xfd);
        let mut expected = Vec::new();
        for i in 0..length {
            let above = if i < width { 0 } else { expected[i - width] };
            let foreground = masks[i / 8] & (1 << (i % 8)) != 0;
            expected.push(if foreground { above ^ 0x37 } else { above });
        }
        expected.push(255);
        PIXEL_PREDICTIONS.set(0);
        assert_eq!(decode(&stream, width, height, 8).unwrap(), expected);
        assert!(
            PIXEL_PREDICTIONS.get() <= 16 + width,
            "uniform masks need at most one scalar scanline, got {} pixel predictions",
            PIXEL_PREDICTIONS.get()
        );
        assert!(matches!(
            decode(&stream[..stream.len() - 2], width, height, 8),
            Err(Error::Truncated)
        ));
    }

    #[test]
    fn fg_bg_masks_dither_and_mega_orders() {
        assert_eq!(
            decode(&[0xf9, 0xfa], 8, 2, 8).unwrap(),
            [255, 255, 0, 0, 0, 0, 0, 0, 0, 255, 255, 0, 0, 0, 0, 0]
        );
        assert_eq!(
            decode(&[0xd0, 3, 0x7f, 0x05], 4, 1, 8).unwrap(),
            [127, 0, 127, 0]
        );
        assert_eq!(decode(&[0xe2, 1, 2], 4, 1, 8).unwrap(), [1, 2, 1, 2]);
        assert_eq!(decode(&[0xf3, 3, 0, 9], 3, 1, 8).unwrap(), [9; 3]);
        assert_eq!(decode(&[0x01, 0x02], 3, 1, 8).unwrap(), [0, 255, 0]);
    }

    #[test]
    fn rejects_invalid_orders_and_lengths() {
        for bytes in [
            &[0xff][..],
            &[0x63, 1],
            &[0xf3, 0, 0, 1],
            &[0x82, 1],
            &[0x61, 1, 0xfe],
        ] {
            assert!(decode(bytes, 1, 1, 8).is_err());
        }
    }
}
