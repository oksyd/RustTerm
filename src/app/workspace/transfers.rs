use super::{Workspace, menus::Menu};
use crate::app::{
    pane::{Pane, SessionTool},
    transfer::{Activity, Source},
    ui::{self, Icon},
};
use gpui::{AnyElement, App, Context, EntityId, Window, div, prelude::*, px, rgb};
use rustterm::i18n::messages as i18n_key;

/// The same pane can have both an SFTP queue and a terminal transfer.
/// A reconnect can also replace a view without replacing its pane id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TransferTarget {
    pane: usize,
    view: EntityId,
    pub source: Source,
}

pub(super) struct TransferStatus {
    pub target: TransferTarget,
    pub label: String,
    count: usize,
    failed: usize,
    metric: Option<String>,
}

impl Workspace {
    pub(super) fn background_transfers(
        &self,
        host: gpui::WindowId,
        cx: &App,
    ) -> Vec<TransferStatus> {
        self.collect_transfers(host, cx, true)
    }

    fn collect_transfers(
        &self,
        host: gpui::WindowId,
        cx: &App,
        expand_queues: bool,
    ) -> Vec<TransferStatus> {
        let mut entries = Vec::new();
        for tab in self.window_tabs(host).0 {
            for pane in tab.layout.pane_ids() {
                let mut add = |view, activity: Activity| {
                    let session = self
                        .pane_display_name(pane)
                        .unwrap_or_else(|| tab.title.clone());
                    let session = if activity.count > 1 {
                        rustterm::trf!(
                            i18n_key::SFTP_SESSION_TRANSFER_COUNT,
                            session = session,
                            count = activity.count
                        )
                    } else {
                        session
                    };
                    let label = format!(
                        "{} · {session} · {}",
                        activity.source.label(),
                        activity.detail
                    );
                    entries.push(TransferStatus {
                        target: TransferTarget {
                            pane,
                            view,
                            source: activity.source,
                        },
                        label,
                        count: activity.count,
                        failed: activity.failed,
                        metric: activity.metric,
                    });
                };
                if let Some(files) = self.files.get(&pane) {
                    if expand_queues {
                        for job in files.read(cx).transfer_jobs() {
                            add(files.entity_id(), job);
                        }
                    } else if let Some(activity) = files.read(cx).transfer_activity() {
                        add(files.entity_id(), activity);
                    }
                }
                match self.panes.get(&pane) {
                    Some(Pane::Terminal(view)) => {
                        if let Some(activity) = view.read(cx).transfer_activity() {
                            add(view.entity_id(), activity);
                        }
                    }
                    Some(Pane::Rdp(view)) => {
                        if let Some(activity) = view.read(cx).transfer_activity() {
                            add(view.entity_id(), activity);
                        }
                    }
                    _ => {}
                }
            }
        }
        entries
    }

    fn transfer_exists(&self, target: TransferTarget, cx: &App) -> bool {
        match target.source {
            Source::Sftp(id) => self.files.get(&target.pane).is_some_and(|files| {
                files.entity_id() == target.view && files.read(cx).has_transfer(id)
            }),
            _ => match self.panes.get(&target.pane) {
                Some(Pane::Terminal(view)) if view.entity_id() == target.view => {
                    view.read(cx).transfer_activity()
                }
                Some(Pane::Rdp(view)) if view.entity_id() == target.view => {
                    view.read(cx).transfer_activity()
                }
                _ => None,
            }
            .is_some_and(|activity| activity.source == target.source),
        }
    }

    pub(super) fn show_transfers(
        &mut self,
        target: TransferTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.host(window).contains(target.pane) {
            return;
        }
        self.in_pane_window(target.pane, window, cx, move |ws, window, cx| {
            if ws.input_composing(window, cx) || !ws.transfer_exists(target, cx) {
                return;
            }
            if matches!(target.source, Source::Sftp(_)) {
                ws.focus_pane(target.pane, window, cx);
            } else {
                ws.reveal_session(target.pane, window, cx);
            }
            match target.source {
                Source::Sftp(id) => {
                    ws.open_session_tool(SessionTool::Files, window, cx);
                    if let Some(files) = ws.files.get(&target.pane) {
                        files.update(cx, |view, cx| view.reveal_transfer(id, cx));
                    }
                }
                Source::RdpReceive(_) | Source::RdpSend(_) => {
                    if let Some(Pane::Rdp(view)) = ws.panes.get(&target.pane) {
                        view.update(cx, |view, cx| view.show_transfer_actions(window, cx));
                    }
                }
                Source::Zmodem { run, id } => {
                    if let Some(Pane::Terminal(view)) = ws.panes.get(&target.pane) {
                        view.update(cx, |view, cx| view.reveal_transfer(run, id, window, cx));
                    }
                }
            }
            cx.notify();
        });
    }

    pub(super) fn render_transfer_status(
        &self,
        width: f32,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let entries = self.collect_transfers(window.window_handle().window_id(), cx, false);
        let first = entries.first()?;
        let failed = entries.iter().any(|entry| entry.failed > 0);
        let count: usize = entries.iter().map(|entry| entry.count).sum();
        let tooltip = entries
            .iter()
            .map(|entry| entry.label.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let target = (count == 1).then_some(first.target);
        let color = if failed {
            ui::colors().warning
        } else {
            ui::colors().muted
        };
        let icon = if failed {
            Icon::Warning
        } else if let Some(target) = target {
            target.source.icon()
        } else {
            Icon::Folder
        };
        let menu = Menu::Transfers(window.window_handle().window_id());
        let metric = if count == 1 && width >= 80. {
            first
                .metric
                .clone()
                .unwrap_or_else(|| first.target.source.label().into())
        } else {
            count.to_string()
        };
        Some(
            div()
                .id("background-transfers")
                .debug_selector(|| "background-transfers".into())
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
                .child(self.menu_button_bounds(menu, cx))
                .child(ui::icon(icon).size(px(12.)).text_color(rgb(color)))
                .when(width >= 120. && target.is_some(), |button| {
                    button.child(self.session_label(first.target.pane, ""))
                })
                .child(div().min_w_0().truncate().child(metric))
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(target) = target
                        && this.menu_in(window) != Some(menu)
                    {
                        this.show_transfers(target, window, cx);
                    } else {
                        this.toggle_menu(menu, window, cx);
                    }
                }))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustterm::config::{LocalConfig, Profile};

    #[gpui::test]
    fn transfer_status_follows_a_detached_tab_and_ignores_a_stale_click(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, cx) = super::super::test_support::workspace(app, Default::default());
        let (session, _peer, _request) = crate::app::terminal_view::upload_request();
        let tab = owner.update_in(cx, |ws, window, cx| {
            let home = ws.primary.focused();
            let slot = ws.reserve_pane(None, None);
            ws.add_session(
                Profile::local("upload", LocalConfig::default()),
                Ok(session),
                slot,
                window,
                cx,
            );
            let tab = ws.primary.tabs[ws.primary.active].id;
            ws.focus_pane(home, window, cx);
            tab
        });
        cx.run_until_parked();
        let (handle, target) = owner.update_in(cx, |ws, window, cx| {
            let target = ws
                .background_transfers(window.window_handle().window_id(), cx)
                .first()
                .expect("active upload")
                .target;
            ws.move_dragged_tab(tab, None, None, window, cx);
            let handle = ws.host_of_tab(tab).unwrap();
            assert!(handle != window.window_handle());
            ws.open_profile(
                Profile::local("second", LocalConfig::default()),
                None,
                window,
                cx,
            );
            ws.move_dragged_tab(
                ws.primary.tabs[ws.primary.active].id,
                Some(handle.window_id()),
                None,
                window,
                cx,
            );
            (handle, target)
        });
        let mut other = gpui::VisualTestContext::from_window(handle, cx);
        other.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert!(ws.render_transfer_status(120., window, cx).is_none());
            ws.show_transfers(target, window, cx);
        });
        other.run_until_parked();
        assert!(other.debug_bounds("revealed-zmodem-transfer").is_none());
        let badge = other.debug_bounds("background-transfers").unwrap();
        other.simulate_click(badge.center(), Default::default());
        other.run_until_parked();
        assert!(other.debug_bounds("revealed-zmodem-transfer").is_some());
    }

    #[gpui::test]
    fn transfer_menu_survives_a_notice_and_never_activates_a_removed_job(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, workspace, cx) = super::super::test_support::workspace(app, Default::default());
        let (first, _peer1, _) = crate::app::terminal_view::upload_request();
        let (second, _peer2, _) = crate::app::terminal_view::upload_request();
        let (home, one, two) = workspace.update_in(cx, |ws, window, cx| {
            let home = ws.primary.focused();
            let slot = ws.reserve_pane(None, None);
            ws.add_session(
                Profile::local("one", LocalConfig::default()),
                Ok(first),
                slot,
                window,
                cx,
            );
            let one = ws.primary.focused();
            let slot = ws.reserve_pane(None, None);
            ws.add_session(
                Profile::local("two", LocalConfig::default()),
                Ok(second),
                slot,
                window,
                cx,
            );
            let two = ws.primary.focused();
            ws.focus_pane(home, window, cx);
            window.activate_window();
            (home, one, two)
        });
        cx.run_until_parked();
        let badge = cx.debug_bounds("background-transfers").unwrap();
        cx.simulate_click(badge.center(), Default::default());
        let selected = workspace.update_in(cx, |ws, window, cx| {
            assert!(matches!(ws.menu_in(window), Some(Menu::Transfers(_))));
            ws.notices.report(
                super::super::NoticeSource::Workspace,
                rustterm::i18n::Message::from_error("save interrupted"),
            );
            cx.notify();
            let entries = ws.background_transfers(window.window_handle().window_id(), cx);
            assert_eq!(entries.len(), 2);
            assert_eq!([entries[0].target.pane, entries[1].target.pane], [one, two]);
            entries[0].target
        });
        cx.run_until_parked();
        workspace.update_in(cx, |ws, window, cx| {
            assert!(matches!(ws.menu_in(window), Some(Menu::Transfers(_))));
            ws.remove_hosted_panes(&[one], window, cx);
        });
        cx.run_until_parked();
        workspace.update_in(cx, |ws, window, cx| {
            assert!(ws.menu_in(window).is_none());
            ws.show_transfers(selected, window, cx);
            assert_eq!(ws.primary.focused(), home);
            assert_eq!(
                ws.background_transfers(window.window_handle().window_id(), cx)[0]
                    .target
                    .pane,
                two
            );
        });
    }

    #[gpui::test]
    fn background_rz_transfer_links_to_the_terminal_without_opening_sftp(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, ws, cx) = super::super::test_support::workspace(app, Default::default());
        let (session, _peer, _request) = crate::app::terminal_view::upload_request();
        let id = ws.update_in(cx, |ws, window, cx| {
            let first = ws.primary.focused();
            let slot = ws.reserve_pane(None, None);
            ws.add_session(
                Profile::local("build", LocalConfig::default()),
                Ok(session),
                slot,
                window,
                cx,
            );
            let id = ws.primary.focused();
            ws.focus_pane(first, window, cx);
            id
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let owner = ws.read(cx);
            let entries = owner.background_transfers(owner.primary.state.handle.window_id(), cx);
            assert_eq!(entries.len(), 1);
            assert!(entries[0].label.contains("build"));
            assert!(entries[0].label.contains("ZMODEM"));
        });
        let badge = cx.debug_bounds("background-transfers").unwrap();
        cx.simulate_click(badge.center(), Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("revealed-zmodem-transfer").is_some());
        cx.read(|cx| {
            let ws = ws.read(cx);
            assert_eq!(ws.primary.focused(), id);
            assert!(ws.primary.dock.tool().is_none());
        });
    }
}
