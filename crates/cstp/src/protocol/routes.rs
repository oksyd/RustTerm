use super::invalid;
use smoltcp::wire::Ipv4Cidr;
use std::{io, net::Ipv4Addr};

#[derive(Default)]
pub(crate) struct Routes {
    include: Vec<Ipv4Cidr>,
    exclude: Vec<Ipv4Cidr>,
}

impl Routes {
    pub(crate) fn allows(&self, ip: Ipv4Addr) -> bool {
        !self.exclude.iter().any(|route| route.contains_addr(&ip))
            && (self.include.is_empty()
                || self.include.iter().any(|route| route.contains_addr(&ip)))
    }

    pub(super) fn parse(headers: &[httparse::Header<'_>]) -> io::Result<Self> {
        let mut routes = Self::default();
        for header in headers {
            let list = if header.name.eq_ignore_ascii_case("X-CSTP-Split-Include") {
                &mut routes.include
            } else if header.name.eq_ignore_ascii_case("X-CSTP-Split-Exclude") {
                &mut routes.exclude
            } else {
                continue;
            };
            let value = std::str::from_utf8(header.value)
                .map_err(|_| invalid("invalid VPN split route"))?
                .trim();
            list.push(parse_network(value).ok_or_else(|| invalid("unsupported VPN split route"))?);
        }
        Ok(routes)
    }
}

fn parse_network(value: &str) -> Option<Ipv4Cidr> {
    if let Ok(cidr) = value.parse::<Ipv4Cidr>() {
        return Some(cidr);
    }
    if let Some((address, mask)) = value.split_once('/') {
        let address = address.parse().ok()?;
        let mask = mask.parse::<Ipv4Addr>().ok()?;
        return if mask.is_unspecified() {
            Some(Ipv4Cidr::new(address, 0))
        } else {
            Ipv4Cidr::from_netmask(address, mask).ok()
        };
    }
    Some(Ipv4Cidr::new(value.parse().ok()?, 32))
}
