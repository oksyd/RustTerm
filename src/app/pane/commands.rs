use super::{Axis, PaneEvent};
use rustterm::{config::ShortcutChord, i18n::messages as key};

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
        (Self::NewTab, "t", key::WORKSPACE_NEW_LOCAL_TERMINAL),
        (Self::Close, "w", key::WORKSPACE_CLOSE_CURRENT_PANE),
        (
            Self::Split(Axis::Horizontal),
            "d",
            key::WORKSPACE_DUPLICATE_CONNECTION_TO_THE_RIGHT,
        ),
        (
            Self::Split(Axis::Vertical),
            "e",
            key::WORKSPACE_DUPLICATE_CONNECTION_BELOW,
        ),
        (Self::NextPane, "j", key::WORKSPACE_NEXT_PANE),
        (Self::Zoom, "enter", key::WORKSPACE_ZOOM_RESTORE_PANE),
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
            .find_map(|&(command, _, label)| {
                (self == command).then(|| ShortcutChord::fixed_label(label))
            })
            .unwrap_or_default()
    }

    /// Consume recognized shortcuts even when a repeated press has no action.
    /// Only pane navigation is continuous.
    pub fn key_event(
        self,
        event: &gpui::KeyDownEvent,
        pane: usize,
        host: &crate::app::interaction::WindowState,
        cx: &gpui::App,
    ) -> Option<PaneEvent> {
        (self == Self::NextPane || host.shortcuts.press(event, cx)).then(|| self.event(pane))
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
