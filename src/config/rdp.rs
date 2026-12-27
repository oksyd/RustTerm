use crate::i18n::messages as i18n_key;

use super::credentials::{CredentialRef, validate_reference};
use super::{Result, invalid, known_hosts, validate_path, validate_text};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, time::Duration};
pub(crate) mod endpoints;
mod security;
mod session;
pub use security::{
    RdpAuthentication, RdpGatewayAccount, RdpGatewayIdentity, RdpGatewayMode, RdpSecurity,
};
mod file;
use session::audio_output;
pub use session::{RdpKeyboard, RdpSession, RdpShortcuts};

/// Remote desktop settings. Passwords are stored separately in the OS vault.
/// A certificate pin is created only after explicitly trusting a server certificate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RdpConfig {
    #[serde(skip_serializing_if = "RdpSecurity::is_default")]
    pub security: RdpSecurity,
    #[serde(skip_serializing_if = "RdpSession::is_default")]
    pub session: RdpSession,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gateway_account: Option<Box<RdpGatewayAccount>>,
    /// Override only for RDS license servers with a known ANSI code page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub license_code_page: Option<u16>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub broker_targets: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load_balance_info: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub persistent_bitmap_cache: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub printer: bool,
    /// An empty list selects only the system default printer.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub printer_queues: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub smart_card: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub camera: bool,
    /// Host-local opaque identifiers. A missing selection never activates another camera.
    #[serde(
        skip_serializing_if = "Vec::is_empty",
        alias = "camera_device",
        deserialize_with = "device_list"
    )]
    pub camera_devices: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub portable: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub portable_devices: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub webauthn: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub location: bool,
    #[serde(
        skip_serializing_if = "Vec::is_empty",
        alias = "usb_device",
        deserialize_with = "device_list"
    )]
    pub usb_devices: Vec<String>,
    #[serde(
        skip_serializing_if = "Vec::is_empty",
        alias = "serial_port",
        deserialize_with = "device_list"
    )]
    pub serial_ports: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub parallel_ports: Vec<String>,
    pub host: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vpn: Option<super::VpnGateway>,
    pub ssh_profile: Option<super::Uuid>,
    pub port: u16,
    pub username: String,
    pub domain: Option<String>,
    pub remote_app: Option<RdpRemoteApp>,
    pub credential: Option<CredentialRef>,
    pub width: u16,
    pub height: u16,
    pub dynamic_resolution: bool,
    pub color_depth: u16,
    /// None follows the local display scale when the connection is opened.
    pub desktop_scale: Option<u32>,
    /// None follows the local display. Explicit rates cap local presentation only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_fps: Option<u16>,
    pub allow_lossy_bitmaps: bool,
    pub compression: bool,
    pub clipboard: bool,
    // Older Windows profiles without this setting shared text and images only.
    #[cfg_attr(windows, serde(default))]
    pub clipboard_files: bool,
    // Preserve the previous Windows default for profiles without an audio preference.
    #[cfg_attr(windows, serde(default))]
    #[serde(with = "audio_output")]
    pub audio_output: rustrdp::AudioOutput,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub mute_audio_in_background: bool,
    pub audio_input: bool,
    /// Share the local UTC bias and clock-change rules only when explicitly enabled.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub redirect_time_zone: bool,
    pub monitor_count: u8,
    /// None keeps the existing window/virtual layout. Empty selects all attached
    /// displays. Otherwise the first selected display is the remote primary.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_monitors: Option<Vec<String>>,
    pub shared_folders: Vec<RdpSharedFolder>,
    pub timeout_secs: u64,
    /// TCP idle/probe interval. Zero disables network keepalive; this does not
    /// synthesize user input or inhibit the remote desktop's lock/sleep policy.
    pub keepalive_secs: u64,
    /// Periodically move and restore the remote pointer to prevent desktop idle.
    /// Separate from TCP keepalive because this synthesizes remote input.
    pub prevent_idle: bool,
    #[serde(with = "super::certificate_sha256")]
    pub certificate_sha256: Option<String>,
}

impl Default for RdpConfig {
    fn default() -> Self {
        Self {
            session: Default::default(),
            security: Default::default(),
            gateway: None,
            gateway_account: None,
            license_code_page: None,
            broker_targets: Vec::new(),
            load_balance_info: None,
            persistent_bitmap_cache: false,
            printer: false,
            printer_queues: Vec::new(),
            smart_card: false,
            camera: false,
            camera_devices: Vec::new(),
            portable: false,
            portable_devices: Vec::new(),
            webauthn: false,
            location: false,
            usb_devices: Vec::new(),
            serial_ports: Vec::new(),
            parallel_ports: Vec::new(),
            vpn: None,
            host: "localhost".into(),
            ssh_profile: None,
            port: 3389,
            username: String::new(),
            domain: None,
            remote_app: None,
            credential: None,
            width: 1280,
            height: 720,
            dynamic_resolution: true,
            color_depth: 32,
            desktop_scale: None,
            max_fps: None,
            allow_lossy_bitmaps: false,
            compression: true,
            clipboard: true,
            clipboard_files: Self::SUPPORTS_CLIPBOARD_FILES,
            audio_output: cfg!(any(target_os = "linux", windows)).into(),
            mute_audio_in_background: false,
            audio_input: false,
            redirect_time_zone: false,
            monitor_count: 1,
            local_monitors: None,
            shared_folders: Vec::new(),
            timeout_secs: 15,
            keepalive_secs: 30,
            prevent_idle: false,
            certificate_sha256: None,
        }
    }
}

/// RemoteApp launch parameters. The server must publish/allow the application.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RdpRemoteApp {
    pub program: String,
    pub arguments: String,
    pub working_directory: String,
}

impl RdpRemoteApp {
    fn validate(&self) -> Result<()> {
        for (text, max, field) in [
            (&self.program, 260, i18n_key::RDP_REMOTE_APP_PROGRAM),
            (&self.arguments, 8000, i18n_key::RDP_REMOTE_APP_ARGUMENTS),
            (
                &self.working_directory,
                260,
                i18n_key::RDP_REMOTE_APP_DIRECTORY,
            ),
        ] {
            if text.encode_utf16().count() > max
                || text.chars().any(char::is_control)
                || (field == i18n_key::RDP_REMOTE_APP_PROGRAM && text.trim().is_empty())
            {
                return Err(invalid(i18n_key::RDP_REMOTE_APP_INVALID_PARAMETERS).at_field(field));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RdpQuality {
    Clear,
    Smooth,
    Bandwidth,
    Custom,
}

impl RdpConfig {
    /// Per-axis limit of an individual monitor, including a resizable window.
    pub const MAX_DESKTOP_AXIS: u16 = rustrdp::monitor::MAX_MONITOR_AXIS;
    /// Pixel budget for one complete desktop, including all its monitors.
    pub const MAX_DESKTOP_PIXELS: usize = 33_554_432;

    pub const CAN_RECEIVE_CLIPBOARD_FILES: bool = Self::SUPPORTS_CLIPBOARD_FILES;
    pub const SUPPORTS_CLIPBOARD_FILES: bool = cfg!(any(target_os = "linux", windows));

    pub fn playback_muted(&self, manually_muted: bool, pane_visible: bool, locked: bool) -> bool {
        locked || manually_muted || (self.mute_audio_in_background && !pane_visible)
    }

    pub fn frame_interval(&self, display: Option<Duration>) -> Duration {
        let second = Duration::from_secs(1);
        let display = display.unwrap_or(second / 60);
        self.max_fps
            .and_then(|fps| second.checked_div(u32::from(fps)))
            .map_or(display, |limit| display.max(limit))
    }

    pub fn quality(&self) -> RdpQuality {
        match (
            self.color_depth,
            self.max_fps,
            self.allow_lossy_bitmaps,
            self.compression,
        ) {
            (32, None, false, true) => RdpQuality::Clear,
            (32, None, true, true) => RdpQuality::Smooth,
            (32, Some(30), true, true) => RdpQuality::Bandwidth,
            _ => RdpQuality::Custom,
        }
    }

    pub fn apply_quality(&mut self, quality: RdpQuality) {
        let (max_fps, allow_lossy_bitmaps) = match quality {
            RdpQuality::Clear => (None, false),
            RdpQuality::Smooth => (None, true),
            RdpQuality::Bandwidth => (Some(30), true),
            RdpQuality::Custom => return,
        };
        self.color_depth = 32;
        self.max_fps = max_fps;
        self.allow_lossy_bitmaps = allow_lossy_bitmaps;
        self.compression = true;
    }

    /// A stored multi-monitor layout has fixed dimensions, including older profiles
    /// that also enabled automatic single-monitor resizing.
    pub fn uses_dynamic_resolution(&self) -> bool {
        self.supports_window_resize() && self.dynamic_resolution
    }

    /// Initial canvas before resolving a host's physical monitor selection.
    pub fn desktop_size(&self) -> Option<(u16, u16)> {
        let count = if self.remote_app.is_some() {
            1
        } else {
            self.monitor_count
        };
        Self::virtual_size(self.width, self.height, count)
    }

    /// The same bounds apply in the editor, the view and the wire configuration.
    pub fn virtual_size(width: u16, height: u16, count: u8) -> Option<(u16, u16)> {
        if !(1..=rustrdp::monitor::MAX_MONITORS).contains(&count)
            || !(320..=Self::MAX_DESKTOP_AXIS).contains(&width)
            || !(200..=Self::MAX_DESKTOP_AXIS).contains(&height)
            || count > 1 && !width.is_multiple_of(2)
        {
            return None;
        }
        let total = width.checked_mul(u16::from(count))?;
        (total <= rustrdp::monitor::MAX_VIRTUAL_AXIS
            && usize::from(total) * usize::from(height) <= Self::MAX_DESKTOP_PIXELS)
            .then_some((total, height))
    }

    pub fn supports_window_resize(&self) -> bool {
        self.remote_app.is_none() && self.local_monitors.is_none() && self.monitor_count == 1
    }

    /// Independent width and height limits. Their product is also bounded by
    /// [`Self::MAX_DESKTOP_PIXELS`] for both landscape and portrait viewports.
    pub const fn max_monitor_size(_portrait: bool) -> (u16, u16) {
        (Self::MAX_DESKTOP_AXIS, Self::MAX_DESKTOP_AXIS)
    }

    pub(crate) fn enterprise_devices(&self) -> bool {
        self.webauthn
            || self.portable
            || self.location
            || self.smart_card
            || self.printer
            || !self.serial_ports.is_empty()
            || !self.parallel_ports.is_empty()
            || !self.usb_devices.is_empty()
    }

    pub fn requires_enterprise(&self) -> bool {
        self.gateway.is_some()
            || self.gateway_account.is_some()
            || self.load_balance_info.is_some()
            || !self.broker_targets.is_empty()
            || self.security.requires_kdc()
            || self.security.restricted_admin
            || self.session.preconnection_id.is_some()
            || self.session.preconnection_blob.is_some()
            || self.session.multiparty
            || self.enterprise_devices()
    }

    pub fn same_server(&self, other: &Self) -> bool {
        super::VpnGateway::same_route(self.vpn.as_ref(), other.vpn.as_ref())
            && self.security.gateway_mode == other.security.gateway_mode
            && self.gateway == other.gateway
            && self.gateway_account.as_ref().map(|a| &a.username)
                == other.gateway_account.as_ref().map(|a| &a.username)
            && self.broker_targets == other.broker_targets
            && self.load_balance_info == other.load_balance_info
            && self.session.multiparty == other.session.multiparty
            && self.session.preconnection_id == other.session.preconnection_id
            && self.session.preconnection_blob == other.session.preconnection_blob
            && self.host == other.host
            && self.port == other.port
            && self.ssh_profile == other.ssh_profile
    }

    /// Presentation preferences and rotating vault references do not change identity.
    pub fn same_auth_identity(&self, other: &Self) -> bool {
        self.security == other.security
            && self.session.public_mode == other.session.public_mode
            && self.same_server(other)
            && self.username == other.username
            && self.domain == other.domain
    }

    pub fn validate(&self) -> Result<()> {
        self.validate_fields(true)
    }

    fn validate_fields(&self, require_username: bool) -> Result<()> {
        self.session.validate(self.remote_app.is_some())?;
        self.validate_security()?;
        if self.session.public_mode && (self.credential.is_some() || self.persistent_bitmap_cache) {
            return Err(
                invalid(i18n_key::RDP_PUBLIC_MODE_CONFLICT).at_field(i18n_key::RDP_PUBLIC_MODE)
            );
        }
        if self
            .license_code_page
            .is_some_and(|page| !rustrdp::connection::licensing::supports_code_page(page))
        {
            return Err(invalid(i18n_key::RDP_LICENSE_CODE_PAGE_INVALID)
                .at_field(i18n_key::RDP_LICENSE_CODE_PAGE));
        }
        if let Some(gateway) = &self.gateway
            && (self.vpn.is_some()
                || self.ssh_profile.is_some()
                || !endpoints::validate_gateway(gateway))
        {
            return Err(invalid(i18n_key::RDP_GATEWAY_INVALID).at_field(i18n_key::RDP_GATEWAY));
        }
        if self.session.preconnection_blob.as_ref().is_some_and(|s| {
            s.trim().is_empty()
                || s.chars().any(char::is_control)
                || s.encode_utf16().count() > 2048
        }) {
            return Err(invalid(i18n_key::RDP_PRECONNECTION_INVALID)
                .at_field(i18n_key::RDP_PRECONNECTION_BLOB));
        }
        if self.session.multiparty
            && (self.remote_app.is_some()
                || (self.session.preconnection_id.is_none()
                    && self.session.preconnection_blob.is_none()))
        {
            return Err(invalid(i18n_key::RDP_SHARING_REQUIRES_TARGET)
                .at_field(i18n_key::RDP_PRECONNECTION_ID));
        }
        if let Some(token) = &self.load_balance_info
            && (token.trim() != token
                || !token.is_ascii()
                || token
                    .get(..17)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("Cookie: mstshash="))
                || self
                    .security
                    .negotiation()
                    .request(Some(token.as_bytes()))
                    .is_err())
        {
            return Err(
                invalid(i18n_key::RDP_COLLECTION_INVALID).at_field(i18n_key::RDP_COLLECTION)
            );
        }
        if self.broker_targets.len() > 64
            || self
                .broker_targets
                .iter()
                .any(|host| !endpoints::validate_broker_target(host))
        {
            return Err(
                invalid(i18n_key::RDP_BROKER_INVALID).at_field(i18n_key::RDP_BROKER_TARGETS)
            );
        }
        let local_id =
            |id: &str| id.len() == 64 && id.bytes().all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f'));
        if !valid_devices(&self.portable_devices, local_id)
            || self.portable && self.portable_devices.is_empty()
        {
            return Err(invalid(i18n_key::RDP_PORTABLE_INVALID).at_field(i18n_key::RDP_PORTABLE));
        }
        if !valid_devices(&self.camera_devices, local_id) {
            return Err(invalid(i18n_key::RDP_CAMERA_INVALID).at_field(i18n_key::RDP_CAMERA));
        }
        if !valid_devices(&self.usb_devices, |id| usb_ids(id).is_some()) {
            return Err(invalid(i18n_key::RDP_USB_INVALID).at_field(i18n_key::RDP_USB_DEVICE));
        }
        if !valid_devices(&self.printer_queues, valid_printer) {
            return Err(invalid(i18n_key::RDP_PRINTER_INVALID).at_field(i18n_key::RDP_PRINTER));
        }
        if !valid_devices(&self.parallel_ports, valid_parallel) {
            return Err(
                invalid(i18n_key::RDP_PARALLEL_INVALID).at_field(i18n_key::RDP_PARALLEL_PORT)
            );
        }
        if !valid_devices(&self.serial_ports, valid_serial) {
            return Err(invalid(i18n_key::RDP_SERIAL_INVALID).at_field(i18n_key::RDP_SERIAL_PORT));
        }
        super::vpn::validate_route(self.ssh_profile, self.vpn.as_ref())?;
        if let Some(displays) = &self.local_monitors
            && (displays.len() > usize::from(rustrdp::monitor::MAX_MONITORS)
                || displays.iter().enumerate().any(|(i, id)| {
                    id.is_empty()
                        || id.len() > 1024
                        || id.chars().any(char::is_control)
                        || displays[..i].contains(id)
                }))
        {
            return Err(invalid(i18n_key::RDP_LOCAL_MONITORS_INVALID));
        }
        if let Some(app) = &self.remote_app {
            app.validate()?;
        }
        known_hosts::normalize_host(&self.host)
            .map_err(|error| error.at_field(i18n_key::WORKSPACE_HOST))?;
        if require_username && self.requires_password() || !self.username.is_empty() {
            validate_text(&self.username, 255, i18n_key::RDP_RDP_USERNAME)
                .map_err(|error| error.at_field(i18n_key::WORKSPACE_USERNAME))?;
        }
        if let Some(domain) = &self.domain {
            validate_text(domain, 255, i18n_key::RDP_RDP_DOMAIN)
                .map_err(|error| error.at_field(i18n_key::RDP_DOMAIN_OPTIONAL))?;
        }
        if self.port == 0 {
            return Err(invalid(i18n_key::RDP_RDP_PORT_MUST_BE_BETWEEN_1_AND_65535)
                .at_field(i18n_key::WORKSPACE_PORT));
        }
        if !(1..=600).contains(&self.timeout_secs) {
            return Err(invalid(
                i18n_key::RDP_RDP_CONNECTION_TIMEOUT_MUST_BE_BETWEEN_1_AND_600_SECONDS,
            )
            .at_field(i18n_key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS));
        }
        if self.keepalive_secs > 3600 {
            return Err(invalid(i18n_key::RDP_KEEPALIVE_INVALID)
                .at_field(i18n_key::RDP_NETWORK_KEEPALIVE_SECONDS));
        }
        if !matches!(self.color_depth, 8 | 15 | 16 | 24 | 32) {
            return Err(
                invalid(i18n_key::RDP_COLOR_DEPTH_INVALID).at_field(i18n_key::RDP_COLOR_DEPTH)
            );
        }
        if self
            .desktop_scale
            .is_some_and(|scale| !(100..=500).contains(&scale))
        {
            return Err(
                invalid(i18n_key::RDP_RDP_DESKTOP_SCALING_MUST_BE_BETWEEN_100_AND_500)
                    .at_field(i18n_key::RDP_REMOTE_DESKTOP_SCALING),
            );
        }
        if !matches!(self.max_fps, None | Some(30 | 60)) {
            return Err(
                invalid(i18n_key::RDP_RDP_LOCAL_REFRESH_LIMIT_MUST_BE_30_OR_60_FPS)
                    .at_field(i18n_key::RDP_LOCAL_REFRESH_LIMIT),
            );
        }
        let (max_width, max_height) = if self.remote_app.is_some() {
            (3840, 2160)
        } else {
            (Self::MAX_DESKTOP_AXIS, Self::MAX_DESKTOP_AXIS)
        };
        let valid_count = (1..=rustrdp::monitor::MAX_MONITORS).contains(&self.monitor_count);
        let valid_width = (320..=max_width).contains(&self.width);
        let valid_height = (200..=max_height).contains(&self.height);
        if !valid_width || !valid_height || !valid_count || self.desktop_size().is_none() {
            let message = if self.remote_app.is_some() && (!valid_width || !valid_height) {
                i18n_key::RDP_REMOTE_APP_RESOLUTION_LIMITS
            } else {
                i18n_key::RDP_DESKTOP_LAYOUT_LIMITS
            };
            return Err(invalid(message).at_field(if !valid_width {
                i18n_key::RDP_DESKTOP_WIDTH_PIXELS
            } else if !valid_height {
                i18n_key::RDP_DESKTOP_HEIGHT_PIXELS
            } else if !valid_count {
                i18n_key::RDP_VIRTUAL_MONITOR_COUNT
            } else {
                i18n_key::RDP_DESKTOP_WIDTH_PIXELS
            }));
        }
        if self
            .certificate_sha256
            .as_ref()
            .is_some_and(|pin| !super::certificate_sha256::valid(pin))
        {
            return Err(invalid(i18n_key::RDP_RDP_CERTIFICATE_FINGERPRINT_MUST_CONTAIN_EXACTLY_64_HEXADECIMAL_CHARACTERS));
        }
        if self.shared_folders.len() > rustrdp::MAX_DRIVES {
            return Err(invalid(i18n_key::RDP_SHARE_AT_MOST_16_LOCAL_DIRECTORIES));
        }
        for (index, folder) in self.shared_folders.iter().enumerate() {
            if folder.name.is_empty()
                || folder.name.len() > 7
                || !folder
                    .name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_')
                || self.shared_folders[..index]
                    .iter()
                    .any(|p| p.name.eq_ignore_ascii_case(&folder.name))
                || !folder.path.is_absolute()
            {
                return Err(invalid(
                    i18n_key::RDP_SHARED_DIRECTORY_NAMES_MUST_BE_DISTINCT_1_7_ASCII_LETTERS,
                ));
            }
            validate_path(&folder.path, i18n_key::RDP_SHARED_DIRECTORY)?;
        }
        validate_reference(&self.credential)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RdpSharedFolder {
    pub name: String,
    pub path: PathBuf,
    #[serde(default = "default_read_only_share")]
    pub read_only: bool,
}

impl RdpSharedFolder {
    /// Pick the first free drive alias for a profile or a running desktop.
    pub fn next_name<'a>(
        folders: impl ExactSizeIterator<Item = &'a Self> + Clone,
    ) -> Option<String> {
        if folders.len() >= rustrdp::MAX_DRIVES {
            return None;
        }
        (1..=rustrdp::MAX_DRIVES)
            .map(|index| format!("Local{index}"))
            .find(|name| {
                folders
                    .clone()
                    .all(|folder| !folder.name.eq_ignore_ascii_case(name))
            })
    }
}

pub(crate) fn usb_ids(id: &str) -> Option<(u16, u16)> {
    fn parse(value: &str) -> Option<u16> {
        if value.len() != 4 || !value.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        u16::from_str_radix(value, 16).ok().filter(|&id| id != 0)
    }
    let (vendor, product) = id.split_once(':')?;
    Some((parse(vendor)?, parse(product)?))
}

fn device_list<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Selection {
        Single(String),
        Many(Vec<String>),
    }
    Ok(match Option::<Selection>::deserialize(d)? {
        Some(Selection::Single(one)) => vec![one],
        Some(Selection::Many(many)) => many,
        None => Vec::new(),
    })
}

pub(crate) fn valid_printer(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name.trim() == name
        && !name.starts_with('-')
        && !name.contains(['/', '\\', ':', ','])
        && !name.chars().any(char::is_control)
}

fn valid_devices(devices: &[String], valid: impl Fn(&str) -> bool) -> bool {
    devices.len() <= 16
        && devices
            .iter()
            .enumerate()
            .all(|(i, d)| valid(d) && !devices[..i].iter().any(|v| v.eq_ignore_ascii_case(d)))
}

fn valid_parallel(port: &str) -> bool {
    ["LPT", "/dev/lp", "/dev/usb/lp"].iter().any(|prefix| {
        port.strip_prefix(prefix).is_some_and(|n| {
            n.parse::<u8>()
                .is_ok_and(|v| n == v.to_string() && (*prefix != "LPT" || (1..=9).contains(&v)))
        })
    })
}

fn valid_serial(port: &str) -> bool {
    ["COM", "/dev/ttyUSB", "/dev/ttyACM", "/dev/ttyS"]
        .iter()
        .any(|prefix| {
            port.strip_prefix(prefix).is_some_and(|n| {
                n.parse::<u16>()
                    .is_ok_and(|v| v <= 256 && (v != 0 || *prefix != "COM") && n == v.to_string())
            })
        })
}

fn default_read_only_share() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::{RdpAuthentication, RdpConfig, RdpQuality, RdpRemoteApp};
    use crate::config::CredentialRef;
    use crate::i18n::messages as i18n_key;
    use uuid::Uuid;

    #[test]
    fn rdp_authentication_does_not_fall_back_or_inherit_saved_credentials() {
        let mut rdp = RdpConfig {
            username: "user".into(),
            host: "desktop.example.org".into(),
            ..Default::default()
        };
        let standard = rdp.clone();
        assert_eq!(rdp.security.authentication, RdpAuthentication::Ntlm);
        rdp.security.restricted_admin = true;
        rdp.validate().unwrap();
        assert!(!rdp.same_auth_identity(&standard));
        rdp.security.authentication = RdpAuthentication::Tls;
        assert!(rdp.validate().is_err());
        rdp.security.restricted_admin = false;
        rdp.credential = Some(CredentialRef::new());
        assert!(rdp.validate().is_err());
        rdp.credential = None;
        rdp.username.clear();
        rdp.validate().unwrap();
        let saved = toml::to_string(&rdp).unwrap();
        assert_eq!(toml::from_str::<RdpConfig>(&saved).unwrap(), rdp);
    }

    #[test]
    fn multiport_settings_preserve_existing_profiles_and_reject_unscoped_paths() {
        let decode =
            |s: &str| toml::from_str::<RdpConfig>(&format!("username='user'\n{s}")).unwrap();
        assert_eq!(decode("serial_port='COM5'").serial_ports, ["COM5"]);
        for valid in [
            "printer=true\nprinter_queues=['Office Color','LaserJet']",
            "serial_ports=['COM2','COM4']\nparallel_ports=['LPT1','LPT2']",
            "serial_ports=['/dev/ttyS0','/dev/ttyACM2']\nparallel_ports=['/dev/lp0','/dev/usb/lp1']",
        ] {
            assert!(decode(valid).validate().is_ok());
        }
        for bad in [
            "printer_queues=['Office','office']",
            "printer_queues=['//server/printer']",
            "printer_queues=['-o test']",
            "serial_ports=['COM1','COM1']",
            "parallel_ports=['/dev/tty0']",
            "parallel_ports=['LPT0']",
            "parallel_ports=['/dev/lp0/../tty1']",
            "parallel_ports=['/dev/null']",
            "parallel_ports=['LPT01']",
        ] {
            assert!(decode(bad).validate().is_err(), "{bad}");
        }
    }

    #[test]
    fn rdp_routes_and_peripherals_require_explicit_scoped_settings() {
        let decode =
            |extra: &str| toml::from_str::<RdpConfig>(&format!("username = 'test'\n{extra}"));
        let direct = decode("").unwrap();
        assert!(direct.validate().is_ok());
        for route in [
            "gateway = 'rdg.example:443'",
            "broker_targets = ['desktop.example']",
        ] {
            let routed = decode(route).unwrap();
            assert!(routed.validate().is_ok());
            assert!(!routed.same_auth_identity(&direct));
        }
        for bad in [
            "gateway = 'http://proxy'",
            "broker_targets = ['*']",
            "serial_port = '/etc/passwd'",
            "usb_device = '*'",
            "usb_devices = ['1234:ABcd','1234:abcd']",
            "camera_device = '/dev/video0'",
            "camera_device = ''",
            "portable = true",
            "portable = true\nportable_devices = ['*']",
            "portable_devices = ['/dev/fd/1']",
        ] {
            assert!(decode(bad).unwrap().validate().is_err(), "{bad}");
        }
        assert!(
            decode("usb_device = 'abcd:0123'\nserial_port = 'COM1'")
                .unwrap()
                .validate()
                .is_ok()
        );
        let portable = decode(&format!(
            "portable = true\nportable_devices = ['{}']",
            "aa".repeat(32)
        ))
        .unwrap();
        assert!(portable.validate().is_ok());
        let many = decode("usb_devices = ['abcd:0123','1234:abcd']").unwrap();
        assert!(many.validate().is_ok());
        let selected = decode(&format!(
            "camera = true\ncamera_device = '{}'",
            "af".repeat(32)
        ))
        .unwrap();
        assert!(selected.validate().is_ok());
        assert_eq!(selected.camera_devices, ["af".repeat(32)]);
    }

    #[test]
    fn shared_folder_names_skip_existing_aliases_and_reuse_gaps_up_to_the_drive_limit() {
        let mut folders = Vec::new();
        for n in 1..=16 {
            let name = super::RdpSharedFolder::next_name(folders.iter()).unwrap();
            assert_eq!(name, format!("Local{n}"));
            folders.push(super::RdpSharedFolder {
                path: name.clone().into(),
                name: name.to_ascii_uppercase(),
                read_only: true,
            });
        }
        folders[1].name = "Work".into();
        assert!(super::RdpSharedFolder::next_name(folders.iter()).is_none());
        folders.pop();
        assert_eq!(
            super::RdpSharedFolder::next_name(folders.iter()).as_deref(),
            Some("Local2")
        );
    }

    #[test]
    fn physical_monitor_profiles_preserve_selection_order_and_ignore_single_window_resize() {
        let settings: RdpConfig = toml::from_str("local_monitors = ['side', 'main']").unwrap();
        assert!(!settings.uses_dynamic_resolution());
        assert!(
            toml::to_string(&settings)
                .unwrap()
                .contains(r#"local_monitors = ["side", "main"]"#)
        );
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn file_clipboard_defaults_allow_new_connections_and_preserve_saved_preferences() {
        assert!(RdpConfig::default().clipboard_files);
        let disabled: RdpConfig = toml::from_str("clipboard_files = false").unwrap();
        assert!(!disabled.clipboard_files);
        let legacy: RdpConfig = toml::from_str("host = 'example.test'").unwrap();
        assert_eq!(legacy.clipboard_files, cfg!(target_os = "linux"));
    }

    #[test]
    fn public_sessions_reject_stored_passwords_and_bitmap_persistence() {
        let mut profile = RdpConfig {
            username: "operator".into(),
            ..Default::default()
        };
        profile.session.public_mode = true;
        profile.validate().unwrap();
        profile.persistent_bitmap_cache = true;
        assert!(profile.validate().is_err());
        profile.persistent_bitmap_cache = false;
        profile.credential = Some(CredentialRef::new());
        assert!(profile.validate().is_err());
    }

    #[test]
    fn server_playback_round_trips_and_legacy_booleans_remain_valid() {
        for (value, expected) in [
            ("true", rustrdp::AudioOutput::Client),
            ("false", rustrdp::AudioOutput::Off),
            ("'server'", rustrdp::AudioOutput::Server),
        ] {
            let config: RdpConfig = toml::from_str(&format!("audio_output = {value}")).unwrap();
            assert_eq!(config.audio_output, expected);
            let reopened: RdpConfig = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
            assert_eq!(reopened.audio_output, expected);
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_playback_defaults_preserve_legacy_and_explicit_preferences() {
        assert!(RdpConfig::default().audio_output.local());
        for (settings, enabled) in [
            ("host = 'example.test'", false),
            ("audio_output = false", false),
            ("audio_output = true", true),
        ] {
            let saved: RdpConfig = toml::from_str(settings).unwrap();
            assert_eq!(saved.audio_output.local(), enabled);
            let reopened: RdpConfig = toml::from_str(&toml::to_string(&saved).unwrap()).unwrap();
            assert_eq!(reopened.audio_output.local(), enabled);
        }
    }

    #[test]
    fn background_audio_policy_round_trips_and_respects_manual_mute_and_lock() {
        let old: RdpConfig = toml::from_str("host = 'example.test'").unwrap();
        assert!(!old.mute_audio_in_background);
        assert!(
            !toml::to_string(&old)
                .unwrap()
                .contains("mute_audio_in_background")
        );
        assert!(!old.playback_muted(false, false, false));
        let custom: RdpConfig = toml::from_str("mute_audio_in_background = true").unwrap();
        let saved: RdpConfig = toml::from_str(&toml::to_string(&custom).unwrap()).unwrap();
        assert!(saved.playback_muted(false, false, false));
        assert!(!saved.playback_muted(false, true, false));
        for config in [old, saved] {
            for visible in [false, true] {
                assert!(config.playback_muted(true, visible, false));
                assert!(config.playback_muted(false, visible, true));
            }
        }
    }

    #[test]
    fn automatic_desktop_refresh_preserves_explicit_limits_across_profile_saves() {
        for limit in [30, 60] {
            let mut config: RdpConfig =
                toml::from_str(&format!("username = 'operator'\nmax_fps = {limit}")).unwrap();
            config.validate().unwrap();
            let saved = toml::to_string(&config).unwrap();
            assert!(saved.contains(&format!("max_fps = {limit}")));
            assert_eq!(toml::from_str::<RdpConfig>(&saved).unwrap(), config);
            for quality in [RdpQuality::Clear, RdpQuality::Smooth] {
                config.apply_quality(quality);
                let saved = toml::to_string(&config).unwrap();
                assert!(
                    !saved.contains("max_fps"),
                    "the preset should follow the display"
                );
                let restored: RdpConfig = toml::from_str(&saved).unwrap();
                assert_eq!(restored.quality(), quality);
            }
        }
    }

    #[test]
    fn automatic_refresh_follows_the_display_and_manual_limits_only_reduce_it() {
        let mut config = RdpConfig::default();
        let frame = |hz| std::time::Duration::from_secs(1) / hz;
        assert_eq!(config.frame_interval(None), frame(60));
        for hz in [30, 60, 120, 144] {
            assert_eq!(config.frame_interval(Some(frame(hz))), frame(hz));
        }
        for cap in [30, 60] {
            config.max_fps = Some(cap);
            assert_eq!(
                config.frame_interval(Some(frame(144))),
                frame(u32::from(cap))
            );
            assert_eq!(config.frame_interval(Some(frame(15))), frame(15));
        }
    }

    #[test]
    fn older_profiles_keep_clear_defaults_and_round_trip_custom_preferences() {
        let mut config: RdpConfig = toml::from_str("username = 'operator'").unwrap();
        config.validate().unwrap();
        assert_eq!(config.quality(), RdpQuality::Clear);
        assert_eq!(config.desktop_scale, None);
        assert_eq!(config.keepalive_secs, 30);
        assert!(!config.prevent_idle);
        assert!(config.uses_dynamic_resolution());
        config.color_depth = 16;
        config.desktop_scale = Some(175);
        config.max_fps = Some(30);
        config.allow_lossy_bitmaps = true;
        config.compression = false;
        config.keepalive_secs = 45;
        config.prevent_idle = true;
        config.validate().unwrap();
        assert_eq!(config.quality(), RdpQuality::Custom);
        let encoded = toml::to_string(&config).unwrap();
        let decoded: RdpConfig = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded, config);
    }

    #[test]
    fn keepalive_can_be_disabled_and_invalid_intervals_identify_the_field() {
        let valid = RdpConfig {
            username: "operator".into(),
            ..RdpConfig::default()
        };
        for seconds in [0, 1, 30, 3600] {
            let config = RdpConfig {
                keepalive_secs: seconds,
                ..valid.clone()
            };
            config.validate().unwrap();
            let decoded: RdpConfig = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
            assert_eq!(decoded.keepalive_secs, seconds);
            assert!(valid.same_auth_identity(&decoded));
        }
        for seconds in [3601, u64::MAX] {
            let error = RdpConfig {
                keepalive_secs: seconds,
                ..valid.clone()
            }
            .validate()
            .unwrap_err();
            assert!(matches!(
                error,
                crate::config::ConfigError::FieldValidation {
                    field: i18n_key::RDP_NETWORK_KEEPALIVE_SECONDS,
                    ..
                }
            ));
        }
    }

    #[test]
    fn quality_presets_derive_from_preferences_without_changing_display_layout() {
        let mut config = RdpConfig {
            username: "operator".into(),
            width: 1920,
            height: 1080,
            desktop_scale: Some(150),
            monitor_count: 2,
            ..RdpConfig::default()
        };
        config.validate().unwrap();
        assert!(!config.uses_dynamic_resolution());
        config.apply_quality(RdpQuality::Bandwidth);
        assert_eq!(config.quality(), RdpQuality::Bandwidth);
        assert_eq!(config.color_depth, 32);
        assert_eq!(config.max_fps, Some(30));
        assert!(config.allow_lossy_bitmaps);
        assert!(config.compression);
        assert_eq!((config.width, config.height), (1920, 1080));
        assert_eq!(config.desktop_scale, Some(150));
        assert_eq!(config.monitor_count, 2);
        config.apply_quality(RdpQuality::Smooth);
        assert_eq!(config.quality(), RdpQuality::Smooth);
        assert_eq!(config.max_fps, None);
        assert!(config.allow_lossy_bitmaps);
        assert_eq!((config.width, config.height), (1920, 1080));
        assert_eq!(config.desktop_scale, Some(150));
        assert_eq!(config.monitor_count, 2);
        config.color_depth = 16;
        assert_eq!(config.quality(), RdpQuality::Custom);
        let custom = config.clone();
        config.apply_quality(RdpQuality::Custom);
        assert_eq!(config, custom);
        config.apply_quality(RdpQuality::Clear);
        assert_eq!(config.quality(), RdpQuality::Clear);
        assert!(!config.allow_lossy_bitmaps);
        assert_eq!(config.max_fps, None);
        config.compression = false;
        assert_eq!(config.quality(), RdpQuality::Custom);
    }

    #[test]
    fn invalid_display_preferences_identify_the_corresponding_form_field() {
        let valid = RdpConfig {
            username: "operator".into(),
            ..RdpConfig::default()
        };
        for color_depth in [8, 15, 16, 24, 32] {
            RdpConfig {
                color_depth,
                ..valid.clone()
            }
            .validate()
            .unwrap();
        }
        for color_depth in [0, 4, 17, 48] {
            let error = RdpConfig {
                color_depth,
                ..valid.clone()
            }
            .validate()
            .unwrap_err();
            assert_eq!(error.field(), Some(i18n_key::RDP_COLOR_DEPTH));
        }
        for desktop_scale in [0, 99, 501] {
            let error = RdpConfig {
                desktop_scale: Some(desktop_scale),
                ..valid.clone()
            }
            .validate()
            .unwrap_err();
            assert_eq!(error.field(), Some(i18n_key::RDP_REMOTE_DESKTOP_SCALING));
        }
        for max_fps in [0, 29, 31, 59, 61] {
            let error = RdpConfig {
                max_fps: Some(max_fps),
                ..valid.clone()
            }
            .validate()
            .unwrap_err();
            assert_eq!(error.field(), Some(i18n_key::RDP_LOCAL_REFRESH_LIMIT));
        }
        for desktop_scale in [None, Some(100), Some(175), Some(500)] {
            RdpConfig {
                desktop_scale,
                color_depth: 16,
                max_fps: Some(30),
                ..valid.clone()
            }
            .validate()
            .unwrap();
        }
    }

    #[test]
    fn rdp_validation_checks_identity_resolution_timeout_and_trust() {
        let valid = RdpConfig {
            username: "operator".into(),
            ..RdpConfig::default()
        };
        valid.validate().unwrap();
        assert!(RdpConfig::default().validate().is_err());
        for invalid in [
            RdpConfig {
                host: "rdp://user:password@host".into(),
                ..valid.clone()
            },
            RdpConfig {
                port: 0,
                ..valid.clone()
            },
            RdpConfig {
                username: " \t".into(),
                ..valid.clone()
            },
            RdpConfig {
                username: "bad\nuser".into(),
                ..valid.clone()
            },
            RdpConfig {
                domain: Some(String::new()),
                ..valid.clone()
            },
            RdpConfig {
                domain: Some("bad\ndomain".into()),
                ..valid.clone()
            },
            RdpConfig {
                width: 319,
                ..valid.clone()
            },
            RdpConfig {
                width: 8193,
                ..valid.clone()
            },
            RdpConfig {
                height: 199,
                ..valid.clone()
            },
            RdpConfig {
                width: 3000,
                height: 8193,
                ..valid.clone()
            },
            RdpConfig {
                timeout_secs: 0,
                ..valid.clone()
            },
            RdpConfig {
                timeout_secs: 601,
                ..valid.clone()
            },
            RdpConfig {
                credential: Some(CredentialRef(Uuid::nil())),
                ..valid.clone()
            },
            RdpConfig {
                certificate_sha256: Some("ab".repeat(31)),
                ..valid.clone()
            },
            RdpConfig {
                certificate_sha256: Some("xy".repeat(32)),
                ..valid.clone()
            },
        ] {
            assert!(invalid.validate().is_err());
        }
        RdpConfig {
            host: "[::1]".into(),
            width: 3840,
            height: 2160,
            ..valid
        }
        .validate()
        .unwrap();
    }

    #[test]
    fn fixed_desktops_support_native_ultrawide_and_rotated_displays_within_the_frame_budget() {
        let single = RdpConfig {
            username: "operator".into(),
            width: 2160,
            height: 3840,
            dynamic_resolution: false,
            ..Default::default()
        };
        for (width, height, monitor_count) in [
            (5120, 1440, 1),
            (5120, 2880, 1),
            (2880, 5120, 1),
            (7680, 4320, 1),
            (4096, 8192, 1),
            (2160, 3840, 3),
            (2160, 3840, 4),
            (3840, 2160, 3),
            (1920, 1080, 16),
        ] {
            RdpConfig {
                width,
                height,
                monitor_count,
                ..single.clone()
            }
            .validate()
            .unwrap();
        }
        for (width, height, monitor_count) in [
            (8192, 4097, 1),
            (4097, 8192, 1),
            (4096, 2160, 4),
            (8192, 200, 4),
            (1280, 720, 17),
            (2048, 720, 16),
            (1920, 1200, 16),
        ] {
            assert!(
                RdpConfig {
                    width,
                    height,
                    monitor_count,
                    ..single.clone()
                }
                .validate()
                .is_err()
            );
        }
    }
    #[test]
    fn remote_app_profiles_round_trip_without_changing_authentication_identity() {
        let desktop = RdpConfig {
            username: "operator".into(),
            ..Default::default()
        };
        let application = RdpConfig {
            remote_app: Some(RdpRemoteApp {
                program: "||notepad".into(),
                arguments: "文档.txt".into(),
                working_directory: "C:\\Docs".into(),
            }),
            ..desktop.clone()
        };
        application.validate().unwrap();
        RdpConfig {
            width: 3840,
            monitor_count: 4,
            ..application.clone()
        }
        .validate()
        .unwrap();
        assert!(application.same_auth_identity(&desktop));
        assert!(!application.uses_dynamic_resolution());
        let serialized = serde_json::to_string(&application).unwrap();
        assert_eq!(
            serde_json::from_str::<RdpConfig>(&serialized).unwrap(),
            application
        );
        assert!(
            serde_json::from_str::<RdpConfig>("{}")
                .unwrap()
                .remote_app
                .is_none()
        );
    }

    #[test]
    fn remote_app_uses_utf16_limits_and_rejects_empty_programs() {
        for program in [
            String::new(),
            " ".into(),
            "||name\0extra".into(),
            "😀".repeat(131),
        ] {
            let config = RdpConfig {
                remote_app: Some(RdpRemoteApp {
                    program,
                    ..Default::default()
                }),
                ..Default::default()
            };
            assert!(config.validate().is_err());
        }
        let app = RdpRemoteApp {
            program: "||app".into(),
            arguments: "😀".repeat(4000),
            ..Default::default()
        };
        app.validate().unwrap();
        assert!(
            RdpRemoteApp {
                arguments: "😀".repeat(4001),
                ..app
            }
            .validate()
            .is_err()
        );
    }
}
