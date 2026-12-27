use super::{LeaveAction, Tab, Workspace, tab_windows::SessionWindow};
use crate::app::pane::Pane;
use gpui::{AnyWindowHandle, App, Context, PromptLevel, Window, WindowId};
use rustterm::config::Connection;
use rustterm::i18n::{messages as key, tr};

struct ClosingPane {
    name: String,
    running: bool,
    remote: bool,
    warnings: Vec<&'static str>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CloseTarget {
    Selection,
    Window,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CloseChoice {
    Cancel,
    Unprotected,
    All,
}

struct ClosingTab {
    id: usize,
    panes: Vec<usize>,
    protected: bool,
}

impl ClosingTab {
    // Only complete tabs are eligible. A warning on either side of a split
    // protects both sides, including nested splits.
    fn batch(tabs: &[Tab], ids: &[usize], panes: &[ClosingPane]) -> Vec<Self> {
        let mut selected = Vec::new();
        for tab in tabs {
            let members = tab.layout.leaves();
            if !members.iter().any(|id| ids.contains(id)) {
                continue;
            }
            if !members.iter().all(|id| ids.contains(id)) {
                return Vec::new();
            }
            let protected = ids
                .iter()
                .zip(panes)
                .any(|(id, pane)| members.contains(id) && !pane.warnings.is_empty());
            selected.push(Self {
                id: tab.id,
                panes: members,
                protected,
            });
        }
        selected
    }
}

pub(super) struct ClosePrompt {
    title: String,
    detail: Option<String>,
    confirm: &'static str,
}

impl ClosePrompt {
    fn with_drafts<'a>(
        prompt: Option<Self>,
        hosts: impl IntoIterator<Item = &'a SessionWindow>,
        quit: bool,
        cx: &App,
    ) -> Option<Self> {
        let mut command = false;
        let mut forwarding = false;
        for host in hosts {
            command |= host.ui.palette.has_command_edits(cx);
            forwarding |= host.dock.edited_ports(cx).is_some();
        }
        if !command && !forwarding {
            return prompt;
        }
        let mut prompt = prompt.unwrap_or_else(|| Self {
            title: tr(if quit {
                key::WORKSPACE_QUIT_CONFIRM
            } else if forwarding {
                key::CONNECTIONS_UNSAVED_CHANGES
            } else {
                key::WORKSPACE_DISCARD_COMMAND
            })
            .to_owned(),
            detail: None,
            confirm: if quit {
                key::WORKSPACE_QUIT
            } else {
                key::COMMON_CLOSE
            },
        });
        let mut details: Vec<_> = prompt.detail.into_iter().collect();
        if command {
            details.push(format!(
                "{}\n{}",
                tr(key::WORKSPACE_SAVED_COMMAND),
                tr(key::WORKSPACE_CLOSE_UNSAVED_EDITS)
            ));
        }
        if forwarding {
            details.push(tr(key::PORTS_RULE_UNSAVED).to_owned());
        }
        prompt.detail = Some(details.join("\n\n"));
        Some(prompt)
    }

    fn for_panes(panes: &[ClosingPane]) -> Option<Self> {
        let running = panes.iter().filter(|pane| pane.running).count();
        if running == 0 && panes.iter().all(|pane| pane.warnings.is_empty()) {
            return None;
        }
        let mut details = Vec::new();
        let (title, confirm) = if let [pane] = panes {
            let (title, confirm) = if pane.running && pane.remote {
                (
                    key::WORKSPACE_DISCONNECT_NAMED_SESSION,
                    key::COMMON_DISCONNECT,
                )
            } else {
                (
                    key::WORKSPACE_CLOSE_NAMED_SESSION,
                    if pane.running {
                        key::WORKSPACE_END_AND_CLOSE
                    } else {
                        key::COMMON_CLOSE
                    },
                )
            };
            (rustterm::trf!(title, name = pane.name), confirm)
        } else {
            if running > 0 {
                details.push(rustterm::trf!(
                    key::WORKSPACE_CLOSE_RUNNING_SESSIONS,
                    count = running
                ));
            }
            (
                rustterm::trf!(key::WORKSPACE_CLOSE_PANES_CONFIRMATION, count = panes.len()),
                if running > 0 {
                    key::WORKSPACE_END_AND_CLOSE
                } else {
                    key::COMMON_CLOSE
                },
            )
        };
        details.extend(Self::warnings(panes));
        Some(Self {
            title,
            detail: (!details.is_empty()).then(|| details.join("\n\n")),
            confirm,
        })
    }

    fn for_exit(panes: &[ClosingPane], multiple_windows: bool) -> Option<Self> {
        let running = panes.iter().filter(|pane| pane.running).count();
        let mut details: Vec<_> = Self::warnings(panes).collect();
        if running == 0 && details.is_empty() {
            return None;
        }
        if multiple_windows {
            details.insert(0, tr(key::WORKSPACE_QUIT_ALL_WINDOWS).to_owned());
        }
        Some(Self {
            title: if running == 0 {
                tr(key::WORKSPACE_QUIT_CONFIRM).to_owned()
            } else {
                rustterm::trf!(
                    key::WORKSPACE_END_RUNNING_SESSIONS_AND_QUIT,
                    running = running
                )
            },
            detail: (!details.is_empty()).then(|| details.join("\n\n")),
            confirm: key::WORKSPACE_QUIT,
        })
    }

    fn warnings(panes: &[ClosingPane]) -> impl Iterator<Item = String> {
        panes
            .iter()
            .filter(|pane| !pane.warnings.is_empty())
            .map(|pane| {
                let warnings = pane
                    .warnings
                    .iter()
                    .map(|key| tr(key))
                    .collect::<Vec<_>>()
                    .join("\n");
                if panes.len() == 1 {
                    warnings
                } else {
                    format!("{}\n{}", pane.name, warnings)
                }
            })
    }

    pub(super) fn ask(
        self,
        window: &mut Window,
        cx: &mut App,
    ) -> impl Future<Output = bool> + use<> {
        let response = self.ask_batch(&[], window, cx);
        async move { response.await == CloseChoice::All }
    }

    fn ask_batch(
        self,
        batch: &[ClosingTab],
        window: &mut Window,
        cx: &mut App,
    ) -> impl Future<Output = CloseChoice> + use<> {
        let total = batch.len();
        let count = batch.iter().filter(|tab| tab.protected).count();
        let mut prompt = self;
        if total > 1 {
            prompt.title = rustterm::trf!(key::WORKSPACE_CLOSE_TABS_SUMMARY, total = total);
            prompt.confirm = key::WORKSPACE_CLOSE_ALL_TARGETS;
        }
        if total > 1 && count > 0 {
            let summary = rustterm::trf!(key::WORKSPACE_TABS_WITH_WORK, count = count);
            prompt.detail = Some(format!(
                "{summary}\n\n{}",
                prompt.detail.unwrap_or_default()
            ));
        }
        let partial = (count > 0 && count < total)
            .then(|| rustterm::trf!(key::WORKSPACE_CLOSE_UNPROTECTED, count = total - count));
        let mut answers = vec![tr(key::COMMON_CANCEL)];
        answers.extend(partial.as_deref());
        let all = answers.len();
        answers.push(tr(prompt.confirm));
        let response = window.prompt(
            PromptLevel::Warning,
            &prompt.title,
            prompt.detail.as_deref(),
            &answers,
            cx,
        );
        async move {
            match response.await {
                Ok(index) if index == all => CloseChoice::All,
                Ok(1) => CloseChoice::Unprotected,
                _ => CloseChoice::Cancel,
            }
        }
    }
}

impl Workspace {
    pub(super) fn exit_prompt(&self, cx: &App) -> Option<ClosePrompt> {
        let panes: Vec<_> = self
            .all_tabs()
            .flat_map(|tab| tab.layout.pane_ids())
            .filter_map(|id| self.closing_pane(id, cx))
            .collect();
        ClosePrompt::with_drafts(
            ClosePrompt::for_exit(&panes, !self.detached.is_empty()),
            self.hosts(),
            true,
            cx,
        )
    }

    fn closing_pane(&self, id: usize, cx: &App) -> Option<ClosingPane> {
        let pane = self.panes.get(&id)?;
        let mut warnings = Vec::new();
        let name = match pane {
            Pane::Terminal(view) => {
                let view = view.read(cx);
                view.append_transfer_warnings(&mut warnings);
                view.display_name().to_owned()
            }
            _ => self
                .pane_display_name(id)
                .unwrap_or_else(|| tr(key::WORKSPACE_SESSION).to_owned()),
        };
        if let Pane::Database(view) = pane {
            let database = view.read(cx);
            if database.has_pending_transaction() {
                warnings.push(key::WORKSPACE_CLOSE_TRANSACTION);
            }
            if database.has_unsaved_documents() {
                warnings.push(key::WORKSPACE_CLOSE_UNSAVED_EDITS);
            }
        } else if pane.has_unsaved_changes(cx) {
            warnings.push(key::WORKSPACE_CLOSE_UNSAVED_EDITS);
        }
        if let Pane::Rdp(view) = pane
            && let Some((_, direction)) = view.read(cx).active_transfer()
        {
            direction.append_warning(&mut warnings);
        }
        if let Some(files) = self.panes.files(id) {
            files.read(cx).append_close_warnings(&mut warnings);
        }
        let remote = self
            .pane_profiles
            .get(&id)
            .is_some_and(|p| !matches!(p.connection, Connection::Local(_) | Connection::Sqlite(_)));
        Some(ClosingPane {
            name,
            running: pane.is_running(cx),
            remote,
            warnings,
        })
    }

    pub(super) fn confirm_close(
        &mut self,
        ids: Vec<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.confirm_pane_loss(ids, CloseTarget::Selection, window, cx);
    }

    /// The native close button and the title bar use the same transaction.
    /// Confirm only the sessions that will end in this window.
    pub(super) fn request_window_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let handle = window.window_handle();
        let id = handle.window_id();
        if self.workspace_handle(id).is_none() {
            return true;
        }
        if self.detached.is_empty() {
            return self.request_exit(window, cx);
        }
        if self.lock_screen.locked
            || self.closing
            || self.confirming_close
            || self.ui_for(window).dialog.has_pending_input(cx)
            || self.host_state(window).prompts.is_busy()
        {
            return false;
        }
        if handle == self.primary.state.handle {
            if self.modal_saving {
                return false;
            }
            if self.modal_dirty(cx) {
                self.request_leave_modal(LeaveAction::CloseWindow, window, cx);
                return false;
            }
        }
        let ids = self.window_pane_ids(id).collect();
        self.confirm_pane_loss(ids, CloseTarget::Window, window, cx);
        false
    }

    fn window_pane_ids(&self, id: WindowId) -> impl Iterator<Item = usize> {
        self.window_tabs(id)
            .0
            .iter()
            .flat_map(|tab| tab.layout.pane_ids())
    }

    fn next_primary_window(&self, cx: &App) -> Option<AnyWindowHandle> {
        let active = cx.active_window();
        // Keep the existing window order as the tie-breaker for unvisited windows.
        self.detached
            .values()
            .rev()
            .max_by_key(|host| {
                let visited = self
                    .panes
                    .mounted(host.focused())
                    .and_then(|entry| entry.ui.last_visit);
                (Some(host.state.handle) == active, visited)
            })
            .map(|host| host.state.handle)
    }

    // A native window must be released only after the close callback returns.
    fn schedule_window_close(
        &mut self,
        closing: AnyWindowHandle,
        expected: Vec<usize>,
        cx: &mut Context<Self>,
    ) {
        let host = if closing == self.primary.state.handle {
            let Some(next) = self.next_primary_window(cx) else {
                return;
            };
            next
        } else {
            closing
        };
        let epoch = self.primary.state.prompts.lock_epoch();
        self.confirming_close = true;
        cx.spawn(async move |owner, cx| {
            let result = Self::update_host(&owner, host, cx, |this, window, cx| {
                this.confirming_close = false;
                let id = closing.window_id();
                if this.lock_screen.locked
                    || this.closing
                    || this.primary.state.prompts.lock_epoch() != epoch
                    || this.workspace_handle(id) != Some(closing)
                    || !this.window_pane_ids(id).eq(expected.iter().copied())
                {
                    return;
                }
                if closing != this.primary.state.handle {
                    this.remove_hosted_panes(&expected, window, cx);
                } else if this.promote_window(window, &expected, cx) {
                    let _ = closing.update(cx, |_, old, _| old.remove_window());
                }
            });
            if result.is_err() {
                let _ = owner.update(cx, |this, _| this.confirming_close = false);
            }
        })
        .detach();
    }

    fn confirm_pane_loss(
        &mut self,
        ids: Vec<usize>,
        target: CloseTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.closing
            || self.lock_screen.locked
            || self.confirming_close
            || self.host_state(window).prompts.is_busy()
        {
            return;
        }
        let Some(panes) = ids
            .iter()
            .map(|id| self.closing_pane(*id, cx))
            .collect::<Option<Vec<_>>>()
        else {
            return;
        };
        let handle = window.window_handle();
        let closes_window = target == CloseTarget::Window
            || (handle != self.primary.state.handle
                && self
                    .window_pane_ids(handle.window_id())
                    .all(|id| ids.contains(&id)));
        let Some(prompt) = ClosePrompt::with_drafts(
            ClosePrompt::for_panes(&panes),
            closes_window.then(|| self.host(window)),
            false,
            cx,
        ) else {
            self.finish_close(ids, target, window, cx);
            return;
        };
        let Some(permit) = self.host_state(window).prompts.acquire() else {
            return;
        };
        let batch = match target {
            CloseTarget::Window => Vec::new(),
            CloseTarget::Selection => ClosingTab::batch(&self.host(window).tabs, &ids, &panes),
        };
        let response = prompt.ask_batch(&batch, window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let choice = response.await;
            crate::app::interaction::update_origin(&this, cx, |this, window, cx| {
                let valid = permit.is_valid();
                drop(permit);
                if !valid || this.closing {
                    return;
                }
                match choice {
                    CloseChoice::Cancel => {}
                    CloseChoice::Unprotected => {
                        let remaining = this.still_unprotected(batch, window, cx);
                        if !remaining.is_empty() {
                            this.remove_hosted_panes(&remaining, window, cx);
                        }
                    }
                    CloseChoice::All => {
                        if this.new_close_risks(&ids, &panes, cx) {
                            this.confirm_pane_loss(ids, target, window, cx);
                        } else {
                            this.finish_close(ids, target, window, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // Intersect the original choice with complete tabs that are still safe.
    // A finished transfer must not expand the selection after the user saw it.
    fn still_unprotected(&self, batch: Vec<ClosingTab>, window: &Window, cx: &App) -> Vec<usize> {
        let tabs = &self.host(window).tabs;
        batch
            .into_iter()
            .filter(|tab| !tab.protected)
            .filter(|tab| {
                tabs.iter().any(|current| {
                    current.id == tab.id && current.layout.pane_ids().eq(tab.panes.iter().copied())
                })
            })
            .filter(|tab| {
                tab.panes.iter().all(|&id| {
                    self.closing_pane(id, cx)
                        .is_some_and(|pane| pane.warnings.is_empty())
                })
            })
            .flat_map(|tab| tab.panes)
            .collect()
    }

    fn new_close_risks(&self, ids: &[usize], original: &[ClosingPane], cx: &App) -> bool {
        ids.iter().zip(original).any(|(&id, old)| {
            self.closing_pane(id, cx).is_some_and(|pane| {
                (!old.running && pane.running)
                    || pane
                        .warnings
                        .iter()
                        .any(|warning| !old.warnings.contains(warning))
            })
        })
    }

    fn finish_close(
        &mut self,
        ids: Vec<usize>,
        target: CloseTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target {
            CloseTarget::Selection => self.remove_hosted_panes(&ids, window, cx),
            CloseTarget::Window => self.schedule_window_close(window.window_handle(), ids, cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn bulk_close_protects_a_whole_split_with_an_upload(app: &mut gpui::TestAppContext) {
        use crate::app::layout::Axis;
        use rustterm::config::Profile;
        let (_dir, ws, ref mut cx) = super::super::test_support::workspace(app, Default::default());
        let (upload, _peer, _request) = crate::app::terminal_view::upload_request();
        let (first, split) = ws.update_in(cx, |ws, window, cx| {
            let first = ws.primary.focused();
            let slot = ws.reserve_pane(None, None);
            ws.add_session(
                Profile::local("left", Default::default()),
                Err(anyhow::anyhow!("offline")),
                slot,
                window,
                cx,
            );
            let right = ws.reserve_pane(None, Some((slot.id, Axis::Horizontal)));
            ws.add_session(
                Profile::local("upload", Default::default()),
                Ok(upload),
                right,
                window,
                cx,
            );
            assert_eq!(ws.primary.tabs.len(), 2);
            ws.confirm_hosted_close(vec![first, slot.id, right.id], window, cx);
            (first, [slot.id, right.id])
        });
        cx.run_until_parked();
        let (title, detail) = cx.cx.pending_prompt().expect("batch confirmation");
        assert_eq!(
            title,
            rustterm::trf!(key::WORKSPACE_CLOSE_TABS_SUMMARY, total = 2usize)
        );
        assert!(detail.contains(&rustterm::trf!(
            key::WORKSPACE_TABS_WITH_WORK,
            count = 1usize
        )));
        assert!(detail.contains(tr(key::WORKSPACE_CLOSE_UPLOADS)));
        cx.cx.simulate_prompt_answer(&rustterm::trf!(
            key::WORKSPACE_CLOSE_UNPROTECTED,
            count = 1usize
        ));
        cx.run_until_parked();
        cx.read(|cx| {
            let ws = ws.read(cx);
            assert!(!ws.panes.contains_key(&first));
            assert_eq!(ws.primary.tabs.len(), 1);
            assert_eq!(ws.primary.tabs[0].layout.leaves(), split);
            assert!(ws.panes[&split[1]].is_running(cx));
        });
    }

    #[gpui::test]
    fn partial_close_skips_work_that_started_after_the_prompt(app: &mut gpui::TestAppContext) {
        use rustterm::config::Profile;
        let (_dir, ws, ref mut cx) = super::super::test_support::workspace(app, Default::default());
        let (upload, _peer, _request) = crate::app::terminal_view::upload_request();
        let (next, _other_peer, _other_request) = crate::app::terminal_view::upload_request();
        let (first, busy, later) = ws.update_in(cx, |ws, window, cx| {
            let first = ws.primary.focused();
            let busy = ws.reserve_pane(None, None);
            ws.add_session(
                Profile::local("busy", Default::default()),
                Ok(upload),
                busy,
                window,
                cx,
            );
            let later = ws.reserve_pane(None, None);
            ws.add_session(
                Profile::local("later", Default::default()),
                Err(anyhow::anyhow!("offline")),
                later,
                window,
                cx,
            );
            ws.confirm_hosted_close(vec![first, busy.id, later.id], window, cx);
            (first, busy.id, later.id)
        });
        cx.run_until_parked();
        ws.update_in(cx, |ws, window, cx| {
            let slot = ws.reserve_pane(Some(later), None);
            ws.add_session(
                Profile::local("later", Default::default()),
                Ok(next),
                slot,
                window,
                cx,
            );
        });
        cx.cx.simulate_prompt_answer(&rustterm::trf!(
            key::WORKSPACE_CLOSE_UNPROTECTED,
            count = 2usize
        ));
        cx.run_until_parked();
        cx.read(|cx| {
            let ws = ws.read(cx);
            assert!(!ws.panes.contains_key(&first));
            assert!(ws.panes[&busy].is_running(cx));
            assert!(ws.panes[&later].is_running(cx));
        });
    }

    #[gpui::test]
    fn disconnect_in_the_session_menu_protects_the_same_upload_as_quit(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::menus::MenuAction;
        use rustterm::config::{LocalConfig, Profile};

        let (_dir, ws, ref mut cx) = super::super::test_support::workspace(app, Default::default());
        let (session, _peer, _request) = crate::app::terminal_view::upload_request();
        let id = ws.update_in(cx, |ws, window, cx| {
            let slot = ws.reserve_pane(None, None);
            ws.add_session(
                Profile::local("build", LocalConfig::default()),
                Ok(session),
                slot,
                window,
                cx,
            );
            let id = ws.primary.focused();
            assert!(
                ws.exit_prompt(cx)
                    .unwrap()
                    .detail
                    .unwrap()
                    .contains(tr(key::WORKSPACE_CLOSE_UPLOADS))
            );
            let Pane::Terminal(view) = &ws.panes[&id] else {
                panic!("expected a terminal");
            };
            let (target, _) = view.read(cx).connection_command();
            ws.menu_action(MenuAction::TerminalConnection(target), window, cx);
            id
        });
        cx.run_until_parked();
        let (_, detail) = cx
            .cx
            .pending_prompt()
            .expect("would stop the active upload");
        assert!(detail.contains(tr(key::WORKSPACE_CLOSE_UPLOADS)));
        cx.cx.simulate_prompt_answer(tr(key::COMMON_CANCEL));
        cx.run_until_parked();
        cx.read(|cx| assert!(ws.read(cx).panes[&id].is_running(cx)));
    }

    #[test]
    fn quitting_with_only_unsaved_changes_still_reports_the_specific_loss() {
        let pane = ClosingPane {
            name: "inventory".into(),
            running: false,
            remote: true,
            warnings: vec![key::WORKSPACE_CLOSE_UNSAVED_EDITS],
        };
        let prompt = ClosePrompt::for_exit(&[pane], false).unwrap();
        assert_eq!(prompt.title, tr(key::WORKSPACE_QUIT_CONFIRM));
        assert_eq!(
            prompt.detail.as_deref(),
            Some(tr(key::WORKSPACE_CLOSE_UNSAVED_EDITS))
        );
        assert_eq!(prompt.confirm, key::WORKSPACE_QUIT);
        assert!(ClosePrompt::for_exit(&[], true).is_none());
    }

    #[test]
    fn close_prompt_names_the_session_and_only_describes_actual_losses() {
        let mut ssh = ClosingPane {
            name: "web:2".into(),
            running: true,
            remote: true,
            warnings: Vec::new(),
        };
        let prompt = ClosePrompt::for_panes(std::slice::from_ref(&ssh)).unwrap();
        assert_eq!(
            prompt.title,
            rustterm::trf!(key::WORKSPACE_DISCONNECT_NAMED_SESSION, name = "web:2")
        );
        assert!(prompt.detail.is_none());
        ssh.running = false;
        assert!(ClosePrompt::for_panes(std::slice::from_ref(&ssh)).is_none());
        ssh.warnings.push(key::WORKSPACE_CLOSE_UPLOADS);
        let prompt = ClosePrompt::for_panes(std::slice::from_ref(&ssh)).unwrap();
        assert_eq!(
            prompt.detail.as_deref(),
            Some(tr(key::WORKSPACE_CLOSE_UPLOADS))
        );
        let database = ClosingPane {
            name: "inventory".into(),
            running: true,
            remote: true,
            warnings: vec![key::WORKSPACE_CLOSE_TRANSACTION],
        };
        let detail = ClosePrompt::for_panes(&[ssh, database])
            .unwrap()
            .detail
            .unwrap();
        for text in [
            "web:2",
            "inventory",
            tr(key::WORKSPACE_CLOSE_UPLOADS),
            tr(key::WORKSPACE_CLOSE_TRANSACTION),
        ] {
            assert!(detail.contains(text));
        }
        assert!(!detail.contains(tr(key::WORKSPACE_CLOSE_DOWNLOADS)));
    }
}
