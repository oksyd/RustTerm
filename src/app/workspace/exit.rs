//! Quitting is cancellable until all pending saves have been reviewed.
use super::{LeaveAction, NoticeSource, Pane, Workspace};
use crate::app::{UpdateAction, diagnostics};
use gpui::{Context, PromptLevel, Window};
use rustterm::i18n::{messages as i18n_key, tr};
use std::time::Duration;

impl Workspace {
    pub(super) fn request_exit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.confirm_exit(false, window, cx)
    }
    pub(super) fn confirm_exit(
        &mut self,
        restart: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.lock_screen.locked {
            return self.close_locked(window, cx);
        }
        if self.modal_saving || self.primary.ui.dialog.has_pending_input(cx) {
            return false;
        }
        if self.modal_dirty(cx) {
            // A detached window can request Quit, but only the primary window
            // can resolve its draft before the application-wide confirmation.
            let generation = self.modal_generation;
            self.in_workspace_window(
                self.primary.state.handle,
                window,
                cx,
                move |ws, window, cx| {
                    if ws.modal_generation == generation {
                        ws.request_leave_modal(LeaveAction::Exit, window, cx);
                    }
                },
            );
            return false;
        }
        self.primary.ui.menu.close();
        if self.confirming_close {
            return false;
        }
        // The quit dialog lists losses across the application. Hold each
        // window's gate until the user cancels or the exit transaction ends.
        let Some(permits) = self
            .hosts()
            .map(|host| host.state.prompts.acquire())
            .collect::<Option<Vec<_>>>()
        else {
            return false;
        };
        let still_valid = move || permits.iter().all(|permit| permit.is_valid());
        self.confirming_close = true;
        let response = self.exit_prompt(cx).map(|prompt| prompt.ask(window, cx));
        cx.spawn_in(window, async move |this, cx| {
            let accepted = match response {
                Some(response) => response.await,
                None => true,
            };
            if !accepted || !still_valid() {
                let _ = this.update(cx, Self::cancel_exit);
                return;
            }
            if this.update(cx, Self::prepare_exit).is_err() {
                return;
            }
            // Share the existing six-second grace period across saving and shutdown.
            let mut ticks = 60;
            let done =
                Self::wait_for_exit(&this, cx, &mut ticks, |ws, _| !ws.pending_saves()).await;
            let saved = done && this.update(cx, |ws, _| !ws.save_failed()).unwrap_or(false);
            let approved = saved || (still_valid() && Self::confirm_unsaved_exit(cx).await);
            if !approved || !still_valid() {
                let _ = this.update(cx, Self::cancel_exit);
                return;
            }
            // No more cancellation points. A user who goes back must retain the
            // live sessions, transfers, port listeners and reconnect worker.
            if this.update(cx, Self::begin_shutdown).is_err() {
                return;
            }
            let stopped = Self::wait_for_exit(&this, cx, &mut ticks, |ws, cx| {
                ws.panes.values().all(|pane| !pane.is_running(cx))
            })
            .await;
            crate::app::interaction::update_origin(&this, cx, |this, window, cx| {
                if !stopped {
                    this.primary.state.record("forced-application-exit", 0);
                }
                this.finish_exit(restart, window, cx);
            });
        })
        .detach();
        false
    }

    fn cancel_exit(&mut self, cx: &mut Context<Self>) {
        self.confirming_close = false;
        cx.notify();
    }

    fn prepare_exit(&mut self, cx: &mut Context<Self>) {
        let pending: Vec<_> = self
            .panes
            .iter()
            .filter_map(|(&id, pane)| {
                let Pane::Rdp(desktop) = pane else {
                    return None;
                };
                desktop
                    .update(cx, |view, _| view.take_pending_view())
                    .map(|view| (id, view))
            })
            .collect();
        for (id, view) in pending {
            self.save_rdp_view(id, view, cx);
        }
        if self.capture_port_settings() || self.config_writer.failed() {
            self.save(cx);
        }
        self.persist_workspace(cx);
        self.flush_pending_workspace(cx);
        cx.notify();
    }

    pub(super) fn pending_saves(&self) -> bool {
        self.config_writer.saving() || self.layout_writer.saving() || self.pending_credentials > 0
    }

    pub(super) fn save_failed(&self) -> bool {
        self.config_writer.failed() || self.layout_writer.failed()
    }

    async fn wait_for_exit(
        owner: &gpui::WeakEntity<Self>,
        cx: &mut gpui::AsyncWindowContext,
        ticks: &mut u8,
        ready: impl Fn(&Self, &gpui::App) -> bool,
    ) -> bool {
        loop {
            if owner.update(cx, |ws, cx| ready(ws, cx)).unwrap_or(true) {
                return true;
            }
            if *ticks == 0 {
                return false;
            }
            *ticks -= 1;
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
        }
    }

    async fn confirm_unsaved_exit(cx: &mut gpui::AsyncWindowContext) -> bool {
        let response = cx.prompt(
            PromptLevel::Warning,
            tr(i18n_key::WORKSPACE_SOME_SAVE_OPERATIONS_ARE_STILL_UNCONFIRMED),
            Some(tr(
                i18n_key::WORKSPACE_GO_BACK_TO_REVIEW_ERRORS_AND_RETRY_QUITTING_NOW_MAY,
            )),
            &[
                tr(i18n_key::WORKSPACE_GO_BACK),
                tr(i18n_key::WORKSPACE_QUIT_ANYWAY),
            ],
        );
        response.await == Ok(1)
    }

    pub(super) fn begin_shutdown(&mut self, cx: &mut Context<Self>) {
        self.closing = true;
        self.ports.registry.stop_all();
        self.panes.clear_files();
        self.dismiss_modal(cx);
        let mut runs = 0;
        let mut snapshots = 0;
        for pane in self.panes.values() {
            if let Pane::Terminal(view) = pane {
                let (count, generated) = view.read(cx).metrics();
                runs += count;
                snapshots += generated;
            }
            pane.close(cx);
        }
        diagnostics::metrics(&self.paths.logs(), self.panes.len(), runs, snapshots);
        cx.notify();
    }

    pub(super) fn finish_exit(
        &mut self,
        restart: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.try_finish_exit(restart, window, cx) {
            return true;
        }
        // The install may have started while we were confirming or saving.
        // Resume this confirmed exit when the updater reports completion.
        self.confirming_close = true;
        if self.lock_screen.locked {
            self.lock_screen.error = Some(i18n_key::UPDATES_BUSY_EXIT.into());
        } else {
            self.notices
                .report(NoticeSource::Workspace, i18n_key::UPDATES_BUSY_EXIT.into());
        }
        self.updates_subscription =
            cx.observe_in(&self.updates, window, move |this, _, window, cx| {
                if !this.try_finish_exit(restart, window, cx) {
                    cx.notify();
                }
            });
        cx.notify();
        false
    }

    pub(super) fn try_finish_exit(
        &mut self,
        restart: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let updates = self.updates.read(cx);
        if !updates.prepare_exit() {
            return false;
        }
        if let Some(installation) = &updates.installation
            && let Some(action) = UpdateAction::on_close(installation.is_portable(), restart)
        {
            *self.exit_update.borrow_mut() = Some((action, installation.clone()));
        }
        #[cfg(windows)]
        drop(self.activation.take());
        // The workspace owns all sessions. After the confirmed exit, release
        // every native window so the app's final-window hook can terminate.
        let others = std::mem::take(&mut self.detached)
            .into_values()
            .map(|host| host.state.handle);
        for handle in std::iter::once(self.primary.state.handle).chain(others) {
            if handle != window.window_handle() {
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                });
            }
        }
        window.remove_window();
        true
    }
}
