pub(super) use crate::app::route_labels::{ConnectionRank, host};
use crate::app::route_labels::{RouteLabels, matches_terms, without_port};
use crate::app::ui::Icon;
use gpui::{Div, TextOverflow, div, prelude::*};
use rustterm::config::{Connection, Profile, RedisTopology};
use rustterm::i18n::{messages as key, tr};
use std::borrow::Cow;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ConnectionKind {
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
            Self::Mysql => "MySQL",
            Self::ClickHouse => "ClickHouse",
            Self::Postgres => "PostgreSQL",
            Self::Sqlite => "SQLite",
        }
    }
    pub fn profile_kind(self) -> crate::app::forms::ProfileKind {
        use crate::app::forms::ProfileKind;
        match self {
            Self::Local => ProfileKind::Local,
            Self::Ssh => ProfileKind::Ssh,
            Self::Telnet => ProfileKind::Telnet,
            Self::Rdp => ProfileKind::Rdp,
            Self::Redis => ProfileKind::Redis,
            Self::Elasticsearch => ProfileKind::Elasticsearch,
            Self::Pve => ProfileKind::Pve,
            Self::Mysql => ProfileKind::Mysql,
            Self::ClickHouse => ProfileKind::ClickHouse,
            Self::Postgres => ProfileKind::Postgres,
            Self::Sqlite => ProfileKind::Sqlite,
        }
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

/// Reserve the port and let the text layout preserve both ends of a long host.
pub(super) fn address_label(mut address: String) -> Div {
    let end = without_port(&address).len();
    let port = (end < address.len()).then(|| address.split_off(end));
    let ellipsis = address.grapheme_indices(true).rev().nth(4).map_or_else(
        || "…".into(),
        |(at, _)| format!("…{}", &address[at..]).into(),
    );
    div()
        .flex()
        .min_w_0()
        .overflow_hidden()
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_overflow(TextOverflow::Truncate(ellipsis))
                .child(address),
        )
        .when_some(port, |row, port| {
            row.child(
                div()
                    .debug_selector(|| "connection-port".into())
                    .flex_shrink_0()
                    .child(port),
            )
        })
}

/// Keep compact addresses and host comparisons independent of URL paths and userinfo.
pub(super) fn display_authority(endpoint: &str) -> &str {
    endpoint
        .split_once("://")
        .map_or(endpoint, |(_, rest)| rest)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .rsplit('@')
        .next()
        .unwrap_or_default()
}

pub(super) fn target(connection: &Connection) -> String {
    match connection {
        Connection::Local(c) => c.shell.clone(),
        Connection::Ssh(c) => host(&c.host, c.port),
        Connection::Telnet(c) => host(&c.host, c.port),
        Connection::Rdp(c) => host(&c.host, c.port),
        Connection::Redis(c) => host(&c.host, c.port),
        Connection::Mysql(c) | Connection::ClickHouse(c) | Connection::Postgres(c) => {
            host(&c.host, c.port)
        }
        Connection::Sqlite(c) => c.path.display().to_string(),
        Connection::Pve(c) => c
            .url()
            .map(|url| url[url::Position::BeforeHost..url::Position::AfterPort].to_owned())
            .unwrap_or_default(),
        Connection::Elasticsearch(c) => display_authority(&c.endpoint).to_owned(),
    }
}

/// Include useful account or database context, keeping endpoint formatting common to every view.
pub(super) fn describe(connection: &Connection) -> String {
    let kind = ConnectionKind::of(connection).label();
    let address = match connection {
        Connection::Ssh(_) | Connection::Rdp(_) => login_address(connection, true),
        _ => target(connection),
    };
    match connection {
        Connection::Mysql(c) | Connection::Postgres(c) | Connection::ClickHouse(c)
            if !c.database.is_empty() =>
        {
            format!("{kind} · {address} / {}", c.database)
        }
        _ if address.is_empty() => kind.to_owned(),
        _ => format!("{kind} · {address}"),
    }
}

pub(super) fn describe_profile(profile: &Profile, routes: &RouteLabels<'_>) -> String {
    let mut detail = match &profile.connection {
        Connection::Mysql(_)
        | Connection::Postgres(_)
        | Connection::ClickHouse(_)
        | Connection::Redis(_)
        | Connection::Elasticsearch(_)
        | Connection::Pve(_) => super::auth_fields::identity(&profile.connection),
        connection => describe(connection),
    };
    if let Some(route) = routes.via(profile) {
        detail.push_str(" · ");
        detail.push_str(&rustterm::trf!(key::WORKSPACE_VIA_ROUTE, route = route));
    }
    detail
}

fn database_username(connection: &Connection) -> &str {
    match connection {
        Connection::Mysql(c) | Connection::Postgres(c) | Connection::ClickHouse(c) => &c.username,
        Connection::Redis(c) => c.username.as_deref().unwrap_or_default(),
        _ => "",
    }
}

pub(super) fn login_address(connection: &Connection, include_domain: bool) -> String {
    let address = target(connection);
    let user = match connection {
        Connection::Ssh(c) => c.username.as_str(),
        Connection::Rdp(c) if include_domain => {
            return crate::app::route_labels::rdp_login(c, address);
        }
        Connection::Rdp(c) => c.username.as_str(),
        Connection::Pve(c) => c.auth.identity(),
        Connection::Redis(c) if c.topology == RedisTopology::Sentinel => {
            c.sentinel_username.as_deref().unwrap_or_default()
        }
        Connection::Elasticsearch(c) if c.auth == rustterm::config::ElasticsearchAuth::Basic => {
            c.username.as_str()
        }
        other => database_username(other),
    };
    if user.is_empty() {
        return address;
    }
    format!("{user}@{address}")
}

impl ConnectionRank {
    pub(super) fn profile(profile: &Profile, query: &str) -> Self {
        let rank = Self::name(&profile.name, query);
        if query.is_empty() || rank == Self::Name {
            return rank;
        }
        let address = login_address(&profile.connection, query.contains('\\'));
        rank.with_address(&address, query)
    }
}

/// Match the labels users can see in either picker, including formatted IPv6 addresses.
/// Callers normalize the query once per search and keep their own ordering.
pub(super) fn matches_connection(query: &str, profile: &Profile, name: &str, detail: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    // Some account names are searchable but omitted from the compact description.
    let account = match &profile.connection {
        Connection::Rdp(c) => Cow::Borrowed(c.domain.as_deref().unwrap_or_default()),
        // URL-based profiles show the account and URL separately.
        Connection::Elasticsearch(_) | Connection::Pve(_) if query.contains('@') => {
            Cow::Owned(login_address(&profile.connection, true))
        }
        other => Cow::Borrowed(database_username(other)),
    };
    let ungrouped = if profile.group.is_none() {
        tr(key::WORKSPACE_UNGROUPED)
    } else {
        ""
    };
    let abbreviation = match profile.connection {
        Connection::Pve(_) => "pve",
        Connection::Elasticsearch(_) => "es",
        _ => "",
    };
    let text = format!("{name}\n{detail}\n{account}\n{ungrouped}\n{abbreviation}").to_lowercase();
    matches_terms(&text, query)
}
