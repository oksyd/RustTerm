//! Device-independent data inside an authenticated, encrypted sync document.
//! This type contains secrets. It must never be logged or saved as plaintext.
mod merge;
mod portable;
mod restore;
#[cfg(test)]
mod tests;

use super::{
    AppConfig, AppPaths, AuthMethod, Connection, CredentialRef, CredentialStore, KnownHosts,
    Profile, Uuid, VpnProfile, credentials::CredentialError,
};
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use zeroize::Zeroize;

pub use merge::{MergeConflict, Side, rebase_local_edits};
pub use portable::same_portable_config;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
struct Sensitive(String);
impl Drop for Sensitive {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedSecret {
    binding: String,
    value: Sensitive,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u32,
    settings: Value,
    profiles: BTreeMap<Uuid, Positioned>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    vpn_gateways: BTreeMap<Uuid, Positioned>,
    groups: BTreeMap<Uuid, Positioned>,
    commands: BTreeMap<Uuid, Positioned>,
    hosts: BTreeMap<String, Value>,
    // None means this device did not read this category; an empty map means
    // the user enabled the category and has no secrets to publish.
    credentials: Option<BTreeMap<String, SavedSecret>>,
    keys: Option<BTreeMap<Uuid, Sensitive>>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Positioned {
    position: usize,
    value: Value,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    data: Document,
    #[serde(skip)]
    reviewed_hosts: Option<BTreeMap<String, Value>>,
    #[serde(skip)]
    reviewed_pins: Option<BTreeMap<Uuid, String>>,
    #[serde(skip)]
    missing_credentials: BTreeSet<String>,
}

impl PartialEq for Snapshot {
    fn eq(&self, other: &Self) -> bool {
        self.data == other.data
    }
}
impl Eq for Snapshot {}

impl Snapshot {
    /// A device that previously opted out has no local baseline for these
    /// sections, even if the corresponding Git revision contains credentials.
    pub fn limit_secret_categories(&mut self, credentials: bool, keys: bool) {
        if !credentials {
            self.data.credentials = None;
        }
        if !keys {
            self.data.keys = None;
        }
    }

    pub fn same_for_restore(
        &self,
        local: &Self,
        include_credentials: bool,
        include_keys: bool,
    ) -> bool {
        let (a, b) = (&self.data, &local.data);
        a.version == b.version
            && a.settings == b.settings
            && a.profiles == b.profiles
            && a.vpn_gateways == b.vpn_gateways
            && a.groups == b.groups
            && a.commands == b.commands
            && a.hosts == b.hosts
            && (!include_credentials || a.credentials.is_none() || a.credentials == b.credentials)
            && (!include_keys || a.keys.is_none() || a.keys == b.keys)
    }

    /// Validate the merged data, including cross-object references, before
    /// publishing a new Git revision or modifying any destination data.
    pub fn validate_for(&self, current: &AppConfig) -> Result<()> {
        self.data.validate_header()?;
        let profiles = portable::materialize(&self.data, current)?.profiles;
        portable::read_hosts(&self.data.hosts)?;
        if let Some(entries) = &self.data.credentials {
            for (slot, secret) in entries {
                let target =
                    Role::parse_slot(slot).and_then(|(id, role)| self.data.binding(id, role));
                ensure!(
                    target.as_ref() == Some(&secret.binding) && secret.value.0.len() <= 65536,
                    "Invalid synchronized credential binding or size"
                );
            }
        }
        if let Some(keys) = &self.data.keys {
            let referenced = managed_ids(&profiles);
            for (id, key) in keys {
                ensure!(
                    referenced.contains(id) && key.0.len() <= 1_398_104,
                    "Invalid synchronized SSH identity"
                );
                let original = zeroize::Zeroizing::new(STANDARD.decode(&key.0)?);
                crate::config::managed_keys::validate_original(*id, &original)?;
            }
        }
        Ok(())
    }

    pub fn capture(
        config: &AppConfig,
        paths: &AppPaths,
        store: &dyn CredentialStore,
        include_credentials: bool,
        include_keys: bool,
    ) -> Result<Self> {
        // Resolve inconsistencies before binding any login secret to a routed endpoint.
        config.validate_vpn_profiles()?;
        let mut data = portable::document(config)?;
        let mut missing_credentials = BTreeSet::new();
        data.hosts =
            portable::hosts_map(&KnownHosts::load(paths.config.join("known_hosts.toml"))?)?;
        if include_credentials {
            let mut credentials = BTreeMap::new();
            for (id, slot, reference) in credential_sources(config) {
                let Some(binding) = data.binding(id, slot) else {
                    continue;
                };
                match store.get(reference) {
                    Ok(secret) => {
                        credentials.insert(
                            slot.key(id),
                            SavedSecret {
                                binding,
                                value: Sensitive(secret.expose().to_owned()),
                            },
                        );
                    }
                    Err(CredentialError::Missing) => {
                        missing_credentials.insert(slot.key(id));
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            data.credentials = Some(credentials);
        }
        if include_keys {
            let vault = super::ManagedKeys::new(&paths.config);
            let mut keys = BTreeMap::new();
            for id in managed_ids(&config.profiles) {
                if !vault.contains(id)? {
                    continue;
                }
                let bytes = vault.read(id)?;
                keys.insert(id, Sensitive(STANDARD.encode(&*bytes)));
            }
            data.keys = Some(keys);
        }
        Ok(Self {
            data,
            reviewed_hosts: None,
            reviewed_pins: None,
            missing_credentials,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Role {
    Login,
    Gateway,
    RdpGateway,
}

/// A shared route has one credential owner, even if no connection currently uses it.
fn credential_sources(
    config: &AppConfig,
) -> impl Iterator<Item = (Uuid, Role, CredentialRef)> + '_ {
    config
        .profiles
        .iter()
        .filter(|p| !matches!(p.connection, Connection::Local(_) | Connection::Sqlite(_)))
        .flat_map(|profile| {
            Role::ALL
                .into_iter()
                .filter_map(move |role| Some((profile.id, role, role.reference(profile)?)))
        })
        .chain(
            config
                .vpn_gateways
                .iter()
                .filter_map(|vpn| Some((vpn.id, Role::Gateway, vpn.gateway.credential()?))),
        )
}

fn credential_index(config: &AppConfig) -> BTreeMap<(Uuid, Role), CredentialRef> {
    credential_sources(config)
        .map(|(id, role, reference)| ((id, role), reference))
        .collect()
}

impl Role {
    const ALL: [Self; 3] = [Self::Login, Self::Gateway, Self::RdpGateway];
    fn reference(self, profile: &Profile) -> Option<crate::config::CredentialRef> {
        match self {
            Self::Login => profile.connection.credential_ref(),
            Self::Gateway if profile.vpn_profile.is_some() => None,
            Self::Gateway => profile
                .connection
                .vpn_gateway()
                .and_then(|g| g.credential()),
            Self::RdpGateway => profile
                .connection
                .rdp_gateway_account()
                .and_then(|g| g.credential),
        }
    }
    fn assign(self, profile: &mut Profile, value: Option<crate::config::CredentialRef>) {
        match self {
            Self::Login => {
                profile.connection.set_credential(value);
            }
            Self::RdpGateway => {
                if let Some(account) = profile.connection.rdp_gateway_account_mut() {
                    account.credential = value;
                }
            }
            Self::Gateway => {
                if let Some(vpn) = profile.connection.vpn_gateway_mut() {
                    vpn.set_credential(value);
                }
            }
        }
    }
    fn parse_slot(key: &str) -> Option<(Uuid, Self)> {
        let (id, role) = key.split_once('/')?;
        Some((
            id.parse().ok()?,
            match role {
                "login" => Self::Login,
                "vpn" => Self::Gateway,
                "rdg" => Self::RdpGateway,
                _ => return None,
            },
        ))
    }

    fn key(self, id: Uuid) -> String {
        let role = match self {
            Self::Login => "login",
            Self::Gateway => "vpn",
            Self::RdpGateway => "rdg",
        };
        format!("{id}/{role}")
    }
}

fn managed_ids(profiles: &[Profile]) -> BTreeSet<Uuid> {
    let mut ids = BTreeSet::new();
    for profile in profiles {
        if let Connection::Ssh(ssh) = &profile.connection {
            if let AuthMethod::ManagedKey { id, .. } = ssh.auth {
                ids.insert(id);
            }
            ids.extend(ssh.jump_hosts.iter().filter_map(|hop| hop.managed_key));
        }
    }
    ids
}

impl Document {
    fn certificate_pins(&self) -> BTreeMap<Uuid, String> {
        self.profiles
            .iter()
            .filter_map(|(id, p)| {
                let pin = p
                    .value
                    .pointer("/connection/options/certificate_sha256")?
                    .as_str()?;
                Some((*id, pin.to_owned()))
            })
            .collect()
    }
    fn shared_gateway_identity(&self, id: Uuid) -> Option<Value> {
        let gateway = self.vpn_gateways.get(&id)?.value.get("gateway")?;
        Some(serde_json::json!([id, gateway]))
    }

    fn endpoint_identity(&self, id: Uuid) -> Option<Vec<Value>> {
        let profile = &self.profiles.get(&id)?.value;
        let mut identity = portable::auth_identity(profile.get("connection")?);
        if let Some(vpn) = profile.get("vpn_profile") {
            identity.push(self.shared_gateway_identity(vpn.as_str()?.parse().ok()?)?);
        }
        Some(identity)
    }

    /// Include the public route, excluding mutable display names and local vault references.
    fn target_identity(&self, id: Uuid) -> Option<Value> {
        let mut identity = self.endpoint_identity(id)?;
        let profile = &self.profiles.get(&id)?.value;
        if let Some(route) = profile
            .pointer("/connection/options/ssh_profile")
            .and_then(Value::as_str)
        {
            identity.push(self.endpoint_identity(route.parse().ok()?)?.into());
        }
        Some(Value::Array(identity))
    }

    fn credential_identity(&self, id: Uuid, role: Role) -> Option<Value> {
        if role == Role::Gateway
            && let Some(vpn) = self.vpn_gateways.get(&id)
        {
            Self::gateway_account(vpn.value.get("gateway")?)?;
            return self.shared_gateway_identity(id);
        }
        let profile = &self.profiles.get(&id)?.value;
        let connection = profile.get("connection")?;
        let options = connection.get("options")?;
        match role {
            Role::Gateway => Self::gateway_account(options.get("vpn")?).cloned(),
            Role::RdpGateway => {
                if connection.get("type")?.as_str()? != "rdp"
                    || options.get("gateway_account").is_none()
                {
                    return None;
                }
                let rdp: super::RdpConfig = serde_json::from_value(options.clone()).ok()?;
                let identity = serde_json::to_value(rdp.gateway_identity()?).ok()?;
                if profile.get("vpn_profile").is_some() || rdp.ssh_profile.is_some() {
                    Some(serde_json::json!([identity, self.target_identity(id)?]))
                } else {
                    Some(identity)
                }
            }
            Role::Login => {
                let supported = if connection.get("type")?.as_str()? == "ssh" {
                    matches!(
                        options.get("auth")?.get("method")?.as_str()?,
                        "password" | "managed_key"
                    )
                } else {
                    options.get("credential").is_some()
                };
                if !supported {
                    return None;
                }
                self.target_identity(id)
            }
        }
    }

    /// Anonymous routes still identify the login destination, but never own a password.
    fn gateway_account(value: &Value) -> Option<&Value> {
        super::VpnGateway::deserialize(value)
            .ok()?
            .requires_credential()
            .then_some(value)
    }

    fn binding(&self, id: Uuid, role: Role) -> Option<String> {
        use sha2::{Digest, Sha256};
        let mut identity = self.credential_identity(id, role)?;
        identity.sort_all_objects();
        Some(hex::encode(Sha256::digest(
            serde_json::to_vec(&identity).ok()?,
        )))
    }

    fn validate_header(&self) -> Result<()> {
        ensure!(self.version == 1, "Unsupported configuration sync version");
        ensure!(
            self.profiles.len() <= 10000
                && self.vpn_gateways.len() <= 1000
                && self.groups.len() <= 1000
                && self.commands.len() <= 256
                && self.hosts.len() <= 10000
                && self.credentials.as_ref().is_none_or(|v| v.len() <= 21000)
                && self.keys.as_ref().is_none_or(|v| v.len() <= 90000),
            "Invalid configuration sync document"
        );
        Ok(())
    }
}
