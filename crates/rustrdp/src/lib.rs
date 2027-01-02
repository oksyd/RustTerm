//! An RDP client protocol engine with caller-owned transport, authentication and UI.
//!
//! The caller selects a [`connection::NegotiationMode`] and authenticates the
//! server. This crate never opens a socket, accesses a clipboard or trusts
//! a server certificate on the caller's behalf.
//!
//! # Driving a connection
//!
//! For NLA, use [`connection::negotiation_request`] and
//! [`connection::parse_negotiation_response`] before TLS, then authenticate the
//! peer and complete CredSSP on the same transport. Create a [`Connector`] with
//! the selected [`SecurityProtocol`], send [`Connector::start`], and feed each
//! complete decrypted frame to [`Connector::advance`]. Process every returned
//! packet and event in order. [`HandshakeOutput::session`] transfers the active
//! session, including graphics and compression history received during setup.
//! Check [`Connector::server_redirection`] or [`Session::server_redirection`]
//! before feeding each primary-transport frame to follow authenticated handoffs.
//! RDSTLS negotiation is explicit and never enabled on an ordinary NLA request.
//! TLS-only mode uses interactive sign-in on the server.
//!
//! A transport can use [`wire::frame_size`] to separate partial or coalesced
//! frames. The caller supplies receive/send queue bounds, timeouts, cancellation
//! and reconnection. Never retry a malformed packet on the same state machine.
//!
//! ```
//! use rustrdp::{ClientConfig, Connector, SecurityProtocol};
//!
//! let config = ClientConfig {
//!     username: "alice".into(),
//!     ..ClientConfig::default()
//! };
//! // The transport has already verified TLS and completed CredSSP.
//! let mut connector = Connector::new(config, SecurityProtocol::Hybrid)?;
//! let first_packet = connector.start()?;
//! assert!(!first_packet.is_empty());
//! // Write first_packet to that authenticated transport, then call advance().
//! # Ok::<(), rustrdp::Error>(())
//! ```
//!
//! # Features
//!
//! Default builds use only the standard library. The optional `licensing`
//! feature adds CAL exchanges backed by RustCrypto; the caller still supplies
//! stable client identity, fresh cryptographic randomness and license storage.
//! Configure the exchange with `Connector::with_licensing`; the Cargo feature
//! alone does not enable it for a connection.
//! RDP 4.0–6.1 bulk receive decompression and lossy planar decoding require no dependencies
//! and are enabled through [`ClientConfig`], independently of Cargo features.
//! The optional `enterprise` feature adds RD Gateway, RDS broker routing,
//! shared-session control and non-filesystem RDPDR device protocols.
//! With the `parallel` feature, the caller can supply a shared Rayon pool for
//! rendering independent Progressive tiles through `Session::set_graphics_thread_pool`.
//!
//! # Protocol scope
//!
//! Supports bitmap desktops, keyboard, mouse and multitouch input, clipboard, audio, monitor
//! layouts and drive-redirection messages. Device I/O belongs to the caller.
//! The optional `graphics` feature adds the graphics pipeline with RemoteFX,
//! ClearCodec and H.264 AVC420/AVC444. Enable it explicitly through
//! [`ClientConfig::graphics_pipeline`] and acknowledge presented frames.
//! Classic desktops support DstBlt, PatBlt, ScrBlt, OpaqueRect, MemBlt and Mem3Blt.
//! Use [`Connector::with_persistent_bitmap_cache`] with an authenticated peer's
//! cache and [`Session::take_persistent_bitmaps`] at shutdown for both classic
//! and graphics pipeline bitmaps. Protect the exported pixels as private data.
//! RemoteApp uses RAIL window orders and can map RDPGFX surfaces to individual
//! windows. The host supplies the transport. Optional codecs
//! and CAL exchanges still need broader real-server interoperability validation.
#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(
        clippy::panic,
        clippy::todo,
        clippy::unimplemented,
        clippy::unreachable,
        clippy::unwrap_used,
        clippy::expect_used
    )
)]

pub mod camera;
mod channels;
mod clipboard;
pub mod compression;
pub mod connection;
mod desktop;
pub use desktop::{AudioOutput, DesktopOptions, KeyboardLayout};
mod drive;
#[cfg(feature = "enterprise")]
mod peripheral;
#[cfg(feature = "enterprise")]
pub use peripheral::{Peripheral, PrintRequest};
#[cfg(feature = "enterprise")]
pub mod gateway;
#[cfg(feature = "graphics")]
mod gfx;
pub mod graphics;
mod input;
#[cfg(feature = "enterprise")]
pub mod location;
mod logon;
pub use logon::LogonNotification;
pub mod monitor;
#[cfg(feature = "enterprise")]
pub mod multiparty;
pub mod multitransport;
#[cfg(feature = "enterprise")]
pub mod pnp;
#[cfg(feature = "auto-reconnect")]
mod reconnect;
pub mod remote_app;
mod session;
#[cfg(feature = "enterprise")]
pub mod smartcard;
mod time_zone;
pub mod udp;
#[cfg(feature = "enterprise")]
pub mod usb;
#[cfg(feature = "enterprise")]
pub mod webauthn;
pub mod wire;
#[cfg(feature = "enterprise")]
pub mod xps;
mod zgfx;

#[cfg(feature = "auto-reconnect")]
pub use reconnect::AutoReconnectCookie;

pub use channels::audio::{AudioEvent, AudioFormat, AudioSamples, AudioToken};
pub use channels::audio_input::{CaptureEvent, CaptureRequest};
pub use channels::clipboard::{ClipboardLengthMismatch, encode_clipboard_file_descriptors};
pub use channels::rdpei::{
    PenAttributes, PenFrame, PenPhase, TouchAttributes, TouchContact, TouchFrame, TouchPhase,
};
pub use channels::{DynamicChannelEvent, StaticChannelName};
pub use clipboard::{
    ClipboardContent, ClipboardFile, ClipboardFileRequest, MAX_CLIPBOARD_FILE_CHUNK,
    MAX_CLIPBOARD_FILES,
};
pub use compression::BulkCompression;
pub use connection::{Connector, HandshakeOutput, NegotiationResponse, SecurityProtocol};
pub use drive::{DriveCompletion, DriveList, DriveLock, DriveRange, DriveRequest, MAX_DRIVES};
#[cfg(feature = "graphics")]
pub use gfx::GraphicsFrameTiming;
#[cfg(feature = "graphics")]
pub use gfx::avc::{Avc420Decoder, Avc420Factory, Avc420Output};
pub use graphics::{BitmapOrigin, CachedBitmap};
pub use input::{
    EncodedInput, Input, InputController, InputGeneration, KeyboardIme, KeyboardLocks, MouseButton,
    RelativeMouse,
};
pub use monitor::Monitor;
pub use session::{Event, FrameToken, GraphicsFrame, Session};
pub use time_zone::{ClientTimeZone, DaylightSaving, TimeChange};

/// Result returned by protocol parsing, configuration and local operations.
pub type Result<T> = std::result::Result<T, Error>;

/// The most recently decoded bitmap encoding on the graphics pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphicsCodec {
    /// Uncompressed BGRA pixels.
    Raw,
    /// RemoteFX tile transform coding.
    RemoteFx,
    /// ClearCodec screen-content coding.
    Clear,
    /// RemoteFX progressive tile refinement.
    Progressive,
    /// RDP planar bitmap compression.
    Planar,
    /// H.264 with 4:2:0 chroma subsampling.
    Avc420,
    /// RDP's two-stream H.264 4:4:4 reconstruction.
    Avc444,
    /// The second RDP H.264 4:4:4 chroma layout.
    Avc444V2,
    /// Alpha-only update.
    Alpha,
}

/// Errors contain field names and protocol status codes, never received payloads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The complete frame or structure supplied by the caller is incomplete.
    Truncated,
    /// A configuration value, protocol field or state transition is invalid.
    Invalid(&'static str),
    /// A requested or received capability is unsupported or was not negotiated.
    Unsupported(&'static str),
    /// An operation would exceed a configured or protocol resource bound.
    Limit(&'static str),
    /// A channel's outbound queue is full; the session must be discarded.
    Backpressure,
    /// The server rejected security negotiation with an RDP_NEG_FAILURE code.
    NegotiationFailure(u32),
    /// The server supplied a TS_SET_ERROR_INFO_PDU disconnection reason.
    Disconnect(u32),
    /// A server supplied a failure status code; its namespace depends on phase.
    Server(u32),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Truncated => f.write_str("truncated RDP message"),
            Self::Invalid(field) => write!(f, "invalid RDP {field}"),
            Self::Unsupported(feature) => write!(f, "unsupported RDP {feature}"),
            Self::Limit(resource) => write!(f, "RDP {resource} exceeds the configured limit"),
            Self::Backpressure => f.write_str("RDP outbound queue is full"),
            Self::NegotiationFailure(code) => write!(f, "RDP negotiation failure 0x{code:08x}"),
            Self::Disconnect(code) => write!(f, "RDP server disconnect 0x{code:08x}"),
            Self::Server(code) => write!(f, "RDP server error 0x{code:08x}"),
        }
    }
}
impl std::error::Error for Error {}

/// Allocation limits are checked before expanding untrusted data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Largest accepted desktop width in pixels; default 3840.
    pub max_width: u16,
    /// Largest accepted desktop height in pixels; default 2160.
    pub max_height: u16,
    /// Maximum received frame and reassembled update size; default 4 MiB.
    pub max_pdu: usize,
    /// Maximum decoded BGRA framebuffer/update size; default 3840 × 2160 × 4.
    pub max_bitmap_bytes: usize,
    /// Maximum reassembled static or dynamic channel message; default 4 MiB.
    pub max_channel_message: usize,
    /// Maximum clipboard text size in UTF-8 bytes; default 1 MiB.
    pub max_clipboard_bytes: usize,
    /// Maximum pointer width and height in pixels; default 384.
    pub max_pointer_size: u16,
    /// Number of pointer cache entries, from 1 through 256; default 64.
    pub max_pointer_cache: usize,
    /// Maximum negotiated static channels, at most 31; default 8.
    pub max_static_channels: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_width: 3840,
            max_height: 2160,
            max_pdu: 4 * 1024 * 1024,
            max_bitmap_bytes: 3840 * 2160 * 4,
            max_channel_message: 4 * 1024 * 1024,
            max_clipboard_bytes: 1024 * 1024,
            max_pointer_size: 384,
            max_pointer_cache: 64,
            max_static_channels: 8,
        }
    }
}

impl Limits {
    /// Compute a checked BGRA byte count for a nonempty desktop within limits.
    ///
    /// Returns [`Error::Limit`] for invalid dimensions, multiplication overflow
    /// or a size exceeding [`Self::max_bitmap_bytes`]. No allocation is made.
    pub fn frame_bytes(&self, width: u16, height: u16) -> Result<usize> {
        if width == 0 || height == 0 || width > self.max_width || height > self.max_height {
            return Err(Error::Limit("desktop dimensions"));
        }
        usize::from(width)
            .checked_mul(usize::from(height))
            .and_then(|n| n.checked_mul(4))
            .filter(|n| *n <= self.max_bitmap_bytes)
            .ok_or(Error::Limit("framebuffer"))
    }
}

/// Preferred desktop color depth requested during connection negotiation.
///
/// The server may select another supported depth. Read
/// [`ConnectionInfo::color_depth`] to inspect the negotiated result.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u16)]
pub enum ColorDepth {
    /// Indexed palette color.
    Bpp8 = 8,
    /// RGB555 color.
    Bpp15 = 15,
    /// RGB565 color, using 16 bits per pixel.
    Bpp16 = 16,
    /// RGB888 color, using 24 bits per pixel.
    Bpp24 = 24,
    /// Full RGB color, using 32 bits per pixel.
    #[default]
    Bpp32 = 32,
}

impl ColorDepth {
    /// Number of bits per pixel requested by this preference.
    pub const fn bits_per_pixel(self) -> u16 {
        self as u16
    }
}

const MAX_EXTERNAL_CHANNELS: usize = 96;

/// Protocol preferences. Passwords and TLS policy belong to the transport caller.
#[derive(Clone, Debug)]
pub struct ClientConfig {
    /// Username already authenticated by CredSSP; up to 255 UTF-16 code units.
    pub username: String,
    /// Optional Windows domain, represented by an empty string when absent.
    pub domain: String,
    /// Nonempty client computer name, up to 15 UTF-16 code units.
    pub client_name: String,
    /// Desktop preferences used in GCC, Client Info and Confirm Active.
    pub desktop: DesktopOptions,
    /// Windows ANSI code page of the license server, if known. Applies only to new CAL requests.
    #[cfg(feature = "licensing")]
    pub license_code_page: Option<u16>,
    /// Local time zone for servers that redirect it. None preserves anonymous UTC.
    pub time_zone: Option<ClientTimeZone>,
    /// Launch a published application. Enable the graphics pipeline for Enhanced RemoteApp.
    pub remote_app: Option<remote_app::RemoteApp>,
    /// Requested initial desktop width in pixels; default 1280.
    pub width: u16,
    /// Requested initial desktop height in pixels; default 720.
    pub height: u16,
    /// Preferred session color depth; default 32 bits per pixel.
    pub color_depth: ColorDepth,
    /// Requested single-monitor desktop scaling percentage, between 100 and 500.
    /// Explicit [`Monitor::scale`] values take precedence for monitor layouts.
    /// Servers may ignore this preference; it is retained during [`Session::resize`].
    pub desktop_scale: u32,
    /// Request text, image and rich-text clipboard redirection; default true.
    pub clipboard: bool,
    /// Enable file clipboard transfers in both directions; requires `clipboard`. Default false.
    pub clipboard_files: bool,
    /// Playback destination. The default is off.
    /// PCM and G.711 are always supported; `audio-codecs` adds AAC and ADPCM.
    /// Decoded samples exposed to the caller are always 16-bit PCM.
    pub audio_output: AudioOutput,
    /// Initial multi-monitor topology; empty uses the width/height single monitor.
    pub monitors: Vec<Monitor>,
    /// Permit microphone capture requests; default false.
    pub audio_input: bool,
    /// Local touch digitizer contact capacity. Zero disables the MS-RDPEI listener.
    pub touch_max_contacts: u8,
    /// Offer pen redirection. RDPEI 2.0 accepts one pen and 3.0 can negotiate multiple pens.
    pub pen_input: bool,
    /// Advertise auto-reconnect and return session-bound cookies to the caller.
    #[cfg(feature = "auto-reconnect")]
    pub auto_reconnect: bool,
    /// Explicitly shared device names. The caller supplies all filesystem access.
    pub shared_drives: Vec<String>,
    /// Optional RDPDR devices with host-provided I/O.
    #[cfg(feature = "enterprise")]
    pub peripherals: Vec<Peripheral>,
    /// Negotiate session-local drive changes even if there are no initial drives.
    pub live_drives: bool,
    /// Extra reliable DVC listeners owned by the caller. Server-created instances
    /// are delivered separately through [Event::DynamicChannel].
    pub dynamic_channels: Vec<String>,
    /// Additional static virtual channels requested at connection establishment.
    pub static_channels: Vec<StaticChannelName>,
    /// Request the Display Control channel; default true.
    pub dynamic_resolution: bool,
    /// Enable the RDP Graphics Pipeline and its video codecs. Requires the
    /// `graphics` feature and presentation-driven acknowledgements.
    /// Disabled by default.
    pub graphics_pipeline: bool,
    /// Send optional frame timing diagnostics to servers negotiating RDPGFX 10 or later.
    pub graphics_qoe: bool,
    /// Optional platform H.264 decoder for negotiated AVC420 and AVC444 updates.
    #[cfg(feature = "graphics")]
    pub avc_decoder: Option<Avc420Factory>,
    /// Offer additional reliable and lossy transports. Disabled by default.
    pub multitransport: bool,
    /// Maximum server-to-client bulk compression package. Also enables
    /// opportunistic outbound RDP8-Lite on reliable v3 dynamic channels.
    /// Disabled by default.
    pub bulk_compression: Option<BulkCompression>,
    /// Allow lossy legacy bitmaps and AVC video; default false. The graphics
    /// pipeline still supports its baseline codecs, including RemoteFX.
    pub allow_lossy_bitmaps: bool,
    /// Opt into presentation-driven frame acknowledgements. Disabled by default.
    ///
    /// The value is a nonzero in-flight frame hint, at most 64. Enable this only
    /// when the caller retains frame tokens and calls [`Session::acknowledge_frame`]
    /// after consuming frames, including when displays are hidden or discarded.
    /// Legacy surface updates also require server acknowledgement and frame-marker
    /// capabilities. The graphics pipeline negotiates its acknowledgements
    /// independently; [`GraphicsFrame::acknowledgement`] identifies frames to confirm.
    pub frame_acknowledgements: Option<std::num::NonZeroU32>,
    /// Bounds applied before accepting or expanding peer-controlled data.
    pub limits: Limits,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            username: String::new(),
            domain: String::new(),
            client_name: "RustRDP".into(),
            desktop: DesktopOptions::default(),
            #[cfg(feature = "licensing")]
            license_code_page: None,
            time_zone: None,
            remote_app: None,
            width: 1280,
            height: 720,
            color_depth: ColorDepth::default(),
            desktop_scale: 100,
            clipboard: true,
            clipboard_files: false,
            audio_output: AudioOutput::Off,
            dynamic_resolution: true,
            graphics_pipeline: false,
            graphics_qoe: false,
            #[cfg(feature = "graphics")]
            avc_decoder: None,
            multitransport: false,
            monitors: Vec::new(),
            audio_input: false,
            touch_max_contacts: 0,
            pen_input: false,
            #[cfg(feature = "auto-reconnect")]
            auto_reconnect: false,
            shared_drives: Vec::new(),
            #[cfg(feature = "enterprise")]
            peripherals: Vec::new(),
            live_drives: false,
            dynamic_channels: Vec::new(),
            static_channels: Vec::new(),
            bulk_compression: None,
            allow_lossy_bitmaps: false,
            frame_acknowledgements: None,
            limits: Limits::default(),
        }
    }
}

impl ClientConfig {
    fn auto_reconnect_enabled(&self) -> bool {
        #[cfg(feature = "auto-reconnect")]
        {
            self.auto_reconnect
        }
        #[cfg(not(feature = "auto-reconnect"))]
        {
            false
        }
    }

    pub(crate) fn primary_scale(&self) -> u32 {
        self.monitors
            .iter()
            .find(|monitor| monitor.primary)
            .map_or(self.desktop_scale, |monitor| monitor.scale)
    }

    /// Validate names, initial desktop allocation and related resource bounds.
    ///
    /// Names cannot contain control characters. This performs no I/O and does
    /// not validate server identity, credentials or transport policy.
    /// [`Connector::new`] always performs this validation as well.
    pub fn validate(&self) -> Result<()> {
        self.limits.frame_bytes(self.width, self.height)?;
        self.desktop.validate(self.remote_app.is_some())?;
        if self.static_channels.len() > self.limits.max_static_channels
            || self.static_channels.len() > 31
            || self.static_channels.iter().enumerate().any(|(i, name)| {
                self.static_channels[..i]
                    .iter()
                    .any(|other| name.as_str().eq_ignore_ascii_case(other.as_str()))
            })
        {
            return Err(Error::Invalid("static channel listeners"));
        }
        if self.dynamic_channels.len() > MAX_EXTERNAL_CHANNELS
            || self.dynamic_channels.iter().any(|name| {
                name.is_empty()
                    || name.len() > 255
                    || !name.is_ascii()
                    || name.bytes().any(|b| b.is_ascii_control())
            })
        {
            return Err(Error::Invalid("dynamic channel listener"));
        }
        if let Some(app) = &self.remote_app {
            app.validate()?;
            if self.dynamic_resolution || !self.monitors.is_empty() {
                return Err(Error::Unsupported(
                    "RemoteApp requires a fixed single desktop",
                ));
            }
        }
        if self.graphics_pipeline {
            if !cfg!(feature = "graphics") {
                return Err(Error::Unsupported("graphics feature is disabled"));
            }
            if self.frame_acknowledgements.is_none() {
                return Err(Error::Invalid(
                    "graphics pipeline requires frame acknowledgements",
                ));
            }
        }
        if self
            .frame_acknowledgements
            .is_some_and(|window| window.get() > 64)
        {
            return Err(Error::Invalid("frame acknowledgement window"));
        }
        if !(100..=500).contains(&self.desktop_scale) {
            return Err(Error::Invalid("desktop scale"));
        }
        if !self.monitors.is_empty()
            && monitor::validate(&self.monitors, self.limits)? != (self.width, self.height)
        {
            return Err(Error::Invalid("initial monitor desktop dimensions"));
        }
        #[cfg(feature = "licensing")]
        if self
            .license_code_page
            .is_some_and(|page| !connection::licensing::supports_code_page(page))
        {
            return Err(Error::Invalid("licensing code page"));
        }
        #[cfg(feature = "enterprise")]
        if self.peripherals.len() > 64
            || self
                .peripherals
                .iter()
                .filter(|p| p.printer_flags() & 2 != 0)
                .count()
                > 1
            || self
                .peripherals
                .iter()
                .map(|p| p.data().len().saturating_add(20))
                .sum::<usize>()
                + 8
                > self.limits.max_channel_message
            || self.peripherals.iter().enumerate().any(|(i, p)| {
                !p.valid()
                    || self.peripherals[..i]
                        .iter()
                        .any(|other| other.id() == p.id())
            })
        {
            return Err(Error::Invalid("peripheral announcement"));
        }
        if self.shared_drives.len() > drive::MAX_DRIVES
            || self.shared_drives.iter().enumerate().any(|(i, name)| {
                !drive::valid_name(name)
                    || self.shared_drives[..i]
                        .iter()
                        .any(|previous| previous.eq_ignore_ascii_case(name))
            })
        {
            return Err(Error::Invalid("shared drive names"));
        }
        for (value, limit, name) in [
            (&self.username, 255, "username"),
            (&self.domain, 255, "domain"),
            (&self.client_name, 15, "client name"),
        ] {
            if value.encode_utf16().count() > limit || value.chars().any(char::is_control) {
                return Err(Error::Invalid(name));
            }
        }
        if self.client_name.is_empty()
            || self.limits.max_pdu < 7
            || self.limits.max_pointer_cache == 0
            || self.limits.max_pointer_cache > 256
            || self.limits.max_static_channels > 31
            || self.limits.max_channel_message < 1600
            || self.limits.max_clipboard_bytes > self.limits.max_channel_message / 2 - 8
        {
            return Err(Error::Invalid("client limits"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Channel {
    pub id: u16,
    pub name: String,
}

/// Negotiated desktop properties, available through [`Session::info`].
///
/// The session owns this state and updates it during server reactivation.
/// Protocol identifiers and channel bookkeeping are intentionally internal.
#[derive(Clone, Debug)]
pub struct ConnectionInfo {
    pub(crate) user_id: u16,
    pub(crate) server_id: u16,
    pub(crate) io_channel_id: u16,
    pub(crate) share_id: u32,
    pub(crate) width: u16,
    pub(crate) height: u16,
    pub(crate) color_depth: u16,
    pub(crate) channels: Vec<Channel>,
    pub(crate) fastpath_input: bool,
    pub(crate) unicode_input: bool,
    pub(crate) relative_mouse: bool,
    pub(crate) mouse_extended: bool,
    pub(crate) horizontal_wheel: bool,
    pub(crate) vc_chunk_size: usize,
    pub(crate) surface_commands: u32,
    pub(crate) nscodec: bool,
    pub(crate) frame_acknowledgements: bool,
    pub(crate) suppress_output_supported: bool,
    pub(crate) refresh_rect_supported: bool,
    pub(crate) rail_support: u32,
    pub(crate) reconnecting: bool,
    pub(crate) message_channel_id: Option<u16>,
    pub(crate) multitransport_flags: u32,
}

impl ConnectionInfo {
    pub(crate) fn uses_freerdp_framing(&self) -> bool {
        // MS-RDPBCGR 3.3.1.5 fixes the server channel at 1002. FreeRDP's
        // server instead uses the attached user's ID as its MCS source.
        self.server_id != 1002 && self.server_id == self.user_id
    }

    /// Whether the server accepts explicit requests to repaint screen regions.
    pub fn refresh_rect_supported(&self) -> bool {
        self.refresh_rect_supported
    }

    /// Current remote desktop width in pixels.
    pub fn width(&self) -> u16 {
        self.width
    }

    /// Current remote desktop height in pixels.
    pub fn height(&self) -> u16 {
        self.height
    }

    /// Server-negotiated desktop depth in bits per pixel.
    ///
    /// This may differ from [`ClientConfig::color_depth`] and is updated during
    /// reactivation. The exposed framebuffer is always packed BGRA8.
    pub fn color_depth(&self) -> u16 {
        self.color_depth
    }

    /// Whether the peer accepts fast-path input instead of slow-path input.
    pub fn fastpath_input(&self) -> bool {
        self.fastpath_input
    }

    /// Whether [`Input::Unicode`] text can be submitted.
    pub fn unicode_input(&self) -> bool {
        self.unicode_input
    }

    /// The active desktop negotiated MS-RDPBCGR relative mouse input.
    pub fn relative_mouse(&self) -> bool {
        self.relative_mouse
    }

    /// Whether the peer accepts the back and forward mouse buttons.
    pub fn mouse_extended(&self) -> bool {
        self.mouse_extended
    }

    /// Whether the peer accepts horizontal wheel input.
    pub fn horizontal_wheel(&self) -> bool {
        self.horizontal_wheel
    }

    /// Whether surface bitmap updates were negotiated, in addition to legacy updates.
    pub fn surface_updates(&self) -> bool {
        self.surface_commands & 0x42 != 0
    }

    /// Whether NSCodec was negotiated. The server can still use other bitmap formats.
    pub fn nscodec(&self) -> bool {
        self.nscodec
    }

    /// Whether legacy surface-update frame acknowledgements were negotiated.
    ///
    /// The graphics pipeline negotiates acknowledgements independently. Check
    /// [`GraphicsFrame::acknowledgement`] for each frame's presentation receipt.
    pub fn frame_acknowledgements(&self) -> bool {
        self.frame_acknowledgements
    }
}
