//! A real layout leaf before a connection is launched. It can be selected, moved
//! and closed without owning a transport or a password input.
use super::PaneEvent;
use crate::app::ui;
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, KeyDownEvent, MouseButton, Task, Window, div,
    prelude::*, px, rgb,
};
use rustterm::config::PanePosition;
use rustterm::i18n::{messages as key, tr};

pub(in crate::app) enum PendingState {
    Queued,
    Preparing { _task: Task<()> },
    Login,
    Stopped,
}

pub struct PendingSession {
    id: usize,
    pub(super) split: bool,
    name: String,
    pub(in crate::app) position: PanePosition,
    pub(in crate::app) focus: FocusHandle,
    pub(in crate::app) state: PendingState,
}

impl PendingSession {
    pub(in crate::app) fn new(
        id: usize,
        name: String,
        position: PanePosition,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            id,
            split: false,
            name,
            position,
            focus: cx.focus_handle(),
            state: PendingState::Queued,
        }
    }

    pub(in crate::app) fn transition(view: &Entity<Self>, state: PendingState, cx: &mut App) {
        view.update(cx, |view, cx| {
            view.state = state;
            cx.notify();
        });
    }

    pub(in crate::app) fn scheduled(&self) -> bool {
        matches!(
            self.state,
            PendingState::Queued | PendingState::Preparing { .. }
        )
    }

    pub(super) fn label(&self) -> &'static str {
        tr(match self.state {
            PendingState::Queued => key::WORKSPACE_WAITING_TO_CONNECT,
            PendingState::Preparing { .. } => key::COMMON_CONNECTING_PROGRESS,
            PendingState::Login => key::TERMINAL_WAITING_FOR_AUTHENTICATION,
            PendingState::Stopped => key::COMMON_DISCONNECTED,
        })
    }

    fn connect(&self, cx: &mut Context<Self>) {
        if !self.scheduled() {
            cx.emit(PaneEvent::Reconnect(self.id));
        }
    }
}

impl EventEmitter<PaneEvent> for PendingSession {}

impl Render for PendingSession {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .px_3()
            .overflow_hidden()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .text_size(px(13.))
            .text_color(rgb(ui::colors().text))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.focus.focus(window, cx);
                    cx.emit(PaneEvent::Focused(this.id));
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "enter" && event.keystroke.modifiers == Default::default()
                {
                    this.connect(cx);
                    cx.stop_propagation();
                }
            }))
            .when(self.split, |d| {
                d.child(crate::app::workspace::pane_grip(self.id))
            })
            .child(div().max_w_full().truncate().child(self.name.clone()))
            .child(
                div()
                    .text_color(rgb(ui::colors().muted))
                    .child(self.label()),
            )
            .when(!self.scheduled(), |body| {
                body.child(
                    ui::text_button(
                        "pending-connect",
                        key::COMMON_CONNECT,
                        ui::ButtonStyle::Primary,
                    )
                    .debug_selector(|| "pending-session-connect".into())
                    .on_click(cx.listener(|this, _, _, cx| this.connect(cx))),
                )
            })
    }
}
