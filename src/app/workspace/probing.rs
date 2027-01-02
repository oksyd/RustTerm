use super::connections;
use super::{Modal, Workspace};
use crate::app::connection_progress::{Attempt, Route};
use crate::app::forms::{ProbeScope, ProfileForm, ProfileTest};
use crate::app::ui::prompt::{
    CertificateUse, ServerTrust, TrustChoice, TrustOrigin, pve_certificate_prompt,
};
use gpui::{App, Context, Window};
use rustterm::config::CredentialStore;
use rustterm::config::{Connection, CredentialRef, ProcessCredentialStore, Secret, VpnGateway};
use rustterm::i18n::messages as i18n_key;
use rustterm::i18n::{Message, tr};

use rustterm::{
    connection_probe::{self, ProbeOutcome, ProbePrompts, ProbeRequest},
    rdp::RdpEvent,
};
use std::time::Instant;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

struct Probe {
    attempt: Attempt,
    task: gpui::Task<Result<ProbeOutcome, Message>>,
}

impl Probe {
    fn start(
        route: Route,
        work: impl Future<Output = Result<ProbeOutcome, Message>> + Send + 'static,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let (progress, attempt) = Attempt::start(route.for_probe(), cx);
        Self {
            attempt,
            task: cx.background_executor().spawn(progress.track(work)),
        }
    }
}

impl Workspace {
    pub(super) fn cancel_profile_test(&self, cx: &mut Context<Self>) {
        if let Some(Modal::Profile { form, .. }) = &self.primary.ui.dialog.modal
            && form.read(cx).test.is_some()
        {
            form.update(cx, |form, cx| {
                form.test = None;
                cx.notify();
            });
        }
    }

    fn profile_test_current(&self, id: usize, cx: &App) -> bool {
        !self.closing
            && !self.primary.state.is_locked()
            && matches!(&self.primary.ui.dialog.modal, Some(Modal::Profile { form, .. }) if form.read(cx).test.as_ref()
                .is_some_and(|test| test.id == id && test.is_running()))
    }

    pub(super) fn test_profile(
        &mut self,
        scope: ProbeScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.closing
            || self.modal_saving
            || self.primary.state.is_locked()
            || self.primary.state.prompts.is_busy()
            || self.primary.ui.dialog.has_pending_input(cx)
            || self.active_authentication(window, cx).is_some()
        {
            return;
        }
        let Some(Modal::Profile { form, .. }) = self.primary.ui.dialog.modal.as_ref() else {
            return;
        };
        let form = form.clone();
        if let Some(running) = form.read(cx).test.as_ref().filter(|test| test.is_running()) {
            if running.scope == scope {
                self.cancel_profile_test(cx);
            }
            return;
        }
        match scope {
            ProbeScope::Gateway => {
                if let Some(input) = form.read(cx).rejected_gateway_input(cx) {
                    input.read(cx).focus_handle().focus(window, cx);
                    return;
                }
            }
            ProbeScope::Destination => {
                if self.primary.ui.dialog.focus_rejected_edit(window, cx) {
                    return;
                }
            }
        }
        self.cancel_profile_test(cx);
        self.primary.ui.dialog.error = None;
        let id = self.id();
        let cancel = CancellationToken::new();
        let worker_cancel = cancel.clone();
        let (host_keys, mut hosts) = mpsc::channel(1);
        let (certificates, mut certificate_events) = mpsc::channel(4);
        let pve_certificates = (scope == ProbeScope::Destination)
            .then(|| form.read(cx).pve_trust_target(&self.config.profiles, cx))
            .flatten()
            .map(|target| {
                pve_certificate_prompt(
                    CertificateUse::ProfileTest,
                    move |this: &Self, cx| {
                        this.profile_test_current(id, cx)
                            .then(|| (this.primary.state.clone(), true))
                    },
                    move |this, challenge, cx| {
                        let Some(Modal::Profile { form, .. }) = &this.primary.ui.dialog.modal
                        else {
                            return false;
                        };
                        form.update(cx, |form, cx| {
                            form.remember_pve_certificate(
                                &this.config.profiles,
                                target,
                                challenge,
                                cx,
                            )
                        })
                    },
                    cx,
                )
            });
        let started = Instant::now();
        let prepared = self.start_probe(
            scope,
            &form,
            worker_cancel,
            ProbePrompts {
                host_keys,
                rdp_certificates: certificates,
                pve_certificates,
                authentication: Some(self.probe_auth.prompt.read(cx).sender()),
            },
            cx,
        );
        let Probe {
            attempt,
            task: mut test,
        } = match prepared {
            Ok(test) => test,
            Err(error) => {
                let shown = form.update(cx, |form, cx| {
                    form.reveal_validation_error(&error, window, cx)
                });
                self.primary.ui.dialog.error = (!shown).then(|| Message::from_error(error));
                cx.notify();
                return;
            }
        };
        let task = cx.spawn_in(window, async move |this, cx| {
            loop {
                tokio::select! {
                    result = &mut test => {
                        let _ = this.update(cx, |this, cx| {
                            if !this.profile_test_current(id, cx) { return; }
                            if let Some(Modal::Profile { form, .. }) = &this.primary.ui.dialog.modal {
                                form.update(cx, |form, cx| {
                                    if let Some(test) = &mut form.test {
                                        test.finish(result, started.elapsed());
                                        cx.notify();
                                    }
                                });
                            }
                        });
                        return;
                    },
                    Some(challenge) = hosts.recv() => {
                        let _ = this.update(cx, |_, cx| {
                            Self::prompt_probe_trust(id, ServerTrust::Ssh(challenge), cx);
                        });
                    },
                    Some(event) = certificate_events.recv() => {
                        if let RdpEvent::CertificateChallenge {
                            host, port, fingerprint, previous_fingerprint, reply,
                        } = event {
                            let challenge = ServerTrust::Rdp {
                                endpoint: rustterm::config::ssh::endpoint(&host, port),
                                previous_fingerprint,
                                fingerprint,
                                reply,
                            };
                            let _ = this.update(cx, |_, cx| {
                                Self::prompt_probe_trust(id, challenge, cx);
                            });
                        }
                    },
                }
            }
        });
        form.update(cx, |form, cx| {
            form.test = Some(ProfileTest::new(id, scope, cancel, task, attempt));
            cx.notify();
        });
        cx.notify();
    }

    fn start_probe(
        &self,
        scope: ProbeScope,
        form: &gpui::Entity<ProfileForm>,
        cancel: CancellationToken,
        prompts: ProbePrompts,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<Probe> {
        let form = form.read(cx);
        if scope == ProbeScope::Gateway {
            let (gateway, password) = form.gateway_for_test(&self.config.profiles, cx)?;
            let target = matches!(gateway, VpnGateway::Proxy(_))
                .then(|| form.proxy_test_target(cx))
                .transpose()?;
            return Ok(Probe::start(
                Route::gateway(&gateway),
                async move {
                    match target {
                        Some(target) => {
                            connection_probe::test_proxy(gateway, password, cancel, target).await
                        }
                        None => connection_probe::test_gateway(gateway, password, cancel).await,
                    }
                    .map_err(Message::from_error)
                },
                cx,
            ));
        }
        let mut profile = form.profile(&self.config.profiles, cx)?;
        let (reference, provided) = form.secret_for_test(&self.config.profiles, cx)?;
        let required = connections::needs_password(&profile);
        if required
            && provided
                .as_ref()
                .is_some_and(|secret| secret.expose().is_empty())
        {
            return Err(form.missing_test_credential());
        }
        let vpn_secret = form.route_password_override(&self.config.profiles, cx)?;
        let tunnel = profile.connection.ssh_profile().map(|id| {
            self.config.profiles.iter()
                .find(|saved| saved.id == id && matches!(saved.connection, Connection::Ssh(_)))
                .cloned()
                .ok_or_else(|| anyhow::anyhow!(tr(i18n_key::REDIS_THE_SELECTED_SSH_PROFILE_IS_NO_LONGER_AVAILABLE_CHOOSE_ANOTHER)))
        }).transpose()?;
        if provided.is_some() {
            profile.connection.set_credential(None);
        }
        let known_hosts = self.path.join("known_hosts.toml");
        let route = Route::to(&profile, tunnel.as_ref());
        Ok(Probe::start(
            route,
            async move {
                let secret = resolve_secret(reference, provided)?;
                if required && secret.expose().is_empty() {
                    return Err(i18n_key::CONNECTIONS_THE_SAVED_CREDENTIAL_IS_NO_LONGER_AVAILABLE_CHOOSE_REPLACE_AND.into());
                }
                let mut ssh = if let Connection::Ssh(config) = &profile.connection {
                    Some(rustterm::session::SshOptions::from_config(
                        config,
                        &secret,
                        known_hosts,
                    ))
                } else if let Some(tunnel) = tunnel {
                    let secret = resolve_secret(tunnel.connection.credential_ref(), None)?;
                    if connections::needs_password(&tunnel) && secret.expose().is_empty() {
                        return Err(i18n_key::CONNECTIONS_SAVE_A_PASSWORD_IN_THE_SSH_TUNNEL_PROFILE_BEFORE_TESTING.into());
                    }
                    let Connection::Ssh(config) = &tunnel.connection else {
                        return Err(i18n_key::CONNECTIONS_INVALID_SSH_ROUTE.into());
                    };
                    Some(rustterm::session::SshOptions::from_config(
                        config,
                        &secret,
                        known_hosts,
                    ))
                } else {
                    None
                };
                if let Some(options) = &mut ssh {
                    options.authentication = prompts.authentication.clone();
                }
                connection_probe::test_with_prompts(
                    ProbeRequest {
                        profile,
                        secret,
                        vpn_secret,
                        sentinel_secret: None,
                        ssh,
                    },
                    prompts,
                    cancel,
                )
                .await
                .map_err(Message::from_error)
            },
            cx,
        ))
    }

    fn prompt_probe_trust(id: usize, mut challenge: ServerTrust, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let answer = challenge
                .review(TrustOrigin::ProfileTest, &this, cx, |this, cx| {
                    this.profile_test_current(id, cx)
                        .then(|| (this.primary.state.clone(), true))
                })
                .await;
            challenge.respond(answer.unwrap_or(TrustChoice::Reject));
        })
        .detach();
    }
}

fn resolve_secret(
    reference: Option<CredentialRef>,
    provided: Option<Secret>,
) -> Result<Secret, Message> {
    match (reference, provided) {
        (_, Some(secret)) => Ok(secret),
        (Some(reference), None) => ProcessCredentialStore::new()
            .get(reference)
            .map_err(Message::from_error),
        (None, None) => Ok(Secret::new(String::new())),
    }
}
