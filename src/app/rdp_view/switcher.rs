use super::*;
use crate::app::pane::RetryProgress;
use gpui::{Div, EntityId, MouseButton, SharedString, Stateful, div, px, rgb};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::app) struct DesktopStatus {
    other_window: bool,
    badge: Option<(&'static str, u32)>,
}

pub(in crate::app) struct DesktopSession {
    pane: usize,
    instance: EntityId,
    title: SharedString,
    target: SharedString,
    status: DesktopStatus,
}

impl RdpView {
    pub(in crate::app) fn desktop_status(
        &self,
        other_window: bool,
        retry: Option<RetryProgress>,
    ) -> DesktopStatus {
        // Countdowns and attempt numbers belong to the desktop itself. Only a
        // change of phase should invalidate a row in the switcher.
        let badge = match (self.state, retry) {
            (State::Connected, _) => None,
            (State::WaitingCertificate | State::WaitingHostKey, _) => {
                Some((i18n_key::RDP_SWITCH_CONFIRM, self.status_color()))
            }
            (_, Some(RetryProgress::Connecting { .. })) => {
                Some((i18n_key::RDP_SWITCH_RECONNECTING, ui::colors().warning))
            }
            (_, Some(RetryProgress::Waiting { .. })) => {
                Some((i18n_key::RDP_SWITCH_WAITING, ui::colors().warning))
            }
            (State::Failed | State::Disconnected, Some(RetryProgress::Stopped)) => {
                Some((i18n_key::RDP_SWITCH_PAUSED, ui::colors().warning))
            }
            _ => Some((self.status_key(), self.status_color())),
        };
        DesktopStatus {
            other_window,
            badge,
        }
    }

    pub(in crate::app) fn desktop_session(
        &self,
        instance: EntityId,
        status: DesktopStatus,
    ) -> DesktopSession {
        DesktopSession {
            pane: self.index,
            instance,
            title: self.title.clone().into(),
            target: self.target().into(),
            status,
        }
    }

    pub(in crate::app) fn desktop_rows(
        &self,
    ) -> impl Iterator<Item = (EntityId, DesktopStatus)> + '_ {
        self.desktop_sessions
            .iter()
            .map(|session| (session.instance, session.status))
    }

    pub(in crate::app) fn desktop_instances(&self) -> impl Iterator<Item = EntityId> + '_ {
        self.desktop_sessions.iter().map(|session| session.instance)
    }

    pub(in crate::app) fn set_desktop_sessions(
        &mut self,
        mut sessions: Vec<DesktopSession>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .desktop_instances()
            .eq(sessions.iter().map(|row| row.instance))
        {
            for (row, updated) in self.desktop_sessions.iter_mut().zip(sessions) {
                row.status = updated.status;
            }
            cx.notify();
            return;
        }
        // Two profiles can share both their display name and their network endpoint.
        let mut seen = std::collections::HashMap::new();
        let mut ambiguous = BTreeSet::new();
        for session in &sessions {
            if let Some(previous) = seen.insert((&session.title, &session.target), session.pane) {
                ambiguous.extend([previous, session.pane]);
            }
        }
        for session in &mut sessions {
            if ambiguous.contains(&session.pane) {
                session.target = format!("{} · #{}", session.target, session.pane).into();
            }
        }
        let selected = self
            .desktop_sessions
            .get(self.menu_index)
            .map(|session| session.pane);
        self.desktop_sessions = sessions;
        if self.menu_page == menu::Page::Sessions
            && let Some(menu) = &mut self.menu
        {
            menu.cancel_menu_activation();
            if self.can_switch_desktop() {
                self.menu_index = self
                    .desktop_sessions
                    .iter()
                    .position(|session| Some(session.pane) == selected)
                    .unwrap_or_else(|| self.current_session_row());
                self.menu_scroll.scroll_to_item(self.menu_index);
            } else {
                self.close_menu(window, cx);
            }
        }
        if !self.can_switch_desktop()
            && self
                .toolbar_focus
                .handle(fullscreen::ToolbarButton::Session)
                .is_focused(window)
        {
            self.toolbar_focus
                .handle(fullscreen::ToolbarButton::Actions)
                .focus(window);
        }
        cx.notify();
    }

    pub(super) fn can_switch_desktop(&self) -> bool {
        self.desktop_sessions.len() > 1
    }

    pub(super) fn session_rows(&self) -> usize {
        self.desktop_sessions.len()
    }

    pub(super) fn current_session_row(&self) -> usize {
        self.desktop_sessions
            .iter()
            .position(|session| session.pane == self.index)
            .unwrap_or_default()
    }

    pub(super) fn activate_session_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = self.desktop_sessions.get(index) {
            self.activate_desktop(session.instance, window, cx);
        }
    }

    fn activate_desktop(&mut self, to: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.is_none()
            || self.menu_page != menu::Page::Sessions
            || !self.fullscreen
            || !self.surface_visible()
            || !window.is_window_active()
            || self.window_state.prompts.is_busy()
            || !self.desktop_instances().any(|id| id == to)
        {
            return;
        }
        let from = cx.entity_id();
        if from == to {
            self.close_menu(window, cx);
        } else {
            self.return_from_menu(false, window, cx);
            cx.emit(PaneEvent::SwitchDesktop {
                from,
                to,
                lock_epoch: self.window_state.prompts.lock_epoch(),
            });
        }
    }

    pub(super) fn render_session_rows(
        &self,
        popup: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        popup.debug_selector(|| "rdp-session-list".into()).children(
            self.desktop_sessions
                .iter()
                .enumerate()
                .map(|(index, session)| {
                    let instance = session.instance;
                    let current = session.pane == self.index;
                    div()
                        .id(("rdp-session", session.pane))
                        .tooltip(ui::hint(format!("{}\n{}", session.title, session.target)))
                        .h(px(40.))
                        .px(px(10.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .cursor_pointer()
                        .when(index == self.menu_index, |row| {
                            row.bg(rgb(ui::colors().selected))
                        })
                        .child(ui::icon(if current {
                            ui::Icon::Check
                        } else {
                            ui::Icon::Desktop
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.))
                                        .text_color(rgb(ui::colors().text))
                                        .child(session.title.clone()),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(11.))
                                        .text_color(rgb(ui::colors().muted))
                                        .child(session.target.clone()),
                                ),
                        )
                        .when(
                            session.status.other_window || session.status.badge.is_some(),
                            |row| row.child(session.status.render()),
                        )
                        .on_mouse_move(cx.listener(move |this, _, _, cx| {
                            if this.menu_index != index {
                                this.menu_index = index;
                                cx.notify();
                            }
                        }))
                        .on_mouse_down(MouseButton::Left, |_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.activate_desktop(instance, window, cx)
                        }))
                }),
        )
    }
}

impl DesktopStatus {
    fn render(self) -> Div {
        div()
            .flex()
            .flex_col()
            .items_end()
            .max_w(px(110.))
            .text_size(px(11.))
            .when_some(self.badge, |column, (key, color)| {
                column.child(
                    div()
                        .debug_selector(move || format!("rdp-session-{key}"))
                        .truncate()
                        .text_color(rgb(color))
                        .child(tr(key)),
                )
            })
            .when(self.other_window, |column| {
                column.child(
                    div()
                        .debug_selector(|| "rdp-session-other-window".into())
                        .truncate()
                        .text_color(rgb(ui::colors().muted))
                        .child(tr(i18n_key::RDP_SWITCH_OTHER_WINDOW)),
                )
            })
    }
}

#[cfg(all(test, not(windows)))]
#[gpui::test]
fn session_labels_follow_retry_phases_without_countdown_churn(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = super::test_support::connected_desktop(app);
    view.update_in(cx, |view, _, _| {
        let waiting = |seconds| {
            Some(RetryProgress::Waiting {
                attempt: 1,
                seconds,
            })
        };
        assert!(view.desktop_status(false, waiting(2)).badge.is_none());
        view.state = State::Disconnected;
        let pending = view.desktop_status(true, waiting(2));
        assert!(pending.other_window);
        assert_eq!(pending.badge.unwrap().0, i18n_key::RDP_SWITCH_WAITING);
        assert!(pending == view.desktop_status(true, waiting(1)));
        let retry = Some(RetryProgress::Connecting { attempt: 1 });
        for (state, phase, label) in [
            (
                State::Connecting,
                None,
                i18n_key::COMMON_CONNECTING_PROGRESS,
            ),
            (State::Connecting, retry, i18n_key::RDP_SWITCH_RECONNECTING),
            (State::WaitingHostKey, retry, i18n_key::RDP_SWITCH_CONFIRM),
            (
                State::WaitingCertificate,
                retry,
                i18n_key::RDP_SWITCH_CONFIRM,
            ),
            (
                State::Failed,
                Some(RetryProgress::Stopped),
                i18n_key::RDP_SWITCH_PAUSED,
            ),
            (State::Failed, None, i18n_key::COMMON_CONNECTION_FAILED),
            (State::Disconnected, None, i18n_key::COMMON_DISCONNECTED),
        ] {
            view.state = state;
            assert_eq!(view.desktop_status(false, phase).badge.unwrap().0, label);
        }
    });
}
