use rustterm::config::{AppConfig, Profile, Uuid, VpnProfile};
use std::cell::OnceCell;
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

pub(super) fn without_port(address: &str) -> &str {
    address
        .rsplit_once(':')
        .filter(|(_, port)| port.parse::<u16>().is_ok())
        .map_or(address, |(host, _)| host)
}

/// Prefer the complete destination when a connection or route search is accepted.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ConnectionRank {
    Name,
    Login,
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

    pub(super) fn with_address(self, address: &str, query: &str) -> Self {
        if self == Self::Name {
            return self;
        }
        let login = address.to_lowercase();
        let (user, address) = login.rsplit_once('@').unwrap_or(("", &login));
        let host = without_port(address);
        let bare = host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(host);
        let mut user_match = false;
        let mut host_match = false;
        for term in query.split_whitespace() {
            if !user.is_empty() && (term == login || term == without_port(&login)) {
                return Self::Login;
            }
            if term == address || term == host || term == bare {
                host_match = true;
            } else if term == user {
                user_match = true;
            }
        }
        match (host_match, user_match) {
            (true, true) => Self::Login,
            (true, false) => Self::Address,
            (false, _) => self,
        }
    }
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
