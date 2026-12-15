//! Desktop preferences that can also be represented by Microsoft .rdp files.
use super::*;

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RdpShortcuts {
    Local,
    #[default]
    Remote,
    Fullscreen,
}

impl RdpShortcuts {
    pub fn redirect(self, fullscreen: bool) -> bool {
        self == Self::Remote || self == Self::Fullscreen && fullscreen
    }
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RdpKeyboard {
    #[default]
    Server,
    Local,
    Layout(u32),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RdpSession {
    /// MS-RDPEPS target selector. These values are sent before TLS.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preconnection_id: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preconnection_blob: Option<String>,
    pub keyboard: RdpKeyboard,
    pub shortcuts: RdpShortcuts,
    pub admin: bool,
    pub public_mode: bool,
    pub graphics_qoe: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub multiparty: bool,
    pub fullscreen: bool,
    pub alternate_shell: String,
    pub working_directory: String,
    pub wallpaper: bool,
    pub show_window_contents: bool,
    pub menu_animations: bool,
    pub themes: bool,
    pub cursor_shadow: bool,
    pub cursor_settings: bool,
    pub font_smoothing: bool,
}

impl Default for RdpSession {
    fn default() -> Self {
        let defaults = rustrdp::DesktopOptions::default();
        Self {
            preconnection_id: None,
            preconnection_blob: None,
            keyboard: Default::default(),
            shortcuts: Default::default(),
            admin: false,
            public_mode: false,
            graphics_qoe: false,
            multiparty: false,
            fullscreen: false,
            alternate_shell: String::new(),
            working_directory: String::new(),
            wallpaper: defaults.wallpaper,
            show_window_contents: defaults.show_window_contents,
            menu_animations: defaults.menu_animations,
            themes: defaults.themes,
            cursor_shadow: defaults.cursor_shadow,
            cursor_settings: defaults.cursor_settings,
            font_smoothing: defaults.font_smoothing,
        }
    }
}

impl RdpSession {
    #[cfg(feature = "rdp-enterprise")]
    pub(crate) fn preconnection(&self) -> rustrdp::Result<Option<Vec<u8>>> {
        if self.preconnection_id.is_none() && self.preconnection_blob.is_none() {
            return Ok(None);
        }
        rustrdp::connection::preconnection_pdu(
            self.preconnection_id.unwrap_or(0),
            self.preconnection_blob.as_deref(),
        )
        .map(Some)
    }

    pub(super) fn is_default(&self) -> bool {
        self == &Self::default()
    }
    pub(crate) fn desktop(&self, local: rustrdp::KeyboardLayout) -> rustrdp::DesktopOptions {
        let keyboard = match self.keyboard {
            RdpKeyboard::Local => local,
            RdpKeyboard::Server => Default::default(),
            RdpKeyboard::Layout(layout) => rustrdp::KeyboardLayout {
                layout,
                language: layout as u16,
                ..Default::default()
            },
        };
        rustrdp::DesktopOptions {
            keyboard,
            admin: self.admin,
            alternate_shell: self.alternate_shell.clone(),
            working_directory: self.working_directory.clone(),
            wallpaper: self.wallpaper,
            show_window_contents: self.show_window_contents,
            menu_animations: self.menu_animations,
            themes: self.themes,
            cursor_shadow: self.cursor_shadow,
            cursor_settings: self.cursor_settings,
            font_smoothing: self.font_smoothing,
        }
    }

    pub(super) fn validate(&self, remote_app: bool) -> Result<()> {
        self.desktop(Default::default())
            .validate(remote_app)
            .map_err(|_| {
                invalid(i18n_key::RDP_STARTUP_INVALID).at_field(i18n_key::RDP_STARTUP_PROGRAM)
            })
    }
}

// Preserve the on-disk booleans of existing profiles, including Windows
// profiles saved before local playback became available.
pub(super) mod audio_output {
    use rustrdp::AudioOutput;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    #[derive(Serialize, Deserialize)]
    #[serde(untagged)]
    enum Setting {
        Local(bool),
        Remote(Server),
    }
    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "lowercase")]
    enum Server {
        Server,
    }
    pub fn serialize<S: Serializer>(value: &AudioOutput, s: S) -> Result<S::Ok, S::Error> {
        match value {
            AudioOutput::Server => Setting::Remote(Server::Server),
            _ => Setting::Local(value.local()),
        }
        .serialize(s)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<AudioOutput, D::Error> {
        Ok(match Setting::deserialize(d)? {
            Setting::Local(local) => local.into(),
            Setting::Remote(_) => AudioOutput::Server,
        })
    }
}
