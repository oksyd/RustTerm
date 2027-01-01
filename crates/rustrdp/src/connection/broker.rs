//! RDS collection routing and NLA session host redirection.
use crate::{Error, Result, wire::Reader};

/// Negotiate NLA using an authenticated broker's opaque load balancing token.
pub fn broker_request(routing_token: &[u8]) -> Result<Vec<u8>> {
    super::NegotiationMode::Nla.request(Some(routing_token))
}

/// MS-RDPBCGR 2.2.13.1 redirection for an NLA session. Addresses and account
/// names are server assertions, not authorization to forward credentials.
pub struct BrokerRedirection<'a> {
    /// Include this ID in the next CS_CLUSTER.
    pub session_id: u32,
    /// Candidate hosts in order of preference for TLS name verification.
    pub targets: Vec<String>,
    /// Use only on the redirected X.224 request, never as a password.
    pub routing_token: Option<&'a [u8]>,
    /// Optional account from the broker.
    pub username: Option<String>,
    /// Optional account domain from the broker.
    pub domain: Option<String>,
}

impl<'a> BrokerRedirection<'a> {
    /// Parse the enhanced redirection payload returned by
    /// [`super::Connector::server_redirection`]. Reject handoffs that would
    /// require a different authentication mechanism or an unsolicited TSV URL.
    pub fn parse(data: &'a [u8]) -> Result<Self> {
        Self::parse_for_route(data, None)?.ok_or(Error::Invalid("informational broker redirection"))
    }

    /// Decode a broker response to the X.224 routing token supplied by the
    /// caller. MS-RDPBCGR 2.2.13.1 requires a byte-for-byte match when the
    /// server echoes the client's TSV URL, including on an informational PDU.
    /// Returns None for LB_NOREDIRECT.
    pub fn parse_for_route(data: &'a [u8], sent: Option<&[u8]>) -> Result<Option<Self>> {
        Self::from_packet(super::ServerRedirection::parse(data)?, sent)
    }

    /// Interpret an already parsed handoff using the original X.224 route.
    pub fn from_packet(
        packet: super::ServerRedirection<'a>,
        sent: Option<&[u8]>,
    ) -> Result<Option<Self>> {
        let super::ServerRedirection {
            session_id,
            flags,
            fields,
        } = packet;
        let mut reader = Reader::new(fields);
        const NLA_FLAGS: u32 =
            0x1 | 0x2 | 0x4 | 0x8 | 0x20 | 0x100 | 0x200 | 0x800 | 0x80 | 0x1000 | 0x2000;
        if flags & !NLA_FLAGS != 0 || flags & 0x24 == 0x20 {
            return Err(Error::Unsupported("broker redirection flags"));
        }
        let mut field = |mask| {
            (flags & mask != 0)
                .then(|| read_field(&mut reader))
                .transpose()
        };
        let address = field(1)?.map(read_name).transpose()?;
        let routing_token = field(2)?.filter(|_| address.is_none());
        let username = field(4)?.map(read_name).transpose()?;
        let domain = field(8)?.map(read_name).transpose()?;
        let fqdn = field(0x100)?.map(read_name).transpose()?;
        let netbios = field(0x200)?.map(read_name).transpose()?;
        if let Some(tsv_url) = field(0x1000)?
            && (tsv_url.is_empty() || Some(tsv_url) != sent)
        {
            return Err(Error::Invalid("broker TSV URL echo"));
        }
        let mut targets = Vec::new();
        for name in [fqdn, address, netbios].into_iter().flatten() {
            add_target(&mut targets, name)?;
        }
        if let Some(bytes) = field(0x800)? {
            let mut list = Reader::new(bytes);
            let count = list.u32_le()?;
            if count > 64 {
                return Err(Error::Limit("broker address count"));
            }
            for _ in 0..count {
                add_target(&mut targets, read_name(read_field(&mut list)?)?)?;
            }
            list.finish()?;
        }
        let informational = flags & 0x80 != 0;
        if !matches!(reader.remaining_len(), 0 | 8)
            || (!informational && targets.is_empty() && routing_token.is_none())
        {
            return Err(Error::Invalid("broker redirection data"));
        }
        Ok((!informational).then_some(Self {
            session_id,
            targets,
            routing_token,
            username,
            domain,
        }))
    }
}

fn add_target(targets: &mut Vec<String>, name: String) -> Result<()> {
    if name.is_empty() {
        return Err(Error::Invalid("empty broker target"));
    }
    if !targets.contains(&name) {
        targets.push(name);
    }
    Ok(())
}

fn read_field<'a>(reader: &mut Reader<'a>) -> Result<&'a [u8]> {
    let size = reader.u32_le()? as usize;
    reader.take(size)
}

fn read_name(data: &[u8]) -> Result<String> {
    let error = Error::Invalid("broker redirection name");
    if data.len() > 512 || !data.len().is_multiple_of(2) {
        return Err(error);
    }
    let bytes = data.strip_suffix(&[0, 0]).ok_or(error)?;
    let units = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_le_bytes);
    char::decode_utf16(units)
        .map(|unit| match unit {
            Ok(c) if !c.is_control() => Ok(c),
            _ => Err(Error::Invalid("broker redirection name")),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::SecurityProtocol;

    #[test]
    fn broker_verifies_the_original_collection_even_for_informational_redirects() {
        let route = b"tsv://MS Terminal Services Plugin.1.Payroll";
        let mut packet = vec![0, 0, 0, 4, 0, 0, 22, 0, 0, 0, 2, 0x38, 0, 0];
        // LB_CLIENT_TSV_URL precedes LB_TARGET_NET_ADDRESSES on the wire.
        let addresses = b"\x01\0\0\0\x08\0\0\0:\0:\0\x31\0\0\0";
        for field in [b"Cookie: msts=321\r\n".as_slice(), route, addresses] {
            packet.extend_from_slice(&(field.len() as u32).to_le_bytes());
            packet.extend_from_slice(field);
        }
        let len = (packet.len() - 2) as u16;
        packet[4..6].copy_from_slice(&len.to_le_bytes());
        assert!(BrokerRedirection::parse(&packet).is_err());
        for info in [false, true] {
            packet[10] = if info { 0x82 } else { 2 };
            let next = BrokerRedirection::parse_for_route(&packet, Some(route)).unwrap();
            assert_eq!(next.is_none(), info);
            if let Some(next) = next {
                assert_eq!(next.routing_token, Some(b"Cookie: msts=321\r\n".as_slice()));
                assert_eq!(next.targets, ["::1"]);
            }
            let other = b"tsv://MS Terminal Services Plugin.1.payroll";
            assert!(BrokerRedirection::parse_for_route(&packet, Some(other)).is_err());
            assert!(BrokerRedirection::parse_for_route(&packet, None).is_err());
        }
    }

    #[test]
    fn broker_redirects_use_nla_and_preserve_the_cluster_session() {
        let mut pdu = vec![0, 0, 0, 4, 0, 0, 42, 0, 0, 0, 3, 9, 0, 0];
        let wide = |text: &str| {
            text.encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<u8>>()
        };
        let ip = wide("192.0.2.1\0");
        let mut list = 1u32.to_le_bytes().to_vec();
        list.extend((ip.len() as u32).to_le_bytes());
        list.extend(&ip);
        for field in [
            ip,
            b"Cookie: msts=123\r\n".to_vec(),
            wide("session.example\0"),
            list,
        ] {
            pdu.extend((field.len() as u32).to_le_bytes());
            pdu.extend(&field);
        }
        let len = (pdu.len() - 2) as u16;
        pdu[4..6].copy_from_slice(&len.to_le_bytes());
        let next = BrokerRedirection::parse(&pdu).unwrap();
        assert_eq!(next.targets, ["session.example", "192.0.2.1"]);
        assert!(next.routing_token.is_none());
        // The one-byte outer pad in MS-RDPBCGR 4.6 is outside the inner
        // Length. Its value, like that of the two leading bytes, is ignored.
        let mut padded = pdu.clone();
        padded[..2].copy_from_slice(&[0x5f, 0x59]);
        padded.push(0xa5);
        assert_eq!(
            BrokerRedirection::parse(&padded).unwrap().targets,
            next.targets
        );
        let mut wrong_kind = padded.clone();
        wrong_kind[2..4].copy_from_slice(&0x0040u16.to_le_bytes());
        assert!(BrokerRedirection::parse(&wrong_kind).is_err());
        padded.push(0);
        assert!(BrokerRedirection::parse(&padded).is_err());
        for end in 0..pdu.len() {
            assert!(BrokerRedirection::parse(&pdu[..end]).is_err());
        }
        let packet = broker_request(b"Cookie: msts=123\r\n").unwrap();
        assert_eq!(&packet[11..packet.len() - 8], b"Cookie: msts=123\r\n");
        assert_eq!(
            &packet[packet.len() - 8..],
            &super::super::negotiation_request()[11..]
        );
        for (id, flags, session) in [(None, 0x15, 0), (Some(next.session_id), 0x17, 42)] {
            let packet =
                crate::Connector::new(crate::ClientConfig::default(), SecurityProtocol::Hybrid)
                    .unwrap()
                    .with_server_redirection(id)
                    .start()
                    .unwrap();
            assert!(
                packet
                    .windows(12)
                    .any(|block| block == [4, 192, 12, 0, flags, 0, 0, 0, session, 0, 0, 0])
            );
        }
    }
}
