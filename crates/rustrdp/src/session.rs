//! Active connection state, Share PDUs and fast-path update reassembly.
use crate::{
    AudioEvent, AudioToken, ClientConfig, ClipboardContent, ClipboardFile, ClipboardFileRequest,
    ConnectionInfo, Error, Input, Result,
    channels::{ChannelEvent, Channels, LayoutRequest},
    compression::{BulkCompression, BulkDecoder},
    connection::{self, ActivationFinalizer},
    graphics::{Damage, FrameMarker, Graphics, PointerKind},
    input::SessionInput,
    remote_app::RemoteAppEvent,
    wire::{self, FrameKind, Reader},
};

mod frames;
#[cfg(feature = "graphics")]
mod gfx;
mod multitransport;

use frames::Acknowledgements;
pub use frames::FrameToken;

pub(crate) type FrameCallback<'a> = dyn FnMut(GraphicsFrame<'_>) + 'a;

/// A complete server frame borrowed at its END marker, before later updates.
pub struct GraphicsFrame<'a> {
    /// Server-assigned frame identifier, which may be reused after reactivation.
    pub id: u32,
    /// Negotiated desktop color depth. Framebuffer pixels are always BGRA8.
    pub bits_per_pixel: u16,
    /// Complete desktop pixels, valid for the duration of the callback.
    pub graphics: &'a Graphics,
    /// Changes since the previous frame callback or explicit damage retrieval.
    pub damage: Option<Damage>,
    /// Receipt to retain until the frame is displayed or deliberately discarded.
    /// Absent unless frame acknowledgements were negotiated.
    pub acknowledgement: Option<FrameToken>,
}

impl GraphicsFrame<'_> {
    fn deliver(
        graphics: &mut Graphics,
        id: u32,
        bits_per_pixel: u16,
        acknowledgement: Option<FrameToken>,
        callback: &mut FrameCallback<'_>,
    ) {
        callback(GraphicsFrame {
            id,
            bits_per_pixel,
            damage: graphics.damage_bounds(),
            graphics,
            acknowledgement,
        });
        graphics.clear_damage();
    }
}

/// Ordered output from a session operation.
///
/// Send protocol packets in order. Render the session's latest framebuffer when
/// graphics change; the caller decides how to present clipboard text or errors.
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// Activity on a caller-registered dynamic channel.
    DynamicChannel(crate::DynamicChannelEvent),
    /// Complete, reassembled message from a registered static virtual channel.
    StaticChannel {
        /// Registered channel name.
        name: crate::StaticChannelName,
        /// Payload after virtual-channel decompression and reassembly.
        data: Vec<u8>,
    },
    /// The server requested that these keyboard lock indicators be shown locally.
    KeyboardIndicators(crate::KeyboardLocks),
    /// The server supplied a new input method open state and conversion mode.
    KeyboardIme(crate::KeyboardIme),
    /// Server-confirmed monitor rectangles in framebuffer pixels, primary first.
    /// Each entry is [left, top, right, bottom] with exclusive right and bottom.
    ServerMonitorLayout(Vec<[i32; 4]>),
    /// Winlogon has a message, or cleared the last message on progress or success.
    Logon(Option<crate::LogonNotification>),
    /// A new auto-reconnect verifier, or None when the server rejects the old one.
    /// Replace any earlier cookie and keep it only in volatile memory.
    #[cfg(feature = "auto-reconnect")]
    AutoReconnect(Option<crate::AutoReconnectCookie>),
    /// RemoteApp launch status or a remote window lifecycle change.
    RemoteApp(RemoteAppEvent),
    /// Write this complete packet to the existing authenticated transport.
    Send(Vec<u8>),
    /// Establish an authenticated additional transport without blocking TCP.
    MultitransportRequest(crate::multitransport::Request),
    /// Write and flush this synchronization response before tunnel payloads.
    MultitransportSynchronized {
        /// Complete TCP packets, in transmission order.
        packets: Vec<Vec<u8>>,
    },
    /// Send a complete dynamic-channel message through the indicated tunnel.
    ///
    /// Preserve the order of the payloads and never cancel a partial batch.
    SendTunnel {
        /// Delivery semantics of the established transport.
        protocol: crate::multitransport::TransportProtocol,
        /// DVC payloads, already fragmented to the transport budget.
        payloads: Vec<Vec<u8>>,
    },
    /// Framebuffer pixels or pointer visibility changed; schedule a redraw.
    GraphicsChanged,
    /// Deactivate All ended this activation. Discard its unpublished frames.
    Deactivated,
    /// Whether the active session can currently receive native digitizer frames.
    TouchReady(bool),
    /// The server started a logical graphics frame; defer presentation.
    GraphicsFrameBegin {
        /// Server-assigned frame identifier.
        frame_id: u32,
    },
    /// The server completed a logical graphics frame.
    ///
    /// Check [`Session::graphics_frame_in_progress`] after processing all events:
    /// the same packet may already have started another frame.
    GraphicsFrameEnd {
        /// Server-assigned frame identifier.
        frame_id: u32,
        /// Receipt for presentation-driven acknowledgement, when negotiated.
        acknowledgement: Option<FrameToken>,
    },
    /// The peer advertised new clipboard formats, before invalidation and data.
    ClipboardOffer,
    /// Remote Unicode clipboard text received from an advertised format.
    ClipboardText(String),
    /// A complete remote clipboard offer containing multiple representations.
    ClipboardContent(ClipboardContent),
    /// Previously received remote clipboard text is no longer current.
    ClipboardUnavailable,
    /// The latest local text offer was accepted by the remote clipboard.
    ///
    /// It is now safe to send a paste input gesture. Check
    /// [`Session::clipboard_ready`] before acting if later events in the same
    /// operation may have revoked that offer.
    ClipboardPublished,
    /// The latest local text offer failed or remote ownership superseded it.
    /// Cancel a pending paste gesture; the connection remains usable.
    ClipboardPublishRejected,
    /// Read a bounded range from a file in the identified local offer.
    ClipboardFileRequest(ClipboardFileRequest),
    /// No peer lock or pending request refers to this local offer anymore.
    ClipboardFilesReleased {
        /// Caller-supplied identifier passed to `set_clipboard_files`.
        offer_id: u64,
    },
    /// Validated regular files in the remote clipboard. No file bytes have been requested.
    ClipboardFiles {
        /// Session-local generation of this remote offer.
        offer_id: u64,
        /// Basenames and exact sizes, in the server's descriptor order.
        files: Vec<ClipboardFile>,
    },
    /// Response to a bounded remote file request. `None` indicates failure.
    ClipboardFileContents {
        /// Correlated request, including the remote offer and byte range.
        request: ClipboardFileRequest,
        /// Exactly the requested range, or failure.
        data: Option<Vec<u8>>,
    },
    /// A remote file snapshot was superseded or explicitly released.
    ClipboardRemoteFilesCancelled {
        /// Identifier of the revoked remote offer.
        offer_id: u64,
    },
    /// PCM playback data or audio stream control for the caller's audio device.
    Audio(AudioEvent),
    /// A microphone request; capture starts only after caller authorization.
    Capture(crate::CaptureEvent),
    /// An I/O request against an explicitly announced shared drive.
    DriveRequest(crate::DriveRequest),
    /// Current drive IDs, capability changes and server-initiated resets.
    Drives(crate::DriveList),
    /// The server selected XPS for a specific advertised print queue.
    PrinterXps {
        /// Queue identifier used for subsequent requests.
        device_id: u32,
        /// Device negotiation epoch. XPS selection does not survive reactivation.
        generation: u64,
    },
    /// A queued local request could not be satisfied; the connection remains open.
    RequestRejected(Error),
    /// Server activation completed with these actual desktop dimensions.
    Resized {
        /// Remote desktop width in pixels.
        width: u16,
        /// Remote desktop height in pixels.
        height: u16,
    },
    /// The server ended the MCS connection; close and discard the transport.
    Disconnected {
        /// T.125 Disconnect Provider Ultimatum reason code, from 0 through 4.
        reason: u8,
    },
}

enum State {
    Active,
    Deactivated,
    Activating(ActivationFinalizer),
    Closed,
}

struct Fragment {
    update_format: u8,
    bytes: Vec<u8>,
}

/// A single authenticated desktop. Feed complete framed packets in wire order.
///
/// Any protocol error is terminal: close the transport and discard the session.
/// Outbound packets must also be written in order. Rendering and clipboard effects
/// belong to the caller; this engine does not interact with the operating system.
/// Obtain a session from [`crate::HandshakeOutput::session`]; it cannot be created
/// independently of the connector's negotiated and initialized state.
pub struct Session {
    config: ClientConfig,
    info: ConnectionInfo,
    state: State,
    graphics: Graphics,
    input: SessionInput,
    channels: Channels,
    reported_touch_ready: bool,
    view_only: bool,
    remote_windows: crate::remote_app::Windows,
    bulk: Option<(BulkCompression, BulkDecoder)>,
    fragment: Option<Fragment>,
    frame_acknowledgements: Acknowledgements,
    last_display_updates: Option<bool>,
    viewport_submission: Option<(usize, crate::Monitor)>,
    pub(crate) multitransport: crate::multitransport::State,
    pub(crate) message_channel: connection::MessageChannel,
    #[cfg(feature = "graphics")]
    pub(crate) graphics_cache: crate::gfx::BitmapCacheSize,
    persistent_bitmaps: Option<Vec<crate::CachedBitmap>>,
    #[cfg(feature = "graphics")]
    gfx: Option<crate::gfx::Gfx>,
    #[cfg(feature = "parallel")]
    graphics_thread_pool: Option<std::sync::Arc<rayon_core::ThreadPool>>,
}

impl Session {
    /// Inspect a frame from the authenticated primary transport for a handoff.
    /// A returned payload contains credentials: do not log it, and discard this
    /// session and its transport before following the redirection.
    pub fn server_redirection<'a>(&self, packet: &'a [u8]) -> Result<Option<&'a [u8]>> {
        connection::redirection_payload(packet, self.info.io_channel_id, Some(self.info.server_id))
    }
    pub(crate) fn new(config: ClientConfig, info: ConnectionInfo) -> Result<Self> {
        config.validate()?;
        if info.user_id < 1001
            || info.io_channel_id < 1001
            || info.server_id < 1001
            || info.user_id == info.io_channel_id
            || info.channels.iter().any(|channel| {
                channel.id < 1001 || channel.id == info.io_channel_id || channel.id == info.user_id
            })
        {
            return Err(Error::Invalid("session channel IDs"));
        }
        Ok(Self {
            input: SessionInput::new(&info),
            frame_acknowledgements: Acknowledgements::new(info.frame_acknowledgements),
            last_display_updates: Some(true),
            viewport_submission: None,
            multitransport: crate::multitransport::State::default(),
            message_channel: connection::MessageChannel::default(),
            #[cfg(feature = "graphics")]
            graphics_cache: crate::gfx::BitmapCacheSize::Small,
            persistent_bitmaps: None,
            graphics: Graphics::new(info.width, info.height, config.limits)?,
            channels: {
                let mut channels = Channels::new(&info.channels, &config, info.vc_chunk_size)?;
                channels.configure_activation(&info);
                channels
            },
            reported_touch_ready: false,
            view_only: false,
            remote_windows: crate::remote_app::Windows::default(),
            bulk: config.bulk_compression.map(|maximum| {
                (
                    maximum,
                    BulkDecoder::for_session(config.limits.max_pdu, &info),
                )
            }),
            config,
            info,
            state: State::Active,
            fragment: None,
            #[cfg(feature = "graphics")]
            gfx: None,
            #[cfg(feature = "parallel")]
            graphics_thread_pool: None,
        })
    }

    pub(crate) fn activating(config: ClientConfig, info: ConnectionInfo) -> Result<Self> {
        let finalizer = ActivationFinalizer::new(&info);
        let mut session = Self::new(config, info)?;
        session.state = State::Activating(finalizer);
        Ok(session)
    }

    /// Current server-negotiated desktop and input capabilities.
    pub fn info(&self) -> &ConnectionInfo {
        &self.info
    }
    /// Receipt time and average RTT last reported by the server for the main
    /// transport (MS-RDPBCGR 2.2.14.1.5). A probe alone produces no sample.
    pub fn network_rtt(&self) -> Option<(std::time::Instant, std::time::Duration)> {
        self.message_channel.network_rtt()
    }
    /// Snapshot of the currently known RemoteApp windows, synchronized with graphics.
    pub fn remote_windows(&self) -> Vec<crate::remote_app::RemoteWindow> {
        let windows = self.remote_windows.snapshot();
        #[cfg(feature = "graphics")]
        let mut windows = windows;
        #[cfg(feature = "graphics")]
        if let Some(gfx) = &self.gfx {
            for window in &mut windows {
                window.image = gfx.window_image(window.id).cloned();
            }
        }
        windows
    }
    /// Latest BGRA framebuffer, including any software-rendered remote pointer.
    pub fn graphics(&self) -> &Graphics {
        &self.graphics
    }

    /// Use a caller-owned worker pool to render independent Progressive tiles.
    /// Rendering completes before processing the next graphics command. The pool
    /// can be shared across sessions and is retained if the graphics channel reopens.
    #[cfg(feature = "parallel")]
    pub fn set_graphics_thread_pool(&mut self, pool: std::sync::Arc<rayon_core::ThreadPool>) {
        self.graphics_thread_pool = Some(pool);
        self.configure_graphics_thread_pool();
    }

    #[cfg(feature = "parallel")]
    fn configure_graphics_thread_pool(&mut self) {
        if let (Some(gfx), Some(pool)) = (&mut self.gfx, &self.graphics_thread_pool) {
            gfx.set_thread_pool(pool.clone());
        }
    }

    /// Last bitmap codec successfully decoded on the graphics pipeline.
    ///
    /// `None` means that no pipeline bitmap has been decoded, including sessions
    /// that use only legacy bitmap updates. Capability advertisement is not usage.
    pub fn graphics_codec(&self) -> Option<crate::GraphicsCodec> {
        #[cfg(feature = "graphics")]
        {
            self.gfx.as_ref().and_then(crate::gfx::Gfx::codec)
        }
        #[cfg(not(feature = "graphics"))]
        {
            None
        }
    }
    pub(crate) fn restore_bitmaps(&mut self, mut entries: Option<Vec<crate::CachedBitmap>>) {
        if let Some(bitmaps) = entries.as_mut() {
            self.graphics.restore_classic_bitmaps(bitmaps);
        }
        self.persistent_bitmaps = entries;
    }

    /// Drain both opted-in bitmap caches at shutdown. Do not receive further
    /// graphics PDUs after this call because server slot references are invalidated.
    pub fn take_persistent_bitmaps(&mut self) -> Vec<crate::CachedBitmap> {
        let Some(previous) = self.persistent_bitmaps.take() else {
            return Vec::new();
        };
        #[cfg(feature = "graphics")]
        let previous = self
            .gfx
            .as_mut()
            .map_or(previous, crate::gfx::Gfx::take_bitmaps);
        let mut entries = self.graphics.take_classic_bitmaps();
        entries.extend(previous);
        entries
    }

    /// Take local timing totals for Graphics Pipeline frames completed since the previous sample.
    /// An in-progress frame is included in the sample taken after its END.
    #[cfg(feature = "graphics")]
    pub fn take_graphics_frame_timing(&mut self) -> Option<crate::GraphicsFrameTiming> {
        self.gfx.as_mut()?.take_frame_timing()
    }
    /// Return and clear counts of H.264 decode calls and calls with no picture.
    pub fn take_avc_decode_counts(&mut self) -> (u64, u64) {
        #[cfg(feature = "graphics")]
        {
            self.gfx
                .as_mut()
                .map_or((0, 0), crate::gfx::Gfx::take_avc_audit)
        }
        #[cfg(not(feature = "graphics"))]
        {
            (0, 0)
        }
    }
    /// Returns and clears accumulated framebuffer damage.
    ///
    /// The first call and any desktop resize report the entire desktop. Later
    /// calls return a bounding rectangle for changes since the previous call,
    /// or `None` when no pixels need repainting. Pointer visibility can change
    /// without pixel damage; handle [`Event::GraphicsChanged`] and consult
    /// [`Graphics::hide_local_pointer`] independently of this rectangle.
    pub fn take_graphics_damage(&mut self) -> Option<Damage> {
        self.graphics.take_damage()
    }
    /// Whether a server frame has started but has not yet ended.
    ///
    /// While true, desktop pixels may contain only part of a logical update.
    /// Delay presentation, including cursor-only redraws, until this is false.
    /// Legacy bitmap streams without frame markers always return false.
    pub fn graphics_frame_in_progress(&self) -> bool {
        self.graphics.frame_in_progress()
    }
    /// Whether input is currently accepted.
    ///
    /// False during server reactivation and after disconnection or a protocol
    /// error. Keep processing frames during reactivation until [`Event::Resized`].
    pub fn is_active(&self) -> bool {
        matches!(self.state, State::Active)
    }

    /// Whether the current activation was sent a request to stop graphics output.
    pub fn display_updates_suppressed(&self) -> bool {
        self.last_display_updates == Some(false)
    }

    /// Ask the server to repaint damaged regions (MS-RDPBCGR 2.2.11.2).
    /// Returns no packet during activation, display suppression, or when the
    /// server did not advertise support. Rectangles must be on the current desktop.
    pub fn refresh_rect(&self, areas: &[crate::graphics::Damage]) -> Result<Option<Vec<u8>>> {
        if !self.info.refresh_rect_supported
            || !self.is_active()
            || self.display_updates_suppressed()
        {
            return Ok(None);
        }
        let count = u8::try_from(areas.len()).map_err(|_| Error::Limit("refresh rectangles"))?;
        if count == 0 {
            return Err(Error::Invalid("empty refresh request"));
        }
        let mut data = Vec::with_capacity(4 + 8 * areas.len());
        data.extend([count, 0, 0, 0]);
        let edge = |pos: u16, length: u16, limit: u16| {
            pos.checked_add(length)
                .filter(|&n| length > 0 && n <= limit)
                .map(|n| n - 1)
                .ok_or(Error::Invalid("refresh rectangle"))
        };
        for area in areas {
            let right = edge(area.x, area.width, self.graphics.width())?;
            let bottom = edge(area.y, area.height, self.graphics.height())?;
            for coord in [area.x, area.y, right, bottom] {
                data.extend(coord.to_le_bytes());
            }
        }
        wire::share_data(
            self.info.user_id,
            self.info.io_channel_id,
            self.info.share_id,
            33,
            &data,
        )
        .map(Some)
    }

    /// Encode a Suppress Output PDU for an active server that supports it.
    ///
    /// Reapply the desired state after activation and after a frame ends. A
    /// pause waits for an in-progress logical frame to finish. On resumption
    /// the inclusive rectangle covers the current graphics output.
    pub fn set_display_updates(&mut self, allow: bool) -> Result<Option<Vec<u8>>> {
        if self.last_display_updates == Some(allow)
            || !self.info.suppress_output_supported
            || !self.is_active()
            || (!allow && self.graphics_frame_in_progress())
        {
            return Ok(None);
        }
        let mut data = [0; 12];
        let payload = if allow {
            data[0] = 1;
            data[8..10].copy_from_slice(&(self.graphics.width() - 1).to_le_bytes());
            data[10..12].copy_from_slice(&(self.graphics.height() - 1).to_le_bytes());
            &data[..]
        } else {
            &data[..4]
        };
        let packet = wire::share_data(
            self.info.user_id,
            self.info.io_channel_id,
            self.info.share_id,
            35,
            payload,
        )?;
        self.last_display_updates = Some(allow);
        Ok(Some(packet))
    }

    /// Process one complete decrypted TPKT or fast-path frame in network order.
    ///
    /// Every error closes this session permanently. [`Event::Disconnected`]
    /// also ends it; neither condition may be retried on the same instance.
    pub fn process(&mut self, packet: &[u8]) -> Result<Vec<Event>> {
        self.process_with_callback(packet, None)
    }

    /// Processes a packet and exposes each completed server frame to `on_frame`.
    ///
    /// The callback runs at the frame's END marker, before any subsequent frame
    /// in the same packet can change the desktop. The view includes the frame ID,
    /// pixels, damage accumulated since the last callback or
    /// [`Self::take_graphics_damage`] call, and an optional acknowledgement token.
    /// Each callback clears that damage.
    /// Copy or retain the needed pixels inside the callback; the view is borrowed.
    ///
    /// Streams without frame markers do not invoke this callback. Continue to
    /// handle [`Event::GraphicsChanged`] for unframed updates. Errors have the
    /// same terminal behavior as [`Self::process`].
    pub fn process_with_frames(
        &mut self,
        packet: &[u8],
        mut on_frame: impl FnMut(GraphicsFrame<'_>),
    ) -> Result<Vec<Event>> {
        self.process_with_callback(packet, Some(&mut on_frame))
    }

    pub(crate) fn process_with_callback(
        &mut self,
        packet: &[u8],
        mut on_frame: Option<&mut FrameCallback<'_>>,
    ) -> Result<Vec<Event>> {
        self.viewport_submission = None;
        let result = self.process_packet(packet, &mut on_frame);
        #[cfg(feature = "graphics")]
        if self.config.remote_app.is_some()
            && let Ok(events) = &result
            && let Some(gfx) = &mut self.gfx
        {
            for event in events {
                if let Event::RemoteApp(crate::remote_app::RemoteAppEvent::Deleted(id)) = event {
                    gfx.forget_window(*id);
                }
            }
        }
        if result.is_err() {
            self.input.close();
            self.state = State::Closed;
            self.fragment = None;
            self.graphics.cancel_frame();
            self.frame_acknowledgements.reset(false);
        }
        result
    }

    fn process_packet(
        &mut self,
        packet: &[u8],
        on_frame: &mut Option<&mut FrameCallback<'_>>,
    ) -> Result<Vec<Event>> {
        if matches!(self.state, State::Closed) {
            return Err(Error::Invalid("closed session"));
        }
        let (kind, length) =
            wire::frame_size(packet, self.config.limits.max_pdu)?.ok_or(Error::Truncated)?;
        if length != packet.len() {
            return Err(Error::Invalid("frame length"));
        }
        let mut events = Vec::new();
        let mut changed = false;
        match kind {
            FrameKind::FastPath => {
                if matches!(self.state, State::Deactivated) {
                    return Err(Error::Invalid("graphics before activation"));
                }
                self.message_channel.record_data(packet.len());
                changed =
                    self.fast_path(wire::fast_path_payload(packet)?, &mut events, on_frame)?;
            }
            FrameKind::X224 => {
                if let Some(reason) = wire::mcs_disconnect(packet)? {
                    self.input.close();
                    self.state = State::Closed;
                    self.fragment = None;
                    self.graphics.cancel_frame();
                    self.frame_acknowledgements.reset(false);
                    return Ok(vec![Event::Disconnected { reason }]);
                }
                let (initiator, channel, data) = wire::mcs_indication(packet)?;
                if initiator != self.info.server_id {
                    return Err(Error::Invalid("MCS server source"));
                }
                if Some(channel) == self.info.message_channel_id {
                    events.extend(self.receive_message_channel(data)?);
                    return Ok(events);
                }
                self.message_channel.record_data(data.len());
                if channel == self.info.io_channel_id {
                    changed |= self.share_pdus(data, &mut events)?;
                } else {
                    let mut header = Reader::new(data);
                    let length = header.u32_le()? as usize;
                    let flags = header.u32_le()?;
                    let payload = Self::bulk_payload(
                        &mut self.bulk,
                        (flags >> 16) as u8,
                        header.remaining(),
                    )?;
                    let actions = self.channels.receive_parts(
                        channel,
                        length,
                        flags & !0x00ff_0000,
                        payload,
                    )?;
                    self.channel_events_with_frames(actions, &mut events, on_frame)?;
                    self.sync_touch_readiness(&mut events)?;
                }
            }
        }
        if changed {
            events.push(Event::GraphicsChanged);
        }
        Ok(events)
    }

    pub(crate) fn share_pdus(&mut self, data: &[u8], events: &mut Vec<Event>) -> Result<bool> {
        let mut pdus = Reader::new(data);
        let mut changed = false;
        while let Some(pdu) = wire::next_share_pdu(&mut pdus)? {
            changed |= self.share_control(pdu, events)?;
        }
        Ok(changed)
    }

    /// Acknowledge consumption of a completed frame and all earlier received frames.
    ///
    /// Call this after rendering the frame, or after deliberately discarding
    /// frames that will never be displayed. For graphics pipeline frames copied
    /// into the output buffer, use [`Self::acknowledge_graphics_output`] without
    /// waiting for presentation. Retain the token with its pixels when coalescing
    /// updates; completing the newest token also acknowledges earlier skipped
    /// frames. This operation emits protocol packets but never submits them.
    ///
    /// Tokens from another session, an older activation, or an already confirmed
    /// frame are harmless no-ops. Inactive sessions also return no packets, so
    /// late renderer completions cannot acknowledge reused server frame IDs.
    /// Legacy server ID `0xffffffff` is echoed unchanged; that protocol permits
    /// servers to interpret it as acknowledgement of all in-flight frames,
    /// including newer frames. This engine never synthesizes that special ID.
    pub fn acknowledge_frame(&mut self, token: &FrameToken) -> Result<Vec<Event>> {
        self.acknowledge_completed_frame(frames::Consumed::Presented(token))
    }

    /// Acknowledge completed graphics pipeline frames after copying their mapped
    /// surfaces to the graphics output buffer (MS-RDPEGFX 3.3.5.12). This does not
    /// require a monitor refresh. Legacy Surface frames remain pending until
    /// [`Self::acknowledge_frame`] confirms presentation (MS-RDPRFX 2.2.3.1).
    pub fn acknowledge_graphics_output(&mut self, token: &FrameToken) -> Result<Vec<Event>> {
        self.acknowledge_completed_frame(frames::Consumed::CopiedThrough(token))
    }

    /// Acknowledge every pending graphics pipeline frame of the active desktop.
    /// Call after copying all completed GFX output, including frames received
    /// during activation. Legacy Surface receipts still require presentation.
    pub fn acknowledge_all_graphics_output(&mut self) -> Result<Vec<Event>> {
        self.acknowledge_completed_frame(frames::Consumed::AllCopied)
    }

    /// Drain the number of successfully acknowledged logical frames.
    /// Each frame counts once regardless of fragmentation or QoE reports.
    pub fn take_acknowledged_frame_count(&mut self) -> u64 {
        std::mem::take(&mut self.frame_acknowledgements.confirmed)
    }
    fn acknowledge_completed_frame(
        &mut self,
        consumed: frames::Consumed<'_>,
    ) -> Result<Vec<Event>> {
        if !self.is_active() {
            return Ok(Vec::new());
        }
        let info = &self.info;
        #[cfg(feature = "graphics")]
        let channels = &mut self.channels;
        self.frame_acknowledgements
            .acknowledge_with(consumed, |id, kind| match kind {
                frames::Acknowledgement::Legacy => Ok(vec![Event::Send(wire::share_data(
                    info.user_id,
                    info.io_channel_id,
                    info.share_id,
                    0x38,
                    &id.to_le_bytes(),
                )?)]),
                #[cfg(feature = "graphics")]
                frames::Acknowledgement::Graphics { total, queued } => {
                    let mut packets =
                        channels.send_graphics(crate::gfx::Gfx::acknowledge(id, total, queued))?;
                    if let Some(qoe) = self.gfx.as_ref().and_then(|gfx| gfx.qoe(id, total)) {
                        packets.extend(channels.send_graphics(qoe)?);
                    }
                    packets
                        .into_iter()
                        .map(|action| match action {
                            ChannelEvent::Send { channel_id, data } => {
                                wire::mcs_send_data(info.user_id, channel_id, &data)
                                    .map(Event::Send)
                            }
                            ChannelEvent::SendTunnel { protocol, payloads } => {
                                Ok(Event::SendTunnel { protocol, payloads })
                            }
                            _ => Err(Error::Invalid("graphics acknowledgement action")),
                        })
                        .collect()
                }
            })
    }

    /// Encode a local input operation and update the software pointer if needed.
    ///
    /// Input during server reactivation is ignored. Unsupported input capabilities
    /// and invalid local input return an error without closing an active session.
    /// Submit [`Input::ReleaseAll`] when the local window loses keyboard focus.
    pub fn input(&mut self, input: Input) -> Result<Vec<Event>> {
        if matches!(self.state, State::Closed) {
            return Err(Error::Invalid("closed session"));
        }
        // A Deactivate/Demand Active pair temporarily stops desktop input.
        if self.view_only || !self.is_active() {
            return Ok(Vec::new());
        }
        let moves_pointer = matches!(
            input,
            Input::Pointer { .. } | Input::MouseButton { .. } | Input::Wheel { .. }
        );
        let packets = self.input.encode_local(input, &self.info)?;
        let mut events: Vec<_> = packets.into_iter().map(Event::Send).collect();
        if moves_pointer {
            events.extend(self.sync_input_pointer()?);
        }
        Ok(events)
    }

    /// Obtain an input encoder that can run independently of graphics decoding.
    /// It shares pressed keys/buttons with [`Self::input`] and [`Self::keep_awake`].
    pub fn input_controller(&self) -> crate::InputController {
        self.input.controller()
    }

    /// Select whether cursor pixels are included in the desktop framebuffer.
    /// Enabled by default. Disable when the renderer uses [`Graphics::pointer`]
    /// to draw a separate local cursor; existing cursor pixels are restored.
    pub fn set_pointer_composition(&mut self, enabled: bool) {
        self.graphics.set_pointer_composition(enabled);
    }

    /// Restrict the session to observation, including independently encoded input.
    /// Transmit the returned release packets in order. When restoring control,
    /// call [Self::resume_input] after queuing all pending release packets.
    pub fn set_view_only(&mut self, enabled: bool) -> Result<Vec<Event>> {
        if self.view_only == enabled {
            return Ok(Vec::new());
        }
        self.view_only = enabled;
        if !enabled {
            return Ok(Vec::new());
        }
        self.input.suspend();
        if !self.is_active() {
            return Ok(Vec::new());
        }
        let mut events = self.cancel_digitizers()?;
        events.extend(
            self.input
                .release_after_activation(&self.info)?
                .into_iter()
                .map(Event::Send),
        );
        Ok(events)
    }

    /// Enable concurrent input after queuing all returned activation packets.
    /// Reactivation and terminal errors suspend it automatically. Calling this
    /// while inactive or after a protocol error does not enable input.
    pub fn resume_input(&self) {
        if !self.view_only && self.is_active() {
            self.input.resume(&self.info);
        }
    }

    /// Apply the newest independently encoded pointer position to the local
    /// software cursor. Does not transmit input or change held keys/buttons.
    pub fn sync_input_pointer(&mut self) -> Result<Vec<Event>> {
        if self.is_active()
            && let Some((x, y)) = self.input.take_pointer()
            && self
                .graphics
                .move_pointer(x.min(self.info.width - 1), y.min(self.info.height - 1))?
        {
            return Ok(vec![Event::GraphicsChanged]);
        }
        Ok(Vec::new())
    }

    /// Encode a small remote pointer motion and restore its current position.
    ///
    /// This is desktop activity, not a network heartbeat. Call only when the user
    /// enables idle prevention. Held keys/buttons and server reactivation suppress
    /// it. Both moves share one packet, use the latest server/client position, and
    /// do not change the local framebuffer. This cannot unlock a desktop or
    /// override mandatory server policies.
    pub fn keep_awake(&mut self) -> Result<Vec<Event>> {
        if matches!(self.state, State::Closed) {
            return Err(Error::Invalid("closed session"));
        }
        if self.view_only || !self.is_active() {
            return Ok(Vec::new());
        }
        Ok(self
            .input
            .keep_awake(self.graphics.pointer_position(), &self.info)?
            .into_iter()
            .map(Event::Send)
            .collect())
    }

    /// Advertise local text without reading the operating system clipboard.
    ///
    /// Text must fit [`crate::Limits::max_clipboard_bytes`] and contain no NUL.
    /// Unsupported clipboard access or invalid text preserves the connection;
    /// [`Error::Backpressure`] closes it to avoid dropping a queued operation.
    /// Publication completes with [`Event::ClipboardPublished`] or
    /// [`Event::ClipboardPublishRejected`]. Repeated pending updates retain only
    /// the latest text; identical accepted text completes without a wire roundtrip.
    pub fn set_clipboard(&mut self, text: String) -> Result<Vec<Event>> {
        if matches!(self.state, State::Closed) {
            return Err(Error::Invalid("closed session"));
        }
        let actions = self.channels.set_clipboard(text);
        if matches!(&actions, Err(Error::Backpressure)) {
            self.input.close();
            self.state = State::Closed;
        }
        let actions = actions?;
        let mut events = Vec::new();
        self.channel_events(actions, &mut events)?;
        Ok(events)
    }

    /// Whether the latest local text is accepted and the desktop is active.
    ///
    /// A new local offer or remote clipboard ownership makes this false. Use it
    /// with [`Event::ClipboardPublished`] before sending [`Input::Paste`],
    /// [`Input::PasteWithShift`] or [`Input::PasteWithShiftInsert`]. Cancel a
    /// deferred paste on local focus loss or [`Event::ClipboardPublishRejected`].
    pub fn clipboard_ready(&self) -> bool {
        self.is_active() && self.channels.clipboard_ready()
    }

    /// Take the most recent clipboard length discrepancy, even if processing failed.
    pub fn take_clipboard_length_mismatch(&mut self) -> Option<crate::ClipboardLengthMismatch> {
        self.channels.take_clipboard_length_mismatch()
    }

    /// Whether the open clipboard channel is ready and both peers enabled file streaming.
    pub fn clipboard_file_streams_available(&self) -> bool {
        !matches!(self.state, State::Closed) && self.channels.clipboard_file_streams_available()
    }

    /// Publish caller-supplied clipboard representations without accessing the OS.
    pub fn set_clipboard_content(&mut self, content: ClipboardContent) -> Result<Vec<Event>> {
        self.channel_operation(|channels| channels.set_clipboard_content(content))
    }

    /// Publish regular-file metadata. Keep the underlying files alive until
    /// [`Event::ClipboardFilesReleased`]; read bytes only for explicit requests.
    pub fn set_clipboard_files(
        &mut self,
        offer_id: u64,
        files: Vec<ClipboardFile>,
    ) -> Result<Vec<Event>> {
        self.set_clipboard_files_with_content(offer_id, files, ClipboardContent::default())
    }

    /// Publish files and alternative representations of the same selection in one format list.
    /// For an image file, the peer can request either its file contents or clipboard image data.
    /// File ranges retain the lifetime described by [`Self::set_clipboard_files`].
    pub fn set_clipboard_files_with_content(
        &mut self,
        offer_id: u64,
        files: Vec<ClipboardFile>,
        content: ClipboardContent,
    ) -> Result<Vec<Event>> {
        self.channel_operation(|channels| channels.set_clipboard_files(offer_id, files, content))
    }

    /// Answer a file range request, or send failure with `None`.
    pub fn clipboard_file_contents(
        &mut self,
        request_id: u64,
        data: Option<Vec<u8>>,
    ) -> Result<Vec<Event>> {
        self.channel_operation(|channels| channels.clipboard_file_contents(request_id, data))
    }

    /// Revoke local files, cancel pending reads and release clipboard snapshots.
    pub fn cancel_clipboard_files(&mut self) -> Result<Vec<Event>> {
        self.channel_operation(Channels::cancel_clipboard_files)
    }

    /// Request a bounded range of a remote file. Results arrive through
    /// [`Event::ClipboardFileContents`]. Keep requests within the advertised size.
    pub fn request_clipboard_file(
        &mut self,
        offer_id: u64,
        index: u32,
        offset: u64,
        length: u32,
    ) -> Result<Vec<Event>> {
        self.channel_operation(|channels| {
            channels.request_clipboard_file(offer_id, index, offset, length)
        })
    }

    /// The remote offer ID and count of file sizes still needed before
    /// [`Event::ClipboardFiles`]. Call [`Self::cancel_remote_files`] if progress stalls.
    /// A closed session has no outstanding queries.
    pub fn pending_clipboard_file_sizes(&self) -> Option<(u64, usize)> {
        match self.state {
            State::Closed => None,
            _ => self.channels.pending_clipboard_file_sizes(),
        }
    }

    /// Cancel remote reads and release the server's snapshot lock. Also call this
    /// after all requested file bytes have been consumed successfully.
    pub fn cancel_remote_files(&mut self, offer_id: u64) -> Result<Vec<Event>> {
        self.channel_operation(|channels| channels.cancel_remote_files(offer_id))
    }

    /// Confirm a consumed audio block. `elapsed_ms` is time since its audio event.
    pub fn confirm_audio(&mut self, token: AudioToken, elapsed_ms: u32) -> Result<Vec<Event>> {
        self.channel_operation(|channels| channels.confirm_audio(token, elapsed_ms))
    }

    fn channel_operation(
        &mut self,
        operation: impl FnOnce(&mut Channels) -> Result<Vec<ChannelEvent>>,
    ) -> Result<Vec<Event>> {
        if matches!(self.state, State::Closed) {
            return Err(Error::Invalid("closed session"));
        }
        let actions = operation(&mut self.channels);
        if matches!(actions, Err(Error::Backpressure)) {
            self.input.close();
            self.state = State::Closed;
        }
        let mut events = Vec::new();
        self.channel_events(actions?, &mut events)?;
        Ok(events)
    }

    /// Request the peer's current Unicode text format, when one is available.
    ///
    /// The response arrives through [`Event::ClipboardText`] or
    /// [`Event::ClipboardUnavailable`]. [`Error::Backpressure`] is terminal.
    pub fn request_clipboard(&mut self) -> Result<Vec<Event>> {
        if matches!(self.state, State::Closed) {
            return Err(Error::Invalid("closed session"));
        }
        let actions = self.channels.request_clipboard();
        if matches!(&actions, Err(Error::Backpressure)) {
            self.input.close();
            self.state = State::Closed;
        }
        let actions = actions?;
        let mut events = Vec::new();
        self.channel_events(actions, &mut events)?;
        Ok(events)
    }

    /// Request a single-monitor desktop through the Display Control channel.
    ///
    /// The dimensions must fit local limits and protocol bounds; width must be
    /// even. Before channel setup finishes, only the latest request is retained.
    /// A request does not change the local framebuffer until the server
    /// reactivates it and reports [`Event::Resized`]. Unsupported/invalid requests
    /// preserve the connection, while [`Error::Backpressure`] closes it.
    pub fn resize(&mut self, width: u16, height: u16) -> Result<Vec<Event>> {
        if matches!(self.state, State::Closed) {
            return Err(Error::Invalid("closed session"));
        }
        let actions = self.channels.resize(width, height);
        if matches!(&actions, Err(Error::Backpressure)) {
            self.input.close();
            self.state = State::Closed;
        }
        let actions = actions?;
        let mut events = Vec::new();
        self.channel_events(actions, &mut events)?;
        Ok(events)
    }

    /// True while the active server has supplied MS-RDPEDISP Display Control capabilities.
    pub fn display_control_ready(&self) -> bool {
        self.is_active() && self.channels.display_ready()
    }

    /// Request a validated multi-monitor topology, retaining it until server capabilities arrive.
    pub fn monitor_layout(&mut self, monitors: Vec<crate::Monitor>) -> Result<Vec<Event>> {
        self.channel_operation(|channels| {
            channels.monitor_layout(LayoutRequest::explicit(monitors))
        })
    }

    /// Follow the current single-monitor viewport. A server limit is reported
    /// once for this request. A later capability update can satisfy it unless
    /// a newer layout has already replaced it.
    pub fn set_viewport(&mut self, width: u16, height: u16, scale: u32) -> Result<Vec<Event>> {
        self.viewport_submission = None;
        self.channel_operation(|channels| {
            channels.monitor_layout(LayoutRequest::viewport(width, height, scale))
        })
    }
    /// Withdraw a pending viewport when local display sizing switches to a fixed mode.
    pub fn cancel_viewport(&mut self) {
        self.viewport_submission = None;
        self.channels.cancel_viewport();
    }

    /// Returns the final send index and target of the latest [`Self::set_viewport`]
    /// encoded into this operation's output, including requests deferred until
    /// capabilities arrive. Take this immediately after each viewport or packet
    /// operation, before submitting its [`Event::Send`] or [`Event::SendTunnel`].
    /// Neither encoding nor writing confirms that the server applied the size.
    pub fn take_viewport_submission(&mut self) -> Option<(usize, crate::Monitor)> {
        self.viewport_submission.take()
    }

    /// True after the MS-RDPEI handshake, while both the desktop and input channel are active.
    pub fn touch_ready(&self) -> bool {
        self.is_active() && self.channels.touch_ready()
    }

    /// Sends one native digitizer sample on the negotiated input dynamic channel.
    /// Samples arriving while touch is unavailable are discarded.
    pub fn touch_frame(&mut self, frame: &crate::TouchFrame) -> Result<Vec<Event>> {
        if self.view_only || !self.touch_ready() {
            return Ok(Vec::new());
        }
        self.channel_operation(|channels| {
            channels.digitizer_input(crate::channels::rdpei::DigitizerInput::Touch(frame))
        })
    }

    /// Ends all active remote contacts as canceled, for example when local touch capture is lost.
    pub fn cancel_touch(&mut self) -> Result<Vec<Event>> {
        if !self.touch_ready() {
            return Ok(Vec::new());
        }
        self.channel_operation(|channels| {
            channels.digitizer_input(crate::channels::rdpei::DigitizerInput::CancelTouch)
        })
    }

    /// Whether native pen redirection was negotiated for this desktop.
    pub fn pen_ready(&self) -> bool {
        self.pen_capacity() != 0
    }

    /// Maximum simultaneous pen devices accepted by the server, or zero when inactive.
    pub fn pen_capacity(&self) -> u8 {
        if self.is_active() {
            self.channels.pen_devices()
        } else {
            0
        }
    }

    /// Send one digitizer pen sample while the input channel permits it.
    pub fn pen_frame(&mut self, frame: &crate::PenFrame) -> Result<Vec<Event>> {
        if self.view_only || !self.pen_ready() {
            return Ok(Vec::new());
        }
        self.channel_operation(|channels| {
            channels.digitizer_input(crate::channels::rdpei::DigitizerInput::Pen(frame))
        })
    }

    /// Cancel all active fingers, pen tips and pen hover when local input is released.
    pub fn cancel_digitizers(&mut self) -> Result<Vec<Event>> {
        if !self.touch_ready() {
            return Ok(Vec::new());
        }
        self.channel_operation(|channels| {
            channels.digitizer_input(crate::channels::rdpei::DigitizerInput::CancelAll)
        })
    }

    fn sync_touch_readiness(&mut self, events: &mut Vec<Event>) -> Result<()> {
        let ready = self.touch_ready();
        if ready != self.reported_touch_ready {
            self.reported_touch_ready = ready;
            if ready {
                // Static channel suspension and desktop deactivation can prevent
                // a local release from reaching the server until input resumes.
                events.extend(self.cancel_digitizers()?);
            }
            events.push(Event::TouchReady(ready));
        }
        Ok(())
    }
    /// Report whether the requested local microphone stream could be opened.
    pub fn confirm_capture(&mut self, generation: u64, available: bool) -> Result<Vec<Event>> {
        self.channel_operation(|channels| channels.confirm_capture(generation, available))
    }
    /// Close audio input after device failure or permission revocation.
    pub fn close_capture(&mut self) -> Result<Vec<Event>> {
        self.channel_operation(|channels| channels.close_capture())
    }
    /// Submit exactly one negotiated block of signed 16-bit PCM samples.
    pub fn capture_samples(&mut self, generation: u64, samples: &[u8]) -> Result<Vec<Event>> {
        self.channel_operation(|channels| channels.capture_samples(generation, samples))
    }
    /// Discard codec state after capture is interrupted, before sending fresh samples.
    pub fn reset_capture(&mut self, generation: u64) -> Result<Vec<Event>> {
        self.channel_operation(|channels| channels.reset_capture(generation))
    }
    /// Announce a new drive. Its unique ID is last in the returned [Event::Drives].
    pub fn attach_drive(&mut self, name: String) -> Result<Vec<Event>> {
        self.channel_operation(|channels| channels.attach_drive(name))
    }
    /// Fail outstanding I/O, withdraw a drive and retire its ID for this session.
    pub fn detach_drive(&mut self, device: u32) -> Result<Vec<Event>> {
        self.channel_operation(|channels| channels.detach_drive(device))
    }
    /// Complete one previously issued shared-drive request.
    pub fn complete_drive(&mut self, completion: crate::DriveCompletion) -> Result<Vec<Event>> {
        self.channel_operation(|channels| channels.complete_drive(completion))
    }

    /// Whether the server allocated a channel requested in [ClientConfig::static_channels].
    pub fn static_channel_open(&self, name: crate::StaticChannelName) -> bool {
        !matches!(self.state, State::Closed) && self.channels.static_channel_open(name)
    }

    /// Send one message, fragmented at the negotiated static-channel chunk size.
    pub fn send_static_channel(
        &mut self,
        name: crate::StaticChannelName,
        data: Vec<u8>,
    ) -> Result<Vec<Event>> {
        self.channel_operation(|channels| channels.send_static(name, data))
    }

    /// Send one message on a live, caller-registered dynamic channel.
    pub fn send_dynamic_channel(&mut self, id: u32, data: Vec<u8>) -> Result<Vec<Event>> {
        self.channel_operation(|channels| channels.send_external(id, data))
    }

    /// Close one caller-registered dynamic channel, dropping partial messages.
    pub fn close_dynamic_channel(&mut self, id: u32) -> Result<Vec<Event>> {
        self.channel_operation(|channels| channels.close_external(id))
    }

    fn channel_events(
        &mut self,
        actions: Vec<ChannelEvent>,
        events: &mut Vec<Event>,
    ) -> Result<()> {
        self.channel_events_with_frames(actions, events, &mut None)
    }

    fn channel_events_with_frames(
        &mut self,
        actions: Vec<ChannelEvent>,
        events: &mut Vec<Event>,
        on_frame: &mut Option<&mut FrameCallback<'_>>,
    ) -> Result<()> {
        for action in actions {
            match action {
                ChannelEvent::Send { channel_id, data } => events.push(Event::Send(
                    wire::mcs_send_data(self.info.user_id, channel_id, &data)?,
                )),
                ChannelEvent::SendTunnel { protocol, payloads } => {
                    events.push(Event::SendTunnel { protocol, payloads })
                }
                ChannelEvent::TunnelSynchronized {
                    channel_id,
                    fragments,
                } => {
                    let packets = fragments
                        .iter()
                        .map(|data| wire::mcs_send_data(self.info.user_id, channel_id, data))
                        .collect::<Result<Vec<_>>>()?;
                    events.push(Event::MultitransportSynchronized { packets });
                    self.flush_multitransport(events, on_frame)?;
                }
                ChannelEvent::ClipboardOffer => events.push(Event::ClipboardOffer),
                ChannelEvent::ClipboardText(text) => events.push(Event::ClipboardText(text)),
                ChannelEvent::ClipboardContent(content) => {
                    events.push(Event::ClipboardContent(content))
                }
                ChannelEvent::ClipboardUnavailable => events.push(Event::ClipboardUnavailable),
                ChannelEvent::ClipboardPublished => events.push(Event::ClipboardPublished),
                ChannelEvent::ClipboardPublishRejected => {
                    events.push(Event::ClipboardPublishRejected)
                }
                ChannelEvent::ClipboardFileRequest(request) => {
                    events.push(Event::ClipboardFileRequest(request))
                }
                ChannelEvent::ClipboardFilesReleased { offer_id } => {
                    events.push(Event::ClipboardFilesReleased { offer_id })
                }
                ChannelEvent::ClipboardFiles { offer_id, files } => {
                    events.push(Event::ClipboardFiles { offer_id, files })
                }
                ChannelEvent::ClipboardFileContents { request, data } => {
                    events.push(Event::ClipboardFileContents { request, data })
                }
                ChannelEvent::ClipboardRemoteFilesCancelled { offer_id } => {
                    events.push(Event::ClipboardRemoteFilesCancelled { offer_id })
                }
                ChannelEvent::Audio(event) => events.push(Event::Audio(event)),
                ChannelEvent::DynamicChannel(event) => events.push(Event::DynamicChannel(event)),
                ChannelEvent::StaticChannel(name, data) => {
                    events.push(Event::StaticChannel { name, data })
                }
                ChannelEvent::Capture(event) => events.push(Event::Capture(event)),
                ChannelEvent::Drives(state) => events.push(Event::Drives(state)),
                #[cfg(feature = "enterprise")]
                ChannelEvent::PrinterXps {
                    device_id,
                    generation,
                } => events.push(Event::PrinterXps {
                    device_id,
                    generation,
                }),
                ChannelEvent::DriveRequest(request) => events.push(Event::DriveRequest(request)),
                ChannelEvent::RequestRejected(error) => events.push(Event::RequestRejected(error)),
                // MS-RDPERP 3.2.5.2.7: a late order must not affect a window
                // created later with the same identifier.
                ChannelEvent::RemoteApp(
                    RemoteAppEvent::MinMax { window_id, .. }
                    | RemoteAppEvent::LocalMoveSize { window_id, .. },
                ) if !self.remote_windows.contains(window_id) => {}
                ChannelEvent::RemoteApp(event) => events.push(Event::RemoteApp(event)),
                ChannelEvent::DisplayReady => {} // Channels sends any pending latest size itself.
                ChannelEvent::ViewportSubmitted(target) => {
                    self.viewport_submission = events
                        .last()
                        .filter(|event| matches!(event, Event::Send(_) | Event::SendTunnel { .. }))
                        .map(|_| (events.len() - 1, target));
                }
                #[cfg(feature = "graphics")]
                ChannelEvent::GraphicsOpened => {
                    let mut gfx = crate::gfx::Gfx::new(
                        self.config.limits,
                        self.config.allow_lossy_bitmaps,
                        self.graphics_cache,
                    );
                    gfx.avc_decoder = self.config.avc_decoder;
                    gfx.report_qoe = self.config.graphics_qoe;
                    gfx.remote_app = self.config.remote_app.is_some();
                    let mut actions = self.channels.send_graphics(gfx.capabilities())?;
                    if let Some(previous) = self.persistent_bitmaps.as_mut()
                        && let Some(offer) = gfx.offer_cache(std::mem::take(previous))
                    {
                        actions.extend(self.channels.send_graphics(offer)?);
                    }
                    self.gfx = Some(gfx);
                    #[cfg(feature = "parallel")]
                    self.configure_graphics_thread_pool();
                    self.channel_events(actions, events)?;
                }
                #[cfg(feature = "graphics")]
                ChannelEvent::GraphicsData(data) => {
                    self.graphics_pipeline(&data, events, on_frame)?
                }
                #[cfg(feature = "graphics")]
                ChannelEvent::Video(update) => {
                    if self.graphics.video_update(update)? {
                        events.push(Event::GraphicsChanged);
                    }
                }
                #[cfg(feature = "graphics")]
                ChannelEvent::GraphicsClosed => {
                    if let (Some(previous), Some(gfx)) =
                        (self.persistent_bitmaps.as_mut(), self.gfx.as_mut())
                    {
                        *previous = gfx.take_bitmaps();
                    }
                    self.gfx = None;
                    self.graphics.close_graphics_channel();
                    self.frame_acknowledgements.close_graphics_channel();
                }
            }
        }
        Ok(())
    }

    fn share_control_kind(&self, reader: &mut Reader<'_>) -> Result<u16> {
        let length = reader.remaining_len();
        if usize::from(reader.u16_le()?) != length {
            return Err(Error::Invalid("Share Control length"));
        }
        let kind = reader.u16_le()?;
        if kind & 0xfff0 != 0x10 {
            return Err(Error::Unsupported("Share Control version"));
        }
        let source = reader.u16_le()?;
        // Some server notification PDUs explicitly use pduSource=0.
        if source != 0 && source != self.info.server_id && kind & 15 != 1 {
            return Err(Error::Invalid("Share Control source"));
        }
        Ok(kind & 15)
    }

    fn share_control(&mut self, packet: &[u8], events: &mut Vec<Event>) -> Result<bool> {
        let mut reader = Reader::new(packet);
        match self.share_control_kind(&mut reader)? {
            1 => {
                if !matches!(self.state, State::Deactivated) {
                    return Err(Error::Invalid("unexpected Demand Active"));
                }
                let packets = connection::reactivate(
                    &self.config,
                    &mut self.info,
                    packet,
                    self.persistent_bitmaps.as_mut(),
                )?;
                self.channels.set_chunk_size(self.info.vc_chunk_size)?;
                self.channels.configure_activation(&self.info);
                self.graphics.resize(self.info.width, self.info.height)?;
                self.input.resize(self.info.width, self.info.height);
                self.frame_acknowledgements
                    .reset(self.info.frame_acknowledgements);
                self.state = State::Activating(ActivationFinalizer::new(&self.info));
                events.extend(packets.into_iter().map(Event::Send));
                Ok(false)
            }
            6 => {
                let _share = reader.u32_le()?;
                let length = usize::from(reader.u16_le()?);
                reader.skip(length)?;
                reader.finish()?;
                // MS-RDPBCGR 3.2.5.5.1: disable input on Deactivate All.
                // Reconcile held keys only after the next activation completes.
                self.input.suspend();
                #[cfg(feature = "graphics")]
                if let Some(gfx) = &mut self.gfx {
                    gfx.deactivate();
                }
                self.state = State::Deactivated;
                if self.last_display_updates == Some(false) {
                    // The new activation may require either a pause or an
                    // explicit resume if visibility changed during activation.
                    self.last_display_updates = None;
                }
                self.graphics.cancel_frame();
                self.frame_acknowledgements.reset(false);
                self.fragment = None;
                events.push(Event::Deactivated);
                self.sync_touch_readiness(events)?;
                Ok(false)
            }
            7 => self.share_data(reader.remaining(), events),
            10 => Err(Error::Unsupported("server redirection")),
            _ => Err(Error::Unsupported("Share Control PDU type")),
        }
    }

    /// Send a local window-manager operation to a known remote application.
    pub fn remote_app(
        &mut self,
        command: crate::remote_app::RemoteAppCommand,
    ) -> Result<Vec<Event>> {
        if !matches!(self.state, State::Active) {
            return Err(Error::Invalid("inactive session"));
        }
        use crate::remote_app::RemoteAppCommand;
        let known = match &command {
            RemoteAppCommand::InputProfile(_) => self.config.remote_app.is_some(),
            RemoteAppCommand::Notify { id, .. } => self.remote_windows.has_notification(*id),
            RemoteAppCommand::Activate { window_id, .. }
            | RemoteAppCommand::System { window_id, .. }
            | RemoteAppCommand::Move { window_id, .. } => self.remote_windows.contains(*window_id),
        };
        if !known {
            return Err(Error::Invalid("unknown RemoteApp window"));
        }
        let actions = self.channels.remote_app(command)?;
        let mut events = Vec::new();
        self.channel_events(actions, &mut events)?;
        Ok(events)
    }

    fn share_data(&mut self, data: &[u8], events: &mut Vec<Event>) -> Result<bool> {
        let mut reader = Reader::new(data);
        let share_id = reader.u32_le()?;
        reader.skip(2)?; // pad and stream ID
        // This field is not consistently populated by senders (MS-RDPBCGR
        // 4.1.18); framing and bounded decompression define the payload size.
        let _uncompressed_length = reader.u16_le()?;
        let kind = reader.u8()?;
        let compression = reader.u8()?;
        let compressed_length = usize::from(reader.u16_le()?);
        if compression & 0x20 != 0 && compressed_length != data.len() + 6 {
            return Err(Error::Invalid("compressed Share Data length"));
        }
        let payload = Self::bulk_payload(&mut self.bulk, compression, reader.remaining())?;
        if payload.len().saturating_add(18) > self.config.limits.max_pdu {
            return Err(Error::Limit("Share Data payload"));
        }
        if kind == 38 {
            if share_id != self.info.share_id {
                return Err(Error::Invalid("logon share identifier"));
            }
            let mut logon = Reader::new(payload);
            match logon.u32_le()? {
                kind @ 0..=2 => {
                    // Only a complete notification can clear the current Winlogon warning.
                    if crate::logon::notification(kind, logon).is_ok() {
                        events.push(Event::Logon(None));
                    }
                }
                3 => {
                    let info = crate::logon::extended(logon.remaining())?;
                    if let Some(message) = info.notification {
                        events.push(Event::Logon(message));
                    }
                    #[cfg(feature = "auto-reconnect")]
                    if self.config.auto_reconnect
                        && let Some(cookie) = crate::AutoReconnectCookie::from_server(info.cookie)?
                    {
                        events.push(Event::AutoReconnect(Some(cookie)));
                    }
                }
                _ => return Err(Error::Invalid("logon information type")),
            }
            return Ok(false);
        }
        if let State::Activating(finalizer) = &mut self.state
            && matches!(kind, 20 | 31 | 40 | 47 | 54)
        {
            if finalizer.advance_data(share_id, kind, payload)? {
                self.state = State::Active;
                self.sync_touch_readiness(events)?;
                events.extend(
                    self.input
                        .release_after_activation(&self.info)?
                        .into_iter()
                        .map(Event::Send),
                );
                events.push(Event::Resized {
                    width: self.info.width,
                    height: self.info.height,
                });
                return Ok(true);
            }
            return Ok(false);
        }
        let mut reader = Reader::new(payload);
        if matches!(kind, 2 | 27) && matches!(self.state, State::Deactivated) {
            return Err(Error::Invalid("graphics before activation"));
        }
        match kind {
            2 => match reader.u16_le()? {
                0 => drawing_orders(
                    &mut self.graphics,
                    &self.info,
                    self.config
                        .remote_app
                        .is_some()
                        .then_some(&mut self.remote_windows),
                    reader.remaining(),
                    true,
                    events,
                ),
                1 => self.graphics.bitmap_update(payload),
                2 => self.graphics.palette_update(payload),
                3 => {
                    reader.skip(2)?;
                    reader.finish()?;
                    Ok(false)
                }
                // MS-RDPBCGR 3.2.5.9.1: ignore an unknown slow-path update.
                // Its enclosing Share Data PDU already delimits the payload.
                _ => Ok(false),
            },
            27 => {
                let kind = reader.u16_le()?;
                reader.skip(2)?;
                let kind = match kind {
                    1 => {
                        let kind = match reader.u32_le()? {
                            0 => PointerKind::Hidden,
                            0x7f00 => PointerKind::Default,
                            _ => return Err(Error::Invalid("system pointer type")),
                        };
                        reader.finish()?;
                        return self.graphics.pointer_update(kind, &[]);
                    }
                    3 => PointerKind::Position,
                    6 => PointerKind::Color,
                    7 => PointerKind::Cached,
                    8 => PointerKind::New,
                    // MS-RDPBCGR 3.2.5.9.2 requires ignoring unknown slow-path
                    // pointer updates. Large pointers use fast-path code 12.
                    _ => return Ok(false),
                };
                server_pointer(&mut self.graphics, &self.input, kind, reader.remaining())
            }
            47 => {
                let code = reader.u32_le()?;
                reader.finish()?;
                if code == 0 {
                    Ok(false)
                } else {
                    Err(Error::Disconnect(code))
                }
            }
            20 | 34 | 40 => {
                reader.skip(8)?;
                reader.finish()?;
                Ok(false)
            }
            #[cfg(feature = "auto-reconnect")]
            50 if self.config.auto_reconnect => {
                reader.skip(4)?;
                reader.finish()?;
                events.push(Event::AutoReconnect(None));
                Ok(false)
            }
            41 => {
                reader.skip(2)?; // UnitId is ignored per MS-RDPBCGR 2.2.8.2.1.1.
                let locks = crate::KeyboardLocks::from_flags(reader.u16_le()?);
                reader.finish()?;
                events.push(Event::KeyboardIndicators(locks));
                Ok(false)
            }
            31 | 50 | 54 => {
                reader.skip(4)?;
                reader.finish()?;
                Ok(false)
            }
            45 => {
                reader.skip(2)?; // UnitId is ignored per MS-RDPBCGR §2.2.8.2.2.1.
                let state = reader.u32_le()?;
                let conversion_mode = reader.u32_le()?;
                reader.finish()?;
                if state <= 1 {
                    events.push(Event::KeyboardIme(crate::KeyboardIme {
                        open: state == 1,
                        conversion_mode,
                    }));
                }
                Ok(false)
            }
            55 => {
                if share_id != self.info.share_id {
                    return Err(Error::Invalid("monitor layout share identifier"));
                }
                let count = reader.u32_le()?;
                if count == 0 {
                    return Err(Error::Limit("monitor count"));
                }
                let layout = crate::monitor::server_layout(
                    &mut reader,
                    count,
                    self.info.width,
                    self.info.height,
                )?;
                reader.finish()?;
                if let Some(layout) = layout {
                    #[cfg(feature = "graphics")]
                    if let Some(&[x, y, ..]) = layout.first() {
                        self.graphics.video_origin((x as u16, y as u16));
                    }
                    events.push(Event::ServerMonitorLayout(layout));
                }
                Ok(false)
            }
            _ => Err(Error::Unsupported("Share Data PDU type")),
        }
    }

    fn bulk_payload<'a>(
        bulk: &'a mut Option<(BulkCompression, BulkDecoder)>,
        flags: u8,
        payload: &'a [u8],
    ) -> Result<&'a [u8]> {
        if flags == 0 {
            return Ok(payload);
        }
        let (maximum, decoder) = bulk
            .as_mut()
            .ok_or(Error::Unsupported("unnegotiated bulk compression"))?;
        if flags & 15 > *maximum as u8 {
            return Err(Error::Unsupported("unnegotiated bulk compression package"));
        }
        decoder.decode_borrowed(flags, payload)
    }

    fn fast_path(
        &mut self,
        data: &[u8],
        events: &mut Vec<Event>,
        on_frame: &mut Option<&mut FrameCallback<'_>>,
    ) -> Result<bool> {
        let mut reader = Reader::new(data);
        let mut changed = false;
        let fragment_limit = self
            .config
            .limits
            .max_pdu
            .min(self.config.limits.max_bitmap_bytes);
        let mut output = FastPathOutput {
            graphics: &mut self.graphics,
            input: &self.input,
            info: &self.info,
            frame_acknowledgements: &mut self.frame_acknowledgements,
            windows: self
                .config
                .remote_app
                .is_some()
                .then_some(&mut self.remote_windows),
        };
        while !reader.is_empty() {
            let header = reader.u8()?;
            let code = header & 15;
            // MS-RDPBCGR 3.2.5.9.3.1: only the fragmentation bits may vary
            // within updateHeader. Each fragment still has its own compressionFlags.
            let update_format = header & !0x30;
            let fragmentation = (header >> 4) & 3;
            let compression = match header >> 6 {
                0 => 0,
                2 => reader.u8()?,
                _ => return Err(Error::Invalid("fast-path compression field")),
            };
            let size = usize::from(reader.u16_le()?);
            let payload = Self::bulk_payload(&mut self.bulk, compression, reader.take(size)?)?;
            let assembled;
            let update = match fragmentation {
                0 => {
                    if self.fragment.is_some() {
                        return Err(Error::Invalid("interrupted fast-path fragments"));
                    }
                    payload
                }
                2 => {
                    if self.fragment.is_some() {
                        return Err(Error::Invalid("overlapping fast-path fragments"));
                    }
                    if payload.len() > fragment_limit {
                        return Err(Error::Limit("graphics fragments"));
                    }
                    self.fragment = Some(Fragment {
                        update_format,
                        bytes: payload.to_vec(),
                    });
                    continue;
                }
                1 | 3 => {
                    let fragment = self
                        .fragment
                        .as_mut()
                        .ok_or(Error::Invalid("missing first fast-path fragment"))?;
                    if fragment.update_format != update_format {
                        return Err(Error::Invalid("inconsistent fast-path fragment header"));
                    }
                    if fragment.bytes.len().saturating_add(payload.len()) > fragment_limit {
                        return Err(Error::Limit("graphics fragments"));
                    }
                    fragment.bytes.extend_from_slice(payload);
                    if fragmentation == 3 {
                        continue;
                    }
                    assembled = self
                        .fragment
                        .take()
                        .ok_or(Error::Invalid("graphics fragment state"))?;
                    &assembled.bytes
                }
                _ => return Err(Error::Invalid("fast-path fragmentation")),
            };
            changed |= output.apply(code, update, events, on_frame)?;
        }
        Ok(changed)
    }
}

fn drawing_orders(
    graphics: &mut Graphics,
    info: &ConnectionInfo,
    windows: Option<&mut crate::remote_app::Windows>,
    data: &[u8],
    slow: bool,
    events: &mut Vec<Event>,
) -> Result<bool> {
    let Some(windows) = windows else {
        return graphics.orders_with_codecs(data, slow, info.color_depth, info.nscodec);
    };
    events.extend(
        windows
            .receive(data, slow)?
            .into_iter()
            .map(Event::RemoteApp),
    );
    Ok(false)
}

// Keep the output state independent of the bulk history borrowed by an update.
struct FastPathOutput<'a> {
    graphics: &'a mut Graphics,
    input: &'a SessionInput,
    info: &'a ConnectionInfo,
    frame_acknowledgements: &'a mut Acknowledgements,
    windows: Option<&'a mut crate::remote_app::Windows>,
}

impl FastPathOutput<'_> {
    fn apply(
        &mut self,
        code: u8,
        data: &[u8],
        events: &mut Vec<Event>,
        on_frame: &mut Option<&mut FrameCallback<'_>>,
    ) -> Result<bool> {
        let pointer = match code {
            0 => {
                return drawing_orders(
                    self.graphics,
                    self.info,
                    self.windows.as_deref_mut(),
                    data,
                    false,
                    events,
                );
            }
            1 => return self.graphics.bitmap_update(data),
            2 => return self.graphics.palette_update(data),
            3 => {
                Reader::new(data).finish()?;
                return Ok(false);
            }
            4 => {
                let bits_per_pixel = self.info.color_depth;
                let mut on_marker = |marker, graphics: &mut Graphics| {
                    match marker {
                        FrameMarker::Begin(frame_id) => {
                            events.push(Event::GraphicsFrameBegin { frame_id });
                        }
                        FrameMarker::End(frame_id) => {
                            let acknowledgement = self.frame_acknowledgements.complete(frame_id)?;
                            if let Some(callback) = on_frame.as_deref_mut() {
                                GraphicsFrame::deliver(
                                    graphics,
                                    frame_id,
                                    bits_per_pixel,
                                    acknowledgement.clone(),
                                    callback,
                                );
                            }
                            events.push(Event::GraphicsFrameEnd {
                                frame_id,
                                acknowledgement,
                            });
                        }
                    }
                    Ok(())
                };
                return self.graphics.surface_update(
                    data,
                    self.info.surface_commands,
                    self.info.nscodec,
                    &mut Some(&mut on_marker),
                );
            }
            5 => PointerKind::Hidden,
            6 => PointerKind::Default,
            8 => PointerKind::Position,
            9 => PointerKind::Color,
            10 => PointerKind::Cached,
            11 => PointerKind::New,
            12 => PointerKind::Large,
            _ => return Err(Error::Invalid("fast-path update code")),
        };
        server_pointer(self.graphics, self.input, pointer, data)
    }
}

fn server_pointer(
    graphics: &mut Graphics,
    input: &SessionInput,
    kind: PointerKind,
    data: &[u8],
) -> Result<bool> {
    let changed = graphics.pointer_update(kind, data)?;
    if kind == PointerKind::Position {
        // MS-RDPBCGR 2.2.9.1.1.4.2: this position supersedes earlier
        // local motion, including a redraw still waiting on the writer.
        input.server_position(graphics.pointer_position());
    }
    Ok(changed)
}

#[cfg(all(feature = "graphics", test))]
mod video_tests;

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn channel_packet(payload: &[u8]) -> Vec<u8> {
        let mut body = (payload.len() as u32).to_le_bytes().to_vec();
        body.extend(3u32.to_le_bytes());
        body.extend(payload);
        let mut packet = wire::mcs_send_data(1002, 1004, &body).unwrap();
        packet[7] = 0x68;
        packet
    }

    #[test]
    fn freerdp_v1_reads_a_continuation_even_when_the_first_block_is_complete() {
        for (server_id, version, needs_data) in
            [(1009, 1, true), (1002, 1, false), (1009, 3, false)]
        {
            let base = session();
            let mut info = base.info;
            info.user_id = 1009;
            info.server_id = server_id;
            info.channels.push(crate::Channel {
                id: 1004,
                name: "drdynvc".into(),
            });
            let mut channels = Session::new(base.config, info).unwrap().channels;
            let mut caps = vec![0x50, 0, version, 0];
            if version == 3 {
                caps.extend_from_slice(&[0; 8]);
            }
            for pdu in [caps.as_slice(), b"\x10\x07ECHO\0"] {
                channels.receive_parts(1004, pdu.len(), 3, pdu).unwrap();
            }
            for length in 1590..=1595 {
                let mut request = vec![0x30, 7];
                request.resize(2 + length, 0xac);
                let events = channels
                    .receive_parts(1004, request.len(), 3, &request)
                    .unwrap();
                let mut packets = events.iter().map(|event| {
                    let ChannelEvent::Send { data, .. } = event else {
                        panic!("expected DVC response")
                    };
                    &data[8..]
                });
                let first = packets.next().unwrap();
                if length == 1590 {
                    assert_eq!(first, request);
                } else {
                    assert_eq!(&first[..2], &[0x28, 7]);
                    assert_eq!(&first[2..6], &(length as u32).to_le_bytes());
                    assert_eq!(&first[6..], &request[2..2 + length.min(1594)]);
                    if length > 1594 {
                        assert_eq!(packets.next(), Some([0x30, 7, 0xac].as_slice()));
                    } else if needs_data {
                        assert_eq!(packets.next(), Some([0x30, 7].as_slice()));
                    }
                }
                assert_eq!(packets.next(), None);
            }
        }
    }

    #[test]
    fn touch_releases_contacts_across_suspend_reactivation_and_channel_reopen() {
        use crate::{TouchContact, TouchFrame, TouchPhase};
        let base = session();
        let mut config = base.config;
        config.touch_max_contacts = 5;
        let mut info = base.info;
        info.channels.push(crate::Channel {
            id: 1004,
            name: "drdynvc".into(),
        });
        let mut session = Session::new(config, info).unwrap();
        let sample = |phase| TouchFrame {
            captured_at: std::time::Instant::now(),
            contacts: vec![TouchContact {
                attributes: Default::default(),
                id: 0,
                x: 1,
                y: 1,
                phase,
            }],
        };
        let create = b"\x10\x07Microsoft::Windows::RDS::Input\0";
        let ready = [0x30, 7, 1, 0, 10, 0, 0, 0, 0, 0, 1, 0];
        let send = |session: &mut Session, payload: &[u8]| {
            session.process(&channel_packet(payload)).unwrap()
        };
        send(&mut session, &[0x50, 0, 1, 0]);
        send(&mut session, create);
        assert!(
            session
                .touch_frame(&sample(TouchPhase::Down))
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            send(&mut session, &ready).as_slice(),
            [Event::Send(_), Event::TouchReady(true)]
        ));
        let down = session.touch_frame(&sample(TouchPhase::Down)).unwrap();
        let [Event::Send(packet)] = down.as_slice() else {
            panic!("expected touch DVC data")
        };
        let mut packet = packet.clone();
        packet[7] = 0x68;
        let (_, channel, payload) = wire::mcs_indication(&packet).unwrap();
        assert_eq!(channel, 1004);
        assert_eq!(&payload[8..12], &[0x30, 7, 3, 0]);

        assert_eq!(
            send(&mut session, &[0x30, 7, 4, 0, 6, 0, 0, 0]),
            [Event::TouchReady(false)]
        );
        assert!(session.cancel_touch().unwrap().is_empty());
        assert!(matches!(
            send(&mut session, &[0x30, 7, 5, 0, 6, 0, 0, 0]).as_slice(),
            [Event::Send(_), Event::TouchReady(true)]
        ));
        assert!(
            session
                .touch_frame(&sample(TouchPhase::Up))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            session
                .touch_frame(&sample(TouchPhase::Down))
                .unwrap()
                .len(),
            1
        );

        let deactivate = wire::share_control(1002, 6, &[1, 0, 0, 0, 0, 0]).unwrap();
        assert_eq!(
            session.process(&share_packet(&deactivate)).unwrap(),
            [Event::Deactivated, Event::TouchReady(false)]
        );
        assert!(
            session
                .touch_frame(&sample(TouchPhase::Up))
                .unwrap()
                .is_empty()
        );
        session
            .process(&share_packet(&crate::connection::tests::demand_active()))
            .unwrap();
        for (kind, body) in [
            (31, vec![1, 0, 0, 0]),
            (20, vec![4, 0, 0, 0, 0, 0, 0, 0]),
            (20, vec![2, 0, 0, 0, 0, 0, 0, 0]),
        ] {
            session.process(&slow(kind, &body)).unwrap();
        }
        let reactivated = session.process(&slow(40, &[0; 8])).unwrap();
        assert!(
            reactivated
                .windows(2)
                .any(|pair| matches!(pair, [Event::Send(_), Event::TouchReady(true)]))
        );
        assert!(session.cancel_touch().unwrap().is_empty());
        assert!(matches!(
            send(&mut session, &[0x40, 7]).as_slice(),
            [Event::Send(_), Event::TouchReady(false)]
        ));
        send(&mut session, create);
        assert!(!session.touch_ready());
        assert!(matches!(
            send(&mut session, &ready).as_slice(),
            [Event::Send(_), Event::TouchReady(true)]
        ));
    }

    #[test]
    fn concurrent_input_encodes_while_graphics_callback_is_blocked() {
        use std::{
            sync::{
                Arc,
                atomic::{AtomicBool, Ordering},
                mpsc,
            },
            time::Duration,
        };
        let mut session = session();
        session.info.surface_commands = 0x52;
        session.resume_input();
        let input = session.input_controller();
        let mut surface = surface_marker(0, 1);
        surface.extend(surface_marker(1, 1));
        let packet = fast(&[(4, &surface)]);
        let (ready_tx, ready_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let finished = Arc::new(AtomicBool::new(false));
        let decoded = finished.clone();
        let worker = std::thread::spawn(move || {
            session
                .process_with_frames(&packet, |_| {
                    ready_tx.send(()).unwrap();
                    let _ = release_rx.recv_timeout(Duration::from_secs(3));
                    decoded.store(true, Ordering::Release);
                })
                .unwrap();
            session
        });
        ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let batch = input
            .encode(Input::Pointer { x: 5, y: 6 })
            .unwrap()
            .unwrap();
        let independent = !finished.load(Ordering::Acquire);
        let _ = release_tx.send(());
        let mut session = worker.join().unwrap();
        assert!(independent, "input waited for the graphics callback");
        assert!(!batch.packets.is_empty());
        assert!(batch.generation.is_valid());
        assert!(batch.pointer_changed);
        assert_eq!(session.graphics.pointer_position(), (0, 0));
        session.sync_input_pointer().unwrap();
        assert_eq!(session.graphics.pointer_position(), (1, 1));
        assert!(session.sync_input_pointer().unwrap().is_empty());
    }

    #[test]
    fn paste_does_not_consume_a_pending_concurrent_pointer_redraw() {
        let mut session = session();
        session.resume_input();
        session
            .input_controller()
            .encode(Input::Pointer { x: 1, y: 1 })
            .unwrap()
            .unwrap();
        assert!(matches!(
            session.input(Input::Paste).unwrap().as_slice(),
            [Event::Send(_)]
        ));
        assert_eq!(session.graphics.pointer_position(), (0, 0));
        session.sync_input_pointer().unwrap();
        assert_eq!(session.graphics.pointer_position(), (1, 1));
    }

    #[test]
    fn concurrent_input_shares_modifiers_and_releases_in_both_wire_formats() {
        for fastpath in [false, true] {
            let mut session = session();
            session.info.fastpath_input = fastpath;
            let input = session.input_controller();
            assert!(
                input
                    .encode(Input::Pointer { x: 1, y: 1 })
                    .unwrap()
                    .is_none()
            );
            session.resume_input();
            input
                .encode(Input::Key {
                    scancode: 0x1d,
                    pressed: true,
                })
                .unwrap()
                .unwrap();
            input
                .encode(Input::MouseButton {
                    button: crate::MouseButton::Left,
                    pressed: true,
                    x: 1,
                    y: 1,
                })
                .unwrap()
                .unwrap();
            assert!(session.keep_awake().unwrap().is_empty());
            let released = session.input(Input::ReleaseAll).unwrap();
            assert!(released.iter().any(|event| matches!(event, Event::Send(_))));
            assert!(
                input
                    .encode(Input::Key {
                        scancode: 0x1d,
                        pressed: false
                    })
                    .unwrap()
                    .unwrap()
                    .packets
                    .is_empty()
            );
            assert!(!session.keep_awake().unwrap().is_empty());
        }
    }

    #[test]
    fn reactivation_reconciles_hidden_or_restored_desktops_after_finalization() {
        for visible in [false, true] {
            let mut session = session();
            session.info.suppress_output_supported = true;
            assert!(session.set_display_updates(false).unwrap().is_some());
            let deactivate = wire::share_control(1002, 6, &[1, 0, 0, 0, 0, 0]).unwrap();
            session.process(&share_packet(&deactivate)).unwrap();
            assert!(session.set_display_updates(visible).unwrap().is_none());
            let mut demand = crate::connection::tests::demand_active();
            let bitmap = demand
                .windows(4)
                .position(|cap| cap == [2, 0, 28, 0])
                .unwrap();
            demand[bitmap + 12..bitmap + 16].copy_from_slice(&[11, 0, 9, 0]);
            session.process(&share_packet(&demand)).unwrap();
            for (kind, body) in [
                (31, vec![1, 0, 0, 0]),
                (20, vec![4, 0, 0, 0, 0, 0, 0, 0]),
                (20, vec![2, 0, 0, 0, 0, 0, 0, 0]),
                (40, vec![0; 8]),
            ] {
                assert!(session.set_display_updates(visible).unwrap().is_none());
                session.process(&slow(kind, &body)).unwrap();
            }
            assert!(session.is_active());
            let desired: &[u8] = if visible {
                &[1, 0, 0, 0, 0, 0, 0, 0, 10, 0, 8, 0]
            } else {
                &[0; 4]
            };
            let expected = wire::share_data(1001, 1003, 1, 35, desired).unwrap();
            assert_eq!(
                session.set_display_updates(visible).unwrap(),
                Some(expected)
            );
            assert_eq!(session.set_display_updates(visible).unwrap(), None);
        }
    }

    #[test]
    fn deactivation_defers_releases_until_reactivation_with_negotiated_input_format() {
        for fastpath in [false, true] {
            let mut session = session();
            session.info.fastpath_input = !fastpath;
            session.info.width = 4;
            session.info.height = 3;
            session.resume_input();
            let input = session.input_controller();
            for operation in [
                Input::Key {
                    scancode: 0x1d,
                    pressed: true,
                },
                Input::MouseButton {
                    button: crate::MouseButton::Left,
                    pressed: true,
                    x: 3,
                    y: 2,
                },
                Input::MouseButton {
                    button: crate::MouseButton::Back,
                    pressed: true,
                    x: 3,
                    y: 2,
                },
            ] {
                input.encode(operation).unwrap().unwrap();
            }
            // These releases have been encoded but might not reach the server
            // before Deactivate All invalidates the writer's queued generation.
            let pending = input.encode(Input::ReleaseAll).unwrap().unwrap();
            let deactivate = wire::share_control(1002, 6, &[1, 0, 0, 0, 0, 0]).unwrap();
            assert_eq!(
                session.process(&share_packet(&deactivate)).unwrap(),
                [Event::Deactivated]
            );
            assert!(!pending.generation.is_valid());
            session.resume_input();
            assert!(input.encode(Input::ReleaseAll).unwrap().is_none());

            let mut demand = crate::connection::tests::demand_active();
            let bitmap = demand
                .windows(4)
                .position(|bytes| bytes == [2, 0, 28, 0])
                .unwrap();
            demand[bitmap + 12..bitmap + 16].copy_from_slice(&[2, 0, 2, 0]);
            let capability = demand
                .windows(4)
                .position(|bytes| bytes == [13, 0, 88, 0])
                .unwrap();
            let flags: u16 = if fastpath { 0x39 } else { 0x11 };
            demand[capability + 4..capability + 6].copy_from_slice(&flags.to_le_bytes());
            session.process(&share_packet(&demand)).unwrap();
            for (kind, body) in [
                (31, vec![1, 0, 0, 0]),
                (20, vec![4, 0, 0, 0, 0, 0, 0, 0]),
                (20, vec![2, 0, 0, 0, 0, 0, 0, 0]),
            ] {
                assert!(session.process(&slow(kind, &body)).unwrap().is_empty());
                assert!(input.encode(Input::ReleaseAll).unwrap().is_none());
            }
            let events = session.process(&slow(40, &[0; 8])).unwrap();
            assert!(session.is_active());
            assert_eq!(session.info.fastpath_input, fastpath);
            let mut expected = crate::input::InputState::default();
            expected
                .encode(
                    Input::Key {
                        scancode: 0x1d,
                        pressed: true,
                    },
                    &session.info,
                )
                .unwrap();
            expected
                .encode(
                    Input::MouseButton {
                        button: crate::MouseButton::Left,
                        pressed: true,
                        x: 1,
                        y: 1,
                    },
                    &session.info,
                )
                .unwrap();
            let releases: Vec<_> = events
                .into_iter()
                .filter_map(|event| match event {
                    Event::Send(packet) => Some(packet),
                    _ => None,
                })
                .collect();
            assert_eq!(
                releases,
                expected.encode(Input::ReleaseAll, &session.info).unwrap()
            );
            assert!(input.encode(Input::ReleaseAll).unwrap().is_none());
            session.resume_input();
            assert!(
                input
                    .encode(Input::ReleaseAll)
                    .unwrap()
                    .unwrap()
                    .packets
                    .is_empty()
            );
        }
    }

    #[test]
    fn concurrent_input_invalidates_queued_packets_on_reactivation_failure_and_drop() {
        let mut session = session();
        session.resume_input();
        let input = session.input_controller();
        let old = input
            .encode(Input::Pointer { x: 7, y: 7 })
            .unwrap()
            .unwrap();
        let deactivate = wire::share_control(1002, 6, &[1, 0, 0, 0, 0, 0]).unwrap();
        session.process(&share_packet(&deactivate)).unwrap();
        assert!(!old.generation.is_valid());
        session.resume_input();
        assert!(
            input
                .encode(Input::Pointer { x: 7, y: 7 })
                .unwrap()
                .is_none()
        );
        session.state = State::Active;
        session.info.width = 2;
        session.info.height = 2;
        session
            .input
            .release_after_activation(&session.info)
            .unwrap();
        session.resume_input();
        let fresh = input
            .encode(Input::Pointer { x: 7, y: 7 })
            .unwrap()
            .unwrap();
        assert!(fresh.generation.is_valid());
        assert!(!old.generation.is_valid());
        assert_eq!(session.input.position(), (1, 1));
        assert!(session.process(&[0]).is_err());
        assert!(!fresh.generation.is_valid());
        assert!(
            input
                .encode(Input::Pointer { x: 1, y: 1 })
                .unwrap()
                .is_none()
        );

        let session = self::session();
        session.resume_input();
        let input = session.input_controller();
        let batch = input
            .encode(Input::Pointer { x: 1, y: 1 })
            .unwrap()
            .unwrap();
        drop(session);
        assert!(!batch.generation.is_valid());
        assert!(
            input
                .encode(Input::Pointer { x: 1, y: 1 })
                .unwrap()
                .is_none()
        );
    }
    pub(super) fn session() -> Session {
        let config = ClientConfig {
            width: 2,
            height: 2,
            ..ClientConfig::default()
        };
        let info = ConnectionInfo {
            user_id: 1001,
            server_id: 1002,
            io_channel_id: 1003,
            share_id: 1,
            width: 2,
            height: 2,
            color_depth: 32,
            channels: vec![],
            fastpath_input: true,
            unicode_input: true,
            relative_mouse: false,
            mouse_extended: true,
            horizontal_wheel: true,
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
        Session::new(config, info).unwrap()
    }

    #[test]
    fn view_only_revokes_queued_input_until_control_is_explicitly_restored() {
        let mut desktop = session();
        desktop.resume_input();
        let input = desktop.input_controller();
        let key = Input::Key {
            scancode: 42,
            pressed: true,
        };
        let encoded = input.encode(key.clone()).unwrap().unwrap();
        assert!(encoded.generation.is_valid());
        assert!(!desktop.set_view_only(true).unwrap().is_empty());
        assert!(!encoded.generation.is_valid());
        desktop.resume_input();
        assert!(input.encode(key.clone()).unwrap().is_none());
        assert!(desktop.input(key.clone()).unwrap().is_empty());
        assert!(desktop.keep_awake().unwrap().is_empty());
        assert!(desktop.set_view_only(true).unwrap().is_empty());
        desktop.set_view_only(false).unwrap();
        desktop.resume_input();
        assert!(input.encode(key).unwrap().is_some());
    }

    #[test]
    fn static_listeners_are_explicit_and_reassemble_one_message_per_channel() {
        use crate::StaticChannelName;
        for bad in [
            "", "12345678", "x\0y", "a\r", "🎞", "rdpdr", "RAIL", "ClipRdr", "drdynvc", "RDPSND",
        ] {
            assert!(StaticChannelName::new(bad).is_err());
        }
        let name = StaticChannelName::new("example").unwrap();
        let base = session();
        let mut config = base.config;
        config.static_channels = vec![name, name];
        assert!(config.validate().is_err());
        config.static_channels.pop();
        let mut info = base.info;
        info.channels = vec![crate::Channel {
            name: name.as_str().into(),
            id: 1004,
        }];
        let mut session = Session::new(config, info).unwrap();
        assert!(session.static_channel_open(name));
        assert!(
            session
                .send_static_channel(StaticChannelName::new("other").unwrap(), vec![1])
                .is_err()
        );
        let mut packets = session.send_static_channel(name, vec![7; 3201]).unwrap();
        assert_eq!(packets.len(), 3);
        for (i, event) in packets.iter_mut().enumerate() {
            let Event::Send(bytes) = event else {
                panic!("wire packet")
            };
            bytes[7] = 0x68;
            bytes[8..10].copy_from_slice(&1u16.to_be_bytes()); // server initiator 1002
            let events = session.process(bytes).unwrap();
            if i < 2 {
                assert!(events.is_empty());
            } else {
                assert_eq!(
                    events,
                    [Event::StaticChannel {
                        name,
                        data: vec![7; 3201]
                    }]
                );
            }
        }
    }

    #[test]
    fn remote_app_session_routes_static_channel_window_orders_and_local_commands() {
        use crate::remote_app::{RemoteApp, RemoteAppCommand, RemoteAppEvent, SystemCommand};
        let base = session();
        let mut config = base.config;
        config.dynamic_resolution = false;
        config.remote_app = Some(RemoteApp {
            program: "||calc".into(),
            local_move_size: true,
            ..Default::default()
        });
        let mut info = base.info;
        info.channels = vec![crate::Channel {
            id: 1004,
            name: "rail".into(),
        }];
        let mut session = Session::new(config, info).unwrap();
        let mut data = vec![8, 0, 0, 0, 3, 0, 0, 0];
        data.extend_from_slice(&[5, 0, 8, 0, 1, 0, 0, 0]);
        let mut handshake = wire::mcs_send_data(1002, 1004, &data).unwrap();
        handshake[7] = 0x68;
        let responses = session.process(&handshake).unwrap();
        assert_eq!(
            responses
                .iter()
                .filter(|e| matches!(e, Event::Send(_)))
                .count(),
            9
        );
        let order = crate::remote_app::test_window_order();
        let events = session.process(&fast(&[(0, &order)])).unwrap();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::RemoteApp(RemoteAppEvent::Window(w)) if w.id == 42))
        );
        assert_eq!(session.remote_windows()[0].title, "A");
        let mut tracking = [
            10, 0, 24, 0, 42, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 10, 0, 20, 0, 30, 0, 40, 0, 9, 0,
            16, 0, 42, 0, 0, 0, 1, 0, 9, 0, 7, 0, 8, 0,
        ];
        assert!(matches!(
            session
                .process(&channel_packet(&tracking))
                .unwrap()
                .as_slice(),
            [
                Event::RemoteApp(RemoteAppEvent::MinMax {
                    min: (10, 20),
                    max: (30, 40),
                    ..
                }),
                Event::RemoteApp(RemoteAppEvent::LocalMoveSize { .. }),
            ]
        ));
        // A negative width must never become a 65535-pixel minimum.
        tracking[16..18].copy_from_slice(&(-1i16).to_le_bytes());
        assert!(matches!(
            session
                .process(&channel_packet(&tracking))
                .unwrap()
                .as_slice(),
            [Event::RemoteApp(RemoteAppEvent::LocalMoveSize { .. })]
        ));
        tracking[16..18].copy_from_slice(&10i16.to_le_bytes());
        for command in [
            RemoteAppCommand::Activate {
                window_id: 42,
                enabled: true,
            },
            RemoteAppCommand::System {
                window_id: 42,
                command: SystemCommand::Close,
            },
        ] {
            assert!(matches!(
                &session.remote_app(command).unwrap()[..],
                [Event::Send(_)]
            ));
            assert!(session.is_active());
        }
        assert!(
            session
                .remote_app(RemoteAppCommand::Activate {
                    window_id: 43,
                    enabled: true
                })
                .is_err()
        );
        let deletion = [1, 0, 0x2e, 11, 0, 0, 0, 0, 0x21, 42, 0, 0, 0];
        assert!(
            session
                .process(&fast(&[(0, &deletion)]))
                .unwrap()
                .iter()
                .any(|e| matches!(e, Event::RemoteApp(RemoteAppEvent::Deleted(42))))
        );
        assert!(session.remote_windows().is_empty());
        assert!(
            session
                .process(&channel_packet(&tracking))
                .unwrap()
                .is_empty()
        );
        assert!(session.is_active());
        assert!(
            super::tests::session()
                .process(&fast(&[(0, &order)]))
                .is_err()
        );
    }

    pub(super) fn fast(updates: &[(u8, &[u8])]) -> Vec<u8> {
        let mut packet = vec![0, 0];
        for (header, data) in updates {
            packet.push(*header);
            packet.extend_from_slice(&(data.len() as u16).to_le_bytes());
            packet.extend_from_slice(data);
        }
        packet[1] = packet.len() as u8;
        packet
    }

    pub(super) fn surface_marker(action: u16, id: u32) -> Vec<u8> {
        let mut data = 4u16.to_le_bytes().to_vec();
        data.extend_from_slice(&action.to_le_bytes());
        data.extend_from_slice(&id.to_le_bytes());
        data
    }

    fn surface_bits(codec: u8, pixels: &[u8]) -> Vec<u8> {
        let mut data = Vec::new();
        for value in [1u16, 0, 0, 1, 1] {
            data.extend_from_slice(&value.to_le_bytes());
        }
        data.extend_from_slice(&[32, 0, 0, codec]);
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&(pixels.len() as u32).to_le_bytes());
        data.extend_from_slice(pixels);
        data
    }

    fn acknowledgement_session() -> Session {
        let mut session = session();
        session.config.frame_acknowledgements = std::num::NonZeroU32::new(3);
        session.info.surface_commands = 0x52;
        session.info.frame_acknowledgements = true;
        session.frame_acknowledgements.reset(true);
        session
    }

    fn completed_frame(session: &mut Session, id: u32) -> FrameToken {
        let mut surface = surface_marker(0, id);
        surface.extend(surface_marker(1, id));
        session
            .process(&fast(&[(4, &surface)]))
            .unwrap()
            .into_iter()
            .find_map(|event| match event {
                Event::GraphicsFrameEnd {
                    acknowledgement, ..
                } => acknowledgement,
                _ => None,
            })
            .unwrap()
    }

    #[test]
    fn frame_receipts_match_callbacks_and_events_without_eager_acknowledgements() {
        let mut session = acknowledgement_session();
        let mut surface = surface_marker(0, 7);
        surface.extend(surface_bits(0, &[1, 2, 3, 0]));
        surface.extend(surface_marker(1, 7));
        surface.extend(surface_marker(0, 8));
        let mut receipt = None;
        let events = session
            .process_with_frames(&fast(&[(4, &surface)]), |frame| {
                assert_eq!(frame.id, 7);
                assert_eq!(&frame.graphics.pixels()[..4], &[1, 2, 3, 255]);
                receipt = frame.acknowledgement;
            })
            .unwrap();
        let receipt = receipt.unwrap();
        assert!(events.contains(&Event::GraphicsFrameEnd {
            frame_id: 7,
            acknowledgement: Some(receipt.clone()),
        }));
        assert!(!events.iter().any(|event| matches!(event, Event::Send(_))));
        assert!(session.graphics_frame_in_progress());
        assert_eq!(session.acknowledge_frame(&receipt).unwrap().len(), 1);
        assert!(session.acknowledge_frame(&receipt).unwrap().is_empty());
    }

    #[test]
    fn late_frame_receipts_are_no_ops_after_deactivation_disconnect_and_error() {
        for terminal in [
            share_packet(&wire::share_control(1002, 6, &[1, 0, 0, 0, 0, 0]).unwrap()),
            vec![3, 0, 0, 9, 2, 0xf0, 0x80, 0x21, 0x80],
            fast(&[(4, &surface_marker(1, 99))]),
        ] {
            let mut session = acknowledgement_session();
            let receipt = completed_frame(&mut session, 7);
            let _ = session.process(&terminal);
            assert!(!session.is_active());
            assert!(session.acknowledge_frame(&receipt).unwrap().is_empty());
            // A reused ID after reactivation belongs to a different receipt epoch.
            session.state = State::Active;
            assert!(session.acknowledge_frame(&receipt).unwrap().is_empty());
            session.frame_acknowledgements.reset(true);
            let fresh = completed_frame(&mut session, 7);
            assert_ne!(receipt, fresh);
            assert!(session.acknowledge_frame(&receipt).unwrap().is_empty());
            assert_eq!(session.acknowledge_frame(&fresh).unwrap().len(), 1);
        }
    }

    #[test]
    fn activation_keeps_receipts_pending_until_the_session_is_active() {
        let mut session = acknowledgement_session();
        session.state = State::Activating(ActivationFinalizer::new(&session.info));
        let receipt = completed_frame(&mut session, 7);
        assert!(session.acknowledge_frame(&receipt).unwrap().is_empty());
        for (kind, body) in [
            (31, vec![1, 0, 0, 0]),
            (20, vec![4, 0, 0, 0, 0, 0, 0, 0]),
            (20, vec![2, 0, 0, 0, 0, 0, 0, 0]),
            (40, vec![0; 8]),
        ] {
            session.process(&slow(kind, &body)).unwrap();
        }
        assert!(session.is_active());
        assert_eq!(session.acknowledge_frame(&receipt).unwrap().len(), 1);
    }

    #[test]
    fn surface_frames_deliver_complete_pixels_before_the_next_begin() {
        let mut session = session();
        session.info.surface_commands = 0x52;
        session.take_graphics_damage();
        let mut surface = surface_marker(0, 1);
        surface.extend(surface_bits(0, &[1, 2, 3, 0]));
        surface.extend(surface_marker(1, 1));
        surface.extend(surface_marker(0, 2));
        surface.extend(surface_bits(0, &[4, 5, 6, 0]));
        let mut observed = Vec::new();
        let events = session
            .process_with_frames(&fast(&[(4, &surface)]), |frame| {
                assert_eq!(frame.graphics.damage_regions(), frame.damage.as_slice());
                observed.push((
                    frame.id,
                    frame.graphics.pixels()[..4].to_vec(),
                    frame.damage,
                ));
            })
            .unwrap();
        assert_eq!(
            observed,
            [(
                1,
                vec![1, 2, 3, 255],
                Some(Damage {
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1
                })
            )]
        );
        assert_eq!(
            events,
            [
                Event::GraphicsFrameBegin { frame_id: 1 },
                Event::GraphicsFrameEnd {
                    frame_id: 1,
                    acknowledgement: None
                },
                Event::GraphicsFrameBegin { frame_id: 2 },
                Event::GraphicsChanged
            ]
        );
        assert!(session.graphics_frame_in_progress());
        assert_eq!(&session.graphics().pixels()[..4], &[4, 5, 6, 255]);
        let end = fast(&[(4, &surface_marker(1, 2))]);
        session
            .process_with_frames(&end, |frame| {
                assert_eq!(frame.graphics.damage_regions(), frame.damage.as_slice());
                observed.push((
                    frame.id,
                    frame.graphics.pixels()[..4].to_vec(),
                    frame.damage,
                ));
            })
            .unwrap();
        assert_eq!(observed[1].0, 2);
        assert_eq!(observed[1].1, [4, 5, 6, 255]);
        assert!(observed[1].2.is_some());
        assert!(!session.graphics_frame_in_progress());
        assert_eq!(session.take_graphics_damage(), None);
    }

    #[test]
    fn fragmented_nscodec_surface_preserves_frame_boundaries() {
        let mut session = session();
        session.info.surface_commands = 0x52;
        session.info.nscodec = true;
        let mut encoded = Vec::new();
        for count in [1u32, 1, 1, 0] {
            encoded.extend_from_slice(&count.to_le_bytes());
        }
        encoded.extend_from_slice(&[1, 0, 0, 0, 50, 0, 0]);
        let mut surface = surface_marker(0, 9);
        surface.extend(surface_bits(1, &encoded));
        surface.extend(surface_marker(1, 9));
        assert!(
            session
                .process(&fast(&[(0x24, &surface[..13])]))
                .unwrap()
                .is_empty()
        );
        assert_eq!(&session.graphics().pixels()[..4], &[0, 0, 0, 255]);
        let mut completed = Vec::new();
        let events = session
            .process_with_frames(&fast(&[(0x14, &surface[13..])]), |frame| {
                completed.push((frame.id, frame.graphics.pixels()[..4].to_vec()));
            })
            .unwrap();
        assert_eq!(completed, [(9, vec![50, 50, 50, 255])]);
        assert_eq!(
            events,
            [
                Event::GraphicsFrameBegin { frame_id: 9 },
                Event::GraphicsFrameEnd {
                    frame_id: 9,
                    acknowledgement: None
                },
                Event::GraphicsChanged
            ]
        );
        assert!(!session.graphics_frame_in_progress());
    }

    #[test]
    fn surface_commands_require_negotiation_and_resize_cancels_open_frames() {
        let mut rejected = session();
        assert!(
            rejected
                .process(&fast(&[(4, &surface_marker(0, 1))]))
                .is_err()
        );
        assert!(!rejected.is_active());
        let mut session = session();
        session.info.surface_commands = 0x52;
        session
            .process(&fast(&[(4, &surface_marker(0, 1))]))
            .unwrap();
        assert!(session.graphics_frame_in_progress());
        session.graphics.resize(3, 2).unwrap();
        assert!(!session.graphics_frame_in_progress());
    }
    #[test]
    fn pointer_visibility_follows_wire_order_in_one_frame() {
        let mut session = session();
        assert_eq!(
            session.take_graphics_damage(),
            Some(Damage {
                x: 0,
                y: 0,
                width: 2,
                height: 2
            })
        );
        let events = session.process(&fast(&[(6, &[]), (5, &[])])).unwrap();
        assert_eq!(events, vec![Event::GraphicsChanged]);
        assert!(session.graphics().hide_local_pointer());
        assert_eq!(session.take_graphics_damage(), None);
        session.process(&fast(&[(8, &[1, 0, 1, 0])])).unwrap();
        assert!(session.graphics().hide_local_pointer());
        session.process(&fast(&[(6, &[])])).unwrap();
        assert!(!session.graphics().hide_local_pointer());
    }
    #[test]
    fn fragmented_updates_are_sequenced_and_bounded() {
        let mut session = session();
        session.config.limits.max_bitmap_bytes = 4;
        session.process(&fast(&[(0x28, &[1, 0])])).unwrap();
        session.process(&fast(&[(0x18, &[1, 0])])).unwrap();
        session.process(&fast(&[(0x28, &[1, 0, 0, 0])])).unwrap();
        assert_eq!(
            session.process(&fast(&[(0x38, &[0])])).unwrap_err(),
            Error::Limit("graphics fragments")
        );
        assert!(!session.is_active());
        assert!(session.process(&fast(&[(6, &[])])).is_err());
    }
    #[test]
    fn incomplete_or_interleaved_fragments_fail_closed() {
        let mut first = session();
        assert!(first.process(&fast(&[(0x18, &[1, 0, 1, 0])])).is_err());
        let mut second = session();
        second.process(&fast(&[(0x28, &[1, 0])])).unwrap();
        assert!(second.process(&fast(&[(0x1a, &[1, 0])])).is_err());
    }
    #[test]
    fn official_mcs_disconnect_fixture() {
        let mut session = session();
        assert_eq!(
            session
                .process(&[3, 0, 0, 9, 2, 0xf0, 0x80, 0x21, 0x80])
                .unwrap(),
            vec![Event::Disconnected { reason: 3 }]
        );
        assert!(!session.is_active());
    }

    #[test]
    fn closed_session_cannot_emit_commands() {
        let mut session = session();
        session
            .process(&[3, 0, 0, 9, 2, 0xf0, 0x80, 0x21, 0x80])
            .unwrap();
        for result in [
            session.input(Input::ReleaseAll),
            session.set_clipboard("private".into()),
            session.request_clipboard(),
            session.resize(1280, 720),
        ] {
            assert_eq!(result.unwrap_err(), Error::Invalid("closed session"));
        }
    }

    #[test]
    fn remote_copy_rejects_mismatched_lengths_and_keeps_the_desktop_usable() {
        let mut session = bulk_session(None);
        let ready = channel_packet(&[1, 0, 0, 0, 0, 0, 0, 0]);
        let accepted = channel_packet(&[3, 0, 1, 0, 0, 0, 0, 0]);
        session.process(&ready).unwrap();
        session.process(&accepted).unwrap();

        let mut list = vec![2, 0, 0, 0, 36, 0, 0, 0, 13]; // CF_UNICODETEXT.
        list.resize(8 + 36, 0);
        let mut bad_list = list.clone();
        bad_list.extend_from_slice(&[0, 0]);
        let events = session.process(&channel_packet(&bad_list)).unwrap();
        assert!(matches!(
            events.as_slice(),
            [Event::ClipboardOffer, Event::ClipboardUnavailable, Event::Send(reply)]
                if reply.ends_with(&[3, 0, 2, 0, 0, 0, 0, 0])
        ));
        let issue = session.take_clipboard_length_mismatch().unwrap();
        assert_eq!(
            (issue.message_type, issue.flags, issue.format_id),
            (2, 0, None)
        );
        assert_eq!((issue.declared, issue.received), (36, 38));
        assert!(session.take_clipboard_length_mismatch().is_none());

        session.process(&channel_packet(&list)).unwrap();
        let mut data = vec![5, 0, 1, 0, 4, 0, 0, 0, b'A', 0, 0, 0];
        // A valid prefix followed by an undeclared second PDU is not a valid copy.
        data.extend_from_slice(&[2, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            session.process(&channel_packet(&data)).unwrap(),
            [Event::ClipboardUnavailable]
        );
        let issue = session.take_clipboard_length_mismatch().unwrap();
        assert_eq!(
            (issue.message_type, issue.flags, issue.format_id),
            (5, 1, Some(13))
        );
        assert_eq!((issue.declared, issue.received), (4, 12));

        session.process(&channel_packet(&list)).unwrap();
        let next = channel_packet(&[5, 0, 1, 0, 4, 0, 0, 0, b'B', 0, 0, 0]);
        assert_eq!(
            session.process(&next).unwrap(),
            [Event::ClipboardText("B".into())]
        );
        assert!(session.take_clipboard_length_mismatch().is_none());
        let input = session.input(Input::Pointer { x: 1, y: 1 }).unwrap();
        assert!(matches!(input.as_slice(), [Event::Send(_)]));

        session.set_clipboard("local".into()).unwrap();
        assert_eq!(
            session.process(&accepted).unwrap(),
            [Event::ClipboardPublished]
        );
        assert!(session.clipboard_ready());
        assert!(!session.input(Input::Paste).unwrap().is_empty());
    }

    fn limited_clipboard_session() -> Session {
        let mut config = ClientConfig {
            width: 320,
            height: 200,
            ..ClientConfig::default()
        };
        config.limits.max_channel_message = 1600;
        config.limits.max_clipboard_bytes = 128;
        let mut info = session().info().clone();
        info.width = config.width;
        info.height = config.height;
        info.channels.push(crate::Channel {
            id: 1004,
            name: "cliprdr".into(),
        });
        Session::new(config, info).unwrap()
    }

    #[test]
    fn unusable_clipboard_html_preserves_text_and_the_active_desktop() {
        let mut session = limited_clipboard_session();
        let response = |data: &[u8]| {
            let mut bytes = vec![5, 0, 1, 0];
            bytes.extend((data.len() as u32).to_le_bytes());
            bytes.extend(data);
            channel_packet(&bytes)
        };
        session
            .process(&channel_packet(&[1, 0, 0, 0, 0, 0, 0, 0]))
            .unwrap();
        session
            .process(&channel_packet(&[3, 0, 1, 0, 0, 0, 0, 0]))
            .unwrap();
        // Two short formats, CF_UNICODETEXT and a registered HTML Format.
        let mut list = vec![2, 0, 4, 0, 72, 0, 0, 0, 13];
        list.resize(44, 0);
        list.extend(0xc123u32.to_le_bytes());
        list.extend(b"HTML Format");
        list.resize(80, 0);
        // Both PDUs fit the channel. The second case exceeds the aggregate
        // clipboard budget only after the text has been retained.
        let mut full = b"Version:1.0\nStartFragment:48\nEndFragment:1592\n".to_vec();
        full.resize(1592, b'x');
        for html in [
            &b"Version:1.0\nStartFragment:90\nEndFragment:100\n"[..],
            &full,
        ] {
            session.process(&channel_packet(&list)).unwrap();
            let actions = session
                .process(&response(&[b'O', 0, b'K', 0, 0, 0]))
                .unwrap();
            assert!(
                matches!(actions.as_slice(), [Event::Send(data)] if data.ends_with(&0xc123u32.to_le_bytes()))
            );
            let actions = session.process(&response(html)).unwrap();
            assert!(
                matches!(actions.as_slice(), [Event::ClipboardContent(content)]
            if content.text.as_deref() == Some("OK") && content.html.is_none())
            );
        }
        assert!(matches!(
            session
                .input(Input::Pointer { x: 1, y: 1 })
                .unwrap()
                .as_slice(),
            [Event::Send(_)]
        ));
    }

    #[test]
    fn suspended_clipboard_updates_coalesce_and_peer_replies_remain_bounded() {
        let mut session = limited_clipboard_session();
        for message in [
            &[8, 0, 0, 0, 3, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0][..], // Monitor ready.
            &[0, 0, 0, 0, 0x20, 0, 0, 0],                          // Suspend all static channels.
        ] {
            let mut packet = wire::mcs_send_data(1002, 1004, message).unwrap();
            packet[7] = 0x68;
            session.process(&packet).unwrap();
        }
        // Local updates wait for the untagged initial ACK and only retain the
        // latest value, even while static channel transmission is suspended.
        for index in 0..32 {
            assert_eq!(
                session.set_clipboard(index.to_string()).unwrap(),
                [Event::ClipboardUnavailable]
            );
        }
        assert!(session.is_active());
        assert!(!session.clipboard_ready());

        // Peer format changes still require a response. A flood cannot grow the
        // suspended wire queue beyond its configured 1600-byte bound.
        let message = [8, 0, 0, 0, 3, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0];
        let mut packet = wire::mcs_send_data(1002, 1004, &message).unwrap();
        packet[7] = 0x68;
        for _ in 0..100 {
            assert!(session.process(&packet).is_ok());
        }
        assert_eq!(session.process(&packet).unwrap_err(), Error::Backpressure);
        assert!(!session.is_active());
        assert_eq!(
            session.request_clipboard().unwrap_err(),
            Error::Invalid("closed session")
        );
    }

    fn slow(kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut packet = wire::share_data(1002, 1003, 1, kind, payload).unwrap();
        packet[7] = 0x68; // MCS Send Data Indication, rather than Request.
        packet
    }

    #[test]
    fn server_layout_normalizes_negative_origins_during_activation_and_while_active() {
        let mut desktop = session();
        let payload: Vec<_> = [2i32, -1, 0, -1, 1, 0, 0, 0, 0, 1, 1]
            .into_iter()
            .flat_map(i32::to_le_bytes)
            .collect();
        for state in [
            State::Activating(ActivationFinalizer::new(&desktop.info)),
            State::Active,
        ] {
            desktop.state = state;
            assert_eq!(
                desktop.process(&slow(55, &payload)).unwrap(),
                [Event::ServerMonitorLayout(vec![[1, 0, 2, 2], [0, 0, 1, 2]])]
            );
        }
        let mut invalid = payload.clone();
        invalid[4..8].copy_from_slice(&i32::MIN.to_le_bytes());
        assert!(desktop.process(&slow(55, &invalid)).unwrap().is_empty());
        assert!(desktop.process(&slow(55, &payload[..42])).is_err());
    }

    #[test]
    fn extended_logon_reports_winlogon_even_without_reconnect() {
        let mut session = session();
        let mut data = 3u32.to_le_bytes().to_vec();
        data.extend(18u16.to_le_bytes());
        for n in [2u32, 8, 0xffff_fff8, 7] {
            data.extend(n.to_le_bytes());
        }
        data.extend([0; 570]);
        let events = session.process(&slow(38, &data)).unwrap();
        assert_eq!(
            events,
            [Event::Logon(Some(crate::LogonNotification::Busy(7)))]
        );
        assert!(session.is_active());
        data[10] = 7;
        assert!(session.process(&slow(38, &data)).is_err());
    }

    #[test]
    fn incomplete_logon_notifications_do_not_clear_a_winlogon_warning() {
        let mut desktop = session();
        for kind in 0..=2u32 {
            let mut data = kind.to_le_bytes().to_vec();
            assert!(desktop.process(&slow(38, &data)).unwrap().is_empty());
            match kind {
                0 => {
                    data.extend(2u32.to_le_bytes());
                    data.extend([0; 52]);
                    data.extend(4u32.to_le_bytes());
                    data.extend([b'A', 0]);
                    data.extend([0; 510]);
                }
                1 => {
                    // MS-RDPBCGR 4.3.1 uses Size=18 and 558 padding bytes.
                    data.extend(1u16.to_le_bytes());
                    for n in [18u32, 7, 2, 4] {
                        data.extend(n.to_le_bytes());
                    }
                    data.extend([0xaa; 558]);
                    data.extend([0, 0, b'A', 0, 0, 0]);
                }
                _ => data.extend([0xaa; 576]),
            }
            assert!(
                desktop
                    .process(&slow(38, &data[..data.len() - 1]))
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(
                desktop.process(&slow(38, &data)).unwrap(),
                [Event::Logon(None)]
            );
            if kind == 0 {
                data.extend(7u32.to_le_bytes()); // optional SessionId
                assert_eq!(
                    desktop.process(&slow(38, &data)).unwrap(),
                    [Event::Logon(None)]
                );
                data[60..64].copy_from_slice(&514u32.to_le_bytes());
            } else if kind == 1 {
                *data.last_mut().unwrap() = 1; // missing Unicode terminator
            } else {
                data.push(0);
            }
            assert!(desktop.process(&slow(38, &data)).unwrap().is_empty());
        }
        assert!(desktop.is_active());
    }

    #[test]
    fn long_logon_notification_preserves_the_finalization_sequence() {
        let mut session = session();
        session.state = State::Activating(ActivationFinalizer::new(&session.info));
        // TS_LOGON_INFO_VERSION_2 with a user name beyond the v1 fixed field.
        let name: Vec<u8> = "a"
            .repeat(300)
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        let mut logon = 1u32.to_le_bytes().to_vec();
        logon.extend_from_slice(&1u16.to_le_bytes());
        for value in [576, 1, 2, name.len() as u32] {
            logon.extend_from_slice(&value.to_le_bytes());
        }
        logon.extend_from_slice(&[0; 558]);
        logon.extend_from_slice(&[0; 2]);
        logon.extend_from_slice(&name);
        for (kind, payload) in [
            (38, logon.as_slice()),
            (31, &[1, 0, 0, 0]),
            (20, &[4, 0, 0, 0, 0, 0, 0, 0]),
            (38, &logon),
            (20, &[2, 0, 0, 0, 0, 0, 0, 0]),
        ] {
            let events = session.process(&slow(kind, payload)).unwrap();
            if kind == 38 {
                assert_eq!(events, [Event::Logon(None)]);
            } else {
                assert!(events.is_empty());
            }
            assert!(!session.is_active());
        }
        session.process(&slow(40, &[0; 8])).unwrap();
        assert!(session.is_active());
    }

    #[cfg(feature = "auto-reconnect")]
    #[test]
    fn extended_logon_hands_the_cookie_to_the_connection_owner() {
        let mut session = session();
        session.config.auto_reconnect = true;
        let mut payload = 3u32.to_le_bytes().to_vec();
        payload.extend_from_slice(&608u16.to_le_bytes());
        payload.extend_from_slice(&1u32.to_le_bytes());
        for n in [28u32, 28, 1, 42] {
            payload.extend_from_slice(&n.to_le_bytes());
        }
        payload.extend_from_slice(&[0x55; 16]);
        payload.extend_from_slice(&[0; 570]);
        let pdu = slow(38, &payload);
        assert!(matches!(
            session.process(&pdu).unwrap().as_slice(),
            [Event::AutoReconnect(Some(_))]
        ));
        // Verify both Enhanced RDP client responses against independent HMAC-MD5
        // vectors, including a server cookie update during reactivation.
        for (byte, length, expected) in [
            (
                0x55,
                38u16, // MS-RDPBCGR 4.3.3 excludes the trailing pad from Length.
                [
                    0xa3, 0xba, 0x96, 0xdd, 0x23, 0xad, 0x75, 0x02, 0x3e, 0x50, 0x89, 0x7c, 0x61,
                    0xba, 0x5b, 0x30,
                ],
            ),
            (
                0x56,
                604,
                [
                    0x40, 0x55, 0x34, 0x4b, 0xba, 0xae, 0xab, 0xc9, 0xab, 0xa0, 0xfd, 0xa6, 0xfb,
                    0x91, 0x80, 0x50,
                ],
            ),
        ] {
            payload[4..6].copy_from_slice(&length.to_le_bytes());
            payload[26..42].fill(byte);
            let events = session.process(&slow(38, &payload)).unwrap();
            let [Event::AutoReconnect(Some(cookie))] = events.as_slice() else {
                panic!("expected a cookie")
            };
            assert_eq!(
                &cookie.packet()[..12],
                &[28, 0, 0, 0, 1, 0, 0, 0, 42, 0, 0, 0]
            );
            assert_eq!(&cookie.packet()[12..], &expected);
            assert_eq!(format!("{cookie:?}"), "AutoReconnectCookie([REDACTED])");
            session.state = State::Activating(ActivationFinalizer::new(&session.info));
        }
        // Even during activation the server can decline the old ticket while
        // continuing with its ordinary logon flow.
        let failed = session.process(&slow(50, &[0; 4])).unwrap();
        assert_eq!(failed, [Event::AutoReconnect(None)]);
        session.config.auto_reconnect = false;
        assert!(session.process(&pdu).unwrap().is_empty());
    }

    fn single_pixel_bitmap() -> Vec<u8> {
        let mut payload = Vec::new();
        for field in [1_u16, 1, 0, 0, 0, 0, 1, 1, 24, 0, 4] {
            payload.extend_from_slice(&field.to_le_bytes());
        }
        payload.extend_from_slice(&[1, 2, 3, 0]);
        payload
    }

    #[test]
    fn unknown_slow_path_graphics_update_allows_the_following_bitmap_to_render() {
        let mut session = session();
        let unknown = slow(2, &[0x77, 0x77, 0xaa, 0xbb]);
        let bitmap = slow(2, &single_pixel_bitmap());
        let mut shares = wire::mcs_indication(&unknown).unwrap().2.to_vec();
        shares.extend_from_slice(wire::mcs_indication(&bitmap).unwrap().2);
        assert_eq!(
            session.process(&share_packet(&shares)).unwrap(),
            [Event::GraphicsChanged]
        );
        assert_eq!(&session.graphics().pixels()[..4], &[1, 2, 3, 255]);
        assert!(session.is_active());
    }

    #[test]
    fn bitmap_payload_format_is_shared_by_both_transports() {
        let payload = single_pixel_bitmap();
        for packet in [fast(&[(1, &payload)]), slow(2, &payload)] {
            let mut session = session();
            assert_eq!(session.process(&packet).unwrap(), [Event::GraphicsChanged]);
            assert_eq!(&session.graphics().pixels()[..4], &[1, 2, 3, 255]);
        }
    }

    #[test]
    fn keyboard_input_does_not_undo_server_pointer_position() {
        let mut session = session();
        let mut pointer = Vec::new();
        for field in [0_u16, 0, 0, 1, 1, 2, 4] {
            pointer.extend_from_slice(&field.to_le_bytes());
        }
        pointer.extend_from_slice(&[255, 255, 255, 0, 0, 0]);
        session
            .process(&fast(&[(9, &pointer), (8, &[1, 0, 1, 0])]))
            .unwrap();
        let pixels = session.graphics().pixels().to_vec();
        let events = session.input(Input::Unicode("a".into())).unwrap();
        assert!(!events.contains(&Event::GraphicsChanged));
        assert_eq!(session.graphics().pixels(), pixels);
        assert_eq!(&session.graphics().pixels()[12..], &[255; 4]);
    }

    #[test]
    fn a_server_position_supersedes_older_encoded_motion_waiting_for_the_writer() {
        for packet in [
            fast(&[(8, &[0, 0, 1, 0])]),
            slow(27, &[3, 0, 0, 0, 0, 0, 1, 0]),
        ] {
            let mut session = session();
            session.set_pointer_composition(false);
            session.resume_input();
            let encoder = session.input_controller();
            let pending = encoder
                .encode(Input::MouseButton {
                    button: crate::MouseButton::Left,
                    pressed: true,
                    x: 1,
                    y: 0,
                })
                .unwrap()
                .unwrap();
            assert!(!pending.packets.is_empty());
            session.process(&packet).unwrap();
            session.sync_input_pointer().unwrap();
            assert_eq!(session.graphics().pointer().position, (0, 1));

            let release = encoder.encode(Input::ReleaseAll).unwrap().unwrap();
            assert!(release.packets[0].ends_with(&[0x20, 0, 0x10, 0, 0, 1, 0]));

            encoder
                .encode(Input::Pointer { x: 1, y: 0 })
                .unwrap()
                .unwrap();
            session.sync_input_pointer().unwrap();
            assert_eq!(session.graphics().pointer().position, (1, 0));
        }
    }

    #[test]
    fn keep_awake_uses_server_pointer_position_without_redrawing_the_frame() {
        let mut session = session();
        session.process(&fast(&[(8, &[1, 0, 1, 0])])).unwrap();
        let pixels = session.graphics().pixels().to_vec();
        let events = session.keep_awake().unwrap();
        let [Event::Send(packet)] = events.as_slice() else {
            panic!("expected a single input packet and no graphics changes");
        };
        assert_eq!(
            packet,
            &[8, 16, 0x20, 0, 8, 0, 0, 1, 0, 0x20, 0, 8, 1, 0, 1, 0]
        );
        assert_eq!(session.graphics().pointer_position(), (1, 1));
        assert_eq!(session.graphics().pixels(), pixels);
        session.state = State::Closed;
        assert!(session.keep_awake().is_err());
    }

    #[test]
    fn server_keyboard_indicators_decode_the_four_leds_independently_of_unit_id() {
        for mask in 0..16u8 {
            let events = session()
                .process(&slow(41, &[0x34, 0x12, mask, 0x80]))
                .unwrap();
            assert_eq!(
                events,
                [Event::KeyboardIndicators(crate::KeyboardLocks {
                    scroll_lock: mask & 1 != 0,
                    num_lock: mask & 2 != 0,
                    caps_lock: mask & 4 != 0,
                    kana_lock: mask & 8 != 0,
                })]
            );
        }
        for payload in [&[0; 3][..], &[0; 5][..]] {
            assert!(session().process(&slow(41, payload)).is_err());
        }
    }

    #[test]
    fn ime_tracks_server_open_and_conversion_flags_independently_of_unit_id() {
        let mut session = session();
        for (raw, open, mode) in [(1u32, true, 0x8000_0009u32), (0, false, 0x100)] {
            let mut body = vec![0x34, 0x12];
            body.extend(raw.to_le_bytes());
            body.extend(mode.to_le_bytes());
            assert_eq!(
                session.process(&slow(45, &body)).unwrap(),
                [Event::KeyboardIme(crate::KeyboardIme {
                    open,
                    conversion_mode: mode
                })]
            );
        }
        for data in [&[0; 9][..], &[0; 11][..]] {
            assert!(self::session().process(&slow(45, data)).is_err());
        }
    }

    #[test]
    fn synchronization_and_unknown_slow_pointer_match_spec() {
        let mut session = session();
        assert!(
            session
                .process(&slow(2, &[3, 0, 0x80, 0x80]))
                .unwrap()
                .is_empty()
        );
        assert!(session.process(&fast(&[(3, &[])])).unwrap().is_empty());
        assert!(
            session
                .process(&slow(27, &[9, 0, 0, 0, 1]))
                .unwrap()
                .is_empty()
        );
        assert!(!session.graphics().hide_local_pointer());
    }

    #[test]
    fn fragmented_updates_obey_advertised_multifragment_limit() {
        let mut session = session();
        session.config.limits.max_pdu = 32;
        session.process(&fast(&[(0x29, &[0; 20])])).unwrap();
        assert_eq!(
            session.process(&fast(&[(0x39, &[0; 20])])).unwrap_err(),
            Error::Limit("graphics fragments")
        );
    }

    fn share_packet(pdu: &[u8]) -> Vec<u8> {
        let mut packet = wire::mcs_send_data(1002, 1003, pdu).unwrap();
        packet[7] = 0x68;
        packet
    }

    fn bulk_session(compression: Option<BulkCompression>) -> Session {
        let config = ClientConfig {
            width: 2,
            height: 2,
            bulk_compression: compression,
            ..ClientConfig::default()
        };
        let mut info = session().info;
        info.channels.push(crate::Channel {
            id: 1004,
            name: "cliprdr".into(),
        });
        Session::new(config, info).unwrap()
    }

    fn compressed_fast(header: u8, compression: u8, payload: &[u8]) -> Vec<u8> {
        let mut packet = vec![0, (payload.len() + 6) as u8, header | 0x80, compression];
        packet.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        packet.extend_from_slice(payload);
        packet
    }

    fn compressed_slow(kind: u8, compression: u8, payload: &[u8]) -> Vec<u8> {
        let mut body = vec![1, 0, 0, 0, 0, 1, 0, 0, kind, compression];
        body.extend_from_slice(&((payload.len() + 18) as u16).to_le_bytes());
        body.extend_from_slice(payload);
        share_packet(&wire::share_control(1002, 7, &body).unwrap())
    }

    fn compressed_channel(length: u32, compression: u8, payload: &[u8]) -> Vec<u8> {
        let mut body = length.to_le_bytes().to_vec();
        body.extend_from_slice(&(3 | (u32::from(compression) << 16)).to_le_bytes());
        body.extend_from_slice(payload);
        let mut packet = wire::mcs_send_data(1002, 1004, &body).unwrap();
        packet[7] = 0x68;
        packet
    }

    #[test]
    fn set_error_info_retains_disconnect_codes_and_ignores_zero() {
        for code in [0u32, 3, 4, 5, 0x1234_5678] {
            let mut session = bulk_session(None);
            let result = session.process(&compressed_slow(47, 0, &code.to_le_bytes()));
            if code == 0 {
                assert!(result.is_ok());
                assert!(session.is_active());
            } else {
                assert_eq!(result.unwrap_err(), Error::Disconnect(code));
            }
        }
    }

    #[test]
    fn rdp61_offers_earlier_packages_and_shares_history_across_paths() {
        let ncrush = [0x24, 0x41, 0x10, 0xff, 0x17, 0x00]; // x=1, y=0
        for (package, data) in [
            (0x20, &[1, 0, 0, 0][..]),
            (0x21, &[1, 0, 0, 0][..]),
            (0x22, &ncrush),
        ] {
            bulk_session(Some(BulkCompression::Rdp61))
                .process(&compressed_fast(8, package, data))
                .unwrap();
        }
        let mut session = bulk_session(Some(BulkCompression::Rdp61));
        session
            .process(&compressed_fast(8, 0x23, &[2, 0, 1, 0, 0, 0]))
            .unwrap();
        session
            .process(&compressed_slow(38, 0x23, &[2, 0, 0, 0, 0, 0]))
            .unwrap();
        // Clipboard Monitor Ready uses both packet histories as a single 8-byte match.
        let events = session
            .process(&compressed_channel(
                8,
                0x23,
                &[1, 0, 1, 0, 8, 0, 0, 0, 0, 0, 0, 0],
            ))
            .unwrap();
        assert!(events.iter().any(|event| matches!(event, Event::Send(_))));
        assert_eq!(session.bulk.as_ref().unwrap().1.owned_packets, 0);
        assert_eq!(
            bulk_session(Some(BulkCompression::Rdp6))
                .process(&compressed_fast(8, 0x23, &[2, 0, 1, 0, 0, 0]))
                .unwrap_err(),
            Error::Unsupported("unnegotiated bulk compression package")
        );
    }

    #[test]
    fn rdp61_freerdp_wrap_reuses_the_tail_only_for_the_matching_session() {
        // Captured from FreeRDP 3.33.1 after a full 2 MB history. The first
        // fragment after the wrap starts with one literal and then takes
        // 16,342 bytes at absolute offset 0x1ae358 in the preceding window.
        let wrapped = [0x15, 0, 1, 0, 0xd6, 0x3f, 1, 0, 0x58, 0xe3, 0x1a, 0, 0xf2];
        let copy = [0x11, 0, 1, 0, 4, 0, 0, 0, 0x58, 0xe3, 0x1a, 0];
        // After 123 full blocks, 32,000 bytes remain. For this fragment
        // 15,649 + 16,343 + 8 fits exactly; one byte more forces a wrap.
        for (user, server, last_len, preserved) in [
            (1001, 1002, 16_000, false),
            (1002, 1002, 16_000, false),
            (1001, 1007, 16_000, false),
            (1007, 1007, 16_000, true),
            (1007, 1007, 15_649, false),
            (1007, 1007, 15_650, true),
        ] {
            let base = bulk_session(Some(BulkCompression::Rdp61));
            let info = ConnectionInfo {
                user_id: user,
                server_id: server,
                ..base.info
            };
            let mut session = Session::new(base.config, info).unwrap();
            let decoder = &mut session.bulk.as_mut().unwrap().1;
            let mut block = vec![0x5a; 16_002];
            block[..2].copy_from_slice(&[0x12, 0]);
            for _ in 0..123 {
                decoder.decode_borrowed(0x23, &block).unwrap();
            }
            decoder
                .decode_borrowed(0x23, &block[..last_len + 2])
                .unwrap();
            let decoded = decoder.decode_borrowed(0x23, &wrapped).unwrap();
            assert_eq!((decoded.len(), decoded[0]), (16_343, 0xf2));
            let expected = if preserved { 0x5a } else { 0 };
            assert!(decoded[1..].iter().all(|&byte| byte == expected));
            assert_eq!(decoder.decode_borrowed(0x23, &copy).unwrap(), [expected; 4]);
            assert_eq!(decoder.decode_borrowed(0xa3, &copy).unwrap(), [0; 4]);
            // Even with a shared MCS ID, a front marker on a short block
            // which still fits in the window is an ordinary reset.
            for _ in 0..124 {
                decoder.decode_borrowed(0x23, &block).unwrap();
            }
            decoder.decode_borrowed(0x23, &[0x16, 0, 1]).unwrap();
            assert_eq!(decoder.decode_borrowed(0x23, &copy).unwrap(), [0; 4]);
        }
    }

    #[test]
    fn bulk_history_is_shared_by_slow_fast_and_static_channels() {
        let mut session = bulk_session(Some(BulkCompression::Rdp5));
        // Literal Save Session Info type 0, then a literal pointer position.
        session
            .process(&compressed_slow(38, 0x61, &[0; 4]))
            .unwrap();
        session
            .process(&compressed_fast(8, 0x21, &[1, 0, 0, 0]))
            .unwrap();
        // Monitor Ready = copy(offset=4,len=4) + copy(offset=12,len=4).
        // Its header comes from the fast-path packet and its length from slow-path.
        let events = session
            .process(&compressed_channel(8, 0x21, &[0xf8, 0x91, 0xf3, 0x20]))
            .unwrap();
        assert!(events.iter().any(|event| matches!(event, Event::Send(_))));
        // A slow-path Error Info references the virtual-channel bytes just decoded.
        assert_eq!(
            session
                .process(&compressed_slow(47, 0x21, &[0xf9, 0x10]))
                .unwrap_err(),
            Error::Disconnect(1)
        );
    }

    #[test]
    fn initial_activation_keeps_bulk_history_until_active() {
        let initial = bulk_session(Some(BulkCompression::Rdp5));
        let mut session = Session::activating(initial.config, initial.info).unwrap();
        session
            .process(&compressed_fast(8, 0x61, &[1, 0, 0, 0]))
            .unwrap();
        assert!(!session.is_active());
        assert!(session.input(Input::ReleaseAll).unwrap().is_empty());
        assert!(session.keep_awake().unwrap().is_empty());
        // Synchronize references the early graphics data, before activation finishes.
        session
            .process(&compressed_slow(31, 0x21, &[0xf8, 0x90]))
            .unwrap();
        for action in [4, 2] {
            session
                .process(&compressed_slow(20, 0x21, &[action, 0, 0, 0, 0, 0, 0, 0]))
                .unwrap();
        }
        let events = session
            .process(&compressed_slow(40, 0x21, &[0; 8]))
            .unwrap();
        assert!(events.contains(&Event::Resized {
            width: 2,
            height: 2,
        }));
        assert!(session.is_active());
        // copy(offset=32,len=4) still resolves to the first activation packet.
        session
            .process(&compressed_fast(8, 0x21, &[0xfc, 0x10]))
            .unwrap();
    }

    #[test]
    fn compressed_fast_fragments_are_decoded_before_reassembly() {
        let mut session = bulk_session(Some(BulkCompression::Rdp5));
        session.process(&compressed_fast(0x28, 0x61, &[1])).unwrap();
        // The final fragment flushes history and copies three initial zero bytes.
        session
            .process(&compressed_fast(0x18, 0xa1, &[0xf8, 0]))
            .unwrap();
        assert!(session.fragment.is_none());
        assert!(session.is_active());
    }

    #[test]
    fn graphics_updates_read_bulk_history_without_intermediate_packet_copies() {
        let mut session = bulk_session(Some(BulkCompression::Rdp5));
        session
            .process(&compressed_slow(27, 0x61, &[3, 0, 0, 0, 0, 0, 1, 0]))
            .unwrap();
        assert_eq!(session.graphics().pointer_position(), (0, 1));
        session
            .process(&compressed_fast(8, 0x21, &[1, 0, 1, 0]))
            .unwrap();
        assert_eq!(session.graphics().pointer_position(), (1, 1));
        session.process(&compressed_fast(0x28, 0x21, &[1])).unwrap();
        session.process(&compressed_fast(0x38, 0, &[0])).unwrap();
        session
            .process(&compressed_fast(0x18, 0x21, &[0, 0]))
            .unwrap();
        assert_eq!(session.graphics().pointer_position(), (1, 0));
        assert_eq!(session.bulk.as_ref().unwrap().1.owned_packets, 0);
    }

    #[test]
    fn fast_fragments_require_consistent_compression_header_presence() {
        for (first, last) in [
            (fast(&[(0x28, &[1, 0])]), compressed_fast(0x18, 0, &[0, 0])),
            (compressed_fast(0x28, 0, &[1, 0]), fast(&[(0x18, &[0, 0])])),
        ] {
            let mut session = bulk_session(Some(BulkCompression::Rdp5));
            session.process(&first).unwrap();
            assert_eq!(
                session.process(&last).unwrap_err(),
                Error::Invalid("inconsistent fast-path fragment header")
            );
            assert_eq!(session.graphics().pointer_position(), (0, 0));
        }
    }

    #[test]
    fn compression_requires_negotiation_on_every_transport() {
        for packet in [
            compressed_fast(8, 0x20, &[1, 0, 0, 0]),
            compressed_slow(31, 0x20, &[1, 0, 0, 0]),
            compressed_channel(8, 0x20, &[1, 0, 0, 0, 0, 0, 0, 0]),
        ] {
            let mut session = bulk_session(None);
            assert_eq!(
                session.process(&packet).unwrap_err(),
                Error::Unsupported("unnegotiated bulk compression")
            );
            assert!(!session.is_active());
        }
        let mut rdp4 = bulk_session(Some(BulkCompression::Rdp4));
        assert_eq!(
            rdp4.process(&compressed_fast(8, 0x21, &[1, 0, 0, 0]))
                .unwrap_err(),
            Error::Unsupported("unnegotiated bulk compression package")
        );
        // RDP 5.0 advertises support for the earlier package as well.
        bulk_session(Some(BulkCompression::Rdp5))
            .process(&compressed_fast(8, 0x20, &[1, 0, 0, 0]))
            .unwrap();
    }

    #[test]
    fn compressed_share_data_length_matches_its_enclosing_pdu() {
        let packet = compressed_slow(31, 0x21, &[1, 0, 0, 0]);
        let mut pdu = wire::mcs_indication(&packet).unwrap().2.to_vec();
        pdu[16..18].copy_from_slice(&18u16.to_le_bytes());
        let mut session = bulk_session(Some(BulkCompression::Rdp5));
        assert_eq!(
            session.process(&share_packet(&pdu)).unwrap_err(),
            Error::Invalid("compressed Share Data length")
        );
    }

    #[test]
    fn reactivation_accepts_early_graphics_but_keeps_input_disabled() {
        let mut session = session();
        let deactivate = wire::share_control(1002, 6, &[1, 0, 0, 0, 0, 0]).unwrap();
        session.process(&share_packet(&deactivate)).unwrap();
        assert!(!session.is_active());

        let mut demand = crate::connection::tests::demand_active();
        let bitmap = demand
            .windows(4)
            .position(|bytes| bytes == [2, 0, 28, 0])
            .unwrap();
        demand[bitmap + 12..bitmap + 16].copy_from_slice(&[2, 0, 2, 0]);
        session.process(&share_packet(&demand)).unwrap();
        assert!(
            session
                .input(Input::Unicode("a".into()))
                .unwrap()
                .is_empty()
        );

        let mut payload = Vec::new();
        for field in [1_u16, 1, 0, 0, 0, 0, 1, 1, 24, 0, 4] {
            payload.extend_from_slice(&field.to_le_bytes());
        }
        payload.extend_from_slice(&[1, 2, 3, 0]);
        assert_eq!(
            session.process(&fast(&[(1, &payload)])).unwrap(),
            [Event::GraphicsChanged]
        );
        payload[22..].copy_from_slice(&[9, 8, 7, 0]);
        assert_eq!(
            session.process(&slow(2, &payload)).unwrap(),
            [Event::GraphicsChanged]
        );
        assert_eq!(&session.graphics().pixels()[..4], &[9, 8, 7, 255]);
        assert!(!session.is_active());

        for (kind, body) in [
            (31, vec![1, 0, 0, 0]),
            (20, vec![4, 0, 0, 0, 0, 0, 0, 0]),
            (20, vec![2, 0, 0, 0, 0, 0, 0, 0]),
        ] {
            assert!(session.process(&slow(kind, &body)).unwrap().is_empty());
        }
        let events = session.process(&slow(40, &[0; 8])).unwrap();
        assert!(events.contains(&Event::Resized {
            width: 2,
            height: 2
        }));
        assert!(session.is_active());
        assert!(
            !session
                .input(Input::Unicode("a".into()))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn mcs_sender_is_checked_before_dispatch() {
        let mut session = session();
        let mut packet = slow(31, &[1, 0, 0, 0]);
        packet[8..10].copy_from_slice(&[0, 0]);
        assert_eq!(
            session.process(&packet).unwrap_err(),
            Error::Invalid("MCS server source")
        );
        assert!(!session.is_active());
    }
}
