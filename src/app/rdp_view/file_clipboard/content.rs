use super::{MAX_CONTENT_BYTES, ReadError};
#[cfg(any(not(windows), test))]
use super::{RTF_MIME_TYPES, TEXT_MIME_TYPES};
use image::{DynamicImage, ImageDecoder, ImageEncoder, RgbaImage};
use rustrdp::ClipboardContent;
use std::io::Cursor;
#[cfg(any(not(windows), test))]
use std::sync::Arc;

use rustterm::rdp::MAX_CLIPBOARD_IMAGE_PIXELS;
#[cfg(any(windows, test))]
use rustterm::rdp::clipboard_dib_from_rgba as encode_dib;
#[cfg(any(not(windows), test))]
pub(crate) type MimeData = Vec<(&'static str, Arc<[u8]>)>;

#[cfg(any(windows, test))]
pub(crate) fn from_png(bytes: Vec<u8>) -> Result<ClipboardContent, ReadError> {
    if bytes.len() > MAX_CONTENT_BYTES {
        return Err(ReadError::TooLarge);
    }
    let image = decode_png(&bytes)?;
    image_content(&image, bytes)
}

#[cfg(any(windows, test))]
pub(crate) fn from_dib(bytes: Vec<u8>) -> Result<ClipboardContent, ReadError> {
    if bytes.len() > MAX_CONTENT_BYTES {
        return Err(ReadError::TooLarge);
    }
    let image = decode_dib(&bytes)?;
    image_content(&image, encode_png(&image)?)
}

#[cfg(any(windows, test))]
fn image_content(image: &RgbaImage, png: Vec<u8>) -> Result<ClipboardContent, ReadError> {
    let dib = encode_dib(image).ok_or(ReadError::TooLarge)?;
    if png.len() + dib.len() > MAX_CONTENT_BYTES {
        return Err(ReadError::TooLarge);
    }
    Ok(ClipboardContent {
        png: Some(png),
        dib: Some(dib),
        ..Default::default()
    })
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn read_text(
    mut fetch: impl FnMut(&str) -> anyhow::Result<Option<Vec<u8>>>,
) -> anyhow::Result<ClipboardContent> {
    let mut first = |aliases: &[&str]| -> anyhow::Result<_> {
        for mime in aliases {
            if let Some(bytes) = fetch(mime)? {
                return Ok(Some(bytes));
            }
        }
        Ok(None)
    };
    let content = ClipboardContent {
        text: first(&TEXT_MIME_TYPES)?.map(utf8).transpose()?,
        html: first(&["text/html"])?.map(utf8).transpose()?,
        rtf: first(&RTF_MIME_TYPES)?,
        ..Default::default()
    };
    if content.len() > MAX_CONTENT_BYTES {
        return Err(ReadError::TooLarge.into());
    }
    Ok(content)
}

#[cfg(any(not(windows), test))]
pub(crate) fn to_mime(content: &ClipboardContent) -> Result<MimeData, ReadError> {
    if content.len() > MAX_CONTENT_BYTES {
        return Err(ReadError::TooLarge);
    }
    let mut formats = Vec::new();
    if let Some(text) = &content.text {
        let bytes: Arc<[u8]> = text.as_bytes().into();
        for mime in &TEXT_MIME_TYPES {
            formats.push((*mime, bytes.clone()));
        }
    }
    if let Some(html) = &content.html {
        formats.push(("text/html", html.as_bytes().into()));
    }
    if let Some(rtf) = &content.rtf {
        let bytes: Arc<[u8]> = rtf.as_slice().into();
        for mime in RTF_MIME_TYPES {
            formats.push((mime, bytes.clone()));
        }
    }
    if let Some(png) = clipboard_png(content)? {
        formats.push(("image/png", png));
    }
    if formats.is_empty() {
        return Err(ReadError::Invalid);
    }
    Ok(formats)
}

#[cfg(any(not(windows), test))]
fn clipboard_png(content: &ClipboardContent) -> Result<Option<Arc<[u8]>>, ReadError> {
    let image = if let Some(bytes) = content.png.as_deref() {
        let image = decode_png(bytes)?;
        if plain_png(bytes) {
            return Ok(Some(bytes.into()));
        }
        image
    } else if let Some(bytes) = content.dib.as_deref() {
        decode_dib(bytes)?
    } else {
        return Ok(None);
    };
    let png = encode_png(&image)?;
    if png.len() > MAX_CONTENT_BYTES {
        return Err(ReadError::TooLarge);
    }
    Ok(Some(png.into()))
}

// Called only after a bounded, successful pixel decode. Keep the original
// compression only for plain 8-bit RGB(A), without metadata or trailing data.
#[cfg(any(not(windows), test))]
fn plain_png(bytes: &[u8]) -> bool {
    let Some((header, mut chunks)) = bytes.split_at_checked(33) else {
        return false;
    };
    if !matches!(header[24..29], [8, 2 | 6, 0, 0, 0]) {
        return false;
    }
    while let Some((length, data)) = chunks.split_first_chunk::<4>()
        && data.starts_with(b"IDAT")
    {
        let len = u32::from_be_bytes(*length) as usize;
        let Some(rest) = chunks.get(len.saturating_add(12)..) else {
            return false;
        };
        chunks = rest;
    }
    chunks == b"\0\0\0\0IEND\xaeB\x60\x82"
}

#[cfg(any(target_os = "linux", test))]
fn utf8(bytes: Vec<u8>) -> Result<String, ReadError> {
    let text = String::from_utf8(bytes).map_err(|_| ReadError::Invalid)?;
    if text.contains('\0') {
        return Err(ReadError::Invalid);
    }
    Ok(text)
}

fn limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(MAX_CONTENT_BYTES as u64);
    limits
}

fn decode_png(bytes: &[u8]) -> Result<RgbaImage, ReadError> {
    let decoder = image::codecs::png::PngDecoder::with_limits(Cursor::new(bytes), limits())
        .map_err(|_| ReadError::Invalid)?;
    decode(decoder)
}

fn decode_dib(bytes: &[u8]) -> Result<RgbaImage, ReadError> {
    let word = |offset: usize| -> Result<u32, ReadError> {
        Ok(u32::from_le_bytes(
            bytes
                .get(offset..offset + 4)
                .ok_or(ReadError::Invalid)?
                .try_into()
                .map_err(|_| ReadError::Invalid)?,
        ))
    };
    let header = word(0)?;
    if !matches!(header, 40 | 52 | 56 | 108 | 124) || bytes.len() < header as usize {
        return Err(ReadError::Invalid);
    }
    let bit_count = u16::from_le_bytes([bytes[14], bytes[15]]);
    let colors = match (word(32)?, bit_count) {
        (0, 1 | 4 | 8) => 1u32 << bit_count,
        (colors, _) => colors,
    };
    // Only BITMAPINFOHEADER stores BI_BITFIELDS masks after the header.
    // V2 through V5 contain their masks within the header itself.
    let masks = if header == 40 && word(16)? == 3 {
        12
    } else {
        0
    };
    let offset = u64::from(header) + masks + u64::from(colors) * 4;
    if offset >= bytes.len() as u64 {
        return Err(ReadError::Invalid);
    }
    // A file header supplies the exact pixel offset, avoiding the decoder's
    // headerless V4/V5 path incorrectly skipping another three mask DWORDs.
    let mut bmp = Vec::with_capacity(14 + bytes.len());
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&((14 + bytes.len()) as u32).to_le_bytes());
    bmp.extend_from_slice(&[0; 4]);
    bmp.extend_from_slice(&((14 + offset) as u32).to_le_bytes());
    bmp.extend_from_slice(bytes);
    let mut decoder =
        image::codecs::bmp::BmpDecoder::new(Cursor::new(bmp)).map_err(|_| ReadError::Invalid)?;
    decoder
        .set_limits(limits())
        .map_err(|_| ReadError::TooLarge)?;
    decode(decoder)
}

fn decode(decoder: impl ImageDecoder) -> Result<RgbaImage, ReadError> {
    let (width, height) = decoder.dimensions();
    if width == 0
        || height == 0
        || u64::from(width) * u64::from(height) > MAX_CLIPBOARD_IMAGE_PIXELS
    {
        return Err(ReadError::TooLarge);
    }
    DynamicImage::from_decoder(decoder)
        .map(|image| image.into_rgba8())
        .map_err(|_| ReadError::Invalid)
}

fn encode_png(image: &RgbaImage) -> Result<Vec<u8>, ReadError> {
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|_| ReadError::Invalid)?;
    Ok(png)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn copied_browser_image_takes_priority_over_its_source_and_caption() {
        use super::super::{SelectionData, x11};

        let image = RgbaImage::from_pixel(2, 1, image::Rgba([7, 19, 31, 127]));
        let Some(SelectionData::Content(content)) = x11::read_selection(true, |mime| {
            Ok(match mime {
                "text/uri-list" => Some(b"https://example.org/photo".to_vec()),
                "image/png" => Some(encode_png(&image)?),
                "text/plain" => Some(b"caption".to_vec()),
                _ => None,
            })
        })
        .unwrap() else {
            panic!("lost the browser image")
        };
        assert_eq!(content.text, None);
        assert_eq!(decode_png(content.png.as_deref().unwrap()).unwrap(), image);
        assert_eq!(decode_dib(content.dib.as_deref().unwrap()).unwrap(), image);
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "writes the clipboard of a private X11 display"]
    fn image_with_source_uri_reaches_the_x11_clipboard_reader() {
        use super::super::{
            SelectionData,
            export::{Export, Snapshot},
            read,
        };
        use std::sync::atomic::AtomicBool;
        use tokio_util::sync::CancellationToken;

        assert!(std::env::var_os("RUSTTERM_TEST_X11_CLIPBOARD").is_some());
        let image = RgbaImage::from_pixel(2, 1, image::Rgba([7, 19, 31, 127]));
        let png = encode_png(&image).unwrap();
        let read_selection = |uri: &str| {
            let owner = Export::begin(Snapshot::capture_at(None).unwrap()).unwrap();
            owner
                .publish_content(
                    vec![
                        ("text/uri-list", uri.as_bytes().into()),
                        ("image/png", png.clone().into()),
                    ],
                    CancellationToken::new(),
                )
                .unwrap();
            let selection = read(Arc::new(AtomicBool::new(false)), true, None)
                .unwrap()
                .0
                .unwrap();
            (owner, selection)
        };
        let (_web_owner, SelectionData::Content(web)) =
            read_selection("https://example.invalid/photo\r\n")
        else {
            panic!("missing image for web URI");
        };
        let (_file_owner, SelectionData::Files(local)) = read_selection("file:///image.jpg\r\n")
        else {
            panic!("missing file representation");
        };
        assert_eq!(local.paths, [std::path::PathBuf::from("/image.jpg")]);
        for content in [web, *local.image.unwrap()] {
            assert_eq!(content.png.as_deref(), Some(png.as_slice()));
            assert_eq!(decode_dib(content.dib.as_deref().unwrap()).unwrap(), image);
        }
    }

    #[test]
    fn plain_png_keeps_original_compression_but_does_not_forward_trailing_bytes() {
        use image::codecs::png::{CompressionType, FilterType, PngEncoder};
        let image = RgbaImage::from_pixel(16, 16, image::Rgba([10, 20, 30, 128]));
        let mut png = Vec::new();
        PngEncoder::new_with_quality(&mut png, CompressionType::Best, FilterType::NoFilter)
            .write_image(image.as_raw(), 16, 16, image::ExtendedColorType::Rgba8)
            .unwrap();
        let export = |bytes| {
            to_mime(&ClipboardContent {
                png: Some(bytes),
                ..Default::default()
            })
            .map(|mut formats| formats.pop().unwrap().1)
        };
        assert_eq!(export(png.clone()).unwrap().as_ref(), png);
        let mut broken = png.clone();
        broken[41] ^= 1;
        assert!(matches!(export(broken), Err(ReadError::Invalid)));
        png.extend_from_slice(b"trailing bytes");
        let normalized = export(png).unwrap();
        assert!(!normalized.ends_with(b"trailing bytes"));
        assert_eq!(decode_png(&normalized).unwrap(), image);
    }

    #[test]
    fn png_to_windows_bitmap_and_back_preserves_rows_and_alpha() {
        let image = RgbaImage::from_raw(
            2,
            2,
            vec![255, 0, 0, 255, 0, 255, 0, 64, 0, 0, 255, 0, 19, 23, 29, 127],
        )
        .unwrap();
        let formats = to_mime(&ClipboardContent {
            dib: Some(encode_dib(&image).unwrap()),
            ..Default::default()
        })
        .unwrap();
        let png = formats
            .iter()
            .find(|(mime, _)| *mime == "image/png")
            .unwrap();
        assert_eq!(decode_png(&png.1).unwrap(), image);
        let content = from_dib(encode_dib(&image).unwrap()).unwrap();
        assert_eq!(decode_png(content.png.as_ref().unwrap()).unwrap(), image);
        assert_eq!(decode_dib(content.dib.as_ref().unwrap()).unwrap(), image);
    }

    #[test]
    fn clipboard_image_validation_rejects_truncation_and_oversized_dimensions() {
        assert!(matches!(from_png(vec![0; 32]), Err(ReadError::Invalid)));
        assert!(matches!(from_dib(vec![0; 32]), Err(ReadError::Invalid)));
        let image = RgbaImage::new(1, 1);
        let mut dib = encode_dib(&image).unwrap();
        dib[4..8].copy_from_slice(&16000u32.to_le_bytes());
        dib[8..12].copy_from_slice(&(-16000i32).to_le_bytes());
        assert!(matches!(from_dib(dib), Err(ReadError::TooLarge)));
    }

    #[test]
    fn bitmap_info_masks_and_palette_precede_pixels() {
        let mut dib = vec![0; 40];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&1u32.to_le_bytes());
        dib[8..12].copy_from_slice(&1u32.to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&16u16.to_le_bytes());
        dib[16..20].copy_from_slice(&3u32.to_le_bytes());
        for mask in [0xf800u32, 0x07e0, 0x001f] {
            dib.extend_from_slice(&mask.to_le_bytes());
        }
        dib.extend_from_slice(&[0xe0, 0x07, 0, 0]);
        assert_eq!(decode_dib(&dib).unwrap().as_raw(), &[0, 255, 0, 255]);

        dib.truncate(40);
        dib[4..8].copy_from_slice(&2u32.to_le_bytes());
        dib[14..16].copy_from_slice(&1u16.to_le_bytes());
        dib[16..20].copy_from_slice(&0u32.to_le_bytes());
        dib.extend_from_slice(&[255, 0, 0, 0, 0, 0, 255, 0]);
        dib.extend_from_slice(&[0x40, 0, 0, 0]);
        assert_eq!(
            decode_dib(&dib).unwrap().as_raw(),
            &[0, 0, 255, 255, 255, 0, 0, 255]
        );
        dib[32..36].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(decode_dib(&dib), Err(ReadError::Invalid));
    }

    #[test]
    fn rich_text_keeps_all_representations_and_rejects_invalid_utf8() {
        let content = read_text(|mime| {
            Ok(match mime {
                "text/plain" => Some(b"hello".to_vec()),
                "text/html" => Some(b"<b>hello</b>".to_vec()),
                "application/rtf" => Some(br"{\rtf1 hello}".to_vec()),
                _ => None,
            })
        })
        .unwrap();
        assert_eq!(content.text.as_deref(), Some("hello"));
        let mime = to_mime(&content).unwrap();
        assert!(
            mime.iter()
                .any(|(mime, bytes)| *mime == "text/html" && bytes.as_ref() == b"<b>hello</b>")
        );
        assert!(mime.iter().any(|(mime, _)| *mime == "application/rtf"));
        assert_eq!(
            read_text(|mime| Ok((mime == "text/html").then(|| vec![0xff])))
                .unwrap_err()
                .downcast_ref::<ReadError>(),
            Some(&ReadError::Invalid)
        );
    }
}
