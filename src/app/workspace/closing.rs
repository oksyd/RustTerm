use super::{LeaveAction, Workspace};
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

pub(super) struct ClosePrompt {
    title: String,
    detail: Option<String>,
    confirm: &'static str,
}

impl ClosePrompt {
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
        let response = window.prompt(
            PromptLevel::Warning,
            &self.title,
            self.detail.as_deref(),
            &[tr(key::COMMON_CANCEL), tr(self.confirm)],
            cx,
        );
        async move { response.await == Ok(1) }
    }
}

impl Workspace {
    pub(super) fn exit_prompt(&self, cx: &App) -> Option<ClosePrompt> {
        let panes: Vec<_> = self
            .all_tabs()
            .flat_map(|tab| tab.layout.pane_ids())
            .filter_map(|id| self.closing_pane(id, cx))
            .collect();
        ClosePrompt::for_exit(&panes, !self.detached.is_empty())
    }

    fn closing_pane(&self, id: usize, cx: &App) -> Option<ClosingPane> {
        let pane = self.panes.get(&id)?;
        let mut warnings = Vec::new();
        let name = match pane {
            Pane::Terminal(view) => {
                let view = view.read(cx);
                if view.is_container() && view.is_running() {
                    warnings.push(key::DOCKER_CONSOLE_CLOSE_HINT);
                }
                warnings.extend(view.active_transfer_warning());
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
            && view.read(cx).receiving_files()
        {
            warnings.push(key::WORKSPACE_CLOSE_DOWNLOADS);
        }
        if let Some(files) = self.files.get(&id) {
            files.read(cx).append_close_warnings(&mut warnings);
        }
        let remote =
            self.pane_profiles.get(&id).is_some_and(|p| {
                !matches!(p.connection, Connection::Local(_) | Connection::Sqlite(_))
            }) || matches!(pane, Pane::Terminal(view) if view.read(cx).is_container());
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
        self.confirm_pane_loss(ids, window, cx, |this, ids, window, cx| {
            this.remove_hosted_panes(&ids, window, cx);
        });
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
            || self.ui_for(window).dialog.composing(cx)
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
        self.confirm_pane_loss(ids, window, cx, move |this, ids, _, cx| {
            this.schedule_window_close(handle, ids, cx);
        });
        false
    }

    fn window_pane_ids(&self, id: WindowId) -> impl Iterator<Item = usize> {
        self.window_tabs(id)
            .0
            .iter()
            .flat_map(|tab| tab.layout.pane_ids())
    }

    // A native window must be released only after the close callback returns.
    fn schedule_window_close(
        &mut self,
        closing: AnyWindowHandle,
        expected: Vec<usize>,
        cx: &mut Context<Self>,
    ) {
        let host = if closing == self.primary.state.handle {
            let Some(next) = self.detached.values().next() else {
                return;
            };
            next.state.handle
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
        window: &mut Window,
        cx: &mut Context<Self>,
        finish: impl FnOnce(&mut Self, Vec<usize>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.confirming_close || self.host_state(window).prompts.is_busy() {
            return;
        }
        let panes: Vec<_> = ids
            .iter()
            .filter_map(|id| self.closing_pane(*id, cx))
            .collect();
        let Some(prompt) = ClosePrompt::for_panes(&panes) else {
            finish(self, ids, window, cx);
            return;
        };
        let Some(permit) = self.host_state(window).prompts.acquire() else {
            return;
        };
        let response = prompt.ask(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let yes = response.await;
            let _ = cx.update(|window, cx| {
                this.update(cx, |this, cx| {
                    let valid = permit.is_valid();
                    drop(permit);
                    if yes && valid && !this.closing {
                        finish(this, ids, window, cx);
                    }
                    cx.notify();
                })
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
