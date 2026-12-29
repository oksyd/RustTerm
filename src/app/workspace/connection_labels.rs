use crate::app::connection_kind::ConnectionKind;
pub(super) use crate::app::route_labels::{ConnectionRank, host};
use crate::app::route_labels::{
    RouteLabels, matches_authority, matches_ssh_target, matches_terms, redis_uri, ssh_login,
    without_port,
};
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
    pub(super) fn profile(profile: &Profile, query: &str) -> Self {
        Self::name(&profile.name, query).with_connection(&profile.connection, query)
    }

    pub(super) fn with_connection(self, connection: &Connection, query: &str) -> Self {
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
        rank.with_address(&address, query)
    }
}

/// Match the labels users can see in either picker, including formatted IPv6 addresses.
/// Callers normalize the query once per search and keep their own ordering.
pub(super) fn matches_connection(query: &str, profile: &Profile, name: &str, detail: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    // Match the address copied from a session header against the destination itself.
    // Web profiles retain their normal URL and path search below.
    if let Some((scheme, authority)) = query.split_once("://") {
        let connection = &profile.connection;
        match (scheme, connection) {
            ("ssh", Connection::Ssh(ssh)) => return matches_ssh_target(&ssh_login(ssh), authority),
            ("rdp", Connection::Rdp(_)) => {
                let login = login_address(connection, true).to_lowercase();
                return matches_authority(&login, authority, ":3389");
            }
            ("telnet", Connection::Telnet(_)) => {
                return matches_authority(&target(connection).to_lowercase(), authority, ":23");
            }
            ("redis" | "rediss", Connection::Redis(redis)) => {
                return redis_uri(redis).to_lowercase() == query;
            }
            ("ssh" | "rdp" | "telnet" | "redis" | "rediss", _) => return false,
            _ => {}
        }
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
