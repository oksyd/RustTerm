//! Public TCP proxy settings. Only the credential reference belongs on disk.
use super::{ConfigError, CredentialRef, Result, credentials::validate_reference, invalid, vpn};
use crate::i18n::messages as key;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyProtocol {
    Socks5,
    Http,
    Https,
}

impl ProxyProtocol {
    pub fn name(self) -> &'static str {
        match self {
            Self::Socks5 => "SOCKS5",
            Self::Http => "HTTP CONNECT",
            Self::Https => "HTTPS CONNECT",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProxyGateway {
    pub protocol: ProxyProtocol,
    pub endpoint: String,
    /// An empty username selects anonymous access.
    #[serde(default)]
    pub username: String,
    pub credential: Option<CredentialRef>,
}

impl ProxyGateway {
    pub fn same_identity(&self, other: &Self) -> bool {
        self.protocol == other.protocol
            && self.endpoint == other.endpoint
            && self.username == other.username
    }

    pub fn requires_credential(&self) -> bool {
        !self.username.is_empty()
    }

    pub fn validate(&self) -> Result<()> {
        self.address().map(|_| ())
    }

    /// Check an explicitly supplied password without changing its bytes.
    pub fn validate_password(&self, value: &str) -> Result<()> {
        if !self.requires_credential() {
            return Err(unexpected_credential());
        }
        let valid = match self.protocol {
            ProxyProtocol::Socks5 => value.len() <= 255,
            ProxyProtocol::Http | ProxyProtocol::Https => !value.chars().any(char::is_control),
        };
        if value.is_empty() || !valid {
            return Err(
                invalid(key::PROXY_INVALID_PASSWORD).at_field(key::CONNECTIONS_PROXY_PASSWORD)
            );
        }
        Ok(())
    }

    /// Validate the route and return the normalized, unbracketed host and port.
    pub fn address(&self) -> Result<(String, u16)> {
        let fail =
            || invalid(key::PROXY_INVALID_ENDPOINT).at_field(key::CONNECTIONS_PROXY_ENDPOINT);
        let (host, port) = self.endpoint.rsplit_once(':').ok_or_else(fail)?;
        if port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
            return Err(fail());
        }
        let port = port.parse::<std::num::NonZeroU16>().map_err(|_| fail())?;
        let host = vpn::gateway_host(host).ok_or_else(fail)?;
        self.validate_account()?;
        Ok((host, port.get()))
    }

    fn validate_account(&self) -> Result<()> {
        if !self.requires_credential() {
            return match self.credential {
                Some(_) => Err(unexpected_credential()),
                None => Ok(()),
            };
        }
        let valid = match self.protocol {
            ProxyProtocol::Socks5 => self.username.len() <= 255,
            ProxyProtocol::Http | ProxyProtocol::Https => {
                self.username.len() <= 256 && !self.username.contains(':')
            }
        };
        if !valid || self.username.trim().is_empty() || self.username.chars().any(char::is_control)
        {
            return Err(
                invalid(key::PROXY_INVALID_USERNAME).at_field(key::CONNECTIONS_PROXY_USERNAME)
            );
        }
        validate_reference(&self.credential)
            .map_err(|error| error.at_field(key::CONNECTIONS_PROXY_PASSWORD))
    }
}

fn unexpected_credential() -> ConfigError {
    invalid(key::PROXY_UNEXPECTED_CREDENTIAL).at_field(key::CONNECTIONS_PROXY_PASSWORD)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proxy() -> ProxyGateway {
        ProxyGateway {
            protocol: ProxyProtocol::Socks5,
            endpoint: "proxy.example:1080".into(),
            username: "alice".into(),
            credential: None,
        }
    }

    #[test]
    fn proxy_address_normalizes_hosts_without_losing_ipv6_or_ports() {
        let mut gateway = proxy();
        for (endpoint, host, port) in [
            ("Proxy.EXAMPLE.:1080", "proxy.example", 1080),
            ("127.0.0.1:1", "127.0.0.1", 1),
            ("[2001:db8:0::7]:65535", "2001:db8::7", 65535),
        ] {
            gateway.endpoint = endpoint.into();
            assert_eq!(gateway.address().unwrap(), (host.into(), port));
        }
    }

    #[test]
    fn proxy_address_rejects_urls_ambiguous_hosts_and_invalid_ports_without_echoing() {
        let mut gateway = proxy();
        for endpoint in [
            "https://proxy:443",
            "alice:secret@proxy:1080",
            "secret@proxy:1080",
            "proxy/path:1080",
            "proxy:1080#fragment",
            "proxy\n:1080",
            " proxy:1080",
            "2001:db8::7:1080",
            "[127.0.0.1]:1080",
            "[proxy]:1080",
            ":1080",
            "proxy",
            "proxy:",
            "proxy:0",
            "proxy:+1",
            "proxy:65536",
        ] {
            gateway.endpoint = endpoint.into();
            let error = gateway.validate().unwrap_err();
            assert_eq!(error.field(), Some(key::CONNECTIONS_PROXY_ENDPOINT));
            assert!(!format!("{error:?} {error}").contains("secret"));
        }
    }

    #[test]
    fn proxy_password_limits_apply_to_bytes_without_trimming_secrets() {
        let mut gateway = proxy();
        gateway
            .validate_password(&format!("{} ", "é".repeat(127)))
            .unwrap();
        assert!(gateway.validate_password(&"é".repeat(128)).is_err());
        for protocol in [
            ProxyProtocol::Socks5,
            ProxyProtocol::Http,
            ProxyProtocol::Https,
        ] {
            gateway.protocol = protocol;
            gateway.validate_password("   ").unwrap();
            assert!(gateway.validate_password("").is_err());
            if protocol != ProxyProtocol::Socks5 {
                gateway.validate_password(&"é".repeat(128)).unwrap();
                let error = gateway.validate_password("secret\r\n").unwrap_err();
                assert_eq!(error.field(), Some(key::CONNECTIONS_PROXY_PASSWORD));
                assert!(!format!("{error:?} {error}").contains("secret"));
            }
        }
        gateway.username.clear();
        assert!(gateway.validate_password("secret").is_err());
    }

    #[test]
    fn proxy_validation_respects_username_octets_and_authentication_scheme() {
        let mut gateway = proxy();
        gateway.username = format!("{}:", "é".repeat(127));
        gateway.validate().unwrap();
        gateway.username.push('x');
        assert!(gateway.validate().is_err());
        for protocol in [ProxyProtocol::Http, ProxyProtocol::Https] {
            gateway.protocol = protocol;
            for username in ["user:secret", "alice\r\n", " "] {
                gateway.username = username.into();
                let error = gateway.validate().unwrap_err();
                assert_eq!(error.field(), Some(key::CONNECTIONS_PROXY_USERNAME));
                assert!(!format!("{error:?} {error}").contains("secret"));
            }
        }
        gateway.username = "alice".into();
        gateway.credential = Some(CredentialRef(uuid::Uuid::nil()));
        assert!(gateway.validate().is_err());
        gateway.credential = Some(CredentialRef::new());
        gateway.validate().unwrap();
        gateway.username.clear();
        let error = gateway.validate().unwrap_err();
        assert_eq!(error.field(), Some(key::CONNECTIONS_PROXY_PASSWORD));
    }
}
