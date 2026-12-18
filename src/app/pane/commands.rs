use super::{Axis, PaneEvent};
use rustterm::i18n::messages as key;

/// Commands shared by pane headers, menus and local keyboard input. Each view
/// decides when it owns a keystroke (in particular, RDP capture and IME).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum PaneCommand {
    NewTab,
    Close,
    Split(Axis),
    NextPane,
    Zoom,
}

impl PaneCommand {
    const BINDINGS: [(Self, &'static str, &'static str); 6] = [
        (Self::NewTab, "t", "Ctrl+Shift+T"),
        (Self::Close, "w", "Ctrl+Shift+W"),
        (Self::Split(Axis::Horizontal), "d", "Ctrl+Shift+D"),
        (Self::Split(Axis::Vertical), "e", "Ctrl+Shift+E"),
        (Self::NextPane, "j", "Ctrl+Shift+J"),
        (Self::Zoom, "enter", "Ctrl+Shift+Enter"),
    ];

    pub fn from_key(stroke: &gpui::Keystroke) -> Option<Self> {
        let mods = stroke.modifiers;
        if !mods.control || !mods.shift || mods.alt || mods.platform {
            return None;
        }
        let key = match stroke.key.as_str() {
            "return" => "enter",
            key => key,
        };
        Self::BINDINGS
            .iter()
            .find_map(|&(command, k, _)| k.eq_ignore_ascii_case(key).then_some(command))
    }

    pub fn shortcut(self) -> &'static str {
        Self::BINDINGS
            .iter()
            .find_map(|&(command, _, label)| (self == command).then_some(label))
            .unwrap_or_default()
    }

    pub fn event(self, pane: usize) -> PaneEvent {
        match self {
            Self::NewTab => PaneEvent::NewTab,
            Self::Close => PaneEvent::Close(pane),
            Self::Split(axis) => PaneEvent::Split(axis),
            Self::NextPane => PaneEvent::NextPane,
            Self::Zoom => PaneEvent::Zoom,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::app) struct LayoutActions {
    pub multiple: bool,
    pub split_blocked: Option<&'static str>,
    pub right: bool,
    pub below: bool,
}

impl LayoutActions {
    pub fn disabled_reason(self, command: PaneCommand) -> Option<&'static str> {
        match command {
            PaneCommand::Split(axis) => self.split_blocked.or_else(|| {
                let fits = match axis {
                    Axis::Horizontal => self.right,
                    Axis::Vertical => self.below,
                };
                (!fits).then_some(key::TERMINAL_SPLIT_TOO_SMALL)
            }),
            PaneCommand::Zoom => (!self.multiple).then_some(key::WORKSPACE_ZOOM_NEEDS_SPLIT),
            PaneCommand::NextPane => {
                (!self.multiple).then_some(key::WORKSPACE_NEXT_PANE_NEEDS_SPLIT)
            }
            PaneCommand::NewTab | PaneCommand::Close => None,
        }
    }
}
