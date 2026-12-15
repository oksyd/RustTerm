//! MS-TSGU HTTP, WebSocket and UDP transports.
pub mod udp;

use crate::{Error, Result, wire::Reader};

/// Restrictions authorized by an RD Gateway, available only after RAP checks.
#[derive(Default, Clone, Copy, Debug, Eq, PartialEq)]
pub struct Policy {
    /// MS-TSGU 2.2.5.3.7 HTTP_TUNNEL_REDIR_FLAGS.
    pub redirection_flags: Option<u32>,
    /// Time without user input after which the client must close the connection.
    pub idle_timeout_minutes: Option<u32>,
}

#[derive(Clone, Copy)]
enum Phase {
    Version,
    Challenge,
    Completion,
    Tunnel,
    Authorization,
    Channel,
    Ready,
    Failed,
}

/// One client-initiated tunnel with a single TCP channel (MS-TSGU 3.3.5).
pub struct Opening {
    phase: Phase,
    extended: bool,
    channel: Vec<u8>,
    policy: Policy,
    idle_timeout: bool,
    udp: bool,
    authorization: Option<udp::Authorization>,
}

impl Opening {
    /// Begin after HTTP authentication and successful WebSocket upgrade.
    pub fn start(target: &str, port: u16) -> Result<(Self, Vec<u8>)> {
        Self::begin(target, port, false)
    }

    /// Begin after the server accepted SSPI_NTLM as the HTTP authentication scheme.
    pub fn start_ntlm(target: &str, port: u16) -> Result<(Self, Vec<u8>)> {
        Self::begin(target, port, true)
    }

    fn begin(target: &str, port: u16, extended: bool) -> Result<(Self, Vec<u8>)> {
        if target.is_empty() || target.contains('\0') || port == 0 {
            return Err(Error::Invalid("gateway destination"));
        }
        let mut body = vec![1, 0];
        body.extend(port.to_le_bytes());
        body.extend(3u16.to_le_bytes()); // HTTP_CHANNEL_PACKET, TCP
        unicode(&mut body, target)?;
        let channel = packet(8, &body);
        let handshake = packet(1, &[1, 0, 0, 0, if extended { 4 } else { 0 }, 0]);
        Ok((
            Self {
                phase: Phase::Version,
                extended,
                channel,
                policy: Policy::default(),
                idle_timeout: false,
                udp: false,
                authorization: None,
            },
            handshake,
        ))
    }

    /// Offer RDGUDP during tunnel creation. Enable only with DTLS support.
    pub fn enable_udp(&mut self) {
        if matches!(self.phase, Phase::Version) {
            self.udp = true;
        }
    }

    /// Take the side-channel authorization once the HTTP channel is ready.
    pub fn take_udp(&mut self) -> Option<udp::Authorization> {
        if matches!(self.phase, Phase::Ready) {
            self.authorization.take()
        } else {
            None
        }
    }

    /// Process exactly one response. Send the returned packet before continuing.
    /// A failure permanently invalidates this exchange.
    pub fn accept(&mut self, frame: &[u8]) -> Result<Option<Vec<u8>>> {
        self.accept_with_ntlm(frame, |_| Err(Error::Unsupported("gateway NTLM provider")))
    }

    /// The provider receives an empty input to generate NEGOTIATE, then CHALLENGE
    /// to generate AUTHENTICATE. Tokens belong to this verified HTTPS peer only.
    pub fn accept_with_ntlm(
        &mut self,
        frame: &[u8],
        respond: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
    ) -> Result<Option<Vec<u8>>> {
        let phase = std::mem::replace(&mut self.phase, Phase::Failed);
        let (kind, mut input) = parse(frame)?;
        let (next, output) = match (phase, kind) {
            (Phase::Version, 2) => {
                success(&mut input)?;
                if input.u16_le()? != 1 {
                    return Err(Error::Unsupported("gateway HTTP version"));
                }
                input.skip(2)?;
                let auth = input.u16_le()?;
                input.finish()?;
                if self.extended {
                    if auth & 4 == 0 {
                        return Err(Error::Invalid("gateway authentication mismatch"));
                    }
                    (Phase::Challenge, authentication(&respond(&[])?)?)
                } else {
                    tunnel(self.udp)
                }
            }
            (Phase::Challenge, 3) => {
                success(&mut input)?;
                let challenge = blob(&mut input)?;
                input.finish()?;
                if challenge.is_empty() {
                    return Err(Error::Invalid("empty gateway challenge"));
                }
                (Phase::Completion, authentication(&respond(challenge)?)?)
            }
            (Phase::Completion, 3) => {
                success(&mut input)?;
                if !blob(&mut input)?.is_empty() {
                    return Err(Error::Invalid("gateway NTLM completion"));
                }
                input.finish()?;
                tunnel(self.udp)
            }
            (Phase::Tunnel, 5) => {
                input.skip(2)?;
                success(&mut input)?;
                let fields = fields(&mut input, 3)?;
                if fields & 1 != 0 {
                    input.skip(4)?;
                }
                let caps = if fields & 2 != 0 { input.u32_le()? } else { 0 };
                self.idle_timeout = caps & 2 != 0;
                self.udp &= caps & 0x20 != 0;
                input.finish()?;
                let mut request = vec![0, 0];
                unicode(&mut request, "RustTerm")?;
                (Phase::Authorization, packet(6, &request))
            }
            (Phase::Authorization, 7) => {
                // MS-TSGU 3.7.5.2 step 11 forbids channel creation in quarantine.
                success(&mut input)?;
                let fields = fields(&mut input, 3)?;
                self.policy.redirection_flags =
                    (fields & 1 != 0).then(|| input.u32_le()).transpose()?;
                self.policy.idle_timeout_minutes = (fields & 2 != 0)
                    .then(|| input.u32_le())
                    .transpose()?
                    .filter(|_| self.idle_timeout);
                input.finish()?;
                (Phase::Channel, std::mem::take(&mut self.channel))
            }
            (Phase::Channel, 9) => {
                success(&mut input)?;
                let fields = fields(&mut input, 7)?;
                if fields & 1 != 0 {
                    input.skip(4)?;
                }
                let port = (fields & 4 != 0).then(|| input.u16_le()).transpose()?;
                let cookie = (fields & 2 != 0).then(|| blob(&mut input)).transpose()?;
                input.finish()?;
                if self.udp
                    && let Some((port, cookie)) = port.zip(cookie)
                {
                    self.authorization = udp::Authorization::new(port, cookie);
                }
                self.phase = Phase::Ready;
                return Ok(None);
            }
            _ => return Err(Error::Invalid("gateway packet sequence")),
        };
        self.phase = next;
        Ok(Some(output))
    }

    /// Returns the applied policy once the destination channel is authorized.
    pub fn policy(&self) -> Option<Policy> {
        matches!(self.phase, Phase::Ready).then_some(self.policy)
    }
}

fn tunnel(udp: bool) -> (Phase, Vec<u8>) {
    let caps = 2 | if udp { 0x20 } else { 0 };
    (Phase::Tunnel, packet(4, &[caps, 0, 0, 0, 0, 0, 0, 0]))
}

fn authentication(token: &[u8]) -> Result<Vec<u8>> {
    if token.is_empty() {
        return Err(Error::Invalid("empty gateway NTLM token"));
    }
    let mut body = vec![0; 4];
    body.extend(length(token.len())?);
    body.extend(token);
    Ok(packet(3, &body))
}

fn length(len: usize) -> Result<[u8; 2]> {
    u16::try_from(len)
        .map(u16::to_le_bytes)
        .map_err(|_| Error::Limit("gateway field"))
}

fn unicode(out: &mut Vec<u8>, value: &str) -> Result<()> {
    let units = value.encode_utf16().chain(std::iter::once(0));
    out.extend(length(units.clone().count() * 2)?);
    out.extend(units.flat_map(u16::to_le_bytes));
    Ok(())
}

fn success(input: &mut Reader<'_>) -> Result<()> {
    match input.u32_le()? {
        0 => Ok(()),
        status => Err(Error::Server(status)),
    }
}

fn fields(input: &mut Reader<'_>, allowed: u16) -> Result<u16> {
    let mask = input.u16_le()?;
    input.skip(2)?;
    if mask & !allowed != 0 {
        return Err(Error::Unsupported("gateway response fields"));
    }
    Ok(mask)
}

fn blob<'a>(input: &mut Reader<'a>) -> Result<&'a [u8]> {
    let len = input.u16_le()?;
    input.take(usize::from(len))
}

fn packet(kind: u16, body: &[u8]) -> Vec<u8> {
    let mut frame = header(kind, body.len());
    frame.extend(body);
    frame
}

fn header(kind: u16, size: usize) -> Vec<u8> {
    let mut frame = Vec::with_capacity(size + 8);
    frame.extend(kind.to_le_bytes());
    frame.extend([0, 0]);
    frame.extend(((size + 8) as u32).to_le_bytes());
    frame
}

fn parse(bytes: &[u8]) -> Result<(u16, Reader<'_>)> {
    let mut input = Reader::new(bytes);
    let kind = input.u16_le()?;
    input.skip(2)?;
    if input.u32_le()? as usize != bytes.len() {
        return Err(Error::Invalid("gateway packet length"));
    }
    Ok((kind, input))
}

/// Encodes a fragment of the byte stream, up to 65535 bytes.
pub fn encode_data(data: &[u8]) -> Result<Vec<u8>> {
    let len = length(data.len())?;
    let mut frame = header(10, data.len() + 2);
    frame.extend(len);
    frame.extend(data);
    Ok(frame)
}

/// Gateway keepalive, independent of RDP user activity.
pub fn keepalive() -> Vec<u8> {
    packet(13, &[])
}

/// Initiates or acknowledges a channel close.
pub fn close(response: bool) -> Vec<u8> {
    packet(if response { 17 } else { 16 }, &[0; 4])
}

/// Incoming records on an authorized TCP channel.
#[derive(Debug, PartialEq, Eq)]
pub enum Incoming<'a> {
    /// Bytes for the RDP transport.
    Data(&'a [u8]),
    /// Peer keepalive. No response required.
    KeepAlive,
    /// Peer requests channel closure, with the reason code.
    Close(u32),
    /// Peer acknowledges channel closure.
    Closed(u32),
}

/// Decodes a complete MS-TSGU record after channel creation.
pub fn decode(bytes: &[u8]) -> Result<Incoming<'_>> {
    let (kind, mut input) = parse(bytes)?;
    let record = match kind {
        10 => Incoming::Data(blob(&mut input)?),
        13 => Incoming::KeepAlive,
        16 => Incoming::Close(input.u32_le()?),
        17 => Incoming::Closed(input.u32_le()?),
        _ => return Err(Error::Unsupported("gateway packet type")),
    };
    input.finish()?;
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(kind: u16, body: &[u8]) -> Vec<u8> {
        let mut frame = kind.to_le_bytes().to_vec();
        frame.extend([0, 0]);
        frame.extend(((body.len() + 8) as u32).to_le_bytes());
        frame.extend(body);
        frame
    }

    #[test]
    fn tunnel_requires_ordered_success_and_retains_the_authorized_policy() {
        let (mut opening, request) = Opening::start("cluster.example", 3390).unwrap();
        assert_eq!(request, server(1, &[1, 0, 0, 0, 0, 0]));
        let tunnel = opening
            .accept(&server(2, &[0, 0, 0, 0, 1, 0, 0, 0, 0, 0]))
            .unwrap()
            .unwrap();
        assert_eq!(tunnel[0], 4);
        let auth = opening
            .accept(&server(
                5,
                &[0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 6, 0, 0, 0, 2, 0, 0, 0],
            ))
            .unwrap()
            .unwrap();
        assert_eq!(auth[0], 6);
        assert_eq!(opening.policy(), None);
        let channel = opening
            .accept(&server(
                7,
                &[0, 0, 0, 0, 3, 0, 0, 0, 8, 0, 0, 0, 30, 0, 0, 0],
            ))
            .unwrap()
            .unwrap();
        assert_eq!(&channel[8..14], &[1, 0, 62, 13, 3, 0]);
        assert!(opening.accept(&server(9, &[0; 8])).unwrap().is_none());
        let policy = opening.policy().unwrap();
        assert_eq!(policy.redirection_flags, Some(8));
        assert_eq!(policy.idle_timeout_minutes, Some(30));
    }

    #[test]
    fn channel_fields_follow_ms_tsgu_flags_even_when_only_one_is_sent() {
        for body in [
            vec![0, 0, 0, 0, 2, 0, 0, 0, 3, 0, 1, 2, 3], // cookie
            vec![0, 0, 0, 0, 4, 0, 0, 0, 63, 13],        // port
        ] {
            let (mut opening, _) = Opening::start("desk", 3390).unwrap();
            opening
                .accept(&server(2, &[0, 0, 0, 0, 1, 0, 0, 0, 0, 0]))
                .unwrap();
            opening.accept(&server(5, &[0; 10])).unwrap();
            opening.accept(&server(7, &[0; 8])).unwrap();
            assert!(opening.accept(&server(9, &body)).unwrap().is_none());
            assert!(opening.policy().is_some());
        }
    }

    #[test]
    fn authorized_udp_requires_mutual_capability_and_splits_connect_at_one_thousand_bytes() {
        use crate::udp::{Event, Mode, Version};
        for (client, server_flags) in [(false, 32), (true, 0), (true, 32)] {
            let (mut opening, _) = Opening::start("desk", 3390).unwrap();
            if client {
                opening.enable_udp();
            }
            let req = opening
                .accept(&server(2, &[0, 0, 0, 0, 1, 0, 0, 0, 0, 0]))
                .unwrap()
                .unwrap();
            assert_eq!(req[8], if client { 34 } else { 2 });
            opening
                .accept(&server(
                    5,
                    &[0, 0, 0, 0, 0, 0, 2, 0, 0, 0, server_flags, 0, 0, 0],
                ))
                .unwrap();
            opening.accept(&server(7, &[0; 8])).unwrap();
            assert!(opening.take_udp().is_none());
            let mut body = vec![0, 0, 0, 0, 7, 0, 0, 0, 5, 0, 0, 0, 63, 13, 0xd0, 7];
            body.extend([73; 2000]);
            opening.accept(&server(9, &body)).unwrap();
            let permission = opening.take_udp();
            assert!(opening.take_udp().is_none());
            if !client || server_flags == 0 {
                assert!(permission.is_none());
                continue;
            }
            let permission = permission.unwrap();
            assert_eq!(permission.port(), 3391);
            for mode in [Mode::Reliable, Mode::Lossy] {
                let pending = permission.connect(3390, mode, 55).unwrap();
                let parts = pending.fragments();
                assert_eq!(parts.len(), 3);
                assert_eq!(&parts[0][..10], &[5, 0, 238, 3, 0, 0, 3, 0, 232, 3]);
                assert_eq!(parts[0].len(), 1132);
                assert_eq!(
                    &parts[0][10..22],
                    &[1, 0, 224, 7, 62, 13, 208, 7, 208, 4, 208, 4]
                );
                assert_eq!(parts[0][22], u8::from(mode == Mode::Lossy));
                assert_eq!(&parts[0][26..30], &[55, 0, 0, 0]);
                assert_eq!(&parts[2][..10], &[5, 0, 26, 0, 2, 0, 3, 0, 20, 0]);
                assert_eq!(&parts[2][10..], &[73; 20]);
                let mut response = vec![
                    2, 0, 16, 0, 208, 4, 208, 4, 88, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0,
                ];
                assert!(pending.accept(&response).is_err());
                response[12] = 0;
                let (mut udp, tunnel) = pending.accept(&response).unwrap();
                assert_eq!(udp.version(), Some(Version::V1));
                assert_eq!(udp.poll_event(), Some(Event::Connected));
                assert!(udp.poll_transmit(0).is_none());
                udp.send(b"transfer").unwrap();
                let bytes = udp.poll_transmit(1).unwrap();
                let packet = tunnel.wrap(&bytes).unwrap();
                assert_eq!(packet[0], 3);
                assert_eq!(tunnel.unwrap(&packet).unwrap(), Some(&bytes[..]));
                assert!(tunnel.unwrap(&packet[..packet.len() - 1]).is_err());
                assert!(
                    tunnel
                        .unwrap(&[4, 0, 8, 0, 5, 0, 0, 0, 0, 0, 0, 0])
                        .unwrap()
                        .is_none()
                );
                assert!(tunnel.wrap(&[0; 1133]).is_err());
            }
        }
    }

    #[test]
    fn denied_quarantine_must_not_request_a_channel() {
        let (mut opening, _) = Opening::start("target", 3389).unwrap();
        opening
            .accept(&server(2, &[0, 0, 0, 0, 1, 0, 0, 0, 3, 0]))
            .unwrap();
        opening.accept(&server(5, &[0; 10])).unwrap();
        let mut denied = 0x800759edu32.to_le_bytes().to_vec();
        denied.extend([0; 4]);
        assert_eq!(
            opening.accept(&server(7, &denied)),
            Err(Error::Server(0x800759ed))
        );
        assert_eq!(opening.policy(), None);
    }

    #[test]
    fn ignore_idle_timeout_unless_negotiated() {
        let (mut opening, _) = Opening::start("target", 3389).unwrap();
        opening
            .accept(&server(2, &[0, 0, 0, 0, 1, 0, 0, 0, 3, 0]))
            .unwrap();
        opening.accept(&server(5, &[0; 10])).unwrap();
        opening
            .accept(&server(7, &[0, 0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0]))
            .unwrap();
        opening.accept(&server(9, &[0; 8])).unwrap();
        assert_eq!(opening.policy().unwrap().idle_timeout_minutes, None);
    }

    #[test]
    fn extended_ntlm_requires_each_step_and_a_final_server_success() {
        let (mut opening, request) = Opening::start_ntlm("target", 3389).unwrap();
        assert_eq!(request, server(1, &[1, 0, 0, 0, 4, 0]));
        let first = opening
            .accept_with_ntlm(&server(2, &[0, 0, 0, 0, 1, 0, 0, 0, 4, 0]), |input| {
                assert!(input.is_empty());
                Ok(vec![1])
            })
            .unwrap()
            .unwrap();
        assert_eq!(first, server(3, &[0, 0, 0, 0, 1, 0, 1]));
        let reply = opening
            .accept_with_ntlm(&server(3, &[0, 0, 0, 0, 1, 0, 2]), |input| {
                assert_eq!(input, [2]);
                Ok(vec![3])
            })
            .unwrap()
            .unwrap();
        assert_eq!(reply, server(3, &[0, 0, 0, 0, 1, 0, 3]));
        assert_eq!(opening.accept(&server(3, &[0; 6])).unwrap().unwrap()[0], 4);
        let (mut opening, _) = Opening::start_ntlm("target", 3389).unwrap();
        assert!(
            opening
                .accept_with_ntlm(&server(2, &[0, 0, 0, 0, 1, 0, 0, 0, 0, 0]), |_| panic!(
                    "unexpected credentials"
                ))
                .is_err()
        );
    }

    #[test]
    fn failed_or_truncated_responses_cannot_advance_a_tunnel() {
        let response = server(2, &[0, 0, 0, 0, 1, 0, 0, 0, 0, 0]);
        for cut in 0..response.len() {
            let (mut opening, _) = Opening::start("example", 3389).unwrap();
            assert!(opening.accept(&response[..cut]).is_err());
            assert!(opening.accept(&response).is_err());
        }
        let (mut opening, _) = Opening::start("example", 3389).unwrap();
        assert!(opening.accept(&server(9, &[0; 8])).is_err());
        let (mut opening, _) = Opening::start("example", 3389).unwrap();
        assert_eq!(
            opening.accept(&server(2, &[5, 0, 0, 0, 1, 0, 0, 0, 0, 0])),
            Err(crate::Error::Server(5))
        );
        assert!(opening.policy().is_none());
    }

    #[test]
    fn encrypted_stream_data_preserves_every_byte_and_rejects_bad_lengths() {
        let record = vec![0x17; 16400];
        let frame = encode_data(&record).unwrap();
        assert!(matches!(decode(&frame), Ok(Incoming::Data(bytes)) if bytes==record));
        assert!(encode_data(&vec![0; 65536]).is_err());
        assert!(decode(&server(10, &[2, 0, 1])).is_err());
        assert!(decode(&server(10, &[1, 0, 1, 2])).is_err());
        assert!(matches!(decode(&server(13, &[])), Ok(Incoming::KeepAlive)));
    }
}
