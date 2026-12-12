//! HTTPS RD Gateway endpoint and RDS session-host trust boundaries.
use super::{RdpConfig, RdpError, Result, Secret};
use crate::session::stream::NetworkStream;
use rustrdp::gateway::Policy;
use std::{
    net::{IpAddr, Ipv6Addr},
    sync::Arc,
    time::Duration,
};

mod auth;
mod transport;
#[cfg(test)]
mod transport_tests;

pub(crate) fn validate_broker_target(value: &str) -> bool {
    value.parse::<IpAddr>().is_ok()
        || (value.len() <= 253
            && value.bytes().any(|byte| byte.is_ascii_alphabetic())
            && value.split('.').all(|label| {
                (1..=63).contains(&label.len())
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            }))
}

pub(crate) fn validate_gateway(value: &str) -> bool {
    endpoint(value).is_some()
}

fn endpoint(value: &str) -> Option<&str> {
    let authority = value.trim_prefix("https://").trim_suffix('/');
    let port = if let Some(ip) = authority.strip_prefix('[') {
        let (host, tail) = ip.split_once(']')?;
        host.parse::<Ipv6Addr>().ok()?;
        tail
    } else {
        let (host, tail) = authority.split_at(authority.find(':').unwrap_or(authority.len()));
        if !validate_broker_target(host) {
            return None;
        }
        tail
    };
    if !port.is_empty() {
        let digits = port.strip_prefix(':')?;
        if !digits.bytes().all(|c| c.is_ascii_digit()) || digits.parse::<u16>().ok()? == 0 {
            return None;
        }
    }
    Some(authority)
}

/// Gateway identity is tied to the saved profile, never to a broker's
/// temporary desktop identity or delegated RDSTLS password token.
pub(super) struct Gateway {
    endpoint: String,
    account: String,
    password: Arc<Secret>,
}

impl Gateway {
    pub fn new(config: &RdpConfig, password: Arc<Secret>) -> Result<Self> {
        if config.vpn.is_some()
            || config.ssh_profile.is_some()
            || !validate_broker_target(&config.host)
        {
            return Err(RdpError::InvalidConfig);
        }
        let endpoint = config
            .gateway
            .as_deref()
            .and_then(endpoint)
            .ok_or(RdpError::InvalidConfig)?;
        let account = sspi::Username::new(&config.username, config.domain.as_deref())
            .map_err(|_| RdpError::InvalidConfig)?;
        Ok(Self {
            endpoint: endpoint.to_owned(),
            account: account.inner().to_owned(),
            password,
        })
    }

    pub async fn open(&self, config: &RdpConfig) -> Result<NetworkStream> {
        transport::connect(self, config).await
    }
}

pub(super) struct Restrictions {
    pub live_drives: bool,
    pub idle_timeout: Option<Duration>,
}

/// MS-TSGU 2.2.5.3.7 HTTP_TUNNEL_REDIR_FLAGS. Restrictions apply only to
/// this tunnel and can never turn on a device the user left disabled.
pub(super) fn apply_policy(config: &mut RdpConfig, policy: &Policy) -> Restrictions {
    let flags = policy.redirection_flags.unwrap_or_default();
    let all = flags & 0x4000_0000 != 0;
    let drives = !all && flags & 1 == 0;
    if !drives {
        config.shared_folders.clear();
        config.clipboard_files = false;
    }
    if all || flags & 2 != 0 {
        config.printer = false;
    }
    if all || flags & 4 != 0 {
        config.serial_port = None;
    }
    if all || flags & 8 != 0 {
        config.clipboard = false;
        config.clipboard_files = false;
    }
    if all || flags & 16 != 0 {
        config.usb_device = None;
        config.camera = false;
    }
    if all {
        config.smart_card = false;
        config.webauthn = false;
        config.audio_input = false;
    }
    let idle_timeout = policy
        .idle_timeout_minutes
        .filter(|&m| m != 0)
        .map(|m| Duration::from_secs(u64::from(m) * 60));
    Restrictions {
        live_drives: drives,
        idle_timeout,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_applies_device_restrictions_before_connecting_the_desktop() {
        let mut config = RdpConfig {
            host: "session.example".into(),
            gateway: Some("https://gateway.example:4443/".into()),
            domain: Some("DOMAIN".into()),
            username: "user".into(),
            camera: true,
            printer: true,
            smart_card: true,
            webauthn: true,
            usb_device: Some("1234:abcd".into()),
            serial_port: Some("COM1".into()),
            clipboard: true,
            clipboard_files: true,
            ..Default::default()
        };
        let gateway = Gateway::new(&config, Arc::new(Secret::new("temporary".into()))).unwrap();
        assert_eq!(gateway.endpoint, "gateway.example:4443");
        assert_eq!(gateway.account, "DOMAIN\\user");
        let policy = Policy {
            redirection_flags: Some(0x11),
            ..Default::default()
        };
        let restrictions = apply_policy(&mut config, &policy);
        assert!(!restrictions.live_drives && !config.clipboard_files);
        assert!(config.clipboard && config.printer);
        assert!(!config.camera && config.usb_device.is_none());
        let policy = Policy {
            redirection_flags: Some(0x40000000),
            idle_timeout_minutes: Some(2),
        };
        let restrictions = apply_policy(&mut config, &policy);
        assert_eq!(
            restrictions.idle_timeout,
            Some(std::time::Duration::from_secs(120))
        );
        assert!(!config.clipboard && !config.printer && !config.smart_card && !config.webauthn);
        assert!(config.serial_port.is_none());
    }

    #[test]
    fn gateway_endpoints_reject_credentials_paths_and_ambiguous_authorities() {
        for valid in [
            "gateway",
            "gw.example:8443",
            "https://gw.example/",
            "192.0.2.44",
            "[2001:db8::1]:443",
        ] {
            assert!(validate_gateway(valid), "{valid}");
        }
        for invalid in [
            "",
            "https://",
            "http://gw",
            "gw:",
            "gw:0",
            "gw:65536",
            "gw:abc",
            "gw:443:22",
            "bad name",
            "gw\\server",
            "gw?x",
            "user:pwd@gw",
            "gw/a",
            "[gw]",
            "[::1]more",
            "gw\r\n",
        ] {
            assert!(!validate_gateway(invalid), "{invalid}");
        }
        for valid in ["server-1.example", "192.0.2.1", "2001:db8::1"] {
            assert!(validate_broker_target(valid), "{valid}");
        }
        for invalid in [
            "*.example",
            ".example",
            "host..org",
            "host:3389",
            "host.",
            "https://host/",
            "-abc",
            "abc-",
            "user@domain",
            "127.1",
            "001.2.3.4",
            "host\0",
        ] {
            assert!(!validate_broker_target(invalid), "{invalid}");
        }
    }
}
