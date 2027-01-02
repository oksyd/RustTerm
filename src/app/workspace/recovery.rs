use super::{Modal, NoticeSource, Tab, Workspace};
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
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use rustterm::config::{PanePosition, SavedLayout, SavedTab, WorkspaceSnapshot};
use std::time::Instant;

mod closed;
mod gateway;
mod startup;
mod windows;
use startup::Restore;

#[derive(Default)]
pub(super) struct Recovery {
    closed: std::collections::VecDeque<closed::ClosedTab>,
    opening: std::collections::VecDeque<windows::PendingWindow>,
    restoring: Option<Restore>,
    retry_task: Option<gpui::Task<()>>,
    retries: HashMap<usize, Retry>,
    stopped: HashMap<usize, StoppedRetry>,
    gateway_retries: Vec<gateway::Batch>,
}
enum StoppedRetry {
    Summary,
    Notice(Message),
    // Dismissing a notice must not re-arm the retry timer.
    Dismissed,
}

pub(super) enum RecoveryOverlay {
    Failure(AnyElement),
    Progress(AnyElement),
}
const MAX_RETRIES: u32 = 5;
const MAX_STARTING: usize = 3;

struct Retry {
    attempts: u32,
    phase: RetryPhase,
}

enum RetryPhase {
    Scheduled(Instant),
    Loading { _task: gpui::Task<()> },
    Connecting,
}

impl Retry {
    fn progress(&self, now: Instant) -> RetryProgress {
        match self.phase {
            RetryPhase::Scheduled(due) if due <= now => RetryProgress::Queued,
            RetryPhase::Scheduled(due) => RetryProgress::Waiting {
                attempt: self.attempts + 1,
                seconds: (due - now).as_nanos().div_ceil(1_000_000_000) as u64,
            },
            RetryPhase::Loading { .. } => RetryProgress::LoadingCredentials,
            RetryPhase::Connecting => RetryProgress::Connecting {
                attempt: self.attempts,
            },
        }
    }
}

enum ReconnectCredential {
    Empty,
    Stored(CredentialRef),
}

struct SavedLogin {
    target: ReconnectCredential,
    tunnel: Option<(Profile, ReconnectCredential)>,
}

impl SavedLogin {
    fn needs_store(&self) -> bool {
        matches!(self.target, ReconnectCredential::Stored(_))
            || matches!(self.tunnel, Some((_, ReconnectCredential::Stored(_))))
    }

    fn load(
        self,
    ) -> Result<super::connections::Login, rustterm::config::credentials::CredentialError> {
        Ok(super::connections::Login {
            secret: self.target.load()?,
            secondary: None,
            tunnel: self
                .tunnel
                .map(|(profile, credential)| credential.load().map(|secret| (profile, secret)))
                .transpose()?,
        })
    }
}

impl ReconnectCredential {
    fn for_profile(profile: &Profile) -> Self {
        profile
            .connection
            .credential_ref()
            .map_or(Self::Empty, Self::Stored)
    }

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
    pub(super) fn retry_in_flight(&self, id: usize) -> bool {
        self.retries.get(&id).is_some_and(|retry| {
            matches!(
                retry.phase,
                RetryPhase::Loading { .. } | RetryPhase::Connecting
            )
        })
    }

    pub(super) fn progress(&self, id: usize, now: Instant) -> Option<RetryProgress> {
        if let Some(retry) = self.retries.get(&id) {
            return Some(retry.progress(now));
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
            phase: RetryPhase::Scheduled(now + retry_delay(0)),
        });
        if matches!(retry.phase, RetryPhase::Connecting) {
            retry.phase = RetryPhase::Scheduled(now + retry_delay(retry.attempts));
        }
        if retry.attempts >= MAX_RETRIES {
            self.stop_reconnect(id, StoppedRetry::Summary);
            return false;
        }
        matches!(retry.phase, RetryPhase::Scheduled(due) if now >= due)
    }
}

impl Workspace {
    pub(super) fn stop_pane_retry(&mut self, id: usize, cx: &mut Context<Self>) {
        let Some(retry) = self.recovery.retries.get(&id) else {
            return;
        };
        let connecting = matches!(retry.phase, RetryPhase::Connecting);
        self.recovery.stop_reconnect(id, StoppedRetry::Summary);
        if connecting
            && let Some(pane) = self.panes.get(&id)
            && pane.is_running(cx)
            && pane.diagnostic_state(cx) != "connected"
        {
            match pane {
                Pane::Terminal(view) => view.update(cx, |view, cx| view.disconnect(cx)),
                Pane::Redis(view) => view.update(cx, |view, cx| view.disconnect(cx)),
                Pane::Rdp(view) => view.update(cx, |view, cx| view.disconnect_if_running(cx)),
                _ => {}
            }
        }
        cx.notify();
    }

    pub(super) fn dismiss_pane_retry(&mut self, id: usize, cx: &mut Context<Self>) {
        if let Some(stop) = self.recovery.stopped.get_mut(&id) {
            *stop = StoppedRetry::Dismissed;
            cx.notify();
        }
    }

    fn retry_status(
        &self,
        id: usize,
        pane: &Pane,
        cx: &gpui::App,
    ) -> (Option<RetryProgress>, Option<&Message>) {
        let changed = self.pane_profiles.previous_target(id)
            && !pane.is_running(cx)
            && matches!(pane, Pane::Rdp(_) | Pane::Terminal(_))
            && self
                .pane_profiles
                .replacement(id, &self.config.profiles)
                .is_some();
        let progress = if changed {
            Some(RetryProgress::TargetChanged)
        } else {
            self.recovery.progress(id, Instant::now())
        };
        let notice = match self.recovery.stopped.get(&id).filter(|_| !changed) {
            Some(StoppedRetry::Notice(message)) => Some(message),
            _ => None,
        };
        let progress = progress.filter(|_| notice.is_some() || !self.grouped_gateway(id, cx));
        (progress, notice)
    }

    fn retry_visible(pane: &Pane, progress: RetryProgress, cx: &gpui::App) -> bool {
        pane.diagnostic_state(cx) != "connected"
            && !(progress == RetryProgress::Stopped && pane.is_running(cx))
    }

    pub(super) fn target_unchanged(&self, id: usize) -> bool {
        self.pane_profiles
            .change(id, &self.config.profiles)
            .is_none()
    }

    pub(super) fn render_reconnect_progress(
        &self,
        id: usize,
        cx: &mut Context<Self>,
    ) -> Option<RecoveryOverlay> {
        let pane = self.panes.get(&id)?;
        let (progress, notice) = self.retry_status(id, pane, cx);
        if let Pane::Rdp(view) = pane {
            use crate::app::rdp_view::DesktopRetry;
            let retry = progress
                .filter(|phase| Self::retry_visible(pane, *phase, cx))
                .map(|phase| match notice {
                    Some(message) => DesktopRetry::Paused {
                        reason: message.clone(),
                        can_retry: self.target_unchanged(id),
                    },
                    None => DesktopRetry::Progress(phase),
                });
            let note = self.connection_note(id, cx);
            view.update(cx, |view, cx| {
                view.set_retry(retry, cx);
                view.set_connection_note(note, cx);
            });
            return None;
        }
        let failure = if notice.is_none() {
            self.failed_connection_card(id, progress, cx)
                .map(RecoveryOverlay::Failure)
        } else {
            None
        };
        if let Pane::Terminal(view) = pane
            && view.read(cx).is_ssh()
        {
            view.update(cx, |view, cx| {
                view.set_retry_progress(progress.filter(|_| notice.is_none()), cx)
            });
            if notice.is_none() {
                return failure;
            }
        }
        failure.or_else(|| self.reconnect_bar(id, pane, progress?, notice, cx))
    }

    fn reconnect_bar(
        &self,
        id: usize,
        pane: &Pane,
        progress: RetryProgress,
        notice: Option<&Message>,
        cx: &Context<Self>,
    ) -> Option<RecoveryOverlay> {
        if !Self::retry_visible(pane, progress, cx) {
            return None;
        }
        let changed = progress == RetryProgress::TargetChanged;
        let can_retry = !pane.is_running(cx)
            && !progress.in_flight()
            && self.retry_notice_allows_login(id, pane, notice);
        let content = match (notice, pane) {
            (Some(message), _) => ui::copyable_error(message.render()),
            (_, Pane::Redis(_)) => div().child(progress.label()),
            (_, Pane::Terminal(_)) => div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(progress.label())
                .child(
                    div()
                        .text_color(rgb(ui::colors().muted))
                        .child(tr(i18n_key::WORKSPACE_RETRY_SSH_DETAIL)),
                ),
            _ => return None,
        };
        Some(RecoveryOverlay::Progress(
            div()
                .id(("reconnect-progress", id))
                .map(|bar| match pane {
                    Pane::Redis(_) => bar.flex_none().border_t_1().px(px(10.)).py(px(4.)),
                    _ => bar
                        .absolute()
                        .occlude()
                        .left(px(8.))
                        .right(px(8.))
                        .bottom(px(30.))
                        .p(px(8.))
                        .rounded(px(4.))
                        .border_1(),
                })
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
                    let (action, label) = if changed {
                        (
                            "open-updated-profile",
                            i18n_key::WORKSPACE_OPEN_UPDATED_PROFILE,
                        )
                    } else {
                        ("retry-now", i18n_key::WORKSPACE_RETRY_NOW)
                    };
                    d.child(
                        ui::text_button((action, id), label, ui::ButtonStyle::Neutral)
                            .debug_selector(move || action.into())
                            .tab_index(0)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if this.panes.get(&id).is_some_and(|pane| !pane.is_running(cx)) {
                                    this.pane_event(&PaneEvent::Reconnect(id), window, cx);
                                }
                            })),
                    )
                })
                .when(progress == RetryProgress::Stopped, |bar| {
                    bar.child(
                        ui::icon_button(
                            ("dismiss-reconnect-notice", id),
                            ui::Icon::Close,
                            i18n_key::TERMINAL_DISMISS_NOTIFICATION,
                        )
                        .debug_selector(|| "dismiss-reconnect-notice".into())
                        .tab_index(0)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.dismiss_pane_retry(id, cx);
                        })),
                    )
                })
                .when(progress.can_stop(), |bar| {
                    bar.child(
                        ui::text_button(
                            ("retry-stop", id),
                            i18n_key::WORKSPACE_RETRY_STOP,
                            ui::ButtonStyle::Neutral,
                        )
                        .debug_selector(|| "retry-stop".into())
                        .tab_index(0)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.stop_pane_retry(id, cx);
                        })),
                    )
                })
                .into_any_element(),
        ))
    }

    fn retry_notice_allows_login(&self, id: usize, pane: &Pane, notice: Option<&Message>) -> bool {
        notice.is_none() || (matches!(pane, Pane::Redis(_)) && self.target_unchanged(id))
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

    /// Only a manual retry may open a replacement. Keep the old pane and
    /// credentials bound to the endpoint for which they were created.
    pub(super) fn review_changed_target(
        &mut self,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let saved = &self.config.profiles;
        let Some(current) = self.pane_profiles.replacement(id, saved) else {
            return self.reject_changed_target(id, cx);
        };
        let (Some(revision), Some(detail)) = (
            profile_revision(current, saved),
            self.pane_profiles.compare_routes(id, current, saved),
        ) else {
            return self.reject_changed_target(id, cx);
        };
        let Some(permit) = self.host_state(window).prompts.acquire() else {
            return true;
        };
        self.recovery.stop_reconnect(id, StoppedRetry::Dismissed);
        let title = rustterm::trf!(
            i18n_key::WORKSPACE_TARGET_REVIEW,
            name = ui::display_name(&current.name)
        );
        let response = window.prompt(
            gpui::PromptLevel::Warning,
            &title,
            Some(&detail),
            &[
                tr(i18n_key::COMMON_CANCEL),
                tr(i18n_key::WORKSPACE_OPEN_UPDATED_PROFILE),
            ],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let accepted = response.await == Ok(1);
            let _ = Self::update_host(&this, cx.window_handle(), cx, |ws, window, cx| {
                let valid = permit.is_valid();
                drop(permit);
                cx.notify();
                if !accepted
                    || !valid
                    || ws.closing
                    || ws.pane_window(id) != Some(window.window_handle())
                    || ws
                        .panes
                        .get(&id)
                        .is_none_or(|pane| pane.is_running(cx) || pane.is_connecting(cx))
                {
                    return;
                }
                let saved = &ws.config.profiles;
                let Some(profile) = ws
                    .pane_profiles
                    .replacement(id, saved)
                    .filter(|p| profile_revision(p, saved) == Some(revision))
                    .cloned()
                else {
                    ws.reject_changed_target(id, cx);
                    return;
                };
                ws.notices.resolve(NoticeSource::Session(id));
                // Normal desktop launches may recycle a disconnected pane.
                // This action explicitly keeps the original target intact.
                if let super::panes::ProfileOpen::Reconnect(previous) =
                    ws.profile_open_action(&profile, window, cx)
                    && ws.pane_profiles.change(previous, saved).is_some()
                {
                    ws.connect_profile(profile, None, window, cx);
                } else {
                    ws.open_or_focus_profile(profile, window, cx);
                }
            });
        })
        .detach();
        true
    }

    // A credential read may complete after a profile edit or a tab move.
    fn current_launch(
        &self,
        id: usize,
        profile: &Profile,
        route: Option<&Profile>,
        cx: &gpui::App,
    ) -> Option<Profile> {
        if let Some(route) = route
            && !self
                .config
                .profiles
                .iter()
                .any(|saved| saved.id == route.id && saved.connection == route.connection)
        {
            return None;
        }
        self.profile_for_pane(id, cx)
            .filter(|current| current.id == profile.id && current.connection == profile.connection)
    }

    fn reconnect_in_background(&mut self, profile: Profile, id: usize, cx: &mut Context<Self>) {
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
        let login = SavedLogin {
            target: credential,
            tunnel,
        };
        let load = cx.background_executor().spawn(async move { login.load() });
        let task = cx.spawn(async move |this, cx| {
            let result = load.await;
            let _ = Self::update_primary(&this, cx, |this, window, cx| {
                if this.closing || !matches!(
                    this.recovery.retries.get(&id).map(|retry| &retry.phase),
                    Some(RetryPhase::Loading { .. })
                ) {
                    return;
                }
                if this.primary.state.is_locked()
                    || this.retry_window_busy(id, window, cx)
                {
                    if let Some(retry) = this.recovery.retries.get_mut(&id) {
                        retry.phase = RetryPhase::Scheduled(Instant::now() + retry_delay(0));
                    }
                    return;
                }
                if this.pause_if_target_changed(id, cx) {
                    return;
                }
                let Some(current) = this.current_launch(id, &profile, route.as_ref(), cx) else {
                    this.recovery.retries.remove(&id);
                    return;
                };
                match result {
                    Ok(login) if login.ready_for(&current) => {
                        if let Some(retry) = this.recovery.retries.get_mut(&id) {
                            retry.attempts += 1;
                            retry.phase = RetryPhase::Connecting;
                            this.reconnect_with_credentials(current, id, login, window, cx);
                        }
                    }
                    Ok(_) => this.pause_reconnect_for_authentication(id, &current.name, cx),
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
            retry.phase = RetryPhase::Loading { _task: task };
        }
    }

    pub(super) fn reset_reconnect(&mut self, id: usize) {
        self.recovery.reset(id);
    }
    pub(super) fn try_saved_authentication(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing
            || self.lock_screen.locked
            || self.ui_for(window).palette.is_open()
            || self.host_state(window).prompts.is_busy()
            || self.ui_for(window).dialog.has_pending_input(cx)
            || self.active_authentication(window, cx).is_some()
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
        let recovering = reconnect.is_some_and(|retry| {
            self.recovery
                .retries
                .get(&retry.pane())
                .is_some_and(|retry| matches!(retry.phase, RetryPhase::Connecting))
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
    pub(super) fn apply_restored_position(
        &self,
        id: usize,
        position: &PanePosition,
        cx: &mut Context<Self>,
    ) {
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

    pub(super) fn cancel_reconnect_for_modal(&mut self, window: &Window, cx: &mut Context<Self>) {
        if let Some(Modal::Auth {
            reconnect: Some(retry),
            ..
        }) = &self.ui_for(window).dialog.modal
            && !matches!(self.panes.get(&retry.pane()), Some(Pane::Pending(_)))
        {
            let id = retry.pane();
            self.recovery
                .gateway_retries
                .retain(|batch| batch.current != id);
            self.recovery.stop_reconnect(id, StoppedRetry::Summary);
        }
        cx.notify();
    }

    pub(super) fn cancel_workspace_recovery(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.recovery.gateway_retries.clear();
        if self.recovery.restoring.is_some() {
            self.stop_restore(cx);
            self.restore_focus(window, cx);
        } else {
            self.recovery.stopped.extend(
                self.recovery
                    .retries
                    .drain()
                    .map(|(id, _)| (id, StoppedRetry::Summary)),
            );
        }
        cx.notify();
    }

    pub(super) fn recovery_status(&self) -> Option<String> {
        if let Some(restore) = &self.recovery.restoring {
            return Some(rustterm::trf!(
                i18n_key::WORKSPACE_RESTORING_WORKSPACE_DONE_TOTAL,
                done = restore.done(),
                total = restore.total
            ));
        }
        (!self.recovery.retries.is_empty()).then(|| {
            rustterm::trf!(
                i18n_key::WORKSPACE_PENDING_RECONNECT_COUNT,
                count = self.recovery.retries.len()
            )
        })
    }

    pub(super) fn remember_opened_connection(&mut self, id: Uuid, cx: &mut Context<Self>) {
        if !self.opening_initial_tabs
            && self.config.profiles.iter().any(|profile| profile.id == id)
            && self.local.recent.remember(id)
        {
            self.invalidate_connection_results();
            self.mark_workspace_dirty(cx);
        }
    }

    pub(super) fn workspace_for_profiles(
        &self,
        profiles: &[Profile],
        cx: &gpui::App,
    ) -> WorkspaceSnapshot {
        let ids = self
            .all_tabs()
            .chain(self.recovery.opening.iter().flat_map(|window| &window.tabs))
            .flat_map(|tab| tab.layout.pane_ids());
        let (positions, panes) = self.snapshot_positions(ids, profiles, cx);
        self.snapshot_layout(&positions, panes, cx)
    }

    fn snapshot_positions(
        &self,
        ids: impl Iterator<Item = usize>,
        profiles: &[Profile],
        cx: &gpui::App,
    ) -> (HashMap<usize, usize>, Vec<PanePosition>) {
        let mut panes = Vec::new();
        let mut positions = HashMap::new();
        for id in ids {
            if let Some(position) = self.pane_position(id, profiles, cx) {
                positions.insert(id, panes.len());
                panes.push(position);
            }
        }
        (positions, panes)
    }

    fn pane_position(
        &self,
        id: usize,
        profiles: &[Profile],
        cx: &gpui::App,
    ) -> Option<PanePosition> {
        let profile = self.pane_profiles.get(&id)?;
        if self.pane_profiles.change(id, profiles).is_some() {
            return None;
        }
        let saved = profiles.iter().find(|known| known.id == profile.id);
        let known = saved.is_some();
        if !known
            && !matches!(&profile.connection, Connection::Local(local) if local.args.is_empty() && local.env.is_empty())
        {
            return None;
        }
        let mut position = PanePosition {
            profile: profile.id,
            revision: if let Some(saved) = saved {
                Some(profile_revision(saved, profiles)?)
            } else {
                None
            },
            ssh_session: self.session_names.position(id),
            ..match self.panes.get(&id) {
                Some(Pane::Pending(view)) => view.read(cx).position.clone(),
                _ => PanePosition::default(),
            }
        };
        match self.panes.get(&id) {
            Some(Pane::Terminal(view)) => {
                position.directory = view.read(cx).reconnect_directory();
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
        Some(position)
    }

    fn start_reconnect_worker(&mut self, cx: &mut Context<Self>) {
        if self.recovery.retry_task.is_some() {
            return;
        }
        self.recovery.retry_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let keep = Self::update_primary(&this, cx, Self::reconnect_tick).unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));
    }

    pub(super) fn retry_window_busy(
        &self,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // The profile editor lives in the primary window even for detached panes.
        if self.modal_saving || self.reviewing_connection(id, cx) {
            return true;
        }
        let Some(host) = self.pane_window(id) else {
            return true;
        };
        super::tab_windows::with_window(host, window, cx, |owner, cx| {
            self.host_state(owner).prompts.is_busy()
                || self.ui_for(owner).blocks_session_change()
                || self.awaiting_verification(id, cx)
                || self.input_composing(owner, cx)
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
                let handle = host.state.handle;
                let owner = cx.weak_entity();
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, cx| {
                        let _ = owner.update(cx, |ws, cx| ws.try_saved_authentication(window, cx));
                    });
                });
            }
        }
    }

    pub(super) fn may_auto_reconnect(&self, id: usize, cx: &gpui::App) -> bool {
        let Some(pane) = self.panes.get(&id) else {
            return false;
        };
        match pane {
            Pane::Terminal(view) => view.read(cx).may_auto_reconnect(),
            Pane::Redis(view) => view.read(cx).may_auto_reconnect(),
            Pane::Database(view) => view.read(cx).may_auto_reconnect(),
            Pane::Rdp(view) => {
                let desktop = view.read(cx);
                desktop.may_auto_reconnect()
                    || (desktop.connection_failed() && self.ssh_gateway_failed(id, cx))
            }
            Pane::Pending(_) | Pane::Elasticsearch(_) | Pane::Pve(_) | Pane::PveConsole(_) => false,
        }
    }

    fn recovery_window(&self, cx: &gpui::App) -> gpui::AnyWindowHandle {
        cx.active_window()
            .filter(|handle| self.host_by_id(handle.window_id()).is_some())
            .unwrap_or(self.primary.state.handle)
    }

    // Re-evaluate on each pass so changing tabs also promotes queued sessions.
    fn recovery_priority(&self, id: usize, foreground: gpui::AnyWindowHandle) -> Option<u8> {
        let window = self.pane_window(id)?;
        let host = self.host_by_id(window.window_id())?;
        if host.state.prompts.is_busy() {
            return None;
        }
        let background = window != foreground;
        Some(if host.focused() == id {
            if background { 2 } else { 0 }
        } else if host.visible_ids().any(|visible| visible == id) {
            if background { 3 } else { 1 }
        } else {
            4
        })
    }

    fn ready_retries(&mut self, cx: &gpui::App) -> Vec<(u8, usize)> {
        let foreground = self.recovery_window(cx);
        let now = Instant::now();
        let waiting = self.gateway_waiters(foreground, cx);
        let mut ready = Vec::new();
        for (&id, pane) in self.panes.iter() {
            if !waiting.contains(&id)
                && self.recovery.retry_ready(
                    id,
                    pane.diagnostic_state(cx) == "connected",
                    pane.is_running(cx),
                    self.may_auto_reconnect(id, cx),
                    now,
                )
                && let Some(priority) = self.recovery_priority(id, foreground)
            {
                ready.push((priority, id));
            }
        }
        ready.sort_unstable();
        ready
    }

    fn retry_slots(&self, cx: &gpui::App) -> usize {
        let active = self
            .recovery
            .retries
            .iter()
            .filter(|(id, retry)| match retry.phase {
                RetryPhase::Loading { .. } => true,
                RetryPhase::Connecting => {
                    self.panes
                        .get(id)
                        .is_some_and(|pane| pane.is_connecting(cx))
                        && !self.awaiting_verification(**id, cx)
                }
                RetryPhase::Scheduled(_) => false,
            })
            .count();
        MAX_STARTING.saturating_sub(active)
    }

    fn reconnect_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.closing {
            return false;
        }
        // Manual opens also finish here after a lock/native prompt is dismissed,
        // independently of whether automatic reconnect is enabled.
        self.resume_pending_logins(window, cx);
        self.advance_gateway_retries(window, cx);
        if !self.config.settings.auto_reconnect {
            if !self.recovery.retries.is_empty() {
                self.recovery.retries.clear();
                cx.notify();
            }
            return true;
        }
        if self.lock_screen.locked {
            return true;
        }
        let previous_count = self.recovery.retries.len();
        self.recovery
            .retries
            .retain(|id, _| self.panes.contains_key(id));
        self.recovery
            .stopped
            .retain(|id, _| self.panes.contains_key(id));
        let ready = self.ready_retries(cx);
        let mut slots = self.retry_slots(cx);
        for (_, id) in ready {
            if slots == 0 {
                break;
            }
            if self.retry_window_busy(id, window, cx) {
                continue;
            }
            let Some(profile) = self.profile_for_pane(id, cx) else {
                self.recovery.stop_reconnect(id, StoppedRetry::Summary);
                continue;
            };
            self.reconnect_in_background(profile, id, cx);
            if self.recovery.retries.contains_key(&id) {
                slots -= 1;
            }
        }
        if previous_count != self.recovery.retries.len() || !self.recovery.retries.is_empty() {
            cx.notify();
        }

        true
    }
}

// Config and workspace files commit independently. A crash between commits
// must never cause a stale pane to launch a different destination.
fn profile_revision(profile: &Profile, profiles: &[Profile]) -> Option<Uuid> {
    let route = match profile.connection.ssh_profile() {
        Some(id) => Some(profiles.iter().find(|saved| saved.id == id)?),
        None => None,
    };
    let vpn = profile.vpn_profile.or_else(|| route?.vpn_profile);
    let tunnel = route.map(|hop| &hop.connection);
    // A different saved gateway is a new route, even if its endpoint is identical.
    // Keep the revision of unrelated workspaces unchanged.
    let bytes = match vpn {
        Some(id) => serde_json::to_vec(&(&profile.connection, tunnel, id)),
        None => serde_json::to_vec(&(&profile.connection, tunnel)),
    }
    .ok()?;
    Some(Uuid::new_v5(&profile.id, &bytes))
}

struct RestorablePane {
    index: usize,
    profile: Profile,
    position: PanePosition,
}

#[derive(Clone, Copy, Default)]
struct SkippedPanes {
    missing: usize,
    changed: usize,
}

impl SkippedPanes {
    fn resolve(
        &mut self,
        positions: impl IntoIterator<Item = PanePosition>,
        profiles: &[Profile],
    ) -> Vec<RestorablePane> {
        let mut panes = Vec::new();
        for (index, position) in positions.into_iter().enumerate() {
            if let Some(profile) = profile_at_position(&position, profiles) {
                panes.push(RestorablePane {
                    index,
                    profile,
                    position,
                });
            } else if profiles.iter().any(|p| p.id == position.profile) {
                self.changed += 1;
            } else {
                self.missing += 1;
            }
        }
        panes
    }

    fn message(self) -> Option<Message> {
        match (self.missing, self.changed) {
            (0, 0) => None,
            (count, 0) => Some(rustterm::msg!(
                i18n_key::WORKSPACE_RESTORE_MISSING,
                count = count
            )),
            (0, count) => Some(rustterm::msg!(
                i18n_key::WORKSPACE_RESTORE_CHANGED,
                count = count
            )),
            (missing, changed) => Some(rustterm::msg!(
                i18n_key::WORKSPACE_RESTORE_SKIPPED,
                missing = missing,
                changed = changed
            )),
        }
    }
}

pub(super) fn profile_at_position(
    position: &PanePosition,
    profiles: &[Profile],
) -> Option<Profile> {
    let mut profile = profiles
        .iter()
        .find(|profile| profile.id == position.profile)
        .filter(|saved| {
            position
                .revision
                .is_none_or(|revision| profile_revision(saved, profiles) == Some(revision))
        })
        .cloned()
        .or_else(|| {
            position.local.as_ref().map(|local| {
                let mut profile =
                    Profile::local(tr(i18n_key::COMMON_LOCAL_TERMINAL), local.clone());
                profile.id = position.profile;
                profile
            })
        })?;
    apply_position(&mut profile, position);
    Some(profile)
}

pub(super) fn apply_position(profile: &mut Profile, position: &PanePosition) {
    match &mut profile.connection {
        Connection::Local(local) => {
            if let Some(directory) = &position.directory {
                local.cwd = Some(PathBuf::from(directory));
            }
        }
        Connection::Redis(redis) => {
            redis.database = position.redis_database(redis);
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
    mod closed;
    mod gateway;
    mod view_state;
    use super::*;
    use crate::app::workspace::NoticeSource;
    use rustterm::config::{AppConfig, LocalConfig};

    fn workspace(
        app: &mut gpui::TestAppContext,
    ) -> (
        tempfile::TempDir,
        Entity<Workspace>,
        gpui::VisualTestContext,
    ) {
        let mut config = AppConfig::default();
        config
            .profiles
            .push(Profile::local("Terminal", LocalConfig::default()));
        workspace_from(app, config, None)
    }

    fn workspace_from(
        app: &mut gpui::TestAppContext,
        config: AppConfig,
        saved: Option<rustterm::config::WorkspaceState>,
    ) -> (
        tempfile::TempDir,
        Entity<Workspace>,
        gpui::VisualTestContext,
    ) {
        workspace_with_focus(app, config, saved, false)
    }

    fn workspace_with_focus(
        app: &mut gpui::TestAppContext,
        config: AppConfig,
        saved: Option<rustterm::config::WorkspaceState>,
        active: bool,
    ) -> (
        tempfile::TempDir,
        Entity<Workspace>,
        gpui::VisualTestContext,
    ) {
        let mounted = mount_workspace(app, config, saved, active);
        mounted.2.run_until_parked();
        mounted
    }

    fn mount_workspace(
        app: &mut gpui::TestAppContext,
        config: AppConfig,
        saved: Option<rustterm::config::WorkspaceState>,
        active: bool,
    ) -> (
        tempfile::TempDir,
        Entity<Workspace>,
        gpui::VisualTestContext,
    ) {
        use crate::app::Startup;
        use rustterm::config::{AppPaths, ConfigLock};

        let directory = tempfile::tempdir().unwrap();
        let paths = AppPaths::discover(Some(directory.path().join("config"))).unwrap();
        let lock = ConfigLock::acquire(&paths.config).unwrap();
        let profile = config.profiles.last().unwrap().clone();
        app.background_executor.allow_parking();
        let handle = app.add_window(|window, cx| {
            if active {
                window.activate_window();
            }
            Workspace::new(
                config,
                paths,
                lock,
                Startup {
                    restore: saved.is_some(),
                    workspace: (saved.unwrap_or_default(), Default::default()),
                    profile,
                    panes: 1,
                    rdp_file: None,
                    exit_update: Default::default(),
                },
                window,
                cx,
            )
        });
        let workspace = handle.root(app).unwrap();
        (
            directory,
            workspace,
            gpui::VisualTestContext::from_window(handle.into(), app),
        )
    }

    #[gpui::test]
    fn reconnect_notice_uses_the_ssh_tab_instance_number(app: &mut gpui::TestAppContext) {
        let (_directory, owner, ref mut cx) = workspace(app);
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

    fn add_test_desktop(
        ws: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> (usize, Profile) {
        let config = rustterm::config::RdpConfig {
            host: "127.0.0.1".into(),
            username: "test".into(),
            ..Default::default()
        };
        let profile = Profile::rdp("Desktop", config.clone());
        let slot = ws.reserve_pane(None, None);
        ws.add_rdp(
            profile.clone(),
            crate::app::rdp_view::RdpLaunch {
                config,
                secret: Secret::new(String::new()).into(),
                ssh: None,
                reconnect: None,
                view: None,
            },
            slot,
            window,
            cx,
        );
        (ws.primary.focused(), profile)
    }

    fn disconnected_rdp(
        ws: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> (usize, Profile) {
        let (id, profile) = add_test_desktop(ws, window, cx);
        ws.panes[&id].close(cx);
        (id, profile)
    }

    #[gpui::test]
    fn long_rdp_diagnostics_scroll_without_pushing_recovery_actions_offscreen(
        app: &mut gpui::TestAppContext,
    ) {
        let (_directory, workspace, ref mut cx) = workspace(app);
        cx.simulate_resize(gpui::size(gpui::px(410.), gpui::px(288.)));
        let pane = workspace.update_in(cx, |ws, window, cx| {
            let (id, _) = disconnected_rdp(ws, window, cx);
            ws.recovery.pause_reconnect(
                id,
                Message::from_error(
                    "The connection could not be started. Check the server settings.\n".repeat(32),
                ),
            );
            cx.notify();
            id
        });
        cx.run_until_parked();
        let card = cx.debug_bounds("rdp-connection-state").unwrap();
        let dismiss = cx.debug_bounds("dismiss-reconnect-notice").unwrap();
        let retry = cx.debug_bounds("retry-now").unwrap();
        assert!(
            card.bottom() <= gpui::px(288.) && card.right() <= gpui::px(410.),
            "{card:?}"
        );
        for button in [dismiss, retry] {
            assert!(
                card.contains(&button.origin) && card.contains(&button.bottom_right()),
                "{button:?} in {card:?}"
            );
        }
        cx.simulate_click(dismiss.center(), Default::default());
        cx.run_until_parked();
        assert!(workspace.read_with(cx, |ws, _| {
            ws.recovery.progress(pane, Instant::now()).is_none()
        }));
        assert!(cx.debug_bounds("rdp-reconnect").is_some());
    }

    #[gpui::test]
    fn rdp_authentication_pause_clears_on_manual_reconnect_and_can_be_dismissed(
        app: &mut gpui::TestAppContext,
    ) {
        let (_directory, workspace, ref mut cx) = workspace(app);
        let open_paused = |ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>| {
            let (id, profile) = disconnected_rdp(ws, window, cx);
            ws.reconnect_in_background(profile, id, cx);
            id
        };
        let first = workspace.update_in(cx, open_paused);
        let retry = cx.debug_bounds("retry-now").unwrap();
        let card = cx
            .debug_bounds("rdp-connection-state")
            .expect("one connection card");
        assert!(
            card.contains(&retry.center()),
            "the action belongs to the card"
        );
        assert!(
            cx.debug_bounds("rdp-reconnect").is_none(),
            "two competing recovery buttons"
        );
        cx.simulate_click(retry.center(), gpui::Modifiers::default());
        let second = workspace.update_in(cx, |ws, window, cx| {
            assert!(matches!(
                ws.primary.ui.dialog.modal,
                Some(Modal::Auth { .. })
            ));
            assert!(
                ws.notices.latest().is_none(),
                "stale pause in the authentication dialog"
            );
            assert!(ws.recovery.progress(first, Instant::now()).is_none());
            ws.cancel_reconnect_for_modal(window, cx);
            ws.dismiss_modal(cx);
            ws.notices
                .report(NoticeSource::Workspace, i18n_key::UPDATES_BUSY_EXIT.into());
            open_paused(ws, window, cx)
        });
        let dismiss = cx.debug_bounds("dismiss-reconnect-notice").unwrap();
        cx.simulate_click(dismiss.center(), gpui::Modifiers::default());
        // GPUI retains the last bounds of a selector after removal. Check the
        // replacement action and the actual retry state instead.
        assert!(cx.debug_bounds("rdp-reconnect").is_some());
        workspace.update_in(cx, |ws, window, cx| {
            assert!(ws.recovery.progress(second, Instant::now()).is_none());
            assert!(ws.recovery.progress(first, Instant::now()).is_some());
            assert!(
                !ws.recovery
                    .retry_ready(second, false, false, true, Instant::now())
            );
            assert!(ws.recovery.retries.is_empty());
            let profile = ws.profile_for_pane(second, cx).unwrap();
            ws.open_or_focus_profile(profile, window, cx);
            assert!(matches!(
                ws.primary.ui.dialog.modal,
                Some(Modal::Auth { .. })
            ));
            assert_eq!(
                ws.notices.latest().cloned(),
                Some(i18n_key::UPDATES_BUSY_EXIT.into())
            );
            assert!(ws.recovery.progress(first, Instant::now()).is_some());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn reconnect_shortcut_passes_through_to_a_live_desktop(app: &mut gpui::TestAppContext) {
        let (_directory, workspace, ref mut cx) = workspace(app);
        let (id, _publish) = workspace.update_in(cx, |ws, window, cx| {
            window.activate_window();
            let (id, _) = add_test_desktop(ws, window, cx);
            let Pane::Rdp(view) = &ws.panes[&id] else {
                panic!("expected a desktop");
            };
            let publish = view.update(cx, |view, _| view.simulate_desktop());
            publish(1, 255);
            view.read(cx).focus_handle().clone().focus(window, cx);
            (id, publish)
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-shift-r");
        workspace.update_in(cx, |ws, window, cx| {
            assert!(!window.default_prevented());
            assert!(ws.panes[&id].is_running(cx));
            assert!(ws.modal_in(window).is_none());
        });
    }

    #[gpui::test]
    fn reconnect_shortcut_reopens_the_disconnected_desktop_in_its_own_tab(
        app: &mut gpui::TestAppContext,
    ) {
        let (_directory, workspace, ref mut cx) = workspace(app);
        let id = workspace.update_in(cx, |ws, window, cx| {
            window.activate_window();
            let (id, _) = disconnected_rdp(ws, window, cx);
            ws.panes[&id].focus_handle(cx).clone().focus(window, cx);
            id
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-r");
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("ctrl-shift-r").unwrap(),
            is_held: true,
            prefer_character_input: false,
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-reconnect").is_some());
        workspace.update_in(cx, |ws, window, _| assert!(ws.modal_in(window).is_none()));
        cx.simulate_keystrokes("ctrl-shift-r");
        cx.run_until_parked();
        workspace.update_in(cx, |ws, window, _| {
            assert!(matches!(ws.modal_in(window), Some(Modal::Auth { .. })));
            assert_eq!(ws.window_focus(window), id);
            assert_eq!(ws.primary.tabs.len(), 2);
        });
    }

    fn failed_redis(
        owner: &Entity<Workspace>,
        cx: &mut gpui::VisualTestContext,
        username: Option<String>,
    ) -> (socket2::Socket, usize) {
        use crate::app::redis_view::RedisLaunch;
        use rustterm::config::RedisConfig;

        // Keep the port reserved without accepting the initial connection.
        let listener =
            socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
        listener
            .bind(&std::net::SocketAddr::from(([127, 0, 0, 1], 0)).into())
            .unwrap();
        let id = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.config.settings.auto_reconnect = false;
            let config = RedisConfig {
                username,
                host: "127.0.0.1".into(),
                port: listener.local_addr().unwrap().as_socket().unwrap().port(),
                tls: true,
                ..Default::default()
            };
            let profile = Profile::redis("Cache", config.clone());
            ws.config.profiles.push(profile.clone());
            let slot = ws.reserve_pane(None, None);
            let id = slot.id;
            ws.add_redis(
                profile,
                RedisLaunch {
                    config,
                    secret: None,
                    sentinel_secret: None,
                    ssh: None,
                },
                slot,
                window,
                cx,
            );
            id
        });
        gateway::wait_for_failures(owner, cx, &[id]);
        owner.update_in(cx, |ws, window, cx| {
            ws.config.settings.auto_reconnect = true;
            ws.reconnect_tick(window, cx);
            assert!(matches!(
                ws.recovery.progress(id, Instant::now()),
                Some(RetryProgress::Waiting { .. })
            ));
        });
        cx.run_until_parked();
        (listener, id)
    }

    fn paused_redis_retry(owner: &Entity<Workspace>, cx: &mut gpui::VisualTestContext) -> usize {
        let (_listener, id) = failed_redis(owner, cx, Some("operator".into()));
        owner.update_in(cx, |ws, window, cx| {
            ws.recovery.retries.get_mut(&id).unwrap().phase = RetryPhase::Scheduled(Instant::now());
            ws.reconnect_tick(window, cx);
            assert_eq!(
                ws.recovery.progress(id, Instant::now()),
                Some(RetryProgress::Stopped)
            );
            assert!(ws.modal_in(window).is_none());
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("dismiss-reconnect-notice").is_some());
        id
    }

    fn sign_in_from_retry(owner: &Entity<Workspace>, cx: &mut gpui::VisualTestContext, id: usize) {
        let retry = cx
            .debug_bounds("retry-now")
            .expect("sign in from the retry bar");
        cx.simulate_click(retry.center(), Default::default());
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, _| {
            assert!(matches!(ws.modal_in(window), Some(Modal::Auth { .. })));
            assert_eq!(ws.window_focus(window), id);
            assert_eq!(ws.primary.tabs.len(), 2);
            assert!(ws.recovery.progress(id, Instant::now()).is_none());
        });
    }

    #[gpui::test]
    fn paused_redis_retry_offers_sign_in_in_the_same_tab(app: &mut gpui::TestAppContext) {
        let (_directory, owner, ref mut cx) = workspace(app);
        let id = paused_redis_retry(&owner, cx);
        sign_in_from_retry(&owner, cx, id);
    }

    #[gpui::test]
    fn paused_redis_retry_withdraws_sign_in_when_the_target_changes_or_disappears(
        app: &mut gpui::TestAppContext,
    ) {
        let (_directory, owner, ref mut cx) = workspace(app);
        let id = paused_redis_retry(&owner, cx);
        assert!(cx.debug_bounds("retry-now").is_some());
        for deleted in [false, true] {
            owner.update_in(cx, |ws, _, cx| {
                let target = ws.pane_profiles.get(&id).unwrap().id;
                if deleted {
                    ws.config.profiles.retain(|p| p.id != target);
                } else if let Some(profile) = ws.config.profiles.iter_mut().find(|p| p.id == target)
                    && let Connection::Redis(redis) = &mut profile.connection
                {
                    redis.host = "replacement.test".into();
                }
                cx.notify();
            });
            cx.run_until_parked();
            assert!(cx.debug_bounds("retry-now").is_none());
            assert!(cx.debug_bounds("dismiss-reconnect-notice").is_some());
        }
    }

    #[gpui::test]
    fn stopping_a_redis_retry_cancels_the_connection_and_keeps_manual_retry_available(
        app: &mut gpui::TestAppContext,
    ) {
        let (_directory, owner, ref mut cx) = workspace(app);
        let (listener, id) = failed_redis(&owner, cx, None);
        assert!(cx.debug_bounds("retry-now").is_some());
        assert!(cx.debug_bounds("retry-stop").is_some());
        listener.listen(1).unwrap();
        owner.update_in(cx, |ws, window, cx| {
            ws.recovery.retries.get_mut(&id).unwrap().phase = RetryPhase::Scheduled(Instant::now());
            ws.reconnect_tick(window, cx);
        });
        cx.run_until_parked();
        assert!(owner.read_with(cx, |ws, cx| ws.panes[&id].is_connecting(cx)));
        assert!(cx.debug_bounds("retry-now").is_none());
        let stop = cx
            .debug_bounds("retry-stop")
            .expect("the in-flight retry must be cancellable");
        cx.simulate_click(stop.center(), Default::default());
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            ws.reconnect_tick(window, cx);
            assert!(!ws.panes[&id].is_running(cx));
            assert_eq!(
                ws.recovery.progress(id, Instant::now()),
                Some(RetryProgress::Stopped)
            );
        });
        sign_in_from_retry(&owner, cx, id);
    }

    #[gpui::test]
    fn rdp_retry_countdown_stop_and_manual_retry_share_one_card(app: &mut gpui::TestAppContext) {
        let (_directory, workspace, ref mut cx) = workspace(app);
        let id = workspace.update_in(cx, |ws, window, cx| {
            let (id, _) = disconnected_rdp(ws, window, cx);
            ws.config.settings.auto_reconnect = true;
            ws.recovery
                .retry_ready(id, false, false, true, Instant::now());
            cx.notify();
            id
        });
        let card = cx.debug_bounds("rdp-connection-state").unwrap();
        let stop = cx.debug_bounds("retry-stop").unwrap();
        assert!(card.contains(&stop.center()));
        assert!(card.contains(&cx.debug_bounds("retry-now").unwrap().center()));
        assert!(cx.debug_bounds("rdp-reconnect").is_none());
        cx.simulate_click(stop.center(), Default::default());
        assert!(cx.debug_bounds("dismiss-reconnect-notice").is_some());
        assert_eq!(
            workspace.read_with(cx, |ws, _| ws.recovery.progress(id, Instant::now())),
            Some(RetryProgress::Stopped)
        );
        assert!(cx.debug_bounds("retry-now").is_some());
        assert!(cx.debug_bounds("rdp-reconnect").is_none());
        workspace.update_in(cx, |ws, _, cx| {
            ws.recovery.reset(id);
            ws.recovery
                .retry_ready(id, false, false, true, Instant::now());
            let retry = ws.recovery.retries.get_mut(&id).unwrap();
            retry.phase = RetryPhase::Connecting;
            retry.attempts = 1;
            cx.notify();
        });
        workspace.update_in(cx, |ws, window, cx| {
            assert!(matches!(&ws.panes[&id], Pane::Rdp(view) if !view.read(cx).can_retry_now()));
            ws.pane_event(&PaneEvent::Reconnect(id), window, cx);
            assert!(ws.modal_in(window).is_none());
            assert_eq!(
                ws.recovery.progress(id, Instant::now()),
                Some(RetryProgress::Connecting { attempt: 1 })
            );
        });
        let stop = cx.debug_bounds("retry-stop").unwrap();
        cx.simulate_click(stop.center(), Default::default());
        assert_eq!(
            workspace.read_with(cx, |ws, _| ws.recovery.progress(id, Instant::now())),
            Some(RetryProgress::Stopped)
        );
    }

    #[gpui::test]
    fn a_failed_ssh_restart_stays_with_the_disconnected_terminal(app: &mut gpui::TestAppContext) {
        let (_directory, workspace, ref mut cx) = workspace(app);
        workspace.update_in(cx, |ws, window, cx| {
            let profile = Profile::ssh("Desktop", SshConfig::default());
            let slot = ws.reserve_pane(None, None);
            ws.add_session(
                profile.clone(),
                Err(anyhow::anyhow!("offline")),
                slot,
                window,
                cx,
            );
            let id = ws.primary.focused();
            let slot = ws.reserve_pane(Some(id), None);
            ws.add_session(
                profile,
                Err(anyhow::anyhow!("restart failed")),
                slot,
                window,
                cx,
            );
            assert!(
                ws.notices.latest().is_none(),
                "restart error leaked into the workspace"
            );
            assert!(ws.render_reconnect_progress(id, cx).is_some());
            let Pane::Terminal(view) = &ws.panes[&id] else {
                panic!("expected a terminal");
            };
            assert_eq!(
                view.read(cx).connection_menu_item().shortcut,
                "Ctrl+Shift+R"
            );
            ws.pane_event(&PaneEvent::Reconnect(id), window, cx);
            assert!(ws.render_reconnect_progress(id, cx).is_none());
            assert!(ws.notices.latest().is_none());
        });
    }

    #[gpui::test]
    fn settings_do_not_freeze_retry_state_in_a_different_window(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = workspace(app);
        let first = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            ws.config.settings.auto_reconnect = true;
            let slot = ws.reserve_pane(None, None);
            ws.add_session(
                Profile::ssh("offline", SshConfig::default()),
                Err(anyhow::anyhow!("connection cancelled")),
                slot,
                window,
                cx,
            );
            let first = ws.primary.focused();
            ws.move_dragged_tab(
                ws.primary.tabs[ws.primary.active].id,
                None,
                None,
                window,
                cx,
            );
            first
        });
        cx.run_until_parked();
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            ws.open_settings(crate::app::forms::SettingsSection::General, window, cx);
            assert!(ws.retry_window_busy(ws.primary.focused(), window, cx));
            assert!(!ws.retry_window_busy(first, window, cx));
            let permit = ws
                .detached
                .values()
                .next()
                .unwrap()
                .state
                .prompts
                .acquire()
                .unwrap();
            assert!(ws.retry_window_busy(first, window, cx));
            drop(permit);
            let _main = ws.host_state(window).prompts.acquire().unwrap();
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
        let (_directory, owner, ref mut cx) = workspace(app);
        owner.update_in(cx, |ws, window, cx| {
            let id = ws.primary.focused();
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
            assert!(ws.local.snapshot.panes.is_empty());
            ws.reconnect_in_background(profile, id, cx);
            let Some(StoppedRetry::Notice(reason)) = ws.recovery.stopped.get(&id) else {
                panic!("expected a paused retry");
            };
            assert_eq!(reason.render(), tr(i18n_key::WORKSPACE_TARGET_CHANGED));
        });
    }

    fn startup_layout(
        profiles: &[Profile],
        active: usize,
    ) -> (AppConfig, rustterm::config::WorkspaceState) {
        let mut config = AppConfig::default();
        config.settings.restore_workspace = true;
        config.profiles.extend_from_slice(profiles);
        let mut state = rustterm::config::WorkspaceState::default();
        state.snapshot.panes = profiles
            .iter()
            .map(|profile| PanePosition {
                profile: profile.id,
                revision: profile_revision(profile, &config.profiles),
                ..Default::default()
            })
            .collect();
        state.snapshot.windows = vec![rustterm::config::SavedWindow {
            active,
            tabs: profiles
                .iter()
                .enumerate()
                .map(|(index, profile)| SavedTab {
                    title: profile.name.clone(),
                    pinned: false,
                    zoomed: false,
                    focused: index,
                    layout: SavedLayout::Pane { index },
                })
                .collect(),
            ..Default::default()
        }];
        state.snapshot.validate().unwrap();
        (config, state)
    }

    #[gpui::test]
    fn startup_shows_the_whole_layout_and_starts_the_selected_session_first(
        app: &mut gpui::TestAppContext,
    ) {
        let (config, state) = startup_layout(
            &[
                Profile::local("First", LocalConfig::default()),
                Profile::local("Selected", LocalConfig::default()),
            ],
            1,
        );
        let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            assert_eq!((ws.primary.tabs.len(), ws.primary.active), (2, 1));
            assert_eq!(ws.primary.tabs[1].title, "Selected");
            assert_eq!(ws.primary.focused(), ws.primary.tabs[1].focused);
            assert!(ws.advance_restore(window, cx));
            assert!(matches!(ws.panes[&ws.primary.focused()], Pane::Terminal(_)));
            assert!(!matches!(
                ws.panes[&ws.primary.tabs[0].focused],
                Pane::Terminal(_)
            ));
            ws.cancel_workspace_recovery(window, cx);
            assert!(!ws.advance_restore(window, cx));
            assert_eq!(ws.primary.tabs.len(), 2);
            assert!(!matches!(
                ws.panes[&ws.primary.tabs[0].focused],
                Pane::Terminal(_)
            ));
            ws.set_active(0, window, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(owner.read_with(cx, |ws, _| matches!(
            ws.panes[&ws.primary.focused()],
            Pane::Terminal(_)
        )));
    }

    #[gpui::test]
    fn restoring_windows_keeps_independent_rdp_toolbar_positions(app: &mut gpui::TestAppContext) {
        let (config, mut state) = startup_layout(
            &[
                Profile::local("Primary", LocalConfig::default()),
                Profile::local("Other", LocalConfig::default()),
            ],
            0,
        );
        let tabs = state.snapshot.windows[0].tabs.split_off(1);
        state.snapshot.windows[0].rdp_toolbar_position = Some(0.25);
        state.snapshot.windows.push(rustterm::config::SavedWindow {
            tabs,
            rdp_toolbar_position: Some(0.75),
            ..Default::default()
        });
        state.snapshot = toml::from_str(&toml::to_string(&state.snapshot).unwrap()).unwrap();
        let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
        owner.read_with(cx, |ws, cx| {
            let snapshot = ws.workspace_for_profiles(&ws.config.profiles, cx);
            assert_eq!(snapshot.windows.len(), 2);
            assert_eq!(snapshot.windows[0].rdp_toolbar_position, Some(0.25));
            assert_eq!(snapshot.windows[1].rdp_toolbar_position, Some(0.75));
        });
    }

    #[gpui::test]
    fn restore_starts_the_focused_window_before_an_inactive_primary_window(
        app: &mut gpui::TestAppContext,
    ) {
        let (config, mut state) = startup_layout(
            &[
                Profile::local("Background", LocalConfig::default()),
                Profile::local("Foreground", LocalConfig::default()),
            ],
            0,
        );
        let tabs = state.snapshot.windows[0].tabs.split_off(1);
        state.snapshot.windows.push(rustterm::config::SavedWindow {
            tabs,
            ..Default::default()
        });
        let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
        let handle = owner.read_with(cx, |ws, _| {
            ws.detached.values().next().unwrap().state.handle
        });
        let mut other = gpui::VisualTestContext::from_window(handle, cx);
        other.update(|window, _| window.activate_window());
        other.run_until_parked();
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            assert!(cx.active_window() == Some(handle));
            let id = ws.detached[&handle.window_id()].focused();
            assert!(ws.advance_restore(window, cx));
            assert!(ws.panes[&id].is_connecting(cx));
            assert!(
                matches!(&ws.panes[&ws.primary.focused()], Pane::Pending(view) if view.read(cx).scheduled())
            );
        });
        other.run_until_parked();
        owner.read_with(cx, |ws, _| {
            let focused = ws.detached[&handle.window_id()].focused();
            assert!(matches!(ws.panes[&focused], Pane::Terminal(_)));
        });
    }

    fn opening_third_window(
        app: &mut gpui::TestAppContext,
    ) -> (
        tempfile::TempDir,
        Entity<Workspace>,
        gpui::VisualTestContext,
    ) {
        let profiles =
            ["First", "Second", "Third"].map(|name| Profile::local(name, LocalConfig::default()));
        let (config, mut state) = startup_layout(&profiles, 0);
        for tab in state.snapshot.windows[0].tabs.split_off(1) {
            state.snapshot.windows.push(rustterm::config::SavedWindow {
                tabs: vec![tab],
                ..Default::default()
            });
        }
        let (dir, owner, cx) = mount_workspace(app, config, Some(state), false);
        // Stop between the second and third native window completions.
        while owner.read_with(app, |ws, _| ws.detached.is_empty()) {
            assert!(app.background_executor.tick());
        }
        assert_eq!(owner.read_with(app, |ws, _| ws.hosts().count()), 2);
        (dir, owner, cx)
    }

    #[gpui::test]
    fn pinning_while_opening_a_window_preserves_the_entire_saved_layout(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = opening_third_window(app);
        let paths = owner.update_in(cx, |ws, _, cx| {
            ws.set_tab_pinned(ws.primary.tabs[0].id, true, cx);
            ws.flush_pending_workspace(cx);
            ws.paths.clone()
        });
        cx.run_until_parked();
        let snapshot = paths.load_workspace().0.snapshot;
        assert_eq!(snapshot.windows.len(), 3);
        assert!(snapshot.windows[0].tabs[0].pinned);
        assert_eq!(snapshot.windows[2].tabs[0].title, "Third");
        assert_eq!(snapshot.panes.len(), 3);
    }

    #[gpui::test]
    fn closing_the_primary_while_opening_a_window_keeps_the_remaining_sessions(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = opening_third_window(app);
        let next = owner.read_with(cx, |ws, _| {
            ws.detached.values().next().unwrap().state.handle
        });
        let mut other = gpui::VisualTestContext::from_window(next, cx);
        owner.update_in(&mut other, |ws, window, cx| {
            let old = ws.primary.state.handle;
            assert!(ws.promote_window(window, &[ws.primary.focused()], cx));
            old.update(cx, |_, old, _| old.remove_window()).unwrap();
        });
        other.run_until_parked();
        for _ in 0..3 {
            other
                .background_executor
                .advance_clock(Duration::from_millis(50));
            other.run_until_parked();
        }
        owner.read_with(&other.cx, |ws, _| {
            assert_eq!(ws.hosts().count(), 2);
            assert_eq!(ws.panes.len(), 2);
            assert!(
                ws.panes
                    .values()
                    .all(|pane| matches!(pane, Pane::Terminal(_)))
            );
        });
    }

    #[gpui::test]
    fn closing_the_initial_window_during_restore_keeps_the_other_windows_queue(
        app: &mut gpui::TestAppContext,
    ) {
        let (config, mut state) = startup_layout(
            &[
                Profile::local("Closing", LocalConfig::default()),
                Profile::local("Background", LocalConfig::default()),
                Profile::local("Foreground", LocalConfig::default()),
            ],
            0,
        );
        let tabs = state.snapshot.windows[0].tabs.split_off(1);
        state.snapshot.windows.push(rustterm::config::SavedWindow {
            tabs,
            active: 1,
            ..Default::default()
        });
        let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
        let remaining = owner.read_with(cx, |ws, _| {
            ws.detached.values().next().unwrap().state.handle
        });
        assert!(!cx.simulate_close());
        cx.run_until_parked();
        assert!(cx.cx.windows() == vec![remaining]);
        let mut other = gpui::VisualTestContext::from_window(remaining, cx);
        for _ in 0..4 {
            other
                .background_executor
                .advance_clock(Duration::from_millis(50));
            other.run_until_parked();
        }
        Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
            assert_eq!(ws.primary.tabs.len(), 2);
            assert_eq!(ws.primary.tabs[ws.primary.active].title, "Foreground");
            assert_eq!(ws.panes.len(), 2);
            assert!(
                ws.panes
                    .values()
                    .all(|pane| matches!(pane, Pane::Terminal(_)))
            );
            assert!(
                ws.panes[&ws.primary.focused()]
                    .focus_handle(cx)
                    .contains_focused(window, cx)
            );
            assert!(ws.recovery_status().is_none());
            ws.persist_workspace(cx);
            assert_eq!(ws.local.snapshot.panes.len(), 2);
            assert_eq!(ws.local.snapshot.windows.len(), 1);
        });
    }

    #[gpui::test]
    fn stopping_restore_cancels_queued_and_in_flight_starts_in_their_own_window(
        app: &mut gpui::TestAppContext,
    ) {
        let profiles = (0..5)
            .map(|index| Profile::local(format!("Pane {index}"), LocalConfig::default()))
            .collect::<Vec<_>>();
        let (config, mut state) = startup_layout(&profiles, 0);
        let tabs = std::mem::take(&mut state.snapshot.windows[0].tabs);
        state.snapshot.windows.push(rustterm::config::SavedWindow {
            tabs,
            active: 4,
            ..Default::default()
        });
        let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
        let handle = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            for _ in 0..5 {
                ws.advance_restore(window, cx);
            }
            let other = ws.detached.values().next().unwrap();
            let preparing = |id| matches!(&ws.panes[&id], Pane::Pending(view) if matches!(view.read(cx).state, crate::app::pane::PendingState::Preparing { .. }));
            assert!(preparing(other.tabs[4].focused));
            assert_eq!(ws.panes.keys().filter(|&&id| preparing(id)).count(), 3);
            let handle = other.state.handle;
            ws.cancel_workspace_recovery(window, cx);
            handle
        });
        cx.run_until_parked();
        let mut other = gpui::VisualTestContext::from_window(handle, cx);
        other.update(|window, _| window.activate_window());
        other.run_until_parked();
        let button = other.debug_bounds("pending-session-connect").unwrap();
        other.simulate_click(button.center(), Default::default());
        other.run_until_parked();
        owner.read_with(&other, |ws, _| {
            assert_eq!(ws.panes.len(), 5);
            assert_eq!(
                ws.panes
                    .values()
                    .filter(|pane| matches!(pane, Pane::Terminal(_)))
                    .count(),
                1
            );
            let host = &ws.detached[&handle.window_id()];
            assert!(matches!(ws.panes[&host.tabs[4].focused], Pane::Terminal(_)));
        });
    }

    #[gpui::test]
    fn pending_login_uses_updated_options_without_switching_destinations(
        app: &mut gpui::TestAppContext,
    ) {
        let remote = Profile::rdp(
            "Remote",
            rustterm::config::RdpConfig {
                host: "desktop.example.org".into(),
                username: "tester".into(),
                ..Default::default()
            },
        );
        let (config, state) = startup_layout(std::slice::from_ref(&remote), 0);
        let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            ws.advance_restore(window, cx);
            let saved = ws
                .config
                .profiles
                .iter_mut()
                .find(|p| p.id == remote.id)
                .unwrap();
            let Connection::Rdp(settings) = &mut saved.connection else {
                unreachable!()
            };
            settings.persistent_bitmap_cache = !settings.persistent_bitmap_cache;
            let updated = saved.connection.clone();
            ws.pane_event(&PaneEvent::Reconnect(ws.primary.focused()), window, cx);
            assert!(
                matches!(ws.modal_in(window), Some(Modal::Auth { profile, .. }) if profile.connection == updated)
            );
            let snapshot = ws.workspace_for_profiles(&ws.config.profiles, cx);
            assert_eq!(snapshot.panes.len(), 1);
            assert_eq!(
                profile_at_position(&snapshot.panes[0], &ws.config.profiles)
                    .unwrap()
                    .connection,
                updated
            );
        });
    }

    #[gpui::test]
    fn manual_retry_reviews_the_new_tunnel_and_keeps_the_old_tab(app: &mut gpui::TestAppContext) {
        let mut gateway = Profile::ssh(
            "Gateway",
            SshConfig {
                username: "test".into(),
                host: "one.example.org".into(),
                ..Default::default()
            },
        );
        let desktop = Profile::rdp(
            "Remote",
            rustterm::config::RdpConfig {
                username: "tester".into(),
                host: "desktop.example.org".into(),
                ssh_profile: Some(gateway.id),
                ..Default::default()
            },
        );
        let (mut config, mut state) = startup_layout(std::slice::from_ref(&desktop), 0);
        let gateway_slot = config.profiles.len();
        config.profiles.push(gateway.clone());
        state.snapshot.panes[0].revision = profile_revision(&desktop, &config.profiles);
        let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
        let id = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            ws.cancel_workspace_recovery(window, cx);
            let id = ws.primary.focused();
            let Connection::Ssh(route) = &mut gateway.connection else {
                panic!("route")
            };
            route.host = "two.example.org".into();
            ws.config.profiles[gateway_slot] = gateway.clone();
            ws.pane_profiles.refresh(&ws.config.profiles);
            ws.pane_event(&PaneEvent::Reconnect(id), window, cx);
            id
        });
        let (_, detail) = cx
            .cx
            .pending_prompt()
            .expect("manual retry should review the changed route");
        assert!(detail.contains("one.example.org") && detail.contains("two.example.org"));
        cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_CANCEL));
        cx.run_until_parked();
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            assert!(ws.modal_in(window).is_none());
            ws.pane_event(&PaneEvent::Reconnect(id), window, cx);
            let Connection::Ssh(route) = &mut gateway.connection else {
                panic!("route")
            };
            route.host = "three.example.org".into();
            ws.config.profiles[gateway_slot] = gateway.clone();
            ws.pane_profiles.refresh(&ws.config.profiles);
        });
        cx.cx
            .simulate_prompt_answer(tr(i18n_key::WORKSPACE_OPEN_UPDATED_PROFILE));
        cx.run_until_parked();
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            assert!(
                ws.modal_in(window).is_none(),
                "a stale confirmation cannot open another route"
            );
            ws.pane_event(&PaneEvent::Reconnect(id), window, cx);
        });
        cx.cx
            .simulate_prompt_answer(tr(i18n_key::WORKSPACE_OPEN_UPDATED_PROFILE));
        cx.run_until_parked();
        Workspace::in_test_window(&owner, cx, |ws, window, _| {
            assert!(matches!(ws.modal_in(window), Some(Modal::Auth {
                reconnect: None, tunnel: Some(tunnel), ..
            }) if tunnel.profile.connection == gateway.connection));
            assert!(ws.pane_profiles.previous_target(id));
            assert!(ws.panes.contains_key(&id));
        });
    }

    #[gpui::test]
    fn reopening_an_edited_desktop_ignores_the_stale_pending_login(app: &mut gpui::TestAppContext) {
        let original = Profile::rdp(
            "Remote",
            rustterm::config::RdpConfig {
                host: "first.example.org".into(),
                username: "tester".into(),
                ..Default::default()
            },
        );
        let (config, state) = startup_layout(std::slice::from_ref(&original), 0);
        let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            ws.advance_restore(window, cx);
            let mut replacement = Profile::rdp(
                "Remote",
                rustterm::config::RdpConfig {
                    host: "second.example.org".into(),
                    username: "tester".into(),
                    ..Default::default()
                },
            );
            replacement.id = original.id;
            ws.config.profiles = vec![replacement.clone()];
            ws.pane_profiles.refresh(&ws.config.profiles);
            ws.open_or_focus_profile(replacement.clone(), window, cx);
            assert!(matches!(
                ws.modal_in(window),
                Some(Modal::Auth { profile, reconnect: None, .. })
                    if profile.connection == replacement.connection
            ));
        });
    }

    #[gpui::test]
    fn queued_restore_discards_a_replaced_ssh_route(app: &mut gpui::TestAppContext) {
        let mut gateway = Profile::ssh(
            "Gateway",
            SshConfig {
                host: "gateway.example.org".into(),
                ..Default::default()
            },
        );
        let remote = Profile::rdp(
            "Remote",
            rustterm::config::RdpConfig {
                host: "desktop.example.org".into(),
                ssh_profile: Some(gateway.id),
                ..Default::default()
            },
        );
        let (mut config, mut state) = startup_layout(std::slice::from_ref(&remote), 0);
        config.profiles.push(gateway.clone());
        state.snapshot.panes[0].revision = profile_revision(&remote, &config.profiles);
        let saved = state.snapshot.panes[0].clone();
        let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            let Connection::Ssh(route) = &mut gateway.connection else {
                unreachable!()
            };
            route.host = "replacement.example.org".into();
            *ws.config
                .profiles
                .iter_mut()
                .find(|p| p.id == gateway.id)
                .unwrap() = gateway.clone();
            assert!(profile_at_position(&saved, &ws.config.profiles).is_none());
            ws.advance_restore(window, cx);
            assert!(
                matches!(&ws.panes[&ws.primary.focused()], Pane::Pending(view) if !view.read(cx).scheduled())
            );
            assert!(
                ws.workspace_for_profiles(&ws.config.profiles, cx)
                    .is_empty()
            );
            ws.pane_event(&PaneEvent::Reconnect(ws.primary.focused()), window, cx);
            assert!(ws.modal_in(window).is_none());
        });
    }

    #[gpui::test]
    fn missing_login_waits_in_its_tab_without_blocking_or_stealing_focus(
        app: &mut gpui::TestAppContext,
    ) {
        let remote = Profile::rdp(
            "Private desktop",
            rustterm::config::RdpConfig {
                host: "desktop.example.org".into(),
                username: "example".into(),
                ..Default::default()
            },
        );
        let (config, state) = startup_layout(
            &[
                remote.clone(),
                Profile::local("Second", LocalConfig::default()),
            ],
            0,
        );
        let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            for _ in 0..3 {
                ws.advance_restore(window, cx);
            }
            assert!(
                ws.modal_in(window).is_none(),
                "startup must never open a password dialog"
            );
            assert_eq!((ws.primary.tabs.len(), ws.primary.active), (2, 0));
            assert!(matches!(
                ws.panes[&ws.primary.tabs[1].focused],
                Pane::Terminal(_)
            ));
            assert!(ws.recovery_status().is_none());
            assert_eq!(
                ws.workspace_for_profiles(&ws.config.profiles, cx)
                    .panes
                    .len(),
                2
            );
        });
        cx.run_until_parked();
        let button = cx.debug_bounds("pending-session-connect").unwrap();
        cx.simulate_click(button.center(), Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("connection-auth-dialog").is_some());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            assert!(ws.modal_in(window).is_none());
            ws.set_active(1, window, cx);
            ws.open_or_focus_profile(remote, window, cx);
            assert_eq!(ws.primary.tabs.len(), 2);
            assert_eq!(ws.primary.active, 0);
            assert!(matches!(ws.modal_in(window), Some(Modal::Auth { .. })));
        });
    }

    #[gpui::test]
    fn startup_reports_changed_and_missing_panes_even_if_none_are_left(
        app: &mut gpui::TestAppContext,
    ) {
        let (mut config, state) = startup_layout(
            &[
                Profile::local("Removed", LocalConfig::default()),
                Profile::local("Changed", LocalConfig::default()),
            ],
            0,
        );
        config.profiles.retain(|p| p.name != "Removed");
        let changed = config
            .profiles
            .iter_mut()
            .find(|p| p.name == "Changed")
            .unwrap();
        changed.connection = Connection::Local(LocalConfig {
            shell: "modified-shell.invalid".into(),
            ..Default::default()
        });
        let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
        Workspace::in_test_window(&owner, cx, |ws, _, _| {
            assert_eq!(
                ws.notices.latest(),
                Some(&rustterm::msg!(
                    i18n_key::WORKSPACE_RESTORE_SKIPPED,
                    missing = 1usize,
                    changed = 1usize
                ))
            );
            assert!(ws.recovery.restoring.is_none());
            assert!(
                ws.panes.is_empty(),
                "do not launch a fallback profile from the changed configuration"
            );
        });
    }

    #[gpui::test]
    fn missing_profiles_do_not_shift_tabs_into_the_wrong_window(app: &mut gpui::TestAppContext) {
        use rustterm::config::SavedWindow;
        let mut config = AppConfig::default();
        config.settings.restore_workspace = true;
        let local = Profile::local("saved", LocalConfig::default());
        let missing = Uuid::new_v4();
        let mut state = rustterm::config::WorkspaceState::default();
        state.snapshot.panes = [local.id, missing, missing, local.id, missing, local.id]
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
            zoomed: false,
            focused,
            layout,
        };
        state.snapshot.windows = vec![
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
                ..Default::default()
            },
        ];
        state.snapshot.validate().unwrap();
        let (_dir, owner, ref mut cx) = workspace_from(app, config.clone(), Some(state.clone()));
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            for _ in 0..=6 {
                ws.advance_restore(window, cx);
            }
            assert_eq!(ws.panes.len(), 3);
            assert_eq!(ws.primary.tabs.len(), 1);
            assert_eq!(ws.primary.tabs[0].title, "tab 0");
            assert_eq!(ws.detached.len(), 1);
            let group = ws.detached.values().next().unwrap();
            assert_eq!(group.active, 0);
            assert_eq!(group.tabs[0].title, "tab 3");
            assert!(!group.tabs[0].layout.is_split());
            assert_eq!(group.tabs[1].title, "tab 4");
            ws.capture_workspace(cx);
            ws.local.snapshot.validate().unwrap();
        });
        let tabs = state
            .snapshot
            .windows
            .into_iter()
            .flat_map(|window| window.tabs)
            .collect();
        state.snapshot.windows = vec![SavedWindow {
            tabs,
            active: 4,
            ..Default::default()
        }];
        let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            for _ in 0..=6 {
                ws.advance_restore(window, cx);
            }
            assert!(ws.detached.is_empty());
            assert_eq!(ws.primary.tabs.len(), 3);
            assert_eq!(ws.primary.tabs[ws.primary.active].title, "tab 4");
        });
    }

    #[gpui::test]
    fn a_pane_retry_reviews_a_replaced_destination_and_never_uses_a_deleted_one(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = workspace(app);
        let pane = owner.update_in(cx, |ws, window, cx| {
            let profile = Profile::ssh(
                "offline",
                SshConfig {
                    host: "old.example.org".into(),
                    username: "user".into(),
                    ..Default::default()
                },
            );
            ws.config.profiles.push(profile.clone());
            let slot = ws.reserve_pane(None, None);
            ws.add_session(
                profile.clone(),
                Err(anyhow::anyhow!("offline")),
                slot,
                window,
                cx,
            );
            let pane = ws.primary.focused();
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
            ws.config.remove_profile(profile.id).unwrap();
            pane
        });
        let (_, detail) = cx.cx.pending_prompt().unwrap();
        assert!(detail.contains("old.example.org") && detail.contains("new.example.org"));
        cx.cx
            .simulate_prompt_answer(tr(i18n_key::WORKSPACE_OPEN_UPDATED_PROFILE));
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert!(ws.modal_in(window).is_none());
            assert!(ws.notices.latest().is_some());
            assert!(ws.pause_if_target_changed(pane, cx));
            let Some(StoppedRetry::Notice(reason)) = ws.recovery.stopped.get(&pane) else {
                panic!("expected a paused retry");
            };
            assert_eq!(reason.render(), tr(i18n_key::WORKSPACE_TARGET_REMOVED));
            ws.pane_event(&PaneEvent::Reconnect(pane), window, cx);
            assert!(ws.modal_in(window).is_none());
        });
        assert!(!cx.cx.has_pending_prompt());
    }

    #[gpui::test]
    fn unchanged_layout_retries_after_a_failed_write(app: &mut gpui::TestAppContext) {
        let (dir, owner, ref mut cx) = workspace(app);
        // Keep only window state. A launching shell can publish a new working directory.
        owner.update_in(cx, |ws, window, cx| {
            ws.remove_hosted_panes(&[ws.primary.focused()], window, cx);
        });
        cx.run_until_parked();
        let blocked = dir.path().join("blocked");
        std::fs::write(&blocked, []).unwrap();
        let (paths, expected) = owner.update_in(cx, |ws, window, cx| {
            let paths = ws.paths.clone();
            ws.paths.state = blocked;
            ws.toggle_sidebar(window, cx);
            ws.persist_workspace(cx);
            assert!(ws.flush_pending_workspace(cx));
            (paths, ws.local.snapshot.clone())
        });
        cx.run_until_parked();
        owner.update_in(cx, |ws, _, cx| {
            ws.paths = paths.clone();
            assert_eq!(ws.workspace_for_profiles(&ws.config.profiles, cx), expected);
            ws.persist_workspace(cx);
            ws.flush_pending_workspace(cx);
        });
        cx.run_until_parked();
        assert_eq!(paths.load_workspace().0.snapshot, expected);
    }

    #[gpui::test]
    fn returning_from_a_failed_quit_preserves_the_live_session(app: &mut gpui::TestAppContext) {
        check_failed_quit(app, |ws, blocked, cx| {
            ws.paths.config = blocked;
            ws.save(cx);
        });
    }

    #[gpui::test]
    fn a_layout_failure_alone_requires_quit_confirmation(app: &mut gpui::TestAppContext) {
        check_failed_quit(app, |ws, blocked, cx| {
            ws.paths.state = blocked;
            ws.mark_workspace_dirty(cx);
        });
    }

    fn check_failed_quit(
        app: &mut gpui::TestAppContext,
        fail: impl FnOnce(&mut Workspace, PathBuf, &mut Context<Workspace>),
    ) {
        let (dir, owner, ref mut cx) = workspace(app);
        let blocked = dir.path().join("blocked");
        std::fs::write(&blocked, []).unwrap();
        let id = owner.update_in(cx, |ws, _, cx| {
            fail(ws, blocked, cx);
            ws.primary.focused()
        });
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert!(ws.panes[&id].is_running(cx));
            ws.request_exit(window, cx);
        });
        cx.cx.simulate_prompt_answer(tr(i18n_key::WORKSPACE_QUIT));
        cx.run_until_parked();
        cx.background_executor.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        let (title, _) = cx.cx.pending_prompt().expect("review unsaved changes");
        assert_eq!(
            title,
            tr(i18n_key::WORKSPACE_SOME_SAVE_OPERATIONS_ARE_STILL_UNCONFIRMED)
        );
        cx.cx
            .simulate_prompt_answer(tr(i18n_key::WORKSPACE_GO_BACK));
        cx.run_until_parked();
        owner.read_with(cx, |ws, cx| {
            assert!(
                ws.panes[&id].is_running(cx),
                "return disconnected the session"
            );
        });
    }

    #[gpui::test]
    fn an_in_flight_layout_write_coalesces_to_the_latest_window_state(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = workspace(app);
        cx.simulate_resize(gpui::size(px(1400.), px(760.)));
        cx.run_until_parked();
        let paths = owner.update_in(cx, |ws, window, cx| {
            ws.persist_workspace(cx);
            assert!(ws.flush_pending_workspace(cx));
            assert!(ws.layout_writer.saving());
            ws.toggle_sidebar(window, cx);
            assert!(!ws.flush_pending_workspace(cx), "at most one writer");
            ws.paths.clone()
        });
        cx.run_until_parked();
        let saved = paths.load_workspace().0.snapshot;
        assert_eq!(saved.windows.len(), 1);
        assert!(
            !saved.windows[0].panels.unwrap().sidebar_visible,
            "stale layout won the write race"
        );
        assert!(!paths.config.join("config.toml").exists());
    }

    #[gpui::test]
    fn resizing_and_toggling_the_sidebar_only_updates_local_state(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = workspace(app);
        cx.simulate_resize(gpui::size(px(1400.), px(760.)));
        cx.run_until_parked();
        let paths = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            assert!(ws.session_layout(window, false, cx).dock_width().is_some());
            ws.toggle_sidebar(window, cx);
            assert!(ws.session_layout(window, false, cx).dock_width().is_none());
            ws.persist_workspace(cx);
            ws.flush_pending_workspace(cx);
            ws.paths.clone()
        });
        cx.run_until_parked();
        assert!(
            !paths.config.join("config.toml").exists(),
            "toggling the sidebar wrote global preferences"
        );
        let saved = paths.load_workspace().0;
        assert_eq!(saved.snapshot.panes.len(), 1);
        let mut config = owner.read_with(cx, |ws, _| ws.config.clone());
        config.settings.restore_workspace = true;
        let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(saved));
        cx.simulate_resize(gpui::size(px(1400.), px(760.)));
        cx.run_until_parked();
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            assert!(ws.session_layout(window, false, cx).dock_width().is_none());
        });
    }

    #[gpui::test]
    fn restart_keeps_the_same_ssh_group_collapsed_only_in_its_own_window(
        app: &mut gpui::TestAppContext,
    ) {
        let profile = Profile::ssh(
            "Build",
            rustterm::config::SshConfig {
                host: "build.example.org".into(),
                ..Default::default()
            },
        );
        let profiles = vec![profile.clone(); 4];
        let (mut config, mut state) = startup_layout(&profiles, 1);
        config.profiles.dedup_by_key(|entry| entry.id);
        let tabs = state.snapshot.windows[0].tabs.split_off(2);
        state.snapshot.windows.push(rustterm::config::SavedWindow {
            tabs,
            active: 1,
            ..Default::default()
        });
        let (_dir, owner, ref mut cx) = workspace_from(app, config.clone(), Some(state));
        let handle = owner.read_with(cx, |ws, _| {
            ws.detached.values().next().unwrap().state.handle
        });
        let mut other = gpui::VisualTestContext::from_window(handle, cx);
        let saved = Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
            ws.toggle_tab_group(profile.id, window, cx);
            // An autosave may run between Ctrl+Tab and releasing Ctrl.
            ws.preview_tab_switch(false, window, cx);
            let host = ws.host(window);
            assert_eq!(host.history.preview(), Some(host.tabs[0].id));
            ws.capture_workspace(cx);
            ws.paths.save_workspace(&ws.local).unwrap();
            ws.paths.load_workspace().0
        });
        let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(saved));
        owner.read_with(cx, |ws, _| {
            let other = ws.detached.values().next().unwrap();
            assert_eq!((ws.primary.active, other.active), (1, 1));
            assert!(ws.primary.collapsed_tab_groups.is_empty());
            assert!(other.collapsed_tab_groups.contains(&profile.id));
        });
    }

    #[gpui::test]
    fn restart_preserves_window_groups_split_focus_and_selection(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = workspace(app);
        let (profile, first) = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            ws.config.settings.restore_workspace = true;
            let profile = ws.config.profiles.last().unwrap().clone();
            let first = ws.primary.focused();
            ws.open_profile_at(
                profile.clone(),
                None,
                Some((first, Axis::Horizontal)),
                window,
                cx,
            );
            let second = ws.primary.focused();
            assert_ne!(first, second);
            let PaneNode::Split { ratio, .. } = &mut ws.primary.tabs[0].layout else {
                panic!("expected a split")
            };
            *ratio = 0.38;
            ws.primary.tabs[0].title = "pair".into();
            ws.primary.tabs[0].pinned = true;
            ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
            (profile, first)
        });
        cx.run_until_parked();
        let saved = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            let other = ws.tab_host_for_pane(first).unwrap();
            ws.open_profile(profile.clone(), None, window, cx);
            ws.primary.tabs[0].title = "single".into();
            ws.move_dragged_tab(ws.primary.tabs[0].id, Some(other), None, window, cx);
            ws.open_profile(profile.clone(), None, window, cx);
            ws.open_profile(profile, None, window, cx);
            ws.set_active(0, window, cx);
            assert_eq!(ws.detached[&other].active, 1);
            ws.capture_workspace(cx);
            assert_eq!(ws.local.snapshot.panes.len(), 5);
            ws.paths.save_config(&ws.config).unwrap();
            ws.paths.save_workspace(&ws.local).unwrap();
            (ws.paths.load_config().unwrap(), ws.paths.load_workspace().0)
        });
        let (_dir, owner, ref mut cx) = workspace_from(app, saved.0, Some(saved.1));
        cx.run_until_parked();
        for _ in 0..10 {
            cx.background_executor
                .advance_clock(Duration::from_millis(50));
            cx.run_until_parked();
        }
        Workspace::in_test_window(&owner, cx, |ws, _, _| {
            assert!(ws.recovery.restoring.is_none());
            assert!(
                ws.panes
                    .values()
                    .all(|pane| matches!(pane, Pane::Terminal(_)))
            );
            assert_eq!(
                (ws.primary.tabs.len(), ws.primary.active, ws.detached.len()),
                (2, 0, 1)
            );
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
                assert!(ws.pane_window(id) == Some(other.state.handle));
            }
        });
    }

    #[gpui::test]
    fn opening_a_new_tab_during_restore_keeps_pending_tabs_and_the_new_selection(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = workspace(app);
        let profile = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            ws.config.settings.restore_workspace = true;
            let profile = ws.config.profiles.last().unwrap().clone();
            ws.split(Axis::Horizontal, window, cx);
            assert!(ws.primary.tabs[0].layout.is_split());
            ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
            profile
        });
        cx.run_until_parked();
        let saved = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            let other = ws
                .detached
                .values()
                .next()
                .unwrap()
                .state
                .handle
                .window_id();
            ws.open_profile(profile, None, window, cx);
            ws.move_dragged_tab(ws.primary.tabs[0].id, Some(other), None, window, cx);
            ws.capture_workspace(cx);
            (ws.config.clone(), ws.local.clone())
        });
        let (_dir, owner, ref mut cx) = workspace_from(app, saved.0, Some(saved.1));
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            assert!(ws.primary.tabs.is_empty());
            assert_eq!(ws.detached.len(), 1);
            assert_eq!(ws.detached.values().next().unwrap().tabs.len(), 2);
            ws.advance_restore(window, cx);
            let manual = Profile::local("manual", LocalConfig::default());
            ws.open_profile(manual.clone(), None, window, cx);
            for _ in 0..4 {
                ws.advance_restore(window, cx);
            }
            assert_eq!(ws.panes.len(), 4);
            assert_eq!(ws.detached.len(), 1);
            let other = ws.detached.values().next().unwrap();
            assert_eq!(other.tabs.len(), 2);
            assert!(other.tabs[0].layout.is_split());
            assert_eq!(ws.primary.tabs.len(), 1);
            assert_eq!(
                ws.pane_profiles.get(&ws.primary.focused()).unwrap().id,
                manual.id
            );
        });
        cx.run_until_parked();
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            assert!(
                ws.panes
                    .values()
                    .all(|pane| matches!(pane, Pane::Terminal(_)))
            );
            assert_eq!(ws.primary.tabs[0].title, "manual");
            assert!(
                ws.panes[&ws.primary.focused()]
                    .focus_handle(cx)
                    .contains_focused(window, cx)
            );
        });
    }

    #[gpui::test]
    fn restarting_with_only_a_detached_tab_restores_its_size(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = workspace(app);
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            ws.config.settings.restore_workspace = true;
            ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
        });
        cx.run_until_parked();
        let handle = owner.read_with(cx, |ws, _| {
            ws.detached.values().next().unwrap().state.handle
        });
        let expected = gpui::size(px(925.), px(653.));
        let other = gpui::VisualTestContext::from_window(handle, cx);
        other.simulate_resize(expected);
        other.run_until_parked();
        let saved = Workspace::in_test_window(&owner, cx, |ws, _, cx| {
            ws.capture_workspace(cx);
            (ws.config.clone(), ws.local.clone())
        });
        let (_dir, owner, ref mut cx) = workspace_from(app, saved.0, Some(saved.1));
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            assert!(ws.primary.tabs.is_empty());
            assert_eq!(ws.detached.len(), 1);
            ws.advance_restore(window, cx);
        });
        cx.run_until_parked();
        Workspace::in_test_window(&owner, cx, |ws, _, cx| {
            assert!(ws.primary.tabs.is_empty());
            let host = ws.detached.values().next().unwrap();
            assert_eq!(host.tabs.len(), 1);
            host.state
                .handle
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
        let (_directory, workspace, ref mut cx) = workspace(app);
        Workspace::in_test_window(&workspace, cx, |ws, window, cx| {
            let detached = ws.primary.tabs[0].id;
            let profile = ws.config.profiles[0].clone();
            ws.open_profile(profile, None, window, cx);
            ws.move_dragged_tab(detached, None, None, window, cx);
        });
        cx.run_until_parked();
        Workspace::in_test_window(&workspace, cx, |ws, window, cx| {
            assert_eq!((ws.primary.tabs.len(), ws.detached.len()), (1, 1));
            ws.capture_workspace(cx);
            assert_eq!(ws.local.snapshot.windows.len(), 2);
            assert!(
                ws.local
                    .snapshot
                    .windows
                    .iter()
                    .all(|window| window.tabs.len() == 1)
            );
            assert_eq!(ws.local.snapshot.panes.len(), 2);
            ws.config.app_lock.password_hash =
                Some(rustterm::app_lock::create("fixture password").unwrap());
            ws.lock_workspace(window, cx);
            let host = ws.detached.values().next().unwrap();
            assert!(!host.state.content_visible());
            assert!(host.state.prompts.acquire().is_none());
        });
    }

    #[test]
    fn due_retries_do_not_display_a_zero_second_countdown() {
        let mut recovery = Recovery::default();
        let now = Instant::now();
        recovery.retry_ready(1, false, false, true, now);
        let phase = recovery.progress(1, now + Duration::from_secs(2)).unwrap();
        assert_eq!(phase, RetryProgress::Queued);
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
        retry.phase = RetryPhase::Connecting;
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
            retry.phase = RetryPhase::Connecting;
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
        recovery.retries.get_mut(&2).unwrap().phase = RetryPhase::Connecting;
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
