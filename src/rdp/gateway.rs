//! HTTPS RD Gateway endpoint and RDS session-host trust boundaries.
use super::transport::DesktopStream;
use super::{RdpConfig, RdpError, Result, Secret};
use crate::config::rdp::endpoints::{endpoint, validate_broker_target};
use rustrdp::gateway::Policy;
use std::{sync::Arc, time::Duration};

mod auth;
mod transport;
#[cfg(test)]
mod transport_tests;

/// Gateway identity is tied to the saved profile, never to a broker's
/// temporary desktop identity or delegated RDSTLS password token.
#[derive(Clone)]
pub(super) struct Gateway {
    endpoint: String,
    account: String,
    password: Arc<Secret>,
    kerberos: Option<url::Url>,
}

impl Gateway {
    pub fn new(
        config: &RdpConfig,
        desktop: Arc<Secret>,
        independent: Option<Secret>,
    ) -> Result<Self> {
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
        let (account, password) = match (&config.gateway_account, independent) {
            (None, None) if !config.security.card_logon() => (
                sspi::Username::new(&config.username, config.domain.as_deref()),
                desktop,
            ),
            (Some(account), Some(password)) if !password.expose().is_empty() => (
                sspi::Username::new(&account.username, None),
                Arc::new(password),
            ),
            _ => return Err(RdpError::GatewayPassword),
        };
        let account = account.map_err(|_| RdpError::InvalidConfig)?;
        Ok(Self {
            endpoint: endpoint.to_owned(),
            kerberos: if config.security.gateway_mode == crate::config::RdpGatewayMode::Kerberos {
                Some(config.security.kdc_url().ok_or(RdpError::InvalidConfig)?)
            } else {
                None
            },
            account: account.inner().to_owned(),
            password,
        })
    }

    pub async fn open(&self, config: &RdpConfig) -> Result<DesktopStream> {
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
        config.printer_queues.clear();
    }
    if all || flags & 4 != 0 {
        config.serial_ports.clear();
        config.parallel_ports.clear();
    }
    if all || flags & 8 != 0 {
        config.clipboard = false;
        config.clipboard_files = false;
    }
    if all || flags & 16 != 0 {
        config.portable = false;
        config.portable_devices.clear();
        config.usb_devices.clear();
        config.camera = false;
        config.camera_devices.clear();
    }
    if all {
        config.smart_card = false;
        config.webauthn = false;
        config.location = false;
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
    #[test]
    fn gateway_never_reuses_the_desktop_password_for_an_independent_account() {
        use crate::config::RdpGatewayAccount;
        let mut c = RdpConfig {
            host: "desktop.example.org".into(),
            username: "desk".into(),
            gateway: Some("gateway.example.org".into()),
            gateway_account: Some(Box::new(RdpGatewayAccount {
                username: r"EDGE\gate".into(),
                credential: None,
            })),
            ..Default::default()
        };
        let target = Arc::new(Secret::new("desktop".into()));
        assert!(Gateway::new(&c, target.clone(), None).is_err());
        let gateway =
            Gateway::new(&c, target.clone(), Some(Secret::new("gateway".into()))).unwrap();
        assert_eq!(gateway.account, r"EDGE\gate");
        assert_eq!(gateway.password.expose(), "gateway");
        c.gateway_account = None;
        assert!(Gateway::new(&c, target.clone(), Some(Secret::new("other".into()))).is_err());
        assert_eq!(
            Gateway::new(&c, target, None).unwrap().password.expose(),
            "desktop"
        );
    }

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
            location: true,
            portable: true,
            portable_devices: vec!["aa".repeat(32)],
            usb_devices: vec!["1234:abcd".into()],
            serial_ports: vec!["COM1".into()],
            parallel_ports: vec!["LPT2".into()],
            clipboard: true,
            clipboard_files: true,
            ..Default::default()
        };
        let gateway =
            Gateway::new(&config, Arc::new(Secret::new("temporary".into())), None).unwrap();
        assert_eq!(gateway.endpoint, "gateway.example:4443");
        assert_eq!(gateway.account, "DOMAIN\\user");
        let policy = Policy {
            redirection_flags: Some(0x11),
            ..Default::default()
        };
        let restrictions = apply_policy(&mut config, &policy);
        assert!(!restrictions.live_drives && !config.clipboard_files);
        assert!(config.clipboard && config.printer);
        assert!(!config.camera && config.usb_devices.is_empty());
        assert!(!config.portable && config.portable_devices.is_empty());
        let policy = Policy {
            redirection_flags: Some(0x40000000),
            idle_timeout_minutes: Some(2),
        };
        let restrictions = apply_policy(&mut config, &policy);
        assert_eq!(
            restrictions.idle_timeout,
            Some(std::time::Duration::from_secs(120))
        );
        assert!(
            !config.location
                && !config.clipboard
                && !config.printer
                && !config.smart_card
                && !config.webauthn
        );
        assert!(config.serial_ports.is_empty() && config.parallel_ports.is_empty());
    }
}
