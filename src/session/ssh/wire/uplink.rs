//! russh drives its packet reader and writer in one task. An uplink stall must
//! not keep already received desktop frames or ping replies inside that task.
use super::{READ_CHUNK, UploadWindow, WRITE_STALL_TIMEOUT};
use crate::session::transport::write_all_cancellable;
use std::{
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf, ReadHalf, WriteHalf},
    task::JoinHandle,
};
use tokio_util::{io::simplex, sync::CancellationToken};

pub(super) struct DesktopSocket<S> {
    reader: ReadHalf<S>,
    writer: Output<WriteHalf<S>>,
    stop: CancellationToken,
    upload: Arc<UploadWindow>,
}

enum Output<W> {
    Direct(W),
    Queued(simplex::Sender, JoinHandle<io::Result<()>>),
    Closed,
}

impl<S: AsyncRead + AsyncWrite> DesktopSocket<S> {
    pub(super) fn new(stream: S, stop: CancellationToken, upload: Arc<UploadWindow>) -> Self {
        let (reader, writer) = tokio::io::split(stream);
        Self {
            reader,
            writer: Output::Direct(writer),
            stop,
            upload,
        }
    }
}

impl<W> Output<W> {
    fn check(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        if let Self::Queued(_, job) = self
            && let Poll::Ready(result) = Pin::new(job).poll(cx)
        {
            *self = Self::Closed;
            result.map_err(io::Error::other)??;
        }
        Ok(())
    }
}

impl<S> Drop for DesktopSocket<S> {
    fn drop(&mut self) {
        self.upload.close();
        if let Output::Queued(_, job) = &self.writer {
            job.abort();
        }
    }
}

impl<S: AsyncRead> AsyncRead for DesktopSocket<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.writer.check(cx)?;
        Pin::new(&mut self.reader).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Send + 'static> DesktopSocket<S> {
    fn poll_output<T>(
        &mut self,
        cx: &mut Context<'_>,
        flush_first: bool,
        operation: impl Fn(Pin<&mut (dyn AsyncWrite + Unpin)>, &mut Context<'_>) -> Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        if let Output::Direct(writer) = &mut self.writer {
            if let Poll::Ready(result) = operation(Pin::new(writer), cx) {
                return Poll::Ready(result);
            }
            // From the first blocked write or flush the pipe is russh's sink.
            // Only its receiver owns the socket. The pipe and in-flight chunk
            // together hold at most 32 KiB of ordered, encrypted output.
            if let Output::Direct(writer) = std::mem::replace(&mut self.writer, Output::Closed) {
                let (pipe, input) = simplex::new(READ_CHUNK);
                let job = tokio::spawn(drain(
                    input,
                    writer,
                    self.stop.clone(),
                    self.upload.clone(),
                    flush_first,
                ));
                self.writer = Output::Queued(pipe, job);
            }
        }
        // Register for the job's result even on the first queued operation.
        // The receiver can disappear just before the socket error is ready.
        self.writer.check(cx)?;
        match &mut self.writer {
            Output::Queued(pipe, _) => match operation(Pin::new(pipe), cx) {
                Poll::Ready(Err(e)) if e.kind() == io::ErrorKind::BrokenPipe => Poll::Pending,
                result => result,
            },
            _ => Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
        }
    }
}

impl<S: AsyncWrite + Send + 'static> AsyncWrite for DesktopSocket<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        // A jump host's ChannelStream can retain the pending write across polls.
        // Its retry must contain at least that same prefix.
        let chunk = &buf[..buf.len().min(READ_CHUNK)];
        self.poll_output(cx, false, |writer, cx| writer.poll_write(cx, chunk))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        std::task::ready!(self.poll_output(cx, true, |writer, cx| writer.poll_flush(cx)))?;
        if matches!(self.writer, Output::Direct(_)) {
            self.upload.flushed();
        }
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.writer.check(cx)?;
        match &mut self.writer {
            Output::Direct(writer) => Pin::new(writer).poll_shutdown(cx),
            Output::Queued(pipe, _) => {
                std::task::ready!(Pin::new(pipe).poll_shutdown(cx))?;
                Poll::Pending
            }
            Output::Closed => Poll::Ready(Ok(())),
        }
    }
}

async fn drain(
    mut input: simplex::Receiver,
    mut writer: impl AsyncWrite + Unpin,
    stop: CancellationToken,
    upload: Arc<UploadWindow>,
    mut flush_first: bool,
) -> io::Result<()> {
    let mut chunk = vec![0; READ_CHUNK];
    loop {
        if !flush_first {
            let read = input.read(&mut chunk).await?;
            if read == 0 {
                return writer.shutdown().await;
            }
            write_all_cancellable(&mut writer, &chunk[..read], &stop, WRITE_STALL_TIMEOUT).await?;
        }
        flush_first = false;
        tokio::time::timeout(WRITE_STALL_TIMEOUT, writer.flush()).await??;
        upload.flushed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;

    #[tokio::test]
    async fn a_closed_uplink_reports_the_socket_failure_even_before_the_task_returns() {
        let (local, _peer) = tokio::io::duplex(1);
        let mut socket = DesktopSocket::new(
            local,
            CancellationToken::new(),
            Arc::new(UploadWindow::new()),
        );
        let (pipe, input) = simplex::new(1);
        let (finish, wait) = tokio::sync::oneshot::channel();
        // The upload task drops the receiver before Tokio publishes its result.
        socket.writer = Output::Queued(
            pipe,
            tokio::spawn(async move {
                wait.await.unwrap();
                Err(io::ErrorKind::ConnectionReset.into())
            }),
        );
        drop(input);
        let mut write = std::pin::pin!(socket.write(b"input"));
        assert!(
            (&mut write).now_or_never().is_none(),
            "lost the socket error"
        );
        finish.send(()).unwrap();
        assert_eq!(
            write.await.unwrap_err().kind(),
            io::ErrorKind::ConnectionReset
        );
    }
}
