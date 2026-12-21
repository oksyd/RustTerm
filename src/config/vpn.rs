//! Public route identity. Credentials (including WireGuard configurations) stay in the vault.
use super::{CredentialRef, CstpGateway, Result, Uuid, WireGuardGateway, invalid};
use crate::i18n::messages as key;
use serde::{Deserialize, Serialize};

// The two strict schemas are disjoint: existing AnyConnect profiles have url and
// username, while a WireGuard profile has only endpoint and a credential reference.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum VpnGateway {
    AnyConnect(CstpGateway),
    WireGuard(WireGuardGateway),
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
        }
    }

    pub fn credential(&self) -> Option<CredentialRef> {
        match self {
            Self::AnyConnect(g) => g.credential,
            Self::WireGuard(g) => g.credential,
        }
    }

    pub fn set_credential(&mut self, value: Option<CredentialRef>) {
        match self {
            Self::AnyConnect(g) => g.credential = value,
            Self::WireGuard(g) => g.credential = value,
        }
    }

    pub fn validate(&self) -> Result<()> {
        match self {
            Self::AnyConnect(g) => g.validate(),
            Self::WireGuard(g) => g.validate(),
        }
    }

    pub fn same_identity(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::AnyConnect(a), Self::AnyConnect(b)) => a.same_identity(b),
            (Self::WireGuard(a), Self::WireGuard(b)) => a == b,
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
