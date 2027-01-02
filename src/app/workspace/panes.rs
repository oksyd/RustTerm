use crate::app::workspace::NoticeSource;
mod pve;
use super::{Reconnect, Tab, Workspace};
use crate::app::database_view::{DatabaseLaunch, DatabaseView};
use crate::app::elasticsearch_view::{ElasticsearchLaunch, ElasticsearchView};
use crate::app::file_transfer::{FileTransferEvent, FileTransferView};
use crate::app::layout::{Axis, PaneNode};
use crate::app::pane::{Pane, PaneEvent, SessionTool};
use crate::app::rdp_view::{RdpLaunch, RdpView};
use crate::app::redis_view::{RedisLaunch, RedisView};
use crate::app::terminal_view::TerminalView;
use gpui::prelude::*;
use gpui::{App, Context, Entity, Window};
use rustterm::config::{Connection, LocalConfig, Profile, RdpViewState, SqlEngine, VpnGateway};
use rustterm::i18n::messages as i18n_key;
use rustterm::i18n::{Message, tr};
use rustterm::session::{LocalOptions, Session};
use std::collections::HashMap;

use super::layout::split_ratio;

/// Reserve the identity before starting a connection so that every challenge,
/// including an SSH tunnel challenge, belongs to its final session.
#[derive(Clone, Copy)]
pub(super) struct PaneSlot {
    pub(super) id: usize,
    placement: Placement,
}

#[derive(Clone, Copy)]
enum Placement {
    New(Option<(usize, Axis)>),
    Existing,
}

impl PaneSlot {
    pub(super) fn target(self) -> Option<usize> {
        match self.placement {
            Placement::Existing => Some(self.id),
            Placement::New(split) => split.map(|(target, _)| target),
        }
    }
}

enum ReconnectFocus {
    Pane,
    Detached(gpui::AnyWindowHandle),
    Tool,
    Preserve,
}

impl Workspace {
    pub(super) fn rehost_pane(
        &mut self,
        id: usize,
        state: &crate::app::interaction::WindowState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(pane) = self.panes.get(&id) else {
            return;
        };
        pane.rehost(state, window, cx);
        if let Some(files) = self.panes.files(id) {
            files.update(cx, |view, cx| view.rehost(&state.prompts, window, cx));
        }
        if let Some(commands) = self.panes.mounted(id).and_then(|entry| entry.commands()) {
            commands.update(cx, |view, cx| view.rehost(window, cx));
        }
        self.rehost_monitors(id, state, cx);
    }

    fn pane_subscription<V: gpui::EventEmitter<PaneEvent> + 'static>(
        id: usize,
        view: &Entity<V>,
        cx: &mut Context<Self>,
    ) -> gpui::Subscription {
        Self::subscribe_hosted(
            move |ws| ws.pane_window(id),
            view,
            cx,
            move |ws, _, event, window, cx| {
                if matches!(
                    event,
                    PaneEvent::Tool(_)
                        | PaneEvent::Split(_)
                        | PaneEvent::NextPane
                        | PaneEvent::Zoom
                ) && ws.window_focus(window) != id
                {
                    return;
                }
                if matches!(event, PaneEvent::ConnectionReady) {
                    ws.session_ready(id, window, cx);
                }
                if matches!(event, PaneEvent::Activity | PaneEvent::ConnectionReady)
                    && let Some(entry) = ws.panes.mounted_mut(id)
                {
                    let state = entry.pane.diagnostic_state(cx);
                    if entry.diagnostic.replace(state) != Some(state) {
                        ws.primary.state.record(state, id);
                    }
                }
                ws.pane_event(event, window, cx)
            },
        )
    }

    fn session_ready(&mut self, id: usize, window: &Window, cx: &App) {
        let foreground = self.window_focus(window) == id
            && self.host_state(window).content_visible()
            && crate::app::connection_progress::animations_allowed(window, cx);
        if let Some(attempt) = self
            .panes
            .mounted_mut(id)
            .and_then(|entry| entry.ui.attempt.as_mut())
        {
            attempt.session_ready(foreground, cx.background_executor().now());
        }
    }

    // A pane's lifetime is independent of its window. Subscribe once per instance.
    pub(super) fn install_pane(&mut self, id: usize, pane: Pane, cx: &mut Context<Self>) {
        let subscription = match &pane {
            Pane::Pending(view) => Self::pane_subscription(id, view, cx),
            Pane::Terminal(view) => Self::pane_subscription(id, view, cx),
            Pane::Pve(view) => Self::pane_subscription(id, view, cx),
            Pane::PveConsole(view) => Self::pane_subscription(id, view, cx),
            Pane::Elasticsearch(view) => Self::pane_subscription(id, view, cx),
            Pane::Redis(view) => Self::pane_subscription(id, view, cx),
            Pane::Database(view) => Self::pane_subscription(id, view, cx),
            Pane::Rdp(view) => Self::pane_subscription(id, view, cx),
        };
        if let Some(previous) = self.panes.install(id, pane, subscription) {
            if let Pane::Pending(pending) = &previous {
                self.apply_restored_position(id, &pending.read(cx).position.clone(), cx);
            }
            self.close_removed_pane(id, previous, cx);
        }
    }

    pub(super) fn sync_desktop_sessions(&self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.window_focus(window);
        let Some(Pane::Rdp(current)) = self.panes.get(&focused) else {
            return;
        };
        let host = window.window_handle().window_id();
        let now = std::time::Instant::now();
        let desktops = || {
            self.hosted_tabs()
                .flat_map(|(owner, tab)| tab.layout.pane_ids().map(move |id| (owner, id)))
                .filter_map(|(owner, id)| {
                    let Pane::Rdp(view) = self.panes.get(&id)? else {
                        return None;
                    };
                    let desktop = view.read(cx);
                    desktop.has_desktop().then(|| {
                        let status =
                            desktop.desktop_status(owner != host, self.recovery.progress(id, now));
                        (view, status)
                    })
                })
        };
        if current
            .read(cx)
            .desktop_rows_match(desktops().map(|(view, status)| (view.entity_id(), status)))
        {
            return;
        }
        let sessions = desktops()
            .map(|(view, status)| view.read(cx).desktop_session(view.entity_id(), status))
            .collect();
        current.update(cx, |view, cx| {
            let groups = std::cell::OnceCell::new();
            view.set_desktop_sessions(
                sessions,
                |pane| {
                    let groups = groups
                        .get_or_init(|| self.config.groups.iter().map(|g| (g.id, g)).collect());
                    self.desktop_labels(pane, groups)
                },
                window,
                cx,
            )
        });
    }

    fn desktop_labels(
        &self,
        pane: usize,
        groups: &HashMap<rustterm::config::Uuid, &rustterm::config::Group>,
    ) -> Vec<String> {
        use super::connection_labels::{display_authority, host};
        use crate::app::ui::display_name;

        let Some(profile) = self.pane_profiles.get(&pane) else {
            return Vec::new();
        };
        let Connection::Rdp(rdp) = &profile.connection else {
            return Vec::new();
        };
        let mut labels = Vec::new();
        let mut parent = profile.group;
        let mut path = String::new();
        while let Some(group) = parent.and_then(|id| groups.get(&id)) {
            path = if path.is_empty() {
                group.name.clone()
            } else {
                format!("{} / {path}", group.name)
            };
            labels.push(display_name(&path));
            parent = group.parent;
        }
        // Keep the original route if a saved tunnel was edited or deleted.
        let tunnel = self.pane_profiles.ssh_login(pane);
        if let Some((id, ssh)) = tunnel {
            if let Some(saved) = self.config.profiles.iter().find(|p| p.id == id)
                && matches!(&saved.connection, Connection::Ssh(s) if ssh.same_auth_identity(s))
            {
                labels.push(display_name(&saved.name));
            }
            labels.push(display_name(&host(&ssh.host, ssh.port)));
        }
        if let Some(vpn) = tunnel
            .and_then(|(_, ssh)| ssh.vpn.as_ref())
            .or(rdp.vpn.as_ref())
        {
            labels.push(display_name(display_authority(match vpn {
                VpnGateway::AnyConnect(gateway) => &gateway.url,
                VpnGateway::WireGuard(gateway) => &gateway.endpoint,
                VpnGateway::Proxy(gateway) => &gateway.endpoint,
            })));
        }
        if let Some(gateway) = &rdp.gateway {
            labels.push(display_name(display_authority(gateway)));
        }
        labels.push(display_name(&host(&rdp.host, rdp.port)));
        if !rdp.username.is_empty() {
            labels.push(display_name(&rdp.username));
            let account = crate::app::route_labels::rdp_account(rdp);
            if account != rdp.username {
                labels.push(display_name(&account));
            }
        }
        labels
    }

    fn switch_fullscreen_desktop(
        &mut self,
        from: gpui::EntityId,
        to: gpui::EntityId,
        lock_epoch: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !window.is_fullscreen()
            || !window.is_window_active()
            || self.modal_in(window).is_some()
            || self.ui_for(window).palette.is_open()
            || self.active_authentication(window, cx).is_some()
            || self.host_state(window).prompts.is_busy()
            || self.primary.state.prompts.lock_epoch() != lock_epoch
        {
            return;
        }
        let focused = self.window_focus(window);
        let Some(Pane::Rdp(source)) = self.panes.get(&focused) else {
            return;
        };
        if source.entity_id() != from || !source.read(cx).has_desktop() || from == to {
            return;
        }
        let Some((destination, target)) = self.panes.iter().find_map(|(&id, pane)| match pane {
            Pane::Rdp(view) if view.entity_id() == to && view.read(cx).has_desktop() => {
                Some((id, view))
            }
            _ => None,
        }) else {
            return;
        };
        if self.pane_window(destination) != Some(window.window_handle()) {
            // Each window keeps its own full-screen state and connection bar position.
            self.focus_pane(destination, window, cx);
            return;
        }
        target.update(cx, |view, cx| view.activate_from_switcher(source, cx));
        self.focus_pane(destination, window, cx);
    }

    pub(super) fn session_directory(
        &self,
        id: usize,
        connection: &Connection,
        cx: &App,
    ) -> Option<String> {
        let path = match (connection, self.panes.get(&id)?) {
            (Connection::Local(_), Pane::Pending(view)) => view.read(cx).position.directory.clone(),
            (Connection::Local(_), Pane::Terminal(view)) => view.read(cx).reconnect_directory(),
            (Connection::Ssh(_), Pane::Terminal(view)) => view.read(cx).live_ssh_directory(),
            _ => None,
        }?;
        Some(crate::app::ui::escaped_name(&path).into_owned())
    }

    pub(super) fn original_name_if_aliased(&self, id: usize) -> Option<String> {
        self.session_names.alias(id)?;
        let profile = self.pane_profiles.get(&id)?;
        Some(self.session_names.original(id, &profile.name))
    }

    pub(super) fn pane_display_name(&self, id: usize) -> Option<String> {
        let profile = self.pane_profiles.get(&id)?;
        Some(self.session_names.name(id, &profile.name))
    }

    pub(super) fn refresh_session_name(&self, id: usize, cx: &mut Context<Self>) {
        if let Some(Pane::Terminal(view)) = self.panes.get(&id)
            && let Some(profile) = self.pane_profiles.get(&id)
        {
            // The view receives display metadata; the saved profile stays intact.
            let mut display = profile.clone();
            display.name = self.session_names.name(id, &profile.name);
            if let Connection::Ssh(display) = &mut display.connection
                && let Some(saved) = self
                    .config
                    .profiles
                    .iter()
                    .find(|saved| saved.id == profile.id)
                && let Connection::Ssh(saved) = &saved.connection
            {
                display.production_protection = saved.production_protection;
            }
            view.update(cx, |view, cx| view.set_profile(&display, cx));
        }
    }

    pub(super) fn profile_for_pane(&self, id: usize, cx: &App) -> Option<Profile> {
        let original = self.pane_profiles.get(&id)?;
        let mut profile = profile_for_launch(original, &self.config.profiles);
        if let Some(Pane::Pending(pending)) = self.panes.get(&id) {
            if self
                .pane_profiles
                .change(id, &self.config.profiles)
                .is_some()
            {
                return None;
            }
            super::recovery::apply_position(&mut profile, &pending.read(cx).position);
        }
        if let Some(Pane::Database(view)) = self.panes.get(&id)
            && let Some((engine, previous)) = original.connection.sql()
        {
            let current = match &mut profile.connection {
                Connection::Mysql(config) if engine == SqlEngine::Mysql => Some(config),
                Connection::ClickHouse(config) if engine == SqlEngine::ClickHouse => Some(config),
                Connection::Postgres(config) if engine == SqlEngine::Postgres => Some(config),
                _ => None,
            };
            if let Some(current) = current
                && current.same_auth_identity(previous)
            {
                current.database = view.read(cx).database().to_owned();
            }
        }
        Some(profile)
    }
    pub(super) fn active_files(&self, window: &Window) -> Option<&Entity<FileTransferView>> {
        let pane = self.window_focus(window);
        (self.window_dock(window).tool_for(pane) == Some(SessionTool::Files))
            .then(|| self.panes.files(pane))
            .flatten()
    }
    pub(super) fn bind_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane_id = self.window_focus(window);
        let previous = self.panes.files(pane_id);
        if let Some(files) = previous.filter(|files| files.read(cx).is_connected()) {
            self.sync_file_directory(pane_id, files, cx);
            cx.notify();
            return;
        }
        let Some(Pane::Terminal(pane)) = self.panes.get(&pane_id) else {
            return;
        };
        let Some(client) = pane.read(cx).sftp_client() else {
            cx.notify();
            return;
        };
        if let Some(files) = previous {
            files.update(cx, |files, cx| files.rebind(client, cx));
            cx.notify();
            return;
        }
        let files = cx.new(|cx| {
            FileTransferView::new(
                client,
                pane.clone(),
                self.host_state(window).prompts.clone(),
                window,
                cx,
            )
        });
        let subscription = Self::subscribe_hosted(
            move |ws| ws.pane_window(pane_id),
            &files,
            cx,
            move |this, source, event, window, cx| {
                if this.panes.files(pane_id) != Some(source) {
                    return;
                }
                if matches!(event, FileTransferEvent::ToggleFollow) {
                    if this.active_tool(pane_id) == Some(SessionTool::Files) {
                        this.follow_terminal_directory(window, cx);
                    }
                    return;
                }
                if matches!(event, FileTransferEvent::Updated) {
                    cx.notify();
                    return;
                }
                if matches!(event, FileTransferEvent::Hide) && this.window_focus(window) == pane_id
                {
                    this.close_utility_panel(window, cx);
                    return;
                }
                if matches!(event, FileTransferEvent::Close) {
                    if let Some(entry) = this.panes.mounted_mut(pane_id) {
                        entry.close_files();
                    }
                    if this.active_tool(pane_id) == Some(SessionTool::Files) {
                        this.close_utility_panel(window, cx);
                    }
                    cx.notify();
                }
            },
        );
        if let Some(entry) = self.panes.mounted_mut(pane_id) {
            entry.bind_files(files, subscription);
        }
        cx.notify();
    }
    pub(super) fn profile_open_action(
        &self,
        profile: &Profile,
        window: &Window,
        cx: &App,
    ) -> ProfileOpen {
        if !matches!(profile.connection, Connection::Ssh(_)) {
            let hosts = std::iter::once((self.primary.state.handle, &self.primary.ui)).chain(
                self.detached
                    .values()
                    .map(|host| (host.state.handle, &host.ui)),
            );
            for (handle, ui) in hosts {
                if let Some(
                    modal @ super::Modal::Auth {
                        profile: pending,
                        saved_target,
                        ..
                    },
                ) = &ui.dialog.modal
                    && pending.id == profile.id
                    && saved_target
                        .as_deref()
                        .unwrap_or(&pending.connection)
                        .same_session_target(&profile.connection)
                    && self.stale_login(modal, cx).is_none()
                {
                    return ProfileOpen::Authenticate(handle.window_id());
                }
            }
        }
        let host = window.window_handle().window_id();
        let (tabs, active) = self.window_tabs(host);
        let local = tabs.get(active).into_iter().chain(
            tabs.iter()
                .enumerate()
                .filter_map(|(i, tab)| (i != active).then_some(tab)),
        );
        let other = self
            .hosted_tabs()
            .filter_map(|(id, tab)| (id != host).then_some(tab));
        let panes = local.chain(other).flat_map(|tab| tab.layout.pane_ids());
        ProfileOpen::resolve(
            profile,
            std::iter::once(self.window_focus(window))
                .chain(panes)
                .filter_map(|id| {
                    let opened = self.pane_profiles.get(&id)?;
                    if opened.id != profile.id
                        || !self.pane_profiles.route_matches(id, &self.config.profiles)
                    {
                        return None;
                    }
                    let pane = self.panes.get(&id)?;
                    if matches!(pane, Pane::Pending(_))
                        && !opened.connection.same_session_target(&profile.connection)
                    {
                        return None;
                    }
                    let running = pane.is_running(cx)
                        || pane.is_connecting(cx)
                        || self.recovery.retry_in_flight(id);
                    Some((id, opened, running))
                }),
        )
    }

    pub(super) fn open_or_focus_profile(
        &mut self,
        profile: Profile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.closing
            || self.primary.state.is_locked()
            || self.modal_in(window).is_some()
            || self.input_composing(window, cx)
            || self.host_state(window).prompts.is_busy()
        {
            return;
        }
        let action = self.profile_open_action(&profile, window, cx);
        self.apply_profile_open(profile, action, window, cx);
    }

    pub(super) fn apply_profile_open(
        &mut self,
        profile: Profile,
        action: ProfileOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let result = match action {
            ProfileOpen::Focus(id) | ProfileOpen::Reconnect(id) => {
                self.switch_session(id, window, cx)
            }
            ProfileOpen::Authenticate(id) => self.reveal_sign_in(id, window, cx),
            ProfileOpen::New | ProfileOpen::AnotherSsh(_) => {
                if self.ui_for(window).palette.is_open() {
                    self.close_palette(window, cx);
                }
                Ok(())
            }
        };
        if !self.finish_navigation(result, window, cx) {
            return false;
        }
        if window.window_handle() == self.primary.state.handle {
            self.sidebar_overlay_requested = false;
        }
        match action {
            ProfileOpen::Authenticate(_) => {}
            ProfileOpen::Focus(_) => self.remember_opened_connection(profile.id, cx),
            ProfileOpen::Reconnect(id) => {
                self.in_pane_window(id, window, cx, move |ws, window, cx| {
                    if ws.profile_open_action(&profile, window, cx) == ProfileOpen::Reconnect(id) {
                        ws.reset_reconnect(id);
                        let target = match ws.panes.get(&id) {
                            Some(Pane::Pending(_) | Pane::Database(_)) => {
                                ws.profile_for_pane(id, cx)
                            }
                            _ => Some(profile),
                        };
                        if let Some(target) = target {
                            ws.open_profile(target, Some(id), window, cx);
                        }
                    }
                });
            }
            ProfileOpen::New | ProfileOpen::AnotherSsh(_) => {
                self.connect_profile(profile, None, window, cx);
            }
        }
        true
    }

    pub(super) fn connect_profile(
        &mut self,
        profile: Profile,
        axis: Option<Axis>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.closing
            || self.primary.state.is_locked()
            || self.modal_in(window).is_some()
            || self.input_composing(window, cx)
            || self.host_state(window).prompts.is_busy()
        {
            return;
        }
        let target = self.window_focus(window);
        if let Some(axis) = axis {
            if self
                .panes
                .get(&target)
                .is_none_or(|pane| pane.input_composing(cx))
            {
                return;
            }
            if let Some(reason) = self.profile_split_disabled(&profile, axis, window, cx) {
                self.notices
                    .report(NoticeSource::Session(target), reason.into());
                cx.notify();
                return;
            }
        }
        if window.window_handle() == self.primary.state.handle {
            self.sidebar_overlay_requested = false;
        }
        self.open_profile_at(profile, None, axis.map(|axis| (target, axis)), window, cx);
    }
    pub(super) fn reserve_pane(
        &mut self,
        reconnect: Option<usize>,
        split: Option<(usize, Axis)>,
    ) -> PaneSlot {
        match reconnect {
            Some(id) => PaneSlot {
                id,
                placement: Placement::Existing,
            },
            None => PaneSlot {
                id: self.id(),
                placement: Placement::New(split),
            },
        }
    }

    fn mount_pane(
        &mut self,
        slot: PaneSlot,
        profile: Profile,
        refocus: ReconnectFocus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match slot.placement {
            Placement::Existing => self.finish_reconnect(slot.id, profile, refocus, window, cx),
            Placement::New(split) => self.place_pane(slot.id, profile, split, window, cx),
        }
    }

    fn split_ssh_directory(&self, slot: PaneSlot, profile: &Profile, cx: &App) -> Option<String> {
        let Placement::New(Some((source, _))) = slot.placement else {
            return None;
        };
        let opened = self.pane_profiles.current(&source)?;
        if profile.id != opened.id || !same_ssh_target(&opened.connection, &profile.connection) {
            return None;
        }
        let Pane::Terminal(view) = self.panes.get(&source)? else {
            return None;
        };
        let view = view.read(cx);
        // A split created from archived output never borrows another run's path.
        view.resource_session()?;
        view.live_ssh_directory()
    }

    pub(super) fn add_session(
        &mut self,
        profile: Profile,
        session: anyhow::Result<Session>,
        slot: PaneSlot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = match &profile.connection {
            Connection::Local(_)
            | Connection::Redis(_)
            | Connection::Pve(_)
            | Connection::Elasticsearch(_)
            | Connection::Rdp(_)
            | Connection::Mysql(_)
            | Connection::Postgres(_)
            | Connection::ClickHouse(_)
            | Connection::Sqlite(_) => profile.name.clone(),
            Connection::Ssh(s) => {
                format!("{} · {}@{}:{}", profile.name, s.username, s.host, s.port)
            }
            Connection::Telnet(telnet) => {
                format!("{} · {}:{}", profile.name, telnet.host, telnet.port)
            }
        };
        let id = slot.id;
        let session = if matches!(slot.placement, Placement::Existing)
            && !matches!(self.panes.get(&id), Some(Pane::Pending(_)))
        {
            let session = match session {
                Ok(session) => session,
                Err(error) => {
                    self.recovery
                        .pause_reconnect(id, Message::from_error(error));
                    cx.notify();
                    return;
                }
            };
            if let Some(Pane::Terminal(pane)) = self.panes.get(&id) {
                let pane = pane.clone();
                let same_target =
                    self.pane_profiles
                        .same_terminal_target(id, &profile, &self.config.profiles);
                // The same terminal and its search field and browser stay mounted.
                // Re-focusing their parent would redirect the next keystroke to the shell.
                let refocus = if same_target {
                    ReconnectFocus::Preserve
                } else {
                    self.reconnect_focus(id, window, cx)
                };
                let directory = (same_target && matches!(profile.connection, Connection::Ssh(_)))
                    .then(|| pane.read(cx).reconnect_directory())
                    .flatten();
                // Keep the disconnected browser until the new SSH transport can provide SFTP.
                // A different route or login must start with a fresh browser.
                if !same_target {
                    self.session_names.set_alias(id, "");
                    if let Some(entry) = self.panes.mounted_mut(id) {
                        entry.ui = Default::default();
                        entry.close_files();
                    }
                }
                pane.update(cx, |pane, cx| {
                    if !same_target {
                        pane.reset_search(cx);
                    }
                    pane.reconnect(session, cx);
                    pane.set_title(title, cx);
                    pane.set_profile(&profile, cx);
                    pane.offer_restore_directory(directory, cx);
                });
                self.finish_reconnect(id, profile, refocus, window, cx);
                return;
            }
            Ok(session)
        } else {
            session
        };
        let refocus = self.reconnect_focus(id, window, cx);
        let directory = self.split_ssh_directory(slot, &profile, cx);
        let entity = cx.new(|cx| {
            let mut pane = TerminalView::new(
                id,
                title,
                session,
                &self.config.settings,
                self.host_state(window).clone(),
                window,
                cx,
            );
            pane.set_profile(&profile, cx);
            if directory.is_some() {
                pane.offer_restore_directory(directory, cx);
            }
            pane
        });
        self.install_pane(id, Pane::Terminal(entity), cx);
        self.mount_pane(slot, profile, refocus, window, cx);
    }
    pub(super) fn add_redis(
        &mut self,
        profile: Profile,
        launch: RedisLaunch,
        slot: PaneSlot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = slot.id;
        let refocus = self.reconnect_focus(id, window, cx);
        if let Some(Pane::Redis(view)) = self.panes.get(&id) {
            view.update(cx, |view, cx| {
                view.reconnect(profile.name.clone(), launch, cx)
            });
            self.finish_reconnect(id, profile, refocus, window, cx);
            return;
        }
        let view = cx.new(|cx| {
            RedisView::new(
                id,
                profile.name.clone(),
                launch,
                self.host_state(window).clone(),
                window,
                cx,
            )
        });
        self.install_pane(id, Pane::Redis(view), cx);
        self.mount_pane(slot, profile, refocus, window, cx);
    }
    pub(super) fn add_elasticsearch(
        &mut self,
        profile: Profile,
        launch: ElasticsearchLaunch,
        slot: PaneSlot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = slot.id;
        let refocus = self.reconnect_focus(id, window, cx);
        let draft = self.panes.get(&id).and_then(|pane| match pane {
            Pane::Elasticsearch(view) => Some(view.read(cx).draft(cx)),
            _ => None,
        });
        let view = cx.new(|cx| {
            ElasticsearchView::new(
                id,
                profile.name.clone(),
                launch,
                self.host_state(window).clone(),
                window,
                cx,
            )
        });
        if let Some(draft) = draft {
            view.update(cx, |view, cx| view.restore_draft(draft, cx));
        }
        self.install_pane(id, Pane::Elasticsearch(view), cx);
        self.mount_pane(slot, profile, refocus, window, cx);
    }
    pub(super) fn add_database(
        &mut self,
        profile: Profile,
        launch: DatabaseLaunch,
        slot: PaneSlot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = slot.id;
        let refocus = self.reconnect_focus(id, window, cx);
        let draft = self.panes.get(&id).and_then(|pane| match pane {
            Pane::Database(view) if view.read(cx).engine() == launch.config.engine() => {
                Some(view.read(cx).draft(cx))
            }
            _ => None,
        });
        let view =
            cx.new(|cx| DatabaseView::new(id, launch, self.host_state(window).clone(), window, cx));
        if let Some(draft) = draft {
            view.update(cx, |view, cx| view.restore_draft(draft, cx));
        }
        self.install_pane(id, Pane::Database(view), cx);
        // Keep the saved identity as the baseline; the view owns its current database.
        let profile = self
            .config
            .profiles
            .iter()
            .find(|saved| saved.id == profile.id)
            .cloned()
            .unwrap_or(profile);
        self.mount_pane(slot, profile, refocus, window, cx);
    }
    pub(super) fn add_rdp(
        &mut self,
        profile: Profile,
        mut launch: RdpLaunch,
        slot: PaneSlot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = slot.id;
        let refocus = self.reconnect_focus(id, window, cx);
        let (preview, audio) = match self.panes.get(&id) {
            Some(Pane::Rdp(previous)) => previous.update(cx, |view, _| {
                launch.view = Some(view.view_state());
                (
                    view.take_desktop_preview(&launch.config),
                    view.session_audio(),
                )
            }),
            _ => Default::default(),
        };
        let view = cx.new(|cx| {
            let mut view = RdpView::new(
                id,
                profile.name.clone(),
                launch,
                audio,
                self.host_state(window).clone(),
                window,
                cx,
            );
            if let Some(preview) = preview {
                view.restore_desktop_preview(preview, cx);
            }
            view
        });
        self.install_pane(id, Pane::Rdp(view), cx);
        self.mount_pane(slot, profile, refocus, window, cx);
    }

    fn reconnect_focus(&self, id: usize, window: &mut Window, cx: &mut App) -> ReconnectFocus {
        if let Some(host) = self
            .tab_host_for_pane(id)
            .and_then(|which| self.detached.get(&which))
        {
            let handle = host.state.handle;
            let focused = super::tab_windows::with_window(handle, window, cx, |window, cx| {
                self.panes
                    .get(&id)
                    .is_some_and(|pane| pane.focus_handle(cx).contains_focused(window, cx))
            })
            .unwrap_or(false);
            return if focused {
                ReconnectFocus::Detached(handle)
            } else {
                ReconnectFocus::Preserve
            };
        }
        if self.primary.focused() != id {
            ReconnectFocus::Preserve
        } else if self.primary.dock.focus.contains_focused(window, cx) {
            ReconnectFocus::Tool
        } else if self
            .panes
            .get(&id)
            .is_some_and(|pane| pane.focus_handle(cx).contains_focused(window, cx))
        {
            ReconnectFocus::Pane
        } else {
            ReconnectFocus::Preserve
        }
    }

    fn finish_reconnect(
        &mut self,
        id: usize,
        profile: Profile,
        refocus: ReconnectFocus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.notices.resolve(NoticeSource::Session(id));
        if let Some(host) = self.pane_window(id) {
            self.notices
                .resolve_in(host.window_id(), NoticeSource::Profile(profile.id));
        }
        // Automatic recovery is initiated by the workspace timer. Replacement views
        // must receive events and paint on the window that owns the session now.
        self.bind_detached_pane(id, window, cx);
        if let ReconnectFocus::Detached(handle) = refocus
            && !self.primary.state.is_locked()
            && self
                .host_by_id(handle.window_id())
                .is_some_and(|host| !host.state.prompts.is_busy())
            && let Some(pane) = self.panes.get(&id)
        {
            // Update the old selection in this window without activating it when
            // automatic recovery completes while the user works elsewhere.
            let _ = super::tab_windows::with_window(handle, window, cx, |window, cx| {
                pane.focus_handle(cx).clone().focus(window, cx);
            });
        }
        for tab in self
            .primary
            .tabs
            .iter_mut()
            .chain(self.detached.values_mut().flat_map(|host| &mut host.tabs))
        {
            if matches!(tab.layout, PaneNode::Leaf(pane_id) if pane_id == id)
                && self
                    .pane_profiles
                    .get(&id)
                    .is_some_and(|previous| tab.title == previous.name)
            {
                tab.title.clone_from(&profile.name);
            }
        }
        self.session_names.assign(id, &profile, None);
        self.pane_profiles.bind(id, profile, &self.config.profiles);
        self.refresh_session_name(id, cx);
        self.regroup_tabs();
        if self.primary.dock.overlay && !self.utility_is_open() {
            self.primary.dock.overlay = false;
        }
        self.sync_visibility(cx);
        if !self.lock_screen.locked && window.window_handle() == self.primary.state.handle {
            self.sync_session_title(window);
            if self.primary.focused() == id
                && self.modal_in(window).is_none()
                && !self.ui_for(window).palette.is_open()
                && self.active_authentication(window, cx).is_none()
                && !self.host_state(window).prompts.is_busy()
                && !self.input_composing(window, cx)
            {
                match refocus {
                    ReconnectFocus::Pane => self.restore_focus(window, cx),
                    ReconnectFocus::Tool if self.utility_is_open() => {
                        self.primary.dock.focus.focus(window, cx)
                    }
                    _ => {}
                }
            }
        }
        cx.notify();
    }
    fn discard_unplaced_pane(
        &mut self,
        id: usize,
        target: usize,
        error: &'static str,
        cx: &mut Context<Self>,
    ) {
        let source = if self.panes.contains_key(&target) {
            NoticeSource::Session(target)
        } else {
            NoticeSource::Workspace
        };
        self.notices.report(source, error.into());
        if let Some(pane) = self.panes.remove(&id) {
            self.close_removed_pane(id, pane, cx);
        }
        cx.notify();
    }

    fn bind_detached_pane(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(host) = self
            .tab_host_for_pane(id)
            .and_then(|host| self.detached.get(&host))
        {
            let handle = host.state.handle;
            if handle == window.window_handle() {
                return;
            }
            let state = host.state.clone();
            let _ = super::tab_windows::with_window(handle, window, cx, |w, cx| {
                self.rehost_pane(id, &state, w, cx);
            });
        }
    }

    fn insert_split(
        &mut self,
        id: usize,
        target: usize,
        axis: Axis,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<usize, &'static str> {
        const CLOSED: &str =
            i18n_key::WORKSPACE_THE_TARGET_PANE_WAS_CLOSED_CHOOSE_A_DESTINATION_AND_CONNECT;
        let host_id = self.tab_host_for_pane(target);
        let secondary = host_id.and_then(|id| self.detached.get(&id));
        let tabs = secondary.map_or(&self.primary.tabs, |host| &host.tabs);
        let tab = tabs
            .iter()
            .position(|tab| tab.layout.contains(target))
            .ok_or(CLOSED)?;
        if tabs[tab].layout.pane_ids().count() >= PaneNode::MAX_PANES {
            return Err(i18n_key::WORKSPACE_A_TAB_CAN_CONTAIN_UP_TO_16_PANES_OPEN_A);
        }
        let area = if let Some(host) = secondary {
            super::tab_windows::with_window(host.state.handle, window, cx, |w, cx| {
                self.session_layout(w, false, cx).area
            })
            .map_err(|_| CLOSED)?
        } else {
            self.primary.ui.area
        };
        let area = self.split_area(secondary.unwrap_or(&self.primary), area);
        let layout = self.fitted_layout(tabs[tab].layout.clone(), area, cx);
        let extent = layout.pane_size(target, area).ok_or(CLOSED)?;
        let ratio = if area == (0., 0.) {
            // Initial local panes are created before the first layout pass.
            0.5
        } else {
            split_ratio(
                axis,
                extent,
                self.panes[&target].minimum_size(cx),
                self.panes[&id].minimum_size(cx),
            )
            .ok_or(i18n_key::REDIS_THIS_PANE_IS_TOO_SMALL_TO_SPLIT_ENLARGE_THE_WINDOW)?
        };
        let split_id = self.id();
        let tabs = host_id
            .and_then(|id| self.detached.get_mut(&id))
            .map_or(&mut self.primary.tabs, |host| &mut host.tabs);
        if !tabs[tab].layout.split(target, id, split_id, axis, ratio) {
            return Err(CLOSED);
        }
        tabs[tab].zoomed = false;
        Ok(tab)
    }

    pub(super) fn open_hosted_tab(
        &mut self,
        pane: usize,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.id();
        self.insert_hosted_tab(
            Tab::single(id, pane, title),
            self.host(window).tabs.len(),
            window,
        );
        self.select_hosted_tab(id, window, cx);
    }

    fn place_pane(
        &mut self,
        id: usize,
        profile: Profile,
        split: Option<(usize, Axis)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let destination = if let Some((target, axis)) = split {
            match self.insert_split(id, target, axis, window, cx) {
                Ok(tab) => Some(tab),
                Err(error) => {
                    self.discard_unplaced_pane(id, target, error, cx);
                    return;
                }
            }
        } else {
            None
        };
        self.notices.resolve_in(
            window.window_handle().window_id(),
            NoticeSource::Profile(profile.id),
        );
        self.remember_opened_connection(profile.id, cx);
        self.session_names.assign(id, &profile, None);
        let title = profile.name.clone();
        self.pane_profiles.bind(id, profile, &self.config.profiles);
        self.refresh_session_name(id, cx);
        if let Some(index) = destination {
            if let Some(host) = self.detached.values_mut().find(|host| host.contains(id)) {
                host.regroup(&self.pane_profiles, false);
                self.bind_detached_pane(id, window, cx);
                self.focus_pane(id, window, cx);
            } else {
                self.primary.tabs[index].focused = id;
                let reveal = self.primary.active != index;
                self.primary.active = index;
                self.primary.regroup(&self.pane_profiles, reveal);
                self.set_active(self.primary.active, window, cx);
            }
        } else {
            self.open_hosted_tab(id, title, window, cx);
        }
        self.primary.state.record("session-created", id);
    }
    pub(super) fn local_session(&self, config: &LocalConfig) -> anyhow::Result<Session> {
        Session::spawn_local(
            LocalOptions {
                shell: config.shell.clone(),
                args: config.args.clone(),
                cwd: config.cwd.clone(),
                env: config.env.clone(),
            },
            80,
            24,
            self.config.settings.history_lines,
        )
    }
    pub(super) fn pane_event(
        &mut self,
        event: &PaneEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if (self.closing || self.lock_screen.locked) && !matches!(event, PaneEvent::Activity) {
            return;
        }
        use crate::app::pane::PaneCommand;
        let layout = match event {
            PaneEvent::Split(axis) => Some(PaneCommand::Split(*axis)),
            PaneEvent::NextPane => Some(PaneCommand::NextPane),
            PaneEvent::Zoom => Some(PaneCommand::Zoom),
            _ => None,
        };
        if let Some(command) = layout
            && !self.action_enabled(super::menus::MenuAction::Session(command), window, cx)
        {
            return;
        }
        match event {
            PaneEvent::CommandFinished(notice) => {
                if matches!(self.panes.get(&notice.pane), Some(Pane::Terminal(_))) {
                    self.acknowledge_command(notice.pane);
                    self.command_notices.push(*notice);
                }
            }
            PaneEvent::RevealRemotePath { index, path, run } => {
                if *index == self.window_focus(window)
                    && matches!(self.panes.get(index), Some(Pane::Terminal(pane)) if pane.read(cx).history_run() == Some(*run))
                {
                    self.open_session_tool(SessionTool::Files, window, cx);
                    if let Some(files) = self.panes.files(*index) {
                        files.update(cx, |files, cx| files.reveal_path(path.clone(), cx));
                    }
                }
            }
            PaneEvent::DirectoryChanged(id) => {
                if *id != self.window_focus(window) || self.active_files(window).is_none() {
                    return;
                }
            }
            PaneEvent::Focused(id) => {
                // A focus event from the previous frame can arrive after a split was hidden.
                if let Some(host) = self.host_by_id_mut(window.window_handle().window_id())
                    && host.visible_ids().any(|visible| visible == *id)
                    && let Some(tab) = host.tabs.get_mut(host.active)
                {
                    if tab.focused != *id {
                        tab.focused = *id;
                        self.sync_session_title(window);
                    }
                    self.acknowledge_command(*id);
                    if let Some(prompt) = self.active_authentication(window, cx) {
                        prompt.update(cx, |prompt, cx| prompt.focus(window, cx));
                    }
                }
            }
            PaneEvent::NewTab => {
                let profile = self
                    .config
                    .profiles
                    .iter()
                    .find(|p| matches!(p.connection, Connection::Local(_)))
                    .cloned()
                    .unwrap_or_else(|| {
                        Profile::local(tr(i18n_key::COMMON_LOCAL_TERMINAL), LocalConfig::default())
                    });
                self.open_profile(profile, None, window, cx);
            }
            PaneEvent::NextPane => {
                let (tabs, active) = self.window_tabs(window.window_handle().window_id());
                if let Some(tab) = tabs.get(active) {
                    let ids = tab.layout.leaves();
                    if let Some(current) = ids.iter().position(|id| *id == tab.focused) {
                        self.dismiss_menu(window, cx);
                        self.focus_pane(ids[(current + 1) % ids.len()], window, cx);
                    }
                }
            }
            PaneEvent::Split(axis) => self.split(*axis, window, cx),
            PaneEvent::Zoom => self.toggle_zoom(window, cx),
            PaneEvent::MinimizeWindow => window.minimize_window(),
            PaneEvent::SwitchDesktop {
                from,
                to,
                lock_epoch,
            } => self.switch_fullscreen_desktop(*from, *to, *lock_epoch, window, cx),
            PaneEvent::Tool(tool) => self.toggle_tool(*tool, window, cx),
            PaneEvent::StopReconnect(id) => self.stop_pane_retry(*id, cx),
            PaneEvent::DismissReconnect(id) => self.dismiss_pane_retry(*id, cx),
            PaneEvent::ReviewConnection(id) => self.review_connection(*id, window, cx),
            PaneEvent::DisconnectTerminal(id) => {
                if let Some(Pane::Terminal(view)) = self.panes.get(id) {
                    let mut warnings = Vec::new();
                    if let Some(files) = self.panes.files(*id) {
                        files.read(cx).append_close_warnings(&mut warnings);
                    }
                    view.update(cx, |view, cx| view.request_disconnect(warnings, window, cx));
                }
            }
            PaneEvent::Reconnect(id) => {
                // Ignore stale button events after the tab moved or a new attempt started.
                if self.pane_window(*id) != Some(window.window_handle())
                    || self.lock_screen.locked
                    || self.host_state(window).prompts.is_busy()
                    || matches!(self.panes.get(id), Some(Pane::Terminal(view)) if view.read(cx).is_running())
                    || matches!(self.panes.get(id), Some(Pane::Rdp(view)) if view.read(cx).is_running())
                    || self.recovery.retry_in_flight(*id)
                    || matches!(self.panes.get(id), Some(Pane::Pending(view)) if view.read(cx).scheduled())
                {
                    return;
                }
                if self.review_changed_target(*id, window, cx) {
                    return;
                }
                self.reset_reconnect(*id);
                if let Some(profile) = self.profile_for_pane(*id, cx) {
                    self.open_profile(profile, Some(*id), window, cx);
                }
            }
            PaneEvent::ReconnectPlainShell { index, run } => {
                if !matches!(self.panes.get(index), Some(Pane::Terminal(view)) if view.read(cx).refused_shell_run() == Some(*run))
                {
                    return;
                }
                if self.review_changed_target(*index, window, cx) {
                    return;
                }
                let retry = Reconnect::PlainShell {
                    pane: *index,
                    run: *run,
                };
                if let Some(profile) = self.profile_for_pane(*index, cx) {
                    self.reset_reconnect(*index);
                    self.open_profile_at(profile, Some(retry), None, window, cx);
                }
            }
            PaneEvent::PveConsole { index, vm_id } => {
                self.open_pve_console(*index, *vm_id, window, cx)
            }
            PaneEvent::PveLink {
                index,
                vm_id,
                profile,
            } => self.set_pve_link(*index, *vm_id, *profile, cx),
            PaneEvent::PveOpenLinked { index, vm_id } => {
                self.open_pve_link(*index, *vm_id, window, cx)
            }
            PaneEvent::DatabaseChanged { index, database } => {
                if self.reject_changed_target(*index, cx) {
                    return;
                }
                if let Some(mut profile) = self.profile_for_pane(*index, cx) {
                    let config = match &mut profile.connection {
                        Connection::Mysql(config)
                        | Connection::Postgres(config)
                        | Connection::ClickHouse(config) => config,
                        _ => return,
                    };
                    config.database = database.clone();
                    if let Err(error) = config.validate() {
                        self.notices
                            .report(NoticeSource::Session(*index), Message::from_error(error));
                    } else {
                        self.reset_reconnect(*index);
                        self.open_profile(profile, Some(*index), window, cx);
                    }
                }
            }
            PaneEvent::RdpViewChanged { index, view } => {
                self.save_rdp_view(*index, *view, cx);
            }
            PaneEvent::RdpToolbarMoved => self.schedule_workspace_persistence(cx),
            PaneEvent::RdpCertificateTrusted { index, fingerprint }
            | PaneEvent::PveCertificateTrusted { index, fingerprint } => {
                self.remember_server_certificate(*index, fingerprint, cx);
            }
            PaneEvent::Close(id) => self.confirm_hosted_close(vec![*id], window, cx),
            PaneEvent::TransferChanged | PaneEvent::Activity | PaneEvent::ConnectionReady => {}
        }
        cx.notify();
    }
    pub(super) fn split(&mut self, axis: Axis, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.window_focus(window);
        if !self.reject_changed_target(id, cx)
            && let Some(profile) = self.profile_for_pane(id, cx)
        {
            self.connect_profile(profile, Some(axis), window, cx);
        }
    }
    pub(super) fn save_rdp_view(
        &mut self,
        index: usize,
        view: RdpViewState,
        cx: &mut Context<Self>,
    ) {
        if let Some(profile) = self.pane_profiles.get(&index)
            && matches!(profile.connection, Connection::Rdp(_))
            && self
                .pane_profiles
                .change(index, &self.config.profiles)
                .is_none()
            && self.config.rdp_views.insert(profile.id, view) != Some(view)
        {
            self.save(cx);
        }
    }

    fn close_removed_pane(&mut self, id: usize, pane: Pane, cx: &mut Context<Self>) {
        // A removed pane loses its event subscription before queued events run.
        if let Pane::Rdp(desktop) = &pane
            && let Some(view) = desktop.update(cx, |view, _| view.take_pending_view())
        {
            self.save_rdp_view(id, view, cx);
        }
        pane.close(cx);
    }

    pub(super) fn delete_pane_resources(&mut self, ids: &[usize], cx: &mut Context<Self>) {
        for id in ids {
            self.notices.resolve(NoticeSource::Session(*id));
            self.reset_reconnect(*id);
            self.acknowledge_command(*id);
            if let Some(pane) = self.panes.remove(id) {
                self.close_removed_pane(*id, pane, cx);
            }
            self.pane_profiles.remove(id);
            self.session_names.remove(*id);
            self.primary.state.record("session-closed", *id);
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProfileOpen {
    New,
    Authenticate(gpui::WindowId),
    AnotherSsh(usize),
    Focus(usize),
    Reconnect(usize),
}

impl ProfileOpen {
    fn resolve<'a>(
        profile: &Profile,
        panes: impl IntoIterator<Item = (usize, &'a Profile, bool)>,
    ) -> Self {
        let matching = panes
            .into_iter()
            .filter(|(_, opened, _)| opened.id == profile.id);
        if matches!(profile.connection, Connection::Ssh(_)) {
            let distinct: std::collections::HashSet<_> = matching
                .filter(|(_, opened, _)| opened.connection.same_session_target(&profile.connection))
                .map(|(id, _, _)| id)
                .collect();
            return if distinct.is_empty() {
                Self::New
            } else {
                Self::AnotherSsh(distinct.len())
            };
        }
        let mut disconnected = None;
        let mut previous_desktop = None;
        for (id, opened, running) in matching {
            if opened.connection.same_session_target(&profile.connection) {
                if running {
                    return Self::Focus(id);
                }
                disconnected.get_or_insert(id);
            } else if !running
                && matches!(
                    (&profile.connection, &opened.connection),
                    (Connection::Rdp(_), Connection::Rdp(_))
                )
            {
                previous_desktop.get_or_insert(id);
            }
        }
        disconnected
            .or(previous_desktop)
            .map_or(Self::New, Self::Reconnect)
    }

    pub(super) fn hint(self, connection: &Connection) -> Option<String> {
        match self {
            Self::New => None,
            Self::Authenticate(_) => Some(tr(i18n_key::COMMON_AUTHENTICATION).to_owned()),
            Self::Reconnect(_) => Some(tr(i18n_key::COMMON_RECONNECT).to_owned()),
            Self::AnotherSsh(count) => Some(rustterm::trf!(
                i18n_key::WORKSPACE_QUICK_OPEN_ANOTHER_SSH,
                count = count
            )),
            Self::Focus(_) => Some(
                tr(if matches!(connection, Connection::Rdp(_)) {
                    i18n_key::WORKSPACE_QUICK_OPEN_SWITCH_DESKTOP
                } else {
                    i18n_key::WORKSPACE_QUICK_OPEN_SWITCH_SESSION
                })
                .to_owned(),
            ),
        }
    }
}

pub(super) fn profile_for_launch(original: &Profile, profiles: &[Profile]) -> Profile {
    profiles
        .iter()
        .find(|p| p.id == original.id)
        .unwrap_or(original)
        .clone()
}

pub(super) fn same_ssh_target(previous: &Connection, next: &Connection) -> bool {
    let (Connection::Ssh(previous), Connection::Ssh(next)) = (previous, next) else {
        return false;
    };
    VpnGateway::same_route(previous.vpn.as_ref(), next.vpn.as_ref())
        && previous.host == next.host
        && previous.port == next.port
        && previous.username == next.username
        && previous.jump_hosts.len() == next.jump_hosts.len()
        && previous
            .jump_hosts
            .iter()
            .zip(&next.jump_hosts)
            .all(|(previous, next)| {
                previous.host == next.host
                    && previous.port == next.port
                    && previous.username == next.username
            })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    impl Workspace {
        pub(in crate::app) fn open_test_desktop(
            &mut self,
            profile: &Profile,
            replace: Option<usize>,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) -> Entity<RdpView> {
            use super::super::connections::Login;
            let id = if let Some(id) = replace {
                self.reconnect_with_credentials(profile.clone(), id, Login::empty(), window, cx);
                id
            } else {
                let slot = self.reserve_pane(None, None);
                let Connection::Rdp(config) = &profile.connection else {
                    panic!("expected RDP")
                };
                self.add_rdp(
                    profile.clone(),
                    RdpLaunch {
                        reconnect: None,
                        config: (**config).clone(),
                        secret: rustterm::config::Secret::new(String::new()).into(),
                        ssh: None,
                        view: Some(Default::default()),
                    },
                    slot,
                    window,
                    cx,
                );
                slot.id
            };
            let Pane::Rdp(view) = &self.panes[&id] else {
                panic!("expected RDP")
            };
            view.clone()
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn fullscreen_reconnect_and_new_desktops_keep_the_dragged_connection_bar_in_place(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let profile = Profile::rdp(
            "Desktop",
            rustterm::config::RdpConfig {
                host: "127.0.0.1".into(),
                port: listener.local_addr().unwrap().port(),
                username: "test".into(),
                ..Default::default()
            },
        );
        let id = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.open_test_desktop(&profile, None, window, cx);
            window.toggle_fullscreen();
            cx.notify();
            ws.primary.focused()
        });
        cx.run_until_parked();
        let handle = cx.debug_bounds("rdp-session-title").unwrap().center();
        let destination = handle + gpui::point(gpui::px(80.), gpui::px(0.));
        let button = gpui::MouseButton::Left;
        cx.simulate_mouse_down(handle, button, Default::default());
        cx.simulate_mouse_move(destination, button, Default::default());
        let saved_position = |cx: &mut gpui::VisualTestContext| {
            owner.read_with(cx, |ws, cx| {
                ws.workspace_for_profiles(&ws.config.profiles, cx).windows[0].rdp_toolbar_position
            })
        };
        assert_eq!(saved_position(cx), None);
        cx.simulate_mouse_up(destination, button, Default::default());
        assert_eq!(
            cx.debug_bounds("rdp-session-title").unwrap().center(),
            destination
        );
        owner.update_in(cx, |ws, window, cx| {
            ws.panes[&id].close(cx);
            ws.open_test_desktop(&profile, Some(id), window, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            cx.debug_bounds("rdp-session-title").unwrap().center(),
            destination
        );
        let (saved, fresh) = owner.update_in(cx, |ws, window, cx| {
            let Pane::Rdp(desktop) = &ws.panes[&id] else {
                panic!("expected RDP")
            };
            let saved = desktop.read(cx).fullscreen_bar_position();
            (saved, ws.open_test_desktop(&profile, None, window, cx))
        });
        assert_ne!(saved, 0.5);
        assert_eq!(saved_position(cx), Some(saved));
        assert_eq!(
            fresh.read_with(cx, |v, _| v.fullscreen_bar_position()),
            saved
        );
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn fullscreen_switches_existing_desktops_and_ignores_replaced_or_locked_targets(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::Startup;
        use rustterm::config::{AppConfig, AppPaths, ConfigLock, RdpConfig, Secret};

        let directory = tempfile::tempdir().unwrap();
        let paths = AppPaths::discover(Some(directory.path().join("config"))).unwrap();
        let lock = ConfigLock::acquire(&paths.config).unwrap();
        let initial = Profile::local(
            "Local",
            LocalConfig {
                shell: "/bin/true".into(),
                ..Default::default()
            },
        );
        app.background_executor.allow_parking();
        let (workspace, ref mut cx) = crate::app::test_window(app, |window, cx| {
            Workspace::new(
                AppConfig::default(),
                paths,
                lock,
                Startup {
                    workspace: Default::default(),
                    profile: initial,
                    panes: 1,
                    restore: false,
                    rdp_file: None,
                    exit_update: Default::default(),
                },
                window,
                cx,
            )
        });
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let open = |username: &str, replace, cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    let config = RdpConfig {
                        host: "127.0.0.1".into(),
                        port: listener.local_addr().unwrap().port(),
                        username: username.into(),
                        ..Default::default()
                    };
                    let slot = this.reserve_pane(replace, None);
                    this.add_rdp(
                        Profile::rdp("Desktop", config.clone()),
                        RdpLaunch {
                            reconnect: None,
                            config,
                            ssh: None,
                            view: None,
                            secret: Secret::new(String::new()).into(),
                        },
                        slot,
                        window,
                        cx,
                    );
                    let pane = replace.unwrap_or(this.primary.focused());
                    let Pane::Rdp(view) = &this.panes[&pane] else {
                        panic!("expected desktop")
                    };
                    (pane, view.clone())
                })
            })
        };
        cx.update(|window, _| window.activate_window());
        let (first_pane, first) = open("first", None, cx);
        let (second_pane, second) = open("second", None, cx);
        cx.update(|window, cx| {
            window.toggle_fullscreen();
            second.update(cx, |view, cx| view.set_fullscreen_bar_position(0.25, cx));
            workspace.update(cx, |_, cx| cx.notify());
        });
        let title = cx.debug_bounds("rdp-session-title").unwrap().center();
        let modifiers = gpui::Modifiers::default();
        let destination = title + gpui::point(gpui::px(60.), gpui::px(0.));
        cx.simulate_mouse_down(title, gpui::MouseButton::Left, modifiers);
        cx.simulate_mouse_move(destination, gpui::MouseButton::Left, modifiers);
        cx.simulate_mouse_up(destination, gpui::MouseButton::Left, modifiers);
        assert!(cx.debug_bounds("rdp-session-list").is_none());
        let position = cx.update(|_, cx| second.read(cx).fullscreen_bar_position());
        assert!(position > 0.25);
        let title = cx.debug_bounds("rdp-session-title").unwrap().center();
        cx.simulate_click(title, modifiers);
        assert!(cx.debug_bounds("rdp-session-list").is_some());
        cx.simulate_keystrokes("escape");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("escape").unwrap(),
        });
        cx.update(|window, cx| assert!(second.read(cx).focus_handle().is_focused(window)));
        cx.simulate_keystrokes("ctrl-alt-home enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        assert!(cx.debug_bounds("rdp-session-list").is_some());
        cx.simulate_keystrokes("up");
        // A save in another window can refresh labels during keyboard navigation.
        Workspace::in_test_window(&workspace, cx, |ws, _, cx| {
            ws.adopt_committed_config(ws.config.clone(), true, cx);
            cx.notify();
        });
        cx.run_until_parked();
        first.update(cx, |view, cx| view.disconnect_if_running(cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-session-common-disconnected").is_some());
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.update(|window, cx| {
            let ws = workspace.read(cx);
            assert_eq!(ws.primary.focused(), first_pane);
            assert_eq!(ws.primary.visible_ids().collect::<Vec<_>>(), [first_pane]);
            assert!(window.is_fullscreen());
            assert_eq!(first.read(cx).fullscreen_bar_position(), position);
        });

        let title = cx.debug_bounds("rdp-session-title").unwrap().center();
        cx.simulate_click(title, modifiers);
        let list = cx.debug_bounds("rdp-session-list").unwrap();
        cx.simulate_click(
            gpui::point(list.center().x, list.bottom() - gpui::px(20.)),
            modifiers,
        );
        cx.update(|_, cx| assert_eq!(workspace.read(cx).primary.focused(), second_pane));

        let (_, replacement) = open("replacement", Some(first_pane), cx);
        Workspace::in_test_window(&workspace, cx, |ws, window, cx| {
            let id = ws
                .primary
                .tabs
                .iter()
                .find(|tab| tab.focused == first_pane)
                .unwrap()
                .id;
            ws.move_dragged_tab(id, None, None, window, cx);
        });
        cx.run_until_parked();
        let detached = Workspace::in_test_window(&workspace, cx, |ws, window, cx| {
            let host = ws.tab_host_for_pane(first_pane).unwrap();
            let local = ws
                .primary
                .tabs
                .iter()
                .find(|tab| tab.focused != second_pane)
                .unwrap()
                .id;
            ws.move_dragged_tab(local, Some(host), None, window, cx);
            assert_ne!(
                ws.detached[&host].selected().map(|tab| tab.focused),
                Some(first_pane)
            );
            ws.detached[&host].state.handle
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(window.is_window_active());
            assert!(window.is_fullscreen());
            assert_eq!(workspace.read(cx).primary.focused(), second_pane);
            assert_eq!(replacement.read(cx).fullscreen_bar_position(), 0.5);
            assert_eq!(second.read(cx).fullscreen_bar_position(), position);
            assert_eq!(
                second.read(cx).desktop_instances().collect::<Vec<_>>(),
                [second.entity_id(), replacement.entity_id()]
            );
        });
        let title = cx.debug_bounds("rdp-session-title").unwrap().center();
        cx.simulate_click(title, modifiers);
        assert!(cx.debug_bounds("rdp-session-other-window").is_some());
        let list = cx.debug_bounds("rdp-session-list").unwrap();
        cx.simulate_click(
            gpui::point(list.center().x, list.bottom() - gpui::px(20.)),
            modifiers,
        );
        cx.run_until_parked();
        detached
            .update(cx, |_, w, cx| {
                let ws = workspace.read(cx);
                assert_eq!(ws.window_focus(w), first_pane);
                assert_eq!(ws.primary.focused(), second_pane);
                assert!(!w.is_fullscreen());
                assert!(replacement.read(cx).focus_handle().is_focused(w));
            })
            .unwrap();
        let mut other = gpui::VisualTestContext::from_window(detached, cx);
        Workspace::in_test_window(&workspace, &mut other, |ws, window, cx| {
            window.toggle_fullscreen();
            ws.notices.report(
                NoticeSource::Session(first_pane),
                rustterm::i18n::Message::from_error("clipboard unavailable"),
            );
            cx.notify();
        });
        other.run_until_parked();
        assert!(other.debug_bounds("workspace-error").is_some());
        assert!(cx.debug_bounds("workspace-error").is_none());
        let dismiss = other.debug_bounds("dismiss-workspace-error").unwrap();
        let viewport = other.update(|window, _| window.viewport_size());
        assert!(
            dismiss.right() <= viewport.width && dismiss.bottom() <= viewport.height,
            "{dismiss:?} outside {viewport:?}"
        );
        other.simulate_click(dismiss.center(), Default::default());
        other.run_until_parked();
        assert!(
            other.read(|cx| workspace.read(cx).notices.latest().is_none()),
            "click on {dismiss:?} in {viewport:?} did not dismiss the error"
        );
        Workspace::in_test_window(&workspace, cx, |ws, window, cx| {
            window.activate_window();
            assert!(window.is_fullscreen());
            // Restore the local target for the stale-instance and lock checks below.
            let tab = ws.detached[&detached.window_id()].tabs[0].id;
            ws.move_dragged_tab(
                tab,
                Some(ws.primary.state.handle.window_id()),
                None,
                window,
                cx,
            );
            ws.focus_pane(second_pane, window, cx);
        });
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                let switch = |target: &Entity<RdpView>| PaneEvent::SwitchDesktop {
                    from: second.entity_id(),
                    to: target.entity_id(),
                    lock_epoch: ws.primary.state.prompts.lock_epoch(),
                };
                let stale = switch(&first);
                let valid = switch(&replacement);
                ws.pane_event(&stale, window, cx);
                assert_eq!(ws.primary.focused(), second_pane);
                ws.lock_screen.locked = true;
                ws.pane_event(&valid, window, cx);
                assert_eq!(ws.primary.focused(), second_pane);
            })
        });
    }

    #[gpui::test]
    fn splitting_a_detached_terminal_keeps_both_sessions_in_its_window(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::Startup;
        use rustterm::config::{AppConfig, AppPaths, ConfigLock};
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::discover(Some(dir.path().join("config"))).unwrap();
        let lock = ConfigLock::acquire(&paths.config).unwrap();
        app.background_executor.allow_parking();
        let (ws, ref mut cx) = crate::app::test_window(app, |window, cx| {
            Workspace::new(
                AppConfig::default(),
                paths,
                lock,
                Startup {
                    workspace: Default::default(),
                    profile: Profile::local("Local", LocalConfig::default()),
                    panes: 1,
                    restore: false,
                    rdp_file: None,
                    exit_update: Default::default(),
                },
                window,
                cx,
            )
        });
        let id = Workspace::in_test_window(&ws, cx, |ws, window, cx| {
            let id = ws.primary.focused();
            let tab = ws.primary.tabs[ws.primary.active].id;
            ws.move_dragged_tab(tab, None, None, window, cx);
            id
        });
        cx.run_until_parked();
        let (id, pane, host) = ws.read_with(cx, |ws, _| {
            let Pane::Terminal(pane) = &ws.panes[&id] else {
                panic!("expected terminal")
            };
            (id, pane.clone(), ws.tab_host_for_pane(id).unwrap())
        });
        cx.run_until_parked();
        pane.update(&mut cx.cx, |_, cx| {
            cx.emit(PaneEvent::Split(Axis::Horizontal))
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let ws = ws.read(cx);
            assert!(ws.primary.tabs.is_empty());
            let leaves = ws.detached[&host].tabs[0].layout.leaves();
            assert_eq!(leaves.len(), 2);
            assert!(leaves.contains(&id));
            assert!(
                leaves
                    .iter()
                    .all(|pane| ws.tab_host_for_pane(*pane) == Some(host))
            );
        });
    }

    #[gpui::test]
    fn reconnecting_a_detached_desktop_keeps_its_actions_in_its_window(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::Startup;
        use rustterm::config::{AppConfig, AppPaths, ConfigLock, RdpConfig, Secret};
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::discover(Some(dir.path().join("config"))).unwrap();
        let lock = ConfigLock::acquire(&paths.config).unwrap();
        app.background_executor.allow_parking();
        let (ws, ref mut cx) = crate::app::test_window(app, |window, cx| {
            Workspace::new(
                AppConfig::default(),
                paths,
                lock,
                Startup {
                    workspace: Default::default(),
                    profile: Profile::local("Local", LocalConfig::default()),
                    panes: 1,
                    restore: false,
                    rdp_file: None,
                    exit_update: Default::default(),
                },
                window,
                cx,
            )
        });
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let config = RdpConfig {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            username: "test".into(),
            ..Default::default()
        };
        let profile = Profile::rdp("Desktop", config.clone());
        let id = Workspace::in_test_window(&ws, cx, |ws, window, cx| {
            let slot = ws.reserve_pane(None, None);
            ws.add_rdp(
                profile.clone(),
                RdpLaunch {
                    reconnect: None,
                    config,
                    secret: Secret::new(String::new()).into(),
                    ssh: None,
                    view: None,
                },
                slot,
                window,
                cx,
            );
            let id = ws.primary.focused();
            let tab = ws.primary.tabs[ws.primary.active].id;
            ws.move_dragged_tab(tab, None, None, window, cx);
            id
        });
        cx.run_until_parked();
        let host = cx.read(|cx| ws.read(cx).pane_window(id).unwrap());
        host.update(&mut cx.cx, |_, window, cx| {
            let Pane::Rdp(view) = &ws.read(cx).panes[&id] else {
                panic!("expected desktop")
            };
            let view = view.clone();
            view.read(cx).focus_handle().clone().focus(window, cx);
            view.update(cx, |view, cx| view.set_fullscreen_bar_position(0.25, cx));
        })
        .unwrap();
        Workspace::in_test_window(&ws, cx, |ws, window, cx| {
            ws.panes[&id].close(cx);
            assert_eq!(
                ws.profile_open_action(&profile, window, cx),
                ProfileOpen::Reconnect(id)
            );
            ws.notices.report(
                NoticeSource::Session(id),
                Message::from_error("old desktop"),
            );
            ws.reconnect_with_credentials(
                profile,
                id,
                super::super::connections::Login::empty(),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        host.update(&mut cx.cx, |_, window, cx| {
            assert!(
                ws.read(cx).panes[&id]
                    .focus_handle(cx)
                    .contains_focused(window, cx),
                "typing must return to the reconnected pane in its own window"
            );
        })
        .unwrap();
        Workspace::in_test_window(&ws, cx, |ws, _, cx| {
            assert!(ws.tab_host_for_pane(id).is_some());
            assert!(
                ws.notices.latest().is_none(),
                "old desktop error survived reconnect"
            );
            ws.notices.report(
                NoticeSource::Session(id),
                Message::from_error("new desktop"),
            );
            let Pane::Rdp(view) = &ws.panes[&id] else {
                panic!("expected desktop")
            };
            assert_eq!(view.read(cx).fullscreen_bar_position(), 0.25);
            view.update(cx, |view, cx| {
                view.close(cx);
                cx.emit(PaneEvent::Close(id));
            });
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let ws = ws.read(cx);
            assert!(!ws.panes.contains_key(&id));
            assert!(ws.detached.is_empty());
            assert!(
                ws.notices.latest().is_none(),
                "closed desktop left an orphaned error"
            );
            assert_eq!(ws.primary.tabs.len(), 1);
        });
    }

    #[test]
    fn quick_open_explains_the_same_action_that_enter_will_perform() {
        let ssh = Profile::ssh("shared", Default::default());
        let rdp = Profile::rdp("shared", Default::default());
        let panes = [
            (4, &ssh, true),
            (4, &ssh, true),
            (8, &ssh, true),
            (9, &rdp, true),
        ];
        let ssh_action = ProfileOpen::resolve(&ssh, panes);
        assert_eq!(ssh_action, ProfileOpen::AnotherSsh(2));
        assert_eq!(
            ssh_action.hint(&ssh.connection),
            Some(rustterm::trf!(
                i18n_key::WORKSPACE_QUICK_OPEN_ANOTHER_SSH,
                count = 2
            ))
        );
        let rdp_action = ProfileOpen::resolve(&rdp, panes);
        assert_eq!(rdp_action, ProfileOpen::Focus(9));
        assert_eq!(
            rdp_action.hint(&rdp.connection).as_deref(),
            Some(tr(i18n_key::WORKSPACE_QUICK_OPEN_SWITCH_DESKTOP))
        );
        assert_eq!(ProfileOpen::resolve(&ssh, []).hint(&ssh.connection), None);
    }

    #[test]
    fn opening_an_edited_database_never_focuses_the_old_target() {
        let original = Profile::mysql("reports", rustterm::config::SqlConfig::mysql());
        let mut edited = original.clone();
        let Connection::Mysql(db) = &mut edited.connection else {
            panic!("expected MySQL")
        };
        db.host = "new.example.org".into();
        assert_eq!(
            ProfileOpen::resolve(&edited, [(7, &original, true)]),
            ProfileOpen::New,
        );
        assert_eq!(
            ProfileOpen::resolve(&edited, [(7, &original, true), (8, &edited, true)]),
            ProfileOpen::Focus(8),
        );
        let mut renamed = edited.clone();
        renamed.name = "renamed".into();
        assert_eq!(
            ProfileOpen::resolve(&renamed, [(8, &edited, true)]),
            ProfileOpen::Focus(8)
        );
    }

    #[test]
    fn reopening_a_desktop_retries_failed_panes_and_preserves_live_targets() {
        let login = Profile::rdp(
            "Ubuntu",
            rustterm::config::RdpConfig {
                username: "login".into(),
                ..Default::default()
            },
        );
        let other = Profile::rdp("Ubuntu", Default::default());
        for (port, username) in [(3390, "login"), (3389, "sharing")] {
            let mut target = login.clone();
            let Connection::Rdp(config) = &mut target.connection else {
                panic!("expected RDP")
            };
            config.port = port;
            config.username = username.into();
            let retry = ProfileOpen::resolve(&target, [(4, &other, true), (5, &login, false)]);
            assert_eq!(retry, ProfileOpen::Reconnect(5));
            assert_eq!(
                retry.hint(&target.connection).as_deref(),
                Some(tr(i18n_key::COMMON_RECONNECT))
            );
            assert_eq!(
                ProfileOpen::resolve(&target, [(5, &target, false)]),
                ProfileOpen::Reconnect(5)
            );
            assert_eq!(
                ProfileOpen::resolve(&target, [(5, &login, true)]),
                ProfileOpen::New
            );
            assert_eq!(
                ProfileOpen::resolve(&target, [(5, &login, false), (6, &target, true)]),
                ProfileOpen::Focus(6)
            );
            assert_eq!(
                ProfileOpen::resolve(&target, [(5, &login, true), (6, &target, false)]),
                ProfileOpen::Reconnect(6)
            );
            assert_eq!(
                ProfileOpen::resolve(&target, [(5, &login, false), (6, &target, false)]),
                ProfileOpen::Reconnect(6)
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ssh_recovery_preserves_the_search_input_focus(app: &mut gpui::TestAppContext) {
        let (dir, ws, ref mut cx) = super::super::test_support::workspace(app, Default::default());
        let (_server, config, [first, second]) = crate::app::test_ssh::sessions(dir.path());
        let profile = Profile::ssh("Build", config);
        check_reconnect_search(ws, cx, profile, first, second);
    }

    #[gpui::test]
    fn local_and_telnet_recovery_keep_typing_in_the_search_field(app: &mut gpui::TestAppContext) {
        for profile in [
            Profile::telnet("Console", Default::default()),
            Profile::local("Local", Default::default()),
        ] {
            let (_dir, ws, ref mut cx) =
                super::super::test_support::workspace(app, Default::default());
            let (first, _peer) = crate::app::terminal_view::ready_terminal_pair();
            let (second, _second_peer) = crate::app::terminal_view::ready_terminal_pair();
            check_reconnect_search(ws, cx, profile, first, second);
        }
    }

    fn check_reconnect_search(
        ws: Entity<Workspace>,
        cx: &mut gpui::VisualTestContext,
        mut profile: Profile,
        first: Session,
        second: Session,
    ) {
        let pane = ws.update_in(cx, |ws, window, cx| {
            window.activate_window();
            let slot = ws.reserve_pane(None, None);
            ws.add_session(profile.clone(), Ok(first), slot, window, cx);
            ws.panes[&slot.id].open_search(window, cx);
            slot.id
        });
        cx.run_until_parked();
        cx.simulate_input("Ready");
        cx.run_until_parked();
        let input = cx.update(|window, cx| window.focused(cx).unwrap());
        ws.update_in(cx, |ws, window, cx| {
            assert!(!ws.panes[&pane].focus_handle(cx).is_focused(window));
            let slot = ws.reserve_pane(Some(pane), None);
            ws.add_session(profile.clone(), Ok(second), slot, window, cx);
        });
        cx.run_until_parked();
        assert!(cx.update(|window, _| input.is_focused(window)));
        cx.simulate_input(" now");
        cx.simulate_keystrokes("ctrl-a ctrl-c");
        cx.run_until_parked();
        let text = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(text.as_deref(), Some("Ready now"));

        if let Connection::Telnet(config) = &mut profile.connection {
            config.port = 2323;
            let (other, _peer) = crate::app::terminal_view::ready_terminal_pair();
            ws.update_in(cx, |ws, window, cx| {
                let slot = ws.reserve_pane(Some(pane), None);
                ws.add_session(profile, Ok(other), slot, window, cx);
            });
            cx.run_until_parked();
            assert!(!cx.update(|window, _| input.is_focused(window)));
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn resizing_the_file_panel_keeps_the_path_edit_and_caret(app: &mut gpui::TestAppContext) {
        let (dir, ws, ref mut cx) = super::super::test_support::workspace(app, Default::default());
        let (_server, _files) = super::super::test_support::open_files(&ws, dir.path(), cx);
        cx.simulate_keystrokes("ctrl-l");
        let path = cx.update(|window, cx| window.focused(cx).unwrap());
        cx.simulate_input("/srv/log");
        cx.simulate_keystrokes("left");
        for (width, overlay) in [(480., true), (1480., false)] {
            cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(620.)));
            cx.run_until_parked();
            cx.update(|window, cx| {
                assert_eq!(ws.read(cx).window_dock(window).overlay, overlay);
                assert!(path.is_focused(window), "lost the path field at {width}");
            });
        }
        cx.simulate_input("n");
        cx.simulate_keystrokes("ctrl-a ctrl-c");
        let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.as_deref(), Some("/srv/long"));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ssh_file_path_draft_and_its_caret_survive_a_tab_switch(app: &mut gpui::TestAppContext) {
        let (dir, ws, ref mut cx) = super::super::test_support::workspace(app, Default::default());
        let (_server, _files) = super::super::test_support::open_files(&ws, dir.path(), cx);
        let list = cx.update(|window, cx| window.focused(cx).unwrap());
        cx.simulate_keystrokes("ctrl-l");
        cx.run_until_parked();
        let path = cx.update(|window, cx| window.focused(cx).unwrap());
        assert_ne!(list, path);
        cx.simulate_input("/srv/log");
        cx.simulate_keystrokes("left ctrl-shift-space");
        cx.run_until_parked();
        assert!(ws.read_with(cx, |ws, _| ws.primary.ui.palette.is_open()));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.update(|window, _| path.is_focused(window)));
        super::super::test_support::press_ctrl_tab(cx);
        assert!(ws.read_with(cx, |ws, _| !ws.utility_is_open()));
        super::super::test_support::press_ctrl_tab(cx);
        assert!(cx.update(|window, _| path.is_focused(window)));
        cx.simulate_input("n");
        cx.simulate_keystrokes("ctrl-a ctrl-c");
        cx.run_until_parked();
        let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.as_deref(), Some("/srv/long"));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.update(|window, _| list.is_focused(window)));
        cx.simulate_keystrokes("ctrl-l");
        cx.simulate_input("draft");
        let listing = cx.debug_bounds("session-utility").unwrap().center();
        cx.simulate_click(listing, Default::default());
        cx.run_until_parked();
        assert!(
            cx.update(|window, _| list.is_focused(window)),
            "clicking the file list must leave path editing"
        );
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn splitting_ssh_offers_the_source_directory_without_running_a_command(
        app: &mut gpui::TestAppContext,
    ) {
        let (dir, ws, ref mut cx) = super::super::test_support::workspace(app, Default::default());
        let (_server, config, [first, second]) = crate::app::test_ssh::with_session_outputs(
            dir.path(),
            [("/srv/build", "Ready"), ("/home/test", "Ready")],
            |_| {},
        );
        let source = first.current_directory().unwrap();
        let destination = second.current_directory().unwrap();
        assert_ne!(source, destination);
        let profile = Profile::ssh("Build", config);
        cx.simulate_resize(gpui::size(gpui::px(1520.), gpui::px(780.)));
        let id = ws.update_in(cx, |ws, window, cx| {
            window.activate_window();
            let slot = ws.reserve_pane(None, None);
            ws.add_session(profile.clone(), Ok(first), slot, window, cx);
            let slot = ws.reserve_pane(None, Some((slot.id, Axis::Horizontal)));
            let mut other = profile.clone();
            other.id = rustterm::config::Uuid::new_v4();
            assert!(ws.split_ssh_directory(slot, &other, cx).is_none());
            other.id = profile.id;
            let Connection::Ssh(config) = &mut other.connection else {
                panic!("expected SSH")
            };
            config.username = "another-user".into();
            assert!(ws.split_ssh_directory(slot, &other, cx).is_none());
            ws.add_session(profile, Ok(second), slot, window, cx);
            slot.id
        });
        cx.run_until_parked();
        assert!(!cx.cx.has_pending_prompt());
        let action = cx
            .debug_bounds("ssh-restore-directory")
            .expect("split should offer the source directory");
        cx.simulate_click(action.center(), Default::default());
        cx.run_until_parked();
        let (_, detail) = cx.cx.pending_prompt().unwrap();
        assert!(detail.contains(&source));
        cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_CANCEL));
        cx.run_until_parked();
        // GPUI retains debug bounds across frames. Try the former hit target.
        cx.simulate_click(action.center(), Default::default());
        cx.run_until_parked();
        assert!(!cx.cx.has_pending_prompt());
        cx.read(|cx| {
            let Pane::Terminal(view) = &ws.read(cx).panes[&id] else {
                panic!("terminal")
            };
            assert_eq!(view.read(cx).live_ssh_directory(), Some(destination));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn reconnecting_the_same_ssh_pane_rebinds_its_file_browser_in_place(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, config, [first, second]) = crate::app::test_ssh::sessions(dir.path());
        let profile = Profile::ssh("Build", config);
        ws.update_in(cx, |ws, window, cx| {
            let slot = ws.reserve_pane(None, None);
            ws.add_session(profile.clone(), Ok(first), slot, window, cx);
            ws.open_session_tool(SessionTool::Files, window, cx);
            let files = ws.panes.files(slot.id).unwrap().clone();
            let Pane::Terminal(pane) = &ws.panes[&slot.id] else {
                panic!("terminal")
            };
            pane.update(cx, |pane, cx| pane.disconnect(cx));
            assert!(!files.read(cx).is_connected());
            let slot = ws.reserve_pane(Some(slot.id), None);
            ws.add_session(profile, Ok(second), slot, window, cx);
            assert_eq!(
                ws.panes.files(slot.id).unwrap().entity_id(),
                files.entity_id()
            );
        });
        cx.run_until_parked();
        ws.update_in(cx, |ws, window, cx| {
            assert!(ws.active_files(window).unwrap().read(cx).is_connected());
        });
    }

    #[test]
    fn opening_an_ssh_profile_always_creates_another_session() {
        let profile = Profile::ssh("SSH", Default::default());
        assert_eq!(ProfileOpen::resolve(&profile, []), ProfileOpen::New);
        assert_eq!(
            ProfileOpen::resolve(&profile, [(3, &profile, true), (7, &profile, true)]),
            ProfileOpen::AnotherSsh(2)
        );
    }

    #[test]
    fn other_connection_types_reuse_only_the_same_profile_in_focus_order() {
        use rustterm::config::SqlConfig;
        for profile in [
            Profile::rdp("RDP", Default::default()),
            Profile::redis("Redis", Default::default()),
            Profile::mysql("MySQL", SqlConfig::mysql()),
            Profile::postgres("PostgreSQL", SqlConfig::postgres()),
            Profile::sqlite("SQLite", Default::default()),
            Profile::telnet("Telnet", Default::default()),
            Profile::clickhouse("ClickHouse", SqlConfig::clickhouse()),
            Profile::pve("PVE", Default::default()),
            Profile::elasticsearch("ES", Default::default()),
            Profile::local("Local", Default::default()),
        ] {
            let mut other = profile.clone();
            other.id = rustterm::config::Uuid::new_v4();
            assert_eq!(
                ProfileOpen::resolve(&profile, [(3, &profile, false)]),
                ProfileOpen::Reconnect(3),
                "{}",
                profile.name
            );
            assert_eq!(
                ProfileOpen::resolve(&profile, [(3, &profile, false), (4, &profile, true)]),
                ProfileOpen::Focus(4),
                "{}",
                profile.name
            );
            assert_eq!(
                ProfileOpen::resolve(&profile, []),
                ProfileOpen::New,
                "{}",
                profile.name
            );
            assert_eq!(
                ProfileOpen::resolve(&profile, [(1, &other, true)]),
                ProfileOpen::New,
                "{}",
                profile.name
            );
            assert_eq!(
                ProfileOpen::resolve(
                    &profile,
                    [(1, &other, true), (7, &profile, true), (3, &profile, true)]
                ),
                ProfileOpen::Focus(7),
                "{}",
                profile.name
            );
            assert_eq!(
                ProfileOpen::resolve(&profile, [(3, &profile, true), (7, &profile, true)]),
                ProfileOpen::Focus(3),
                "{}",
                profile.name
            );
        }
    }

    #[test]
    fn reconnect_directory_stays_with_the_same_ssh_destination_and_route() {
        use rustterm::config::{AuthMethod, CredentialRef, SshConfig, SshJumpHost};
        let original = SshConfig {
            host: "server".into(),
            username: "alice".into(),
            jump_hosts: vec![SshJumpHost {
                host: "gateway".into(),
                port: 22,
                username: "jump".into(),
                identity_file: None,
                managed_key: None,
                unbound_identity: false,
                agent_socket: None,
            }],
            ..Default::default()
        };
        let connection = Connection::Ssh(original.clone());
        let mut updated = original.clone();
        updated.keepalive_secs = 45;
        updated.auth = AuthMethod::Password {
            credential: Some(CredentialRef::new()),
        };
        assert!(same_ssh_target(&connection, &Connection::Ssh(updated)));
        for field in [
            "host",
            "port",
            "username",
            "jump_host",
            "jump_user",
            "jump_count",
            "vpn",
        ] {
            let mut changed = original.clone();
            match field {
                "host" => changed.host = "another-server".into(),
                "port" => changed.port = 2222,
                "username" => changed.username = "bob".into(),
                "jump_host" => changed.jump_hosts[0].host = "other-gateway".into(),
                "jump_user" => changed.jump_hosts[0].username = "other-user".into(),
                "jump_count" => changed.jump_hosts.clear(),
                "vpn" => {
                    changed.vpn = Some(VpnGateway::AnyConnect(rustterm::config::CstpGateway {
                        url: "https://vpn.example.test".into(),
                        username: "office".into(),
                        credential: None,
                    }))
                }
                _ => unreachable!(),
            }
            assert!(
                !same_ssh_target(&connection, &Connection::Ssh(changed)),
                "{field}"
            );
        }
        assert!(!same_ssh_target(
            &connection,
            &Connection::Local(LocalConfig::default())
        ));
    }

    #[test]
    fn reconnect_uses_current_profile_but_existing_instance_keeps_its_snapshot() {
        let original = Profile::local("local", LocalConfig::default());
        let mut edited = original.clone();
        edited.connection = Connection::Local(LocalConfig {
            shell: "/bin/sh".into(),
            ..LocalConfig::default()
        });
        let next = profile_for_launch(&original, &[edited.clone()]);
        assert_eq!(next.connection, edited.connection);
        assert_eq!(
            profile_for_launch(&original, &[]).connection,
            original.connection
        );
    }
}
