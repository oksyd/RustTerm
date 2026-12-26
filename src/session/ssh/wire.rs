//! SSH socket policy shared by the final server and each jump host.
use super::WRITE_STALL_TIMEOUT;
use russh::client;
use std::{
    io,
    pin::Pin,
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

impl Traffic {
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

    pub(super) fn stream<S>(self, stream: S, token: CancellationToken) -> WireStream<S> {
        WireStream {
            stream,
            cancelled: Box::pin(token.clone().cancelled_owned()),
            token,
            desktop: matches!(self, Self::Desktop).then(DesktopIo::default),
        }
    }
}

/// Cancellation is part of the underlying socket's readiness, so dropping a
/// stalled handshake/auth operation cannot leave russh's task holding the TCP
/// connection indefinitely.
pub(super) struct WireStream<S> {
    stream: S,
    cancelled: Pin<Box<dyn Future<Output = ()> + Send>>,
    token: CancellationToken,
    desktop: Option<DesktopIo>,
}

#[derive(Default)]
struct DesktopIo {
    ahead: BytesMut,
    stalled: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl DesktopIo {
    // russh awaits the socket writer outside its keepalive loop. Only an
    // outstanding write needs a deadline, never a quiet desktop or slow RTT.
    fn timed_out(&mut self, cx: &mut TaskContext<'_>) -> bool {
        self.stalled
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(WRITE_STALL_TIMEOUT)))
            .as_mut()
            .poll(cx)
            .is_ready()
    }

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

impl<S: AsyncRead + Unpin> WireStream<S> {
    fn check_cancelled(&mut self, cx: &mut TaskContext<'_>) -> io::Result<()> {
        if self.token.is_cancelled() || self.cancelled.as_mut().poll(cx).is_ready() {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        Ok(())
    }

    fn poll_output<T>(
        &mut self,
        cx: &mut TaskContext<'_>,
        operation: impl FnOnce(Pin<&mut S>, &mut TaskContext<'_>) -> Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        self.check_cancelled(cx)?;
        let result = operation(Pin::new(&mut self.stream), cx);
        if let Some(desktop) = &mut self.desktop {
            if result.is_ready() {
                desktop.stalled = None;
            } else if desktop.timed_out(cx) {
                return Poll::Ready(Err(io::ErrorKind::TimedOut.into()));
            } else if desktop.ahead.len() < READ_AHEAD_LIMIT {
                // russh finishes writing before it reads again. Drain a chunk
                // so a peer blocked on its own write can resume reading us.
                if let Poll::Ready(n) = desktop.poll_fill(&mut self.stream, cx)?
                    && n > 0
                {
                    cx.waker().wake_by_ref();
                }
            }
        }
        result
    }
}
impl<S: AsyncRead + Unpin> AsyncRead for WireStream<S> {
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
impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for WireStream<S> {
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
        if cancelled
            || desktop
                .stalled
                .as_ref()
                .is_some_and(|timer| timer.is_elapsed())
        {
            return Poll::Ready(Ok(()));
        }
        if Pin::new(&mut this.stream).poll_shutdown(cx).is_pending() && !desktop.timed_out(cx) {
            return Poll::Pending;
        }
        Poll::Ready(Ok(()))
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
        let mut wire = Traffic::Desktop.stream(BufWriter::new(local), CancellationToken::new());
        wire.write_all(b"ab").await.unwrap();
        let mut flush = std::pin::pin!(wire.flush());
        assert!((&mut flush).now_or_never().is_none());
        tokio::time::advance(WRITE_STALL_TIMEOUT / 2).await;
        peer.write_u8(1).await.unwrap();
        assert!((&mut flush).now_or_never().is_none());
        let error = tokio::time::timeout(WRITE_STALL_TIMEOUT / 2 + Duration::from_millis(5), flush)
            .await
            .expect("unread SSH output must not block the session forever")
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        // russh shuts down before it delivers the disconnect reason.
        wire.shutdown().now_or_never().unwrap().unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn only_stalled_desktop_writes_time_out_and_progress_renews_the_deadline() {
        for traffic in [Traffic::Desktop, Traffic::Standard] {
            let (local, mut peer) = duplex(1);
            let mut wire = traffic.stream(local, CancellationToken::new());
            wire.write_u8(1).await.unwrap();
            assert!(wire.write_u8(2).now_or_never().is_none());
            tokio::time::advance(WRITE_STALL_TIMEOUT / 2).await;
            assert_eq!(peer.read_u8().await.unwrap(), 1);
            wire.write_u8(2).await.unwrap();
            assert!(wire.write_u8(3).now_or_never().is_none());
            tokio::time::advance(WRITE_STALL_TIMEOUT * 3 / 4).await;
            assert!(wire.write_u8(3).now_or_never().is_none());
            tokio::time::advance(WRITE_STALL_TIMEOUT / 2).await;
            let result = wire.write_u8(3).now_or_never();
            match traffic {
                Traffic::Desktop => assert_eq!(
                    result
                        .expect("stalled write must finish")
                        .unwrap_err()
                        .kind(),
                    io::ErrorKind::TimedOut
                ),
                Traffic::Standard => assert!(result.is_none()),
            }
        }
    }

    #[tokio::test]
    async fn pending_flush_drains_only_desktop_input_and_preserves_both_directions() {
        for traffic in [Traffic::Desktop, Traffic::Standard] {
            let (local, mut peer) = duplex(1);
            let mut wire = traffic.stream(BufWriter::new(local), CancellationToken::new());
            wire.write_all(b"ab").await.unwrap();
            peer.write_u8(1).await.unwrap();
            assert!(wire.flush().now_or_never().is_none());
            let next = peer.write_u8(2).now_or_never();
            match traffic {
                Traffic::Desktop => next.unwrap().unwrap(),
                Traffic::Standard => assert!(next.is_none()),
            }
            assert_eq!(peer.read_u8().await.unwrap(), b'a');
            wire.flush().await.unwrap();
            assert_eq!(peer.read_u8().await.unwrap(), b'b');
            assert_eq!(wire.read_u8().await.unwrap(), 1);
            if matches!(traffic, Traffic::Desktop) {
                assert_eq!(wire.read_u8().await.unwrap(), 2);
            }
        }
    }

    #[tokio::test]
    async fn blocked_desktop_stops_reading_at_the_limit_and_cancels_immediately() {
        let capacity = READ_AHEAD_LIMIT + 1;
        let (local, mut peer) = duplex(capacity);
        let stop = CancellationToken::new();
        let mut wire = Traffic::Desktop.stream(local, stop.clone());
        let bytes = vec![42; capacity];
        wire.write_all(&bytes).await.unwrap();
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
}
