//! Public route identity. Credentials (including WireGuard configurations) stay in the vault.
use super::{
    AppConfig, Connection, CredentialRef, CstpGateway, Profile, ProxyGateway, Result, Uuid,
    WireGuardGateway, invalid, known_hosts,
};
use crate::i18n::messages as key;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

// Strict schemas keep existing routes unambiguous. Only a proxy has a protocol field.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum VpnGateway {
    AnyConnect(CstpGateway),
    WireGuard(WireGuardGateway),
    Proxy(ProxyGateway),
}

/// Parse an explicit host:port pair. IPv6 requires brackets so its last
/// segment can never be mistaken for a port.
pub fn parse_host_port(value: &str) -> Option<(String, u16)> {
    let (host, port) = value.rsplit_once(':')?;
    if port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port = port.parse::<std::num::NonZeroU16>().ok()?;
    Some((gateway_host(host)?, port.get()))
}

pub(super) fn gateway_host(host: &str) -> Option<String> {
    if let Some(literal) = host.strip_prefix('[') {
        let ip = literal
            .strip_suffix(']')?
            .parse::<std::net::Ipv6Addr>()
            .ok()?;
        return Some(ip.to_string());
    }
    if host.contains(':') {
        return None;
    }
    known_hosts::normalize_host(host).ok()
}

pub(super) fn validate_route(ssh_profile: Option<Uuid>, vpn: Option<&VpnGateway>) -> Result<()> {
    match (ssh_profile, vpn) {
        (Some(_), Some(_)) => Err(invalid(key::CONNECTIONS_VPN_ROUTE_CONFLICT)),
        (Some(id), None) if id.is_nil() => Err(invalid(key::CONNECTIONS_INVALID_SSH_ROUTE)),
        (None, Some(gateway)) => gateway.validate(),
        (_, None) => Ok(()),
    }
}

impl VpnGateway {
    pub fn protocol_name(&self) -> &'static str {
        match self {
            Self::AnyConnect(_) => "AnyConnect",
            Self::WireGuard(_) => "WireGuard",
            Self::Proxy(g) => g.protocol.name(),
        }
    }

    pub fn requires_credential(&self) -> bool {
        match self {
            Self::AnyConnect(_) | Self::WireGuard(_) => true,
            Self::Proxy(g) => g.requires_credential(),
        }
    }

    pub fn credential(&self) -> Option<CredentialRef> {
        match self {
            Self::AnyConnect(g) => g.credential,
            Self::WireGuard(g) => g.credential,
            Self::Proxy(g) => g.credential,
        }
    }

    pub fn set_credential(&mut self, value: Option<CredentialRef>) {
        match self {
            Self::AnyConnect(g) => g.credential = value,
            Self::WireGuard(g) => g.credential = value,
            Self::Proxy(g) => g.credential = value.filter(|_| g.requires_credential()),
        }
    }

    pub fn validate(&self) -> Result<()> {
        match self {
            Self::AnyConnect(g) => g.validate(),
            Self::WireGuard(g) => g.validate(),
            Self::Proxy(g) => g.validate(),
        }
    }

    pub fn same_identity(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::AnyConnect(a), Self::AnyConnect(b)) => a.same_identity(b),
            (Self::WireGuard(a), Self::WireGuard(b)) => a == b,
            (Self::Proxy(a), Self::Proxy(b)) => a.same_identity(b),
            _ => false,
        }
    }

    pub fn same_route(left: Option<&Self>, right: Option<&Self>) -> bool {
        match (left, right) {
            (Some(a), Some(b)) => a.same_identity(b),
            (None, None) => true,
            _ => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VpnProfile {
    pub id: Uuid,
    pub name: String,
    pub gateway: VpnGateway,
}

impl Profile {
    /// The same address can refer to a different host behind a new route.
    pub fn clear_destination_trust(&mut self) {
        self.connection.set_credential(None);
        match &mut self.connection {
            Connection::Rdp(desktop) => desktop.certificate_sha256 = None,
            Connection::Pve(cluster) => {
                cluster.certificate_sha256 = None;
                cluster.vm_connections.clear();
            }
            _ => {}
        }
    }

    pub(super) fn clear_resolved_vpn(&mut self) {
        if self.vpn_profile.is_some()
            && let Some(slot) = self.connection.vpn_slot()
        {
            *slot = None;
        }
    }
}

/// Only the ID crosses the storage boundary. Keep inline routes unchanged.
pub(super) fn store_profiles<S: serde::Serializer>(
    profiles: &[Profile],
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    use std::borrow::Cow;
    serializer.collect_seq(profiles.iter().map(|profile| {
        if profile.vpn_profile.is_none() {
            return Cow::Borrowed(profile);
        }
        let mut stored = profile.clone();
        stored.clear_resolved_vpn();
        Cow::Owned(stored)
    }))
}

fn invalid_link() -> super::ConfigError {
    invalid(key::CONNECTIONS_INVALID_VPN_REFERENCE)
}

impl AppConfig {
    pub fn upsert_vpn_profile(&mut self, mut vpn: VpnProfile) -> Result<()> {
        let id = vpn.id;
        let mut gateways = self.vpn_gateways.clone();
        let mut changed_route = false;
        if let Some(previous) = gateways.iter_mut().find(|v| v.id == id) {
            changed_route = !previous.gateway.same_identity(&vpn.gateway);
            if changed_route && previous.gateway.credential() == vpn.gateway.credential() {
                vpn.gateway.set_credential(None);
            }
            *previous = vpn;
        } else {
            gateways.push(vpn);
        }
        resolve(&gateways, &mut self.profiles)?;
        self.vpn_gateways = gateways;
        if changed_route {
            let affected: HashSet<_> = self.vpn_users(id).map(|p| p.id).collect();
            for profile in &mut self.profiles {
                if affected.contains(&profile.id) {
                    profile.clear_destination_trust();
                }
            }
        }
        Ok(())
    }

    pub fn vpn_usage(&self) -> impl Iterator<Item = (Uuid, &Profile)> {
        let direct: HashMap<_, _> = self
            .profiles
            .iter()
            .filter_map(|p| p.vpn_profile.map(|id| (p.id, id)))
            .collect();
        self.profiles.iter().filter_map(move |p| {
            let id = p
                .vpn_profile
                .or_else(|| direct.get(&p.connection.ssh_profile()?).copied())?;
            Some((id, p))
        })
    }

    pub fn vpn_users(&self, id: Uuid) -> impl Iterator<Item = &Profile> {
        self.vpn_usage()
            .filter_map(move |(vpn, profile)| (vpn == id).then_some(profile))
    }

    pub fn remove_vpn_profile(&mut self, id: Uuid) -> Result<()> {
        if self.vpn_users(id).next().is_some() {
            return Err(invalid(key::CONNECTIONS_VPN_IN_USE));
        }
        self.vpn_gateways.retain(|vpn| vpn.id != id);
        Ok(())
    }

    /// Resolve before handing a configuration to a session, never at socket creation.
    pub fn resolve_vpn_profiles(&mut self) -> Result<()> {
        resolve(&self.vpn_gateways, &mut self.profiles)
    }

    pub(super) fn validate_vpn_profiles(&self) -> Result<()> {
        let gateways = gateway_index(&self.vpn_gateways)?;
        for profile in &self.profiles {
            if gateways.contains_key(&profile.id) {
                return Err(invalid_link());
            }
            if let Some(id) = profile.vpn_profile {
                let gateway = gateways.get(&id).ok_or_else(invalid_link)?;
                if profile.connection.vpn_gateway() != Some(*gateway) {
                    return Err(invalid_link());
                }
            } else if let Some(inline) = profile.connection.vpn_gateway() {
                inline.validate()?;
            }
        }
        Ok(())
    }
}

fn gateway_index(entries: &[VpnProfile]) -> Result<HashMap<Uuid, &VpnGateway>> {
    if entries.len() > 1000 {
        return Err(invalid(
            key::CONNECTIONS_THE_PROFILE_OR_GROUP_COUNT_EXCEEDS_THE_LIMIT,
        ));
    }
    let mut gateways = HashMap::new();
    let mut names = HashSet::new();
    for vpn in entries {
        super::validate_name(&vpn.name)?;
        vpn.gateway.validate()?;
        if vpn.id.is_nil() || gateways.insert(vpn.id, &vpn.gateway).is_some() {
            return Err(invalid_link());
        }
        if !names.insert(vpn.name.trim().to_lowercase()) {
            return Err(invalid(key::CONNECTIONS_DUPLICATE_VPN_NAME));
        }
    }
    Ok(gateways)
}

fn resolve(entries: &[VpnProfile], profiles: &mut [Profile]) -> Result<()> {
    let gateways = gateway_index(entries)?;
    // Check every link before applying any change. Only changed routes need a new snapshot.
    let mut updates = Vec::new();
    for profile in profiles {
        if gateways.contains_key(&profile.id) {
            return Err(invalid_link());
        }
        if let Some(id) = profile.vpn_profile {
            let gateway = gateways.get(&id).copied().ok_or_else(invalid_link)?;
            let slot = profile.connection.vpn_slot().ok_or_else(invalid_link)?;
            if slot.as_ref() != Some(gateway) {
                updates.push((slot, gateway));
            }
        }
    }
    for (slot, gateway) in updates {
        *slot = Some(gateway.clone());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AuthMethod, ProxyProtocol, PveAuth, PveConfig, RdpConfig, SshConfig};

    #[test]
    fn proxy_gateway_round_trips_without_changing_legacy_route_formats() {
        for (protocol, name) in [
            ("socks5", "SOCKS5"),
            ("http", "HTTP CONNECT"),
            ("https", "HTTPS CONNECT"),
        ] {
            let data = format!("protocol = '{protocol}'\nendpoint = 'proxy.example:1080'");
            let mut gateway: VpnGateway = toml::from_str(&data).unwrap();
            gateway.validate().unwrap();
            assert_eq!(gateway.protocol_name(), name);
            assert!(!gateway.requires_credential());
            gateway.set_credential(Some(CredentialRef::new()));
            assert_eq!(gateway.credential(), None);
            let stored = toml::to_string(&gateway).unwrap();
            assert_eq!(toml::from_str::<VpnGateway>(&stored).unwrap(), gateway);
            assert!(toml::from_str::<VpnGateway>(&format!("{data}\npassword = 'secret'")).is_err());
        }
        assert!(matches!(
            toml::from_str::<VpnGateway>("endpoint = 'vpn.example:51820'"),
            Ok(VpnGateway::WireGuard(_))
        ));
        assert!(matches!(
            toml::from_str::<VpnGateway>("url = 'https://vpn.example'\nusername = 'user'"),
            Ok(VpnGateway::AnyConnect(_))
        ));
    }

    fn route(gateway: VpnGateway) -> (AppConfig, VpnProfile) {
        let vpn = VpnProfile {
            id: Uuid::new_v4(),
            name: "Office".into(),
            gateway,
        };
        let mut jump = Profile::ssh(
            "Jump",
            SshConfig {
                host: "jump.example".into(),
                username: "user".into(),
                auth: AuthMethod::Password {
                    credential: Some(CredentialRef::new()),
                },
                ..Default::default()
            },
        );
        jump.vpn_profile = Some(vpn.id);
        let desktop = RdpConfig {
            host: "desktop.example".into(),
            username: "user".into(),
            credential: Some(CredentialRef::new()),
            certificate_sha256: Some("ab".repeat(32)),
            ..Default::default()
        };
        let mut cluster = PveConfig {
            auth: PveAuth::Password("user@pam".into()),
            credential: Some(CredentialRef::new()),
            certificate_sha256: Some("cd".repeat(32)),
            ..Default::default()
        };
        cluster.set_vm_connection(101, Some(jump.id));
        let mut pve = Profile::pve("Cluster", cluster);
        pve.vpn_profile = Some(vpn.id);
        let via_jump = Profile::rdp(
            "Via SSH",
            RdpConfig {
                ssh_profile: Some(jump.id),
                ..desktop.clone()
            },
        );
        let mut config = AppConfig {
            profiles: vec![jump, pve, via_jump, Profile::rdp("Direct", desktop)],
            vpn_gateways: vec![vpn.clone()],
            ..Default::default()
        };
        config.resolve_vpn_profiles().unwrap();
        config.validate().unwrap();
        (config, vpn)
    }

    #[test]
    fn gateway_edits_clear_only_credentials_and_trust_bound_to_the_changed_route() {
        for gateway in [
            VpnGateway::AnyConnect(CstpGateway {
                url: "https://vpn.example".into(),
                username: "user".into(),
                credential: Some(CredentialRef::new()),
            }),
            VpnGateway::WireGuard(WireGuardGateway {
                endpoint: "vpn.example:51820".into(),
                credential: Some(CredentialRef::new()),
            }),
            VpnGateway::Proxy(ProxyGateway {
                protocol: ProxyProtocol::Https,
                endpoint: "proxy.example:443".into(),
                username: "alice".into(),
                credential: Some(CredentialRef::new()),
            }),
        ] {
            assert!(gateway.requires_credential());
            let (mut config, mut vpn) = route(gateway);
            vpn.name = "Renamed".into();
            if !matches!(vpn.gateway, VpnGateway::WireGuard(_)) {
                vpn.gateway.set_credential(Some(CredentialRef::new()));
            }
            config.upsert_vpn_profile(vpn.clone()).unwrap();
            assert!(
                config
                    .profiles
                    .iter()
                    .all(|p| p.connection.credential_ref().is_some())
            );
            let direct = config.profiles[3].clone();
            match &mut vpn.gateway {
                VpnGateway::AnyConnect(g) => g.username = "other".into(),
                VpnGateway::WireGuard(g) => g.credential = None,
                VpnGateway::Proxy(g) => g.protocol = ProxyProtocol::Http,
            }
            config.upsert_vpn_profile(vpn.clone()).unwrap();
            config.validate().unwrap();
            assert_eq!(config.vpn_gateways[0].gateway.credential(), None);
            assert_eq!(config.vpn_users(vpn.id).count(), 3);
            assert!(
                config
                    .vpn_users(vpn.id)
                    .all(|p| p.connection.credential_ref().is_none())
            );
            assert_eq!(
                serde_json::to_value(&config.profiles[3]).unwrap(),
                serde_json::to_value(&direct).unwrap()
            );
            assert!(
                matches!(&config.profiles[1].connection, Connection::Pve(c) if c.certificate_sha256.is_none() && c.vm_connections.is_empty())
            );
            assert!(
                matches!(&config.profiles[2].connection, Connection::Rdp(c) if c.certificate_sha256.is_none())
            );
        }
    }

    #[test]
    fn missing_link_prevents_partial_gateway_updates() {
        let (mut config, _) = route(VpnGateway::AnyConnect(CstpGateway {
            url: "https://vpn.example".into(),
            username: "user".into(),
            credential: Some(CredentialRef::new()),
        }));
        let old = config.vpn_gateways[0].gateway.clone();
        config.vpn_gateways[0].gateway.set_credential(None);
        config.profiles[1].vpn_profile = Some(Uuid::new_v4());
        assert!(config.resolve_vpn_profiles().is_err());
        assert_eq!(config.profiles[0].connection.vpn_gateway(), Some(&old));
    }

    #[test]
    fn conflicting_gateway_edit_leaves_every_route_untouched() {
        let (mut config, mut vpn) = route(VpnGateway::AnyConnect(CstpGateway {
            url: "https://vpn.example".into(),
            username: "user".into(),
            credential: Some(CredentialRef::new()),
        }));
        let other = VpnProfile {
            id: Uuid::new_v4(),
            name: "Other".into(),
            gateway: vpn.gateway.clone(),
        };
        config.upsert_vpn_profile(other).unwrap();
        let before = config.clone();
        vpn.name = "OTHER".into();
        let VpnGateway::AnyConnect(g) = &mut vpn.gateway else {
            panic!()
        };
        g.url = "https://other.example".into();
        assert!(config.upsert_vpn_profile(vpn).is_err());
        assert_eq!(
            serde_json::to_value(&config.profiles).unwrap(),
            serde_json::to_value(&before.profiles).unwrap()
        );
        assert_eq!(config.vpn_gateways, before.vpn_gateways);
    }
}
