use crate::app::ui::Icon;
use rustterm::config::{Connection, ProxyProtocol, SqlEngine, VpnGateway};
use rustterm::i18n::{messages as key, tr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VpnKind {
    AnyConnect,
    WireGuard,
    Proxy(ProxyProtocol),
}

impl From<&VpnGateway> for VpnKind {
    fn from(gateway: &VpnGateway) -> Self {
        match gateway {
            VpnGateway::AnyConnect(_) => Self::AnyConnect,
            VpnGateway::WireGuard(_) => Self::WireGuard,
            VpnGateway::Proxy(proxy) => Self::Proxy(proxy.protocol),
        }
    }
}

impl VpnKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::AnyConnect => "CSTP",
            Self::WireGuard => "WireGuard",
            Self::Proxy(protocol) => protocol.name(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConnectionKind {
    Local,
    Ssh,
    Telnet,
    Rdp,
    Pve,
    Redis,
    Elasticsearch,
    Mysql,
    ClickHouse,
    Postgres,
    Sqlite,
}
impl ConnectionKind {
    pub const ALL: [Self; 11] = [
        Self::Ssh,
        Self::Rdp,
        Self::Pve,
        Self::Mysql,
        Self::Postgres,
        Self::Redis,
        Self::Elasticsearch,
        Self::ClickHouse,
        Self::Sqlite,
        Self::Telnet,
        Self::Local,
    ];

    pub fn of(connection: &Connection) -> Self {
        match connection {
            Connection::Local(_) => Self::Local,
            Connection::Ssh(_) => Self::Ssh,
            Connection::Telnet(_) => Self::Telnet,
            Connection::Rdp(_) => Self::Rdp,
            Connection::Redis(_) => Self::Redis,
            Connection::Elasticsearch(_) => Self::Elasticsearch,
            Connection::Pve(_) => Self::Pve,
            Connection::Mysql(_) => Self::Mysql,
            Connection::ClickHouse(_) => Self::ClickHouse,
            Connection::Postgres(_) => Self::Postgres,
            Connection::Sqlite(_) => Self::Sqlite,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Local => tr(key::WORKSPACE_LOCAL),
            Self::Ssh => "SSH",
            Self::Telnet => "Telnet",
            Self::Rdp => "RDP",
            Self::Redis => "Redis",
            Self::Elasticsearch => "Elasticsearch",
            Self::Pve => "Proxmox VE",
            Self::Mysql => SqlEngine::Mysql.label(),
            Self::ClickHouse => SqlEngine::ClickHouse.label(),
            Self::Postgres => SqlEngine::Postgres.label(),
            Self::Sqlite => SqlEngine::Sqlite.label(),
        }
    }

    pub fn add_title(self) -> &'static str {
        tr(match self {
            Self::Ssh => key::WORKSPACE_ADD_SSH_PROFILE,
            Self::Telnet => key::CONNECTIONS_ADD_TELNET_CONNECTION,
            Self::Local => key::WORKSPACE_ADD_LOCAL_PROFILE,
            Self::Redis => key::REDIS_ADD_REDIS_CONNECTION,
            Self::Pve => key::PVE_ADD_CONNECTION,
            Self::Elasticsearch => key::ES_ADD_CONNECTION,
            Self::Mysql => key::DATABASE_ADD_MYSQL_CONNECTION,
            Self::ClickHouse => key::DATABASE_ADD_CLICKHOUSE_CONNECTION,
            Self::Postgres => key::DATABASE_ADD_POSTGRESQL_CONNECTION,
            Self::Sqlite => key::DATABASE_ADD_SQLITE_DATABASE,
            Self::Rdp => key::RDP_ADD_RDP_CONNECTION,
        })
    }

    pub fn uses_network(self) -> bool {
        !matches!(self, Self::Local | Self::Sqlite)
    }

    pub fn icon(self) -> Icon {
        match self {
            Self::Local => Icon::Local,
            Self::Ssh => Icon::Ssh,
            Self::Telnet => Icon::Telnet,
            Self::Rdp => Icon::Desktop,
            Self::Redis => Icon::Redis,
            Self::Elasticsearch => Icon::Elasticsearch,
            Self::Pve => Icon::Pve,
            Self::Mysql => Icon::Mysql,
            Self::ClickHouse => Icon::ClickHouse,
            Self::Postgres => Icon::Postgres,
            Self::Sqlite => Icon::Sqlite,
        }
    }
}
