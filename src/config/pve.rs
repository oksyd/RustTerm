//! Proxmox VE API profiles and optional links to saved guest connections.
use super::{CredentialRef, CstpGateway, Result, Uuid, credentials::validate_reference, invalid};
use crate::i18n::messages as key;
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, path::PathBuf};

/// PVE accounts include the realm. A token stores its public ID separately from its secret.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PveAuth {
    #[serde(rename = "username")]
    Password(String),
    #[serde(rename = "token_id")]
    ApiToken(String),
}

impl PveAuth {
    pub const DEFAULT_REALM: &'static str = "pam";

    /// An explicit realm permits usernames containing an @ (e.g. an LDAP email address).
    /// With no realm field, accept a complete PVE ID or use Linux PAM for a bare username.
    pub fn password_account(username: &str, realm: &str) -> Result<Self> {
        let username = username.trim();
        let realm = realm.trim();
        let account = if realm.is_empty() && username.contains('@') {
            username.to_owned()
        } else {
            let realm = if realm.is_empty() {
                Self::DEFAULT_REALM
            } else {
                realm
            };
            if !valid_realm(realm) {
                return Err(invalid(key::PVE_INVALID_REALM).at_field(key::PVE_REALM));
            }
            format!("{username}@{realm}")
        };
        let auth = Self::Password(account);
        auth.validate()?;
        Ok(auth)
    }

    pub fn identity(&self) -> &str {
        match self {
            Self::Password(account) | Self::ApiToken(account) => account,
        }
    }

    fn validate(&self) -> Result<()> {
        match self {
            Self::Password(account) if account.chars().count() > 64 || !valid_account(account) => {
                Err(invalid(key::PVE_INVALID_USERNAME).at_field(key::PVE_USERNAME))
            }
            Self::ApiToken(id) if !valid_token_id(id) => {
                Err(invalid(key::PVE_INVALID_TOKEN_ID).at_field(key::PVE_TOKEN_ID))
            }
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PveVmConnection {
    pub vmid: u32,
    pub profile: Uuid,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PveConfig {
    pub endpoint: String,
    #[serde(flatten)]
    pub auth: PveAuth,
    pub ca_file: Option<PathBuf>,
    #[serde(
        default,
        with = "super::certificate_sha256",
        skip_serializing_if = "Option::is_none"
    )]
    pub certificate_sha256: Option<String>,
    pub credential: Option<CredentialRef>,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    pub ssh_profile: Option<Uuid>,
    pub vpn: Option<CstpGateway>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vm_connections: Vec<PveVmConnection>,
}

const fn default_timeout() -> u64 {
    15
}

impl Default for PveConfig {
    fn default() -> Self {
        Self {
            endpoint: "https://127.0.0.1:8006".into(),
            auth: PveAuth::Password(String::new()),
            ca_file: None,
            certificate_sha256: None,
            credential: None,
            timeout_secs: default_timeout(),
            ssh_profile: None,
            vpn: None,
            vm_connections: Vec::new(),
        }
    }
}

impl PveConfig {
    pub const VM_IDS: std::ops::RangeInclusive<u32> = 100..=999_999_999;

    pub fn url(&self) -> Result<url::Url> {
        let fail = || invalid(key::PVE_INVALID_ENDPOINT).at_field(key::PVE_ENDPOINT);
        // Check the original authority before the URL parser normalizes empty credentials or paths.
        let (scheme, rest) = self.endpoint.split_once("://").ok_or_else(fail)?;
        let authority = rest.strip_suffix('/').unwrap_or(rest);
        if !scheme.eq_ignore_ascii_case("https")
            || authority.is_empty()
            || authority.contains(['@', '/', '\\', '?', '#'])
            || self.endpoint.len() > 4096
            || self
                .endpoint
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(fail());
        }
        let url = url::Url::parse(&self.endpoint).map_err(|_| fail())?;
        if !url.has_host() || url.port() == Some(0) {
            return Err(fail());
        }
        Ok(url)
    }

    pub fn validate(&self) -> Result<()> {
        self.url()?;
        self.auth.validate()?;
        if !(1..=600).contains(&self.timeout_secs) {
            return Err(invalid(key::PVE_INVALID_TIMEOUT)
                .at_field(key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS));
        }
        if self
            .certificate_sha256
            .as_deref()
            .is_some_and(|pin| !super::certificate_sha256::valid(pin))
        {
            return Err(invalid(key::PVE_INVALID_CERTIFICATE_SHA256));
        }
        if let Some(path) = &self.ca_file {
            super::validate_path(path, key::PVE_CA_FILE)
                .map_err(|e| e.at_field(key::PVE_CA_FILE))?;
        }
        if self.ssh_profile.is_some_and(|id| id.is_nil()) {
            return Err(invalid(key::CONNECTIONS_INVALID_SSH_ROUTE));
        }
        if let Some(vpn) = &self.vpn {
            if self.ssh_profile.is_some() {
                return Err(invalid(key::CONNECTIONS_VPN_ROUTE_CONFLICT));
            }
            vpn.validate()?;
        }
        let mut ids = HashSet::new();
        for link in &self.vm_connections {
            if !Self::VM_IDS.contains(&link.vmid) || !ids.insert(link.vmid) || link.profile.is_nil()
            {
                return Err(invalid(key::PVE_INVALID_VM_LINK));
            }
        }
        validate_reference(&self.credential)
    }

    pub fn same_platform(&self, other: &Self) -> bool {
        matches!((self.url(), other.url()), (Ok(a), Ok(b)) if a == b)
            && self.ca_file == other.ca_file
            && self.ssh_profile == other.ssh_profile
            && CstpGateway::same_route(self.vpn.as_ref(), other.vpn.as_ref())
    }

    pub fn same_auth_identity(&self, other: &Self) -> bool {
        self.auth == other.auth && self.same_platform(other)
    }

    pub fn vm_connection(&self, vmid: u32) -> Option<Uuid> {
        self.vm_connections
            .iter()
            .find(|link| link.vmid == vmid)
            .map(|link| link.profile)
    }

    pub fn set_vm_connection(&mut self, vmid: u32, profile: Option<Uuid>) {
        if let Some(profile) = profile {
            if let Some(existing) = self
                .vm_connections
                .iter_mut()
                .find(|link| link.vmid == vmid)
            {
                existing.profile = profile;
            } else {
                self.vm_connections.push(PveVmConnection { vmid, profile });
            }
        } else {
            self.vm_connections.retain(|link| link.vmid != vmid);
        }
    }

    pub fn remove_vm_connection(&mut self, profile: Uuid) {
        self.vm_connections.retain(|link| link.profile != profile);
    }
}

// PVE uses the same realm-name syntax for realms and token names.
fn valid_realm(name: &str) -> bool {
    name.len() >= 2
        && name.as_bytes()[0].is_ascii_alphabetic()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn valid_account(account: &str) -> bool {
    let Some((user, realm)) = account.rsplit_once('@') else {
        return false;
    };
    !user.is_empty()
        && !user.chars().any(|c| c.is_control() || c.is_whitespace())
        && !user.contains(['/', ':'])
        && valid_realm(realm)
}

fn valid_token_id(id: &str) -> bool {
    let Some((account, token)) = id.rsplit_once('!') else {
        return false;
    };
    id.len() <= 512 && !account.contains('=') && valid_account(account) && valid_realm(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> PveConfig {
        PveConfig {
            auth: PveAuth::ApiToken("operator@pve!desktop".into()),
            ..Default::default()
        }
    }

    #[test]
    fn password_fields_resolve_a_single_account_before_authentication() {
        for (username, realm, expected) in [
            ("root", "", "root@pam"),
            ("operator", "pve", "operator@pve"),
            ("operator@pve", "", "operator@pve"),
            (
                "alice@example.org",
                "directory",
                "alice@example.org@directory",
            ),
            (
                "alice@example.org@directory",
                "",
                "alice@example.org@directory",
            ),
        ] {
            assert_eq!(
                PveAuth::password_account(username, realm)
                    .unwrap()
                    .identity(),
                expected
            );
        }
        assert_eq!(
            PveAuth::password_account("root", "bad/realm")
                .unwrap_err()
                .field(),
            Some(key::PVE_REALM)
        );
        assert_eq!(
            PveAuth::password_account("", "pve").unwrap_err().field(),
            Some(key::PVE_USERNAME)
        );
    }

    #[test]
    fn pve_password_account_requires_a_username_and_realm() {
        for account in [
            "alice",
            "@pam",
            "root@1realm",
            "user\n@pam",
            "root account@pam",
            "a/b@pam",
        ] {
            let settings = PveConfig {
                auth: PveAuth::Password(account.into()),
                ..Default::default()
            };
            assert_eq!(
                settings.validate().unwrap_err().field(),
                Some(key::PVE_USERNAME)
            );
        }
    }

    #[test]
    fn pve_profile_requires_an_https_origin_and_a_proxmox_token_id() {
        for endpoint in [
            "http://node",
            "https://@node",
            "https:///node",
            "https://node/..",
            "https://node:0",
            "https://node?q=1",
            "https://node#bad",
        ] {
            assert_eq!(
                PveConfig {
                    endpoint: endpoint.into(),
                    ..profile()
                }
                .validate()
                .unwrap_err()
                .field(),
                Some(key::PVE_ENDPOINT)
            );
        }
        for token_id in [
            "user",
            "@pve!token",
            "user@pve!token=secret",
            "user@pve!t",
            "user@1pve!token",
            "user@pve!bad:name",
            "user@pve!token\r\n",
        ] {
            assert_eq!(
                PveConfig {
                    auth: PveAuth::ApiToken(token_id.into()),
                    ..profile()
                }
                .validate()
                .unwrap_err()
                .field(),
                Some(key::PVE_TOKEN_ID)
            );
        }
        assert!(
            PveConfig {
                endpoint: "https://[::1]:8006/".into(),
                auth: PveAuth::ApiToken("dev@example.org@realm!rustterm.client".into()),
                ..profile()
            }
            .validate()
            .is_ok()
        );
    }
}
