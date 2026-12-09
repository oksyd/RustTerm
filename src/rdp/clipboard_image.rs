use super::MAX_CLIPBOARD_CONTENT_BYTES;
use image::{
    DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbaImage, codecs::png::PngEncoder,
    metadata::Orientation,
};
use rustrdp::ClipboardContent;
use std::io::Cursor;

/// Maximum decoded pixels in a clipboard image.
pub const MAX_CLIPBOARD_IMAGE_PIXELS: u64 = 8 * 1024 * 1024;

pub(super) fn supported_format(header: &[u8]) -> Option<ImageFormat> {
    use ImageFormat::{Bmp, Jpeg, Png, WebP};
    image::guess_format(header)
        .ok()
        .filter(|format| matches!(format, Bmp | Jpeg | Png | WebP))
}

/// Return the PNG and Windows bitmap representations of one clipboard image.
/// Image decoding and conversion belong on a blocking worker.
pub fn clipboard_content_from_image(bytes: Vec<u8>) -> Option<ClipboardContent> {
    if bytes.len() > MAX_CLIPBOARD_CONTENT_BYTES {
        return None;
    }
    let format = supported_format(&bytes)?;
    let mut reader = ImageReader::with_format(Cursor::new(&bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(MAX_CLIPBOARD_CONTENT_BYTES as u64);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    if width == 0
        || height == 0
        || u64::from(width) * u64::from(height) > MAX_CLIPBOARD_IMAGE_PIXELS
    {
        return None;
    }
    let orientation = decoder.orientation().ok()?;
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    image.apply_orientation(orientation);
    let png = if format == ImageFormat::Png && orientation == Orientation::NoTransforms {
        bytes
    } else {
        drop(bytes);
        let mut png = Vec::new();
        image.write_with_encoder(PngEncoder::new(&mut png)).ok()?;
        png
    };
    let dib_size = 124 + u64::from(width) * u64::from(height) * 4;
    if png.len() as u64 + dib_size > MAX_CLIPBOARD_CONTENT_BYTES as u64 {
        return None;
    }
    Some(ClipboardContent {
        png: Some(png),
        dib: Some(clipboard_dib_from_rgba(&image.into_rgba8())?),
        ..Default::default()
    })
}

/// Encode a decoded RGBA image as a top-down Windows CF_DIBV5 bitmap.
pub fn clipboard_dib_from_rgba(image: &RgbaImage) -> Option<Vec<u8>> {
    // CF_DIBV5 preserves alpha, with explicit BGRA masks and top-down rows.
    let pixels = u64::from(image.width()) * u64::from(image.height());
    if pixels == 0 || pixels > MAX_CLIPBOARD_IMAGE_PIXELS {
        return None;
    }
    let size = pixels as usize * 4;
    let mut dib = Vec::with_capacity(124 + size);
    dib.resize(124, 0);
    for (offset, value) in [
        (0, 124),
        (4, image.width()),
        (8, (-(image.height() as i32)) as u32),
        (16, 3),
        (20, size as u32),
        (40, 0x00ff_0000),
        (44, 0x0000_ff00),
        (48, 0x0000_00ff),
        (52, 0xff00_0000),
        (56, 0x7352_4742),
        (108, 4),
    ] {
        dib[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    dib[12..14].copy_from_slice(&1u16.to_le_bytes());
    dib[14..16].copy_from_slice(&32u16.to_le_bytes());
    dib.extend_from_slice(&image.as_raw()[..size]);
    for pixel in dib[124..].as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(dib)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_is_kept_lossless_and_the_windows_bitmap_has_matching_alpha_and_row_order() {
        let image = RgbaImage::from_raw(1, 2, vec![255, 0, 0, 17, 0, 0, 255, 0]).unwrap();
        let mut png = Vec::new();
        DynamicImage::from(image)
            .write_with_encoder(PngEncoder::new(&mut png))
            .unwrap();
        let content = clipboard_content_from_image(png.clone()).unwrap();
        assert_eq!(content.png.unwrap(), png);
        let dib = content.dib.unwrap();
        assert_eq!(&dib[8..12], &(-2i32).to_le_bytes());
        assert_eq!(&dib[124..], &[0, 0, 255, 17, 255, 0, 0, 0]);
    }
}
