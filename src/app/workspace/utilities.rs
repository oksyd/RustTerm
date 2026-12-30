use super::Workspace;
use crate::app::{
    command_view::{CommandHistoryEvent, CommandHistoryView},
    file_transfer::FileTransferView,
    pane::{Pane, SessionTool},
    tunnel_panel::TunnelPanel,
    ui::{self, Icon},
};
use gpui::{AnyElement, Context, Entity, IntoElement, Window, div, prelude::*, px, rgb};
use rustterm::i18n::messages as i18n_key;
use rustterm::i18n::tr;

#[cfg(test)]
thread_local! {
    static CHROME_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Only the mounted tool belongs to the window. A pane keeps its choice even
/// when there is no room to mount the tool beside the session.
pub(super) struct SessionDock {
    bound: Option<(usize, SessionTool)>,
    pub focus: gpui::FocusHandle,
    pub overlay: bool,
    pub ports: Option<Entity<TunnelPanel>>,
}

impl SessionDock {
    pub fn new(cx: &gpui::App) -> Self {
        Self {
            bound: None,
            focus: cx.focus_handle(),
            overlay: false,
            ports: None,
        }
    }

    pub fn tool(&self) -> Option<SessionTool> {
        self.bound.map(|(_, tool)| tool)
    }

    pub fn tool_for(&self, pane: usize) -> Option<SessionTool> {
        self.bound
            .filter(|(id, _)| *id == pane)
            .map(|(_, tool)| tool)
    }

    pub fn active_ports(&self) -> Option<&Entity<TunnelPanel>> {
        self.ports
            .as_ref()
            .filter(|_| self.tool() == Some(SessionTool::Ports))
    }

    pub fn edited_ports(&self, cx: &gpui::App) -> Option<&Entity<TunnelPanel>> {
        self.ports
            .as_ref()
            .filter(|panel| panel.read(cx).has_unsaved_edits(cx))
    }

    pub fn close(&mut self) {
        self.bound = None;
        self.overlay = false;
    }
}

impl Workspace {
    pub(super) fn sync_tool_selection(&mut self, window: &Window, cx: &mut gpui::App) {
        let pane = self.window_focus(window);
        let tool = self.panes.mounted(pane).and_then(|entry| entry.ui.tool);
        let target = tool.map(|tool| (pane, tool));
        let dock = self.window_dock(window);
        // Keep an open overlay or a tool in use. When the session has focus,
        // shrinking the window must not turn a docked tool into an overlay.
        let mounted = target.filter(|_| {
            if self.panel_layout(window, true, cx).files_docked {
                return true;
            }
            let using_session = self
                .panes
                .get(&pane)
                .is_some_and(|view| view.focus_handle(cx).contains_focused(window, cx));
            dock.bound == target && (dock.overlay || !using_session)
        });
        if dock.bound == mounted {
            return;
        }
        let dock = self.window_dock_mut(window);
        let previous = std::mem::replace(&mut dock.bound, mounted);
        // Cross-window activation can run after the tab selection was applied.
        if std::mem::take(&mut dock.overlay) {
            self.sync_visibility(cx);
        }
        // A hidden pane will no longer render. Stop following its directory
        // on unmount unless the files panel moved with it to another window.
        if let Some((id, SessionTool::Files)) = previous
            && let Some(files) = self.panes.files(id)
        {
            self.sync_file_directory(id, files, cx);
        }
        if matches!(mounted, Some((_, SessionTool::Ports))) {
            self.sync_port_panel(Some(window.window_handle().window_id()), cx);
        }
    }

    pub(super) fn hide_session_tool(&mut self, window: &Window) {
        let pane = self.window_focus(window);
        if let Some(entry) = self.panes.mounted_mut(pane) {
            entry.ui.select_tool(None);
        }
        self.window_dock_mut(window).close();
    }

    /// Resolve the host at delivery time. A tab can move after a view subscribes.
    pub(super) fn subscribe_hosted<V: gpui::EventEmitter<E> + 'static, E: 'static>(
        resolve: impl Fn(&Self) -> Option<gpui::AnyWindowHandle> + 'static,
        view: &Entity<V>,
        cx: &mut Context<Self>,
        mut action: impl FnMut(&mut Self, &Entity<V>, &E, &mut Window, &mut Context<Self>) + 'static,
    ) -> gpui::Subscription {
        let owner = cx.weak_entity();
        gpui::App::subscribe(cx, view, move |view, event, cx| {
            let Some(owner) = owner.upgrade() else { return };
            let Some(host) = resolve(owner.read(cx)) else {
                return;
            };
            let _ = host.update(cx, |_, window, cx| {
                owner.update(cx, |ws, cx| action(ws, &view, event, window, cx));
            });
        })
    }

    pub(super) fn window_dock(&self, window: &Window) -> &SessionDock {
        &self.host(window).dock
    }

    pub(super) fn window_dock_mut(&mut self, window: &Window) -> &mut SessionDock {
        &mut self.host_mut(window).dock
    }

    pub(super) fn host_state(&self, window: &Window) -> &crate::app::interaction::WindowState {
        &self.host(window).state
    }

    pub(super) fn active_tool(&self, pane: usize) -> Option<SessionTool> {
        self.hosts()
            .find(|host| host.focused() == pane)
            .and_then(|host| host.dock.tool_for(pane))
    }

    pub(super) fn utility_is_open(&self) -> bool {
        self.primary.dock.tool().is_some()
    }

    pub(super) fn active_commands(&self, window: &Window) -> Option<&Entity<CommandHistoryView>> {
        let pane = self.window_focus(window);
        (self.window_dock(window).tool_for(pane) == Some(SessionTool::Commands))
            .then(|| self.panes.mounted(pane)?.commands())
            .flatten()
    }

    pub(super) fn sync_pane_chrome(
        &self,
        window: &Window,
        external_header: Option<usize>,
        layout: Option<&super::layout::SplitLayout>,
        cx: &mut Context<Self>,
    ) {
        let host = self.host(window);
        let Some(tab) = host.selected() else { return };
        for id in tab
            .layout
            .pane_ids()
            .filter(|id| external_header.is_none_or(|single| single == *id))
        {
            let Some(pane) = self.panes.get(&id) else {
                continue;
            };
            #[cfg(test)]
            CHROME_VISITS.update(|count| count + 1);
            pane.set_split_chrome(tab.layout.is_split(), cx);
            if let Pane::Terminal(terminal) = pane {
                let actions = self.split_actions(layout, id, None, cx);
                terminal.update(cx, |view, cx| {
                    view.set_layout_actions(actions, cx);
                    view.set_active_tool(host.dock.tool_for(id), cx);
                    view.set_header_external(external_header.is_some(), cx);
                });
                if let Some(files) = self.panes.files(id) {
                    self.sync_file_directory(id, files, cx);
                }
            }
        }
    }

    pub(super) fn sync_file_directory(
        &self,
        id: usize,
        files: &Entity<FileTransferView>,
        cx: &mut gpui::App,
    ) {
        let directory = match self.panes.get(&id) {
            Some(Pane::Terminal(terminal))
                if self.active_tool(id) == Some(SessionTool::Files) && !self.lock_screen.locked =>
            {
                terminal.read(cx).sftp_follow().target()
            }
            _ => None,
        };
        // Only a new shell report or reopening the panel should override manual browsing.
        if files.read(cx).followed_directory() != directory {
            let directory = directory.map(str::to_owned);
            files.update(cx, |files, cx| files.follow_directory(directory, cx));
        }
    }

    pub(super) fn toggle_tool(
        &mut self,
        tool: SessionTool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.lock_screen.locked
            || self.modal_in(window).is_some()
            || self.host_state(window).prompts.is_busy()
            || self.input_composing(window, cx)
        {
            return;
        }
        self.ui_for_mut(window).menu.close();
        if self.window_dock(window).tool() == Some(tool) {
            self.close_utility_panel(window, cx);
            return;
        }
        self.open_session_tool(tool, window, cx);
    }

    pub(super) fn open_session_tool(
        &mut self,
        tool: SessionTool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.release_rdp_control(cx);
        self.remember_pane_input(window, cx);
        let pane = self.window_focus(window);
        let Some(entry) = self.panes.mounted_mut(pane) else {
            return;
        };
        entry.ui.select_tool(Some(tool));
        self.window_dock_mut(window).bound = Some((pane, tool));
        self.bind_session_tool(tool, window, cx);
        self.focus_active_tool(window, cx);
        cx.notify();
    }

    pub(super) fn bind_session_tool(
        &mut self,
        tool: SessionTool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match tool {
            SessionTool::Files => self.bind_files(window, cx),
            SessionTool::Commands => self.bind_commands(window, cx),
            SessionTool::Resources => self.sync_resources(window, cx),
            SessionTool::Ports => {
                self.sync_port_panel(Some(window.window_handle().window_id()), cx)
            }
        }
    }

    fn bind_commands(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.window_focus(window);
        let Some(entry) = self.panes.mounted_mut(pane) else {
            return;
        };
        let Pane::Terminal(terminal) = &entry.pane else {
            return;
        };
        if entry.commands().is_none() {
            let terminal = terminal.clone();
            let view = cx.new(|cx| CommandHistoryView::new(terminal, window, cx));
            let subscription = Self::subscribe_hosted(
                move |ws| ws.pane_window(pane),
                &view,
                cx,
                move |this, _, event, window, cx| {
                    if this.window_focus(window) != pane
                        || this.active_tool(pane) != Some(SessionTool::Commands)
                        || this.lock_screen.locked
                        || this.modal_in(window).is_some()
                        || this.host_state(window).prompts.is_busy()
                    {
                        return;
                    }
                    match event {
                        CommandHistoryEvent::Close => this.close_utility_panel(window, cx),
                        CommandHistoryEvent::Reveal { run, command }
                        | CommandHistoryEvent::Insert { run, command } => {
                            let Some(Pane::Terminal(view)) = this.panes.get(&pane) else {
                                return;
                            };
                            let terminal = view.read(cx);
                            if terminal.history_run() != Some(*run)
                                || !terminal.history_actions_allowed(cx)
                                || matches!(event, CommandHistoryEvent::Reveal { .. })
                                    && terminal.command_location_unavailable().is_some()
                            {
                                return;
                            }
                            this.focus_pane(pane, window, cx);
                            if let Some(Pane::Terminal(terminal)) = this.panes.get(&pane) {
                                terminal.update(cx, |terminal, cx| match event {
                                    CommandHistoryEvent::Reveal { .. } => {
                                        terminal
                                            .reveal_completed_command(*run, *command, window, cx);
                                    }
                                    CommandHistoryEvent::Insert { .. } => {
                                        terminal.insert_history_command(*run, *command, window, cx);
                                    }
                                    CommandHistoryEvent::Close => {}
                                });
                            }
                        }
                    }
                },
            );
            entry.bind_commands(view, subscription);
        }
        cx.notify();
    }

    pub(super) fn close_utility_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.lock_screen.locked
            || self.modal_in(window).is_some()
            || self.host_state(window).prompts.is_busy()
            || self.input_composing(window, cx)
        {
            return;
        }
        self.hide_session_tool(window);
        self.sync_resources(window, cx);
        self.sync_visibility(cx);
        self.activate_pane(window, cx);
        cx.notify();
    }

    pub(super) fn render_utility_panel(
        &self,
        width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let focused = self.window_focus(window);
        let dock = self.window_dock(window);
        let tool = dock.tool()?;
        let name = if tool == SessionTool::Ports {
            None
        } else {
            self.pane_display_name(focused)
                .or_else(|| match self.panes.get(&focused)? {
                    Pane::Terminal(view) => Some(view.read(cx).display_name().to_owned()),
                    _ => None,
                })
        }
        .unwrap_or_default();
        let (icon, label) = match tool {
            SessionTool::Files => (Icon::Folder, i18n_key::TERMINAL_FILES),
            SessionTool::Commands => (Icon::Terminal, i18n_key::WORKSPACE_COMMANDS),
            SessionTool::Resources => (Icon::Pulse, i18n_key::RESOURCES_RESOURCES),
            SessionTool::Ports => (Icon::Link, i18n_key::CONNECTIONS_SSH_PORT_FORWARDING),
        };
        let tool_first = matches!(tool, SessionTool::Files | SessionTool::Ports);
        let label = tr(label);
        let tooltip = if name.is_empty() {
            label.to_owned()
        } else {
            format!("{label}\n{name}")
        };
        let tool_label = div().min_w_0().truncate().child(label);
        let session_label = self.session_label(focused, &name).flex_1();
        let (title, scope) = if tool_first {
            (
                tool_label
                    .flex_shrink_0()
                    .font_weight(gpui::FontWeight::SEMIBOLD),
                session_label.justify_end(),
            )
        } else {
            (session_label, tool_label)
        };
        let content = match tool {
            SessionTool::Files => self.active_files(window).map(|files| {
                files.update(cx, |files, cx| files.set_width(width, cx));
                files.clone().into_any_element()
            }),
            SessionTool::Commands => self
                .active_commands(window)
                .cloned()
                .map(IntoElement::into_any_element),
            SessionTool::Resources => self
                .active_resources(window)
                .map(IntoElement::into_any_element),
            SessionTool::Ports => self.active_ports(window).map(IntoElement::into_any_element),
        }
        .unwrap_or_else(|| {
            let message = tr(if tool == SessionTool::Ports {
                i18n_key::WORKSPACE_NO_PORTS
            } else if self
                .pane_profiles
                .get(&focused)
                .is_some_and(|p| matches!(p.connection, rustterm::config::Connection::Ssh(_)))
            {
                i18n_key::WORKSPACE_WAITING_FOR_SSH_CONNECTION
            } else {
                i18n_key::WORKSPACE_TOOL_NEEDS_SSH
            });
            if tool_first {
                ui::empty_state(icon, message)
                    .size_full()
                    .into_any_element()
            } else {
                div()
                    .p_4()
                    .text_color(rgb(ui::colors().muted))
                    .child(message)
                    .into_any_element()
            }
        });
        Some(
            div()
                .id("session-utility")
                .debug_selector(|| "session-utility".into())
                .track_focus(&dock.focus)
                .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                    if ui::popup::command_key(event) == Some("escape")
                        && !this.input_composing(window, cx)
                    {
                        this.close_utility_panel(window, cx);
                        cx.stop_propagation();
                    }
                }))
                .size_full()
                .min_w_0()
                .min_h_0()
                .flex()
                .flex_col()
                .bg(rgb(ui::colors().surface))
                .child(
                    div()
                        .id("utility-session")
                        .tooltip(ui::hint(tooltip))
                        .h(px(if tool_first { 44. } else { 40. }))
                        .px_3()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap_2()
                        .border_b_1()
                        .border_color(rgb(ui::colors().border))
                        .when(!tool_first, |header| header.child(ui::icon(icon)))
                        .child(title)
                        .when(tool == SessionTool::Ports, |header| {
                            header.child(div().flex_1())
                        })
                        .when(tool != SessionTool::Ports, |header| {
                            header
                                .child(scope.text_size(px(11.)).text_color(rgb(ui::colors().muted)))
                        })
                        .child(
                            ui::icon_button(
                                "utility-hide",
                                Icon::Close,
                                i18n_key::WORKSPACE_HIDE_TOOLS,
                            )
                            .tab_index(0)
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.close_utility_panel(window, cx);
                                },
                            )),
                        ),
                )
                .child(div().flex_1().min_h_0().child(content))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::workspace::test_support;
    use rustterm::config::{AppConfig, Profile};

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn resources_return_focus_to_the_terminal_only_on_plain_escape(app: &mut gpui::TestAppContext) {
        let (dir, owner, ref mut cx) = test_support::workspace(app, AppConfig::default());
        let (_server, _files) = test_support::open_files(&owner, dir.path(), cx);
        let resources = owner.update_in(cx, |ws, window, cx| {
            ws.open_session_tool(SessionTool::Resources, window, cx);
            ws.active_resources(window).unwrap()
        });
        cx.run_until_parked();
        for (key, is_held) in [("shift-escape", false), ("escape", true)] {
            cx.simulate_event(gpui::KeyDownEvent {
                keystroke: gpui::Keystroke::parse(key).unwrap(),
                is_held,
                prefer_character_input: false,
            });
            cx.run_until_parked();
            assert!(cx.debug_bounds("session-utility").is_some(), "{key}");
            assert!(cx.update(|window, cx| resources.read(cx).owns_focus(window, cx)));
        }
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("session-utility").is_none());
        assert!(
            cx.update(|window, cx| owner.read(cx).session_focus(window, cx).is_focused(window))
        );
    }

    #[gpui::test]
    fn pane_chrome_tracks_only_the_presented_split(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = test_support::workspace(app, AppConfig::default());
        cx.simulate_resize(gpui::size(px(1800.), px(800.)));
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            for split in [false, false, true] {
                let target =
                    split.then(|| (ws.primary.focused(), crate::app::layout::Axis::Horizontal));
                let slot = ws.reserve_pane(None, target);
                let profile = Profile::ssh("Build", Default::default());
                ws.add_session(profile, Err(anyhow::anyhow!("offline")), slot, window, cx);
            }
        });
        cx.run_until_parked();
        let split = owner.read_with(cx, |ws, _| ws.primary.active);
        for (tab, zoom, expected) in [
            (split, false, 2),
            (split, true, 1),
            (0, false, 1),
            (split, true, 2),
        ] {
            owner.update_in(cx, |ws, window, cx| {
                ws.set_active(tab, window, cx);
                if zoom {
                    ws.toggle_zoom(window, cx);
                }
            });
            cx.run_until_parked();
            let before = owner.read_with(cx, |ws, _| ws.primary.ui.renders);
            CHROME_VISITS.set(0);
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            owner.read_with(cx, |ws, _| {
                assert_eq!(ws.primary.visible_ids().count(), expected);
                let frames = ws.primary.ui.renders - before;
                assert!(frames > 0);
                assert_eq!(CHROME_VISITS.get(), frames * expected);
            });
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn switching_tabs_stops_then_resumes_file_follow(app: &mut gpui::TestAppContext) {
        let mut config = AppConfig::default();
        config.settings.sftp_follow_directory = true;
        let (dir, owner, ref mut cx) = test_support::workspace(app, config);
        let (_server, files) = test_support::open_files(&owner, dir.path(), cx);
        let ssh = owner.read_with(cx, |ws, _| ws.primary.active);
        for (tab, expected) in [
            (ssh, Some("/srv/build")),
            (0, None),
            (ssh, Some("/srv/build")),
        ] {
            owner.update_in(cx, |ws, window, cx| ws.set_active(tab, window, cx));
            cx.run_until_parked();
            files.read_with(cx, |view, _| {
                assert_eq!(view.followed_directory(), expected)
            });
        }
    }
}
