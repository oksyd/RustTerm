use super::*;
use rustrdp::connection::NegotiationMode;

/// An RD Gateway account independent of the original desktop identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RdpGatewayAccount {
    pub username: String,
    pub credential: Option<CredentialRef>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RdpGatewayMode {
    #[default]
    Auto,
    Kerberos,
}

/// Both the profile editor and encrypted sync bind a separate gateway
/// password only to the endpoint, account and policy that will use it.
#[derive(PartialEq, Eq, Serialize)]
pub struct RdpGatewayIdentity<'a> {
    endpoint: &'a str,
    username: &'a str,
    mode: RdpGatewayMode,
    kdc: Option<&'a str>,
}

impl<'a> RdpGatewayIdentity<'a> {
    pub fn new(
        endpoint: &'a str,
        username: &'a str,
        mode: RdpGatewayMode,
        kdc: Option<&'a str>,
    ) -> Self {
        Self {
            endpoint,
            username,
            mode,
            kdc: kdc.filter(|_| mode == RdpGatewayMode::Kerberos),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RdpAuthentication {
    #[default]
    Ntlm,
    Kerberos,
    SmartCard,
    Tls,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RdpSecurity {
    pub authentication: RdpAuthentication,
    pub restricted_admin: bool,
    pub gateway_mode: RdpGatewayMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kdc: Option<String>,
    /// SHA-256 of the selected public certificate. Never store a PIN or a provider path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card_certificate: Option<String>,
}

impl RdpSecurity {
    pub(super) fn is_default(&self) -> bool {
        self == &Self::default()
    }
    pub fn requires_kdc(&self) -> bool {
        self.kerberos() || self.gateway_mode == RdpGatewayMode::Kerberos
    }
    pub fn gateway_only_kdc(&self) -> bool {
        self.gateway_mode == RdpGatewayMode::Kerberos && !self.kerberos()
    }
    pub fn kerberos(&self) -> bool {
        self.authentication == RdpAuthentication::Kerberos || self.card_logon()
    }
    pub fn card_logon(&self) -> bool {
        self.authentication == RdpAuthentication::SmartCard
    }
    /// The KDC is always an explicit local choice. Neither server referrals
    /// nor a connection file may replace it.
    pub(crate) fn kdc_url(&self) -> Option<url::Url> {
        let input = self.kdc.as_deref()?;
        if input.len() > 1024
            || input.contains(['\\', '@'])
            || input.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return None;
        }
        let mut url = url::Url::parse(input).ok()?;
        if !url.has_host()
            || url.port() == Some(0)
            || url.fragment().is_some()
            || url.query().is_some()
        {
            return None;
        }
        match url.scheme() {
            "tcp" if matches!(url.path(), "" | "/") => {}
            "https" => {
                if url.path() == "/" {
                    url.set_path("/KdcProxy");
                }
            }
            _ => return None,
        }
        Some(url)
    }
    pub fn uses_nla(&self) -> bool {
        self.authentication != RdpAuthentication::Tls
    }
    pub fn requires_password(&self, shared_gateway: bool) -> bool {
        self.uses_nla() || shared_gateway
    }

    pub(crate) fn negotiation(&self) -> NegotiationMode {
        #[cfg(feature = "rdp-enterprise")]
        if self.restricted_admin {
            return NegotiationMode::RestrictedAdmin;
        }
        if self.uses_nla() {
            NegotiationMode::Nla
        } else {
            NegotiationMode::TlsOnly
        }
    }
}

impl RdpConfig {
    pub fn gateway_identity(&self) -> Option<RdpGatewayIdentity<'_>> {
        if self.session.public_mode {
            return None;
        }
        Some(RdpGatewayIdentity::new(
            self.gateway.as_deref()?,
            &self.gateway_account.as_ref()?.username,
            self.security.gateway_mode,
            self.security.kdc.as_deref(),
        ))
    }

    pub fn requires_password(&self) -> bool {
        self.security
            .requires_password(self.gateway.is_some() && self.gateway_account.is_none())
    }
    pub fn can_save_password(&self) -> bool {
        self.requires_password() && !self.session.public_mode && !self.security.card_logon()
    }
    pub(super) fn validate_security(&self) -> Result<()> {
        if self.security.card_logon() {
            if !self
                .security
                .card_certificate
                .as_ref()
                .is_some_and(|id| id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                return Err(
                    invalid(i18n_key::RDP_CARD_SELECT).at_field(i18n_key::RDP_AUTHENTICATION)
                );
            }
            if self.credential.is_some()
                || self.security.restricted_admin
                || self.gateway.is_some() && self.gateway_account.is_none()
            {
                return Err(
                    invalid(i18n_key::RDP_CARD_POLICY).at_field(i18n_key::RDP_AUTHENTICATION)
                );
            }
        } else if self.security.card_certificate.is_some() {
            return Err(invalid(i18n_key::RDP_CARD_SELECT).at_field(i18n_key::RDP_AUTHENTICATION));
        }
        if let Some(account) = &self.gateway_account {
            if self.gateway.is_none()
                || self.session.public_mode && account.credential.is_some()
                || account.credential.is_some() && account.credential == self.credential
            {
                return Err(invalid(i18n_key::RDP_GATEWAY_ACCOUNT_INVALID)
                    .at_field(i18n_key::RDP_GATEWAY_USER));
            }
            validate_text(&account.username, 255, i18n_key::RDP_GATEWAY_USER)
                .map_err(|error| error.at_field(i18n_key::RDP_GATEWAY_USER))?;
            validate_reference(&account.credential)?;
        }
        if self.security.requires_kdc() != self.security.kdc_url().is_some()
            || (!self.security.requires_kdc() && self.security.kdc.is_some())
        {
            return Err(invalid(i18n_key::RDP_KDC_INVALID).at_field(i18n_key::RDP_KDC));
        }
        if self.security.gateway_mode == RdpGatewayMode::Kerberos {
            let dns = self
                .gateway
                .as_deref()
                .and_then(|s| {
                    s.trim_prefix("https://")
                        .trim_suffix('/')
                        .parse::<hyper::http::uri::Authority>()
                        .ok()
                })
                .is_some_and(|a| {
                    a.host().contains('.') && a.host().parse::<std::net::IpAddr>().is_err()
                });
            let domain = if let Some(a) = &self.gateway_account {
                a.username.contains(['@', '\\'])
            } else {
                self.domain.is_some() || self.username.contains(['@', '\\'])
            };
            if !dns || !domain {
                return Err(invalid(i18n_key::RDP_KERBEROS_GATEWAY).at_field(i18n_key::RDP_GATEWAY));
            }
        }
        if self.security.kerberos() {
            if self.host.parse::<std::net::IpAddr>().is_ok() || !self.host.contains('.') {
                return Err(
                    invalid(i18n_key::RDP_KERBEROS_TARGET).at_field(i18n_key::WORKSPACE_HOST)
                );
            }
            if self.domain.is_none() && !self.username.contains(['@', '\\']) {
                return Err(
                    invalid(i18n_key::RDP_KERBEROS_DOMAIN).at_field(i18n_key::WORKSPACE_USERNAME)
                );
            }
        }
        if !self.security.uses_nla()
            && (self.security.restricted_admin
                || self.credential.is_some() && !self.requires_password())
        {
            return Err(
                invalid(i18n_key::RDP_INTERACTIVE_CONFLICT).at_field(i18n_key::RDP_AUTHENTICATION)
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn smart_card_logon_needs_an_explicit_card_and_never_reuses_the_pin() {
        let mut c = RdpConfig {
            host: "desktop.example.org".into(),
            username: "user@example.org".into(),
            ..Default::default()
        };
        c.security.authentication = RdpAuthentication::SmartCard;
        c.security.kdc = Some("tcp://dc.example.org:88".into());
        assert!(c.validate().is_err());
        c.smart_card = true;
        for id in ["bad".to_string(), "zz".repeat(32)] {
            c.security.card_certificate = Some(id);
            assert!(c.validate().is_err());
        }
        c.security.card_certificate = Some("ab".repeat(32));
        c.validate().unwrap();
        assert!(c.security.kerberos() && c.requires_password() && !c.can_save_password());
        assert_eq!(
            toml::from_str::<RdpConfig>(&toml::to_string(&c).unwrap()).unwrap(),
            c
        );
        assert!(c.export_rdp().is_err());
        c.credential = Some(CredentialRef::new());
        assert!(c.validate().is_err());
        c.credential = None;
        c.gateway = Some("edge.example.org".into());
        assert!(c.validate().is_err());
        c.gateway_account = Some(Box::new(RdpGatewayAccount {
            username: "edge".into(),
            credential: None,
        }));
        c.validate().unwrap();
        c.security.restricted_admin = true;
        assert!(c.validate().is_err());
        c.security.restricted_admin = false;
        c.security.authentication = RdpAuthentication::Ntlm;
        assert!(c.validate().is_err());
    }

    #[test]
    fn kerberos_requires_a_dns_target_a_domain_and_one_explicit_kdc() {
        let mut c = RdpConfig {
            host: "desktop.example.org".into(),
            username: "user@example.org".into(),
            ..Default::default()
        };
        c.security.authentication = RdpAuthentication::Kerberos;
        assert!(c.validate().is_err());
        for endpoint in [
            "tcp://dc.example.org:88",
            "https://proxy.example.org/KdcProxy",
            "https://[::1]:443",
        ] {
            c.security.kdc = Some(endpoint.into());
            c.validate().unwrap();
            let bytes = toml::to_string(&c).unwrap();
            assert_eq!(toml::from_str::<RdpConfig>(&bytes).unwrap(), c);
        }
        for endpoint in [
            "http://proxy.example.org",
            "https://user:pw@host",
            "tcp://dc/path",
            "tcp://dc:0",
            "tcp://dc?x",
            "file:///etc",
            "tcp://",
            "udp://dns",
            "https://proxy.example.org#x",
        ] {
            c.security.kdc = Some(endpoint.into());
            assert!(c.validate().is_err(), "{endpoint}");
        }
        c.security.kdc = Some("https://proxy.example.org".into());
        assert_eq!(c.security.kdc_url().unwrap().path(), "/KdcProxy");
        c.host = "192.0.2.1".into();
        assert!(c.validate().is_err());
        c.host = "desktop.example.org".into();
        c.username = "operator".into();
        assert!(c.validate().is_err());
        c.domain = Some("EXAMPLE.ORG".into());
        c.validate().unwrap();
        c.security.authentication = RdpAuthentication::Ntlm;
        assert!(c.validate().is_err());
    }
}
