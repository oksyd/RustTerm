//! Immutable policy for one connection lifetime. Saved enhancement preferences
//! are kept separately so changing the policy never erases them.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SessionProtection {
    #[default]
    Standard,
    Production,
}

pub(super) enum ShellStartup {
    Plain,
    Integrated,
}

impl SessionProtection {
    pub fn is_production(self) -> bool {
        self == Self::Production
    }

    pub fn allows_enhancements(self) -> bool {
        !self.is_production()
    }

    pub(super) fn shell_startup(self, integration: bool) -> ShellStartup {
        match (self, integration) {
            (Self::Standard, true) => ShellStartup::Integrated,
            _ => ShellStartup::Plain,
        }
    }

    pub(super) fn cache_command_output(self, enabled: bool) -> bool {
        self.allows_enhancements() && enabled
    }

    pub fn requires_paste_review(self, text: &str) -> bool {
        self.is_production() && text.contains(['\r', '\n'])
    }
}

impl From<bool> for SessionProtection {
    fn from(production: bool) -> Self {
        if production {
            Self::Production
        } else {
            Self::Standard
        }
    }
}

/// Client-generated shell commands, distinct from text entered by the user.
pub enum ShellAction {
    EnableIntegration {
        shell: &'static str,
    },
    RestoreDirectory {
        shell: &'static str,
        directory: String,
    },
}

impl ShellAction {
    pub(super) fn command(self) -> Option<String> {
        match self {
            Self::EnableIntegration { shell } => crate::terminal::integration::activation(shell),
            Self::RestoreDirectory { shell, directory } => {
                crate::terminal::integration::directory_command(shell, &directory)
            }
        }
    }
}
