use crate::i18n::messages as i18n_key;

mod shortcuts;
pub use shortcuts::{ShortcutAction, ShortcutChord, Shortcuts};
mod theme;
pub use theme::{AppTheme, Theme};

use super::{Result, invalid, validate_text};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppLockConfig {
    pub password_hash: Option<String>,
    pub idle_minutes: u32,
}

impl AppLockConfig {
    pub fn validate(&self) -> Result<()> {
        if self.idle_minutes > 1440 || (self.password_hash.is_none() && self.idle_minutes != 0) {
            return Err(invalid(
                i18n_key::SETTINGS_INVALID_APPLICATION_LOCK_SETTINGS,
            ));
        }
        if let Some(hash) = &self.password_hash {
            crate::app_lock::validate(hash)
                .map_err(|_| invalid(i18n_key::SETTINGS_INVALID_APPLICATION_LOCK_SETTINGS))?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabSwitchOrder {
    #[default]
    TabBar,
    RecentlyUsed,
}

impl TabSwitchOrder {
    fn is_tab_bar(&self) -> bool {
        *self == Self::TabBar
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuickOpenOrder {
    #[default]
    RecentlyUsed,
    ConnectionList,
}

impl QuickOpenOrder {
    fn is_recently_used(&self) -> bool {
        *self == Self::RecentlyUsed
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SftpIconTheme {
    #[default]
    #[serde(rename = "rustterm")]
    RustTerm,
    #[serde(rename = "vscode_seti")]
    VsCodeSeti,
    #[serde(rename = "jetbrains")]
    JetBrains,
}

impl SftpIconTheme {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

fn default_delimiters(value: &str) -> bool {
    value == crate::terminal::default_word_delimiters()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default = "Settings::persisted_defaults", deny_unknown_fields)]
pub struct Settings {
    #[serde(skip_serializing_if = "Shortcuts::is_default")]
    pub shortcuts: Shortcuts,
    #[serde(skip_serializing_if = "TabSwitchOrder::is_tab_bar")]
    pub tab_switch_order: TabSwitchOrder,
    #[serde(skip_serializing_if = "QuickOpenOrder::is_recently_used")]
    pub quick_open_order: QuickOpenOrder,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub sftp_follow_directory: bool,
    #[serde(skip_serializing_if = "SftpIconTheme::is_default")]
    pub sftp_icon_theme: SftpIconTheme,
    #[serde(skip_serializing_if = "default_delimiters")]
    pub word_delimiters: String,
    pub restore_workspace: bool,
    pub auto_reconnect: bool,
    pub status_bar_monitoring: bool,
    pub check_updates: bool,
    // Profiles saved before automatic ZIP downloads only opted into update checks.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_download_portable_updates: bool,
    pub update_proxy: String,
    pub language: crate::i18n::Language,
    pub app_theme: AppTheme,
    pub font_family: String,
    pub font_size: f32,
    /// Cell height multiplier, shared by rendering and pointer/IME positioning.
    pub line_height: f32,
    pub line_numbers: bool,
    pub line_timestamps: bool,
    pub cache_command_output: bool,
    pub highlight: bool,
    pub highlight_selection_matches: bool,
    pub history_lines: usize,
    pub history_bytes: usize,
    pub global_history_bytes: usize,
    pub confirm_multiline_paste: bool,
    pub window_width: f32,
    pub window_height: f32,
    pub sidebar_visible: bool,
    pub sidebar_connection_details: bool,
    pub sidebar_width: f32,
    pub files_width: f32,
    pub theme: Theme,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            shortcuts: Shortcuts::default(),
            language: crate::i18n::Language::System,
            app_theme: AppTheme::default(),
            tab_switch_order: TabSwitchOrder::default(),
            quick_open_order: QuickOpenOrder::default(),
            sftp_follow_directory: false,
            sftp_icon_theme: SftpIconTheme::default(),
            word_delimiters: crate::terminal::default_word_delimiters(),
            restore_workspace: true,
            auto_reconnect: true,
            status_bar_monitoring: false,
            check_updates: true,
            auto_download_portable_updates: cfg!(all(windows, target_arch = "x86_64")),
            update_proxy: String::new(),
            #[cfg(windows)]
            font_family: "Consolas".into(),
            #[cfg(not(windows))]
            font_family: "DejaVu Sans Mono".into(),
            font_size: 13.,
            line_height: 1.6,
            line_numbers: false,
            line_timestamps: true,
            cache_command_output: true,
            highlight: true,
            highlight_selection_matches: true,
            history_lines: 50_000,
            history_bytes: 64 * 1024 * 1024,
            global_history_bytes: 512 * 1024 * 1024,
            confirm_multiline_paste: true,
            window_width: 1100.,
            window_height: 740.,
            sidebar_visible: true,
            sidebar_connection_details: true,
            sidebar_width: 300.,
            files_width: 384.,
            theme: Theme::default(),
        }
    }
}

impl Settings {
    // Profiles saved before the sampling preference existed used automatic monitoring.
    pub(super) fn persisted_defaults() -> Self {
        Self {
            status_bar_monitoring: true,
            ..Self::default()
        }
    }

    fn validate_terminal(&self) -> Result<()> {
        use i18n_key::*;
        validate_text(&self.font_family, 256, CONNECTIONS_FONT_FAMILY)
            .map_err(|error| error.at_field(WORKSPACE_MONOSPACE_FONT))?;
        if !(8.0..=40.0).contains(&self.font_size) {
            return Err(invalid(SETTINGS_FONT_SIZE_RANGE).at_field(WORKSPACE_FONT_SIZE));
        }
        if !(1.0..=3.0).contains(&self.line_height) {
            return Err(
                invalid(SETTINGS_LINE_HEIGHT_RANGE).at_field(WORKSPACE_LINE_HEIGHT_MULTIPLIER)
            );
        }
        if !crate::terminal::valid_word_delimiters(&self.word_delimiters) {
            return Err(
                invalid(SETTINGS_WORD_DELIMITERS_INVALID).at_field(SETTINGS_WORD_DELIMITERS)
            );
        }
        if self.history_lines > 1_000_000 {
            return Err(
                invalid(SETTINGS_HISTORY_LINES_RANGE).at_field(WORKSPACE_HISTORY_LINE_LIMIT)
            );
        }
        if !(1024..=8 * 1024 * 1024 * 1024).contains(&self.history_bytes) {
            return Err(
                invalid(SETTINGS_PANE_HISTORY_RANGE).at_field(WORKSPACE_HISTORY_PER_PANE_MIB)
            );
        }
        if self.global_history_bytes < self.history_bytes {
            return Err(
                invalid(CONNECTIONS_THE_GLOBAL_HISTORY_BUDGET_MUST_BE_AT_LEAST_THE_PER)
                    .at_field(WORKSPACE_GLOBAL_HISTORY_MIB),
            );
        }
        if self.global_history_bytes > 64 * 1024 * 1024 * 1024 {
            return Err(
                invalid(SETTINGS_GLOBAL_HISTORY_RANGE).at_field(WORKSPACE_GLOBAL_HISTORY_MIB)
            );
        }
        self.theme.validate()
    }

    /// Initial panel sizes for new windows. Live resizing only updates local window state.
    pub fn panel_defaults(&self) -> super::WindowPanels {
        super::WindowPanels {
            sidebar_visible: self.sidebar_visible,
            sidebar_width: self.sidebar_width,
            files_width: self.files_width,
        }
    }

    pub fn validate(&self) -> Result<()> {
        self.validate_terminal()?;
        crate::update::validate_proxy(&self.update_proxy).map_err(|_| {
            invalid(i18n_key::UPDATES_INVALID_PROXY).at_field(i18n_key::UPDATES_PROXY)
        })?;
        if !(480.0..=16384.0).contains(&self.window_width)
            || !(300.0..=16384.0).contains(&self.window_height)
        {
            return Err(invalid(
                i18n_key::CONNECTIONS_WINDOW_DIMENSIONS_ARE_OUT_OF_RANGE,
            ));
        }
        if !self.panel_defaults().valid() {
            return Err(invalid(i18n_key::WORKSPACE_PANEL_WIDTHS_ARE_OUT_OF_RANGE));
        }
        self.shortcuts.validate()
    }
}

#[cfg(test)]
mod tests {
    use super::{AppTheme, Settings};

    #[test]
    fn invalid_preferences_identify_the_field_to_correct() {
        use super::i18n_key::*;
        for (setting, field) in [
            ("font_family = ''", WORKSPACE_MONOSPACE_FONT),
            ("font_size = 41", WORKSPACE_FONT_SIZE),
            ("line_height = 0.5", WORKSPACE_LINE_HEIGHT_MULTIPLIER),
            ("history_lines = 1000001", WORKSPACE_HISTORY_LINE_LIMIT),
            ("history_bytes = 100", WORKSPACE_HISTORY_PER_PANE_MIB),
            ("global_history_bytes = 2048", WORKSPACE_GLOBAL_HISTORY_MIB),
            (
                "global_history_bytes = 68719476737",
                WORKSPACE_GLOBAL_HISTORY_MIB,
            ),
            ("word_delimiters = '\t'", SETTINGS_WORD_DELIMITERS),
            ("update_proxy = 'broken'", UPDATES_PROXY),
        ] {
            let settings: Settings = toml::from_str(setting).unwrap();
            assert_eq!(
                settings.validate().unwrap_err().field(),
                Some(field),
                "{setting}"
            );
        }
    }

    #[test]
    fn sftp_icon_theme_round_trips_and_old_settings_keep_the_default() {
        let old: Settings = toml::from_str("font_size = 15").unwrap();
        assert_eq!(old.sftp_icon_theme, super::SftpIconTheme::RustTerm);
        assert!(!toml::to_string(&old).unwrap().contains("sftp_icon_theme"));
        for name in ["vscode_seti", "jetbrains"] {
            let settings: Settings =
                toml::from_str(&format!("sftp_icon_theme = '{name}'")).unwrap();
            let saved: toml::Table = toml::from_str(&toml::to_string(&settings).unwrap()).unwrap();
            assert_eq!(saved["sftp_icon_theme"].as_str(), Some(name));
        }
        assert!(toml::from_str::<Settings>("sftp_icon_theme = 'missing'").is_err());
    }

    #[test]
    fn tab_switch_order_defaults_and_round_trips() {
        use super::TabSwitchOrder;
        let old: Settings = toml::from_str("restore_workspace = true").unwrap();
        assert_eq!(old.tab_switch_order, TabSwitchOrder::TabBar);
        assert!(!toml::to_string(&old).unwrap().contains("tab_switch_order"));
        let customized: Settings = toml::from_str("tab_switch_order = 'recently_used'").unwrap();
        let saved = toml::to_string(&customized).unwrap();
        assert_eq!(
            toml::from_str::<Settings>(&saved).unwrap().tab_switch_order,
            TabSwitchOrder::RecentlyUsed
        );
        assert!(toml::from_str::<Settings>("tab_switch_order = 'other'").is_err());
    }

    #[test]
    fn workspace_shortcuts_reassign_clear_restore_and_round_trip() {
        use super::ShortcutAction::{Palette, QuickOpen};
        use gpui::Keystroke;
        let mut settings: Settings = toml::from_str("font_size = 15").unwrap();
        let pressed = |key| Keystroke::parse(key).unwrap();
        let original = settings.shortcuts.clone();
        assert_eq!(
            original.action(&pressed("ctrl-shift-space")),
            Some(QuickOpen)
        );
        let choice = original.binding(Palette).cloned();
        assert_eq!(original.owner(choice.as_ref().unwrap()), Some(Palette));
        settings.shortcuts.assign(QuickOpen, choice);
        assert_eq!(
            settings.shortcuts.action(&pressed("ctrl-shift-p")),
            Some(QuickOpen)
        );
        assert!(settings.shortcuts.binding(Palette).is_none());
        assert_eq!(
            settings.shortcuts.action(&pressed("ctrl-shift-space")),
            None
        );
        let loaded: Settings = toml::from_str(&toml::to_string(&settings).unwrap()).unwrap();
        assert_eq!(loaded.shortcuts, settings.shortcuts);
        settings.shortcuts.assign(QuickOpen, None);
        settings
            .shortcuts
            .assign(Palette, Palette.default_binding().into());
        settings
            .shortcuts
            .assign(QuickOpen, QuickOpen.default_binding().into());
        assert_eq!(settings.shortcuts, original);
    }

    #[test]
    fn workspace_shortcuts_respect_text_input_and_fixed_bindings() {
        use super::{ShortcutAction, ShortcutChord};
        use gpui::Keystroke;

        let read = |key| Keystroke::parse(key).unwrap();
        for key in ["a", "shift-space", "shift", "ctrl-alt-a->ä"] {
            assert!(ShortcutChord::capture(&read(key)).is_none(), "{key}");
        }
        let mut settings = Settings::default();
        let chord = ShortcutChord::capture(&read("ctrl-alt-a")).unwrap();
        settings
            .shortcuts
            .assign(ShortcutAction::QuickOpen, Some(chord));
        assert_eq!(
            settings.shortcuts.action(&read("ctrl-alt-a")),
            Some(ShortcutAction::QuickOpen)
        );
        assert_eq!(settings.shortcuts.action(&read("ctrl-alt-a->ä")), None);
        for fixed in [
            "ctrl-,",
            "ctrl-shift-r",
            "ctrl-tab",
            "f3",
            "ctrl-v",
            "ctrl-c",
        ] {
            let config = format!("[shortcuts]\nquick_open = '{fixed}'");
            assert!(
                toml::from_str::<Settings>(&config)
                    .unwrap()
                    .validate()
                    .is_err(),
                "{fixed}"
            );
        }
        let duplicate =
            toml::from_str::<Settings>("[shortcuts]\nquick_open = 'ctrl-shift-p'").unwrap();
        assert!(duplicate.validate().is_err());
        assert!(toml::from_str::<Settings>("[shortcuts]\nquick_open = 'z'").is_err());
        assert!(
            !toml::to_string(&Settings::default())
                .unwrap()
                .contains("[shortcuts]")
        );
    }

    #[test]
    fn application_theme_defaults_and_round_trips_without_changing_terminal_colors() {
        let mut settings: Settings =
            toml::from_str("font_size = 15.0\n[theme]\nbackground = 1193046").unwrap();
        assert_eq!(settings.app_theme, AppTheme::Dark);
        let terminal = settings.theme.clone();
        for theme in AppTheme::ALL {
            settings.app_theme = theme;
            let saved = toml::to_string(&settings).unwrap();
            let restored: Settings = toml::from_str(&saved).unwrap();
            restored.validate().unwrap();
            assert_eq!(restored.app_theme, theme);
            assert_eq!(restored.theme, terminal);
            assert_eq!(restored.font_size, 15.);
        }
        assert!(toml::from_str::<Settings>("app_theme = 'unknown'").is_err());
    }

    #[test]
    fn command_output_cache_defaults_on_and_saves_disabled_preference() {
        let mut settings: Settings = toml::from_str("font_size = 15.0").unwrap();
        assert!(settings.cache_command_output);
        settings.cache_command_output = false;
        let saved = toml::to_string(&settings).unwrap();
        let restored: Settings = toml::from_str(&saved).unwrap();
        assert!(!restored.cache_command_output);
    }

    #[test]
    fn old_settings_keep_automatic_status_monitoring_and_preserve_explicit_opt_out() {
        let mut settings: Settings = toml::from_str("font_size = 15.0").unwrap();
        assert!(settings.status_bar_monitoring);
        settings.status_bar_monitoring = false;
        let restored: Settings = toml::from_str(&toml::to_string(&settings).unwrap()).unwrap();
        assert!(!restored.status_bar_monitoring);
    }

    #[test]
    fn output_timestamps_default_on_and_save_independently_of_line_numbers() {
        let old: Settings = toml::from_str("line_numbers = false").unwrap();
        assert!(old.line_timestamps);
        assert!(!old.line_numbers);
        let saved = Settings {
            line_timestamps: false,
            line_numbers: true,
            ..old
        };
        let restored: Settings = toml::from_str(&toml::to_string(&saved).unwrap()).unwrap();
        assert!(!restored.line_timestamps);
        assert!(restored.line_numbers);
    }

    #[test]
    fn selection_highlighting_defaults_on_and_is_independent_of_syntax_highlighting() {
        let mut settings: Settings = toml::from_str("highlight = false").unwrap();
        assert!(settings.highlight_selection_matches);
        settings.highlight_selection_matches = false;
        settings.highlight = true;
        let restored: Settings = toml::from_str(&toml::to_string(&settings).unwrap()).unwrap();
        assert!(restored.highlight);
        assert!(!restored.highlight_selection_matches);
    }

    #[test]
    fn panel_preferences_default_for_existing_configs_and_reject_invalid_sizes() {
        let settings: Settings = toml::from_str("font_size = 15.0").unwrap();
        assert!(settings.sidebar_visible);
        assert!(settings.sidebar_connection_details);
        assert_eq!(settings.sidebar_width, 300.);
        assert_eq!(settings.files_width, 384.);
        for size in [f32::NAN, f32::INFINITY, 0., 401.] {
            assert!(
                Settings {
                    sidebar_width: size,
                    ..settings.clone()
                }
                .validate()
                .is_err()
            );
        }
        for size in [f32::NAN, f32::INFINITY, 359., 801.] {
            assert!(
                Settings {
                    files_width: size,
                    ..settings.clone()
                }
                .validate()
                .is_err()
            );
        }
        let encoded = toml::to_string(&Settings {
            sidebar_visible: false,
            sidebar_connection_details: false,
            sidebar_width: 300.,
            files_width: 600.,
            ..settings
        })
        .unwrap();
        let decoded: Settings = toml::from_str(&encoded).unwrap();
        assert!(!decoded.sidebar_visible);
        assert!(!decoded.sidebar_connection_details);
        assert_eq!((decoded.sidebar_width, decoded.files_width), (300., 600.));
    }

    #[test]
    fn language_settings_round_trip_with_stable_codes() {
        use crate::i18n::Language;
        for (language, code) in [
            (Language::System, "system"),
            (Language::English, "en"),
            (Language::SimplifiedChinese, "zh-CN"),
        ] {
            let settings = Settings {
                language,
                ..Settings::default()
            };
            let encoded = toml::to_string(&settings).unwrap();
            assert!(encoded.contains(&format!("language = \"{code}\"")));
            let decoded: Settings = toml::from_str(&encoded).unwrap();
            assert_eq!(decoded.language, language);
        }
    }
}
