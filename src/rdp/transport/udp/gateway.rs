//! MS-TSGU 3.8. The outer DTLS session terminates at the verified HTTPS
//! peer. The inner RDP-UDP session still authenticates the desktop itself.
use super::{Config, Connection, RdpError, Result, SocketAddr, lossy};
use rtc_dtls::endpoint::{Endpoint, EndpointEvent};
use rustrdp::gateway::udp::{Authorization, Datagrams};
use std::{
    collections::VecDeque,
    io,
    time::{Duration, Instant},
};
use tokio::net::UdpSocket;
use tokio_util::bytes::BytesMut;

pub(in crate::rdp) struct GatewayUdp {
    pub(super) address: SocketAddr,
    name: String,
    fingerprint: String,
    target_port: u16,
    authorization: Authorization,
}
impl GatewayUdp {
    pub(in crate::rdp) fn new(
        mut address: SocketAddr,
        name: String,
        fingerprint: String,
        target_port: u16,
        authorization: Authorization,
    ) -> Self {
        address.set_port(authorization.port());
        Self {
            address,
            name,
            fingerprint,
            target_port,
            authorization,
        }
    }
    pub(super) async fn connect(
        &self,
        socket: &UdpSocket,
        config: Config,
    ) -> Result<(Box<Channel>, Connection)> {
        let mut dtls = Association::new(socket, self)?;
        dtls.handshake(socket).await?;
        let connect =
            self.authorization
                .connect(self.target_port, config.mode, config.initial_sequence)?;
        for delay in [250, 500, 1000, 1500] {
            for fragment in connect.fragments() {
                dtls.send(socket, fragment)
                    .await
                    .map_err(|_| RdpError::Connection)?;
            }
            if let Ok(result) =
                tokio::time::timeout(Duration::from_millis(delay), dtls.receive(socket)).await
            {
                let bytes = result.map_err(|_| RdpError::Connection)?;
                let (udp, framing) = connect.accept(&bytes)?;
                return Ok((Box::new(Channel { dtls, framing }), udp));
            }
        }
        Err(RdpError::Timeout)
    }
}
pub(super) struct Channel {
    dtls: Association,
    framing: Datagrams,
}

impl Channel {
    pub(super) async fn send(&mut self, socket: &UdpSocket, data: &[u8]) -> io::Result<()> {
        let packet = self
            .framing
            .wrap(data)
            .map_err(|_| io::ErrorKind::InvalidInput)?;
        self.dtls.send(socket, &packet).await
    }

    pub(super) async fn recv(&mut self, socket: &UdpSocket, data: &mut [u8]) -> io::Result<usize> {
        let packet = self.dtls.receive(socket).await?;
        let bytes = self
            .framing
            .unwrap(&packet)
            .map_err(|_| io::ErrorKind::InvalidData)?
            .ok_or(io::ErrorKind::ConnectionAborted)?;
        data.get_mut(..bytes.len())
            .ok_or(io::ErrorKind::InvalidData)?
            .copy_from_slice(bytes);
        Ok(bytes.len())
    }
}

struct Association {
    peer: SocketAddr,
    endpoint: Endpoint,
    pending: VecDeque<BytesMut>,
    wire: Box<[u8; 4096]>,
    secured: bool,
}

impl Association {
    fn new(socket: &UdpSocket, gateway: &GatewayUdp) -> Result<Self> {
        let peer = gateway.address;
        let config =
            lossy::handshake_config(peer, gateway.name.clone(), gateway.fingerprint.clone())?;
        let mut endpoint = Endpoint::new(
            socket.local_addr().map_err(|_| RdpError::Connection)?,
            rtc_shared::TransportProtocol::UDP,
            None,
        );
        endpoint
            .connect(Instant::now(), peer, config, None)
            .map_err(|_| RdpError::Tls)?;
        Ok(Self {
            peer,
            endpoint,
            pending: VecDeque::new(),
            wire: Box::new([0; 4096]),
            secured: false,
        })
    }
    async fn flush(&mut self, socket: &UdpSocket) -> io::Result<()> {
        while let Some(p) = self.endpoint.poll_transmit() {
            socket.send(&p.message).await?;
        }
        Ok(())
    }
    async fn handshake(&mut self, socket: &UdpSocket) -> Result<()> {
        while !self.secured {
            self.flush(socket).await.map_err(|_| RdpError::Connection)?;
            self.advance(socket).await.map_err(|_| RdpError::Tls)?;
        }
        self.flush(socket).await.map_err(|_| RdpError::Tls)
    }
    async fn send(&mut self, socket: &UdpSocket, data: &[u8]) -> io::Result<()> {
        self.endpoint
            .write(Instant::now(), self.peer, data)
            .map_err(|_| io::ErrorKind::InvalidInput)?;
        self.flush(socket).await
    }
    async fn receive(&mut self, socket: &UdpSocket) -> io::Result<BytesMut> {
        loop {
            if let Some(data) = self.pending.pop_front() {
                return Ok(data);
            }
            self.advance(socket).await?;
            self.flush(socket).await?;
        }
    }
    async fn advance(&mut self, socket: &UdpSocket) -> io::Result<()> {
        let n = if let Some(deadline) = self.endpoint.poll_timeout(&self.peer) {
            match tokio::time::timeout_at(deadline.into(), socket.recv(self.wire.as_mut())).await {
                Ok(n) => n?,
                Err(_) => {
                    return self
                        .endpoint
                        .handle_timeout(self.peer, Instant::now())
                        .map_err(|_| io::ErrorKind::TimedOut.into());
                }
            }
        } else {
            socket.recv(self.wire.as_mut()).await?
        };
        let events = self
            .endpoint
            .read(
                Instant::now(),
                self.peer,
                None,
                BytesMut::from(&self.wire[..n]),
            )
            .map_err(|_| io::ErrorKind::InvalidData)?;
        for event in events {
            match event {
                EndpointEvent::HandshakeComplete => self.secured = true,
                EndpointEvent::ApplicationData(data) if self.secured => {
                    self.pending.push_back(data)
                }
                EndpointEvent::PeerClosed => return Err(io::ErrorKind::ConnectionAborted.into()),
                _ => {}
            }
        }
        Ok(())
    }
}
#[cfg(test)]
#[path = "gateway_tests.rs"]
mod tests;
