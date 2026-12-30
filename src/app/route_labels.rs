use rustterm::config::{
    AppConfig, DatabaseConfig, Profile, RdpConfig, RedisConfig, RedisTopology, SshConfig, Uuid,
    VpnProfile,
};
use std::borrow::Cow;
use std::cell::OnceCell;
use std::cmp::Reverse;
use std::collections::HashMap;

/// Index only when a displayed route needs it. Never use a gateway address or login as a label.
pub(super) struct RouteLabels<'a> {
    gateways: &'a [VpnProfile],
    names: OnceCell<HashMap<Uuid, &'a str>>,
    profiles: &'a [Profile],
    tunnels: OnceCell<HashMap<Uuid, &'a Profile>>,
}

impl<'a> RouteLabels<'a> {
    pub fn new(config: &'a AppConfig) -> Self {
        Self::from_profiles(&config.vpn_gateways, &config.profiles)
    }

    pub fn from_profiles(gateways: &'a [VpnProfile], profiles: &'a [Profile]) -> Self {
        Self {
            gateways,
            profiles,
            names: OnceCell::new(),
            tunnels: OnceCell::new(),
        }
    }

    pub fn vpn(&self, profile: &Profile) -> Option<&str> {
        profile
            .vpn_profile
            .and_then(|id| {
                self.names
                    .get_or_init(|| {
                        self.gateways
                            .iter()
                            .map(|p| (p.id, p.name.as_str()))
                            .collect()
                    })
                    .get(&id)
                    .copied()
            })
            .or_else(|| {
                profile
                    .connection
                    .vpn_gateway()
                    .map(|vpn| vpn.protocol_name())
            })
    }

    pub fn via(&self, profile: &Profile) -> Option<String> {
        let Some(id) = profile.connection.ssh_profile() else {
            return self.vpn(profile).map(str::to_owned);
        };
        let tunnel = self
            .tunnels
            .get_or_init(|| self.profiles.iter().map(|p| (p.id, p)).collect())
            .get(&id)?;
        Some(match self.vpn(tunnel) {
            Some(vpn) => format!("{vpn} → {}", tunnel.name),
            None => tunnel.name.clone(),
        })
    }
}

pub(super) fn host(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

pub(super) fn ssh_login(config: &SshConfig) -> String {
    format!("{}@{}", config.username, host(&config.host, config.port))
}

const SSH_DEFAULT_PORT: &str = ":22";

pub(super) fn ssh_target(login: &str) -> &str {
    login.strip_suffix(SSH_DEFAULT_PORT).unwrap_or(login)
}

/// Filtering ignores case in free text. Ranking also needs the spelling of
/// pasted logins and paths, including after an edit of just their case.
#[derive(Default, PartialEq, Eq)]
pub(super) struct ConnectionQuery {
    pub text: String,
    spelling: Option<String>,
}

impl ConnectionQuery {
    pub fn new(input: &str) -> Self {
        let raw = input.trim();
        if let Some(endpoint) = web_query(raw) {
            let text = endpoint.to_lowercase();
            return Self {
                spelling: (endpoint != text).then_some(endpoint),
                text,
            };
        }
        let text = connection_query(raw);
        let spelling = if raw == text || raw.contains("://") {
            None
        } else if raw.contains('/') {
            Some(raw.to_owned())
        } else if raw.contains('@') {
            let login = normalized_login(raw);
            (login != text).then_some(login)
        } else {
            None
        };
        Self { text, spelling }
    }

    pub fn group(input: &str) -> Self {
        Self {
            text: input.trim().to_lowercase(),
            spelling: None,
        }
    }

    pub fn key(&self) -> &str {
        self.spelling.as_deref().unwrap_or(&self.text)
    }

    fn contains_field(&self, field: &str, end: impl Fn(&str) -> bool) -> bool {
        let input = self.key();
        input.match_indices(field).any(|(at, _)| {
            (at == 0 || input[..at].ends_with(char::is_whitespace))
                && end(&input[at + field.len()..])
        })
    }

    fn exact_directory(&self, path: &str) -> bool {
        path.starts_with('/')
            && self.contains_field(path, |tail| {
                let tail = tail.strip_prefix('/').unwrap_or(tail);
                tail.is_empty() || tail.starts_with(char::is_whitespace)
            })
    }
}

// Use the same URL spelling as the displayed endpoint. Leave partial hosts
// (including incomplete IPv4 addresses) and ClickHouse logins to text search.
fn web_query(raw: &str) -> Option<String> {
    let (scheme, rest) = raw.split_once("://")?;
    if !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        || !rest.contains(['/', ':'])
        || rest.split('/').next()?.contains('@')
        || raw.contains(char::is_whitespace)
    {
        return None;
    }
    let endpoint = url::Url::parse(raw).ok()?;
    let mut normalized = String::from(endpoint);
    if !raw.ends_with('/') && normalized.ends_with('/') {
        normalized.pop();
    }
    Some(normalized)
}

/// Copied URIs preserve case-sensitive logins and database names.
pub(super) fn connection_query(text: &str) -> String {
    let text = text.trim();
    if let Some((scheme, rest)) = text.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        if scheme == "ssh" {
            return format!("ssh://{}", normalized_login(rest));
        }
        if matches!(scheme.as_str(), "mysql" | "postgresql" | "http" | "https")
            && let Some((login, database)) = rest.split_once('/')
            && login.contains('@')
        {
            return format!("{scheme}://{}/{database}", normalized_login(login));
        }
    }
    text.to_lowercase()
}

fn normalized_login(login: &str) -> String {
    match login.rsplit_once('@') {
        Some((user, host)) => format!("{user}@{}", host.to_lowercase()),
        None => login.to_lowercase(),
    }
}

pub(super) fn matches_ssh_target(login: &str, authority: &str) -> bool {
    matches_authority(&normalized_login(login), authority, SSH_DEFAULT_PORT)
}

/// A host-only URI finds all accounts at that endpoint. An omitted port means
/// the protocol default, never any port on the same host.
pub(super) fn matches_authority(login: &str, authority: &str, default_port: &str) -> bool {
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    let target = if authority.contains('@') {
        login
    } else {
        login.rsplit_once('@').map_or(login, |(_, address)| address)
    };
    target == authority || target.strip_suffix(default_port) == Some(authority)
}

pub(super) fn redis_uri(config: &RedisConfig, database: u32) -> String {
    let scheme = if config.tls { "rediss" } else { "redis" };
    let address = host(&config.host, config.port);
    match config.topology {
        RedisTopology::Standalone => format!("{scheme}://{address}/{database}"),
        // Cluster nodes and Sentinel endpoints are not selectable databases.
        RedisTopology::Cluster | RedisTopology::Sentinel => format!("{scheme}://{address}"),
    }
}

pub(super) fn database_address(config: &DatabaseConfig) -> String {
    let (scheme, sql) = match config {
        DatabaseConfig::Mysql(sql) => ("mysql", sql),
        DatabaseConfig::Postgres(sql) => ("postgresql", sql),
        DatabaseConfig::ClickHouse(sql) => (if sql.tls { "https" } else { "http" }, sql),
        DatabaseConfig::Sqlite(sql) => return sql.path.display().to_string(),
    };
    format!(
        "{scheme}://{}@{}/{}",
        sql.username,
        host(&sql.host, sql.port),
        sql.database
    )
}

pub(super) fn rdp_account(config: &RdpConfig) -> Cow<'_, str> {
    match config.domain.as_deref() {
        Some(domain) if !domain.is_empty() && !config.username.is_empty() => {
            format!("{domain}\\{}", config.username).into()
        }
        _ => config.username.as_str().into(),
    }
}

pub(super) fn rdp_login(config: &RdpConfig, address: String) -> String {
    let account = rdp_account(config);
    if account.is_empty() {
        address
    } else {
        format!("{account}@{address}")
    }
}

fn split_port(address: &str) -> (&str, &str) {
    address
        .rsplit_once(':')
        .filter(|(_, port)| port.parse::<u16>().is_ok())
        .unwrap_or((address, ""))
}

pub(super) fn without_port(address: &str) -> &str {
    split_port(address).0
}

/// Keep both exact terms when the same name or database occurs on one host.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum LabelMatch {
    NameAndDetail,
    Detail,
    Name,
    Partial,
}

/// Prefer the complete destination when a connection or route search is accepted.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ConnectionRank {
    Endpoint,
    Name,
    Login {
        partial_port: bool,
        different_case: bool,
        label: LabelMatch,
    },
    Address {
        partial_port: bool,
        label: LabelMatch,
    },
    Port {
        label: LabelMatch,
        partial_account: bool,
    },
    LabelAndAccount(LabelMatch),
    Label(LabelMatch),
    Account,
    Prefix,
    Substring,
    Detail,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct DestinationRank {
    connection: ConnectionRank,
    partial_group: bool,
    matched_groups: Reverse<usize>,
    exact_directory: Reverse<bool>,
}

impl DestinationRank {
    pub fn with_directory(mut self, path: Option<&str>, search: &ConnectionQuery) -> Self {
        self.exact_directory = Reverse(path.is_some_and(|path| search.exact_directory(path)));
        self
    }
}

impl ConnectionRank {
    pub(super) fn name(name: &str, query: &str) -> Self {
        if query.is_empty() {
            return Self::Detail;
        }
        let name = name.to_lowercase();
        let name = compact_path(&name, query);
        if name == query {
            Self::Name
        } else if query.contains(char::is_whitespace) && contains_label(query, &name) {
            Self::Label(LabelMatch::Name)
        } else if name.starts_with(query) {
            Self::Prefix
        } else if name.contains(query) {
            Self::Substring
        } else {
            Self::Detail
        }
    }

    /// A database or working directory can disambiguate a shared destination.
    pub(super) fn with_session_details<'a>(
        self,
        details: impl IntoIterator<Item = &'a str>,
        query: &str,
    ) -> Self {
        let named = Self::Label(LabelMatch::Name);
        if self >= named
            && !query.is_empty()
            && details
                .into_iter()
                .any(|label| matches!(Self::name(label, query), Self::Name | Self::Label(_)))
        {
            Self::Label(if self == named {
                LabelMatch::NameAndDetail
            } else {
                LabelMatch::Detail
            })
        } else {
            self
        }
    }

    /// Prefer the full path, then the most complete group names in the query.
    pub(super) fn with_group(self, group: Option<&str>, query: &str) -> DestinationRank {
        let mut rank = DestinationRank {
            connection: self,
            partial_group: true,
            matched_groups: Reverse(0),
            exact_directory: Reverse(false),
        };
        let Some(path) = group.filter(|_| !query.is_empty()) else {
            return rank;
        };
        let path = path.to_lowercase();
        // Compare group components independently of spaces around breadcrumb
        // separators. Keep the original query for logins and working directories.
        let query = if path.contains(" / ") && query.contains('/') && !query.contains("://") {
            Cow::Owned(query.replace('/', " "))
        } else {
            Cow::Borrowed(query)
        };
        rank.partial_group = !contains_label(&query, &path);
        rank.matched_groups = Reverse(
            path.split(" / ")
                .filter(|name| contains_label(&query, name))
                .count(),
        );
        rank
    }

    pub(super) fn with_address(self, address: &str, search: &ConnectionQuery) -> Self {
        let query = search.text.as_str();
        if self <= Self::Name {
            return self;
        }
        // For a shared login or host, prefer the requested port before comparing names.
        let label = match self {
            Self::Label(label) => label,
            _ => LabelMatch::Partial,
        };
        let account = address.rsplit_once('@').map(|(user, _)| user);
        let login = address.to_lowercase();
        let (login_host, port) = split_port(&login);
        let (user, host) = login_host.rsplit_once('@').unwrap_or(("", login_host));
        let address = login
            .rsplit_once('@')
            .map_or(login.as_str(), |(_, addr)| addr);
        let bare = host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(host);
        // A Windows account may span several words, even in user@host:port.
        let spaced = user.contains(char::is_whitespace);
        let full = spaced && contains_label(query, &login);
        let mut host_match = full || (spaced && contains_label(query, login_host));
        let mut user_match = host_match || (spaced && contains_label(query, user));
        let mut partial_port = !full;
        for term in query.split_whitespace() {
            let port_term = term.strip_prefix(':').unwrap_or(term);
            if term == address || term == login || (!port.is_empty() && port_term == port) {
                partial_port = false;
            }
            if !user.is_empty() && (term == login || term == login_host) {
                host_match = true;
                user_match = true;
            } else if term == address || term == host || term == bare {
                host_match = true;
            } else if term == user {
                user_match = true;
            }
        }
        match (host_match, user_match) {
            (true, true) => Self::Login {
                partial_port,
                different_case: query.contains('@')
                    && account.is_some_and(|user| {
                        !search.contains_field(user, |tail| tail.starts_with('@'))
                    }),
                label,
            },
            (true, false) => Self::Address {
                partial_port,
                label,
            },
            (false, _) if !partial_port => Self::Port {
                label,
                partial_account: !user_match,
            },
            (false, true) if label != LabelMatch::Partial => Self::LabelAndAccount(label),
            (false, true) => self.min(Self::Account),
            (false, false) => self,
        }
    }
}

// Accept "Company/Project" for displayed breadcrumbs without splitting URLs or file paths.
fn compact_path<'a>(text: &'a str, query: &str) -> Cow<'a, str> {
    if query.contains('/') && text.contains(" / ") && !text.contains(query) {
        text.replace(" / ", "/").into()
    } else {
        text.into()
    }
}

// A complete label can appear alongside other filters. Group separators are
// optional when typing a path, but "production" must not match "preproduction".
fn contains_label(query: &str, label: &str) -> bool {
    fn words(text: &str) -> impl Iterator<Item = &str> + Clone {
        text.split_whitespace().filter(|word| *word != "/")
    }
    let mut label = words(label);
    let Some(first) = label.next() else {
        return false;
    };
    let mut terms = words(query);
    while let Some(term) = terms.next() {
        if term == first {
            let mut rest = terms.clone();
            if label.clone().all(|word| rest.next() == Some(word)) {
                return true;
            }
        }
    }
    false
}

/// Both arguments are normalized to lowercase by the caller.
pub(super) fn matches_terms(text: &str, query: &str) -> bool {
    let text = compact_path(text, query);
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
