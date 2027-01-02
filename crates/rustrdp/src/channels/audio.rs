//! MS-RDPEA: negotiated RDPSND decoding with caller-owned PCM consumption.

pub(crate) mod format;

use std::collections::BTreeMap;

use crate::{Error, Result, wire::Reader};

use super::{Action, ChannelEvent};
use format::{Decoder, WaveFormat};

const CLOSE: u8 = 1;
const WAVE: u8 = 2;
const VOLUME: u8 = 3;
const WAVE_CONFIRM: u8 = 5;
const TRAINING: u8 = 6;
const FORMATS: u8 = 7;
const QUALITY: u8 = 12;
const WAVE2: u8 = 13;
const CLIENT_VERSION: u16 = 8;
const MAX_PENDING: usize = 64;

/// An accepted signed 16-bit little-endian, interleaved PCM format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioFormat {
    /// Samples per second in each channel.
    pub sample_rate: u32,
    /// One channel for mono, two for stereo.
    pub channels: u16,
}

/// Identifies one audio block awaiting caller consumption.
///
/// Return this token to `Session::confirm_audio` after consuming or deliberately
/// discarding the corresponding samples. Tokens from an earlier session must
/// never be submitted to a new session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct AudioToken {
    sequence: u64,
    pub(super) dynamic: bool,
}

/// A complete PCM block, with no operating-system playback side effects.
#[derive(Debug, PartialEq, Eq)]
pub struct AudioSamples {
    /// The negotiated PCM encoding of `data`.
    pub format: AudioFormat,
    /// Acknowledgment identity, independent of the server's wrapping block ID.
    pub token: AudioToken,
    /// Signed 16-bit little-endian PCM samples, interleaved for stereo.
    pub data: Vec<u8>,
}

/// Playback operations performed by the application, in event order.
#[derive(Debug, PartialEq, Eq)]
pub enum AudioEvent {
    /// Consume a block, then explicitly acknowledge it.
    Samples(AudioSamples),
    /// Apply the server's channel volume settings to subsequent samples.
    Volume {
        /// Left-channel setting: zero is silence and `u16::MAX` is full volume.
        left: u16,
        /// Right-channel setting: zero is silence and `u16::MAX` is full volume.
        right: u16,
    },
    /// Finish queued playback and release its device.
    Close,
}

struct WaveInfo {
    format: usize,
    timestamp: u16,
    block: u8,
    length: usize,
    first: [u8; 4],
}

struct Confirmation {
    timestamp: u16,
    block: u8,
}

impl Confirmation {
    fn action(self, elapsed_ms: u32) -> Action {
        let mut body = Vec::with_capacity(4);
        body.extend_from_slice(&self.timestamp.wrapping_add(elapsed_ms as u16).to_le_bytes());
        body.extend_from_slice(&[self.block, 0]);
        Action::Send(pdu(WAVE_CONFIRM, &body))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlaybackState {
    Initial,
    Active(u16),
    Idle,
}

pub(super) struct Audio {
    playback: bool,
    max_message: usize,
    dynamic: bool,
    formats: Vec<WaveFormat>,
    decoder: Option<(usize, Decoder)>,
    state: PlaybackState,
    wave: Option<WaveInfo>,
    next_token: u64,
    pending: BTreeMap<AudioToken, Confirmation>,
}

impl Audio {
    pub(super) fn new(max_message: usize) -> Self {
        Self::with_playback(max_message, true)
    }

    pub(super) fn with_playback(max_message: usize, playback: bool) -> Self {
        Self {
            playback,
            max_message,
            dynamic: false,
            formats: Vec::new(),
            decoder: None,
            state: PlaybackState::Initial,
            wave: None,
            next_token: 0,
            pending: BTreeMap::new(),
        }
    }

    pub(super) fn dynamic(max_message: usize) -> Self {
        Self {
            dynamic: true,
            ..Self::new(max_message)
        }
    }

    pub(super) fn disconnected(&mut self) {
        *self = Self {
            next_token: self.next_token,
            ..Self::dynamic(self.max_message)
        };
    }

    pub(super) fn receive(&mut self, data: &[u8]) -> Result<Vec<Action>> {
        self.receive_packet(data, false)
    }

    pub(super) fn receive_packet(&mut self, data: &[u8], lossy: bool) -> Result<Vec<Action>> {
        if data.len() > self.max_message {
            return Err(Error::Limit("audio message"));
        }
        // MS-RDPEA 3.1.5: discard a malformed or out-of-sequence sound PDU.
        // Resource limits and playback backpressure still reach the caller.
        match self.receive_message(data, lossy) {
            Err(Error::Truncated | Error::Invalid(_)) => Ok(Vec::new()),
            result => result,
        }
    }

    fn receive_message(&mut self, data: &[u8], lossy: bool) -> Result<Vec<Action>> {
        // SNDWAV has no SNDPROLOG: its first four bytes are zero padding and
        // replace the four samples bytes carried by the preceding SNDWAVINFO.
        // MS-RDPEA 2.1: the unreliable DVC carries samples only. A late
        // datagram must not consume state belonging to a reliable split WAVE.
        if lossy && (data.first() != Some(&WAVE2) || self.state != PlaybackState::Active(8)) {
            return Ok(Vec::new());
        }
        // MS-RDPEA 3.2.5.2.1.1: abandon an incomplete block when a new PDU arrives.
        if !lossy
            && let Some(wave) = self.wave.take()
            && data.starts_with(&[0; 4])
        {
            if data.len() != wave.length {
                return Err(Error::Invalid("audio wave continuation"));
            }
            let mut pcm = data.to_vec();
            pcm[..4].copy_from_slice(&wave.first);
            return self.samples(
                wave.format,
                Some(Confirmation {
                    timestamp: wave.timestamp,
                    block: wave.block,
                }),
                pcm,
            );
        }
        self.receive_pdu(data, lossy)
    }

    fn receive_pdu(&mut self, data: &[u8], lossy: bool) -> Result<Vec<Action>> {
        let mut reader = Reader::new(data);
        let kind = reader.u8()?;
        // After CLOSE or a formats reply without ALIVE, only training and
        // a fresh formats exchange can proceed (MS-RDPEA 3.2.5 and 3.3.5.2).
        match self.state {
            PlaybackState::Initial if kind != FORMATS => return Ok(Vec::new()),
            PlaybackState::Idle if !matches!(kind, TRAINING | FORMATS) => return Ok(Vec::new()),
            _ => {}
        }
        reader.skip(1)?;
        let size = usize::from(reader.u16_le()?);
        if kind == WAVE {
            self.wave_info(reader, size)?;
            return Ok(Vec::new());
        }
        if size != reader.remaining_len() {
            return Err(Error::Invalid("audio PDU length"));
        }
        self.receive_body(kind, reader, lossy)
    }

    fn wave_info(&mut self, mut reader: Reader<'_>, size: usize) -> Result<()> {
        if size < 12 || reader.remaining_len() != 12 {
            return Err(Error::Invalid("audio wave info"));
        }
        let timestamp = reader.u16_le()?;
        let format = self.format(reader.u16_le()?)?;
        let block = reader.u8()?;
        reader.skip(3)?;
        let first = reader.take(4)?.try_into().map_err(|_| Error::Truncated)?;
        let length = size - 8;
        self.validate_samples(format, length)?;
        self.wave = Some(WaveInfo {
            format,
            timestamp,
            block,
            length,
            first,
        });
        Ok(())
    }

    fn receive_body(
        &mut self,
        kind: u8,
        mut reader: Reader<'_>,
        lossy: bool,
    ) -> Result<Vec<Action>> {
        match kind {
            FORMATS => self.negotiate(reader),
            TRAINING => {
                let fields = reader.take(4)?;
                // wPackSize is echoed, not used as an allocation size.
                Ok(vec![Action::Send(pdu(TRAINING, fields))])
            }
            WAVE2 => {
                if self.state != PlaybackState::Active(8) {
                    return Err(Error::Invalid("audio wave2 version"));
                }
                let timestamp = reader.u16_le()?;
                let format = self.format(reader.u16_le()?)?;
                let block = reader.u8()?;
                reader.skip(7)?; // Padding and the optional audio/video clock.
                self.validate_samples(format, reader.remaining_len())?;
                self.samples(
                    format,
                    (!lossy).then_some(Confirmation { timestamp, block }),
                    reader.remaining().to_vec(),
                )
            }
            VOLUME => {
                let left = reader.u16_le()?;
                let right = reader.u16_le()?;
                reader.finish()?;
                Ok(vec![Action::Event(ChannelEvent::Audio(
                    AudioEvent::Volume { left, right },
                ))])
            }
            CLOSE => {
                reader.finish()?;
                self.state = PlaybackState::Idle;
                self.formats.clear();
                self.decoder = None;
                Ok(vec![Action::Event(ChannelEvent::Audio(AudioEvent::Close))])
            }
            // UDP, encryption and pitch are not advertised. Ignore unsolicited
            // optional messages as required by MS-RDPEA 3.1.5.
            _ => Ok(Vec::new()),
        }
    }

    pub(super) fn confirm(&mut self, token: AudioToken, elapsed_ms: u32) -> Result<Vec<Action>> {
        let Some(confirmation) = self.pending.remove(&token) else {
            // A new FORMATS sequence cancels queued playback. Its in-flight
            // worker completions must not acknowledge newer server blocks.
            return Ok(Vec::new());
        };
        Ok(vec![confirmation.action(elapsed_ms)])
    }

    fn negotiate(&mut self, mut reader: Reader<'_>) -> Result<Vec<Action>> {
        reader.skip(14)?; // Server flags, volume, pitch and UDP port are unused.
        let count = usize::from(reader.u16_le()?);
        reader.skip(1)?;
        let version = reader.u16_le()?;
        reader.skip(1)?;
        if version < 2 {
            return Err(Error::Invalid("audio protocol version"));
        }
        let (formats, encoded) = WaveFormat::negotiate(&mut reader, count, |_| true)?;
        reader.finish()?;
        // MS-RDPEA 3.1.1.1: each endpoint reports its own version. Only
        // features supported by both endpoints can be used for this stream.
        let version = version.min(CLIENT_VERSION);
        let mut body = Vec::with_capacity(20 + encoded.len());
        // MS-RDPEA 2.2.2.2: formats describe codec support. ALIVE controls
        // delivery, including when RDPDR requires RDPSND on a muted session.
        let alive = self.playback && !formats.is_empty();
        let flags = 2 | u32::from(alive); // VOLUME and optionally ALIVE
        let volume = if alive { u32::MAX } else { 0 };
        body.extend_from_slice(&flags.to_le_bytes());
        body.extend_from_slice(&volume.to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes());
        body.extend_from_slice(&0u16.to_be_bytes()); // No separate legacy UDP port.
        body.extend_from_slice(&(formats.len() as u16).to_le_bytes());
        body.push(0);
        body.extend_from_slice(&CLIENT_VERSION.to_le_bytes());
        body.push(0);
        body.extend_from_slice(&encoded);
        let mut actions = Vec::new();
        if matches!(self.state, PlaybackState::Active(_)) {
            actions.push(Action::Event(ChannelEvent::Audio(AudioEvent::Close)));
        }
        self.pending.clear();
        self.wave = None;
        self.formats = formats;
        self.decoder = None;
        self.state = if alive {
            PlaybackState::Active(version)
        } else {
            PlaybackState::Idle
        };
        actions.push(Action::Send(pdu(FORMATS, &body)));
        if version >= 6 {
            actions.push(Action::Send(pdu(QUALITY, &[2, 0, 0, 0])));
        }
        if self.playback && self.formats.is_empty() {
            actions.push(Action::Event(ChannelEvent::RequestRejected(
                Error::Unsupported("audio format"),
            )));
        }
        Ok(actions)
    }

    fn format(&self, index: u16) -> Result<usize> {
        let index = usize::from(index);
        if index < self.formats.len() {
            Ok(index)
        } else {
            Err(Error::Invalid("audio format index"))
        }
    }

    fn validate_samples(&self, index: usize, length: usize) -> Result<()> {
        self.formats[index].validate_packet(length, self.max_message)
    }

    fn samples(
        &mut self,
        index: usize,
        confirmation: Option<Confirmation>,
        data: Vec<u8>,
    ) -> Result<Vec<Action>> {
        self.validate_samples(index, data.len())?;
        if confirmation.is_some() && self.pending.len() >= MAX_PENDING {
            return Err(Error::Backpressure);
        }
        let format = self.formats[index];
        let data = match self.decode_samples(index, data) {
            Ok(data) => data,
            Err(error) => {
                // A bad optional audio block must not tear down the desktop.
                // Discard decoder history, acknowledge the skipped block so the
                // server can continue, and surface a nonfatal channel warning.
                self.decoder = None;
                let mut actions = Vec::new();
                if let Some(confirmation) = confirmation {
                    actions.push(confirmation.action(0));
                }
                actions.push(Action::Event(ChannelEvent::RequestRejected(error)));
                return Ok(actions);
            }
        };
        self.next_token = self
            .next_token
            .checked_add(1)
            .ok_or(Error::Limit("audio sequence"))?;
        let token = AudioToken {
            sequence: self.next_token,
            dynamic: self.dynamic,
        };
        // MS-RDPEA 2.2.3.8: no Wave Confirm on unreliable UDP.
        if let Some(confirmation) = confirmation {
            self.pending.insert(token, confirmation);
        }
        // A transport packet may end part-way through an AAC frame. The bytes
        // are now owned by the bounded decoder buffer and can be acknowledged.
        if data.is_empty() {
            return self.confirm(token, 0);
        }
        Ok(vec![Action::Event(ChannelEvent::Audio(
            AudioEvent::Samples(AudioSamples {
                format: format.pcm,
                token,
                data,
            }),
        ))])
    }

    fn decode_samples(&mut self, index: usize, data: Vec<u8>) -> Result<Vec<u8>> {
        if self
            .decoder
            .as_ref()
            .is_none_or(|(previous, _)| *previous != index)
        {
            self.decoder = Some((index, Decoder::new(self.formats[index])?));
        }
        let (_, decoder) = self
            .decoder
            .as_mut()
            .ok_or(Error::Invalid("audio decoder"))?;
        decoder.decode(data, self.max_message)
    }
}

fn pdu(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut data = Vec::with_capacity(body.len() + 4);
    data.extend_from_slice(&[kind, 0]);
    data.extend_from_slice(&(body.len() as u16).to_le_bytes());
    data.extend_from_slice(body);
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format(tag: u16, channels: u16, rate: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&tag.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
        bytes.extend_from_slice(&(channels * 2).to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes
    }

    fn formats(entries: &[Vec<u8>]) -> Vec<u8> {
        let mut body = vec![0; 14];
        body.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        body.extend_from_slice(&[0, 8, 0, 0]);
        for format in entries {
            body.extend_from_slice(format);
        }
        pdu(FORMATS, &body)
    }

    fn ready() -> Audio {
        let mut audio = Audio::new(65539);
        audio.receive(&formats(&[format(1, 2, 48000)])).unwrap();
        audio
    }

    fn take_samples(actions: Vec<Action>) -> AudioSamples {
        match actions.into_iter().next().unwrap() {
            Action::Event(ChannelEvent::Audio(AudioEvent::Samples(samples))) => samples,
            _ => panic!("expected samples"),
        }
    }

    fn wave2(index: u16, timestamp: u16, block: u8, samples: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&timestamp.to_le_bytes());
        body.extend_from_slice(&index.to_le_bytes());
        body.extend_from_slice(&[block, 1, 2, 3]);
        body.extend_from_slice(&12345u32.to_le_bytes());
        body.extend_from_slice(samples);
        pdu(WAVE2, &body)
    }

    #[test]
    fn device_redirection_pairs_rdpsnd_without_enabling_playback() {
        use crate::{Channel, ClientConfig, channels::Channels};
        let config = ClientConfig {
            audio_output: crate::AudioOutput::Off,
            #[cfg(not(feature = "enterprise"))]
            shared_drives: vec!["SHARE".into()],
            #[cfg(feature = "enterprise")]
            peripherals: vec![crate::Peripheral::SmartCard],
            ..Default::default()
        };
        let mut channels = Channels::new(
            &[Channel {
                id: 1004,
                name: "rdpsnd".into(),
            }],
            &config,
            1600,
        )
        .unwrap();
        let pcm = format(1, 2, 48000);
        let offer = formats(&[format(1, 6, 48000), pcm.clone()]);
        let events = channels
            .receive_parts(1004, offer.len(), 3, &offer)
            .unwrap();
        let [
            ChannelEvent::Send { data, .. },
            ChannelEvent::Send { data: quality, .. },
        ] = &events[..]
        else {
            panic!("expected formats and quality");
        };
        assert_eq!(&data[26..28], &1u16.to_le_bytes());
        assert_eq!(&data[32..], pcm);
        assert_eq!(&data[12..16], &2u32.to_le_bytes()); // VOLUME, no ALIVE
        assert_eq!(&data[16..20], &[0; 4]);
        assert_eq!(quality[8], QUALITY);
        for message in [
            wave2(0, 1, 1, &[1; 4]),
            pdu(VOLUME, &[255; 4]),
            pdu(CLOSE, &[]),
        ] {
            assert!(
                channels
                    .receive_parts(1004, message.len(), 3, &message)
                    .unwrap()
                    .is_empty()
            );
        }
        let training = pdu(TRAINING, &[1, 0, 8, 0]);
        assert!(
            matches!(channels.receive_parts(1004, training.len(), 3, &training).unwrap().as_slice(),
            [ChannelEvent::Send {data,..}] if data[8..] == training)
        );
    }

    #[test]
    fn no_common_audio_format_does_not_advertise_a_live_stream() {
        let mut audio = Audio::new(65539);
        let actions = audio.receive(&formats(&[format(1, 6, 48000)])).unwrap();
        let [
            Action::Send(reply),
            Action::Send(_),
            Action::Event(ChannelEvent::RequestRejected(_)),
        ] = &actions[..]
        else {
            panic!("expected a refusal after formats and quality");
        };
        assert_eq!(reply[4] & 1, 0);
        assert_eq!(&reply[18..20], &[0; 2]);
        assert_eq!(reply.len(), 24);
        let actions = audio.receive(&formats(&[format(1, 2, 48000)])).unwrap();
        assert!(matches!(&actions[..], [Action::Send(reply), Action::Send(_)] if reply[4]==3));
        let wave = wave2(0, 10, 1, &[2; 4]);
        assert_eq!(take_samples(audio.receive(&wave).unwrap()).data, [2; 4]);
    }

    #[test]
    fn playback_dvcs_share_formats_but_only_confirm_reliable_waves() {
        use crate::multitransport::TransportProtocol::Lossy;
        use crate::{Channel, ClientConfig, channels::Channels};
        let config = ClientConfig {
            audio_output: crate::AudioOutput::Client,
            ..Default::default()
        };
        let mut channels = Channels::new(
            &[
                Channel {
                    id: 1004,
                    name: "drdynvc".into(),
                },
                Channel {
                    id: 1005,
                    name: "rdpsnd".into(),
                },
            ],
            &config,
            1600,
        )
        .unwrap();
        let receive = |channels: &mut Channels, bytes: &[u8]| {
            channels.receive_parts(1004, bytes.len(), 3, bytes).unwrap()
        };
        receive(&mut channels, &[0x50, 0, 1, 0]);
        for open in [
            b"\x10\x03AUDIO_PLAYBACK_DVC\0".as_slice(),
            b"\x10\x04AUDIO_PLAYBACK_LOSSY_DVC\0",
        ] {
            assert!(
                matches!(receive(&mut channels,open).as_slice(),[ChannelEvent::Send {data,..}] if data[10..] == [0;4])
            );
        }
        channels.tunnel_ready(Lossy, true).unwrap();
        let mut sync = vec![0x80, 0, 18, 0, 0, 0, 3, 0, 1, 0];
        sync.extend(Lossy.tunnel_type().to_le_bytes());
        sync.extend([1, 0, 4, 0, 0, 0]);
        receive(&mut channels, &sync);
        let packet = |id, data: Vec<u8>| [vec![0x30, id], data].concat();
        let wave = |id, block| packet(id, wave2(0, 12, block, &[1, 2, 3, 4]));
        assert!(
            channels
                .receive_tunnel(Lossy, &wave(4, 0))
                .unwrap()
                .is_empty()
        );
        let negotiate = packet(3, formats(&[format(1, 2, 48000)]));
        let actions = receive(&mut channels, &negotiate);
        assert!(
            matches!(&actions[..], [ChannelEvent::Send{data,..},ChannelEvent::Send{..}] if data[8..11] == [0x30,3,FORMATS])
        );
        let play = |channels: &mut Channels, id, n| {
            let events = if id == 4 {
                channels.receive_tunnel(Lossy, &wave(id, n)).unwrap()
            } else {
                receive(channels, &wave(id, n))
            };
            let [ChannelEvent::Audio(AudioEvent::Samples(samples))] = events.as_slice() else {
                panic!("audio samples")
            };
            assert_eq!(samples.data, [1, 2, 3, 4]);
            samples.token
        };
        let reliable = play(&mut channels, 3, 1);
        let lossy = play(&mut channels, 4, 2);
        assert!(channels.confirm_audio(lossy, 1).unwrap().is_empty());
        assert!(
            matches!(channels.confirm_audio(reliable, 7).unwrap().as_slice(),
            [ChannelEvent::Send{channel_id:1004,data}] if data[8..] == [0x30,3,5,0,4,0,19,0,1,0])
        );
        let stale = play(&mut channels, 3, 3);
        receive(&mut channels, &[0x40, 3]);
        assert!(channels.confirm_audio(stale, 1).unwrap().is_empty());
        assert!(
            channels
                .receive_tunnel(Lossy, &wave(4, 4))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn negotiation_filters_formats_and_indexes_the_client_list() {
        let mut audio = Audio::new(65539);
        let actions = audio
            .receive(&formats(&[
                format(7, 2, 48000),
                format(1, 1, 16000),
                format(1, 6, 48000),
            ]))
            .unwrap();
        let Action::Send(response) = &actions[0] else {
            panic!("expected formats")
        };
        assert_eq!(response[0], FORMATS);
        assert_eq!(&response[18..20], &1u16.to_le_bytes());
        assert_eq!(&response[24..], format(1, 1, 16000));
        let samples = take_samples(audio.receive(&wave2(0, 5, 7, &[1, 2])).unwrap());
        assert_eq!(
            samples.format,
            AudioFormat {
                channels: 1,
                sample_rate: 16000
            }
        );
        assert!(audio.receive(&wave2(1, 5, 8, &[1, 2])).unwrap().is_empty());
    }

    #[test]
    fn legacy_wave_restores_the_first_four_bytes_and_waits_for_consumption() {
        let mut audio = ready();
        let info = [WAVE, 55, 16, 0, 0xfa, 0xff, 0, 0, 9, 4, 5, 6, 1, 2, 3, 4];
        assert!(audio.receive(&info).unwrap().is_empty());
        let samples = take_samples(audio.receive(&[0, 0, 0, 0, 5, 6, 7, 8]).unwrap());
        assert_eq!(samples.data, [1, 2, 3, 4, 5, 6, 7, 8]);
        let actions = audio.confirm(samples.token, 10).unwrap();
        let Action::Send(ack) = &actions[0] else {
            panic!("expected ack")
        };
        assert_eq!(ack, &[WAVE_CONFIRM, 0, 4, 0, 4, 0, 9, 0]);
        assert!(audio.confirm(samples.token, 10).unwrap().is_empty());
    }

    #[test]
    fn compressed_playback_uses_the_negotiated_wire_format_and_pcm_output() {
        let mut audio = Audio::new(65536);
        let mut mulaw = format(7, 1, 16000);
        mulaw[8..12].copy_from_slice(&16000u32.to_le_bytes());
        mulaw[12..14].copy_from_slice(&1u16.to_le_bytes());
        mulaw[14..16].copy_from_slice(&8u16.to_le_bytes());
        let actions = audio.receive(&formats(&[mulaw.clone()])).unwrap();
        let Action::Send(response) = &actions[0] else {
            panic!("formats response")
        };
        assert_eq!(&response[24..], mulaw);
        let samples = take_samples(audio.receive(&wave2(0, 10, 2, &[0x80, 0x00])).unwrap());
        assert_eq!(
            samples.data,
            [32124i16, -32124]
                .into_iter()
                .flat_map(i16::to_le_bytes)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            samples.format,
            AudioFormat {
                sample_rate: 16000,
                channels: 1
            }
        );
        assert_eq!(audio.confirm(samples.token, 5).unwrap().len(), 1);
    }

    #[test]
    #[cfg(feature = "audio-codecs")]
    fn legacy_wave_reassembles_microsoft_raw_aac_before_decoding() {
        let mut audio = Audio::new(65536);
        audio
            .receive(&formats(&[format(0xa106, 1, 44100)]))
            .unwrap();
        let info = [
            WAVE, 0, 12, 0, 10, 0, 0, 0, 7, 0, 0, 0, 0x00, 0xc8, 0x00, 0x07,
        ];
        assert!(audio.receive(&info).unwrap().is_empty());
        let samples = take_samples(audio.receive(&[0; 4]).unwrap());
        assert_eq!(samples.data.len(), 2048);
        let confirmation = audio.confirm(samples.token, 2).unwrap();
        assert!(matches!(&confirmation[0], Action::Send(data)
            if data == &[WAVE_CONFIRM, 0, 4, 0, 12, 0, 7, 0]));
    }

    #[test]
    #[cfg(feature = "audio-codecs")]
    fn malformed_aac_is_acknowledged_without_ending_the_channel() {
        for malformed in [&[0xff; 9][..], &[0x00][..]] {
            let mut audio = Audio::new(65536);
            audio
                .receive(&formats(&[format(0xa106, 1, 44100)]))
                .unwrap();
            let actions = audio.receive(&wave2(0, 10, 3, malformed)).unwrap();
            assert!(
                actions.iter().any(|action| matches!(
                    action,
                    Action::Event(ChannelEvent::RequestRejected(_))
                ))
            );
            assert!(
                actions
                    .iter()
                    .any(|action| matches!(action, Action::Send(data)
            if data == &[WAVE_CONFIRM, 0, 4, 0, 10, 0, 3, 0]))
            );
            assert!(audio.pending.is_empty());
            let samples = take_samples(
                audio
                    .receive(&wave2(0, 20, 4, &[0x00, 0xc8, 0x00, 0x07]))
                    .unwrap(),
            );
            assert_eq!(samples.data, vec![0; 2048]);
            assert_eq!(audio.confirm(samples.token, 1).unwrap().len(), 1);
        }
    }

    #[test]
    fn training_echoes_fields_without_returning_training_payload() {
        let mut audio = ready();
        let actions = audio
            .receive(&pdu(TRAINING, &[10, 20, 12, 0, 1, 2, 3, 4]))
            .unwrap();
        let Action::Send(response) = &actions[0] else {
            panic!("expected confirm")
        };
        assert_eq!(response, &[TRAINING, 0, 4, 0, 10, 20, 12, 0]);
    }

    #[test]
    fn close_drains_queued_audio_and_waits_for_new_formats_on_both_transports() {
        for mut audio in [Audio::new(65539), Audio::dynamic(65539)] {
            let list = formats(&[format(1, 2, 48000)]);
            let wave = wave2(0, 12, 3, &[1, 2, 3, 4]);
            audio.receive(&list).unwrap();
            let pending = take_samples(audio.receive(&wave).unwrap());
            assert!(matches!(
                audio.receive(&pdu(CLOSE, &[])).unwrap().as_slice(),
                [Action::Event(ChannelEvent::Audio(AudioEvent::Close))]
            ));
            assert!(audio.receive(&wave).unwrap().is_empty());
            assert!(audio.receive_packet(&wave, true).unwrap().is_empty());
            assert!(audio.receive(&pdu(VOLUME, &[0; 4])).unwrap().is_empty());
            assert!(audio.receive(&pdu(CLOSE, &[])).unwrap().is_empty());
            assert_eq!(audio.confirm(pending.token, 7).unwrap().len(), 1);
            let training = pdu(TRAINING, &[1, 0, 0, 0]);
            assert!(matches!(audio.receive(&training).unwrap().as_slice(),
                [Action::Send(reply)] if reply == &training));
            assert!(matches!(
                audio.receive(&list).unwrap().as_slice(),
                [Action::Send(_), Action::Send(_)]
            ));
            assert_eq!(
                take_samples(audio.receive(&wave).unwrap()).data,
                [1, 2, 3, 4]
            );
        }
    }

    #[test]
    fn missing_split_wave_payload_does_not_swallow_the_next_block_or_close() {
        let mut audio = ready();
        let info = [WAVE, 0, 16, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 2, 3, 4];
        audio.receive(&info).unwrap();
        let next = wave2(0, 5, 2, &[4, 3, 2, 1]);
        assert_eq!(
            take_samples(audio.receive(&next).unwrap()).data,
            [4, 3, 2, 1]
        );
        audio.receive(&info).unwrap();
        assert!(matches!(
            audio.receive(&pdu(CLOSE, &[])).unwrap().as_slice(),
            [Action::Event(ChannelEvent::Audio(AudioEvent::Close))]
        ));
        assert!(audio.receive(&[0; 8]).unwrap().is_empty());
    }

    #[test]
    fn renegotiation_does_not_acknowledge_a_new_block_with_an_old_token() {
        let mut audio = ready();
        let old = take_samples(audio.receive(&wave2(0, 5, 1, &[0; 4])).unwrap());
        audio.receive(&formats(&[format(1, 2, 48000)])).unwrap();
        let new = take_samples(audio.receive(&wave2(0, 5, 1, &[0; 4])).unwrap());
        assert_ne!(old.token, new.token);
        assert!(audio.confirm(old.token, 2).unwrap().is_empty());
        assert_eq!(audio.confirm(new.token, 2).unwrap().len(), 1);
    }

    #[test]
    fn client_reports_its_own_version_without_enabling_newer_server_features() {
        let mut audio = Audio::new(65539);
        let mut offer = formats(&[format(1, 2, 48000)]);
        offer[21..23].copy_from_slice(&5u16.to_le_bytes());
        let actions = audio.receive(&offer).unwrap();
        let [Action::Send(reply)] = actions.as_slice() else {
            panic!("version 5 cannot receive a quality mode PDU");
        };
        assert_eq!(&reply[21..23], &8u16.to_le_bytes());
        assert!(audio.receive(&wave2(0, 5, 1, &[0; 4])).unwrap().is_empty());
    }

    #[test]
    fn playback_can_choose_a_format_beyond_the_first_256_server_entries() {
        let mut audio = Audio::new(65539);
        let mut offered = vec![format(0x1234, 1, 16000); 256];
        let pcm = format(1, 1, 16000);
        offered.push(pcm.clone());
        assert!(
            matches!(audio.receive(&formats(&offered)).unwrap().as_slice(),
            [Action::Send(reply), Action::Send(_)] if reply[18..20] == [1, 0] && reply[24..] == pcm)
        );
        let samples = take_samples(audio.receive(&wave2(0, 1, 1, &[1, 2])).unwrap());
        assert_eq!(samples.data, [1, 2]);
    }

    #[test]
    fn invalid_version_and_format_count_leave_active_playback_untouched() {
        let mut audio = ready();
        let mut no_version = formats(&[]);
        no_version[21..23].fill(0);
        let mut impossible_count = formats(&[]);
        impossible_count[18..20].fill(0xff);
        for malformed in [no_version, impossible_count] {
            assert!(audio.receive(&malformed).unwrap().is_empty());
            let wave = wave2(0, 0, 1, &[0; 4]);
            assert_eq!(take_samples(audio.receive(&wave).unwrap()).data, [0; 4]);
        }
    }

    #[test]
    fn malformed_or_out_of_sequence_audio_does_not_interrupt_playback() {
        let mut audio = Audio::new(65539);
        let info = [WAVE, 0, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4];
        assert!(audio.receive(&info).unwrap().is_empty());
        let mut list = formats(&[format(1, 2, 48000)]);
        audio.receive(&list).unwrap();
        list.pop();
        for packet in [
            &wave2(0, 0, 0, &[1, 2])[..],
            &[WAVE2, 0, 0, 0, 1],
            &info[..15],
            &[WAVE, 0, 11, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4],
            &info,
            &[0; 4],
            &list,
        ] {
            assert!(audio.receive(packet).unwrap().is_empty());
        }
        let samples = take_samples(audio.receive(&wave2(0, 0, 1, &[1, 2, 3, 4])).unwrap());
        assert_eq!(samples.data, [1, 2, 3, 4]);
    }

    #[test]
    fn outstanding_acknowledgments_are_bounded() {
        let mut audio = ready();
        for block in 0..MAX_PENDING {
            audio.receive(&wave2(0, 0, block as u8, &[0; 4])).unwrap();
        }
        assert!(matches!(
            audio.receive(&wave2(0, 0, 99, &[0; 4])),
            Err(Error::Backpressure)
        ));
    }
}
