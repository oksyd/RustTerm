use crate::{Error, Limits, Result, wire::Reader};
use std::ops::Range;

use super::{PointerKind, bitmap};

/// A validated, cached RDP cursor with its original alpha and AND/XOR semantics.
#[derive(PartialEq, Eq)]
pub struct Shape {
    pub(super) hotspot_x: u16,
    pub(super) hotspot_y: u16,
    pub(super) width: usize,
    pub(super) height: usize,
    pixels: Vec<Pixel>,
    alpha: bool,
    background_bounds: Option<(Range<u16>, Range<u16>)>,
    monochrome: bool,
}

#[derive(PartialEq, Eq)]
struct Pixel {
    color: [u8; 4],
    and: bool,
}

impl Pixel {
    fn uses_mask(&self, alpha: bool) -> bool {
        #[cfg(test)]
        MASK_CHECKS.with(|count| count.set(count.get() + 1));
        !alpha || self.and && self.color[3] == 255
    }

    fn overlay(&self, alpha: bool, sample: impl FnOnce() -> [u8; 4]) -> [u8; 4] {
        if !self.uses_mask(alpha) {
            return self.color;
        }
        let [b, g, r, _] = self.color;
        if !self.and {
            return [b, g, r, 255];
        }
        if [b, g, r] == [0; 3] {
            return [0; 4];
        }
        let [db, dg, dr, _] = sample();
        [db ^ b, dg ^ g, dr ^ r, 255]
    }
}

impl Shape {
    pub(super) fn decode(
        kind: PointerKind,
        data: &[u8],
        limits: Limits,
        palette: &[[u8; 4]; 256],
    ) -> Result<(u16, Self)> {
        if data.len() > limits.max_pdu {
            return Err(Error::Limit("pointer update"));
        }
        let mut input = Reader::new(data);
        let depth = if kind == PointerKind::Color {
            24
        } else {
            input.u16_le()?
        };
        if !matches!(depth, 1 | 4 | 8 | 15 | 16 | 24 | 32) {
            return Err(Error::Unsupported("pointer color depth"));
        }
        let index = input.u16_le()?;
        if usize::from(index) >= limits.max_pointer_cache {
            return Err(Error::Limit("pointer cache index"));
        }
        let hotspot_x = input.u16_le()?;
        let hotspot_y = input.u16_le()?;
        let width = input.u16_le()?;
        let height = input.u16_le()?;
        if width == 0 || height == 0 || hotspot_x >= width || hotspot_y >= height {
            return Err(Error::Invalid("pointer dimensions or hotspot"));
        }
        if width > limits.max_pointer_size || height > limits.max_pointer_size {
            return Err(Error::Limit("pointer dimensions"));
        }
        let width = usize::from(width);
        let height = usize::from(height);
        let and_length = if kind == PointerKind::Large {
            input.u32_le()? as usize
        } else {
            usize::from(input.u16_le()?)
        };
        let xor_length = if kind == PointerKind::Large {
            input.u32_le()? as usize
        } else {
            usize::from(input.u16_le()?)
        };
        let xor_depth = if depth == 15 { 16 } else { usize::from(depth) };
        let xor_stride = (width * xor_depth).div_ceil(16) * 2;
        let and_stride = width.div_ceil(16) * 2;
        let xor_size = xor_stride
            .checked_mul(height)
            .ok_or(Error::Limit("pointer mask size"))?;
        let and_size = and_stride
            .checked_mul(height)
            .ok_or(Error::Limit("pointer mask size"))?;
        if xor_length != xor_size || (and_length != and_size && !(and_length == 0 && depth == 32)) {
            return Err(Error::Invalid("pointer mask length"));
        }
        let pixel_count = width
            .checked_mul(height)
            .filter(|count| {
                count
                    .checked_mul(size_of::<Pixel>())
                    .is_some_and(|bytes| bytes <= limits.max_bitmap_bytes)
            })
            .ok_or(Error::Limit("pointer allocation"))?;
        let xor = input.take(xor_length)?;
        let and = input.take(and_length)?;
        if input.remaining_len() == 1 {
            input.skip(1)?;
        }
        if !input.is_empty() {
            return Err(Error::Invalid("trailing pointer data"));
        }
        let alpha = depth == 32;
        let mut background_bounds = None;
        let mut monochrome = !alpha;
        let mut pixels = Vec::with_capacity(pixel_count);
        for y in 0..height {
            // Monochrome pointers use the T.128 top-down representation.
            let row = if depth == 1 { y } else { height - y - 1 };
            let xor_row = &xor[row * xor_stride..(row + 1) * xor_stride];
            for x in 0..width {
                let color = match depth {
                    1 => {
                        let value = if bit(xor_row, x) { 255 } else { 0 };
                        [value, value, value, 255]
                    }
                    4 => {
                        let shift = if x.is_multiple_of(2) { 4 } else { 0 };
                        palette[usize::from((xor_row[x / 2] >> shift) & 15)]
                    }
                    _ => {
                        let bytes = xor_depth / 8;
                        let value = xor_row[x * bytes..(x + 1) * bytes]
                            .iter()
                            .enumerate()
                            .fold(0, |n, (shift, byte)| n | u32::from(*byte) << (shift * 8));
                        let mut color = bitmap::color(value, depth, palette);
                        if depth == 32 {
                            color[3] = (value >> 24) as u8;
                        }
                        color
                    }
                };
                let and = !and.is_empty() && bit(&and[row * and_stride..(row + 1) * and_stride], x);
                let pixel = Pixel { color, and };
                if and && pixel.uses_mask(alpha) && color[..3] != [0; 3] {
                    let (x, y) = (x as u16, y as u16);
                    let (columns, rows) =
                        background_bounds.get_or_insert_with(|| (x..x + 1, y..y + 1));
                    columns.start = columns.start.min(x);
                    columns.end = columns.end.max(x + 1);
                    rows.end = y + 1;
                }
                monochrome &= matches!(color, [0, 0, 0, _] | [255, 255, 255, _]);
                pixels.push(pixel);
            }
        }
        Ok((
            index,
            Self {
                hotspot_x,
                hotspot_y,
                width,
                height,
                pixels,
                alpha,
                background_bounds,
                monochrome,
            },
        ))
    }

    pub(super) fn bytes(&self) -> usize {
        self.pixels.len() * size_of::<Pixel>()
    }

    /// Cursor dimensions in remote desktop pixels.
    pub fn size(&self) -> (u16, u16) {
        (self.width as u16, self.height as u16)
    }

    /// Hotspot relative to the top-left corner of the cursor image.
    pub fn hotspot(&self) -> (u16, u16) {
        (self.hotspot_x, self.hotspot_y)
    }

    /// Whether an overlay needs desktop pixels to resolve legacy XOR colors.
    /// Ordinary alpha, opaque and transparent pointers can be cached independently
    /// of the desktop contents and pointer position.
    pub fn requires_background(&self) -> bool {
        self.background_bounds.is_some()
    }

    /// Cursor-relative columns and rows enclosing all pixels that sample the desktop.
    pub fn background_bounds(&self) -> Option<(Range<u16>, Range<u16>)> {
        self.background_bounds.clone()
    }

    /// Top-down (AND, XOR) bits for a legacy black-and-white mask pointer.
    pub fn monochrome_masks(&self) -> Option<impl Iterator<Item = (bool, bool)> + '_> {
        self.monochrome.then(|| {
            self.pixels
                .iter()
                .map(|pixel| (pixel.and, pixel.color[0] == 255))
        })
    }

    /// Yield straight-alpha BGRA pixels in top-down row order. Only pixels whose
    /// AND/XOR masks combine with the desktop sample it, in cursor-relative coordinates.
    pub fn overlay_pixels(
        &self,
        mut sample: impl FnMut(u16, u16) -> [u8; 4],
    ) -> impl ExactSizeIterator<Item = [u8; 4]> {
        self.pixels.iter().enumerate().map(move |(i, pixel)| {
            pixel.overlay(self.alpha, || {
                sample((i % self.width) as u16, (i / self.width) as u16)
            })
        })
    }

    /// Render the pixels from [`Self::overlay_pixels`] into a packed BGRA buffer.
    pub fn render_overlay(&self, sample: impl FnMut(u16, u16) -> [u8; 4]) -> Vec<u8> {
        self.overlay_pixels(sample)
            .collect::<Vec<_>>()
            .into_flattened()
    }

    /// Convert a cursor-sized, top-down BGRA background into a straight-alpha overlay.
    ///
    /// Unlike [`Self::composite`], unchanged desktop pixels become transparent and
    /// alpha pixels retain their original alpha. Only legacy XOR pixels consume
    /// the background. If [`Self::requires_background`] is false, the buffer's
    /// initial contents do not matter. Alpha-blending the result over that background
    /// reproduces [`Self::composite`] without repainting the cursor's bounding box.
    pub fn composite_overlay(&self, background: &mut [u8]) -> Result<()> {
        if background.len() != self.width * self.height * 4 {
            return Err(Error::Invalid("cursor background dimensions"));
        }
        for (pixel, destination) in self.pixels.iter().zip(background.as_chunks_mut::<4>().0) {
            *destination = pixel.overlay(self.alpha, || *destination);
        }
        Ok(())
    }

    /// Composite onto a cursor-sized, top-down BGRA background, in place.
    /// The exact background is required for legacy AND/XOR and inversion pixels.
    pub fn composite(&self, background: &mut [u8]) -> Result<()> {
        if background.len() != self.width * self.height * 4 {
            return Err(Error::Invalid("cursor background dimensions"));
        }
        for (index, pixel) in background.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            self.composite_pixel(index, pixel);
        }
        Ok(())
    }

    pub(super) fn composite_pixel(&self, index: usize, destination: &mut [u8]) {
        let pixel = &self.pixels[index];
        if pixel.uses_mask(self.alpha) {
            for (dest, &source) in destination[..3].iter_mut().zip(&pixel.color[..3]) {
                *dest = (if pixel.and { *dest } else { 0 }) ^ source;
            }
        } else {
            let alpha = u32::from(pixel.color[3]);
            for (dest, &source) in destination[..3].iter_mut().zip(&pixel.color[..3]) {
                *dest = ((u32::from(source) * alpha + u32::from(*dest) * (255 - alpha) + 127) / 255)
                    as u8;
            }
        }
        destination[3] = 255;
    }
}

#[cfg(test)]
std::thread_local! {
    static MASK_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn bit(mask: &[u8], index: usize) -> bool {
    mask[index / 8] & (0x80 >> (index % 8)) != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decoded_pixel(alpha: bool, and: bool, color: [u8; 4]) -> Shape {
        let mut data = Vec::new();
        for field in [if alpha { 32u16 } else { 24 }, 0, 0, 0, 1, 1, 2, 4] {
            data.extend_from_slice(&field.to_le_bytes());
        }
        data.extend_from_slice(&color);
        data.extend_from_slice(&[if and { 0x80 } else { 0 }, 0]);
        Shape::decode(PointerKind::New, &data, Limits::default(), &[[0; 4]; 256])
            .unwrap()
            .1
    }

    #[test]
    fn cached_pointer_motion_reuses_the_decoded_mask_classification() {
        for (last_and, expected) in [(0, false), (0x40, true)] {
            // 2x1 color pointer: only the last pixel can invert the desktop.
            let mut data = Vec::new();
            for field in [0u16, 0, 0, 2, 1, 2, 6] {
                data.extend_from_slice(&field.to_le_bytes());
            }
            data.extend_from_slice(&[0, 0, 0, 255, 255, 255, last_and, 0]);
            let (_, shape) =
                Shape::decode(PointerKind::Color, &data, Limits::default(), &[[0; 4]; 256])
                    .unwrap();
            assert_eq!(shape.requires_background(), expected);
            MASK_CHECKS.with(|count| count.set(0));
            for _ in 0..128 {
                assert_eq!(shape.requires_background(), expected);
            }
            assert_eq!(
                MASK_CHECKS.with(|count| count.get()),
                0,
                "cached pointer movement rescanned its pixels"
            );
        }
    }

    #[test]
    fn native_monochrome_masks_reproduce_all_four_operations() {
        let mut data = Vec::new();
        for field in [1u16, 0, 2, 1, 3, 2, 4, 4] {
            data.extend(field.to_le_bytes());
        }
        // Top row black, white, invert; bottom row transparent, invert, white.
        data.extend([0x60, 0, 0x60, 0, 0x20, 0, 0xc0, 0]);
        let (_, shape) =
            Shape::decode(PointerKind::New, &data, Limits::default(), &[[0; 4]; 256]).unwrap();
        assert!(shape.requires_background());
        assert_eq!(shape.background_bounds(), Some((1..3, 0..2)));
        let masks: Vec<_> = shape
            .monochrome_masks()
            .expect("native invert cursor")
            .collect();
        assert_eq!(
            masks,
            [
                (false, false),
                (false, true),
                (true, true),
                (true, false),
                (true, true),
                (false, true)
            ]
        );
        for background in [[14, 32, 81, 255], [201, 6, 42, 255]] {
            let mut expected = background.repeat(6);
            shape.composite(&mut expected).unwrap();
            for ((and, xor), result) in masks.iter().copied().zip(expected.as_chunks::<4>().0) {
                for channel in 0..3 {
                    assert_eq!(
                        result[channel],
                        (if and { background[channel] } else { 0 }) ^ (if xor { 255 } else { 0 })
                    );
                }
            }
        }
        assert!(
            decoded_pixel(false, true, [127, 0, 0, 255])
                .monochrome_masks()
                .is_none()
        );
        assert!(
            decoded_pixel(true, false, [255, 255, 255, 128])
                .monochrome_masks()
                .is_none()
        );
    }

    fn over(pixel: [u8; 4], background: [u8; 4]) -> [u8; 4] {
        let alpha = u32::from(pixel[3]);
        let mut result = background;
        for channel in 0..3 {
            result[channel] = ((u32::from(pixel[channel]) * alpha
                + u32::from(background[channel]) * (255 - alpha)
                + 127)
                / 255) as u8;
        }
        result
    }

    #[test]
    fn a_mixed_cursor_samples_only_the_pixels_that_xor_the_desktop() {
        let mut data = Vec::new();
        for field in [0u16, 1, 0, 2, 2, 4, 12] {
            data.extend_from_slice(&field.to_le_bytes());
        }
        // 24-bpp bottom-up rows, each with a separate word-aligned AND mask.
        data.extend_from_slice(&[0, 0, 0, 7, 8, 9, 1, 2, 3, 0xff, 0x0f, 0x80]);
        data.extend_from_slice(&[0x80, 0, 0x40, 0]);
        let (_, shape) =
            Shape::decode(PointerKind::Color, &data, Limits::default(), &[[0; 4]; 256]).unwrap();
        let mut samples = Vec::new();
        let pixels = shape.render_overlay(|x, y| {
            samples.push((x, y));
            [0xf0, 0x0f, 0x55, 255]
        });
        assert_eq!(samples, [(1, 0)]);
        assert_eq!(shape.background_bounds(), Some((1..2, 0..1)));
        assert_eq!(
            pixels,
            [1, 2, 3, 255, 0x0f, 0, 0xd5, 255, 0, 0, 0, 0, 7, 8, 9, 255]
        );
    }

    #[test]
    fn overlay_samples_the_desktop_as_the_destination_consumes_pixels() {
        let shape = decoded_pixel(false, true, [0xff, 0x0f, 0x80, 255]);
        let samples = std::cell::Cell::new(0);
        let mut overlay = shape.overlay_pixels(|x, y| {
            assert_eq!((x, y), (0, 0));
            samples.set(samples.get() + 1);
            [0xf0, 0x0f, 0x55, 255]
        });
        assert_eq!(samples.get(), 0);
        assert_eq!(overlay.next(), Some([0x0f, 0, 0xd5, 255]));
        assert_eq!(overlay.next(), None);
        assert_eq!(samples.get(), 1);
    }

    #[test]
    fn transparent_cursor_pixels_never_repaint_a_differently_sampled_background() {
        // At fractional zoom/HiDPI the desktop and cursor textures can sample
        // different source pixels. An unchanged cursor pixel must remain a no-op.
        for (alpha, and, color) in [
            (false, true, [0, 0, 0, 255]),
            (true, false, [120, 80, 40, 0]),
            (true, true, [0, 0, 0, 255]),
        ] {
            let shape = decoded_pixel(alpha, and, color);
            assert!(!shape.requires_background());
            assert_eq!(shape.background_bounds(), None);
            let captured = [10, 30, 50, 255];
            let displayed = [200, 160, 100, 255];
            let mut flattened = captured;
            shape.composite(&mut flattened).unwrap();
            assert_ne!(over(flattened, displayed), displayed); // Previous overlay path.
            let mut overlay = captured;
            shape.composite_overlay(&mut overlay).unwrap();
            assert_eq!(overlay[3], 0);
            assert_eq!(over(overlay, displayed), displayed);
        }
    }

    #[test]
    fn overlay_preserves_alpha_and_mask_operations_without_modifying_unused_background() {
        for alpha in [false, true] {
            for and in [false, true] {
                for color in [[0, 0, 0, 0], [0, 0, 0, 255], [255; 4], [30, 90, 160, 128]] {
                    let shape = decoded_pixel(alpha, and, color);
                    for background in [[0, 0, 0, 255], [20, 40, 60, 255], [255; 4]] {
                        let mut expected = background;
                        shape.composite(&mut expected).unwrap();
                        let mut overlay = background;
                        shape.composite_overlay(&mut overlay).unwrap();
                        assert_eq!(over(overlay, background), expected);
                        let mut samples = 0;
                        let sampled = shape.render_overlay(|x, y| {
                            assert_eq!((x, y), (0, 0));
                            samples += 1;
                            background
                        });
                        assert_eq!(sampled, overlay);
                        assert_eq!(samples, usize::from(shape.requires_background()));
                        if !shape.requires_background() {
                            let mut without_background = [0; 4];
                            shape.composite_overlay(&mut without_background).unwrap();
                            assert_eq!(without_background, overlay);
                        }
                    }
                    let mut invalid = [123; 3];
                    assert!(shape.composite_overlay(&mut invalid).is_err());
                    assert_eq!(invalid, [123; 3]);
                }
            }
        }
    }

    #[test]
    fn oversized_pointer_headers_are_rejected_before_mask_allocation() {
        let limits = Limits {
            max_pointer_size: u16::MAX,
            ..Limits::default()
        };
        let mut data = Vec::new();
        for field in [1u16, 0, 0, 0, u16::MAX, u16::MAX] {
            data.extend_from_slice(&field.to_le_bytes());
        }
        // A monochrome mask of this size fits u32; its decoded pixels do not
        // fit the configured budget, or even usize on a 32-bit target.
        let mask_length = 8192u32 * u32::from(u16::MAX);
        data.extend_from_slice(&mask_length.to_le_bytes());
        data.extend_from_slice(&mask_length.to_le_bytes());
        assert!(matches!(
            Shape::decode(PointerKind::Large, &data, limits, &[[0; 4]; 256]),
            Err(Error::Limit("pointer allocation"))
        ));
    }
}
