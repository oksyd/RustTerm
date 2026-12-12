use super::{NegotiationResponse, negotiation_response};
use crate::{
    Error, Result,
    wire::{self, Reader},
};

/// Negotiate RDSTLS using a routing token from an authenticated server handoff.
/// Never use an account password here: the routing token precedes TLS.
pub fn redirection_request(routing_token: &[u8]) -> Result<Vec<u8>> {
    routed_request(routing_token, super::SecurityProtocol::RdsTls as u32)
}

/// Negotiate NLA using an authenticated broker's opaque load balancing token.
pub fn broker_request(routing_token: &[u8]) -> Result<Vec<u8>> {
    routed_request(routing_token, super::gcc::REQUESTED_PROTOCOLS)
}

fn routed_request(routing_token: &[u8], protocols: u32) -> Result<Vec<u8>> {
    let token = routing_token.trim_suffix(b"\r\n");
    if token.is_empty() || token.len() > 239 || token.iter().any(|b| b.is_ascii_control()) {
        return Err(Error::Invalid("redirection routing token"));
    }
    let length = 21 + token.len();
    let mut packet = vec![3, 0];
    packet.extend_from_slice(&(length as u16).to_be_bytes());
    packet.extend_from_slice(&[(length - 5) as u8, 0xe0, 0, 0, 0, 0, 0]);
    packet.extend_from_slice(token);
    packet.extend_from_slice(b"\r\n");
    packet.extend_from_slice(&[1, 0, 8, 0]);
    packet.extend_from_slice(&protocols.to_le_bytes());
    Ok(packet)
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
    /// require a different authentication mechanism or a TSV URL exchange.
    pub fn parse(data: &'a [u8]) -> Result<Self> {
        let mut reader = Reader::new(data);
        reader.skip(2)?;
        let len = reader.remaining_len();
        if reader.u16_le()? != 0x400 || usize::from(reader.u16_le()?) != len {
            return Err(Error::Invalid("server redirection header"));
        }
        let session_id = reader.u32_le()?;
        let flags = reader.u32_le()?;
        const NLA_FLAGS: u32 = 0x1 | 0x2 | 0x4 | 0x8 | 0x20 | 0x100 | 0x200 | 0x800 | 0x2000;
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
        if !matches!(reader.remaining_len(), 0 | 8)
            || (targets.is_empty() && routing_token.is_none())
        {
            return Err(Error::Invalid("broker redirection data"));
        }
        Ok(Self {
            session_id,
            targets,
            routing_token,
            username,
            domain,
        })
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

/// Require RDSTLS after [`redirection_request`]. Ordinary connections continue
/// to use NLA-only negotiation; a redirect never enables Standard RDP Security.
pub fn parse_redirection_negotiation_response(packet: &[u8]) -> Result<NegotiationResponse> {
    negotiation_response(packet, true)
}

pub(crate) fn payload(
    packet: &[u8],
    io_channel: u16,
    server: Option<u16>,
) -> Result<Option<&[u8]>> {
    if packet.first() != Some(&3) || packet.get(7) != Some(&0x68) {
        return Ok(None);
    }
    let (source, channel, data) = wire::mcs_indication(packet)?;
    if channel != io_channel {
        return Ok(None);
    }
    let mut pdus = Reader::new(data);
    while !pdus.is_empty() {
        let mut header = pdus;
        let length = usize::from(header.u16_le()?);
        if length == 0x8000 {
            return Ok(None);
        }
        if length < 6 {
            return Err(Error::Invalid("Share Control length"));
        }
        let kind = header.u16_le()?;
        // Licensing has a security header instead of a Share Control header.
        if kind & 0xfff0 != 0x10 && kind != 0x0a {
            return Ok(None);
        }
        let pdu_source = header.u16_le()?;
        let pdu = pdus.take(length)?;
        if matches!(kind, 0x0a | 0x1a) {
            if server.is_some_and(|id| id != source || (pdu_source != 0 && pdu_source != id)) {
                return Err(Error::Invalid("server redirection source"));
            }
            pdus.finish()?;
            return Ok(Some(&pdu[6..]));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::{
        SecurityProtocol, indication_frame, parse_negotiation_response_details,
    };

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

    #[test]
    fn routing_negotiation_is_bounded_and_cannot_downgrade() {
        let request = redirection_request(b"12345").unwrap();
        assert_eq!(
            usize::from(u16::from_be_bytes([request[2], request[3]])),
            request.len()
        );
        assert_eq!(usize::from(request[4]) + 5, request.len());
        assert_eq!(&request[11..18], b"12345\r\n");
        assert_eq!(&request[request.len() - 4..], &[4, 0, 0, 0]);
        assert_eq!(request, redirection_request(b"12345\r\n").unwrap());
        for token in [b"".as_slice(), b"a\r\nb", b"a\0b", &[b'x'; 240]] {
            assert!(redirection_request(token).is_err());
        }
        let mut response = [3, 0, 0, 19, 14, 0xd0, 0, 0, 0, 0, 0, 2, 1, 8, 0, 4, 0, 0, 0];
        assert_eq!(
            parse_redirection_negotiation_response(&response)
                .unwrap()
                .protocol,
            SecurityProtocol::RdsTls
        );
        assert!(parse_negotiation_response_details(&response).is_err());
        for mode in [0, 1, 2, 8] {
            response[15] = mode;
            assert!(parse_redirection_negotiation_response(&response).is_err());
        }
    }

    #[test]
    fn handoffs_are_scoped_to_the_server_and_io_channel() {
        for version in [0u16, 0x10] {
            let mut pdu = wire::share_control(1002, 10, &[0; 14]).unwrap();
            pdu[2..4].copy_from_slice(&(version | 10).to_le_bytes());
            let packet = indication_frame(1002, 1003, &pdu).unwrap();
            assert_eq!(
                payload(&packet, 1003, Some(1002)).unwrap(),
                Some([0; 14].as_slice())
            );
            assert!(payload(&packet, 1003, Some(1004)).is_err());
            assert!(payload(&packet, 1004, Some(1002)).unwrap().is_none());
            for length in 8..packet.len() {
                assert!(payload(&packet[..length], 1003, None).is_err());
            }
        }
        let license = indication_frame(1002, 1003, &[0x80, 0, 0, 0, 0xff, 3, 16, 0]).unwrap();
        assert!(payload(&license, 1003, None).unwrap().is_none());
    }
}
