use rustterm::config::{AppConfig, Profile, RdpConfig, Uuid, VpnProfile};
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

pub(super) fn rdp_account(config: &RdpConfig) -> std::borrow::Cow<'_, str> {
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

/// Prefer the complete destination when a connection or route search is accepted.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ConnectionRank {
    Name,
    Login {
        partial_port: bool,
        partial_name: bool,
    },
    Address {
        partial_port: bool,
        partial_name: bool,
    },
    NameAndAccount,
    QualifiedName,
    Account,
    Prefix,
    Substring,
    Detail,
}

pub(super) type DestinationRank = (ConnectionRank, bool, Reverse<usize>);

impl ConnectionRank {
    pub(super) fn name(name: &str, query: &str) -> Self {
        if query.is_empty() {
            return Self::Detail;
        }
        let name = name.to_lowercase();
        if name == query {
            Self::Name
        } else if query.contains(char::is_whitespace) && contains_label(query, &name) {
            Self::QualifiedName
        } else if name.starts_with(query) {
            Self::Prefix
        } else if name.contains(query) {
            Self::Substring
        } else {
            Self::Detail
        }
    }

    /// Prefer the full path, then the most complete group names in the query.
    pub(super) fn with_group(self, group: Option<&str>, query: &str) -> DestinationRank {
        let Some(path) = group.filter(|_| !query.is_empty()) else {
            return (self, true, Reverse(0));
        };
        let path = path.to_lowercase();
        let exact = contains_label(query, &path);
        let matched = path
            .split(" / ")
            .filter(|name| contains_label(query, name))
            .count();
        (self, !exact, Reverse(matched))
    }

    pub(super) fn with_address(self, address: &str, query: &str) -> Self {
        if self == Self::Name {
            return self;
        }
        // For a shared login or host, prefer the requested port before comparing names.
        let partial_name = self != Self::QualifiedName;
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
        let mut user_match = false;
        let mut host_match = false;
        let mut partial_port = true;
        for term in query.split_whitespace() {
            if term == port || term == address || term == login {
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
                partial_name,
            },
            (true, false) => Self::Address {
                partial_port,
                partial_name,
            },
            (false, true) if self == Self::QualifiedName => Self::NameAndAccount,
            (false, true) => self.min(Self::Account),
            (false, false) => self,
        }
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
