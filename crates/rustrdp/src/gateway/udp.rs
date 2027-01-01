//! MS-TSGU 2.2.11 and 3.8. These packets are carried inside DTLS.
//! The host must authenticate the gateway before sending any fragment.
use super::length;
use crate::{
    Error, Result,
    udp::{Connection, Mode},
    wire::Reader,
};

pub(crate) const MTU: u16 = 1232;
const OVERHEAD: usize = 100;
const FRAGMENT: usize = 1000;

/// Opaque authorization issued for one verified gateway and RDP destination.
pub struct Authorization {
    port: u16,
    cookie: Vec<u8>,
}
impl Authorization {
    pub(super) fn new(port: u16, cookie: &[u8]) -> Option<Self> {
        (port != 0 && !cookie.is_empty() && cookie.len() <= u16::MAX as usize - 16).then(|| Self {
            port,
            cookie: cookie.to_vec(),
        })
    }
    /// The UDP listener on the same authenticated gateway.
    pub fn port(&self) -> u16 {
        self.port
    }
    /// Build the connection request using the desktop port, transport mode
    /// and a fresh random initial sequence number.
    pub fn connect(&self, target_port: u16, mode: Mode, sequence: u32) -> Result<Connect> {
        if target_port == 0 {
            return Err(Error::Invalid("gateway target port"));
        }
        let mut packet = header(1, 16 + self.cookie.len())?;
        packet.extend(target_port.to_le_bytes());
        packet.extend(length(self.cookie.len())?);
        packet.extend(MTU.to_le_bytes());
        packet.extend(MTU.to_le_bytes());
        packet.extend(u32::from(mode == Mode::Lossy).to_le_bytes());
        packet.extend(sequence.to_le_bytes());
        packet.extend_from_slice(&self.cookie);
        let total = length(packet.len().div_ceil(FRAGMENT))?;
        let mut fragments = Vec::new();
        for (index, chunk) in packet.chunks(FRAGMENT).enumerate() {
            let mut fragment = header(5, 6 + chunk.len())?;
            fragment.extend(length(index)?);
            fragment.extend(total);
            fragment.extend(length(chunk.len())?);
            fragment.extend_from_slice(chunk);
            if index == 0 {
                fragment.resize(usize::from(MTU) - OVERHEAD, 0);
            }
            fragments.push(fragment);
        }
        Ok(Connect {
            mode,
            sequence,
            fragments,
        })
    }
}

/// Outstanding RDGUDP authentication. No RDP-UDP traffic is allowed yet.
pub struct Connect {
    mode: Mode,
    sequence: u32,
    fragments: Vec<Vec<u8>>,
}
impl Connect {
    /// Send in order as separate DTLS records, retry until a response or timeout.
    pub fn fragments(&self) -> &[Vec<u8>] {
        &self.fragments
    }
    /// Verify the result and resume the gateway's completed UDP handshake.
    pub fn accept(&self, response: &[u8]) -> Result<(Connection, Datagrams)> {
        let (kind, mut input) = parse(response)?;
        if kind != 2 {
            return Err(Error::Invalid("gateway UDP response"));
        }
        // MS-TSGU 2.2.11.2: these are two independent path MTUs.
        let up = input.u16_le()?;
        let down = input.u16_le()?;
        let receive = input.u32_le()?;
        ensure_long(input.remaining())?;
        if input.remaining().iter().any(|&b| b != 0) {
            return Err(Error::Invalid("gateway UDP authorization"));
        }
        if !(1132..=MTU).contains(&up) || !(1132..=MTU).contains(&down) {
            return Err(Error::Invalid("gateway UDP MTU"));
        }
        let upstream = usize::from(up) - OVERHEAD;
        let downstream = usize::from(down) - OVERHEAD;
        Ok((
            Connection::relayed(self.mode, self.sequence, receive, upstream, downstream),
            Datagrams {
                upstream,
                downstream,
            },
        ))
    }
}

/// Tunnel framing for an authorized association.
pub struct Datagrams {
    upstream: usize,
    downstream: usize,
}
impl Datagrams {
    /// Wrap one RDP-UDP datagram for encryption with the gateway DTLS session.
    pub fn wrap(&self, data: &[u8]) -> Result<Vec<u8>> {
        if data.is_empty() || data.len() > self.upstream {
            return Err(Error::Limit("gateway UDP payload"));
        }
        let mut packet = header(3, data.len())?;
        packet.extend_from_slice(data);
        Ok(packet)
    }
    /// Extract one decrypted datagram. A disconnect produces `None`.
    pub fn unwrap<'a>(&self, bytes: &'a [u8]) -> Result<Option<&'a [u8]>> {
        let (kind, body) = parse(bytes)?;
        match kind {
            3 if !body.is_empty() && body.remaining_len() <= self.downstream => {
                Ok(Some(body.remaining()))
            }
            4 => {
                ensure_long(body.remaining())?;
                Ok(None)
            }
            _ => Err(Error::Invalid("gateway UDP packet")),
        }
    }
}

// MS-TSGU uses an eight-byte diagram for result and discReason, but
// designates both as LONG (four bytes per MS-DTYP). Accept either width.
fn ensure_long(field: &[u8]) -> Result<()> {
    if !matches!(field.len(), 4 | 8) {
        return Err(Error::Invalid("gateway UDP result"));
    }
    Ok(())
}
fn header(kind: u16, size: usize) -> Result<Vec<u8>> {
    let len = length(size)?;
    let mut bytes = Vec::with_capacity(size + 4);
    bytes.extend(kind.to_le_bytes());
    bytes.extend(len);
    Ok(bytes)
}
fn parse(bytes: &[u8]) -> Result<(u16, Reader<'_>)> {
    let mut input = Reader::new(bytes);
    let kind = input.u16_le()?;
    if usize::from(input.u16_le()?) != input.remaining_len() {
        return Err(Error::Invalid("gateway UDP length"));
    }
    Ok((kind, input))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_udp_honors_each_direction_of_the_negotiated_mtu() {
        let grant = Authorization::new(3391, &[1]).unwrap();
        let connect = grant.connect(3389, Mode::Reliable, 55).unwrap();
        for (up, down) in [(1132u16, 1232u16), (1232, 1132)] {
            let mut reply = vec![2, 0, 12, 0];
            reply.extend(up.to_le_bytes());
            reply.extend(down.to_le_bytes());
            reply.extend([88, 0, 0, 0, 0, 0, 0, 0]);
            let (_, tunnel) = connect.accept(&reply).unwrap();
            for size in [1032, 1033, 1132, 1133] {
                let data = vec![1; size];
                let mut packet = header(3, size).unwrap();
                packet.extend_from_slice(&data);
                assert_eq!(
                    tunnel.wrap(&data).is_ok(),
                    size + OVERHEAD <= usize::from(up)
                );
                assert_eq!(
                    tunnel.unwrap(&packet).is_ok(),
                    size + OVERHEAD <= usize::from(down)
                );
            }
        }
    }
}
