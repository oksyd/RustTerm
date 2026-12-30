use crate::i18n::messages as i18n_key;

use super::{LocalConfig, Result, invalid};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "StoredWorkspace")]
pub struct WorkspaceSnapshot {
    /// The first window is the main window, even when all tabs are detached.
    pub windows: Vec<SavedWindow>,
    /// Index of the active detached window. The main window is the default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub foreground: Option<usize>,
    pub panes: Vec<PanePosition>,
}

// Older workspace files stored the main window's groups at the document root.
// Normalize once at the storage boundary. Only windows own group state at runtime.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StoredWorkspace {
    windows: Vec<SavedWindow>,
    foreground: Option<usize>,
    panes: Vec<PanePosition>,
    collapsed_ssh_tab_groups: Vec<Uuid>,
}

impl From<StoredWorkspace> for WorkspaceSnapshot {
    fn from(mut stored: StoredWorkspace) -> Self {
        if let Some(main) = stored.windows.first_mut()
            && main.collapsed_ssh_tab_groups.is_empty()
        {
            main.collapsed_ssh_tab_groups = stored.collapsed_ssh_tab_groups;
        }
        Self {
            foreground: stored
                .foreground
                .filter(|i| (1..stored.windows.len()).contains(i)),
            windows: stored.windows,
            panes: stored.panes,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowPanels {
    pub sidebar_visible: bool,
    pub sidebar_width: f32,
    pub files_width: f32,
}

impl WindowPanels {
    pub(super) fn valid(self) -> bool {
        (180.0..=400.0).contains(&self.sidebar_width) && (360.0..=800.0).contains(&self.files_width)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedWindow {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub panels: Option<WindowPanels>,
    /// Fraction of available horizontal travel, local to this window.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rdp_toolbar_position: Option<f32>,
    pub tabs: Vec<SavedTab>,
    pub active: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placement: Option<super::WindowPlacement>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub collapsed_ssh_tab_groups: Vec<Uuid>,
}

impl SavedWindow {
    pub fn contains_profile(&self, profile: Uuid, panes: &[PanePosition]) -> bool {
        self.tabs.iter().any(|tab| {
            panes
                .get(tab.focused)
                .is_some_and(|pane| pane.profile == profile)
        })
    }

    fn valid_groups(&self, panes: &[PanePosition]) -> bool {
        let mut seen = std::collections::HashSet::new();
        self.collapsed_ssh_tab_groups.len() <= self.tabs.len()
            && self
                .collapsed_ssh_tab_groups
                .iter()
                .all(|profile| seen.insert(profile) && self.contains_profile(*profile, panes))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedTab {
    pub title: String,
    /// An index into WorkspaceSnapshot::panes that is part of this tab's layout.
    pub focused: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// Explicit pane zoom only. A narrow window can temporarily show one pane.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub zoomed: bool,
    pub layout: SavedLayout,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SavedLayout {
    Pane {
        index: usize,
    },
    Split {
        vertical: bool,
        ratio: f32,
        first: Box<SavedLayout>,
        second: Box<SavedLayout>,
    },
}

impl SavedLayout {
    fn contains(&self, pane: usize) -> bool {
        match self {
            Self::Pane { index } => *index == pane,
            Self::Split { first, second, .. } => first.contains(pane) || second.contains(pane),
        }
    }

    pub fn first_pane(&self) -> usize {
        match self {
            Self::Pane { index } => *index,
            Self::Split { first, .. } => first.first_pane(),
        }
    }
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PanePosition {
    pub profile: Uuid,
    /// Bind the saved pane to the version of the connection and its SSH route
    /// that produced it, without copying either configuration into state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_session: Option<SshSessionPosition>,
    pub local: Option<LocalConfig>,
    pub directory: Option<String>,
    pub database: Option<u32>,
    pub sql_database: Option<String>,
    pub key_pattern: Option<String>,
    pub selected_key: Option<Vec<u8>>,
}

impl PanePosition {
    pub fn redis_database(&self, config: &super::RedisConfig) -> u32 {
        if config.topology == super::RedisTopology::Cluster {
            return 0;
        }
        self.database
            .filter(|db| *db <= i32::MAX as u32)
            .unwrap_or(config.database)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SshSessionPosition {
    pub number: u64,
    pub last: u64,
}

impl WorkspaceSnapshot {
    pub const MAX_PANES: usize = 64;

    pub fn is_empty(&self) -> bool {
        self.panes.is_empty()
    }

    pub fn main_placement(&self) -> Option<&super::WindowPlacement> {
        self.windows.first()?.placement.as_ref()
    }

    pub fn validate(&self) -> Result<()> {
        fn node(
            layout: &SavedLayout,
            depth: usize,
            seen: &mut std::collections::HashSet<usize>,
            count: usize,
        ) -> bool {
            if depth > 32 {
                return false;
            }
            match layout {
                SavedLayout::Pane { index } => *index < count && seen.insert(*index),
                SavedLayout::Split {
                    ratio,
                    first,
                    second,
                    ..
                } => {
                    ratio.is_finite()
                        && *ratio > 0.
                        && *ratio < 1.
                        && node(first, depth + 1, seen, count)
                        && node(second, depth + 1, seen, count)
                }
            }
        }
        let mut seen = std::collections::HashSet::new();
        if self.panes.len() > Self::MAX_PANES
            || self.windows.iter().enumerate().any(|(index, window)| {
                window.panels.is_some_and(|panels| !panels.valid())
                    || window
                        .rdp_toolbar_position
                        .is_some_and(|x| !(0.0..=1.0).contains(&x))
                    || (index != 0 && window.tabs.is_empty())
                    || window.active >= window.tabs.len().max(1)
                    || !window.valid_groups(&self.panes)
                    || window.tabs.iter().any(|tab| {
                        tab.title.len() > 1024
                            || !node(&tab.layout, 0, &mut seen, self.panes.len())
                            || !tab.layout.contains(tab.focused)
                    })
            })
            || seen.len() != self.panes.len()
        {
            return Err(invalid(i18n_key::WORKSPACE_INVALID_SAVED_WORKSPACE_LAYOUT));
        }
        for pane in &self.panes {
            if pane
                .ssh_session
                .is_some_and(|session| session.number == 0 || session.last < session.number)
                || pane
                    .directory
                    .as_ref()
                    .is_some_and(|path| path.len() > 4096 || path.contains('\0'))
                || pane
                    .key_pattern
                    .as_ref()
                    .is_some_and(|pattern| pattern.len() > 4096)
                || pane
                    .selected_key
                    .as_ref()
                    .is_some_and(|key| key.len() > 4096)
                || pane.sql_database.as_ref().is_some_and(|database| {
                    database.len() > 256 || database.chars().any(char::is_control)
                })
            {
                return Err(invalid(
                    i18n_key::WORKSPACE_INVALID_SAVED_WORKSPACE_POSITION,
                ));
            }
            if let Some(local) = &pane.local {
                local.validate()?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuickCommand {
    pub id: Uuid,
    pub name: String,
    pub command: String,
}

/// Presentation preferences, independent of credentials and RDP negotiation defaults.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RdpViewMode {
    #[default]
    Fit,
    Dynamic,
    Actual,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RdpViewState {
    pub mode: RdpViewMode,
    /// Fraction of available pan travel on each axis, normalized to u16::MAX.
    pub pan: (u16, u16),
    pub toolbar_pinned: bool,
    pub toolbar_metrics: bool,
}

impl Default for RdpViewState {
    fn default() -> Self {
        Self {
            mode: RdpViewMode::default(),
            pan: (0, 0),
            toolbar_pinned: false,
            toolbar_metrics: true,
        }
    }
}
