use crate::app::connection_kind::ConnectionKind;
use crate::app::pane::Pane;
use crate::app::route_labels::{
    ConnectionQuery, DestinationRank, RouteLabels, connection_query, database_address,
    matches_authority, matches_ssh_target, matches_terms, redis_uri, ssh_login, without_port,
};
pub(super) use crate::app::route_labels::{ConnectionRank, host};
use gpui::{Div, SharedString, TextOverflow, div, prelude::*};
use rustterm::config::{Connection, Profile, RedisTopology, Uuid};
use rustterm::i18n::{messages as key, tr};
use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::HashMap;
use unicode_segmentation::UnicodeSegmentation;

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

/// Shared by the sidebar and all pickers. The workspace discards these
/// display labels with the saved configuration, independently of any query.
#[derive(Default)]
pub(super) struct SavedLabels(HashMap<Uuid, SavedLabel>);

impl SavedLabels {
    pub(super) fn get(
        &mut self,
        profile: &Profile,
        group: Option<&str>,
        routes: &RouteLabels<'_>,
    ) -> &SavedLabel {
        self.0
            .entry(profile.id)
            .or_insert_with(|| SavedLabel::new(profile, group, routes))
    }
}

pub(super) struct SavedLabel {
    pub name: SharedString,
    pub detail: SharedString,
    text: OnceCell<String>,
}

impl SavedLabel {
    pub(super) fn new(profile: &Profile, group: Option<&str>, routes: &RouteLabels<'_>) -> Self {
        let mut detail = describe_profile(profile, routes);
        if let Some(path) = group {
            detail.push_str(" · ");
            detail.push_str(path);
        }
        Self {
            name: profile.name.clone().into(),
            detail: detail.into(),
            text: OnceCell::new(),
        }
    }

    pub(super) fn matches(&self, profile: &Profile, query: &str) -> bool {
        if query.is_empty() {
            return true;
        }
        // A URI matches a specific destination. Web accounts are searchable
        // as user@host only when the query explicitly asks for a login.
        if query.contains("://") || query.contains('@') {
            return matches_connection(query, profile, &self.name, &self.detail);
        }
        let text = self
            .text
            .get_or_init(|| connection_text(profile, &self.name, &self.detail, false));
        matches_terms(text, query)
    }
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
    pub(super) fn profile(profile: &Profile, search: &ConnectionQuery) -> Self {
        Self::name(&profile.name, &search.text).with_connection(&profile.connection, search)
    }

    pub(super) fn with_connection(self, connection: &Connection, search: &ConnectionQuery) -> Self {
        let query = search.text.as_str();
        if query.contains("://")
            && let Some(endpoint) = web_endpoint(connection)
        {
            return self.with_web_endpoint(&endpoint, search);
        }
        if query.is_empty() || self == Self::Name {
            return self;
        }
        let rank = match connection {
            Connection::Mysql(sql) | Connection::Postgres(sql) | Connection::ClickHouse(sql) => {
                self.with_session_details([sql.database.as_str()], query)
            }
            Connection::Redis(redis) => {
                self.with_session_details([redis.database.to_string().as_str()], query)
            }
            _ => self,
        };
        let address = login_address(connection, query.contains('\\'));
        rank.with_address(&address, search)
    }

    fn with_web_endpoint(self, endpoint: &str, search: &ConnectionQuery) -> Self {
        // Hosts ignore case, but the path can identify a different tenant.
        let short = endpoint.strip_suffix('/');
        if search.key() == endpoint || short == Some(search.key()) {
            return Self::Endpoint;
        }
        self.with_session_details(std::iter::once(endpoint).chain(short), &search.text)
    }
}

pub(super) fn web_endpoint(connection: &Connection) -> Option<String> {
    match connection {
        Connection::Elasticsearch(es) => es.url(),
        Connection::Pve(pve) => pve.url(),
        _ => return None,
    }
    .ok()
    .map(String::from)
}

pub(super) type SessionMatch = (bool, DestinationRank);

/// The saved target stays bound to the configured database for change detection.
/// Only the session label and its search results follow the selected database.
#[derive(Clone, Default, PartialEq, Eq)]
pub(super) enum SessionDatabase {
    #[default]
    Configured,
    Sql(String),
    Redis(u32),
}

impl SessionDatabase {
    pub(super) fn selected(pane: &Pane, connection: &Connection, cx: &gpui::App) -> Self {
        if let Connection::Redis(config) = connection {
            let db = match pane {
                Pane::Redis(view) => view.read(cx).database(),
                Pane::Pending(view) => view.read(cx).position.redis_database(config),
                _ => return Self::Configured,
            };
            if db != config.database {
                return Self::Redis(db);
            }
        } else if let Some((_, config)) = connection.sql() {
            let db = match pane {
                Pane::Database(view) => Some(view.read(cx).database()),
                Pane::Pending(view) => view.read(cx).position.sql_database.as_deref(),
                _ => None,
            };
            if let Some(name) = db.filter(|name| *name != config.database) {
                return Self::Sql(name.to_owned());
            }
        }
        Self::Configured
    }

    pub(super) fn display<'a>(&self, profile: &'a Profile) -> Cow<'a, Profile> {
        if *self == Self::Configured {
            return Cow::Borrowed(profile);
        }
        let mut display = profile.clone();
        match (&mut display.connection, self) {
            (Connection::Redis(config), Self::Redis(db)) => config.database = *db,
            (
                Connection::Mysql(config)
                | Connection::Postgres(config)
                | Connection::ClickHouse(config),
                Self::Sql(name),
            ) => config.database.clone_from(name),
            _ => {}
        }
        Cow::Owned(display)
    }
}

/// Accept a pasted directory with its final slash. Keep the slash for other
/// rows so that a search for /srv/build/ cannot also match /srv/build-old.
pub(super) fn session_query<'q>(query: &'q str, directory: Option<&str>) -> Cow<'q, str> {
    let Some(path) = directory else {
        return Cow::Borrowed(query);
    };
    let separator = if path.starts_with('/') { '/' } else { '\\' };
    if path.ends_with(separator) || !query.contains(separator) {
        return Cow::Borrowed(query);
    }
    let path = path.to_lowercase();
    if let Some((before, after)) = query.split_once(&format!("{path}{separator}"))
        && (before.is_empty() || before.ends_with(char::is_whitespace))
        && (after.is_empty() || after.starts_with(char::is_whitespace))
    {
        return Cow::Owned(format!("{before}{path}{after}"));
    }
    Cow::Borrowed(query)
}

/// Searchable address at the time a session was shown. Closed tabs need no profile copy.
pub(super) enum SessionAddress {
    Ssh(String),
    Rdp(String),
    Telnet(String),
    Database { login: String, uri: String },
    Web { login: String, endpoint: String },
    Other(String),
}

impl SessionAddress {
    pub(super) fn new(connection: &Connection) -> Self {
        match connection {
            Connection::Ssh(ssh) => Self::Ssh(ssh_login(ssh)),
            Connection::Rdp(_) => Self::Rdp(login_address(connection, true)),
            Connection::Telnet(_) => Self::Telnet(target(connection)),
            Connection::Redis(redis) => Self::Database {
                login: login_address(connection, true),
                uri: redis_uri(redis, redis.database),
            },
            Connection::Sqlite(_) => Self::Other(target(connection)),
            _ if let Some(db) = connection.database() => Self::Database {
                login: login_address(connection, true),
                uri: database_address(&db),
            },
            _ if let Some(endpoint) = web_endpoint(connection) => Self::Web {
                login: login_address(connection, true),
                endpoint,
            },
            _ => Self::Other(login_address(connection, true)),
        }
    }

    pub(super) fn rank(&self, rank: ConnectionRank, search: &ConnectionQuery) -> ConnectionRank {
        let login = match self {
            Self::Web { endpoint, .. } if search.text.contains("://") => {
                return rank.with_web_endpoint(endpoint, search);
            }
            Self::Ssh(login)
            | Self::Rdp(login)
            | Self::Telnet(login)
            | Self::Web { login, .. }
            | Self::Database { login, .. }
            | Self::Other(login) => login,
        };
        rank.with_address(login, search)
    }

    // Only session URIs require a strict destination. Web URLs remain searchable as text.
    pub(super) fn matches_uri(&self, query: &str) -> Option<bool> {
        let (scheme, authority) = query.split_once("://")?;
        Some(match (scheme, self) {
            ("ssh", Self::Ssh(login)) => matches_ssh_target(login, authority),
            ("rdp", Self::Rdp(login)) => {
                matches_authority(&login.to_lowercase(), authority, ":3389")
            }
            ("telnet", Self::Telnet(address)) => {
                matches_authority(&address.to_lowercase(), authority, ":23")
            }
            ("redis" | "rediss", Self::Database { uri, .. }) => {
                // An endpoint alone finds all its databases. A database path is exact.
                let uri = connection_query(uri);
                let query = query.strip_suffix('/').unwrap_or(query);
                uri == query
                    || uri
                        .strip_prefix(query)
                        .is_some_and(|tail| tail.starts_with('/'))
            }
            (_, Self::Database { uri, .. }) => connection_query(uri) == query,
            ("ssh" | "rdp" | "telnet" | "redis" | "rediss" | "mysql" | "postgresql", _) => false,
            _ => return None,
        })
    }
}

/// Match the labels users can see in either picker, including formatted IPv6 addresses.
/// Callers normalize the query once per search and keep their own ordering.
pub(super) fn matches_connection(query: &str, profile: &Profile, name: &str, detail: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    if query.contains("://")
        && let Some(matches) = SessionAddress::new(&profile.connection).matches_uri(query)
    {
        return matches;
    }
    matches_terms(
        &connection_text(profile, name, detail, query.contains('@')),
        query,
    )
}

fn connection_text(profile: &Profile, name: &str, detail: &str, include_login: bool) -> String {
    // Some account names are searchable but omitted from the compact description.
    let account = match &profile.connection {
        Connection::Rdp(c) => Cow::Borrowed(c.domain.as_deref().unwrap_or_default()),
        // URL-based profiles show the account and URL separately.
        Connection::Elasticsearch(_) | Connection::Pve(_) if include_login => {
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
    format!("{name}\n{detail}\n{account}\n{ungrouped}\n{abbreviation}").to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::session_query;

    #[test]
    fn only_a_complete_working_directory_accepts_a_trailing_separator() {
        for (directory, query, expected) in [
            (
                r"C:\Dev Tools",
                r"c:\dev tools\ local",
                r"c:\dev tools local",
            ),
            ("/Dev Tools", "ssh /dev tools/", "ssh /dev tools"),
            ("/dev", "/dev/tools/", "/dev/tools/"),
            ("/dev", "/src/dev/", "/src/dev/"),
            (
                "/dev",
                "https://example.org/dev/",
                "https://example.org/dev/",
            ),
            ("/", "/", "/"),
        ] {
            assert_eq!(session_query(query, Some(directory)), expected);
        }
    }
}
