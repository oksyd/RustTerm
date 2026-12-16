use super::Workspace;
use crate::app::{
    pane::{Pane, SessionTool},
    ui::{self, Icon},
};
use gpui::{AnyElement, Context, MouseButton, Window, div, prelude::*, px, rgb, rgba};
use rustterm::i18n::messages as key;
use rustterm::i18n::tr;

const BUTTON_WIDTH: f32 = 32.;
const LABEL_GAP: f32 = 6.;
const BUTTON_GAP: f32 = 2.;

pub(super) fn panel_width(dock: Option<f32>, window: &Window) -> f32 {
    dock.unwrap_or_else(|| {
        // Four buttons, the connections caption, horizontal padding and divider.
        4. * BUTTON_WIDTH
            + 3. * BUTTON_GAP
            + LABEL_GAP
            + 17.
            + ui::label_width(tr(key::WORKSPACE_CONNECTIONS), 11., window).ceil()
    })
}

pub(super) fn tools_width() -> f32 {
    3. * BUTTON_WIDTH + 2. * BUTTON_GAP + 17.
}

impl Workspace {
    pub(super) fn follow_dock_tool(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.window_focus(window);
        let dock = self.window_dock(window);
        let Some(tool) = dock.tool() else {
            return;
        };
        if self.window_state.is_locked() {
            return;
        }
        if dock.overlay && dock.tool_for(focused).is_none() {
            self.window_dock_mut(window).close();
            self.sync_visibility(cx);
            self.restore_focus(window, cx);
            return;
        }
        let needs_files = tool == SessionTool::Files
            && self
                .files
                .get(&focused)
                .is_none_or(|files| !files.read(cx).is_connected())
            && matches!(self.panes.get(&focused), Some(Pane::Terminal(view)) if view.read(cx).sftp_client().is_some());
        if needs_files
            || dock.tool_for(focused) != Some(tool)
            || (tool == SessionTool::Commands
                && !self.command_views.contains_key(&focused)
                && matches!(self.panes.get(&focused), Some(Pane::Terminal(_))))
        {
            self.bind_session_tool(tool, window, cx);
        }
    }

    pub(super) fn render_panel_buttons(
        &self,
        width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let focused = self.window_focus(window);
        let dock = self.window_dock(window);
        let detached = window.window_handle() != self.main_window;
        let mut buttons = div()
            .id("panel-buttons")
            .debug_selector(|| "panel-buttons".into())
            .h_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_end()
            .pl(px(4.))
            .pr(px(12.))
            .gap(px(BUTTON_GAP))
            .w(px(width))
            .border_l_1()
            .border_color(rgb(ui::colors().border));
        let terminal = self.panes.get(&focused).and_then(|pane| match pane {
            Pane::Terminal(view) => Some(view.read(cx)),
            _ => None,
        });
        let files_available = self.files.contains_key(&focused)
            || terminal.is_some_and(|view| view.sftp_client().is_some());
        let docker_available = terminal.is_some_and(|view| view.resource_session().is_some());
        for (id, tool, icon, label, available) in [
            (
                "dock-files",
                Some(SessionTool::Files),
                Icon::Folder,
                key::SFTP_FILE_MANAGER_DIALOG,
                files_available,
            ),
            (
                "dock-ports",
                Some(SessionTool::Ports),
                Icon::Link,
                key::PORTS_TITLE,
                true,
            ),
            (
                "dock-docker",
                Some(SessionTool::Docker),
                Icon::Container,
                key::DOCKER_TITLE,
                docker_available,
            ),
            (
                "dock-connections",
                None,
                Icon::Connections,
                key::WORKSPACE_CONNECTIONS,
                true,
            ),
        ] {
            if detached && tool.is_none() {
                continue;
            }
            let selected = tool.map_or(self.sidebar_visible, |tool| dock.tool() == Some(tool));
            // An already open tool can always be closed, including after moving
            // to a session that cannot provide that tool. Its position is stable.
            let enabled = available || selected;
            let color = if selected {
                ui::colors().accent
            } else {
                ui::colors().muted
            };
            let mut tooltip = if tool.is_none() {
                self.config.settings.shortcuts.hint(
                    rustterm::config::ShortcutAction::Sidebar,
                    key::SETTINGS_TOGGLE_CONNECTION_SIDEBAR,
                )
            } else {
                tr(label).to_owned()
            };
            if !available {
                let reason = if self.pane_profiles.get(&focused).is_some_and(|profile| {
                    matches!(profile.connection, rustterm::config::Connection::Ssh(_))
                }) {
                    key::WORKSPACE_WAITING_FOR_SSH_CONNECTION
                } else {
                    key::WORKSPACE_TOOL_NEEDS_SSH
                };
                tooltip.push('\n');
                tooltip.push_str(tr(reason));
            }
            let forwards = if tool == Some(SessionTool::Ports) {
                self.background_port_count()
            } else {
                0
            };
            if forwards > 0 {
                tooltip.push('\n');
                tooltip.push_str(&rustterm::trf!(
                    key::WORKSPACE_ENABLED_PORT_COUNT,
                    count = forwards
                ));
            }
            buttons = buttons.child(
                div()
                    .id(id)
                    .debug_selector(move || id.to_owned())
                    .relative()
                    .group("panel-button")
                    .h(px(28.))
                    .min_w(px(BUTTON_WIDTH))
                    .when(tool.is_some(), |button| {
                        button.w(px(BUTTON_WIDTH)).flex_shrink_0()
                    })
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(LABEL_GAP))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(rgba(0))
                    .tab_index(0)
                    .tab_stop(enabled)
                    .text_color(rgb(color))
                    .focus(|s| {
                        s.bg(rgb(ui::colors().selected))
                            .border_color(rgb(ui::colors().accent))
                    })
                    .when(selected, |button| button.bg(rgb(ui::colors().selected)))
                    .when(!enabled, |button| button.opacity(0.4))
                    .when(enabled, |button| {
                        button
                            .cursor_pointer()
                            .hover(|s| {
                                s.bg(rgb(ui::colors().hover))
                                    .text_color(rgb(ui::colors().text))
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                if let Some(tool) = tool {
                                    this.toggle_tool(tool, window, cx);
                                } else {
                                    this.toggle_sidebar(window, cx);
                                }
                            }))
                    })
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        if !enabled {
                            window.prevent_default();
                        }
                        cx.stop_propagation();
                    })
                    .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(tooltip.clone())).into())
                    .child(ui::icon(icon).text_color(rgb(color)).when(enabled, |icon| {
                        icon.group_hover("panel-button", |s| s.text_color(rgb(ui::colors().text)))
                    }))
                    .when(tool.is_none(), |button| {
                        button.child(div().min_w_0().truncate().child(tr(label)))
                    })
                    .when(forwards > 0, |button| {
                        button.child(
                            div()
                                .absolute()
                                .right(px(3.))
                                .top(px(3.))
                                .size(px(4.))
                                .rounded_full()
                                .bg(rgb(ui::colors().accent)),
                        )
                    }),
            );
        }
        buttons.into_any_element()
    }
}
