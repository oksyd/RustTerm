use super::{
    Workspace,
    sidebar::{rdp_target, telnet_target},
};
use crate::app::{
    pane::Pane,
    ui::{self, Icon},
    window_frame::WindowFrame,
};
use gpui::{AnyElement, Context, Div, Window, div, prelude::*, px, relative, rgb};
use rustterm::{
    config::Connection,
    i18n::{messages as i18n_key, tr},
};

const CONNECTION_MIN: f32 = 172.;
const ACTIVITY_MIN: f32 = 52.;

impl Workspace {
    pub(super) fn render_workspace_error(&self, cx: &Context<Self>) -> Option<Div> {
        let displayed = self.error.clone()?;
        let text = displayed.render();
        let tooltip = text.clone();
        Some(
            div()
                .h_full()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_1()
                .px_2()
                .bg(rgb(ui::colors().danger_bg))
                .text_color(rgb(ui::colors().danger))
                .text_size(px(11.))
                .child(ui::icon(Icon::Warning).text_color(rgb(ui::colors().danger)))
                .child(
                    div()
                        .id("workspace-error")
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(tooltip.clone())).into())
                        .child(text.lines().next().unwrap_or_default().to_owned()),
                )
                .child(ui::copy_error_button(text))
                .child(
                    ui::icon_button(
                        "dismiss-workspace-error",
                        Icon::Close,
                        i18n_key::TERMINAL_DISMISS_NOTIFICATION,
                    )
                    .size(px(24.))
                    .debug_selector(|| "dismiss-workspace-error".into())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.error.as_ref() == Some(&displayed) {
                            this.error = None;
                            cx.notify();
                        }
                    })),
                ),
        )
    }

    fn connection_status(&self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        if let Some(Pane::Rdp(view)) = self.panes.get(&self.focused) {
            return view.update(cx, |view, cx| view.render_status(compact, cx));
        }
        let pane = self.panes.get(&self.focused);
        let profile = self.pane_profiles.get(&self.focused);
        let state = pane
            .map(|pane| pane.status_text(cx))
            .unwrap_or_else(|| tr(i18n_key::WORKSPACE_READY).into());
        let color = pane
            .map(|pane| pane.status_color(cx))
            .unwrap_or(ui::colors().muted);
        let detail = pane.map(|pane| pane.status_details(cx)).unwrap_or_default();
        let target = profile
            .map(|profile| match &profile.connection {
                Connection::Ssh(ssh) => format!("SSH  {}@{}:{}", ssh.username, ssh.host, ssh.port),
                Connection::Local(_) => tr(i18n_key::COMMON_LOCAL_TERMINAL).into(),
                Connection::Pve(config) => format!("Proxmox VE {}", config.endpoint),
                Connection::Elasticsearch(config) => format!("Elasticsearch {}", config.endpoint),
                Connection::Redis(redis) => format!("Redis  {}:{}", redis.host, redis.port),
                Connection::ClickHouse(sql) => {
                    format!("ClickHouse  {}:{} / {}", sql.host, sql.port, sql.database)
                }
                Connection::Mysql(sql) => {
                    format!("MySQL  {}:{} / {}", sql.host, sql.port, sql.database)
                }
                Connection::Postgres(sql) => {
                    format!("PostgreSQL  {}:{} / {}", sql.host, sql.port, sql.database)
                }
                Connection::Sqlite(sql) => format!("SQLite  {}", sql.path.display()),
                Connection::Telnet(telnet) => telnet_target(telnet),
                Connection::Rdp(rdp) => rdp_target(rdp),
            })
            .unwrap_or_default();
        let name = self
            .pane_display_name(self.focused)
            .or_else(|| match pane {
                Some(Pane::Terminal(view)) => Some(view.read(cx).display_name().to_owned()),
                _ => None,
            })
            .unwrap_or_default();
        let tooltip = format!("{name} · {state}\n{target}\n{detail}");
        let protocol = profile.map_or(
            if matches!(pane, Some(Pane::Terminal(view)) if view.read(cx).is_container()) {
                "Docker"
            } else {
                ""
            },
            |profile| match &profile.connection {
                Connection::Ssh(_) => "SSH",
                Connection::Telnet(_) => "Telnet",
                Connection::Local(_) => tr(i18n_key::TERMINAL_LOCAL),
                Connection::Redis(_) => "Redis",
                Connection::Pve(_) => "Proxmox VE",
                Connection::Elasticsearch(_) => "Elasticsearch",
                Connection::Mysql(_) => "MySQL",
                Connection::ClickHouse(_) => "ClickHouse",
                Connection::Postgres(_) => "PostgreSQL",
                Connection::Sqlite(_) => "SQLite",
                Connection::Rdp(_) => "RDP",
            },
        );
        let label = if protocol.is_empty() {
            state
        } else {
            format!("{protocol} · {state}")
        };
        div()
            .id("focused-pane-status")
            .debug_selector(|| "focused-pane-status".into())
            .px_3()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap_2()
            .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(tooltip.clone())).into())
            .child(
                div()
                    .size(px(6.))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(rgb(color)),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .max_w(relative(0.75))
                    .truncate()
                    .child(label),
            )
            .child(self.session_label(self.focused, &name))
            .into_any_element()
    }

    fn save_feedback(&self, cx: &Context<Self>) -> Div {
        let slot = div()
            .w(px(ui::metrics::CONTROL))
            .h_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center();
        let (icon, label, color) = if self.saving || self.pending_credentials > 0 {
            (Icon::More, i18n_key::WORKSPACE_SAVING, ui::colors().muted)
        } else if self.save_failed {
            return slot.child(
                ui::icon_button(
                    "retry-save",
                    Icon::Refresh,
                    i18n_key::WORKSPACE_RETRY_SAVING,
                )
                .debug_selector(|| "retry-save".into())
                .bg(rgb(ui::colors().danger_bg))
                .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
            );
        } else if self.save_confirmation.is_some() {
            (Icon::Check, i18n_key::COMMON_SAVED, ui::colors().success)
        } else {
            return slot;
        };
        slot.child(
            div()
                .id("save-feedback")
                .h_full()
                .flex()
                .items_center()
                .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(tr(label).into())).into())
                .child(ui::icon(icon).text_color(rgb(color))),
        )
    }

    pub(super) fn render_statusbar(
        &self,
        dock_width: Option<f32>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let frame = WindowFrame::new(window);
        let corners = frame.corners;
        let panel = super::activity::panel_width(dock_width, window);
        let available =
            f32::from(frame.content_size(window.viewport_size()).width - corners.bottom_left)
                - panel
                - ui::metrics::CONTROL;
        let has_update = self.updates.read(cx).attention();
        let available = available - if has_update { ui::metrics::CONTROL } else { 0. };
        let session_status = if let Some(error) = self.render_workspace_error(cx) {
            error
        } else {
            let metrics = self.resource_summary();
            let room = available - CONNECTION_MIN;
            let metrics_width = metrics.as_ref().map_or(0., |summary| {
                summary.update(cx, |view, cx| view.fit(room - 2. * ACTIVITY_MIN, cx))
            });
            let activity_width = ((room - metrics_width) * 0.5).clamp(ACTIVITY_MIN, 196.);
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .items_center()
                .overflow_hidden()
                .child(self.connection_status(available < 530., cx))
                .children(self.render_command_notice(activity_width, cx))
                .children(self.render_transfer_status(activity_width, cx))
                .children(metrics)
        };
        div()
            .h(px(ui::STATUS_HEIGHT))
            .flex_shrink_0()
            .flex()
            .items_center()
            .overflow_hidden()
            .bg(rgb(ui::colors().status))
            .rounded_bl(corners.bottom_left)
            .rounded_br(corners.bottom_right)
            .pl(corners.bottom_left)
            .border_t_1()
            .border_color(rgb(ui::colors().border))
            .text_size(px(11.))
            .text_color(rgb(ui::colors().muted))
            .child(session_status)
            .child(self.save_feedback(cx))
            .when(has_update, |bar| {
                let tooltip = self.updates.read(cx).message().render();
                bar.child(
                    ui::icon_button_enabled("update-available", Icon::Download, tooltip, true)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_settings(
                                crate::app::forms::SettingsSection::Updates,
                                window,
                                cx,
                            )
                        })),
                )
            })
            .child(self.render_panel_buttons(panel, cx))
            .into_any_element()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::super::test_support::workspace;
    use super::*;

    #[gpui::test]
    fn save_feedback_keeps_connection_and_dock_bounds_stable(app: &mut gpui::TestAppContext) {
        let (_dir, ws, cx) = workspace(app, Default::default());
        let positions = |cx: &mut gpui::VisualTestContext| {
            [
                "focused-pane-status",
                "panel-buttons",
                "dock-files",
                "dock-connections",
            ]
            .map(|id| cx.debug_bounds(id).unwrap())
        };
        for width in [700., 1280.] {
            cx.simulate_resize(gpui::size(px(width), px(540.)));
            cx.run_until_parked();
            let initial = positions(cx);
            assert!(initial[0].right() <= initial[1].left());
            assert!(initial[1].left() <= initial[2].left());
            assert!(initial[3].right() <= initial[1].right());
            for saving in [true, false] {
                ws.update_in(cx, |ws, _, cx| {
                    ws.saving = saving;
                    cx.notify();
                });
                cx.run_until_parked();
                assert_eq!(positions(cx), initial);
            }
        }
    }
}
