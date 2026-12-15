//! A connected UDP socket for both reliable and lossy transports.
#[cfg(feature = "rdp-enterprise")]
use super::{
    Arc,
    gateway::{Channel, GatewayUdp},
};
use super::{Config, Connection, RdpError, Result, SocketAddr};
use std::io;
use tokio::net::UdpSocket;

#[derive(Clone)]
pub(in crate::rdp) enum Route {
    Direct(SocketAddr),
    #[cfg(feature = "rdp-enterprise")]
    Gateway(Arc<GatewayUdp>),
}

pub(super) struct Datagram {
    pub(super) socket: UdpSocket,
    #[cfg(feature = "rdp-enterprise")]
    channel: Option<Box<Channel>>,
}
impl From<UdpSocket> for Datagram {
    fn from(socket: UdpSocket) -> Self {
        Self {
            socket,
            #[cfg(feature = "rdp-enterprise")]
            channel: None,
        }
    }
}
impl Datagram {
    pub(super) async fn connect(route: Route, config: Config) -> Result<(Self, Connection)> {
        match route {
            Route::Direct(peer) => {
                Ok((Self::socket(peer).await?.into(), Connection::new(config, 0)))
            }
            #[cfg(feature = "rdp-enterprise")]
            Route::Gateway(gateway) => {
                let socket = Self::socket(gateway.address).await?;
                let (channel, udp) = gateway.connect(&socket, config).await?;
                Ok((
                    Self {
                        socket,
                        channel: Some(channel),
                    },
                    udp,
                ))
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

    pub(super) async fn send(&mut self, data: &[u8]) -> io::Result<()> {
        #[cfg(feature = "rdp-enterprise")]
        if let Some(channel) = &mut self.channel {
            return channel.send(&self.socket, data).await;
        }
        self.socket.send(data).await.map(|_| ())
    }

    pub(super) async fn recv(&mut self, data: &mut [u8]) -> io::Result<usize> {
        #[cfg(feature = "rdp-enterprise")]
        if let Some(channel) = &mut self.channel {
            return channel.recv(&self.socket, data).await;
        }
        self.socket.recv(data).await
    }
}
