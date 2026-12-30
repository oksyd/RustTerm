use super::*;
use crate::app::pane::RetryProgress;
use gpui::{Div, EntityId, MouseButton, SharedString, Stateful, div, px, rgb};

pub(super) const ROW_HEIGHT: f32 = 40.;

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

fn distinguish_desktops(sessions: &mut [DesktopSession], context: impl Fn(usize) -> Vec<String>) {
    let mut names = BTreeMap::<_, Vec<_>>::new();
    for (index, session) in sessions.iter().enumerate() {
        names.entry(session.title.clone()).or_default().push(index);
    }
    // Reserve the original names before adding group or tunnel prefixes.
    let mut used: BTreeSet<_> = names.keys().cloned().collect();
    for (title, rows) in names.into_iter().filter(|(_, rows)| rows.len() > 1) {
        let labels: Vec<_> = rows
            .iter()
            .map(|&row| {
                let session = &sessions[row];
                let mut labels = context(session.pane);
                labels.push(ui::display_name(&session.target));
                labels
            })
            .collect();
        // A shorter group suffix may also belong to another, more deeply nested group.
        let mut counts = std::collections::HashMap::new();
        for options in &labels {
            for label in options.iter().collect::<BTreeSet<_>>() {
                *counts.entry(label.as_str()).or_insert(0) += 1;
            }
        }
        for (row, options) in rows.into_iter().zip(&labels) {
            let session = &mut sessions[row];
            session.title = options
                .iter()
                .filter(|label| !label.is_empty() && counts.get(label.as_str()) == Some(&1))
                .map(|label| SharedString::from(format!("{label} · {title}")))
                .find(|candidate| used.insert(candidate.clone()))
                .unwrap_or_else(|| format!("#{} · {title}", session.pane).into());
        }
    }
}

impl RdpView {
    #[cfg(all(test, target_os = "linux"))]
    pub(in crate::app) fn desktop_titles(&self) -> (&str, Vec<&str>) {
        (
            &self.title,
            self.desktop_sessions
                .iter()
                .map(|row| row.title.as_ref())
                .collect(),
        )
    }

    pub(super) fn fullscreen_title(&self) -> SharedString {
        self.desktop_sessions
            .iter()
            .find(|session| session.pane == self.index)
            .map(|session| session.title.clone())
            .unwrap_or_else(|| self.title.clone().into())
    }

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
            (_, Some(phase)) if phase.in_flight() => {
                Some((i18n_key::RDP_SWITCH_RECONNECTING, ui::colors().warning))
            }
            (_, Some(RetryProgress::Waiting { .. } | RetryProgress::Queued)) => {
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

    pub(in crate::app) fn desktop_rows_match(
        &self,
        rows: impl Iterator<Item = (EntityId, DesktopStatus)>,
    ) -> bool {
        !self.desktop_labels_dirty
            && self
                .desktop_sessions
                .iter()
                .map(|session| (session.instance, session.status))
                .eq(rows)
    }

    pub(in crate::app) fn desktop_instances(&self) -> impl Iterator<Item = EntityId> + '_ {
        self.desktop_sessions.iter().map(|session| session.instance)
    }

    pub(in crate::app) fn set_desktop_sessions(
        &mut self,
        mut sessions: Vec<DesktopSession>,
        context: impl Fn(usize) -> Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let same_sessions = self
            .desktop_instances()
            .eq(sessions.iter().map(|row| row.instance));
        if same_sessions && !self.desktop_labels_dirty {
            for (row, updated) in self.desktop_sessions.iter_mut().zip(sessions) {
                row.status = updated.status;
            }
        } else {
            distinguish_desktops(&mut sessions, context);
            self.desktop_labels_dirty = false;
            let previous = std::mem::replace(&mut self.desktop_sessions, sessions);
            if !same_sessions {
                self.reconcile_desktop_switcher(&previous, window, cx);
            }
        }
        cx.notify();
    }

    fn reconcile_desktop_switcher(
        &mut self,
        previous: &[DesktopSession],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.menu_page == menu::Page::Sessions && self.menu.is_some() {
            if self.can_switch_desktop() {
                self.reconcile_session_rows(previous);
            } else {
                // A background window closing must not redirect the next key to the desktop.
                self.close_menu_to_trigger(window, cx);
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
                .focus(window, cx);
        }
    }

    fn reconcile_session_rows(&mut self, previous: &[DesktopSession]) {
        let position = |old: &DesktopSession| {
            self.desktop_sessions
                .iter()
                .position(|row| row.pane == old.pane)
        };
        let selected = previous.get(self.menu_index);
        let index = selected
            .and_then(position)
            .unwrap_or_else(|| self.current_session_row());

        self.restore_menu_scroll(
            previous,
            self.desktop_sessions.len(),
            ROW_HEIGHT,
            Some((self.menu_index, index)),
            position,
        );

        if selected.is_some_and(|old| old.instance == self.desktop_sessions[index].instance) {
            // The same desktop moved. Keep the activation pending until key-up.
            self.menu_index = index;
        } else {
            self.set_menu_highlight(menu::Page::Sessions, index);
        }
    }

    pub(super) fn can_switch_desktop(&self) -> bool {
        self.desktop_sessions.len() > 1
    }

    pub(super) fn next_session_row(&self, event: &gpui::KeyDownEvent) -> Option<usize> {
        let count = self.desktop_sessions.len();
        let key = event.keystroke.key.as_str();
        // Arrows and Tab cycle like other menus. Page keys stop at the ends.
        if matches!(key, "up" | "down" | "tab") {
            return ui::popup::next_index(event, self.menu_index, &vec![true; count]);
        }
        let page = (f32::from(self.menu_scroll.bounds().size.height) / ROW_HEIGHT) as usize;
        ui::list_destination(key, Some(self.menu_index), count, page)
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
        if !self.menu_accepts_activation(window)
            || self.menu_page != menu::Page::Sessions
            || !self.fullscreen
            || !self.desktop_instances().any(|id| id == to)
        {
            return;
        }
        let from = cx.entity_id();
        if from == to {
            self.finish_menu_selection(window, cx);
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
                        .id(("rdp-session", instance))
                        .tooltip(ui::hint(format!("{}\n{}", session.title, session.target)))
                        .h(px(ROW_HEIGHT))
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
                        .on_mouse_move(ui::popup::select_on_hover(cx, move |this, _, cx| {
                            this.hover_menu_item(index, cx);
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

#[cfg(all(test, target_os = "linux"))]
#[gpui::test]
fn fullscreen_desktop_labels_distinguish_same_named_groups_and_tunnels(
    app: &mut gpui::TestAppContext,
) {
    use crate::app::workspace::test_support::workspace;
    use rustterm::config::{AppConfig, Group, Profile, SshConfig};

    let east = Group::new("East");
    let west = Group::new("West");
    let mut prod = Group::new("Production");
    prod.parent = Some(east.id);
    let mut other = Group::new("Production");
    other.parent = Some(west.id);
    let mut test = Group::new("Test");
    test.parent = Some(east.id);
    let blue = Profile::ssh("Blue", SshConfig::default());
    let green = Profile::ssh("Green", SshConfig::default());
    let desktop = |name: &str, group, ssh_profile| {
        let mut profile = Profile::rdp(
            name,
            RdpConfig {
                host: "127.0.0.1".into(),
                username: "user".into(),
                ssh_profile,
                ..Default::default()
            },
        );
        profile.group = group;
        profile
    };
    let account = |user: &str, domain: &str, port: u16| {
        Profile::rdp(
            "Shared",
            RdpConfig {
                host: "127.0.0.1".into(),
                username: user.into(),
                domain: Some(domain.into()),
                port,
                ..Default::default()
            },
        )
    };
    let profiles = [
        desktop("Desktop", Some(prod.id), None),
        desktop("Desktop", Some(other.id), None),
        desktop("Desktop", Some(test.id), None),
        desktop("Lab", None, Some(blue.id)),
        desktop("Office", Some(east.id), None),
        account("support", "East", 3389),
        account("support", "West", 3389),
        account("operator", "West", 3389),
        account("support", "West", 3390),
        desktop("Lab", None, Some(green.id)),
    ];
    let config = AppConfig {
        profiles: vec![blue, green],
        groups: vec![east, west, prod, other, test],
        ..Default::default()
    };
    let (_dir, ws, ref mut cx) = workspace(app, config);
    let current = ws.update_in(cx, |ws, window, cx| {
        window.activate_window();
        let views = profiles.each_ref().map(|profile| {
            let view = ws.open_test_desktop(profile, None, window, cx);
            view.update(cx, |view, _| view.simulate_desktop())(1, 255);
            view
        });
        window.toggle_fullscreen();
        cx.notify();
        views.last().unwrap().clone()
    });
    cx.run_until_parked();
    current.read_with(cx, |view, _| {
        let (_, titles) = view.desktop_titles();
        assert_eq!(
            titles,
            [
                "East / Production · Desktop",
                "West / Production · Desktop",
                "Test · Desktop",
                "Blue · Lab",
                "Office",
                r"East\support · Shared",
                r"West\support@127.0.0.1:3389 · Shared",
                "operator · Shared",
                "127.0.0.1:3390 · Shared",
                "Green · Lab",
            ]
        );
        assert_eq!(view.fullscreen_title().as_ref(), "Green · Lab");
    });
    // A saved name may already include the group or tunnel prefix.
    let added = ws.update_in(cx, |ws, window, cx| {
        let view = ws.open_test_desktop(&desktop("Blue · Lab", None, None), None, window, cx);
        view.update(cx, |view, _| view.simulate_desktop())(1, 255);
        cx.notify();
        view
    });
    cx.run_until_parked();
    added.read_with(cx, |view, _| {
        let (_, titles) = view.desktop_titles();
        assert_eq!(titles.len(), profiles.len() + 1);
        assert_eq!(view.fullscreen_title().as_ref(), "Blue · Lab");
        assert_eq!(
            titles.iter().collect::<BTreeSet<_>>().len(),
            titles.len(),
            "{titles:?}"
        );
    });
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
