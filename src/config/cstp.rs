//! Cisco AnyConnect SSL VPN gateway settings. Secrets are held in the OS vault.
use super::{CredentialRef, Result, credentials::validate_reference, invalid};
use crate::i18n::messages as key;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CstpGateway {
    pub url: String,
    pub username: String,
    pub credential: Option<CredentialRef>,
}

impl CstpGateway {
    pub(crate) fn endpoint(&self) -> Result<url::Url> {
        let invalid_url = || {
            invalid(key::CONNECTIONS_INVALID_VPN_GATEWAY)
                .at_field(key::CONNECTIONS_CSTP_GATEWAY_URL)
        };
        let authority = self
            .url
            .split_once("://")
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("https"))
            .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or_default());
        if authority.is_none_or(|host| host.is_empty() || host.contains('@'))
            || self.url.len() > 4096
            || self
                .url
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
            || self.url.contains('\\')
        {
            return Err(invalid_url());
        }
        let url = url::Url::parse(&self.url).map_err(|_| invalid_url())?;
        if !url.has_host()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port() == Some(0)
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(invalid_url());
        }

        super::validate_text(&self.username, 255, key::CONNECTIONS_CSTP_USERNAME)
            .map_err(|e| e.at_field(key::CONNECTIONS_CSTP_USERNAME))?;
        validate_reference(&self.credential)?;
        Ok(url)
    }

    pub fn validate(&self) -> Result<()> {
        self.endpoint().map(|_| ())
    }

    pub fn same_identity(&self, other: &Self) -> bool {
        self.username == other.username && self.url == other.url
    }

    /// Whether two routes reach the same gateway group with the same VPN account.
    pub fn same_route(left: Option<&Self>, right: Option<&Self>) -> bool {
        match (left, right) {
            (Some(a), Some(b)) => a.same_identity(b),
            (None, None) => true,
            _ => false,
        }
    }
}
