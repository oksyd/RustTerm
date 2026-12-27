//! Owned SSH direct-tcpip transport. The authenticated SSH broker consumes
//! requests and closes when the last handle or open stream is released.
use super::FailureKind;
use crate::connection_progress::Step;
use crate::i18n::messages as i18n_key;
use russh::client;
use std::{
    io::ErrorKind,
    pin::Pin,
    sync::{Arc, OnceLock},
    task::{Context as TaskContext, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::{mpsc, oneshot},
};
use tokio_util::sync::CancellationToken;

pub(crate) type SshResult<T> = std::result::Result<T, (FailureKind, String)>;

#[derive(Default)]
pub(crate) struct TunnelInfo {
    pub(crate) server_identification: OnceLock<String>,
    pub(crate) failure: OnceLock<ErrorKind>,
}

pub(crate) struct TcpRequest {
    pub host: String,
    pub port: u16,
    pub reply: oneshot::Sender<SshResult<russh::ChannelStream<client::Msg>>>,
}

#[derive(Clone)]
pub(crate) struct TunnelConnector(Arc<TunnelConnection>);
struct TunnelConnection {
    requests: mpsc::Sender<TcpRequest>,
    stop: CancellationToken,
    info: Arc<TunnelInfo>,
}
impl Drop for TunnelConnection {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}
impl TunnelConnector {
    pub(crate) fn channel(
        stop: CancellationToken,
        info: Arc<TunnelInfo>,
    ) -> (Self, mpsc::Receiver<TcpRequest>) {
        let (requests, receiver) = mpsc::channel(32);
        let connection = Self(Arc::new(TunnelConnection {
            requests,
            stop,
            info,
        }));
        (connection, receiver)
    }

    pub(crate) fn server_identification(&self) -> Option<&str> {
        self.0.info.server_identification.get().map(String::as_str)
    }
    pub(crate) fn failure(&self) -> Option<ErrorKind> {
        self.0.info.failure.get().copied()
    }
    pub(crate) async fn closed(&self) {
        self.0.stop.cancelled().await;
    }
    pub(crate) async fn open(&self, host: String, port: u16) -> SshResult<DirectTcpStream> {
        Step::Destination
            .during(self.open_channel(host, port))
            .await
    }

    async fn open_channel(&self, host: String, port: u16) -> SshResult<DirectTcpStream> {
        let host = crate::config::known_hosts::normalize_host(&host)
            .map_err(|e| (FailureKind::Dns, e.to_string()))?;
        if port == 0 {
            return Err((
                FailureKind::Network,
                crate::i18n::tr(i18n_key::CONNECTIONS_INVALID_SSH_ENDPOINT).into(),
            ));
        }
        let (reply, response) = oneshot::channel();
        let cancelled = || {
            (
                FailureKind::Network,
                crate::i18n::tr(i18n_key::CONNECTIONS_CONNECTION_CANCELLED).into(),
            )
        };
        tokio::select! {
            biased;
            _ = self.closed() => return Err(cancelled()),
            result = self.0.requests.send(TcpRequest { host, port, reply }) => {
                result.map_err(|e| (FailureKind::Network, e.to_string()))?
            }
        }
        let stream = tokio::select! {
            biased;
            _ = self.closed() => return Err(cancelled()),
            result = response => result.map_err(|e| (FailureKind::Network, e.to_string()))??,
        };
        Ok(DirectTcpStream {
            stream,
            _connection: self.clone(),
        })
    }
}
pub(crate) struct DirectTcpStream {
    stream: russh::ChannelStream<client::Msg>,
    _connection: TunnelConnector,
}
impl AsyncRead for DirectTcpStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        bytes: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_read(cx, bytes)
    }
}
impl AsyncWrite for DirectTcpStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.get_mut().stream).poll_write(cx, bytes)
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_flush(cx)
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_shutdown(cx)
    }
}
