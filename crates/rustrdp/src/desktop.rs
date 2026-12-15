//! Display and input preferences shared across handshake PDUs.
use crate::{Error, Result};

/// Playback destination. Microphone redirection is independently negotiated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AudioOutput {
    /// Neither redirect nor play audio at the server.
    #[default]
    Off,
    /// Redirect sound through MS-RDPEA.
    Client,
    /// Request playback at the server console.
    Server,
}
impl AudioOutput {
    /// Whether to create a client playback device.
    pub fn local(self) -> bool {
        self == Self::Client
    }
}
impl From<bool> for AudioOutput {
    fn from(enabled: bool) -> Self {
        if enabled { Self::Client } else { Self::Off }
    }
}

/// Keyboard identification in the Core, Input and Info PDUs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyboardLayout {
    /// Windows input locale identifier. Zero preserves the server user's preference.
    pub layout: u32,
    /// Active language ID in the low word of the Unicode Info Packet code page.
    pub language: u16,
    /// Keyboard type as returned by GetKeyboardType(0).
    pub kind: u32,
    /// OEM keyboard subtype.
    pub subtype: u32,
    /// Number of function keys.
    pub function_keys: u32,
}
impl Default for KeyboardLayout {
    fn default() -> Self {
        Self {
            layout: 0,
            language: 0,
            kind: 4,
            subtype: 0,
            function_keys: 12,
        }
    }
}
impl KeyboardLayout {
    pub(crate) fn hardware(self) -> [u8; 12] {
        let mut bytes = [0; 12];
        for (out, value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip([
            self.kind,
            self.subtype,
            self.function_keys,
        ]) {
            out.copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }
}

/// Desktop effects, keyboard and an optional server-side shell. These are
/// preferences. Servers may override them according to policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopOptions {
    /// Keyboard identification for the initial session.
    pub keyboard: KeyboardLayout,
    /// Request the administrative session using a valid zero cluster session ID.
    pub admin: bool,
    /// Command line for an ordinary desktop. Never used for RemoteApp.
    pub alternate_shell: String,
    /// Working directory of the alternate shell.
    pub working_directory: String,
    /// Permit wallpaper.
    pub wallpaper: bool,
    /// Permit dragging full windows instead of outlines.
    pub show_window_contents: bool,
    /// Permit menu animation.
    pub menu_animations: bool,
    /// Permit visual themes.
    pub themes: bool,
    /// Permit cursor shadows.
    pub cursor_shadow: bool,
    /// Permit the server's cursor blinking settings.
    pub cursor_settings: bool,
    /// Request font smoothing.
    pub font_smoothing: bool,
}
impl Default for DesktopOptions {
    fn default() -> Self {
        Self {
            keyboard: Default::default(),
            admin: false,
            alternate_shell: String::new(),
            working_directory: String::new(),
            wallpaper: true,
            show_window_contents: true,
            menu_animations: true,
            themes: true,
            cursor_shadow: true,
            cursor_settings: true,
            font_smoothing: true,
        }
    }
}
impl DesktopOptions {
    pub(crate) fn performance_flags(&self) -> u32 {
        u32::from(!self.wallpaper)
            | (u32::from(!self.show_window_contents) << 1)
            | (u32::from(!self.menu_animations) << 2)
            | (u32::from(!self.themes) << 3)
            | (u32::from(!self.cursor_shadow) << 5)
            | (u32::from(!self.cursor_settings) << 6)
            | (u32::from(self.font_smoothing) << 7)
    }

    /// Check the TS_INFO_PACKET string lengths and prevent a second launch path
    /// for RemoteApp.
    pub fn validate(&self, remote_app: bool) -> Result<()> {
        if !self.working_directory.is_empty() && self.alternate_shell.is_empty()
            || remote_app && !self.alternate_shell.is_empty()
        {
            return Err(Error::Invalid("alternate shell and working directory"));
        }
        for path in [&self.alternate_shell, &self.working_directory] {
            if path.encode_utf16().count() > 255 || path.chars().any(char::is_control) {
                return Err(Error::Invalid("alternate shell or working directory"));
            }
        }
        Ok(())
    }
}
