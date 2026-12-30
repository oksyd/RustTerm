use super::{Workspace, menus::Menu};
use crate::app::{
    file_transfer::format_bytes,
    pane::{Pane, SessionTool},
    rdp_view::staging::{Cleanup, Staging},
    transfer::{Activity, Source, TransferFile},
    ui::{self, Icon},
};
use gpui::{AnyElement, App, Context, EntityId, Window, div, prelude::*, px, rgb};
use rustterm::i18n::{Message, messages as i18n_key, tr};

fn staged_label(bytes: u64) -> String {
    rustterm::trf!(i18n_key::RDP_STAGED_FILES, size = format_bytes(bytes))
}

pub(super) fn storage_label(cx: &App) -> Option<String> {
    Staging::usage(cx).map(staged_label)
}

/// The same pane can have both an SFTP queue and a terminal transfer.
/// A reconnect can also replace a view without replacing its pane id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TransferTarget {
    pane: usize,
    view: EntityId,
    pub source: Source,
}

impl TransferTarget {
    pub(super) fn element_id(self) -> gpui::ElementId {
        let task = match self.source {
            Source::Sftp(id) => format!("sftp-{id}"),
            Source::Zmodem { run, id } => format!("zmodem-{run}-{id}"),
            Source::RdpSend(id) => format!("send-{id}"),
            Source::RdpReceive(id) => format!("receive-{id}"),
        };
        gpui::ElementId::NamedInteger(task.into(), self.view.as_u64())
    }
}

pub(super) struct TransferStatus {
    pub target: TransferTarget,
    pub label: String,
    pub file: Option<TransferFile>,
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
                let mut add = |view, activity: Activity, file| {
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
                        file,
                        count: activity.count,
                        failed: activity.failed,
                        metric: activity.metric,
                    });
                };
                if let Some(files) = self.panes.files(pane) {
                    if expand_queues {
                        for (job, file) in files.read(cx).transfer_jobs() {
                            add(files.entity_id(), job, Some(file));
                        }
                    } else if let Some(activity) = files.read(cx).transfer_activity() {
                        add(files.entity_id(), activity, None);
                    }
                }
                match self.panes.get(&pane) {
                    Some(Pane::Terminal(view)) => {
                        if let Some(activity) = view.read(cx).transfer_activity() {
                            add(view.entity_id(), activity, None);
                        }
                    }
                    Some(Pane::Rdp(view)) => {
                        if let Some(activity) = view.read(cx).transfer_activity() {
                            add(view.entity_id(), activity, None);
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
            Source::Sftp(id) => self.panes.files(target.pane).is_some_and(|files| {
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
            ws.focus_pane(target.pane, window, cx);
            match target.source {
                Source::Sftp(id) => {
                    ws.open_session_tool(SessionTool::Files, window, cx);
                    if let Some(files) = ws.panes.files(target.pane) {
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

    pub(super) fn review_rdp_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.input_composing(window, cx) {
            return;
        }
        let Some(review) = Staging::review(cx) else {
            return;
        };
        let Some(permit) = self.host_state(window).prompts.acquire() else {
            return;
        };
        self.remember_popup_focus(window, cx);
        let title = staged_label(review.total);
        let answer = if review.can_clean() {
            window.prompt(
                gpui::PromptLevel::Warning,
                &title,
                Some(&rustterm::trf!(
                    i18n_key::RDP_STAGED_CONFIRM,
                    size = format_bytes(review.removable)
                )),
                &[tr(i18n_key::COMMON_CANCEL), tr(i18n_key::RDP_STAGED_CLEAN)],
                cx,
            )
        } else {
            window.prompt(
                gpui::PromptLevel::Info,
                &title,
                Some(tr(i18n_key::RDP_STAGED_CURRENT)),
                &[tr(i18n_key::COMMON_OK)],
                cx,
            )
        };
        cx.spawn_in(window, async move |this, cx| {
            let confirmed = answer.await == Ok(1) && review.can_clean();
            if !permit.is_valid() {
                return;
            }
            drop(permit);
            let Ok(Some(task)) =
                Self::update_host(&this, cx.window_handle(), cx, |ws, window, cx| {
                    if ws.lock_screen.locked || ws.closing {
                        return None;
                    }
                    ws.restore_popup_focus(window, cx);
                    confirmed.then(|| review.clean(cx))
                })
            else {
                return;
            };
            let result = task.await;
            let _ = this.update(cx, |ws, cx| {
                let source = super::NoticeSource::RdpStaging;
                match result {
                    Cleanup::Stale => return,
                    Cleanup::Complete => ws.notices.resolve(source),
                    Cleanup::OnClipboard => ws
                        .notices
                        .report(source, Message::new(i18n_key::RDP_STAGED_CURRENT)),
                    Cleanup::Failed => ws
                        .notices
                        .report(source, Message::new(i18n_key::RDP_STAGED_FAILED)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_transfer_status(
        &self,
        width: f32,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let entries = self.collect_transfers(window.window_handle().window_id(), cx, false);
        let storage = Staging::usage(cx);
        if entries.is_empty() && storage.is_none() {
            return None;
        }
        let failed = entries.iter().any(|entry| entry.failed > 0);
        let count: usize = entries.iter().map(|entry| entry.count).sum();
        let staged = storage.map(staged_label);
        let tooltip = entries
            .iter()
            .map(|entry| entry.label.as_str())
            .chain(staged.as_deref())
            .collect::<Vec<_>>()
            .join("\n");
        let single = entries.first().filter(|_| count == 1);
        let target = single
            .filter(|_| storage.is_none())
            .map(|entry| entry.target);
        let color = if failed {
            ui::colors().warning
        } else {
            ui::colors().muted
        };
        let icon = if failed {
            Icon::Warning
        } else if count == 0 {
            Icon::Copy
        } else if let Some(entry) = single {
            entry.target.source.icon()
        } else {
            Icon::Folder
        };
        let menu = Menu::Transfers(window.window_handle().window_id());
        // Keep a press tied to its action across queue updates.
        let id = match target {
            Some(job) => job.element_id(),
            None if count == 0 => "review-rdp-files".into(),
            None => "background-transfers".into(),
        };
        let metric = if count == 0 {
            let size = format_bytes(storage?);
            if width >= 120. {
                format!("RDP · {size}")
            } else {
                size
            }
        } else if let Some(first) = single
            && width >= 80.
        {
            first
                .metric
                .clone()
                .unwrap_or_else(|| first.target.source.label().into())
        } else {
            count.to_string()
        };
        Some(
            div()
                .id(id)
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
                .when_some(target.filter(|_| width >= 120.), |button, target| {
                    button.child(self.session_label(target.pane, ""))
                })
                .child(div().min_w_0().truncate().child(metric))
                .map(ui::preserve_input_focus)
                .on_click(cx.listener(move |this, _, window, cx| {
                    if this.menu_in(window) == Some(menu) {
                        this.dismiss_menu(window, cx);
                        cx.notify();
                    } else if count == 0 {
                        this.review_rdp_files(window, cx);
                    } else if let Some(target) = target {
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

    fn background_uploads(
        owner: &gpui::Entity<Workspace>,
        cx: &mut gpui::VisualTestContext,
    ) -> (usize, [usize; 2], [std::net::TcpStream; 2]) {
        let (first, peer_one, _) = crate::app::terminal_view::upload_request();
        let (second, peer_two, _) = crate::app::terminal_view::upload_request();
        owner.update_in(cx, |ws, window, cx| {
            let home = ws.primary.focused();
            let uploads = [("one", first), ("two", second)].map(|(name, session)| {
                let slot = ws.reserve_pane(None, None);
                ws.add_session(
                    Profile::local(name, LocalConfig::default()),
                    Ok(session),
                    slot,
                    window,
                    cx,
                );
                ws.primary.focused()
            });
            ws.focus_pane(home, window, cx);
            window.activate_window();
            (home, uploads, [peer_one, peer_two])
        })
    }

    #[gpui::test]
    fn status_popups_leave_the_search_selection_and_paste_in_the_original_pane(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::NoticeSource;
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        cx.simulate_resize(gpui::size(px(1490.), px(780.)));
        let (home, _, _peers) = background_uploads(&owner, cx);
        owner.update_in(cx, |ws, window, cx| {
            ws.notices.report(
                NoticeSource::Workspace,
                "save interrupted".to_owned().into(),
            );
            ws.notices
                .report(NoticeSource::Sync, "sync interrupted".to_owned().into());
            ws.panes[&home].open_search(window, cx);
        });
        cx.run_until_parked();
        let search = cx.update(|window, cx| window.focused(cx).unwrap());
        for id in ["background-transfers", "workspace-notice-count"] {
            cx.simulate_keystrokes("ctrl-a");
            cx.simulate_input("error X");
            let trigger = cx.debug_bounds(id).unwrap().center();
            let paste =
                cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
            cx.simulate_keystrokes("shift-left ctrl-v");
            cx.simulate_click(trigger, Default::default());
            cx.run_until_parked();
            assert!(cx.debug_bounds("workspace-popup").is_none(), "{id}");
            assert!(cx.update(|window, _| search.is_focused(window)), "{id}");
            cx.update(|_, cx| paste.publish("4X".into(), cx));
            cx.run_until_parked();
            cx.simulate_keystrokes("shift-left");
            cx.simulate_click(trigger, Default::default());
            cx.run_until_parked();
            assert!(cx.debug_bounds("workspace-popup").is_some(), "{id}");
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            assert!(cx.update(|window, _| search.is_focused(window)), "{id}");
            assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), home);
            cx.simulate_input("2");
            cx.simulate_keystrokes("ctrl-a ctrl-c right");
            let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
            assert_eq!(copied.as_deref(), Some("error 42"));
        }
    }

    #[gpui::test]
    fn transfer_status_follows_a_detached_tab_and_ignores_a_stale_click(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        // Keep the waiting upload in the background. Focusing it during
        // asynchronous window creation would open the upload picker.
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            ws.open_profile(
                Profile::local("second", LocalConfig::default()),
                None,
                window,
                cx,
            );
            ws.move_dragged_tab(ws.primary.selected().unwrap().id, None, None, window, cx);
        });
        cx.run_until_parked();
        let handle = owner.read_with(cx, |ws, _| {
            ws.detached.values().next().unwrap().state.handle
        });
        let mut other = gpui::VisualTestContext::from_window(handle, cx);
        let (session, _peer, _request) = crate::app::terminal_view::upload_request();
        let tab = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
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
        let target = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            let target = ws
                .background_transfers(window.window_handle().window_id(), cx)
                .first()
                .expect("active upload")
                .target;
            ws.move_dragged_tab(tab, Some(handle.window_id()), None, window, cx);
            assert_eq!(ws.host_of_tab(tab), Some(handle));
            target
        });
        Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
            ws.set_active(0, window, cx)
        });
        other.run_until_parked();
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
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
    fn refining_transfer_search_reveals_the_same_job_without_undoing_manual_scroll(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        cx.simulate_resize(gpui::size(px(960.), px(192.)));
        let _uploads = [(); 3].map(|_| background_uploads(&owner, cx));
        cx.run_until_parked();
        let badge = cx.debug_bounds("background-transfers").unwrap();
        cx.simulate_click(badge.center(), Default::default());
        cx.simulate_input("o");
        cx.run_until_parked();
        let scroll = owner.read_with(cx, |ws, _| ws.primary.ui.menu.scroll.clone());
        cx.simulate_event(gpui::ScrollEvent {
            position: scroll.bounds().center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), -scroll.handle.max_offset().y)),
            ..Default::default()
        });
        cx.run_until_parked();
        assert!(scroll.top_item() > 0);
        owner.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert!(scroll.top_item() > 0, "refresh undid manual scrolling");
        cx.simulate_input("ne");
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.ui.menu.index), 0);
        assert_eq!(scroll.offset().y, px(0.), "the matching job stayed hidden");

        // "ZMODEM · one" contains both terms but not the literal phrase.
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("ZMODEM one");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("workspace-popup").is_some());
    }

    #[gpui::test]
    fn transfer_menu_survives_a_notice_and_never_activates_a_removed_job(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, workspace, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        let (home, [one, two], _peers) = background_uploads(&workspace, cx);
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
        let (point, second_tab) = workspace.read_with(cx, |ws, _| {
            let scroll = &ws.primary.ui.menu.scroll;
            let point = scroll.bounds_for_item(0).unwrap().center() + scroll.offset();
            assert!(scroll.bounds().contains(&point));
            (point, ws.primary.tabs.last().unwrap().id)
        });
        cx.simulate_mouse_down(point, gpui::MouseButton::Left, Default::default());
        workspace.update(cx, |ws, cx| ws.set_tab_pinned(second_tab, true, cx));
        cx.run_until_parked();
        cx.simulate_mouse_up(point, gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert_eq!(
                ws.primary.focused(),
                home,
                "a different job moved under the pointer"
            );
        });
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
        let (_dir, ws, ref mut cx) = super::super::test_support::workspace(app, Default::default());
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
