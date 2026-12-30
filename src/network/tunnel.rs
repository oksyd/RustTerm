//! Owned SSH direct-tcpip transport. The authenticated SSH broker consumes
//! requests and closes when the last handle or open stream is released.
use super::FailureKind;
use crate::connection_progress::Step;
use crate::i18n::messages as i18n_key;
use russh::client;
use std::{
    io::ErrorKind,
    pin::Pin,
    sync::{Arc, Mutex, OnceLock},
    task::{Context as TaskContext, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::{Notify, futures::OwnedNotified, mpsc, oneshot},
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

/// russh eagerly batches channel data before returning to the packet reader.
/// Admit one batch per hop until the wire makes progress. A notification never
/// reserves the next write for a channel that may have cancelled its upload.
pub(crate) struct UploadWindow {
    state: Mutex<UploadState>,
    ready: Arc<Notify>,
}

enum UploadState {
    Idle,
    Busy,
    Closed,
}

impl UploadWindow {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(UploadState::Idle),
            ready: Arc::default(),
        }
    }

    pub(crate) fn flushed(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*state, UploadState::Busy) {
            *state = UploadState::Idle;
            drop(state);
            self.ready.notify_waiters();
        }
    }

    pub(crate) fn close(&self) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = UploadState::Closed;
        self.ready.notify_waiters();
    }
}

struct Upload {
    window: Arc<UploadWindow>,
    wait: Pin<Box<OwnedNotified>>,
}

impl Upload {
    fn poll_write(
        &mut self,
        cx: &mut TaskContext<'_>,
        channel: Pin<&mut russh::ChannelStream<client::Msg>>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        // Leave room for framing and control traffic even if russh drains
        // its ten pending messages together after a burst of control flushes.
        const BATCH: usize = 2 * 1024;
        let mut state = self.window.state.lock().unwrap_or_else(|e| e.into_inner());
        match *state {
            UploadState::Closed => Poll::Ready(Err(ErrorKind::BrokenPipe.into())),
            UploadState::Busy => {
                // Discard an earlier wake if another channel went first.
                while self.wait.as_mut().poll(cx).is_ready() {
                    self.wait.set(self.window.ready.clone().notified_owned());
                }
                Poll::Pending
            }
            UploadState::Idle => {
                // The wire can flush on another thread as soon as the nonblocking
                // channel enqueue succeeds. Publish both under the same lock.
                let n =
                    std::task::ready!(channel.poll_write(cx, &bytes[..bytes.len().min(BATCH)]))?;
                *state = UploadState::Busy;
                Poll::Ready(Ok(n))
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct TunnelConnector(Arc<TunnelConnection>);
struct TunnelConnection {
    requests: mpsc::Sender<TcpRequest>,
    stop: CancellationToken,
    info: Arc<TunnelInfo>,
    upload: Option<Arc<UploadWindow>>,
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
        upload: Option<Arc<UploadWindow>>,
    ) -> (Self, mpsc::Receiver<TcpRequest>) {
        let (requests, receiver) = mpsc::channel(32);
        let connection = Self(Arc::new(TunnelConnection {
            requests,
            stop,
            info,
            upload,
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
        Ok(DirectTcpStream::new(
            stream,
            self.0.upload.clone(),
            Some(self.clone()),
        ))
    }
}
pub(crate) struct DirectTcpStream {
    stream: russh::ChannelStream<client::Msg>,
    upload: Option<Upload>,
    // A jump channel's parent handle is owned by the next SSH session.
    _connection: Option<TunnelConnector>,
}

impl DirectTcpStream {
    pub(crate) fn new(
        stream: russh::ChannelStream<client::Msg>,
        window: Option<Arc<UploadWindow>>,
        connection: Option<TunnelConnector>,
    ) -> Self {
        let upload = window.map(|window| Upload {
            wait: Box::pin(window.ready.clone().notified_owned()),
            window,
        });
        Self {
            stream,
            upload,
            _connection: connection,
        }
    }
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
        let this = self.get_mut();
        let channel = Pin::new(&mut this.stream);
        match &mut this.upload {
            Some(upload) => upload.poll_write(cx, channel, bytes),
            None => channel.poll_write(cx, bytes),
        }
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_flush(cx)
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_shutdown(cx)
    }
}
