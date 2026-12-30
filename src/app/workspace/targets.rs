use super::connection_labels::{describe, display_authority, host};
use crate::app::ui;
use rustterm::config::{Connection, Profile, SshConfig, Uuid, VpnGateway};
use rustterm::i18n::messages as i18n_key;
use std::collections::HashMap;

/// Reconnecting can replace a pane's view. Server redirection reuses it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DesktopTarget {
    pub(super) view: gpui::EntityId,
    pub(super) epoch: u64,
}

impl DesktopTarget {
    pub(super) fn new(view: &gpui::Entity<crate::app::rdp_view::RdpView>, cx: &gpui::App) -> Self {
        Self {
            view: view.entity_id(),
            epoch: view.read(cx).session_epoch(),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum TargetChange {
    Edited,
    Deleted,
}

impl TargetChange {
    pub(super) fn check(
        opened: &Connection,
        vpn_profile: Option<Uuid>,
        saved: Option<&Profile>,
    ) -> Option<Self> {
        match saved {
            None => Some(Self::Deleted),
            Some(profile)
                if vpn_profile == profile.vpn_profile
                    && opened.same_session_target(&profile.connection) =>
            {
                None
            }
            Some(_) => Some(Self::Edited),
        }
    }

    pub(super) fn message(self) -> &'static str {
        match self {
            Self::Edited => i18n_key::WORKSPACE_TARGET_CHANGED,
            Self::Deleted => i18n_key::WORKSPACE_TARGET_REMOVED,
        }
    }
}

/// A profile can keep its ID while its destination or SSH jump host changes.
pub(super) fn saved_target_changed(id: Uuid, before: &[Profile], after: &[Profile]) -> bool {
    let original = |id| before.iter().find(|profile| profile.id == id);
    let changed = |previous: &Profile| {
        let current = after.iter().find(|profile| profile.id == previous.id);
        TargetChange::check(&previous.connection, previous.vpn_profile, current).is_some()
    };
    let Some(profile) = original(id) else {
        return true;
    };
    changed(profile)
        || profile
            .connection
            .ssh_profile()
            .is_some_and(|id| original(id).is_none_or(changed))
}

/// All information about the destination used by a live pane is bound together.
struct PaneProfile {
    opened: Profile,
    saved: bool,
    gateway: Option<Box<BoundGateway>>,
    previous_target: bool,
}

struct BoundGateway {
    ssh: SshConfig,
    vpn_profile: Option<Uuid>,
}

fn gateway(profiles: &[Profile], id: Uuid) -> Option<(&SshConfig, Option<Uuid>)> {
    profiles
        .iter()
        .find_map(|profile| match &profile.connection {
            Connection::Ssh(ssh) if profile.id == id => Some((ssh, profile.vpn_profile)),
            _ => None,
        })
}

pub(super) fn gateway_matches(
    profiles: &[Profile],
    id: Uuid,
    opened: &SshConfig,
    vpn_profile: Option<Uuid>,
) -> bool {
    gateway(profiles, id)
        .is_some_and(|(saved, vpn)| vpn_profile == vpn && opened.same_auth_identity(saved))
}

impl PaneProfile {
    fn ssh_route_matches(&self, profiles: &[Profile]) -> bool {
        let Some(route) = self.opened.connection.ssh_profile() else {
            return true;
        };
        self.gateway.as_deref().is_some_and(|original| {
            gateway_matches(profiles, route, &original.ssh, original.vpn_profile)
        })
    }

    fn change(&self, saved: Option<&Profile>, profiles: &[Profile]) -> Option<TargetChange> {
        if (self.saved || saved.is_some())
            && let Some(change) =
                TargetChange::check(&self.opened.connection, self.opened.vpn_profile, saved)
        {
            return Some(change);
        }
        (!self.ssh_route_matches(profiles)).then_some(TargetChange::Edited)
    }
}

#[derive(Default)]
pub(super) struct PaneProfiles {
    entries: HashMap<usize, PaneProfile>,
    revision: u64,
}

fn gateway_label(kind: &str, address: &str, username: Option<&str>) -> String {
    let host = display_authority(address);
    match username.filter(|name| !name.is_empty()) {
        Some(user) => format!("{kind} · {user}@{host}"),
        None => format!("{kind} · {host}"),
    }
}

fn route_description(connection: &Connection, tunnel: Option<&SshConfig>) -> String {
    let mut path = Vec::new();
    let ssh = match connection {
        Connection::Ssh(ssh) => Some(ssh),
        _ => tunnel,
    };
    if let Some(vpn) = ssh
        .and_then(|s| s.vpn.as_ref())
        .or_else(|| connection.vpn_gateway())
    {
        let (address, account) = match vpn {
            VpnGateway::AnyConnect(gateway) => (&gateway.url, Some(gateway.username.as_str())),
            VpnGateway::WireGuard(gateway) => (&gateway.endpoint, None),
            VpnGateway::Proxy(gateway) => (&gateway.endpoint, Some(gateway.username.as_str())),
        };
        path.push(gateway_label(vpn.protocol_name(), address, account));
    }
    if let Some(ssh) = ssh {
        path.extend(
            ssh.jump_hosts
                .iter()
                .map(|hop| format!("{}@{}", hop.username, host(&hop.host, hop.port))),
        );
    }
    if let Some(ssh) = tunnel {
        path.push(gateway_label(
            "SSH",
            &host(&ssh.host, ssh.port),
            Some(&ssh.username),
        ));
    }
    if let Connection::Rdp(rdp) = connection
        && let Some(gateway) = &rdp.gateway
    {
        let account = rdp.gateway_account.as_ref().map(|a| a.username.as_str());
        path.push(gateway_label("RD Gateway", gateway, account));
    }
    let mut destination = describe(connection);
    let account = match connection {
        Connection::Mysql(c) | Connection::ClickHouse(c) | Connection::Postgres(c) => {
            Some(c.username.as_str())
        }
        Connection::Redis(c) => c.username.as_deref(),
        Connection::Elasticsearch(c) => Some(c.username.as_str()),
        Connection::Pve(c) => Some(c.auth.identity()),
        _ => None,
    };
    if let Some(user) = account.filter(|name| !name.is_empty()) {
        destination.push_str(" · ");
        destination.push_str(user);
    }
    path.push(destination);
    ui::escaped_name(&path.join(" → ")).into_owned()
}

impl PaneProfiles {
    // A login or routing change can affect search even when the tab title is unchanged.
    pub(super) fn revision(&self) -> u64 {
        self.revision
    }

    pub(super) fn replacement<'a>(
        &self,
        id: usize,
        profiles: &'a [Profile],
    ) -> Option<&'a Profile> {
        let pane = self.entries.get(&id)?;
        let saved = profiles.iter().find(|item| item.id == pane.opened.id)?;
        if let Some(route) = saved.connection.ssh_profile() {
            gateway(profiles, route)?;
        }
        pane.change(Some(saved), profiles).map(|_| saved)
    }

    pub(super) fn compare_routes(
        &self,
        id: usize,
        current: &Profile,
        profiles: &[Profile],
    ) -> Option<String> {
        let pane = self.entries.get(&id)?;
        let route = current
            .connection
            .ssh_profile()
            .and_then(|id| gateway(profiles, id))
            .map(|(ssh, _)| ssh);
        let before = route_description(
            &pane.opened.connection,
            pane.gateway.as_ref().map(|hop| &hop.ssh),
        );
        let after = route_description(&current.connection, route);
        if before == after {
            return Some(format!(
                "{after}\n{}",
                rustterm::i18n::tr(i18n_key::WORKSPACE_TARGET_OPTIONS_CHANGED)
            ));
        }
        Some(rustterm::trf!(
            i18n_key::WORKSPACE_TARGET_COMPARISON,
            before = before,
            after = after
        ))
    }

    pub(super) fn get(&self, id: &usize) -> Option<&Profile> {
        self.entries.get(id).map(|entry| &entry.opened)
    }

    pub(super) fn ssh_login(&self, id: usize) -> Option<(Uuid, &SshConfig)> {
        let entry = self.entries.get(&id)?;
        match &entry.opened.connection {
            Connection::Ssh(ssh) => Some((entry.opened.id, ssh)),
            target => Some((target.ssh_profile()?, &entry.gateway.as_ref()?.ssh)),
        }
    }

    pub(super) fn vpn_route(&self, id: usize) -> Option<Uuid> {
        let entry = self
            .entries
            .get(&id)
            .filter(|entry| !entry.previous_target)?;
        entry
            .opened
            .vpn_profile
            .or_else(|| entry.gateway.as_ref()?.vpn_profile)
    }

    pub(super) fn current(&self, id: &usize) -> Option<&Profile> {
        self.entries
            .get(id)
            .filter(|entry| !entry.previous_target)
            .map(|entry| &entry.opened)
    }

    pub(super) fn saved_target(&self, id: usize) -> bool {
        self.entries
            .get(&id)
            .is_some_and(|entry| entry.saved && !entry.previous_target)
    }

    pub(super) fn previous_target(&self, id: usize) -> bool {
        self.entries
            .get(&id)
            .is_some_and(|entry| entry.previous_target)
    }

    pub(super) fn bind(&mut self, id: usize, mut profile: Profile, saved: &[Profile]) {
        let original = saved.iter().find(|item| item.id == profile.id);
        // The user's selection is restored separately from the configured default.
        if let Some(original) = original {
            match (&mut profile.connection, &original.connection) {
                (Connection::Mysql(a), Connection::Mysql(b))
                | (Connection::Postgres(a), Connection::Postgres(b))
                | (Connection::ClickHouse(a), Connection::ClickHouse(b)) => {
                    a.database.clone_from(&b.database)
                }
                (Connection::Redis(a), Connection::Redis(b)) => a.database = b.database,
                (Connection::Local(a), Connection::Local(b)) => a.cwd.clone_from(&b.cwd),
                _ => {}
            }
        }
        let mut entry = PaneProfile {
            saved: original.is_some(),
            gateway: profile
                .connection
                .ssh_profile()
                .and_then(|id| gateway(saved, id))
                .map(|(ssh, vpn_profile)| {
                    Box::new(BoundGateway {
                        ssh: ssh.clone(),
                        vpn_profile,
                    })
                }),
            opened: profile,
            previous_target: false,
        };
        entry.previous_target = entry.change(original, saved).is_some();
        self.entries.insert(id, entry);
        self.revision = self.revision.wrapping_add(1);
    }

    /// Reconcile on edits, not on every frame of a desktop session. Launch and
    /// persistence still check the exact configuration being used for the operation.
    pub(super) fn refresh(&mut self, profiles: &[Profile]) {
        self.revision = self.revision.wrapping_add(1);
        for entry in self.entries.values_mut() {
            let saved = profiles.iter().find(|item| item.id == entry.opened.id);
            entry.previous_target = entry.change(saved, profiles).is_some();
            if !entry.previous_target
                && let Some(profile) = saved
            {
                entry.opened.name.clone_from(&profile.name);
                entry.opened.group = profile.group;
            }
        }
    }

    pub(super) fn remove(&mut self, id: &usize) {
        if self.entries.remove(id).is_some() {
            self.revision = self.revision.wrapping_add(1);
        }
    }

    pub(super) fn route_matches(&self, id: usize, profiles: &[Profile]) -> bool {
        self.entries.get(&id).is_some_and(|entry| {
            if let Some(opened) = entry.opened.connection.vpn_gateway() {
                return profiles
                    .iter()
                    .find(|item| item.id == entry.opened.id)
                    .filter(|saved| saved.vpn_profile == entry.opened.vpn_profile)
                    .and_then(|saved| saved.connection.vpn_gateway())
                    .is_some_and(|saved| opened.same_identity(saved));
            }
            entry.ssh_route_matches(profiles)
        })
    }

    pub(super) fn same_terminal_target(
        &self,
        id: usize,
        next: &Profile,
        profiles: &[Profile],
    ) -> bool {
        self.entries.get(&id).is_some_and(|entry| {
            if matches!(next.connection, Connection::Ssh(_)) {
                // Switching authentication methods can still reconnect the same account.
                entry.opened.vpn_profile == next.vpn_profile
                    && super::panes::same_ssh_target(&entry.opened.connection, &next.connection)
            } else {
                entry.change(Some(next), profiles).is_none()
            }
        })
    }

    pub(super) fn change(&self, id: usize, profiles: &[Profile]) -> Option<TargetChange> {
        let entry = self.entries.get(&id)?;
        let saved = profiles.iter().find(|item| item.id == entry.opened.id);
        entry.change(saved, profiles)
    }

    #[cfg(test)]
    pub(super) fn from_entries(entries: impl IntoIterator<Item = (usize, Profile)>) -> Self {
        let mut profiles = Self::default();
        for (id, profile) in entries {
            profiles.bind(id, profile, &[]);
        }
        profiles
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustterm::config::{CstpGateway, ProxyGateway, ProxyProtocol, RdpConfig};

    #[test]
    fn review_identifies_the_proxy_without_exposing_vault_references() {
        let reference = rustterm::config::CredentialRef::new();
        for (protocol, username, expected) in [
            (ProxyProtocol::Socks5, "", "SOCKS5 · proxy.example:1080"),
            (
                ProxyProtocol::Http,
                "ops",
                "HTTP CONNECT · ops@proxy.example:1080",
            ),
            (
                ProxyProtocol::Https,
                "ops",
                "HTTPS CONNECT · ops@proxy.example:1080",
            ),
        ] {
            let route = Connection::Ssh(SshConfig {
                host: "build.example.org".into(),
                vpn: Some(VpnGateway::Proxy(ProxyGateway {
                    protocol,
                    endpoint: "proxy.example:1080".into(),
                    username: username.into(),
                    credential: (!username.is_empty()).then_some(reference),
                })),
                ..Default::default()
            });
            let detail = route_description(&route, None);
            assert_eq!(detail, format!("{expected} → SSH · build.example.org:22"));
        }
    }

    #[test]
    fn editing_a_shared_proxy_account_detaches_the_previous_route() {
        let mut profile = Profile::ssh(
            "Build",
            SshConfig {
                vpn: Some(VpnGateway::Proxy(ProxyGateway {
                    protocol: ProxyProtocol::Socks5,
                    endpoint: "proxy.example:1080".into(),
                    username: "alice".into(),
                    credential: None,
                })),
                ..Default::default()
            },
        );
        profile.vpn_profile = Some(Uuid::new_v4());
        let mut panes = PaneProfiles::default();
        panes.bind(1, profile.clone(), std::slice::from_ref(&profile));
        assert!(panes.route_matches(1, std::slice::from_ref(&profile)));
        let Some(VpnGateway::Proxy(proxy)) = profile.connection.vpn_gateway_mut() else {
            panic!("expected proxy");
        };
        proxy.username = "bob".into();
        assert!(!panes.route_matches(1, &[profile]));
    }

    #[test]
    fn review_shows_both_gateway_and_desktop_without_private_route_data() {
        let route = Connection::Rdp(Box::new(RdpConfig {
            host: "remote.example.org".into(),
            username: "desktop".into(),
            gateway: Some("https://gateway.example.org:444/".into()),
            load_balance_info: Some("private-broker-data".into()),
            ..Default::default()
        }));
        let detail = route_description(&route, None);
        assert!(detail.contains("gateway.example.org:444"), "{detail}");
        assert!(detail.contains("desktop@remote.example.org:3389"));
        assert!(!detail.contains("private-broker-data"));

        let route = Connection::Ssh(SshConfig {
            host: "build.example.org".into(),
            vpn: Some(VpnGateway::AnyConnect(CstpGateway {
                url: "https://vpn.example.org:8443/team?private-query".into(),
                username: "operator".into(),
                credential: None,
            })),
            ..Default::default()
        });
        let detail = route_description(&route, None);
        assert!(detail.contains("operator@vpn.example.org:8443"), "{detail}");
        assert!(!detail.contains("private-query"));

        let route = Connection::Ssh(SshConfig {
            host: "build.example.org".into(),
            vpn: Some(VpnGateway::WireGuard(rustterm::config::WireGuardGateway {
                endpoint: "vpn.example:51820".into(),
                credential: None,
            })),
            ..Default::default()
        });
        let detail = route_description(&route, None);
        assert!(detail.contains("WireGuard · vpn.example:51820"), "{detail}");
    }
}
