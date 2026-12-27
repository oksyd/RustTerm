use super::{DesktopTarget, Menu, MenuAction, Pane, PaneCommand, Workspace};
use crate::app::terminal_view::TerminalAction;
use gpui::{App, Window};
use rustterm::config::Connection;
use rustterm::i18n::messages as key;

impl MenuAction {
    pub(in crate::app::workspace) fn targets_pane(self) -> bool {
        use MenuAction::*;
        matches!(
            self,
            Session(
                PaneCommand::Split(_)
                    | PaneCommand::Zoom
                    | PaneCommand::NextPane
                    | PaneCommand::Close
            ) | Copy
                | Paste
                | Search
                | Disconnect
                | TerminalConnection(_)
                | DisconnectDesktop(_)
                | ReconnectDesktop(_)
                | LineNumbers
                | LineTimestamps
                | Highlight
                | Files
        )
    }
}

impl Workspace {
    pub(in crate::app::workspace) fn action_enabled(
        &self,
        action: MenuAction,
        window: &Window,
        cx: &App,
    ) -> bool {
        self.action_disabled_reason(action, window, cx).is_none()
    }

    pub(super) fn action_disabled_reason(
        &self,
        action: MenuAction,
        window: &Window,
        cx: &App,
    ) -> Option<&'static str> {
        use MenuAction::*;
        if self.lock_screen.locked
            || self.closing
            || self.modal_in(window).is_some()
            || self.host_state(window).prompts.is_busy()
        {
            return Some(key::COMMON_FINISH_THE_CURRENT_INPUT_OR_DIALOG_FIRST);
        }
        if action.is_tab_action() {
            return (!self.tab_action_enabled(action, window, cx)).then_some(match action {
                CloseTab | CloseOtherTabs | CloseTabsToRight | CloseTabGroup => {
                    key::WORKSPACE_NO_CLOSABLE_TABS
                }
                _ => key::WORKSPACE_ACTION_NOT_SUPPORTED,
            });
        }
        if action.targets_pane() {
            return self.pane_action_disabled(action, window, cx);
        }
        let menu = self.menu_in(window);
        match action {
            NewSubgroup | EditGroup | DeleteGroup | GroupToRoot => {
                let group = menu.and_then(|menu| match menu {
                    Menu::Group(id) => self.config.groups.iter().find(|g| g.id == id),
                    _ => None,
                });
                match group {
                    None => Some(key::WORKSPACE_ACTION_NOT_SUPPORTED),
                    Some(g) if action == GroupToRoot && g.parent.is_none() => {
                        Some(key::WORKSPACE_GROUP_AT_ROOT)
                    }
                    _ => None,
                }
            }
            ExportRdp | EditProfile | OpenProfile | OpenProfileRight | OpenProfileBelow
            | ReviewTunnelUsers | DeleteProfile => {
                let Some(profile) = menu.and_then(|m| m.profile(&self.config.profiles)) else {
                    return Some(key::WORKSPACE_CONNECTION_UNAVAILABLE);
                };
                match action {
                    ReviewTunnelUsers if !self.config.uses_ssh_profile(profile.id) => {
                        Some(key::WORKSPACE_ACTION_NOT_SUPPORTED)
                    }
                    ExportRdp if !matches!(profile.connection, Connection::Rdp(_)) => {
                        Some(key::WORKSPACE_ACTION_NOT_SUPPORTED)
                    }
                    OpenProfileRight | OpenProfileBelow if self.window_dock(window).overlay => {
                        Some(key::WORKSPACE_CLOSE_OVERLAY_FIRST)
                    }
                    OpenProfileRight | OpenProfileBelow => {
                        let axis = if action == OpenProfileRight {
                            super::Axis::Horizontal
                        } else {
                            super::Axis::Vertical
                        };
                        self.profile_split_disabled(profile, axis, window, cx)
                    }
                    _ => None,
                }
            }
            OpenChild(child) if menu.map(Menu::root) != Some(child.parent()) => {
                Some(key::WORKSPACE_ACTION_NOT_SUPPORTED)
            }
            _ => None,
        }
    }

    fn pane_action_disabled(
        &self,
        action: MenuAction,
        window: &Window,
        cx: &App,
    ) -> Option<&'static str> {
        use MenuAction::*;
        let id = self.window_focus(window);
        let Some(pane) = self.panes.get(&id) else {
            return Some(key::WORKSPACE_ACTION_NEEDS_SESSION);
        };
        if self.window_dock(window).overlay
            && !matches!(action, Files | Session(PaneCommand::NextPane))
        {
            return Some(key::WORKSPACE_CLOSE_OVERLAY_FIRST);
        }
        match action {
            Session(command) => self.layout_actions(window, id, cx).disabled_reason(command),
            Files
                if self.panes.files(id).is_none()
                    && !matches!(pane, Pane::Terminal(view) if view.read(cx).sftp_client().is_some()) =>
            {
                Some(key::WORKSPACE_TOOL_NEEDS_SSH)
            }
            TerminalConnection(target) => (!matches!(pane, Pane::Terminal(view)
                if view.read(cx).connection_command().0 == target))
            .then_some(key::WORKSPACE_ACTION_NOT_SUPPORTED),
            DisconnectDesktop(target) => (!matches!(pane, Pane::Rdp(view)
                if DesktopTarget::new(view, cx) == target && view.read(cx).is_running()))
            .then_some(key::WORKSPACE_ACTION_NOT_SUPPORTED),
            ReconnectDesktop(target) => (!matches!(pane, Pane::Rdp(view)
                if DesktopTarget::new(view, cx) == target && view.read(cx).can_retry_now()))
            .then_some(key::WORKSPACE_ACTION_NOT_SUPPORTED),
            Disconnect
                if matches!(pane, Pane::Rdp(_) | Pane::Terminal(_))
                    || matches!(pane, Pane::Pending(view) if view.read(cx).scheduled()) =>
            {
                Some(key::WORKSPACE_ACTION_NOT_SUPPORTED)
            }
            LineNumbers | LineTimestamps | Highlight if !matches!(pane, Pane::Terminal(_)) => {
                Some(key::WORKSPACE_SELECT_TERMINAL)
            }
            Copy | Paste | Search => match (pane, action) {
                (Pane::Terminal(view), action) => view.read(cx).action_disabled_reason(
                    match action {
                        Copy => TerminalAction::Copy,
                        Paste => TerminalAction::Paste,
                        _ => TerminalAction::Find,
                    },
                    cx,
                ),
                (_, Search) if pane.can_search() => None,
                (Pane::Database(_) | Pane::Elasticsearch(_), _) => None,
                _ => Some(key::WORKSPACE_ACTION_NOT_SUPPORTED),
            },
            _ => None,
        }
    }
}
