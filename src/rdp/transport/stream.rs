//! Desktop policy and UDP authorization belong to the negotiated RD Gateway
//! connection. Other protocol clients only see the shared network transports.
use crate::network::NetworkStream;
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf};
use tokio_util::either::Either;

pub(in crate::rdp) enum DesktopStream {
    Network(Box<NetworkStream>),
    #[cfg(feature = "rdp-enterprise")]
    Gateway {
        stream: DuplexStream,
        policy: rustrdp::gateway::Policy,
        sideband: Option<std::sync::Arc<super::udp::GatewayUdp>>,
        _stop: tokio_util::sync::DropGuard,
    },
}

impl From<NetworkStream> for DesktopStream {
    fn from(stream: NetworkStream) -> Self {
        Self::Network(Box::new(stream))
    }
}

impl DesktopStream {
    fn io(&mut self) -> Either<&mut NetworkStream, &mut DuplexStream> {
        match self {
            Self::Network(stream) => Either::Left(stream),
            #[cfg(feature = "rdp-enterprise")]
            Self::Gateway { stream, .. } => Either::Right(stream),
        }
    }
}

impl AsyncRead for DesktopStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io()).poll_read(cx, buf)
    }
}

impl AsyncWrite for DesktopStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().io()).poll_write(cx, buf)
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io()).poll_flush(cx)
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io()).poll_shutdown(cx)
    }
}
