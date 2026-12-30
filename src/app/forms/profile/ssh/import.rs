use super::{ProfileForm, SshAuthentication};
use gpui::{App, Context, PromptLevel, Window};
use rustterm::{
    config::{
        AuthMethod, ForwardKind, PortForward, SshJumpHost,
        known_hosts::normalize_host,
        ssh::{OpenSshAuth, OpenSshSettings},
    },
    i18n::{Message, messages as key, tr},
};
use std::path::PathBuf;

#[cfg(test)]
mod tests;

impl ProfileForm {
    pub(super) fn import_ssh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        else {
            self.ssh_import_error = Some(Message::new(key::CONNECTIONS_HOME_IS_NOT_CONFIGURED));
            cx.notify();
            return;
        };
        self.import_ssh_from(PathBuf::from(home).join(".ssh/config"), window, cx);
    }

    fn import_ssh_from(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.native_pending {
            return;
        }
        if self.reveal_pending_forward(window, cx) {
            return;
        }
        let Some(permit) = self.prompts.acquire() else {
            return;
        };
        let (alias, port) = match self.host_and_port(cx) {
            Ok(endpoint) => endpoint,
            Err(error) => {
                self.reveal_validation_error(&error, window, cx);
                return;
            }
        };
        let user = self.fields.get(key::WORKSPACE_USERNAME, cx);
        let stamp = (self.change_stamp(cx), self.credential_dirty(cx));
        self.native_pending = true;
        self.ssh_import_error = None;
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            let settings = OpenSshSettings::read(&path, &alias, &user, Some(port));
            (settings, (alias, port))
        });
        cx.spawn_in(window, async move |this, cx| {
            let (result, endpoint) = task.await;
            let review = cx.update(|window, cx| {
                this.upgrade()?.update(cx, |form, cx| {
                    form.native_pending = false;
                    cx.notify();
                    if !permit.is_valid() {
                        return None;
                    }
                    if stamp != (form.change_stamp(cx), form.credential_dirty(cx)) {
                        form.ssh_import_error =
                            Some(Message::new(key::CONNECTIONS_SSH_IMPORT_RETRY));
                        return None;
                    }
                    let changes = match result
                        .and_then(|settings| Changes::new(settings, endpoint, form, cx))
                    {
                        Ok(changes) => changes,
                        Err(error) => {
                            form.ssh_import_error = Some(Message::from_error(error));
                            return None;
                        }
                    };
                    if !changes.confirm {
                        changes.apply(form, cx);
                        return None;
                    }
                    form.native_pending = true;
                    let answer = window.prompt(
                        PromptLevel::Warning,
                        tr(key::CONNECTIONS_SSH_IMPORT_REVIEW),
                        Some(&changes.summary.join("\n")),
                        &[
                            tr(key::COMMON_CANCEL),
                            tr(key::CONNECTIONS_SSH_IMPORT_APPLY),
                        ],
                        cx,
                    );
                    Some((answer, changes))
                })
            });
            let Ok(Some((answer, changes))) = review else {
                return;
            };
            let apply = answer.await == Ok(1);
            let _ = this.update(cx, |form, cx| {
                form.native_pending = false;
                if apply && permit.is_valid() {
                    if stamp == (form.change_stamp(cx), form.credential_dirty(cx)) {
                        changes.apply(form, cx);
                    } else {
                        form.ssh_import_error =
                            Some(Message::new(key::CONNECTIONS_SSH_IMPORT_RETRY));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[derive(Default)]
struct Changes {
    fields: Vec<(&'static str, String)>,
    auth: Option<SshAuthentication>,
    jumps: Option<Vec<SshJumpHost>>,
    forwards: Option<Vec<PortForward>>,
    reset_credential: bool,
    confirm: bool,
    summary: Vec<String>,
}

impl Changes {
    fn new(
        settings: OpenSshSettings,
        (host, port): (String, u16),
        form: &ProfileForm,
        cx: &App,
    ) -> rustterm::config::Result<Self> {
        let mut changes = Self::default();
        if form.has_inline_port(cx) {
            let next_host = settings
                .host
                .as_deref()
                .map(normalize_host)
                .transpose()?
                .unwrap_or_else(|| host.clone());
            let next_port = settings.port.unwrap_or(port);
            if next_host != host || next_port != port {
                changes.confirm = next_port != port;
                changes.field(
                    form,
                    key::WORKSPACE_HOST,
                    rustterm::config::ssh::endpoint(&next_host, next_port),
                    cx,
                );
            }
        } else {
            if let Some(next_host) = settings.host
                && next_host != host
            {
                changes.field(form, key::WORKSPACE_HOST, next_host, cx);
            }
            if let Some(next_port) = settings.port
                && next_port != port
            {
                changes.field(form, key::WORKSPACE_PORT, next_port.to_string(), cx);
            }
        }
        if let Some(user) = settings.username {
            changes.field(form, key::WORKSPACE_USERNAME, user, cx);
        }
        changes.authentication(form, settings.auth, cx);
        if let Some(jumps) = settings.jump_hosts {
            changes.jump_hosts(form, jumps, cx);
        }
        // Only changes to the route or authentication can invalidate a secret.
        let identity_changed =
            !changes.fields.is_empty() || changes.auth.is_some() || changes.jumps.is_some();
        for (label, value) in [
            (
                key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS,
                settings.timeout_secs.map(|v| v.to_string()),
            ),
            (
                key::WORKSPACE_KEEPALIVE_INTERVAL_SECONDS_0_DISABLES,
                settings.keepalive_secs.map(|v| v.to_string()),
            ),
            (
                key::WORKSPACE_KEEPALIVE_FAILURE_LIMIT,
                settings.keepalive_max.map(|v| v.to_string()),
            ),
        ] {
            if let Some(value) = value {
                changes.field(form, label, value, cx);
            }
        }
        changes.merge_forwards(form, settings.forwards)?;
        if identity_changed
            && (form.credential_dirty(cx)
                || form
                    .original
                    .as_ref()
                    .is_some_and(|profile| profile.connection.credential_ref().is_some()))
        {
            changes.reset_credential = true;
            changes.confirm = true;
            changes
                .summary
                .push(tr(key::CONNECTIONS_SSH_IMPORT_CREDENTIALS).to_owned());
        }
        Ok(changes)
    }

    fn field(&mut self, form: &ProfileForm, label: &'static str, value: String, cx: &App) {
        let old = form.fields.get(label, cx);
        if old == value {
            return;
        }
        // Typing the alias into a new connection is what requested the lookup.
        let edited = if label == key::WORKSPACE_HOST {
            form.ssh_auth != form.initial.connection.ssh_auth
                || form
                    .fields
                    .changed_in(&[key::WORKSPACE_PORT, key::WORKSPACE_USERNAME], cx)
        } else {
            form.fields.changed_in(&[label], cx)
        };
        self.confirm |= !old.is_empty() && (form.original.is_some() || edited);
        self.describe(label, &old, &value);
        self.fields.push((label, value));
    }

    fn describe(&mut self, label: &'static str, old: &str, new: &str) {
        let before = if old.is_empty() { "—" } else { old };
        let after = if new.is_empty() { "—" } else { new };
        self.summary
            .push(format!("{}  {before} → {after}", tr(label)));
    }

    fn authentication(&mut self, form: &ProfileForm, auth: OpenSshAuth, cx: &App) {
        let next = match &auth {
            OpenSshAuth::Unspecified => return,
            OpenSshAuth::PublicKey
                if matches!(
                    form.ssh_auth,
                    SshAuthentication::PrivateKey | SshAuthentication::Agent
                ) =>
            {
                return;
            }
            OpenSshAuth::PublicKey => SshAuthentication::Agent,
            OpenSshAuth::Explicit(method) => SshAuthentication::from(method),
        };
        let replaces_managed = next == SshAuthentication::PrivateKey && form.managed.id.is_some();
        if next != form.ssh_auth || replaces_managed {
            let previous = if replaces_managed {
                key::CONNECTIONS_MANAGED_KEY
            } else {
                form.ssh_auth.label()
            };
            self.describe(key::COMMON_AUTHENTICATION, tr(previous), tr(next.label()));
            self.confirm |= form.original.is_some()
                || form.ssh_auth != form.initial.connection.ssh_auth
                || replaces_managed;
            self.auth = Some(next);
        }
        match auth {
            OpenSshAuth::Explicit(AuthMethod::PrivateKey { path, .. }) => {
                self.field(
                    form,
                    key::CONNECTIONS_PRIVATE_KEY_PATH,
                    path.display().to_string(),
                    cx,
                );
            }
            OpenSshAuth::Explicit(AuthMethod::Agent { socket }) => {
                self.field(
                    form,
                    key::CONNECTIONS_SSH_AGENT_SOCKET_OPTIONAL,
                    socket.map(|p| p.display().to_string()).unwrap_or_default(),
                    cx,
                );
            }
            _ => {}
        }
    }

    fn jump_hosts(&mut self, form: &ProfileForm, jumps: Vec<SshJumpHost>, cx: &App) {
        if form.jump_hosts(cx).is_ok_and(|old| old == jumps) {
            return;
        }
        let label = key::CONNECTIONS_JUMP_HOSTS_COMMA_SEPARATED;
        let addresses = jumps
            .iter()
            .map(SshJumpHost::address)
            .collect::<Vec<_>>()
            .join(", ");
        if form.fields.get(label, cx) == addresses {
            self.confirm = true;
            self.summary
                .push(tr(key::CONNECTIONS_SSH_IMPORT_JUMP_AUTH).to_owned());
        } else {
            self.field(form, label, addresses, cx);
        }
        self.jumps = Some(jumps);
    }

    fn merge_forwards(
        &mut self,
        form: &ProfileForm,
        incoming: Vec<PortForward>,
    ) -> rustterm::config::Result<()> {
        if incoming.is_empty() {
            return Ok(());
        }
        let mut merged = form.forwards.clone();
        for rule in incoming {
            let previous = merged.iter_mut().find(|old| {
                (old.kind == ForwardKind::Remote) == (rule.kind == ForwardKind::Remote)
                    && old.bind_port == rule.bind_port
                    && normalize_host(&old.bind_host).ok() == normalize_host(&rule.bind_host).ok()
            });
            let label = key::CONNECTIONS_SSH_PORT_FORWARDING;
            if let Some(old) = previous {
                if (old.kind, &old.destination_host, old.destination_port)
                    == (rule.kind, &rule.destination_host, rule.destination_port)
                {
                    continue;
                }
                self.confirm = true;
                self.describe(label, &old.description(), &rule.description());
                old.kind = rule.kind;
                old.destination_host = rule.destination_host;
                old.destination_port = rule.destination_port;
            } else {
                self.describe(label, "", &rule.description());
                merged.push(rule);
            }
        }
        if merged != form.forwards {
            let settings = rustterm::session::ForwardSettings {
                rules: merged,
                automatic: form.auto_forward.clone(),
            };
            settings.validate()?;
            self.forwards = Some(settings.rules);
        }
        Ok(())
    }

    fn apply(self, form: &mut ProfileForm, cx: &mut Context<ProfileForm>) {
        if self.reset_credential {
            form.credentials.reset(cx);
        }
        if let Some(auth) = self.auth {
            form.managed.close_actions();
            if auth == SshAuthentication::PrivateKey {
                form.managed.id = None;
            }
            form.ssh_auth = auth;
        }
        for (label, value) in self.fields {
            form.fields
                .field(label)
                .update(cx, |input, cx| input.replace_value(&value, cx));
        }
        if let Some(jumps) = self.jumps {
            form.imported_jumps = Some(jumps);
        }
        if let Some(forwards) = self.forwards {
            form.forwards = forwards;
        }
    }
}
