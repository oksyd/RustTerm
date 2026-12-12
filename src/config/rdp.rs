use crate::i18n::messages as i18n_key;

use super::credentials::{CredentialRef, validate_reference};
use super::{Result, invalid, known_hosts, validate_path, validate_text};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Remote desktop settings. Passwords are stored separately in the OS vault.
/// A certificate pin is created only after explicitly trusting a server certificate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RdpConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub broker_targets: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub persistent_bitmap_cache: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub printer: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub smart_card: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub camera: bool,
    /// Host-local opaque identifier. A missing explicit device never selects another camera.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera_device: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub webauthn: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usb_device: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial_port: Option<String>,
    pub host: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vpn: Option<super::CstpGateway>,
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
    pub max_fps: u16,
    pub allow_lossy_bitmaps: bool,
    pub compression: bool,
    pub clipboard: bool,
    // Older Windows profiles without this setting shared text and images only.
    #[cfg_attr(windows, serde(default))]
    pub clipboard_files: bool,
    // Preserve the previous Windows default for profiles without an audio preference.
    #[cfg_attr(windows, serde(default))]
    pub audio_output: bool,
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
            gateway: None,
            broker_targets: Vec::new(),
            persistent_bitmap_cache: false,
            printer: false,
            smart_card: false,
            camera: false,
            camera_device: None,
            webauthn: false,
            usb_device: None,
            serial_port: None,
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
            max_fps: 60,
            allow_lossy_bitmaps: false,
            compression: true,
            clipboard: true,
            clipboard_files: Self::SUPPORTS_CLIPBOARD_FILES,
            audio_output: cfg!(any(target_os = "linux", windows)),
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
    /// Per-axis limit shared by saved profiles, viewport resizing and the decoder.
    pub const MAX_DESKTOP_AXIS: u16 = 8192;
    /// Pixel budget for one complete desktop, including all its monitors.
    pub const MAX_DESKTOP_PIXELS: usize = 33_554_432;

    pub const CAN_RECEIVE_CLIPBOARD_FILES: bool = Self::SUPPORTS_CLIPBOARD_FILES;
    pub const SUPPORTS_CLIPBOARD_FILES: bool = cfg!(any(target_os = "linux", windows));

    pub fn playback_muted(&self, manually_muted: bool, pane_visible: bool, locked: bool) -> bool {
        locked || manually_muted || (self.mute_audio_in_background && !pane_visible)
    }

    pub fn quality(&self) -> RdpQuality {
        match (
            self.color_depth,
            self.max_fps,
            self.allow_lossy_bitmaps,
            self.compression,
        ) {
            (32, 60, false, true) => RdpQuality::Clear,
            (32, 60, true, true) => RdpQuality::Smooth,
            (32, 30, true, true) => RdpQuality::Bandwidth,
            _ => RdpQuality::Custom,
        }
    }

    pub fn apply_quality(&mut self, quality: RdpQuality) {
        let (max_fps, allow_lossy_bitmaps) = match quality {
            RdpQuality::Clear => (60, false),
            RdpQuality::Smooth => (60, true),
            RdpQuality::Bandwidth => (30, true),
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

    pub fn supports_window_resize(&self) -> bool {
        self.remote_app.is_none() && self.local_monitors.is_none() && self.monitor_count == 1
    }

    /// Independent width and height limits. Their product is also bounded by
    /// [`Self::MAX_DESKTOP_PIXELS`] for both landscape and portrait viewports.
    pub const fn max_monitor_size(_portrait: bool) -> (u16, u16) {
        (Self::MAX_DESKTOP_AXIS, Self::MAX_DESKTOP_AXIS)
    }

    pub fn same_server(&self, other: &Self) -> bool {
        super::CstpGateway::same_route(self.vpn.as_ref(), other.vpn.as_ref())
            && self.gateway == other.gateway
            && self.broker_targets == other.broker_targets
            && self.host == other.host
            && self.port == other.port
            && self.ssh_profile == other.ssh_profile
    }

    /// Presentation preferences and rotating vault references do not change identity.
    pub fn same_auth_identity(&self, other: &Self) -> bool {
        self.same_server(other) && self.username == other.username && self.domain == other.domain
    }

    pub fn validate(&self) -> Result<()> {
        if let Some(gateway) = &self.gateway
            && (self.vpn.is_some()
                || self.ssh_profile.is_some()
                || !crate::rdp::validate_gateway(gateway))
        {
            return Err(invalid(i18n_key::RDP_GATEWAY_INVALID).at_field(i18n_key::RDP_GATEWAY));
        }
        if self.broker_targets.len() > 64
            || self
                .broker_targets
                .iter()
                .any(|host| !crate::rdp::validate_broker_target(host))
        {
            return Err(
                invalid(i18n_key::RDP_BROKER_INVALID).at_field(i18n_key::RDP_BROKER_TARGETS)
            );
        }
        if self.camera_device.as_ref().is_some_and(|id| {
            id.len() != 64 || !id.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        }) {
            return Err(invalid(i18n_key::RDP_CAMERA_INVALID).at_field(i18n_key::RDP_CAMERA));
        }
        if self
            .usb_device
            .as_ref()
            .is_some_and(|id| usb_ids(id).is_none())
        {
            return Err(invalid(i18n_key::RDP_USB_INVALID).at_field(i18n_key::RDP_USB_DEVICE));
        }
        if self
            .serial_port
            .as_ref()
            .is_some_and(|port| !valid_serial(port))
        {
            return Err(invalid(i18n_key::RDP_SERIAL_INVALID).at_field(i18n_key::RDP_SERIAL_PORT));
        }
        if let Some(vpn) = &self.vpn {
            vpn.validate()?;
            if self.ssh_profile.is_some() {
                return Err(invalid(i18n_key::CONNECTIONS_VPN_ROUTE_CONFLICT));
            }
        }
        if self.ssh_profile.is_some_and(|id| id.is_nil()) {
            return Err(invalid(i18n_key::CONNECTIONS_INVALID_SSH_ROUTE));
        }
        if let Some(displays) = &self.local_monitors
            && (displays.len() > 16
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
        validate_text(&self.username, 255, i18n_key::RDP_RDP_USERNAME)
            .map_err(|error| error.at_field(i18n_key::WORKSPACE_USERNAME))?;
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
        if !matches!(self.color_depth, 16 | 32) {
            return Err(invalid(i18n_key::RDP_RDP_COLOR_DEPTH_MUST_BE_16_OR_32_BITS)
                .at_field(i18n_key::RDP_COLOR_DEPTH));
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
        if !matches!(self.max_fps, 30 | 60) {
            return Err(
                invalid(i18n_key::RDP_RDP_LOCAL_REFRESH_LIMIT_MUST_BE_30_OR_60_FPS)
                    .at_field(i18n_key::RDP_LOCAL_REFRESH_LIMIT),
            );
        }
        let monitor_count = if self.remote_app.is_some() {
            1
        } else {
            self.monitor_count
        };
        let (max_width, max_height) = if self.remote_app.is_some() {
            (3840, 2160)
        } else {
            (Self::MAX_DESKTOP_AXIS, Self::MAX_DESKTOP_AXIS)
        };
        let valid_width = (320..=max_width).contains(&self.width);
        let valid_height = (200..=max_height).contains(&self.height);
        if !valid_width
            || !valid_height
            || !(1..=4).contains(&self.monitor_count)
            || (monitor_count > 1 && !self.width.is_multiple_of(2))
            || u32::from(self.width) * u32::from(monitor_count) > u32::from(Self::MAX_DESKTOP_AXIS)
            || usize::from(self.width) * usize::from(self.height) * usize::from(monitor_count)
                > Self::MAX_DESKTOP_PIXELS
        {
            let message = if self.remote_app.is_some() && (!valid_width || !valid_height) {
                i18n_key::RDP_REMOTE_APP_RESOLUTION_LIMITS
            } else {
                i18n_key::RDP_DESKTOP_LAYOUT_LIMITS
            };
            return Err(invalid(message).at_field(if !valid_width {
                i18n_key::RDP_DESKTOP_WIDTH_PIXELS
            } else if !valid_height {
                i18n_key::RDP_DESKTOP_HEIGHT_PIXELS
            } else if !(1..=4).contains(&self.monitor_count) {
                i18n_key::RDP_REMOTE_MONITORS_1_4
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
    use super::{RdpConfig, RdpQuality, RdpRemoteApp};
    use crate::config::CredentialRef;
    use crate::i18n::messages as i18n_key;
    use uuid::Uuid;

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
            "camera_device = '/dev/video0'",
            "camera_device = ''",
        ] {
            assert!(decode(bad).unwrap().validate().is_err(), "{bad}");
        }
        assert!(
            decode("usb_device = 'abcd:0123'\nserial_port = 'COM1'")
                .unwrap()
                .validate()
                .is_ok()
        );
        let selected = decode(&format!(
            "camera = true\ncamera_device = '{}'",
            "af".repeat(32)
        ))
        .unwrap();
        assert!(selected.validate().is_ok());
        assert_eq!(selected.camera_device, Some("af".repeat(32)));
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

    #[cfg(windows)]
    #[test]
    fn windows_playback_defaults_preserve_legacy_and_explicit_preferences() {
        assert!(RdpConfig::default().audio_output);
        for (settings, enabled) in [
            ("host = 'example.test'", false),
            ("audio_output = false", false),
            ("audio_output = true", true),
        ] {
            let saved: RdpConfig = toml::from_str(settings).unwrap();
            assert_eq!(saved.audio_output, enabled);
            let reopened: RdpConfig = toml::from_str(&toml::to_string(&saved).unwrap()).unwrap();
            assert_eq!(reopened.audio_output, enabled);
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
        config.max_fps = 30;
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
        assert_eq!(config.max_fps, 30);
        assert!(config.allow_lossy_bitmaps);
        assert!(config.compression);
        assert_eq!((config.width, config.height), (1920, 1080));
        assert_eq!(config.desktop_scale, Some(150));
        assert_eq!(config.monitor_count, 2);
        config.apply_quality(RdpQuality::Smooth);
        assert_eq!(config.quality(), RdpQuality::Smooth);
        assert_eq!(config.max_fps, 60);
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
        assert_eq!(config.max_fps, 60);
        config.compression = false;
        assert_eq!(config.quality(), RdpQuality::Custom);
    }

    #[test]
    fn invalid_display_preferences_identify_the_corresponding_form_field() {
        let valid = RdpConfig {
            username: "operator".into(),
            ..RdpConfig::default()
        };
        for color_depth in [0, 8, 24, 48] {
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
                max_fps,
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
                max_fps: 30,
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
        for (width, height, monitor_count) in [(8192, 4097, 1), (4097, 8192, 1), (2160, 3840, 4)] {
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
