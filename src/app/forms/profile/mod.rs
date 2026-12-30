use rustterm::i18n::Message;
use rustterm::i18n::messages as i18n_key;
mod credentials;
mod elasticsearch;
mod layout;
mod local;
mod managed_keys;
mod picker;
mod proxy;
mod pve;
mod pve_certificate;
mod rdp;
mod redis;
mod sql;
mod sqlite;
mod ssh;
#[cfg(test)]
mod tests;
mod tunnel;
mod validation;
mod vpn;
mod vpn_library;
mod wireguard;

pub use credentials::CredentialChange;

use self::ssh::SshAuthentication;
use super::{Fields, column, hint, input, parse_value};
use crate::app::{
    connection_kind::ConnectionKind,
    interaction::PromptGate,
    text_input::{TextInput, single_line},
    ui,
};
use gpui::{App, Context, Entity, FocusHandle, ScrollHandle, Subscription, Window, prelude::*, px};
use rustterm::config::{
    Connection, Group, Profile, SqlConfig, SqlEngine, SshJumpHost, TelnetConfig, Uuid,
};
use std::path::PathBuf;

pub(crate) enum ProfileSource {
    New(ConnectionKind),
    Edit(Box<Profile>),
}

impl From<ConnectionKind> for ProfileSource {
    fn from(kind: ConnectionKind) -> Self {
        Self::New(kind)
    }
}

impl From<Profile> for ProfileSource {
    fn from(profile: Profile) -> Self {
        Self::Edit(Box::new(profile))
    }
}

struct ArgumentRow {
    id: usize,
    value: Entity<TextInput>,
    original: String,
}
struct EnvironmentRow {
    id: usize,
    key: Entity<TextInput>,
    value: Entity<TextInput>,
    original_key: String,
    original_value: String,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ProfileDraft {
    name: String,
    group: Option<Uuid>,
    connection: ConnectionDraft,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ConnectionDraft {
    fields: Vec<String>,
    arguments: Vec<String>,
    environment: Vec<(String, String)>,
    ssh_auth: SshAuthentication,
    managed_id: Option<Uuid>,
    imported_jumps: Option<Vec<SshJumpHost>>,
    shell_integration: bool,
    production_protection: bool,
    forwards: Vec<rustterm::config::PortForward>,
    auto_forward: rustterm::config::ssh::AutoForwardConfig,
    forward_draft: Option<crate::app::port_editor::PortDraft>,
    database_tls: bool,
    es_auth: rustterm::config::ElasticsearchAuth,
    pve_auth: pve::AuthMode,
    sqlite_read_only: bool,
    redis_topology: rustterm::config::RedisTopology,
    ssh_profile: Option<Uuid>,
    vpn_kind: Option<vpn::VpnKind>,
    vpn_profile: Option<Uuid>,
    rdp: rdp::RdpFormState,
}

pub struct ProfileForm {
    pve_certificate: Option<Box<pve_certificate::DraftPin>>,
    pub(crate) test: Option<super::ProfileTest>,
    id: Uuid,
    pub original: Option<Profile>,
    pub kind: ConnectionKind,
    fields: Fields,
    groups: Vec<(Uuid, String)>,
    group: Option<Uuid>,
    group_focus: FocusHandle,
    picker: picker::Pickers,
    ssh_auth: SshAuthentication,
    managed: managed_keys::ManagedKeyFields,
    shell_integration: bool,
    production_protection: bool,
    forwards: Vec<rustterm::config::PortForward>,
    auto_forward: rustterm::config::ssh::AutoForwardConfig,
    forward_editor: Option<Entity<crate::app::port_editor::PortEditor>>,
    forward_subscription: Option<Subscription>,
    forward_error: Option<String>,
    database_tls: bool,
    es_auth: rustterm::config::ElasticsearchAuth,
    pve_auth: pve::AuthMode,
    sqlite_read_only: bool,
    sqlite_error: Option<Message>,
    sqlite_notice: Option<Message>,
    sqlite_creating: bool,
    redis_topology: rustterm::config::RedisTopology,
    rdp: rdp::RdpFormState,
    rdp_view: rdp::RdpFormView,
    ssh_profiles: Vec<Profile>,
    ssh_profile: Option<Uuid>,
    vpn_kind: Option<vpn::VpnKind>,
    library: vpn_library::Library,
    wireguard: wireguard::WireGuardDraft,
    vpn_password: Entity<TextInput>,
    vpn_password_cleared: bool,
    tunnel_focus: FocusHandle,
    advanced: bool,
    page_focus: [FocusHandle; 2],
    page_scroll: [ScrollHandle; 2],
    arguments: Vec<ArgumentRow>,
    environment: Vec<EnvironmentRow>,
    next_row: usize,
    initial: ProfileDraft,
    prompts: PromptGate,
    native_pending: bool,
    picker_error: Option<&'static str>,
    ssh_import_error: Option<Message>,
    imported_jumps: Option<Vec<SshJumpHost>>,
    credentials: credentials::CredentialEditor,
    input_subscriptions: Vec<Subscription>,
    default_port: Option<u16>,
    name_suggestion: String,
}
impl ProfileForm {
    pub fn new(
        source: ProfileSource,
        groups: Vec<Group>,
        profiles: Vec<Profile>,
        default_group: Option<Uuid>,
        prompts: PromptGate,
        cx: &mut Context<Self>,
    ) -> Self {
        let (profile, kind) = match source {
            ProfileSource::New(kind) => (None, kind),
            ProfileSource::Edit(profile) => {
                let kind = ConnectionKind::of(&profile.connection);
                (Some(*profile), kind)
            }
        };
        // The picker uses full paths in tree order so identically named projects
        // under different companies remain distinguishable.
        let groups = Group::tree(&groups)
            .into_iter()
            .map(|node| (node.group.id, node.path))
            .collect();
        let group = profile.as_ref().map_or(default_group, |p| p.group);
        let mut values = vec![(
            i18n_key::COMMON_NAME,
            profile.as_ref().map(|p| p.name.clone()).unwrap_or_default(),
        )];
        let mut arguments = Vec::new();
        let mut environment = Vec::new();
        let mut next_row = 0;
        let mut ssh_auth = SshAuthentication::Password;
        let shell_integration = profile
            .as_ref()
            .and_then(|profile| match &profile.connection {
                Connection::Ssh(config) => Some(config.shell_integration),
                _ => None,
            })
            .unwrap_or(true);
        let production_protection = profile.as_ref().is_some_and(|profile| {
            matches!(&profile.connection, Connection::Ssh(config) if config.production_protection)
        });
        let mut database_tls = false;
        let mut pve_auth = pve::AuthMode::default();
        let mut es_auth = rustterm::config::ElasticsearchAuth::None;
        let mut sqlite_read_only = true;
        let mut redis_topology = rustterm::config::RedisTopology::Standalone;
        let ssh_profile = profile.as_ref().and_then(|p| p.connection.ssh_profile());
        let vpn = profile.as_ref().and_then(|p| p.connection.vpn_gateway());
        let vpn_kind = vpn.map(vpn::VpnKind::from);
        let vpn_profile = profile.as_ref().and_then(|p| p.vpn_profile);
        if kind.uses_network() {
            vpn::initial_fields(vpn.filter(|_| vpn_profile.is_none()), &mut values);
        }
        let mut rdp = rdp::RdpFormState::default();
        match kind {
            ConnectionKind::Ssh => {
                ssh_auth = ssh::initial_fields(profile.as_ref(), &mut values);
            }
            ConnectionKind::Telnet => {
                let settings = profile
                    .as_ref()
                    .and_then(|profile| match &profile.connection {
                        Connection::Telnet(settings) => Some(settings.clone()),
                        _ => None,
                    })
                    .unwrap_or_default();
                values.extend([
                    (i18n_key::WORKSPACE_HOST, settings.host),
                    (i18n_key::WORKSPACE_PORT, settings.port.to_string()),
                    (
                        i18n_key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS,
                        settings.timeout_secs.to_string(),
                    ),
                ]);
            }
            ConnectionKind::Local => {
                let settings = profile
                    .as_ref()
                    .and_then(|p| match &p.connection {
                        Connection::Local(s) => Some(s.clone()),
                        _ => None,
                    })
                    .unwrap_or_default();
                values.extend([
                    (i18n_key::WORKSPACE_SHELL, settings.shell),
                    (
                        i18n_key::COMMON_WORKING_DIRECTORY,
                        settings
                            .cwd
                            .map(|p| p.display().to_string())
                            .unwrap_or_default(),
                    ),
                ]);
                for value in settings.args {
                    arguments.push(ArgumentRow {
                        id: next_row,
                        value: input(i18n_key::CONNECTIONS_ARGUMENT, &value, cx),
                        original: value,
                    });
                    next_row += 1;
                }
                for (key, value) in settings.env {
                    environment.push(EnvironmentRow {
                        id: next_row,
                        key: input(i18n_key::CONNECTIONS_VARIABLE_NAME, &key, cx),
                        value: input(i18n_key::CONNECTIONS_VALUE, &value, cx),
                        original_key: key,
                        original_value: value,
                    });
                    next_row += 1;
                }
            }
            ConnectionKind::Pve => pve_auth = pve::initial_fields(profile.as_ref(), &mut values),
            ConnectionKind::Elasticsearch => {
                es_auth = elasticsearch::initial_fields(profile.as_ref(), &mut values);
            }
            ConnectionKind::Redis => {
                let settings = profile
                    .as_ref()
                    .and_then(|profile| match &profile.connection {
                        Connection::Redis(settings) => Some(settings.clone()),
                        _ => None,
                    })
                    .unwrap_or_default();
                database_tls = settings.tls;
                redis_topology = settings.topology;
                values.extend([
                    (i18n_key::WORKSPACE_HOST, settings.host),
                    (
                        i18n_key::REDIS_ADDITIONAL_REDIS_NODES,
                        settings
                            .nodes
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", "),
                    ),
                    (
                        i18n_key::REDIS_SENTINEL_SERVICE_NAME,
                        settings.sentinel_service.unwrap_or_default(),
                    ),
                    (
                        i18n_key::REDIS_SENTINEL_USERNAME,
                        settings.sentinel_username.unwrap_or_default(),
                    ),
                    (i18n_key::WORKSPACE_PORT, settings.port.to_string()),
                    (
                        i18n_key::REDIS_ACL_USERNAME_OPTIONAL,
                        settings.username.unwrap_or_default(),
                    ),
                    (
                        i18n_key::REDIS_DATABASE_INDEX,
                        settings.database.to_string(),
                    ),
                    (
                        i18n_key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS,
                        settings.timeout_secs.to_string(),
                    ),
                ]);
            }
            ConnectionKind::Mysql | ConnectionKind::Postgres | ConnectionKind::ClickHouse => {
                let engine = if kind == ConnectionKind::Mysql {
                    SqlEngine::Mysql
                } else if kind == ConnectionKind::ClickHouse {
                    SqlEngine::ClickHouse
                } else {
                    SqlEngine::Postgres
                };
                let settings = profile
                    .as_ref()
                    .and_then(|profile| match (&profile.connection, engine) {
                        (Connection::Mysql(settings), SqlEngine::Mysql)
                        | (Connection::ClickHouse(settings), SqlEngine::ClickHouse)
                        | (Connection::Postgres(settings), SqlEngine::Postgres) => {
                            Some(settings.clone())
                        }
                        _ => None,
                    })
                    .unwrap_or_else(|| {
                        if kind == ConnectionKind::Mysql {
                            SqlConfig::mysql()
                        } else if kind == ConnectionKind::ClickHouse {
                            SqlConfig::clickhouse()
                        } else {
                            SqlConfig::postgres()
                        }
                    });
                database_tls = settings.tls;
                values.extend([
                    (i18n_key::WORKSPACE_HOST, settings.host),
                    (i18n_key::WORKSPACE_PORT, settings.port.to_string()),
                    (i18n_key::DATABASE_DATABASE_USERNAME, settings.username),
                    (i18n_key::DATABASE_DATABASE_NAME, settings.database),
                    (
                        i18n_key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS,
                        settings.timeout_secs.to_string(),
                    ),
                    (
                        i18n_key::DATABASE_QUERY_TIMEOUT_SECONDS,
                        settings.query_timeout_secs.to_string(),
                    ),
                ]);
            }
            ConnectionKind::Rdp => {
                rdp = rdp::initial_fields(profile.as_ref(), &mut values);
            }
            ConnectionKind::Sqlite => {
                let settings = profile
                    .as_ref()
                    .and_then(|profile| match &profile.connection {
                        Connection::Sqlite(settings) => Some(settings.clone()),
                        _ => None,
                    })
                    .unwrap_or_default();
                sqlite_read_only = settings.read_only;
                values.extend([
                    (
                        i18n_key::DATABASE_DATABASE_FILE,
                        settings.path.display().to_string(),
                    ),
                    (
                        i18n_key::DATABASE_QUERY_TIMEOUT_SECONDS,
                        settings.query_timeout_secs.to_string(),
                    ),
                ]);
            }
        }
        let ssh_config = profile
            .as_ref()
            .and_then(|p| match &p.connection {
                Connection::Ssh(ssh) => Some(ssh.clone()),
                _ => None,
            })
            .unwrap_or_default();
        let mut form = Self {
            pve_certificate: None,
            test: None,
            forwards: ssh_config.forwards,
            auto_forward: ssh_config.auto_forward,
            forward_editor: None,
            forward_subscription: None,
            forward_error: None,
            id: profile
                .as_ref()
                .map_or_else(Uuid::new_v4, |profile| profile.id),
            original: profile,
            kind,
            fields: Fields::new(values, cx),
            groups,
            group,
            group_focus: cx.focus_handle().tab_stop(true),
            picker: picker::Pickers::default(),
            managed: managed_keys::ManagedKeyFields::new(&ssh_config.auth),
            ssh_auth,
            shell_integration,
            production_protection,
            database_tls,
            es_auth,
            pve_auth,
            sqlite_read_only,
            sqlite_error: None,
            sqlite_notice: None,
            sqlite_creating: false,
            redis_topology,
            rdp_view: rdp::RdpFormView::new(&rdp, cx),
            rdp,
            ssh_profiles: profiles
                .into_iter()
                .filter(|profile| matches!(profile.connection, Connection::Ssh(_)))
                .collect(),
            ssh_profile,
            vpn_kind,
            library: vpn_library::Library::new(vpn_profile),
            wireguard: Default::default(),
            vpn_password: cx
                .new(|cx| TextInput::new(i18n_key::CONNECTIONS_CSTP_PASSWORD, true, cx)),
            vpn_password_cleared: false,
            tunnel_focus: cx.focus_handle().tab_stop(true),
            advanced: false,
            page_focus: std::array::from_fn(|_| cx.focus_handle()),
            page_scroll: std::array::from_fn(|_| ScrollHandle::new()),
            arguments,
            environment,
            next_row,
            initial: ProfileDraft::default(),
            prompts,
            native_pending: false,
            picker_error: None,
            ssh_import_error: None,
            imported_jumps: None,
            credentials: credentials::CredentialEditor::new(cx),
            input_subscriptions: Vec::new(),
            default_port: match kind {
                ConnectionKind::Ssh => Some(rustterm::config::SshConfig::default().port),
                ConnectionKind::Telnet => Some(TelnetConfig::default().port),
                ConnectionKind::Rdp => Some(rustterm::config::RdpConfig::default().port),
                ConnectionKind::Redis => Some(rustterm::config::RedisConfig::default().port),
                ConnectionKind::Mysql => Some(SqlConfig::mysql().port),
                ConnectionKind::Postgres => Some(SqlConfig::postgres().port),
                ConnectionKind::ClickHouse => Some(SqlConfig::clickhouse().port),
                ConnectionKind::Local
                | ConnectionKind::Sqlite
                | ConnectionKind::Elasticsearch
                | ConnectionKind::Pve => None,
            },
            name_suggestion: String::new(),
        };
        if kind.uses_network() {
            form.fields
                .field(i18n_key::CONNECTIONS_PROXY_ENDPOINT)
                .update(cx, |input, cx| {
                    input.set_placeholder(i18n_key::CONNECTIONS_PROXY_ADDRESS_EXAMPLE, cx)
                });
            form.fields
                .field(i18n_key::CONNECTIONS_PROXY_USERNAME)
                .update(cx, |input, cx| {
                    input.set_placeholder(i18n_key::CONNECTIONS_PROXY_ANONYMOUS, cx)
                });
        }
        if kind == ConnectionKind::Pve {
            form.fields
                .field(i18n_key::PVE_USERNAME)
                .update(cx, |input, cx| input.set_placeholder("root", cx));
            form.fields
                .field(i18n_key::PVE_TOKEN_ID)
                .update(cx, |input, cx| {
                    input.set_placeholder("user@realm!token", cx)
                });
        }
        // Parent summaries and the suggested name follow edits without changing
        // the stored draft or overwriting a name supplied by the user.
        for (field, input) in &form.fields.0 {
            let label = *field;
            if label == i18n_key::WORKSPACE_HOST {
                input.update(cx, |input, cx| {
                    input.set_placeholder(i18n_key::CONNECTIONS_HOST_EXAMPLE, cx)
                });
            }
            form.input_subscriptions
                .push(cx.subscribe(input, move |this, _, event, cx| {
                    if matches!(event, crate::app::text_input::InputEvent::Changed) {
                        if matches!(
                            label,
                            i18n_key::WORKSPACE_HOST
                                | i18n_key::WORKSPACE_PORT
                                | i18n_key::WORKSPACE_USERNAME
                        ) {
                            this.ssh_import_error = None;
                        }
                        if label == i18n_key::DATABASE_DATABASE_FILE {
                            this.sqlite_error = None;
                            this.sqlite_notice = None;
                        }
                        if vpn::PROXY_FIELDS.contains(&label) {
                            this.clear_vpn_password(cx);
                        }
                        #[cfg(feature = "rdp-enterprise")]
                        if matches!(label, i18n_key::RDP_GATEWAY | i18n_key::RDP_GATEWAY_USER)
                            || label == i18n_key::RDP_KDC && this.rdp.gateway_uses_kdc()
                        {
                            this.clear_gateway_password(cx);
                        }
                        cx.notify();
                    }
                }));
        }
        form.initial = form.draft(cx);
        form
    }

    fn draft(&self, cx: &App) -> ProfileDraft {
        ProfileDraft {
            name: self.fields.get(i18n_key::COMMON_NAME, cx),
            group: self.group,
            connection: self.connection_draft(cx),
        }
    }

    fn connection_draft(&self, cx: &App) -> ConnectionDraft {
        ConnectionDraft {
            fields: self
                .fields
                .0
                .iter()
                .filter(|(key, _)| *key != i18n_key::COMMON_NAME)
                .map(|(_, field)| field.read(cx).value().to_owned())
                .collect(),
            arguments: self
                .arguments
                .iter()
                .map(|row| row.value.read(cx).value().to_owned())
                .collect(),
            environment: self
                .environment
                .iter()
                .map(|row| {
                    (
                        row.key.read(cx).value().to_owned(),
                        row.value.read(cx).value().to_owned(),
                    )
                })
                .collect(),
            ssh_auth: self.ssh_auth,
            managed_id: self.managed.id,
            imported_jumps: self.imported_jumps.clone(),
            shell_integration: self.shell_integration,
            production_protection: self.production_protection,
            forwards: self.forwards.clone(),
            auto_forward: self.auto_forward.clone(),
            forward_draft: self
                .forward_editor
                .as_ref()
                .and_then(|editor| editor.read(cx).draft(cx)),
            database_tls: self.database_tls,
            es_auth: self.es_auth,
            pve_auth: self.pve_auth,
            sqlite_read_only: self.sqlite_read_only,
            redis_topology: self.redis_topology,
            ssh_profile: self.ssh_profile,
            vpn_kind: self.vpn_kind,
            vpn_profile: self.library.selected,
            rdp: self.rdp.clone(),
        }
    }

    pub fn is_dirty(&self, cx: &App) -> bool {
        self.rdp.imported
            || self.draft(cx) != self.initial
            || self.pve_certificate.is_some()
            || self.credentials_changed(cx)
    }

    // Renaming and regrouping a profile do not change the running desktop.
    pub fn has_desktop_edits(&self, cx: &App) -> bool {
        self.kind == ConnectionKind::Rdp
            && (self.connection_draft(cx) != self.initial.connection
                || self.credentials_changed(cx))
    }

    fn credentials_changed(&self, cx: &App) -> bool {
        #[cfg(feature = "rdp-enterprise")]
        if self.rdg_password_enabled(cx)
            && (self.rdp_view.gateway_password_cleared
                || !self.rdp_view.gateway_password.read(cx).value().is_empty())
        {
            return true;
        }
        self.credential_dirty(cx)
            || !matches!(self.wireguard, wireguard::WireGuardDraft::Unchanged)
            || (self.gateway_password_visible(cx)
                && (self.vpn_password_cleared || !self.vpn_password.read(cx).value().is_empty()))
    }

    pub fn id(&self) -> Uuid {
        self.id
    }

    fn host_text<'a>(&'a self, cx: &'a App) -> &'a str {
        self.fields
            .field(i18n_key::WORKSPACE_HOST)
            .read(cx)
            .value()
            .trim()
    }

    // The delimiter determines the layout even while the port is incomplete.
    // A bare IPv6 address keeps the separate port and its original edit history.
    fn has_inline_port(&self, cx: &App) -> bool {
        self.host_text(cx)
            .rsplit_once(':')
            .is_some_and(|(host, _)| host.ends_with(']') || !host.contains(':'))
    }

    fn inline_endpoint(&self, cx: &App) -> Option<(String, u16)> {
        rustterm::config::parse_host_port(self.host_text(cx))
    }

    fn host_and_port(&self, cx: &App) -> anyhow::Result<(String, u16)> {
        if self.has_inline_port(cx) {
            return self.inline_endpoint(cx).ok_or_else(|| {
                super::field_error(
                    i18n_key::WORKSPACE_HOST,
                    Message::new(i18n_key::CONNECTIONS_INVALID_HOST_ADDRESS),
                )
            });
        }
        let port: std::num::NonZeroU16 = parse_value(
            i18n_key::WORKSPACE_PORT,
            self.fields.field(i18n_key::WORKSPACE_PORT).read(cx).value(),
        )?;
        Ok((self.host_text(cx).to_owned(), port.get()))
    }

    pub fn profile(&self, current_profiles: &[Profile], cx: &App) -> anyhow::Result<Profile> {
        if let Some(message) = self.pending_forward_hint() {
            return Err(super::field_error(
                i18n_key::CONNECTIONS_PORT_FORWARDS_SEMICOLON_SEPARATED,
                message,
            ));
        }
        self.draft_profile(current_profiles, cx)
    }

    // An unfinished rule blocks submission, but does not change the SSH identity.
    fn draft_profile(&self, current_profiles: &[Profile], cx: &App) -> anyhow::Result<Profile> {
        let get = |key| self.fields.get(key, cx);
        let name = self.profile_name(cx);
        if self.ssh_profile.is_some_and(|id| {
            !current_profiles
                .iter()
                .any(|p| p.id == id && matches!(p.connection, Connection::Ssh(_)))
        }) {
            anyhow::bail!(rustterm::i18n::tr(i18n_key::CONNECTIONS_INVALID_SSH_ROUTE));
        }
        let connection = match self.kind {
            ConnectionKind::Ssh => Connection::Ssh(self.ssh_config(current_profiles, cx)?),
            ConnectionKind::Telnet => {
                let (host, port) = self.host_and_port(cx)?;
                let config = TelnetConfig {
                    ssh_profile: self.ssh_profile,
                    vpn: self.vpn_config(current_profiles, cx)?,
                    host,
                    port,
                    timeout_secs: parse_value(
                        i18n_key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS,
                        &get(i18n_key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS),
                    )?,
                };
                config.validate()?;
                Connection::Telnet(config)
            }
            ConnectionKind::Local => Connection::Local(self.local_config(cx)?),
            ConnectionKind::Pve => Connection::Pve(self.pve_config(current_profiles, cx)?),
            ConnectionKind::Elasticsearch => {
                Connection::Elasticsearch(self.elasticsearch_config(current_profiles, cx)?)
            }
            ConnectionKind::Redis => Connection::Redis(self.redis_config(current_profiles, cx)?),
            ConnectionKind::ClickHouse => Connection::ClickHouse(self.sql_config(
                SqlEngine::ClickHouse,
                current_profiles,
                cx,
            )?),
            ConnectionKind::Mysql => {
                Connection::Mysql(self.sql_config(SqlEngine::Mysql, current_profiles, cx)?)
            }
            ConnectionKind::Postgres => {
                Connection::Postgres(self.sql_config(SqlEngine::Postgres, current_profiles, cx)?)
            }
            ConnectionKind::Sqlite => Connection::Sqlite(self.sqlite_config(cx)?),
            ConnectionKind::Rdp => {
                Connection::Rdp(Box::new(self.rdp_config(current_profiles, cx)?))
            }
        };
        Ok(Profile {
            vpn_profile: self.library.selected,
            id: self.id,
            name,
            group: self.group,
            connection,
        })
    }
}

impl Render for ProfileForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh_name_suggestion(cx);
        let compact = crate::app::window_frame::WindowFrame::new(window)
            .content_size(window.viewport_size())
            .width
            < px(720.);
        let content = if self.editing_vpn() {
            self.vpn_editor_body(cx)
        } else if self.kind == ConnectionKind::Rdp {
            self.rdp_body(compact, cx)
        } else {
            self.standard_pages(compact, cx)
        };
        self.with_picker(content, window, cx)
    }
}

impl ProfileForm {
    pub fn scroll_handle(&self) -> ScrollHandle {
        if let Some(scroll) = self.vpn_editor_scroll() {
            scroll
        } else if self.kind == ConnectionKind::Rdp {
            self.rdp_view.page_scroll()
        } else {
            self.page_scroll[usize::from(self.advanced)].clone()
        }
    }

    fn standard_pages(&self, compact: bool, cx: &mut Context<Self>) -> gpui::AnyElement {
        let body = if self.advanced {
            match self.kind {
                ConnectionKind::Ssh => self.ssh_advanced(cx),
                ConnectionKind::Local => self.local_body(cx),
                _ => self.network_options(cx),
            }
        } else {
            column().gap(px(16.)).child(match self.kind {
                ConnectionKind::Local => self.local_body(cx),
                ConnectionKind::Ssh => self.ssh_body(cx),
                ConnectionKind::Telnet => column().child(self.host_port(cx))
                    .child(hint(i18n_key::CONNECTIONS_TELNET_IS_UNENCRYPTED_ENTER_LOGIN_CREDENTIALS_IN_THE_TERMINAL_WHEN))
                    .into_any_element(),
                ConnectionKind::Pve => self.pve_body(cx),
                ConnectionKind::Redis => self.redis_body(cx),
                ConnectionKind::Elasticsearch => self.elasticsearch_body(cx),
                ConnectionKind::Mysql | ConnectionKind::Postgres | ConnectionKind::ClickHouse => self.sql_body(cx),
                ConnectionKind::Sqlite => self.sqlite_body(cx),
                ConnectionKind::Rdp => self.rdp_body(compact, cx),
            }).child(self.profile_details(cx)).into_any_element()
        };
        let navigation = ui::preferences_navigation(compact).children(
            [false, true].into_iter().map(|advanced| {
                let label = self.page_label(advanced);
                ui::preferences_item(
                    ("profile-section", usize::from(advanced)),
                    rustterm::i18n::tr(label),
                    if advanced {
                        ui::Icon::Settings
                    } else {
                        self.kind.icon()
                    },
                    self.advanced == advanced,
                    compact,
                )
                .debug_selector(move || label.into())
                .track_focus(
                    &self.page_focus[usize::from(advanced)]
                        .clone()
                        .tab_stop(self.advanced == advanced),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.select_page(advanced, window, cx);
                }))
                .on_key_down(cx.listener(
                    move |this, event: &gpui::KeyDownEvent, window, cx| {
                        if event.keystroke.modifiers.modified() {
                            return;
                        }
                        let next = match event.keystroke.key.as_str() {
                            "left" | "right" | "up" | "down" => !advanced,
                            "home" => false,
                            "end" => true,
                            _ => return,
                        };
                        this.select_page(next, window, cx);
                        window.prevent_default();
                        cx.stop_propagation();
                    },
                ))
            }),
        );
        ui::preferences_layout(
            navigation,
            ("profile-content", usize::from(self.advanced)),
            rustterm::i18n::tr(self.page_label(self.advanced)),
            body,
            self.scroll_handle(),
            compact,
        )
        .into_any_element()
    }
}

// Keep the original bytes when the single-line editor's value hasn't changed.
fn preserve_text(text: &str, original: &str) -> String {
    if text == single_line(original) {
        original.to_owned()
    } else {
        text.to_owned()
    }
}

fn preserved_path(text: &str, original: Option<&PathBuf>) -> PathBuf {
    original
        .filter(|path| single_line(&path.to_string_lossy()) == text)
        .cloned()
        .unwrap_or_else(|| text.into())
}
