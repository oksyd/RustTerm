use super::{Modal, Workspace, connection_kind::ConnectionKind};
use crate::app::connection_progress::{Note, gateway_step};
use gpui::{App, Context, Window};
use rustterm::{config::Profile, connection_progress::Step};

impl Workspace {
    pub(super) fn connection_note(&self, id: usize, cx: &App) -> Option<Note> {
        let attempt = self.pane_ui.get(&id)?.attempt.as_ref()?;
        let pane = self.panes.get(&id)?;
        let failed = pane.connection_failed(cx);
        if !failed && !pane.is_connecting(cx) {
            return None;
        }
        let mut note = attempt.note(failed, cx)?;
        note.can_review = failed
            && self.review_target(id, note.current).is_some()
            && !self.grouped_gateway(id, cx);
        Some(note)
    }

    fn review_target(&self, id: usize, step: Step) -> Option<&Profile> {
        let saved = &self.config.profiles;
        if self.pane_profiles.change(id, saved).is_some() {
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

    pub(super) fn review_connection(
        &mut self,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(step) = self.review_step(id, cx) else {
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
                    || ws.review_step(id, cx) != Some(step)
                {
                    return;
                }
                let Some(profile) = ws.review_target(id, step).cloned() else {
                    return;
                };
                let kind = ConnectionKind::of(&profile.connection).profile_kind();
                ws.edit_profile(Some(profile), kind, window, cx);
                if let Some(Modal::Profile(form)) = &ws.primary.ui.dialog.modal {
                    form.update(cx, |form, cx| form.review_step(step, window, cx));
                }
            },
        );
    }
}
