//! One connected outer UDP socket. Only authenticated IP packets from the
//! configured peer and within AllowedIPs may reach the inner network.
use super::*;
use boringtun::{
    noise::{Packet, Tunn, TunnResult, errors::WireGuardError},
    x25519::{PublicKey, StaticSecret},
};
use smoltcp::{phy, wire::Ipv4Packet};
use tokio::{
    net::UdpSocket as Socket,
    time::{MissedTickBehavior, interval, timeout},
};

pub(super) struct Transport {
    socket: Socket,
    peer: IpAddr,
    // Keep the session ring out of every nested connection future, including direct RDP.
    tunnel: Box<Tunn>,
    scratch: Vec<u8>,
    incoming: Vec<u8>,
    awaiting_response: bool,
    pub(super) handshakes: tokio::sync::watch::Sender<()>,
}

impl Transport {
    pub(super) async fn connect(config: &WireGuardConfig) -> io::Result<Self> {
        let mut last = io::ErrorKind::AddrNotAvailable.into();
        let mut addresses = tokio::net::lookup_host(&config.endpoint)
            .await?
            .take(4)
            .peekable();
        while let Some(addr) = addresses.next() {
            let local = if addr.is_ipv4() {
                IpAddr::V4(Ipv4Addr::UNSPECIFIED)
            } else {
                IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED)
            };
            let socket = match Socket::bind((local, config.listen_port)).await {
                Ok(socket) => socket,
                Err(error) => {
                    last = error;
                    continue;
                }
            };
            if let Err(e) = socket.connect(addr).await {
                last = e;
                continue;
            }
            let mut transport = Self::new(socket, config)?;
            let budget = if addresses.peek().is_some() {
                Duration::from_secs(3)
            } else {
                super::HANDSHAKE_TIMEOUT
            };
            match timeout(budget, transport.handshake()).await {
                Ok(Ok(())) => return Ok(transport),
                Ok(Err(e)) => last = e,
                Err(_) => {
                    last = io::Error::new(io::ErrorKind::TimedOut, tr(key::CONNECTIONS_WG_TIMEOUT))
                }
            }
        }
        Err(last)
    }

    pub(super) fn new(socket: Socket, config: &WireGuardConfig) -> io::Result<Self> {
        let tunnel = Tunn::new(
            StaticSecret::from(*config.private_key),
            PublicKey::from(config.public_key),
            config.preshared_key.as_deref().copied(),
            config.keepalive,
            getrandom::u32().map_err(io::Error::other)?,
            None,
        );
        Ok(Self {
            peer: socket.peer_addr()?.ip(),
            socket,
            tunnel: Box::new(tunnel),
            scratch: vec![0; 65535 + 32],
            incoming: vec![0; 65535],
            awaiting_response: false,
            handshakes: tokio::sync::watch::channel(()).0,
        })
    }

    async fn initiate(&mut self) -> io::Result<()> {
        let result = self
            .tunnel
            .format_handshake_initiation(&mut self.scratch, false);
        send(&self.socket, result, &mut self.awaiting_response).await
    }

    async fn handshake(&mut self) -> io::Result<()> {
        self.initiate().await?;
        let mut timer = interval(Duration::from_millis(250));
        while self.tunnel.time_since_last_handshake().is_none() {
            tokio::select! {
                _ = timer.tick() => self.tick().await?,
                size = self.socket.recv(&mut self.incoming) => { self.receive(size?).await?; }
            }
        }
        Ok(())
    }

    async fn tick(&mut self) -> io::Result<()> {
        let result = self.tunnel.update_timers(&mut self.scratch);
        // Expiring unused key material must not close idle inner TCP sockets.
        // BoringTun starts a new handshake on the next outbound packet.
        if matches!(result, TunnResult::Err(WireGuardError::ConnectionExpired))
            && !self.awaiting_response
        {
            return Ok(());
        }
        send(&self.socket, result, &mut self.awaiting_response).await
    }

    async fn receive(&mut self, size: usize) -> io::Result<Option<(Ipv4Addr, Vec<u8>)>> {
        let mut data = &self.incoming[..size];
        loop {
            match self
                .tunnel
                .decapsulate(Some(self.peer), data, &mut self.scratch)
            {
                TunnResult::WriteToNetwork(packet) => {
                    self.socket.send(packet).await?;
                    // Only an authenticated response causes BoringTun to send
                    // the confirmation data packet. Cookie replies do not count.
                    if self.awaiting_response
                        && !data.is_empty()
                        && matches!(
                            Tunn::parse_incoming_packet(data),
                            Ok(Packet::HandshakeResponse(_))
                        )
                        && matches!(
                            Tunn::parse_incoming_packet(packet),
                            Ok(Packet::PacketData(_))
                        )
                    {
                        self.awaiting_response = false;
                        self.handshakes.send_replace(());
                    }
                    data = &[];
                }
                TunnResult::WriteToTunnelV4(packet, source) => {
                    return Ok(Some((source, packet.to_vec())));
                }
                // Unauthenticated, stale or duplicate datagrams do not end a session.
                _ => return Ok(None),
            }
        }
    }

    pub(super) async fn run(mut self, state: &State, mut device: Device) -> io::Result<()> {
        let mut timer = interval(Duration::from_millis(250));
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            let wait = device.poll(&mut *state.lock()?);
            for packet in device.outgoing.drain(..) {
                let ip = Ipv4Packet::new_checked(packet.as_slice()).map_err(io::Error::other)?;
                state.check(ip.dst_addr().into())?;
                send(
                    &self.socket,
                    self.tunnel.encapsulate(&packet, &mut self.scratch),
                    &mut self.awaiting_response,
                )
                .await?;
            }
            tokio::select! {
                _ = timer.tick() => self.tick().await?,
                _ = state.probe.notified() => self.initiate().await?,
                _ = state.wake.notified() => {},
                _ = tokio::time::sleep(wait) => {},
                size = self.socket.recv(&mut self.incoming) => {
                    if let Some((src, packet)) = self.receive(size?).await?
                        && state.config.allows(src) && packet.len() <= device.mtu {
                        device.incoming = Some(packet);
                    }
                }
            }
        }
    }
}

async fn send(socket: &Socket, result: TunnResult<'_>, awaiting: &mut bool) -> io::Result<()> {
    match result {
        TunnResult::WriteToNetwork(data) => {
            *awaiting |= matches!(
                Tunn::parse_incoming_packet(data),
                Ok(Packet::HandshakeInit(_))
            );
            socket.send(data).await.map(|_| ())
        }
        TunnResult::Done => Ok(()),
        _ => Err(io::ErrorKind::ConnectionAborted.into()),
    }
}

// Limit each smoltcp dispatch to a small burst before polling incoming UDP again.
pub(super) struct Device {
    mtu: usize,
    incoming: Option<Vec<u8>>,
    outgoing: Vec<Vec<u8>>,
}

impl Device {
    pub(super) fn new(mtu: usize) -> Self {
        Self {
            mtu,
            incoming: None,
            outgoing: Vec::new(),
        }
    }
    fn poll(&mut self, stack: &mut Stack) -> Duration {
        let t = NetworkTime::from_micros(stack.epoch.elapsed().as_micros() as i64);
        stack.iface.poll(t, self, &mut stack.sockets);
        stack.closing.retain(|handle| {
            if stack
                .sockets
                .get::<tcp::Socket>(*handle)
                .remote_endpoint()
                .is_some()
            {
                return true;
            }
            stack.sockets.remove(*handle);
            false
        });
        stack
            .iface
            .poll_delay(t, &stack.sockets)
            .map_or(Duration::from_secs(1), |d| {
                Duration::from_micros(d.total_micros())
            })
    }
}
pub(super) struct Rx(Vec<u8>);
pub(super) struct Tx<'a>(&'a mut Vec<Vec<u8>>);
impl phy::RxToken for Rx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}
impl phy::TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut data = vec![0; len];
        let result = f(&mut data);
        self.0.push(data);
        result
    }
}
impl phy::Device for Device {
    type RxToken<'a> = Rx;
    type TxToken<'a> = Tx<'a>;
    fn receive(&mut self, _: NetworkTime) -> Option<(Rx, Tx<'_>)> {
        Some((Rx(self.incoming.take()?), Tx(&mut self.outgoing)))
    }
    fn transmit(&mut self, _: NetworkTime) -> Option<Tx<'_>> {
        (self.outgoing.len() < 32).then_some(Tx(&mut self.outgoing))
    }
    fn capabilities(&self) -> phy::DeviceCapabilities {
        let mut caps = phy::DeviceCapabilities::default();
        caps.medium = phy::Medium::Ip;
        caps.max_transmission_unit = self.mtu;
        caps
    }
}
