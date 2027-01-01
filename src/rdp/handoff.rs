//! Authenticated RDS broker redirects and GNOME remote-login handoffs.
//! Tokens stay in memory and are never persisted.
use super::{RdpConfig, RdpError, Result, tls};
use base64::{Engine, engine::general_purpose::STANDARD};
use zeroize::Zeroizing;

pub(super) enum Handoff {
    RdsTls(Delegation),
    #[cfg(feature = "rdp-enterprise")]
    Broker {
        session_id: u32,
        targets: Vec<String>,
        username: Option<String>,
        domain: Option<String>,
        routing: Option<Zeroizing<Vec<u8>>>,
    },
}

/// The actual X.224 route on this leg, never inherited across redirects.
#[derive(Default)]
pub(super) struct BrokerSession {
    pub id: Option<u32>,
    #[cfg(feature = "rdp-enterprise")]
    route: Option<Zeroizing<Vec<u8>>>,
}
impl BrokerSession {
    pub fn new(_config: &RdpConfig, next: Option<&Handoff>) -> Self {
        #[cfg(feature = "rdp-enterprise")]
        let route = match next {
            None => _config
                .load_balance_info
                .as_deref()
                .map(|s| Zeroizing::new(s.as_bytes().to_vec())),
            Some(Handoff::Broker { routing, .. }) => routing.clone(),
            Some(Handoff::RdsTls(_)) => None,
        };
        Self {
            id: next.map(Handoff::session_id),
            #[cfg(feature = "rdp-enterprise")]
            route,
        }
    }
    pub fn parse(&self, data: &[u8]) -> Result<Option<Handoff>> {
        Handoff::parse(
            data,
            #[cfg(feature = "rdp-enterprise")]
            self.route.as_ref().map(|b| b.trim_suffix(b"\r\n")),
        )
    }
}

impl Handoff {
    fn parse(
        data: &[u8],
        #[cfg(feature = "rdp-enterprise")] sent: Option<&[u8]>,
    ) -> Result<Option<Self>> {
        let packet = rustrdp::connection::ServerRedirection::parse(data)?;
        let flags = packet.flags;
        if flags & 0x80 != 0 && flags & 0x1000 == 0 {
            return Ok(None); // LB_NOREDIRECT is informational.
        }
        if flags & 0x4000 != 0 {
            return Delegation::parse(packet.fields, packet.session_id, flags)
                .map(Self::RdsTls)
                .map(Some);
        }
        #[cfg(not(feature = "rdp-enterprise"))]
        return Err(RdpError::Unsupported(
            "RDS Connection Broker (rdp-enterprise)",
        ));
        #[cfg(feature = "rdp-enterprise")]
        {
            let Some(broker) = rustrdp::connection::BrokerRedirection::from_packet(packet, sent)?
            else {
                return Ok(None);
            };
            Ok(Some(Self::Broker {
                session_id: broker.session_id,
                targets: broker.targets,
                username: broker.username,
                domain: broker.domain,
                routing: broker.routing_token.map(|t| Zeroizing::new(t.to_vec())),
            }))
        }
    }

    pub fn session_id(&self) -> u32 {
        match self {
            Self::RdsTls(delegation) => delegation.session_id,
            #[cfg(feature = "rdp-enterprise")]
            Self::Broker { session_id, .. } => *session_id,
        }
    }

    pub fn apply(&self, config: &mut RdpConfig) -> Result<()> {
        match self {
            Self::RdsTls(delegation) => {
                config.username.clone_from(&delegation.username);
                config.domain.clone_from(&delegation.domain);
                config.certificate_sha256 = Some(delegation.certificate_pin.clone());
            }
            #[cfg(feature = "rdp-enterprise")]
            Self::Broker {
                targets,
                username,
                domain,
                ..
            } => {
                if config.broker_targets.is_empty() {
                    return Err(RdpError::Unsupported("RDS broker target not authorized"));
                }
                let account = sspi::Username::new(&config.username, config.domain.as_deref())
                    .map_err(|_| RdpError::InvalidConfig)?;
                let (original_name, netbios) = match account.parts() {
                    sspi::UsernameParts::UserPrincipalName(upn) => (upn.upn(), None),
                    sspi::UsernameParts::DownLevelLogonName(login) => {
                        (login.account_name(), login.netbios_domain())
                    }
                };
                let name = username.as_deref().unwrap_or(original_name);
                let account_domain = domain
                    .as_deref()
                    .or(netbios.filter(|_| !name.contains('\\')));
                let redirected = sspi::Username::new(name, account_domain)
                    .map_err(|_| RdpError::Protocol("RDS broker account"))?;
                if !account.eq_ignore_ascii_case(&redirected) {
                    return Err(RdpError::Unsupported("RDS broker changed account"));
                }
                if !targets.is_empty() {
                    // Dial exactly the configured name used for TLS. Never put
                    // an untrusted address behind an allow-listed DNS name.
                    let host = targets
                        .iter()
                        .find_map(|name| {
                            config.broker_targets.iter().find(|allowed| {
                                allowed.eq_ignore_ascii_case(name)
                                    && crate::config::rdp::endpoints::validate_broker_target(
                                        allowed,
                                    )
                            })
                        })
                        .ok_or(RdpError::Unsupported("RDS broker target not authorized"))?;
                    if !host.eq_ignore_ascii_case(&config.host) {
                        config.certificate_sha256 = None;
                    }
                    config.host.clone_from(host);
                }
                config.username = name.to_owned();
                config.domain = account_domain.filter(|d| !d.is_empty()).map(str::to_owned);
            }
        }
        Ok(())
    }

    pub fn request(
        &self,
        _mode: rustrdp::connection::NegotiationMode,
    ) -> Result<Zeroizing<Vec<u8>>> {
        use rustrdp::connection::redirection_request;
        let request = match self {
            Self::RdsTls(delegation) => redirection_request(&delegation.routing)?,
            #[cfg(feature = "rdp-enterprise")]
            Self::Broker { routing, .. } => _mode.request(routing.as_deref().map(Vec::as_slice))?,
        };
        Ok(Zeroizing::new(request))
    }
}

pub(super) struct Delegation {
    session_id: u32,
    pub username: String,
    pub domain: Option<String>,
    pub routing: Zeroizing<Vec<u8>>,
    pub authentication: Zeroizing<Vec<u8>>,
    pub certificate_pin: String,
}

impl Delegation {
    fn parse(mut data: &[u8], session_id: u32, flags: u32) -> Result<Self> {
        // Same-endpoint RDSTLS: load balance token, username, password token,
        // GUID and target certificate. Never forward the user's saved password
        // or silently follow a target address supplied by a server.
        const REQUIRED: u32 = 0x0001_c016;
        if flags & REQUIRED != REQUIRED || flags & !(REQUIRED | 8) != 0 {
            return Err(RdpError::Unsupported(
                "server redirection authentication or target",
            ));
        }
        let routing = Zeroizing::new(field(&mut data, 241)?.to_vec());
        rustrdp::connection::redirection_request(&routing)?;
        let username_bytes = field(&mut data, 512)?;
        let username = unicode(username_bytes)?;
        if username.is_empty() || username.chars().any(char::is_control) {
            return Err(RdpError::Protocol("redirection username"));
        }
        let domain_bytes = if flags & 8 != 0 {
            field(&mut data, 512)?
        } else {
            &[0, 0]
        };
        let domain = unicode(domain_bytes)?;
        if domain.chars().any(char::is_control) {
            return Err(RdpError::Protocol("redirection domain"));
        }
        let password = field(&mut data, 4096)?;
        let guid = field(&mut data, 512)?;
        if password.is_empty() || guid.is_empty() {
            return Err(RdpError::Protocol("empty handoff token"));
        }
        let encoded = field(&mut data, 32768)?;
        let encoded_certificate = unicode_body(encoded.trim_suffix(&[0, 0]))?;
        let certificate_container = STANDARD
            .decode(encoded_certificate)
            .map_err(|_| RdpError::Protocol("redirection certificate encoding"))?;
        let certificate_pin = certificate_pin(&certificate_container)?;
        if !matches!(data.len(), 0 | 8) {
            return Err(RdpError::Protocol("redirection padding"));
        }

        let mut authentication = Zeroizing::new(vec![1, 0, 2, 0, 1, 0]);
        for bytes in [guid, username_bytes, domain_bytes, password] {
            authentication.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
            authentication.extend_from_slice(bytes);
        }
        Ok(Self {
            session_id,
            username,
            domain: (!domain.is_empty()).then_some(domain),
            routing,
            authentication,
            certificate_pin,
        })
    }
}

fn certificate_pin(mut data: &[u8]) -> Result<String> {
    let mut pin = None;
    while !data.is_empty() {
        let kind = u32(&mut data)?;
        let encoding = u32(&mut data)?;
        let certificate = field(&mut data, 16384)?;
        if kind == 32 && encoding == 1 {
            if pin.is_some() {
                return Err(RdpError::Protocol("duplicate redirection certificate"));
            }
            tls::public_key(certificate)?;
            pin = Some(tls::fingerprint(certificate));
        }
    }
    pin.ok_or(RdpError::Protocol("missing redirection certificate"))
}

fn take<'a>(data: &mut &'a [u8], length: usize) -> Result<&'a [u8]> {
    let (value, rest) = data
        .split_at_checked(length)
        .ok_or(RdpError::Protocol("truncated server redirection"))?;
    *data = rest;
    Ok(value)
}
fn u32(data: &mut &[u8]) -> Result<u32> {
    let bytes = take(data, 4)?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}
fn field<'a>(data: &mut &'a [u8], limit: usize) -> Result<&'a [u8]> {
    let length = u32(data)? as usize;
    if length > limit {
        return Err(RdpError::Limit("server redirection field"));
    }
    take(data, length)
}
fn unicode(data: &[u8]) -> Result<String> {
    let body = data
        .strip_suffix(&[0, 0])
        .ok_or(RdpError::Protocol("unterminated redirection string"))?;
    unicode_body(body)
}
fn unicode_body(body: &[u8]) -> Result<String> {
    if !body.len().is_multiple_of(2) {
        return Err(RdpError::Protocol("redirection string length"));
    }
    let units: Vec<_> = body
        .as_chunks::<2>()
        .0
        .iter()
        .map(|v| u16::from_le_bytes([v[0], v[1]]))
        .collect();
    let text = String::from_utf16(&units).map_err(|_| RdpError::Protocol("redirection Unicode"))?;
    if text.contains('\0') {
        return Err(RdpError::Protocol("redirection string terminator"));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[cfg(not(feature = "rdp-enterprise"))]
    #[test]
    fn desktop_clients_do_not_follow_cross_host_broker_redirects() {
        let mut packet = vec![0, 0, 0, 4, 0, 0, 23, 0, 0, 0, 0, 1, 0, 0];
        let target = utf16("node.example.org\0");
        packet.extend((target.len() as u32).to_le_bytes());
        packet.extend(target);
        let len = (packet.len() - 2) as u16;
        packet[4..6].copy_from_slice(&len.to_le_bytes());
        assert!(matches!(
            BrokerSession::default().parse(&packet),
            Err(RdpError::Unsupported(_))
        ));
    }

    #[test]
    #[cfg(feature = "rdp-enterprise")]
    fn broker_can_split_but_not_change_a_qualified_account() {
        let mut config = RdpConfig {
            host: "cluster.example".into(),
            username: r"GROUP\alice".into(),
            broker_targets: vec!["node.example".into()],
            ..Default::default()
        };
        let redirect = |domain: &str| Handoff::Broker {
            session_id: 1,
            targets: vec!["node.example".into()],
            username: Some("alice".into()),
            domain: Some(domain.into()),
            routing: None,
        };
        assert!(redirect("OTHER").apply(&mut config).is_err());
        redirect("group").apply(&mut config).unwrap();
        assert_eq!(config.username, "alice");
        assert_eq!(config.domain.as_deref(), Some("group"));
        assert_eq!(config.host, "node.example");
    }

    #[test]
    #[cfg(feature = "rdp-enterprise")]
    fn broker_must_match_an_explicit_session_host_and_the_original_account() {
        let mut packet = vec![0, 0, 0, 4, 0, 0, 23, 0, 0, 0, 5, 1, 0, 0];
        for field in ["192.0.2.44\0", "User\0", "NODE.example\0"] {
            let field = utf16(field);
            packet.extend((field.len() as u32).to_le_bytes());
            packet.extend(field);
        }
        let len = (packet.len() - 2) as u16;
        packet[4..6].copy_from_slice(&len.to_le_bytes());
        let next = BrokerSession::default().parse(&packet).unwrap().unwrap();
        let mut config = super::super::RdpConfig {
            host: "broker.example".into(),
            username: "user".into(),
            certificate_sha256: Some("ab".repeat(32)),
            ..Default::default()
        };
        assert!(next.apply(&mut config).is_err());
        config.broker_targets = vec!["node.example.invalid".into()];
        assert!(next.apply(&mut config).is_err());
        config.broker_targets = vec!["node.example".into()];
        config.username = "other".into();
        assert!(next.apply(&mut config).is_err());
        config.username = "user".into();
        next.apply(&mut config).unwrap();
        assert_eq!(config.host, "node.example");
        assert_eq!(config.username, "User");
        assert!(config.certificate_sha256.is_none());
        assert_eq!(next.session_id(), 23);
        packet[10] |= 0x80;
        assert!(BrokerSession::default().parse(&packet).unwrap().is_none());
    }

    fn packet(domain: bool, terminated_certificate: bool) -> (Vec<u8>, Vec<u8>) {
        let pem = include_str!("../../tests/fixtures/elasticsearch/server.pem");
        let cert = STANDARD
            .decode(
                pem.lines()
                    .filter(|l| !l.starts_with("---"))
                    .collect::<String>(),
            )
            .unwrap();
        let mut container = vec![];
        for value in [32u32, 1, cert.len() as u32] {
            container.extend(value.to_le_bytes());
        }
        container.extend(&cert);
        let encoded = STANDARD.encode(container);
        let mut certificate = utf16(&encoded);
        if terminated_certificate {
            certificate.extend([0, 0]);
        }
        let mut packet = vec![0; 14];
        packet[2..4].copy_from_slice(&0x400u16.to_le_bytes());
        packet[10..14]
            .copy_from_slice(&(0x0001_c016u32 | if domain { 8 } else { 0 }).to_le_bytes());
        let mut fields = vec![b"12345".to_vec(), utf16("handoff-user\0")];
        if domain {
            fields.push(utf16("example\0"));
        }
        fields.extend([vec![0xff, 0, 1], utf16("guid\0"), certificate]);
        for field in fields {
            packet.extend((field.len() as u32).to_le_bytes());
            packet.extend(field);
        }
        packet.extend([0; 8]);
        let length = (packet.len() - 2) as u16;
        packet[4..6].copy_from_slice(&length.to_le_bytes());
        (packet, cert)
    }

    #[test]
    fn handoff_uses_the_server_token_and_delegated_certificate() {
        for domain in [false, true] {
            for terminated in [false, true] {
                let (packet, cert) = packet(domain, terminated);
                let Some(Handoff::RdsTls(handoff)) =
                    BrokerSession::default().parse(&packet).unwrap()
                else {
                    panic!("expected a delegated RDSTLS target");
                };
                assert_eq!(handoff.username, "handoff-user");
                assert_eq!(handoff.domain.as_deref(), domain.then_some("example"));
                assert_eq!(&*handoff.routing, b"12345");
                assert_eq!(handoff.certificate_pin, tls::fingerprint(&cert));
                assert!(handoff.authentication.starts_with(&[1, 0, 2, 0, 1, 0]));
                assert!(handoff.authentication.ends_with(&[3, 0, 0xff, 0, 1]));
            }
        }
    }

    #[test]
    fn enhanced_redirection_padding_is_outside_the_delegated_fields() {
        let (mut packet, cert) = packet(true, true);
        packet.push(0x7f);
        let Some(Handoff::RdsTls(target)) = BrokerSession::default().parse(&packet).unwrap() else {
            panic!("expected the delegated target");
        };
        assert_eq!(target.certificate_pin, tls::fingerprint(&cert));
        packet.push(0);
        assert!(BrokerSession::default().parse(&packet).is_err());
    }

    #[test]
    fn malformed_or_unsupported_handoffs_fail_without_exposing_tokens() {
        let (packet, _) = packet(false, false);
        for length in 0..packet.len() {
            assert!(BrokerSession::default().parse(&packet[..length]).is_err());
        }
        for flags in [0x0001_c017u32, 0x0001_8016, 0x0001_c056] {
            let mut changed = packet.clone();
            changed[10..14].copy_from_slice(&flags.to_le_bytes());
            assert!(matches!(
                BrokerSession::default().parse(&changed),
                Err(RdpError::Unsupported(_))
            ));
        }
        let mut oversized = packet;
        oversized[14..18].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(
            BrokerSession::default().parse(&oversized),
            Err(RdpError::Limit(_))
        ));
        assert!(certificate_pin(&[0; 12]).is_err());
    }
}
