use super::*;
use crate::app::connection_progress::FlowOptions;
use crate::app::pane::RetryProgress;
use gpui::{AnyElement, Div, MouseButton, div, px, relative, rgb};
use ui::{ButtonStyle, Icon};

/// A read-only projection of the workspace retry timer for the current desktop.
#[derive(Clone, PartialEq)]
pub(in crate::app) enum DesktopRetry {
    Progress(RetryProgress),
    Paused { reason: Message, can_retry: bool },
}

impl RdpView {
    pub(in crate::app) fn set_connection_note(
        &mut self,
        note: Option<crate::app::connection_progress::Note>,
        cx: &mut Context<Self>,
    ) {
        // Keep an already visible route between successful login and the first
        // desktop frame. Never start a new animation or delay a ready frame.
        if note.is_none()
            && self.state == State::Connected
            && !self.has_live_desktop()
            && !self.first_frame_delayed()
            && self
                .connection_note
                .as_ref()
                .is_some_and(|note| !note.failed)
        {
            return;
        }
        if self.connection_note != note {
            self.connection_note = note;
            cx.notify();
        }
    }

    pub(in crate::app) fn set_retry(
        &mut self,
        retry: Option<DesktopRetry>,
        cx: &mut Context<Self>,
    ) {
        if self.retry != retry {
            self.retry = retry;
            cx.notify();
        }
    }

    pub(in crate::app) fn can_retry_now(&self) -> bool {
        !self.is_running()
            && match &self.retry {
                Some(DesktopRetry::Progress(phase)) => !phase.in_flight(),
                Some(DesktopRetry::Paused { can_retry, .. }) => *can_retry,
                None => true,
            }
    }

    fn can_cancel_handshake(&self) -> bool {
        self.is_connecting() && self.retry.is_none()
    }

    fn first_frame_delayed(&self) -> bool {
        self.state == State::Connected
            && matches!(self.displays.first_frame, displays::FirstFrame::Delayed)
    }

    fn can_act_on_delayed_frame(&self, window: &Window) -> bool {
        self.first_frame_delayed()
            && self.surface_visible()
            && window.is_window_active()
            && !self.window_state.prompts.is_busy()
            && self.menu.is_none()
    }

    fn connection_detail(&self) -> String {
        let detail = match self.state {
            State::Connecting => i18n_key::RDP_NEGOTIATING_A_SECURE_REMOTE_DESKTOP_CONNECTION,
            State::WaitingCertificate => i18n_key::RDP_CONFIRM_THE_SERVER_CERTIFICATE_TO_CONTINUE,
            State::WaitingHostKey => i18n_key::TERMINAL_WAITING_FOR_HOST_CONFIRMATION,
            State::Connected => i18n_key::RDP_WAITING_FOR_THE_FIRST_DESKTOP_FRAME,
            State::Disconnected => i18n_key::RDP_THE_REMOTE_DESKTOP_CONNECTION_IS_CLOSED,
            State::Failed => i18n_key::RDP_THE_REMOTE_DESKTOP_CONNECTION_COULD_NOT_BE_ESTABLISHED,
        };
        tr(detail).into()
    }

    fn previous_desktop_hint(&self) -> Option<&'static str> {
        if self.images.is_empty() {
            return None;
        }
        Some(tr(if self.retry.is_some() {
            i18n_key::WORKSPACE_RETRY_RDP_DETAIL
        } else {
            i18n_key::RDP_PREVIOUS_DESKTOP_READ_ONLY
        }))
    }

    fn first_frame_actions(&self, mut row: Div, cx: &mut Context<Self>) -> Div {
        if self.can_refresh_desktop() {
            row = row.child(
                ui::text_button(
                    ("rdp-wait-refresh", self.index),
                    i18n_key::RDP_REFRESH_DESKTOP,
                    ButtonStyle::Primary,
                )
                .debug_selector(|| "rdp-wait-refresh".into())
                .tab_index(0)
                .on_click(ui::first_click(cx, |this, window, cx| {
                    if this.can_act_on_delayed_frame(window) {
                        this.request_desktop_refresh(cx);
                    }
                })),
            );
        }
        row.child(
            ui::text_button(
                ("rdp-wait-disconnect", self.index),
                i18n_key::COMMON_DISCONNECT,
                ButtonStyle::Neutral,
            )
            .debug_selector(|| "rdp-wait-disconnect".into())
            .tab_index(0)
            .on_click(ui::first_click(cx, |this, window, cx| {
                if this.can_act_on_delayed_frame(window) {
                    this.request_disconnect(window, cx);
                }
            })),
        )
    }

    fn connection_actions(&self, cx: &mut Context<Self>) -> Div {
        let mut row = div()
            .flex()
            .flex_shrink_0()
            .flex_wrap()
            .items_center()
            .justify_center()
            .gap(px(8.));
        if self.first_frame_delayed() {
            return self.first_frame_actions(row, cx);
        }
        if self.can_retry_now() {
            let (id, label) = match self.retry {
                Some(DesktopRetry::Progress(RetryProgress::TargetChanged)) => (
                    "open-updated-profile",
                    i18n_key::WORKSPACE_OPEN_UPDATED_PROFILE,
                ),
                Some(_) => ("retry-now", i18n_key::WORKSPACE_RETRY_NOW),
                None => ("rdp-reconnect", i18n_key::COMMON_RECONNECT),
            };
            row = row.child(
                ui::text_button((id, self.index), label, ButtonStyle::Primary)
                    .debug_selector(move || id.into())
                    .tooltip(ui::hint(rustterm::config::ShortcutChord::fixed_label(
                        i18n_key::SETTINGS_SHORTCUT_RECONNECT,
                    )))
                    .tab_index(0)
                    .on_click(ui::first_click(cx, |this, _, cx| {
                        this.request_reconnect(cx)
                    })),
            );
        }
        if self
            .connection_note
            .as_ref()
            .is_some_and(|note| note.can_review)
        {
            row = row.child(
                ui::text_button(
                    ("review-connection-settings", self.index),
                    i18n_key::CONNECTIONS_REVIEW_SETTINGS,
                    ButtonStyle::Neutral,
                )
                .debug_selector(|| "review-connection-settings".into())
                .tab_index(0)
                .on_click(ui::first_click(cx, |this, _, cx| {
                    cx.emit(PaneEvent::ReviewConnection(this.index))
                })),
            );
        }
        match &self.retry {
            Some(DesktopRetry::Progress(RetryProgress::Stopped) | DesktopRetry::Paused { .. }) => {
                row.child(
                    ui::icon_button(
                        ("dismiss-reconnect-notice", self.index),
                        Icon::Close,
                        i18n_key::TERMINAL_DISMISS_NOTIFICATION,
                    )
                    .debug_selector(|| "dismiss-reconnect-notice".into())
                    .tab_index(0)
                    .on_click(ui::first_click(cx, |this, _, cx| {
                        cx.emit(PaneEvent::DismissReconnect(this.index))
                    })),
                )
            }
            Some(DesktopRetry::Progress(RetryProgress::TargetChanged)) => row,
            Some(DesktopRetry::Progress(_)) => row.child(
                ui::text_button(
                    ("retry-stop", self.index),
                    i18n_key::WORKSPACE_RETRY_STOP,
                    ButtonStyle::Neutral,
                )
                .debug_selector(|| "retry-stop".into())
                .tab_index(0)
                .on_click(ui::first_click(cx, |this, _, cx| {
                    cx.emit(PaneEvent::StopReconnect(this.index))
                })),
            ),
            None => row,
        }
    }

    fn connection_heading(&self, compact: bool) -> Option<Div> {
        // In a short pane the failed step already names the failure. Reserve
        // the remaining space for the server message and its Copy button.
        if compact
            && self
                .connection_note
                .as_ref()
                .is_some_and(|note| note.failed)
        {
            return None;
        }
        let (color, text) = if self.is_connecting() {
            (ui::colors().text, tr(i18n_key::COMMON_CONNECTING).into())
        } else {
            (self.status_color(), self.status_text())
        };
        Some(
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(8.))
                .text_size(px(14.))
                .text_color(rgb(color))
                .child(ui::icon(Icon::Desktop).size(px(20.)))
                .child(text),
        )
    }

    fn connection_details(
        &self,
        compact: bool,
        scroll: gpui::ScrollHandle,
        window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement + use<> {
        let flow = self
            .connection_note
            .as_ref()
            .filter(|_| !self.first_frame_delayed())
            .map(|note| {
                let options = FlowOptions {
                    compact,
                    waiting_for_frame: self.state == State::Connected,
                };
                note.flow(options, window, cx)
            });
        let has_flow = flow.is_some();
        let mut diagnostic = |id: &'static str, row: usize, message: &Message| {
            let row = usize::from(has_flow) + row;
            // Follow Tab only on focus changes so wheel scrolling stays independent.
            let state = window.use_keyed_state((id, row), cx, |window, cx| {
                let focus = cx.focus_handle();
                let scroll = scroll.clone();
                let subscription = window.on_focus_in(&focus, cx, move |window, _| {
                    scroll.scroll_to_item(row);
                    window.refresh();
                });
                (focus, subscription)
            });
            ui::copyable_error(message.render())
                .id(id)
                .max_w(relative(1.))
                .debug_selector(move || id.into())
                .track_focus(&state.read(cx).0)
        };
        let mut details = div()
            .id(("rdp-state-details", self.index))
            .debug_selector(|| "rdp-state-details".into())
            .w_full()
            .min_w_0()
            .min_h_0()
            .max_w(relative(1.))
            .overflow_y_scroll()
            .text_size(px(12.))
            .text_color(rgb(ui::colors().muted))
            .flex()
            .flex_col()
            .items_start()
            .when(has_flow, |details| details.items_center())
            .gap(px(if compact { 2. } else { 6. }))
            .children(flow);
        // Keep the current failure or progress visible before secondary context
        // when the pane has room for only one line of detail.
        if let Some(error) = &self.error {
            let color = if has_flow {
                ui::colors().text
            } else {
                ui::colors().danger
            };
            details =
                details.child(diagnostic("rdp-connection-error", 0, error).text_color(rgb(color)));
        }
        match &self.retry {
            Some(DesktopRetry::Paused { reason, .. }) if self.error.as_ref() != Some(reason) => {
                details = details.child(diagnostic(
                    "rdp-retry-reason",
                    usize::from(self.error.is_some()),
                    reason,
                ));
            }
            Some(DesktopRetry::Progress(phase)) => {
                details = details.child(
                    div()
                        .text_color(rgb(ui::colors().text))
                        .child(phase.label()),
                );
            }
            _ if self.error.is_none() && !has_flow => {
                details = details.child(self.connection_detail())
            }
            _ => {}
        }
        ui::scrollable(details.children(self.previous_desktop_hint()), Some(scroll))
    }

    fn connection_card(
        &self,
        compact: bool,
        scroll: gpui::ScrollHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        div()
            .id(("rdp-connection-state", self.index))
            .debug_selector(|| "rdp-connection-state".into())
            .occlude()
            .w(px(492.))
            .max_w(relative(1.))
            .min_w_0()
            .max_h(relative(1.))
            .flex()
            .flex_col()
            .items_center()
            .bg(rgb(ui::colors().raised))
            .border_1()
            .border_color(rgb(ui::colors().border))
            .rounded(px(6.))
            .cursor(gpui::CursorStyle::Arrow)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(self.connection_heading(compact))
            .child(self.connection_details(compact, scroll.clone(), window, cx))
            .on_key_down(
                cx.listener(move |_, event: &gpui::KeyDownEvent, window, cx| {
                    if ui::prompt::scroll_details(&scroll, event) {
                        window.prevent_default();
                        cx.stop_propagation();
                        cx.notify();
                    }
                }),
            )
            .when(self.can_cancel_handshake(), |card| {
                card.child(
                    ui::text_button(
                        ("rdp-cancel-connection", self.index),
                        i18n_key::RDP_CANCEL_CONNECTION,
                        ButtonStyle::Neutral,
                    )
                    .debug_selector(|| "rdp-cancel-connection".into())
                    .tab_index(0)
                    .on_click(ui::first_click(cx, |this, _, cx| {
                        if this.can_cancel_handshake() {
                            this.disconnect_if_running(cx);
                        }
                    })),
                )
            })
            .when(
                self.first_frame_delayed() || self.retry.is_some() || !self.is_running(),
                |card| card.child(self.connection_actions(cx)),
            )
    }

    pub(super) fn render_connection_state(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let previous_desktop = !self.images.is_empty();
        let has_route = self.connection_note.is_some();
        let view = cx.entity();
        let scroll = window
            .use_keyed_state(("rdp-detail-scroll", self.index), cx, |_, _| {
                gpui::ScrollHandle::new()
            })
            .read(cx)
            .clone();
        div()
            .absolute()
            .inset_0()
            // The bar floats above the last frame. Keep the card and its actions
            // below it even while it is hidden, so hovering cannot move a target.
            .when(self.fullscreen, |outer| {
                outer.top(px(super::fullscreen::MAX_BAR_HEIGHT))
            })
            .child(gpui::container_query(move |available, window, cx| {
                // Both the card and its children use this frame's available height.
                let compact = has_route && available.height < px(260.);
                let content = view.update(cx, |this, cx| {
                    this.connection_card(compact, scroll, window, cx)
                });
                let (margin, padding, gap) =
                    if compact || available.height < px(RdpView::MINIMUM_SIZE.1) {
                        (4., 6., 4.)
                    } else {
                        (8., 16., 12.)
                    };
                div()
                    .size_full()
                    .p(px(margin))
                    .flex()
                    .justify_center()
                    .when(previous_desktop, |outer| outer.items_start())
                    .when(!previous_desktop, |outer| outer.items_center())
                    .child(content.p(px(padding)).gap(px(gap)))
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn paused_diagnostics(view: &mut RdpView, cx: &mut Context<RdpView>) {
        view.error = Some(Message::from_error("Desktop disconnected"));
        view.set_retry(
            Some(DesktopRetry::Paused {
                reason: Message::from_error("Credentials needed"),
                can_retry: true,
            }),
            cx,
        );
    }

    #[gpui::test]
    fn compact_desktop_exposes_the_failure_and_retry_above_the_old_frame(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _connection) = super::super::test_support::connected_desktop(app);
        let (width, height) = RdpView::MINIMUM_SIZE;
        cx.simulate_resize(gpui::size(px(width), px(height)));
        view.update_in(cx, |view, _, cx| {
            view.disconnect_if_running(cx);
            assert!(!view.images.is_empty());
            paused_diagnostics(view, cx);
        });
        cx.run_until_parked();
        let details = cx.debug_bounds("rdp-state-details").unwrap();
        let error = cx.debug_bounds("rdp-connection-error").unwrap();
        let button = gpui::point(error.right() - px(12.), error.top() + px(12.));
        assert!(
            details.contains(&button),
            "copy is clipped: {error:?}, {details:?}"
        );
        cx.simulate_mouse_move(button, None, Default::default());
        cx.simulate_click(button, Default::default());
        cx.run_until_parked();
        let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.as_deref(), Some("Desktop disconnected"));

        let mut events = cx.cx.events(&view);
        let retry = cx.debug_bounds("retry-now").unwrap();
        let dismiss = cx.debug_bounds("dismiss-reconnect-notice").unwrap();
        assert!(retry.top() >= details.bottom() && retry.right() <= dismiss.left());
        assert!(dismiss.right() <= px(width) && retry.bottom() <= px(height));
        cx.simulate_click(retry.center(), Default::default());
        cx.run_until_parked();
        assert!(
            std::iter::from_fn(|| events.try_recv().ok())
                .any(|event| matches!(event, PaneEvent::Reconnect(0)))
        );
    }

    #[gpui::test]
    fn paging_a_long_rdp_failure_keeps_the_retry_button_focused(app: &mut gpui::TestAppContext) {
        let (view, cx, _connection) = super::super::test_support::connected_desktop(app);
        cx.simulate_resize(gpui::size(px(320.), px(200.)));
        view.update_in(cx, |view, window, cx| {
            view.disconnect_if_running(cx);
            paused_diagnostics(view, cx);
            view.error = Some(Message::from_error("Server unavailable\n".repeat(20)));
            view.focus.focus(window, cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.focus_prev(cx); // Dismiss
            window.focus_prev(cx); // Retry
        });
        cx.run_until_parked();
        let details = cx.debug_bounds("rdp-state-details").unwrap();
        let initial = cx.debug_bounds("rdp-connection-error").unwrap();
        assert!(initial.size.height > details.size.height);
        cx.simulate_keystrokes("pagedown");
        let next = cx.debug_bounds("rdp-connection-error").unwrap();
        assert!(
            next.top() < initial.top(),
            "Page Down did not reveal more of the error"
        );
        assert!(next.top() + details.size.height > initial.top());
        cx.simulate_keystrokes("pageup");
        assert_eq!(cx.debug_bounds("rdp-connection-error").unwrap(), initial);

        // Leave room for the retry reason and the previous desktop notice together.
        cx.simulate_resize(gpui::size(px(320.), px(300.)));
        cx.run_until_parked();
        let details = cx.debug_bounds("rdp-state-details").unwrap();
        let initial = cx.debug_bounds("rdp-connection-error").unwrap();
        cx.simulate_keystrokes("end");
        let reason = cx.debug_bounds("rdp-retry-reason").unwrap();
        assert!(
            ui::fully_visible(reason, details),
            "End left the retry reason {reason:?} outside {details:?}"
        );
        cx.simulate_keystrokes("home");
        assert_eq!(cx.debug_bounds("rdp-connection-error").unwrap(), initial);
        let mut events = cx.cx.events(&view);
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.run_until_parked();
        assert!(
            std::iter::from_fn(|| events.try_recv().ok())
                .any(|event| matches!(event, PaneEvent::Reconnect(0)))
        );
    }

    #[gpui::test]
    fn keyboard_reveals_each_copy_before_retry_in_a_short_desktop(app: &mut gpui::TestAppContext) {
        let (view, cx, _connection) = super::super::test_support::connected_desktop(app);
        cx.simulate_resize(gpui::size(px(320.), px(144.)));
        view.update_in(cx, |view, window, cx| {
            view.disconnect_if_running(cx);
            paused_diagnostics(view, cx);
            view.focus.focus(window, cx);
        });
        cx.run_until_parked();
        // Workspace handles Tab and Shift+Tab via GPUI's focus order.
        cx.update(|window, cx| {
            window.focus_prev(cx); // Dismiss
            window.focus_prev(cx); // Retry
        });
        for (id, expected) in [
            ("rdp-retry-reason", "Credentials needed"),
            ("rdp-connection-error", "Desktop disconnected"),
        ] {
            cx.update(|window, cx| window.focus_prev(cx));
            cx.run_until_parked();
            cx.simulate_keystrokes("enter");
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse("enter").unwrap(),
            });
            cx.run_until_parked();
            let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
            assert_eq!(copied.as_deref(), Some(expected));
            let row = cx.debug_bounds(id).unwrap();
            let details = cx.debug_bounds("rdp-state-details").unwrap();
            assert!(
                ui::fully_visible(row, details),
                "focused copy is clipped: {row:?} in {details:?}"
            );
        }
    }

    #[gpui::test]
    fn short_desktop_keeps_the_wait_message_and_first_frame_actions_visible(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, connection) = super::super::test_support::connected_desktop(app);
        connection.frames.send_replace(None);
        cx.simulate_resize(gpui::size(px(320.), px(144.)));
        view.update_in(cx, |view, window, cx| {
            view.handle_event(RdpEvent::Connecting, window, cx);
            view.handle_event(RdpEvent::Connected, window, cx);
            view.handle_event(RdpEvent::RefreshReady(true), window, cx);
        });
        cx.run_until_parked();
        cx.background_executor.advance_clock(Duration::from_secs(3));
        cx.run_until_parked();
        let details = cx.debug_bounds("rdp-state-details").unwrap();
        let refresh = cx.debug_bounds("rdp-wait-refresh").unwrap();
        let disconnect = cx.debug_bounds("rdp-wait-disconnect").unwrap();
        assert!(
            details.size.height >= px(18.),
            "message is clipped: {details:?}"
        );
        assert!(refresh.top() >= details.bottom() && refresh.right() <= disconnect.left());
        assert!(disconnect.bottom() <= px(144.) && disconnect.right() <= px(320.));
        cx.simulate_click(disconnect.center(), Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-reconnect").is_some());
    }

    #[gpui::test]
    fn compact_failed_route_keeps_the_diagnostic_copy_and_retry_visible(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _connection) = super::super::test_support::connected_desktop(app);
        let (width, height) = RdpView::MINIMUM_SIZE;
        view.update_in(cx, |view, _, cx| {
            view.disconnect_if_running(cx);
            view.state = State::Failed;
            view.error = Some(Message::from_error("Access denied"));
            let mut note = crate::app::connection_progress::Note::desktop_fixture();
            note.failed = true;
            note.can_review = true;
            view.set_connection_note(Some(note), cx);
        });
        for h in [320., 296., 260., 232., height] {
            cx.simulate_resize(gpui::size(px(width), px(h)));
            cx.run_until_parked();
            let details = cx.debug_bounds("rdp-state-details").unwrap();
            let flow = cx.debug_bounds("connection-flow").unwrap();
            let error = cx.debug_bounds("rdp-connection-error").unwrap();
            let copy = cx.debug_bounds(i18n_key::COMMON_COPY_ERROR).unwrap();
            assert!((error.center().x - flow.center().x).abs() <= px(1.));
            assert!(
                ui::fully_visible(flow, details),
                "{h}: {flow:?} in {details:?}"
            );
            assert!(
                ui::fully_visible(copy, details),
                "{h}: {copy:?} in {details:?}"
            );
            assert!(cx.debug_bounds("rdp-reconnect").unwrap().top() >= details.bottom());
        }
        let copy = cx.debug_bounds(i18n_key::COMMON_COPY_ERROR).unwrap();
        cx.simulate_click(copy.center(), Default::default());
        cx.run_until_parked();
        let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.as_deref(), Some("Access denied"));

        let long = "The remote server rejected the supplied credentials. ".repeat(10);
        view.update(cx, |view, cx| {
            view.error = Some(Message::from_error(long.clone()));
            cx.notify();
        });
        cx.run_until_parked();
        let details = cx.debug_bounds("rdp-state-details").unwrap();
        let error = cx.debug_bounds("rdp-connection-error").unwrap();
        assert!(error.left() >= details.left() && error.right() <= details.right());
        assert!(error.size.height > details.size.height);
        let copy = cx.debug_bounds(i18n_key::COMMON_COPY_ERROR).unwrap();
        assert!(ui::fully_visible(copy, details));
        cx.simulate_click(copy.center(), Default::default());
        cx.run_until_parked();
        let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied, Some(long));
    }

    #[gpui::test]
    fn compact_route_marks_the_tunnel_then_yields_to_the_first_frame(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, connection) = super::super::test_support::connected_desktop(app);
        connection.frames.send_replace(None);
        let (width, height) = RdpView::MINIMUM_SIZE;
        cx.simulate_resize(gpui::size(px(width), px(height)));
        view.update_in(cx, |view, window, cx| {
            view.clear_images(window);
            view.handle_event(RdpEvent::Connecting, window, cx);
            view.set_connection_note(
                Some(crate::app::connection_progress::Note::desktop_fixture()),
                cx,
            );
        });
        cx.run_until_parked();
        let details = cx.debug_bounds("rdp-state-details").unwrap();
        let flow = cx.debug_bounds("connection-flow").unwrap();
        assert!(ui::fully_visible(flow, details), "{flow:?} in {details:?}");
        let tunnel = cx.debug_bounds("connection-flow-ssh-tunnel").unwrap();
        assert!(tunnel.contains(&cx.debug_bounds("connection-step-active").unwrap().center()));
        assert!(cx.debug_bounds("rdp-cancel-connection").unwrap().top() >= flow.bottom());
        view.update_in(cx, |view, window, cx| {
            view.handle_event(RdpEvent::Connected, window, cx);
            view.set_connection_note(None, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("connection-flow").is_some());
        let ready = cx.debug_bounds("connection-flow-ssh-tunnel").unwrap();
        assert_eq!(ready.size, tunnel.size, "keep the compact layout on login");
        assert!(cx.debug_bounds("connection-step-complete").is_some());
        assert!(cx.debug_bounds("connection-step-waiting").is_none());
        assert!(cx.debug_bounds("connection-step-active").is_none());
        assert!(cx.debug_bounds("rdp-cancel-connection").is_none());
        connection.paint_frame(&view, cx, 2, 44);
        cx.run_until_parked();
        assert!(cx.debug_bounds("connection-flow").is_none());
    }

    #[gpui::test]
    fn first_frame_recovery_waits_for_a_slow_desktop_and_honors_refresh_support(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, connection) = super::super::test_support::connected_desktop(app);
        connection.frames.send_replace(None);
        view.update_in(cx, |view, window, cx| {
            view.clear_images(window);
            view.handle_event(RdpEvent::Connecting, window, cx);
            view.handle_event(RdpEvent::Connected, window, cx);
        });
        cx.run_until_parked();
        cx.background_executor.advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-connection-state").is_some());
        assert!(cx.debug_bounds("rdp-wait-disconnect").is_none());
        cx.background_executor.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-wait-disconnect").is_some());
        assert!(cx.debug_bounds("rdp-wait-refresh").is_none());

        view.update_in(cx, |view, window, cx| {
            view.handle_event(RdpEvent::RefreshReady(true), window, cx);
        });
        cx.run_until_parked();
        let refresh = cx.debug_bounds("rdp-wait-refresh").unwrap();
        let disconnect = cx.debug_bounds("rdp-wait-disconnect").unwrap();
        cx.simulate_click(refresh.center(), Default::default());
        cx.run_until_parked();
        view.read_with(cx, |view, _| assert!(view.first_frame_delayed()));
        connection.paint_frame(&view, cx, 2, 44);
        view.read_with(cx, |view, _| {
            assert!(view.has_live_desktop());
            assert!(!view.first_frame_delayed());
        });
        cx.background_executor
            .advance_clock(Duration::from_secs(10));
        cx.run_until_parked();
        // The old button's position must now belong to the desktop.
        cx.simulate_click(disconnect.center(), Default::default());
        cx.run_until_parked();
        view.read_with(cx, |view, _| assert!(view.has_live_desktop()));
    }

    #[gpui::test]
    fn first_frame_recovery_can_disconnect_over_the_previous_session_image(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, connection) = super::super::test_support::connected_desktop(app);
        connection.frames.send_replace(None);
        view.update_in(cx, |view, window, cx| {
            view.handle_event(RdpEvent::Connecting, window, cx);
            view.handle_event(RdpEvent::Connected, window, cx);
        });
        cx.run_until_parked();
        cx.background_executor.advance_clock(Duration::from_secs(3));
        cx.run_until_parked();
        let disconnect = cx.debug_bounds("rdp-wait-disconnect").unwrap();
        cx.simulate_click(disconnect.center(), Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-reconnect").is_some());
        view.read_with(cx, |view, _| assert!(view.state == State::Disconnected));
    }

    #[gpui::test]
    fn cancelling_a_desktop_handshake_keeps_the_tab_ready_to_reconnect(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _connection) = super::super::test_support::connected_desktop(app);
        for state in [State::WaitingCertificate, State::WaitingHostKey] {
            view.update_in(cx, |v, _, cx| {
                v.state = state;
                cx.notify();
            });
            cx.run_until_parked();
            assert!(cx.debug_bounds("rdp-connection-state").is_some());
            assert!(cx.debug_bounds("rdp-cancel-connection").is_none());
        }
        view.update_in(cx, |v, _, cx| {
            v.state = State::Connecting;
            v.set_retry(
                Some(DesktopRetry::Progress(RetryProgress::Connecting {
                    attempt: 1,
                })),
                cx,
            );
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("retry-stop").is_some());
        assert!(cx.debug_bounds("rdp-cancel-connection").is_none());

        view.update_in(cx, |v, _, cx| v.set_retry(None, cx));
        cx.run_until_parked();
        let cancel = cx
            .debug_bounds("rdp-cancel-connection")
            .expect("cancel handshake");
        crate::app::second_click(cx, cancel.center());
        assert!(
            cx.debug_bounds("rdp-cancel-connection").is_some(),
            "the second click on Reconnect cancelled the handshake"
        );
        cx.simulate_click(cancel.center(), Default::default());
        cx.run_until_parked();
        view.read_with(cx, |v, _| {
            assert!(v.sender.is_none() && v.state == State::Disconnected);
            assert!(!v.closed);
        });
        let reconnect = cx.debug_bounds("rdp-reconnect").unwrap();
        assert!(reconnect.contains(&cancel.center()));
        let mut events = cx.cx.events(&view);
        let mut reconnect_requested = || {
            std::iter::from_fn(|| events.try_recv().ok())
                .any(|event| matches!(event, PaneEvent::Reconnect(_)))
        };
        crate::app::second_click(cx, cancel.center());
        assert!(
            !reconnect_requested(),
            "double-clicking Cancel started another connection"
        );
        cx.simulate_click(reconnect.center(), Default::default());
        assert!(reconnect_requested());
    }

    #[gpui::test]
    fn each_diagnostic_copies_its_own_message(app: &mut gpui::TestAppContext) {
        let (view, cx, _connection) = super::super::test_support::connected_desktop(app);
        view.update_in(cx, |view, _, cx| {
            view.close(cx);
            paused_diagnostics(view, cx);
        });
        cx.run_until_parked();
        for (id, expected) in [
            ("rdp-connection-error", "Desktop disconnected"),
            ("rdp-retry-reason", "Credentials needed"),
        ] {
            let area = cx.debug_bounds(id).unwrap();
            let button = gpui::point(area.right() - px(12.), area.top() + px(12.));
            let details = cx.debug_bounds("rdp-state-details").unwrap();
            assert!(
                details.contains(&button),
                "{area:?} is clipped by {details:?}"
            );
            cx.simulate_mouse_move(button, None, Default::default());
            cx.simulate_click(button, Default::default());
            cx.run_until_parked();
            let text = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
            assert_eq!(text.as_deref(), Some(expected), "{id}: {area:?}");
        }
    }
}
