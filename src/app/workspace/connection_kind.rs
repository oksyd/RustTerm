use crate::app::route_labels::RouteLabels;
use crate::app::ui::Icon;
use gpui::{Div, TextOverflow, div, prelude::*};
use rustterm::config::{Connection, Profile};
use rustterm::i18n::{messages as key, tr};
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

pub(super) fn host(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn without_port(address: &str) -> &str {
    address
        .rsplit_once(':')
        .filter(|(_, port)| port.parse::<u16>().is_ok())
        .map_or(address, |(host, _)| host)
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

/// Keep userinfo, paths and query strings out of connection labels and comparisons.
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
    let address = target(connection);
    match connection {
        Connection::Ssh(c) if !c.username.is_empty() => {
            format!("{kind} · {}@{address}", c.username)
        }
        Connection::Rdp(c) if !c.username.is_empty() => {
            let username = match c.domain.as_deref().filter(|domain| !domain.is_empty()) {
                Some(domain) => format!("{domain}\\{}", c.username),
                None => c.username.clone(),
            };
            format!("{kind} · {username}@{address}")
        }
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
    let mut detail = describe(&profile.connection);
    if let Some(route) = routes.via(profile) {
        detail.push_str(" · ");
        detail.push_str(&rustterm::trf!(key::WORKSPACE_VIA_ROUTE, route = route));
    }
    detail
}

/// Both pickers keep partial matches, but Enter should prefer a complete destination.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ConnectionRank {
    Name,
    Address,
    Prefix,
    Substring,
    Detail,
}

impl ConnectionRank {
    pub(super) fn name(name: &str, query: &str) -> Self {
        if query.is_empty() {
            return Self::Detail;
        }
        let name = name.to_lowercase();
        if name == query {
            Self::Name
        } else if name.starts_with(query) {
            Self::Prefix
        } else if name.contains(query) {
            Self::Substring
        } else {
            Self::Detail
        }
    }

    pub(super) fn profile(profile: &Profile, query: &str) -> Self {
        let rank = Self::name(&profile.name, query);
        if query.is_empty() || rank == Self::Name {
            return rank;
        }
        let address = target(&profile.connection).to_lowercase();
        let host = without_port(&address);
        let bare = host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(host);
        if query.split_whitespace().any(|term| {
            let value = term.rsplit_once('@').map_or(term, |(_, endpoint)| endpoint);
            !value.is_empty() && (value == address || value == host || value == bare)
        }) {
            Self::Address
        } else {
            rank
        }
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
        Connection::Mysql(c) | Connection::Postgres(c) | Connection::ClickHouse(c) => {
            c.username.as_str()
        }
        Connection::Redis(c) => c.username.as_deref().unwrap_or_default(),
        Connection::Rdp(c) => c.domain.as_deref().unwrap_or_default(),
        _ => "",
    };
    let ungrouped = if profile.group.is_none() {
        tr(key::WORKSPACE_UNGROUPED)
    } else {
        ""
    };
    let text = format!("{name}\n{detail}\n{account}\n{ungrouped}").to_lowercase();
    if text.contains(query) {
        return true;
    }
    if !query.contains(char::is_whitespace) {
        return false;
    }
    query.split_whitespace().all(|word| {
        // In "Company A", the A must not match the middle of "Company B".
        if matches!(word.as_bytes(), [letter] if letter.is_ascii_alphabetic()) {
            text.split(|c: char| !c.is_alphanumeric())
                .any(|part| part == word)
        } else {
            text.contains(word)
        }
    })
}
