//! Graphics Pipeline Extension, MS-RDPEGFX. The channel owns no OS resources.

mod alpha;
pub(crate) mod avc;
mod clear;
mod codecs;
mod progressive;
mod rfx;
mod scale;
#[cfg(test)]
mod tests;
mod wavelet;
mod windows;

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use crate::{
    Error, Limits, Result,
    graphics::{Damage, DamageRegions, Graphics},
    wire::Reader,
    zgfx,
};

const VERSION_81: u32 = 0x0008_0105;
// MS-RDPEGFX 2.2.3.6: AVC_THINCLIENT requests a YUV444 preference.
// Accept the server's choice of chroma mode when AVC is enabled.
const VERSION_105: u32 = 0x000a_0502;
const VERSION_107: u32 = 0x000a_0701;
const SCALEDMAP_DISABLE: u32 = 0x80;
const AVC_DISABLED: u32 = 0x20;
const CAPABILITIES: [(u32, u32); 9] = [
    (VERSION_107, 2),
    (0x000a_0600, 2),
    (VERSION_105, 2),
    (0x000a_0400, 2),
    (0x000a_0301, 0),
    (0x000a_0200, 2),
    (0x000a_0002, 2),
    (VERSION_81, 0x12),
    (0x0008_0004, 2),
];
const MAX_SURFACES: usize = 64;
const SMALL_CACHE_FLAG: u32 = 0x02;
const VERSION_103: u32 = 0x000a_0301;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BitmapCacheSize {
    Small,
    Standard,
}

impl BitmapCacheSize {
    fn limits(self) -> (u16, usize) {
        // MS-RDPEGFX 3.3.1.4: one-based slots and total bytes of live entries.
        match self {
            Self::Small => (4_096, 16 * 1024 * 1024),
            Self::Standard => (25_600, 100 * 1024 * 1024),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rect {
    pub left: u16,
    pub top: u16,
    pub right: u16,
    pub bottom: u16,
}

impl Rect {
    fn read(reader: &mut Reader<'_>) -> Result<Self> {
        let rect = Self {
            left: reader.u16_le()?,
            top: reader.u16_le()?,
            right: reader.u16_le()?,
            bottom: reader.u16_le()?,
        };
        if rect.left > rect.right || rect.top > rect.bottom {
            return Err(Error::Invalid("graphics rectangle"));
        }
        Ok(rect)
    }
    pub(crate) fn width(self) -> usize {
        usize::from(self.right - self.left)
    }
    pub(crate) fn height(self) -> usize {
        usize::from(self.bottom - self.top)
    }
    fn row_band(self, rows: &std::ops::Range<u16>) -> Self {
        Self {
            top: self.top + rows.start,
            bottom: self.top + rows.end,
            ..self
        }
    }
    fn full_width_bytes(self, surface_width: u16) -> Option<std::ops::Range<usize>> {
        (self.left == 0 && self.right == surface_width).then(|| {
            let stride = usize::from(surface_width) * 4;
            usize::from(self.top) * stride..usize::from(self.bottom) * stride
        })
    }
    fn checked(self, width: u16, height: u16) -> Result<Self> {
        if self.right > width || self.bottom > height {
            return Err(Error::Invalid("graphics rectangle bounds"));
        }
        Ok(self)
    }
    pub(crate) fn intersect(self, other: Self) -> Option<Self> {
        let result = Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        };
        (result.left < result.right && result.top < result.bottom).then_some(result)
    }
}

impl From<Rect> for Damage {
    fn from(rect: Rect) -> Self {
        Self {
            x: rect.left,
            y: rect.top,
            width: rect.right - rect.left,
            height: rect.bottom - rect.top,
        }
    }
}

impl From<Damage> for Rect {
    fn from(region: Damage) -> Self {
        Self {
            left: region.x,
            top: region.y,
            right: region.x + region.width,
            bottom: region.y + region.height,
        }
    }
}

struct Surface {
    alpha: bool,
    width: u16,
    height: u16,
    pixels: Vec<u8>,
    mapping: Option<OutputMapping>,
    damage: DamageRegions,
    codecs: codecs::Codecs,
}

pub(crate) struct OutputMapping {
    pub(crate) origin: (usize, usize),
    pub(crate) target: (u16, u16),
    pub(crate) scale: Option<scale::Scale>,
    pending: bool,
    window: Option<windows::Window>,
}

impl Surface {
    fn dirty(&mut self, rect: Rect) {
        self.damage.add(rect.into());
    }
    // An update with unchanged desktop RGB can still restore a covered mapping at END.
    fn refresh_mapping(&mut self) {
        if let Some(mapping) = &mut self.mapping {
            mapping.pending = true;
        }
    }
    fn fill(&mut self, rect: Rect, pixel: [u8; 4]) {
        if rect.width() == 0 || rect.height() == 0 {
            return;
        }
        let Some(rows) = self.changed_rows_by(rect, |_, row| {
            row.as_chunks::<4>().0.iter().any(|p| *p != pixel)
        }) else {
            self.refresh_mapping();
            return;
        };
        let rect = rect.row_band(&rows);
        let fill_span = |bytes: &mut [u8]| {
            #[cfg(test)]
            tests::FILL_SPANS.update(|count| count + 1);
            bytes.as_chunks_mut::<4>().0.fill(pixel);
        };
        if let Some(band) = rect.full_width_bytes(self.width) {
            fill_span(&mut self.pixels[band]);
        } else {
            self.rows_mut(rect).for_each(fill_span);
        }
        self.dirty(rect);
    }
    fn copy_to(&self, rect: Rect, pixels: &mut Vec<u8>) {
        let bytes = rect.width() * rect.height() * 4;
        #[cfg(test)]
        tests::SNAPSHOT_BYTES.update(|count| count + bytes);
        // Keep retained storage within the live bitmap cache budget when a slot shrinks.
        if pixels.len() != bytes {
            *pixels = Vec::with_capacity(bytes);
        }
        pixels.clear();
        if let Some(band) = rect.full_width_bytes(self.width) {
            pixels.extend_from_slice(&self.pixels[band]);
            return;
        }
        let stride = usize::from(self.width) * 4;
        for y in rect.top..rect.bottom {
            let start = usize::from(y) * stride + usize::from(rect.left) * 4;
            pixels.extend_from_slice(&self.pixels[start..start + rect.width() * 4]);
        }
    }
    fn copy_within(&mut self, source: Rect, destination: Rect) {
        let stride = usize::from(self.width) * 4;
        let row_bytes = source.width() * 4;
        let source_start = usize::from(source.top) * stride + usize::from(source.left) * 4;
        let destination_start =
            usize::from(destination.top) * stride + usize::from(destination.left) * 4;
        let mut copy = |row: usize, bytes: usize| {
            #[cfg(test)]
            tests::COPY_SPANS.set(tests::COPY_SPANS.get() + 1);
            let start = source_start + row * stride;
            self.pixels
                .copy_within(start..start + bytes, destination_start + row * stride);
        };
        let rows = 0..source.height();
        // SRCCOPY must read the original pixels, including when both rectangles overlap.
        if row_bytes == stride {
            copy(0, rows.len() * stride);
        } else if destination.top > source.top {
            rows.rev().for_each(|row| copy(row, row_bytes));
        } else {
            rows.for_each(|row| copy(row, row_bytes));
        }
        self.dirty(destination);
    }
    fn read_destination(&self, reader: &mut Reader<'_>, width: u16, height: u16) -> Result<Rect> {
        let left = reader.u16_le()?;
        let top = reader.u16_le()?;
        Rect {
            left,
            top,
            right: left
                .checked_add(width)
                .ok_or(Error::Invalid("graphics copy rectangle"))?,
            bottom: top
                .checked_add(height)
                .ok_or(Error::Invalid("graphics copy rectangle"))?,
        }
        .checked(self.width, self.height)
    }
    fn rows_mut(&mut self, rect: Rect) -> impl Iterator<Item = &mut [u8]> {
        let left = usize::from(rect.left) * 4;
        let right = usize::from(rect.right) * 4;
        self.pixels
            .chunks_exact_mut(usize::from(self.width) * 4)
            .skip(usize::from(rect.top))
            .take(rect.height())
            .map(move |row| &mut row[left..right])
    }
    fn pixels_from(&self, rect: Rect) -> &[u8] {
        if rect.height() == 0 {
            return &[];
        }
        let start = usize::from(rect.top) * usize::from(self.width) + usize::from(rect.left);
        &self.pixels[start * 4..]
    }
    fn changed_rows(
        &self,
        rect: Rect,
        pixels: &[u8],
        stride: usize,
        differs: impl Fn(&[u8], &[u8]) -> bool,
    ) -> Option<std::ops::Range<u16>> {
        self.changed_rows_by(rect, |y, destination| {
            let source = y * stride * 4;
            differs(destination, &pixels[source..source + destination.len()])
        })
    }
    fn changed_rows_by(
        &self,
        rect: Rect,
        differs: impl Fn(usize, &[u8]) -> bool,
    ) -> Option<std::ops::Range<u16>> {
        // Preserve the contiguous write path between the first and last changed rows.
        let width = rect.width() * 4;
        let destination = self.pixels_from(rect);
        let surface_stride = usize::from(self.width) * 4;
        let differs = |&row: &u16| {
            let y = usize::from(row);
            let target = y * surface_stride;
            differs(y, &destination[target..target + width])
        };
        let mut rows = 0..rect.bottom - rect.top;
        let first = rows.find(differs)?;
        Some(first..rows.rfind(differs).unwrap_or(first) + 1)
    }
    fn put(&mut self, rect: Rect, pixels: &[u8], stride: usize) {
        self.put_changed(rect, pixels, stride, <[u8]>::ne, <[u8]>::copy_from_slice);
    }
    fn put_changed(
        &mut self,
        rect: Rect,
        pixels: &[u8],
        stride: usize,
        differs: impl Fn(&[u8], &[u8]) -> bool,
        copy: impl Fn(&mut [u8], &[u8]),
    ) {
        if rect.width() == 0 || rect.height() == 0 {
            return;
        }
        let Some(rows) = self.changed_rows(rect, pixels, stride, differs) else {
            self.refresh_mapping();
            return;
        };
        self.put_with(
            rect.row_band(&rows),
            &pixels[usize::from(rows.start) * stride * 4..],
            stride,
            copy,
        );
    }
    fn put_with(
        &mut self,
        rect: Rect,
        pixels: &[u8],
        stride: usize,
        copy_pixels: impl Fn(&mut [u8], &[u8]),
    ) {
        if stride == usize::from(self.width)
            && let Some(band) = rect.full_width_bytes(self.width)
        {
            let target = &mut self.pixels[band];
            copy_pixels(target, &pixels[..target.len()]);
        } else {
            for (y, row) in self.rows_mut(rect).enumerate() {
                let start = y * stride * 4;
                copy_pixels(row, &pixels[start..start + row.len()]);
            }
        }
        self.dirty(rect);
    }

    fn put_points(
        &mut self,
        reader: &mut Reader<'_>,
        count: u16,
        size: (u16, u16),
        pixels: &[u8],
        stride: usize,
    ) -> Result<()> {
        for _ in 0..count {
            let target = self.read_destination(reader, size.0, size.1)?;
            self.put(target, pixels, stride);
        }
        Ok(())
    }
}

mod cache;
use crate::CachedBitmap;

pub(crate) enum FrameEvent {
    MonitorLayout(Vec<[i32; 4]>),
    Begin(u32),
    End { id: u32, total: u32, queued: u32 },
    Reset { width: u16, height: u16 },
}

/// Local wall-clock timing for complete Graphics Pipeline frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GraphicsFrameTiming {
    /// Number of frames in this sample.
    pub frames: u64,
    /// Total time from processing START to composing the output at END.
    pub span: Duration,
    /// Longest START-to-END span in this sample.
    pub max_span: Duration,
    /// Time spent processing WIRE_TO_SURFACE commands within these frames.
    pub wire_to_surface: Duration,
    /// Largest total WIRE_TO_SURFACE processing time within a single frame.
    pub max_wire_to_surface: Duration,
    /// WIRE_TO_SURFACE processing time by codec: Progressive, Clear, Raw and all others.
    pub codec_time: [Duration; 4],
    /// Time in the final Progressive tile rasterization pass.
    pub raster_time: Duration,
    /// Number of visible Progressive tiles actually rasterized.
    pub raster_tiles: u64,
    /// Progressive bitmaps rasterizing zero, one, two to seven, or eight and more tiles.
    pub raster_batches: [u64; 4],
}

impl GraphicsFrameTiming {
    fn record(&mut self, span: Duration, frame: Self) {
        let wire_to_surface = frame.codec_time.iter().sum();
        self.frames += 1;
        self.span += span;
        self.max_span = self.max_span.max(span);
        self.wire_to_surface += wire_to_surface;
        self.max_wire_to_surface = self.max_wire_to_surface.max(wire_to_surface);
        for (total, elapsed) in self.codec_time.iter_mut().zip(frame.codec_time) {
            *total += elapsed;
        }
        self.raster_time += frame.raster_time;
        self.raster_tiles += frame.raster_tiles;
        for (total, count) in self.raster_batches.iter_mut().zip(frame.raster_batches) {
            *total += count;
        }
    }
}

pub(crate) struct Gfx {
    pub(super) avc_decoder: Option<crate::Avc420Factory>,
    limits: Limits,
    allow_avc: bool,
    version: Option<u32>,
    confirmed_flags: u32,
    reset: bool,
    surfaces: BTreeMap<u16, Surface>,
    cache: BTreeMap<u16, CachedBitmap>,
    cache_bytes: usize,
    pending_import: Vec<CachedBitmap>,
    surface_bytes: usize,
    cache_size: BitmapCacheSize,
    zgfx: zgfx::Decoder,
    progressive: progressive::Decoder,
    clear: clear::Decoder,
    rfx: rfx::Decoder,
    decoded_frames: u32,
    pub(crate) report_qoe: bool,
    pub(crate) remote_app: bool,
    clock_origin: Option<Instant>,
    last_qoe: Option<(u32, [u8; 12])>,
    open_timing: Option<(Instant, GraphicsFrameTiming)>,
    frame_timing: GraphicsFrameTiming,
    codec: Option<crate::GraphicsCodec>,
    retired_avc_audit: (u64, u64),
}

impl Gfx {
    #[cfg(feature = "parallel")]
    pub(crate) fn set_thread_pool(&mut self, pool: std::sync::Arc<rayon_core::ThreadPool>) {
        self.progressive.set_raster_pool(pool);
    }

    pub(crate) fn new(limits: Limits, allow_avc: bool, cache_size: BitmapCacheSize) -> Self {
        Self {
            limits,
            allow_avc,
            avc_decoder: None,
            version: None,
            confirmed_flags: 0,
            reset: false,
            surfaces: BTreeMap::new(),
            cache: BTreeMap::new(),
            cache_bytes: 0,
            pending_import: Vec::new(),
            surface_bytes: 0,
            cache_size,
            zgfx: zgfx::Decoder::new(),
            progressive: progressive::Decoder::new(limits.max_bitmap_bytes),
            clear: clear::Decoder::new(),
            rfx: rfx::Decoder::new(),
            decoded_frames: 0,
            report_qoe: false,
            remote_app: false,
            clock_origin: None,
            last_qoe: None,
            open_timing: None,
            frame_timing: GraphicsFrameTiming::default(),
            codec: None,
            retired_avc_audit: (0, 0),
        }
    }
    pub(crate) fn take_frame_timing(&mut self) -> Option<GraphicsFrameTiming> {
        (self.frame_timing.frames != 0).then(|| std::mem::take(&mut self.frame_timing))
    }
    pub(crate) fn take_avc_audit(&mut self) -> (u64, u64) {
        let mut counts = std::mem::take(&mut self.retired_avc_audit);
        for surface in self.surfaces.values_mut() {
            let (decoded, empty) = surface.codecs.take_avc_audit();
            counts.0 = counts.0.saturating_add(decoded);
            counts.1 = counts.1.saturating_add(empty);
        }
        counts
    }
    pub(crate) fn codec(&self) -> Option<crate::GraphicsCodec> {
        self.codec
    }
    fn offered_capabilities(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        CAPABILITIES.into_iter().map(|(version, flags)| {
            // MS-RDPEGFX 2.2.3.2 pairs AVC420_ENABLED with SMALL_CACHE in 8.1.
            let avc81 = version == VERSION_81 && self.allow_avc;
            let flags = if self.cache_size == BitmapCacheSize::Standard && !avc81 {
                flags & !SMALL_CACHE_FLAG
            } else {
                flags
            };
            let flags = if self.allow_avc {
                flags
            } else if version >= 0x000a_0002 {
                flags | AVC_DISABLED
            } else {
                flags & !0x10 // AVC420_ENABLED in RDP 8.1
            };
            (version, flags)
        })
    }
    pub(crate) fn capabilities(&self) -> Vec<u8> {
        let mut body = (CAPABILITIES.len() as u16).to_le_bytes().to_vec();
        for (version, flags) in self.offered_capabilities() {
            for field in [version, 4, flags] {
                body.extend_from_slice(&field.to_le_bytes());
            }
        }
        pdu(0x12, &body)
    }
    pub(crate) fn deactivate(&mut self) {
        // Share reactivation does not close a dynamic channel. Its surfaces,
        // caches and decoder references remain valid until their own release.
        self.progressive.end_frame();
        self.open_timing = None;
    }
    // MS-RDPEGFX 2.2.2.21 and 3.3.5.21. Only the latest decoded
    // frame is eligible, even when a receipt commits several frames.
    pub(crate) fn qoe(&self, id: u32, total: u32) -> Option<Vec<u8>> {
        let (last, body) = self.last_qoe?;
        (id == last && total == self.decoded_frames).then(|| pdu(0x16, &body))
    }

    fn timing_receipt(&mut self, id: u32, start: Instant, end: Instant, composed: Instant) {
        let origin = *self.clock_origin.get_or_insert(start);
        let stamp = start.saturating_duration_since(origin).as_millis() as u32;
        let elapsed = |a: Instant, b: Instant| {
            let span = b.saturating_duration_since(a);
            if span > Duration::from_secs(65) {
                0
            } else {
                span.as_millis() as u16
            }
        };
        let mut body = [0; 12];
        body[..4].copy_from_slice(&id.to_le_bytes());
        body[4..8].copy_from_slice(&stamp.to_le_bytes());
        body[8..10].copy_from_slice(&elapsed(start, end).to_le_bytes());
        body[10..].copy_from_slice(&elapsed(end, composed).to_le_bytes());
        self.last_qoe = Some((id, body));
    }

    pub(crate) fn acknowledge(id: u32, total: u32, queued: u32) -> Vec<u8> {
        let mut body = Vec::with_capacity(12);
        for field in [queued, id, total] {
            body.extend_from_slice(&field.to_le_bytes());
        }
        pdu(0x0d, &body)
    }
    pub(crate) fn receive(
        &mut self,
        data: &[u8],
        graphics: &mut Graphics,
        on_frame: impl FnMut(FrameEvent, &mut Graphics) -> Result<()>,
    ) -> Result<bool> {
        self.receive_with_clock(data, graphics, on_frame, Instant::now)
    }

    fn receive_with_clock(
        &mut self,
        data: &[u8],
        graphics: &mut Graphics,
        mut on_frame: impl FnMut(FrameEvent, &mut Graphics) -> Result<()>,
        mut now: impl FnMut() -> Instant,
    ) -> Result<bool> {
        if data.len() > self.limits.max_channel_message {
            return Err(Error::Limit("graphics channel message"));
        }
        let decoded = self.zgfx.decode(data, self.limits.max_bitmap_bytes)?;
        let mut reader = Reader::new(&decoded);
        let mut output_changed = false;
        while !reader.is_empty() {
            let kind = reader.u16_le()?;
            let flags = reader.u16_le()?;
            let length = reader.u32_le()? as usize;
            if length < 8 || length > self.limits.max_bitmap_bytes {
                return Err(Error::Invalid("graphics PDU header"));
            }
            let mut body = Reader::new(reader.take(length - 8)?);
            // MS-RDPEGFX 3.1.5.1: determine whether the command is expected
            // before interpreting its flags. Keep the boundary for the next PDU.
            let expected = match kind {
                0x13 => self.version.is_none(),
                0x0e => self.version.is_some(),
                0x11 => self.version.is_some() && !self.pending_import.is_empty(),
                1..=12 | 0x0f | 0x15 | 0x17 | 0x18 => self.reset,
                _ => false,
            };
            if !expected {
                continue;
            }
            if flags != 0 {
                return Err(Error::Invalid("graphics PDU header"));
            }
            let wire_started = (matches!(kind, 1 | 2) && self.open_timing.is_some()).then(&mut now);
            match kind {
                0x13 => {
                    let version = body.u32_le()?;
                    let length = body.u32_le()? as usize;
                    let caps = body.take(length)?;
                    body.finish()?;
                    // Unknown capability sets are ignored, not interpreted as
                    // a supported version (MS-RDPEGFX 3.3.5.19).
                    let offered = self
                        .offered_capabilities()
                        .find(|(value, _)| *value == version);
                    let Some((_, offered)) = offered else {
                        if version == 0x000a_0100 {
                            return Err(Error::Invalid("unoffered graphics capability version"));
                        }
                        continue;
                    };
                    if length != 4 {
                        return Err(Error::Invalid("graphics capabilities size"));
                    }
                    let flags = Reader::new(caps).u32_le()?;
                    // The client AVC_DISABLED restriction must survive confirmation.
                    // The server can constrain its own cache use. Version 10.3
                    // fixes the cache at 16 MiB and has no small-cache flag.
                    let supported = match version {
                        VERSION_103 => offered | AVC_DISABLED,
                        VERSION_107 => {
                            offered | SMALL_CACHE_FLAG | AVC_DISABLED | SCALEDMAP_DISABLE
                        }
                        0x000a_0002.. => offered | SMALL_CACHE_FLAG | AVC_DISABLED,
                        _ => offered | SMALL_CACHE_FLAG,
                    };
                    if flags & !supported != 0
                        || flags & (offered & AVC_DISABLED) != offered & AVC_DISABLED
                    {
                        return Err(Error::Invalid("unoffered graphics capabilities"));
                    }
                    self.version = Some(version);
                    self.confirmed_flags = flags;
                    self.cache_size = if flags & SMALL_CACHE_FLAG != 0 || version == VERSION_103 {
                        BitmapCacheSize::Small
                    } else {
                        BitmapCacheSize::Standard
                    };
                }
                0x0e => {
                    if length != 340 {
                        return Err(Error::Invalid("graphics reset length"));
                    }
                    let width = u16::try_from(body.u32_le()?)
                        .map_err(|_| Error::Limit("graphics desktop width"))?;
                    let height = u16::try_from(body.u32_le()?)
                        .map_err(|_| Error::Limit("graphics desktop height"))?;
                    self.limits.frame_bytes(width, height)?;
                    let monitors = body.u32_le()?;
                    let layout = crate::monitor::server_layout(&mut body, monitors, width, height)?;
                    body.skip(body.remaining_len())?;
                    if !self.reset || (width, height) != (graphics.width(), graphics.height()) {
                        graphics.resize_output(width, height)?;
                        output_changed = true;
                    }
                    // A reset specifies output dimensions, not drawing order. A
                    // new output buffer (including after share reactivation) has
                    // no presented mappings; an existing one retains its pixels.
                    for (&id, surface) in &mut self.surfaces {
                        if let Some(mapping) = &mut surface.mapping
                            && !graphics.has_presented_surface(id)
                        {
                            mapping.pending = true;
                        }
                    }
                    self.reset = true;
                    on_frame(FrameEvent::Reset { width, height }, graphics)?;
                    if let Some(layout) = layout {
                        on_frame(FrameEvent::MonitorLayout(layout), graphics)?;
                    }
                }
                0x11 => self.import_cache(&mut body)?,
                1 => self.wire_to_surface(&mut body)?,
                2 => {
                    let id = body.u16_le()?;
                    let codec = body.u16_le()?;
                    let context = body.u32_le()?;
                    pixel_format(body.u8()?)?;
                    let length = body.u32_le()? as usize;
                    let bytes = body.take(length)?;
                    if codec != 9 {
                        return Err(Error::Unsupported("progressive graphics codec"));
                    }
                    let surface = self
                        .surfaces
                        .get_mut(&id)
                        .ok_or(Error::Invalid("graphics surface ID"))?;
                    let (tiles, rendered, elapsed) = self.progressive.decode_bitmap_with_clock(
                        id,
                        context,
                        surface.width,
                        surface.height,
                        bytes,
                        &mut now,
                    )?;
                    if let Some((_, frame)) = &mut self.open_timing {
                        let bucket = match rendered {
                            0 => 0,
                            1 => 1,
                            2..8 => 2,
                            _ => 3,
                        };
                        frame.raster_batches[bucket] += 1;
                        frame.raster_tiles += rendered;
                        frame.raster_time += elapsed;
                    }
                    self.codec = Some(crate::GraphicsCodec::Progressive);
                    for tile in tiles {
                        let left = usize::from(tile.x_idx) * 64;
                        let top = usize::from(tile.y_idx) * 64;
                        for &rect in tile.update_rectangles {
                            let pixels = codecs::tile_pixels(rect, left, top, tile.pixels)?;
                            surface.put(rect, pixels, 64);
                        }
                    }
                }
                3 => {
                    let id = body.u16_le()?;
                    let context = body.u32_le()?;
                    self.require_surface(id)?;
                    self.progressive.delete_context(id, context);
                }
                4 => {
                    let id = body.u16_le()?;
                    let pixel: [u8; 4] = body.take(4)?.try_into().map_err(|_| Error::Truncated)?;
                    let count = usize::from(body.u16_le()?);
                    let surface = self
                        .surfaces
                        .get_mut(&id)
                        .ok_or(Error::Invalid("graphics surface ID"))?;
                    for _ in 0..count {
                        let rect = Rect::read(&mut body)?.checked(surface.width, surface.height)?;
                        surface.fill(rect, pixel);
                    }
                }
                5 => self.surface_to_surface(&mut body)?,
                6 => {
                    let id = body.u16_le()?;
                    let key =
                        u64::from_le_bytes(body.take(8)?.try_into().map_err(|_| Error::Truncated)?);
                    let slot = body.u16_le()?;
                    let (max_slots, max_bytes) = self.cache_size.limits();
                    if slot == 0 || slot > max_slots {
                        return Err(Error::Invalid("graphics cache slot"));
                    }
                    let source = self
                        .surfaces
                        .get(&id)
                        .ok_or(Error::Invalid("graphics surface ID"))?;
                    let rect = Rect::read(&mut body)?.checked(source.width, source.height)?;
                    let bytes = rect.width() * rect.height() * 4;
                    let previous = self.cache.get(&slot).map_or(0, |entry| entry.pixels.len());
                    let cache_bytes = self.cache_bytes - previous + bytes;
                    if cache_bytes > max_bytes {
                        return Err(Error::Limit("graphics bitmap cache"));
                    }
                    let bitmap = self.cache.entry(slot).or_default();
                    bitmap.key = key;
                    source.copy_to(rect, &mut bitmap.pixels);
                    bitmap.width = rect.right - rect.left;
                    bitmap.height = rect.bottom - rect.top;
                    self.cache_bytes = cache_bytes;
                }
                7 => {
                    let slot = body.u16_le()?;
                    let id = body.u16_le()?;
                    let bitmap = self
                        .cache
                        .get(&slot)
                        .ok_or(Error::Invalid("graphics cache miss"))?;
                    let surface = self
                        .surfaces
                        .get_mut(&id)
                        .ok_or(Error::Invalid("graphics surface ID"))?;
                    let count = body.u16_le()?;
                    surface.put_points(
                        &mut body,
                        count,
                        (bitmap.width, bitmap.height),
                        &bitmap.pixels,
                        usize::from(bitmap.width),
                    )?;
                }
                8 => {
                    let slot = body.u16_le()?;
                    if let Some(bitmap) = self.cache.remove(&slot) {
                        self.cache_bytes -= bitmap.pixels.len();
                    }
                }
                9 => {
                    let id = body.u16_le()?;
                    let width = body.u16_le()?;
                    let height = body.u16_le()?;
                    let format = body.u8()?;
                    pixel_format(format)?;
                    let bytes = self.limits.frame_bytes(width, height)?;
                    if self.surfaces.contains_key(&id) {
                        return Err(Error::Invalid("duplicate graphics surface"));
                    }
                    if self.surfaces.len() == MAX_SURFACES
                        || self.surface_bytes.saturating_add(bytes)
                            > self.limits.max_bitmap_bytes.saturating_mul(4)
                    {
                        return Err(Error::Limit("graphics surfaces"));
                    }
                    let mut pixels = Vec::new();
                    pixels
                        .try_reserve_exact(bytes)
                        .map_err(|_| Error::Limit("graphics surface allocation"))?;
                    pixels.resize(bytes, 0);
                    for alpha in pixels.iter_mut().skip(3).step_by(4) {
                        *alpha = 255;
                    }
                    self.surfaces.insert(
                        id,
                        Surface {
                            alpha: format == 0x21,
                            width,
                            height,
                            pixels,
                            mapping: None,
                            damage: DamageRegions::default(),
                            codecs: codecs::Codecs::new(self.avc_decoder),
                        },
                    );
                    self.surface_bytes += bytes;
                }
                10 => {
                    let id = body.u16_le()?;
                    graphics.forget_surface(id);
                    if let Some(mut surface) = self.surfaces.remove(&id) {
                        self.surface_bytes -= surface.pixels.len();
                        let (decoded, empty) = surface.codecs.take_avc_audit();
                        self.retired_avc_audit.0 = self.retired_avc_audit.0.saturating_add(decoded);
                        self.retired_avc_audit.1 = self.retired_avc_audit.1.saturating_add(empty);
                    }
                    self.progressive.delete_surface(id);
                }
                11 => {
                    let _timestamp = body.u32_le()?;
                    let id = body.u32_le()?;
                    body.finish()?;
                    graphics.begin_frame(id)?;
                    self.open_timing = Some((now(), GraphicsFrameTiming::default()));
                    self.progressive.begin_frame();
                    on_frame(FrameEvent::Begin(id), graphics)?;
                }
                12 => {
                    let id = body.u32_le()?;
                    body.finish()?;
                    let end = (self.report_qoe && self.version.is_some_and(|v| v >= 0x000a_0002))
                        .then(&mut now);
                    graphics.end_frame(id)?;
                    self.progressive.end_frame();
                    output_changed |= self.compose(graphics)?;
                    // Exclude snapshot and presentation work in the caller's END callback.
                    self.last_qoe = None;
                    let timing = self.open_timing.take().map(|(start, wire)| {
                        let composed = now();
                        if let Some(end) = end {
                            self.timing_receipt(id, start, end, composed);
                        }
                        (composed.saturating_duration_since(start), wire)
                    });
                    self.decoded_frames = self.decoded_frames.wrapping_add(1);
                    on_frame(
                        FrameEvent::End {
                            id,
                            total: self.decoded_frames,
                            // Bytes already buffered behind this END, excluding non-GFX channels.
                            queued: reader.remaining_len().min((u32::MAX - 1) as usize) as u32,
                        },
                        graphics,
                    )?;
                    if let Some((span, wire)) = timing {
                        self.frame_timing.record(span, wire);
                    }
                }
                0x15 | 0x18 => self.map_window(&mut body, kind == 0x18)?,
                0x0f | 0x17 => {
                    let id = body.u16_le()?;
                    let reserved = body.u16_le()?;
                    let x = body.u32_le()? as usize;
                    let y = body.u32_le()? as usize;
                    let surface = self
                        .surfaces
                        .get_mut(&id)
                        .ok_or(Error::Invalid("graphics surface ID"))?;
                    let source = (surface.width, surface.height);
                    let target = if kind == 0x17 {
                        if self.version < Some(VERSION_105)
                            || self.confirmed_flags & SCALEDMAP_DISABLE != 0
                            || reserved != 0
                        {
                            return Err(Error::Invalid("scaled graphics mapping"));
                        }
                        let width = u16::try_from(body.u32_le()?)
                            .map_err(|_| Error::Limit("scaled width"))?;
                        let height = u16::try_from(body.u32_le()?)
                            .map_err(|_| Error::Limit("scaled height"))?;
                        self.limits.frame_bytes(width, height)?;
                        (width, height)
                    } else {
                        source
                    };
                    surface.mapping = Some(OutputMapping {
                        origin: (x, y),
                        window: None,
                        target,
                        scale: (source != target).then(|| scale::Scale::new(source, target)),
                        pending: true,
                    });
                }
                _ => continue,
            }
            body.finish()?;
            if let Some(start) = wire_started
                && let Some((_, frame)) = &mut self.open_timing
            {
                let index = match self.codec {
                    Some(crate::GraphicsCodec::Progressive) => 0,
                    Some(crate::GraphicsCodec::Clear) => 1,
                    Some(crate::GraphicsCodec::Raw) => 2,
                    _ => 3,
                };
                frame.codec_time[index] += now() - start;
            }
        }
        if !graphics.frame_in_progress() {
            output_changed |= self.compose(graphics)?;
        }
        Ok(output_changed)
    }

    fn require_surface(&self, id: u16) -> Result<&Surface> {
        self.surfaces
            .get(&id)
            .ok_or(Error::Invalid("graphics surface ID"))
    }

    fn surface_to_surface(&mut self, body: &mut Reader<'_>) -> Result<()> {
        let source_id = body.u16_le()?;
        let destination_id = body.u16_le()?;
        // The endpoints of this inclusive key range can be borrowed together
        // even when other surfaces have IDs between them.
        let mut range = self
            .surfaces
            .range_mut(source_id.min(destination_id)..=source_id.max(destination_id));
        let (source, destination) = if source_id <= destination_id {
            (range.next(), range.next_back())
        } else {
            (range.next_back(), range.next())
        };
        let (_, source) = source
            .filter(|(id, _)| **id == source_id)
            .ok_or(Error::Invalid("graphics surface ID"))?;
        let rect = Rect::read(body)?.checked(source.width, source.height)?;
        let count = body.u16_le()?;
        let size = (rect.width() as u16, rect.height() as u16);
        if source_id == destination_id {
            for remaining in (0..count).rev() {
                let target = source.read_destination(body, size.0, size.1)?;
                if size.0 == 0 || size.1 == 0 {
                    continue;
                }
                if target == rect {
                    source.refresh_mapping();
                    continue;
                }
                // Compare before writing so an overlap cannot change the source samples.
                let Some(rows) = source.changed_rows(
                    target,
                    source.pixels_from(rect),
                    usize::from(source.width),
                    <[u8]>::ne,
                ) else {
                    source.refresh_mapping();
                    continue;
                };
                let target = target.row_band(&rows);
                // All destinations use the same source bitmap (MS-RDPEGFX 3.3.5.5).
                // Snapshot only when this write can change a later point's source.
                if remaining != 0 && target.intersect(rect).is_some() {
                    let mut pixels = Vec::new();
                    source.copy_to(rect, &mut pixels);
                    let offset = usize::from(rows.start) * rect.width() * 4;
                    source.put_with(
                        target,
                        &pixels[offset..],
                        rect.width(),
                        <[u8]>::copy_from_slice,
                    );
                    return source.put_points(body, remaining, size, &pixels, rect.width());
                }
                source.copy_within(rect.row_band(&rows), target);
            }
            return Ok(());
        }
        let (_, destination) = destination
            .filter(|(id, _)| **id == destination_id)
            .ok_or(Error::Invalid("graphics surface ID"))?;
        let stride = usize::from(source.width);
        destination.put_points(body, count, size, source.pixels_from(rect), stride)
    }

    fn compose(&mut self, graphics: &mut Graphics) -> Result<bool> {
        let mut changed = false;
        for (&id, surface) in &mut self.surfaces {
            if let Some(mapping) = &mut surface.mapping
                && (std::mem::take(&mut mapping.pending) || !surface.damage.regions().is_empty())
            {
                if mapping.window.is_some() {
                    mapping.compose_window(&surface.pixels, surface.width, surface.alpha)?;
                    changed = true;
                } else {
                    changed |= graphics.compose(
                        id,
                        &surface.pixels,
                        usize::from(surface.width),
                        &mut surface.damage,
                        mapping,
                    );
                }
            }
            surface.damage.clear();
        }
        Ok(changed)
    }

    fn wire_to_surface(&mut self, reader: &mut Reader<'_>) -> Result<()> {
        let id = reader.u16_le()?;
        let codec = reader.u16_le()?;
        if matches!(codec, 11 | 14 | 15) && !self.avc_codec_negotiated(codec) {
            return Err(Error::Invalid("unnegotiated graphics AVC codec"));
        }
        pixel_format(reader.u8()?)?;
        let surface = self
            .surfaces
            .get_mut(&id)
            .ok_or(Error::Invalid("graphics surface ID"))?;
        let rect = Rect::read(reader)?.checked(surface.width, surface.height)?;
        let length = reader.u32_le()? as usize;
        let bytes = reader.take(length)?;
        codecs::decode(
            surface,
            codec,
            rect,
            bytes,
            self.limits,
            &mut self.clear,
            &mut self.rfx,
        )?;
        use crate::GraphicsCodec;
        self.codec = Some(match codec {
            0 => GraphicsCodec::Raw,
            3 => GraphicsCodec::RemoteFx,
            8 => GraphicsCodec::Clear,
            10 => GraphicsCodec::Planar,
            11 => GraphicsCodec::Avc420,
            12 => GraphicsCodec::Alpha,
            14 => GraphicsCodec::Avc444,
            15 => GraphicsCodec::Avc444V2,
            _ => return Err(Error::Unsupported("graphics bitmap codec")),
        });
        Ok(())
    }

    fn avc_codec_negotiated(&self, codec: u16) -> bool {
        if !self.allow_avc {
            return false;
        }
        match self.version {
            Some(VERSION_81) => codec == 11 && self.confirmed_flags & 0x10 != 0,
            Some(version) if version >= 0x000a_0002 => {
                self.confirmed_flags & AVC_DISABLED == 0 && (codec != 15 || version >= 0x000a_0200)
            }
            _ => false,
        }
    }
}

fn pixel_format(value: u8) -> Result<()> {
    if matches!(value, 0x20 | 0x21) {
        Ok(())
    } else {
        Err(Error::Unsupported("graphics pixel format"))
    }
}

fn pdu(kind: u16, body: &[u8]) -> Vec<u8> {
    let mut data = Vec::with_capacity(body.len() + 8);
    data.extend_from_slice(&kind.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&((body.len() + 8) as u32).to_le_bytes());
    data.extend_from_slice(body);
    data
}
