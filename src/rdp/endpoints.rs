//! Validate saved RDS endpoints even on builds without gateway transports.
use std::net::{IpAddr, Ipv6Addr};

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

pub(super) fn endpoint(value: &str) -> Option<&str> {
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

#[cfg(test)]
mod tests {
    use super::*;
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
