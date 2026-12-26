//! One userspace WireGuard interface and peer. Only the endpoint and a vault
//! reference are persisted. Configuration contents and key bytes stay private.
use super::{ConfigError, CredentialRef, Result, credentials::validate_reference, invalid};
use crate::i18n::messages as key;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use smoltcp::wire::Ipv4Cidr;
use std::net::{IpAddr, Ipv4Addr};
use zeroize::Zeroizing;

/// The Windows credential store accepts up to 2560 bytes of UTF-16 per password.
pub const WIREGUARD_CONFIG_LIMIT: usize = 1280;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireGuardGateway {
    pub endpoint: String,
    pub credential: Option<CredentialRef>,
}

impl WireGuardGateway {
    pub fn from_config(text: &str) -> Result<Self> {
        let config = WireGuardConfig::parse(text)?;
        Ok(Self {
            endpoint: config.endpoint,
            credential: None,
        })
    }

    pub fn validate(&self) -> Result<()> {
        if endpoint(&self.endpoint)? != self.endpoint {
            return Err(error(key::CONNECTIONS_WG_INVALID_ENDPOINT));
        }
        validate_reference(&self.credential)
    }
}

type Key = Zeroizing<[u8; 32]>;

#[derive(PartialEq, Eq)]
pub(crate) struct WireGuardConfig {
    pub endpoint: String,
    pub address: Ipv4Addr,
    pub allowed_ips: Vec<Ipv4Cidr>,
    pub dns: Vec<Ipv4Addr>,
    pub mtu: usize,
    pub listen_port: u16,
    pub keepalive: Option<u16>,
    pub private_key: Key,
    pub public_key: [u8; 32],
    pub preshared_key: Option<Key>,
}

impl WireGuardConfig {
    pub(crate) fn local_public(&self) -> [u8; 32] {
        use boringtun::x25519::{PublicKey, StaticSecret};
        PublicKey::from(&StaticSecret::from(*self.private_key)).to_bytes()
    }
    pub(crate) fn allows(&self, ip: Ipv4Addr) -> bool {
        self.allowed_ips
            .iter()
            .any(|network| network.contains_addr(&ip))
    }

    pub(crate) fn parse(text: &str) -> Result<Self> {
        let fields = Fields::parse(text)?;
        let [address] = fields.addresses.as_slice() else {
            return Err(error(key::CONNECTIONS_WG_INVALID_ADDRESS));
        };
        let address = address.address();
        if address.is_unspecified() || address.is_multicast() || address.is_broadcast() {
            return Err(error(key::CONNECTIONS_WG_INVALID_ADDRESS));
        }
        if fields.allowed_ips.is_empty() {
            return Err(error(key::CONNECTIONS_WG_INVALID_ROUTES));
        }
        let mtu = fields
            .mtu
            .unwrap_or("1420")
            .parse()
            .ok()
            .filter(|mtu| (576..=1500).contains(mtu))
            .ok_or_else(|| error(key::CONNECTIONS_WG_INVALID_MTU))?;
        let keepalive = match fields.keepalive {
            None => None,
            Some(value) if value.eq_ignore_ascii_case("off") => None,
            Some(value) => Some(number(value)?).filter(|n| *n != 0),
        };
        Ok(Self {
            endpoint: endpoint(fields.endpoint.unwrap_or_default())?,
            address,
            allowed_ips: fields.allowed_ips,
            dns: fields.dns,
            mtu,
            listen_port: number(fields.listen_port.unwrap_or("0"))?,
            keepalive,
            private_key: decode_key(fields.private.unwrap_or_default())?,
            public_key: *decode_key(fields.public.unwrap_or_default())?,
            preshared_key: fields.psk.map(decode_key).transpose()?,
        })
    }
}

#[derive(Default)]
struct Fields<'a> {
    private: Option<&'a str>,
    addresses: Vec<Ipv4Cidr>,
    mtu: Option<&'a str>,
    listen_port: Option<&'a str>,
    dns: Vec<Ipv4Addr>,
    public: Option<&'a str>,
    psk: Option<&'a str>,
    endpoint: Option<&'a str>,
    keepalive: Option<&'a str>,
    allowed_ips: Vec<Ipv4Cidr>,
}

impl<'a> Fields<'a> {
    fn parse(text: &'a str) -> Result<Self> {
        if text.len() > WIREGUARD_CONFIG_LIMIT {
            return Err(error(key::CONNECTIONS_WG_INVALID_SIZE));
        }
        let mut lines = text
            .trim_start_matches('\u{feff}')
            .lines()
            .map(|line| line.split_once('#').map_or(line, |(value, _)| value).trim())
            .filter(|line| !line.is_empty());
        if text.contains('\0')
            || !lines
                .next()
                .is_some_and(|s| s.eq_ignore_ascii_case("[Interface]"))
        {
            return Err(error(key::CONNECTIONS_WG_INVALID_PROFILE));
        }
        let mut fields = Self::default();
        let mut peer = false;
        for line in lines {
            if line.eq_ignore_ascii_case("[Peer]") && !peer {
                peer = true;
                continue;
            }
            let (name, value) = line
                .split_once('=')
                .ok_or_else(|| error(key::CONNECTIONS_WG_INVALID_PROFILE))?;
            fields.set(peer, name.trim(), value.trim())?;
        }
        if !peer {
            return Err(error(key::CONNECTIONS_WG_INVALID_PROFILE));
        }
        Ok(fields)
    }

    fn set(&mut self, peer: bool, name: &str, value: &'a str) -> Result<()> {
        let field = match (peer, name.to_ascii_lowercase().as_str()) {
            (false, "privatekey") => &mut self.private,
            (false, "address") => {
                return networks(
                    value,
                    &mut self.addresses,
                    key::CONNECTIONS_WG_INVALID_ADDRESS,
                );
            }
            (false, "dns") => return self.add_dns(value),
            (false, "mtu") => &mut self.mtu,
            (false, "listenport") => &mut self.listen_port,
            (true, "publickey") => &mut self.public,
            (true, "presharedkey") => &mut self.psk,
            (true, "endpoint") => &mut self.endpoint,
            (true, "persistentkeepalive") => &mut self.keepalive,
            (true, "allowedips") => {
                return networks(
                    value,
                    &mut self.allowed_ips,
                    key::CONNECTIONS_WG_INVALID_ROUTES,
                );
            }
            // In particular, never execute wg-quick scripts or change host routing.
            _ => return Err(error(key::CONNECTIONS_WG_INVALID_SETTING)),
        };
        if field.replace(value).is_some() {
            return Err(error(key::CONNECTIONS_WG_INVALID_PROFILE));
        }
        Ok(())
    }

    fn add_dns(&mut self, value: &str) -> Result<()> {
        for server in value.split(',').map(str::trim) {
            match server.parse() {
                Ok(IpAddr::V4(ip))
                    if self.dns.len() < 4
                        && !ip.is_unspecified()
                        && !ip.is_multicast()
                        && !ip.is_broadcast() =>
                {
                    self.dns.push(ip)
                }
                Ok(IpAddr::V6(_)) => (),
                _ => return Err(error(key::CONNECTIONS_WG_INVALID_DNS)),
            }
        }
        Ok(())
    }
}

fn error(message: &'static str) -> ConfigError {
    invalid(message).at_field(key::CONNECTIONS_WG_PROFILE)
}

fn decode_key(value: &str) -> Result<Key> {
    let mut key = Zeroizing::new([0; 32]);
    if STANDARD.decode_slice(value, key.as_mut()).ok() != Some(32) || *key == [0; 32] {
        return Err(error(key::CONNECTIONS_WG_INVALID_KEY));
    }
    Ok(key)
}

fn number(value: &str) -> Result<u16> {
    value
        .parse()
        .map_err(|_| error(key::CONNECTIONS_WG_INVALID_NUMBER))
}

fn networks(value: &str, out: &mut Vec<Ipv4Cidr>, message: &'static str) -> Result<()> {
    for entry in value.split(',').map(str::trim) {
        let (ip, prefix) = entry
            .split_once('/')
            .map_or((entry, None), |(ip, mask)| (ip, Some(mask)));
        let ip: IpAddr = ip.parse().map_err(|_| error(message))?;
        let bits = if ip.is_ipv4() { 32 } else { 128 };
        let mask = prefix
            .map(str::parse::<u8>)
            .transpose()
            .map_err(|_| error(message))?
            .unwrap_or(bits);
        if mask > bits {
            return Err(error(message));
        }
        if let IpAddr::V4(ip) = ip {
            out.push(Ipv4Cidr::new(ip, mask));
        }
    }
    Ok(())
}

fn endpoint(value: &str) -> Result<String> {
    let fail = || error(key::CONNECTIONS_WG_INVALID_ENDPOINT);
    let (host, port) = value.rsplit_once(':').ok_or_else(fail)?;
    let port = port.parse::<std::num::NonZeroU16>().map_err(|_| fail())?;
    let host = super::vpn::gateway_host(host).ok_or_else(fail)?;
    Ok(super::ssh::endpoint(&host, port.get()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> String {
        format!(
            "[Interface]\nPrivateKey = {}\nAddress = 10.8.0.2/24\n\
             [Peer]\nPublicKey = {}\nEndpoint = vpn.example:51820\nAllowedIPs = 10.2.0.0/16",
            STANDARD.encode([1; 32]),
            STANDARD.encode([2; 32]),
        )
    }

    #[test]
    fn previously_imported_profiles_still_normalize_noncanonical_endpoint_ports() {
        for port in ["+51820", "051820"] {
            let text = profile().replace("51820", port);
            let gateway = WireGuardGateway::from_config(&text).unwrap();
            assert_eq!(gateway.endpoint, "vpn.example:51820");
            gateway.validate().unwrap();
        }
    }

    #[test]
    fn split_routes_match_networks_and_single_hosts_without_broadening_access() {
        let config =
            WireGuardConfig::parse(&format!("{}\nAllowedIPs = 192.0.2.1", profile())).unwrap();
        assert_eq!(config.address, Ipv4Addr::new(10, 8, 0, 2));
        assert_eq!(config.mtu, 1420);
        assert_eq!(config.listen_port, 0);
        assert!(config.dns.is_empty());
        assert!(config.preshared_key.is_none());
        assert_eq!(config.keepalive, None);
        assert!(config.allows(Ipv4Addr::new(10, 2, 255, 255)));
        assert!(config.allows(Ipv4Addr::new(192, 0, 2, 1)));
        assert!(!config.allows(Ipv4Addr::new(192, 0, 2, 2)));
        assert!(!config.allows(Ipv4Addr::new(10, 3, 0, 1)));
    }

    #[test]
    fn dual_stack_import_preserves_only_public_metadata_in_the_profile() {
        let psk = STANDARD.encode([3; 32]);
        let text = format!(
            "\u{feff}{}\nPresharedKey = {psk}\nPersistentKeepalive = 25 # seconds",
            profile()
                .replace(
                    "10.8.0.2/24",
                    "fd01::1/64, 10.8.0.2/32\nDNS=10.8.0.1, fd01::5\nMTU=1380\nListenPort=51280"
                )
                .replace("10.2.0.0/16", "::/0, 0.0.0.0/0")
                .replace("vpn.example", "[2001:db8::7]")
                .replace('\n', "\r\n")
        );
        let config = WireGuardConfig::parse(&text).unwrap();
        assert_eq!(config.endpoint, "[2001:db8::7]:51820");
        assert_eq!(config.dns, [Ipv4Addr::new(10, 8, 0, 1)]);
        assert_eq!(config.mtu, 1380);
        assert_eq!(config.listen_port, 51280);
        assert_eq!(config.keepalive, Some(25));
        assert!(config.allows(Ipv4Addr::new(203, 0, 113, 7)));
        assert_eq!(*config.private_key, [1; 32]);
        assert_eq!(config.public_key, [2; 32]);
        assert_eq!(*config.preshared_key.unwrap(), [3; 32]);

        let gateway = WireGuardGateway::from_config(&text).unwrap();
        gateway.validate().unwrap();
        assert_eq!(
            toml::to_string(&gateway).unwrap().trim(),
            "endpoint = \"[2001:db8::7]:51820\""
        );
    }

    #[test]
    fn malformed_or_ambiguous_imports_fail_without_echoing_source() {
        let private = STANDARD.encode([1; 32]);
        for (from, to) in [
            ("[Peer]", "[Peer]\n[Peer]"),
            ("[Peer]", "PostUp = run-script\n[Peer]"),
            ("[Peer]", "Address = 10.8.0.3/32\n[Peer]"),
            ("[Peer]", "MTU = 0\n[Peer]"),
            ("PrivateKey", "PublicKey"),
            ("10.8.0.2/24", "fd01::2/64"),
            ("10.2.0.0/16", "::/0"),
            ("10.2.0.0/16", "0.0.0.0/33"),
            ("10.2.0.0/16", "0.0.0.0/0, garbage"),
            ("vpn.example", "https://vpn.example"),
            ("vpn.example", "user@vpn.example"),
            ("vpn.example", "2001:db8::1"),
            ("51820", "0"),
            ("51820", "65536"),
            ("51820", "51820\nEndpoint=other.example:100"),
            ("51820", "51820\nPersistentKeepalive=-1"),
            ("PrivateKey = ", "PrivateKey = bad"),
        ] {
            let text = profile().replace(from, to);
            let error = WireGuardGateway::from_config(&text).unwrap_err();
            assert!(!format!("{error:?} {error}").contains(&private));
        }
        let zero = profile().replace(&STANDARD.encode([2; 32]), &STANDARD.encode([0; 32]));
        assert!(WireGuardGateway::from_config(&zero).is_err());
        let oversized = format!("{}\n#{}", profile(), "x".repeat(WIREGUARD_CONFIG_LIMIT));
        assert!(WireGuardGateway::from_config(&oversized).is_err());
    }
}
