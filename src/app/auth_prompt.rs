use super::{
    interaction::PromptGate,
    text_input::{InputEvent, TextInput},
    ui,
    window_frame::WindowFrame,
};
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, KeyDownEvent, Render, ScrollHandle,
    Subscription, Task, Window, div, prelude::*, px, rgb, rgba,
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
    last_input: usize,
    scroll: ScrollHandle,
    bindings: Option<(gpui::WindowId, Vec<Subscription>)>,
    finished: oneshot::Sender<()>,
}

impl Pending {
    fn focused_row(&self, window: &Window, cx: &App) -> Option<usize> {
        // The answer rows follow any server-provided name and instructions.
        let first = self
            .scroll
            .children_count()
            .checked_sub(self.inputs.len())?;
        let input = self.inputs.get(self.last_input)?;
        input
            .read(cx)
            .focus_handle()
            .is_focused(window)
            .then_some(first + self.last_input)
    }
}

pub type ChallengeSender = tokio::sync::mpsc::Sender<AuthenticationChallenge>;

pub struct AuthPrompt {
    gate: PromptGate,
    sender: ChallengeSender,
    pending: Option<Pending>,
    focus: FocusHandle,
    cancel_focus: FocusHandle,
    continue_focus: FocusHandle,
    _task: Task<()>,
}
impl EventEmitter<AuthenticationChanged> for AuthPrompt {}
impl AuthPrompt {
    pub fn new(gate: PromptGate, cx: &mut Context<Self>) -> Self {
        let (sender, mut receiver) = tokio::sync::mpsc::channel::<AuthenticationChallenge>(8);
        let task = cx.spawn(async move |this, cx| {
            while let Some(challenge) = receiver.recv().await {
                if challenge.reply.is_closed() || challenge.cancelled.is_cancelled() {
                    continue;
                }
                let cancelled = challenge.cancelled.clone();
                let (finished, response) = oneshot::channel();
                if this
                    .update(cx, |this, cx| {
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
                        this.pending = Some(Pending {
                            challenge,
                            inputs,
                            last_input: 0,
                            scroll,
                            bindings: None,
                            finished,
                        });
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
                        if this.pending.take().is_some() {
                            cx.emit(AuthenticationChanged);
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
        });
        Self {
            gate,
            sender,
            pending: None,
            focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle().tab_stop(true),
            continue_focus: cx.focus_handle().tab_stop(true),
            _task: task,
        }
    }
    pub fn sender(&self) -> ChallengeSender {
        self.sender.clone()
    }

    fn bind_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.pending.as_mut() else {
            return;
        };
        let host = window.window_handle().window_id();
        if pending
            .bindings
            .as_ref()
            .is_some_and(|(bound, _)| *bound == host)
        {
            return;
        }
        let subscriptions = pending
            .inputs
            .iter()
            .enumerate()
            .flat_map(|(index, input)| {
                let focus = input.read(cx).focus_handle();
                let focused = cx.on_focus(&focus, window, move |this, _, _| {
                    if let Some(pending) = &mut this.pending {
                        pending.last_input = index;
                    }
                });
                let edit = cx.subscribe_in(input, window, move |this, field, event, window, cx| {
                    if this.gate.is_blocked() {
                        return;
                    }
                    match event {
                        InputEvent::Submit => {
                            let Some(next) = this
                                .pending
                                .as_ref()
                                .and_then(|pending| pending.inputs.get(index + 1))
                            else {
                                return this.answer(window, cx);
                            };
                            if Self::validate_answer(field, window, cx) {
                                next.read(cx).focus_handle().focus(window, cx);
                            }
                        }
                        InputEvent::Rejected(error) => {
                            field.update(cx, |input, cx| input.show_rejection(error, cx));
                        }
                        _ => {}
                    }
                });
                [focused, edit]
            })
            .collect();
        pending.bindings = Some((host, subscriptions));
        self.focus(window, cx);
    }

    pub fn is_active(&self) -> bool {
        self.pending.is_some()
    }
    pub fn has_pending_input(&self, cx: &App) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|pending| crate::app::forms::has_pending_input(&pending.inputs, cx))
    }

    pub fn owns_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        if self.gate.is_blocked() {
            return;
        }
        if let Some(input) = self
            .pending
            .as_ref()
            .and_then(|p| p.inputs.get(p.last_input))
        {
            input.read(cx).focus_handle().focus(window, cx);
        } else {
            self.continue_focus.focus(window, cx);
        }
    }
    pub fn suspend(&mut self, cx: &mut Context<Self>) {
        if let Some(pending) = &mut self.pending {
            pending.last_input = 0;
            for input in &pending.inputs {
                input.update(cx, |input, cx| input.clear(cx));
            }
        }
    }
    fn validate_answer(field: &Entity<TextInput>, window: &mut Window, cx: &mut App) -> bool {
        if TextInput::focus_rejected(field, window, cx) {
            return false;
        }
        if field.read(cx).value().len() <= 4096 {
            return true;
        }
        field.update(cx, |input, cx| {
            input.set_validation_error(i18n_key::AUTH_CHALLENGE_RESPONSE_TOO_LONG.into(), cx);
            input.focus_handle().focus(window, cx);
        });
        false
    }
    fn answer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.gate.is_blocked() || self.has_pending_input(cx) {
            return;
        }
        let Some(challenge) = &self.pending else {
            return;
        };
        for field in &challenge.inputs {
            if !Self::validate_answer(field, window, cx) {
                return;
            }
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
        if !self.gate.is_blocked() {
            self.suspend(cx);
            self.pending = None;
            cx.emit(AuthenticationChanged);
            cx.notify();
        }
    }
}
impl Render for AuthPrompt {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.bind_inputs(window, cx);
        let Some(pending) = &self.pending else {
            return div().into_any_element();
        };
        if self.gate.is_blocked() {
            return div().into_any_element();
        }
        let challenge = &pending.challenge;
        let mut body = div()
            .when_some(pending.focused_row(window, cx), |body, row| {
                ui::keep_selection_visible(body, &pending.scroll, row, cx)
            })
            .id("authentication-fields")
            .capture_any_mouse_down(cx.listener(|this, event, window, cx| {
                if let Some(pending) = &this.pending {
                    TextInput::preserve_paste(&pending.inputs, event, window, cx);
                }
            }))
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
            body = body.child(ui::auth_field(label, input).flex_shrink_0());
        }
        let (title, identity) = challenge_heading(challenge);
        let card = ui::dialog_surface(ui::RenderPolicy::for_window(window, cx))
            .id("authentication-card")
            .w(px(ui::metrics::AUTH_DIALOG_WIDTH))
            .max_w_full()
            .max_h_full()
            .p_4()
            .gap_4()
            .child(ui::auth_heading(title, identity))
            .child(ui::scrollable(body, Some(pending.scroll.clone())))
            .child(
                ui::form_actions(&pending.inputs, window, cx)
                    // Keep the answers and focus, but drop presses held across a window switch.
                    .id(("auth-actions", usize::from(window.is_window_active())))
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
                        .on_click(ui::first_click(cx, |this, _, cx| this.cancel(cx))),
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
                        .on_click(ui::first_click(cx, Self::answer)),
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
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.has_pending_input(cx) {
                    return;
                }
                let (Some(key), Some(pending)) = (ui::popup::command_key(event), &this.pending)
                else {
                    return;
                };
                match key {
                    "escape" => this.cancel(cx),
                    "tab" => {
                        let first = pending.inputs.first().map_or_else(
                            || this.cancel_focus.clone(),
                            |field| field.read(cx).focus_handle(),
                        );
                        if event.keystroke.modifiers.shift {
                            if first.is_focused(window) {
                                this.continue_focus.focus(window, cx);
                            } else {
                                window.focus_prev(cx);
                            }
                        } else if this.continue_focus.is_focused(window) {
                            first.focus(window, cx);
                        } else {
                            window.focus_next(cx);
                        }
                    }
                    _ if ui::prompt::page_body(&pending.scroll, key) => cx.notify(),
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
    use gpui::MouseButton;
    use rustterm::session::AuthenticationPrompt;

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
        let (shell, cx) = app.add_window_view(|_, cx| {
            TestWindow(cx.new(|cx| AuthPrompt::new(PromptGate::default(), cx)))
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
        view.read_with(cx, |view, _| view.sender().try_send(factor).unwrap());
        cx.run_until_parked();
        cx.simulate_input("12");
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                let input = view.pending.as_ref().unwrap().inputs[0].clone();
                assert_eq!(input.read(cx).value(), "12");
                view.gate.set_locked(true);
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
    fn continue_waits_for_the_replacement_code_and_never_sends_a_rejected_edit(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = window(app);
        let (challenge, mut reply) = challenge(
            String::new(),
            vec![AuthenticationPrompt {
                label: "Code".into(),
                echo: false,
            }],
        );
        view.read_with(cx, |view, _| view.sender().try_send(challenge).unwrap());
        cx.run_until_parked();
        cx.simulate_input("previous");
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        let button = cx.debug_bounds("auth-continue").unwrap();
        cx.simulate_click(button.center(), Default::default());
        cx.run_until_parked();
        assert!(matches!(
            reply.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        cx.update(|_, cx| copy.publish("replacement".into(), cx));
        cx.run_until_parked();
        view.read_with(cx, |view, cx| {
            let field = &view.pending.as_ref().unwrap().inputs[0];
            assert_eq!(field.read(cx).value(), "replacement");
        });
        crate::app::text_input::paste_oversized_text(cx);
        cx.simulate_keystrokes("enter");
        assert!(matches!(
            reply.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("current");
        cx.simulate_keystrokes("enter");
        assert_eq!(reply.try_recv().unwrap()[0].expose(), "current");
    }

    fn request_account_and_code(
        view: &Entity<AuthPrompt>,
        cx: &mut gpui::VisualTestContext,
    ) -> oneshot::Receiver<Vec<Secret>> {
        let (challenge, reply) = challenge(
            String::new(),
            vec![
                AuthenticationPrompt {
                    label: "Account".into(),
                    echo: true,
                },
                AuthenticationPrompt {
                    label: "Code".into(),
                    echo: false,
                },
            ],
        );
        view.read_with(cx, |view, _| view.sender().try_send(challenge).unwrap());
        cx.run_until_parked();
        reply
    }

    #[gpui::test]
    fn shrinking_the_dialog_keeps_the_active_code_visible(app: &mut gpui::TestAppContext) {
        let (view, cx) = window(app);
        let mut reply = request_account_and_code(&view, cx);
        cx.simulate_keystrokes("d e v enter 1");
        let scroll = view.read_with(cx, |view, _| view.pending.as_ref().unwrap().scroll.clone());
        let code = || scroll.bounds_for_item(2).unwrap() + scroll.offset();
        assert!(ui::fully_visible(code(), scroll.bounds()));
        cx.simulate_resize(gpui::size(px(380.), px(300.)));
        cx.run_until_parked();
        assert!(
            ui::fully_visible(code(), scroll.bounds()),
            "the active code field was clipped after resizing"
        );
        cx.simulate_keystrokes("2 3 enter");
        let answers = reply.try_recv().unwrap();
        assert_eq!(answers[0].expose(), "dev");
        assert_eq!(answers[1].expose(), "123");
    }

    #[gpui::test]
    fn pressing_continue_interrupts_a_held_cancel(app: &mut gpui::TestAppContext) {
        let (view, cx) = window(app);
        let mut reply = request_account_and_code(&view, cx);
        cx.simulate_keystrokes("d e v enter 1 2 3 tab");
        cx.update(|window, cx| assert!(view.read(cx).cancel_focus.is_focused(window)));
        crate::app::interrupt_space_with_click(cx, "auth-continue");
        let answers = reply
            .try_recv()
            .expect("Continue should submit the answers");
        assert_eq!(answers[0].expose(), "dev");
        assert_eq!(answers[1].expose(), "123");
    }

    #[gpui::test]
    fn clicking_the_code_label_keeps_the_code_out_of_the_account(app: &mut gpui::TestAppContext) {
        let (view, cx) = window(app);
        let mut reply = request_account_and_code(&view, cx);
        cx.simulate_input("dev");
        let scroll = view.read_with(cx, |view, _| view.pending.as_ref().unwrap().scroll.clone());
        let code = scroll.bounds_for_item(2).unwrap() + scroll.offset();
        cx.simulate_click(
            gpui::point(code.left() + px(8.), code.top() + px(8.)),
            Default::default(),
        );
        cx.simulate_keystrokes("1 2 3");
        let button = cx.debug_bounds("auth-continue").unwrap();
        cx.simulate_click(button.center(), Default::default());
        let answers = reply.try_recv().unwrap();
        assert_eq!(answers[0].expose(), "dev");
        assert_eq!(answers[1].expose(), "123");
    }

    #[gpui::test]
    fn enter_keeps_an_oversized_answer_focused_until_corrected(app: &mut gpui::TestAppContext) {
        let (view, cx) = window(app);
        let mut reply = request_account_and_code(&view, cx);
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-v");
        let account = "界".repeat(1365) + "a";
        cx.update(|_, cx| copy.publish(format!("{account}b"), cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.update(|window, cx| {
            let account = &view.read(cx).pending.as_ref().unwrap().inputs[0];
            assert_eq!(account.read(cx).value().len(), 4097);
            assert!(account.read(cx).focus_handle().is_focused(window));
        });
        cx.simulate_keystrokes("backspace enter 1 2 3 enter");
        let answers = reply.try_recv().unwrap();
        assert_eq!(answers[0].expose(), account);
        assert_eq!(answers[1].expose(), "123");
    }

    #[gpui::test]
    fn cancelling_a_paste_does_not_dismiss_authentication_on_escape_repeat(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = window(app);
        let (challenge, mut reply) = challenge(
            String::new(),
            vec![AuthenticationPrompt {
                label: "Account".into(),
                echo: true,
            }],
        );
        view.read_with(cx, |view, _| view.sender().try_send(challenge).unwrap());
        cx.run_until_parked();
        cx.simulate_input("dev");
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        assert!(view.read_with(cx, |view, cx| view.has_pending_input(cx)));
        let escape = gpui::Keystroke::parse("escape").unwrap();
        for is_held in [false, true] {
            cx.simulate_event(gpui::KeyDownEvent {
                keystroke: escape.clone(),
                is_held,
                prefer_character_input: false,
            });
            cx.run_until_parked();
            assert!(
                view.read_with(cx, |view, _| view.is_active()),
                "holding Escape dismissed the entire dialog"
            );
        }
        cx.simulate_event(gpui::KeyUpEvent { keystroke: escape });
        cx.update(|_, cx| copy.publish("late paste".into(), cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        assert_eq!(reply.try_recv().unwrap()[0].expose(), "dev");
    }

    #[gpui::test]
    fn a_double_click_does_not_continue_past_a_new_notice(app: &mut gpui::TestAppContext) {
        let (view, cx) = window(app);
        let (first, mut first_reply) = challenge("First notice".into(), vec![]);
        let (second, mut second_reply) = challenge("Second notice".into(), vec![]);
        let sender = view.read_with(cx, |view, _| view.sender());
        sender.try_send(first).unwrap();
        sender.try_send(second).unwrap();
        cx.run_until_parked();
        let point = cx.debug_bounds("auth-continue").unwrap().center();
        cx.simulate_click(point, Default::default());
        cx.run_until_parked();
        assert!(first_reply.try_recv().unwrap().is_empty());
        assert!(cx.debug_bounds("auth-continue").unwrap().contains(&point));
        crate::app::second_click(cx, point);
        assert!(matches!(
            second_reply.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        cx.simulate_click(point, Default::default());
        assert!(second_reply.try_recv().unwrap().is_empty());
    }

    #[gpui::test]
    fn a_press_on_an_expired_round_cannot_acknowledge_its_replacement(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = window(app);
        let (first, mut first_reply) = challenge("Expired notice".into(), vec![]);
        let (second, mut reply) = challenge("Second notice".into(), vec![]);
        let cancelled = first.cancelled.clone();
        let sender = view.read_with(cx, |view, _| view.sender());
        sender.try_send(first).unwrap();
        sender.try_send(second).unwrap();
        cx.run_until_parked();
        let point = cx.debug_bounds("auth-continue").unwrap().center();
        cx.simulate_mouse_down(point, MouseButton::Left, Default::default());
        cancelled.cancel();
        cx.run_until_parked();
        assert!(matches!(
            first_reply.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
        assert!(cx.debug_bounds("auth-continue").unwrap().contains(&point));
        cx.simulate_mouse_up(point, MouseButton::Left, Default::default());
        assert!(matches!(
            reply.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        cx.simulate_click(point, Default::default());
        assert!(reply.try_recv().unwrap().is_empty());
    }

    #[gpui::test]
    fn returning_to_a_challenge_requires_a_new_press(app: &mut gpui::TestAppContext) {
        let (view, cx) = window(app);
        let (notice, mut reply) = challenge("Read this notice.".into(), vec![]);
        view.read_with(cx, |view, _| view.sender().try_send(notice).unwrap());
        cx.run_until_parked();
        let release = || gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        };
        let switch_windows = |cx: &mut gpui::VisualTestContext| {
            cx.deactivate_window();
            cx.update(|window, _| window.activate_window());
            cx.run_until_parked();
        };
        let point = cx.debug_bounds("auth-continue").unwrap().center();
        cx.simulate_mouse_down(point, MouseButton::Left, Default::default());
        switch_windows(cx);
        cx.simulate_mouse_up(point, MouseButton::Left, Default::default());
        assert!(matches!(
            reply.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        cx.simulate_keystrokes("enter");
        switch_windows(cx);
        cx.simulate_event(release());
        assert!(matches!(
            reply.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        cx.simulate_keystrokes("enter");
        cx.simulate_event(release());
        assert!(reply.try_recv().unwrap().is_empty());
    }

    #[gpui::test]
    fn holding_enter_after_a_code_does_not_skip_the_next_notice(app: &mut gpui::TestAppContext) {
        let (view, cx) = window(app);
        let (code, mut first) = challenge(
            String::new(),
            vec![AuthenticationPrompt {
                label: "Code".into(),
                echo: false,
            }],
        );
        let (notice, mut second) = challenge("Read this notice.".into(), vec![]);
        let sender = view.read_with(cx, |view, _| view.sender());
        sender.try_send(code).unwrap();
        cx.run_until_parked();
        cx.simulate_keystrokes("1 2 3 enter");
        assert_eq!(first.try_recv().unwrap()[0].expose(), "123");
        sender.try_send(notice).unwrap();
        cx.run_until_parked();

        let release = || gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        };
        crate::app::repeat_key(cx, "enter");
        cx.simulate_event(release());
        assert!(
            matches!(second.try_recv(), Err(oneshot::error::TryRecvError::Empty)),
            "held Enter acknowledged a new notice"
        );

        cx.simulate_keystrokes("enter");
        crate::app::repeat_key(cx, "enter");
        cx.simulate_event(release());
        assert!(second.try_recv().unwrap().is_empty());
    }

    #[gpui::test]
    fn informational_round_can_be_read_by_keyboard_before_continuing(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = window(app);
        cx.simulate_resize(gpui::size(px(320.), px(260.)));
        let (challenge, mut reply) = challenge("Service notice.\n".repeat(50), vec![]);
        view.read_with(cx, |view, _| view.sender().try_send(challenge).unwrap());
        cx.run_until_parked();
        let scroll = view.read_with(cx, |view, _| view.pending.as_ref().unwrap().scroll.clone());
        assert!(scroll.max_offset().y > scroll.bounds().size.height);
        cx.simulate_keystrokes("pagedown");
        cx.run_until_parked();
        assert!(
            scroll.offset().y < px(0.),
            "Page Down left the notice at the top"
        );
        cx.simulate_keystrokes("pageup");
        cx.run_until_parked();
        assert_eq!(scroll.offset().y, px(0.));
        assert!(matches!(
            reply.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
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
    fn clicking_outside_the_field_keeps_a_pending_code_replacement(app: &mut gpui::TestAppContext) {
        let (view, cx) = window(app);
        let mut reply = request_account_and_code(&view, cx);
        cx.simulate_keystrokes("d e v enter 1 2 3");
        let scroll = view.read_with(cx, |view, _| view.pending.as_ref().unwrap().scroll.clone());
        let field = scroll.bounds_for_item(1).unwrap();
        let account = gpui::point(field.center().x, field.bottom() - px(12.)) + scroll.offset();
        let button = cx.debug_bounds("auth-continue").unwrap();
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        for (position, mouse) in [
            (account, MouseButton::Left),
            (gpui::point(px(8.), px(8.)), MouseButton::Right),
            (button.center(), MouseButton::Right),
            (account, MouseButton::Middle),
        ] {
            cx.simulate_mouse_down(position, mouse, Default::default());
            cx.simulate_mouse_up(position, mouse, Default::default());
            assert!(
                view.read_with(cx, |view, cx| view.has_pending_input(cx)),
                "{mouse:?}"
            );
        }
        cx.update(|_, cx| copy.publish("456".into(), cx));
        cx.run_until_parked();
        cx.simulate_click(account, Default::default());
        cx.update(|window, cx| {
            let account = &view.read(cx).pending.as_ref().unwrap().inputs[0];
            assert!(account.read(cx).focus_handle().is_focused(window));
        });
        cx.simulate_click(button.center(), Default::default());
        let answers = reply.try_recv().unwrap();
        assert_eq!(answers[0].expose(), "dev");
        assert_eq!(answers[1].expose(), "456");
    }

    #[gpui::test]
    fn enter_reveals_a_rejected_code_after_reading_instructions(app: &mut gpui::TestAppContext) {
        let (view, cx) = window(app);
        cx.simulate_resize(gpui::size(px(380.), px(360.)));
        let (challenge, mut reply) = challenge(
            "Server instructions.\n".repeat(32),
            vec![AuthenticationPrompt {
                label: "Code".into(),
                echo: false,
            }],
        );
        view.read_with(cx, |view, _| view.sender().try_send(challenge).unwrap());
        cx.run_until_parked();
        cx.simulate_input("old");
        crate::app::text_input::paste_oversized_text(cx);
        let scroll = view.read_with(cx, |v, _| v.pending.as_ref().unwrap().scroll.clone());
        let error =
            |cx: &mut gpui::VisualTestContext| cx.debug_bounds("input-validation-error").unwrap();
        cx.simulate_keystrokes("pageup pageup");
        cx.run_until_parked();
        assert!(error(cx).top() >= scroll.bounds().bottom());
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(
            ui::fully_visible(error(cx), scroll.bounds()),
            "Enter left the rejection out of view"
        );
        cx.simulate_keystrokes("ctrl-a 1 2 3 enter");
        assert_eq!(reply.try_recv().unwrap()[0].expose(), "123");
    }

    #[gpui::test]
    fn typing_after_reading_instructions_reveals_the_active_answer(app: &mut gpui::TestAppContext) {
        let (view, cx) = window(app);
        cx.simulate_resize(gpui::size(px(380.), px(360.)));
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
        view.read_with(cx, |view, _| view.sender().try_send(challenge).unwrap());
        cx.run_until_parked();
        cx.simulate_keystrokes("d e v enter pageup pageup");
        cx.run_until_parked();
        let scroll = view.read_with(cx, |v, _| v.pending.as_ref().unwrap().scroll.clone());
        let code = || scroll.bounds_for_item(3).unwrap() + scroll.offset();
        assert!(code().top() >= scroll.bounds().bottom());
        cx.simulate_keystrokes("1 2 3");
        cx.run_until_parked();
        assert!(
            ui::fully_visible(code(), scroll.bounds()),
            "the code was typed into a field scrolled out of view"
        );
        cx.simulate_keystrokes("enter");
        let answers = reply.try_recv().unwrap();
        assert_eq!(answers[0].expose(), "dev");
        assert_eq!(answers[1].expose(), "123");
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
        view.read_with(cx, |view, _| view.sender().try_send(challenge).unwrap());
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
        cx.simulate_keystrokes("tab d enter");
        // Suspending clears the answers, so the next visit starts at the first field.
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.suspend(cx);
                view.focus(window, cx);
            });
        });
        cx.simulate_keystrokes("d e v enter");
        cx.simulate_keystrokes("1 2 3 enter");
        let answers = reply.try_recv().unwrap();
        assert_eq!(
            answers.iter().map(Secret::expose).collect::<Vec<_>>(),
            ["dev", "123"]
        );
    }
}
