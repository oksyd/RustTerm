use super::{Modal, Workspace};
use crate::app::{
    connection_progress::{Note, gateway_step},
    pane::{Pane, PaneEvent},
};
use gpui::{App, Context, Window};
use rustterm::{
    config::{Profile, Uuid},
    connection_progress::Step,
};

mod card;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ReviewedAttempt {
    pane: usize,
    origin: gpui::WindowId,
    attempt: Uuid,
    lock_epoch: u64,
}

impl Workspace {
    pub(super) fn pending_connection_note(&self, id: usize, cx: &App) -> Option<Note> {
        let note = self
            .panes
            .mounted(id)?
            .ui
            .attempt
            .as_ref()?
            .note(false, cx)?;
        let pane = self.panes.get(&id)?;
        // Authentication and tunnel setup can outlive a startup scheduler slot.
        let pending = match pane {
            Pane::Pve(view) => view.read(cx).opening_connection(),
            Pane::Terminal(view) => {
                view.read(cx).is_connecting() || view.read(cx).is_authenticating()
            }
            _ => pane.is_connecting(cx),
        };
        pending.then_some(note)
    }

    pub(super) fn connection_note(&self, id: usize, cx: &App) -> Option<Note> {
        if !self.panes.get(&id)?.connection_failed(cx) {
            return self.pending_connection_note(id, cx);
        }
        let attempt = self.panes.mounted(id)?.ui.attempt.as_ref()?;
        let mut note = attempt.note(true, cx)?;
        note.can_review =
            self.review_target(id, note.current).is_some() && !self.grouped_gateway(id, cx);
        Some(note)
    }

    fn review_target(&self, id: usize, step: Step) -> Option<&Profile> {
        let saved = &self.config.profiles;
        if !self.target_unchanged(id) {
            return None;
        }
        let profile = self.pane_profiles.current(&id)?;
        let target = profile
            .connection
            .ssh_profile()
            .filter(|_| gateway_step(step))
            .unwrap_or(profile.id);
        saved.iter().find(|item| item.id == target)
    }

    fn review_step(&self, id: usize, cx: &App) -> Option<Step> {
        self.gateway_issue_step(id, cx).or_else(|| {
            self.connection_note(id, cx)
                .filter(|note| note.failed)
                .map(|note| note.current)
        })
    }

    fn failed_attempt(&self, pane: usize, cx: &App) -> Option<ReviewedAttempt> {
        let attempt = self.panes.mounted(pane)?.ui.attempt.as_ref()?;
        let origin = self.pane_window(pane)?.window_id();
        self.panes
            .get(&pane)?
            .connection_failed(cx)
            .then(|| ReviewedAttempt {
                pane,
                origin,
                attempt: attempt.id,
                lock_epoch: self.primary.state.prompts.lock_epoch(),
            })
    }

    fn review_window_available(&self, review: ReviewedAttempt, cx: &App) -> bool {
        // The primary window hosts the editor itself. A detached window can
        // independently start a different interaction while it is open.
        self.detached.get(&review.origin).is_none_or(|host| {
            !host.ui.blocks_session_change()
                && !host.state.prompts.is_busy()
                && !self.awaiting_verification(host.focused(), cx)
        })
    }

    pub(super) fn return_from_review(&self, review: ReviewedAttempt, cx: &mut App) {
        // Keep the original tab and input untouched, including any new work
        // started in the detached window while the editor was open.
        if cx.active_window() == Some(self.primary.state.handle)
            && let Some(host) = self.detached.get(&review.origin)
            && host.focused() == review.pane
            && self.review_window_available(review, cx)
        {
            let _ = host
                .state
                .handle
                .update(cx, |_, window, _| window.activate_window());
        }
    }

    fn current_review(&self, cx: &App) -> Option<ReviewedAttempt> {
        let Modal::Profile {
            retry: Some(retry), ..
        } = self.primary.ui.dialog.modal.as_ref()?
        else {
            return None;
        };
        self.failed_attempt(retry.pane, cx)
            .filter(|current| current == retry)
    }

    pub(super) fn retry_on_save(&self, cx: &App) -> Option<ReviewedAttempt> {
        self.current_review(cx)
            .filter(|review| self.review_window_available(*review, cx))
    }

    pub(super) fn reviewing_connection(&self, id: usize, cx: &App) -> bool {
        self.current_review(cx)
            .is_some_and(|review| review.pane == id)
    }

    pub(super) fn retry_after_save(
        &mut self,
        retry: ReviewedAttempt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = retry.pane;
        // Saving is asynchronous. Check again before activating another window.
        if self.failed_attempt(id, cx) != Some(retry) || !self.review_window_available(retry, cx) {
            return;
        }
        self.in_pane_window(id, window, cx, move |ws, window, cx| {
            if ws.failed_attempt(id, cx) == Some(retry)
                && !ws.input_composing(window, cx)
                && ws.switch_session(id, window, cx).is_ok()
            {
                // A new destination or tunnel still needs the normal manual review.
                ws.pane_event(&PaneEvent::Reconnect(id), window, cx);
            }
        });
    }

    pub(super) fn review_connection(
        &mut self,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(step) = self.review_step(id, cx) else {
            return;
        };
        let Some(retry) = self.failed_attempt(id, cx) else {
            return;
        };
        self.in_workspace_window(
            self.primary.state.handle,
            window,
            cx,
            move |ws, window, cx| {
                // A detached session must not replace a prompt or a draft in the main window.
                if ws.primary.state.prompts.is_busy()
                    || ws.primary.ui.blocks_session_change()
                    || ws.active_authentication(window, cx).is_some()
                    || ws.input_composing(window, cx)
                    || ws.failed_attempt(id, cx) != Some(retry)
                    || ws.review_step(id, cx) != Some(step)
                {
                    return;
                }
                let Some(profile) = ws.review_target(id, step).cloned() else {
                    return;
                };
                let shared_gateway =
                    matches!(step, Step::Vpn | Step::Proxy) && profile.vpn_profile.is_some();
                ws.edit_profile(profile.into(), window, cx);
                // Apply the dialog's default focus before selecting the field for this failure.
                ws.bind_modal(window, cx);
                if let Some(Modal::Profile {
                    form,
                    retry: pending,
                }) = &mut ws.primary.ui.dialog.modal
                {
                    *pending = Some(retry);
                    form.update(cx, |form, cx| {
                        if shared_gateway {
                            form.review_vpn(window, cx);
                        } else {
                            form.review_step(step, window, cx);
                        }
                    });
                }
            },
        );
    }
}
