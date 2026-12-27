use super::Workspace;
use crate::app::auth_prompt::AuthPrompt;
use crate::app::interaction::PromptGate;
use gpui::{App, AppContext, Context, Entity, Subscription, Window};

/// A conversation belongs to a single attempt. Dropping it closes the
/// receiver and releases pending replies, including queued rounds.
pub(super) struct Authentication {
    pub(super) prompt: Entity<AuthPrompt>,
    _subscription: Subscription,
}

impl Authentication {
    pub(super) fn new(pane: Option<usize>, gate: PromptGate, cx: &mut Context<Workspace>) -> Self {
        let prompt = cx.new(|cx| AuthPrompt::new(gate, cx));
        let subscription = Workspace::subscribe_hosted(
            move |ws| match pane {
                Some(id) => ws.pane_window(id),
                None => Some(ws.primary.state.handle),
            },
            &prompt,
            cx,
            move |ws, prompt, _, window, cx| {
                if !ws.lock_screen.locked && pane.is_none_or(|id| ws.window_focus(window) == id) {
                    if prompt.read(cx).is_active() {
                        ws.ui_for_mut(window).menu.close();
                    } else if prompt.read(cx).owns_focus(window, cx) || window.focused(cx).is_none()
                    {
                        ws.restore_focus(window, cx);
                    }
                }
                cx.notify();
            },
        );
        Self {
            prompt,
            _subscription: subscription,
        }
    }
}

impl Workspace {
    pub(super) fn end_authentication(
        &mut self,
        id: usize,
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        if let Some(previous) = self
            .panes
            .mounted_mut(id)
            .and_then(|entry| entry.authentication.take())
            && self.window_focus(window) == id
            && previous.prompt.read(cx).owns_focus(window, cx)
        {
            self.restore_focus(window, cx);
        }
    }

    #[cfg(test)]
    pub(super) fn start_authentication(
        &mut self,
        id: usize,
        cx: &mut Context<Self>,
    ) -> crate::app::auth_prompt::ChallengeSender {
        let binding = Authentication::new(Some(id), self.primary.state.prompts.clone(), cx);
        let sender = binding.prompt.read(cx).sender();
        self.panes.mounted_mut(id).unwrap().authentication = Some(binding);
        sender
    }

    pub(super) fn active_authentication(
        &self,
        window: &Window,
        cx: &App,
    ) -> Option<&Entity<AuthPrompt>> {
        self.probe_authentication(cx)
            .filter(|_| window.window_handle() == self.primary.state.handle)
            .or_else(|| self.session_authentication(window, cx))
    }

    pub(super) fn probe_authentication(&self, cx: &App) -> Option<&Entity<AuthPrompt>> {
        self.probe_auth
            .prompt
            .read(cx)
            .is_active()
            .then_some(&self.probe_auth.prompt)
    }

    pub(super) fn session_authentication(
        &self,
        window: &Window,
        cx: &App,
    ) -> Option<&Entity<AuthPrompt>> {
        if self.ui_for(window).blocks_session_change() {
            return None;
        }
        let binding = self
            .panes
            .mounted(self.window_focus(window))?
            .authentication
            .as_ref()?;
        binding
            .prompt
            .read(cx)
            .is_active()
            .then_some(&binding.prompt)
    }

    pub(super) fn authentication_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(prompt) = self.active_authentication(window, cx) else {
            return false;
        };
        if !prompt.read(cx).owns_focus(window, cx) {
            prompt.update(cx, |prompt, cx| prompt.focus(window, cx));
            cx.stop_propagation();
        } else if matches!(event.keystroke.key.as_str(), "tab" | "j") {
            self.navigate_session(event, window, cx);
        }
        true
    }

    pub(super) fn awaiting_verification(&self, id: usize, cx: &App) -> bool {
        self.panes
            .mounted(id)
            .and_then(|entry| entry.authentication.as_ref())
            .is_some_and(|auth| auth.prompt.read(cx).is_active())
    }
}
