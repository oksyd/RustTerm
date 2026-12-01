use super::{Shared, device::Frame};
use crate::{Lease, wire};
use std::{future::pending, io, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt},
    sync::mpsc,
    task::JoinSet,
    time::{Instant, sleep_until},
};

// The type octet in a v1 STF record. Compression is never negotiated.
const DATA: u8 = 0;
const DPD_REQUEST: u8 = 3;
const DPD_RESPONSE: u8 = 4;
const DISCONNECT: u8 = 5;
const KEEPALIVE: u8 = 7;
const TERMINATE: u8 = 9;

async fn receive(
    kind: u8,
    data: Vec<u8>,
    shared: &Shared,
    tx: &mpsc::Sender<Frame>,
    mtu: usize,
) -> io::Result<()> {
    match kind {
        DATA if data.len() > mtu => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "CSTP packet exceeds negotiated MTU",
            ));
        }
        DATA => shared.lock()?.device.incoming = Some(data),
        DPD_REQUEST => {
            tx.send((DPD_RESPONSE, data))
                .await
                .map_err(io::Error::other)?;
            shared.lock()?.device.last_send = Instant::now();
        }
        DPD_RESPONSE | KEEPALIVE => {}
        DISCONNECT | TERMINATE => {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "VPN gateway ended the tunnel",
            ));
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected CSTP record type",
            ));
        }
    }
    Ok(())
}

async fn wait_until(deadline: Option<Instant>) {
    match deadline {
        Some(at) => sleep_until(at).await,
        None => pending::<()>().await,
    }
}

pub(super) async fn run<S>(
    io: S,
    shared: &Shared,
    mut out: mpsc::Receiver<Frame>,
    tx: mpsc::Sender<Frame>,
    lease: &Lease,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (reader, mut writer) = tokio::io::split(io);
    let mut writers = JoinSet::new();
    writers.spawn(async move {
        while let Some((kind, data)) = out.recv().await {
            tokio::time::timeout(
                Duration::from_secs(30),
                wire::write(&mut writer, kind, &data),
            )
            .await??;
            if kind == DISCONNECT {
                writer.shutdown().await?;
                break;
            }
        }
        Ok::<_, io::Error>(())
    });
    tokio::select! {
        _ = shared.stop.notified() => {
            // Last user closed the VPN. Keep record ordering even if the writer is
            // partway through a TLS write, but never wait indefinitely to log out.
            tokio::time::timeout(Duration::from_secs(1), async {
                // 0xb0 denotes an explicit user disconnect.
                tx.send((DISCONNECT, vec![0xb0])).await.map_err(io::Error::other)?;
                wait_writer(&mut writers).await
            }).await?
        }
        result = wait_writer(&mut writers) => result,
        result = drive(reader, shared, &tx, lease) => result,
    }
}

async fn wait_writer(writers: &mut JoinSet<io::Result<()>>) -> io::Result<()> {
    writers
        .join_next()
        .await
        .ok_or_else(|| io::Error::other("VPN writer ended"))?
        .map_err(io::Error::other)?
}

/// The frame reader survives timer/socket wakeups so partial wire records cannot be lost.
async fn drive(
    mut reader: impl AsyncRead + Unpin,
    shared: &Shared,
    tx: &mpsc::Sender<Frame>,
    lease: &Lease,
) -> io::Result<()> {
    let mut frame = Box::pin(wire::read(&mut reader));
    let mut last_received = Instant::now();
    let mut probe_sent = None;
    let keepalive = lease.keepalive.filter(|d| !d.is_zero());
    let dpd = lease.dpd.filter(|d| !d.is_zero());
    loop {
        let now = Instant::now();
        let (delay, waiting_input, last_sent) = {
            let mut network = shared.lock()?;
            let delay = network.poll(now);
            (
                delay,
                network.device.incoming.is_some(),
                network.device.last_send,
            )
        };
        let blocked = tx.capacity() == 0;
        // When the transmitter has no capacity the next smoltcp poll can report
        // "immediate". Resume when a record has drained rather than spinning.
        let mut deadline = delay
            .filter(|d| !blocked || !d.is_zero())
            .and_then(|d| now.checked_add(d));
        let probe_at = dpd.and_then(|d| probe_sent.unwrap_or(last_received).checked_add(d));
        let ping_at = keepalive.and_then(|d| last_sent.checked_add(d));
        if let Some(at) = probe_at
            && now >= at
            && probe_sent.is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "VPN gateway stopped responding",
            ));
        }
        if !blocked {
            if probe_at.is_some_and(|at| now >= at) {
                tx.try_send((DPD_REQUEST, vec![]))
                    .map_err(io::Error::other)?;
                probe_sent = Some(now);
                shared.lock()?.device.last_send = now;
                continue;
            }
            if ping_at.is_some_and(|at| now >= at) {
                tx.try_send((KEEPALIVE, vec![])).map_err(io::Error::other)?;
                shared.lock()?.device.last_send = now;
                continue;
            }
            deadline = [deadline, probe_at, ping_at].into_iter().flatten().min();
        }
        tokio::select! {
            _ = shared.wake.notified() => {}
            capacity = tx.reserve(), if blocked => { drop(capacity.map_err(io::Error::other)?); }
            _ = wait_until(deadline) => {}
            input = &mut frame, if !waiting_input => {
                let (kind, data) = input?;
                drop(frame);
                frame = Box::pin(wire::read(&mut reader));
                last_received = Instant::now();
                probe_sent = None;
                receive(kind, data, shared, tx, lease.mtu).await?;
            }
        }
    }
}
