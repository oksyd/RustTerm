use super::*;
use gpui::{Div, EntityId, MouseButton, SharedString, Stateful, div, px, rgb};

pub(in crate::app) struct DesktopSession {
    pane: usize,
    instance: EntityId,
    title: SharedString,
    target: SharedString,
}

impl RdpView {
    pub(in crate::app) fn desktop_session(&self, instance: EntityId) -> DesktopSession {
        DesktopSession {
            pane: self.index,
            instance,
            title: self.title.clone().into(),
            target: self.target().into(),
        }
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
            .map(|session| session.instance);
        self.desktop_sessions = sessions;
        if self.menu_page == menu::Page::Sessions
            && let Some(menu) = &mut self.menu
        {
            menu.cancel_menu_activation();
            if self.can_switch_desktop() {
                self.menu_index = self
                    .desktop_sessions
                    .iter()
                    .position(|session| Some(session.instance) == selected)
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
