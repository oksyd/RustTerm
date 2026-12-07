use super::{
    interaction::WindowState,
    text_input::{InputEvent, TextInput},
    ui,
    window_frame::WindowFrame,
};
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, KeyDownEvent, MouseButton, Render,
    ScrollHandle, Subscription, Task, Window, div, prelude::*, px, rgb, rgba,
};
use rustterm::i18n::messages as i18n_key;
use rustterm::{
    config::Secret,
    i18n::tr,
    session::{AuthenticationChallenge, AuthenticationService},
};
use tokio::sync::oneshot;

fn challenge_heading(challenge: &AuthenticationChallenge) -> (&'static str, String) {
    match challenge.service {
        AuthenticationService::Ssh => (
            tr(i18n_key::CONNECTIONS_SSH_AUTHENTICATION),
            format!("{}@{}", challenge.username, challenge.host),
        ),
        AuthenticationService::Pve => (
            tr(i18n_key::PVE_AUTH_CHALLENGE_TITLE),
            format!("{} · {}", challenge.username, challenge.host),
        ),
    }
}

pub struct AuthenticationChanged;
struct Pending {
    challenge: AuthenticationChallenge,
    inputs: Vec<Entity<TextInput>>,
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
    finished: oneshot::Sender<()>,
}
pub struct AuthPrompt {
    state: WindowState,
    pending: Option<Pending>,
    error: Option<&'static str>,
    focus: FocusHandle,
    cancel_focus: FocusHandle,
    continue_focus: FocusHandle,
    _task: Task<()>,
}
impl EventEmitter<AuthenticationChanged> for AuthPrompt {}
impl AuthPrompt {
    pub fn new(state: WindowState, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut receiver = state
            .take_authentication_receiver()
            .expect("one authentication view per window");
        let task = cx.spawn_in(window, async move |this, cx| {
            while let Some(challenge) = receiver.recv().await {
                if challenge.reply.is_closed() || challenge.cancelled.is_cancelled() {
                    continue;
                }
                let cancelled = challenge.cancelled.clone();
                let (finished, response) = oneshot::channel();
                if this
                    .update_in(cx, |this, window, cx| {
                        let scroll = ScrollHandle::new();
                        let inputs: Vec<_> = challenge
                            .prompts
                            .iter()
                            .map(|prompt| {
                                cx.new(|cx| {
                                    let mut input = TextInput::new("", !prompt.echo, cx);
                                    input.set_scroll_container(scroll.clone());
                                    input
                                })
                            })
                            .collect();
                        let subscriptions = inputs
                            .iter()
                            .enumerate()
                            .map(|(index, input)| {
                                cx.subscribe_in(input, window, move |this, _, event, window, cx| {
                                    if this.state.is_locked() {
                                        return;
                                    }
                                    match event {
                                        InputEvent::Submit => {
                                            if let Some(next) = this
                                                .pending
                                                .as_ref()
                                                .and_then(|pending| pending.inputs.get(index + 1))
                                            {
                                                next.read(cx).focus(window);
                                            } else {
                                                this.answer(window, cx);
                                            }
                                        }
                                        InputEvent::Rejected(error) => {
                                            this.error = Some(*error);
                                            cx.notify();
                                        }
                                        InputEvent::Changed => {
                                            this.error = None;
                                            cx.notify();
                                        }
                                    }
                                })
                            })
                            .collect();
                        this.error = None;
                        this.pending = Some(Pending {
                            challenge,
                            inputs,
                            scroll,
                            _subscriptions: subscriptions,
                            finished,
                        });
                        if !this.state.is_locked() {
                            this.focus(window, cx);
                        }
                        cx.emit(AuthenticationChanged);
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
                tokio::select! { _=cancelled.cancelled()=>{}, _=response=>{} }
                if this
                    .update(cx, |this, cx| {
                        this.pending = None;
                        cx.emit(AuthenticationChanged);
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
        });
        Self {
            state,
            pending: None,
            error: None,
            focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle().tab_stop(true),
            continue_focus: cx.focus_handle().tab_stop(true),
            _task: task,
        }
    }
    pub fn is_active(&self) -> bool {
        self.pending.is_some()
    }
    pub fn owns_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }
    pub fn focus(&self, window: &mut Window, cx: &App) {
        if self.state.is_locked() {
            return;
        }
        if let Some(input) = self.pending.as_ref().and_then(|p| p.inputs.first()) {
            input.read(cx).focus(window);
        } else {
            self.continue_focus.focus(window);
        }
    }
    pub fn suspend(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        if let Some(pending) = &self.pending {
            for input in &pending.inputs {
                input.update(cx, |input, cx| input.clear(cx));
            }
        }
    }
    fn answer(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.state.is_locked()
            || self
                .pending
                .as_ref()
                .is_none_or(|p| p.inputs.iter().any(|i| i.read(cx).is_composing()))
        {
            return;
        }
        if self.pending.as_ref().is_some_and(|p| {
            p.inputs
                .iter()
                .any(|input| input.read(cx).value().len() > 4096)
        }) {
            self.error = Some(i18n_key::AUTH_CHALLENGE_RESPONSE_TOO_LONG);
            cx.notify();
            return;
        }
        let Some(pending) = self.pending.take() else {
            return;
        };
        let answers = pending
            .inputs
            .iter()
            .map(|input| {
                let answer = Secret::new(input.read(cx).value().into());
                input.update(cx, |input, cx| input.clear(cx));
                answer
            })
            .collect();
        let _ = pending.challenge.reply.send(answers);
        let _ = pending.finished.send(());
        cx.emit(AuthenticationChanged);
        cx.notify();
    }
    fn cancel(&mut self, cx: &mut Context<Self>) {
        if !self.state.is_locked() {
            self.suspend(cx);
            self.pending = None;
            cx.emit(AuthenticationChanged);
            cx.notify();
        }
    }
}
impl Render for AuthPrompt {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(pending) = &self.pending else {
            return div().into_any_element();
        };
        if self.state.is_locked() {
            return div().into_any_element();
        }
        if !self.owns_focus(window, cx) {
            self.focus(window, cx);
        }
        let challenge = &pending.challenge;
        let mut body = div()
            .id("authentication-fields")
            .min_w_0()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .map(ui::preserve_scroll_axes)
            .flex()
            .flex_col()
            .gap_3()
            .when(!challenge.name.is_empty(), |body| {
                body.child(
                    div()
                        .w_full()
                        .flex_shrink_0()
                        .whitespace_normal()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(challenge.name.clone()),
                )
            })
            .when(!challenge.instructions.is_empty(), |body| {
                body.child(
                    div()
                        .w_full()
                        .flex_shrink_0()
                        .whitespace_normal()
                        .text_color(rgb(ui::colors().muted))
                        .child(challenge.instructions.clone()),
                )
            });
        for (prompt, input) in challenge.prompts.iter().zip(&pending.inputs) {
            let label = if prompt.label.trim().is_empty() {
                tr(i18n_key::AUTH_CHALLENGE_RESPONSE).to_owned()
            } else {
                prompt.label.clone()
            };
            body = body.child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().whitespace_normal().child(label))
                    .child(input.clone()),
            );
        }
        let (title, identity) = challenge_heading(challenge);
        let card = ui::dialog_surface()
            .id("authentication-card")
            .w(px(ui::metrics::AUTH_DIALOG_WIDTH))
            .max_w_full()
            .max_h_full()
            .p_4()
            .gap_4()
            .child(ui::auth_heading(title, identity))
            .child(ui::scrollable(body, Some(pending.scroll.clone())))
            .when_some(self.error, |card, error| {
                card.child(ui::feedback(tr(error), true))
            })
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::text_button(
                            "cancel-authentication",
                            i18n_key::COMMON_CANCEL,
                            ui::ButtonStyle::Neutral,
                        )
                        .track_focus(&self.cancel_focus)
                        .tab_index(0)
                        .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                    )
                    .child(
                        ui::text_button(
                            "submit-authentication",
                            i18n_key::COMMON_CONTINUE,
                            ui::ButtonStyle::Primary,
                        )
                        .debug_selector(|| "auth-continue".into())
                        .track_focus(&self.continue_focus)
                        .tab_index(0)
                        .on_click(cx.listener(|this, _, window, cx| this.answer(window, cx))),
                    ),
            );
        div()
            .track_focus(&self.focus)
            .tab_group()
            .tab_stop(false)
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .bg(rgba(0x000000aa))
            .map(|backdrop| WindowFrame::new(window).rounded(backdrop))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let composing = this
                    .pending
                    .as_ref()
                    .is_some_and(|p| p.inputs.iter().any(|i| i.read(cx).is_composing()));
                if composing {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "escape" => this.cancel(cx),
                    "tab" => {
                        let first = this
                            .pending
                            .as_ref()
                            .and_then(|pending| pending.inputs.first())
                            .map_or_else(
                                || this.cancel_focus.clone(),
                                |field| field.read(cx).focus_handle(),
                            );
                        if event.keystroke.modifiers.shift {
                            if first.is_focused(window) {
                                this.continue_focus.focus(window);
                            } else {
                                window.focus_prev();
                            }
                        } else if this.continue_focus.is_focused(window) {
                            first.focus(window);
                        } else {
                            window.focus_next();
                        }
                    }
                    _ => return,
                }
                window.prevent_default();
                cx.stop_propagation();
            }))
            .child(card)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustterm::{config::AppPaths, session::AuthenticationPrompt};

    fn challenge(
        instructions: String,
        prompts: Vec<AuthenticationPrompt>,
    ) -> (AuthenticationChallenge, oneshot::Receiver<Vec<Secret>>) {
        let (reply, response) = oneshot::channel();
        (
            AuthenticationChallenge {
                service: AuthenticationService::Ssh,
                host: "server.example".into(),
                username: "dev".into(),
                name: "Sign in".into(),
                instructions,
                prompts,
                cancelled: Default::default(),
                reply,
            },
            response,
        )
    }

    struct TestWindow(Entity<AuthPrompt>);

    impl Render for TestWindow {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .relative()
                .child(div().id("behind-challenge").tab_index(0).child("Workspace"))
                .child(self.0.clone())
        }
    }

    fn window(
        app: &mut gpui::TestAppContext,
    ) -> (Entity<AuthPrompt>, &mut gpui::VisualTestContext) {
        let directory = tempfile::tempdir().unwrap();
        let paths = AppPaths::discover(Some(directory.path().into())).unwrap();
        let (shell, cx) = app.add_window_view(|window, cx| {
            TestWindow(cx.new(|cx| AuthPrompt::new(WindowState::new(window, &paths), window, cx)))
        });
        cx.update(|window, _| window.activate_window());
        (shell.read_with(cx, |shell, _| shell.0.clone()), cx)
    }

    #[gpui::test]
    fn pve_factor_identifies_the_account_and_discards_a_cancelled_challenge(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = window(app);
        let (mut factor, mut reply) = challenge(
            String::new(),
            vec![AuthenticationPrompt {
                label: "One-time code".into(),
                echo: false,
            }],
        );
        factor.service = AuthenticationService::Pve;
        factor.username = "operator@pve".into();
        assert_eq!(
            challenge_heading(&factor).1,
            "operator@pve · server.example"
        );
        let cancelled = factor.cancelled.clone();
        view.read_with(cx, |view, _| {
            view.state.authentication.try_send(factor).unwrap()
        });
        cx.run_until_parked();
        cx.simulate_input("12");
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                let input = view.pending.as_ref().unwrap().inputs[0].clone();
                assert_eq!(input.read(cx).value(), "12");
                view.state.set_locked(true);
                view.suspend(cx);
                assert!(input.read(cx).value().is_empty());
                view.answer(window, cx);
                assert!(matches!(
                    reply.try_recv(),
                    Err(oneshot::error::TryRecvError::Empty)
                ));
            })
        });
        cancelled.cancel();
        cx.run_until_parked();
        assert!(!view.read_with(cx, |view, _| view.is_active()));
        assert!(matches!(
            reply.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
    }

    #[gpui::test]
    fn informational_round_continues_with_enter_and_no_answers(app: &mut gpui::TestAppContext) {
        let (view, cx) = window(app);
        let (challenge, mut reply) = challenge("Read the notice before continuing.".into(), vec![]);
        view.read_with(cx, |view, _| {
            view.state.authentication.try_send(challenge).unwrap()
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(
                view.read(cx).continue_focus.is_focused(window),
                "continue must have focus for an informational round"
            )
        });
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        assert!(
            reply
                .try_recv()
                .expect("continue without an input field")
                .is_empty()
        );
    }

    #[gpui::test]
    fn long_challenge_keeps_continue_visible_and_preserves_ordered_answers(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = window(app);
        cx.simulate_resize(gpui::size(px(320.), px(240.)));
        let (challenge, mut reply) = challenge(
            "Server-provided instructions.\n".repeat(32),
            vec![
                AuthenticationPrompt {
                    label: "Account".into(),
                    echo: true,
                },
                AuthenticationPrompt {
                    label: "One-time code".into(),
                    echo: false,
                },
            ],
        );
        view.read_with(cx, |view, _| {
            view.state.authentication.try_send(challenge).unwrap()
        });
        cx.run_until_parked();
        let button = cx.debug_bounds("auth-continue").expect("visible action");
        assert!(
            button.left() >= px(0.)
                && button.right() <= px(320.)
                && button.top() >= px(0.)
                && button.bottom() <= px(240.),
            "{button:?} in {:?}",
            cx.update(|window, _| window.viewport_size())
        );
        cx.simulate_keystrokes("shift-tab");
        cx.update(|window, cx| {
            assert!(
                view.read(cx).continue_focus.is_focused(window),
                "backwards navigation wraps to the last action inside the challenge"
            )
        });
        cx.simulate_keystrokes("tab d e v enter");
        cx.simulate_keystrokes("1 2 3 enter");
        let answers = reply.try_recv().unwrap();
        assert_eq!(
            answers.iter().map(Secret::expose).collect::<Vec<_>>(),
            ["dev", "123"]
        );
    }
}
