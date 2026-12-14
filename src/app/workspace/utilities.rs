use super::{Workspace, menus::Menu};
use crate::app::{
    command_view::{CommandHistoryEvent, CommandHistoryView},
    file_transfer::FileTransferView,
    pane::{Pane, PaneEvent, SessionTool},
    ui::{self, Icon},
};
use gpui::{AnyElement, Context, Entity, IntoElement, Window, div, prelude::*, px, rgb};
use rustterm::i18n::messages as i18n_key;
use rustterm::i18n::tr;

pub(super) struct TransferStatus {
    pub pane: usize,
    pub label: String,
    count: usize,
    failed: usize,
}

impl Workspace {
    pub(super) fn utility_is_open(&self) -> bool {
        self.dock_tool.is_some()
    }

    pub(super) fn active_commands(&self) -> Option<&Entity<CommandHistoryView>> {
        (self.tools.get(&self.focused) == Some(&SessionTool::Commands))
            .then(|| self.command_views.get(&self.focused))
            .flatten()
    }

    pub(super) fn sync_tools(&self, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            let leaves = tab.layout.leaves();
            let split = leaves.len() > 1;
            for id in leaves {
                if let Some(pane) = self.panes.get(&id) {
                    pane.set_pane_close_visible(split, cx);
                }
            }
        }
        for (id, pane) in &self.panes {
            if let Pane::Terminal(terminal) = pane {
                let tool = (*id == self.focused)
                    .then(|| self.tools.get(id).copied())
                    .flatten();
                terminal.update(cx, |terminal, cx| terminal.set_active_tool(tool, cx));
            }
        }
        for (id, files) in &self.files {
            self.sync_file_directory(*id, files, cx);
        }
    }

    pub(super) fn sync_file_directory(
        &self,
        id: usize,
        files: &Entity<FileTransferView>,
        cx: &mut Context<Self>,
    ) {
        let directory = match self.panes.get(&id) {
            Some(Pane::Terminal(terminal))
                if id == self.focused
                    && self.dock_tool == Some(SessionTool::Files)
                    && !self.lock_screen.locked =>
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
            || self.modal.is_some()
            || self.window_state.prompts.is_busy()
            || self.input_composing(window, cx)
        {
            return;
        }
        self.menu = None;
        if self.dock_tool == Some(tool) {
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
        self.dock_tool = Some(tool);
        self.tools.clear();
        self.tools.insert(self.focused, tool);
        match tool {
            SessionTool::Files => self.bind_files(window, cx),
            SessionTool::Commands => self.bind_commands(window, cx),
            SessionTool::Docker => self.bind_docker(window, cx),
            SessionTool::Resources => self.sync_resources(window, cx),
            SessionTool::Ports => self.sync_port_panel(cx),
        }
    }

    fn bind_commands(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused;
        let Some(Pane::Terminal(terminal)) = self.panes.get(&pane) else {
            return;
        };
        if let std::collections::hash_map::Entry::Vacant(entry) = self.command_views.entry(pane) {
            let terminal = terminal.clone();
            let view = cx.new(|cx| CommandHistoryView::new(terminal, window, cx));
            let subscription = cx.subscribe_in(&view, window, move |this, _, event, window, cx| {
                if this.focused != pane
                    || this.lock_screen.locked
                    || this.modal.is_some()
                    || this.window_state.prompts.is_busy()
                {
                    return;
                }
                match event {
                    CommandHistoryEvent::Close => this.close_utility_panel(window, cx),
                    CommandHistoryEvent::Reveal { run, command }
                    | CommandHistoryEvent::Insert { run, command } => {
                        if this.utility_overlay {
                            this.close_utility_panel(window, cx);
                        }
                        this.focus_pane(pane, window, cx);
                        if let Some(Pane::Terminal(terminal)) = this.panes.get(&pane) {
                            terminal.update(cx, |terminal, cx| match event {
                                CommandHistoryEvent::Reveal { .. } => {
                                    terminal.reveal_completed_command(*run, *command, window, cx);
                                }
                                CommandHistoryEvent::Insert { .. } => {
                                    terminal.insert_history_command(*run, *command, cx);
                                }
                                CommandHistoryEvent::Close => {}
                            });
                        }
                    }
                }
            });
            entry.insert(view);
            self.command_subscriptions.insert(pane, subscription);
        }
        cx.notify();
    }

    pub(super) fn close_utility_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.lock_screen.locked
            || self.modal.is_some()
            || self.window_state.prompts.is_busy()
            || self.input_composing(window, cx)
        {
            return;
        }
        self.dock_tool = None;
        self.tools.clear();
        self.utility_overlay = false;
        self.sync_resources(window, cx);
        self.sync_docker(window, cx);
        self.sync_visibility(cx);
        self.restore_focus(window, cx);
        cx.notify();
    }

    pub(super) fn render_utility_panel(
        &self,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let tool = self.dock_tool?;
        let name = if tool == SessionTool::Ports {
            None
        } else {
            self.pane_display_name(self.focused).or_else(|| {
                match self.panes.get(&self.focused)? {
                    Pane::Terminal(view) => Some(view.read(cx).display_name().to_owned()),
                    _ => None,
                }
            })
        }
        .unwrap_or_default();
        let (icon, label) = match tool {
            SessionTool::Files => (Icon::Folder, i18n_key::TERMINAL_FILES),
            SessionTool::Commands => (Icon::Terminal, i18n_key::WORKSPACE_COMMANDS),
            SessionTool::Resources => (Icon::Pulse, i18n_key::RESOURCES_RESOURCES),
            SessionTool::Docker => (Icon::Container, i18n_key::DOCKER_BACK),
            SessionTool::Ports => (Icon::Link, i18n_key::CONNECTIONS_SSH_PORT_FORWARDING),
        };
        let tool_first = matches!(
            tool,
            SessionTool::Files | SessionTool::Ports | SessionTool::Docker
        );
        let label = tr(label);
        let tooltip = if name.is_empty() {
            label.to_owned()
        } else {
            format!("{label}\n{name}")
        };
        let tool_label = div().min_w_0().truncate().child(label);
        let session_label = self.session_label(self.focused, &name).flex_1();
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
            SessionTool::Files => self.active_files().map(|files| {
                files.update(cx, |files, cx| files.set_width(width, cx));
                files.clone().into_any_element()
            }),
            SessionTool::Commands => self
                .active_commands()
                .cloned()
                .map(IntoElement::into_any_element),
            SessionTool::Resources => self.active_resources().map(IntoElement::into_any_element),
            SessionTool::Docker => self.active_docker().map(IntoElement::into_any_element),
            SessionTool::Ports => self.active_ports().map(IntoElement::into_any_element),
        }
        .unwrap_or_else(|| {
            let message = tr(if tool == SessionTool::Ports {
                i18n_key::WORKSPACE_NO_PORTS
            } else if self
                .pane_profiles
                .get(&self.focused)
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
                .track_focus(&self.utility_focus)
                .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" && !this.input_composing(window, cx) {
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

    pub(super) fn background_transfers(&self, cx: &gpui::App) -> Vec<TransferStatus> {
        let mut entries: Vec<_> = self
            .files
            .iter()
            .filter_map(|(&pane, files)| {
                if pane == self.focused && self.tools.get(&pane) == Some(&SessionTool::Files) {
                    return None;
                }
                let (count, failed) = files.read(cx).transfer_activity();
                if count == 0 {
                    return None;
                }
                let session = self.pane_display_name(pane)?;
                let mut label = rustterm::trf!(
                    i18n_key::SFTP_SESSION_TRANSFER_COUNT,
                    session = session,
                    count = count
                );
                if failed > 0 {
                    label.push_str(" · ");
                    label.push_str(&rustterm::trf!(
                        i18n_key::SFTP_FAILED_TRANSFER_COUNT,
                        count = failed
                    ));
                }
                Some(TransferStatus {
                    pane,
                    label,
                    count,
                    failed,
                })
            })
            .collect();
        entries.sort_by_key(|entry| entry.pane);
        entries
    }

    pub(super) fn show_transfers(
        &mut self,
        pane: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.lock_screen.locked
            || self.modal.is_some()
            || self.window_state.prompts.is_busy()
            || !self.files.contains_key(&pane)
        {
            return;
        }
        self.focus_pane(pane, window, cx);
        if self.focused == pane {
            self.open_session_tool(SessionTool::Files, window, cx);
        } else if let Some(Pane::Terminal(view)) = self.panes.get(&pane) {
            // Detached tools use the same confirmation as their terminal menu.
            view.update(cx, |_, cx| cx.emit(PaneEvent::Tool(SessionTool::Files)));
        }
    }

    pub(super) fn render_transfer_status(
        &self,
        width: f32,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let entries = self.background_transfers(cx);
        let first = entries.first()?;
        let failed = entries.iter().any(|entry| entry.failed > 0);
        let count: usize = entries.iter().map(|entry| entry.count).sum();
        let tooltip = entries
            .iter()
            .map(|entry| entry.label.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let target = (entries.len() == 1).then_some(first.pane);
        let color = if failed {
            ui::colors().warning
        } else {
            ui::colors().muted
        };
        Some(
            div()
                .id("background-transfers")
                .relative()
                .h_full()
                .max_w(px(width))
                .flex_shrink_0()
                .px(px(6.))
                .flex()
                .items_center()
                .gap_1()
                .text_color(rgb(color))
                .tab_index(0)
                .cursor_pointer()
                .hover(|s| s.bg(rgb(ui::colors().hover)))
                .focus(|s| s.bg(rgb(ui::colors().selected)))
                .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(tooltip.clone())).into())
                .child(self.menu_button_bounds(Menu::Transfers, cx))
                .child(
                    ui::icon(if failed { Icon::Warning } else { Icon::Folder })
                        .size(px(12.))
                        .text_color(rgb(color)),
                )
                .when(width >= 112. && target.is_some(), |button| {
                    button.child(self.session_label(first.pane, ""))
                })
                .child(div().flex_shrink_0().child(count.to_string()))
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(id) = target {
                        this.show_transfers(id, window, cx);
                    } else {
                        this.toggle_menu(Menu::Transfers, window, cx);
                    }
                }))
                .into_any_element(),
        )
    }
}
