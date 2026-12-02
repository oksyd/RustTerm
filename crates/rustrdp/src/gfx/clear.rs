use std::borrow::Cow;

use super::alpha::run_length;
use crate::{Error, Result, wire::Reader};

type Pixel = [u8; 4];
type Column = Box<[Pixel]>;
const GLYPH_SLOTS: usize = 4_000;
const BAR_SLOTS: usize = 0x8000;
const SHORT_BAR_SLOTS: usize = 0x4000;

// MS-RDPEGFX 2.2.4.1 and 3.3.1.9-13. Caches and the sequence number belong to
// the graphics connection, not to an individual offscreen surface.
pub(super) struct Decoder {
    sequence: u8,
    glyphs: Vec<Option<Box<[u8]>>>,
    bars: Vec<Option<Column>>,
    short_bars: Vec<Option<Column>>,
    next_bar: usize,
    next_short: usize,
}

impl Decoder {
    pub fn new() -> Self {
        Self {
            sequence: 0,
            glyphs: Vec::new(),
            bars: Vec::new(),
            short_bars: Vec::new(),
            next_bar: 0,
            next_short: 0,
        }
    }

    pub fn decode(&mut self, data: &[u8], width: u16, height: u16) -> Result<Cow<'_, [u8]>> {
        let width = usize::from(width);
        let height = usize::from(height);
        let count = width * height;
        let size = count
            .checked_mul(4)
            .ok_or(Error::Limit("ClearCodec bitmap"))?;
        let mut input = Reader::new(data);
        let flags = input.u8()?;
        if flags & !7 != 0 || flags & 3 == 2 || count == 0 {
            return Err(Error::Invalid("ClearCodec bitmap flags"));
        }
        if input.u8()? != self.sequence {
            return Err(Error::Invalid("ClearCodec sequence"));
        }
        let glyph = if flags & 1 != 0 {
            let index = usize::from(input.u16_le()?);
            if index >= GLYPH_SLOTS || count > 1024 {
                return Err(Error::Invalid("ClearCodec glyph index or size"));
            }
            Some(index)
        } else {
            None
        };
        if flags & 4 != 0 {
            // Reset cursors only: previously cached glyphs and bars remain valid.
            self.next_bar = 0;
            self.next_short = 0;
        }
        let pixels: Cow<'_, [u8]> = if flags & 2 != 0 {
            input.finish()?;
            let stored = glyph
                .and_then(|i| self.glyphs.get(i))
                .and_then(Option::as_deref)
                .filter(|pixels| pixels.len() == size)
                .ok_or(Error::Invalid("ClearCodec glyph cache miss"))?;
            Cow::Borrowed(stored)
        } else {
            let residual_size = input.u32_le()? as usize;
            let bands_size = input.u32_le()? as usize;
            let subcodecs_size = input.u32_le()? as usize;
            let residual = input.take(residual_size)?;
            let bands = input.take(bands_size)?;
            let subcodecs = input.take(subcodecs_size)?;
            input.finish()?;
            let mut pixels = if residual.is_empty() && bands.is_empty() && !subcodecs.is_empty() {
                // A full-sized subcodec can supply the entire composite bitmap.
                Vec::new()
            } else {
                let mut base = decode_residual(residual, count)?;
                self.decode_bands(bands, &mut base, width, height)?;
                base
            };
            decode_subcodecs(subcodecs, &mut pixels, width, height)?;
            if let Some(index) = glyph {
                Cow::Borrowed(store(
                    &mut self.glyphs,
                    index,
                    pixels.into_boxed_slice(),
                    GLYPH_SLOTS,
                )?)
            } else {
                Cow::Owned(pixels)
            }
        };
        self.sequence = self.sequence.wrapping_add(1);
        Ok(pixels)
    }

    fn decode_bands(
        &mut self,
        data: &[u8],
        pixels: &mut [u8],
        width: usize,
        height: usize,
    ) -> Result<()> {
        let mut input = Reader::new(data);
        while !input.is_empty() {
            let left = usize::from(input.u16_le()?);
            let right = usize::from(input.u16_le()?);
            let top = usize::from(input.u16_le()?);
            let bottom = usize::from(input.u16_le()?);
            if left > right
                || top > bottom
                || right >= width
                || bottom >= height
                || bottom - top >= 52
            {
                return Err(Error::Invalid("ClearCodec band rectangle"));
            }
            let background = pixel(&mut input)?;
            let length = bottom - top + 1;
            for x in left..=right {
                let header = input.u16_le()?;
                let index = if header & 0x8000 != 0 {
                    usize::from(header & 0x7fff)
                } else {
                    let (on, short) = if header & 0x4000 != 0 {
                        let index = usize::from(header & 0x3fff);
                        let on = usize::from(input.u8()?);
                        let column = self
                            .short_bars
                            .get(index)
                            .and_then(Option::as_deref)
                            .ok_or(Error::Invalid("ClearCodec short bar cache miss"))?;
                        (on, column)
                    } else {
                        let on = usize::from(header & 0xff);
                        let off = usize::from(header >> 8);
                        if on > off || off > length {
                            return Err(Error::Invalid("ClearCodec short bar range"));
                        }
                        let mut column = Vec::with_capacity(off - on);
                        for _ in on..off {
                            column.push(pixel(&mut input)?);
                        }
                        let index = self.next_short;
                        let column = store(
                            &mut self.short_bars,
                            index,
                            column.into_boxed_slice(),
                            SHORT_BAR_SLOTS,
                        )?;
                        self.next_short = (index + 1) % SHORT_BAR_SLOTS;
                        (on, &**column)
                    };
                    if on > length || short.len() > length - on {
                        return Err(Error::Invalid("ClearCodec short bar height"));
                    }
                    let mut column = vec![background; length];
                    column[on..on + short.len()].copy_from_slice(short);
                    let index = self.next_bar;
                    store(&mut self.bars, index, column.into_boxed_slice(), BAR_SLOTS)?;
                    self.next_bar = (index + 1) % BAR_SLOTS;
                    index
                };
                let column = self
                    .bars
                    .get(index)
                    .and_then(Option::as_deref)
                    .filter(|c| c.len() == length)
                    .ok_or(Error::Invalid("ClearCodec bar cache miss or height"))?;
                for (y, color) in column.iter().enumerate() {
                    let offset = ((top + y) * width + x) * 4;
                    pixels[offset..offset + 4].copy_from_slice(color);
                }
            }
        }
        Ok(())
    }
}

// The protocol fixes the address space. Unwritten slots are cache misses.
fn store<T>(slots: &mut Vec<Option<T>>, index: usize, value: T, limit: usize) -> Result<&T> {
    if index >= slots.len() {
        let size = (index + 1).next_power_of_two().min(limit);
        slots
            .try_reserve_exact(size - slots.len())
            .map_err(|_| Error::Limit("ClearCodec cache allocation"))?;
        slots.resize_with(size, || None);
    }
    Ok(slots[index].insert(value))
}

fn pixel(input: &mut Reader<'_>) -> Result<Pixel> {
    let bytes = input.take(3)?;
    Ok([bytes[0], bytes[1], bytes[2], 255])
}

fn pixel_buffer(pixel_count: usize) -> Result<Vec<Pixel>> {
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(pixel_count)
        .map_err(|_| Error::Limit("ClearCodec bitmap allocation"))?;
    #[cfg(test)]
    tests::BITMAP_ALLOCATIONS.update(|count| count + 1);
    Ok(pixels)
}

fn decode_residual(data: &[u8], pixel_count: usize) -> Result<Vec<u8>> {
    let mut input = Reader::new(data);
    let mut pixels = pixel_buffer(pixel_count)?;
    while !input.is_empty() {
        let color = pixel(&mut input)?;
        let count = run_length(&mut input)?;
        if count == 0 || count > pixel_count - pixels.len() {
            return Err(Error::Invalid("ClearCodec residual run length"));
        }
        pixels.resize(pixels.len() + count, color);
    }
    // MS-RDPEGFX 2.2.4.1.1.1 allows the residual layer to end before the bitmap.
    #[cfg(test)]
    tests::BACKGROUND_PIXELS.update(|total| total + pixel_count - pixels.len());
    pixels.resize(pixel_count, [0, 0, 0, 255]);
    Ok(pixels.into_flattened())
}

fn decode_subcodecs(data: &[u8], pixels: &mut Vec<u8>, width: usize, height: usize) -> Result<()> {
    let mut input = Reader::new(data);
    while !input.is_empty() {
        let x = usize::from(input.u16_le()?);
        let y = usize::from(input.u16_le()?);
        let w = usize::from(input.u16_le()?);
        let h = usize::from(input.u16_le()?);
        let size = input.u32_le()? as usize;
        let codec = input.u8()?;
        if w == 0 || h == 0 || x + w > width || y + h > height || size > w * h * 3 {
            return Err(Error::Invalid("ClearCodec subcodec bounds"));
        }
        let data = input.take(size)?;
        let full = w == width && h == height;
        if pixels.is_empty() && !full {
            *pixels = decode_residual(&[], width * height)?;
        }
        match codec {
            0 => {
                if data.len() != w * h * 3 {
                    return Err(Error::Invalid("ClearCodec raw subcodec size"));
                }
                let raw = data.as_chunks::<3>().0;
                let opaque = |&[b, g, r]: &[u8; 3]| [b, g, r, 255];
                if pixels.is_empty() {
                    let mut bitmap = pixel_buffer(w * h)?;
                    bitmap.extend(raw.iter().map(opaque));
                    *pixels = bitmap.into_flattened();
                } else {
                    let target = pixels.as_chunks_mut::<4>().0;
                    for (row, source) in raw.chunks_exact(w).enumerate() {
                        let start = (y + row) * width + x;
                        for (pixel, color) in target[start..start + w].iter_mut().zip(source) {
                            *pixel = opaque(color);
                        }
                    }
                }
            }
            1 => {
                let planes = crate::graphics::nscodec::Planes::parse(data, w, h)?;
                if pixels.is_empty() {
                    *pixels = pixel_buffer(w * h)?.into_flattened();
                    pixels.resize(w * h * 4, 0);
                }
                for row in 0..h {
                    let start = (y + row) * width + x;
                    planes.write_row(row, &mut pixels.as_chunks_mut::<4>().0[start..start + w]);
                }
            }
            2 => {
                if pixels.is_empty() {
                    *pixels = decode_rlex(data, w * h)?;
                } else {
                    let mut target = pixels
                        .as_chunks_mut::<4>()
                        .0
                        .chunks_exact_mut(width)
                        .skip(y)
                        .take(h)
                        .flat_map(|row| &mut row[x..x + w]);
                    rlex_segments(data, w * h, |run, suite| {
                        for pixel in target.by_ref().take(run) {
                            *pixel = suite[0];
                        }
                        for (&color, pixel) in suite.iter().zip(&mut target) {
                            *pixel = color;
                        }
                        Ok(())
                    })?;
                }
            }
            _ => return Err(Error::Invalid("ClearCodec subcodec identifier")),
        }
    }
    Ok(())
}

fn decode_rlex(data: &[u8], count: usize) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    rlex_segments(data, count, |run, suite| {
        if output.is_empty() {
            output = pixel_buffer(count)?;
        }
        output.resize(output.len() + run, suite[0]);
        output.extend_from_slice(suite);
        Ok(())
    })?;
    Ok(output.into_flattened())
}

// MS-RDPEGFX 2.2.4.1.1.3.1.1.2: each segment repeats its first color
// and then emits its palette suite in order, including the first color.
fn rlex_segments(
    data: &[u8],
    mut remaining: usize,
    mut write: impl FnMut(usize, &[Pixel]) -> Result<()>,
) -> Result<()> {
    let mut input = Reader::new(data);
    let colors = input.u8()?;
    if colors == 0 || colors > 127 {
        return Err(Error::Invalid("ClearCodec RLEX palette"));
    }
    let bits = 8 - (colors - 1).leading_zeros();
    let mask = (1u16 << bits) - 1;
    let palette = (0..colors)
        .map(|_| pixel(&mut input))
        .collect::<Result<Vec<_>>>()?;
    while !input.is_empty() {
        let header = u16::from(input.u8()?);
        let stop = usize::from(header & mask);
        let depth = usize::from(header >> bits);
        if stop >= palette.len() || depth > stop {
            return Err(Error::Invalid("ClearCodec RLEX suite"));
        }
        let start = stop - depth;
        let run = run_length(&mut input)?;
        if run > remaining || depth + 1 > remaining - run {
            return Err(Error::Invalid("ClearCodec RLEX run length"));
        }
        let suite = &palette[start..=stop];
        write(run, suite)?;
        remaining -= run + suite.len();
    }
    if remaining != 0 {
        return Err(Error::Invalid("ClearCodec RLEX output size"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        pub(super) static BACKGROUND_PIXELS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        pub(super) static BITMAP_ALLOCATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    fn composite(
        flags: u8,
        sequence: u8,
        glyph: u16,
        residual: &[u8],
        bands: &[u8],
        subcodecs: &[u8],
    ) -> Vec<u8> {
        let mut packet = vec![flags, sequence];
        if flags & 1 != 0 {
            packet.extend_from_slice(&glyph.to_le_bytes());
        }
        for layer in [residual, bands, subcodecs] {
            packet.extend_from_slice(&(layer.len() as u32).to_le_bytes());
        }
        for layer in [residual, bands, subcodecs] {
            packet.extend_from_slice(layer);
        }
        packet
    }

    #[test]
    fn residual_pixels_need_no_background_pass_even_across_scanlines() {
        let mut decoder = Decoder::new();
        for (sequence, last_run) in [(0, 7), (1, 3), (2, 0)] {
            let mut residual = vec![3, 5, 9, 5];
            if last_run != 0 {
                residual.extend([2, 4, 8, last_run]);
            }
            // The top subcodec layer covers the last pixel of the middle row.
            let sub = [3, 0, 1, 0, 1, 0, 1, 0, 3, 0, 0, 0, 0, 11, 13, 17];
            let mut expected = vec![[3, 5, 9, 255]; 5];
            expected.resize(5 + usize::from(last_run), [2, 4, 8, 255]);
            expected.resize(12, [0, 0, 0, 255]);
            expected[7] = [11, 13, 17, 255];
            BACKGROUND_PIXELS.set(0);
            let packet = composite(0, sequence, 0, &residual, &[], &sub);
            assert_eq!(
                decoder.decode(&packet, 4, 3).unwrap().as_ref(),
                expected.as_flattened()
            );
            assert_eq!(BACKGROUND_PIXELS.get(), 7 - usize::from(last_run));
        }
    }

    #[test]
    fn microsoft_rlex_example_has_the_documented_pixels_and_size() {
        // MS-RDPEGFX 4.1.1.2, captured packet (sequence 13), not our encoder.
        let wire: Vec<u8> = "
            00 0d 00 00 00 00 00 00 00 00 82 00 00 00 00 00
            00 00 4e 00 11 00 75 00 00 00 02 0e ff ff ff 00
            00 00 db ff ff 00 3a 90 ff b6 66 66 b6 ff b6 66
            00 90 db ff 00 00 3a db 90 3a 3a 90 db 66 00 00
            ff ff b6 64 64 64 11 04 11 4c 11 4c 11 4c 11 4c
            11 4c 00 47 13 00 01 01 04 00 01 00 00 47 16 00
            11 02 00 47 29 00 11 01 00 49 0a 00 01 00 04 00
            01 00 00 4a 0a 00 09 00 01 00 00 47 05 00 01 01
            1c 00 01 00 11 4c 11 4c 11 4c 00 47 0d 4d 00 4d
        "
        .split_whitespace()
        .map(|byte| u8::from_str_radix(byte, 16).unwrap())
        .collect();
        let mut decoder = Decoder::new();
        decoder.sequence = 13;
        BACKGROUND_PIXELS.set(0);
        let pixels = decoder.decode(&wire, 78, 17).unwrap();
        assert_eq!(pixels.len(), 78 * 17 * 4);
        assert!(pixels[..20].iter().all(|&v| v == 255));
        assert_eq!(&pixels[20..24], &[0, 0, 0, 255]);
        assert!(pixels[24..83 * 4].iter().all(|&v| v == 255));
        assert_eq!(&pixels[83 * 4..84 * 4], &[0, 0, 0, 255]);
        assert!(pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        assert_eq!(BACKGROUND_PIXELS.get(), 0);
    }

    #[test]
    fn subcodec_only_bitmaps_keep_their_origin_and_cached_colors() {
        let mut decoder = Decoder::new();
        let raw = [0, 0, 0, 0, 2, 0, 1, 0, 6, 0, 0, 0, 0, 9, 8, 7, 6, 5, 4];
        let patch = [1, 0, 1, 0, 1, 0, 1, 0, 3, 0, 0, 0, 0, 3, 2, 1];
        let expected = [9, 8, 7, 255, 6, 5, 4, 255];
        for packet in [composite(1, 0, 17, &[], &[], &raw), vec![3, 1, 17, 0]] {
            assert_eq!(decoder.decode(&packet, 2, 1).unwrap().as_ref(), expected);
        }
        let packet = composite(0, 2, 0, &[], &[], &[raw.as_slice(), &patch].concat());
        assert_eq!(
            decoder.decode(&packet, 2, 2).unwrap().as_ref(),
            [&expected[..], &[0, 0, 0, 255, 3, 2, 1, 255]].concat()
        );

        let wire = include_bytes!("../graphics/fixtures/nscodec.bin");
        let mut ns = vec![0, 0, 0, 0, 15, 0, 10, 0];
        ns.extend((wire.len() as u32).to_le_bytes());
        ns.push(1);
        ns.extend(wire);
        assert_eq!(
            decoder
                .decode(&composite(0, 3, 0, &[], &[], &ns), 15, 10)
                .unwrap()
                .as_ref(),
            include_bytes!("../graphics/fixtures/nscodec.bgra")
        );
    }

    #[test]
    fn raw_subrectangles_share_the_composite_buffer_and_cache_the_final_pixels() {
        // Two rows at (1, 0), followed by a second rectangle overlapping its last pixel.
        let overlays = [
            1, 0, 0, 0, 2, 0, 2, 0, 12, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 2, 0, 1,
            0, 2, 0, 1, 0, 6, 0, 0, 0, 0, 13, 14, 15, 16, 17, 18,
        ];
        let mut decoder = Decoder::new();
        let packet = composite(1, 0, 8, &[32, 48, 64, 12], &[], &overlays);
        let background = [32, 48, 64, 255];
        let expected = [
            background,
            [1, 2, 3, 255],
            [4, 5, 6, 255],
            background,
            background,
            [7, 8, 9, 255],
            [13, 14, 15, 255],
            [16, 17, 18, 255],
            background,
            background,
            background,
            background,
        ];
        BITMAP_ALLOCATIONS.set(0);
        for data in [packet.as_slice(), &[3, 1, 8, 0]] {
            let bitmap = decoder.decode(data, 4, 3).unwrap();
            assert_eq!(bitmap.as_ref(), expected.as_flattened());
            assert_eq!(BITMAP_ALLOCATIONS.get(), 1);
        }
        // A malformed second overlay must not replace the glyph or advance its sequence.
        let truncated = composite(1, 2, 8, &[], &[], &overlays[..overlays.len() - 1]);
        assert!(decoder.decode(&truncated, 4, 3).is_err());
        assert_eq!(
            decoder.decode(&[3, 2, 8, 0], 4, 3).unwrap().as_ref(),
            expected.as_flattened()
        );
    }

    #[test]
    fn rlex_subrectangle_writes_cross_row_runs_and_suites_into_the_composite() {
        let mut decoder = Decoder::new();
        let residual = [1, 2, 3, 25];
        let mut sub = [
            1, 0, 1, 0, 3, 0, 3, 0, 14, 0, 0, 0, 2, // 3x3 RLEX at (1, 1)
            3, 10, 11, 12, 20, 21, 22, 30, 31, 32, // palette
            10, 2, 5, 2,
        ];
        let a = [10, 11, 12, 255];
        let b = [20, 21, 22, 255];
        let c = [30, 31, 32, 255];
        let mut expected = [[1, 2, 3, 255]; 25];
        expected[6..9].copy_from_slice(&[a, a, a]);
        expected[11..14].copy_from_slice(&[b, c, a]);
        expected[16..19].copy_from_slice(&[a, a, b]);
        BITMAP_ALLOCATIONS.set(0);
        let packet = composite(1, 0, 12, &residual, &[], &sub);
        assert_eq!(
            decoder.decode(&packet, 5, 5).unwrap().as_ref(),
            expected.as_flattened()
        );
        assert_eq!(BITMAP_ALLOCATIONS.get(), 1);
        // A short final run must not replace the previously cached glyph.
        sub[26] = 1;
        assert!(
            decoder
                .decode(&composite(1, 1, 12, &[], &[], &sub), 5, 5)
                .is_err()
        );
        assert_eq!(
            decoder.decode(&[3, 1, 12, 0], 5, 5).unwrap().as_ref(),
            expected.as_flattened()
        );
    }

    #[test]
    fn glyphs_survive_cursor_reset_and_sequence_wrap() {
        let mut decoder = Decoder::new();
        decoder.sequence = 255;
        let first = composite(1, 255, 17, &[9, 8, 7, 2], &[], &[]);
        let expected = vec![9, 8, 7, 255, 9, 8, 7, 255];
        let stored = decoder.decode(&first, 2, 1).unwrap();
        assert_eq!(stored, expected);
        let address = stored.as_ptr();
        assert_eq!(decoder.glyphs[17].as_ref().unwrap().as_ptr(), address);
        // A hit may reuse the pixels for a differently shaped rectangle of equal area.
        let hit = decoder.decode(&[7, 0, 17, 0], 1, 2).unwrap();
        assert_eq!(hit, expected);
        assert_eq!(hit.as_ptr(), address);
        assert!(decoder.decode(&[3, 1, 17, 0], 3, 1).is_err());
        assert!(decoder.decode(&[3, 2, 17, 0], 2, 1).is_err());
    }

    #[test]
    fn uncached_images_and_glyph_hits_do_not_allocate_bar_tables() {
        let mut decoder = Decoder::new();
        let color = [9, 8, 7, 255];
        let residual = [9, 8, 7, 1];
        assert_eq!(
            decoder
                .decode(&composite(0, 0, 0, &residual, &[], &[]), 1, 1)
                .unwrap()
                .as_ref(),
            color
        );
        assert_eq!(
            (
                decoder.glyphs.capacity(),
                decoder.short_bars.capacity(),
                decoder.bars.capacity()
            ),
            (0, 0, 0)
        );
        // A reference to an empty slot is a cache miss and must not allocate it.
        let hit = |seq| [3, seq, 0x9f, 0x0f]; // Slot 3999.
        assert!(decoder.decode(&hit(1), 1, 1).is_err());
        assert_eq!(decoder.glyphs.capacity(), 0);
        let packet = composite(1, 1, 3999, &residual, &[], &[]);
        assert_eq!(decoder.decode(&packet, 1, 1).unwrap().as_ref(), color);
        assert_eq!(decoder.decode(&hit(2), 1, 1).unwrap().as_ref(), color);
        assert_eq!(
            (decoder.short_bars.capacity(), decoder.bars.capacity()),
            (0, 0)
        );
    }

    #[test]
    fn bands_reuse_both_caches_across_bitmaps_and_validate_height() {
        let mut decoder = Decoder::new();
        // Three columns: raw short bar, full-bar hit, short-bar hit at y=0.
        let bands = [
            0, 0, 2, 0, 0, 0, 2, 0, 10, 20, 30, 1, 2, 1, 2, 3, 0, 128, 0, 64, 0,
        ];
        let pixels = decoder
            .decode(&composite(0, 0, 0, &[], &bands, &[]), 3, 3)
            .unwrap();
        assert_eq!(
            &pixels[..12],
            &[10, 20, 30, 255, 10, 20, 30, 255, 1, 2, 3, 255]
        );
        assert_eq!(
            &pixels[12..24],
            &[1, 2, 3, 255, 1, 2, 3, 255, 10, 20, 30, 255]
        );
        let next = [0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 1, 128];
        assert_eq!(
            decoder
                .decode(&composite(0, 1, 0, &[], &next, &[]), 1, 3)
                .unwrap()
                .as_ref(),
            [1, 2, 3, 255, 10, 20, 30, 255, 10, 20, 30, 255]
        );
        let wrong_height = [0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 128];
        assert!(
            decoder
                .decode(&composite(0, 2, 0, &[], &wrong_height, &[]), 1, 2)
                .is_err()
        );
    }

    #[test]
    fn bar_caches_wrap_at_their_wire_limits_and_keep_previous_entries() {
        let mut decoder = Decoder::new();
        decoder.next_bar = BAR_SLOTS - 1;
        decoder.next_short = SHORT_BAR_SLOTS - 1;
        // Six single-pixel columns: two new bars across the wrap, then both
        // the full and the short references to the last and first slots.
        let bands = [
            0, 0, 5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 2, 3, 0, 1, 4, 5, 6, 0xff, 0xff, 0, 0x80,
            0xff, 0x7f, 0, 0, 0x40, 0,
        ];
        let pixels = decoder
            .decode(&composite(0, 0, 0, &[], &bands, &[]), 6, 1)
            .unwrap();
        assert_eq!(pixels.as_ref(), [1, 2, 3, 255, 4, 5, 6, 255].repeat(3));
        assert_eq!((decoder.next_bar, decoder.next_short), (3, 1));
    }

    #[test]
    fn rlex_suites_and_zero_bit_palette_have_exact_output_bounds() {
        assert_eq!(
            decode_rlex(&[1, 9, 8, 7, 0, 2], 3).unwrap(),
            [9, 8, 7, 255].repeat(3)
        );
        // Two colors, stop=1, depth=1 and run=2: indexes 0,0,0,1.
        assert_eq!(
            decode_rlex(&[2, 9, 8, 7, 1, 2, 3, 3, 2], 4).unwrap(),
            [9, 8, 7, 255, 9, 8, 7, 255, 9, 8, 7, 255, 1, 2, 3, 255]
        );
        assert!(decode_rlex(&[1, 9, 8, 7, 0, 255, 0, 1], 2).is_err());
        assert!(decode_rlex(&[2, 9, 8, 7, 1, 2, 3, 2, 0], 1).is_err());
        assert!(decode_rlex(&[0], 1).is_err());
    }

    #[test]
    fn layers_overlay_in_order_and_reject_truncation_and_overflow() {
        let sub = [1, 0, 0, 0, 1, 0, 1, 0, 3, 0, 0, 0, 0, 4, 5, 6];
        let packet = composite(0, 0, 0, &[9, 8, 7, 2], &[], &sub);
        assert_eq!(
            Decoder::new().decode(&packet, 2, 1).unwrap().as_ref(),
            [9, 8, 7, 255, 4, 5, 6, 255]
        );
        for length in 0..packet.len() {
            assert!(Decoder::new().decode(&packet[..length], 2, 1).is_err());
        }
        assert!(
            Decoder::new()
                .decode(&composite(0, 0, 0, &[9, 8, 7, 3], &[], &[]), 2, 1)
                .is_err()
        );
        assert!(
            Decoder::new()
                .decode(&composite(0, 0, 0, &[9, 8, 7, 0], &[], &[]), 2, 1)
                .is_err()
        );
    }

    #[test]
    fn nscodec_subcodec_and_cached_glyph_keep_top_down_rows() {
        // MS-RDPNSC section 4's asymmetric 15x10 bitmap, carried inside
        // MS-RDPEGFX 2.2.4.1.1.3.1. FreeRDP 3.32.1 clear_decompress returns
        // these exact pixels without the vertical flip used by legacy surfaces.
        let wire = include_bytes!("../graphics/fixtures/nscodec.bin");
        let bitmap = include_bytes!("../graphics/fixtures/nscodec.bgra");
        let mut subcodec = Vec::new();
        for value in [2u16, 1, 15, 10] {
            subcodec.extend_from_slice(&value.to_le_bytes());
        }
        subcodec.extend_from_slice(&(wire.len() as u32).to_le_bytes());
        subcodec.push(1);
        subcodec.extend_from_slice(wire);
        let mut expected = [9, 8, 7, 255].repeat(19 * 13);
        for (y, row) in bitmap.as_chunks::<{ 15 * 4 }>().0.iter().enumerate() {
            let offset = ((y + 1) * 19 + 2) * 4;
            expected[offset..offset + row.len()].copy_from_slice(row);
        }
        let mut decoder = Decoder::new();
        let packet = composite(1, 0, 42, &[9, 8, 7, 247], &[], &subcodec);
        for packet in [packet, vec![3, 1, 42, 0]] {
            let pixels = decoder.decode(&packet, 19, 13).unwrap();
            for (y, (actual, expected)) in pixels
                .as_chunks::<{ 19 * 4 }>()
                .0
                .iter()
                .zip(expected.as_chunks::<{ 19 * 4 }>().0)
                .enumerate()
            {
                assert_eq!(actual, expected, "row {y}");
            }
        }
    }
}
