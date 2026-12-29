//! A platform decoder only replaces entropy decoding. The RDP surface and
//! both AVC444 views still use the same reconstruction and damage code.
use super::{Decoder, DecoderConfig, Flush, Limits, OpenH264API, YUVSource, validate_canvas};
use crate::{Error, Result};
use openh264::{decoder::DecodedYUV, formats::YUVSlices};
use std::sync::Arc;

/// Creates one optional decoder for one RDP graphics surface.
pub type Avc420Factory = fn(Limits) -> Option<Box<dyn Avc420Decoder>>;

/// The result for one complete Annex B sample in decoding order.
pub enum Avc420Output {
    /// A tightly packed I420 picture, including both chroma planes.
    Picture(u16, u16),
    /// A sample with no VCL picture, such as a parameter-set update.
    NoPicture,
    /// The device or format is unavailable, or the decoder buffered a picture.
    Unavailable,
}

/// Optional local H.264 acceleration for MS-RDPEGFX. Each decoder owns one
/// coherent reference chain, including successive main/auxiliary AVC444 samples.
pub trait Avc420Decoder: Send + Sync {
    /// Decode this sample synchronously. On success replace `picture` with
    /// Y, then U, then V in native decoded dimensions. Never return an older
    /// picture for a different sample. An unavailable backend is discarded.
    fn decode(&mut self, sample: Arc<[u8]>, picture: &mut Vec<u8>) -> Avc420Output;

    /// Decode the entire access unit, but only the samples covered by these
    /// surface-relative AVC420 masks (including shared chroma) will be read.
    /// Keep the full I420 layout. AVC444 views always use `decode`.
    fn decode_regions(
        &mut self,
        sample: Arc<[u8]>,
        picture: &mut Vec<u8>,
        _regions: Vec<crate::graphics::Damage>,
    ) -> Avc420Output {
        self.decode(sample, picture)
    }
}

pub(super) enum Picture<'a> {
    Software(DecodedYUV<'a>),
    Platform(YUVSlices<'a>),
}
impl Picture<'_> {
    pub(super) fn as_yuv(&self) -> &dyn YUVSource {
        match self {
            Self::Software(frame) => frame,
            Self::Platform(frame) => frame,
        }
    }
}

fn nal_type(nal: &[u8]) -> Option<u8> {
    let start = nal.iter().position(|&byte| byte != 0)? + 1;
    Some(nal.get(start)? & 0x1f)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Sample {
    picture: bool,
    idr: bool,
    sps: bool,
    pps: bool,
}
impl Sample {
    pub(super) fn observe(&mut self, kind: u8) {
        match kind {
            1..=4 => self.picture = true,
            5 => {
                self.picture = true;
                self.idr = true;
            }
            7 => self.sps = true,
            8 => self.pps = true,
            _ => {}
        }
    }
}

// Restore reference pictures on device loss without decoding the same video
// on CPU and GPU in steady state. Very long GOPs switch to software when the
// journal fills. The next independently configured IDR can start on the GPU again.
#[derive(Default)]
struct History {
    samples: Vec<(Arc<[u8]>, bool)>,
    bytes: usize,
}
impl History {
    const MAX_BYTES: usize = 16 * 1024 * 1024;
    const MAX_SAMPLES: usize = 256;

    fn has_room(&self, size: usize) -> bool {
        size <= Self::MAX_BYTES - self.bytes && self.samples.len() < Self::MAX_SAMPLES
    }
    fn push(&mut self, sample: Arc<[u8]>, has_headers: bool) {
        self.bytes += sample.len();
        self.samples.push((sample, has_headers));
    }
    fn restore(&mut self, decoder: &mut Decoder, headers_only: bool) -> Result<()> {
        for (sample, has_headers) in self.samples.drain(..) {
            if headers_only {
                if !has_headers {
                    continue;
                }
                // An IDR resets picture references, but can use SPS/PPS from
                // older access units. Preserve their original order and IDs.
                let headers: Vec<_> = openh264::nal_units(&sample)
                    .filter(|n| matches!(nal_type(n), Some(7 | 8)))
                    .flatten()
                    .copied()
                    .collect();
                if !headers.is_empty() {
                    decode_software(decoder, &headers)?;
                }
            } else {
                decode_software(decoder, &sample)?;
            }
        }
        self.bytes = 0;
        Ok(())
    }
}

pub(super) struct DecoderPair {
    software: Decoder,
    platform: Option<Box<dyn Avc420Decoder>>,
    factory: Option<Avc420Factory>,
    limits: Limits,
    history: History,
    pixels: Vec<u8>,
}

impl DecoderPair {
    pub(super) fn new(limits: Limits, factory: Option<Avc420Factory>) -> Result<Self> {
        // Metadata rectangles must paint the picture supplied by this sample.
        let software = Decoder::with_api_config(
            OpenH264API::from_source(),
            DecoderConfig::new().flush_after_decode(Flush::Flush),
        )
        .map_err(|_| Error::Unsupported("H.264 decoder initialization"))?;
        let platform = factory.and_then(|make| make(limits));
        Ok(Self {
            software,
            factory: factory.filter(|_| platform.is_some()),
            platform,
            limits,
            history: History::default(),
            pixels: Vec::new(),
        })
    }

    pub(super) fn decode(
        &mut self,
        bytes: &[u8],
        info: Sample,
        masks: Option<&[super::Rect]>,
    ) -> Result<Option<Picture<'_>>> {
        if let Some(make) = self.factory {
            if info.idr {
                self.history.restore(&mut self.software, true)?;
                if info.sps && info.pps && self.platform.is_none() {
                    self.platform = make(self.limits);
                    if self.platform.is_none() {
                        self.factory = None;
                    }
                }
            }
            if let Some(decoder) = self.platform.as_mut() {
                if self.history.has_room(bytes.len()) {
                    let sample: Arc<[u8]> = bytes.into();
                    let output = match masks {
                        Some(rects) => decoder.decode_regions(
                            sample.clone(),
                            &mut self.pixels,
                            rects.iter().copied().map(Into::into).collect(),
                        ),
                        None => decoder.decode(sample.clone(), &mut self.pixels),
                    };
                    match output {
                        Avc420Output::Picture(w, h) if info.picture => {
                            if let Some(frame) = planar(&self.pixels, w, h, self.limits) {
                                self.history.push(sample, info.sps || info.pps);
                                return Ok(Some(Picture::Platform(frame)));
                            }
                        }
                        Avc420Output::NoPicture if !info.picture => {
                            self.history.push(sample, info.sps || info.pps);
                            return Ok(None);
                        }
                        _ => {}
                    }
                    self.factory = None;
                }
                self.platform = None;
                self.history.restore(&mut self.software, false)?;
            }
        }
        decode_software(&mut self.software, bytes).map(|p| p.map(Picture::Software))
    }
}

fn decode_software<'a>(decoder: &'a mut Decoder, bytes: &[u8]) -> Result<Option<DecodedYUV<'a>>> {
    decoder
        .decode(bytes)
        .map_err(|_| Error::Invalid("H.264 bitstream"))
}

fn planar(pixels: &[u8], width: u16, height: u16, limits: Limits) -> Option<YUVSlices<'_>> {
    validate_canvas(width.into(), height.into(), limits).ok()?;
    if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return None;
    }
    let (w, h) = (usize::from(width), usize::from(height));
    let size = w.checked_mul(h)?;
    if pixels.len() != size.checked_add(size / 2)? {
        return None;
    }
    let (y, uv) = pixels.split_at(size);
    let (u, v) = uv.split_at(size / 4);
    Some(YUVSlices::new((y, u, v), (w, h), (w, w / 2, w / 2)))
}
