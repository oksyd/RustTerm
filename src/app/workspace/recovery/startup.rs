//! Allocate the final layout once. Starting a session replaces just its own
//! pending view, even when its tab has moved or the original window has closed.
use super::*;
use crate::app::pane::{PendingSession, PendingState};
use crate::app::workspace::connections::{self, Login};

const MAX_STARTING: usize = 3;

pub(super) struct Restore {
    pending: Vec<usize>,
    starting: Vec<usize>,
    pub(super) total: usize,
    _worker: gpui::Task<()>,
}

impl Restore {
    pub(super) fn done(&self) -> usize {
        self.total
            .saturating_sub(self.pending.len() + self.starting.len())
    }
}

impl SavedLogin {
    fn for_profile(profile: &Profile, profiles: &[Profile]) -> Option<Self> {
        let tunnel = match profile.connection.ssh_profile() {
            Some(id) => Some(
                profiles
                    .iter()
                    .find(|route| route.id == id && matches!(route.connection, Connection::Ssh(_)))?
                    .clone(),
            ),
            None => None,
        };
        let ready = connections::no_login_form(&profile.connection)
            || connections::can_connect_with_saved_credentials(profile, tunnel.as_ref())
            || (matches!(profile.connection, Connection::Ssh(_))
                && reconnect_credential(&profile.connection).is_some());
        ready.then(|| Self {
            target: ReconnectCredential::for_profile(profile),
            tunnel: tunnel.map(|route| {
                let credential = ReconnectCredential::for_profile(&route);
                (route, credential)
            }),
        })
    }
}

impl Workspace {
    pub(in crate::app::workspace) fn restore_saved_workspace(
        &mut self,
        requested: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.start_reconnect_worker(cx);
        if !requested || !self.config.settings.restore_workspace || self.local.snapshot.is_empty() {
            return false;
        }
        let mut snapshot = self.local.snapshot.clone();
        let mut skipped = SkippedPanes::default();
        let panes = skipped.resolve(snapshot.panes.drain(..), &self.config.profiles);
        if let Some(message) = skipped.message() {
            self.notices
                .report_in(window, NoticeSource::Workspace, message);
        }
        let mut mapping = HashMap::new();
        for pane in panes {
            let id = self.id();
            self.install_pending(id, pane.profile, pane.position, cx);
            mapping.insert(pane.index, id);
        }
        if mapping.is_empty() {
            // A changed local launch command must not run as the fallback profile.
            return true;
        }
        self.restore_layout(snapshot, &mapping, window, cx);
        let pending: Vec<_> = self
            .all_tabs()
            .flat_map(|tab| tab.layout.pane_ids())
            .collect();
        self.enqueue_restore(pending, cx);
        true
    }

    pub(super) fn install_pending(
        &mut self,
        id: usize,
        profile: Profile,
        position: PanePosition,
        cx: &mut Context<Self>,
    ) {
        self.session_names
            .assign(id, &profile, position.ssh_session);
        let name = self.session_names.name(id, &profile.name);
        self.pane_profiles.bind(id, profile, &self.config.profiles);
        let view = cx.new(|cx| PendingSession::new(id, name, position, cx));
        self.install_pane(id, Pane::Pending(view), cx);
    }

    pub(super) fn enqueue_restore(&mut self, pending: Vec<usize>, cx: &mut Context<Self>) {
        if let Some(restore) = self.recovery.restoring.as_mut() {
            restore.total += pending.len();
            restore.pending.extend(pending);
            return;
        }
        self.recovery.restoring = Some(Restore {
            total: pending.len(),
            pending,
            starting: Vec::new(),
            _worker: cx.spawn(async move |owner, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(40))
                        .await;
                    if !Self::update_primary(&owner, cx, Self::advance_restore).unwrap_or(false) {
                        break;
                    }
                }
            }),
        });
    }

    // Re-evaluate on each turn so a tab the user just selected goes first.
    fn startup_priority(&self, id: usize, foreground: gpui::AnyWindowHandle) -> Option<u8> {
        let window = self.pane_window(id)?;
        let host = self.host_by_id(window.window_id())?;
        if host.state.prompts.is_busy() {
            return None;
        }
        Some(if host.focused() == id {
            u8::from(window != foreground)
        } else if host.visible_ids().any(|visible| visible == id) {
            2
        } else {
            3
        })
    }

    pub(super) fn advance_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.closing {
            self.recovery.restoring = None;
            return false;
        }
        if self.lock_screen.locked {
            return self.recovery.restoring.is_some();
        }
        let Some(mut restore) = self.recovery.restoring.take() else {
            return false;
        };
        restore.starting.retain(|id| {
            self.panes
                .get(id)
                .is_some_and(|pane| pane.is_connecting(cx))
                && !self.awaiting_verification(*id, cx)
        });
        restore.pending.retain(|id| matches!(self.panes.get(id), Some(Pane::Pending(view)) if view.read(cx).scheduled()));
        let foreground = cx
            .active_window()
            .filter(|handle| self.host_by_id(handle.window_id()).is_some())
            .unwrap_or(self.primary.state.handle);
        if restore.starting.len() < MAX_STARTING
            && let Some((index, _)) = restore
                .pending
                .iter()
                .enumerate()
                .filter_map(|(index, &id)| {
                    self.startup_priority(id, foreground)
                        .map(|priority| (index, priority))
                })
                .min_by_key(|(_, priority)| *priority)
        {
            let id = restore.pending.remove(index);
            self.start_pending(id, window, cx);
            if self
                .panes
                .get(&id)
                .is_some_and(|pane| pane.is_connecting(cx))
            {
                restore.starting.push(id);
            }
            cx.notify();
        }
        // Once a live view is mounted it owns its own connection progress.
        if restore.pending.is_empty()
            && !restore
                .starting
                .iter()
                .any(|id| matches!(self.panes.get(id), Some(Pane::Pending(_))))
        {
            cx.notify();
            return false;
        }
        self.recovery.restoring = Some(restore);
        true
    }

    fn start_pending(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Pane::Pending(view)) = self.panes.get(&id) else {
            return;
        };
        let Some(profile) = self.profile_for_pane(id, cx) else {
            PendingSession::transition(view, PendingState::Stopped, cx);
            self.reject_changed_target(id, cx);
            return;
        };
        if let Connection::Rdp(config) = &profile.connection
            && let Err(error) = rustterm::rdp::check_support(config)
        {
            PendingSession::transition(view, PendingState::Stopped, cx);
            self.notices
                .report(NoticeSource::Session(id), Message::from_error(error));
            return;
        }
        let Some(login) = SavedLogin::for_profile(&profile, &self.config.profiles) else {
            PendingSession::transition(view, PendingState::Login, cx);
            return;
        };
        if !login.needs_store() && self.pane_window(id) == Some(window.window_handle()) {
            self.finish_startup(id, profile, login.load().ok(), window, cx);
            return;
        }
        let load = cx.background_executor().spawn(async move { login.load() });
        let task = cx.spawn(async move |owner, cx| {
            let result = load.await;
            let Ok(Some(host)) = owner.read_with(cx, |ws, _| ws.pane_window(id)) else {
                return;
            };
            let _ = Self::update_host(&owner, host, cx, |ws, window, cx| {
                ws.finish_startup(id, profile, result.ok(), window, cx);
                cx.notify();
            });
        });
        PendingSession::transition(view, PendingState::Preparing { _task: task }, cx);
    }

    fn finish_startup(
        &mut self,
        id: usize,
        profile: Profile,
        login: Option<Login>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Pane::Pending(view)) = self.panes.get(&id) else {
            return;
        };
        if !view.read(cx).scheduled() || self.closing {
            return;
        }
        let route = login
            .as_ref()
            .and_then(|login| login.tunnel.as_ref().map(|(route, _)| route));
        let Some(current) = self
            .current_launch(id, &profile, route, cx)
            .filter(|_| !self.lock_screen.locked)
        else {
            PendingSession::transition(view, PendingState::Stopped, cx);
            self.reject_changed_target(id, cx);
            return;
        };
        if let Some(login) = login.filter(|login| login.ready_for(&current)) {
            self.launch_restored(current, id, login, window, cx);
        } else {
            PendingSession::transition(view, PendingState::Login, cx);
        }
    }

    pub(super) fn stop_restore(&mut self, cx: &mut Context<Self>) {
        self.recovery.restoring = None;
        for pane in self.panes.values() {
            if let Pane::Pending(view) = pane
                && view.read(cx).scheduled()
            {
                PendingSession::transition(view, PendingState::Stopped, cx);
            }
        }
    }
}
