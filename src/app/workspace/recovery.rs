use super::{Modal, Tab, Workspace};
use crate::app::layout::{Axis, PaneNode};
use crate::app::pane::{Pane, RetryProgress};
use crate::app::text_input::TextInput;
use crate::app::{pane::PaneEvent, ui};
use gpui::{AnyElement, Context, Entity, MouseButton, Window, div, prelude::*, px, rgb};
use rustterm::config::{
    AuthMethod, Connection, CredentialRef, CredentialStore, ProcessCredentialStore, Profile,
    RedisTopology, Secret, SshConfig, Uuid,
};
use rustterm::i18n::messages as i18n_key;
use rustterm::i18n::{Message, tr};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use rustterm::config::{PanePosition, SavedLayout, SavedTab, WorkspaceSnapshot};
use std::{collections::VecDeque, time::Instant};

mod windows;

#[derive(Default)]
pub(super) struct Recovery {
    restoring: Option<Restore>,
    task: Option<gpui::Task<()>>,
    save_task: Option<gpui::Task<()>>,
    pending_save: bool,
    retry_task: Option<gpui::Task<()>>,
    retries: HashMap<usize, Retry>,
    stopped: HashMap<usize, StoppedRetry>,
}
enum StoppedRetry {
    Summary,
    Notice(Message),
    // Dismissing a notice must not re-arm the retry timer.
    Dismissed,
}
struct Restore {
    snapshot: WorkspaceSnapshot,
    pending: VecDeque<usize>,
    current: Option<(usize, Uuid)>,
    restored: HashMap<usize, usize>,
}
struct Retry {
    attempts: u32,
    due: Instant,
    connecting: bool,
    credentials: Option<gpui::Task<()>>,
}

enum ReconnectCredential {
    Empty,
    Stored(CredentialRef),
}

impl ReconnectCredential {
    fn load(self) -> Result<Secret, rustterm::config::credentials::CredentialError> {
        match self {
            Self::Empty => Ok(Secret::new(String::new())),
            Self::Stored(reference) => ProcessCredentialStore::new().get(reference),
        }
    }
}

fn reconnect_credential(connection: &Connection) -> Option<ReconnectCredential> {
    match connection {
        Connection::Ssh(SshConfig {
            auth: AuthMethod::KeyboardInteractive,
            ..
        }) => None,
        Connection::Redis(config) if config.topology == RedisTopology::Sentinel => None,
        _ if connection.credential_ref().is_some() => {
            connection.credential_ref().map(ReconnectCredential::Stored)
        }
        Connection::Ssh(SshConfig {
            auth:
                AuthMethod::Agent { .. } | AuthMethod::PrivateKey { .. } | AuthMethod::ManagedKey { .. },
            ..
        })
        | Connection::Telnet(_)
        | Connection::Sqlite(_) => Some(ReconnectCredential::Empty),
        Connection::Elasticsearch(config)
            if config.auth == rustterm::config::ElasticsearchAuth::None =>
        {
            Some(ReconnectCredential::Empty)
        }
        Connection::Redis(config) if config.username.is_none() => Some(ReconnectCredential::Empty),
        _ => None,
    }
}

impl Recovery {
    fn progress(&self, id: usize, now: Instant) -> Option<RetryProgress> {
        if let Some(retry) = self.retries.get(&id) {
            return Some(if retry.connecting || retry.credentials.is_some() {
                RetryProgress::Connecting {
                    attempt: retry.attempts + u32::from(!retry.connecting),
                }
            } else {
                RetryProgress::Waiting {
                    attempt: retry.attempts + 1,
                    seconds: retry
                        .due
                        .saturating_duration_since(now)
                        .as_millis()
                        .div_ceil(1000) as u64,
                }
            });
        }
        match self.stopped.get(&id)? {
            StoppedRetry::Dismissed => None,
            _ => Some(RetryProgress::Stopped),
        }
    }

    fn stop_reconnect(&mut self, id: usize, stop: StoppedRetry) {
        self.retries.remove(&id);
        self.stopped.insert(id, stop);
    }

    pub(super) fn pause_reconnect(&mut self, id: usize, reason: Message) {
        self.stop_reconnect(id, StoppedRetry::Notice(reason));
    }

    fn reset(&mut self, id: usize) {
        self.retries.remove(&id);
        self.stopped.remove(&id);
    }

    fn retry_ready(
        &mut self,
        id: usize,
        connected: bool,
        running: bool,
        retryable: bool,
        now: Instant,
    ) -> bool {
        if connected {
            self.reset(id);
            return false;
        }
        if running || self.stopped.contains_key(&id) {
            return false;
        }
        if !retryable {
            if self.retries.remove(&id).is_some() {
                self.stopped.insert(id, StoppedRetry::Summary);
            }
            return false;
        }
        let retry = self.retries.entry(id).or_insert(Retry {
            attempts: 0,
            due: now + Duration::from_secs(2),
            connecting: false,
            credentials: None,
        });
        if retry.credentials.is_some() {
            return false;
        }
        if retry.connecting {
            retry.connecting = false;
            retry.due = now + retry_delay(retry.attempts);
        }
        if retry.attempts >= 5 {
            self.stop_reconnect(id, StoppedRetry::Summary);
            return false;
        }
        now >= retry.due
    }
}

impl Workspace {
    pub(super) fn stop_pane_retry(&mut self, id: usize, cx: &mut Context<Self>) {
        let Some(retry) = self.recovery.retries.get(&id) else {
            return;
        };
        let connecting = retry.connecting;
        self.recovery.stop_reconnect(id, StoppedRetry::Summary);
        if connecting
            && let Some(pane) = self.panes.get(&id)
            && pane.is_running(cx)
            && pane.diagnostic_state(cx) != "connected"
        {
            match pane {
                Pane::Terminal(view) => view.update(cx, |view, cx| view.disconnect(cx)),
                Pane::Rdp(view) => view.update(cx, |view, cx| view.disconnect_or_reconnect(cx)),
                _ => {}
            }
        }
        cx.notify();
    }

    pub(super) fn render_reconnect_progress(
        &self,
        id: usize,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pane = self.panes.get(&id)?;
        let progress = self.recovery.progress(id, Instant::now());
        let notice = match self.recovery.stopped.get(&id) {
            Some(StoppedRetry::Notice(message)) => Some(message),
            _ => None,
        };
        if let Pane::Terminal(view) = pane
            && view.read(cx).is_ssh()
        {
            // SSH already renders retry progress in its header. Only show a separate notice.
            view.update(cx, |view, cx| {
                view.set_retry_progress(progress.filter(|_| notice.is_none()), cx)
            });
            notice?;
        }
        let progress = progress?;
        let running = pane.is_running(cx);
        if pane.diagnostic_state(cx) == "connected"
            || (running && progress == RetryProgress::Stopped)
        {
            return None;
        }
        let (content, can_retry) = if let Some(message) = notice {
            (
                ui::copyable_error(message.render()),
                matches!(pane, Pane::Rdp(_))
                    && self
                        .pane_profiles
                        .change(id, &self.config.profiles)
                        .is_none(),
            )
        } else {
            let detail = match pane {
                Pane::Terminal(_) => i18n_key::WORKSPACE_RETRY_SSH_DETAIL,
                Pane::Rdp(_) => i18n_key::WORKSPACE_RETRY_RDP_DETAIL,
                _ => return None,
            };
            let content = div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(progress.label())
                .child(div().text_color(rgb(ui::colors().muted)).child(tr(detail)));
            (
                content,
                !running && !matches!(progress, RetryProgress::Connecting { .. }),
            )
        };
        Some(
            div()
                .id(("reconnect-progress", id))
                .absolute()
                .occlude()
                .left(px(8.))
                .right(px(8.))
                .bottom(px(30.))
                .p(px(8.))
                .rounded(px(4.))
                .border_1()
                .border_color(rgb(ui::colors().border))
                .bg(rgb(ui::colors().raised))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .text_size(px(11.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(content.flex_1().min_w(px(140.)))
                .when(can_retry, |d| {
                    d.child(
                        ui::text_button(
                            ("retry-now", id),
                            i18n_key::WORKSPACE_RETRY_NOW,
                            ui::ButtonStyle::Neutral,
                        )
                        .debug_selector(|| "retry-now".into())
                        .tab_index(0)
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                if this.panes.get(&id).is_some_and(|pane| !pane.is_running(cx)) {
                                    this.pane_event(&PaneEvent::Reconnect(id), window, cx);
                                }
                            },
                        )),
                    )
                })
                .child(if progress == RetryProgress::Stopped {
                    ui::icon_button(
                        ("dismiss-reconnect-notice", id),
                        ui::Icon::Close,
                        i18n_key::TERMINAL_DISMISS_NOTIFICATION,
                    )
                    .debug_selector(|| "dismiss-reconnect-notice".into())
                    .tab_index(0)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(stop) = this.recovery.stopped.get_mut(&id) {
                            *stop = StoppedRetry::Dismissed;
                            cx.notify();
                        }
                    }))
                } else {
                    ui::text_button(
                        ("retry-stop", id),
                        i18n_key::WORKSPACE_RETRY_STOP,
                        ui::ButtonStyle::Neutral,
                    )
                    .tab_index(0)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.stop_pane_retry(id, cx);
                    }))
                })
                .into_any_element(),
        )
    }

    fn pause_reconnect_for_authentication(
        &mut self,
        id: usize,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        self.recovery.pause_reconnect(id, rustterm::msg!(
            i18n_key::WORKSPACE_AUTOMATIC_RECONNECT_PAUSED_FOR_NAME_RECONNECT_MANUALLY_TO_AUTHENTICATE,
            name = self.session_names.name(id, name)
        ));
        cx.notify();
    }

    pub(super) fn pause_if_target_changed(&mut self, id: usize, cx: &mut Context<Self>) -> bool {
        let Some(change) = self.pane_profiles.change(id, &self.config.profiles) else {
            return false;
        };
        self.recovery.pause_reconnect(id, change.message().into());
        cx.notify();
        true
    }

    pub(super) fn reject_changed_target(&mut self, id: usize, cx: &mut Context<Self>) -> bool {
        let Some(change) = self.pane_profiles.change(id, &self.config.profiles) else {
            return false;
        };
        self.recovery.stop_reconnect(id, StoppedRetry::Dismissed);
        self.notices
            .report(super::NoticeSource::Session(id), change.message().into());
        cx.notify();
        true
    }

    fn reconnect_in_background(
        &mut self,
        profile: Profile,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pause_if_target_changed(id, cx) {
            return;
        }
        let Some(credential) = reconnect_credential(&profile.connection) else {
            self.pause_reconnect_for_authentication(id, &profile.name, cx);
            return;
        };
        let tunnel = if let Some(route) = profile.connection.ssh_profile() {
            let Some(tunnel) = self
                .config
                .profiles
                .iter()
                .find(|candidate| {
                    candidate.id == route && matches!(candidate.connection, Connection::Ssh(_))
                })
                .cloned()
            else {
                self.recovery
                    .pause_reconnect(id, i18n_key::CONNECTIONS_SSH_ROUTE_UNAVAILABLE.into());
                cx.notify();
                return;
            };
            let Some(credential) = reconnect_credential(&tunnel.connection) else {
                self.pause_reconnect_for_authentication(id, &profile.name, cx);
                return;
            };
            Some((tunnel, credential))
        } else {
            None
        };
        let route = tunnel.as_ref().map(|(profile, _)| profile.clone());
        let load = cx.background_executor().spawn(async move {
            let secret = credential.load()?;
            let tunnel = tunnel
                .map(|(profile, credential)| credential.load().map(|secret| (profile, secret)))
                .transpose()?;
            Ok::<_, rustterm::config::credentials::CredentialError>((secret, tunnel))
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = load.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(retry) = this.recovery.retries.get_mut(&id) else {
                    return;
                };
                retry.credentials = None;
                if this.closing {
                    return;
                }
                if this.window_state.is_locked()
                    || this.retry_window_busy(id, window, cx)
                    || this.authentication.read(cx).is_active()
                    || this.window_state.prompts.is_busy()
                {
                    if let Some(retry) = this.recovery.retries.get_mut(&id) {
                        retry.due = Instant::now() + Duration::from_secs(2);
                    }
                    return;
                }
                if this.pause_if_target_changed(id, cx) {
                    return;
                }
                let current = this.profile_for_pane(id, cx).filter(|current| {
                    current.id == profile.id && current.connection == profile.connection
                });
                let route_matches = route.as_ref().is_none_or(|route| {
                    this.config.profiles.iter().any(|current| {
                        current.id == route.id && current.connection == route.connection
                    })
                });
                let Some(current) = current.filter(|_| route_matches) else {
                    this.recovery.retries.remove(&id);
                    return;
                };
                match result {
                    Ok((secret, tunnel)) => {
                        let retry = this.recovery.retries.get_mut(&id).unwrap();
                        retry.attempts += 1;
                        retry.connecting = true;
                        this.reconnect_with_credentials(current, id, secret, tunnel, window, cx);
                    }
                    Err(error) => {
                        this.recovery.pause_reconnect(id, rustterm::msg!(
                            i18n_key::WORKSPACE_COULD_NOT_LOAD_SAVED_CREDENTIALS_FOR_NAME_RECONNECT_MANUALLY_ERROR,
                            name = current.name,
                            error = Message::from_error(error)
                        ));
                    }
                }
                cx.notify();
            });
        });
        if let Some(retry) = self.recovery.retries.get_mut(&id) {
            retry.credentials = Some(task);
        }
    }

    pub(super) fn reset_reconnect(&mut self, id: usize) {
        self.recovery.reset(id);
    }
    pub(super) fn try_saved_authentication(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing
            || self.lock_screen.locked
            || self.ui_for(window).palette.is_open()
            || self.window_state.prompts.is_busy()
            || self.ui_for(window).dialog.composing(cx)
            || self.authentication.read(cx).is_active()
            || self.ui_for(window).dialog.auth_credentials_loading()
        {
            return;
        }
        let Some(Modal::Auth {
            profile,
            reconnect,
            secret,
            secondary_secret,
            tunnel,
            auto_connect,
            ..
        }) = &self.ui_for(window).dialog.modal
        else {
            return;
        };
        let recovering = window.window_handle() == self.main_window
            && self
                .recovery
                .restoring
                .as_ref()
                .is_some_and(|restore| restore.current.is_some())
            || reconnect.is_some_and(|retry| {
                self.recovery
                    .retries
                    .get(&retry.pane())
                    .is_some_and(|retry| retry.connecting)
            });
        if (!auto_connect && !recovering) || secondary_secret.is_some() {
            return;
        }
        let ready = |profile: &Profile, input: &Entity<TextInput>| {
            (self.ui_for(window).dialog.credential_state(input) == super::CredentialState::Saved
                || (super::connections::credential_optional(profile)
                    && input.read(cx).value().is_empty()))
                && (!super::connections::needs_password(profile)
                    || !input.read(cx).value().is_empty())
        };
        if ready(profile, secret)
            && tunnel
                .as_ref()
                .is_none_or(|tunnel| ready(&tunnel.profile, &tunnel.secret))
        {
            self.authenticate(window, cx);
        }
    }
    pub(super) fn restore_saved_workspace(
        &mut self,
        requested: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.start_reconnect_worker(window, cx);
        if !requested || !self.config.settings.restore_workspace || self.config.workspace.is_empty()
        {
            return false;
        }
        let snapshot = self.config.workspace.clone();
        self.recovery.restoring = Some(Restore {
            pending: (0..snapshot.panes.len()).collect(),
            snapshot,
            current: None,
            restored: HashMap::new(),
        });
        self.recovery.task = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                gpui::Timer::after(Duration::from_millis(80)).await;
                let keep = this
                    .update_in(cx, |this, window, cx| this.advance_restore(window, cx))
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));
        true
    }

    fn advance_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.closing {
            self.recovery.restoring = None;
            return false;
        }
        self.try_saved_authentication(window, cx);
        if self.lock_screen.locked
            || self.main_ui.blocks_session_change()
            || self.main_ui.menu.open.is_some()
            || self.main_ui.dragging.is_some()
            || self.authentication.read(cx).is_active()
            || self.window_state.prompts.is_busy()
        {
            return true;
        }
        let Some(restore) = self.recovery.restoring.as_mut() else {
            return false;
        };
        // A dismissed authentication form skips that pane. Successfully created
        // panes clear current in place_pane, before the next queue iteration.
        restore.current = None;
        let Some(index) = restore.pending.pop_front() else {
            if let Some(restore) = self.recovery.restoring.take() {
                self.finish_restore(restore, window, cx);
            }
            return false;
        };
        let position = restore.snapshot.panes[index].clone();
        let Some(profile) = profile_at_position(&position, &self.config.profiles) else {
            return true;
        };
        restore.current = Some((index, profile.id));
        self.open_profile(profile, None, window, cx);
        cx.notify();
        true
    }

    pub(super) fn restored_position(
        &self,
        profile: Uuid,
        window: &Window,
    ) -> Option<&PanePosition> {
        let restore = self.recovery.restoring.as_ref()?;
        let (index, expected) = restore.current?;
        if window.window_handle() != self.main_window || profile != expected {
            return None;
        }
        restore.snapshot.panes.get(index)
    }

    pub(super) fn capture_restored_pane(&mut self, id: usize, cx: &mut Context<Self>) {
        let Some(restore) = &mut self.recovery.restoring else {
            return;
        };
        let Some((index, _)) = restore.current.take() else {
            return;
        };
        restore.restored.insert(index, id);
        let position = &restore.snapshot.panes[index];
        if let Some(Pane::Redis(view)) = self.panes.get(&id) {
            view.update(cx, |view, cx| view.restore_position(position, cx));
        }
        if let Some(Pane::Terminal(view)) = self.panes.get(&id)
            && self.pane_profiles.get(&id).is_some_and(|profile| {
                matches!(
                    profile.connection,
                    Connection::Ssh(_) | Connection::Telnet(_)
                )
            })
            && let Some(directory) = &position.directory
        {
            view.update(cx, |view, cx| {
                view.offer_restore_directory(Some(directory.clone()), cx)
            });
        }
    }

    pub(super) fn interrupt_restore_for_open(
        &mut self,
        target: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.window_handle() == self.main_window
            && let Some(restore) = self.recovery.restoring.as_mut()
            && restore.current.is_none()
        {
            // A manual split or reconnect must keep its target in this window.
            if let Some(target) = target {
                restore.restored.retain(|_, pane| *pane != target);
            }
            self.stop_restore(window, cx);
        }
    }

    fn stop_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.recovery.task = None;
        if let Some(restore) = self.recovery.restoring.take() {
            // Stop scheduling logins, but keep the layout of the completed ones.
            self.finish_restore(restore, window, cx);
        }
    }

    pub(super) fn cancel_reconnect_for_modal(&mut self, window: &Window, cx: &mut Context<Self>) {
        if let Some(Modal::Auth {
            reconnect: Some(retry),
            ..
        }) = &self.ui_for(window).dialog.modal
        {
            self.recovery
                .stop_reconnect(retry.pane(), StoppedRetry::Summary);
        }
        if window.window_handle() == self.main_window
            && let Some(restore) = &mut self.recovery.restoring
        {
            // A new pane opened after dismissal must not inherit the skipped slot.
            restore.current = None;
        }
        cx.notify();
    }

    pub(super) fn cancel_workspace_recovery(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stop_restore(window, cx);
        self.recovery
            .stopped
            .extend(self.panes.keys().map(|&id| (id, StoppedRetry::Summary)));
        self.recovery.retries.clear();
        cx.notify();
    }

    pub(super) fn recovery_status(&self) -> Option<String> {
        if let Some(restore) = &self.recovery.restoring {
            return Some(rustterm::trf!(
                i18n_key::WORKSPACE_RESTORING_WORKSPACE_DONE_TOTAL,
                done = restore.restored.len(),
                total = restore.snapshot.panes.len()
            ));
        }
        (!self.recovery.retries.is_empty()).then(|| {
            rustterm::trf!(
                i18n_key::WORKSPACE_PENDING_RECONNECT_COUNT,
                count = self.recovery.retries.len()
            )
        })
    }

    pub(super) fn flush_pending_workspace(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.recovery.pending_save || self.modal_saving || self.save_failed {
            return false;
        }
        self.recovery.save_task = None;
        self.recovery.pending_save = false;
        self.save(cx);
        true
    }

    pub(super) fn remember_opened_connection(&mut self, id: Uuid, cx: &mut Context<Self>) {
        if !self.opening_initial_tabs
            && self.recovery.restoring.is_none()
            && self.config.profiles.iter().any(|profile| profile.id == id)
            && self.config.recent_connections.remember(id)
        {
            self.invalidate_connection_results();
            self.mark_workspace_dirty(cx);
        }
    }

    pub(super) fn mark_workspace_dirty(&mut self, cx: &mut Context<Self>) {
        self.recovery.pending_save = true;
        self.schedule_workspace_persistence(cx);
    }

    pub(super) fn persist_workspace(&mut self, cx: &mut Context<Self>) {
        self.capture_workspace(cx);
        if self.recovery.pending_save {
            self.schedule_workspace_persistence(cx);
        }
    }

    pub(super) fn schedule_workspace_persistence(&mut self, cx: &mut Context<Self>) {
        if self.recovery.save_task.is_some()
            || self.closing
            || self.recovery.restoring.is_some()
            || self.modal_saving
            || self.save_failed
        {
            return;
        }
        // Child views can repaint at video rates. Coalesce snapshot construction
        // as well as disk writes, while capturing the latest state when due.
        self.recovery.save_task = Some(cx.spawn(async move |this, cx| {
            gpui::Timer::after(Duration::from_secs(1)).await;
            let _ = this.update(cx, |this, cx| {
                this.recovery.save_task = None;
                // A failed form save can already have committed on disk. Keep
                // its error and let the user retry before saving another snapshot.
                if this.modal_saving || this.save_failed || this.closing {
                    return;
                }
                this.capture_workspace(cx);
                this.flush_pending_workspace(cx);
            });
        }));
    }

    fn capture_workspace(&mut self, cx: &mut Context<Self>) {
        if self.lock_screen.locked
            || self.closing
            || self.recovery.restoring.is_some()
            || self.modal_saving
            || self.save_failed
        {
            return;
        }
        self.config
            .rdp_views
            .retain(|id, _| self.config.profiles.iter().any(|p| p.id == *id));
        let snapshot = self.workspace_for_profiles(&self.config.profiles, cx);
        if snapshot != self.config.workspace && snapshot.validate().is_ok() {
            self.config.workspace = snapshot;
            self.recovery.pending_save = true;
        }
    }

    pub(super) fn workspace_for_profiles(
        &self,
        profiles: &[Profile],
        cx: &gpui::App,
    ) -> WorkspaceSnapshot {
        let mut panes = Vec::new();
        let mut positions = HashMap::new();
        for tab in self.all_tabs() {
            for id in tab.layout.pane_ids() {
                let Some(profile) = self.pane_profiles.get(&id) else {
                    continue;
                };
                if self.pane_profiles.change(id, profiles).is_some() {
                    continue;
                }
                let known = profiles.iter().any(|known| known.id == profile.id);
                if !known
                    && !matches!(&profile.connection, Connection::Local(local) if local.args.is_empty() && local.env.is_empty())
                {
                    continue;
                }
                let mut position = PanePosition {
                    profile: profile.id,
                    ssh_session: self.session_names.position(id),
                    ..Default::default()
                };
                match self.panes.get(&id) {
                    Some(Pane::Terminal(view)) => {
                        position.directory = view.read(cx).current_directory();
                        if !known && let Connection::Local(local) = &profile.connection {
                            position.local = Some(local.clone());
                        }
                    }
                    Some(Pane::Redis(view)) => {
                        view.read(cx).save_position(&mut position);
                    }
                    Some(Pane::Database(view)) if profile.connection.sql().is_some() => {
                        position.sql_database = Some(view.read(cx).database().to_owned());
                    }
                    _ => {}
                }
                positions.insert(id, panes.len());
                panes.push(position);
            }
        }
        self.snapshot_layout(&positions, panes)
    }

    fn start_reconnect_worker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.recovery.retry_task.is_some() {
            return;
        }
        self.recovery.retry_task = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                gpui::Timer::after(Duration::from_secs(1)).await;
                let keep = this
                    .update_in(cx, |this, window, cx| this.reconnect_tick(window, cx))
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));
    }

    fn retry_window_busy(&self, id: usize, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.modal_saving {
            return true;
        }
        let Some(host) = self.pane_window(id) else {
            return true;
        };
        super::tab_windows::with_window(host, window, cx, |owner, cx| {
            self.ui_for(owner).blocks_session_change() || self.input_composing(owner, cx)
        })
        .unwrap_or(true)
    }

    fn resume_pending_logins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.try_saved_authentication(window, cx);
        for host in self.detached.values() {
            if matches!(
                host.ui.dialog.modal,
                Some(Modal::Auth {
                    auto_connect: true,
                    ..
                })
            ) {
                let handle = host.handle;
                let owner = cx.weak_entity();
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, cx| {
                        let _ = owner.update(cx, |ws, cx| ws.try_saved_authentication(window, cx));
                    });
                });
            }
        }
    }

    fn reconnect_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.closing {
            return false;
        }
        // Manual opens also finish here after a lock/native prompt is dismissed,
        // independently of whether automatic reconnect is enabled.
        self.resume_pending_logins(window, cx);
        if !self.config.settings.auto_reconnect {
            if !self.recovery.retries.is_empty() {
                self.recovery.retries.clear();
                cx.notify();
            }
            return true;
        }
        if self.lock_screen.locked
            || self.authentication.read(cx).is_active()
            || self.recovery.restoring.is_some()
            || self.window_state.prompts.is_busy()
            || self
                .recovery
                .retries
                .values()
                .any(|retry| retry.credentials.is_some())
        {
            return true;
        }
        let previous_count = self.recovery.retries.len();
        self.recovery
            .retries
            .retain(|id, _| self.panes.contains_key(id));
        self.recovery
            .stopped
            .retain(|id, _| self.panes.contains_key(id));
        let now = Instant::now();
        for (&id, pane) in &self.panes {
            let retryable = match pane {
                Pane::Terminal(view) => view.read(cx).may_auto_reconnect(),
                Pane::Redis(view) => view.read(cx).may_auto_reconnect(),
                Pane::Elasticsearch(_) | Pane::Pve(_) | Pane::PveConsole(_) => false,
                Pane::Database(view) => view.read(cx).may_auto_reconnect(),
                Pane::Rdp(view) => view.read(cx).may_auto_reconnect(),
            };
            if !self.recovery.retry_ready(
                id,
                pane.diagnostic_state(cx) == "connected",
                pane.is_running(cx),
                retryable,
                now,
            ) || self.retry_window_busy(id, window, cx)
            {
                continue;
            }
            let Some(profile) = self.profile_for_pane(id, cx) else {
                self.recovery.stop_reconnect(id, StoppedRetry::Summary);
                continue;
            };
            self.reconnect_in_background(profile, id, window, cx);
            cx.notify();
            break;
        }
        if previous_count != self.recovery.retries.len() || !self.recovery.retries.is_empty() {
            cx.notify();
        }

        true
    }
}

fn profile_at_position(position: &PanePosition, profiles: &[Profile]) -> Option<Profile> {
    let mut profile = profiles
        .iter()
        .find(|profile| profile.id == position.profile)
        .cloned()
        .or_else(|| {
            position
                .local
                .as_ref()
                .map(|local| Profile::local(tr(i18n_key::COMMON_LOCAL_TERMINAL), local.clone()))
        })?;
    match &mut profile.connection {
        Connection::Local(local) => {
            if let Some(directory) = &position.directory {
                local.cwd = Some(PathBuf::from(directory));
            }
        }
        Connection::Redis(redis) => {
            redis.database = if redis.topology == rustterm::config::RedisTopology::Cluster {
                0
            } else {
                position
                    .database
                    .filter(|database| *database <= i32::MAX as u32)
                    .unwrap_or(redis.database)
            };
        }
        Connection::Mysql(config)
        | Connection::Postgres(config)
        | Connection::ClickHouse(config) => {
            if let Some(database) = &position.sql_database {
                config.database = database.clone();
            }
        }
        _ => {}
    }
    Some(profile)
}

fn retry_delay(attempt: u32) -> Duration {
    Duration::from_secs((2_u64 << attempt.min(4)).min(30))
}
fn save_layout(node: &PaneNode, positions: &HashMap<usize, usize>) -> Option<SavedLayout> {
    match node {
        PaneNode::Leaf(id) => positions
            .get(id)
            .map(|index| SavedLayout::Pane { index: *index }),
        PaneNode::Split {
            axis,
            ratio,
            first,
            second,
            ..
        } => match (
            save_layout(first, positions),
            save_layout(second, positions),
        ) {
            (Some(first), Some(second)) => Some(SavedLayout::Split {
                vertical: matches!(axis, Axis::Vertical),
                ratio: *ratio,
                first: Box::new(first),
                second: Box::new(second),
            }),
            (first, second) => first.or(second),
        },
    }
}
fn rebuild_layout(
    node: &SavedLayout,
    mapping: &HashMap<usize, usize>,
    next_id: &mut usize,
) -> Option<PaneNode> {
    match node {
        SavedLayout::Pane { index } => mapping.get(index).copied().map(PaneNode::Leaf),
        SavedLayout::Split {
            vertical,
            ratio,
            first,
            second,
        } => match (
            rebuild_layout(first, mapping, next_id),
            rebuild_layout(second, mapping, next_id),
        ) {
            (Some(first), Some(second)) => {
                let id = *next_id;
                *next_id += 1;
                Some(PaneNode::Split {
                    id,
                    axis: if *vertical {
                        Axis::Vertical
                    } else {
                        Axis::Horizontal
                    },
                    ratio: *ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                })
            }
            (first, second) => first.or(second),
        },
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::workspace::NoticeSource;
    use rustterm::config::{AppConfig, LocalConfig};

    fn workspace(
        app: &mut gpui::TestAppContext,
    ) -> (
        tempfile::TempDir,
        Entity<Workspace>,
        &mut gpui::VisualTestContext,
    ) {
        let mut config = AppConfig::default();
        config
            .profiles
            .push(Profile::local("Terminal", LocalConfig::default()));
        workspace_from(app, config, false)
    }

    fn workspace_from(
        app: &mut gpui::TestAppContext,
        config: AppConfig,
        restore: bool,
    ) -> (
        tempfile::TempDir,
        Entity<Workspace>,
        &mut gpui::VisualTestContext,
    ) {
        use crate::app::Startup;
        use rustterm::config::{AppPaths, ConfigLock};

        let directory = tempfile::tempdir().unwrap();
        let paths = AppPaths::discover(Some(directory.path().join("config"))).unwrap();
        let lock = ConfigLock::acquire(&paths.config).unwrap();
        let profile = config.profiles.last().unwrap().clone();
        let (workspace, cx) = app.add_window_view(|window, cx| {
            Workspace::new(
                config,
                paths,
                lock,
                Startup {
                    profile,
                    panes: 1,
                    restore,
                    rdp_file: None,
                    exit_update: Default::default(),
                },
                window,
                cx,
            )
        });
        (directory, workspace, cx)
    }

    #[gpui::test]
    fn reconnect_notice_uses_the_ssh_tab_instance_number(app: &mut gpui::TestAppContext) {
        let (_directory, owner, cx) = workspace(app);
        owner.update_in(cx, |ws, _, cx| {
            let profile = Profile::ssh("builder", Default::default());
            ws.session_names.assign(101, &profile, None);
            ws.session_names.assign(102, &profile, None);
            ws.pause_reconnect_for_authentication(102, &profile.name, cx);
            let Some(StoppedRetry::Notice(message)) = ws.recovery.stopped.get(&102) else {
                panic!("missing reconnect message");
            };
            assert!(
                message.render().contains("builder:2"),
                "{}",
                message.render()
            );
        });
    }

    #[gpui::test]
    fn rdp_authentication_pause_clears_on_manual_reconnect_and_can_be_dismissed(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::rdp_view::RdpLaunch;
        use rustterm::config::RdpConfig;

        let (_directory, workspace, cx) = workspace(app);
        let config = RdpConfig {
            host: "127.0.0.1".into(),
            username: "test".into(),
            ..Default::default()
        };
        let open_paused = |ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>| {
            let profile = Profile::rdp("Desktop", config.clone());
            ws.add_rdp(
                profile.clone(),
                RdpLaunch {
                    config: config.clone(),
                    secret: Secret::new(String::new()).into(),
                    ssh: None,
                    reconnect: None,
                    view: None,
                },
                None,
                None,
                window,
                cx,
            );
            let id = ws.focused;
            ws.panes[&id].close(cx);
            ws.reconnect_in_background(profile, id, window, cx);
            id
        };
        let first = workspace.update_in(cx, open_paused);
        let retry = cx.debug_bounds("retry-now").unwrap();
        cx.simulate_click(retry.center(), gpui::Modifiers::default());
        let second = workspace.update_in(cx, |ws, window, cx| {
            assert!(matches!(ws.main_ui.dialog.modal, Some(Modal::Auth { .. })));
            assert!(
                ws.notices.latest().is_none(),
                "stale pause in the authentication dialog"
            );
            assert!(ws.render_reconnect_progress(first, cx).is_none());
            ws.cancel_reconnect_for_modal(window, cx);
            ws.dismiss_modal(cx);
            ws.notices
                .report(NoticeSource::Workspace, i18n_key::UPDATES_BUSY_EXIT.into());
            open_paused(ws, window, cx)
        });
        let dismiss = cx.debug_bounds("dismiss-reconnect-notice").unwrap();
        cx.simulate_click(dismiss.center(), gpui::Modifiers::default());
        workspace.update_in(cx, |ws, window, cx| {
            assert!(ws.render_reconnect_progress(second, cx).is_none());
            assert!(ws.render_reconnect_progress(first, cx).is_some());
            assert!(
                !ws.recovery
                    .retry_ready(second, false, false, true, Instant::now())
            );
            assert!(ws.recovery.retries.is_empty());
            let profile = ws.profile_for_pane(second, cx).unwrap();
            ws.open_or_focus_profile(profile, window, cx);
            assert!(matches!(ws.main_ui.dialog.modal, Some(Modal::Auth { .. })));
            assert_eq!(
                ws.notices.latest().cloned(),
                Some(i18n_key::UPDATES_BUSY_EXIT.into())
            );
            assert!(ws.render_reconnect_progress(first, cx).is_some());
        });
    }

    #[gpui::test]
    fn a_failed_ssh_restart_stays_with_the_disconnected_terminal(app: &mut gpui::TestAppContext) {
        let (_directory, workspace, cx) = workspace(app);
        workspace.update_in(cx, |ws, window, cx| {
            let profile = Profile::ssh("Desktop", SshConfig::default());
            ws.add_session(
                profile.clone(),
                Err(anyhow::anyhow!("offline")),
                None,
                None,
                window,
                cx,
            );
            let id = ws.focused;
            ws.add_session(
                profile,
                Err(anyhow::anyhow!("restart failed")),
                Some(id),
                None,
                window,
                cx,
            );
            assert!(
                ws.notices.latest().is_none(),
                "restart error leaked into the workspace"
            );
            assert!(ws.render_reconnect_progress(id, cx).is_some());
            ws.pane_event(&PaneEvent::Reconnect(id), window, cx);
            assert!(ws.render_reconnect_progress(id, cx).is_none());
            assert!(ws.notices.latest().is_none());
        });
    }

    #[gpui::test]
    fn settings_do_not_freeze_retry_state_in_a_different_window(app: &mut gpui::TestAppContext) {
        let (_dir, owner, cx) = workspace(app);
        owner.update_in(cx, |ws, window, cx| {
            ws.config.settings.auto_reconnect = true;
            ws.add_session(
                Profile::ssh("offline", SshConfig::default()),
                Err(anyhow::anyhow!("connection cancelled")),
                None,
                None,
                window,
                cx,
            );
            let first = ws.focused;
            ws.move_dragged_tab(ws.tabs[ws.active].id, None, None, window, cx);
            ws.open_settings(crate::app::forms::SettingsSection::General, window, cx);
            assert!(ws.retry_window_busy(ws.focused, window, cx));
            assert!(!ws.retry_window_busy(first, window, cx));
            let now = Instant::now();
            ws.recovery.retry_ready(first, false, false, true, now);
            assert!(ws.recovery.progress(first, now).is_some());
            ws.reconnect_tick(window, cx);
            assert_eq!(
                ws.recovery.progress(first, now),
                Some(RetryProgress::Stopped)
            );
            assert!(ws.modal_in(window).is_some());
        });
    }

    #[gpui::test]
    fn recovery_does_not_move_an_open_session_to_an_edited_gateway(app: &mut gpui::TestAppContext) {
        let (_directory, owner, cx) = workspace(app);
        owner.update_in(cx, |ws, window, cx| {
            let id = ws.focused;
            let mut gateway = Profile::ssh(
                "route",
                SshConfig {
                    host: "one.example.org".into(),
                    ..Default::default()
                },
            );
            let profile = Profile::mysql(
                "reports",
                rustterm::config::SqlConfig {
                    ssh_profile: Some(gateway.id),
                    ..rustterm::config::SqlConfig::mysql()
                },
            );
            ws.config.profiles = vec![profile.clone(), gateway.clone()];
            ws.pane_profiles
                .bind(id, profile.clone(), &ws.config.profiles);
            assert_eq!(
                ws.profile_open_action(&profile, window, cx),
                super::super::panes::ProfileOpen::Focus(id)
            );
            let Connection::Ssh(ssh) = &mut gateway.connection else {
                panic!("expected SSH")
            };
            ssh.host = "two.example.org".into();
            ws.config.profiles[1] = gateway;
            assert_eq!(
                ws.profile_open_action(&profile, window, cx),
                super::super::panes::ProfileOpen::New
            );
            ws.capture_workspace(cx);
            assert!(ws.config.workspace.panes.is_empty());
            ws.reconnect_in_background(profile, id, window, cx);
            let Some(StoppedRetry::Notice(reason)) = ws.recovery.stopped.get(&id) else {
                panic!("expected a paused retry");
            };
            assert_eq!(reason.render(), tr(i18n_key::WORKSPACE_TARGET_CHANGED));
        });
    }

    #[gpui::test]
    fn missing_profiles_do_not_shift_tabs_into_the_wrong_window(app: &mut gpui::TestAppContext) {
        use rustterm::config::SavedWindow;
        let mut config = AppConfig::default();
        config.settings.restore_workspace = true;
        let local = Profile::local("saved", LocalConfig::default());
        let missing = Uuid::new_v4();
        config.workspace.panes = [local.id, missing, missing, local.id, missing, local.id]
            .into_iter()
            .map(|profile| PanePosition {
                profile,
                ..Default::default()
            })
            .collect();
        config.profiles.push(local);
        let pane = |index| SavedLayout::Pane { index };
        let tab = |index, focused, layout| SavedTab {
            title: format!("tab {index}"),
            pinned: false,
            focused,
            layout,
        };
        config.workspace.windows = vec![
            SavedWindow {
                tabs: vec![tab(0, 0, pane(0))],
                ..Default::default()
            },
            SavedWindow {
                tabs: vec![tab(1, 1, pane(1))],
                ..Default::default()
            },
            SavedWindow {
                active: 1,
                tabs: vec![
                    tab(2, 2, pane(2)),
                    tab(
                        3,
                        4,
                        SavedLayout::Split {
                            vertical: false,
                            ratio: 0.35,
                            first: Box::new(pane(3)),
                            second: Box::new(pane(4)),
                        },
                    ),
                    tab(4, 5, pane(5)),
                ],
                placement: None,
            },
        ];
        config.workspace.validate().unwrap();
        let (_dir, owner, cx) = workspace_from(app, config.clone(), true);
        owner.update_in(cx, |ws, window, cx| {
            for _ in 0..=6 {
                ws.advance_restore(window, cx);
            }
            assert_eq!(ws.panes.len(), 3);
            assert_eq!(ws.tabs.len(), 1);
            assert_eq!(ws.tabs[0].title, "tab 0");
            assert_eq!(ws.detached.len(), 1);
            let group = ws.detached.values().next().unwrap();
            assert_eq!(group.active, 0);
            assert_eq!(group.tabs[0].title, "tab 3");
            assert!(!group.tabs[0].layout.is_split());
            assert_eq!(group.tabs[1].title, "tab 4");
            ws.capture_workspace(cx);
            ws.config.workspace.validate().unwrap();
        });
        let tabs = config
            .workspace
            .windows
            .into_iter()
            .flat_map(|window| window.tabs)
            .collect();
        config.workspace.windows = vec![SavedWindow {
            tabs,
            active: 4,
            placement: None,
        }];
        let (_dir, owner, cx) = workspace_from(app, config, true);
        owner.update_in(cx, |ws, window, cx| {
            for _ in 0..=6 {
                ws.advance_restore(window, cx);
            }
            assert!(ws.detached.is_empty());
            assert_eq!(ws.tabs.len(), 3);
            assert_eq!(ws.tabs[ws.active].title, "tab 4");
        });
    }

    #[gpui::test]
    fn a_pane_retry_never_uses_a_replaced_or_deleted_saved_destination(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, cx) = workspace(app);
        owner.update_in(cx, |ws, window, cx| {
            let profile = Profile::ssh(
                "offline",
                SshConfig {
                    host: "old.example.org".into(),
                    username: "user".into(),
                    ..Default::default()
                },
            );
            ws.config.profiles.push(profile.clone());
            ws.add_session(
                profile.clone(),
                Err(anyhow::anyhow!("offline")),
                None,
                None,
                window,
                cx,
            );
            let pane = ws.focused;
            let mut config = ws.config.clone();
            let Connection::Ssh(ssh) = &mut config.profiles.last_mut().unwrap().connection else {
                panic!("expected SSH")
            };
            ssh.host = "new.example.org".into();
            ws.adopt_committed_config(config, true, cx);
            ws.pane_event(&PaneEvent::Reconnect(pane), window, cx);
            assert!(ws.modal_in(window).is_none());
            assert_eq!(
                ws.pane_profiles.get(&pane).unwrap().connection,
                profile.connection
            );
            assert!(ws.notices.latest().is_some());
            ws.config.remove_profile(profile.id).unwrap();
            assert!(ws.pause_if_target_changed(pane, cx));
            let Some(StoppedRetry::Notice(reason)) = ws.recovery.stopped.get(&pane) else {
                panic!("expected a paused retry");
            };
            assert_eq!(reason.render(), tr(i18n_key::WORKSPACE_TARGET_REMOVED));
            ws.pane_event(&PaneEvent::Reconnect(pane), window, cx);
            assert!(ws.modal_in(window).is_none());
        });
    }

    #[gpui::test]
    fn restart_preserves_window_groups_split_focus_and_selection(app: &mut gpui::TestAppContext) {
        let (_dir, owner, cx) = workspace(app);
        let saved = owner.update_in(cx, |ws, window, cx| {
            ws.config.settings.restore_workspace = true;
            let profile = ws.config.profiles.last().unwrap().clone();
            let first = ws.focused;
            ws.open_profile_at(
                profile.clone(),
                None,
                Some((first, Axis::Horizontal)),
                window,
                cx,
            );
            let second = ws.focused;
            assert_ne!(first, second);
            let PaneNode::Split { ratio, .. } = &mut ws.tabs[0].layout else {
                panic!("expected a split")
            };
            *ratio = 0.38;
            ws.tabs[0].title = "pair".into();
            ws.tabs[0].pinned = true;
            ws.move_dragged_tab(ws.tabs[0].id, None, None, window, cx);
            let other = ws.tab_host_for_pane(first).unwrap();
            ws.open_profile(profile.clone(), None, window, cx);
            ws.tabs[0].title = "single".into();
            ws.move_dragged_tab(ws.tabs[0].id, Some(other), None, window, cx);
            ws.open_profile(profile.clone(), None, window, cx);
            ws.open_profile(profile, None, window, cx);
            ws.set_active(0, window, cx);
            assert_eq!(ws.detached[&other].active, 1);
            ws.capture_workspace(cx);
            assert_eq!(ws.config.workspace.panes.len(), 5);
            ws.paths.save_config(&ws.config).unwrap();
            ws.paths.load_config().unwrap()
        });
        let (_dir, owner, cx) = workspace_from(app, saved, true);
        owner.update_in(cx, |ws, window, cx| {
            for _ in 0..=5 {
                if !ws.advance_restore(window, cx) {
                    break;
                }
            }
            assert!(ws.recovery.restoring.is_none());
            assert_eq!((ws.tabs.len(), ws.active, ws.detached.len()), (2, 0, 1));
            let other = ws.detached.values().next().unwrap();
            assert_eq!((other.tabs.len(), other.active), (2, 1));
            let pair = &other.tabs[0];
            assert_eq!(pair.title, "pair");
            assert!(pair.pinned);
            assert_eq!(other.tabs[1].title, "single");
            assert_eq!(pair.focused, pair.layout.leaves()[1]);
            assert!(matches!(
                pair.layout,
                PaneNode::Split {
                    axis: Axis::Horizontal,
                    ratio: 0.38,
                    ..
                }
            ));
            assert_eq!(ws.panes.len(), 5);
            for id in pair.layout.pane_ids() {
                assert!(ws.pane_window(id) == Some(other.handle.into()));
            }
        });
    }

    #[gpui::test]
    fn opening_a_new_tab_during_restore_keeps_completed_windows_and_skips_pending_tabs(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, cx) = workspace(app);
        let saved = owner.update_in(cx, |ws, window, cx| {
            ws.config.settings.restore_workspace = true;
            let profile = ws.config.profiles.last().unwrap().clone();
            ws.split(Axis::Horizontal, window, cx);
            assert!(ws.tabs[0].layout.is_split());
            ws.move_dragged_tab(ws.tabs[0].id, None, None, window, cx);
            let other = ws.detached.values().next().unwrap().handle.window_id();
            ws.open_profile(profile, None, window, cx);
            ws.move_dragged_tab(ws.tabs[0].id, Some(other), None, window, cx);
            ws.capture_workspace(cx);
            ws.config.clone()
        });
        let (_dir, owner, cx) = workspace_from(app, saved, true);
        owner.update_in(cx, |ws, window, cx| {
            assert!(ws.advance_restore(window, cx));
            assert!(ws.advance_restore(window, cx));
            let manual = Profile::local("manual", LocalConfig::default());
            ws.open_profile(manual.clone(), None, window, cx);
            assert!(ws.recovery.restoring.is_none());
            assert_eq!(ws.panes.len(), 3);
            assert_eq!(ws.detached.len(), 1);
            let other = ws.detached.values().next().unwrap();
            assert_eq!(other.tabs.len(), 1);
            assert!(other.tabs[0].layout.is_split());
            assert_eq!(ws.tabs.len(), 1);
            assert_eq!(ws.pane_profiles.get(&ws.focused).unwrap().id, manual.id);
        });
    }

    #[gpui::test]
    fn restarting_with_only_a_detached_tab_restores_its_size(app: &mut gpui::TestAppContext) {
        let (_dir, owner, cx) = workspace(app);
        let handle = owner.update_in(cx, |ws, window, cx| {
            ws.config.settings.restore_workspace = true;
            ws.move_dragged_tab(ws.tabs[0].id, None, None, window, cx);
            ws.detached.values().next().unwrap().handle.into()
        });
        let expected = gpui::size(px(925.), px(653.));
        let other = gpui::VisualTestContext::from_window(handle, cx);
        other.simulate_resize(expected);
        other.run_until_parked();
        let saved = owner.update_in(cx, |ws, _, cx| {
            ws.capture_workspace(cx);
            ws.config.clone()
        });
        let (_dir, owner, cx) = workspace_from(app, saved, true);
        owner.update_in(cx, |ws, window, cx| {
            assert!(ws.advance_restore(window, cx));
            ws.open_tab_menu(ws.tabs[0].id, gpui::Point::default(), window, cx);
            assert!(ws.advance_restore(window, cx), "wait for the open menu");
            assert!(ws.detached.is_empty());
            ws.dismiss_menu(window, cx);
            assert!(!ws.advance_restore(window, cx));
            assert!(ws.tabs.is_empty());
            let host = ws.detached.values().next().unwrap();
            assert_eq!(host.tabs.len(), 1);
            host.handle
                .update(cx, |_, window, cx| {
                    assert_eq!(window.bounds().size, expected);
                    let pane = &ws.panes[&host.tabs[0].focused];
                    assert!(pane.focus_handle(cx).contains_focused(window, cx));
                })
                .unwrap();
        });
    }

    #[gpui::test]
    fn detached_tabs_are_saved_once_and_remain_protected_by_the_workspace_lock(
        app: &mut gpui::TestAppContext,
    ) {
        let (_directory, workspace, cx) = workspace(app);
        workspace.update_in(cx, |ws, window, cx| {
            let detached = ws.tabs[0].id;
            let profile = ws.config.profiles[0].clone();
            ws.open_profile(profile, None, window, cx);
            ws.move_dragged_tab(detached, None, None, window, cx);
            assert_eq!((ws.tabs.len(), ws.detached.len()), (1, 1));
            ws.capture_workspace(cx);
            assert_eq!(ws.config.workspace.windows.len(), 2);
            assert!(
                ws.config
                    .workspace
                    .windows
                    .iter()
                    .all(|window| window.tabs.len() == 1)
            );
            assert_eq!(ws.config.workspace.panes.len(), 2);
            ws.config.app_lock.password_hash =
                Some(rustterm::app_lock::create("fixture password").unwrap());
            ws.lock_workspace(window, cx);
            let host = ws.detached.values().next().unwrap();
            assert!(!host.state.content_visible());
            assert!(host.state.prompts.acquire().is_none());
        });
    }

    #[test]
    fn retry_progress_tracks_countdown_attempts_and_explicit_stop() {
        let mut recovery = Recovery::default();
        let now = Instant::now();
        assert_eq!(recovery.progress(1, now), None);
        recovery.retry_ready(1, false, false, true, now);
        assert_eq!(
            recovery.progress(1, now + Duration::from_millis(1100)),
            Some(RetryProgress::Waiting {
                attempt: 1,
                seconds: 1
            })
        );
        let retry = recovery.retries.get_mut(&1).unwrap();
        retry.attempts = 1;
        retry.connecting = true;
        assert_eq!(
            recovery.progress(1, now),
            Some(RetryProgress::Connecting { attempt: 1 })
        );
        recovery.stop_reconnect(1, StoppedRetry::Summary);
        assert_eq!(recovery.progress(1, now), Some(RetryProgress::Stopped));
        assert!(!recovery.retry_ready(1, false, false, true, now + Duration::from_secs(60)));
        recovery.retry_ready(1, true, true, false, now);
        assert_eq!(recovery.progress(1, now), None);
    }

    #[test]
    fn automatic_reconnect_requires_saved_or_noninteractive_credentials() {
        let mut ssh = SshConfig {
            auth: AuthMethod::Password { credential: None },
            ..Default::default()
        };
        assert!(reconnect_credential(&Connection::Ssh(ssh.clone())).is_none());
        let reference = CredentialRef::new();
        ssh.auth = AuthMethod::Password {
            credential: Some(reference),
        };
        assert!(matches!(
            reconnect_credential(&Connection::Ssh(ssh.clone())),
            Some(ReconnectCredential::Stored(saved)) if saved == reference
        ));
        ssh.auth = AuthMethod::Agent { socket: None };
        assert!(matches!(
            reconnect_credential(&Connection::Ssh(ssh.clone())),
            Some(ReconnectCredential::Empty)
        ));
        ssh.auth = AuthMethod::KeyboardInteractive;
        assert!(reconnect_credential(&Connection::Ssh(ssh)).is_none());

        let mut redis = rustterm::config::RedisConfig::default();
        assert!(matches!(
            reconnect_credential(&Connection::Redis(redis.clone())),
            Some(ReconnectCredential::Empty)
        ));
        redis.credential = Some(reference);
        redis.topology = RedisTopology::Sentinel;
        assert!(reconnect_credential(&Connection::Redis(redis)).is_none());
    }

    #[test]
    fn layout_restore_preserves_ratios_and_prunes_missing_profiles() {
        let node = SavedLayout::Split {
            vertical: true,
            ratio: 0.4,
            first: Box::new(SavedLayout::Pane { index: 0 }),
            second: Box::new(SavedLayout::Pane { index: 1 }),
        };
        let mapping = HashMap::from([(0, 10), (1, 20)]);
        let mut next = 30;
        let restored = rebuild_layout(&node, &mapping, &mut next).unwrap();
        assert_eq!(
            save_layout(&restored, &HashMap::from([(10, 0), (20, 1)])),
            Some(node)
        );
        assert!(rebuild_layout(&SavedLayout::Pane { index: 5 }, &mapping, &mut next).is_none());
        assert_eq!(retry_delay(100), Duration::from_secs(30));
    }
    #[test]
    fn retries_stop_after_five_attempts_and_resume_after_a_successful_manual_connection() {
        let mut recovery = Recovery::default();
        let mut now = Instant::now();
        assert!(!recovery.retry_ready(7, false, false, true, now));
        for attempt in 1..=5 {
            now += Duration::from_secs(31);
            assert!(recovery.retry_ready(7, false, false, true, now));
            let retry = recovery.retries.get_mut(&7).unwrap();
            retry.attempts = attempt;
            retry.connecting = true;
            // An in-flight connection must not start another attempt.
            assert!(!recovery.retry_ready(7, false, true, false, now));
            now += Duration::from_secs(1);
            assert!(!recovery.retry_ready(7, false, false, true, now));
        }
        assert!(recovery.retries.is_empty());
        assert!(recovery.stopped.contains_key(&7));
        assert!(!recovery.retry_ready(7, true, true, false, now));
        assert!(!recovery.stopped.contains_key(&7));
        assert!(!recovery.retry_ready(7, false, false, true, now));
        assert_eq!(recovery.retries[&7].attempts, 0);
    }

    #[test]
    fn cancelled_and_non_network_attempts_do_not_reopen_authentication() {
        let mut recovery = Recovery::default();
        let now = Instant::now();
        recovery.retry_ready(1, false, false, true, now);
        recovery.stop_reconnect(1, StoppedRetry::Summary);
        assert!(!recovery.retry_ready(1, false, false, true, now + Duration::from_secs(60)));
        assert!(recovery.retries.is_empty());
        recovery.retry_ready(2, false, false, true, now);
        recovery.retries.get_mut(&2).unwrap().connecting = true;
        assert!(!recovery.retry_ready(2, false, false, false, now));
        assert!(recovery.stopped.contains_key(&2));
        assert!(recovery.retries.is_empty());
    }

    #[test]
    fn sqlite_restore_preserves_file_mode_and_never_requests_credentials() {
        let profile = Profile::sqlite(
            "Local database",
            rustterm::config::SqliteConfig {
                path: std::env::temp_dir().join("work.sqlite"),
                read_only: true,
                query_timeout_secs: 30,
            },
        );
        let position = PanePosition {
            profile: profile.id,
            sql_database: Some("stale_server_database".into()),
            ..Default::default()
        };
        let restored = profile_at_position(&position, std::slice::from_ref(&profile)).unwrap();
        assert_eq!(restored.connection, profile.connection);
        assert!(matches!(
            reconnect_credential(&restored.connection),
            Some(ReconnectCredential::Empty)
        ));
    }

    #[test]
    fn saved_sql_database_overrides_only_the_restored_instance() {
        use rustterm::config::{SqlConfig, SqlEngine};

        for (engine, profile) in [
            (
                SqlEngine::Mysql,
                Profile::mysql("MySQL", SqlConfig::mysql()),
            ),
            (
                SqlEngine::Postgres,
                Profile::postgres("PostgreSQL", SqlConfig::postgres()),
            ),
            (
                SqlEngine::ClickHouse,
                Profile::clickhouse("ClickHouse", SqlConfig::clickhouse()),
            ),
        ] {
            let mut position = PanePosition {
                profile: profile.id,
                ..Default::default()
            };
            let restored = profile_at_position(&position, std::slice::from_ref(&profile)).unwrap();
            assert_eq!(restored.connection, profile.connection);

            position.sql_database = Some("selected_database".into());
            let restored = profile_at_position(&position, std::slice::from_ref(&profile)).unwrap();
            let (restored_engine, config) = restored.connection.sql().unwrap();
            assert_eq!(restored_engine, engine);
            assert_eq!(config.database, "selected_database");
            assert_eq!(
                profile.connection.sql().unwrap().1,
                &match engine {
                    SqlEngine::Mysql => SqlConfig::mysql(),
                    SqlEngine::Postgres => SqlConfig::postgres(),
                    SqlEngine::ClickHouse => SqlConfig::clickhouse(),
                    SqlEngine::Sqlite => unreachable!(),
                }
            );

            let encoded = serde_json::to_vec(&position).unwrap();
            let decoded: PanePosition = serde_json::from_slice(&encoded).unwrap();
            assert_eq!(decoded, position);
        }
    }

    #[test]
    fn saved_local_directory_and_redis_database_override_only_the_restored_instance() {
        let local = Profile::local("Local", LocalConfig::default());
        let position = PanePosition {
            profile: local.id,
            directory: Some("/tmp/project with spaces".into()),
            ..Default::default()
        };
        let restored = profile_at_position(&position, std::slice::from_ref(&local)).unwrap();
        assert!(
            matches!(restored.connection, Connection::Local(LocalConfig { cwd: Some(ref path), .. }) if path == &PathBuf::from("/tmp/project with spaces"))
        );
        assert!(matches!(
            local.connection,
            Connection::Local(LocalConfig { cwd: None, .. })
        ));
        let mut redis = Profile::redis("Redis", rustterm::config::RedisConfig::default());
        let position = PanePosition {
            profile: redis.id,
            database: Some(8),
            key_pattern: Some("session:*".into()),
            selected_key: Some(vec![0xff, 0, b'a']),
            ..Default::default()
        };
        let restored = profile_at_position(&position, std::slice::from_ref(&redis)).unwrap();
        assert!(matches!(
            restored.connection,
            Connection::Redis(rustterm::config::RedisConfig { database: 8, .. })
        ));
        let encoded = serde_json::to_vec(&position).unwrap();
        let decoded: PanePosition = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded, position);
        if let Connection::Redis(config) = &mut redis.connection {
            config.topology = rustterm::config::RedisTopology::Cluster;
        }
        let restored = profile_at_position(&position, &[redis]).unwrap();
        assert!(matches!(
            restored.connection,
            Connection::Redis(rustterm::config::RedisConfig { database: 0, .. })
        ));
    }
}
