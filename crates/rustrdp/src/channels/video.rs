//! MS-RDPEVOR presentations and MS-RDPEGT geometry share a mapping ID, but
//! data and geometry may arrive in either order on independent transports.

mod geometry;

use super::{Action, ChannelEvent};
use crate::{Avc420Factory, Error, Limits, Result, gfx::avc::Avc, wire::Reader};
pub(crate) use geometry::Geometry;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

const MF_VIDEO_FORMAT_H264: &[u8] = &[
    0x48, 0x32, 0x36, 0x34, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71,
];
const MAX_PRESENTATIONS: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum VideoChannel {
    Control,
    Data,
    Geometry,
}

impl VideoChannel {
    pub(super) fn for_name(name: &[u8]) -> Option<Self> {
        match name {
            b"Microsoft::Windows::RDS::Video::Control::v08.01\0" => Some(Self::Control),
            b"Microsoft::Windows::RDS::Video::Data::v08.01\0" => Some(Self::Data),
            b"Microsoft::Windows::RDS::Geometry::v08.01\0" => Some(Self::Geometry),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Frame {
    pub mapping: u64,
    pub width: u16,
    pub height: u16,
    pub pixels: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Update {
    Geometry(u64, Option<Geometry>),
    Frame(u8, Frame),
    Stop(u8),
    Reset,
}

fn event(update: Update) -> Action {
    Action::Event(ChannelEvent::Video(update))
}

pub(super) struct Video {
    limits: Limits,
    factory: Option<Avc420Factory>,
    presentations: BTreeMap<u8, Presentation>,
}

impl Video {
    pub(super) fn new(limits: Limits, factory: Option<Avc420Factory>) -> Self {
        Self {
            limits,
            factory,
            presentations: BTreeMap::new(),
        }
    }

    pub(super) fn reset(&mut self) -> Vec<Action> {
        self.presentations.clear();
        vec![event(Update::Reset)]
    }

    pub(super) fn close(&mut self, channel: VideoChannel) -> Vec<Action> {
        // MS-RDPEVOR 1.4, 2.1 and MS-RDPEGT 3.1.6: geometry has its own DVC.
        // Losing its mappings hides the video without stopping its decoder.
        // Conversely, ending video must preserve mappings on a live geometry DVC.
        match channel {
            VideoChannel::Geometry => vec![event(Update::Reset)],
            VideoChannel::Control | VideoChannel::Data => std::mem::take(&mut self.presentations)
                .into_keys()
                .map(|id| event(Update::Stop(id)))
                .collect(),
        }
    }

    pub(super) fn receive(&mut self, channel: VideoChannel, data: &[u8]) -> Result<Vec<Action>> {
        let mut reader = Reader::new(data);
        let size = reader.u32_le()? as usize;
        // The one-byte reserved field in MS-RDPEGT 4.1 and the zero
        // terminator in MS-RDPEVOR 4.1 are outside the declared size.
        if size != data.len()
            && !(size == data.len() - 1
                && (channel == VideoChannel::Geometry || data.last() == Some(&0)))
        {
            return Err(Error::Invalid("video message length"));
        }
        if size < 8 {
            return Err(Error::Invalid("short video header"));
        }
        let mut reader = Reader::new(&data[4..size]);
        if channel == VideoChannel::Geometry {
            return geometry::receive(reader);
        }
        let kind = reader.u32_le()?;
        let id = reader.u8()?;
        reader.skip(1)?; // Version is diagnostic only. The DVC name enforces it.
        match (channel, kind) {
            (VideoChannel::Control, 1) => self.control(id, reader),
            (VideoChannel::Data, 4) => {
                let packet = Packet::read(reader)?;
                match self.presentations.get_mut(&id) {
                    Some(presentation) => {
                        presentation.receive(id, packet, self.limits.max_channel_message)
                    }
                    None => Ok(Vec::new()),
                }
            }
            _ => Err(Error::Invalid("video packet type or channel")),
        }
    }

    fn control(&mut self, id: u8, mut reader: Reader<'_>) -> Result<Vec<Action>> {
        match reader.u8()? {
            1 => {}
            2 => {
                return Ok(self
                    .presentations
                    .remove(&id)
                    .map(|_| event(Update::Stop(id)))
                    .into_iter()
                    .collect());
            }
            _ => return Ok(Vec::new()),
        }
        reader.skip(5)?; // Reserved fields, including the nominal frame rate.
        let source_width = reader.u32_le()?;
        let source_height = reader.u32_le()?;
        let width = reader.u32_le()?;
        let height = reader.u32_le()?;
        reader.skip(8)?; // Server clock offset, not a local presentation deadline.
        let mapping = u64_le(&mut reader)?;
        let codec = reader.take(16)?;
        let extra = reader.u32_le()? as usize;
        let headers = reader.take(extra)?;
        reader.finish()?;
        if self.presentations.contains_key(&id)
            || self.presentations.len() >= MAX_PRESENTATIONS
            || codec != MF_VIDEO_FORMAT_H264
            || source_width == 0
            || source_height == 0
            || !(1..=1920).contains(&width)
            || !(1..=1080).contains(&height)
            || width > u32::from(self.limits.max_width)
            || height > u32::from(self.limits.max_height)
            || (width * height * 4) as usize > self.limits.max_bitmap_bytes
        {
            return Ok(Vec::new());
        }
        let (width, height) = (width as u16, height as u16);
        let decoder = match Avc::with_platform(width, height, self.limits, self.factory) {
            Ok(decoder) => decoder,
            Err(error) => return Ok(vec![Action::Event(ChannelEvent::RequestRejected(error))]),
        };
        self.presentations.insert(
            id,
            Presentation {
                width,
                height,
                mapping,
                decoder,
                headers: headers.to_vec(),
                sequence: Sequence::default(),
                rate: Rate::default(),
            },
        );
        Ok(vec![Action::Send(vec![
            12, 0, 0, 0, 2, 0, 0, 0, id, 0, 0, 0,
        ])])
    }
}

fn u64_le(reader: &mut Reader<'_>) -> Result<u64> {
    Ok(u64::from(reader.u32_le()?) | (u64::from(reader.u32_le()?) << 32))
}

struct Packet<'a> {
    flags: u8,
    timestamp: u64,
    duration: u64,
    index: u16,
    count: u16,
    number: u32,
    bytes: &'a [u8],
}

impl<'a> Packet<'a> {
    fn read(mut reader: Reader<'a>) -> Result<Self> {
        let flags = reader.u8()?;
        reader.skip(1)?;
        let timestamp = u64_le(&mut reader)?;
        let duration = u64_le(&mut reader)?;
        let index = reader.u16_le()?;
        let count = reader.u16_le()?;
        let number = reader.u32_le()?;
        let size = reader.u32_le()? as usize;
        if index == 0 || index > count || size == 0 || size != reader.remaining_len() {
            return Err(Error::Invalid("video sample framing"));
        }
        Ok(Self {
            flags,
            timestamp,
            duration,
            index,
            count,
            number,
            bytes: reader.remaining(),
        })
    }
}

struct Presentation {
    width: u16,
    height: u16,
    mapping: u64,
    decoder: Avc,
    headers: Vec<u8>,
    sequence: Sequence,
    rate: Rate,
}

struct Sequence {
    number: u32,
    next: u16,
    count: u16,
    bytes: Vec<u8>,
    waiting_for_keyframe: bool,
}

impl Default for Sequence {
    fn default() -> Self {
        Self {
            number: 1,
            next: 1,
            count: 0,
            bytes: Vec::new(),
            waiting_for_keyframe: false,
        }
    }
}

impl Sequence {
    fn lost(&mut self, id: u8, actions: &mut Vec<Action>) {
        self.bytes.clear();
        self.next = 1;
        if !self.waiting_for_keyframe {
            // TSMM_CLIENT_NOTIFICATION, NotificationType = Network Error.
            actions.push(Action::Send(vec![
                16, 0, 0, 0, 3, 0, 0, 0, id, 1, 0, 0, 0, 0, 0, 0,
            ]));
            self.waiting_for_keyframe = true;
        }
    }

    fn assemble(
        &mut self,
        id: u8,
        packet: &Packet<'_>,
        headers: &[u8],
        limit: usize,
        actions: &mut Vec<Action>,
    ) -> Result<bool> {
        if packet.number != self.number
            || packet.index != self.next
            || (packet.index != 1 && packet.count != self.count)
        {
            self.lost(id, actions);
        }
        let keyframe = packet.flags & 2 != 0;
        if self.waiting_for_keyframe {
            if !keyframe || packet.index != 1 {
                return Ok(false);
            }
            self.waiting_for_keyframe = false;
            self.number = packet.number;
        }
        if packet.index == 1 {
            self.bytes.clear();
            self.count = packet.count;
            if keyframe && !packet.bytes.starts_with(headers) {
                self.bytes.extend(headers);
            }
        }
        if packet.bytes.len() > limit.saturating_sub(self.bytes.len()) {
            return Err(Error::Limit("video sample"));
        }
        self.bytes.extend(packet.bytes);
        if packet.index != packet.count {
            self.next += 1;
            return Ok(false);
        }
        self.next = 1;
        self.number = self.number.wrapping_add(1);
        Ok(true)
    }
}

impl Presentation {
    fn receive(&mut self, id: u8, packet: Packet<'_>, limit: usize) -> Result<Vec<Action>> {
        let mut actions = Vec::new();
        if !self
            .sequence
            .assemble(id, &packet, &self.headers, limit, &mut actions)?
        {
            return Ok(actions);
        }
        let started = Instant::now();
        match self
            .decoder
            .video_frame(&self.sequence.bytes, self.width, self.height)
        {
            Ok(Some(pixels)) => {
                if let Some(change) = self.rate.observe(id, &packet, started.elapsed()) {
                    actions.push(change);
                }
                actions.push(event(Update::Frame(
                    id,
                    Frame {
                        mapping: self.mapping,
                        width: self.width,
                        height: self.height,
                        pixels,
                    },
                )));
            }
            Ok(None) => {}
            Err(error) => {
                self.sequence.lost(id, &mut actions);
                actions.push(Action::Event(ChannelEvent::RequestRejected(error)));
            }
        }
        Ok(actions)
    }
}

// Compare measured decoding time with media time, never network arrival jitter.
#[derive(Default)]
struct Rate {
    previous: Option<u64>,
    elapsed: Duration,
    media: u64,
    frames: u32,
    requested: Option<u32>,
}

impl Rate {
    fn observe(&mut self, id: u8, packet: &Packet<'_>, elapsed: Duration) -> Option<Action> {
        let timestamp = (packet.flags & 1 != 0).then_some(packet.timestamp);
        let delta = timestamp
            .zip(self.previous)
            .map_or(0, |(t, prev)| t.saturating_sub(prev));
        self.previous = timestamp;
        let duration = if packet.duration != 0 {
            packet.duration
        } else {
            delta
        };
        if duration == 0 {
            return None;
        }
        self.media = self.media.saturating_add(duration);
        self.elapsed += elapsed;
        self.frames += 1;
        if self.frames < 8 {
            return None;
        }
        let fps = ((1_000_000_000 * u128::from(self.frames)) / self.elapsed.as_nanos().max(1))
            .clamp(1, 30) as u32;
        let overloaded = self.elapsed.as_nanos() > u128::from(self.media) * 100;
        self.frames = 0;
        self.elapsed = Duration::ZERO;
        self.media = 0;
        let requested = if overloaded {
            Some(fps)
        } else if fps == 30 {
            None
        } else {
            return None;
        };
        if requested == self.requested {
            return None;
        }
        self.requested = requested;
        let mut data = vec![
            32,
            0,
            0,
            0,
            3,
            0,
            0,
            0,
            id,
            2,
            0,
            0,
            16,
            0,
            0,
            0,
            if requested.is_some() { 2 } else { 1 },
            0,
            0,
            0,
        ];
        data.extend(requested.unwrap_or(0).to_le_bytes());
        data.extend([0; 8]);
        Some(Action::Send(data))
    }
}
