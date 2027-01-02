//! In-pane progress and recovery for terminals and service connections.
use super::{Note, Pane, PaneEvent, ReviewedAttempt, Workspace};
use crate::app::{connection_progress::FlowOptions, pane::RetryProgress, ui};
use gpui::{
    AnyElement, App, Context, Div, MouseButton, Window, div, prelude::*, px, relative, rgb,
};
use rustterm::i18n::messages as key;

#[derive(Clone, Copy)]
enum Action {
    Retry,
    Review,
    Stop,
    Dismiss,
}

struct Failure {
    error: Option<String>,
    progress: Option<RetryProgress>,
    actions: Div,
}

impl Workspace {
    // History, host verification and plain-shell recovery have their own controls.
    fn can_show_connection_card(&self, id: usize, cx: &App) -> bool {
        if self.awaiting_verification(id, cx) {
            return false;
        }
        match self.panes.get(&id) {
            Some(Pane::Terminal(view)) => {
                let terminal = view.read(cx);
                terminal.following_connection() && terminal.refused_shell_run().is_none()
            }
            Some(Pane::Redis(_) | Pane::Database(_) | Pane::Elasticsearch(_) | Pane::Pve(_)) => {
                true
            }
            _ => false,
        }
    }

    pub(in crate::app::workspace) fn pending_connection_card(
        &self,
        id: usize,
        window: &Window,
        cx: &App,
    ) -> Option<Div> {
        let note = self.pending_connection_note(id, cx)?;
        if !self.can_show_connection_card(id, cx) || self.host_state(window).prompts.is_busy() {
            return None;
        }
        Some(card(note, None))
    }

    fn card_target(&self, id: usize, cx: &App) -> Option<ReviewedAttempt> {
        let attempt = self.panes.mounted(id)?.ui.attempt.as_ref()?;
        if attempt.card_dismissed || attempt.current().is_none() {
            return None;
        }
        let target = self.failed_attempt(id, cx)?;
        if self.grouped_gateway(id, cx)
            || !self.target_unchanged(id)
            || !self.can_show_connection_card(id, cx)
        {
            return None;
        }
        Some(target)
    }

    pub(in crate::app::workspace) fn failed_connection_card(
        &self,
        id: usize,
        progress: Option<RetryProgress>,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if progress.is_some_and(RetryProgress::in_flight) {
            return None;
        }
        let target = self.card_target(id, cx)?;
        let note = self.connection_note(id, cx)?;
        let error = match self.panes.get(&id)? {
            Pane::Terminal(view) => view.read(cx).connection_error(),
            Pane::Redis(view) => view.read(cx).connection_error(),
            Pane::Database(view) => view.read(cx).connection_error(),
            Pane::Elasticsearch(view) => view.read(cx).connection_error(),
            Pane::Pve(view) => view.read(cx).connection_error(),
            Pane::Pending(_) | Pane::Rdp(_) | Pane::PveConsole(_) => return None,
        };
        let actions = recovery_actions(
            target,
            note.can_review,
            progress.is_some_and(RetryProgress::can_stop),
            cx,
        );
        Some(
            card(
                note,
                Some(Failure {
                    error,
                    progress,
                    actions,
                }),
            )
            .into_any_element(),
        )
    }

    fn card_action(
        &mut self,
        target: ReviewedAttempt,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = target.pane;
        if window.window_handle().window_id() != target.origin
            || self.card_target(id, cx) != Some(target)
            || self.recovery.retry_in_flight(id)
            || self.retry_window_busy(id, window, cx)
        {
            return;
        }
        match action {
            Action::Review => self.review_connection(id, window, cx),
            Action::Stop => self.stop_pane_retry(id, cx),
            Action::Retry => {
                if let Some(Pane::Terminal(view)) = self.panes.get(&id) {
                    view.update(cx, |view, cx| view.reconnect_ended(None, window, cx));
                } else {
                    self.pane_event(&PaneEvent::Reconnect(id), window, cx);
                }
            }
            Action::Dismiss => {
                if let Some(attempt) = self
                    .panes
                    .mounted_mut(id)
                    .and_then(|pane| pane.ui.attempt.as_mut())
                {
                    attempt.card_dismissed = true;
                    self.dismiss_pane_retry(id, cx);
                    cx.notify();
                }
            }
        }
    }
}

fn recovery_actions(
    target: ReviewedAttempt,
    review: bool,
    scheduled: bool,
    cx: &Context<Workspace>,
) -> Div {
    let button = |name: &'static str, label, style, action| {
        ui::text_button((name, target.pane), label, style)
            .debug_selector(move || name.into())
            .tab_index(0)
            .on_click(ui::first_click(cx, move |ws, window, cx| {
                ws.card_action(target, action, window, cx);
            }))
    };
    div()
        .flex()
        .flex_shrink_0()
        .flex_wrap()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .child(if scheduled {
            button(
                "retry-now",
                key::WORKSPACE_RETRY_NOW,
                ui::ButtonStyle::Primary,
                Action::Retry,
            )
        } else {
            button(
                "connection-flow-retry",
                key::COMMON_RECONNECT,
                ui::ButtonStyle::Primary,
                Action::Retry,
            )
        })
        .when(scheduled, |row| {
            row.child(
                ui::icon_button(
                    ("retry-stop", target.pane),
                    ui::Icon::Stop,
                    key::WORKSPACE_RETRY_STOP,
                )
                .debug_selector(|| "retry-stop".into())
                .tab_index(0)
                .on_click(ui::first_click(cx, move |ws, window, cx| {
                    ws.card_action(target, Action::Stop, window, cx)
                })),
            )
        })
        .when(review, |row| {
            row.child(button(
                "connection-flow-review",
                key::CONNECTIONS_REVIEW_SETTINGS,
                ui::ButtonStyle::Neutral,
                Action::Review,
            ))
        })
        .child(
            ui::icon_button(
                ("connection-flow-dismiss", target.pane),
                ui::Icon::Close,
                key::TERMINAL_DISMISS_NOTIFICATION,
            )
            .debug_selector(|| "connection-flow-dismiss".into())
            .tab_index(0)
            .on_click(ui::first_click(cx, move |ws, window, cx| {
                ws.card_action(target, Action::Dismiss, window, cx)
            })),
        )
}

fn error_row(note: &Note, error: String, short: bool) -> Div {
    let detail = format!("{}\n{error}", note.detail());
    let row = if short {
        let message = div()
            .id("connection-flow-message")
            .min_w_0()
            .truncate()
            .child(error.clone())
            .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(error.clone())).into());
        ui::copyable_error_row(message, detail).items_center()
    } else {
        ui::copyable_error_with_detail(error, detail)
    };
    row.debug_selector(|| "connection-flow-error".into())
        .max_w(relative(1.))
        .text_size(px(12.))
        .text_color(rgb(ui::colors().text))
}

fn card(note: Note, failure: Option<Failure>) -> Div {
    div()
        .absolute()
        .inset_0()
        .overflow_hidden()
        .child(gpui::container_query(move |size, window, cx| {
            let compact = size.height < px(230.) || size.width < px(410.);
            let short = size.height < px(205.);
            let (gap, padding) = if short {
                (3., 4.)
            } else if compact {
                (6., 8.)
            } else {
                (12., 16.)
            };
            let options = FlowOptions {
                compact,
                ..Default::default()
            };
            let colors = ui::colors();
            let flow = note.flow(options, window, cx);
            let body = div()
                .w(px(492.))
                .max_w(relative(0.96))
                .max_h(relative(0.96))
                .min_w_0()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(gap))
                .p(px(padding))
                .when(short, |body| body.line_height(px(14.)))
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(colors.border))
                .bg(rgb(colors.raised));
            let body = if let Some(failure) = failure {
                let details = div()
                    .id("connection-flow-details")
                    .w_full()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(if short { 1. } else { 4. }))
                    .overflow_y_scroll()
                    .child(flow)
                    .when_some(failure.error, |body, error| {
                        body.child(error_row(&note, error, short))
                    });
                body.id(note.attempt)
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(ui::scrollable(details, None))
                    .when_some(failure.progress, |body, progress| {
                        body.child(
                            div()
                                .debug_selector(|| "connection-flow-progress".into())
                                .flex_shrink_0()
                                .text_size(px(12.))
                                .text_color(rgb(colors.muted))
                                .child(progress.label()),
                        )
                    })
                    .child(failure.actions)
                    .into_any_element()
            } else {
                body.child(flow).into_any_element()
            };
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(body)
        }))
}
