//! Native RDP transport, independent of GPUI. All queues and frame sizes are bounded.
//! Frames replace the previous value; an idle session waits on network/input readiness.
use crate::i18n::messages as i18n_key;

#[cfg(target_os = "linux")]
mod audio;
#[cfg(windows)]
#[path = "audio/windows.rs"]
mod audio;
#[cfg(not(any(target_os = "linux", windows)))]
#[path = "unsupported/audio.rs"]
mod audio;
#[cfg(feature = "rdp-enterprise")]
mod card;
mod clipboard_image;
mod commands;
mod connection_error;
#[cfg(any(target_os = "linux", windows))]
mod downloads;
#[cfg(not(any(target_os = "linux", windows)))]
#[path = "unsupported/downloads.rs"]
mod downloads;
mod file_transfer;
#[cfg(any(target_os = "linux", windows))]
mod files;
#[cfg(not(any(target_os = "linux", windows)))]
#[path = "unsupported/files.rs"]
mod files;
mod frames;
pub use frames::{TileBase, TilePixels};
#[cfg(feature = "rdp-enterprise")]
mod gateway;
mod handoff;
mod input_worker;
#[cfg(feature = "rdp-enterprise")]
mod kdc;
mod keepalive;
pub mod monitors;
mod peripherals;
mod protocol;
#[cfg(any(target_os = "linux", windows))]
mod shared_drives;
#[cfg(not(any(target_os = "linux", windows)))]
#[path = "unsupported/shared_drives.rs"]
mod shared_drives;
mod time_zone;
mod tls;
mod transport;
#[cfg(any(windows, target_os = "linux", test))]
mod video;

#[cfg(feature = "rdp-enterprise")]
pub use card::smart_card_certificates;
pub use clipboard_image::{
    MAX_CLIPBOARD_IMAGE_PIXELS, clipboard_content_from_image, clipboard_dib_from_rgba,
};
pub use connection_error::{ConnectionFailure, ConnectionStage};
pub use peripherals::cameras;
#[cfg(feature = "rdp-enterprise")]
pub use peripherals::{portable_devices, printers};

use crate::config::{RdpConfig, Secret};
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

pub const MAX_FRAME_PIXELS: usize = RdpConfig::MAX_DESKTOP_PIXELS;
// Leave room for the renderer's one-pixel sampling border in a 512px atlas slot.
pub const RDP_TILE_SIZE: u16 = 510;
pub const MAX_CLIPBOARD_BYTES: usize = 1024 * 1024;
pub const MAX_CLIPBOARD_CONTENT_BYTES: usize = 64 * 1024 * 1024;
const MAX_TEXT_BYTES: usize = 4096;
const COMMAND_CAPACITY: usize = 64;
const COMMAND_BYTE_LIMIT: usize = MAX_CLIPBOARD_CONTENT_BYTES + 2 * MAX_CLIPBOARD_BYTES;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RdpError {
    #[error("{0}")]
    Vpn(String),
    #[error("{message}")]
    Ssh {
        kind: crate::network::FailureKind,
        message: String,
    },
    #[error("{}", crate::i18n::tr(i18n_key::RDP_INVALID_RDP_CONNECTION_SETTINGS))]
    InvalidConfig,
    #[error("{}", crate::i18n::tr(i18n_key::RDP_ENTERPRISE_REQUIRED))]
    EnterpriseRequired,
    #[error("{}", crate::i18n::tr(i18n_key::RDP_LOCAL_MONITORS_INVALID))]
    MonitorSelection,
    #[error("{}", crate::trf!(
        i18n_key::RDP_REMOTE_APP_LAUNCH_FAILED,
        result = result,
        status = format!("0x{status:08x}")
    ))]
    RemoteAppLaunch { result: u16, status: u32 },
    #[error("{}", crate::i18n::tr(i18n_key::RDP_LICENSE_STORE))]
    LicenseStore,
    #[error("{}", crate::i18n::tr(i18n_key::RDP_LICENSE_WRITE))]
    LicenseWrite,
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::RDP_COULD_NOT_CONNECT_TO_THE_RDP_SERVER)
    )]
    Connection,
    #[error("{message}: {stage} ({failure})", message = crate::i18n::tr(i18n_key::RDP_CONNECTION_FAILED))]
    Network {
        stage: ConnectionStage,
        failure: ConnectionFailure,
    },
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::RDP_RDP_TLS_VERIFICATION_OR_HANDSHAKE_FAILED)
    )]
    Tls,
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::RDP_THE_RDP_CERTIFICATE_WAS_REJECTED_CREDENTIALS_WERE_NOT_SENT)
    )]
    CertificateRejected,
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::RDP_RDP_REQUIRES_NETWORK_LEVEL_AUTHENTICATION_NLA)
    )]
    NlaRequired,
    #[error("{}", crate::i18n::tr(i18n_key::RDP_RDP_AUTHENTICATION_FAILED))]
    Authentication,
    #[error("{}", crate::i18n::tr(i18n_key::RDP_KDC_FAILED))]
    Kdc,
    #[error("{}", crate::i18n::tr(i18n_key::RDP_CARD_UNAVAILABLE))]
    CardUnavailable,
    #[error("{}", crate::i18n::tr(i18n_key::RDP_GATEWAY_PASSWORD_REQUIRED))]
    GatewayPassword,
    #[error("{message}: {0}", message = crate::i18n::tr(i18n_key::RDP_CREDSSP_NEGOTIATION_REJECTED))]
    CredSspNegotiation(sspi::credssp::NStatusCode),
    #[error("{message}: {0}", message = connection_error::credssp_message(*.0))]
    CredSspStatus(sspi::credssp::NStatusCode),
    #[error("{message}: {0:?}", message = crate::i18n::tr(i18n_key::RDP_CREDSSP_CLIENT_ERROR))]
    CredSspClient(sspi::ErrorKind),
    #[error("{message} (0x00000005)", message = crate::i18n::tr(i18n_key::RDP_AUTHORIZATION_DENIED))]
    AuthorizationDenied,
    #[error("{message}: {0}", message = crate::i18n::tr(i18n_key::RDP_RDP_RETURNED_AN_INVALID_OR_UNSUPPORTED_PROTOCOL_MESSAGE))]
    Protocol(&'static str),
    #[error("{message}: {0}", message = crate::i18n::tr(i18n_key::RDP_THIS_RDP_CAPABILITY_IS_NOT_SUPPORTED_YET))]
    Unsupported(&'static str),
    #[error("{message} (0x{0:08x})", message = crate::i18n::tr(i18n_key::RDP_THE_RDP_SERVER_RETURNED_AN_ERROR))]
    Server(u32),
    #[error("{message} (0x{code:08x})", message = connection_error::negotiation_message(*code))]
    ServerNegotiation { code: u32 },
    #[error("{message} (0x{code:08x})", message = connection_error::disconnect_message(*code))]
    ServerDisconnect { code: u32 },
    #[error("{message}: {0}", message = crate::i18n::tr(i18n_key::RDP_RDP_EXCEEDED_THE_FRAME_MESSAGE_OR_CLIPBOARD_SIZE_LIMIT))]
    Limit(&'static str),
    #[error("{}", crate::i18n::tr(i18n_key::RDP_THE_RDP_OPERATION_TIMED_OUT))]
    Timeout,
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::RDP_THE_REMOTE_CLIPBOARD_IS_NOT_READY_TRY_PASTING_AGAIN)
    )]
    ClipboardUnavailable,
    #[error(
        "{}",
        crate::i18n::tr(
            i18n_key::RDP_SELECT_UP_TO_256_REGULAR_FILES_WITH_DISTINCT_WINDOWS_COMPATIBLE
        )
    )]
    FileSelection,
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::RDP_A_SOURCE_FILE_CHANGED_DURING_TRANSFER_COPY_AND_PASTE_AGAIN)
    )]
    FileChanged,
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::RDP_COULD_NOT_READ_A_FILE_FOR_THE_REMOTE_DESKTOP)
    )]
    FileUnavailable,
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::RDP_COULD_NOT_RECEIVE_FILES_FROM_THE_REMOTE_DESKTOP)
    )]
    FileDownload,
    #[error("{}", crate::trf!(i18n_key::RDP_FILE_RANGE_UNAVAILABLE, offset = .offset.to_string()))]
    FileRangeRejected { offset: u64 },
    #[error("{}", crate::trf!(i18n_key::RDP_FILE_RANGE_TIMEOUT, offset = .offset.to_string()))]
    FileRangeTimeout { offset: u64 },
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::RDP_NOT_ENOUGH_LOCAL_DISK_SPACE_TO_RECEIVE_THE_REMOTE_FILES)
    )]
    FileSpace,
    #[error("{}", crate::i18n::tr(i18n_key::COMMON_FILE_TRANSFER_CANCELLED))]
    FileCancelled,
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::RDP_REMOTE_AUDIO_COULD_NOT_BE_PLAYED_ON_THIS_COMPUTER)
    )]
    AudioUnavailable,
    #[error("{} · {}", crate::i18n::tr(i18n_key::RDP_DEVICE_UNAVAILABLE),crate::i18n::tr(.0))]
    DeviceUnavailable(&'static str),
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::RDP_THE_LOCAL_MICROPHONE_COULD_NOT_BE_OPENED_FOR_THIS_REMOTE)
    )]
    MicrophoneUnavailable,
    #[error("{}", crate::i18n::tr(i18n_key::RDP_RDP_IS_DISCONNECTED))]
    Disconnected,
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::RDP_THE_RDP_MESSAGE_QUEUE_IS_FULL_RECONNECT_TO_CONTINUE)
    )]
    Busy,
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::RDP_RDP_INPUT_IS_TEMPORARILY_BUSY_PLEASE_RETRY)
    )]
    InputBusy,
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::RDP_THE_RDP_BACKGROUND_RUNTIME_COULD_NOT_START)
    )]
    Runtime,
}
pub type Result<T> = std::result::Result<T, RdpError>;

/// Check availability at the point of use. Both builds share the same on-disk profiles.
pub fn check_support(config: &RdpConfig) -> Result<()> {
    if !cfg!(feature = "rdp-enterprise") && config.requires_enterprise() {
        return Err(RdpError::EnterpriseRequired);
    }
    Ok(())
}

impl RdpError {
    pub fn diagnostic_code(&self) -> &'static str {
        match self {
            Self::Ssh { .. } => "rdp-error-ssh",
            Self::Vpn(_) => "rdp-error-vpn",
            Self::MonitorSelection => "rdp-error-monitor-selection",
            Self::RemoteAppLaunch { .. } => "rdp-error-remote-app-launch",
            Self::LicenseStore => "rdp-license-store",
            Self::LicenseWrite => "rdp-license-write",
            Self::InvalidConfig => "rdp-error-invalid-config",
            Self::EnterpriseRequired => "rdp-enterprise-required",
            Self::Connection => "rdp-error-connection",
            Self::Network { failure, .. } => failure.code(),
            Self::Tls => "rdp-error-tls",
            Self::CertificateRejected => "rdp-error-certificate-rejected",
            Self::NlaRequired => "rdp-error-nla-required",
            Self::Authentication => "rdp-error-authentication",
            Self::Kdc => "rdp-error-kdc",
            Self::CardUnavailable => "rdp-error-smart-card",
            Self::GatewayPassword => "rdp-error-gateway-password",
            Self::CredSspNegotiation(_) => "rdp-error-credssp-negotiation",
            Self::CredSspStatus(_) => "rdp-error-credssp-status",
            Self::CredSspClient(_) => "rdp-error-credssp-client",
            Self::AuthorizationDenied => "rdp-error-authorization-denied",
            Self::Protocol(_) => "rdp-error-protocol",
            Self::Unsupported(_) => "rdp-error-unsupported",
            Self::Server(_) => "rdp-error-server",
            Self::ServerNegotiation { .. } => "rdp-error-server-negotiation",
            Self::ServerDisconnect { .. } => "rdp-error-server-disconnect",
            Self::Limit(_) => "rdp-error-limit",
            Self::Timeout => "rdp-error-timeout",
            Self::ClipboardUnavailable => "rdp-error-clipboard-unavailable",
            Self::FileSelection => "rdp-files-selection",
            Self::FileChanged => "rdp-files-changed",
            Self::FileUnavailable => "rdp-files-unavailable",
            Self::FileDownload => "rdp-files-download",
            Self::FileRangeRejected { .. } => "rdp-files-range-unavailable",
            Self::FileRangeTimeout { .. } => "rdp-files-range-timeout",
            Self::FileSpace => "rdp-files-disk-space",
            Self::FileCancelled => "rdp-files-cancelled",
            Self::AudioUnavailable => "rdp-audio-unavailable",
            Self::DeviceUnavailable(_) => "rdp-device-unavailable",
            Self::MicrophoneUnavailable => "rdp-microphone-unavailable",
            Self::Disconnected => "rdp-error-disconnected",
            Self::Busy => "rdp-error-busy",
            Self::InputBusy => "rdp-input-busy",
            Self::Runtime => "rdp-error-runtime",
        }
    }

    pub fn diagnostic_context(&self) -> Option<&'static str> {
        match self {
            Self::ServerNegotiation { .. } => Some("rdp-neg-failure"),
            Self::ServerDisconnect { .. } => Some("set-error-info"),
            Self::CredSspNegotiation(status) | Self::CredSspStatus(status) => status.name(),
            Self::AuthorizationDenied => Some("early-user-authorization"),
            Self::Network { stage, .. } => Some(stage.code()),
            Self::Protocol(context) | Self::Unsupported(context) | Self::Limit(context) => {
                Some(context)
            }
            _ => None,
        }
    }

    pub fn server_code(&self) -> Option<u32> {
        match self {
            Self::RemoteAppLaunch { status: code, .. }
            | Self::Server(code)
            | Self::ServerNegotiation { code }
            | Self::ServerDisconnect { code } => Some(*code),
            Self::CredSspNegotiation(status) | Self::CredSspStatus(status) => Some(status.0),
            Self::AuthorizationDenied => {
                Some(sspi::credssp::EarlyUserAuthResult::AccessDenied as u32)
            }
            _ => None,
        }
    }
}

impl From<rustrdp::Error> for RdpError {
    fn from(error: rustrdp::Error) -> Self {
        match error {
            rustrdp::Error::Limit(context) => Self::Limit(context),
            rustrdp::Error::Backpressure => Self::Busy,
            rustrdp::Error::Unsupported(feature) => Self::Unsupported(feature),
            rustrdp::Error::Server(code) => Self::Server(code),
            rustrdp::Error::NegotiationFailure(code) => Self::ServerNegotiation { code },
            rustrdp::Error::Disconnect(code) => Self::ServerDisconnect { code },
            rustrdp::Error::Invalid(context) => Self::Protocol(context),
            rustrdp::Error::Truncated => Self::Protocol("truncated protocol message"),
        }
    }
}

/// A complete desktop snapshot. Unchanged tiles are shared with earlier frames,
/// so skipping a published frame never loses an intervening update.
pub struct RdpFrame {
    /// Window state at capture time, to prevent mixing new geometry with older pixels.
    pub remote_windows: Vec<rustrdp::remote_app::RemoteWindow>,
    /// Assigned when the snapshot is published, independently of server frame IDs.
    pub sequence: u64,
    pub published_at: std::time::Instant,
    pub acknowledgement: Option<rustrdp::FrameToken>,
    pub width: u16,
    pub height: u16,
    /// Negotiated desktop color depth; tile pixels always use packed BGRA8.
    pub bits_per_pixel: u16,
    pub tiles: Vec<Arc<RdpTile>>,
    /// Hide the platform arrow. Full desktops use RdpHandle::pointer for the
    /// separate cursor; RemoteApp snapshots retain composed pointer pixels.
    pub hide_local_pointer: bool,
}

impl RdpFrame {
    /// Releases an offscreen publication without consuming its pixels. The
    /// next paint can still sample it, and later frames wake the renderer.
    pub fn defer_if(
        frames: &watch::Receiver<Option<Arc<Self>>>,
        renderer: &RdpSender,
        defer: impl FnOnce(&Self) -> bool,
    ) -> bool {
        let sample = {
            let latest = frames.borrow();
            let Some(frame) = latest.as_ref() else {
                return false;
            };
            if !latest.has_changed()
                || frame
                    .acknowledgement
                    .as_ref()
                    .is_some_and(|token| token.requires_presentation())
            {
                return false;
            }
            Arc::clone(frame)
        };
        // Compare tiles without blocking publication of a newer snapshot.
        if !defer(&sample) {
            return false;
        }
        // In-place replacements reuse both the sequence and watch version.
        // Keep the read lock only through the identity check and slot release.
        let current = frames.borrow();
        if !current
            .as_ref()
            .is_some_and(|frame| Arc::ptr_eq(frame, &sample))
        {
            return false;
        }
        sample.release_slot(renderer);
        true
    }

    /// Samples the newest frame for a draw. A visible desktop renderer claims
    /// its slot while holding the watch read lock so later frames cannot replace it.
    pub fn take_latest(
        frames: &mut watch::Receiver<Option<Arc<Self>>>,
        renderer: Option<&RdpSender>,
    ) -> Option<Arc<Self>> {
        let latest = frames.borrow_and_update();
        if !latest.has_changed() {
            return None;
        }
        Some(Self::claim(latest.as_ref()?, renderer))
    }

    /// Claims the current publication for a renderer, including the initial
    /// snapshot or a revision for which the renderer already awaited `changed`.
    pub fn current_for_presentation(
        frames: &mut watch::Receiver<Option<Arc<Self>>>,
        renderer: &RdpSender,
    ) -> Option<Arc<Self>> {
        Some(Self::claim(
            frames.borrow_and_update().as_ref()?,
            Some(renderer),
        ))
    }

    fn claim(frame: &Arc<Self>, renderer: Option<&RdpSender>) -> Arc<Self> {
        if let Some(renderer) = renderer {
            frame.release_slot(renderer);
        }
        frame.clone()
    }

    fn release_slot(&self, renderer: &RdpSender) {
        let mut presentation = renderer
            .control
            .presentation
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if presentation.unclaimed == Some(self.sequence) {
            presentation.unclaimed = None;
        }
    }
}

/// An immutable desktop region containing packed, top-down BGRA8 pixels.
#[derive(Clone)]
pub struct RdpTile {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    pub pixels: TilePixels,
}

/// Aggregated transport and CPU timings. Counts include only the given interval;
/// published frames can include local pointer movement without a server update.
#[derive(Debug, Default)]
pub struct RdpPerformance {
    pub interval: std::time::Duration,
    /// Latest server-reported main-transport average RTT, with its original receipt time.
    pub network_rtt: Option<(std::time::Instant, std::time::Duration)>,
    pub packets: u64,
    pub fastpath_packets: u64,
    pub wire_bytes: u64,
    pub server_graphics_updates: u64,
    pub completed_frames: u64,
    pub surface_updates: bool,
    pub nscodec: bool,
    pub graphics_codec: Option<rustrdp::GraphicsCodec>,
    /// Local START-to-END and bitmap-command timing of complete RDPGFX frames.
    pub gfx_frame_timing: Option<Box<rustrdp::GraphicsFrameTiming>>,
    pub udp_packets: u64,
    pub udp_connections: usize,
    pub frame_acknowledgements: bool,
    pub acknowledged_frames: u64,
    pub process_time: std::time::Duration,
    pub max_process_time: std::time::Duration,
    pub frames: u64,
    /// Completed desktop frames that refreshed an already scheduled draw.
    pub replaced_frames: u64,
    pub snapshot_time: std::time::Duration,
    pub max_snapshot_time: std::time::Duration,
    pub command_latency: RdpLatency,
    pub writer_latency: RdpLatency,
    /// Optional counts of snapshot tiles checked outside the reported damage.
    pub snapshot_audit: Option<(u64, u64, u64)>,
    /// H.264 decode calls and calls that produced no picture.
    pub avc_decode_audit: Option<(u64, u64)>,
}

#[derive(Debug, Default)]
pub struct RdpLatency {
    pub samples: u64,
    pub total: std::time::Duration,
    pub max: std::time::Duration,
}

impl RdpLatency {
    fn record(&mut self, elapsed: std::time::Duration) {
        self.samples += 1;
        self.total += elapsed;
        self.max = self.max.max(elapsed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CertificateDecision {
    Once,
    Save,
    Reject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(feature = "rdp-enterprise")]
pub enum SecurityKeyUse {
    Register,
    Sign,
    List,
    Pin,
}

/// Clipboard ownership outlives individual range reads. An idle offer can
/// serve another paste and does not imply the destination accepted the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RdpFileStage {
    Offered { expects_read: bool },
    Reading,
    Idle,
    Released,
}

pub enum RdpEvent {
    #[cfg(feature = "rdp-enterprise")]
    SecurityKey {
        rp: String,
        action: SecurityKeyUse,
        answer: tokio::sync::oneshot::Sender<Option<Secret>>,
    },
    #[cfg(all(windows, feature = "rdp-enterprise"))]
    LocationAccess(tokio::sync::oneshot::Sender<bool>),
    SharedFolders {
        enabled: bool,
        folders: Vec<(u32, crate::config::RdpSharedFolder)>,
    },
    /// Display Control is available only after the server sends capabilities.
    DisplayControlReady(bool),
    /// The transport finished writing this viewport, prior to any framebuffer change.
    ViewportSent(RdpDesktopLayout),
    /// The negotiated display limits exclude this viewport.
    ViewportLimited(RdpDesktopLayout),
    RefreshReady(bool),
    #[cfg(feature = "rdp-enterprise")]
    Sharing(rustrdp::multiparty::Status),
    /// A layout passed protocol validation. Presentation still waits for its framebuffer.
    MonitorLayoutSubmitted,
    MonitorLayoutRejected,
    ReconnectTicket(Option<RdpReconnectTicket>),
    TouchReady {
        channel: Option<CancellationToken>,
        pen: u8,
    },
    SshHostKey(crate::session::HostKeyChallenge),
    RemoteApp(rustrdp::remote_app::RemoteAppEvent),
    Connecting,
    Connected,
    /// A new input generation is ready after desktop reactivation.
    KeyboardSyncRequired,
    RelativeMouseReady(bool),
    KeyboardIndicators(rustrdp::KeyboardLocks),
    KeyboardIme(rustrdp::KeyboardIme),
    Logon(Option<rustrdp::LogonNotification>),
    ServerMonitorLayout(Vec<[i32; 4]>),
    Disconnected,
    Failed(RdpError),
    Performance(RdpPerformance),
    ClipboardLengthMismatch(rustrdp::ClipboardLengthMismatch),
    /// A local request was rejected; the desktop connection remains usable.
    RequestRejected(RdpError),
    FileTransfer {
        offer_id: u64,
        files: usize,
        bytes_sent: u64,
        stage: RdpFileStage,
    },
    RemoteFilesAvailable {
        revision: u64,
        offer_id: u64,
        files: Arc<[rustrdp::ClipboardFile]>,
        total_bytes: u64,
        reader: RdpRemoteFileReader,
    },
    RemoteFilesProgress {
        offer_id: u64,
        bytes_received: u64,
        total_bytes: u64,
    },
    RemoteFilesReady {
        offer_id: u64,
        directory: Arc<tempfile::TempDir>,
        paths: Vec<std::path::PathBuf>,
    },
    RemoteFilesFailed {
        offer_id: u64,
        error: RdpError,
    },
    RemoteFilesCancelled {
        offer_id: u64,
    },
    CertificateChallenge {
        host: String,
        port: u16,
        fingerprint: String,
        previous_fingerprint: Option<String>,
        reply: oneshot::Sender<CertificateDecision>,
    },
    /// Save only this exact fingerprint in the originating connection profile.
    CertificateAccepted {
        fingerprint: String,
        save: bool,
    },
    Clipboard {
        revision: u64,
        event: RdpClipboardEvent,
    },
}

/// Reads ranges from the specific clipboard selection that supplied this handle.
/// Replacing the selection or closing the connection invalidates all of its readers.
#[derive(Clone, Debug)]
pub struct RdpRemoteFileReader {
    requests: mpsc::Sender<RemoteFileRead>,
}

struct RemoteFileRead {
    index: u32,
    offset: u64,
    length: u32,
    reply: oneshot::Sender<Result<Vec<u8>>>,
}

impl RdpRemoteFileReader {
    /// A closed offer. Reads complete immediately with `FileCancelled`.
    pub fn unavailable() -> Self {
        Self {
            requests: mpsc::channel(1).0,
        }
    }

    /// Fetch at most `length` bytes. Short successful reads can be resumed at
    /// the next byte. The connection worker owns network I/O and timeouts.
    pub async fn read(&self, index: u32, offset: u64, length: u32) -> Result<Vec<u8>> {
        if length == 0 || length > rustrdp::MAX_CLIPBOARD_FILE_CHUNK {
            return Err(RdpError::FileSelection);
        }
        let (reply, response) = oneshot::channel();
        self.requests
            .send(RemoteFileRead {
                index,
                offset,
                length,
                reply,
            })
            .await
            .map_err(|_| RdpError::FileCancelled)?;
        response.await.map_err(|_| RdpError::FileCancelled)?
    }
}

#[derive(Debug)]
pub enum RdpClipboardEvent {
    Offer,
    Text(String),
    Content(rustrdp::ClipboardContent),
    Unavailable,
    Published,
    PasteSent,
    PasteCancelled,
    Rejected(RdpError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RdpPasteShortcut {
    CtrlV,
    CtrlShiftV,
    ShiftInsert,
}

impl RdpPasteShortcut {
    fn input(self) -> rustrdp::Input {
        match self {
            Self::CtrlV => rustrdp::Input::Paste,
            Self::CtrlShiftV => rustrdp::Input::PasteWithShift,
            Self::ShiftInsert => rustrdp::Input::PasteWithShiftInsert,
        }
    }
}

#[derive(Debug)]
pub struct RdpClipboardFiles {
    pub paths: Vec<std::path::PathBuf>,
    /// Image representations supplied by the owner of a single-file selection.
    pub image: Option<Box<rustrdp::ClipboardContent>>,
}

impl From<Vec<std::path::PathBuf>> for RdpClipboardFiles {
    fn from(paths: Vec<std::path::PathBuf>) -> Self {
        Self { paths, image: None }
    }
}

#[derive(Debug)]
pub enum RdpClipboardAction {
    SendText(String),
    SendContent(rustrdp::ClipboardContent),
    PasteContent(rustrdp::ClipboardContent, RdpPasteShortcut),
    /// Publish local text and paste after the server confirms its availability.
    PasteText(String, RdpPasteShortcut),
    SendFiles(RdpClipboardFiles),
    PasteFiles(RdpClipboardFiles, RdpPasteShortcut),
    CancelFiles,
    RequestText,
    Cancel,
}

pub use rustrdp::MouseButton as RdpMouseButton;

/// Single-monitor Display Control request in physical pixels and percent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RdpDesktopLayout {
    pub size: (u16, u16),
    pub desktop_scale: u32,
}

pub enum RdpCommand {
    /// Add a read-only folder for this session only.
    ShareFolder(std::path::PathBuf),
    UnshareFolder(u32),
    /// The readiness token expires when this RDPEI channel is suspended or closed.
    Pen {
        frame: rustrdp::PenFrame,
        channel: CancellationToken,
    },
    Touch {
        frame: rustrdp::TouchFrame,
        channel: CancellationToken,
    },
    RemoteApp(rustrdp::remote_app::RemoteAppCommand),
    ReceiveFiles {
        offer_id: u64,
    },
    CancelReceiveFiles {
        offer_id: u64,
    },
    SetAudioMuted(bool),
    SetMicrophoneEnabled(bool),
    SetLocked(bool),
    PasteRemote(RdpPasteShortcut),
    SynchronizeKeyboard(rustrdp::KeyboardLocks),
    /// Order the first asynchronous host keyboard snapshot before later input.
    AwaitKeyboardSnapshot(oneshot::Receiver<rustrdp::KeyboardLocks>),
    /// Set-1 scan code; extended keys carry the 0xE000 or 0xE100 prefix.
    Key {
        scancode: u16,
        pressed: bool,
    },
    Unicode(String),
    RelativeMouse(rustrdp::RelativeMouse),
    Pointer {
        x: u16,
        y: u16,
    },
    MouseButton {
        button: RdpMouseButton,
        pressed: bool,
        x: u16,
        y: u16,
    },
    /// Windows wheel units (120 per notch), split into signed 9-bit protocol events.
    Wheel {
        horizontal: bool,
        delta: i16,
        x: u16,
        y: u16,
    },
    RefreshDesktop,
    #[cfg(feature = "rdp-enterprise")]
    RequestInteraction(bool),
    Resize {
        width: u16,
        height: u16,
    },
    SetDesktopLayout(RdpDesktopLayout),
    SetMonitorLayout(Vec<rustrdp::Monitor>),
    CancelDesktopLayout,
    Clipboard {
        revision: u64,
        action: RdpClipboardAction,
    },
    /// Release held keys/buttons on blur so they cannot remain down remotely.
    ReleaseAll,
}

impl RdpCommand {
    fn paste_shortcut(&self) -> Option<RdpPasteShortcut> {
        match self {
            Self::PasteRemote(shortcut)
            | Self::Clipboard {
                action:
                    RdpClipboardAction::PasteText(_, shortcut)
                    | RdpClipboardAction::PasteContent(_, shortcut)
                    | RdpClipboardAction::PasteFiles(_, shortcut),
                ..
            } => Some(*shortcut),
            _ => None,
        }
    }

    fn changes_paste_target(&self) -> bool {
        matches!(
            self,
            Self::RemoteApp(_)
                | Self::SetLocked(true)
                | Self::ReleaseAll
                | Self::Resize { .. }
                | Self::SetDesktopLayout(_)
                | Self::SetMonitorLayout(_)
        )
    }

    /// Whether this input can change the intended destination of a pending
    /// clipboard read. Pressing or releasing Ctrl/Shift can be part of the
    /// paste shortcut itself and keeps the destination intact.
    pub fn interrupts_clipboard_read(&self) -> bool {
        if let Self::Key { scancode, pressed } = self {
            return *pressed && !matches!(scancode, 0x1d | 0xe01d | 0x2a | 0x36);
        }
        self.changes_paste_target()
            || matches!(self, Self::Pen { frame,.. } if frame.phase == rustrdp::PenPhase::Down)
            || matches!(self, Self::Touch { frame, .. } if frame.contacts.iter().any(|contact| contact.phase == rustrdp::TouchPhase::Down))
            || matches!(
                self,
                Self::RelativeMouse(
                    rustrdp::RelativeMouse::Button { pressed: true, .. }
                        | rustrdp::RelativeMouse::Wheel { .. }
                ) | Self::MouseButton { pressed: true, .. }
                    | Self::Unicode(_)
                    | Self::Wheel { .. }
            )
    }

    fn invalidates_paste(&self) -> bool {
        self.interrupts_clipboard_read()
            || matches!(self, Self::PasteRemote(_) | Self::Clipboard { .. })
    }
}

struct QueuedCommand {
    command: RdpCommand,
    preceding_moves: std::collections::VecDeque<(u16, u16)>,
    paste: Option<CancellationToken>,
    queued_at: std::time::Instant,
    completion: Option<input_worker::CommandCompletion>,
    synchronize: bool,
}

impl QueuedCommand {
    fn new(command: RdpCommand, paste: Option<CancellationToken>) -> Self {
        Self {
            command,
            preceding_moves: Default::default(),
            paste,
            queued_at: std::time::Instant::now(),
            completion: None,
            synchronize: false,
        }
    }
}

#[derive(Default)]
struct Presentation {
    receipt: Option<rustrdp::FrameToken>,
    desktop_visible: bool,
    unclaimed: Option<u64>,
}

impl Presentation {
    fn reset(&mut self) {
        self.receipt = None;
        self.unclaimed = None;
    }
}

/// Direct pastes are keyboard input in the current focus. Only a paste that
/// still needs a host clipboard publication can be superseded by later typing.
#[derive(Default)]
struct PasteIntents {
    focus: Option<CancellationToken>,
    clipboard_read: Option<CancellationToken>,
    publication: Option<CancellationToken>,
}

impl PasteIntents {
    fn focus(&mut self, stop: &CancellationToken) -> &CancellationToken {
        self.focus.take_if(|focus| focus.is_cancelled());
        self.focus.get_or_insert_with(|| stop.child_token())
    }

    fn watch_input(&mut self, stop: &CancellationToken) -> CancellationToken {
        if let Some(current) = &self.clipboard_read
            && !current.is_cancelled()
        {
            return current.clone();
        }
        let watch = self.focus(stop).child_token();
        self.clipboard_read = Some(watch.clone());
        watch
    }

    fn admit(&mut self, command: RdpCommand, stop: &CancellationToken) -> QueuedCommand {
        if command.changes_paste_target()
            && let Some(focus) = self.focus.take()
        {
            focus.cancel();
        }
        if command.interrupts_clipboard_read()
            && let Some(read) = self.clipboard_read.take()
        {
            read.cancel();
        }
        let mut synchronize = false;
        if command.invalidates_paste()
            && let Some(previous) = self.publication.take()
        {
            previous.cancel();
            synchronize = true;
        }
        let paste = command.paste_shortcut().map(|_| {
            let focus = self.focus(stop);
            if matches!(command, RdpCommand::PasteRemote(_)) {
                focus.clone()
            } else {
                let cancel = focus.child_token();
                self.publication = Some(cancel.clone());
                cancel
            }
        });
        let mut queued = QueuedCommand::new(command, paste);
        queued.synchronize = synchronize;
        queued
    }
}

struct Control {
    stop: CancellationToken,
    presentation: Arc<Mutex<Presentation>>,
    pending_paste: Mutex<PasteIntents>,
    audio_muted: Arc<AtomicBool>,
    microphone_allowed: bool,
    microphone_enabled: Arc<AtomicBool>,
    locked: Arc<AtomicBool>,
    capture_transmission: Arc<Mutex<CancellationToken>>,
}
impl Drop for Control {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

#[derive(Clone, Copy)]
struct DisplayUpdates {
    allowed: bool,
    interval: Option<std::time::Duration>,
}

impl Default for DisplayUpdates {
    fn default() -> Self {
        Self {
            allowed: true,
            interval: None,
        }
    }
}

#[derive(Clone)]
pub struct RdpSender {
    commands: commands::Sender,
    display_updates: watch::Sender<DisplayUpdates>,
    presented: watch::Sender<Option<rustrdp::FrameToken>>,
    control: Arc<Control>,
}
impl RdpSender {
    /// Enables late sampling only for a visible, watch-driven desktop renderer.
    pub fn set_desktop_renderer_visible(&self, visible: bool) {
        let mut presentation = self
            .control
            .presentation
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        presentation.desktop_visible = visible;
        if !visible {
            presentation.unclaimed = None;
        }
    }

    pub fn set_display_updates(&self, allow: bool) {
        self.display_updates
            .send_if_modified(|current| std::mem::replace(&mut current.allowed, allow) != allow);
    }

    /// Change only local presentation pacing, keeping input, ACKs and output
    /// suppression independent of the renderer's refresh rate.
    pub fn set_display_interval(&self, interval: std::time::Duration) {
        use std::time::Duration;

        let interval = Some(interval.clamp(Duration::from_millis(1), Duration::from_secs(1)));
        self.display_updates.send_if_modified(|current| {
            std::mem::replace(&mut current.interval, interval) != interval
        });
    }

    pub fn display_interval(&self) -> Option<std::time::Duration> {
        self.display_updates.borrow().interval
    }

    /// Reports a complete desktop snapshot consumed by the renderer, without
    /// waiting for a monitor refresh or competing with the user input queue.
    /// Later receipts include earlier frames; only the latest feedback is needed.
    pub fn frame_presented(&self, token: rustrdp::FrameToken) {
        let latest = self
            .control
            .presentation
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let belongs_to_desktop = latest
            .receipt
            .as_ref()
            .is_some_and(|latest| token <= *latest);
        if belongs_to_desktop && !self.control.stop.is_cancelled() {
            self.presented.send_if_modified(|current| {
                // A handoff creates a new token namespace. Late callbacks from
                // the previous desktop are rejected by the published-frame check.
                if current.as_ref().is_none_or(|previous| {
                    token
                        .partial_cmp(previous)
                        .is_none_or(|order| order.is_gt())
                }) {
                    *current = Some(token);
                    true
                } else {
                    false
                }
            });
        }
    }

    /// Tracks the destination of a local clipboard operation across native and
    /// view input, including commands admitted while a clipboard read is blocked.
    pub fn watch_paste_input(&self) -> CancellationToken {
        let mut pending = self
            .control
            .pending_paste
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let watch = pending.watch_input(&self.control.stop);
        if self.control.locked.load(Ordering::Acquire) {
            watch.cancel();
        }
        watch
    }

    pub fn try_send(&self, command: RdpCommand) -> Result<()> {
        match &command {
            RdpCommand::SetMicrophoneEnabled(true) if !self.control.microphone_allowed => {
                return Err(RdpError::InvalidConfig);
            }
            RdpCommand::Touch { frame, .. }
                if frame.contacts.is_empty() || frame.contacts.len() > usize::from(u8::MAX) =>
            {
                return Err(RdpError::InvalidConfig);
            }
            RdpCommand::Unicode(text) if text.len() > MAX_TEXT_BYTES => {
                return Err(RdpError::Limit("unicode input text"));
            }
            RdpCommand::Clipboard {
                action: RdpClipboardAction::SendText(text) | RdpClipboardAction::PasteText(text, _),
                ..
            } if text.len() > MAX_CLIPBOARD_BYTES => {
                return Err(RdpError::Limit("clipboard text"));
            }
            RdpCommand::Clipboard {
                action:
                    RdpClipboardAction::SendContent(content)
                    | RdpClipboardAction::PasteContent(content, _),
                ..
            } if content.len() > MAX_CLIPBOARD_CONTENT_BYTES => {
                return Err(RdpError::Limit("clipboard content"));
            }
            RdpCommand::Clipboard {
                action:
                    RdpClipboardAction::SendFiles(files) | RdpClipboardAction::PasteFiles(files, _),
                ..
            } if files.paths.is_empty()
                || files.paths.len() > rustrdp::MAX_CLIPBOARD_FILES
                || files.image.as_ref().is_some_and(|image| {
                    files.paths.len() != 1 || image.len() > MAX_CLIPBOARD_CONTENT_BYTES
                })
                || files
                    .paths
                    .iter()
                    .map(|path| path.as_os_str().len())
                    .sum::<usize>()
                    > MAX_CLIPBOARD_BYTES =>
            {
                return Err(RdpError::FileSelection);
            }
            RdpCommand::Resize { width, height } => check_dimensions(*width, *height)?,
            RdpCommand::SetMonitorLayout(monitors) => {
                rustrdp::monitor::validate(monitors, protocol::desktop_limits())
                    .map_err(|_| RdpError::MonitorSelection)?;
            }
            RdpCommand::SetDesktopLayout(layout) => {
                let (width, height) = layout.size;
                check_dimensions(width, height)?;
                if !width.is_multiple_of(2) || !(100..=500).contains(&layout.desktop_scale) {
                    return Err(RdpError::InvalidConfig);
                }
            }
            RdpCommand::Key { scancode, .. } if !matches!(*scancode >> 8, 0 | 0xe0 | 0xe1) => {
                return Err(RdpError::InvalidConfig);
            }
            _ => {}
        }
        // The audio worker observes this immediately, including during connection
        // activation before the protocol loop starts consuming queued commands.
        if let RdpCommand::SetAudioMuted(muted) = &command {
            self.control.audio_muted.store(*muted, Ordering::Release);
        }
        if let RdpCommand::SetMicrophoneEnabled(enabled) = &command {
            self.control
                .microphone_enabled
                .store(*enabled, Ordering::Release);
        }
        if let RdpCommand::SetLocked(locked) = &command {
            self.control.locked.store(*locked, Ordering::Release);
        }
        if matches!(
            command,
            RdpCommand::SetMicrophoneEnabled(_) | RdpCommand::SetLocked(_)
        ) {
            let mut transmission = self
                .control
                .capture_transmission
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if self.control.locked.load(Ordering::Acquire)
                || !self.control.microphone_enabled.load(Ordering::Acquire)
            {
                transmission.cancel();
            } else if transmission.is_cancelled() {
                *transmission = self.control.stop.child_token();
            }
        }
        // Invalidate before enqueueing: a server ACK may win the worker's
        // select while focus loss or newer input is already in its command queue.
        let mut pending = self
            .control
            .pending_paste
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if self.control.locked.load(Ordering::Acquire) && command.paste_shortcut().is_some() {
            return Err(RdpError::ClipboardUnavailable);
        }
        let queued = pending.admit(command, &self.control.stop);
        self.commands
            .try_send(queued, pending.focus.as_ref())
            .map_err(|error| {
                // The mailbox cancels the focus token before admitting its release barrier.
                *pending = PasteIntents::default();
                match error {
                    commands::SendError::Full => RdpError::InputBusy,
                    commands::SendError::Closed => RdpError::Disconnected,
                }
            })
    }
    pub fn close(&self) {
        self.control.stop.cancel();
    }
}

pub struct RdpHandle {
    pub physical_layout: Option<Arc<monitors::PhysicalLayout>>,
    pub ssh_latency: Option<watch::Receiver<crate::session::SshLatency>>,
    pub events: mpsc::Receiver<RdpEvent>,
    pub frames: watch::Receiver<Option<Arc<RdpFrame>>>,
    /// Cursor updates independent of complete desktop frames; None for RemoteApp.
    pub pointer: watch::Receiver<Option<rustrdp::graphics::PointerState>>,
    sender: RdpSender,
}
impl RdpHandle {
    pub fn sender(&self) -> RdpSender {
        self.sender.clone()
    }
    pub fn try_send(&self, command: RdpCommand) -> Result<()> {
        self.sender.try_send(command)
    }
    pub fn close(&self) {
        self.sender.close();
    }
}

/// Volatile automatic reconnection credential bound to one authenticated session.
#[derive(Clone)]
pub struct RdpReconnectTicket {
    cookie: rustrdp::AutoReconnectCookie,
    broker_session: Option<u32>,
    config: Arc<RdpConfig>,
    fingerprint: String,
}

impl std::fmt::Debug for RdpReconnectTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RdpReconnectTicket([REDACTED])")
    }
}

impl RdpReconnectTicket {
    fn for_peer(
        self,
        config: &RdpConfig,
        fingerprint: &str,
        broker_session: Option<u32>,
    ) -> Option<rustrdp::AutoReconnectCookie> {
        (self.broker_session == broker_session
            && self.fingerprint == fingerprint
            && self.config.same_auth_identity(config)
            && self.config.remote_app == config.remote_app)
            .then_some(self.cookie)
    }
}

/// Per-attempt credentials. Never copied to a connection profile or debug log.
pub struct RdpSecrets {
    pub desktop: Secret,
    pub gateway: Option<Secret>,
}
impl From<Secret> for RdpSecrets {
    fn from(desktop: Secret) -> Self {
        Self {
            desktop,
            gateway: None,
        }
    }
}

pub struct RdpClient;

/// Keep issued licenses in persistent local state, apart from disposable
/// bitmap and clipboard files. Custom configuration roots remain isolated.
#[derive(Clone, Default)]
pub struct RdpDirectories {
    pub cache: Option<std::path::PathBuf>,
    pub state: Option<std::path::PathBuf>,
}

impl From<&crate::config::AppPaths> for RdpDirectories {
    fn from(paths: &crate::config::AppPaths) -> Self {
        Self {
            cache: Some(paths.cache.clone()),
            state: Some(paths.state.clone()),
        }
    }
}

impl From<Option<std::path::PathBuf>> for RdpDirectories {
    fn from(cache: Option<std::path::PathBuf>) -> Self {
        // Legacy entry points override only the disposable cache root.
        Self {
            cache,
            state: crate::config::AppPaths::discover(None)
                .ok()
                .map(|p| p.state),
        }
    }
}

/// Locally available devices and their initial state, scoped to this connection.
#[derive(Clone, Copy, Default)]
pub struct RdpLocalDevices {
    pub keyboard: rustrdp::KeyboardLayout,
    pub audio_muted: bool,
    /// Retain a user's pause across reconnects without changing device negotiation.
    pub microphone_paused: bool,
    pub touch_max_contacts: u8,
    pub pen_input: bool,
}
impl RdpClient {
    pub fn connect(config: RdpConfig, password: Secret) -> Result<RdpHandle> {
        let directories = crate::config::AppPaths::discover(None)
            .as_ref()
            .map(RdpDirectories::from)
            .unwrap_or_default();
        Self::connect_with_recovery(
            config,
            password,
            directories,
            None,
            RdpLocalDevices::default(),
            None,
        )
    }

    /// Use the application's selected cache root. None disables clipboard file staging.
    pub fn connect_with_cache_directory(
        config: RdpConfig,
        password: Secret,
        cache_directory: Option<std::path::PathBuf>,
    ) -> Result<RdpHandle> {
        Self::connect_with_ssh(config, password, cache_directory, None)
    }

    pub fn connect_with_ssh(
        config: RdpConfig,
        password: Secret,
        cache_directory: Option<std::path::PathBuf>,
        ssh: Option<crate::session::SshOptions>,
    ) -> Result<RdpHandle> {
        Self::connect_with_initial_audio_mute(config, password, cache_directory, ssh, false)
    }

    /// Establish playback policy before the worker can receive the first audio block.
    pub fn connect_with_initial_audio_mute(
        config: RdpConfig,
        password: Secret,
        cache_directory: Option<std::path::PathBuf>,
        ssh: Option<crate::session::SshOptions>,
        initially_muted: bool,
    ) -> Result<RdpHandle> {
        Self::connect_with_devices(
            config,
            password,
            cache_directory,
            ssh,
            RdpLocalDevices {
                audio_muted: initially_muted,
                ..Default::default()
            },
        )
    }

    pub fn connect_with_devices(
        config: RdpConfig,
        password: Secret,
        cache_directory: Option<std::path::PathBuf>,
        ssh: Option<crate::session::SshOptions>,
        devices: RdpLocalDevices,
    ) -> Result<RdpHandle> {
        Self::connect_with_recovery(config, password, cache_directory, ssh, devices, None)
    }

    /// A ticket may only be supplied when recovering the same interrupted pane.
    /// CredSSP and the normal certificate validation still run on the new transport.
    pub fn connect_with_recovery(
        config: RdpConfig,
        password: impl Into<RdpSecrets>,
        directories: impl Into<RdpDirectories>,
        ssh: Option<crate::session::SshOptions>,
        devices: RdpLocalDevices,
        reconnect: Option<RdpReconnectTicket>,
    ) -> Result<RdpHandle> {
        Self::connect_with_display_query(
            config,
            password,
            directories,
            ssh,
            devices,
            reconnect,
            monitors::attached,
        )
    }

    /// A UI can supply a snapshot collected off its event thread. The query
    /// is only used for physical displays after the configuration is validated.
    pub fn connect_with_display_query(
        config: RdpConfig,
        password: impl Into<RdpSecrets>,
        directories: impl Into<RdpDirectories>,
        ssh: Option<crate::session::SshOptions>,
        devices: RdpLocalDevices,
        reconnect: Option<RdpReconnectTicket>,
        displays: impl FnOnce() -> Vec<monitors::Display>,
    ) -> Result<RdpHandle> {
        check_support(&config)?;
        let password = password.into();
        let connection =
            crate::network::Prepared::resolve(config, ssh).map_err(|_| RdpError::InvalidConfig)?;
        let (mut config, route) = connection.into_parts();
        config.validate().map_err(|_| RdpError::InvalidConfig)?;
        config.host = crate::config::known_hosts::normalize_host(&config.host)
            .map_err(|_| RdpError::InvalidConfig)?;
        check_dimensions(config.width, config.height)?;
        let physical_layout = monitors::selection(&config)
            .map(|selected| {
                monitors::PhysicalLayout::connected(&displays(), selected).map(Arc::new)
            })
            .transpose()?;
        static RUNTIME: OnceLock<std::result::Result<tokio::runtime::Runtime, std::io::Error>> =
            OnceLock::new();
        let runtime = RUNTIME
            .get_or_init(create_runtime)
            .as_ref()
            .map_err(|_| RdpError::Runtime)?;
        let (commands_tx, commands) = commands::channel(COMMAND_CAPACITY, COMMAND_BYTE_LIMIT);
        let (events_tx, events) = mpsc::channel(16);
        let (frames_tx, frames) = watch::channel(None);
        let (pointer_tx, pointer) = watch::channel(None);
        let (presented_tx, presented) = watch::channel(None);
        let (display_tx, display_updates) = watch::channel(DisplayUpdates::default());
        let (latency_tx, ssh_latency) = (config.remote_app.is_none()
            && matches!(route, crate::network::Route::Ssh(_)))
        .then(|| watch::channel(Default::default()))
        .unzip();
        let stop = CancellationToken::new();
        let audio_muted = Arc::new(AtomicBool::new(devices.audio_muted));
        let microphone_enabled = Arc::new(AtomicBool::new(
            config.audio_input && !devices.microphone_paused,
        ));
        let locked = Arc::new(AtomicBool::new(false));
        let capture_transmission = Arc::new(Mutex::new(stop.child_token()));
        let presentation = Arc::new(Mutex::new(Presentation::default()));
        let sender = RdpSender {
            commands: commands_tx,
            display_updates: display_tx,
            presented: presented_tx,
            control: Arc::new(Control {
                stop: stop.clone(),
                presentation: presentation.clone(),
                pending_paste: Mutex::default(),
                audio_muted: audio_muted.clone(),
                microphone_allowed: config.audio_input,
                microphone_enabled: microphone_enabled.clone(),
                locked: locked.clone(),
                capture_transmission: capture_transmission.clone(),
            }),
        };
        let mut redirection = protocol::RedirectionState {
            stop: stop.clone(),
            reconnect,
            physical_layout: physical_layout.clone(),
            local_devices: devices,
            tunnel: None,
            pointer: pointer_tx,
            display_updates,
            directories: directories.into(),
            presentation,
            audio_muted,
            microphone_enabled,
            locked,
            capture_transmission,
        };
        runtime.spawn(crate::connection_progress::Progress::inherit(async move {
            let _ = events_tx.send(RdpEvent::Connecting).await;
            let result = async {
                use crate::network::Route;
                // Keep SSH alive until RDP has sent its final PDU.
                let ssh_stop = CancellationToken::new();
                let _guard = ssh_stop.clone().drop_guard();
                let gateway = match route {
                    Route::Ssh(ssh) => {
                        let tunnel = while_open(
                            &stop,
                            open_ssh_tunnel(ssh, &events_tx, ssh_stop, latency_tx),
                        )
                        .await?;
                        redirection.tunnel = Some(protocol::Tunnel::Ssh(tunnel.clone()));
                        Some(tunnel)
                    }
                    Route::Vpn(vpn) => {
                        redirection.tunnel = Some(protocol::Tunnel::Vpn(vpn));
                        None
                    }
                    Route::Direct => None,
                };
                let desktop = protocol::run(
                    config,
                    password,
                    commands,
                    &events_tx,
                    frames_tx,
                    presented,
                    redirection,
                );
                match gateway {
                    Some(ssh) => run_over_ssh(ssh, desktop).await,
                    None => desktop.await,
                }
            }
            .await;
            let event = match result {
                _ if stop.is_cancelled() => RdpEvent::Disconnected,
                Ok(()) => RdpEvent::Disconnected,
                Err(error) => RdpEvent::Failed(error),
            };
            let _ = events_tx.send(event).await;
        }));
        Ok(RdpHandle {
            physical_layout,
            ssh_latency,
            events,
            frames,
            pointer,
            sender,
        })
    }
}

/// Verifies TLS and NLA without joining channels or activating a remote desktop.
/// Certificate decisions use the same trust gate as an interactive connection.
pub(crate) async fn probe(
    connection: crate::network::Prepared<RdpConfig, crate::network::TunnelConnector>,
    password: Secret,
    gateway: Option<Secret>,
    events: &mpsc::Sender<RdpEvent>,
) -> Result<()> {
    use crate::network::Route;
    let (mut config, route) = connection.into_parts();
    let password = RdpSecrets {
        desktop: password,
        gateway,
    };
    let tunnel = match route {
        Route::Direct => None,
        Route::Ssh(ssh) => Some(protocol::Tunnel::Ssh(ssh)),
        Route::Vpn(vpn) => Some(protocol::Tunnel::Vpn(vpn)),
    };
    config.validate().map_err(|_| RdpError::InvalidConfig)?;
    config.host = crate::config::known_hosts::normalize_host(&config.host)
        .map_err(|_| RdpError::InvalidConfig)?;
    protocol::probe(config, password, events, tunnel).await
}

fn check_dimensions(width: u16, height: u16) -> Result<()> {
    if width < 320
        || height < 200
        || width > RdpConfig::MAX_DESKTOP_AXIS
        || height > RdpConfig::MAX_DESKTOP_AXIS
        || usize::from(width) * usize::from(height) > MAX_FRAME_PIXELS
    {
        Err(RdpError::Limit("desktop dimensions"))
    } else {
        Ok(())
    }
}

fn create_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    // Use a small shared pool for independent sessions and network tasks.
    // CPU-heavy packet decoding separately hands off its worker before running.
    let workers = std::thread::available_parallelism().map_or(2, |count| count.get().clamp(2, 4));
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .thread_name("rustterm-rdp")
        .enable_all()
        .build()
}

// Pending setup, prompts and reconnects can be cancelled immediately.
// An active desktop instead finishes the current write before disconnecting.
fn while_open<'a, T>(
    stop: &'a CancellationToken,
    future: impl Future<Output = Result<T>> + 'a,
) -> impl Future<Output = Result<T>> + 'a {
    // The startup and activation futures carry large protocol state. Pin
    // before wrapping so the cancellation path only moves a pointer.
    let future = Box::pin(future);
    async move {
        stop.run_until_cancelled(future)
            .await
            .unwrap_or(Err(RdpError::Disconnected))
    }
}

async fn run_over_ssh(
    ssh: crate::network::TunnelConnector,
    desktop: impl Future<Output = Result<()>>,
) -> Result<()> {
    // A gateway failure also wakes the RDP reader with EOF. Preserve explicit
    // RDP results (including logoff), but attribute transport EOF to its source.
    let result = tokio::select! {
        biased;
        result = desktop => result,
        () = ssh.closed() => Err(RdpError::network(ConnectionStage::SshTunnel, ConnectionFailure::Closed)),
    };
    result.map_err(|error| error.with_ssh_failure(ssh.failure()))
}

async fn open_ssh_tunnel(
    options: crate::session::SshOptions,
    events: &mpsc::Sender<RdpEvent>,
    stop: CancellationToken,
    latency: Option<watch::Sender<crate::session::SshLatency>>,
) -> Result<crate::network::TunnelConnector> {
    let (trust, mut requests) = mpsc::channel(1);
    let connection = crate::session::connect_desktop_tunnel(options, trust, stop, latency);
    tokio::pin!(connection);
    loop {
        tokio::select! {
            result = &mut connection => return result.map_err(|(kind, message)| RdpError::Ssh { kind, message }),
            Some(challenge) = requests.recv() => events.send(RdpEvent::SshHostKey(challenge)).await.map_err(|_| RdpError::Disconnected)?,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enterprise_profiles_round_trip_and_require_an_enabled_build() {
        for setting in [
            serde_json::json!({"gateway": "gateway.example.org"}),
            serde_json::json!({"broker_targets": ["desktop.example.org"]}),
            serde_json::json!({"load_balance_info": "tsv://MS Terminal Services Plugin.1.Office"}),
            serde_json::json!({"security": {"restricted_admin": true}}),
            serde_json::json!({"security": {"authentication": "kerberos", "kdc": "tcp://dc.example.org"}}),
            serde_json::json!({"session": {"preconnection_id": 7}}),
            serde_json::json!({"session": {"preconnection_blob": "Office"}}),
            serde_json::json!({"printer": true}),
            serde_json::json!({"serial_ports": ["COM1"]}),
            serde_json::json!({"parallel_ports": ["LPT1"]}),
            serde_json::json!({"usb_devices": ["abcd:0123"]}),
            serde_json::json!({"portable": true, "portable_devices": ["ab".repeat(32)]}),
            serde_json::json!({"webauthn": true}),
            serde_json::json!({"location": true}),
            serde_json::json!({"smart_card": true}),
            serde_json::json!({"session": {"multiparty": true, "preconnection_id": 7}}),
        ] {
            let mut config: RdpConfig = serde_json::from_value(setting).unwrap();
            config.host = "desktop.example.org".into();
            config.username = "user@example.org".into();
            config.validate().unwrap();
            let stored = toml::to_string(&config).unwrap();
            let loaded: RdpConfig = toml::from_str(&stored).unwrap();
            assert_eq!(config, loaded);
            #[cfg(feature = "rdp-enterprise")]
            check_support(&loaded).unwrap();
            #[cfg(not(feature = "rdp-enterprise"))]
            assert!(
                matches!(
                    RdpClient::connect_with_cache_directory(
                        loaded,
                        Secret::new(String::new()),
                        None
                    ),
                    Err(RdpError::EnterpriseRequired)
                ),
                "{stored}"
            );
        }
    }

    #[test]
    fn transport_flushes_input_while_all_workers_start_decoding() {
        use std::sync::mpsc as blocking;
        use std::time::Duration;
        use tokio::io::AsyncReadExt;

        let runtime = create_runtime().unwrap();
        let (busy_tx, busy_rx) = blocking::channel();
        let mut decoders = Vec::new();
        let mut releases = Vec::new();
        for _ in 0..runtime.metrics().num_workers() {
            let (release_tx, release_rx) = blocking::channel();
            releases.push(release_tx);
            let busy_tx = busy_tx.clone();
            decoders.push(runtime.spawn(async move {
                protocol::decode_packet(|| {
                    busy_tx.send(()).unwrap();
                    // Model synchronous graphics work until transport gets a
                    // turn. The test thread releases every wait before asserting.
                    let _ = release_rx.recv_timeout(Duration::from_secs(5));
                });
            }));
        }
        for _ in 0..decoders.len() {
            busy_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        let (sent_tx, sent_rx) = blocking::channel();
        let transport = runtime.spawn(async move {
            let (client, mut peer) = tokio::io::duplex(64);
            let writer =
                transport::Writer::new(transport::Framed::new(client), Duration::from_secs(2));
            writer.enqueue(vec![4, 4, 0, 0], None, None).await.unwrap();
            let mut received = [0; 4];
            peer.read_exact(&mut received).await.unwrap();
            sent_tx.send(received).unwrap();
        });
        let received = sent_rx.recv_timeout(Duration::from_secs(1));
        for release in releases {
            let _ = release.send(());
        }
        for decoder in decoders {
            runtime.block_on(decoder).unwrap();
        }
        runtime.block_on(transport).unwrap();
        assert_eq!(received.unwrap(), [4, 4, 0, 0]);
    }

    #[test]
    fn clipboard_range_error_displays_exact_offset_and_has_its_own_diagnostic() {
        let offset = (1u64 << 32) + 37;
        let rejected = RdpError::FileRangeRejected { offset };
        let timeout = RdpError::FileRangeTimeout { offset };
        assert_ne!(rejected.diagnostic_code(), timeout.diagnostic_code());
        assert_ne!(rejected.to_string(), timeout.to_string());
        for error in [rejected, timeout] {
            assert!(error.to_string().contains(&offset.to_string()));
            assert_ne!(
                error.diagnostic_code(),
                RdpError::FileDownload.diagnostic_code()
            );
        }
    }

    #[test]
    fn protocol_errors_preserve_static_context_for_display_and_diagnostics() {
        let error = RdpError::from(rustrdp::Error::Invalid("graphics surface format"));
        assert_eq!(error, RdpError::Protocol("graphics surface format"));
        assert_eq!(error.diagnostic_code(), "rdp-error-protocol");
        assert_eq!(error.diagnostic_context(), Some("graphics surface format"));
        assert!(error.to_string().ends_with(": graphics surface format"));
        assert_eq!(
            RdpError::from(rustrdp::Error::Truncated),
            RdpError::Protocol("truncated protocol message")
        );
        assert_eq!(RdpError::Authentication.diagnostic_context(), None);
        assert_eq!(
            RdpError::Unsupported("message channel PDU").diagnostic_context(),
            Some("message channel PDU")
        );
        let error = RdpError::from(rustrdp::Error::Limit("graphics surfaces"));
        assert_eq!(error, RdpError::Limit("graphics surfaces"));
        assert_eq!(error.diagnostic_code(), "rdp-error-limit");
        assert_eq!(error.diagnostic_context(), Some("graphics surfaces"));
        assert!(error.to_string().ends_with(": graphics surfaces"));
    }

    pub(super) fn sender() -> (RdpSender, commands::Receiver) {
        let (commands, receive) = commands::channel(4, COMMAND_BYTE_LIMIT);
        (
            RdpSender {
                commands,
                presented: watch::channel(None).0,
                display_updates: watch::channel(DisplayUpdates::default()).0,
                control: Arc::new(Control {
                    stop: CancellationToken::new(),
                    presentation: Arc::default(),
                    pending_paste: Mutex::default(),
                    audio_muted: Arc::new(AtomicBool::new(false)),
                    microphone_allowed: true,
                    microphone_enabled: Arc::new(AtomicBool::new(false)),
                    locked: Arc::new(AtomicBool::new(false)),
                    capture_transmission: Arc::new(Mutex::new(CancellationToken::new())),
                }),
            },
            receive,
        )
    }

    #[test]
    fn visibility_check_allows_in_place_replacement_and_keeps_the_new_draw() {
        let (renderer, _commands) = sender();
        let frame = || Arc::new(super::frames::FrameSnapshot::default().frame(None));
        let (tx, mut view) = watch::channel(None);
        let replacement = frame();
        tx.send_replace(Some(frame()));
        let mut notifications = view.clone();
        notifications.borrow_and_update();
        std::thread::scope(|scope| {
            let deferred = RdpFrame::defer_if(&view, &renderer, |sample| {
                let (done, ready) = std::sync::mpsc::channel();
                let replacement = &replacement;
                let tx = &tx;
                scope.spawn(move || {
                    tx.send_if_modified(|current| {
                        *current = Some(replacement.clone());
                        false // The producer reuses the same sequence and watch version.
                    });
                    let _ = done.send(());
                });
                ready
                    .recv_timeout(std::time::Duration::from_secs(3))
                    .expect("the visibility check blocked the graphics producer");
                assert_eq!(sample.sequence, replacement.sequence);
                true
            });
            assert!(
                !deferred,
                "a replacement requires a fresh visibility decision"
            );
        });
        assert!(!notifications.has_changed().unwrap());
        let painted = RdpFrame::take_latest(&mut view, Some(&renderer)).unwrap();
        assert!(Arc::ptr_eq(&painted, &replacement));
    }

    #[test]
    fn queued_monitor_changes_keep_the_latest_valid_size_and_dpi_together() {
        let (sender, mut commands) = sender();
        let send = |size, desktop_scale| {
            sender.try_send(RdpCommand::SetDesktopLayout(RdpDesktopLayout {
                size,
                desktop_scale,
            }))
        };
        send((1280, 720), 100).unwrap();
        send((1920, 1080), 150).unwrap();
        assert_eq!(send((1921, 1080), 150), Err(RdpError::InvalidConfig));
        assert_eq!(send((1920, 1080), 501), Err(RdpError::InvalidConfig));
        assert!(matches!(
            commands.try_recv().unwrap().command,
            RdpCommand::SetDesktopLayout(RdpDesktopLayout {
                size: (1920, 1080),
                desktop_scale: 150
            })
        ));
        assert!(commands.is_empty());
    }

    #[test]
    fn muting_audio_takes_effect_before_the_protocol_dequeues_commands() {
        let (sender, mut commands) = sender();
        sender.try_send(RdpCommand::SetAudioMuted(true)).unwrap();
        assert!(sender.control.audio_muted.load(Ordering::Acquire));
        sender.try_send(RdpCommand::SetAudioMuted(false)).unwrap();
        assert!(!sender.control.audio_muted.load(Ordering::Acquire));
        assert!(matches!(
            commands.try_recv().unwrap().command,
            RdpCommand::SetAudioMuted(false)
        ));
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn microphone_wakeup_survives_a_full_input_queue_without_resuming_locked_capture() {
        let (sender, mut commands) = sender();
        sender.try_send(RdpCommand::SetLocked(true)).unwrap();
        for scancode in 1..=3 {
            sender
                .try_send(RdpCommand::Key {
                    scancode,
                    pressed: true,
                })
                .unwrap();
        }
        sender.try_send(RdpCommand::SetAudioMuted(true)).unwrap();
        sender
            .try_send(RdpCommand::SetMicrophoneEnabled(false))
            .unwrap();
        sender
            .try_send(RdpCommand::SetMicrophoneEnabled(true))
            .unwrap();
        assert!(
            sender
                .control
                .capture_transmission
                .lock()
                .unwrap()
                .is_cancelled()
        );
        assert!(matches!(
            commands.try_recv().unwrap().command,
            RdpCommand::SetAudioMuted(true)
        ));
        assert!(matches!(
            commands.try_recv().unwrap().command,
            RdpCommand::SetMicrophoneEnabled(true)
        ));
        assert!(matches!(
            commands.try_recv().unwrap().command,
            RdpCommand::SetLocked(true)
        ));
        for scancode in 1..=3 {
            assert!(matches!(commands.try_recv().unwrap().command,
                RdpCommand::Key { scancode: key, pressed: true } if key == scancode));
        }
        assert!(commands.is_empty());
    }

    #[test]
    fn changing_audio_mute_with_a_full_input_queue_preserves_keys() {
        let (sender, mut commands) = sender();
        for scancode in 1..=4 {
            sender
                .try_send(RdpCommand::Key {
                    scancode,
                    pressed: true,
                })
                .unwrap();
        }
        sender.try_send(RdpCommand::SetAudioMuted(true)).unwrap();
        assert!(sender.control.audio_muted.load(Ordering::Acquire));
        sender.try_send(RdpCommand::SetAudioMuted(false)).unwrap();
        assert!(!sender.control.audio_muted.load(Ordering::Acquire));
        sender
            .try_send(RdpCommand::SetMicrophoneEnabled(true))
            .unwrap();
        assert!(sender.control.microphone_enabled.load(Ordering::Acquire));
        let epoch = sender.control.capture_transmission.lock().unwrap().clone();
        sender
            .try_send(RdpCommand::SetMicrophoneEnabled(false))
            .unwrap();
        assert!(!sender.control.microphone_enabled.load(Ordering::Acquire));
        assert!(epoch.is_cancelled());
        assert!(matches!(
            commands.try_recv().unwrap().command,
            RdpCommand::SetAudioMuted(false)
        ));
        assert!(matches!(
            commands.try_recv().unwrap().command,
            RdpCommand::SetMicrophoneEnabled(false)
        ));
        for scancode in 1..=4 {
            assert!(matches!(commands.try_recv().unwrap().command,
                RdpCommand::Key { scancode: key, pressed: true } if key == scancode));
        }
        assert!(commands.try_recv().is_err());
    }

    fn pending_connection(allowed: bool, paused: bool) -> (std::net::TcpListener, RdpHandle) {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let config = RdpConfig {
            host: "127.0.0.1".into(),
            username: "test".into(),
            port: listener.local_addr().unwrap().port(),
            audio_input: allowed,
            ..Default::default()
        };
        let handle = RdpClient::connect_with_devices(
            config,
            Secret::new(String::new()),
            None,
            None,
            RdpLocalDevices {
                microphone_paused: paused,
                ..Default::default()
            },
        )
        .unwrap();
        (listener, handle)
    }

    #[tokio::test]
    async fn close_during_negotiation_closes_the_socket_without_an_mcs_disconnect() {
        use tokio::io::AsyncReadExt;
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            let (listener, mut handle) = pending_connection(false, false);
            listener.set_nonblocking(true).unwrap();
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            let (mut peer, _) = listener.accept().await.unwrap();
            let request = rustrdp::connection::negotiation_request();
            let mut bytes = vec![0; request.len()];
            peer.read_exact(&mut bytes).await.unwrap();
            assert_eq!(bytes, request);
            handle.close();
            assert_eq!(peer.read(&mut bytes).await.unwrap(), 0);
            assert!(matches!(
                handle.events.recv().await,
                Some(RdpEvent::Connecting)
            ));
            assert!(matches!(
                handle.events.recv().await,
                Some(RdpEvent::Disconnected)
            ));
        })
        .await
        .unwrap();
    }

    #[test]
    fn microphone_resume_cannot_override_a_disabled_profile() {
        let (_listener, handle) = pending_connection(false, false);
        let result = handle.try_send(RdpCommand::SetMicrophoneEnabled(true));
        handle.close();
        assert_eq!(result, Err(RdpError::InvalidConfig));
        assert!(
            !handle
                .sender
                .control
                .microphone_enabled
                .load(Ordering::Acquire)
        );
    }

    #[test]
    fn microphone_pause_applies_before_handshake_and_allows_explicit_resume() {
        let (_listener, handle) = pending_connection(true, true);
        let enabled = &handle.sender.control.microphone_enabled;
        assert!(!enabled.load(Ordering::Acquire));
        handle.try_send(RdpCommand::SetLocked(true)).unwrap();
        handle.try_send(RdpCommand::SetLocked(false)).unwrap();
        assert!(!enabled.load(Ordering::Acquire));
        handle
            .try_send(RdpCommand::SetMicrophoneEnabled(true))
            .unwrap();
        assert!(enabled.load(Ordering::Acquire));
        handle.close();
    }

    #[test]
    fn microphone_lock_cancels_queued_audio_without_reusing_tokens_on_unlock() {
        let (sender, mut commands) = sender();
        sender
            .try_send(RdpCommand::SetMicrophoneEnabled(true))
            .unwrap();
        let initial = sender.control.capture_transmission.lock().unwrap().clone();
        sender.try_send(RdpCommand::SetLocked(true)).unwrap();
        assert!(initial.is_cancelled());
        sender.try_send(RdpCommand::SetLocked(false)).unwrap();
        let resumed = sender.control.capture_transmission.lock().unwrap().clone();
        assert!(!resumed.is_cancelled());
        assert!(initial.is_cancelled());
        sender
            .try_send(RdpCommand::SetMicrophoneEnabled(false))
            .unwrap();
        assert!(resumed.is_cancelled());
        assert!(!sender.control.stop.is_cancelled());
        while commands.try_recv().is_ok() {}
    }

    #[test]
    fn newer_input_cancels_paste_before_either_command_is_dequeued() {
        for command in [
            RdpCommand::ReleaseAll,
            RdpCommand::Key {
                scancode: 0x0f,
                pressed: true,
            },
            RdpCommand::MouseButton {
                button: RdpMouseButton::Left,
                pressed: true,
                x: 1,
                y: 1,
            },
            RdpCommand::Unicode("new input".into()),
            RdpCommand::Wheel {
                horizontal: false,
                delta: 120,
                x: 1,
                y: 1,
            },
            RdpCommand::Resize {
                width: 800,
                height: 600,
            },
            RdpCommand::Clipboard {
                revision: 2,
                action: RdpClipboardAction::SendText("new copy".into()),
            },
            RdpCommand::Clipboard {
                revision: 2,
                action: RdpClipboardAction::RequestText,
            },
        ] {
            let (sender, mut commands) = sender();
            sender
                .try_send(RdpCommand::Clipboard {
                    revision: 1,
                    action: RdpClipboardAction::PasteText(
                        "old copy".into(),
                        RdpPasteShortcut::CtrlV,
                    ),
                })
                .unwrap();
            sender.try_send(command).unwrap();
            // Cancellation cannot depend on which ready branch select! chooses.
            let pending = commands.try_recv().unwrap().paste.unwrap();
            assert!(pending.is_cancelled());
            assert!(commands.try_recv().unwrap().synchronize);
            assert!(!sender.control.stop.is_cancelled());
        }
    }

    #[test]
    fn releasing_keys_and_moving_pointer_preserve_a_paste_waiting_for_ack() {
        let (sender, mut commands) = sender();
        sender
            .try_send(RdpCommand::Clipboard {
                revision: 1,
                action: RdpClipboardAction::PasteText("copy".into(), RdpPasteShortcut::CtrlV),
            })
            .unwrap();
        let pending = commands.try_recv().unwrap().paste.unwrap();
        for command in [
            RdpCommand::Key {
                scancode: 0x1d,
                pressed: false,
            },
            RdpCommand::Pointer { x: 1, y: 1 },
            RdpCommand::MouseButton {
                button: RdpMouseButton::Left,
                pressed: false,
                x: 1,
                y: 1,
            },
        ] {
            sender.try_send(command).unwrap();
            assert!(!pending.is_cancelled());
        }
        assert_eq!(
            sender.try_send(RdpCommand::Resize {
                width: 1,
                height: 1
            }),
            Err(RdpError::Limit("desktop dimensions"))
        );
        assert!(!pending.is_cancelled());
        sender.try_send(RdpCommand::ReleaseAll).unwrap();
        assert!(pending.is_cancelled());
        assert_eq!(commands.len(), 4);
    }

    #[test]
    fn old_revision_barrier_cancels_paste_before_clipboard_read_finishes() {
        let (sender, mut commands) = sender();
        sender
            .try_send(RdpCommand::Clipboard {
                revision: 7,
                action: RdpClipboardAction::PasteText("previous".into(), RdpPasteShortcut::CtrlV),
            })
            .unwrap();
        // The UI has started revision 8, but its synchronous clipboard read
        // has not finished. Only the previous revision reaches the worker.
        sender
            .try_send(RdpCommand::Clipboard {
                revision: 7,
                action: RdpClipboardAction::Cancel,
            })
            .unwrap();
        let previous = commands.try_recv().unwrap().paste.unwrap();
        assert!(previous.is_cancelled());
        let barrier = commands.try_recv().unwrap();
        assert!(matches!(
            barrier.command,
            RdpCommand::Clipboard {
                revision: 7,
                action: RdpClipboardAction::Cancel,
            }
        ));
        assert!(barrier.paste.is_none());
        sender
            .try_send(RdpCommand::Clipboard {
                revision: 8,
                action: RdpClipboardAction::PasteText("new text".into(), RdpPasteShortcut::CtrlV),
            })
            .unwrap();
        assert!(!commands.try_recv().unwrap().paste.unwrap().is_cancelled());
    }

    #[test]
    fn pressing_ctrl_or_shift_for_a_second_paste_preserves_the_first_publication() {
        let (sender, mut commands) = sender();
        sender
            .try_send(RdpCommand::Clipboard {
                revision: 7,
                action: RdpClipboardAction::PasteText(
                    "remote terminal".into(),
                    RdpPasteShortcut::CtrlShiftV,
                ),
            })
            .unwrap();
        let first = commands.try_recv().unwrap().paste.unwrap();
        for scancode in [0x1d, 0xe01d, 0x2a, 0x36] {
            sender
                .try_send(RdpCommand::Key {
                    scancode,
                    pressed: true,
                })
                .unwrap();
            commands.try_recv().unwrap();
            assert!(
                !first.is_cancelled(),
                "modifier {scancode:#x} cancelled the pending paste"
            );
        }
        sender
            .try_send(RdpCommand::Key {
                scancode: 0x0f,
                pressed: true,
            })
            .unwrap();
        assert!(first.is_cancelled()); // Tab can direct input into another window field.
    }

    #[test]
    fn clipboard_read_watches_follow_destination_changes_and_connection_lifetime() {
        let (sender, mut commands) = sender();
        let first = sender.watch_paste_input();
        let second = sender.watch_paste_input();
        for command in [
            RdpCommand::Key {
                scancode: 0x36,
                pressed: true,
            },
            RdpCommand::PasteRemote(RdpPasteShortcut::CtrlShiftV),
            RdpCommand::Clipboard {
                revision: 1,
                action: RdpClipboardAction::Cancel,
            },
            RdpCommand::Key {
                scancode: 0x36,
                pressed: false,
            },
        ] {
            sender.try_send(command).unwrap();
            commands.try_recv().unwrap();
        }
        assert!(!first.is_cancelled());
        assert!(!second.is_cancelled());
        sender
            .try_send(RdpCommand::Key {
                scancode: 0x0f,
                pressed: true,
            })
            .unwrap();
        assert!(first.is_cancelled() && second.is_cancelled());
        let next = sender.watch_paste_input();
        assert!(!next.is_cancelled());
        sender.close();
        assert!(next.is_cancelled());
    }

    #[test]
    fn newest_paste_owns_its_intent_until_connection_closes() {
        let (sender, mut commands) = sender();
        sender
            .try_send(RdpCommand::Clipboard {
                revision: 1,
                action: RdpClipboardAction::PasteText("first".into(), RdpPasteShortcut::CtrlV),
            })
            .unwrap();
        let previous = commands.try_recv().unwrap().paste.unwrap();
        sender
            .try_send(RdpCommand::Clipboard {
                revision: 2,
                action: RdpClipboardAction::PasteText("second".into(), RdpPasteShortcut::CtrlV),
            })
            .unwrap();
        let latest = commands.try_recv().unwrap().paste.unwrap();
        assert!(previous.is_cancelled());
        assert!(!latest.is_cancelled());
        drop(sender.clone());
        assert!(!latest.is_cancelled());
        drop(sender);
        assert!(latest.is_cancelled());
    }

    #[test]
    fn file_and_remote_paste_are_cancelled_before_delivery_on_blur() {
        for command in [
            RdpCommand::Clipboard {
                revision: 1,
                action: RdpClipboardAction::PasteFiles(
                    vec!["/tmp/example.txt".into()].into(),
                    RdpPasteShortcut::CtrlV,
                ),
            },
            RdpCommand::PasteRemote(RdpPasteShortcut::CtrlV),
        ] {
            let (sender, mut commands) = sender();
            sender.try_send(command).unwrap();
            let pending = commands.try_recv().unwrap().paste.unwrap();
            assert!(!pending.is_cancelled());
            sender.try_send(RdpCommand::ReleaseAll).unwrap();
            assert!(pending.is_cancelled());
            assert!(!sender.control.stop.is_cancelled());
        }
    }

    #[test]
    fn focus_loss_cancels_every_queued_remote_shortcut_and_clipboard_publication() {
        for boundary in [RdpCommand::ReleaseAll, RdpCommand::SetLocked(true)] {
            let (sender, mut commands) = sender();
            for _ in 0..2 {
                sender
                    .try_send(RdpCommand::PasteRemote(RdpPasteShortcut::CtrlShiftV))
                    .unwrap();
            }
            sender
                .try_send(RdpCommand::Clipboard {
                    revision: 2,
                    action: RdpClipboardAction::PasteText(
                        "local text".into(),
                        RdpPasteShortcut::CtrlV,
                    ),
                })
                .unwrap();
            let pastes: Vec<_> = (0..3)
                .map(|_| commands.try_recv().unwrap().paste.unwrap())
                .collect();
            assert!(pastes.iter().all(|token| !token.is_cancelled()));
            sender.try_send(boundary).unwrap();
            assert!(pastes.iter().all(CancellationToken::is_cancelled));
        }
    }

    #[test]
    fn paste_requested_while_locked_is_not_replayed_after_unlock() {
        let (sender, mut commands) = sender();
        sender.try_send(RdpCommand::SetLocked(true)).unwrap();
        for command in [
            RdpCommand::PasteRemote(RdpPasteShortcut::CtrlShiftV),
            RdpCommand::Clipboard {
                revision: 1,
                action: RdpClipboardAction::PasteText(
                    "host selection".into(),
                    RdpPasteShortcut::CtrlV,
                ),
            },
        ] {
            assert_eq!(
                sender.try_send(command),
                Err(RdpError::ClipboardUnavailable)
            );
        }
        sender.try_send(RdpCommand::SetLocked(false)).unwrap();
        assert!(matches!(
            commands.try_recv().unwrap().command,
            RdpCommand::SetLocked(true)
        ));
        assert!(matches!(
            commands.try_recv().unwrap().command,
            RdpCommand::SetLocked(false)
        ));
        sender
            .try_send(RdpCommand::PasteRemote(RdpPasteShortcut::CtrlShiftV))
            .unwrap();
        assert!(!commands.try_recv().unwrap().paste.unwrap().is_cancelled());
    }

    #[test]
    fn input_overflow_cancels_paste_and_releases_without_disconnect() {
        let (sender, mut commands) = sender();
        sender
            .try_send(RdpCommand::PasteRemote(RdpPasteShortcut::CtrlV))
            .unwrap();
        let pending = commands.try_recv().unwrap().paste.unwrap();
        for scancode in 1..=4 {
            sender
                .try_send(RdpCommand::Key {
                    scancode,
                    pressed: false,
                })
                .unwrap();
        }
        assert!(!pending.is_cancelled());
        assert_eq!(
            sender.try_send(RdpCommand::Pointer { x: 1, y: 1 }),
            Err(RdpError::InputBusy)
        );
        assert!(pending.is_cancelled());
        assert!(!sender.control.stop.is_cancelled());
        sender.try_send(RdpCommand::ReleaseAll).unwrap();
        for scancode in 1..=4 {
            assert!(matches!(
                commands.try_recv().unwrap().command,
                RdpCommand::Key { scancode: actual, pressed: false } if actual == scancode
            ));
        }
        assert!(matches!(
            commands.try_recv().unwrap().command,
            RdpCommand::ReleaseAll
        ));
        sender
            .try_send(RdpCommand::Key {
                scancode: 1,
                pressed: true,
            })
            .unwrap();
        assert!(!sender.control.stop.is_cancelled());
    }
}
