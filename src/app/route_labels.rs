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
