//! MS-RDPEAI microphone negotiation. The caller owns permission and the capture device.
use super::audio::format::{CaptureEncoder, WaveFormat};
use super::{Action, ChannelEvent};
use crate::{AudioFormat, Error, Result, wire::Reader};

/// A capture request has a monotonically increasing generation; stale samples are rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureRequest {
    /// Session-local identity for this capture format.
    pub generation: u64,
    /// Required signed 16-bit little-endian PCM format.
    pub format: AudioFormat,
    /// Exact number of frames to include in each sample packet.
    pub frames: u32,
}
/// Local capture lifecycle requested by the authenticated remote server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureEvent {
    /// Open the device only after caller permission and confirm the result.
    Open(CaptureRequest),
    /// Stop capture and release the device immediately.
    Close,
}

#[derive(Default)]
pub(super) struct AudioInput {
    version: Option<u32>,
    // MS-RDPEAI 3.3.5.1.5: even an empty negotiated list is final for this DVC.
    formats: Option<Vec<WaveFormat>>,
    request: Option<CaptureRequest>,
    index: u32,
    generation: u64,
    ready: bool,
    changing: bool,
    encoder: Option<CaptureEncoder>,
}
impl AudioInput {
    pub fn receive(&mut self, data: &[u8]) -> Result<Vec<Action>> {
        // MS-RDPEAI 3.1.5 requires malformed audio messages to be ignored.
        // Parsing commits negotiation state only after validating each message.
        match self.receive_message(data) {
            Err(Error::Truncated | Error::Invalid(_) | Error::Limit(_)) => Ok(Vec::new()),
            result => result,
        }
    }
    fn receive_message(&mut self, data: &[u8]) -> Result<Vec<Action>> {
        let mut r = Reader::new(data);
        match (r.u8()?, self.version, self.formats.is_some()) {
            (1, None, _) => {
                let version = r.u32_le()?.min(2);
                r.finish()?;
                if version == 0 {
                    return Err(Error::Invalid("audio input version"));
                }
                self.version = Some(version);
                Ok(vec![Action::Send(packet(1, version))])
            }
            (2, Some(_), false) => {
                let count = r.u32_le()?;
                r.skip(4)?;
                let (formats, encoded) =
                    WaveFormat::negotiate(&mut r, count as usize, WaveFormat::capture_supported)?;
                // MS-RDPEAI 2.2.2.2: ignore ExtraData after the counted formats.
                let mut response = packet(2, formats.len() as u32);
                self.formats = Some(formats);
                response.extend_from_slice(&(9 + encoded.len() as u32).to_le_bytes());
                response.extend(encoded);
                Ok(vec![Action::Send(vec![5]), Action::Send(response)])
            }
            (3, _, true) if self.request.is_none() => self.receive_open(r),
            (7, _, _) if self.ready => {
                let index = r.u32_le()?;
                r.finish()?;
                let frames = self
                    .request
                    .ok_or(Error::Invalid("audio input request"))?
                    .frames;
                self.open(index, frames, true)
            }
            // MS-RDPEAI requires ignoring out-of-sequence or unrecognized messages.
            _ => Ok(Vec::new()),
        }
    }

    fn receive_open(&mut self, mut r: Reader<'_>) -> Result<Vec<Action>> {
        let frames = r.u32_le()?;
        let index = r.u32_le()?;
        validate_capture_hint(r)?;
        match self.open(index, frames, false) {
            // The request is well formed, but local capture cannot honor it.
            // MS-RDPEAI 3.3.5.1.8 permits another OPEN after a failure.
            Err(Error::Limit(_) | Error::Unsupported(_)) => Ok(open_reply(index, false)),
            result => result,
        }
    }

    fn format(&self, index: u32) -> Result<WaveFormat> {
        self.formats
            .as_ref()
            .and_then(|formats| formats.get(index as usize))
            .copied()
            .ok_or(Error::Invalid("audio input format index"))
    }
    fn open(&mut self, index: u32, frames: u32, changing: bool) -> Result<Vec<Action>> {
        let wire_format = self.format(index)?;
        let format = wire_format.pcm;
        if frames == 0 {
            return Err(Error::Invalid("audio input packet frames"));
        }
        // MS-RDPEAI 3.2.5.3.2: FORMAT_CHANGE must succeed and cannot
        // renegotiate FramesPerPacket. Check every wire format at OPEN.
        if !changing
            && (frames > format.sample_rate
                || self
                    .formats
                    .iter()
                    .flatten()
                    .any(|f| u64::from(frames) * u64::from(f.pcm.channels) * 2 > 256 * 1024))
        {
            return Err(Error::Limit("audio input packet frames"));
        }
        let encoder = CaptureEncoder::new(wire_format)?;
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or(Error::Limit("capture generation"))?;
        let request = CaptureRequest {
            generation: self.generation,
            format,
            frames,
        };
        self.encoder = Some(encoder);
        self.request = Some(request);
        self.index = index;
        self.ready = false;
        self.changing = changing;
        Ok(vec![Action::Event(ChannelEvent::Capture(
            CaptureEvent::Open(request),
        ))])
    }
    pub fn confirm(&mut self, generation: u64, available: bool) -> Result<Vec<Action>> {
        if self.ready || self.request.is_none_or(|r| r.generation != generation) {
            return Ok(Vec::new());
        }
        self.ready = available;
        let actions = if self.changing {
            vec![Action::Send(packet(7, self.index))]
        } else {
            open_reply(self.index, available)
        };
        if !available {
            self.request = None;
            self.encoder = None;
        }
        Ok(actions)
    }
    pub fn samples(&mut self, generation: u64, samples: &[u8]) -> Result<Vec<Action>> {
        let Some(request) = self
            .request
            .filter(|r| r.generation == generation && self.ready)
        else {
            return Ok(Vec::new());
        };
        let expected = request.frames as usize * usize::from(request.format.channels) * 2;
        if samples.len() != expected {
            return Err(Error::Invalid("audio input sample count"));
        }
        if self.encoder.is_none() {
            self.encoder = Some(CaptureEncoder::new(self.format(self.index)?)?);
        }
        let encoded = self
            .encoder
            .as_mut()
            .ok_or(Error::Invalid("audio capture encoder"))?
            .encode(samples)?;
        let mut actions = Vec::with_capacity(encoded.len() * 2);
        for frame in encoded {
            let mut packet = Vec::with_capacity(frame.len() + 1);
            packet.push(6);
            packet.extend_from_slice(&frame);
            actions.push(Action::Send(vec![5]));
            actions.push(Action::Send(packet));
        }
        Ok(actions)
    }

    pub fn reset(&mut self, generation: u64) {
        if self
            .request
            .is_some_and(|request| request.generation == generation)
        {
            self.encoder = None;
        }
    }

    pub fn close(&mut self) {
        self.version = None;
        self.formats = None;
        self.request = None;
        self.encoder = None;
        self.ready = false;
    }
}

// MS-RDPEAI 2.2.2.3: this is a device hint, independent of the negotiated wire format.
fn validate_capture_hint(mut r: Reader<'_>) -> Result<()> {
    let tag = r.u16_le()?;
    r.skip(12)?; // Channels, sample rate, byte rate and block alignment.
    let bits = r.u16_le()?;
    let size = usize::from(r.u16_le()?);
    let mut extra = Reader::new(r.take(size)?);
    r.finish()?;
    if tag == 0xfffe {
        // WAVEFORMAT_EXTENSIBLE permits only PCM and the 18 defined speaker positions.
        const PCM: [u8; 16] = [
            1, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71,
        ];
        if size != 22
            || extra.u16_le()? > bits
            || extra.u32_le()? & !0x3_ffff != 0
            || extra.remaining() != PCM
        {
            return Err(Error::Invalid("extensible capture format"));
        }
    }
    Ok(())
}

fn open_reply(index: u32, available: bool) -> Vec<Action> {
    vec![
        Action::Send(packet(7, index)),
        Action::Send(packet(4, if available { 0 } else { 0x80004005 })),
    ]
}

fn packet(kind: u8, value: u32) -> Vec<u8> {
    let mut p = vec![kind];
    p.extend_from_slice(&value.to_le_bytes());
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pcm_formats(rates: &[u32]) -> Vec<u8> {
        let mut formats = packet(2, rates.len() as u32);
        formats.extend(0u32.to_le_bytes());
        for rate in rates {
            formats.extend([1, 0, 1, 0]);
            formats.extend(rate.to_le_bytes());
            formats.extend((rate * 2).to_le_bytes());
            formats.extend([2, 0, 16, 0, 0, 0]);
        }
        formats
    }

    fn negotiated() -> AudioInput {
        let mut input = AudioInput::default();
        input.receive(&packet(1, 2)).unwrap();
        let actions = input.receive(&pcm_formats(&[16000])).unwrap();
        assert!(matches!(&actions[0], Action::Send(bytes) if bytes == &[5]));
        input
    }
    #[test]
    fn formats_ignore_extra_data_only_after_all_declared_entries() {
        let mut input = AudioInput::default();
        input.receive(&packet(1, 2)).unwrap();
        let mut formats = pcm_formats(&[16000]);
        assert!(input.receive(&formats[..26]).unwrap().is_empty());
        let mut expected = formats.clone();
        expected[5..9].copy_from_slice(&27u32.to_le_bytes());
        formats.extend([0xaa, 0xbb, 0xcc]);
        assert!(matches!(input.receive(&formats).unwrap().as_slice(),
            [Action::Send(incoming), Action::Send(reply)] if incoming == &[5] && reply == &expected));
    }

    #[test]
    fn capture_bounds_the_reply_and_still_validates_every_offered_format() {
        let mut input = AudioInput::default();
        input.receive(&packet(1, 2)).unwrap();
        let offered = pcm_formats(&[16000; 257]);
        assert!(
            input
                .receive(&offered[..offered.len() - 1])
                .unwrap()
                .is_empty()
        );
        let mut expected = pcm_formats(&[16000; 256]);
        let length = expected.len() as u32;
        expected[5..9].copy_from_slice(&length.to_le_bytes());
        assert!(matches!(input.receive(&offered).unwrap().as_slice(),
            [Action::Send(_), Action::Send(reply)] if reply == &expected));
    }

    #[test]
    fn an_empty_format_intersection_is_final_until_the_channel_reopens() {
        let mut input = AudioInput::default();
        let version = packet(1, 2);
        let valid = pcm_formats(&[16000]);
        input.receive(&version).unwrap();
        let mut unsupported = valid.clone();
        unsupported[9..11].copy_from_slice(&0x1234u16.to_le_bytes());
        assert!(matches!(input.receive(&unsupported).unwrap().as_slice(),
            [Action::Send(_), Action::Send(response)] if response == &[2, 0, 0, 0, 0, 9, 0, 0, 0]));
        assert!(input.receive(&valid).unwrap().is_empty());
        let mut open = packet(3, 320);
        open.extend(0u32.to_le_bytes());
        open.extend_from_slice(&valid[9..]);
        assert!(input.receive(&open).unwrap().is_empty());

        input.close();
        assert!(input.receive(&valid).unwrap().is_empty());
        input.receive(&version).unwrap();
        input.receive(&valid).unwrap();
        assert!(matches!(
            input.receive(&open).unwrap().as_slice(),
            [Action::Event(ChannelEvent::Capture(CaptureEvent::Open(_)))]
        ));
    }

    #[test]
    fn open_checks_the_extensible_hint_before_requesting_capture() {
        let mut input = negotiated();
        let mut open = packet(3, 320);
        open.extend(0u32.to_le_bytes());
        open.extend(0xfffeu16.to_le_bytes());
        open.extend_from_slice(&pcm_formats(&[48000])[11..]);
        assert!(input.receive(&open).unwrap().is_empty());

        open[25..27].copy_from_slice(&22u16.to_le_bytes());
        open.extend([16, 0, 4, 0, 0, 0]);
        open.extend([1, 0, 0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113]);
        let mut trailing = open.clone();
        trailing.push(0); // OPEN has no trailing ExtraData field like FORMATS.
        assert!(input.receive(&trailing).unwrap().is_empty());
        for (offset, value) in [
            (27, 17), // More valid bits than the 16-bit container.
            (31, 4),  // Undefined speaker position 0x40000.
            (33, 3),  // IEEE float instead of the required PCM subtype.
            (48, 0),  // Corrupt final byte of the subtype GUID.
        ] {
            let mut invalid = open.clone();
            invalid[offset] = value;
            assert!(input.receive(&invalid).unwrap().is_empty(), "byte {offset}");
        }
        assert!(matches!(input.receive(&open).unwrap().as_slice(),
            [Action::Event(ChannelEvent::Capture(CaptureEvent::Open(request)))]
                if request.format.sample_rate == 16000 && request.generation == 1));
    }

    #[test]
    fn capture_requires_explicit_confirmation_and_exact_sample_blocks() {
        let mut input = negotiated();
        let actions = input.open(0, 320, false).unwrap();
        let Action::Event(ChannelEvent::Capture(CaptureEvent::Open(request))) = actions[0] else {
            panic!("capture request")
        };
        assert!(
            input
                .samples(request.generation, &[0; 640])
                .unwrap()
                .is_empty()
        );
        let confirmed = input.confirm(request.generation, true).unwrap();
        assert!(matches!(&confirmed[0], Action::Send(bytes) if bytes == &packet(7,0)));
        assert!(matches!(&confirmed[1], Action::Send(bytes) if bytes == &packet(4,0)));
        // A repeated device callback cannot replay OPEN_REPLY or revoke this stream.
        assert!(input.confirm(request.generation, true).unwrap().is_empty());
        assert!(input.confirm(request.generation, false).unwrap().is_empty());
        assert!(input.samples(request.generation, &[0; 639]).is_err());
        assert_eq!(
            input.samples(request.generation, &[0; 640]).unwrap().len(),
            2
        );
        input.close();
        assert!(
            input
                .samples(request.generation, &[0; 640])
                .unwrap()
                .is_empty()
        );
    }
    #[test]
    fn version_one_can_switch_between_negotiated_pcm_formats() {
        let mut input = AudioInput::default();
        input.receive(&packet(1, 1)).unwrap();
        input.receive(&pcm_formats(&[16000, 8000])).unwrap();
        let initial = input.open(0, 320, false).unwrap();
        let Action::Event(ChannelEvent::Capture(CaptureEvent::Open(first))) = initial[0] else {
            panic!("initial capture")
        };
        input.confirm(first.generation, true).unwrap();
        let change = packet(7, 1);
        let actions = input.receive(&change).unwrap();
        let [Action::Event(ChannelEvent::Capture(CaptureEvent::Open(next)))] = actions.as_slice()
        else {
            panic!("expected the new capture format")
        };
        assert_eq!(next.format.sample_rate, 8000);
        assert!(
            input
                .samples(first.generation, &[0; 640])
                .unwrap()
                .is_empty()
        );
        assert!(
            matches!(input.confirm(next.generation, true).unwrap().as_slice(),
            [Action::Send(reply)] if *reply == change)
        );
    }

    #[test]
    fn a_format_change_cannot_replace_a_pending_open_or_bypass_its_refusal() {
        let mut input = negotiated();
        let pending = input.open(0, 320, false).unwrap();
        let Action::Event(ChannelEvent::Capture(CaptureEvent::Open(request))) = pending[0] else {
            panic!("capture request")
        };
        assert!(input.receive(&packet(7, 0)).unwrap().is_empty());
        assert!(matches!(
            input.confirm(request.generation, false).unwrap().last(),
            Some(Action::Send(reply)) if reply == &packet(4, 0x80004005)
        ));
        assert!(input.receive(&packet(7, 0)).unwrap().is_empty());
    }

    #[test]
    fn valid_open_exceeding_capture_capacity_is_refused_and_can_be_retried() {
        let mut input = negotiated();
        let mut open = packet(3, 16001);
        open.extend(0u32.to_le_bytes());
        open.extend_from_slice(&pcm_formats(&[16000])[9..]);
        assert!(matches!(
            input.receive(&open).unwrap().as_slice(),
            [Action::Send(format), Action::Send(result)]
                if *format == packet(7, 0) && *result == packet(4, 0x80004005)
        ));
        open[1..5].copy_from_slice(&320u32.to_le_bytes());
        assert!(matches!(input.receive(&open).unwrap().as_slice(),
            [Action::Event(ChannelEvent::Capture(CaptureEvent::Open(request)))]
                if request.frames == 320 && request.generation == 1));
    }

    #[test]
    fn changing_to_a_lower_rate_keeps_the_servers_frame_count() {
        let mut input = AudioInput::default();
        input.receive(&packet(1, 2)).unwrap();
        let formats = pcm_formats(&[16000, 8000]);
        input.receive(&formats).unwrap();
        let mut open = packet(3, 9600);
        open.extend(0u32.to_le_bytes());
        open.extend_from_slice(&formats[9..27]);
        let actions = input.receive(&open).unwrap();
        let [Action::Event(ChannelEvent::Capture(CaptureEvent::Open(first)))] = actions.as_slice()
        else {
            panic!("expected capture request")
        };
        input.confirm(first.generation, true).unwrap();
        let actions = input.receive(&packet(7, 1)).unwrap();
        let [Action::Event(ChannelEvent::Capture(CaptureEvent::Open(next)))] = actions.as_slice()
        else {
            panic!("expected format change")
        };
        assert_eq!(next.frames, 9600);
        assert_eq!(next.format.sample_rate, 8000);
        assert!(
            matches!(input.confirm(next.generation, true).unwrap().as_slice(),
            [Action::Send(reply)] if *reply == packet(7,1))
        );
        assert!(
            matches!(input.samples(next.generation, &vec![0; 19200]).unwrap().as_slice(),
            [Action::Send(incoming), Action::Send(data)] if incoming == &[5] && data.len() == 19201)
        );
    }

    #[test]
    fn open_must_leave_room_for_every_negotiated_format() {
        let mut input = AudioInput::default();
        input.receive(&packet(1, 2)).unwrap();
        let mut formats = pcm_formats(&[96000, 96000]);
        let stereo = &mut formats[27..];
        stereo[2..4].copy_from_slice(&2u16.to_le_bytes());
        stereo[8..12].copy_from_slice(&384000u32.to_le_bytes());
        stereo[12..14].copy_from_slice(&4u16.to_le_bytes());
        input.receive(&formats).unwrap();
        // 72,000 frames fit in a mono packet but the same count in stereo
        // would exceed the capture device's 256 KiB limit.
        let mut open = packet(3, 72000);
        open.extend(0u32.to_le_bytes());
        open.extend_from_slice(&formats[9..27]);
        assert!(matches!(
            input.receive(&open).unwrap().as_slice(),
            [Action::Send(format), Action::Send(result)]
                if *format == packet(7, 0) && *result == packet(4, 0x80004005)
        ));
    }

    #[test]
    fn microphone_packet_counts_and_format_indices_are_bounded() {
        let mut input = negotiated();
        assert!(input.open(1, 320, false).is_err());
        assert!(input.open(0, u32::MAX, false).is_err());
        assert!(input.open(0, 0, false).is_err());
    }

    #[test]
    fn microphone_negotiates_companding_and_encodes_only_confirmed_pcm() {
        let mut input = AudioInput::default();
        input.receive(&packet(1, 2)).unwrap();
        let mut formats = packet(2, 1);
        formats.extend_from_slice(&27u32.to_le_bytes());
        formats.extend_from_slice(&7u16.to_le_bytes());
        formats.extend_from_slice(&1u16.to_le_bytes());
        formats.extend_from_slice(&8000u32.to_le_bytes());
        formats.extend_from_slice(&8000u32.to_le_bytes());
        formats.extend_from_slice(&1u16.to_le_bytes());
        formats.extend_from_slice(&8u16.to_le_bytes());
        formats.extend_from_slice(&0u16.to_le_bytes());
        input.receive(&formats).unwrap();
        let actions = input.open(0, 2, false).unwrap();
        let Action::Event(ChannelEvent::Capture(CaptureEvent::Open(request))) = actions[0] else {
            panic!("capture")
        };
        assert_eq!(
            request.format,
            AudioFormat {
                sample_rate: 8000,
                channels: 1
            }
        );
        let samples = [32124i16, -32124]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect::<Vec<_>>();
        assert!(
            input
                .samples(request.generation, &samples)
                .unwrap()
                .is_empty()
        );
        input.confirm(request.generation, true).unwrap();
        let actions = input.samples(request.generation, &samples).unwrap();
        assert!(matches!(&actions[1], Action::Send(data) if data == &[6, 0x80, 0x00]));
        assert!(
            input
                .samples(request.generation + 1, &samples)
                .unwrap()
                .is_empty()
        );
    }

    #[cfg(feature = "audio-codecs")]
    fn aac(frames: u32) -> (AudioInput, u64) {
        let mut input = AudioInput::default();
        input.receive(&packet(1, 2)).unwrap();
        let mut formats = packet(2, 1);
        formats.extend_from_slice(&27u32.to_le_bytes());
        formats.extend_from_slice(&0xa106u16.to_le_bytes());
        formats.extend_from_slice(&1u16.to_le_bytes());
        formats.extend_from_slice(&44100u32.to_le_bytes());
        formats.extend_from_slice(&8000u32.to_le_bytes());
        formats.extend_from_slice(&1u16.to_le_bytes());
        formats.extend_from_slice(&16u16.to_le_bytes());
        formats.extend_from_slice(&0u16.to_le_bytes());
        input.receive(&formats).unwrap();
        let actions = input.open(0, frames, false).unwrap();
        let Action::Event(ChannelEvent::Capture(CaptureEvent::Open(request))) = actions[0] else {
            panic!("capture")
        };
        input.confirm(request.generation, true).unwrap();
        (input, request.generation)
    }

    #[cfg(feature = "audio-codecs")]
    #[test]
    fn microphone_sends_independently_decodable_raw_aac_packets() {
        let (mut input, generation) = aac(4096);
        let actions = input.samples(generation, &[0; 4096 * 2]).unwrap();
        assert!(actions.len() >= 4);
        assert!(actions.len().is_multiple_of(2));
        let mut decoder = fdk_aac::dec::Decoder::new(fdk_aac::dec::Transport::Raw);
        decoder.config_raw(&[0x12, 0x08]).unwrap(); // AAC-LC, 44.1 kHz, mono.
        for pair in actions.as_chunks::<2>().0 {
            assert!(matches!(&pair[0], Action::Send(data) if data == &[5]));
            let Action::Send(data) = &pair[1] else {
                panic!("capture packet")
            };
            assert_eq!(data[0], 6);
            let frame = &data[1..];
            assert!(!frame.is_empty());
            assert_ne!(frame[0], 0xff);
            assert_eq!(decoder.fill(frame).unwrap(), frame.len());
            decoder.decode_frame(&mut [0; 1024]).unwrap();
            assert_eq!(decoder.stream_info().frameSize, 1024);
        }
    }

    #[cfg(feature = "audio-codecs")]
    #[test]
    fn capture_discontinuity_discards_aac_history_before_resuming() {
        let (mut input, generation) = aac(320);
        for _ in 0..6 {
            input.samples(generation, &[0x34; 640]).unwrap();
        }
        input.reset(generation);
        let (mut fresh, fresh_generation) = aac(320);
        let packets = |actions: Vec<Action>| {
            actions
                .into_iter()
                .map(|action| match action {
                    Action::Send(packet) => packet,
                    _ => panic!("capture data must only emit network packets"),
                })
                .collect::<Vec<_>>()
        };
        for _ in 0..12 {
            assert_eq!(
                packets(input.samples(generation, &[0; 640]).unwrap()),
                packets(fresh.samples(fresh_generation, &[0; 640]).unwrap())
            );
        }
    }
}
