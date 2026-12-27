//! A connected UDP socket for both reliable and lossy transports.
#[cfg(feature = "rdp-enterprise")]
use super::{
    Arc,
    gateway::{Channel, GatewayUdp},
};
use super::{Config, Connection, RdpError, Result, SocketAddr};
use crate::network::{NetworkStream, wireguard};
use crate::rdp::transport::DesktopStream;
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
    pub(in crate::rdp) fn from_stream(stream: &DesktopStream) -> io::Result<Option<Self>> {
        match stream {
            DesktopStream::Network(stream) => Self::from_network(stream),
            #[cfg(feature = "rdp-enterprise")]
            DesktopStream::Gateway { sideband, .. } => Ok(sideband.clone().map(Self::Gateway)),
        }
    }

    fn from_network(stream: &NetworkStream) -> io::Result<Option<Self>> {
        Ok(match stream {
            NetworkStream::Tcp(socket) => Some(Self::Direct(socket.peer_addr()?)),
            NetworkStream::Ssh(_)
            | NetworkStream::Cstp { .. }
            | NetworkStream::Socks5(_)
            | NetworkStream::HttpConnect(_) => None,
            NetworkStream::WireGuard { session, peer, .. } => {
                wireguard_fits_udp(*peer, session.mtu())
                    .then(|| Self::WireGuard(session.clone(), *peer))
            }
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
    async fn tcp_proxy_never_selects_the_proxy_socket_for_direct_udp() {
        use crate::config::{ProxyGateway, ProxyProtocol, VpnGateway};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for protocol in [ProxyProtocol::Socks5, ProxyProtocol::Http] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let route = crate::network::VpnRoute::from(VpnGateway::Proxy(ProxyGateway {
                protocol,
                endpoint: listener.local_addr().unwrap().to_string(),
                username: String::new(),
                credential: None,
            }));
            let peer = async {
                let (mut stream, _) = listener.accept().await.unwrap();
                if protocol == ProxyProtocol::Socks5 {
                    stream.read_exact(&mut [0; 3]).await.unwrap();
                    stream.write_all(&[5, 0]).await.unwrap();
                    stream.read_exact(&mut [0; 10]).await.unwrap();
                    stream
                        .write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])
                        .await
                        .unwrap();
                } else {
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") {
                        request.push(stream.read_u8().await.unwrap());
                    }
                    stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
                }
            };
            let ((), socket) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                tokio::join!(peer, route.open("192.0.2.1", 3389))
            })
            .await
            .unwrap();
            assert!(
                Route::from_stream(&DesktopStream::Network(socket.unwrap()))
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[tokio::test]
    async fn both_rdp_udp_modes_use_the_tunnels_exact_tcp_destination() {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let (stream, _tcp, server) = wireguard::tests::desktop().await;
            let stream = DesktopStream::Network(stream);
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
