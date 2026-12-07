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
use rustterm::config::{Connection, LocalConfig, Profile, SqlEngine};
use rustterm::i18n::messages as i18n_key;
use rustterm::i18n::{Message, tr};
use rustterm::session::{LocalOptions, Session};

use super::layout::split_ratio;

enum ReconnectFocus {
    Pane,
    Tool,
    Elsewhere,
}

impl Workspace {
    pub(super) fn sync_desktop_sessions(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Pane::Rdp(current)) = self.panes.get(&self.focused) else {
            return;
        };
        let desktops = || {
            self.tabs
                .iter()
                .flat_map(|tab| tab.layout.leaves())
                .filter_map(|id| match self.panes.get(&id) {
                    Some(Pane::Rdp(view)) if view.read(cx).has_desktop() => Some(view),
                    _ => None,
                })
        };
        if current
            .read(cx)
            .desktop_instances()
            .eq(desktops().map(Entity::entity_id))
        {
            return;
        }
        let sessions = desktops()
            .map(|view| view.read(cx).desktop_session(view.entity_id()))
            .collect();
        current.update(cx, |view, cx| {
            view.set_desktop_sessions(sessions, window, cx)
        });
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
            || self.modal.is_some()
            || self.palette.open
            || self.authentication.read(cx).is_active()
            || self.window_state.prompts.is_busy()
            || self.window_state.prompts.lock_epoch() != lock_epoch
        {
            return;
        }
        let Some(Pane::Rdp(source)) = self.panes.get(&self.focused) else {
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
        let fraction = source.read(cx).fullscreen_bar_position();
        target.update(cx, |view, cx| {
            view.set_fullscreen_bar_position(fraction, cx)
        });
        self.immersive_rdp = Some(destination);
        self.focus_pane(destination, window, cx);
    }

    pub(super) fn pane_display_name(&self, id: usize) -> Option<String> {
        let profile = self.pane_profiles.get(&id)?;
        Some(self.session_names.name(id, &profile.name))
    }

    fn refresh_session_name(&self, id: usize, cx: &mut Context<Self>) {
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
    pub(super) fn active_files(&self) -> Option<&Entity<FileTransferView>> {
        (self.tools.get(&self.focused) == Some(&SessionTool::Files))
            .then(|| self.files.get(&self.focused))
            .flatten()
    }
    pub(super) fn bind_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let previous = self.files.get(&self.focused);
        if let Some(files) = previous.filter(|files| files.read(cx).is_connected()) {
            self.sync_file_directory(self.focused, files, cx);
            cx.notify();
            return;
        }
        let Some(Pane::Terminal(pane)) = self.panes.get(&self.focused) else {
            return;
        };
        let Some(client) = pane.read(cx).sftp_client() else {
            cx.notify();
            return;
        };
        let last_browsed = previous
            .and_then(|files| files.read(cx).last_browsed_directory())
            .map(str::to_owned);
        let refocus = previous.is_some_and(|files| files.read(cx).owns_focus(window, cx));
        let files = cx.new(|cx| {
            FileTransferView::new(
                client,
                pane.clone(),
                last_browsed,
                self.window_state.prompts.clone(),
                window,
                cx,
            )
        });
        let pane_id = self.focused;
        if refocus {
            files.read(cx).focus(window, cx);
        }
        let subscription =
            cx.subscribe_in(&files, window, move |this, source, event, window, cx| {
                if this.files.get(&pane_id) != Some(source) {
                    return;
                }
                if matches!(event, FileTransferEvent::ToggleFollow) {
                    if this.focused == pane_id && this.dock_tool == Some(SessionTool::Files) {
                        this.follow_terminal_directory(window, cx);
                    }
                    return;
                }
                if matches!(event, FileTransferEvent::Updated) {
                    cx.notify();
                    return;
                }
                if matches!(event, FileTransferEvent::Hide) && this.focused == pane_id {
                    this.close_utility_panel(window, cx);
                    return;
                }
                if matches!(event, FileTransferEvent::Close) {
                    this.files.remove(&pane_id);
                    this.files_subscriptions.remove(&pane_id);
                    if this.tools.get(&pane_id) == Some(&SessionTool::Files) {
                        this.tools.remove(&pane_id);
                    }
                    if this.focused == pane_id && this.dock_tool == Some(SessionTool::Files) {
                        this.close_utility_panel(window, cx);
                    } else if this.focused == pane_id {
                        if !this.utility_is_open() {
                            this.utility_overlay = false;
                        }
                        this.sync_visibility(cx);
                        this.restore_focus(window, cx);
                    }
                    cx.notify();
                }
            });
        self.files_subscriptions.insert(pane_id, subscription);
        self.files.insert(pane_id, files);
        cx.notify();
    }
    pub(super) fn profile_open_action(&self, profile: &Profile, cx: &App) -> ProfileOpen {
        ProfileOpen::resolve(
            profile,
            std::iter::once(self.focused)
                .chain(
                    self.tabs
                        .get(self.active)
                        .into_iter()
                        .flat_map(|tab| tab.layout.leaves()),
                )
                .chain(self.tabs.iter().flat_map(|tab| tab.layout.leaves()))
                .filter_map(|id| {
                    let opened = self.pane_profiles.get(&id)?;
                    let running = matches!(self.panes.get(&id)?, Pane::Rdp(view) if view.read(cx).is_running());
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
            || self.window_state.is_locked()
            || self.modal.is_some()
            || self.input_composing(window, cx)
            || self.window_state.prompts.is_busy()
        {
            return;
        }
        self.sidebar_overlay_requested = false;
        match self.profile_open_action(&profile, cx) {
            ProfileOpen::Focus(id) => {
                self.remember_opened_connection(profile.id, cx);
                self.focus_pane(id, window, cx);
            }
            ProfileOpen::Reconnect(id) => {
                self.focus_pane(id, window, cx);
                self.reset_reconnect(id);
                self.open_profile(profile, Some(id), window, cx);
            }
            ProfileOpen::New | ProfileOpen::AnotherSsh(_) => {
                self.connect_profile(profile, None, window, cx);
            }
        }
    }

    pub(super) fn connect_profile(
        &mut self,
        profile: Profile,
        axis: Option<Axis>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.closing
            || self.window_state.is_locked()
            || self.modal.is_some()
            || self.input_composing(window, cx)
            || self.window_state.prompts.is_busy()
        {
            return;
        }
        if let Some(axis) = axis {
            if self
                .panes
                .get(&self.focused)
                .is_none_or(|pane| pane.input_composing(cx))
            {
                return;
            }
            let same_kind = matches!(
                (&profile.connection, self.panes.get(&self.focused)),
                (
                    Connection::Local(_) | Connection::Ssh(_) | Connection::Telnet(_),
                    Some(Pane::Terminal(_))
                ) | (Connection::Redis(_), Some(Pane::Redis(_)))
                    | (Connection::Pve(_), Some(Pane::Pve(_)))
                    | (Connection::Elasticsearch(_), Some(Pane::Elasticsearch(_)))
                    | (Connection::Rdp(_), Some(Pane::Rdp(_)))
                    | (
                        Connection::Mysql(_)
                            | Connection::Postgres(_)
                            | Connection::ClickHouse(_)
                            | Connection::Sqlite(_),
                        Some(Pane::Database(_))
                    )
            );
            if same_kind && !self.can_split_target(self.focused, axis, cx) {
                self.error =
                    Some(i18n_key::REDIS_THIS_PANE_IS_TOO_SMALL_TO_SPLIT_ENLARGE_THE_WINDOW.into());
                cx.notify();
                return;
            }
            if self
                .tabs
                .get(self.active)
                .is_some_and(|tab| tab.layout.leaves().len() >= 16)
            {
                self.error =
                    Some(i18n_key::WORKSPACE_A_TAB_CAN_CONTAIN_UP_TO_16_PANES_OPEN_A.into());
                cx.notify();
                return;
            }
        }
        self.sidebar_overlay_requested = false;
        self.open_profile_at(
            profile,
            None,
            axis.map(|axis| (self.focused, axis)),
            window,
            cx,
        );
    }
    pub(super) fn add_session(
        &mut self,
        profile: Profile,
        session: anyhow::Result<Session>,
        reconnect: Option<usize>,
        split: Option<(usize, Axis)>,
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
        let session = if let Some(id) = reconnect {
            if !self.panes.contains_key(&id) {
                return;
            }
            let session = match session {
                Ok(session) => session,
                Err(error) => {
                    self.error = Some(Message::from_error(error));
                    cx.notify();
                    return;
                }
            };
            if let Some(Pane::Terminal(pane)) = self.panes.get(&id) {
                let refocus = self.reconnect_focus(id, window, cx);
                let same_target = self.pane_profiles.get(&id).is_some_and(|previous| {
                    same_ssh_target(&previous.connection, &profile.connection)
                });
                let directory = same_target
                    .then(|| pane.read(cx).reconnect_directory())
                    .flatten();
                // Keep the disconnected browser until the new SSH transport can provide SFTP.
                // A different route or login must start with a fresh browser.
                if !same_target {
                    self.files.remove(&id);
                    self.files_subscriptions.remove(&id);
                    if self.tools.get(&id) == Some(&SessionTool::Files) {
                        self.tools.remove(&id);
                    }
                }
                pane.update(cx, |pane, cx| {
                    pane.reconnect(session, cx);
                    pane.offer_restore_directory(directory, cx);
                    pane.set_title(title, cx);
                    pane.set_profile(&profile, cx);
                });
                self.finish_reconnect(id, profile, refocus, window, cx);
                return;
            }
            Ok(session)
        } else {
            session
        };
        let id = reconnect.unwrap_or_else(|| self.id());
        let refocus = self.reconnect_focus(id, window, cx);
        let entity = cx.new(|cx| {
            let mut pane = TerminalView::new(
                id,
                title,
                session,
                &self.config.settings,
                self.window_state.clone(),
                window,
                cx,
            );
            pane.set_profile(&profile, cx);
            pane
        });
        let subscription = cx.subscribe_in(&entity, window, |this, _entity, event, window, cx| {
            this.pane_event(event, window, cx)
        });
        if let Some(previous) = self.panes.insert(id, Pane::Terminal(entity)) {
            self.files.remove(&id);
            self.files_subscriptions.remove(&id);
            self.command_views.remove(&id);
            self.command_subscriptions.remove(&id);
            self.tools.remove(&id);
            previous.close(cx);
        }
        self.subscriptions.insert(id, subscription);
        if reconnect.is_some() {
            self.finish_reconnect(id, profile, refocus, window, cx);
        } else {
            self.place_pane(id, profile, split, window, cx);
        }
    }
    pub(super) fn add_redis(
        &mut self,
        profile: Profile,
        launch: RedisLaunch,
        reconnect: Option<usize>,
        split: Option<(usize, Axis)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if reconnect.is_some_and(|id| !self.panes.contains_key(&id)) {
            return;
        }
        let id = reconnect.unwrap_or_else(|| self.id());
        let refocus = self.reconnect_focus(id, window, cx);
        let view = cx.new(|cx| {
            RedisView::new(
                id,
                profile.name.clone(),
                launch,
                self.window_state.clone(),
                window,
                cx,
            )
        });
        let subscription = cx.subscribe_in(&view, window, |this, _, event, window, cx| {
            this.pane_event(event, window, cx)
        });
        if let Some(previous) = self.panes.insert(id, Pane::Redis(view)) {
            self.files.remove(&id);
            self.files_subscriptions.remove(&id);
            self.command_views.remove(&id);
            self.command_subscriptions.remove(&id);
            self.tools.remove(&id);
            previous.close(cx);
        }
        self.subscriptions.insert(id, subscription);
        if reconnect.is_some() {
            self.finish_reconnect(id, profile, refocus, window, cx);
        } else {
            self.place_pane(id, profile, split, window, cx);
        }
    }
    pub(super) fn add_elasticsearch(
        &mut self,
        profile: Profile,
        launch: ElasticsearchLaunch,
        reconnect: Option<usize>,
        split: Option<(usize, Axis)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if reconnect.is_some_and(|id| !self.panes.contains_key(&id)) {
            return;
        }
        let id = reconnect.unwrap_or_else(|| self.id());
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
                self.window_state.clone(),
                window,
                cx,
            )
        });
        if let Some(draft) = draft {
            view.update(cx, |view, cx| view.restore_draft(draft, cx));
        }
        let subscription = cx.subscribe_in(&view, window, |this, _, event, window, cx| {
            this.pane_event(event, window, cx)
        });
        if let Some(previous) = self.panes.insert(id, Pane::Elasticsearch(view)) {
            self.files.remove(&id);
            self.files_subscriptions.remove(&id);
            self.command_views.remove(&id);
            self.command_subscriptions.remove(&id);
            self.tools.remove(&id);
            previous.close(cx);
        }
        self.subscriptions.insert(id, subscription);
        if reconnect.is_some() {
            self.finish_reconnect(id, profile, refocus, window, cx);
        } else {
            self.place_pane(id, profile, split, window, cx);
        }
    }
    pub(super) fn add_database(
        &mut self,
        profile: Profile,
        launch: DatabaseLaunch,
        reconnect: Option<usize>,
        split: Option<(usize, Axis)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if reconnect.is_some_and(|id| !self.panes.contains_key(&id)) {
            return;
        }
        let id = reconnect.unwrap_or_else(|| self.id());
        let refocus = self.reconnect_focus(id, window, cx);
        let draft = self.panes.get(&id).and_then(|pane| match pane {
            Pane::Database(view) if view.read(cx).engine() == launch.config.engine() => {
                Some(view.read(cx).draft(cx))
            }
            _ => None,
        });
        let view =
            cx.new(|cx| DatabaseView::new(id, launch, self.window_state.clone(), window, cx));
        if let Some(draft) = draft {
            view.update(cx, |view, cx| view.restore_draft(draft, cx));
        }
        let subscription = cx.subscribe_in(&view, window, |this, _, event, window, cx| {
            this.pane_event(event, window, cx)
        });
        if let Some(previous) = self.panes.insert(id, Pane::Database(view)) {
            self.files.remove(&id);
            self.files_subscriptions.remove(&id);
            self.command_views.remove(&id);
            self.command_subscriptions.remove(&id);
            self.tools.remove(&id);
            previous.close(cx);
        }
        self.subscriptions.insert(id, subscription);
        // Keep the saved identity as the baseline; the view owns its current database.
        let profile = self
            .config
            .profiles
            .iter()
            .find(|saved| saved.id == profile.id)
            .cloned()
            .unwrap_or(profile);
        if reconnect.is_some() {
            self.finish_reconnect(id, profile, refocus, window, cx);
        } else {
            self.place_pane(id, profile, split, window, cx);
        }
    }
    pub(super) fn add_rdp(
        &mut self,
        profile: Profile,
        mut launch: RdpLaunch,
        reconnect: Option<usize>,
        split: Option<(usize, Axis)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if reconnect.is_some_and(|id| !self.panes.contains_key(&id)) {
            return;
        }
        let id = reconnect.unwrap_or_else(|| self.id());
        let refocus = self.reconnect_focus(id, window, cx);
        let (preview, audio_muted) = match self.panes.get(&id) {
            Some(Pane::Rdp(previous)) => previous.update(cx, |view, _| {
                launch.view = Some(view.view_state());
                (
                    view.take_desktop_preview(&launch.config),
                    view.manually_muted(),
                )
            }),
            _ => (None, false),
        };
        let view = cx.new(|cx| {
            RdpView::new(
                id,
                profile.name.clone(),
                launch,
                audio_muted,
                self.window_state.clone(),
                window,
                cx,
            )
        });
        if let Some(preview) = preview {
            view.update(cx, |view, cx| view.restore_desktop_preview(preview, cx));
        }
        let subscription = cx.subscribe_in(&view, window, |this, _, event, window, cx| {
            this.pane_event(event, window, cx)
        });
        if let Some(previous) = self.panes.insert(id, Pane::Rdp(view)) {
            self.files.remove(&id);
            self.files_subscriptions.remove(&id);
            self.command_views.remove(&id);
            self.command_subscriptions.remove(&id);
            self.tools.remove(&id);
            previous.close(cx);
        }
        self.subscriptions.insert(id, subscription);
        if reconnect.is_some() {
            self.finish_reconnect(id, profile, refocus, window, cx);
        } else {
            self.place_pane(id, profile, split, window, cx);
        }
    }

    fn reconnect_focus(&self, id: usize, window: &Window, cx: &App) -> ReconnectFocus {
        if self.focused != id {
            ReconnectFocus::Elsewhere
        } else if self.utility_focus.contains_focused(window, cx) {
            ReconnectFocus::Tool
        } else if self
            .panes
            .get(&id)
            .is_some_and(|pane| pane.focus_handle(cx).contains_focused(window, cx))
        {
            ReconnectFocus::Pane
        } else {
            ReconnectFocus::Elsewhere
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
        for tab in &mut self.tabs {
            if matches!(tab.layout, PaneNode::Leaf(pane_id) if pane_id == id) {
                tab.title = profile.name.clone();
            }
        }
        self.session_names.assign(id, &profile, None);
        self.pane_profiles.insert(id, profile);
        self.refresh_session_name(id, cx);
        self.regroup_tabs();
        if self.utility_overlay && !self.utility_is_open() {
            self.utility_overlay = false;
        }
        self.sync_visibility(cx);
        if !self.lock_screen.locked {
            if let Some(tab) = self.tabs.get(self.active) {
                window.set_window_title(&format!("{} — RustTerm", self.workspace_tab_title(tab)));
            }
            if self.focused == id
                && self.modal.is_none()
                && !self.palette.open
                && !self.authentication.read(cx).is_active()
                && !self.window_state.prompts.is_busy()
                && !self.input_composing(window, cx)
            {
                match refocus {
                    ReconnectFocus::Pane => self.restore_focus(window, cx),
                    ReconnectFocus::Tool
                        if self.utility_is_open() && !self.tools.contains_key(&id) =>
                    {
                        self.utility_focus.focus(window)
                    }
                    _ => {}
                }
            }
        }
        cx.notify();
    }
    fn discard_unplaced_pane(&mut self, id: usize, error: &'static str, cx: &mut Context<Self>) {
        self.error = Some(error.into());
        if let Some(pane) = self.panes.remove(&id) {
            pane.close(cx);
        }
        self.subscriptions.remove(&id);
        cx.notify();
    }

    fn place_pane(
        &mut self,
        id: usize,
        profile: Profile,
        split: Option<(usize, Axis)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let split_destination = match split {
            Some((target, axis)) => {
                let Some(tab) = self
                    .tabs
                    .iter()
                    .position(|tab| tab.layout.leaves().contains(&target))
                else {
                    self.discard_unplaced_pane(
                        id,
                        i18n_key::WORKSPACE_THE_TARGET_PANE_WAS_CLOSED_CHOOSE_A_DESTINATION_AND_CONNECT,
                        cx,
                    );
                    return;
                };
                let Some(extent) = self
                    .fitted_layout(&self.tabs[tab], cx)
                    .pane_size(target, self.terminal_size)
                else {
                    self.discard_unplaced_pane(id, i18n_key::WORKSPACE_THE_TARGET_PANE_WAS_CLOSED_CHOOSE_A_DESTINATION_AND_CONNECT, cx);
                    return;
                };
                let existing = self.panes[&target].minimum_size(cx);
                let incoming = self.panes[&id].minimum_size(cx);
                let ratio = if self.terminal_size == (0., 0.) {
                    // Initial local panes are created before the first layout pass.
                    Some(0.5)
                } else {
                    split_ratio(axis, extent, existing, incoming)
                };
                let Some(ratio) = ratio else {
                    self.discard_unplaced_pane(
                        id,
                        i18n_key::REDIS_THIS_PANE_IS_TOO_SMALL_TO_SPLIT_ENLARGE_THE_WINDOW,
                        cx,
                    );
                    return;
                };
                Some((tab, target, axis, ratio))
            }
            None => None,
        };
        let destination = if let Some((tab, target, axis, ratio)) = split_destination {
            let split_id = self.id();
            let inserted = self.tabs[tab]
                .layout
                .split(target, id, split_id, axis, ratio);
            if !inserted {
                self.discard_unplaced_pane(
                    id,
                    i18n_key::WORKSPACE_THE_TARGET_PANE_WAS_CLOSED_CHOOSE_A_DESTINATION_AND_CONNECT,
                    cx,
                );
                return;
            }
            tab
        } else {
            let tab_id = self.id();
            self.tabs.push(Tab {
                id: tab_id,
                title: profile.name.clone(),
                pinned: false,
                layout: PaneNode::Leaf(id),
                focused: id,
            });
            self.tabs.len() - 1
        };
        self.remember_opened_connection(profile.id, cx);
        let saved_number = self.restoring_session_number(profile.id);
        self.session_names.assign(id, &profile, saved_number);
        self.pane_profiles.insert(id, profile);
        self.refresh_session_name(id, cx);
        self.zoomed = None;
        self.focused = id;
        self.tabs[destination].focused = id;
        self.set_active(destination, window, cx);
        self.window_state.record("session-created", id);
        self.capture_restored_pane(id, window, cx);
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
        match event {
            PaneEvent::CommandFinished {
                index,
                run,
                command,
            } => {
                self.command_notice = Some(super::command_notice::CommandNotice {
                    pane: *index,
                    run: *run,
                    command: command.clone(),
                });
            }
            PaneEvent::RevealRemotePath { index, run, path } => {
                if self.focused == *index
                    && matches!(self.panes.get(index), Some(Pane::Terminal(pane)) if pane.read(cx).history_run() == Some(*run))
                {
                    self.open_session_tool(SessionTool::Files, window, cx);
                    if let Some(files) = self.files.get(index) {
                        files.update(cx, |files, cx| files.reveal_path(path.clone(), cx));
                    }
                }
            }
            PaneEvent::DirectoryChanged(id) => {
                if *id != self.focused || self.active_files().is_none() {
                    return;
                }
            }
            PaneEvent::Focused(id) => {
                if let Some(tab) = self.tabs.get_mut(self.active)
                    && tab.layout.leaves().contains(id)
                {
                    self.focused = *id;
                    tab.focused = *id;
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
                let ids = self
                    .tabs
                    .get(self.active)
                    .map(|tab| tab.layout.leaves())
                    .unwrap_or_default();
                if !ids.is_empty() {
                    let current = ids.iter().position(|id| *id == self.focused).unwrap_or(0);
                    self.focus_pane(ids[(current + 1) % ids.len()], window, cx);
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
            PaneEvent::Files => self.toggle_tool(SessionTool::Files, window, cx),
            PaneEvent::Commands => self.toggle_tool(SessionTool::Commands, window, cx),
            PaneEvent::Docker => self.toggle_tool(SessionTool::Docker, window, cx),
            PaneEvent::Ports => self.toggle_tool(SessionTool::Ports, window, cx),
            PaneEvent::Resources => self.toggle_tool(SessionTool::Resources, window, cx),
            PaneEvent::StopReconnect(id) => self.stop_pane_retry(*id, cx),
            PaneEvent::Reconnect(id) => {
                // Ignore a queued terminal retry if another attempt already started.
                if matches!(self.panes.get(id), Some(Pane::Terminal(view)) if view.read(cx).is_running())
                {
                    return;
                }
                if self.reconnect_container(*id, cx) {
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
                if let Some(mut profile) = self.profile_for_pane(*index, cx) {
                    let config = match &mut profile.connection {
                        Connection::Mysql(config)
                        | Connection::Postgres(config)
                        | Connection::ClickHouse(config) => config,
                        _ => return,
                    };
                    config.database = database.clone();
                    if let Err(error) = config.validate() {
                        self.error = Some(Message::from_error(error));
                    } else {
                        self.reset_reconnect(*index);
                        self.open_profile(profile, Some(*index), window, cx);
                    }
                }
            }
            PaneEvent::RdpViewChanged { index, view } => {
                if let Some(profile) = self.pane_profiles.get(index)
                    && matches!(profile.connection, Connection::Rdp(_))
                {
                    self.config.rdp_views.insert(profile.id, *view);
                    self.mark_workspace_dirty(cx);
                }
            }
            PaneEvent::RdpCertificateTrusted { index, fingerprint }
            | PaneEvent::PveCertificateTrusted { index, fingerprint } => {
                self.remember_server_certificate(*index, fingerprint, cx);
            }
            PaneEvent::Close(id) => self.confirm_close(vec![*id], window, cx),
            PaneEvent::Activity => {
                for (id, pane) in &self.panes {
                    let state = pane.diagnostic_state(cx);
                    if self.diagnostic_states.insert(*id, state) != Some(state) {
                        self.window_state.record(state, *id);
                    }
                }
            }
        }
        cx.notify();
    }
    pub(super) fn split(&mut self, axis: Axis, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(profile) = self.profile_for_pane(self.focused, cx) {
            self.connect_profile(profile, Some(axis), window, cx);
        }
    }
    pub(super) fn remove_panes(
        &mut self,
        ids: &[usize],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous_tabs: Vec<_> = self.tabs.iter().map(|tab| tab.id).collect();
        for id in ids {
            self.tools.remove(id);
            self.command_views.remove(id);
            self.command_subscriptions.remove(id);
            self.files.remove(id);
            self.files_subscriptions.remove(id);
            if let Some(pane) = self.panes.remove(id) {
                pane.close(cx);
            }
            self.subscriptions.remove(id);
            self.pane_profiles.remove(id);
            self.session_names.remove(*id);
            self.diagnostic_states.remove(id);
            self.window_state.record("session-closed", *id);
        }
        self.tabs = std::mem::take(&mut self.tabs)
            .into_iter()
            .filter_map(|mut tab| {
                let mut layout = Some(tab.layout.clone());
                for id in ids {
                    layout = layout.and_then(|node| node.remove(*id));
                }
                layout.map(|node| {
                    tab.layout = node;
                    tab
                })
            })
            .collect();
        self.split_bounds.clear();
        self.dragging = None;
        let active_id = self.tab_history.after_close(
            self.config.settings.tab_switch_order,
            &previous_tabs,
            self.active,
            self.tabs.iter().map(|tab| tab.id),
        );
        self.active = active_id
            .and_then(|id| self.tabs.iter().position(|tab| tab.id == id))
            .unwrap_or(0);
        self.set_active(self.active, window, cx);
        cx.notify();
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProfileOpen {
    New,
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
        if let Connection::Rdp(target) = &profile.connection {
            let mut same_target = None;
            let mut old_target = None;
            for (id, opened, running) in matching {
                let Connection::Rdp(previous) = &opened.connection else {
                    continue;
                };
                if previous.same_auth_identity(target) {
                    if running {
                        return Self::Focus(id);
                    }
                    same_target.get_or_insert(id);
                } else if !running {
                    old_target.get_or_insert(id);
                }
            }
            return same_target
                .or(old_target)
                .map_or(Self::New, Self::Reconnect);
        }
        let mut matching = matching.map(|(id, _, _)| id);
        let Some(first) = matching.next() else {
            return Self::New;
        };
        if matches!(profile.connection, Connection::Ssh(_)) {
            // The focus-first iterator also visits these panes in tab order.
            let distinct: std::collections::HashSet<_> =
                std::iter::once(first).chain(matching).collect();
            Self::AnotherSsh(distinct.len())
        } else {
            Self::Focus(first)
        }
    }

    pub(super) fn hint(self, connection: &Connection) -> Option<String> {
        match self {
            Self::New => None,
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

fn profile_for_launch(original: &Profile, profiles: &[Profile]) -> Profile {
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
    rustterm::config::CstpGateway::same_route(previous.vpn.as_ref(), next.vpn.as_ref())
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
        let (workspace, cx) = app.add_window_view(|window, cx| {
            Workspace::new(
                AppConfig::default(),
                paths,
                lock,
                Startup {
                    profile: initial,
                    panes: 1,
                    restore: false,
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
                    this.add_rdp(
                        Profile::rdp("Desktop", config.clone()),
                        RdpLaunch {
                            reconnect: None,
                            config,
                            ssh: None,
                            view: None,
                            secret: Secret::new(String::new()),
                        },
                        replace,
                        None,
                        window,
                        cx,
                    );
                    let pane = replace.unwrap_or(this.focused);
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
        cx.simulate_keystrokes("up enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.update(|window, cx| {
            let ws = workspace.read(cx);
            assert_eq!(ws.focused, first_pane);
            assert_eq!(ws.visible_ids(), [first_pane]);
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
        cx.update(|_, cx| assert_eq!(workspace.read(cx).focused, second_pane));

        let (_, replacement) = open("replacement", Some(first_pane), cx);
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                let switch = |target: &Entity<RdpView>| PaneEvent::SwitchDesktop {
                    from: second.entity_id(),
                    to: target.entity_id(),
                    lock_epoch: ws.window_state.prompts.lock_epoch(),
                };
                let stale = switch(&first);
                let valid = switch(&replacement);
                ws.pane_event(&stale, window, cx);
                assert_eq!(ws.focused, second_pane);
                ws.lock_screen.locked = true;
                ws.pane_event(&valid, window, cx);
                assert_eq!(ws.focused, second_pane);
            })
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
            Profile::local("Local", Default::default()),
        ] {
            let mut other = profile.clone();
            other.id = rustterm::config::Uuid::new_v4();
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
                    changed.vpn = Some(rustterm::config::CstpGateway {
                        url: "https://vpn.example.test".into(),
                        username: "office".into(),
                        credential: None,
                    })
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
