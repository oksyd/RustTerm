//! A connected UDP socket for both reliable and lossy transports.
#[cfg(feature = "rdp-enterprise")]
use super::{
    Arc,
    gateway::{Channel, GatewayUdp},
};
use super::{Config, Connection, RdpError, Result, SocketAddr};
use crate::session::{stream::NetworkStream, wireguard};
use std::io;
use tokio::net::UdpSocket;

#[derive(Clone)]
pub(in crate::rdp) enum Route {
    Direct(SocketAddr),
    WireGuard(wireguard::Session, SocketAddr),
    #[cfg(feature = "rdp-enterprise")]
    Gateway(Arc<GatewayUdp>),
}

impl Route {
    /// Derive the sideband from the established stream, including the exact
    /// address chosen by its DNS resolver. A tunnel never implies a direct route.
    pub(in crate::rdp) fn from_stream(stream: &NetworkStream) -> io::Result<Option<Self>> {
        Ok(match stream {
            NetworkStream::Tcp(socket) => Some(Self::Direct(socket.peer_addr()?)),
            NetworkStream::Ssh(_) | NetworkStream::Cstp { .. } => None,
            NetworkStream::WireGuard { session, peer, .. } => {
                wireguard_fits_udp(*peer, session.mtu())
                    .then(|| Self::WireGuard(session.clone(), *peer))
            }
            #[cfg(feature = "rdp-enterprise")]
            NetworkStream::Gateway { sideband, .. } => sideband.clone().map(Self::Gateway),
        })
    }
}

fn wireguard_fits_udp(peer: SocketAddr, mtu: usize) -> bool {
    let ip_header = if peer.is_ipv4() { 20 } else { 40 };
    mtu >= ip_header + 8 + rustrdp::udp::DATAGRAM_MTU
}

pub(super) enum Datagram {
    Direct(UdpSocket),
    WireGuard(wireguard::UdpSocket, SocketAddr),
    #[cfg(feature = "rdp-enterprise")]
    Gateway(UdpSocket, Box<Channel>),
}
impl From<UdpSocket> for Datagram {
    fn from(socket: UdpSocket) -> Self {
        Self::Direct(socket)
    }
}
impl Datagram {
    pub(super) async fn connect(route: Route, config: Config) -> Result<(Self, Connection)> {
        match route {
            Route::Direct(peer) => {
                Ok((Self::socket(peer).await?.into(), Connection::new(config, 0)))
            }
            Route::WireGuard(session, peer) => {
                let socket = session
                    .open_udp(peer)
                    .await
                    .map_err(|_| RdpError::Connection)?;
                Ok((Self::WireGuard(socket, peer), Connection::new(config, 0)))
            }
            #[cfg(feature = "rdp-enterprise")]
            Route::Gateway(gateway) => {
                let socket = Self::socket(gateway.address).await?;
                let (channel, udp) = gateway.connect(&socket, config).await?;
                Ok((Self::Gateway(socket, channel), udp))
            }
        }
    }

    async fn socket(peer: SocketAddr) -> Result<UdpSocket> {
        let local = if peer.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        };
        let socket = UdpSocket::bind(local)
            .await
            .map_err(|_| RdpError::Connection)?;
        socket
            .connect(peer)
            .await
            .map_err(|_| RdpError::Connection)?;
        Ok(socket)
    }

    pub(super) fn addresses(&self) -> io::Result<(SocketAddr, SocketAddr)> {
        let socket = match self {
            Self::Direct(socket) => socket,
            Self::WireGuard(socket, peer) => return Ok((socket.local_addr(), *peer)),
            #[cfg(feature = "rdp-enterprise")]
            Self::Gateway(socket, _) => socket,
        };
        Ok((socket.local_addr()?, socket.peer_addr()?))
    }

    pub(super) async fn send(&mut self, data: &[u8]) -> io::Result<()> {
        match self {
            Self::Direct(socket) => socket.send(data).await.map(|_| ()),
            Self::WireGuard(socket, _) => socket.send(data).await.map(|_| ()),
            #[cfg(feature = "rdp-enterprise")]
            Self::Gateway(socket, channel) => channel.send(socket, data).await,
        }
    }

    pub(super) async fn recv(&mut self, data: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Direct(socket) => socket.recv(data).await,
            Self::WireGuard(socket, _) => socket.recv(data).await,
            #[cfg(feature = "rdp-enterprise")]
            Self::Gateway(socket, channel) => channel.recv(socket, data).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustrdp::udp::Mode;

    #[tokio::test]
    async fn both_rdp_udp_modes_use_the_tunnels_exact_tcp_destination() {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let (stream, _tcp, server) = wireguard::tests::desktop().await;
            let route = Route::from_stream(&stream).unwrap().unwrap();
            assert!(matches!(&route, Route::WireGuard(_, _)));
            for mode in [Mode::Reliable, Mode::Lossy] {
                let (mut datagram, mut connection) = Datagram::connect(
                    route.clone(),
                    Config {
                        initial_sequence: 42,
                        mode,
                        cookie_hash: (mode == Mode::Reliable).then_some([9; 32]),
                    },
                )
                .await
                .unwrap();
                let (local, remote) = datagram.addresses().unwrap();
                assert_eq!(remote, "10.42.0.11:3390".parse::<SocketAddr>().unwrap());
                let mut peer = server.bind_test_udp(3390, local).unwrap();
                let syn = connection.poll_transmit(0).unwrap();
                datagram.send(&syn).await.unwrap();
                let mut received = [0; 1500];
                let len = peer.recv(&mut received).await.unwrap();
                assert_eq!(&received[..len], &syn);
                peer.send(b"reply").await.unwrap();
                let len = datagram.recv(&mut received).await.unwrap();
                assert_eq!(&received[..len], b"reply");
            }
        })
        .await
        .unwrap();
    }

    #[test]
    fn wireguard_mtu_must_fit_the_udp_handshake_including_the_inner_ip_header() {
        for mode in [Mode::Reliable, Mode::Lossy] {
            let mut connection = Connection::new(
                Config {
                    initial_sequence: 42,
                    mode,
                    cookie_hash: (mode == Mode::Reliable).then_some([9; 32]),
                },
                0,
            );
            let datagram_len = connection.poll_transmit(0).unwrap().len();
            for (addr, overhead) in [("192.0.2.4:3389", 28), ("[2001:db8::4]:3390", 48)] {
                let peer = addr.parse().unwrap();
                let required = datagram_len + overhead;
                assert!(wireguard_fits_udp(peer, required));
                assert!(!wireguard_fits_udp(peer, required - 1));
            }
        }
    }
}
