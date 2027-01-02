//! Connection launch and per-service credentials. Database SSH forwarding uses a
//! snapshot of the selected SSH profile; it never reuses a terminal's PTY.
use super::panes::PaneSlot;
use super::persistence::profile_reference;
use super::targets::TargetChange;
use super::{CredentialState, Modal, NoticeSource, Reconnect, TunnelAuth, Workspace};
use crate::app::connection_progress::{Attempt, Route};
use crate::app::database_view::DatabaseLaunch;
use crate::app::elasticsearch_view::ElasticsearchLaunch;
use crate::app::layout::Axis;
use crate::app::pve_view::PveLaunch;
use crate::app::rdp_view::RdpLaunch;
use crate::app::redis_view::RedisLaunch;
use crate::app::text_input::TextInput;
use gpui::prelude::*;
use gpui::{App, Context, Entity, PromptLevel, Window};
use rustterm::config::CredentialStore;
use rustterm::config::{
    AuthMethod, Connection, CredentialRef, ProcessCredentialStore, Profile, Secret, SshConfig, Uuid,
};
use rustterm::i18n::messages as i18n_key;
use rustterm::i18n::{Message, tr};
use rustterm::session::{Session, SshOptions};
use std::collections::HashMap;
use std::time::Duration;

mod remember;

#[derive(Clone, Copy)]
enum LaunchMode {
    Interactive(Option<Reconnect>),
    AutomaticRetry,
}

pub(super) struct Login {
    pub(super) secret: Secret,
    pub(super) secondary: Option<Secret>,
    pub(super) tunnel: Option<(Profile, Secret)>,
}

impl Login {
    pub(super) fn ready_for(&self, profile: &Profile) -> bool {
        let ready =
            |target, secret: &Secret| !needs_password(target) || !secret.expose().is_empty();
        ready(profile, &self.secret)
            && self
                .tunnel
                .as_ref()
                .is_none_or(|(route, value)| ready(route, value))
    }

    pub(super) fn empty() -> Self {
        Self {
            secret: Secret::new(String::new()),
            secondary: None,
            tunnel: None,
        }
    }
}

use rustterm::config::credentials::CredentialError;

impl super::window_ui::DialogState {
    pub(super) fn credential_state(&self, field: &Entity<TextInput>) -> CredentialState {
        match &self.modal {
            Some(Modal::Auth { credentials, .. }) => credentials
                .get(&field.entity_id())
                .copied()
                .unwrap_or_default(),
            _ => CredentialState::Manual,
        }
    }

    pub(super) fn auth_credentials_loading(&self) -> bool {
        matches!(&self.modal, Some(Modal::Auth { credentials, .. })
            if credentials.values().any(|state| *state == CredentialState::Loading))
    }

    fn use_stored_secret(
        &mut self,
        field: &Entity<TextInput>,
        value: Secret,
        cx: &mut Context<Workspace>,
    ) {
        if !value.expose().is_empty()
            && let Some(Modal::Auth { credentials, .. }) = &mut self.modal
        {
            field.update(cx, |input, cx| input.set_value(value.expose(), cx));
            if !field.read(cx).value().is_empty() {
                credentials.insert(field.entity_id(), CredentialState::Saved);
            }
        }
    }

    // Keep keyboard navigation and validation in the order of the visible fields.
    pub(super) fn auth_inputs(&self) -> impl Iterator<Item = (&Entity<TextInput>, bool)> {
        let mut fields = [None; 3];
        if let Some(Modal::Auth {
            profile,
            secret,
            secondary_secret,
            tunnel,
            auto_connect: false,
            ..
        }) = &self.modal
        {
            let editable = |profile: &Profile, input: &Entity<TextInput>| {
                super::auth_fields::credential(&profile.connection).is_some()
                    && self.credential_state(input) == CredentialState::Manual
            };
            if editable(profile, secret) {
                fields[0] = Some((secret, needs_password(profile)));
            }
            if let Some(input) = secondary_secret {
                fields[1] = Some((input, profile.connection.rdp_gateway_account().is_some()));
            }
            if let Some(tunnel) = tunnel
                && editable(&tunnel.profile, &tunnel.secret)
            {
                fields[2] = Some((&tunnel.secret, needs_password(&tunnel.profile)));
            }
        }
        fields.into_iter().flatten()
    }

    pub(super) fn next_auth_input(
        &self,
        current: &Entity<TextInput>,
        cx: &App,
    ) -> Option<&Entity<TextInput>> {
        let mut fields = self.auth_inputs();
        let (_, required) = fields.find(|(field, _)| *field == current)?;
        let input = current.read(cx);
        if input.edit_rejected() || (required && input.value().is_empty()) {
            return None;
        }
        fields.find_map(|(field, _)| field.read(cx).value().is_empty().then_some(field))
    }

    fn missing_auth_input(&self, cx: &App) -> Option<&Entity<TextInput>> {
        self.auth_inputs().find_map(|(field, required)| {
            (required && field.read(cx).value().is_empty()).then_some(field)
        })
    }
}
impl Workspace {
    pub(super) fn can_add_panes(
        &mut self,
        count: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.panes.len() + count <= rustterm::config::WorkspaceSnapshot::MAX_PANES {
            return true;
        }
        self.notices.report_in(
            window,
            NoticeSource::Workspace,
            i18n_key::WORKSPACE_THE_LIMIT_OF_64_RUNNING_PANES_HAS_BEEN_REACHED.into(),
        );
        cx.notify();
        false
    }

    pub(super) fn remember_server_certificate(
        &mut self,
        index: usize,
        fingerprint: &str,
        cx: &mut Context<Self>,
    ) {
        // Recheck the destination against the committed profile before applying trust.
        if self.modal_saving {
            let original = self.pane_profiles.get(&index).cloned();
            let fingerprint = fingerprint.to_owned();
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(50))
                        .await;
                    let waiting = this
                        .update(cx, |this, cx| {
                            let same_instance = this
                                .pane_profiles
                                .get(&index)
                                .zip(original.as_ref())
                                .is_some_and(|(current, original)| {
                                    current.id == original.id
                                        && current.connection == original.connection
                                });
                            if this.closing || !same_instance {
                                return false;
                            }
                            if this.modal_saving {
                                return true;
                            }
                            // Preserve an uncertain disk commit and its visible error.
                            if this.config_writer.failed() {
                                return false;
                            }
                            this.remember_server_certificate(index, &fingerprint, cx);
                            false
                        })
                        .unwrap_or(false);
                    if !waiting {
                        break;
                    }
                }
            })
            .detach();
            return;
        }
        let original = self.pane_profiles.get(&index);
        let accepted = self
            .pane_profiles
            .route_matches(index, &self.config.profiles)
            && original.is_some_and(|original| {
                self.config
                    .profiles
                    .iter_mut()
                    .any(|current| trust_server_certificate(original, current, fingerprint))
            });
        if accepted {
            // The normal save path reports persistence errors; the view must not
            // claim durable trust until that asynchronous write has succeeded.
            self.save(cx);
        } else {
            let message = if original.is_some_and(|p| matches!(p.connection, Connection::Pve(_))) {
                i18n_key::PVE_CERTIFICATE_PROFILE_CHANGED
            } else {
                i18n_key::RDP_THE_RDP_CONNECTION_CHANGED_WHILE_CONFIRMING_ITS_CERTIFICATE_TRUST_WAS
            };
            self.notices
                .report(NoticeSource::Session(index), message.into());
        }
        cx.notify();
    }

    pub(super) fn open_profile(
        &mut self,
        profile: Profile,
        reconnect: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_profile_at(
            profile,
            reconnect.map(Reconnect::Configured),
            None,
            window,
            cx,
        );
    }

    pub(super) fn reconnect_with_credentials(
        &mut self,
        profile: Profile,
        id: usize,
        login: Login,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Connection::Ssh(config) = &profile.connection
            && let Some(crate::app::pane::Pane::Terminal(view)) = self.panes.get(&id)
            && view.read(cx).production_protected() != config.production_protection
        {
            self.recovery
                .pause_reconnect(id, i18n_key::CONNECTIONS_PRODUCTION_PENDING.into());
            cx.notify();
            return;
        }
        let slot = self.reserve_pane(Some(id), None);
        self.launch_connection(profile, slot, login, LaunchMode::AutomaticRetry, window, cx);
    }

    pub(super) fn launch_restored(
        &mut self,
        profile: Profile,
        id: usize,
        login: Login,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let slot = self.reserve_pane(Some(id), None);
        self.launch_connection(
            profile,
            slot,
            login,
            LaunchMode::Interactive(None),
            window,
            cx,
        );
    }

    fn launch_connection(
        &mut self,
        profile: Profile,
        slot: PaneSlot,
        login: Login,
        mode: LaunchMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Reject a late response before creating a challenge channel, PTY or transport.
        if let Some(target) = slot.target()
            && !self.panes.contains_key(&target)
        {
            if target != slot.id {
                self.notices.report_in(
                    window,
                    NoticeSource::Workspace,
                    i18n_key::WORKSPACE_THE_TARGET_PANE_WAS_CLOSED_CHOOSE_A_DESTINATION_AND_CONNECT
                        .into(),
                );
                cx.notify();
            }
            return;
        }
        let Login {
            secret: value,
            secondary,
            tunnel,
        } = login;
        self.end_authentication(slot.id, window, cx);
        let binding = (matches!(mode, LaunchMode::Interactive(_))
            && (tunnel.is_some()
                || matches!(profile.connection, Connection::Ssh(_) | Connection::Pve(_))))
        .then(|| {
            super::authentication::Authentication::new(
                Some(slot.id),
                self.primary.state.prompts.clone(),
                cx,
            )
        });
        let authentication = binding.as_ref().map(|auth| auth.prompt.read(cx).sender());
        let route = Route::to(&profile, tunnel.as_ref().map(|(profile, _)| profile));
        let ssh = if let Some((route, secret)) = tunnel {
            let Connection::Ssh(config) = &route.connection else {
                self.notices.report_in(
                    window,
                    NoticeSource::Profile(profile.id),
                    i18n_key::CONNECTIONS_INVALID_SSH_ROUTE.into(),
                );
                cx.notify();
                return;
            };
            let mut options =
                SshOptions::from_config(config, &secret, self.path.join("known_hosts.toml"));
            options.authentication = authentication.clone();
            Some(options)
        } else {
            None
        };
        let id = slot.id;
        let (progress, attempt) = (!matches!(profile.connection, Connection::Local(_)))
            .then(|| Attempt::start(route, cx))
            .unzip();
        let progress = progress.unwrap_or_default();
        progress.enter(|| match &profile.connection {
            Connection::Ssh(config) => {
                let options = self.ssh_options(config, &value, profile.id, mode, authentication);
                let session =
                    Session::spawn_ssh(options, 80, 24, self.config.settings.history_lines);
                self.add_session(profile, session, slot, window, cx);
            }
            Connection::Elasticsearch(config) => {
                let launch = ElasticsearchLaunch {
                    config: config.clone(),
                    secret: value,
                    ssh,
                };
                self.add_elasticsearch(profile, launch, slot, window, cx);
            }
            Connection::Pve(config) => {
                let launch = PveLaunch {
                    authentication,
                    config: config.clone(),
                    secret: value,
                    ssh,
                };
                self.add_pve(profile, launch, slot, window, cx);
            }
            Connection::Redis(config) => {
                let launch = RedisLaunch {
                    config: config.clone(),
                    secret: (!value.expose().is_empty()).then_some(value),
                    sentinel_secret: secondary.filter(|secret| !secret.expose().is_empty()),
                    ssh,
                };
                self.add_redis(profile, launch, slot, window, cx);
            }
            Connection::Rdp(config) => {
                let launch = RdpLaunch {
                    reconnect: match mode {
                        LaunchMode::AutomaticRetry => {
                            self.panes.get(&slot.id).and_then(|pane| match pane {
                                crate::app::pane::Pane::Rdp(view) => {
                                    view.read(cx).reconnect_ticket(config)
                                }
                                _ => None,
                            })
                        }
                        LaunchMode::Interactive(_) => None,
                    },
                    view: self.config.rdp_views.get(&profile.id).copied(),
                    ssh,
                    config: (**config).clone(),
                    secret: rustterm::rdp::RdpSecrets {
                        desktop: value,
                        gateway: secondary,
                    },
                };
                self.add_rdp(profile, launch, slot, window, cx);
            }
            Connection::Mysql(_)
            | Connection::Postgres(_)
            | Connection::ClickHouse(_)
            | Connection::Sqlite(_) => {
                let launch = DatabaseLaunch {
                    config: profile.connection.database().unwrap(),
                    secret: value,
                    ssh,
                };
                self.add_database(profile, launch, slot, window, cx);
            }
            Connection::Telnet(config) => {
                let session = Session::spawn_telnet_profile(
                    config.clone(),
                    ssh,
                    80,
                    24,
                    self.config.settings.history_lines,
                );
                self.add_session(profile, session, slot, window, cx);
            }
            Connection::Local(local) => {
                let session = self.local_session(local);
                self.add_session(profile, session, slot, window, cx);
            }
        });
        if let Some(entry) = self.panes.mounted_mut(id) {
            entry.authentication = binding;
            entry.ui.login_saves.clear();
            entry.ui.attempt = attempt;
        }
    }

    pub(super) fn open_profile_at(
        &mut self,
        profile: Profile,
        reconnect: Option<Reconnect>,
        split: Option<(usize, Axis)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.closing
            || self.primary.state.is_locked()
            || self.ui_for(window).dialog.modal.is_some()
        {
            return;
        }
        if let Connection::Rdp(config) = &profile.connection
            && let Err(error) = rustterm::rdp::check_support(config)
        {
            self.notices.report_in(
                window,
                NoticeSource::Profile(profile.id),
                Message::from_error(error),
            );
            cx.notify();
            return;
        }
        let restart = match &profile.connection {
            Connection::Ssh(config) => self.ports.registry.get(profile.id).filter(|controller| {
                controller.protection().is_production() != config.production_protection
                    && (controller.settings().automatic.enabled
                        || controller.settings().rules.iter().any(|rule| rule.enabled))
            }),
            _ => None,
        };
        if let Some(controller) = restart {
            let Some(permit) = self.host_state(window).prompts.acquire() else {
                return;
            };
            let detail = rustterm::trf!(
                i18n_key::CONNECTIONS_PRODUCTION_TUNNEL_RESTART,
                name = profile.name.clone()
            );
            let answer = window.prompt(
                PromptLevel::Warning,
                tr(i18n_key::CONNECTIONS_SSH_PRODUCTION_PROTECTION),
                Some(&detail),
                &[tr(i18n_key::COMMON_CANCEL), tr(i18n_key::COMMON_CONNECT)],
                cx,
            );
            cx.spawn_in(window, async move |this, cx| {
                let accepted = answer.await == Ok(1);
                let _ = Self::update_host(&this, cx.window_handle(), cx, |this, window, cx| {
                    let valid = permit.is_valid();
                    drop(permit);
                    if accepted
                        && valid
                        && this
                            .ports
                            .registry
                            .get(profile.id)
                            .is_some_and(|current| current.same_instance(&controller))
                    {
                        this.open_profile_confirmed(profile, reconnect, split, window, cx);
                    }
                });
            })
            .detach();
            return;
        }
        self.open_profile_confirmed(profile, reconnect, split, window, cx);
    }

    fn open_profile_confirmed(
        &mut self,
        profile: Profile,
        retry: Option<Reconnect>,
        split: Option<(usize, Axis)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.closing
            || self.primary.state.is_locked()
            || self.ui_for(window).dialog.modal.is_some()
        {
            return;
        }
        if retry.is_some_and(|retry| !self.reconnect_is_current(retry, &profile, cx)) {
            self.notices.report_in(
                window,
                NoticeSource::Profile(profile.id),
                i18n_key::TERMINAL_RETRY_SESSION_CHANGED.into(),
            );
            cx.notify();
            return;
        }
        let reconnect = retry.map(Reconnect::pane);
        if let Some(id) = reconnect
            && matches!(self.panes.get(&id), Some(crate::app::pane::Pane::Pending(view)) if view.read(cx).scheduled())
        {
            return;
        }
        if reconnect.is_none() && !self.can_add_panes(1, window, cx) {
            return;
        }
        if no_login_form(&profile.connection) {
            let slot = self.reserve_pane(reconnect, split);
            self.launch_connection(
                profile,
                slot,
                Login::empty(),
                LaunchMode::Interactive(retry),
                window,
                cx,
            );
            return;
        }
        let rejected = reconnect
            .filter(|id| {
                self.panes
                    .mounted(*id)
                    .and_then(|entry| entry.ui.attempt.as_ref())
                    .is_some_and(|attempt| attempt.ssh_password_rejected())
            })
            .and_then(|id| self.pane_profiles.ssh_login(id));
        let rejected_password = |target: &Profile| {
            rejected.is_some_and(|(id, previous)| {
                matches!(&target.connection, Connection::Ssh(ssh)
                    if id == target.id
                        && matches!(ssh.auth, AuthMethod::Password { credential: Some(_) })
                        && ssh.auth == previous.auth
                        && ssh.same_auth_identity(previous))
            })
        };
        let mut reenter_tunnel = false;
        let tunnel = match profile.connection.ssh_profile() {
            Some(id) => {
                let Some(ssh) = self
                    .config
                    .profiles
                    .iter()
                    .find(|profile| {
                        profile.id == id && matches!(profile.connection, Connection::Ssh(_))
                    })
                    .cloned()
                else {
                    self.notices.report_in(
                        window,
                        NoticeSource::Profile(profile.id),
                        i18n_key::CONNECTIONS_SSH_ROUTE_UNAVAILABLE.into(),
                    );
                    cx.notify();
                    return;
                };
                reenter_tunnel = rejected_password(&ssh);
                Some(Box::new(TunnelAuth {
                    profile: ssh,
                    secret: cx.new(|cx| {
                        secret_field(
                            reenter_tunnel.then_some(i18n_key::CONNECTIONS_SSH_PASSWORD_REJECTED),
                            cx,
                        )
                    }),
                    remember: false,
                }))
            }
            None => None,
        };
        let rejection = matches!(
            (&profile.connection, reconnect.and_then(|id| self.panes.get(&id))),
            (Connection::Rdp(target), Some(crate::app::pane::Pane::Rdp(view)))
                if view.read(cx).prompts_for_password(target)
        )
        .then_some(i18n_key::RDP_CREDENTIALS_REJECTED)
        .or_else(|| {
            rejected_password(&profile).then_some(i18n_key::CONNECTIONS_SSH_PASSWORD_REJECTED)
        });
        let field = cx.new(|cx| secret_field(rejection, cx));
        let mut references = vec![(
            profile_reference(&profile).filter(|_| rejection.is_none()),
            field.clone(),
        )];
        if let Some(tunnel) = &tunnel
            && !reenter_tunnel
        {
            references.push((profile_reference(&tunnel.profile), tunnel.secret.clone()));
        }
        self.remember_popup_focus(window, cx);
        let secondary_secret = (matches!(&profile.connection, Connection::Redis(config) if config.topology == rustterm::config::RedisTopology::Sentinel)
            || profile.connection.rdp_gateway_account().is_some_and(|a|a.credential.is_none()))
            .then(|| cx.new(|cx| TextInput::new("", true, cx)));
        let auto_connect = rejection.is_none()
            && !reenter_tunnel
            && can_connect_with_saved_credentials(
                &profile,
                tunnel.as_ref().map(|tunnel| &tunnel.profile),
            );
        // A second window may edit the saved destination while this form is open.
        // The launch profile can legitimately override the selected database.
        let saved_target = self
            .config
            .profiles
            .iter()
            .find(|saved| saved.id == profile.id)
            .map(|saved| Box::new(saved.connection.clone()));
        self.ui_for_mut(window).dialog.modal = Some(Modal::Auth {
            profile: Box::new(profile),
            saved_target,
            reconnect: retry,
            split,
            secret: field,
            secondary_secret,
            credentials: Default::default(),
            auto_connect,
            remember: false,
            tunnel,
        });
        for (reference, field) in references {
            if let Some(reference) = reference {
                self.load_credential(
                    field,
                    async move { ProcessCredentialStore::new().get(reference) },
                    window,
                    cx,
                );
            }
        }
        self.try_saved_authentication(window, cx);
        self.restore_focus(window, cx);
        cx.notify();
    }

    fn load_credential(
        &mut self,
        field: Entity<TextInput>,
        read: impl Future<Output = Result<Secret, CredentialError>> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let busy = self.pending_credentials >= 4;
        let Some(Modal::Auth {
            auto_connect,
            credentials,
            ..
        }) = &mut self.ui_for_mut(window).dialog.modal
        else {
            return;
        };
        if busy {
            *auto_connect = false;
            field.update(cx, |input, cx| {
                input.set_validation_error(
                    i18n_key::REDIS_THE_CREDENTIAL_SERVICE_IS_BUSY_ENTER_THE_CREDENTIALS_MANUALLY_OR
                        .into(),
                    cx,
                );
            });
            return;
        }
        let field_id = field.entity_id();
        credentials.insert(field_id, CredentialState::Loading);
        self.pending_credentials += 1;
        let task = cx.background_executor().spawn(read);
        let host = window.window_handle();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            // The read belongs to the workspace, even if the requesting window was closed.
            let _ = this.update(cx, |this, cx| {
                this.pending_credentials = this.pending_credentials.saturating_sub(1);
                this.cleanup_credentials(cx);
                if this.pending_credentials == 0 {
                    cx.notify();
                }
            });
            let _ = host.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    if this.ui_for(window).dialog.credential_state(&field)
                        != CredentialState::Loading
                    {
                        return;
                    }
                    if let Some(Modal::Auth { credentials, .. }) =
                        &mut this.ui_for_mut(window).dialog.modal
                    {
                        credentials.remove(&field_id);
                    }
                    if field.read(cx).value().is_empty() && !field.read(cx).is_composing() {
                        let was_focused = field.read(cx).focus_handle().is_focused(window);
                        match result {
                            Ok(value) => this
                                .ui_for_mut(window)
                                .dialog
                                .use_stored_secret(&field, value, cx),
                            Err(error) => field.update(cx, |input, cx| {
                                input.set_validation_error(Message::from_error(error), cx)
                            }),
                        }
                        // A missing or unreadable entry needs manual input. An entry that
                        // loaded successfully no longer needs an input field or focus.
                        let needs_input = if let Some(Modal::Auth { auto_connect, .. }) =
                            &mut this.ui_for_mut(window).dialog.modal
                        {
                            field.read(cx).value().is_empty() && std::mem::take(auto_connect)
                        } else {
                            false
                        };
                        if needs_input
                            || was_focused
                            || this.ui_for(window).dialog.focus.is_focused(window)
                        {
                            this.restore_focus(window, cx);
                        }
                        this.try_saved_authentication(window, cx);
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub(super) fn edit_saved_secret(
        &mut self,
        field: &Entity<TextInput>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.primary.state.is_locked()
            || self.ui_for(window).dialog.credential_state(field) != CredentialState::Saved
        {
            return;
        }
        if let Some(Modal::Auth {
            credentials,
            auto_connect,
            ..
        }) = &mut self.ui_for_mut(window).dialog.modal
        {
            credentials.remove(&field.entity_id());
            *auto_connect = false;
        }
        field.update(cx, |input, cx| input.clear(cx));
        self.bind_modal(window, cx);
        field.read(cx).focus_handle().focus(window, cx);
        cx.notify();
    }

    /// Reusing a form and submitting it must agree on its destination.
    pub(super) fn stale_login(&self, modal: &Modal, cx: &App) -> Option<&'static str> {
        let Modal::Auth {
            profile,
            saved_target,
            tunnel,
            reconnect,
            split,
            ..
        } = modal
        else {
            return None;
        };
        let saved = |id| self.config.profiles.iter().find(|item| item.id == id);
        // A pending login holds a copy of the SSH policy, including for a tunnel.
        // Editing protection does not change the account or its saved credentials.
        let gateway = tunnel.as_ref().map_or(profile.as_ref(), |hop| &hop.profile);
        if let Connection::Ssh(opened) = &gateway.connection
            && let Some(Connection::Ssh(current)) = saved(gateway.id).map(|p| &p.connection)
            && opened.production_protection != current.production_protection
        {
            return Some(i18n_key::CONNECTIONS_PRODUCTION_PENDING);
        }
        if let Some(target) = saved_target
            && let Some(change) =
                TargetChange::check(target, profile.vpn_profile, saved(profile.id))
        {
            return Some(change.message());
        }
        if let Some(tunnel) = tunnel
            && TargetChange::check(
                &tunnel.profile.connection,
                tunnel.profile.vpn_profile,
                saved(tunnel.profile.id),
            )
            .is_some()
        {
            return Some(TargetChange::Edited.message());
        }
        if reconnect.is_some_and(|retry| !self.reconnect_is_current(retry, profile, cx)) {
            return Some(i18n_key::TERMINAL_RETRY_SESSION_CHANGED);
        }
        split
            .is_some_and(|(id, _)| !self.panes.contains_key(&id))
            .then_some(i18n_key::WORKSPACE_THE_TARGET_PANE_WAS_CLOSED_OR_IS_TOO_SMALL_THE)
    }

    pub(super) fn authenticate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing
            || self.modal_saving
            || self.primary.state.is_locked()
            || self.ui_for(window).dialog.has_pending_input(cx)
            || self.ui_for(window).dialog.auth_credentials_loading()
            || self.ui_for(window).dialog.focus_rejected_edit(window, cx)
        {
            return;
        }
        if let Some(modal @ Modal::Auth { profile, .. }) = self.modal_in(window)
            && let Some(reason) = self.stale_login(modal, cx)
        {
            self.notices
                .report_in(window, NoticeSource::Profile(profile.id), reason.into());
            self.cancel_reconnect_for_modal(window, cx);
            self.dismiss_window_modal(window, cx);
            self.restore_popup_focus(window, cx);
            cx.notify();
            return;
        }
        if let Some(input) = self.ui_for(window).dialog.missing_auth_input(cx) {
            input.update(cx, |input, cx| {
                input.set_validation_error(i18n_key::WORKSPACE_AUTH_REQUIRED.into(), cx);
                input.focus_handle().focus(window, cx);
            });
            return;
        }
        let Some(Modal::Auth {
            profile,
            reconnect: retry,
            split,
            secret,
            secondary_secret,
            remember,
            tunnel,
            ..
        }) = self.ui_for_mut(window).dialog.modal.take()
        else {
            return;
        };
        let profile = *profile;
        let reconnect = retry.map(Reconnect::pane);
        let value = take_secret(secret, cx);
        let mut requests = Vec::new();
        if remember && self.can_save_connection_credential(&profile) && !value.expose().is_empty() {
            requests.push((profile.clone(), Secret::new(value.expose().to_owned())));
        }
        let slot = self.reserve_pane(reconnect, split);
        let tunnel = tunnel.map(|tunnel| {
            let secret = take_secret(tunnel.secret, cx);
            if tunnel.remember && !secret.expose().is_empty() {
                requests.push((
                    tunnel.profile.clone(),
                    Secret::new(secret.expose().to_owned()),
                ));
            }
            (tunnel.profile, secret)
        });
        let login = Login {
            secret: value,
            secondary: secondary_secret.map(|input| take_secret(input, cx)),
            tunnel,
        };
        self.dismiss_window_modal(window, cx);
        self.ui_for_mut(window).forget_focus();
        self.launch_connection(
            profile,
            slot,
            login,
            LaunchMode::Interactive(retry),
            window,
            cx,
        );
        for (owner, value) in requests {
            self.remember_after_login(slot.id, owner, value, cx);
        }
        self.restore_focus(window, cx);
    }

    fn remember_credential(&mut self, profile: &Profile, value: Secret, cx: &mut Context<Self>) {
        if self.pending_credentials < 4 {
            self.pending_credentials += 1;
            let original = profile.clone();
            let route = profile.connection.ssh_profile().and_then(|id| {
                self.config
                    .profiles
                    .iter()
                    .find(|profile| profile.id == id)
                    .cloned()
            });
            let reference = CredentialRef::new();
            self.pending_credential_writes.insert(profile.id, reference);
            let task = cx
                .background_executor()
                .spawn(async move { ProcessCredentialStore::new().set(reference, &value) });
            cx.spawn(async move |this, cx| {
                let result = task.await;
                let stored = result.is_ok();
                let accepted = this
                    .update(cx, |this, cx| {
                        this.pending_credentials = this.pending_credentials.saturating_sub(1);
                        let previous = this
                            .config
                            .profiles
                            .iter()
                            .find(|profile| profile.id == original.id)
                            .and_then(profile_reference);
                        let accepted = match complete_credential_write(
                            &mut this.pending_credential_writes,
                            &mut this.config.profiles,
                            &original,
                            reference,
                            route.as_ref(),
                            result,
                        ) {
                            Ok(true) => {
                                if let Some(old) = previous {
                                    this.credential_cleanup.insert(old);
                                }
                                this.save(cx);
                                true
                            }
                            Ok(false) => false,
                            Err(error) => {
                                this.notices.report(NoticeSource::Workspace, rustterm::msg!(
                                    i18n_key::WORKSPACE_ERROR_THIS_CONNECTION_WILL_USE_TEMPORARY_CREDENTIALS_THE_SAVED_CREDENTIAL,
                                    error = Message::from_error(error)
                                ));
                                false
                            }
                        };
                        cx.notify();
                        accepted
                    })
                    .unwrap_or(false);
                if stored && !accepted {
                    // The dialog/profile/window disappeared while the vault was writing.
                    cx.background_executor()
                        .spawn(async move {
                            let _ = ProcessCredentialStore::new().delete(reference);
                        })
                        .await;
                }
            })
            .detach();
        } else {
            self.notices.report(
                NoticeSource::Workspace,
                i18n_key::WORKSPACE_THE_CREDENTIAL_SERVICE_IS_BUSY_CREDENTIALS_WILL_BE_USED_FOR
                    .into(),
            );
            cx.notify();
        }
    }

    fn ssh_options(
        &self,
        config: &SshConfig,
        secret: &Secret,
        profile: Uuid,
        mode: LaunchMode,
        authentication: Option<crate::app::auth_prompt::ChallengeSender>,
    ) -> SshOptions {
        let mut options =
            SshOptions::from_config(config, secret, self.path.join("known_hosts.toml"));
        if matches!(
            mode,
            LaunchMode::Interactive(Some(Reconnect::PlainShell { .. }))
        ) {
            options.shell_integration = false;
        }
        options.authentication = authentication;
        options.forwarding_registry = Some((self.ports.registry.clone(), profile));
        options
    }

    fn reconnect_is_current(&self, retry: Reconnect, profile: &Profile, cx: &App) -> bool {
        match retry {
            Reconnect::Configured(id) => self.panes.contains_key(&id),
            Reconnect::PlainShell { pane, run } => {
                matches!(self.panes.get(&pane), Some(crate::app::pane::Pane::Terminal(view))
                    if view.read(cx).refused_shell_run() == Some(run))
                    && self.pane_profiles.get(&pane).is_some_and(|failed| {
                        super::panes::same_ssh_target(&failed.connection, &profile.connection)
                    })
            }
        }
    }

    pub(super) fn can_save_connection_credential(&self, profile: &Profile) -> bool {
        if matches!(&profile.connection,Connection::Rdp(config) if !config.can_save_password()) {
            return false;
        }
        let Some((engine, config)) = profile.connection.sql() else {
            return true;
        };
        self.config
            .profiles
            .iter()
            .find(|saved| saved.id == profile.id)
            .and_then(|saved| saved.connection.sql())
            .is_some_and(|(saved_engine, saved)| {
                engine == saved_engine && config.same_auth_identity(saved)
            })
    }
}

fn secret_field(rejection: Option<&'static str>, cx: &mut Context<TextInput>) -> TextInput {
    let mut field = TextInput::new("", true, cx);
    if let Some(message) = rejection {
        field.set_validation_error(message.into(), cx);
    }
    field
}

fn complete_credential_write(
    pending: &mut HashMap<Uuid, CredentialRef>,
    profiles: &mut [Profile],
    original: &Profile,
    reference: CredentialRef,
    route: Option<&Profile>,
    result: Result<(), CredentialError>,
) -> Result<bool, CredentialError> {
    // Submission order owns the result, regardless of the vault's completion order.
    if pending.get(&original.id) != Some(&reference) {
        return Ok(false);
    }
    pending.remove(&original.id);
    result?;
    if original.connection.ssh_profile() != route.map(|hop| hop.id)
        || !route_matches(route, profiles)
    {
        return Ok(false);
    }
    Ok(profiles
        .iter_mut()
        .find(|profile| profile.id == original.id && profile.vpn_profile == original.vpn_profile)
        .is_some_and(|profile| attach_credential(profile, &original.connection, reference)))
}

/// Merge independent certificate/credential writes without reviving stale trust
/// or replacing a concurrently edited connection's settings.
fn attach_credential(
    profile: &mut Profile,
    original: &Connection,
    reference: CredentialRef,
) -> bool {
    same_credential_owner(&profile.connection, original)
        && profile.connection.set_credential(Some(reference))
}

fn same_credential_owner(current: &Connection, original: &Connection) -> bool {
    match (current, original) {
        (Connection::Ssh(current), Connection::Ssh(before)) => current.same_auth_identity(before),
        (Connection::Rdp(current), Connection::Rdp(before)) => current.same_auth_identity(before),
        (Connection::Mysql(current), Connection::Mysql(before))
        | (Connection::Postgres(current), Connection::Postgres(before))
        | (Connection::ClickHouse(current), Connection::ClickHouse(before)) => {
            current.same_auth_identity(before)
        }
        (Connection::Pve(current), Connection::Pve(before)) => current.same_auth_identity(before),
        (Connection::Elasticsearch(current), Connection::Elasticsearch(before)) => {
            current.same_auth_identity(before)
        }
        (Connection::Redis(current), Connection::Redis(before)) => {
            current.same_auth_identity(before)
        }
        _ => false,
    }
}

fn trust_server_certificate(original: &Profile, current: &mut Profile, fingerprint: &str) -> bool {
    if original.id != current.id {
        return false;
    }
    let (previous, saved) = match (&original.connection, &mut current.connection) {
        (Connection::Rdp(before), Connection::Rdp(after)) if before.same_server(after) => {
            (&before.certificate_sha256, &mut after.certificate_sha256)
        }
        (Connection::Pve(before), Connection::Pve(after)) if before.same_platform(after) => {
            (&before.certificate_sha256, &mut after.certificate_sha256)
        }
        _ => return false,
    };
    if saved.as_deref() == Some(fingerprint) {
        return true;
    }
    if previous != saved {
        return false;
    }
    *saved = Some(fingerprint.to_owned());
    true
}

pub(super) fn needs_password(profile: &Profile) -> bool {
    matches!(&profile.connection, Connection::Ssh(config) if matches!(config.auth, AuthMethod::Password { .. }))
        || matches!(profile.connection, Connection::Pve(_))
        || matches!(&profile.connection,Connection::Rdp(config) if config.requires_password())
        || matches!(&profile.connection, Connection::Elasticsearch(config) if config.auth != rustterm::config::ElasticsearchAuth::None)
}

fn take_secret(input: Entity<TextInput>, cx: &mut App) -> Secret {
    input.update(cx, |field, cx| {
        let secret = Secret::new(field.value().to_owned());
        field.clear(cx);
        secret
    })
}

pub(super) fn no_login_form(connection: &Connection) -> bool {
    match connection {
        Connection::Local(_) | Connection::Sqlite(_) => true,
        Connection::Telnet(config) => config.ssh_profile.is_none(),
        Connection::Ssh(config) => matches!(
            config.auth,
            AuthMethod::Agent { .. } | AuthMethod::KeyboardInteractive
        ),
        _ => false,
    }
}

pub(super) fn can_connect_with_saved_credentials(
    profile: &Profile,
    tunnel: Option<&Profile>,
) -> bool {
    (profile_reference(profile).is_some() || matches!(&profile.connection,Connection::Rdp(config) if !config.requires_password()) || matches!(profile.connection, Connection::Telnet(_)) || matches!(&profile.connection, Connection::Elasticsearch(config) if config.auth == rustterm::config::ElasticsearchAuth::None))
        // Sentinel has a separate, session-only password that the user may need
        // to supply even when the Redis data-node password is saved.
        && profile.connection.rdp_gateway_account().is_none_or(|a|a.credential.is_some())
        && !matches!(&profile.connection, Connection::Redis(config)
            if config.topology == rustterm::config::RedisTopology::Sentinel)
        && tunnel.is_none_or(|profile| {
            profile_reference(profile).is_some() || credential_optional(profile)
        })
}

pub(super) fn credential_optional(profile: &Profile) -> bool {
    matches!(&profile.connection,Connection::Rdp(config) if !config.requires_password())
        || matches!(&profile.connection, Connection::Telnet(_))
        || matches!(&profile.connection, Connection::Elasticsearch(config) if config.auth == rustterm::config::ElasticsearchAuth::None)
        || matches!(
            &profile.connection,
            Connection::Ssh(SshConfig {
                auth: AuthMethod::PrivateKey {
                    passphrase: None,
                    ..
                } | AuthMethod::ManagedKey {
                    passphrase: None,
                    ..
                } | AuthMethod::UnboundPrivateKey
                    | AuthMethod::Agent { .. }
                    | AuthMethod::KeyboardInteractive,
                ..
            }) | Connection::Redis(rustterm::config::RedisConfig {
                username: None,
                credential: None,
                ..
            })
        )
}

fn route_matches(route: Option<&Profile>, profiles: &[Profile]) -> bool {
    let Some(route) = route else {
        return true;
    };
    matches!(&route.connection, Connection::Ssh(ssh)
        if super::targets::gateway_matches(profiles, route.id, ssh, route.vpn_profile))
}

#[cfg(test)]
mod diagnosis_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use rustterm::config::{
        ElasticsearchAuth, ElasticsearchConfig, RdpConfig, RedisConfig, RedisTopology, SqlConfig,
    };

    #[cfg(target_os = "linux")]
    fn gateway_auth_prompt(
        app: &mut gpui::TestAppContext,
    ) -> (
        tempfile::TempDir,
        Entity<Workspace>,
        gpui::VisualTestContext,
        Profile,
    ) {
        use rustterm::config::AppConfig;
        let mut config = AppConfig::default();
        let gateway = Profile::ssh(
            "Gateway",
            SshConfig {
                auth: AuthMethod::Password { credential: None },
                ..Default::default()
            },
        );
        let target = Profile::mysql(
            "Inventory",
            SqlConfig {
                ssh_profile: Some(gateway.id),
                ..SqlConfig::mysql()
            },
        );
        config.profiles.extend([gateway, target.clone()]);
        let (directory, workspace, cx) = super::super::test_support::workspace(app, config);
        (directory, workspace, cx, target)
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn tunneled_login_starts_at_the_first_visible_password(app: &mut gpui::TestAppContext) {
        let (_directory, workspace, ref mut cx, target) = gateway_auth_prompt(app);
        let (database, gateway) = workspace.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.open_profile_confirmed(target, None, None, window, cx);
            let Some(Modal::Auth {
                secret,
                tunnel: Some(tunnel),
                ..
            }) = ws.modal_in(window)
            else {
                panic!("expected a tunneled login")
            };
            (secret.clone(), tunnel.secret.clone())
        });
        cx.run_until_parked();
        cx.simulate_input("database");
        cx.update(|_, cx| {
            assert_eq!(database.read(cx).value(), "database");
            assert!(gateway.read(cx).value().is_empty());
        });
        cx.simulate_keystrokes("enter");
        cx.simulate_input("gateway");
        cx.update(|_, cx| assert_eq!(gateway.read(cx).value(), "gateway"));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn enter_visits_the_optional_sentinel_password_before_the_tunnel(
        app: &mut gpui::TestAppContext,
    ) {
        let (_directory, workspace, ref mut cx, target) = gateway_auth_prompt(app);
        let redis = Profile::redis(
            "Cache",
            RedisConfig {
                topology: RedisTopology::Sentinel,
                sentinel_service: Some("primary".into()),
                ssh_profile: target.connection.ssh_profile(),
                ..Default::default()
            },
        );
        let (sentinel, tunnel) = workspace.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.config.profiles.push(redis.clone());
            ws.open_profile_confirmed(redis, None, None, window, cx);
            let Some(Modal::Auth {
                secondary_secret: Some(sentinel),
                tunnel: Some(tunnel),
                ..
            }) = ws.modal_in(window)
            else {
                panic!("expected Redis, Sentinel and SSH credentials")
            };
            (sentinel.clone(), tunnel.secret.clone())
        });
        cx.run_until_parked();
        cx.simulate_input("redis");
        cx.simulate_keystrokes("enter");
        cx.update(|window, cx| assert!(sentinel.read(cx).focus_handle().is_focused(window)));
        cx.simulate_keystrokes("enter");
        cx.update(|window, cx| assert!(tunnel.read(cx).focus_handle().is_focused(window)));
        cx.simulate_keystrokes("enter");
        cx.update(|window, cx| {
            assert!(sentinel.read(cx).validation_message().is_none());
            assert!(tunnel.read(cx).validation_message().is_some());
            assert!(tunnel.read(cx).focus_handle().is_focused(window));
        });
        workspace.update_in(cx, |ws, window, cx| {
            ws.restore_focus(window, cx);
            assert!(tunnel.read(cx).focus_handle().is_focused(window));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn a_protection_change_invalidates_pending_ssh_and_tunnel_logins(
        app: &mut gpui::TestAppContext,
    ) {
        let (_directory, workspace, ref mut cx, target) = gateway_auth_prompt(app);
        workspace.update_in(cx, |ws, window, cx| {
            let index = ws
                .config
                .profiles
                .iter()
                .position(|p| Some(p.id) == target.connection.ssh_profile())
                .unwrap();
            let gateway = ws.config.profiles[index].clone();
            for profile in [gateway, target] {
                ws.open_profile_confirmed(profile, None, None, window, cx);
                assert!(ws.stale_login(ws.modal_in(window).unwrap(), cx).is_none());
                let Connection::Ssh(ssh) = &mut ws.config.profiles[index].connection else {
                    panic!("expected SSH gateway")
                };
                ssh.production_protection = !ssh.production_protection;
                assert!(ws.stale_login(ws.modal_in(window).unwrap(), cx).is_some());
                ws.authenticate(window, cx);
                assert!(ws.modal_in(window).is_none());
            }
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn edited_target_cancels_a_login_already_open_in_another_window(
        app: &mut gpui::TestAppContext,
    ) {
        let (_directory, owner, ref mut cx, target) = gateway_auth_prompt(app);
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
        });
        cx.run_until_parked();
        let other = owner.read_with(cx, |ws, _| {
            ws.detached.values().next().unwrap().state.handle
        });
        let mut other = gpui::VisualTestContext::from_window(other, cx);
        Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
            ws.open_profile_confirmed(target.clone(), None, None, window, cx);
            let Some(Modal::Auth {
                secret,
                tunnel: Some(tunnel),
                ..
            }) = ws.modal_in(window)
            else {
                panic!("expected gateway login")
            };
            for field in [secret, &tunnel.secret] {
                field.update(cx, |input, cx| input.set_value("test", cx));
            }
            ws.modal_saving = true;
            assert!(!ws.modal_submit_enabled(window, cx));
            ws.authenticate(window, cx);
            assert!(ws.modal_in(window).is_some());
            assert_eq!(ws.panes.len(), 1);
        });
        Workspace::in_test_window(&owner, cx, |ws, _, cx| {
            ws.modal_saving = false;
            let mut config = ws.config.clone();
            let saved = config
                .profiles
                .iter_mut()
                .find(|saved| saved.id == target.id)
                .unwrap();
            let Connection::Mysql(db) = &mut saved.connection else {
                panic!("expected MySQL")
            };
            db.database = "different".into();
            ws.adopt_committed_config(config, true, cx);
        });
        Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
            ws.authenticate(window, cx);
            assert_eq!(ws.panes.len(), 1);
            assert!(ws.modal_in(window).is_none());
            assert!(ws.notices.latest().is_some());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn busy_credential_service_only_marks_the_affected_password_field(
        app: &mut gpui::TestAppContext,
    ) {
        let (_directory, workspace, ref mut cx, target) = gateway_auth_prompt(app);
        workspace.update_in(cx, |ws, window, cx| {
            ws.open_profile_confirmed(target, None, None, window, cx);
            let Some(Modal::Auth { secret, .. }) = &ws.primary.ui.dialog.modal else {
                panic!("expected login")
            };
            let field = secret.clone();
            ws.pending_credentials = 4;
            ws.load_credential(
                field.clone(),
                async { Ok(Secret::new("stored".into())) },
                window,
                cx,
            );
            assert!(
                ws.notices.latest().is_none(),
                "credential load warning leaked into the workspace"
            );
            assert!(field.read(cx).validation_message().is_some());
            field.update(cx, |input, cx| input.set_value("manual", cx));
            assert!(field.read(cx).validation_message().is_none());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn authentication_focuses_the_missing_gateway_credential_after_autofill(
        app: &mut gpui::TestAppContext,
    ) {
        let (_directory, workspace, ref mut cx, target) = gateway_auth_prompt(app);
        cx.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_profile_confirmed(target, None, None, window, cx);
                let Some(Modal::Auth {
                    secret,
                    tunnel: Some(tunnel),
                    ..
                }) = &this.primary.ui.dialog.modal
                else {
                    panic!("expected an authentication dialog")
                };
                let destination = secret.clone();
                let gateway = tunnel.secret.clone();
                this.primary.ui.dialog.use_stored_secret(
                    &destination,
                    Secret::new("x".repeat(crate::app::text_input::MAX_INPUT_BYTES + 1)),
                    cx,
                );
                assert_eq!(
                    this.primary.ui.dialog.credential_state(&destination),
                    CredentialState::Manual
                );
                assert!(destination.read(cx).value().is_empty());
                // A missing gateway password is validated beside that input.
                this.authenticate(window, cx);
                assert!(
                    this.notices.latest().is_none(),
                    "field-specific validation belongs in the input"
                );
                // The database accepts an empty password. The SSH password is required.
                assert!(gateway.read(cx).focus_handle().is_focused(window));
                this.primary.ui.dialog.use_stored_secret(
                    &destination,
                    Secret::new("stored test password".into()),
                    cx,
                );
                this.restore_focus(window, cx);
                assert!(gateway.read(cx).focus_handle().is_focused(window));
                assert_eq!(this.primary.ui.dialog.inputs(cx), vec![gateway.clone()]);
                assert_eq!(
                    this.primary.ui.dialog.credential_state(&destination),
                    CredentialState::Saved
                );
                cx.notify();
            })
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let change = cx.debug_bounds("edit-saved-target-secret").unwrap();
        let label = cx.debug_bounds("saved-target-secret-label").unwrap();
        assert!(label.size.width > gpui::px(0.) && label.right() <= change.left());
        assert!(cx.debug_bounds("remember-secret").is_none());
        cx.simulate_click(change.center(), gpui::Modifiers::default());
        cx.update(|window, cx| {
            let view = workspace.read(cx);
            let Some(Modal::Auth {
                secret,
                tunnel: Some(tunnel),
                ..
            }) = &view.primary.ui.dialog.modal
            else {
                panic!("editing a stored credential should keep the dialog open")
            };
            assert!(secret.read(cx).focus_handle().is_focused(window));
            assert!(secret.read(cx).value().is_empty());
            assert_eq!(
                view.primary.ui.dialog.credential_state(secret),
                CredentialState::Manual
            );
            assert_eq!(
                view.primary.ui.dialog.inputs(cx),
                vec![secret.clone(), tunnel.secret.clone()]
            );
        });
        assert!(cx.debug_bounds("remember-secret").is_some());
        cx.simulate_input("new");
        cx.simulate_keystrokes("enter");
        cx.update(|window, cx| {
            let view = workspace.read(cx);
            let Some(Modal::Auth {
                secret,
                tunnel: Some(tunnel),
                ..
            }) = &view.primary.ui.dialog.modal
            else {
                panic!("gateway password still required")
            };
            assert_eq!(secret.read(cx).value(), "new");
            assert!(tunnel.secret.read(cx).focus_handle().is_focused(window));
            assert_eq!(
                view.primary.ui.dialog.credential_state(secret),
                CredentialState::Manual
            );
            assert!(view.notices.latest().is_none());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn closing_a_window_while_the_prompt_loads_releases_the_pending_slot(
        app: &mut gpui::TestAppContext,
    ) {
        let (_directory, workspace, ref mut cx, target) = gateway_auth_prompt(app);
        let (finish, read) = tokio::sync::oneshot::channel();
        let pane = Workspace::in_test_window(&workspace, cx, |ws, window, cx| {
            let pane = ws.primary.focused();
            ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
            pane
        });
        cx.run_until_parked();
        let (pane, handle) = workspace.read_with(cx, |ws, _| (pane, ws.pane_window(pane).unwrap()));
        let mut other = gpui::VisualTestContext::from_window(handle, cx);
        Workspace::in_test_window(&workspace, &mut other, |ws, window, cx| {
            ws.open_profile_confirmed(target, None, None, window, cx);
            let Some(Modal::Auth { secret, .. }) = &ws.ui_for(window).dialog.modal else {
                panic!("expected dialog")
            };
            ws.load_credential(
                secret.clone(),
                async move { read.await.unwrap() },
                window,
                cx,
            );
            assert_eq!(ws.pending_credentials, 1);
        });
        Workspace::in_test_window(&workspace, &mut other, |ws, window, cx| {
            ws.remove_hosted_panes(&[pane], window, cx)
        });
        cx.run_until_parked();
        use futures_util::{FutureExt, StreamExt};
        let mut updates = cx.cx.notifications(&workspace);
        assert!(finish.send(Ok(Secret::new("unused".into()))).is_ok());
        cx.run_until_parked();
        assert_eq!(
            updates.next().now_or_never(),
            Some(Some(())),
            "the main status bar must leave the pending state"
        );
        workspace.read_with(cx, |ws, _| {
            assert!(ws.primary.ui.dialog.modal.is_none());
            assert_eq!(ws.pending_credentials, 0);
            assert!(ws.panes.is_empty());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn loading_a_stored_password_gates_submit_and_preserves_manual_gateway_input(
        app: &mut gpui::TestAppContext,
    ) {
        let (_directory, workspace, ref mut cx, target) = gateway_auth_prompt(app);
        let (finish, read) = tokio::sync::oneshot::channel();
        cx.update(|window, _| window.activate_window());
        let (destination, gateway) = workspace.update_in(cx, |this, window, cx| {
            this.open_profile_confirmed(target, None, None, window, cx);
            let Some(Modal::Auth {
                secret,
                tunnel: Some(tunnel),
                ..
            }) = &this.primary.ui.dialog.modal
            else {
                panic!("expected database and gateway credentials")
            };
            let destination = secret.clone();
            let gateway = tunnel.secret.clone();
            this.load_credential(
                destination.clone(),
                async move { read.await.unwrap() },
                window,
                cx,
            );
            this.restore_focus(window, cx);
            cx.notify();
            (destination, gateway)
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("reading-target-secret").is_some());
        assert!(cx.debug_bounds("remember-secret").is_none());
        assert!(cx.debug_bounds("remember-tunnel-secret").is_some());
        cx.update(|window, cx| assert!(gateway.read(cx).focus_handle().is_focused(window)));
        cx.simulate_keystrokes("shift-tab");
        cx.update(|window, cx| {
            assert!(
                workspace
                    .read(cx)
                    .primary
                    .ui
                    .dialog
                    .cancel
                    .is_focused(window)
            );
        });
        cx.simulate_keystrokes("tab");
        cx.update(|window, cx| assert!(gateway.read(cx).focus_handle().is_focused(window)));
        cx.simulate_input("typed gateway password");
        cx.update(|_, cx| assert_eq!(gateway.read(cx).value(), "typed gateway password"));
        cx.simulate_keystrokes("enter");
        let submit = cx.debug_bounds("connection-auth-submit").unwrap();
        cx.simulate_click(submit.center(), gpui::Modifiers::default());
        cx.update(|window, cx| {
            let view = workspace.read(cx);
            assert!(!view.modal_submit_enabled(window, cx));
            assert!(
                view.notices.latest().is_none(),
                "a pending read should gate submit quietly"
            );
            assert_eq!(view.primary.ui.dialog.inputs(cx), vec![gateway.clone()]);
            assert_eq!(gateway.read(cx).value(), "typed gateway password");
        });
        assert!(finish.send(Err(CredentialError::Missing)).is_ok());
        cx.run_until_parked();
        assert!(cx.debug_bounds("remember-secret").is_some());
        cx.update(|window, cx| {
            let view = workspace.read(cx);
            assert!(view.modal_submit_enabled(window, cx));
            assert_eq!(
                view.primary.ui.dialog.credential_state(&destination),
                CredentialState::Manual
            );
            assert_eq!(
                view.primary.ui.dialog.inputs(cx),
                vec![destination.clone(), gateway.clone()]
            );
            assert!(destination.read(cx).validation_message().is_some());
            assert!(view.notices.latest().is_none());
            assert_eq!(gateway.read(cx).value(), "typed gateway password");
        });
    }

    #[gpui::test]
    fn rejected_rdp_credentials_explain_reentry_until_the_password_is_edited(
        app: &mut gpui::TestAppContext,
    ) {
        let (field, cx) =
            app.add_window_view(|_, cx| secret_field(Some(i18n_key::RDP_CREDENTIALS_REJECTED), cx));
        cx.update(|window, cx| {
            window.activate_window();
            field.read(cx).focus_handle().focus(window, cx);
            assert!(field.read(cx).value().is_empty());
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("input-validation-error").is_some());
        cx.simulate_input("replacement");
        cx.update(|_, cx| {
            assert_eq!(field.read(cx).value(), "replacement");
            assert!(field.read(cx).validation_message().is_none());
        });
    }

    #[test]
    fn saved_passwords_start_connections_without_an_extra_authentication_form() {
        let mut profiles = [
            Profile::pve(
                "PVE",
                rustterm::config::PveConfig {
                    auth: rustterm::config::PveAuth::Password("reader@pam".into()),
                    ..Default::default()
                },
            ),
            Profile::rdp("RDP", RdpConfig::default()),
            Profile::ssh(
                "SSH",
                SshConfig {
                    auth: AuthMethod::Password { credential: None },
                    ..Default::default()
                },
            ),
            Profile::redis("Redis", RedisConfig::default()),
            Profile::mysql("MySQL", SqlConfig::mysql()),
            Profile::postgres("PostgreSQL", SqlConfig::postgres()),
            Profile::elasticsearch(
                "Elasticsearch",
                ElasticsearchConfig {
                    auth: ElasticsearchAuth::ApiKey,
                    ..Default::default()
                },
            ),
        ];
        for profile in &mut profiles {
            assert!(
                !can_connect_with_saved_credentials(profile, None),
                "{}",
                profile.name
            );
            assert!(
                profile
                    .connection
                    .set_credential(Some(CredentialRef::new()))
            );
            assert!(
                can_connect_with_saved_credentials(profile, None),
                "{}",
                profile.name
            );
            assert!(profile.connection.set_credential(None));
            assert!(
                !can_connect_with_saved_credentials(profile, None),
                "{}",
                profile.name
            );
        }
    }

    #[test]
    fn tls_interactive_login_never_fetches_or_prompts_for_a_desktop_password() {
        let mut config = rustterm::config::RdpConfig::default();
        config.security.authentication = rustterm::config::RdpAuthentication::Tls;
        let profile = Profile::rdp("Interactive", config);
        assert!(!needs_password(&profile));
        assert!(credential_optional(&profile));
        assert!(can_connect_with_saved_credentials(&profile, None));
        let tunnel = Profile::ssh(
            "Jump",
            SshConfig {
                auth: AuthMethod::Password { credential: None },
                ..Default::default()
            },
        );
        assert!(!can_connect_with_saved_credentials(&profile, Some(&tunnel)));
    }

    #[test]
    fn unauthenticated_elasticsearch_skips_its_own_prompt_but_requires_tunnel_auth() {
        let profile = Profile::elasticsearch("ES", ElasticsearchConfig::default());
        assert!(can_connect_with_saved_credentials(&profile, None));
        assert!(credential_optional(&profile));
        assert!(!needs_password(&profile));
        let mut tunnel = Profile::ssh(
            "Gateway",
            SshConfig {
                auth: AuthMethod::Password { credential: None },
                ..Default::default()
            },
        );
        assert!(!can_connect_with_saved_credentials(&profile, Some(&tunnel)));
        tunnel.connection.set_credential(Some(CredentialRef::new()));
        assert!(can_connect_with_saved_credentials(&profile, Some(&tunnel)));
        for auth in [ElasticsearchAuth::Basic, ElasticsearchAuth::ApiKey] {
            let profile = Profile::elasticsearch(
                "ES",
                ElasticsearchConfig {
                    auth,
                    username: "operator".into(),
                    ..Default::default()
                },
            );
            assert!(!credential_optional(&profile));
            assert!(needs_password(&profile));
            assert!(!can_connect_with_saved_credentials(&profile, None));
        }
    }

    #[test]
    fn saved_database_password_does_not_skip_a_missing_tunnel_password() {
        let database = Profile::mysql(
            "database",
            SqlConfig {
                credential: Some(CredentialRef::new()),
                ..SqlConfig::mysql()
            },
        );
        let mut tunnel = Profile::ssh(
            "tunnel",
            SshConfig {
                auth: AuthMethod::Password { credential: None },
                ..Default::default()
            },
        );
        assert!(!can_connect_with_saved_credentials(
            &database,
            Some(&tunnel)
        ));
        tunnel.connection.set_credential(Some(CredentialRef::new()));
        assert!(can_connect_with_saved_credentials(&database, Some(&tunnel)));
        tunnel.connection.set_credential(None);
        assert!(!can_connect_with_saved_credentials(
            &database,
            Some(&tunnel)
        ));
    }

    #[gpui::test]
    fn a_late_login_cannot_open_a_transport_for_a_closed_pane(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        owner.update_in(cx, |ws, window, cx| {
            let closed = ws.primary.focused();
            ws.remove_hosted_panes(&[closed], window, cx);
            assert!(!ws.panes.contains_key(&closed));
            let profile = Profile::ssh(
                "Closed",
                SshConfig {
                    auth: AuthMethod::KeyboardInteractive,
                    ..Default::default()
                },
            );
            ws.launch_restored(profile, closed, Login::empty(), window, cx);
            assert!(!ws.awaiting_verification(closed, cx));
            assert!(!ws.panes.contains_key(&closed));
        });
    }

    #[test]
    fn restoring_and_retrying_both_require_the_tunnels_saved_password() {
        let database = Profile::postgres("database", SqlConfig::postgres());
        let tunnel = Profile::ssh(
            "gateway",
            SshConfig {
                auth: AuthMethod::Password {
                    credential: Some(CredentialRef::new()),
                },
                ..Default::default()
            },
        );
        let login = |password: &str| Login {
            tunnel: Some((tunnel.clone(), Secret::new(password.into()))),
            ..Login::empty()
        };
        assert!(!login("").ready_for(&database));
        assert!(login("example").ready_for(&database));
    }

    #[test]
    fn tunnels_using_an_agent_or_unencrypted_key_do_not_need_a_password_form() {
        let database = Profile::postgres(
            "database",
            SqlConfig {
                credential: Some(CredentialRef::new()),
                ..SqlConfig::postgres()
            },
        );
        for auth in [
            AuthMethod::Agent { socket: None },
            AuthMethod::KeyboardInteractive,
            AuthMethod::PrivateKey {
                path: "id_ed25519".into(),
                passphrase: None,
            },
            AuthMethod::PrivateKey {
                path: "id_ed25519".into(),
                passphrase: Some(CredentialRef::new()),
            },
        ] {
            let tunnel = Profile::ssh(
                "tunnel",
                SshConfig {
                    auth,
                    ..Default::default()
                },
            );
            assert!(can_connect_with_saved_credentials(&database, Some(&tunnel)));
        }
    }

    #[test]
    fn sentinel_still_prompts_for_its_separate_session_only_credential() {
        let profile = Profile::redis(
            "Sentinel",
            RedisConfig {
                credential: Some(CredentialRef::new()),
                topology: RedisTopology::Sentinel,
                ..Default::default()
            },
        );
        assert!(!can_connect_with_saved_credentials(&profile, None));
    }

    #[test]
    fn latest_credential_submission_wins_in_either_completion_order() {
        let previous = CredentialRef::new();
        let originals = [
            Profile::elasticsearch(
                "Elasticsearch",
                ElasticsearchConfig {
                    auth: ElasticsearchAuth::ApiKey,
                    credential: Some(previous),
                    ..Default::default()
                },
            ),
            Profile::ssh(
                "SSH",
                SshConfig {
                    auth: AuthMethod::Password {
                        credential: Some(previous),
                    },
                    ..Default::default()
                },
            ),
            Profile::redis(
                "Redis",
                rustterm::config::RedisConfig {
                    credential: Some(previous),
                    ..Default::default()
                },
            ),
            Profile::rdp(
                "RDP",
                rustterm::config::RdpConfig {
                    credential: Some(previous),
                    ..Default::default()
                },
            ),
            Profile::mysql(
                "MySQL",
                SqlConfig {
                    credential: Some(previous),
                    ..SqlConfig::mysql()
                },
            ),
            Profile::postgres(
                "PostgreSQL",
                SqlConfig {
                    credential: Some(previous),
                    ..SqlConfig::postgres()
                },
            ),
        ];
        for original in originals {
            for (order, overlap) in [([0, 1], true), ([1, 0], true), ([0, 1], false)] {
                let references = [CredentialRef::new(), CredentialRef::new()];
                let mut profiles = vec![original.clone()];
                let mut pending = HashMap::from([(original.id, references[0])]);
                if overlap {
                    pending.insert(original.id, references[1]);
                }
                let mut unused = Vec::new();
                for index in order {
                    if index == 1 && !overlap {
                        // The second dialog was opened before the first save
                        // finished, so its original profile still has the old ref.
                        pending.insert(original.id, references[1]);
                    }
                    let accepted = complete_credential_write(
                        &mut pending,
                        &mut profiles,
                        &original,
                        references[index],
                        None,
                        Ok(()),
                    )
                    .unwrap();
                    assert_eq!(accepted, index == 1 || !overlap);
                    if !accepted {
                        unused.push(references[index]);
                    }
                }
                assert_eq!(profile_reference(&profiles[0]), Some(references[1]));
                assert_eq!(unused, if overlap { vec![references[0]] } else { vec![] });
                assert!(pending.is_empty());
            }
        }
    }

    #[test]
    fn superseded_credential_errors_cannot_replace_the_latest_outcome() {
        let original = Profile::ssh("SSH", SshConfig::default());
        let older = CredentialRef::new();
        let latest = CredentialRef::new();
        for order in [[0, 1], [1, 0]] {
            let mut profiles = vec![original.clone()];
            let mut pending = HashMap::from([(original.id, latest)]);
            for index in order {
                let (reference, result) = if index == 0 {
                    (older, Err(CredentialError::Unavailable))
                } else {
                    (latest, Ok(()))
                };
                assert_eq!(
                    complete_credential_write(
                        &mut pending,
                        &mut profiles,
                        &original,
                        reference,
                        None,
                        result,
                    )
                    .unwrap(),
                    index == 1
                );
            }
            assert_eq!(profile_reference(&profiles[0]), Some(latest));
        }

        let mut profiles = vec![original.clone()];
        let mut pending = HashMap::from([(original.id, latest)]);
        assert!(matches!(
            complete_credential_write(
                &mut pending,
                &mut profiles,
                &original,
                latest,
                None,
                Err(CredentialError::OutcomeUnknown),
            ),
            Err(CredentialError::OutcomeUnknown)
        ));
        assert!(
            !complete_credential_write(
                &mut pending,
                &mut profiles,
                &original,
                older,
                None,
                Ok(()),
            )
            .unwrap()
        );
        assert_eq!(profiles[0].connection, original.connection);
    }

    #[test]
    fn credential_completion_cannot_write_through_a_rebound_vpn() {
        let mut hop = Profile::ssh("Gateway", SshConfig::default());
        hop.vpn_profile = Some(Uuid::new_v4());
        let target = Profile::mysql(
            "Target",
            SqlConfig {
                ssh_profile: Some(hop.id),
                ..SqlConfig::mysql()
            },
        );
        let mut profiles = [hop.clone(), target.clone()];
        profiles[0].vpn_profile = Some(Uuid::new_v4());
        for (profile, route) in [(&hop, None), (&target, Some(&hop))] {
            let reference = CredentialRef::new();
            let mut pending = HashMap::from([(profile.id, reference)]);
            assert!(
                !complete_credential_write(
                    &mut pending,
                    &mut profiles,
                    profile,
                    reference,
                    route,
                    Ok(())
                )
                .unwrap()
            );
        }
    }

    #[test]
    fn latest_credential_write_still_requires_the_original_identity_and_route() {
        let original = Profile::ssh("SSH", SshConfig::default());
        let mut changed = original.clone();
        let Connection::Ssh(ssh) = &mut changed.connection else {
            unreachable!()
        };
        ssh.host = "other.example".into();
        let reference = CredentialRef::new();
        let mut pending = HashMap::from([(original.id, reference)]);
        let mut profiles = vec![changed.clone()];
        assert!(
            !complete_credential_write(
                &mut pending,
                &mut profiles,
                &original,
                reference,
                None,
                Ok(()),
            )
            .unwrap()
        );
        assert_eq!(profiles[0].connection, changed.connection);

        let redis = Profile::redis(
            "Private Redis",
            rustterm::config::RedisConfig {
                ssh_profile: Some(original.id),
                ..Default::default()
            },
        );
        let mut pending = HashMap::from([(redis.id, reference)]);
        let mut profiles = vec![redis.clone(), changed];
        assert!(
            !complete_credential_write(
                &mut pending,
                &mut profiles,
                &redis,
                reference,
                Some(&original),
                Ok(()),
            )
            .unwrap()
        );
        assert_eq!(profiles[0].connection, redis.connection);
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn certificate_from_an_open_session_cannot_follow_a_replaced_ssh_gateway(
        app: &mut gpui::TestAppContext,
    ) {
        use rustterm::config::{AppConfig, PveConfig, RdpConfig};
        let route = Profile::ssh(
            "gateway",
            SshConfig {
                host: "previous.example.org".into(),
                ..Default::default()
            },
        );
        let (_directory, owner, ref mut cx) =
            super::super::test_support::workspace(app, AppConfig::default());
        owner.update_in(cx, |ws, _, cx| {
            for profile in [
                Profile::rdp(
                    "desktop",
                    RdpConfig {
                        ssh_profile: Some(route.id),
                        ..Default::default()
                    },
                ),
                Profile::pve(
                    "platform",
                    PveConfig {
                        ssh_profile: Some(route.id),
                        ..Default::default()
                    },
                ),
            ] {
                ws.config.profiles = vec![profile.clone(), route.clone()];
                ws.pane_profiles
                    .bind(ws.primary.focused(), profile.clone(), &ws.config.profiles);
                let Connection::Ssh(ssh) = &mut ws.config.profiles[1].connection else {
                    panic!("expected SSH")
                };
                ssh.host = "current.example.org".into();
                ws.remember_server_certificate(ws.primary.focused(), &"ab".repeat(32), cx);
                assert_eq!(ws.config.profiles[0].connection, profile.connection);
                assert!(ws.notices.latest().is_some());
            }
        });
    }

    #[test]
    fn pve_trust_only_follows_the_same_node_and_route_and_preserves_credentials() {
        use rustterm::config::{PveAuth, PveConfig};
        let original = Profile::pve(
            "Cluster",
            PveConfig {
                auth: PveAuth::Password("root@pam".into()),
                ..Default::default()
            },
        );
        let pin = "ab".repeat(32);
        let mut current = original.clone();
        let reference = CredentialRef::new();
        assert!(attach_credential(
            &mut current,
            &original.connection,
            reference
        ));
        assert!(trust_server_certificate(&original, &mut current, &pin));
        assert_eq!(profile_reference(&current), Some(reference));
        assert!(!trust_server_certificate(
            &original,
            &mut current,
            &"bc".repeat(32)
        ));
        for changed in ["port", "ssh", "ca"] {
            let mut current = original.clone();
            let Connection::Pve(config) = &mut current.connection else {
                unreachable!()
            };
            match changed {
                "port" => config.endpoint = "https://127.0.0.1:8007".into(),
                "ssh" => config.ssh_profile = Some(Uuid::new_v4()),
                _ => config.ca_file = Some("other.pem".into()),
            }
            assert!(!trust_server_certificate(&original, &mut current, &pin));
        }
    }

    #[test]
    fn rdp_trust_and_credential_writes_preserve_each_other() {
        let original = Profile::rdp("Desktop", rustterm::config::RdpConfig::default());
        let fingerprint = "ab".repeat(32);
        let reference = CredentialRef::new();
        let mut current = original.clone();
        assert!(trust_server_certificate(
            &original,
            &mut current,
            &fingerprint
        ));
        assert!(attach_credential(
            &mut current,
            &original.connection,
            reference
        ));
        let Connection::Rdp(config) = &current.connection else {
            unreachable!()
        };
        assert_eq!(config.credential, Some(reference));
        assert_eq!(
            config.certificate_sha256.as_deref(),
            Some(fingerprint.as_str())
        );

        let mut current = original.clone();
        assert!(attach_credential(
            &mut current,
            &original.connection,
            reference
        ));
        assert!(trust_server_certificate(
            &original,
            &mut current,
            &fingerprint
        ));
        assert_eq!(profile_reference(&current), Some(reference));
    }

    #[test]
    fn rdp_trust_rejects_changed_server_or_newer_trust() {
        let original = Profile::rdp("Desktop", rustterm::config::RdpConfig::default());
        let mut current = original.clone();
        let Connection::Rdp(config) = &mut current.connection else {
            unreachable!()
        };
        config.host = "other-server".into();
        assert!(!trust_server_certificate(
            &original,
            &mut current,
            &"ab".repeat(32)
        ));
        assert!(!attach_credential(
            &mut current,
            &original.connection,
            CredentialRef::new()
        ));

        let mut current = original.clone();
        assert!(trust_server_certificate(
            &original,
            &mut current,
            &"ab".repeat(32)
        ));
        assert!(!trust_server_certificate(
            &original,
            &mut current,
            &"cd".repeat(32)
        ));
    }

    #[test]
    fn saving_credentials_requires_the_original_gateway_identity() {
        let mut gateway = Profile::ssh("Gateway", SshConfig::default());
        let original = gateway.clone();
        assert!(route_matches(Some(&original), &[gateway.clone()]));
        let Connection::Ssh(ssh) = &mut gateway.connection else {
            unreachable!()
        };
        ssh.auth = AuthMethod::Password {
            credential: Some(CredentialRef::new()),
        };
        assert!(route_matches(Some(&original), &[gateway.clone()]));
        let Connection::Ssh(ssh) = &mut gateway.connection else {
            unreachable!()
        };
        ssh.username = "other-user".into();
        assert!(!route_matches(Some(&original), &[gateway]));
        assert!(!route_matches(Some(&original), &[]));
        assert!(route_matches(None, &[]));
    }
}
