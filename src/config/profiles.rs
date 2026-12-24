use super::{
    AuthMethod, CredentialRef, DatabaseConfig, ElasticsearchConfig, LocalConfig, PveConfig,
    RdpConfig, RedisConfig, SqlConfig, SqlEngine, SqliteConfig, SshConfig, TelnetConfig,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub id: Uuid,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<Uuid>,
}

impl Group {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            parent: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub id: Uuid,
    pub name: String,
    pub group: Option<Uuid>,
    /// The session receives a resolved snapshot. On disk only the gateway ID is stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vpn_profile: Option<Uuid>,
    pub connection: Connection,
}

impl Profile {
    /// Vault entries owned or shared by this connection and its gateway.
    pub fn credential_references(&self) -> impl Iterator<Item = CredentialRef> {
        self.connection
            .credential_ref()
            .into_iter()
            .chain(
                self.connection
                    .vpn_gateway()
                    .and_then(|gateway| gateway.credential()),
            )
            .chain(
                self.connection
                    .rdp_gateway_account()
                    .and_then(|account| account.credential),
            )
    }

    pub fn pve(name: impl Into<String>, config: PveConfig) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            group: None,
            vpn_profile: None,
            connection: Connection::Pve(config),
        }
    }
    pub fn elasticsearch(name: impl Into<String>, config: ElasticsearchConfig) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            group: None,
            vpn_profile: None,
            connection: Connection::Elasticsearch(config),
        }
    }
    pub fn local(name: impl Into<String>, config: LocalConfig) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            group: None,
            vpn_profile: None,
            connection: Connection::Local(config),
        }
    }
    pub fn ssh(name: impl Into<String>, config: SshConfig) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            group: None,
            vpn_profile: None,
            connection: Connection::Ssh(config),
        }
    }
    pub fn telnet(name: impl Into<String>, config: TelnetConfig) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            group: None,
            vpn_profile: None,
            connection: Connection::Telnet(config),
        }
    }
    pub fn redis(name: impl Into<String>, config: RedisConfig) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            group: None,
            vpn_profile: None,
            connection: Connection::Redis(config),
        }
    }
    pub fn rdp(name: impl Into<String>, config: RdpConfig) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            group: None,
            vpn_profile: None,
            connection: Connection::Rdp(Box::new(config)),
        }
    }
    pub fn clickhouse(name: impl Into<String>, config: SqlConfig) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            group: None,
            vpn_profile: None,
            connection: Connection::ClickHouse(config),
        }
    }
    pub fn mysql(name: impl Into<String>, config: SqlConfig) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            group: None,
            vpn_profile: None,
            connection: Connection::Mysql(config),
        }
    }
    pub fn postgres(name: impl Into<String>, config: SqlConfig) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            group: None,
            vpn_profile: None,
            connection: Connection::Postgres(config),
        }
    }
    pub fn sqlite(name: impl Into<String>, config: SqliteConfig) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            group: None,
            vpn_profile: None,
            connection: Connection::Sqlite(config),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    content = "options",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Connection {
    Local(LocalConfig),
    Ssh(SshConfig),
    Telnet(TelnetConfig),
    Redis(RedisConfig),
    Elasticsearch(ElasticsearchConfig),
    Pve(PveConfig),
    Mysql(SqlConfig),
    #[serde(rename = "clickhouse")]
    ClickHouse(SqlConfig),
    Postgres(SqlConfig),
    Sqlite(SqliteConfig),
    Rdp(Box<RdpConfig>),
}

impl Connection {
    /// Whether a running session still represents this saved destination.
    /// A referenced SSH route must also match the route used at launch.
    pub fn same_session_target(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Local(a), Self::Local(b)) => a == b,
            (Self::Ssh(a), Self::Ssh(b)) => a.same_auth_identity(b),
            (Self::Telnet(a), Self::Telnet(b)) => {
                a.host == b.host
                    && a.port == b.port
                    && a.ssh_profile == b.ssh_profile
                    && super::VpnGateway::same_route(a.vpn.as_ref(), b.vpn.as_ref())
            }
            (Self::Rdp(a), Self::Rdp(b)) => a.same_auth_identity(b) && a.remote_app == b.remote_app,
            (Self::Mysql(a), Self::Mysql(b))
            | (Self::Postgres(a), Self::Postgres(b))
            | (Self::ClickHouse(a), Self::ClickHouse(b)) => a.same_auth_identity(b),
            (Self::Sqlite(a), Self::Sqlite(b)) => a.path == b.path && a.read_only == b.read_only,
            (Self::Redis(a), Self::Redis(b)) => a.same_auth_identity(b) && a.database == b.database,
            (Self::Elasticsearch(a), Self::Elasticsearch(b)) => a.same_auth_identity(b),
            (Self::Pve(a), Self::Pve(b)) => a.same_auth_identity(b),
            _ => false,
        }
    }

    pub fn credential_ref(&self) -> Option<CredentialRef> {
        match self {
            Self::Ssh(config) => match &config.auth {
                AuthMethod::Password { credential } => *credential,
                AuthMethod::PrivateKey { passphrase, .. }
                | AuthMethod::ManagedKey { passphrase, .. } => *passphrase,
                AuthMethod::Agent { .. }
                | AuthMethod::KeyboardInteractive
                | AuthMethod::UnboundPrivateKey => None,
            },
            Self::Redis(config) => config.credential,
            Self::Elasticsearch(config) => config.credential,
            Self::Pve(config) => config.credential,
            Self::Mysql(config) | Self::Postgres(config) | Self::ClickHouse(config) => {
                config.credential
            }
            Self::Rdp(config) => config.credential,
            Self::Local(_) | Self::Telnet(_) | Self::Sqlite(_) => None,
        }
    }

    pub fn set_credential(&mut self, reference: Option<CredentialRef>) -> bool {
        let slot = match self {
            Self::Ssh(config) => match &mut config.auth {
                AuthMethod::Password { credential } => credential,
                AuthMethod::PrivateKey { passphrase, .. }
                | AuthMethod::ManagedKey { passphrase, .. } => passphrase,
                AuthMethod::Agent { .. }
                | AuthMethod::KeyboardInteractive
                | AuthMethod::UnboundPrivateKey => return false,
            },
            Self::Redis(config) => &mut config.credential,
            Self::Elasticsearch(config) => &mut config.credential,
            Self::Pve(config) => &mut config.credential,
            Self::Mysql(config) | Self::Postgres(config) | Self::ClickHouse(config) => {
                &mut config.credential
            }
            Self::Rdp(config) => &mut config.credential,
            Self::Local(_) | Self::Telnet(_) | Self::Sqlite(_) => return false,
        };
        *slot = reference;
        true
    }

    pub fn sql(&self) -> Option<(SqlEngine, &SqlConfig)> {
        match self {
            Self::Mysql(config) => Some((SqlEngine::Mysql, config)),
            Self::ClickHouse(config) => Some((SqlEngine::ClickHouse, config)),
            Self::Postgres(config) => Some((SqlEngine::Postgres, config)),
            _ => None,
        }
    }

    pub fn database(&self) -> Option<DatabaseConfig> {
        match self {
            Self::Mysql(config) => Some(DatabaseConfig::Mysql(config.clone())),
            Self::ClickHouse(config) => Some(DatabaseConfig::ClickHouse(config.clone())),
            Self::Postgres(config) => Some(DatabaseConfig::Postgres(config.clone())),
            Self::Sqlite(config) => Some(DatabaseConfig::Sqlite(config.clone())),
            _ => None,
        }
    }

    pub fn rdp_gateway_account(&self) -> Option<&super::RdpGatewayAccount> {
        match self {
            Self::Rdp(c) => c.gateway_account.as_deref(),
            _ => None,
        }
    }
    pub fn rdp_gateway_account_mut(&mut self) -> Option<&mut super::RdpGatewayAccount> {
        match self {
            Self::Rdp(c) => c.gateway_account.as_deref_mut(),
            _ => None,
        }
    }
    pub fn vpn_gateway(&self) -> Option<&super::VpnGateway> {
        match self {
            Self::Ssh(c) => c.vpn.as_ref(),
            Self::Rdp(c) => c.vpn.as_ref(),
            Self::Pve(c) => c.vpn.as_ref(),
            Self::Telnet(c) => c.vpn.as_ref(),
            Self::Redis(c) => c.vpn.as_ref(),
            Self::Elasticsearch(c) => c.vpn.as_ref(),
            Self::Mysql(c) | Self::Postgres(c) | Self::ClickHouse(c) => c.vpn.as_ref(),
            Self::Local(_) | Self::Sqlite(_) => None,
        }
    }

    pub fn vpn_gateway_mut(&mut self) -> Option<&mut super::VpnGateway> {
        self.vpn_slot()?.as_mut()
    }

    pub(super) fn vpn_slot(&mut self) -> Option<&mut Option<super::VpnGateway>> {
        match self {
            Self::Ssh(c) => Some(&mut c.vpn),
            Self::Rdp(c) => Some(&mut c.vpn),
            Self::Pve(c) => Some(&mut c.vpn),
            Self::Telnet(c) => Some(&mut c.vpn),
            Self::Redis(c) => Some(&mut c.vpn),
            Self::Elasticsearch(c) => Some(&mut c.vpn),
            Self::Mysql(c) | Self::Postgres(c) | Self::ClickHouse(c) => Some(&mut c.vpn),
            Self::Local(_) | Self::Sqlite(_) => None,
        }
    }

    pub fn ssh_profile(&self) -> Option<Uuid> {
        match self {
            Self::Rdp(config) => config.ssh_profile,
            Self::Telnet(config) => config.ssh_profile,
            Self::Redis(config) => config.ssh_profile,
            Self::Elasticsearch(config) => config.ssh_profile,
            Self::Pve(config) => config.ssh_profile,
            Self::Mysql(config) | Self::Postgres(config) | Self::ClickHouse(config) => {
                config.ssh_profile
            }
            _ => None,
        }
    }
}
