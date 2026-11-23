use serde::{Deserialize, Serialize};

const ANSI: [u32; 16] = [
    0x161b22, 0xed9393, 0x9fca91, 0xe5bd78, 0x80b9e8, 0xbd9de3, 0x7acbb5, 0xbac6d1, 0x929bab,
    0xf0a3a3, 0xb3d7a7, 0xefd09a, 0x9acdf5, 0xd0b6ef, 0x9bdccc, 0xe3e5ea,
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnsiPalette {
    #[default]
    #[serde(rename = "rustterm")]
    RustTerm,
    #[serde(rename = "windterm_dige_black")]
    WindTermDigeBlack,
    SolarizedLight,
    GruvboxDark,
    Nord,
}

impl AnsiPalette {
    fn is_default(&self) -> bool {
        *self == Self::RustTerm
    }

    pub fn colors(self) -> &'static [u32; 16] {
        match self {
            Self::RustTerm => &ANSI,
            // WindTerm 2.7.0, global/themes/dige-black/scheme.theme (terminal.ansi*).
            Self::WindTermDigeBlack => &[
                0x333333, 0xc4265e, 0x86b42b, 0xd0a500, 0x3465a4, 0x8c6bc8, 0x56adbc, 0xe3e3dd,
                0x666666, 0xf92672, 0xa6e22e, 0x9e862f, 0x819aff, 0xae81ff, 0x66d9ef, 0xf8f8f2,
            ],
            // ANSI slots and default text/background follow alacritty/alacritty-theme
            // (themes/{solarized_light,gruvbox_dark,nord}.toml).
            Self::SolarizedLight => &[
                0x073642, 0xdc322f, 0x859900, 0xb58900, 0x268bd2, 0xd33682, 0x2aa198, 0xeee8d5,
                0x002b36, 0xcb4b16, 0x586e75, 0x657b83, 0x839496, 0x6c71c4, 0x93a1a1, 0xfdf6e3,
            ],
            Self::GruvboxDark => &[
                0x282828, 0xcc241d, 0x98971a, 0xd79921, 0x458588, 0xb16286, 0x689d6a, 0xa89984,
                0x928374, 0xfb4934, 0xb8bb26, 0xfabd2f, 0x83a598, 0xd3869b, 0x8ec07c, 0xebdbb2,
            ],
            Self::Nord => &[
                0x3b4252, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x88c0d0, 0xe5e9f0,
                0x4c566a, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x8fbcbb, 0xeceff4,
            ],
        }
    }

    pub fn preset(self) -> Theme {
        let ansi = self.colors();
        match self {
            Self::RustTerm => Theme::default(),
            Self::WindTermDigeBlack => Theme::windterm_dige_black(),
            Self::SolarizedLight => Theme {
                ansi: self,
                foreground: ansi[10],
                background: ansi[15],
                selection: 0x738b90,
                cursor: ansi[0],
                line_number: ansi[10],
                trace: ansi[10],
                debug: 0x685faa,
                info: 0x546c12,
                warn: 0x806000,
                error: 0xbc302e,
                fatal: 0xa62361,
                timestamp: ansi[10],
                address: 0x665999,
                url: 0x216fa9,
                path: 0x257c77,
            },
            Self::GruvboxDark => Theme {
                ansi: self,
                foreground: ansi[15],
                background: ansi[0],
                selection: 0x7c6f64,
                cursor: ansi[15],
                line_number: ansi[7],
                trace: ansi[7],
                debug: ansi[13],
                info: ansi[10],
                warn: ansi[11],
                error: 0xff624c,
                fatal: 0xff8869,
                timestamp: ansi[7],
                address: ansi[12],
                url: ansi[14],
                path: 0xd5c4a1,
            },
            Self::Nord => Theme {
                ansi: self,
                foreground: 0xd8dee9,
                background: 0x2e3440,
                selection: 0x6c8099,
                cursor: 0xd8dee9,
                line_number: 0x9ba8ba,
                trace: 0x9ba8ba,
                debug: 0xb995b3,
                info: ansi[2],
                warn: ansi[3],
                error: 0xd98a92,
                fatal: 0xe39b89,
                timestamp: 0x9ba8ba,
                address: ansi[4],
                url: ansi[6],
                path: ansi[14],
            },
        }
    }
}

/// Terminal colors shared by settings, rendering and terminal color queries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Theme {
    #[serde(skip_serializing_if = "AnsiPalette::is_default")]
    pub ansi: AnsiPalette,
    pub foreground: u32,
    pub background: u32,
    pub selection: u32,
    pub cursor: u32,
    pub line_number: u32,
    pub trace: u32,
    pub debug: u32,
    pub info: u32,
    pub warn: u32,
    pub error: u32,
    pub fatal: u32,
    pub timestamp: u32,
    pub address: u32,
    pub url: u32,
    pub path: u32,
}
impl Default for Theme {
    fn default() -> Self {
        Self {
            ansi: AnsiPalette::RustTerm,
            foreground: ANSI[7],
            background: 0x202124,
            selection: 0x4b6f97,
            cursor: 0xc3c6ed,
            line_number: ANSI[8],
            trace: ANSI[8],
            debug: ANSI[5],
            info: ANSI[2],
            warn: ANSI[3],
            error: ANSI[1],
            fatal: ANSI[9],
            timestamp: ANSI[8],
            address: 0xb5a5f0,
            url: 0x64c8ff,
            path: ANSI[6],
        }
    }
}

impl Theme {
    pub fn windterm_dige_black() -> Self {
        Self {
            ansi: AnsiPalette::WindTermDigeBlack,
            foreground: 0xf8f8f2,
            background: 0x1c1c1c,
            // WindTerm's half-transparent blue selection composited on text.default.
            selection: 0x36368e,
            cursor: 0xffffff,
            line_number: 0x2b91af,
            trace: 0x808080,
            debug: 0xb267e6,
            info: 0x6796e6,
            warn: 0xcd9731,
            error: 0xf44747,
            fatal: 0xf92672,
            timestamp: 0x808080,
            address: 0xae81ff,
            url: 0x66d9ef,
            path: 0xa6e22e,
        }
    }

    pub(super) fn indexed_color(&self, index: usize) -> u32 {
        let ansi = self.ansi.colors();
        match index {
            0..=15 => ansi[index],
            16..=231 => {
                let n = index - 16;
                let v = |x: usize| if x == 0 { 0 } else { 55 + x * 40 };
                ((v(n / 36) << 16) | (v(n / 6 % 6) << 8) | v(n % 6)) as u32
            }
            232..=255 => (8 + 10 * (index - 232)) as u32 * 0x010101,
            257 => self.background,
            258 => self.cursor,
            259..=266 => super::dim(ansi[index - 259]),
            268 => super::dim(self.foreground),
            _ => self.foreground,
        }
    }

    pub(super) fn bracket_colors(&self) -> [u32; 6] {
        [
            self.address,
            self.path,
            self.url,
            self.debug,
            crate::color::mix(self.path, self.foreground, 50),
            crate::color::mix(self.url, self.foreground, 50),
        ]
    }
}

impl super::Terminal {
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
        self.highlight_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.version = self.version.wrapping_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_terminal_text_colors_are_readable() {
        for palette in [
            AnsiPalette::RustTerm,
            AnsiPalette::SolarizedLight,
            AnsiPalette::GruvboxDark,
            AnsiPalette::Nord,
        ] {
            assert_readable_decorations(&palette.preset());
        }
        let theme = Theme::default();
        for index in 1..16 {
            assert!(
                crate::color::contrast(theme.indexed_color(index), theme.background) >= 4.5,
                "ANSI {index}"
            );
        }
    }

    fn assert_readable_decorations(theme: &Theme) {
        for (name, color) in [
            ("text", theme.foreground),
            ("line numbers", theme.line_number),
            ("trace", theme.trace),
            ("debug", theme.debug),
            ("info", theme.info),
            ("warn", theme.warn),
            ("error", theme.error),
            ("fatal", theme.fatal),
            ("timestamp", theme.timestamp),
            ("address", theme.address),
            ("URL", theme.url),
            ("path", theme.path),
        ] {
            assert!(
                crate::color::contrast(color, theme.background) >= 4.5,
                "{name}: {:0.2}",
                crate::color::contrast(color, theme.background)
            );
        }
        assert!(
            crate::color::contrast(theme.selection, theme.background) >= 3.,
            "selection blends into the terminal background"
        );
        assert!(
            crate::color::contrast(
                crate::color::readable_on(0xffffff, theme.selection),
                theme.selection
            ) >= 4.5
        );
        let brackets = theme.bracket_colors();
        assert_eq!(
            brackets
                .into_iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            6
        );
        for color in brackets {
            assert!(crate::color::contrast(color, theme.background) >= 4.5);
            assert!(![theme.warn, theme.error, theme.fatal].contains(&color));
        }
    }
}
