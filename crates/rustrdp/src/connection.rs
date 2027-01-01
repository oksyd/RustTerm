//! Authenticated RDP negotiation, channel connection, licensing and activation.
//!
//! Layouts and state transitions follow [MS-RDPBCGR] sections 2.2.1 and 3.2.5.3:
//! <https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdpbcgr/5073f4ed-1e93-45e1-b039-6e30c385867c>.
//! For enhanced security the caller verifies TLS and completes any selected
//! CredSSP or RDSTLS exchange before calling [`Connector::start`].
//! No password is accepted, retained or retransmitted by this protocol engine.

mod activation;
#[cfg(feature = "enterprise")]
mod broker;
mod gcc;
#[cfg(feature = "licensing")]
pub mod licensing;
mod message_channel;
mod redirection;

#[cfg(feature = "enterprise")]
pub use broker::{BrokerRedirection, broker_request};
pub(crate) use redirection::payload as redirection_payload;
pub use redirection::{
    ServerRedirection, parse_redirection_negotiation_response, redirection_request,
};

pub(crate) use activation::{ActivationFinalizer, reactivate};
pub(crate) use message_channel::{Message, MessageChannel};

use crate::{
    ClientConfig, ConnectionInfo, Error, Event, GraphicsFrame, Result, Session,
    session::FrameCallback,
    wire::{self, Reader},
};

/// MS-RDPBCGR 3.1.5.1.1, MCS Disconnect Provider Ultimatum with
/// rn-user-requested (3). Send once on local disconnect, then close the transport.
pub const USER_DISCONNECT: [u8; 9] = [3, 0, 0, 9, 2, 0xf0, 0x80, 0x21, 0x80];

/// Negotiated security layer for this RDP connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum SecurityProtocol {
    /// TLS with interactive logon on the remote desktop, explicitly selected.
    Tls = 1,
    /// TLS with CredSSP authentication.
    Hybrid = 2,
    /// TLS/CredSSP followed by an Early User Authorization Result.
    HybridEx = 8,
    /// TLS with a server-issued RDSTLS handoff token, after a trusted redirection.
    RdsTls = 4,
}

/// Security policy used for both halves of an X.224 exchange. Every policy
/// rejects protocols it did not request, including server-initiated downgrades.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NegotiationMode {
    /// Require CredSSP.
    #[default]
    Nla,
    /// Require a positive capability response before using empty TSPasswordCreds.
    #[cfg(feature = "enterprise")]
    RestrictedAdmin,
    /// Require TLS, leaving authentication to the desktop logon screen.
    TlsOnly,
    /// A trusted handoff with a server-supplied routing and authentication token.
    RdsTls,
}

impl NegotiationMode {
    /// Encode MS-RDPBCGR 2.2.1.1. Routing information precedes TLS.
    pub fn request(self, route: Option<&[u8]>) -> Result<Vec<u8>> {
        let mut packet = vec![3, 0, 0, 19, 14, 0xe0, 0, 0, 0, 0, 0];
        if let Some(token) = route {
            let token = token.trim_suffix(b"\r\n");
            if token.is_empty() || token.len() > 239 || token.iter().any(u8::is_ascii_control) {
                return Err(Error::Invalid("redirection routing token"));
            }
            let length = 21 + token.len();
            packet[2..4].copy_from_slice(&(length as u16).to_be_bytes());
            packet[4] = (length - 5) as u8;
            packet.extend_from_slice(token);
            packet.extend_from_slice(b"\r\n");
        } else if self == Self::RdsTls {
            return Err(Error::Invalid("missing RDSTLS routing token"));
        }
        let (protocols, flags) = match self {
            Self::Nla => (gcc::REQUESTED_PROTOCOLS, 0),
            #[cfg(feature = "enterprise")]
            Self::RestrictedAdmin => (gcc::REQUESTED_PROTOCOLS, 1),
            Self::TlsOnly => (SecurityProtocol::Tls as u32, 0),
            Self::RdsTls => (SecurityProtocol::RdsTls as u32, 0),
        };
        packet.extend_from_slice(&[1, flags, 8, 0]);
        packet.extend_from_slice(&protocols.to_le_bytes());
        Ok(packet)
    }

    /// Validate a complete Connection Confirm against this exact request policy.
    pub fn response(self, packet: &[u8]) -> Result<NegotiationResponse> {
        negotiation_response(packet, self)
    }
}

/// Server capabilities selected by the X.224 negotiation response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NegotiationResponse {
    /// Security protocol to authenticate before starting the connector.
    pub protocol: SecurityProtocol,
    /// Whether initial monitor layout and extended monitor attributes may be sent.
    pub extended_client_data_supported: bool,
}

/// Select the server-side process before X.224 using MS-RDPEPS 2.2.1.
/// None encodes version 1. A string selects version 2 and is NUL terminated
/// for VM selection. The packet precedes TLS, so it must not contain secrets.
#[cfg(feature = "enterprise")]
pub fn preconnection_pdu(id: u32, selector: Option<&str>) -> Result<Vec<u8>> {
    let mut packet = vec![0; 16];
    packet[8] = if selector.is_some() { 2 } else { 1 };
    packet[12..].copy_from_slice(&id.to_le_bytes());
    if let Some(selector) = selector {
        if selector.contains('\0') {
            return Err(Error::Invalid("preconnection selector"));
        }
        let count = selector.encode_utf16().count() + usize::from(!selector.is_empty());
        let count = u16::try_from(count).map_err(|_| Error::Limit("preconnection selector"))?;
        packet.extend_from_slice(&count.to_le_bytes());
        if count != 0 {
            packet.extend(
                selector
                    .encode_utf16()
                    .chain([0])
                    .flat_map(u16::to_le_bytes),
            );
        }
    }
    let length = packet.len() as u32;
    packet[..4].copy_from_slice(&length.to_le_bytes());
    Ok(packet)
}

/// X.224 connection request advertising only TLS with CredSSP authentication.
/// No username cookie is sent before the server has been authenticated.
pub fn negotiation_request() -> Vec<u8> {
    let mut packet = vec![3, 0, 0, 19, 14, 0xe0, 0, 0, 0, 0, 0, 1, 0, 8, 0];
    packet.extend_from_slice(&gcc::REQUESTED_PROTOCOLS.to_le_bytes());
    packet
}

/// Validate the complete TPKT/X.224 Connection Confirm and its selected protocol.
pub fn parse_negotiation_response(packet: &[u8]) -> Result<SecurityProtocol> {
    Ok(parse_negotiation_response_details(packet)?.protocol)
}

/// Validate negotiation and retain display capability flags for
/// [`Connector::from_negotiation`].
pub fn parse_negotiation_response_details(packet: &[u8]) -> Result<NegotiationResponse> {
    NegotiationMode::Nla.response(packet)
}

fn negotiation_response(packet: &[u8], mode: NegotiationMode) -> Result<NegotiationResponse> {
    let mut reader = Reader::new(packet);
    if reader.u8()? != 3 || reader.u8()? != 0 || usize::from(reader.u16_be()?) != packet.len() {
        return Err(Error::Invalid("negotiation TPKT header"));
    }
    if usize::from(reader.u8()?) + 5 != packet.len() || reader.u8()? != 0xd0 {
        return Err(Error::Invalid("X.224 Connection Confirm"));
    }
    reader.skip(4)?; // destination and source references
    if reader.u8()? != 0 {
        return Err(Error::Unsupported("X.224 transport class"));
    }
    if reader.is_empty() {
        return Err(Error::Unsupported("server without NLA negotiation"));
    }
    let kind = reader.u8()?;
    let flags = reader.u8()?;
    if reader.u16_le()? != 8 {
        return Err(Error::Invalid("RDP negotiation structure length"));
    }
    let value = reader.u32_le()?;
    reader.finish()?;
    let redirected = mode == NegotiationMode::RdsTls;
    #[cfg(feature = "enterprise")]
    if kind == 2 && mode == NegotiationMode::RestrictedAdmin && flags & 8 == 0 {
        return Err(Error::Unsupported("restricted admin mode"));
    }
    let protocol = match (kind, value) {
        (2, 1) if mode == NegotiationMode::TlsOnly => SecurityProtocol::Tls,
        (2, _) if mode == NegotiationMode::TlsOnly => {
            return Err(Error::Unsupported("server did not select TLS"));
        }
        (2, 2) if !redirected => SecurityProtocol::Hybrid,
        (2, 8) if !redirected => SecurityProtocol::HybridEx,
        (2, 4) if redirected => SecurityProtocol::RdsTls,
        (2, _) if redirected => return Err(Error::Unsupported("server did not select RDSTLS")),
        (2, _) => return Err(Error::Unsupported("server selected a protocol without NLA")),
        (3, _) => return Err(Error::NegotiationFailure(value)),
        _ => return Err(Error::Invalid("RDP negotiation response type")),
    };
    Ok(NegotiationResponse {
        protocol,
        extended_client_data_supported: flags & 1 != 0,
    })
}

/// Actions produced by one connection step.
///
/// Send all `packets` through the authenticated transport, then process `events`.
/// Once `session` is present, publish its initial graphics and transfer all
/// subsequent frames to it; the connector has completed its work.
#[must_use = "handshake packets, events and the transferred session must be handled"]
#[derive(Default)]
pub struct HandshakeOutput {
    /// Complete outbound packets in their required wire order.
    pub packets: Vec<Vec<u8>>,
    /// Non-wire events received during activation, including clipboard updates.
    pub events: Vec<Event>,
    /// The active session, retaining early graphics, channels and bulk history.
    pub session: Option<Session>,
    /// A verified new or upgraded CAL for the caller's protected license store.
    #[cfg(feature = "licensing")]
    pub issued_license: Option<licensing::IssuedLicense>,
}

enum State {
    Ready,
    ConnectResponse,
    AttachUser { skip_channel_join: bool },
    Join { channels: Vec<u16>, next: usize },
    License,
    DemandActive,
    Finalizing(Box<Session>),
    Connected,
    Failed,
}

/// A single-use, transport-independent RDP connection state machine.
///
/// Feed complete decrypted TPKT frames; fast-path frames are also accepted during
/// final activation. An error permanently fails the connector; drop the transport
/// and construct a new one to retry.
pub struct Connector {
    config: ClientConfig,
    protocol: SecurityProtocol,
    cluster: Option<gcc::Cluster>,
    extended_client_data_supported: bool,
    pointer_composition: bool,
    #[cfg(feature = "auto-reconnect")]
    reconnect: Option<crate::AutoReconnectCookie>,
    info: ConnectionInfo,
    state: State,
    multitransport: crate::multitransport::State,
    message_channel: MessageChannel,
    #[cfg(feature = "graphics")]
    graphics_cache: crate::gfx::BitmapCacheSize,
    persistent_bitmaps: Option<Vec<crate::CachedBitmap>>,
    #[cfg(feature = "licensing")]
    licensing: Option<licensing::LicenseClient>,
    #[cfg(feature = "licensing")]
    license_resets: u8,
}

impl Connector {
    /// Resume a dropped connection after authenticating the same TLS peer and user.
    /// The cookie is consumed by the first Client Info PDU. Do not persist it.
    #[cfg(feature = "auto-reconnect")]
    #[must_use]
    pub fn with_reconnect_cookie(mut self, cookie: crate::AutoReconnectCookie) -> Self {
        self.config.auto_reconnect = true;
        self.reconnect = Some(cookie);
        self
    }

    fn send_client_info(&mut self) -> Result<Vec<u8>> {
        #[cfg(feature = "auto-reconnect")]
        let cookie = self.reconnect.take();
        #[cfg(feature = "auto-reconnect")]
        let packet = cookie.as_ref().map(crate::AutoReconnectCookie::packet);
        #[cfg(not(feature = "auto-reconnect"))]
        let packet = None;
        self.info.reconnecting = packet.is_some();
        client_info(&self.config, &self.info, packet)
    }

    /// Choose whether to draw the remote pointer into desktop pixels, including
    /// frames received during activation. Defaults to enabled. Set this before
    /// [starting the handshake](Self::start) when rendering the pointer separately.
    #[must_use]
    pub fn with_pointer_composition(mut self, enabled: bool) -> Self {
        self.pointer_composition = enabled;
        self
    }

    /// Advertise session redirection in CS_CLUSTER. Supply a session ID only
    /// when reconnecting in response to an authenticated Server Redirection PDU.
    #[must_use]
    pub fn with_server_redirection(mut self, session_id: Option<u32>) -> Self {
        self.cluster = Some(gcc::Cluster {
            session_id: session_id.or(self.config.desktop.admin.then_some(0)),
        });
        self
    }

    /// Advertise the standard 100 MiB graphics pipeline bitmap cache. Call this
    /// before [starting the handshake](Self::start). The default preference is
    /// 16 MiB. Storage grows as the server caches bitmaps, up to the negotiated limit.
    #[cfg(feature = "graphics")]
    #[must_use]
    pub fn with_standard_graphics_cache(mut self) -> Self {
        self.graphics_cache = crate::gfx::BitmapCacheSize::Standard;
        self
    }

    /// Offer a previous connection's graphics bitmaps to this server. Pass an empty
    /// vector to enable export on the first connection. The caller must protect the
    /// pixels and isolate them by authenticated server and user.
    #[must_use]
    pub fn with_persistent_bitmap_cache(mut self, bitmaps: Vec<crate::CachedBitmap>) -> Self {
        self.persistent_bitmaps = Some(bitmaps);
        self
    }

    /// Inspect an authenticated frame for a server handoff before activation.
    /// The returned sensitive payload must not be logged. If present, discard
    /// this connector and its transport before authenticating the new session.
    pub fn server_redirection<'a>(&self, packet: &'a [u8]) -> Result<Option<&'a [u8]>> {
        if matches!(
            self.state,
            State::License | State::DemandActive | State::Finalizing(_)
        ) {
            redirection::payload(packet, self.info.io_channel_id, None)
        } else {
            Ok(None)
        }
    }
    /// Validate preferences and create a connection without performing I/O.
    ///
    /// `protocol` must be the result of [`parse_negotiation_response`]. Before
    /// calling [`Self::start`], authenticate TLS/CredSSP on the same transport.
    /// Initial multi-monitor layouts require [`Self::from_negotiation`] instead,
    /// because this constructor does not receive the server capability flags.
    pub fn new(config: ClientConfig, protocol: SecurityProtocol) -> Result<Self> {
        Self::from_negotiation(
            config,
            NegotiationResponse {
                protocol,
                extended_client_data_supported: false,
            },
        )
    }

    /// Create a connector using validated security and display negotiation.
    ///
    /// Obtain `negotiation` from [`parse_negotiation_response_details`] and
    /// authenticate TLS/CredSSP before calling [`Self::start`]. Initial multi-monitor
    /// layouts require server support for extended client data. Desktop scale
    /// remains a preference in the core block and may be ignored by older servers.
    pub fn from_negotiation(
        config: ClientConfig,
        negotiation: NegotiationResponse,
    ) -> Result<Self> {
        config.validate()?;
        if config.monitors.len() > 1 && !negotiation.extended_client_data_supported {
            return Err(Error::Unsupported("initial monitor layout"));
        }
        if gcc::requested_channels(&config).len() > config.limits.max_static_channels {
            return Err(Error::Limit("static channel count"));
        }
        let info = ConnectionInfo {
            user_id: 0,
            server_id: 1002,
            io_channel_id: 0,
            share_id: 0,
            width: config.width,
            height: config.height,
            color_depth: config.color_depth.bits_per_pixel(),
            channels: Vec::new(),
            fastpath_input: false,
            unicode_input: false,
            relative_mouse: false,
            mouse_extended: false,
            horizontal_wheel: false,
            vc_chunk_size: 1600,
            surface_commands: 0,
            nscodec: false,
            frame_acknowledgements: false,
            refresh_rect_supported: false,
            rail_support: 0,
            reconnecting: false,
            suppress_output_supported: false,
            message_channel_id: None,
            multitransport_flags: 0,
        };
        let cluster = config.desktop.admin.then_some(gcc::Cluster {
            session_id: Some(0),
        });
        Ok(Self {
            config,
            protocol: negotiation.protocol,
            cluster,
            pointer_composition: true,
            #[cfg(feature = "auto-reconnect")]
            reconnect: None,
            extended_client_data_supported: negotiation.extended_client_data_supported,
            info,
            state: State::Ready,
            multitransport: crate::multitransport::State::default(),
            message_channel: MessageChannel::default(),
            #[cfg(feature = "graphics")]
            graphics_cache: crate::gfx::BitmapCacheSize::Small,
            persistent_bitmaps: None,
            #[cfg(feature = "licensing")]
            licensing: None,
            #[cfg(feature = "licensing")]
            license_resets: 0,
        })
    }

    /// Report an early multitransport handshake result without waiting for activation.
    ///
    /// The tunnel must authenticate the primary server's certificate before a
    /// successful status is reported. This returns the TCP message-channel reply.
    pub fn complete_multitransport(&mut self, request_id: u32, status: u32) -> Result<Vec<Event>> {
        if let State::Finalizing(session) = &mut self.state {
            return session.complete_multitransport(request_id, status);
        }
        if !matches!(self.state, State::License | State::DemandActive) {
            return Err(Error::Invalid("multitransport handshake phase"));
        }
        let request = self.multitransport.complete(request_id, status)?;
        let channel = self
            .info
            .message_channel_id
            .ok_or(Error::Invalid("missing message channel"))?;
        Ok(vec![Event::Send(wire::mcs_send_data(
            self.info.user_id,
            channel,
            &request.response(status),
        )?)])
    }

    /// Enable CAL exchange using a caller-owned stable identity and fresh entropy.
    /// Persist any issued license for subsequent connections with the same identity.
    ///
    /// Call before [`Self::start`]. A cached CAL must belong to the same client
    /// identity and authenticated server context. The caller supplies fresh
    /// CSPRNG output for every new connection, including failed-connection retries.
    #[cfg(feature = "licensing")]
    pub fn with_licensing(
        mut self,
        identity: licensing::LicenseIdentity,
        entropy: licensing::LicenseEntropy,
        cached: Option<licensing::IssuedLicense>,
    ) -> Result<Self> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::Invalid("licensing configured after connector start"));
        }
        self.configure_licensing(identity, entropy, cached)?;
        Ok(self)
    }

    /// Check whether a server license request needs a local CAL lookup before
    /// advancing this packet. A valid-client indication needs no storage access.
    #[cfg(feature = "licensing")]
    pub fn license_requested(&self, packet: &[u8]) -> bool {
        matches!(self.state, State::License)
            && self.licensing.is_none()
            && packet.len() <= self.config.limits.max_pdu
            && matches!(
                io_data(packet, &self.info).and_then(license_preamble),
                Ok((1, _, _))
            )
    }

    /// Supply the authenticated peer's license and fresh randomness once, either
    /// before startup or when [`Self::license_requested`] returns true.
    #[cfg(feature = "licensing")]
    pub fn configure_licensing(
        &mut self,
        identity: licensing::LicenseIdentity,
        entropy: licensing::LicenseEntropy,
        cached: Option<licensing::IssuedLicense>,
    ) -> Result<()> {
        if !matches!(self.state, State::Ready | State::License) || self.licensing.is_some() {
            return Err(Error::Invalid(
                "licensing exchange already configured or closed",
            ));
        }
        self.licensing = Some(licensing::LicenseClient::new(
            &self.config,
            identity,
            entropy,
            cached,
        )?);
        Ok(())
    }

    /// Start after negotiation and any external security exchange, including
    /// the HYBRID_EX early authorization result when selected.
    pub fn start(&mut self) -> Result<Vec<u8>> {
        let state = std::mem::replace(&mut self.state, State::Failed);
        if !matches!(state, State::Ready) {
            #[cfg(feature = "licensing")]
            {
                self.licensing = None;
            }
            return Err(Error::Invalid("connector already started"));
        }
        let packet = gcc::connect_initial(
            &self.config,
            self.protocol,
            self.extended_client_data_supported,
            self.cluster,
        )
        .and_then(|packet| {
            if packet.len() > self.config.limits.max_pdu {
                Err(Error::Limit("MCS Connect Initial"))
            } else {
                Ok(packet)
            }
        });
        if packet.is_ok() {
            self.state = State::ConnectResponse;
        } else {
            #[cfg(feature = "licensing")]
            {
                self.licensing = None;
            }
        }
        packet
    }

    /// Process one complete decrypted frame and return the next protocol actions.
    ///
    /// Preserve network order and handle each output before feeding another
    /// frame. Any error is terminal. On success, take [`HandshakeOutput::session`]
    /// when present instead of constructing or replaying a separate session.
    pub fn advance(&mut self, packet: &[u8]) -> Result<HandshakeOutput> {
        self.advance_with_callback(packet, None)
    }

    /// Process a handshake packet and expose complete frames during activation.
    ///
    /// The callback has the same borrowing and damage semantics as
    /// [`Session::process_with_frames`]. Retain acknowledgement tokens with their
    /// rendered frames and submit them once [`HandshakeOutput::session`] becomes
    /// available. This preserves early frames before later updates change them.
    pub fn advance_with_frames(
        &mut self,
        packet: &[u8],
        mut on_frame: impl FnMut(GraphicsFrame<'_>),
    ) -> Result<HandshakeOutput> {
        self.advance_with_callback(packet, Some(&mut on_frame))
    }

    fn advance_with_callback(
        &mut self,
        packet: &[u8],
        on_frame: Option<&mut FrameCallback<'_>>,
    ) -> Result<HandshakeOutput> {
        let result = self.advance_packet(packet, on_frame);
        #[cfg(feature = "licensing")]
        if result.is_err() {
            self.licensing = None;
        }
        result
    }

    fn advance_packet(
        &mut self,
        packet: &[u8],
        on_frame: Option<&mut FrameCallback<'_>>,
    ) -> Result<HandshakeOutput> {
        let state = std::mem::replace(&mut self.state, State::Failed);
        if packet.len() > self.config.limits.max_pdu {
            return Err(Error::Limit("handshake packet"));
        }
        let mut output = HandshakeOutput::default();
        if !matches!(state, State::Ready | State::Connected | State::Failed)
            && let Some(reason) = wire::mcs_disconnect(packet)?
        {
            output.events.push(Event::Disconnected { reason });
            return Ok(output);
        }
        if matches!(state, State::License | State::DemandActive)
            && let Some(message_channel) = self.info.message_channel_id
        {
            let (_, channel, data) = wire::mcs_indication(packet)?;
            if channel == message_channel {
                match self.message_channel.receive(data)? {
                    Message::Multitransport(data) => {
                        let request = self
                            .multitransport
                            .request(data, self.info.multitransport_flags)?;
                        output.events.push(Event::MultitransportRequest(request));
                    }
                    Message::Response(data) => output.packets.push(wire::mcs_send_data(
                        self.info.user_id,
                        message_channel,
                        &data,
                    )?),
                    Message::Accepted => {}
                }
                self.state = state;
                return Ok(output);
            }
            let security_length = if matches!(state, State::License) {
                4
            } else {
                0
            };
            self.message_channel
                .record_data(data.len().saturating_sub(security_length));
        }
        self.state = match state {
            State::ConnectResponse => {
                let server = gcc::connect_response_for(packet, &self.config, self.protocol)?;
                self.info.io_channel_id = server.io_channel;
                self.info.channels = server.channels;
                self.info.message_channel_id = server.message_channel;
                self.info.multitransport_flags = server.multitransport_flags;
                output.packets.push(wire::x224_data(&[4, 1, 0, 1, 0])?);
                output.packets.push(wire::x224_data(&[0x28])?);
                State::AttachUser {
                    skip_channel_join: server.skip_channel_join,
                }
            }
            State::AttachUser { skip_channel_join } => {
                self.info.user_id = attach_user(packet)?;
                let mut channels = vec![self.info.user_id, self.info.io_channel_id];
                channels.extend(self.info.message_channel_id);
                channels.extend(self.info.channels.iter().map(|channel| channel.id));
                if channels.iter().skip(1).any(|id| *id == self.info.user_id) {
                    return Err(Error::Invalid("MCS user/channel collision"));
                }
                // MS-RDPBCGR 3.2.5.3.8: Attach User Confirm completes all
                // channel joins when both peers advertised the optimization.
                if skip_channel_join {
                    output.packets.push(self.send_client_info()?);
                    State::License
                } else {
                    output
                        .packets
                        .push(join_channel(self.info.user_id, channels[0])?);
                    State::Join { channels, next: 0 }
                }
            }
            State::Join { channels, next } => {
                confirm_join(packet, self.info.user_id, channels[next])?;
                if next + 1 == channels.len() {
                    output.packets.push(self.send_client_info()?);
                    State::License
                } else {
                    output
                        .packets
                        .push(join_channel(self.info.user_id, channels[next + 1])?);
                    State::Join {
                        channels,
                        next: next + 1,
                    }
                }
            }
            State::License => {
                let data = io_data(packet, &self.info)?;
                #[cfg(feature = "licensing")]
                if let Some(client) = &mut self.licensing {
                    use licensing::LicenseOutput;
                    match client.process(data)? {
                        LicenseOutput::Reply(reply) => {
                            output.packets.push(wire::mcs_send_data(
                                self.info.user_id,
                                self.info.io_channel_id,
                                &reply,
                            )?);
                            self.state = State::License;
                        }
                        LicenseOutput::Complete(issued) => {
                            output.issued_license = issued;
                            self.state = State::DemandActive;
                            self.licensing = None;
                        }
                        LicenseOutput::Reset => {
                            if self.license_resets >= 3 {
                                return Err(Error::Limit("licensing phase resets"));
                            }
                            self.license_resets += 1;
                            self.licensing = None;
                            self.state = State::License;
                        }
                    }
                    return Ok(output);
                }
                valid_client_license(data)?;
                State::DemandActive
            }
            State::DemandActive => {
                let (source, channel, data) = wire::mcs_indication(packet)?;
                if channel != self.info.io_channel_id {
                    return Err(Error::Invalid("handshake I/O channel"));
                }
                let mut pdus = Reader::new(data);
                let demand = loop {
                    let Some(pdu) = wire::next_share_pdu(&mut pdus)? else {
                        self.state = State::DemandActive;
                        return Ok(output);
                    };
                    if !activation::before_demand(pdu)? {
                        break pdu;
                    }
                };
                output.packets = activation::activate_cached(
                    &self.config,
                    &mut self.info,
                    demand,
                    false,
                    self.persistent_bitmaps.as_mut(),
                )?;
                if source != self.info.server_id {
                    return Err(Error::Invalid("MCS server source"));
                }
                let mut session = Session::activating(self.config.clone(), self.info.clone())?;
                session.set_pointer_composition(self.pointer_composition);
                #[cfg(feature = "graphics")]
                {
                    session.graphics_cache = self.graphics_cache;
                }
                session.restore_bitmaps(self.persistent_bitmaps.take());
                session.multitransport = std::mem::take(&mut self.multitransport);
                session.message_channel = std::mem::take(&mut self.message_channel);
                session.initialize_multitransport()?;
                let mut events = Vec::new();
                if session.share_pdus(pdus.remaining(), &mut events)? {
                    events.push(Event::GraphicsChanged);
                }
                for event in events {
                    match event {
                        Event::Send(packet) => output.packets.push(packet),
                        event => output.events.push(event),
                    }
                }
                if session.is_active() {
                    output.session = Some(session);
                    State::Connected
                } else {
                    State::Finalizing(Box::new(session))
                }
            }
            State::Finalizing(mut session) => {
                for event in session.process_with_callback(packet, on_frame)? {
                    match event {
                        Event::Send(packet) => output.packets.push(packet),
                        event => output.events.push(event),
                    }
                }
                if output
                    .events
                    .iter()
                    .any(|event| matches!(event, Event::Disconnected { .. }))
                {
                    State::Failed
                } else if session.is_active() {
                    output.session = Some(*session);
                    State::Connected
                } else {
                    State::Finalizing(session)
                }
            }
            State::Ready => return Err(Error::Invalid("connector not started")),
            State::Connected => return Err(Error::Invalid("connection already complete")),
            State::Failed => return Err(Error::Invalid("failed connector")),
        };
        Ok(output)
    }
}

#[cfg(test)]
fn indication_frame(source: u16, channel: u16, payload: &[u8]) -> Result<Vec<u8>> {
    let mut data = vec![0x68];
    data.extend_from_slice(
        &source
            .checked_sub(1001)
            .ok_or(Error::Invalid("MCS source"))?
            .to_be_bytes(),
    );
    data.extend_from_slice(&channel.to_be_bytes());
    data.push(0x70);
    wire::put_per_length(&mut data, payload.len())?;
    data.extend_from_slice(payload);
    wire::x224_data(&data)
}

fn io_data<'a>(packet: &'a [u8], info: &ConnectionInfo) -> Result<&'a [u8]> {
    let (_, channel, data) = wire::mcs_indication(packet)?;
    if channel != info.io_channel_id {
        return Err(Error::Invalid("handshake I/O channel"));
    }
    Ok(data)
}

fn attach_user(packet: &[u8]) -> Result<u16> {
    let mut reader = Reader::new(wire::x224_payload(packet)?);
    let kind = reader.u8()?;
    if kind & !2 != 0x2c {
        return Err(Error::Invalid("MCS Attach User Confirm"));
    }
    let result = reader.u8()?;
    if result != 0 {
        return Err(Error::Server(u32::from(result)));
    }
    if kind & 2 == 0 {
        return Err(Error::Invalid("missing MCS user identifier"));
    }
    let user = reader
        .u16_be()?
        .checked_add(1001)
        .ok_or(Error::Invalid("MCS user identifier"))?;
    reader.finish()?;
    Ok(user)
}

fn join_channel(user: u16, channel: u16) -> Result<Vec<u8>> {
    let mut request = vec![0x38];
    request.extend_from_slice(&(user - 1001).to_be_bytes());
    request.extend_from_slice(&channel.to_be_bytes());
    wire::x224_data(&request)
}

fn confirm_join(packet: &[u8], user: u16, channel: u16) -> Result<()> {
    let mut reader = Reader::new(wire::x224_payload(packet)?);
    let kind = reader.u8()?;
    if kind & !2 != 0x3c {
        return Err(Error::Invalid("MCS Channel Join Confirm"));
    }
    let result = reader.u8()?;
    if result != 0 {
        return Err(Error::Server(u32::from(result)));
    }
    if kind & 2 == 0
        || reader.u16_be()? != user - 1001
        || reader.u16_be()? != channel
        || reader.u16_be()? != channel
    {
        return Err(Error::Invalid("MCS channel join confirmation"));
    }
    reader.finish()
}

fn utf16z(value: &str) -> Vec<u8> {
    value
        .encode_utf16()
        .chain(std::iter::once(0))
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn client_info(
    config: &ClientConfig,
    info: &ConnectionInfo,
    cookie: Option<&[u8; 28]>,
) -> Result<Vec<u8>> {
    let domain = utf16z(&config.domain);
    let username = utf16z(&config.username);
    let mut body = vec![0x40, 0, 0, 0]; // SEC_INFO_PKT, Basic Security Header
    body.extend_from_slice(&u32::from(config.desktop.keyboard.language).to_le_bytes());
    // Mouse, Unicode, maximized shell and Windows keys;
    // Request encrypted traffic.
    // INFO_AUTOLOGON is intentionally absent: CredSSP already delegated credentials.
    let mut flags: u32 = 0x0000_0001
        | 0x0000_0002
        | 0x0000_0010
        | 0x0000_0020
        | 0x0000_0040 // INFO_LOGONNOTIFY
        | 0x0001_0000 // INFO_LOGONERRORS
        | 0x0000_0100
        | 0x0000_4000
        | 0x0002_0000;
    flags |= 0x0040_0000; // INFO_VIDEO_DISABLE (TSMF only)
    flags |= match config.audio_output {
        crate::AudioOutput::Off => 0x0008_0000, // INFO_NOAUDIOPLAYBACK
        crate::AudioOutput::Server => 0x0000_2000, // INFO_REMOTECONSOLEAUDIO
        crate::AudioOutput::Client => 0,
    };
    if config.remote_app.is_some() {
        flags |= 0x0000_8000; // INFO_RAIL
        if config.graphics_pipeline {
            flags |= 0x0200_0000;
        } // INFO_HIDEF_RAIL_SUPPORTED
    }
    if config.audio_input {
        flags |= 0x0020_0000; // INFO_AUDIOCAPTURE (MS-RDPEAI)
    }
    if let Some(compression) = config.bulk_compression {
        flags |= 0x80 | ((compression as u32) << 9);
    }
    body.extend_from_slice(&flags.to_le_bytes());
    body.extend_from_slice(&((domain.len() - 2) as u16).to_le_bytes());
    body.extend_from_slice(&((username.len() - 2) as u16).to_le_bytes());
    let shell = utf16z(&config.desktop.alternate_shell);
    let directory = utf16z(&config.desktop.working_directory);
    body.extend_from_slice(&[0; 2]); // no clear-text password
    body.extend_from_slice(&((shell.len() - 2) as u16).to_le_bytes());
    body.extend_from_slice(&((directory.len() - 2) as u16).to_le_bytes());
    body.extend_from_slice(&domain);
    body.extend_from_slice(&username);
    body.extend_from_slice(&[0; 2]);
    body.extend_from_slice(&shell);
    body.extend_from_slice(&directory);

    // The protocol engine does not know the caller's local socket/path. The
    // unspecified IPv4 address conveys that without leaking local metadata.
    let address = utf16z("0.0.0.0");
    body.extend_from_slice(&2u16.to_le_bytes()); // AF_INET
    body.extend_from_slice(&(address.len() as u16).to_le_bytes());
    body.extend_from_slice(&address);
    body.extend_from_slice(&[2, 0, 0, 0]); // empty clientDir
    // performanceFlags requires the preceding time zone and session ID.
    let zone = config
        .time_zone
        .as_ref()
        .map_or(&[0; 172], crate::ClientTimeZone::as_bytes);
    body.extend_from_slice(zone);
    body.extend_from_slice(&0u32.to_le_bytes()); // clientSessionId (ignored)
    // Font smoothing is independent of bitmap compression and color quality.
    // Omitting this opt-in can leave Windows text without ClearType rendering.
    body.extend_from_slice(&config.desktop.performance_flags().to_le_bytes());
    if let Some(cookie) = cookie {
        body.extend_from_slice(&28u16.to_le_bytes());
        body.extend_from_slice(cookie);
    }
    let packet = wire::mcs_send_data(info.user_id, info.io_channel_id, &body);
    #[cfg(feature = "auto-reconnect")]
    if cookie.is_some() {
        zeroize::Zeroize::zeroize(&mut body);
    }
    packet
}

fn license_preamble(packet: &[u8]) -> Result<(u8, u8, Reader<'_>)> {
    let mut reader = Reader::new(packet);
    let security = reader.u16_le()?;
    reader.skip(2)?;
    if security & 0x0080 == 0 || security & 0x0008 != 0 {
        return Err(Error::Invalid("license security header"));
    }
    let kind = reader.u8()?;
    let version = reader.u8()? & 0x0f;
    let length = usize::from(reader.u16_le()?);
    if length != packet.len() - 4 || !matches!(version, 2 | 3) {
        return Err(Error::Invalid("license preamble"));
    }
    Ok((kind, version, reader))
}

fn valid_client_license(packet: &[u8]) -> Result<()> {
    let (kind, _, mut reader) = license_preamble(packet)?;
    if kind != 0xff {
        return Err(Error::Unsupported("RDS license issuance (MS-RDPELE)"));
    }
    let code = reader.u32_le()?;
    if code != 7 {
        return Err(Error::Server(code));
    }
    if reader.u32_le()? != 2 || reader.u16_le()? != 4 || reader.u16_le()? != 0 {
        return Err(Error::Invalid("valid-client license message"));
    }
    reader.finish()
}

#[cfg(test)]
pub(crate) mod tests {
    #[test]
    #[cfg(feature = "enterprise")]
    fn session_selection_matches_both_ms_rdpeps_section_4_examples() {
        assert_eq!(
            super::preconnection_pdu(0xeec699eb, None).unwrap(),
            [16, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 235, 153, 198, 238]
        );
        assert_eq!(
            super::preconnection_pdu(0, Some("TestVM")).unwrap(),
            [
                32, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 7, 0, 84, 0, 101, 0, 115, 0, 116,
                0, 86, 0, 77, 0, 0, 0
            ]
        );
        assert_eq!(
            super::preconnection_pdu(5, Some("🖥")).unwrap()[16..18],
            [3, 0]
        );
        assert_eq!(super::preconnection_pdu(5, Some("")).unwrap().len(), 18);
        assert!(super::preconnection_pdu(0, Some("vm\0other")).is_err());
        assert!(super::preconnection_pdu(0, Some(&"x".repeat(65535))).is_err());
    }
    use super::*;

    fn hex(value: &str) -> Vec<u8> {
        value
            .split_whitespace()
            .map(|byte| u8::from_str_radix(byte, 16).unwrap())
            .collect()
    }

    // MS-RDPBCGR 4.1.4's BER/GCC structure, with TLS security (zero legacy
    // encryption), the HYBRID|HYBRID_EX echo and two allocated static channels.
    fn connect_response() -> Vec<u8> {
        connect_response_with_channels(None, None)
    }

    fn connect_response_with_channels(
        early_flags: Option<u32>,
        message_channel: Option<u16>,
    ) -> Vec<u8> {
        let mut response = hex("03 00 00 68 02 f0 80 7f 66 5e 0a 01 00 02 01 00
             30 1a 02 01 22 02 01 03 02 01 00 02 01 01 02 01 00
             02 01 01 02 03 00 ff f8 02 01 02 04 3a
             00 05 00 14 7c 00 01 2a 14 76 0a 01 01 00 01 c0 00 4d 63 44 6e 24
             01 0c 0c 00 04 00 08 00 0a 00 00 00
             03 0c 0c 00 eb 03 02 00 ec 03 ed 03
             02 0c 0c 00 00 00 00 00 00 00 00 00");
        let initial_length = response.len();
        if let Some(flags) = early_flags {
            response.splice(80..80, flags.to_le_bytes());
            response[70] += 4; // SC_CORE length
        }
        if let Some(id) = message_channel {
            response.extend([4, 0x0c, 6, 0]); // SC_MCS_MSGCHANNEL
            response.extend(id.to_le_bytes());
        }
        let added = (response.len() - initial_length) as u8;
        for length in [3, 9, 45, 67] {
            // enclosing TPKT, MCS and GCC lengths
            response[length] += added;
        }
        response
    }

    pub(crate) fn demand_active() -> Vec<u8> {
        let mut caps = hex("01 00 18 00 01 00 03 00 00 02 00 00 00 00 01 04
                            00 00 00 00 00 00 01 01
                            02 00 1c 00 20 00 01 00 01 00 01 00 00 05 d0 02
                            00 00 01 00 01 00 00 08 01 00 00 00
                            0d 00 58 00 35 01");
        caps.resize(caps.len() + 82, 0);
        let mut body = 1u32.to_le_bytes().to_vec();
        body.extend_from_slice(&4u16.to_le_bytes());
        body.extend_from_slice(&((caps.len() + 4) as u16).to_le_bytes());
        body.extend_from_slice(b"RDP\0");
        body.extend_from_slice(&[3, 0, 0, 0]);
        body.extend_from_slice(&caps);
        body.extend_from_slice(&0u32.to_le_bytes());
        wire::share_control(1002, 1, &body).unwrap()
    }

    fn server_share(kind: u8, payload: &[u8], share_id: u32) -> Vec<u8> {
        let mut request = wire::share_data(1002, 1003, share_id, kind, payload).unwrap();
        request[7] = 0x68;
        wire::mcs_indication(&request).unwrap().2.to_vec()
    }

    fn licensed_connector() -> Connector {
        license_connector(
            Connector::new(ClientConfig::default(), SecurityProtocol::Hybrid).unwrap(),
        )
    }

    fn license_connector(mut connector: Connector) -> Connector {
        let initial = connector.start().unwrap();
        assert_eq!(&initial[7..9], &[0x7f, 0x65]);
        let output = connector.advance(&connect_response()).unwrap();
        assert_eq!(
            output.packets,
            vec![
                wire::x224_data(&[4, 1, 0, 1, 0]).unwrap(),
                wire::x224_data(&[0x28]).unwrap()
            ]
        );
        let attached = connector
            .advance(&wire::x224_data(&[0x2e, 0, 0, 0]).unwrap())
            .unwrap();
        assert_eq!(
            attached.packets,
            [wire::x224_data(&[0x38, 0, 0, 3, 0xe9]).unwrap()]
        );
        assert!(attached.session.is_none());
        for channel in [1001u16, 1003, 1004, 1005] {
            let mut confirm = vec![0x3e, 0, 0, 0];
            confirm.extend_from_slice(&channel.to_be_bytes());
            confirm.extend_from_slice(&channel.to_be_bytes());
            let result = connector
                .advance(&wire::x224_data(&confirm).unwrap())
                .unwrap();
            assert_eq!(result.packets.len(), 1);
        }
        let license = hex("80 00 00 00 ff 03 10 00 07 00 00 00 02 00 00 00 04 00 00 00");
        let licensed = connector
            .advance(&indication_frame(1002, 1003, &license).unwrap())
            .unwrap();
        assert!(licensed.packets.is_empty());
        assert!(licensed.session.is_none());
        connector
    }

    fn activated_connector() -> Connector {
        let mut connector = licensed_connector();
        let activated = connector
            .advance(&indication_frame(1002, 1003, &demand_active()).unwrap())
            .unwrap();
        assert_eq!(activated.packets.len(), 5);
        assert!(connector.info.mouse_extended && connector.info.horizontal_wheel);
        connector
    }

    #[cfg(feature = "auto-reconnect")]
    fn reconnect_cookie() -> crate::AutoReconnectCookie {
        let mut logon = Vec::from(608u16.to_le_bytes());
        for n in [1u32, 28, 28, 1, 42] {
            logon.extend_from_slice(&n.to_le_bytes());
        }
        logon.extend_from_slice(&[0x55; 16]);
        logon.extend_from_slice(&[0; 570]);
        crate::AutoReconnectCookie::from_logon(&logon)
            .unwrap()
            .unwrap()
    }

    #[cfg(feature = "auto-reconnect")]
    #[test]
    fn reconnect_client_info_sends_only_the_derived_verifier_after_authentication() {
        let mut connector = Connector::new(ClientConfig::default(), SecurityProtocol::HybridEx)
            .unwrap()
            .with_reconnect_cookie(reconnect_cookie());
        let initial = connector.start().unwrap();
        let response = connect_response_with_channels(Some(12), None);
        assert_eq!(connector.advance(&response).unwrap().packets.len(), 2);
        let out = connector
            .advance(&wire::x224_data(&[0x2e, 0, 0, 0]).unwrap())
            .unwrap();
        let [info] = out.packets.as_slice() else {
            panic!("expected Client Info")
        };
        let response = hex(
            "1c 00 1c 00 00 00 01 00 00 00 2a 00 00 00 a3 ba 96 dd 23 ad 75 02 3e 50 89 7c 61 ba 5b 30",
        );
        assert!(info.ends_with(&response));
        assert!(!initial.windows(16).any(|v| v == &response[14..]));
        assert!(!info.windows(16).any(|v| v == [0x55; 16]));
        assert!(connector.reconnect.is_none());
    }

    #[cfg(feature = "auto-reconnect")]
    #[test]
    fn rail_status_marks_only_a_connection_resumed_with_a_cookie() {
        for resuming in [false, true] {
            let config = ClientConfig {
                auto_reconnect: true,
                dynamic_resolution: false,
                remote_app: Some(crate::remote_app::RemoteApp {
                    program: "||calc".into(),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let mut connector = Connector::new(config, SecurityProtocol::Hybrid).unwrap();
            if resuming {
                connector = connector.with_reconnect_cookie(reconnect_cookie());
            }
            let connector = license_connector(connector);
            let mut session = Session::new(connector.config, connector.info).unwrap();
            let handshake = indication_frame(
                1002,
                1005,
                &[8, 0, 0, 0, 3, 0, 0, 0, 5, 0, 8, 0, 1, 0, 0, 0],
            )
            .unwrap();
            let replies = session.process(&handshake).unwrap();
            let expected = if resuming { 0x32 } else { 0x30 };
            assert!(matches!(&replies[1], Event::Send(p)
                if p.ends_with(&[11, 0, 8, 0, expected, 0, 0, 0])));
        }
    }

    #[test]
    fn attach_sends_client_info_without_joins_only_when_the_server_supports_skipping() {
        for (server_flags, user_offset) in [(4u32, 0u16), (12, 0), (12, 3)] {
            let mut connector =
                Connector::new(ClientConfig::default(), SecurityProtocol::Hybrid).unwrap();
            let initial = connector.start().unwrap();
            let core = initial
                .windows(4)
                .position(|b| b == [1, 0xc0, 234, 0])
                .unwrap();
            let flags = u16::from_le_bytes(initial[core + 144..core + 146].try_into().unwrap());
            assert_ne!(flags & 0x0800, 0, "client did not offer skip-channel-join");

            let response = connect_response_with_channels(Some(server_flags), None);
            assert_eq!(connector.advance(&response).unwrap().packets.len(), 2);
            let mut attach = vec![0x2e, 0];
            attach.extend(user_offset.to_be_bytes());
            let attached = connector.advance(&wire::x224_data(&attach).unwrap());
            if user_offset == 3 {
                assert_eq!(
                    attached.err(),
                    Some(Error::Invalid("MCS user/channel collision"))
                );
            } else if server_flags & 8 == 0 {
                assert_eq!(
                    attached.unwrap().packets,
                    [join_channel(1001, 1001).unwrap()]
                );
            } else {
                assert_eq!(
                    attached.unwrap().packets,
                    [client_info(&connector.config, &connector.info, None).unwrap()]
                );
                let license = hex("80 00 00 00 ff 03 10 00 07 00 00 00 02 00 00 00 04 00 00 00");
                assert!(
                    connector
                        .advance(&indication_frame(1002, 1003, &license).unwrap())
                        .unwrap()
                        .packets
                        .is_empty()
                );
                assert_eq!(
                    connector
                        .advance(&indication_frame(1002, 1003, &demand_active()).unwrap())
                        .unwrap()
                        .packets
                        .len(),
                    5
                );
            }
        }
    }

    #[test]
    fn fallback_joins_the_message_channel_before_static_channels() {
        let mut connector = Connector::from_negotiation(
            ClientConfig {
                multitransport: true,
                ..ClientConfig::default()
            },
            NegotiationResponse {
                protocol: SecurityProtocol::Hybrid,
                extended_client_data_supported: true,
            },
        )
        .unwrap();
        connector.start().unwrap();
        let response = connect_response_with_channels(None, Some(1006));
        assert_eq!(connector.advance(&response).unwrap().packets.len(), 2);
        let mut output = connector
            .advance(&wire::x224_data(&[0x2e, 0, 0, 0]).unwrap())
            .unwrap();
        for channel in [1001u16, 1003, 1006, 1004, 1005] {
            assert_eq!(output.packets, [join_channel(1001, channel).unwrap()]);
            let mut confirm = vec![0x3e, 0, 0, 0];
            confirm.extend(channel.to_be_bytes());
            confirm.extend(channel.to_be_bytes());
            output = connector
                .advance(&wire::x224_data(&confirm).unwrap())
                .unwrap();
        }
        assert_eq!(
            output.packets,
            [client_info(&connector.config, &connector.info, None).unwrap()]
        );
    }

    #[cfg(feature = "graphics")]
    #[test]
    fn early_graphics_channel_advertises_the_connectors_bitmap_cache_preference() {
        let channel_pdu = |data: &[u8]| {
            let mut body = (data.len() as u32).to_le_bytes().to_vec();
            body.extend(3u32.to_le_bytes());
            body.extend(data);
            indication_frame(1002, 1005, &body).unwrap()
        };
        for (standard, persistent) in [(false, false), (true, false), (true, true)] {
            let config = ClientConfig {
                graphics_pipeline: true,
                frame_acknowledgements: std::num::NonZeroU32::new(3),
                ..ClientConfig::default()
            };
            let mut connector = Connector::new(config, SecurityProtocol::Hybrid).unwrap();
            if standard {
                connector = connector.with_standard_graphics_cache();
            }
            if persistent {
                connector = connector.with_persistent_bitmap_cache(vec![crate::CachedBitmap {
                    key: 0x8877665544332211,
                    width: 2,
                    height: 2,
                    pixels: vec![0; 16],
                    origin: crate::BitmapOrigin::Graphics,
                }]);
            }
            let mut connector = license_connector(connector);
            let activated = connector
                .advance(&indication_frame(1002, 1003, &demand_active()).unwrap())
                .unwrap();
            assert!(activated.session.is_none());
            let dynamic = connector.advance(&channel_pdu(&[0x50, 0, 1, 0])).unwrap();
            assert_eq!(dynamic.packets.len(), 1);
            let mut create = vec![0x10, 7];
            create.extend(b"Microsoft::Windows::RDS::Graphics\0");
            let opened = connector.advance(&channel_pdu(&create)).unwrap();
            assert_eq!(opened.packets.len(), 2 + usize::from(persistent));
            if persistent {
                assert!(opened.packets[2].ends_with(&hex(
                    "30 07 10 00 00 00 16 00 00 00 01 00 11 22 33 44 55 66 77 88 10 00 00 00"
                )));
            }
            let caps = &opened.packets[1];
            // The final advertised set is RDPGFX_CAPSET_VERSION8.
            let expected: Vec<_> = [0x0008_0004u32, 4, if standard { 0 } else { 2 }]
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect();
            assert!(caps.ends_with(&expected));
        }
    }

    #[test]
    fn negotiation_failure_keeps_its_code_namespace() {
        let mut failure = hex("03 00 00 13 0e d0 00 00 00 00 00 03 00 08 00 05 00 00 00");
        for code in [5u32, 0x1234_5678] {
            failure[15..19].copy_from_slice(&code.to_le_bytes());
            assert_eq!(
                parse_negotiation_response(&failure),
                Err(Error::NegotiationFailure(code))
            );
        }
    }

    #[test]
    fn tls_only_and_nla_request_only_the_selected_protocols() {
        use NegotiationMode::*;
        for route in [None, Some(b"tsv://collection".as_slice())] {
            let packet = Nla.request(route).unwrap();
            assert_eq!(packet.len(), usize::from(packet[4]) + 5);
            assert!(packet.ends_with(&[1, 0, 8, 0, 10, 0, 0, 0]));
            assert!(
                TlsOnly
                    .request(route)
                    .unwrap()
                    .ends_with(&[1, 0, 8, 0, 1, 0, 0, 0])
            );
        }
        let mut confirm = hex("03 00 00 13 0e d0 00 00 00 00 00 02 01 08 00 08 00 00 00");
        assert!(TlsOnly.response(&confirm).is_err());
        confirm[15] = 1;
        assert_eq!(
            TlsOnly.response(&confirm).unwrap().protocol,
            SecurityProtocol::Tls
        );
    }

    #[cfg(feature = "enterprise")]
    #[test]
    fn restricted_admin_requires_an_explicit_capability_with_and_without_broker() {
        use NegotiationMode::*;
        for route in [None, Some(b"tsv://collection".as_slice())] {
            let packet = RestrictedAdmin.request(route).unwrap();
            assert!(packet.ends_with(&[1, 1, 8, 0, 10, 0, 0, 0]));
            assert_eq!(packet.len(), usize::from(packet[4]) + 5);
            assert_eq!(
                &packet[11..packet.len() - 8],
                if route.is_some() {
                    b"tsv://collection\r\n".as_slice()
                } else {
                    b""
                }
            );
        }
        let mut confirm = hex("03 00 00 13 0e d0 00 00 00 00 00 02 01 08 00 02 00 00 00");
        assert!(RestrictedAdmin.response(&confirm).is_err());
        confirm[12] = 9;
        assert_eq!(
            RestrictedAdmin.response(&confirm).unwrap().protocol,
            SecurityProtocol::Hybrid
        );
        confirm[15] = 8;
        assert_eq!(
            RestrictedAdmin.response(&confirm).unwrap().protocol,
            SecurityProtocol::HybridEx
        );
        confirm[15] = 1;
        assert!(RestrictedAdmin.response(&confirm).is_err());
    }

    #[test]
    fn plain_rdp_security_is_never_a_fallback() {
        use NegotiationMode::*;
        for confirm in [
            hex("03 00 00 0b 06 d0 00 00 00 00 00"),
            hex("03 00 00 13 0e d0 00 00 00 00 00 02 00 08 00 00 00 00 00"),
        ] {
            for policy in [
                TlsOnly,
                Nla,
                #[cfg(feature = "enterprise")]
                RestrictedAdmin,
                RdsTls,
            ] {
                assert!(policy.response(&confirm).is_err());
            }
        }
    }

    #[test]
    fn negotiation_never_downgrades_from_nla() {
        let confirm = hex("03 00 00 13 0e d0 00 00 00 00 00 02 00 08 00 02 00 00 00");
        assert_eq!(
            parse_negotiation_response(&confirm),
            Ok(SecurityProtocol::Hybrid)
        );
        let mut tls_only = confirm.clone();
        tls_only[15] = 1;
        assert!(matches!(
            parse_negotiation_response(&tls_only),
            Err(Error::Unsupported(_))
        ));
        for end in 0..confirm.len() {
            assert!(parse_negotiation_response(&confirm[..end]).is_err());
        }
        assert!(
            !parse_negotiation_response_details(&confirm)
                .unwrap()
                .extended_client_data_supported
        );
        let mut extended = confirm;
        extended[12] = 1;
        assert_eq!(
            parse_negotiation_response_details(&extended).unwrap(),
            NegotiationResponse {
                protocol: SecurityProtocol::Hybrid,
                extended_client_data_supported: true,
            }
        );
        assert_eq!(negotiation_request().len(), 19);
        assert_eq!(&negotiation_request()[15..], &[10, 0, 0, 0]);
    }

    #[test]
    fn startup_deactivation_can_be_followed_by_activation_or_disconnect() {
        for disconnect in [false, true] {
            let mut connector = licensed_connector();
            let deactivate = wire::share_control(1002, 6, &[1, 0, 0, 0, 1, 0, 0]).unwrap();
            let output = connector
                .advance(&indication_frame(1002, 1003, &deactivate).unwrap())
                .unwrap();
            assert!(
                output.packets.is_empty() && output.events.is_empty() && output.session.is_none()
            );
            assert!(matches!(connector.state, State::DemandActive));
            if disconnect {
                let output = connector
                    .advance(&wire::x224_data(&[0x21, 0x80]).unwrap())
                    .unwrap();
                assert_eq!(output.events, [Event::Disconnected { reason: 3 }]);
                assert!(matches!(connector.state, State::Failed));
            } else {
                let output = connector
                    .advance(&indication_frame(1002, 1003, &demand_active()).unwrap())
                    .unwrap();
                assert!(!output.packets.is_empty());
                assert!(matches!(connector.state, State::Finalizing(_)));
            }
        }
        let mut connector = activated_connector();
        connector.state = State::DemandActive;
        let malformed = wire::share_control(1002, 6, &[1, 0, 0, 0, 2, 0, 0]).unwrap();
        assert!(
            connector
                .advance(&indication_frame(1002, 1003, &malformed).unwrap())
                .is_err()
        );
    }

    #[test]
    fn startup_handles_coalesced_notifications_and_demand_without_losing_following_pdus() {
        let mut connector = licensed_connector();
        // Ignorable T.128 flow data must not be treated as Demand Active.
        let flow = connector
            .advance(&indication_frame(1002, 1003, &[0, 0x80, 0, 0]).unwrap())
            .unwrap();
        assert!(flow.packets.is_empty() && flow.events.is_empty() && flow.session.is_none());
        assert!(matches!(connector.state, State::DemandActive));
        let mut body = server_share(54, &0x401u32.to_le_bytes(), 0);
        body.extend(wire::share_control(1002, 6, &[1, 0, 0, 0, 0, 0]).unwrap());
        body.extend(demand_active());
        body.extend(server_share(47, &[0; 4], 0));
        let output = connector
            .advance(&indication_frame(1002, 1003, &body).unwrap())
            .unwrap();
        assert_eq!(output.packets.len(), 5);
        assert!(output.session.is_none());
        let mut finish = server_share(31, &[1, 0, 0, 0], 1);
        finish.extend(server_share(20, &[4, 0, 0, 0, 0, 0, 0, 0], 1));
        finish.extend(server_share(20, &[2, 0, 0, 0, 0, 0, 0, 0], 1));
        finish.extend(server_share(40, &[0; 8], 1));
        assert!(
            connector
                .advance(&indication_frame(1002, 1003, &finish).unwrap())
                .unwrap()
                .session
                .unwrap()
                .is_active()
        );
    }

    #[test]
    fn startup_preserves_server_error_codes_before_and_after_demand() {
        for after_demand in [false, true] {
            let mut connector = licensed_connector();
            let mut body = if after_demand {
                demand_active()
            } else {
                vec![]
            };
            body.extend(server_share(47, &0x1193u32.to_le_bytes(), 0));
            assert_eq!(
                connector
                    .advance(&indication_frame(1002, 1003, &body).unwrap())
                    .err(),
                Some(Error::Disconnect(0x1193))
            );
            assert!(matches!(connector.state, State::Failed));
        }
        for tail in [&[5, 0, 0x17, 0, 0][..], &[18, 0, 0x17, 0, 0, 0][..]] {
            let mut connector = licensed_connector();
            let mut body = demand_active();
            body.extend_from_slice(tail);
            assert!(
                connector
                    .advance(&indication_frame(1002, 1003, &body).unwrap())
                    .is_err()
            );
            assert!(matches!(connector.state, State::Failed));
        }
    }

    #[test]
    fn microphone_support_is_advertised_independently_of_playback() {
        let connector = licensed_connector();
        for audio_input in [false, true] {
            for audio_output in [false, true] {
                let config = ClientConfig {
                    audio_input,
                    audio_output: audio_output.into(),
                    ..ClientConfig::default()
                };
                let mut packet = client_info(&config, &connector.info, None).unwrap();
                packet[7] = 0x68;
                let data = wire::mcs_indication(&packet).unwrap().2;
                let flags = u32::from_le_bytes(data[8..12].try_into().unwrap());
                assert_eq!(flags & 0x0020_0000 != 0, audio_input);
                assert_eq!(flags & 0x0008_0000 == 0, audio_output);
            }
        }
    }

    #[test]
    fn rdstls_core_echo_must_match_the_redirected_request() {
        let mut packet = connect_response();
        let echo = packet
            .windows(8)
            .position(|p| p == [4, 0, 8, 0, 10, 0, 0, 0])
            .unwrap()
            + 4;
        assert!(
            gcc::connect_response_for(&packet, &ClientConfig::default(), SecurityProtocol::RdsTls)
                .is_err()
        );
        packet[echo] = 4;
        assert!(
            gcc::connect_response_for(&packet, &ClientConfig::default(), SecurityProtocol::RdsTls)
                .is_ok()
        );
        assert!(gcc::connect_response(&packet, &ClientConfig::default()).is_err());
    }

    #[test]
    fn message_channel_rtt_survives_handshake_activation_and_resize() {
        let mut connector = Connector::from_negotiation(
            ClientConfig::default(),
            NegotiationResponse {
                protocol: SecurityProtocol::Hybrid,
                extended_client_data_supported: true,
            },
        )
        .unwrap();
        connector.start().unwrap();
        let connected = connector
            .advance(&connect_response_with_channels(Some(8), Some(1006)))
            .unwrap();
        assert_eq!(connected.packets.len(), 2);
        let attached = connector
            .advance(&wire::x224_data(&[0x2e, 0, 0, 0]).unwrap())
            .unwrap();
        assert_eq!(
            attached.packets,
            [client_info(&connector.config, &connector.info, None).unwrap()]
        );
        let connect_rtt = indication_frame(1002, 1006, &[0, 16, 0, 0, 6, 0, 0, 0, 1, 16]).unwrap();
        let response = wire::mcs_send_data(1001, 1006, &[0, 32, 0, 0, 6, 1, 0, 0, 0, 0]).unwrap();
        assert_eq!(
            connector.advance(&connect_rtt).unwrap().packets,
            std::slice::from_ref(&response)
        );
        let license = hex("80 00 00 00 ff 03 10 00 07 00 00 00 02 00 00 00 04 00 00 00");
        let licensed = connector
            .advance(&indication_frame(1002, 1003, &license).unwrap())
            .unwrap();
        assert!(licensed.packets.is_empty());
        assert_eq!(
            connector.advance(&connect_rtt).unwrap().packets,
            std::slice::from_ref(&response)
        );
        let activation = connector
            .advance(&indication_frame(1002, 1003, &demand_active()).unwrap())
            .unwrap();
        assert!(!activation.packets.is_empty());
        assert!(activation.session.is_none());
        let result = indication_frame(
            1002,
            1006,
            &[0, 16, 0, 0, 14, 0, 0, 0, 0x40, 8, 3, 0, 0, 0, 27, 0, 0, 0],
        )
        .unwrap();
        assert!(connector.advance(&result).unwrap().packets.is_empty());
        let request = indication_frame(1002, 1006, &[0, 16, 0, 0, 6, 0, 0, 0, 1, 0]).unwrap();
        assert_eq!(
            connector.advance(&request).unwrap().packets,
            std::slice::from_ref(&response)
        );
        let mut finalization = server_share(31, &[1, 0, 0, 0], 1);
        finalization.extend(server_share(20, &[4, 0, 0, 0, 0, 0, 0, 0], 1));
        finalization.extend(server_share(20, &[2, 0, 0, 0, 0, 0, 0, 0], 1));
        finalization.extend(server_share(40, &[0; 8], 1));
        let mut session = connector
            .advance(&indication_frame(1002, 1003, &finalization).unwrap())
            .unwrap()
            .session
            .unwrap();
        assert_eq!(
            session.process(&request).unwrap(),
            [Event::Send(response.clone())]
        );
        let sample = session.network_rtt().unwrap();
        assert_eq!(sample.1, std::time::Duration::from_millis(27));
        let deactivate = wire::share_control(1002, 6, &[1, 0, 0, 0, 0, 0]).unwrap();
        session
            .process(&indication_frame(1002, 1003, &deactivate).unwrap())
            .unwrap();
        assert_eq!(
            session.process(&request).unwrap(),
            [Event::Send(response.clone())]
        );
        session
            .process(&indication_frame(1002, 1003, &demand_active()).unwrap())
            .unwrap();
        assert_eq!(session.process(&request).unwrap(), [Event::Send(response)]);
        assert_eq!(session.network_rtt(), Some(sample));
    }

    #[test]
    fn initial_multi_monitor_layout_requires_server_support() {
        let config = ClientConfig {
            width: 2560,
            height: 720,
            monitors: vec![
                crate::Monitor::primary(1280, 720),
                crate::Monitor {
                    left: 1280,
                    primary: false,
                    ..crate::Monitor::primary(1280, 720)
                },
            ],
            ..ClientConfig::default()
        };
        assert!(matches!(
            Connector::new(config.clone(), SecurityProtocol::Hybrid),
            Err(Error::Unsupported("initial monitor layout"))
        ));
        assert!(
            Connector::from_negotiation(
                config,
                NegotiationResponse {
                    protocol: SecurityProtocol::Hybrid,
                    extended_client_data_supported: true,
                }
            )
            .is_ok()
        );
        // Core scaling is independent of extended monitor data support.
        let mut single = ClientConfig {
            desktop_scale: 150,
            ..ClientConfig::default()
        };
        assert!(Connector::new(single.clone(), SecurityProtocol::Hybrid).is_ok());
        single.desktop_scale = 99;
        assert!(matches!(
            Connector::new(single, SecurityProtocol::Hybrid),
            Err(Error::Invalid("desktop scale"))
        ));
    }

    #[test]
    fn negotiated_color_depth_tracks_server_reactivation() {
        let mut connector = activated_connector();
        assert_eq!(connector.info.color_depth(), 32);
        let mut demand = demand_active();
        let bitmap = demand
            .windows(4)
            .position(|bytes| bytes == [2, 0, 28, 0])
            .unwrap();
        demand[bitmap + 4..bitmap + 6].copy_from_slice(&16u16.to_le_bytes());
        activation::reactivate(&connector.config, &mut connector.info, &demand, None).unwrap();
        assert_eq!(connector.info.color_depth(), 16);
        demand[bitmap + 4..bitmap + 6].copy_from_slice(&12u16.to_le_bytes());
        assert!(
            activation::reactivate(&connector.config, &mut connector.info, &demand, None).is_err()
        );
        assert_eq!(connector.info.color_depth(), 16);
    }

    #[test]
    fn failed_or_repeated_start_permanently_closes_the_connector() {
        let mut connector =
            Connector::new(ClientConfig::default(), SecurityProtocol::Hybrid).unwrap();
        connector.start().unwrap();
        assert!(connector.start().is_err());
        assert!(connector.advance(&connect_response()).is_err());

        let config = ClientConfig {
            limits: crate::Limits {
                max_pdu: 7,
                ..crate::Limits::default()
            },
            ..ClientConfig::default()
        };
        let mut connector = Connector::new(config, SecurityProtocol::Hybrid).unwrap();
        assert_eq!(connector.start(), Err(Error::Limit("MCS Connect Initial")));
        assert!(connector.start().is_err());
    }

    #[cfg(feature = "licensing")]
    #[test]
    fn outer_handshake_errors_discard_unused_licensing_entropy() {
        for started in [false, true] {
            let mut connector = Connector::new(ClientConfig::default(), SecurityProtocol::Hybrid)
                .unwrap()
                .with_licensing(
                    licensing::LicenseIdentity {
                        platform_id: 0x0401_0000,
                        hardware_id: [1; 16],
                    },
                    licensing::LicenseEntropy::new([2; 32], [3; 48]),
                    None,
                )
                .unwrap();
            connector.start().unwrap();
            if started {
                assert!(connector.start().is_err());
            } else {
                assert!(connector.advance(&[]).is_err());
            }
            assert!(connector.licensing.is_none());
            assert!(connector.advance(&connect_response()).is_err());
        }
    }

    #[test]
    fn gcc_rejects_security_echo_changes_and_truncation() {
        let config = ClientConfig::default();
        let valid = connect_response();
        let server = gcc::connect_response(&valid, &config).unwrap();
        let io = server.io_channel;
        let channels = server.channels;
        assert_eq!(io, 1003);
        assert_eq!(
            channels
                .iter()
                .map(|channel| (channel.id, channel.name.as_str()))
                .collect::<Vec<_>>(),
            vec![(1004, "cliprdr"), (1005, "drdynvc")]
        );
        let mut changed = valid.clone();
        let echo = changed
            .windows(4)
            .position(|bytes| bytes == [10, 0, 0, 0])
            .unwrap();
        changed[echo] = 1;
        assert!(gcc::connect_response(&changed, &config).is_err());
        let mut advisory_length = valid.clone();
        advisory_length[45] = 0;
        assert!(gcc::connect_response(&advisory_length, &config).is_ok());
        for end in 0..valid.len() {
            assert!(gcc::connect_response(&valid[..end], &config).is_err());
        }
    }

    #[test]
    fn remote_app_uses_rail_flag_and_channel_without_an_alternate_shell() {
        let config = ClientConfig {
            remote_app: Some(crate::remote_app::RemoteApp {
                program: "||app".into(),
                ..Default::default()
            }),
            dynamic_resolution: false,
            ..Default::default()
        };
        assert!(gcc::requested_channels(&config).contains(&"rail"));
        let mut connector = Connector::new(config.clone(), SecurityProtocol::Hybrid).unwrap();
        connector.info.user_id = 1001;
        connector.info.io_channel_id = 1003;
        let packet = client_info(&config, &connector.info, None).unwrap();
        let mut mcs = Reader::new(wire::x224_payload(&packet).unwrap());
        mcs.skip(6).unwrap();
        let length = wire::per_length(&mut mcs).unwrap();
        let mut info = Reader::new(mcs.take(length).unwrap());
        info.skip(8).unwrap(); // security header and codepage
        let flags = info.u32_le().unwrap();
        assert_ne!(flags & 0x8000, 0);
        assert_eq!(flags & 0x0200_0000, 0); // INFO_HIDEF_RAIL_SUPPORTED
        info.skip(6).unwrap(); // domain, username, password lengths
        assert_eq!(info.u16_le().unwrap(), 0); // alternate shell
        assert_eq!(info.u16_le().unwrap(), 0); // working directory belongs in Execute
    }

    #[cfg(feature = "graphics")]
    #[test]
    fn enhanced_remote_app_offers_rail_and_per_window_graphics_together() {
        let config = ClientConfig {
            remote_app: Some(crate::remote_app::RemoteApp {
                program: "||app".to_owned(),
                ..Default::default()
            }),
            dynamic_resolution: false,
            graphics_pipeline: true,
            frame_acknowledgements: std::num::NonZeroU32::new(3),
            ..Default::default()
        };
        let mut connector = Connector::new(config.clone(), SecurityProtocol::Hybrid).unwrap();
        connector.info.user_id = 1001;
        connector.info.io_channel_id = 1003;
        let packet = client_info(&config, &connector.info, None).unwrap();
        let mut mcs = Reader::new(wire::x224_payload(&packet).unwrap());
        mcs.skip(6).unwrap();
        let _ = wire::per_length(&mut mcs).unwrap();
        mcs.skip(8).unwrap();
        assert_eq!(mcs.u32_le().unwrap() & 0x0200_8000, 0x0200_8000);
    }

    #[test]
    fn desktop_preferences_reach_the_matching_unicode_and_performance_fields() {
        let mut config = ClientConfig::default();
        config.desktop.keyboard.layout = 0x10407;
        config.desktop.keyboard.language = 0x407;
        config.desktop.alternate_shell = "cmd.exe".into();
        config.desktop.working_directory = r"C:\文档".into();
        config.desktop.wallpaper = false;
        config.desktop.menu_animations = false;
        config.desktop.show_window_contents = false;
        config.audio_output = crate::AudioOutput::Server;
        let mut c = Connector::new(config.clone(), SecurityProtocol::Hybrid).unwrap();
        c.info.user_id = 1001;
        c.info.io_channel_id = 1003;
        let mut packet = client_info(&config, &c.info, None).unwrap();
        packet[7] = 0x68;
        let mut r = Reader::new(wire::mcs_indication(&packet).unwrap().2);
        r.skip(4).unwrap();
        assert_eq!(r.u32_le().unwrap(), 0x407);
        assert_eq!(r.u32_le().unwrap() & 0x82000, 0x2000);
        assert_eq!(r.take(10).unwrap(), [0, 0, 0, 0, 0, 0, 14, 0, 10, 0]);
        assert_eq!(r.take(6).unwrap(), [0; 6]);
        assert_eq!(r.take(16).unwrap(), utf16z("cmd.exe"));
        assert_eq!(r.take(12).unwrap(), utf16z(r"C:\文档"));
        let bytes = r.remaining();
        assert_eq!(&bytes[bytes.len() - 4..], &0x87u32.to_le_bytes());
        assert!(!gcc::requested_channels(&config).contains(&"rdpsnd"));
        config.desktop.alternate_shell = "x".repeat(255);
        assert!(config.validate().is_ok());
        config.desktop.alternate_shell.push('z');
        assert!(config.validate().is_err());
        config.desktop.alternate_shell = "bad\0path".into();
        assert!(config.validate().is_err());
    }

    #[test]
    fn client_info_contains_no_password_or_autologon() {
        for audio_output in [false, true] {
            let config = ClientConfig {
                username: "user\u{100}".into(),
                domain: "example".into(),
                audio_output: audio_output.into(),
                ..ClientConfig::default()
            };
            let mut connector = Connector::new(config.clone(), SecurityProtocol::Hybrid).unwrap();
            connector.info.user_id = 1001;
            connector.info.io_channel_id = 1003;
            let mut packet = client_info(&config, &connector.info, None).unwrap();
            packet[7] = 0x68;
            let mut reader = Reader::new(wire::mcs_indication(&packet).unwrap().2);
            assert_eq!(reader.u32_le().unwrap(), 0x40);
            reader.skip(4).unwrap();
            let flags = reader.u32_le().unwrap();
            assert_eq!(flags & 0x88, 0);
            assert_eq!(flags & 0x10040, 0x10040);
            assert_ne!(flags & 0x0040_0000, 0);
            assert_eq!(flags & 0x0008_0000 != 0, !audio_output);
            let domain_length = reader.u16_le().unwrap();
            let username_length = reader.u16_le().unwrap();
            assert_eq!(reader.u16_le().unwrap(), 0);
            reader
                .skip(4 + usize::from(domain_length + username_length) + 4)
                .unwrap();
            assert_eq!(reader.take(6).unwrap(), &[0; 6]);
        }
    }

    #[test]
    fn client_time_zone_keeps_bias_direction_transition_rules_and_cookie_offset() {
        let config = ClientConfig {
            time_zone: Some(
                crate::ClientTimeZone::new(
                    300,
                    "EST",
                    Some(crate::DaylightSaving {
                        name: "EDT".into(),
                        bias: -60,
                        standard_start: crate::TimeChange::new(11, 0, 1, 2, 0, 0).unwrap(),
                        daylight_start: crate::TimeChange::new(3, 0, 2, 2, 0, 0).unwrap(),
                    }),
                )
                .unwrap(),
            ),
            ..Default::default()
        };
        let mut connector = Connector::new(config.clone(), SecurityProtocol::Hybrid).unwrap();
        connector.info.user_id = 1001;
        connector.info.io_channel_id = 1003;
        let packet = client_info(&config, &connector.info, Some(&[0x65; 28])).unwrap();
        let tail = &packet[packet.len() - 172 - 8 - 30..];
        assert_eq!(&tail[..4], &300i32.to_le_bytes());
        assert_eq!(&tail[4..12], b"E\0S\0T\0\0\0");
        assert_eq!(
            &tail[68..88],
            &[0, 0, 11, 0, 0, 0, 1, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(&tail[88..96], b"E\0D\0T\0\0\0");
        assert_eq!(
            &tail[152..168],
            &[0, 0, 3, 0, 0, 0, 2, 0, 2, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(&tail[168..172], &(-60i32).to_le_bytes());
        assert_eq!(&tail[172..182], &[0, 0, 0, 0, 0x80, 0, 0, 0, 28, 0]);
        assert_eq!(&tail[182..], &[0x65; 28]);
    }

    #[test]
    fn client_info_requests_font_smoothing_for_every_graphics_quality() {
        for color_depth in [crate::ColorDepth::Bpp16, crate::ColorDepth::Bpp32] {
            for allow_lossy_bitmaps in [false, true] {
                let config = ClientConfig {
                    username: "operator\u{100}".into(),
                    domain: "example".into(),
                    color_depth,
                    allow_lossy_bitmaps,
                    bulk_compression: allow_lossy_bitmaps.then_some(crate::BulkCompression::Rdp5),
                    ..ClientConfig::default()
                };
                let mut connector =
                    Connector::new(config.clone(), SecurityProtocol::Hybrid).unwrap();
                connector.info.user_id = 1001;
                connector.info.io_channel_id = 1003;
                let mut packet = client_info(&config, &connector.info, None).unwrap();
                packet[7] = 0x68;
                let mut reader = Reader::new(wire::mcs_indication(&packet).unwrap().2);
                reader.skip(12).unwrap(); // security header, code page, info flags
                let mut strings_length = 0;
                for _ in 0..5 {
                    strings_length += usize::from(reader.u16_le().unwrap()) + 2;
                }
                reader.skip(strings_length).unwrap();
                assert_eq!(reader.u16_le().unwrap(), 2); // AF_INET
                let address_length = usize::from(reader.u16_le().unwrap());
                assert_eq!(reader.take(address_length).unwrap(), utf16z("0.0.0.0"));
                let directory_length = usize::from(reader.u16_le().unwrap());
                assert_eq!(reader.take(directory_length).unwrap(), &[0; 2]);
                assert_eq!(reader.take(172).unwrap(), &[0; 172]);
                assert_eq!(reader.u32_le().unwrap(), 0); // clientSessionId
                assert_eq!(reader.u32_le().unwrap(), 0x80); // no shell-disable flags
                reader.finish().unwrap();
            }
        }
    }

    #[cfg(feature = "licensing")]
    #[test]
    fn load_licenses_only_when_the_authenticated_peer_requests_a_cal() {
        let mut connector =
            Connector::new(ClientConfig::default(), SecurityProtocol::Hybrid).unwrap();
        connector.info.user_id = 1001;
        connector.info.io_channel_id = 1003;
        let request = [
            b"\x80\0\0\0".as_slice(),
            include_bytes!("connection/licensing/fixtures/ms-rdpele-server-request.bin"),
        ]
        .concat();
        let frame = indication_frame(1002, 1003, &request).unwrap();
        assert!(!connector.license_requested(&frame));
        connector.state = State::License;
        let accepted = hex("80 00 00 00 ff 03 10 00 07 00 00 00 02 00 00 00 04 00 00 00");
        assert!(!connector.license_requested(&indication_frame(1002, 1003, &accepted).unwrap()));
        assert!(!connector.license_requested(&indication_frame(1002, 1004, &request).unwrap()));
        assert!(!connector.license_requested(&frame[..frame.len() - 1]));
        assert!(connector.license_requested(&frame));
        connector
            .configure_licensing(
                licensing::LicenseIdentity {
                    platform_id: 0x0401_0000,
                    hardware_id: [1; 16],
                },
                licensing::LicenseEntropy::new([2; 32], [3; 48]),
                None,
            )
            .unwrap();
        assert!(!connector.license_requested(&frame));
        let output = connector.advance(&frame).unwrap();
        let mut response = output.packets[0].clone();
        response[7] = 0x68;
        assert_eq!(wire::mcs_indication(&response).unwrap().2[4], 0x13);
        let accepted = connector
            .advance(&indication_frame(1002, 1003, &accepted).unwrap())
            .unwrap();
        assert!(accepted.packets.is_empty());
        assert!(!connector.license_requested(&frame));
    }

    #[cfg(feature = "licensing")]
    #[test]
    fn licensing_reset_requires_fresh_entropy_without_replaying_the_previous_request() {
        let mut connector =
            Connector::new(ClientConfig::default(), SecurityProtocol::Hybrid).unwrap();
        connector.info.user_id = 1001;
        connector.info.io_channel_id = 1003;
        connector.state = State::License;
        let data = [
            b"\x80\0\0\0".as_slice(),
            include_bytes!("connection/licensing/fixtures/ms-rdpele-server-request.bin"),
        ]
        .concat();
        let frame = indication_frame(1002, 1003, &data).unwrap();
        let reset = indication_frame(
            1002,
            1003,
            &hex("80 00 00 00 ff 03 10 00 02 00 00 00 03 00 00 00 04 00 00 00"),
        )
        .unwrap();
        for n in 0..4 {
            assert!(connector.license_requested(&frame));
            connector
                .configure_licensing(
                    licensing::LicenseIdentity {
                        platform_id: 0,
                        hardware_id: [1; 16],
                    },
                    licensing::LicenseEntropy::new([n; 32], [n + 1; 48]),
                    None,
                )
                .unwrap();
            let mut packet = connector.advance(&frame).unwrap().packets.remove(0);
            packet[7] = 0x68;
            assert_eq!(&wire::mcs_indication(&packet).unwrap().2[16..48], &[n; 32]);
            let result = connector.advance(&reset);
            if n == 3 {
                assert!(matches!(
                    result,
                    Err(Error::Limit("licensing phase resets"))
                ));
            } else {
                assert!(result.unwrap().packets.is_empty());
                assert!(connector.licensing.is_none());
            }
        }
    }

    #[cfg(feature = "licensing")]
    #[test]
    fn connector_wraps_optional_license_exchange_and_clears_it_on_acceptance() {
        let mut connector = Connector::new(ClientConfig::default(), SecurityProtocol::Hybrid)
            .unwrap()
            .with_licensing(
                licensing::LicenseIdentity {
                    platform_id: 0x0401_0000,
                    hardware_id: [1; 16],
                },
                licensing::LicenseEntropy::new([2; 32], [3; 48]),
                None,
            )
            .unwrap();
        connector.info.user_id = 1001;
        connector.info.io_channel_id = 1003;
        connector.state = State::License;
        let request = [
            b"\x80\0\0\0".as_slice(),
            include_bytes!("connection/licensing/fixtures/ms-rdpele-server-request.bin"),
        ]
        .concat();
        let output = connector
            .advance(&indication_frame(1002, 1003, &request).unwrap())
            .unwrap();
        assert!(matches!(connector.state, State::License));
        assert!(output.session.is_none());
        assert_eq!(output.packets.len(), 1);
        let mut reply = output.packets[0].clone();
        assert_eq!(reply[7], 0x64); // MCS SendDataRequest, not a server indication.
        reply[7] = 0x68;
        let (user, channel, data) = wire::mcs_indication(&reply).unwrap();
        assert_eq!((user, channel), (1001, 1003));
        assert_eq!(&data[..5], &[0x80, 0, 0, 0, 0x13]);

        let accepted = hex("80 00 00 00 ff 03 10 00 07 00 00 00 02 00 00 00 04 00 00 00");
        let output = connector
            .advance(&indication_frame(1002, 1003, &accepted).unwrap())
            .unwrap();
        assert!(output.packets.is_empty());
        assert!(matches!(connector.state, State::DemandActive));
        assert!(connector.licensing.is_none());
        let activating = connector
            .advance(&indication_frame(1002, 1003, &demand_active()).unwrap())
            .unwrap();
        assert_eq!(activating.packets.len(), 5);
        assert!(activating.session.is_none());
        assert!(matches!(connector.state, State::Finalizing(_)));
    }

    #[test]
    fn optional_compression_and_color_capabilities_match_the_selected_policy() {
        let mut connector = activated_connector();
        for (bulk_compression, expected) in [
            (None, 0),
            (Some(crate::BulkCompression::Rdp4), 0x0080),
            (Some(crate::BulkCompression::Rdp5), 0x0280),
            (Some(crate::BulkCompression::Rdp6), 0x0480),
            (Some(crate::BulkCompression::Rdp61), 0x0680),
        ] {
            let enabled = bulk_compression.is_some();
            let config = ClientConfig {
                bulk_compression,
                allow_lossy_bitmaps: enabled,
                ..ClientConfig::default()
            };
            let mut client = client_info(&config, &connector.info, None).unwrap();
            client[7] = 0x68;
            let data = wire::mcs_indication(&client).unwrap().2;
            let flags = u32::from_le_bytes(data[8..12].try_into().unwrap());
            assert_eq!(flags & 0x1e80, expected);

            let mut confirm =
                activation::activate(&config, &mut connector.info, &demand_active(), false)
                    .unwrap()
                    .remove(0);
            confirm[7] = 0x68;
            let mut share = Reader::new(wire::mcs_indication(&confirm).unwrap().2);
            share.skip(12).unwrap();
            let descriptor = usize::from(share.u16_le().unwrap());
            let length = usize::from(share.u16_le().unwrap());
            share.skip(descriptor).unwrap();
            let mut caps = Reader::new(share.take(length).unwrap());
            let count = caps.u16_le().unwrap();
            caps.skip(2).unwrap();
            let mut found = 0;
            for _ in 0..count {
                let kind = caps.u16_le().unwrap();
                let length = usize::from(caps.u16_le().unwrap());
                let body = caps.take(length - 4).unwrap();
                match kind {
                    2 => {
                        assert_eq!(body[19], if enabled { 0x0e } else { 8 });
                        found += 1;
                    }
                    20 => {
                        assert_eq!(&body[..4], &u32::from(enabled).to_le_bytes());
                        found += 1;
                    }
                    _ => {}
                }
            }
            assert_eq!(found, 2);
            caps.finish().unwrap();
        }
    }

    #[test]
    fn activation_frame_callbacks_preserve_complete_pixels_and_receipts() {
        let mut connector = activated_connector();
        connector.config.frame_acknowledgements = std::num::NonZeroU32::new(3);
        connector.info.width = 2;
        connector.info.height = 2;
        connector.info.surface_commands = 0x52;
        connector.info.frame_acknowledgements = true;
        connector.state = State::Finalizing(Box::new(
            Session::activating(connector.config.clone(), connector.info.clone()).unwrap(),
        ));
        // One complete frame, followed by the first pixels of the next frame.
        let surface = hex("04 00 00 00 07 00 00 00
             01 00 00 00 00 00 01 00 01 00 20 00 00 00 01 00 01 00 04 00 00 00 01 02 03 00
             04 00 01 00 07 00 00 00
             04 00 00 00 08 00 00 00
             01 00 00 00 00 00 01 00 01 00 20 00 00 00 01 00 01 00 04 00 00 00 04 05 06 00");
        let mut packet = vec![0, (surface.len() + 5) as u8, 4];
        packet.extend_from_slice(&(surface.len() as u16).to_le_bytes());
        packet.extend_from_slice(&surface);
        let mut receipt = None;
        let early = connector
            .advance_with_frames(&packet, |frame| {
                assert_eq!(frame.id, 7);
                assert_eq!(frame.bits_per_pixel, 32);
                assert_eq!(&frame.graphics.pixels()[..4], &[1, 2, 3, 255]);
                assert!(frame.damage.is_some());
                receipt = frame.acknowledgement;
            })
            .unwrap();
        let receipt = receipt.unwrap();
        assert!(early.session.is_none());
        assert!(early.events.contains(&Event::GraphicsFrameEnd {
            frame_id: 7,
            acknowledgement: Some(receipt.clone()),
        }));
        assert!(early.packets.is_empty());

        let mut body = server_share(31, &[1, 0, 0, 0], 1);
        body.extend(server_share(20, &[4, 0, 0, 0, 0, 0, 0, 0], 1));
        body.extend(server_share(20, &[2, 0, 0, 0, 0, 0, 0, 0], 1));
        body.extend(server_share(40, &[0; 8], 1));
        let output = connector
            .advance_with_frames(&indication_frame(1002, 1003, &body).unwrap(), |_| {
                panic!("finalization contains no complete frame")
            })
            .unwrap();
        let mut session = output.session.unwrap();
        assert!(session.graphics_frame_in_progress());
        assert_eq!(&session.graphics().pixels()[..4], &[4, 5, 6, 255]);
        assert_eq!(session.acknowledge_frame(&receipt).unwrap().len(), 1);
        let end = hex("00 0d 04 08 00 04 00 01 00 08 00 00 00");
        let mut next = None;
        session
            .process_with_frames(&end, |frame| {
                assert_eq!(frame.id, 8);
                assert_eq!(&frame.graphics.pixels()[..4], &[4, 5, 6, 255]);
                next = frame.acknowledgement;
            })
            .unwrap();
        assert_eq!(session.acknowledge_frame(&next.unwrap()).unwrap().len(), 1);
    }

    #[test]
    fn pointer_composition_applies_to_updates_received_before_activation() {
        for composed in [true, false] {
            let mut connector =
                Connector::new(ClientConfig::default(), SecurityProtocol::Hybrid).unwrap();
            if !composed {
                connector = connector.with_pointer_composition(false);
            }
            let mut connector = license_connector(connector);
            let activation = connector
                .advance(&indication_frame(1002, 1003, &demand_active()).unwrap())
                .unwrap();
            assert!(activation.session.is_none());
            // A white 1x1 color pointer at the origin of the black desktop.
            let shape =
                hex("00 19 09 14 00 00 00 00 00 00 00 01 00 01 00 02 00 04 00 ff ff ff 00 00 00");
            let early = connector.advance(&shape).unwrap();
            assert!(early.session.is_none());
            let mut finalization = server_share(31, &[1, 0, 0, 0], 1);
            finalization.extend(server_share(20, &[4, 0, 0, 0, 0, 0, 0, 0], 1));
            finalization.extend(server_share(20, &[2, 0, 0, 0, 0, 0, 0, 0], 1));
            finalization.extend(server_share(40, &[0; 8], 1));
            let active = connector
                .advance(&indication_frame(1002, 1003, &finalization).unwrap())
                .unwrap()
                .session
                .unwrap();
            assert!(matches!(
                active.graphics().pointer().image,
                crate::graphics::Pointer::Custom(_)
            ));
            let expected = if composed { [255; 4] } else { [0, 0, 0, 255] };
            assert_eq!(&active.graphics().pixels()[..4], &expected);
        }
    }

    #[test]
    fn activation_keeps_graphics_coalesced_after_font_map() {
        let mut connector = activated_connector();
        let initial_graphics = vec![0, 5, 5, 0, 0];
        let early = connector.advance(&initial_graphics).unwrap();
        assert!(early.session.is_none());
        assert_eq!(early.events, [Event::GraphicsChanged]);
        let mut body = server_share(31, &[1, 0, 0, 0], 1);
        body.extend(server_share(20, &[4, 0, 0, 0, 0, 0, 0, 0], 1));
        body.extend(server_share(20, &[2, 0, 0, 0, 0, 0, 0, 0], 1));
        body.extend(server_share(40, &[0; 8], 1));
        let update = server_share(2, &[3, 0, 0, 0], 1);
        body.extend_from_slice(&update);
        let result = connector
            .advance(&indication_frame(1002, 1003, &body).unwrap())
            .unwrap();
        let session = result.session.unwrap();
        assert!(session.is_active());
        assert!(session.graphics().hide_local_pointer());
        assert!(result.events.contains(&Event::GraphicsChanged));
    }

    #[test]
    fn activation_reports_server_errors_without_advancing_state() {
        let connector = activated_connector();
        let mut finalizer = ActivationFinalizer::new(&connector.info);
        assert!(!finalizer.advance(&server_share(47, &[0; 4], 0)).unwrap());
        assert!(
            !finalizer
                .advance(&server_share(54, &[1, 4, 0, 0], 0))
                .unwrap()
        );
        assert_eq!(
            finalizer.advance(&server_share(47, &[7, 0, 0, 0], 0)),
            Err(Error::Disconnect(7))
        );
        assert!(finalizer.advance(&server_share(40, &[0; 8], 1)).is_err());
        assert!(
            !finalizer
                .advance(&server_share(31, &[1, 0, 0, 0], 1))
                .unwrap()
        );
    }

    #[test]
    fn invalid_demand_does_not_commit_new_dimensions() {
        let mut connector = activated_connector();
        let mut demand = demand_active();
        let bitmap = demand
            .windows(4)
            .position(|bytes| bytes == [2, 0, 28, 0])
            .unwrap();
        demand[bitmap + 12..bitmap + 14].copy_from_slice(&u16::MAX.to_le_bytes());
        let before = connector.info.width;
        assert!(reactivate(&connector.config, &mut connector.info, &demand, None).is_err());
        assert_eq!(connector.info.width, before);
    }

    #[test]
    fn license_issuance_is_explicitly_unsupported() {
        assert_eq!(
            valid_client_license(&[0x80, 0, 0, 0, 1, 3, 4, 0]),
            Err(Error::Unsupported("RDS license issuance (MS-RDPELE)"))
        );
    }
}
