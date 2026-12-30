//! SSH socket policy shared by the final server and each jump host.
mod uplink;
use super::WRITE_STALL_TIMEOUT;
use crate::network::tunnel::UploadWindow;
use russh::client;
use std::{
    io,
    pin::Pin,
    sync::Arc,
    task::{Context as TaskContext, Poll},
    time::Duration,
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_util::{
    bytes::{Buf, BufMut, BytesMut},
    io::poll_read_buf,
    sync::CancellationToken,
};

#[derive(Clone, Copy)]
pub(in crate::session) enum Traffic {
    Standard,
    Desktop,
}

// SSH flow control applies to every hop. Bound the desktop burst queued in
// front of the next interactive reply, while leaving two 128 KiB read batches
// in flight. Bulk transfers on ordinary SSH connections keep their full window.
const DESKTOP_WINDOW: u32 = 256 * 1024;
// Leave room for SSH framing and control messages in addition to payload.
const READ_AHEAD_LIMIT: usize = 2 * DESKTOP_WINDOW as usize;
const READ_CHUNK: usize = 16 * 1024;

pub(super) trait SshStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> SshStream for T {}

impl Traffic {
    pub(super) fn transport(
        self,
        stream: Box<dyn SshStream>,
        token: CancellationToken,
    ) -> WireStream {
        let mut wire = WireStream {
            stream,
            cancelled: Box::pin(token.clone().cancelled_owned()),
            token,
            desktop: None,
        };
        if matches!(self, Self::Desktop) {
            let upload = Arc::new(UploadWindow::new());
            wire.stream = Box::new(uplink::DesktopSocket::new(
                wire.stream,
                wire.token.clone(),
                upload.clone(),
            ));
            wire.desktop = Some(DesktopIo {
                ahead: BytesMut::new(),
                shutdown_deadline: None,
                upload,
            });
        }
        wire
    }

    pub(super) fn client_config(self, keepalive_secs: u64, keepalive_max: usize) -> client::Config {
        let mut config = client::Config::default();
        if matches!(self, Self::Desktop) {
            config.window_size = DESKTOP_WINDOW;
        }
        config.keepalive_interval =
            (keepalive_secs > 0).then(|| Duration::from_secs(keepalive_secs));
        config.keepalive_max = keepalive_max.max(1);
        config.nodelay = true;
        config
    }
}

/// Cancellation is part of the underlying socket's readiness, so dropping a
/// stalled handshake/auth operation cannot leave russh's task holding the TCP
/// connection indefinitely.
pub(super) struct WireStream {
    stream: Box<dyn SshStream>,
    cancelled: Pin<Box<dyn Future<Output = ()> + Send>>,
    token: CancellationToken,
    desktop: Option<DesktopIo>,
}

struct DesktopIo {
    upload: Arc<UploadWindow>,
    ahead: BytesMut,
    shutdown_deadline: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl DesktopIo {
    // russh reads the length and body separately. Take whatever is ready in
    // one read, without waiting for a complete packet or filling the chunk.
    fn poll_fill<S: AsyncRead + Unpin>(
        &mut self,
        stream: &mut S,
        cx: &mut TaskContext<'_>,
    ) -> Poll<io::Result<usize>> {
        let chunk = READ_CHUNK.min(READ_AHEAD_LIMIT - self.ahead.len());
        self.ahead.reserve(chunk);
        let mut space = (&mut self.ahead).limit(chunk);
        poll_read_buf(Pin::new(stream), cx, &mut space)
    }

    fn poll_read<S: AsyncRead + Unpin>(
        &mut self,
        stream: &mut S,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        if self.ahead.is_empty() {
            if buf.remaining() >= READ_CHUNK {
                return Pin::new(stream).poll_read(cx, buf);
            }
            std::task::ready!(self.poll_fill(stream, cx))?;
        }
        let count = self.ahead.len().min(buf.remaining());
        buf.put_slice(&self.ahead[..count]);
        self.ahead.advance(count);
        // Reuse the regular read buffer but release burst storage once drained.
        if self.ahead.is_empty() && self.ahead.try_reclaim(2 * READ_CHUNK) {
            self.ahead = BytesMut::new();
        }
        Poll::Ready(Ok(()))
    }
}

impl WireStream {
    pub(super) fn upload(&self) -> Option<Arc<UploadWindow>> {
        self.desktop.as_ref().map(|io| io.upload.clone())
    }

    fn check_cancelled(&mut self, cx: &mut TaskContext<'_>) -> io::Result<()> {
        if self.token.is_cancelled() || self.cancelled.as_mut().poll(cx).is_ready() {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        Ok(())
    }

    fn poll_output<T>(
        &mut self,
        cx: &mut TaskContext<'_>,
        operation: impl FnOnce(
            Pin<&mut Box<dyn SshStream>>,
            &mut TaskContext<'_>,
        ) -> Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        self.check_cancelled(cx)?;
        let result = operation(Pin::new(&mut self.stream), cx);
        // Only the uplink writer can measure socket progress while its queue
        // is full. Keep draining the peer so it can resume reading from us.
        if result.is_pending()
            && let Some(desktop) = &mut self.desktop
            && desktop.ahead.len() < READ_AHEAD_LIMIT
            && let Poll::Ready(n) = desktop.poll_fill(&mut self.stream, cx)?
            && n > 0
        {
            cx.waker().wake_by_ref();
        }
        result
    }
}
impl AsyncRead for WireStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        this.check_cancelled(cx)?;
        match &mut this.desktop {
            Some(io) => io.poll_read(&mut this.stream, cx, buf),
            None => Pin::new(&mut this.stream).poll_read(cx, buf),
        }
    }
}
impl AsyncWrite for WireStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.poll_output(cx, |stream, cx| stream.poll_write(cx, buf))
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        self.poll_output(cx, AsyncWrite::poll_flush)
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let cancelled = this.check_cancelled(cx).is_err();
        let Some(desktop) = &mut this.desktop else {
            return Pin::new(&mut this.stream).poll_shutdown(cx);
        };
        // russh shuts down after the session ends and before delivering its
        // disconnect reason. A second error here would skip that notification.
        if cancelled || Pin::new(&mut this.stream).poll_shutdown(cx).is_ready() {
            return Poll::Ready(Ok(()));
        }
        desktop
            .shutdown_deadline
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(WRITE_STALL_TIMEOUT)))
            .as_mut()
            .poll(cx)
            .map(Ok)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, BufWriter, duplex};

    #[tokio::test(start_paused = true)]
    async fn desktop_inbound_activity_cannot_extend_a_stalled_flush() {
        let (local, mut peer) = duplex(1);
        let mut wire =
            Traffic::Desktop.transport(Box::new(BufWriter::new(local)), CancellationToken::new());
        wire.write_all(b"ab").await.unwrap();
        wire.flush().await.unwrap();
        tokio::task::yield_now().await;
        tokio::time::advance(WRITE_STALL_TIMEOUT / 2).await;
        peer.write_u8(1).await.unwrap();
        assert_eq!(wire.read_u8().await.unwrap(), 1);
        let error = tokio::time::timeout(
            WRITE_STALL_TIMEOUT / 2 + Duration::from_millis(5),
            wire.read_u8(),
        )
        .await
        .expect("unread SSH output must not block the session forever")
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        // russh shuts down before it delivers the disconnect reason.
        wire.shutdown().now_or_never().unwrap().unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_desktop_writes_time_out_from_the_last_socket_progress() {
        let (local, mut peer) = duplex(1);
        let mut wire = Traffic::Desktop.transport(Box::new(local), CancellationToken::new());
        wire.write_all(&[1, 2, 3]).await.unwrap();
        tokio::task::yield_now().await;
        tokio::time::advance(WRITE_STALL_TIMEOUT / 2).await;
        assert_eq!(peer.read_u8().await.unwrap(), 1);
        tokio::task::yield_now().await;
        tokio::time::advance(WRITE_STALL_TIMEOUT * 3 / 4).await;
        assert!(wire.read_u8().now_or_never().is_none());
        let error = tokio::time::timeout(WRITE_STALL_TIMEOUT / 2, wire.read_u8())
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(peer.read_u8().await.unwrap(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn ordinary_ssh_waits_for_flush_without_prefetch_or_a_desktop_deadline() {
        let (local, mut peer) = duplex(1);
        let mut wire =
            Traffic::Standard.transport(Box::new(BufWriter::new(local)), CancellationToken::new());
        wire.write_all(b"ab").await.unwrap();
        peer.write_u8(1).await.unwrap();
        assert!(wire.flush().now_or_never().is_none());
        tokio::time::advance(WRITE_STALL_TIMEOUT * 2).await;
        assert!(wire.flush().now_or_never().is_none());
        assert!(peer.write_u8(2).now_or_never().is_none());
        assert_eq!(peer.read_u8().await.unwrap(), b'a');
        wire.flush().await.unwrap();
        assert_eq!(peer.read_u8().await.unwrap(), b'b');
        assert_eq!(wire.read_u8().await.unwrap(), 1);
    }

    async fn fill_uplink(wire: &mut WireStream) {
        let data = vec![2; READ_CHUNK];
        wire.write_all(&data).await.unwrap();
        wire.write_all(&data).await.unwrap();
    }

    #[tokio::test]
    async fn blocked_desktop_stops_reading_at_the_limit_and_cancels_immediately() {
        let capacity = READ_AHEAD_LIMIT + 1;
        let (local, mut peer) = duplex(capacity);
        let stop = CancellationToken::new();
        let mut wire = Traffic::Desktop.transport(Box::new(local), stop.clone());
        let bytes = vec![42; capacity];
        wire.write_all(&bytes).await.unwrap();
        fill_uplink(&mut wire).await;
        peer.write_all(&bytes).await.unwrap();
        for _ in 0..64 {
            assert!(wire.write_u8(1).now_or_never().is_none());
        }
        // One byte must still be in the actual socket.
        assert_eq!(peer.write(&bytes).await.unwrap(), READ_AHEAD_LIMIT);
        stop.cancel();
        assert_eq!(
            wire.write_u8(1).await.unwrap_err().kind(),
            io::ErrorKind::ConnectionAborted
        );
        assert_eq!(
            wire.read_u8().await.unwrap_err().kind(),
            io::ErrorKind::ConnectionAborted
        );
    }
    #[tokio::test(start_paused = true)]
    async fn slow_socket_progress_keeps_a_full_uplink_alive() {
        let (local, mut peer) = duplex(1);
        let stop = CancellationToken::new();
        let mut wire = Traffic::Desktop.transport(Box::new(local), stop.clone());
        wire.write_u8(1).await.unwrap();
        fill_uplink(&mut wire).await;
        let mut next = std::pin::pin!(wire.write_u8(3));
        assert!((&mut next).now_or_never().is_none());
        for expected in [1, 2, 2] {
            tokio::time::advance(WRITE_STALL_TIMEOUT / 2).await;
            assert_eq!(peer.read_u8().await.unwrap(), expected);
            tokio::task::yield_now().await;
            assert!(
                (&mut next).now_or_never().is_none(),
                "live socket timed out"
            );
        }
        stop.cancel();
        assert_eq!(
            next.await.unwrap_err().kind(),
            io::ErrorKind::ConnectionAborted
        );
    }

    #[tokio::test(start_paused = true)]
    async fn desktop_sends_in_order_through_a_stalled_flush_and_drains_on_shutdown() {
        let (local, mut peer) = duplex(1);
        let mut wire =
            Traffic::Desktop.transport(Box::new(BufWriter::new(local)), CancellationToken::new());
        wire.write_all(b"ab").await.unwrap();
        tokio::time::timeout(Duration::from_millis(500), wire.flush())
            .await
            .expect("the SSH receiver must be able to resume")
            .unwrap();
        peer.write_u8(7).await.unwrap();
        assert_eq!(wire.read_u8().await.unwrap(), 7);
        wire.write_all(b"cd").await.unwrap();
        let mut received = Vec::new();
        tokio::try_join!(wire.shutdown(), peer.read_to_end(&mut received)).unwrap();
        assert_eq!(received, b"abcd");
    }

    #[tokio::test(start_paused = true)]
    async fn desktop_backpressure_is_bounded_and_keeps_partial_writes_in_order() {
        let (local, mut peer) = duplex(3);
        let mut wire = Traffic::Desktop.transport(Box::new(local), CancellationToken::new());
        let bytes: Vec<_> = (0..READ_CHUNK * 4).map(|i| (i % 251) as u8).collect();
        let mut transmit = std::pin::pin!(wire.write_all(&bytes));
        assert!((&mut transmit).now_or_never().is_none());
        tokio::task::yield_now().await;
        assert!((&mut transmit).now_or_never().is_none());
        let mut received = vec![0; bytes.len()];
        tokio::try_join!(transmit, peer.read_exact(&mut received)).unwrap();
        assert!(received == bytes);
    }
}
