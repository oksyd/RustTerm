use super::Workspace;
use crate::app::workspace::NoticeSource;
use crate::app::{
    docker_view::{DockerEvent, DockerView},
    pane::{Pane, SessionTool},
};
use gpui::{App, AppContext, Context, Entity, Subscription, Window};
use rustterm::{config::Uuid, docker::DockerClient};
use std::collections::HashMap;

struct Monitor {
    view: Entity<DockerView>,
    _subscription: Subscription,
}

#[derive(Default)]
pub(super) struct Dockers {
    monitors: HashMap<usize, Option<Monitor>>,
    consoles: HashMap<usize, ConsoleLaunch>,
}

impl Workspace {
    pub(super) fn container_resource_source(&self, pane: usize) -> Option<(DockerClient, String)> {
        let launch = self.docker.consoles.get(&pane)?;
        Some((launch.client.clone(), launch.id.clone()))
    }
    fn docker_target(&self, pane: usize, cx: &App) -> Option<(Uuid, Option<DockerClient>)> {
        let Pane::Terminal(terminal) = self.panes.get(&pane)? else {
            return None;
        };
        let session = terminal.read(cx).resource_session()?;
        Some((session.id(), session.docker()))
    }

    pub(super) fn docker_view(&self, pane: usize) -> Option<&Entity<DockerView>> {
        self.docker
            .monitors
            .get(&pane)?
            .as_ref()
            .map(|monitor| &monitor.view)
    }

    fn create_docker_view(
        &mut self,
        pane: usize,
        session: Uuid,
        client: DockerClient,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Pane::Terminal(terminal)) = self.panes.get(&pane) else {
            return;
        };
        let view = cx.new(|cx| {
            DockerView::new(
                session,
                terminal.clone(),
                client,
                self.resources.registry.clone(),
                self.host_state(window).clone(),
                cx,
            )
        });
        let subscription = Self::subscribe_hosted(
            move |ws| ws.pane_window(pane),
            &view,
            cx,
            move |this, entity, event, window, cx| {
                if this.docker_view(pane) != Some(entity) {
                    return;
                }
                if let DockerEvent::Console {
                    client,
                    id,
                    name,
                    shell,
                } = event
                {
                    this.open_container(
                        client.clone(),
                        id.clone(),
                        name.clone(),
                        *shell,
                        pane,
                        window,
                        cx,
                    );
                }
                if matches!(event, DockerEvent::Close) && pane == this.window_focus(window) {
                    this.close_utility_panel(window, cx);
                }
            },
        );
        self.docker.monitors.insert(
            pane,
            Some(Monitor {
                view,
                _subscription: subscription,
            }),
        );
    }

    pub(super) fn sync_docker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.docker
            .consoles
            .retain(|id, _| self.panes.contains_key(id));
        let panes: Vec<_> = self.docker.monitors.keys().copied().collect();
        for pane in panes {
            if !self.panes.contains_key(&pane)
                || !self.pane_profiles.get(&pane).is_some_and(|profile| {
                    matches!(profile.connection, rustterm::config::Connection::Ssh(_))
                })
            {
                if let Some(Some(monitor)) = self.docker.monitors.remove(&pane) {
                    monitor.view.update(cx, |view, cx| view.close(cx));
                }
                continue;
            }
            let target = self.docker_target(pane, cx);
            if self
                .pane_window(pane)
                .is_some_and(|host| host != window.window_handle())
            {
                continue;
            }
            let selected = self.window_dock(window).tool_for(pane) == Some(SessionTool::Docker);
            let replacing_focused = target.as_ref().is_some_and(|(session, _)| {
                pane == self.window_focus(window)
                    && selected
                    && self.docker_view(pane).is_some_and(|view| {
                        view.read(cx).session_id() != *session
                            && view.read(cx).owns_focus(window, cx)
                    })
            });
            if let Some((session, client)) = target.as_ref() {
                if self
                    .docker_view(pane)
                    .is_some_and(|view| view.read(cx).session_id() != *session)
                    && let Some(Some(monitor)) = self.docker.monitors.insert(pane, None)
                {
                    monitor.view.update(cx, |view, cx| view.close(cx));
                }
                if selected
                    && self.docker_view(pane).is_none()
                    && let Some(client) = client
                {
                    self.create_docker_view(pane, *session, client.clone(), window, cx);
                }
            }
            if let Some(view) = self.docker_view(pane) {
                let active = pane == self.window_focus(window)
                    && selected
                    && target.is_some()
                    && !self.lock_screen.locked
                    && !self.closing;
                view.update(cx, |view, cx| view.set_active(active, cx));
            }
            if replacing_focused
                && !self.lock_screen.locked
                && self.modal_in(window).is_none()
                && !self.ui_for(window).palette.is_open()
                && !self.host_state(window).prompts.is_busy()
            {
                self.focus_active_tool(window, cx);
            }
        }
    }

    pub(super) fn bind_docker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.window_focus(window);
        self.docker.monitors.entry(pane).or_insert(None);
        self.sync_docker(window, cx);
        cx.notify();
    }

    pub(super) fn active_docker(&self, window: &Window) -> Option<Entity<DockerView>> {
        (self.window_dock(window).tool_for(self.window_focus(window)) == Some(SessionTool::Docker))
            .then(|| self.docker_view(self.window_focus(window)).cloned())
            .flatten()
    }
}

#[derive(Clone)]
struct ConsoleLaunch {
    client: DockerClient,
    id: String,
    shell: rustterm::docker::Shell,
}
impl Workspace {
    #[allow(clippy::too_many_arguments)]
    fn open_container(
        &mut self,
        client: DockerClient,
        container: String,
        name: String,
        shell: rustterm::docker::Shell,
        parent: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.lock_screen.locked
            || self.closing
            || self.modal_in(window).is_some()
            || self.host_state(window).prompts.is_busy()
        {
            return;
        }
        let Some(Pane::Terminal(host)) = self.panes.get(&parent) else {
            return;
        };
        let title = format!("{name} · {}", host.read(cx).display_name());
        let launch = ConsoleLaunch {
            client,
            id: container,
            shell,
        };
        let session = rustterm::session::Session::spawn_container(
            launch.client.clone(),
            launch.id.clone(),
            shell,
            80,
            24,
            self.config.settings.history_lines,
        );
        let host = host.clone();
        let id = self.id();
        let view = cx.new(|cx| {
            let mut view = crate::app::terminal_view::TerminalView::new(
                id,
                title.clone(),
                session,
                &self.config.settings,
                self.host_state(window).clone(),
                window,
                cx,
            );
            view.set_container(title.clone(), host.read(cx));
            view
        });
        self.install_pane(id, Pane::Terminal(view), cx);
        self.docker.consoles.insert(id, launch);
        self.open_hosted_tab(id, title, window, cx);
        // No saved connection profile: recovery must never reopen a container console as a host shell.
    }
    pub(super) fn reconnect_container(&mut self, id: usize, cx: &mut Context<Self>) -> bool {
        let Some(launch) = self.docker.consoles.get(&id) else {
            return false;
        };
        match rustterm::session::Session::spawn_container(
            launch.client.clone(),
            launch.id.clone(),
            launch.shell,
            80,
            24,
            self.config.settings.history_lines,
        ) {
            Ok(session) => {
                if let Some(Pane::Terminal(view)) = self.panes.get(&id) {
                    view.update(cx, |view, cx| view.reconnect(session, cx));
                }
            }
            Err(error) => self.notices.report(
                NoticeSource::Session(id),
                rustterm::i18n::Message::from_error(error),
            ),
        }
        cx.notify();
        true
    }
}

#[cfg(all(test, target_os = "linux"))]
#[gpui::test]
fn console_paste_names_the_container_and_the_actual_ssh_peer(app: &mut gpui::TestAppContext) {
    let (dir, owner, cx) = super::test_support::workspace(app, Default::default());
    let (_server, _docker) = super::test_support::open_docker(&owner, dir.path(), cx);
    owner.update_in(cx, |ws, window, cx| {
        let id = ws.window_focus(window);
        let (_, Some(client)) = ws.docker_target(id, cx).unwrap() else {
            panic!()
        };
        let Some(Pane::Terminal(parent)) = ws.panes.get(&id) else {
            panic!()
        };
        let host = parent.read(cx).operation_target();
        ws.open_container(
            client,
            "abc".into(),
            "backend".into(),
            rustterm::docker::Shell::Sh,
            id,
            window,
            cx,
        );
        let Some(Pane::Terminal(console)) = ws.panes.get(&ws.window_focus(window)) else {
            panic!()
        };
        assert!(console.read(cx).is_container());
        assert_eq!(
            console.read(cx).operation_target(),
            format!("backend · {host}")
        );
    });
}
