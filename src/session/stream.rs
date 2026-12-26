//! TCP transports for remote connections. A WireGuard peer is the resolved address inside the tunnel.
use super::ssh::connection::DirectTcpStream;
use std::{
    io,
    net::SocketAddr,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
};
pub(crate) enum NetworkStream {
    Tcp(TcpStream),
    Socks5(TcpStream),
    // ureq requires Sync. The upgraded connection only needs exclusive access for I/O.
    HttpConnect(sync_wrapper::SyncWrapper<hyper_util::rt::TokioIo<hyper::upgrade::Upgraded>>),
    #[cfg(feature = "rdp-enterprise")]
    Gateway {
        stream: tokio::io::DuplexStream,
        policy: rustrdp::gateway::Policy,
        sideband: Option<std::sync::Arc<crate::rdp::GatewayUdp>>,
        _stop: tokio_util::sync::DropGuard,
    },
    Ssh(DirectTcpStream),
    WireGuard {
        stream: super::wireguard::TcpStream,
        session: super::wireguard::Session,
        peer: SocketAddr,
        _session: std::sync::Arc<super::vpn::SessionSlot>,
    },
    Cstp {
        stream: cstp::Stream,
        _session: std::sync::Arc<super::vpn::SessionSlot>,
    },
}
impl AsyncRead for NetworkStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(s) | Self::Socks5(s) => Pin::new(s).poll_read(cx, buf),
            Self::HttpConnect(s) => Pin::new(s.get_mut()).poll_read(cx, buf),
            #[cfg(feature = "rdp-enterprise")]
            Self::Gateway { stream, .. } => Pin::new(stream).poll_read(cx, buf),
            Self::Ssh(s) => Pin::new(s).poll_read(cx, buf),
            Self::Cstp { stream, .. } => Pin::new(stream).poll_read(cx, buf),
            Self::WireGuard { stream, .. } => Pin::new(stream).poll_read(cx, buf),
        }
    }
}
impl AsyncWrite for NetworkStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Tcp(s) | Self::Socks5(s) => Pin::new(s).poll_write(cx, buf),
            Self::HttpConnect(s) => Pin::new(s.get_mut()).poll_write(cx, buf),
            #[cfg(feature = "rdp-enterprise")]
            Self::Gateway { stream, .. } => Pin::new(stream).poll_write(cx, buf),
            Self::Ssh(s) => Pin::new(s).poll_write(cx, buf),
            Self::Cstp { stream, .. } => Pin::new(stream).poll_write(cx, buf),
            Self::WireGuard { stream, .. } => Pin::new(stream).poll_write(cx, buf),
        }
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(s) | Self::Socks5(s) => Pin::new(s).poll_flush(cx),
            Self::HttpConnect(s) => Pin::new(s.get_mut()).poll_flush(cx),
            #[cfg(feature = "rdp-enterprise")]
            Self::Gateway { stream, .. } => Pin::new(stream).poll_flush(cx),
            Self::Ssh(s) => Pin::new(s).poll_flush(cx),
            Self::Cstp { stream, .. } => Pin::new(stream).poll_flush(cx),
            Self::WireGuard { stream, .. } => Pin::new(stream).poll_flush(cx),
        }
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(s) | Self::Socks5(s) => Pin::new(s).poll_shutdown(cx),
            Self::HttpConnect(s) => Pin::new(s.get_mut()).poll_shutdown(cx),
            #[cfg(feature = "rdp-enterprise")]
            Self::Gateway { stream, .. } => Pin::new(stream).poll_shutdown(cx),
            Self::Ssh(s) => Pin::new(s).poll_shutdown(cx),
            Self::Cstp { stream, .. } => Pin::new(stream).poll_shutdown(cx),
            Self::WireGuard { stream, .. } => Pin::new(stream).poll_shutdown(cx),
        }
    }
}
