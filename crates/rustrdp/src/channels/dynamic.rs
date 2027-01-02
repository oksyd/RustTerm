use crate::{
    ClientConfig, Error, Limits, Result,
    multitransport::{SoftSync, TransportProtocol},
    wire::Reader,
    zgfx::LiteDecoder,
};
use std::{borrow::Cow, collections::BTreeMap};

#[cfg(feature = "graphics")]
use super::video::{Video, VideoChannel};

use super::{
    Action, ChannelEvent, Fragment, LayoutRequest,
    audio::{Audio, AudioEvent, AudioToken},
    audio_input::{AudioInput, CaptureEvent},
    display::DisplayControl,
    rdpei::{DigitizerInput, TouchInput},
};

const DISPLAY_NAME: &[u8] = b"Microsoft::Windows::RDS::DisplayControl\0";
const GRAPHICS_NAME: &[u8] = b"Microsoft::Windows::RDS::Graphics\0";
const MAX_DVC_PDU: usize = 1600;
// MS-RDPEDYC 2.2.3 requires DATA_FIRST above this payload size for every ID width.
const MAX_STANDALONE_DATA: usize = 1590;
const CHANNEL_NOT_FOUND: u32 = 0x8007_0490;

/// One instance of a caller-registered channel, identified by its live server ID.
#[derive(Debug, PartialEq, Eq)]
pub enum DynamicChannelEvent {
    /// Creation accepted for a registered name. Several instances can coexist.
    Opened {
        /// Channel ID for replies.
        id: u32,
        /// Name matching a configured listener.
        name: String,
    },
    /// One complete message, after decompression and fragment reassembly.
    Data {
        /// Channel ID.
        id: u32,
        /// Message payload without the DVC header.
        data: Vec<u8>,
    },
    /// All resources for this channel must be released.
    Closed {
        /// Retired channel ID. A later open can reuse this value.
        id: u32,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    External,
    Echo,
    Display,
    Audio,
    Playback,
    LossyPlayback,
    Graphics,
    #[cfg(feature = "graphics")]
    Video(VideoChannel),
    Touch,
}

impl Kind {
    fn accepts_lossy(self) -> bool {
        match self {
            Self::LossyPlayback => true,
            #[cfg(feature = "graphics")]
            Self::Video(VideoChannel::Data) => true,
            _ => false,
        }
    }

    fn unexpected_transport(self, origin: Option<TransportProtocol>) -> Error {
        // Use static labels only. Listener names and payloads are server data.
        macro_rules! mismatch {
            ($name:literal) => {
                Error::Invalid(match origin {
                    None => concat!($name, " DVC received on unexpected TCP transport"),
                    Some(TransportProtocol::Reliable) => {
                        concat!($name, " DVC received on unexpected UDP-R transport")
                    }
                    Some(TransportProtocol::Lossy) => {
                        concat!($name, " DVC received on unexpected UDP-L transport")
                    }
                })
            };
        }
        match self {
            Self::External => mismatch!("application"),
            Self::Echo => mismatch!("echo"),
            Self::Display => mismatch!("display control"),
            Self::Audio => mismatch!("audio input"),
            Self::Playback => mismatch!("audio playback"),
            Self::LossyPlayback => mismatch!("lossy audio playback"),
            Self::Graphics => mismatch!("graphics"),
            #[cfg(feature = "graphics")]
            Self::Video(_) => mismatch!("video"),
            Self::Touch => mismatch!("touch"),
        }
    }
}

struct Channel {
    id: u32,
    kind: Kind,
    fragment: Option<Fragment>,
    decoder: LiteDecoder,
    incoming: Option<TransportProtocol>,
    outgoing: Option<TransportProtocol>,
}

struct DataBlock<'a> {
    first: Option<usize>,
    compressed: bool,
    data: &'a [u8],
}

impl DataBlock<'_> {
    fn validate(&self, maximum: usize) -> Result<()> {
        let Self {
            first,
            compressed,
            data,
        } = *self;
        if first.is_some_and(|length| length > maximum) || (!compressed && data.len() > maximum) {
            return Err(Error::Limit("dynamic channel message"));
        }
        if first.is_some_and(|length| data.is_empty() || (!compressed && length < data.len())) {
            return Err(Error::Invalid("dynamic channel first fragment"));
        }
        Ok(())
    }
}

impl Channel {
    fn assemble<'a>(
        &mut self,
        block: DataBlock<'a>,
        origin: Option<TransportProtocol>,
        maximum: usize,
    ) -> Result<Option<Cow<'a, [u8]>>> {
        let DataBlock {
            first,
            compressed,
            data,
        } = block;
        if self.incoming != origin {
            return Err(self.kind.unexpected_transport(origin));
        }
        // MS-RDPEDYC 2.2.3: the length covers the original bytes. Only
        // compressed PDUs participate in this channel's RDP8-Lite history.
        let data = if compressed {
            if first.is_some() && self.fragment.is_some() {
                return Err(Error::Invalid("dynamic channel first fragment"));
            }
            match &self.fragment {
                Some(part) => self
                    .decoder
                    .decode_continuation(data, part.length - part.data.len())?,
                None => self
                    .decoder
                    .decode(data, first.unwrap_or(MAX_STANDALONE_DATA.min(maximum)))?,
            }
        } else {
            Cow::Borrowed(data)
        };
        reassemble(&mut self.fragment, first, data)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TunnelState {
    Direct,
    WaitingForSync,
    Synchronized,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Framing {
    Plain,
    Lite,
    FreeRdpV1,
}

pub(super) struct DynamicChannels {
    limits: Limits,
    version: u16,
    compress: bool,
    pub(super) freerdp_framing: bool,
    channels: Vec<Channel>,
    listeners: Vec<String>,
    display: DisplayControl,
    audio: AudioInput,
    playback: Option<Audio>,
    #[cfg(feature = "graphics")]
    video: Option<Video>,
    touch: Option<TouchInput>,
    display_enabled: bool,
    audio_enabled: bool,
    graphics_enabled: bool,
    tunnels: BTreeMap<TransportProtocol, TunnelState>,
}

impl DynamicChannels {
    pub(super) fn new(limits: Limits) -> Self {
        Self {
            limits,
            version: 0,
            compress: false,
            freerdp_framing: false,
            channels: Vec::new(),
            listeners: Vec::new(),
            display: DisplayControl::new(limits),
            audio: AudioInput::default(),
            playback: None,
            #[cfg(feature = "graphics")]
            video: None,
            touch: None,
            display_enabled: true,
            audio_enabled: false,
            graphics_enabled: false,
            tunnels: BTreeMap::new(),
        }
    }

    pub(super) fn configure(&mut self, config: &ClientConfig) {
        self.listeners.clone_from(&config.dynamic_channels);
        self.display
            .configure(&config.monitors, config.primary_scale());
        self.display_enabled = config.dynamic_resolution;
        self.audio_enabled = config.audio_input;
        self.playback = config
            .audio_output
            .local()
            .then(|| Audio::dynamic(self.limits.max_channel_message));
        self.compress = config.bulk_compression.is_some();
        self.touch = (config.touch_max_contacts != 0 || config.pen_input).then(|| {
            let mut input = TouchInput::new(config.touch_max_contacts);
            input.pen_enabled = config.pen_input;
            input
        });
        self.graphics_enabled = config.graphics_pipeline && cfg!(feature = "graphics");
        #[cfg(feature = "graphics")]
        {
            self.video = (self.graphics_enabled && config.allow_lossy_bitmaps)
                .then(|| Video::new(config.limits, config.avc_decoder));
        }
    }

    fn channel_id(&self, kind: Kind) -> Option<u32> {
        self.channels
            .iter()
            .find(|channel| channel.kind == kind)
            .map(|channel| channel.id)
    }

    pub(super) fn receive(&mut self, data: &[u8]) -> Result<Vec<Action>> {
        self.receive_from(data, None)
    }

    pub(super) fn receive_tunnel(
        &mut self,
        protocol: TransportProtocol,
        data: &[u8],
    ) -> Result<Vec<Action>> {
        if !self.tunnels.contains_key(&protocol) {
            return Err(Error::Invalid("dynamic channel on unavailable tunnel"));
        }
        self.receive_from(data, Some(protocol))
    }

    fn receive_from(
        &mut self,
        data: &[u8],
        origin: Option<TransportProtocol>,
    ) -> Result<Vec<Action>> {
        if data.first().is_some_and(|byte| byte >> 4 == 8) {
            if origin.is_some() {
                return Err(Error::Invalid("soft-sync outside TCP"));
            }
            return self.soft_sync(data);
        }
        if data.len() > MAX_DVC_PDU {
            return Err(Error::Limit("dynamic channel PDU"));
        }
        let mut reader = Reader::new(data);
        let header = reader.u8()?;
        let command = header >> 4;
        let selector = header & 3;
        if origin == Some(TransportProtocol::Lossy) && !matches!(command, 1 | 3 | 4) {
            return Err(Error::Invalid(
                "fragment or compression on lossy dynamic channel",
            ));
        }
        if command == 5 {
            return self.capabilities(selector, reader, origin);
        }
        if self.version == 0 {
            return Err(Error::Invalid("dynamic channel before capabilities"));
        }
        self.channel_pdu(header, reader, origin)
    }

    fn capabilities(
        &mut self,
        selector: u8,
        mut reader: Reader<'_>,
        origin: Option<TransportProtocol>,
    ) -> Result<Vec<Action>> {
        if self.version != 0 || selector != 0 || reader.u8()? != 0 {
            return Err(Error::Invalid("dynamic channel capabilities"));
        }
        let version = reader.u16_le()?;
        match version {
            1 => {}
            2 | 3 => reader.skip(8)?,
            _ => return Err(Error::Unsupported("dynamic channel version")),
        }
        reader.finish()?;
        // MS-RDPEDYC 3.2.3.1: advertise our maximum, but only use
        // compression when the server also supports version 3.
        self.version = version;
        Ok(vec![control(vec![0x50, 0, 3, 0], origin)])
    }

    fn channel_pdu(
        &mut self,
        header: u8,
        mut reader: Reader<'_>,
        origin: Option<TransportProtocol>,
    ) -> Result<Vec<Action>> {
        let command = header >> 4;
        let id = variable(&mut reader, header & 3)?;
        if command == 1 {
            return self.create(id, reader.remaining(), origin);
        }
        if command == 4 {
            reader.finish()?;
            return Ok(self.close(id));
        }
        let compressed = matches!(command, 6 | 7) && self.version == 3;
        if !matches!(command, 2 | 3) && !compressed {
            return Err(Error::Unsupported("dynamic channel command"));
        }
        let first = if matches!(command, 2 | 6) {
            Some(variable(&mut reader, header >> 2 & 3)? as usize)
        } else {
            None
        };
        let data = reader.remaining();
        self.receive_block(
            id,
            DataBlock {
                first,
                compressed,
                data,
            },
            origin,
        )
    }

    fn receive_block(
        &mut self,
        id: u32,
        block: DataBlock<'_>,
        origin: Option<TransportProtocol>,
    ) -> Result<Vec<Action>> {
        let index = self.channels.iter().position(|channel| channel.id == id);
        let maximum = match index.map(|i| self.channels[i].kind) {
            Some(Kind::Display) => 64 * 1024,
            Some(Kind::Audio) => 256 * 1024 + 1,
            Some(Kind::Playback | Kind::LossyPlayback) => usize::from(u16::MAX) + 4,
            _ => self.limits.max_channel_message,
        }
        .min(self.limits.max_channel_message);
        block.validate(maximum)?;
        // Some servers send DATA for optional listeners even after CREATE was
        // declined. With no recipient there is nothing to buffer or acknowledge.
        let Some(index) = index else {
            return Ok(Vec::new());
        };
        let kind = self.channels[index].kind;
        self.check_fragment_budget(kind, block.first)?;
        let Some(message) = self.channels[index].assemble(block, origin, maximum)? else {
            return Ok(Vec::new());
        };
        self.dispatch(kind, id, message, maximum)
    }

    fn check_fragment_budget(&self, kind: Kind, first: Option<usize>) -> Result<()> {
        // Adding listeners must not multiply the budget for pending external PDUs.
        if let Some(length) = first
            && kind == Kind::External
            && self.channels.len() > 32
        {
            let pending = self
                .channels
                .iter()
                .filter(|ch| ch.kind == Kind::External)
                .filter_map(|ch| ch.fragment.as_ref())
                .fold(length, |total, part| total.saturating_add(part.length));
            if pending > self.limits.max_channel_message.saturating_mul(32) {
                return Err(Error::Limit("application DVC fragment budget"));
            }
        }
        Ok(())
    }

    fn dispatch(
        &mut self,
        kind: Kind,
        id: u32,
        message: Cow<'_, [u8]>,
        maximum: usize,
    ) -> Result<Vec<Action>> {
        let actions = match kind {
            Kind::External => {
                return Ok(vec![Action::Event(ChannelEvent::DynamicChannel(
                    DynamicChannelEvent::Data {
                        id,
                        data: message.into_owned(),
                    },
                ))]);
            }
            // MS-RDPEECO 3.2.5: reply once with the complete request bytes.
            Kind::Echo => vec![Action::Send(message.into_owned())],
            Kind::Display => self.display.receive(&message)?,
            #[cfg(feature = "graphics")]
            Kind::Video(kind) => return self.receive_video(id, kind, &message, maximum),
            Kind::Audio => self.audio.receive(&message)?,
            Kind::Playback | Kind::LossyPlayback => self
                .playback
                .as_mut()
                .ok_or(Error::Invalid("audio playback channel"))?
                .receive_packet(&message, kind == Kind::LossyPlayback)?,
            Kind::Touch => self.receive_touch(&message)?,
            Kind::Graphics => {
                #[cfg(feature = "graphics")]
                return Ok(vec![Action::Event(ChannelEvent::GraphicsData(
                    message.into_owned(),
                ))]);
                #[cfg(not(feature = "graphics"))]
                return Err(Error::Unsupported("graphics feature is disabled"));
            }
        };
        self.send(id, actions, maximum)
    }

    #[cfg(feature = "graphics")]
    fn receive_video(
        &mut self,
        id: u32,
        kind: VideoChannel,
        message: &[u8],
        maximum: usize,
    ) -> Result<Vec<Action>> {
        let received = self
            .video
            .as_mut()
            .ok_or(Error::Invalid("video channel"))?
            .receive(kind, message);
        let actions = match received {
            Ok(actions) => actions,
            Err(error) => {
                // MS-RDPEVOR 3.1.5.1 ends malformed video communication.
                // Other channels continue, including desktop graphics.
                let mut actions = self.close(id);
                actions.push(Action::Event(ChannelEvent::RequestRejected(error)));
                return Ok(actions);
            }
        };
        // Notifications always travel over Control, even for lost UDP-L data.
        let control = self
            .channel_id(Kind::Video(VideoChannel::Control))
            .unwrap_or(id);
        self.send(control, actions, maximum)
    }

    fn receive_touch(&mut self, message: &[u8]) -> Result<Vec<Action>> {
        let touch = self.touch.as_mut().ok_or(Error::Invalid("touch channel"))?;
        let running = touch.ready();
        let reply = touch.receive(message)?;
        let pens = if !running && touch.ready() {
            touch.cancel_pen()
        } else {
            None
        };
        Ok(reply.into_iter().chain(pens).map(Action::Send).collect())
    }

    fn send(&self, id: u32, actions: Vec<Action>, maximum: usize) -> Result<Vec<Action>> {
        wrap_for(
            id,
            actions,
            maximum,
            self.outgoing(id),
            match self.version {
                1 if self.freerdp_framing => Framing::FreeRdpV1,
                3 if self.compress => Framing::Lite,
                _ => Framing::Plain,
            },
        )
    }

    fn create(
        &mut self,
        id: u32,
        name: &[u8],
        origin: Option<TransportProtocol>,
    ) -> Result<Vec<Action>> {
        if self.channels.iter().any(|channel| channel.id == id) {
            return Err(Error::Invalid("duplicate dynamic channel ID"));
        }
        // MS-RDPEDYC 2.2.2.1 bounds the remote name by the CREATE PDU.
        // The local listener registration limit does not apply to peer names.
        if name.last() != Some(&0) || name[..name.len() - 1].contains(&0) {
            return Err(Error::Invalid("dynamic channel name"));
        }
        let listener = self
            .listeners
            .iter()
            .find(|listener| listener.as_bytes() == &name[..name.len() - 1]);
        let kind = match name {
            b"ECHO\0" => Some(Kind::Echo),
            DISPLAY_NAME if self.display_enabled => Some(Kind::Display),
            b"AUDIO_INPUT\0" if self.audio_enabled => Some(Kind::Audio),
            b"AUDIO_PLAYBACK_DVC\0" if self.playback.is_some() => Some(Kind::Playback),
            b"AUDIO_PLAYBACK_LOSSY_DVC\0" if self.playback.is_some() => Some(Kind::LossyPlayback),
            GRAPHICS_NAME if self.graphics_enabled => Some(Kind::Graphics),
            #[cfg(feature = "graphics")]
            name if self.video.is_some()
                && let Some(video) = VideoChannel::for_name(name)
                // MS-RDPEVOR 1.5 depends on an open graphics channel.
                // MS-RDPEGT 1.5 requires only the underlying DVC transport.
                && (video == VideoChannel::Geometry || self.channel_id(Kind::Graphics).is_some()) =>
            {
                Some(Kind::Video(video))
            }
            b"Microsoft::Windows::RDS::Input\0" if self.touch.is_some() => Some(Kind::Touch),
            _ if listener.is_some()
                && self
                    .channels
                    .iter()
                    .filter(|c| c.kind == Kind::External)
                    .count()
                    < crate::MAX_EXTERNAL_CHANNELS =>
            {
                Some(Kind::External)
            }
            _ => None,
        }
        .filter(|kind| *kind == Kind::External || self.channel_id(*kind).is_none())
        // These listeners can send fragmented messages.
        // Declining CREATE still requires a response on its original transport.
        .filter(|kind| origin != Some(TransportProtocol::Lossy) || kind.accepts_lossy());
        let mut response = header_with_id(1, id);
        response
            .extend_from_slice(&(if kind.is_some() { 0 } else { CHANNEL_NOT_FOUND }).to_le_bytes());
        let mut actions = Vec::with_capacity(2);
        actions.push(control(response, origin));
        if let Some(kind) = kind {
            self.channels.push(Channel {
                id,
                kind,
                fragment: None,
                decoder: LiteDecoder::new(),
                // MS-RDPEDYC 1.3.3.1: CREATE selects this channel's transport.
                // An earlier migration applies only to channels already open.
                incoming: origin,
                outgoing: origin,
            });
            match kind {
                Kind::External => actions.push(Action::Event(ChannelEvent::DynamicChannel(
                    DynamicChannelEvent::Opened {
                        id,
                        name: listener.cloned().ok_or(Error::Invalid("DVC listener"))?,
                    },
                ))),
                Kind::Echo | Kind::Touch | Kind::Playback | Kind::LossyPlayback => {}
                #[cfg(feature = "graphics")]
                Kind::Video(_) => {}
                Kind::Display => self.display.closed(),
                Kind::Audio => self.audio.close(),
                Kind::Graphics => {
                    #[cfg(feature = "graphics")]
                    actions.push(Action::Event(ChannelEvent::GraphicsOpened));
                }
            }
        }
        Ok(actions)
    }

    fn close(&mut self, id: u32) -> Vec<Action> {
        let Some(index) = self.channels.iter().position(|channel| channel.id == id) else {
            return Vec::new();
        };
        let channel = self.channels.swap_remove(index);
        let mut actions = vec![control(header_with_id(4, id), channel.outgoing)];
        match channel.kind {
            Kind::External => actions.push(Action::Event(ChannelEvent::DynamicChannel(
                DynamicChannelEvent::Closed { id },
            ))),
            Kind::Echo | Kind::LossyPlayback => {}
            Kind::Playback => {
                if let Some(audio) = &mut self.playback {
                    audio.disconnected();
                    actions.push(Action::Event(ChannelEvent::Audio(AudioEvent::Close)));
                }
            }
            Kind::Display => self.display.closed(),
            Kind::Touch => {
                if let Some(touch) = &mut self.touch {
                    touch.reset();
                }
            }
            Kind::Audio => {
                self.audio.close();
                actions.push(Action::Event(ChannelEvent::Capture(CaptureEvent::Close)));
            }
            Kind::Graphics => {
                #[cfg(feature = "graphics")]
                {
                    if let Some(video) = &mut self.video {
                        actions.extend(video.reset());
                    }
                    actions.push(Action::Event(ChannelEvent::GraphicsClosed));
                }
            }
            #[cfg(feature = "graphics")]
            Kind::Video(kind) => {
                if let Some(video) = &mut self.video {
                    actions.extend(video.close(kind));
                }
            }
        }
        actions
    }

    pub(super) fn confirm_playback(
        &mut self,
        token: AudioToken,
        elapsed_ms: u32,
    ) -> Result<Vec<Action>> {
        let Some(id) = self.channel_id(Kind::Playback) else {
            return Ok(Vec::new());
        };
        let actions = self
            .playback
            .as_mut()
            .ok_or(Error::Invalid("audio playback channel"))?
            .confirm(token, elapsed_ms)?;
        self.send(id, actions, self.limits.max_channel_message)
    }

    fn outgoing(&self, id: u32) -> Option<TransportProtocol> {
        self.channels
            .iter()
            .find(|channel| channel.id == id)
            .and_then(|channel| channel.outgoing)
    }

    fn require_external(&self, id: u32) -> Result<()> {
        if self
            .channels
            .iter()
            .any(|c| c.id == id && c.kind == Kind::External)
        {
            Ok(())
        } else {
            Err(Error::Invalid("unknown application channel"))
        }
    }

    pub(super) fn send_external(&self, id: u32, data: Vec<u8>) -> Result<Vec<Action>> {
        self.require_external(id)?;
        self.send(
            id,
            vec![Action::Send(data)],
            self.limits.max_channel_message,
        )
    }

    pub(super) fn close_external(&mut self, id: u32) -> Result<Vec<Action>> {
        self.require_external(id)?;
        Ok(self.close(id))
    }

    pub(super) fn touch_ready(&self) -> bool {
        self.touch.as_ref().is_some_and(TouchInput::ready)
    }

    pub(super) fn pen_devices(&self) -> u8 {
        self.touch.as_ref().map_or(0, TouchInput::pen_capacity)
    }

    pub(super) fn digitizer_input(&mut self, frame: DigitizerInput<'_>) -> Result<Vec<Action>> {
        let Some(id) = self.channel_id(Kind::Touch) else {
            return Ok(Vec::new());
        };
        let touch = self.touch.as_mut().ok_or(Error::Invalid("touch channel"))?;
        let release_pen = matches!(frame, DigitizerInput::CancelAll);
        let data = match frame {
            DigitizerInput::Touch(frame) => touch.frame(frame)?,
            DigitizerInput::Pen(frame) => touch.pen_at(frame, std::time::Instant::now())?,
            DigitizerInput::CancelTouch | DigitizerInput::CancelAll => touch.cancel()?,
        };
        let pen = if release_pen {
            touch.cancel_pen()
        } else {
            None
        };
        self.send(
            id,
            data.into_iter().chain(pen).map(Action::Send).collect(),
            self.limits.max_channel_message,
        )
    }

    pub(super) fn reset_capture(&mut self, generation: u64) {
        self.audio.reset(generation);
    }

    pub(super) fn tunnel_ready(
        &mut self,
        protocol: TransportProtocol,
        soft_sync: bool,
    ) -> Result<()> {
        let std::collections::btree_map::Entry::Vacant(entry) = self.tunnels.entry(protocol) else {
            return Err(Error::Invalid("duplicate ready tunnel"));
        };
        // MS-RDPEDYC 1.3.3.1: CREATE selects a transport per channel.
        // Establishing a tunnel alone never moves an existing TCP channel.
        entry.insert(if soft_sync {
            TunnelState::WaitingForSync
        } else {
            TunnelState::Direct
        });
        Ok(())
    }

    pub(super) fn tunnel_closed(&mut self, protocol: TransportProtocol) -> bool {
        match self.tunnels.remove(&protocol) {
            Some(TunnelState::Synchronized) => true,
            Some(TunnelState::Direct) => self.channels.iter().any(|channel| {
                channel.incoming == Some(protocol) || channel.outgoing == Some(protocol)
            }),
            _ => false,
        }
    }

    pub(super) fn tunnel_active(&self, protocol: TransportProtocol) -> bool {
        matches!(
            self.tunnels.get(&protocol),
            Some(TunnelState::Direct | TunnelState::Synchronized)
        )
    }

    fn soft_sync(&mut self, data: &[u8]) -> Result<Vec<Action>> {
        if self.version == 0 || self.tunnels.is_empty() {
            return Err(Error::Invalid("soft-sync before tunnel creation"));
        }
        if self
            .tunnels
            .values()
            .any(|state| *state == TunnelState::Direct)
        {
            return Err(Error::Invalid("unnegotiated dynamic channel soft-sync"));
        }
        let (count, sync) = SoftSync::decode_with_count(data)?;
        if count == 0 {
            return Ok(vec![Action::Synchronize(SoftSync::response(&[])?)]);
        }
        self.validate_switch(count, &sync)?;
        // Client messages include audio blocks and must be delivered whole.
        // Keep TCP when reliable UDP is unavailable; UDP-L cannot carry fragments.
        let outgoing = self
            .tunnels
            .contains_key(&TransportProtocol::Reliable)
            .then_some(TransportProtocol::Reliable);
        self.switch_routes(sync, outgoing);
        // This TCP response precedes every following outbound tunnel event.
        Ok(vec![Action::Synchronize(SoftSync::response(
            outgoing.as_slice(),
        )?)])
    }

    fn validate_switch(&self, count: usize, sync: &SoftSync) -> Result<()> {
        if sync.channels.is_empty() && count > self.tunnels.len() {
            return Err(Error::Invalid("unavailable soft-sync tunnels"));
        }
        for (protocol, ids) in &sync.channels {
            if !self.tunnels.contains_key(protocol) {
                return Err(Error::Invalid(match protocol {
                    TransportProtocol::Reliable => "soft-sync on unavailable reliable UDP tunnel",
                    TransportProtocol::Lossy => "soft-sync on unavailable lossy UDP tunnel",
                }));
            }
            if *protocol == TransportProtocol::Lossy
                && self
                    .channels
                    .iter()
                    .any(|channel| channel.fragment.is_some() && ids.contains(&channel.id))
            {
                return Err(Error::Invalid(
                    "fragment migration to lossy dynamic channel",
                ));
            }
        }
        Ok(())
    }

    fn switch_routes(&mut self, sync: SoftSync, outgoing: Option<TransportProtocol>) {
        // MS-RDPEDYC 2.2.5.1.1 lists the server's send routes. An optional
        // channel may have been declined or closed. Only live channels have
        // local state to migrate, and a later CREATE can reuse any retired ID.
        if sync.channels.is_empty() {
            for channel in &mut self.channels {
                channel.incoming = outgoing;
                channel.outgoing = outgoing;
            }
        } else {
            for (protocol, ids) in sync.channels {
                for channel in &mut self.channels {
                    if ids.contains(&channel.id) {
                        channel.incoming = Some(protocol);
                        channel.outgoing = outgoing;
                    }
                }
                self.tunnels.insert(protocol, TunnelState::Synchronized);
            }
        }
        if let Some(protocol) = outgoing {
            self.tunnels.insert(protocol, TunnelState::Synchronized);
        }
    }

    pub(super) fn display_ready(&self) -> bool {
        self.display.ready()
    }

    pub(super) fn resize(&mut self, width: u16, height: u16) -> Result<Vec<Action>> {
        let actions = self.display.resize(width, height)?;
        self.wrap_display(actions)
    }
    pub(super) fn cancel_viewport(&mut self) {
        self.display.cancel_viewport();
    }
    pub(super) fn layout(&mut self, request: LayoutRequest) -> Result<Vec<Action>> {
        let actions = self.display.layout(request)?;
        self.wrap_display(actions)
    }
    fn wrap_display(&self, actions: Vec<Action>) -> Result<Vec<Action>> {
        match self.channel_id(Kind::Display) {
            Some(id) => self.send(id, actions, self.limits.max_channel_message),
            None => Ok(actions),
        }
    }
    #[cfg(feature = "graphics")]
    pub(super) fn send_graphics(&self, data: Vec<u8>) -> Result<Vec<Action>> {
        let id = self
            .channel_id(Kind::Graphics)
            .ok_or(Error::Unsupported("graphics channel is not open"))?;
        self.send(
            id,
            vec![Action::Send(data)],
            self.limits.max_channel_message,
        )
    }
    pub(super) fn confirm_capture(
        &mut self,
        generation: u64,
        available: bool,
    ) -> Result<Vec<Action>> {
        let Some(id) = self.channel_id(Kind::Audio) else {
            return Ok(Vec::new());
        };
        let actions = self.audio.confirm(generation, available)?;
        let failed = !available && !actions.is_empty();
        let mut actions = self.send(id, actions, self.limits.max_channel_message)?;
        if failed {
            actions.extend(self.close_capture());
        }
        Ok(actions)
    }
    pub(super) fn close_capture(&mut self) -> Vec<Action> {
        self.channel_id(Kind::Audio)
            .map(|id| self.close(id))
            .unwrap_or_default()
    }
    pub(super) fn capture_samples(
        &mut self,
        generation: u64,
        samples: &[u8],
    ) -> Result<Vec<Action>> {
        let Some(id) = self.channel_id(Kind::Audio) else {
            return Ok(Vec::new());
        };
        let actions = self.audio.samples(generation, samples)?;
        self.send(id, actions, self.limits.max_channel_message)
    }
}

fn reassemble<'a>(
    fragment: &mut Option<Fragment>,
    first: Option<usize>,
    data: Cow<'a, [u8]>,
) -> Result<Option<Cow<'a, [u8]>>> {
    if let Some(length) = first {
        if fragment.is_some() || data.is_empty() || length < data.len() {
            return Err(Error::Invalid("dynamic channel first fragment"));
        }
        if length == data.len() {
            return Ok(Some(data));
        }
        *fragment = Some(Fragment {
            length,
            data: data.into_owned(),
        });
        return Ok(None);
    }
    if let Some(current) = fragment {
        if data.is_empty() || data.len() > current.length - current.data.len() {
            return Err(Error::Invalid("dynamic channel continuation"));
        }
        current.data.extend_from_slice(&data);
        return Ok(if current.data.len() == current.length {
            fragment.take().map(|complete| Cow::Owned(complete.data))
        } else {
            None
        });
    }
    Ok(Some(data))
}

fn variable(reader: &mut Reader<'_>, selector: u8) -> Result<u32> {
    match selector {
        0 => reader.u8().map(u32::from),
        1 => reader.u16_le().map(u32::from),
        2 => reader.u32_le(),
        _ => Err(Error::Invalid("dynamic channel integer width")),
    }
}

fn header_with_id(command: u8, id: u32) -> Vec<u8> {
    let mut header = Vec::with_capacity(5);
    if let Ok(value) = u8::try_from(id) {
        header.extend_from_slice(&[command << 4, value]);
    } else if let Ok(value) = u16::try_from(id) {
        header.push(command << 4 | 1);
        header.extend_from_slice(&value.to_le_bytes());
    } else {
        header.push(command << 4 | 2);
        header.extend_from_slice(&id.to_le_bytes());
    }
    header
}

fn control(data: Vec<u8>, protocol: Option<TransportProtocol>) -> Action {
    match protocol {
        Some(protocol) => Action::Event(ChannelEvent::SendTunnel {
            protocol,
            payloads: vec![data],
        }),
        None => Action::Send(data),
    }
}

fn data_block(mut packet: Vec<u8>, bytes: &mut &[u8], compress: bool) -> Vec<u8> {
    let capacity = MAX_DVC_PDU - packet.len();
    // MS-RDPEDYC 2.2.3.3 and 2.2.3.4 reserve two bytes for RDP8-Lite
    // framing. A plain DATA_FIRST must still fill the PDU (2.2.3.1).
    let candidate = bytes.len().min(capacity - 2);
    let consumed = if compress && let Some(encoded) = crate::zgfx::encode_lite(&bytes[..candidate])
    {
        packet[0] |= 0x40; // DATA_FIRST / DATA -> DATA_FIRST_COMPRESSED / DATA_COMPRESSED
        packet.extend_from_slice(&encoded);
        candidate
    } else {
        let length = bytes.len().min(capacity);
        packet.extend_from_slice(&bytes[..length]);
        length
    };
    *bytes = &bytes[consumed..];
    packet
}

impl Framing {
    fn data_pdus(self, id: u32, mut bytes: &[u8], lossy: bool) -> Result<Vec<Vec<u8>>> {
        let continuation = header_with_id(3, id);
        if lossy && bytes.len() > 768 - continuation.len() {
            return Err(Error::Limit("fragmented lossy dynamic channel message"));
        }
        let compress = self == Self::Lite && !lossy;
        if bytes.len() <= MAX_STANDALONE_DATA {
            return Ok(vec![data_block(continuation, &mut bytes, compress)]);
        }

        let mut first = header_with_id(2, id);
        first[0] |= 2 << 2;
        first.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        let mut payloads = vec![data_block(first, &mut bytes, compress)];
        // FreeRDP's v1 WTS reader queues a DATA_FIRST only on DATA
        // (MS-RDPEDYC 3.1.5.2.1). Keep the full first block required
        // by 2.2.3.1 and complete it without extra bytes.
        if bytes.is_empty() && self == Self::FreeRdpV1 {
            payloads.push(continuation);
        } else {
            while !bytes.is_empty() {
                payloads.push(data_block(continuation.clone(), &mut bytes, compress));
            }
        }
        Ok(payloads)
    }
}

fn wrap_for(
    id: u32,
    actions: Vec<Action>,
    maximum: usize,
    protocol: Option<TransportProtocol>,
    framing: Framing,
) -> Result<Vec<Action>> {
    let mut output = Vec::new();
    for action in actions {
        match action {
            Action::Event(event) => output.push(Action::Event(event)),
            Action::Synchronize(_) => {
                return Err(Error::Invalid("nested dynamic channel synchronization"));
            }
            Action::Send(bytes) => {
                if bytes.len() > maximum {
                    return Err(Error::Limit("outgoing dynamic channel message"));
                }
                let payloads =
                    framing.data_pdus(id, &bytes, protocol == Some(TransportProtocol::Lossy))?;
                if let Some(protocol) = protocol {
                    output.push(Action::Event(ChannelEvent::SendTunnel {
                        protocol,
                        payloads,
                    }));
                } else {
                    output.extend(payloads.into_iter().map(Action::Send));
                }
            }
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Monitor;

    fn create(display: &mut DynamicChannels, id: u32) {
        display
            .receive(&[0x50, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0])
            .unwrap();
        let mut request = header_with_id(1, id);
        request.extend_from_slice(DISPLAY_NAME);
        let response = display.receive(&request).unwrap();
        assert!(
            matches!(&response[0], Action::Send(bytes) if bytes[bytes.len()-4..] == [0, 0, 0, 0])
        );
    }

    fn caps(id: u32) -> Vec<u8> {
        display_caps(id, 3840, 2160)
    }

    fn display_caps(id: u32, factor_a: u32, factor_b: u32) -> Vec<u8> {
        let mut caps = header_with_id(3, id);
        for value in [5_u32, 20, 1, factor_a, factor_b] {
            caps.extend_from_slice(&value.to_le_bytes());
        }
        caps
    }

    fn sync(id: u32, protocol: TransportProtocol) -> Vec<u8> {
        sync_lists(&[(protocol, &[id])])
    }

    fn sync_lists(lists: &[(TransportProtocol, &[u32])]) -> Vec<u8> {
        let mut packet = vec![0x80, 0, 0, 0, 0, 0, 3, 0];
        packet.extend((lists.len() as u16).to_le_bytes());
        for (protocol, ids) in lists {
            packet.extend(protocol.tunnel_type().to_le_bytes());
            packet.extend((ids.len() as u16).to_le_bytes());
            for id in *ids {
                packet.extend(id.to_le_bytes());
            }
        }
        let length = (packet.len() - 2) as u32;
        packet[2..6].copy_from_slice(&length.to_le_bytes());
        packet
    }

    #[test]
    fn soft_sync_migrates_live_channels_alongside_declined_and_closed_ids() {
        use TransportProtocol::Reliable;
        let mut channels = DynamicChannels::new(Limits::default());
        create(&mut channels, 7);
        channels.tunnel_ready(Reliable, true).unwrap();
        let declined = channels.receive(b"\x10\x01AUDIO_INPUT\0").unwrap();
        assert!(
            matches!(declined.as_slice(), [Action::Send(reply)] if reply.ends_with(&CHANNEL_NOT_FOUND.to_le_bytes()))
        );
        channels.receive(b"\x10\x02ECHO\0").unwrap();
        channels.receive(&[0x40, 2]).unwrap();
        channels.receive(b"\x10\x03ECHO\0").unwrap();
        channels.receive(b"\x20\x03\x04ab").unwrap();

        let response = channels
            .receive(&sync_lists(&[(Reliable, &[1, 3, 2])]))
            .unwrap();
        assert!(matches!(response.as_slice(), [Action::Synchronize(bytes)]
            if bytes == &[0x90, 0, 1, 0, 0, 0, 1, 0, 0, 0]));
        let echo = channels.receive_tunnel(Reliable, b"\x30\x03cd").unwrap();
        assert!(
            matches!(echo.as_slice(), [Action::Event(ChannelEvent::SendTunnel {
            protocol: Reliable, payloads
        })] if payloads == &[b"\x30\x03abcd"])
        );
        assert!(matches!(
            channels.receive(&caps(7)).unwrap().as_slice(),
            [Action::Event(ChannelEvent::DisplayReady)]
        ));
        assert!(
            channels
                .receive_tunnel(Reliable, b"\x30\x01ignored")
                .unwrap()
                .is_empty()
        );

        // Reusing a closed ID on TCP must not inherit a stale assignment.
        channels.receive(&[0x40, 3]).unwrap();
        channels.receive(b"\x10\x02ECHO\0").unwrap();
        assert!(
            matches!(channels.receive(b"\x30\x02ok").unwrap().as_slice(),
            [Action::Send(reply)] if reply == b"\x30\x02ok")
        );
    }

    #[test]
    fn zero_server_tunnels_leave_tcp_assignments_unchanged() {
        let mut channels = DynamicChannels::new(Limits::default());
        create(&mut channels, 7);
        channels
            .tunnel_ready(TransportProtocol::Reliable, true)
            .unwrap();
        let actions = channels
            .receive(&[0x80, 0, 8, 0, 0, 0, 1, 0, 0, 0])
            .unwrap();
        assert!(matches!(actions.as_slice(), [Action::Synchronize(bytes)]
            if bytes == &[0x90, 0, 0, 0, 0, 0]));
        assert!(matches!(
            channels.receive(&caps(7)).unwrap().as_slice(),
            [Action::Event(ChannelEvent::DisplayReady)]
        ));
        assert_eq!(channels.outgoing(7), None);
    }

    #[test]
    fn soft_sync_cannot_advertise_missing_lists_or_unavailable_tunnels() {
        let mut channels = DynamicChannels::new(Limits::default());
        create(&mut channels, 7);
        channels
            .tunnel_ready(TransportProtocol::Reliable, true)
            .unwrap();
        for request in [
            sync_lists(&[]),
            sync_lists(&[(TransportProtocol::Reliable, &[])]),
            sync_lists(&[
                (TransportProtocol::Reliable, &[7]),
                (TransportProtocol::Reliable, &[8]),
            ]),
            sync_lists(&[(TransportProtocol::Reliable, &(1..=257).collect::<Vec<_>>())]),
            vec![0x80, 0, 8, 0, 0, 0, 1, 0, 2, 0],
        ] {
            assert!(channels.receive(&request).is_err(), "{request:?}");
            assert_eq!(channels.outgoing(7), None);
        }
    }

    #[test]
    fn soft_sync_rejects_an_unavailable_tunnel_before_moving_any_live_channel() {
        use TransportProtocol::{Lossy, Reliable};
        let mut channels = DynamicChannels::new(Limits::default());
        create(&mut channels, 7);
        channels.receive(b"\x10\x03ECHO\0").unwrap();
        channels.tunnel_ready(Reliable, true).unwrap();
        let request = sync_lists(&[(Reliable, &[7]), (Lossy, &[3])]);
        assert!(channels.receive(&request).is_err());
        assert!(!channels.tunnel_active(Reliable));
        assert!(matches!(
            channels.receive(&caps(7)).unwrap().as_slice(),
            [Action::Event(ChannelEvent::DisplayReady)]
        ));
    }

    #[test]
    fn channels_created_after_migration_use_their_own_create_transport() {
        use TransportProtocol::Reliable;
        for soft_sync in [true, false] {
            let mut channels = DynamicChannels::new(Limits::default());
            create(&mut channels, 7);
            channels.tunnel_ready(Reliable, soft_sync).unwrap();
            if soft_sync {
                channels
                    .receive(&[0x80, 0, 8, 0, 0, 0, 1, 0, 1, 0])
                    .unwrap();
            }
            let actions = if soft_sync {
                channels.receive_tunnel(Reliable, &caps(7))
            } else {
                channels.receive(&caps(7))
            };
            assert!(matches!(
                actions.unwrap().as_slice(),
                [Action::Event(ChannelEvent::DisplayReady)]
            ));
            // A new DVC may still be opened over the main connection.
            let created = channels.receive(b"\x10\x03ECHO\0").unwrap();
            assert!(
                matches!(created.as_slice(), [Action::Send(reply)] if reply.ends_with(&[0; 4]))
            );
            let reply = channels.receive(b"\x30\x03ping").unwrap();
            assert!(matches!(reply.as_slice(), [Action::Send(data)] if data == b"\x30\x03ping"));
            channels.receive(&[0x40, 3]).unwrap();
            channels
                .receive_tunnel(Reliable, b"\x10\x03ECHO\0")
                .unwrap();
            let reply = channels.receive_tunnel(Reliable, b"\x30\x03pong").unwrap();
            assert!(matches!(reply.as_slice(),
                [Action::Event(ChannelEvent::SendTunnel { protocol: Reliable, payloads })]
                    if payloads == &[b"\x30\x03pong"]));
        }
    }

    #[test]
    fn an_explicit_soft_sync_route_rejects_data_on_the_previous_transport() {
        use TransportProtocol::Reliable;
        let mut channels = DynamicChannels::new(Limits::default());
        create(&mut channels, 7);
        channels.tunnel_ready(Reliable, true).unwrap();
        channels.receive(&sync(7, Reliable)).unwrap();
        assert!(matches!(
            channels.receive(&caps(7)),
            Err(Error::Invalid(
                "display control DVC received on unexpected TCP transport"
            ))
        ));
    }

    #[test]
    fn many_application_dvcs_share_the_existing_partial_message_budget() {
        let config = ClientConfig {
            dynamic_channels: vec!["TEST".into()],
            ..Default::default()
        };
        let mut channels = DynamicChannels::new(config.limits);
        channels.configure(&config);
        channels.receive(&[0x50, 0, 1, 0]).unwrap();
        for id in 1..=48 {
            let mut request = header_with_id(1, id);
            request.extend(b"TEST\0");
            assert_eq!(channels.receive(&request).unwrap().len(), 2);
        }
        let first = |id: u8| {
            let mut p = vec![0x28, id];
            p.extend((config.limits.max_channel_message as u32).to_le_bytes());
            p.push(1);
            p
        };
        for id in 1..=32 {
            assert!(channels.receive(&first(id)).unwrap().is_empty());
        }
        assert!(matches!(channels.receive(&first(33)), Err(Error::Limit(_))));
        channels.close_external(1).unwrap();
        assert!(channels.receive(&first(33)).unwrap().is_empty());
    }
    #[test]
    fn application_dvcs_require_registration_and_keep_duplicate_instances_separate() {
        let config = ClientConfig {
            dynamic_channels: vec!["TEST".into()],
            ..Default::default()
        };
        let mut channels = DynamicChannels::new(config.limits);
        channels.configure(&config);
        channels.receive(&[0x50, 0, 1, 0]).unwrap();
        assert!(
            matches!(channels.receive(b"\x10\x01UNREQUESTED\0").unwrap().as_slice(),
            [Action::Send(data)] if data[2..] == CHANNEL_NOT_FOUND.to_le_bytes())
        );
        for id in [2, 3] {
            let mut create = header_with_id(1, id);
            create.extend(b"TEST\0");
            assert!(matches!(channels.receive(&create).unwrap().as_slice(),
                [Action::Send(_), Action::Event(ChannelEvent::DynamicChannel(crate::DynamicChannelEvent::Opened{id:got, name}))]
                if *got == id && name == "TEST"));
        }
        assert!(channels.receive(b"\x20\x02\x04ab").unwrap().is_empty());
        assert!(
            matches!(channels.receive(b"\x30\x03xyz").unwrap().as_slice(),
            [Action::Event(ChannelEvent::DynamicChannel(crate::DynamicChannelEvent::Data{id:3,data}))] if data == b"xyz")
        );
        assert!(
            matches!(channels.receive(b"\x30\x02cd").unwrap().as_slice(),
            [Action::Event(ChannelEvent::DynamicChannel(crate::DynamicChannelEvent::Data{id:2,data}))] if data == b"abcd")
        );
        assert!(
            matches!(channels.send_external(3,b"ok".to_vec()).unwrap().as_slice(),[Action::Send(data)] if data == b"\x30\x03ok")
        );
        assert!(
            matches!(channels.close_external(3).unwrap().as_slice(),[Action::Send(data),Action::Event(ChannelEvent::DynamicChannel(crate::DynamicChannelEvent::Closed{id:3}))] if data == &[0x40,3])
        );
        assert!(channels.send_external(3, vec![1]).is_err());
        channels.receive(b"\x10\x04ECHO\0").unwrap();
        assert!(channels.send_external(4, vec![1]).is_err());
    }

    #[test]
    fn v3_mixes_lite_and_plain_fragments_and_resets_history_on_close() {
        let mut channels = DynamicChannels::new(Limits::default());
        assert!(channels.receive(&[0x50, 0, 4, 0]).is_err());
        let caps = [0x50, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert!(matches!(channels.receive(&caps).unwrap().as_slice(),
            [Action::Send(reply)] if reply == &caps[..4]));
        assert!(channels.receive(&caps).is_err());
        let open = b"\x10\x07ECHO\0";
        channels.receive(open).unwrap();
        // 1,596 original bytes. The middle block is outside the RDP8-Lite history.
        let first = b"\x64\x07\x3c\x06\xe0\x06ABC";
        assert!(channels.receive(first).unwrap().is_empty());
        assert!(channels.receive(first).is_err());
        let mut middle = vec![0x30, 7];
        middle.resize(1592, b'-');
        assert!(channels.receive(&middle).unwrap().is_empty());
        // Match distance three, length three, five padding bits.
        let repeat = [0x70, 7, 0xe0, 0x26, 0x88, 0xc0, 5];
        let echo = channels.receive(&repeat).unwrap();
        let [Action::Send(first), Action::Send(last)] = echo.as_slice() else {
            panic!("expected a fragmented echo");
        };
        assert_eq!(&first[..9], b"\x28\x07\x3c\x06\x00\x00ABC");
        assert!(first[9..first.len() - 1].iter().all(|&b| b == b'-'));
        assert_eq!(first.last(), Some(&b'A'));
        assert_eq!(last, b"\x30\x07BC");
        assert!(matches!(channels.receive(&repeat).unwrap().as_slice(),
            [Action::Send(reply)] if reply == b"\x30\x07ABC"));
        channels.receive(&[0x40, 7]).unwrap();
        channels.receive(open).unwrap();
        assert!(channels.receive(&repeat).is_err());
    }

    #[test]
    fn v3_decodes_the_microsoft_fragmented_sample() {
        let mut channels = DynamicChannels::new(Limits::default());
        channels
            .receive(&[0x50, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0])
            .unwrap();
        channels.receive(b"\x10\x03ECHO\0").unwrap();
        // MS-RDPEDYC 4.3.3 and 4.3.4. The second match uses the first segment.
        let first = [
            0x64, 3, 0x7b, 0x0c, 0xe0, 0x26, 0x38, 0xc4, 0x3f, 0xf4, 0x74, 1,
        ];
        let next = [0x70, 3, 0xe0, 0x26, 0x88, 0x7f, 0xe8, 0xf4, 2];
        assert!(channels.receive(&first).unwrap().is_empty());
        assert!(channels.receive(&next).unwrap().is_empty());
        // The last packet in 4.3.4 has a type byte but no segment descriptor.
        assert!(channels.receive(b"\x70\x03\x06qq").is_err());
        assert!(channels.receive(b"\x70\x03\x06qqqq").is_err());
        let tail = b"\x70\x03\x06qqq";
        let echo = channels.receive(tail).unwrap();
        assert!(
            matches!(echo.as_slice(), [Action::Send(a), Action::Send(b), Action::Send(end)]
            if a[6..].iter().chain(&b[2..]).copied().eq([b'q';3192]) && end == b"\x30\x03qqq")
        );
        assert!(channels.receive(tail).is_err());
    }

    #[test]
    fn v3_raw_tail_updates_the_same_history_as_framed_lite_data() {
        let mut channels = DynamicChannels::new(Limits::default());
        channels
            .receive(&[0x50, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0])
            .unwrap();
        channels.receive(b"\x10\x07ECHO\0").unwrap();
        channels.receive(b"\x60\x07\x06\xe0\x06abc").unwrap();
        let echoed = channels.receive(b"\x70\x07\x06XYZ").unwrap();
        assert!(matches!(&echoed[..], [Action::Send(b)] if b == b"\x30\x07abcXYZ"));
        let repeat = [0x70, 7, 0xe0, 0x26, 0x88, 0xc0, 5];
        assert!(matches!(channels.receive(&repeat).unwrap().as_slice(),
            [Action::Send(b)] if b == b"\x30\x07XYZ"));
    }

    #[test]
    fn negotiated_lite_reduces_repetitive_data_and_round_trips_through_a_peer() {
        let mut sender = DynamicChannels::new(Limits::default());
        sender.configure(&ClientConfig {
            bulk_compression: Some(crate::BulkCompression::Rdp61),
            ..Default::default()
        });
        let mut peer = DynamicChannels::new(Limits::default());
        for endpoint in [&mut sender, &mut peer] {
            endpoint
                .receive(&[0x50, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0])
                .unwrap();
            endpoint.receive(b"\x10\x07ECHO\0").unwrap();
        }
        let mut single = vec![0x30, 7];
        single.extend(b"ABCD".repeat(100));
        let response = sender.receive(&single).unwrap();
        let [Action::Send(compressed)] = response.as_slice() else {
            panic!("echo")
        };
        assert_eq!(&compressed[..4], &[0x70, 7, 0xe0, 0x26]);
        assert!(compressed.len() < single.len());
        assert!(matches!(peer.receive(compressed).unwrap().as_slice(),
            [Action::Send(plain)] if plain == &single));
        assert!(
            sender
                .receive(&[0x64, 7, 0x7c, 0x0c, 0xe0, 0x06, 0])
                .unwrap()
                .is_empty()
        );
        let mut block = vec![0x30, 7];
        block.resize(1592, 0);
        assert!(sender.receive(&block).unwrap().is_empty());
        assert!(sender.receive(&block).unwrap().is_empty());
        let packets = sender.receive(&block[..17]).unwrap();
        let mut result = Vec::new();
        let mut decoder = LiteDecoder::new();
        for (index, action) in packets.iter().enumerate() {
            let Action::Send(packet) = action else {
                panic!("data")
            };
            assert_eq!(packet[0] >> 4, [6, 7, 3][index]);
            if index < 2 {
                let header = if index == 0 { 6 } else { 2 };
                let block = decoder.decode(&packet[header..], 1600).unwrap();
                assert!(block.len() + header <= 1598, "oversized block {index}");
            }
            result.extend(peer.receive(packet).unwrap());
        }
        assert!(
            matches!(result.as_slice(), [Action::Send(first), Action::Send(second), Action::Send(last)]
            if first[6..].iter().chain(&second[2..]).chain(&last[2..]).copied().eq([0;3196]))
        );
    }

    #[test]
    fn negotiated_lite_keeps_full_sized_plain_first_blocks() {
        let mut channels = DynamicChannels::new(Limits::default());
        channels.configure(&ClientConfig {
            bulk_compression: Some(crate::BulkCompression::Rdp61),
            dynamic_channels: vec!["TEST".into()],
            ..Default::default()
        });
        channels
            .receive(&[0x50, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0])
            .unwrap();
        channels.receive(b"\x10\x07TEST\0").unwrap();
        let bytes: Vec<_> = (0u16..797).flat_map(u16::to_le_bytes).collect();
        let actions = channels.send_external(7, bytes.clone()).unwrap();
        assert!(matches!(actions.as_slice(), [Action::Send(packet)]
            if packet[..6] == [0x28, 7, 0x3a, 6, 0, 0] && packet[6..] == bytes));
    }

    #[test]
    fn lite_rejects_wrong_version_framing_and_expansion_past_original_length() {
        let mut channels = DynamicChannels::new(Limits::default());
        let caps = [0x50, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        channels.receive(&caps).unwrap();
        channels.receive(b"\x10\x07ECHO\0").unwrap();
        assert!(channels.receive(b"\x70\x07\xe0\x06abc").is_err());
        let mut channels = DynamicChannels::new(Limits::default());
        let mut caps = caps;
        caps[2] = 3;
        channels.receive(&caps).unwrap();
        channels.receive(b"\x10\x07ECHO\0").unwrap();
        assert!(channels.receive(b"\x70\x07\xe0\x04abc").is_err());
        assert!(
            channels
                .receive(b"\x70\x07\xe1\x00\x00\x00\x00\x00\x00")
                .is_err()
        );
        assert!(channels.receive(b"\x20\x07\x04ab").unwrap().is_empty());
        assert!(channels.receive(b"\x70\x07\xe0\x06abc").is_err());
        assert!(
            matches!(channels.receive(b"\x70\x07\xe0\x06cd").unwrap().as_slice(),
            [Action::Send(reply)] if reply == b"\x30\x07abcd")
        );
    }

    #[test]
    #[cfg(feature = "graphics")]
    fn reopening_geometry_keeps_the_independent_video_presentation() {
        use super::super::video::Update;
        let mut channels = DynamicChannels::new(Limits::default());
        channels.configure(&ClientConfig {
            graphics_pipeline: true,
            allow_lossy_bitmaps: true,
            ..Default::default()
        });
        channels.receive(&[0x50, 0, 1, 0]).unwrap();
        channels
            .receive(b"\x10\x04Microsoft::Windows::RDS::Graphics\0")
            .unwrap();
        let geometry = b"\x10\x07Microsoft::Windows::RDS::Geometry::v08.01\0";
        let control = b"\x10\x05Microsoft::Windows::RDS::Video::Control::v08.01\0";
        channels.receive(geometry).unwrap();
        channels.receive(control).unwrap();
        channels
            .receive(b"\x10\x06Microsoft::Windows::RDS::Video::Data::v08.01\0")
            .unwrap();
        let mut start = vec![0x30, 5, 68, 0, 0, 0, 1, 0, 0, 0, 3, 1, 1, 0, 0, 0, 0, 0];
        for field in [32u32, 32, 32, 32, 0, 0, 42, 0] {
            start.extend(field.to_le_bytes());
        }
        start.extend([
            0x48, 0x32, 0x36, 0x34, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71,
        ]);
        start.extend([0; 4]);
        let accepted = |actions: &[Action]| {
            matches!(actions,
            [Action::Send(reply)] if reply == &[0x30, 5, 12, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0])
        };
        assert!(accepted(&channels.receive(&start).unwrap()));
        assert!(matches!(
            channels.receive(&[0x40, 7]).unwrap().as_slice(),
            [
                Action::Send(_),
                Action::Event(ChannelEvent::Video(Update::Reset))
            ]
        ));
        channels.receive(geometry).unwrap();
        // Duplicate Start is ignored only if the original presentation still exists.
        assert!(channels.receive(&start).unwrap().is_empty());
        assert!(matches!(
            channels.receive(&[0x40, 5]).unwrap().as_slice(),
            [
                Action::Send(_),
                Action::Event(ChannelEvent::Video(Update::Stop(3)))
            ]
        ));
        channels.receive(control).unwrap();
        assert!(accepted(&channels.receive(&start).unwrap()));
    }

    #[test]
    fn echo_replies_on_the_open_channel_only_after_receiving_a_complete_request() {
        let mut channels = DynamicChannels::new(Limits::default());
        channels.receive(&[0x50, 0, 1, 0]).unwrap();
        let open = b"\x11\x2c\x01ECHO\0";
        assert!(matches!(channels.receive(open).unwrap().as_slice(),
            [Action::Send(reply)] if reply == &[0x11, 0x2c, 1, 0, 0, 0, 0]));

        // MS-RDPEECO section 4.1, split across two dynamic-channel PDUs.
        assert!(
            channels
                .receive(b"\x21\x2c\x01\x0cHello ")
                .unwrap()
                .is_empty()
        );
        assert!(
            matches!(channels.receive(b"\x31\x2c\x01world!").unwrap().as_slice(),
            [Action::Send(reply)] if reply == b"\x31\x2c\x01Hello world!")
        );
        for request in [&[0x31, 0x2c, 1, 0, 0xff, 0x80, 0][..], &[0x31, 0x2c, 1]] {
            assert!(matches!(channels.receive(request).unwrap().as_slice(),
                [Action::Send(reply)] if reply == request));
        }
        channels.receive(&[0x41, 0x2c, 1]).unwrap();
        assert!(channels.receive(&[0x31, 0x2c, 1, 5]).unwrap().is_empty());
    }

    #[test]
    fn fragmented_echo_uses_the_negotiated_return_transport() {
        let mut channels = DynamicChannels::new(Limits::default());
        channels.receive(&[0x50, 0, 1, 0]).unwrap();
        channels.receive(b"\x10\x03ECHO\0").unwrap();
        let udp = TransportProtocol::Reliable;
        channels.tunnel_ready(udp, true).unwrap();
        channels.receive(&sync(3, udp)).unwrap();
        let mut first = vec![0x24, 3, 0x40, 6]; // 1600 payload bytes.
        first.extend_from_slice(&[0xa5; 1400]);
        assert!(channels.receive_tunnel(udp, &first).unwrap().is_empty());
        let mut last = vec![0x30, 3];
        last.extend_from_slice(&[0x5a; 200]);
        let response = channels.receive_tunnel(udp, &last).unwrap();
        let [Action::Event(ChannelEvent::SendTunnel { protocol, payloads })] = response.as_slice()
        else {
            panic!("expected one reply on the migrated channel");
        };
        assert_eq!(*protocol, udp);
        assert_eq!(payloads.len(), 2);
        assert_eq!(&payloads[0][..6], &[0x28, 3, 0x40, 6, 0, 0]);
        assert_eq!(&payloads[1][..2], &[0x30, 3]);
        assert_eq!(
            [&payloads[0][6..], &payloads[1][2..]].concat(),
            [&first[4..], &last[2..]].concat()
        );
    }

    #[test]
    fn a_1591_byte_message_starts_with_data_first_for_every_channel_id_width() {
        for id in [7, 300, 70_000] {
            let mut channels = DynamicChannels::new(Limits::default());
            channels.receive(&[0x50, 0, 1, 0]).unwrap();
            let mut open = header_with_id(1, id);
            open.extend_from_slice(b"ECHO\0");
            channels.receive(&open).unwrap();
            for length in [1590u16, 1591] {
                let mut request = header_with_id(2, id);
                request[0] |= 1 << 2;
                request.extend_from_slice(&length.to_le_bytes());
                request.resize(request.len() + usize::from(length), 0xac);
                let actions = channels.receive(&request).unwrap();
                let [Action::Send(reply)] = actions.as_slice() else {
                    panic!("expected one PDU");
                };
                let mut data = Reader::new(reply);
                let header = data.u8().unwrap();
                assert_eq!(header >> 4, if length == 1590 { 3 } else { 2 });
                assert_eq!(variable(&mut data, header & 3).unwrap(), id);
                if length > 1590 {
                    assert_eq!(
                        variable(&mut data, (header >> 2) & 3).unwrap(),
                        u32::from(length)
                    );
                }
                assert_eq!(data.remaining(), vec![0xac; usize::from(length)]);
            }
        }
    }

    #[test]
    fn data_for_a_declined_or_closed_listener_does_not_interrupt_an_open_channel() {
        let mut channels = DynamicChannels::new(Limits::default());
        create(&mut channels, 7);
        let mut geometry = header_with_id(1, 300);
        geometry.extend_from_slice(b"Microsoft::Windows::RDS::Geometry::v08.01\0");
        let declined = channels.receive(&geometry).unwrap();
        assert!(matches!(declined.as_slice(), [Action::Send(reply)]
            if reply.ends_with(&CHANNEL_NOT_FOUND.to_le_bytes())));

        let display_caps = caps(7);
        let mut first = vec![0x20, 7, 20];
        first.extend_from_slice(&display_caps[2..6]);
        assert!(channels.receive(&first).unwrap().is_empty());
        for packet in [&[0x21, 0x2c, 1, 4, 10, 11][..], &[0x31, 0x2c, 1, 12, 13]] {
            assert!(channels.receive(packet).unwrap().is_empty());
        }
        let mut last = header_with_id(3, 7);
        last.extend_from_slice(&display_caps[6..]);
        assert!(matches!(
            channels.receive(&last).unwrap().as_slice(),
            [Action::Event(ChannelEvent::DisplayReady)]
        ));

        assert!(matches!(channels.receive(&[0x40, 7]).unwrap().as_slice(),
            [Action::Send(reply)] if reply == &[0x40, 7]));
        assert!(channels.receive(&display_caps).unwrap().is_empty());
        let mut reopen = header_with_id(1, 300);
        reopen.extend_from_slice(DISPLAY_NAME);
        assert!(matches!(channels.receive(&reopen).unwrap().as_slice(),
            [Action::Send(reply)] if reply.ends_with(&0u32.to_le_bytes())));
        assert!(matches!(
            channels.receive(&caps(300)).unwrap().as_slice(),
            [Action::Event(ChannelEvent::DisplayReady)]
        ));
    }

    #[test]
    fn lossy_incoming_keeps_fragmented_outgoing_messages_on_tcp() {
        let mut channels = DynamicChannels::new(Limits::default());
        create(&mut channels, 7);
        channels
            .tunnel_ready(TransportProtocol::Lossy, true)
            .unwrap();
        let actions = channels
            .receive(&sync(7, TransportProtocol::Lossy))
            .unwrap();
        assert!(
            matches!(&actions[0], Action::Synchronize(bytes) if bytes == &[0x90, 0, 0, 0, 0, 0])
        );
        assert!(channels.tunnel_active(TransportProtocol::Lossy));
        assert_eq!(channels.outgoing(7), None);
        let actions = wrap_for(
            7,
            vec![Action::Send(vec![9; 3000])],
            4096,
            channels.outgoing(7),
            Framing::Plain,
        )
        .unwrap();
        assert_eq!(actions.len(), 2);
        assert!(
            actions
                .iter()
                .all(|action| matches!(action, Action::Send(_)))
        );
        assert!(
            channels
                .receive_tunnel(TransportProtocol::Lossy, &[0x20, 7, 20, 5])
                .is_err()
        );
        assert!(
            channels
                .receive_tunnel(TransportProtocol::Lossy, &caps(7))
                .is_ok()
        );
        assert!(channels.channels[0].fragment.is_none());
        let mut create = vec![0x10, 8];
        create.extend_from_slice(DISPLAY_NAME);
        let response = channels
            .receive_tunnel(TransportProtocol::Lossy, &create)
            .unwrap();
        assert!(
            matches!(&response[0], Action::Event(ChannelEvent::SendTunnel { protocol: TransportProtocol::Lossy, payloads })
            if payloads == &[vec![0x10, 8, 0x90, 4, 7, 0x80]])
        );
    }

    #[test]
    fn soft_sync_prefers_reliable_outgoing_and_rejects_partial_lossy_migration() {
        let mut channels = DynamicChannels::new(Limits::default());
        create(&mut channels, 7);
        channels
            .tunnel_ready(TransportProtocol::Lossy, true)
            .unwrap();
        channels
            .tunnel_ready(TransportProtocol::Reliable, true)
            .unwrap();
        channels.receive(&[0x20, 7, 20, 5]).unwrap();
        assert!(
            channels
                .receive(&sync(7, TransportProtocol::Lossy))
                .is_err()
        );
        channels.channels[0].fragment = None;
        let actions = channels
            .receive(&sync(7, TransportProtocol::Lossy))
            .unwrap();
        assert!(
            matches!(&actions[0], Action::Synchronize(bytes) if bytes == &[0x90, 0, 1, 0, 0, 0, 1, 0, 0, 0])
        );
        assert_eq!(channels.outgoing(7), Some(TransportProtocol::Reliable));
        assert!(
            wrap_for(
                7,
                vec![Action::Send(vec![0; 767])],
                4096,
                Some(TransportProtocol::Lossy),
                Framing::Lite
            )
            .is_err()
        );
    }

    #[test]
    fn latest_resize_waits_for_display_capabilities() {
        let mut display = DynamicChannels::new(Limits::default());
        assert!(display.resize(1280, 720).unwrap().is_empty());
        assert!(display.resize(1920, 1080).unwrap().is_empty());
        create(&mut display, 70_000);
        let actions = display.receive(&caps(70_000)).unwrap();
        assert!(matches!(
            actions[0],
            Action::Event(ChannelEvent::DisplayReady)
        ));
        let Action::Send(layout) = &actions[1] else {
            panic!("missing layout")
        };
        assert_eq!(&layout[..5], &[0x32, 0x70, 0x11, 1, 0]);
        assert_eq!(u32::from_le_bytes(layout[33..37].try_into().unwrap()), 1920);
        assert_eq!(u32::from_le_bytes(layout[37..41].try_into().unwrap()), 1080);
        assert!(display.resize(1001, 720).is_err());
        assert!(display.resize(4000, 2160).is_err());
    }

    #[test]
    fn resizing_retains_desktop_scale_before_and_after_channel_negotiation() {
        let mut display = DynamicChannels::new(Limits::default());
        display.configure(&ClientConfig {
            desktop_scale: 150,
            ..Default::default()
        });
        assert!(display.resize(1280, 720).unwrap().is_empty());
        create(&mut display, 7);
        let actions = display.receive(&caps(7)).unwrap();
        let Action::Send(layout) = &actions[1] else {
            panic!("missing layout")
        };
        assert_eq!(&layout[50..54], &150u32.to_le_bytes());
        assert_eq!(&layout[54..58], &100u32.to_le_bytes());
        let actions = display.resize(1920, 1080).unwrap();
        let Action::Send(layout) = &actions[0] else {
            panic!("missing layout")
        };
        assert_eq!(&layout[50..54], &150u32.to_le_bytes());
        display
            .layout(LayoutRequest::explicit(vec![Monitor {
                scale: 200,
                ..Monitor::primary(1280, 720)
            }]))
            .unwrap();
        let actions = display.resize(1920, 1080).unwrap();
        let Action::Send(layout) = &actions[0] else {
            panic!("missing layout")
        };
        assert_eq!(&layout[50..54], &200u32.to_le_bytes());
    }

    #[test]
    fn an_unknown_long_listener_is_declined_and_its_id_can_be_reused() {
        let mut channels = DynamicChannels::new(Limits::default());
        create(&mut channels, 7);
        let mut request = vec![0x10, 8];
        request.resize(2 + 256, b'x');
        request.push(0);
        assert!(matches!(channels.receive(&request).unwrap().as_slice(),
            [Action::Send(reply)] if reply[2..] == CHANNEL_NOT_FOUND.to_le_bytes()));
        assert!(
            matches!(channels.receive(b"\x10\x08ECHO\0").unwrap().as_slice(),
            [Action::Send(reply)] if reply[2..] == [0; 4])
        );
    }

    #[test]
    fn rejects_unregistered_channels_and_unbounded_fragments() {
        let mut display = DynamicChannels::new(Limits::default());
        create(&mut display, 7);
        let mut request = vec![0x10, 8];
        request.extend_from_slice(b"audio\x80\0"); // Unsupported ANSI name, still a valid create request.
        let response = display.receive(&request).unwrap();
        assert!(
            matches!(&response[0], Action::Send(bytes) if bytes[2..] == CHANNEL_NOT_FOUND.to_le_bytes())
        );
        assert!(
            display
                .receive(&[0x28, 7, 0xff, 0xff, 0xff, 0x7f, 0])
                .is_err()
        );
        assert!(display.receive(&[0x30, 8, 0]).unwrap().is_empty());
        assert!(display.receive(&[0x24, 8, 1]).is_err()); // truncated two-byte total length
        assert!(display.receive(&[0x20, 8, 1, 9, 9]).is_err());
        assert!(
            display
                .receive(&[0x28, 8, 0xff, 0xff, 0xff, 0x7f, 0])
                .is_err()
        );
        assert!(display.receive(&[0x40, 8]).unwrap().is_empty());
    }

    #[test]
    fn server_capabilities_reject_pending_size_without_losing_the_channel() {
        let mut display = DynamicChannels::new(Limits::default());
        display.resize(1920, 1080).unwrap();
        create(&mut display, 7);
        let caps = display_caps(7, 1280, 720);
        let actions = display.receive(&caps).unwrap();
        assert!(matches!(
            actions[0],
            Action::Event(ChannelEvent::DisplayReady)
        ));
        assert!(matches!(
            actions[1],
            Action::Event(ChannelEvent::RequestRejected(Error::Limit(
                "server display area"
            )))
        ));
        assert_eq!(actions.len(), 2);
        assert_eq!(display.resize(1280, 720).unwrap().len(), 1);
    }

    #[test]
    fn only_the_latest_unfulfilled_viewport_follows_new_display_capabilities() {
        let mut display = DynamicChannels::new(Limits::default());
        create(&mut display, 7);
        let low = display_caps(7, 1280, 720);
        display.receive(&low).unwrap();
        let limit = Some(Error::Limit("server display area"));
        for width in [2560, 1920] {
            assert_eq!(
                display
                    .layout(LayoutRequest::viewport(width, 1080, 150))
                    .err(),
                limit
            );
        }
        let update = display.receive(&caps(7)).unwrap();
        let [
            Action::Event(ChannelEvent::DisplayReady),
            Action::Send(layout),
            Action::Event(ChannelEvent::ViewportSubmitted(target)),
        ] = update.as_slice()
        else {
            panic!("expected the latest viewport on the newly capable channel");
        };
        assert_eq!(&layout[30..34], &1920u32.to_le_bytes());
        assert_eq!(&layout[50..54], &150u32.to_le_bytes());
        assert_eq!(
            (target.width, target.height, target.scale),
            (1920, 1080, 150)
        );
        display.receive(&low).unwrap();
        assert_eq!(
            display
                .layout(LayoutRequest::viewport(1920, 1080, 150))
                .err(),
            limit
        );
        assert!(matches!(
            display
                .layout(LayoutRequest::viewport(1024, 768, 100))
                .unwrap()
                .as_slice(),
            [
                Action::Send(_),
                Action::Event(ChannelEvent::ViewportSubmitted(_))
            ]
        ));
        assert!(matches!(
            display.receive(&caps(7)).unwrap().as_slice(),
            [Action::Event(ChannelEvent::DisplayReady)]
        ));
        display.receive(&low).unwrap();
        assert_eq!(
            display
                .layout(LayoutRequest::viewport(1920, 1080, 150))
                .err(),
            limit
        );
        display.cancel_viewport();
        assert!(matches!(
            display.receive(&caps(7)).unwrap().as_slice(),
            [Action::Event(ChannelEvent::DisplayReady)]
        ));
    }

    #[test]
    fn rejected_viewport_scale_does_not_change_subsequent_explicit_resize() {
        let mut display = DynamicChannels::new(Limits::default());
        create(&mut display, 7);
        let low = display_caps(7, 1280, 720);
        display.receive(&low).unwrap();
        assert_eq!(
            display
                .layout(LayoutRequest::viewport(1920, 1080, 150))
                .err(),
            Some(Error::Limit("server display area"))
        );
        display.cancel_viewport();
        let actions = display.resize(1280, 720).unwrap();
        let [Action::Send(layout)] = actions.as_slice() else {
            panic!("expected a monitor layout");
        };
        assert_eq!(&layout[50..54], &100u32.to_le_bytes());
    }

    #[test]
    fn cancelling_a_viewport_preserves_initial_monitor_validation() {
        for width in [1280, 1281] {
            let mut display = DynamicChannels::new(Limits::default());
            display.configure(&ClientConfig {
                monitors: vec![Monitor::primary(width, 720)],
                ..Default::default()
            });
            display.cancel_viewport();
            create(&mut display, 7);
            let actions = display.receive(&caps(7)).unwrap();
            assert!(matches!(
                actions[0],
                Action::Event(ChannelEvent::DisplayReady)
            ));
            if width == 1280 {
                assert!(matches!(actions[1], Action::Send(_)));
            } else {
                assert!(matches!(
                    actions[1],
                    Action::Event(ChannelEvent::RequestRejected(Error::Invalid(_)))
                ));
            }
        }
    }

    #[test]
    fn complete_dynamic_messages_use_the_received_bytes_until_dispatch() {
        let payload = b"dynamic payload";
        for first in [None, Some(payload.len())] {
            let message = reassemble(&mut None, first, Cow::Borrowed(payload))
                .unwrap()
                .unwrap();
            assert_eq!(message.as_ref(), payload);
            assert_eq!(message.as_ptr(), payload.as_ptr());
        }
    }

    #[test]
    fn reassembles_display_caps_across_dynamic_fragments() {
        let mut display = DynamicChannels::new(Limits::default());
        create(&mut display, 7);
        let caps = caps(7);
        let mut first = vec![0x20, 7, 20];
        first.extend_from_slice(&caps[2..10]);
        assert!(display.receive(&first).unwrap().is_empty());
        let mut last = vec![0x30, 7];
        last.extend_from_slice(&caps[10..]);
        let actions = display.receive(&last).unwrap();
        assert!(matches!(
            actions[0],
            Action::Event(ChannelEvent::DisplayReady)
        ));
    }
    #[test]
    fn sends_two_monitors_after_capabilities_and_keeps_audio_channel_separate() {
        let mut display = DynamicChannels::new(Limits::default());
        display.configure(&ClientConfig {
            audio_input: true,
            ..Default::default()
        });
        display.receive(&[0x50, 0, 1, 0]).unwrap();
        let mut create = vec![0x10, 1];
        create.extend_from_slice(DISPLAY_NAME);
        display.receive(&create).unwrap();
        let mut audio = vec![0x10, 2];
        audio.extend_from_slice(b"AUDIO_INPUT\0");
        display.receive(&audio).unwrap();
        assert_eq!(display.receive(&[0x30, 2, 1, 2, 0, 0, 0]).unwrap().len(), 1);
        display
            .layout(LayoutRequest::explicit(vec![
                Monitor::primary(1280, 720),
                Monitor {
                    left: 1280,
                    top: 0,
                    width: 1280,
                    height: 720,
                    primary: false,
                    scale: 100,
                    orientation: 0,
                },
            ]))
            .unwrap();
        let mut caps = vec![0x30, 1];
        for value in [5u32, 20, 2, 4096, 2160] {
            caps.extend_from_slice(&value.to_le_bytes());
        }
        let actions = display.receive(&caps).unwrap();
        let Action::Send(layout) = actions.last().unwrap() else {
            panic!("monitor layout")
        };
        assert_eq!(u32::from_le_bytes(layout[14..18].try_into().unwrap()), 2);
        assert_eq!(layout.len(), 98);
    }
}
