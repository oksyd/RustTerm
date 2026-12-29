use openh264::{
    OpenH264API,
    decoder::{Decoder, DecoderConfig, Flush},
    formats::YUVSource,
};

mod backend;
use super::Rect;
use crate::{Error, Limits, Result, wire::Reader};
pub use backend::{Avc420Decoder, Avc420Factory, Avc420Output};
#[cfg(test)]
mod tests;

pub(crate) struct Avc {
    decoder: backend::DecoderPair,
    width: usize,
    height: usize,
    limits: Limits,
    planes: Option<[Vec<u8>; 3]>,
    audit: (u64, u64),
}

struct Stream<'a> {
    regions: Vec<Rect>,
    bytes: &'a [u8],
    shared_blocks: Option<Rect>,
}

enum View {
    Main,
    Auxiliary,
}

impl<'a> Stream<'a> {
    fn parse(data: &'a [u8], width: u16, height: u16, view: View) -> Result<Self> {
        let mut input = Reader::new(data);
        let count = input.u32_le()? as usize;
        if count > input.remaining_len() / 10 {
            return Err(Error::Truncated);
        }
        let mut regions = Vec::with_capacity(count);
        let mut pixel_work = 0u64;
        let mut macroblock_count = 0u64;
        let mut coverage = None;
        // Limit repeated painting to four coded pictures' worth of work.
        // Auxiliary masks can share a macroblock without sharing a single pixel.
        let work_limit = u64::from(width).div_ceil(16) * u64::from(height).div_ceil(16) * 256 * 4;
        for _ in 0..count {
            let rect = Rect::read(&mut input)?.checked(width, height)?;
            if rect.width() == 0 || rect.height() == 0 {
                continue;
            }
            pixel_work += match view {
                View::Main => {
                    let samples = block_bounds(rect, 2);
                    (samples.width() * samples.height()) as u64 * 4
                }
                View::Auxiliary => {
                    let blocks = block_bounds(rect, 16);
                    macroblock_count += (blocks.width() * blocks.height()) as u64;
                    let bounds = coverage.get_or_insert(blocks);
                    bounds.left = bounds.left.min(blocks.left);
                    bounds.top = bounds.top.min(blocks.top);
                    bounds.right = bounds.right.max(blocks.right);
                    bounds.bottom = bounds.bottom.max(blocks.bottom);
                    u64::from(rect.right - rect.left) * u64::from(rect.bottom - rect.top)
                }
            };
            if pixel_work > work_limit {
                return Err(Error::Limit("H.264 region reconstruction"));
            }
            regions.push(rect);
        }
        input.skip(count * 2)?;
        Ok(Self {
            regions,
            bytes: input.remaining(),
            // Track a dense cluster when at least half of its block visits repeat.
            shared_blocks: coverage
                .filter(|bounds| macroblock_count >= 2 * (bounds.width() * bounds.height()) as u64),
        })
    }
}

fn block_bounds(rect: Rect, size: u16) -> Rect {
    Rect {
        left: rect.left / size,
        top: rect.top / size,
        right: rect.right.div_ceil(size),
        bottom: rect.bottom.div_ceil(size),
    }
}

impl Avc {
    #[cfg(test)]
    pub(super) fn new(width: u16, height: u16, limits: Limits) -> Result<Self> {
        Self::with_platform(width, height, limits, None)
    }

    pub(crate) fn with_platform(
        width: u16,
        height: u16,
        limits: Limits,
        factory: Option<Avc420Factory>,
    ) -> Result<Self> {
        Ok(Self {
            decoder: backend::DecoderPair::new(limits, factory)?,
            width: usize::from(width).div_ceil(16) * 16,
            height: usize::from(height).div_ceil(16) * 16,
            limits,
            planes: None,
            audit: (0, 0),
        })
    }

    pub(super) fn take_audit(&mut self) -> (u64, u64) {
        std::mem::take(&mut self.audit)
    }

    // MS-RDPEVOR delivers complete AVC420 pictures without RDPGFX region headers.
    pub(crate) fn video_frame(
        &mut self,
        bytes: &[u8],
        width: u16,
        height: u16,
    ) -> Result<Option<Vec<u8>>> {
        let info = validate_parameter_sets(bytes, self.limits)?;
        let Some(picture) = self.decoder.decode(bytes, info, None)? else {
            return Ok(None);
        };
        let frame = picture.as_yuv();
        let (w, h) = frame.dimensions();
        validate_canvas(w as u64, h as u64, self.limits)?;
        if w < usize::from(width) || h < usize::from(height) {
            return Err(Error::Invalid("video picture dimensions"));
        }
        let mut pixels = vec![255; usize::from(width) * usize::from(height) * 4];
        paint_420(
            frame,
            Rect {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            },
            &mut pixels,
            usize::from(width),
        );
        Ok(Some(pixels))
    }

    pub(super) fn decode(
        &mut self,
        codec: u16,
        data: &[u8],
        pixels: &mut [u8],
        width: u16,
        height: u16,
    ) -> Result<Vec<Rect>> {
        if codec == 11 {
            let stream = Stream::parse(data, width, height, View::Main)?;
            return self.process(stream, 0, pixels, width, false);
        }
        let mut input = Reader::new(data);
        let flags = input.u32_le()?;
        let operation = flags >> 30;
        if operation == 3 {
            return Err(Error::Invalid("AVC444 operation"));
        }
        let length = (flags & 0x3fff_ffff) as usize;
        let first = if operation == 0 {
            input.take(length)?
        } else {
            input.remaining()
        };
        let view = if operation == 2 {
            View::Auxiliary
        } else {
            View::Main
        };
        let first = Stream::parse(first, width, height, view)?;
        let auxiliary = if operation == 0 {
            Some(Stream::parse(
                input.remaining(),
                width,
                height,
                View::Auxiliary,
            )?)
        } else {
            None
        };
        let chroma = if codec == 14 { 2 } else { 3 };
        if self.planes.is_none() {
            self.planes = Some([
                vec![0; self.width * self.height],
                vec![128; self.width * self.height],
                vec![128; self.width * self.height],
            ]);
        }
        // LC=0 contains both views in one update. A covering auxiliary view
        // replaces every main RGB pixel; the main YUV planes are still required.
        let defer_main = auxiliary
            .as_ref()
            .is_some_and(|aux| match aux.regions.as_slice() {
                [cover] => first
                    .regions
                    .iter()
                    .all(|&rect| cover.intersect(rect) == Some(rect)),
                regions => regions == first.regions,
            });
        let mut regions = self.process(
            first,
            if operation == 2 { chroma } else { 1 },
            pixels,
            width,
            defer_main,
        )?;
        if let Some(auxiliary) = auxiliary {
            let updated = self.process(auxiliary, chroma, pixels, width, false)?;
            if defer_main {
                if !updated.is_empty() {
                    return Ok(updated);
                }
                // An H.264 parameter-set-only stream may produce no picture.
                // The retained main view then supplies the color for this PDU.
                let planes = self
                    .planes
                    .as_ref()
                    .ok_or(Error::Invalid("AVC444 reconstruction state"))?;
                for &rect in &regions {
                    paint_reconstructed::<false>(
                        planes,
                        self.width,
                        rect,
                        pixels,
                        usize::from(width),
                    );
                }
            } else {
                regions.extend(updated);
            }
        }
        Ok(regions)
    }

    fn process(
        &mut self,
        stream: Stream<'_>,
        operation: u8,
        pixels: &mut [u8],
        width: u16,
        defer_main: bool,
    ) -> Result<Vec<Rect>> {
        let info = validate_parameter_sets(stream.bytes, self.limits)?;
        self.audit.0 = self.audit.0.saturating_add(1);
        // AVC444 combines samples outside the pixel masks, including auxiliary
        // macroblocks. Only standalone AVC420 can restrict decoded readback.
        let masks = (operation == 0).then_some(stream.regions.as_slice());
        let Some(picture) = self.decoder.decode(stream.bytes, info, masks)? else {
            self.audit.1 = self.audit.1.saturating_add(1);
            return Ok(Vec::new());
        };
        let frame = picture.as_yuv();
        let (decoded_width, decoded_height) = frame.dimensions();
        validate_canvas(decoded_width as u64, decoded_height as u64, self.limits)?;
        for rect in &stream.regions {
            if usize::from(rect.right) > decoded_width || usize::from(rect.bottom) > decoded_height
            {
                return Err(Error::Invalid("H.264 region bounds"));
            }
        }
        let stride = usize::from(width);
        let mut seen = stream
            .shared_blocks
            .map(|bounds| (bounds, vec![false; bounds.width() * bounds.height()]));
        for &rect in &stream.regions {
            if operation != 0 {
                let planes = self
                    .planes
                    .as_mut()
                    .ok_or(Error::Invalid("AVC444 reconstruction state"))?;
                if let Some((bounds, seen)) = &mut seen {
                    visit_new_macroblocks(seen, *bounds, rect, |span| {
                        combine(planes, self.width, frame, span, operation)
                    })?;
                } else {
                    combine(planes, self.width, frame, rect, operation)?;
                }
                if operation >= 2 {
                    paint_reconstructed::<true>(planes, self.width, rect, pixels, stride);
                    continue;
                }
            }
            // MS-RDPEGFX 3.3.8.3.2/.3 use AVC420 conversion for the main view.
            if !defer_main {
                paint_420(frame, rect, pixels, stride);
            }
        }
        Ok(stream.regions)
    }
}

// Several disjoint pixel masks can cover the same auxiliary macroblocks. Unpack
// each block once from this picture, then paint only the original pixel masks.
fn visit_new_macroblocks(
    seen: &mut [bool],
    bounds: Rect,
    rect: Rect,
    mut visit: impl FnMut(Rect) -> Result<()>,
) -> Result<()> {
    let blocks = block_bounds(rect, 16);
    for y in blocks.top..blocks.bottom {
        let row = usize::from(y - bounds.top) * bounds.width();
        let start = row + usize::from(blocks.left - bounds.left);
        let mut x = usize::from(blocks.left);
        for run in seen[start..start + blocks.width()].chunk_by_mut(|a, b| a == b) {
            let end = x + run.len();
            if !run[0] {
                run.fill(true);
                visit(Rect {
                    left: (x * 16) as u16,
                    top: y * 16,
                    right: (end * 16).min(usize::from(rect.right)) as u16,
                    bottom: ((usize::from(y) + 1) * 16).min(usize::from(rect.bottom)) as u16,
                })?;
            }
            x = end;
        }
    }
    Ok(())
}

fn combine(
    planes: &mut [Vec<u8>; 3],
    stride: usize,
    frame: &(impl YUVSource + ?Sized),
    rect: Rect,
    operation: u8,
) -> Result<()> {
    let (width, height) = frame.dimensions();
    if width % 16 != 0 || height % 16 != 0 {
        return Err(Error::Invalid("AVC444 macroblock alignment"));
    }
    if operation == 1 {
        copy_main_view(planes, stride, frame, rect);
        return Ok(());
    }
    let (ys, us, vs) = frame.strides();
    let (luma, u, v) = (frame.y(), frame.u(), frame.v());
    let blocks = block_bounds(rect, 16);
    let left = usize::from(blocks.left) * 16;
    let top = usize::from(blocks.top) * 16;
    let right = usize::from(blocks.right) * 16;
    let bottom = usize::from(blocks.bottom) * 16;
    #[cfg(test)]
    tests::AUXILIARY_MACROBLOCKS.update(|count| count + (right - left) * (bottom - top) / 256);
    for y in top..bottom {
        if operation == 2 && y % 2 == 1 {
            // AVC444 v1 packs full U and V rows in successive eight-line bands.
            let row = (y / 16) * 16 + (y % 16) / 2;
            let target = y * stride + left..y * stride + right;
            planes[1][target.clone()].copy_from_slice(&luma[row * ys + left..row * ys + right]);
            planes[2][target].copy_from_slice(&luma[(row + 8) * ys + left..(row + 8) * ys + right]);
            continue;
        }
        for x in left..right {
            let index = y * stride + x;
            if operation == 2 {
                if x % 2 == 1 {
                    planes[1][index] = u[(y / 2) * us + x / 2];
                    planes[2][index] = v[(y / 2) * vs + x / 2];
                }
            } else if x % 2 == 1 {
                planes[1][index] = luma[y * ys + x / 2];
                planes[2][index] = luma[y * ys + width / 2 + x / 2];
            } else if y % 2 == 1 {
                let (plane, step) = if x % 4 == 0 { (u, us) } else { (v, vs) };
                planes[1][index] = plane[(y / 2) * step + x / 4];
                planes[2][index] = plane[(y / 2) * step + width / 4 + x / 4];
            }
        }
    }
    Ok(())
}

fn paint_reconstructed<const REVERSE_CHROMA: bool>(
    planes: &[Vec<u8>; 3],
    stride: usize,
    rect: Rect,
    pixels: &mut [u8],
    width: usize,
) {
    for y in usize::from(rect.top)..usize::from(rect.bottom) {
        for x in usize::from(rect.left)..usize::from(rect.right) {
            let offset = y * stride + x;
            let chroma = |plane: &[u8]| {
                if !REVERSE_CHROMA {
                    // A main view alone uses one retained sample per 2x2 block.
                    return plane[(y & !1) * stride + (x & !1)];
                }
                let sample = plane[offset];
                if x % 2 == 0 && y % 2 == 0 {
                    let reversed = 4 * i32::from(sample)
                        - i32::from(plane[offset + 1])
                        - i32::from(plane[offset + stride])
                        - i32::from(plane[offset + stride + 1]);
                    // MS-RDPEGFX 3.3.8.3.2/.3 apply the cutoff independently to U and V.
                    if (reversed - i32::from(sample)).abs() > 30 {
                        return reversed.clamp(0, 255) as u8;
                    }
                }
                sample
            };
            let destination = (y * width + x) * 4;
            pixels[destination..destination + 3].copy_from_slice(&to_bgr(
                planes[0][offset],
                chroma_offsets(chroma(&planes[1]), chroma(&planes[2])),
            ));
        }
    }
}

fn copy_main_view(
    planes: &mut [Vec<u8>; 3],
    stride: usize,
    frame: &(impl YUVSource + ?Sized),
    rect: Rect,
) {
    let [luma, u, v] = planes;
    let (ys, us, vs) = frame.strides();
    let source = frame.y();
    let left = usize::from(rect.left);
    let top = usize::from(rect.top);
    let bottom = usize::from(rect.bottom);
    for y in top..bottom {
        let from = y * ys + left;
        let to = y * stride + left;
        luma[to..to + rect.width()].copy_from_slice(&source[from..from + rect.width()]);
    }

    // MS-RDPEGFX 3.3.8.3.2/.3: the main view supplies the even row/even
    // column sample. The auxiliary view supplies the other three positions.
    let columns = left / 2..usize::from(rect.right).div_ceil(2);
    for (target, source, source_stride) in [(u, frame.u(), us), (v, frame.v(), vs)] {
        for y in top / 2..bottom.div_ceil(2) {
            let from = y * source_stride + columns.start;
            let samples = &source[from..from + columns.len()];
            let start = 2 * y * stride + 2 * columns.start;
            let row = &mut target[start..start + 2 * samples.len()];
            for (pixel, &sample) in row.iter_mut().step_by(2).zip(samples) {
                *pixel = sample;
            }
        }
    }
}

fn paint_420(frame: &(impl YUVSource + ?Sized), rect: Rect, pixels: &mut [u8], stride: usize) {
    let (ys, us, vs) = frame.strides();
    let (luma, u, v) = (frame.y(), frame.u(), frame.v());
    let (left, right) = (usize::from(rect.left), usize::from(rect.right));
    let (top, bottom) = (usize::from(rect.top), usize::from(rect.bottom));
    let samples = left / 2..right.div_ceil(2);
    let uniform = |samples: &[u8]| {
        let (&first, rest) = samples.split_first()?;
        rest.iter().all(|&value| value == first).then_some(first)
    };
    // A 4:2:0 sample supplies one 2x2 block. At odd rectangle edges only
    // the pixels covered by the region mask belong to this update.
    for cy in top / 2..bottom.div_ceil(2) {
        let rows = top.max(2 * cy)..bottom.min(2 * cy + 2);
        // Constant chroma across a scanline still allows independent luma
        // for every pixel, for example the text and background of a window.
        if let Some(u) = uniform(&u[cy * us + samples.start..cy * us + samples.end])
            && let Some(v) = uniform(&v[cy * vs + samples.start..cy * vs + samples.end])
        {
            let chroma = chroma_offsets(u, v);
            for y in rows {
                let destination = &mut pixels[(y * stride + left) * 4..(y * stride + right) * 4];
                let source = &luma[y * ys + left..y * ys + right];
                for (pixel, &value) in destination.as_chunks_mut::<4>().0.iter_mut().zip(source) {
                    pixel[..3].copy_from_slice(&to_bgr(value, chroma));
                }
            }
            continue;
        }
        for cx in samples.clone() {
            let chroma = chroma_offsets(u[cy * us + cx], v[cy * vs + cx]);
            let columns = left.max(2 * cx)..right.min(2 * cx + 2);
            for y in rows.clone() {
                for x in columns.clone() {
                    let offset = (y * stride + x) * 4;
                    // MS-RDPEGFX 3.3.5.1: color bitmaps update RGB independently of alpha.
                    pixels[offset..offset + 3].copy_from_slice(&to_bgr(luma[y * ys + x], chroma));
                }
            }
        }
    }
}

fn chroma_offsets(u: u8, v: u8) -> [i32; 3] {
    #[cfg(test)]
    tests::CHROMA_CONVERSIONS.update(|count| count + 1);
    // MS-RDPEGFX 3.3.8.3.1 specifies full-range BT.709, not video-range BT.601.
    let u = i32::from(u) - 128;
    let v = i32::from(v) - 128;
    [121609 * u, -12277 * u - 30679 * v, 103206 * v].map(|offset| (offset + 32768) >> 16)
}

fn to_bgr(y: u8, chroma: [i32; 3]) -> [u8; 3] {
    chroma.map(|offset| (i32::from(y) + offset).clamp(0, 255) as u8)
}

// Validate only SPS allocation parameters before handing the stream to the
// maintained codec. Entropy decoding, references and reconstruction remain there.
fn validate_parameter_sets(data: &[u8], limits: Limits) -> Result<backend::Sample> {
    let mut sample = backend::Sample::default();
    let mut found = false;
    for nal in openh264::nal_units(data) {
        found = true;
        let header = nal
            .iter()
            .position(|byte| *byte != 0)
            .ok_or(Error::Truncated)?
            + 1;
        let kind = *nal.get(header).ok_or(Error::Truncated)? & 0x1f;
        sample.observe(kind);
        if kind != 7 {
            continue;
        }
        let mut rbsp = Vec::with_capacity(nal.len());
        let mut zeros = 0;
        for &byte in &nal[header + 1..] {
            if zeros >= 2 && byte == 3 {
                zeros = 0;
                continue;
            }
            rbsp.push(byte);
            zeros = if byte == 0 { zeros + 1 } else { 0 };
        }
        let mut bits = Bits {
            data: &rbsp,
            position: 0,
        };
        let profile = bits.read(8)?;
        bits.read(16)?;
        bits.ue()?;
        if matches!(
            profile,
            100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
        ) {
            if bits.ue()? != 1 || bits.ue()? != 0 || bits.ue()? != 0 {
                return Err(Error::Unsupported("H.264 pixel format"));
            }
            bits.read(1)?;
            if bits.read(1)? != 0 {
                for index in 0..8 {
                    if bits.read(1)? != 0 {
                        let mut last = 8i32;
                        let mut next = 8i32;
                        for _ in 0..if index < 6 { 16 } else { 64 } {
                            if next != 0 {
                                next = ((i64::from(last) + i64::from(bits.se()?)).rem_euclid(256))
                                    as i32;
                            }
                            if next != 0 {
                                last = next;
                            }
                        }
                    }
                }
            }
        }
        bits.ue()?;
        match bits.ue()? {
            0 => {
                bits.ue()?;
            }
            1 => {
                bits.read(1)?;
                bits.se()?;
                bits.se()?;
                let count = bits.ue()?;
                if count > 255 {
                    return Err(Error::Limit("H.264 picture order cycle"));
                }
                for _ in 0..count {
                    bits.se()?;
                }
            }
            2 => {}
            _ => return Err(Error::Invalid("H.264 picture order type")),
        }
        if bits.ue()? > 16 {
            return Err(Error::Limit("H.264 reference pictures"));
        }
        bits.read(1)?;
        let columns = bits
            .ue()?
            .checked_add(1)
            .ok_or(Error::Limit("H.264 width"))?;
        let rows = bits
            .ue()?
            .checked_add(1)
            .ok_or(Error::Limit("H.264 height"))?;
        let frame = bits.read(1)?;
        validate_canvas(
            u64::from(columns) * 16,
            u64::from(rows) * 16 * u64::from(2 - frame),
            limits,
        )?;
    }
    if !found {
        return Err(Error::Invalid("H.264 Annex B stream"));
    }
    Ok(sample)
}

fn validate_canvas(width: u64, height: u64, limits: Limits) -> Result<()> {
    // Encoders can use a larger aligned canvas than the destination surface.
    // Only metadata regions are reconstructed into the surface-sized planes.
    if width == 0
        || height == 0
        || width > u64::from(limits.max_width)
        || height > u64::from(limits.max_height)
    {
        return Err(Error::Limit("H.264 picture dimensions"));
    }
    if width * height * 4 > limits.max_bitmap_bytes as u64 {
        return Err(Error::Limit("H.264 picture allocation"));
    }
    Ok(())
}

struct Bits<'a> {
    data: &'a [u8],
    position: usize,
}
impl Bits<'_> {
    fn read(&mut self, count: usize) -> Result<u32> {
        if count > 32 || self.position + count > self.data.len() * 8 {
            return Err(Error::Truncated);
        }
        let mut result = 0;
        for _ in 0..count {
            result = (result << 1)
                | u32::from((self.data[self.position / 8] >> (7 - self.position % 8)) & 1);
            self.position += 1;
        }
        Ok(result)
    }
    fn ue(&mut self) -> Result<u32> {
        let mut zeros = 0;
        while self.read(1)? == 0 {
            zeros += 1;
            if zeros > 31 {
                return Err(Error::Limit("H.264 Golomb value"));
            }
        }
        Ok(((1u32 << zeros) - 1) + self.read(zeros)?)
    }
    fn se(&mut self) -> Result<i32> {
        let value = self.ue()?;
        let magnitude =
            i32::try_from(value.div_ceil(2)).map_err(|_| Error::Limit("H.264 signed value"))?;
        Ok(if value & 1 == 0 {
            -magnitude
        } else {
            magnitude
        })
    }
}
