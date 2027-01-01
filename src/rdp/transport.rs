use super::{ConnectionFailure, ConnectionStage, RdpError, RdpLatency, Result};
pub(super) mod sidebands;
mod stream;
pub(super) use stream::DesktopStream;
pub(super) mod udp;
use rustrdp::wire;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::{
    sync::{Notify, mpsc, oneshot},
    task::JoinHandle,
    time::timeout,
};
use tokio_util::{
    bytes::{BufMut, Bytes, BytesMut},
    sync::CancellationToken,
};
use zeroize::Zeroize;

const MAX_PDU: usize = 4 * 1024 * 1024;
const MAX_CREDSSP: usize = 65536;
const READ_CHUNK: usize = 16 * 1024;
const MAX_QUEUED_BYTES: usize = 32 * 1024 * 1024;
const MAX_QUEUED_PACKETS: usize = 32768;
// Keep space within the existing bounds for one input PDU even if clipboard
// fragments fill the queue. A batch of 255 slow-path events fits in 4 KiB.
const INPUT_RESERVE: usize = 4096;

/// Cancellation-safe framing: a cancelled read retains its partial message.
pub(super) struct Framed<S> {
    stream: S,
    buffered: BytesMut,
    stage: ConnectionStage,
}

impl<S> Framed<S> {
    pub fn new(stream: S) -> Self {
        Self {
            stream,
            buffered: BytesMut::new(),
            stage: ConnectionStage::Session,
        }
    }

    pub fn stage(&self) -> ConnectionStage {
        self.stage
    }

    pub fn set_stage(&mut self, stage: ConnectionStage) {
        self.stage = stage;
    }

    pub fn get_ref(&self) -> &S {
        &self.stream
    }

    pub fn into_stream(self) -> Result<S> {
        if self.buffered.is_empty() {
            Ok(self.stream)
        } else {
            Err(RdpError::Protocol("unconsumed transport input"))
        }
    }
}

impl<S: AsyncRead + AsyncWrite> Framed<S> {
    pub fn split(
        self,
    ) -> (
        Framed<tokio::io::ReadHalf<S>>,
        Framed<tokio::io::WriteHalf<S>>,
    ) {
        let (read, write) = tokio::io::split(self.stream);
        (
            Framed {
                stream: read,
                buffered: self.buffered,
                stage: self.stage,
            },
            Framed {
                stream: write,
                buffered: BytesMut::new(),
                stage: self.stage,
            },
        )
    }
}

impl<S: AsyncRead + Unpin> Framed<S> {
    pub async fn read_rdstls_capabilities(&mut self) -> Result<()> {
        let bytes = self.read_frame(|_| Ok(Some(8))).await?;
        if bytes[..6] != [1, 0, 1, 0, 1, 0] || u16::from_le_bytes([bytes[6], bytes[7]]) & 1 == 0 {
            return Err(RdpError::Protocol("RDSTLS capabilities"));
        }
        Ok(())
    }

    pub async fn read_rdstls_result(&mut self) -> Result<()> {
        let bytes = self.read_frame(|_| Ok(Some(10))).await?;
        if bytes[..6] != [1, 0, 4, 0, 1, 0] {
            return Err(RdpError::Protocol("RDSTLS authentication response"));
        }
        if bytes[6..] != [0; 4] {
            return Err(RdpError::Authentication);
        }
        Ok(())
    }

    pub async fn read_pdu(&mut self) -> Result<Bytes> {
        self.read_frame(|bytes| Ok(wire::frame_size(bytes, MAX_PDU)?.map(|(_, size)| size)))
            .await
            .map(BytesMut::freeze)
    }

    pub async fn read_credssp(&mut self) -> Result<Vec<u8>> {
        let mut frame = self
            .read_frame(|bytes| Ok(wire::credssp_size(bytes, MAX_CREDSSP)?))
            .await?;
        // The caller owns and zeroizes the authentication message. Do not leave
        // another copy in the allocation shared with the following wire frame.
        let bytes = frame.to_vec();
        frame.as_mut().zeroize();
        Ok(bytes)
    }

    pub async fn read_early_auth(&mut self) -> Result<Vec<u8>> {
        self.read_frame(|_| Ok(Some(4)))
            .await
            .map(|frame| frame.to_vec())
    }

    async fn read_frame(
        &mut self,
        length: impl Fn(&[u8]) -> Result<Option<usize>>,
    ) -> Result<BytesMut> {
        loop {
            if let Some(size) = length(&self.buffered)?
                && self.buffered.len() >= size
            {
                return Ok(self.buffered.split_to(size));
            }
            let remaining = MAX_PDU
                .checked_sub(self.buffered.len())
                .filter(|n| *n > 0)
                .ok_or(RdpError::Limit("transport receive buffer"))?;
            let count = read_chunk(&mut self.stream, &mut self.buffered, remaining)
                .await
                .map_err(|error| RdpError::io(self.stage, error))?;
            if count == 0 {
                return Err(RdpError::network(self.stage, ConnectionFailure::Closed));
            }
        }
    }
}

async fn read_chunk<S: AsyncRead + Unpin>(
    stream: &mut S,
    buffered: &mut BytesMut,
    remaining: usize,
) -> std::io::Result<usize> {
    let amount = remaining.min(READ_CHUNK);
    // Frozen frames can still own the prefix. Fill the tail before growing or detaching it.
    if buffered.len() == buffered.capacity() {
        buffered.reserve(amount);
    }
    stream.read_buf(&mut buffered.limit(amount)).await
}

impl<S: AsyncWrite + Unpin> Framed<S> {
    pub async fn write_packets(&mut self, packets: Vec<Vec<u8>>) -> Result<()> {
        let mut packets = packets.into_iter();
        let Some(mut batch) = packets.next() else {
            return Ok(());
        };
        for packet in packets {
            if batch.len().saturating_add(packet.len()) > MAX_PDU {
                self.write(&batch).await?;
                batch = packet;
            } else {
                batch.extend_from_slice(&packet);
            }
        }
        self.write(&batch).await
    }

    pub async fn write(&mut self, data: &[u8]) -> Result<()> {
        if data.len() > MAX_PDU {
            return Err(RdpError::Limit("outgoing transport packet"));
        }
        self.stream
            .write_all(data)
            .await
            .map_err(|error| RdpError::io(self.stage, error))?;
        // TLS may accept plaintext while encrypted records remain buffered.
        self.stream
            .flush()
            .await
            .map_err(|error| RdpError::io(self.stage, error))
    }
}

/// A single writer preserves each channel's fragment order while allowing input
/// and audio control to make progress between bulk clipboard fragments.
pub(super) struct Writer {
    shared: Arc<Shared>,
    task: JoinHandle<()>,
    duration: Duration,
    stage: ConnectionStage,
    pub errors: mpsc::Receiver<RdpError>,
}

#[derive(Clone)]
pub(super) struct WriterSender {
    shared: Arc<Shared>,
    duration: Duration,
    stage: ConnectionStage,
}

struct Shared {
    queue: Mutex<Queue>,
    ready: Notify,
    available: Notify,
}

struct Queue {
    // Only the negotiated outbound channels occur here. The front keeps its
    // turn until the writer finishes the in-flight packet.
    channels: VecDeque<ChannelQueue>,
    // Last unsent hover in the input sequence. Independent virtual channels
    // rotate around the input queue and do not split a run of pointer moves.
    last_hover_channel: Option<u16>,
    // Include the currently written packet, not just packets waiting in memory.
    bytes: usize,
    packets: usize,
    bulk_bytes: usize,
    bulk_packets: usize,
    stopped: Option<WriterStop>,
    latency: RdpLatency,
}

enum WriterStop {
    User,
    Failed(RdpError),
}

impl WriterStop {
    fn error(&self) -> RdpError {
        match self {
            Self::User => RdpError::Disconnected,
            Self::Failed(error) => error.clone(),
        }
    }
}

struct ChannelQueue {
    id: u16,
    packets: VecDeque<Queued>,
}

struct Queued {
    packet: Vec<u8>,
    cancel: Option<CancellationToken>,
    receipt: Option<oneshot::Sender<Result<()>>>,
    queued_at: std::time::Instant,
    input_generation: Option<rustrdp::InputGeneration>,
}

impl Writer {
    pub fn new<W: AsyncWrite + Unpin + Send + 'static>(
        write: Framed<W>,
        duration: Duration,
    ) -> Self {
        Self::with_limits(
            write,
            duration,
            MAX_QUEUED_BYTES - INPUT_RESERVE,
            MAX_QUEUED_PACKETS - 1,
        )
    }

    fn with_limits<W: AsyncWrite + Unpin + Send + 'static>(
        mut write: Framed<W>,
        duration: Duration,
        bulk_bytes: usize,
        bulk_packets: usize,
    ) -> Self {
        let stage = write.stage();
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue {
                channels: VecDeque::new(),
                last_hover_channel: None,
                bytes: 0,
                packets: 0,
                bulk_bytes,
                bulk_packets,
                stopped: None,
                latency: RdpLatency::default(),
            }),
            ready: Notify::new(),
            available: Notify::new(),
        });
        let worker = shared.clone();
        let (errors_tx, errors) = mpsc::channel(1);
        let task = tokio::spawn(async move {
            loop {
                let next = {
                    let mut queue = worker.queue.lock().unwrap_or_else(|e| e.into_inner());
                    match queue.stopped {
                        None => queue.pop(),
                        Some(WriterStop::User) => break,
                        Some(WriterStop::Failed(_)) => return,
                    }
                };
                let Some(queued) = next else {
                    worker.ready.notified().await;
                    continue;
                };
                let length = queued.packet.len();
                if queued
                    .cancel
                    .as_ref()
                    .is_some_and(CancellationToken::is_cancelled)
                    || queued
                        .input_generation
                        .as_ref()
                        .is_some_and(|generation| !generation.is_valid())
                {
                    worker
                        .queue
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .finished(length, None);
                    worker.available.notify_waiters();
                    if let Some(receipt) = queued.receipt {
                        let _ = receipt.send(Err(RdpError::ClipboardUnavailable));
                    }
                    continue;
                }
                // Cancellation is checked only before beginning a packet. Once
                // bytes have been written, finish it or close the transport.
                let result = timeout(duration, write.write(&queued.packet))
                    .await
                    .map_err(|_| RdpError::network(write.stage(), ConnectionFailure::TimedOut))
                    .and_then(|result| result);
                match result {
                    Ok(()) => {
                        worker
                            .queue
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .finished(length, Some(queued.queued_at.elapsed()));
                        worker.available.notify_waiters();
                        if let Some(receipt) = queued.receipt {
                            let _ = receipt.send(Ok(()));
                        }
                    }
                    Err(error) => {
                        worker.stop(WriterStop::Failed(error.clone()));
                        if let Some(receipt) = queued.receipt {
                            let _ = receipt.send(Err(error.clone()));
                        }
                        let _ = errors_tx.try_send(error);
                        return;
                    }
                }
            }
            if write
                .write(&rustrdp::connection::USER_DISCONNECT)
                .await
                .is_ok()
            {
                let _ = write.stream.shutdown().await;
            }
        });
        Self {
            shared,
            task,
            duration,
            stage,
            errors,
        }
    }

    /// User close is best effort. Only the writer can finish an in-flight
    /// packet without interleaving the disconnect PDU or truncating a TLS record.
    pub async fn disconnect<R: AsyncRead + Unpin>(mut self, peer: Framed<R>) {
        self.shared.stop(WriterStop::User);
        self.shared.ready.notify_one();
        // Let the peer send its final PDUs and TLS close_notify without
        // resetting the socket. Bound both directions by one close deadline.
        let _ = timeout(Duration::from_millis(250), async {
            if (&mut self.task).await.is_ok() {
                let mut remaining = peer.stream.take(MAX_PDU as u64);
                let _ = tokio::io::copy(&mut remaining, &mut tokio::io::sink()).await;
            }
        })
        .await;
    }

    pub fn sender(&self) -> WriterSender {
        WriterSender {
            shared: self.shared.clone(),
            duration: self.duration,
            stage: self.stage,
        }
    }

    pub async fn enqueue(
        &self,
        packet: Vec<u8>,
        cancel: Option<CancellationToken>,
        receipt: Option<oneshot::Sender<Result<()>>>,
    ) -> Result<()> {
        self.sender()
            .enqueue_inner(packet, cancel, receipt, None, false)
            .await
    }

    pub fn take_latency(&self) -> RdpLatency {
        std::mem::take(
            &mut self
                .shared
                .queue
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .latency,
        )
    }
}

impl WriterSender {
    pub async fn enqueue_input(
        &self,
        batch: rustrdp::EncodedInput,
        is_hover: bool,
        cancel: Option<CancellationToken>,
    ) -> Result<()> {
        if batch.packets.is_empty() {
            self.end_hover();
        }
        for packet in batch.packets {
            self.enqueue_inner(
                packet,
                cancel.clone(),
                None,
                Some(batch.generation.clone()),
                is_hover,
            )
            .await?;
        }
        Ok(())
    }

    pub fn end_hover(&self) {
        self.shared
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_hover_channel = None;
    }

    /// `cancel` applies to a complete packet or a complete bundled channel message.
    /// Never attach it to individual fragments: a partially sent message must drain.
    async fn enqueue_inner(
        &self,
        packet: Vec<u8>,
        cancel: Option<CancellationToken>,
        receipt: Option<oneshot::Sender<Result<()>>>,
        input_generation: Option<rustrdp::InputGeneration>,
        is_hover: bool,
    ) -> Result<()> {
        if packet.is_empty() || packet.len() > MAX_PDU {
            return Err(RdpError::Limit("outgoing transport packet"));
        }
        let channel = outgoing_channel(&packet);
        timeout(self.duration, async {
            loop {
                if input_generation
                    .as_ref()
                    .is_some_and(|generation| !generation.is_valid())
                {
                    return Ok(());
                }
                let available = {
                    let mut queue = self
                        .shared
                        .queue
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    if let Some(reason) = &queue.stopped {
                        return Err(reason.error());
                    }
                    let (byte_limit, packet_limit) = queue.limits(input_generation.is_some());
                    if packet.len() > byte_limit || packet_limit == 0 {
                        return Err(RdpError::Limit("transport writer capacity"));
                    }
                    if is_hover && queue.replace_hover(channel, &packet, input_generation.as_ref())
                    {
                        return Ok(());
                    }
                    if let Some(bytes) = queue
                        .bytes
                        .checked_add(packet.len())
                        .filter(|bytes| *bytes <= byte_limit)
                        && queue.packets < packet_limit
                    {
                        if input_generation.is_some() || queue.last_hover_channel == Some(channel) {
                            queue.last_hover_channel = is_hover.then_some(channel);
                        }
                        let queued = Queued {
                            packet,
                            cancel,
                            receipt,
                            queued_at: std::time::Instant::now(),
                            input_generation,
                        };
                        if let Some(entry) = queue.channel_mut(channel) {
                            entry.packets.push_back(queued);
                        } else {
                            queue.channels.push_back(ChannelQueue {
                                id: channel,
                                packets: VecDeque::from([queued]),
                            });
                        }
                        queue.bytes = bytes;
                        queue.packets += 1;
                        drop(queue);
                        self.shared.ready.notify_one();
                        return Ok(());
                    }
                    // Create the future under the queue lock. notify_waiters
                    // reaches it even if capacity returns before its first poll.
                    self.shared.available.notified()
                };
                available.await;
            }
        })
        .await
        .map_err(|_| RdpError::network(self.stage, ConnectionFailure::TimedOut))?
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.task.abort();
        self.shared.stop(WriterStop::Failed(RdpError::Disconnected));
    }
}

impl Queue {
    fn limits(&self, input: bool) -> (usize, usize) {
        if input {
            (self.bulk_bytes + INPUT_RESERVE, self.bulk_packets + 1)
        } else {
            (self.bulk_bytes, self.bulk_packets)
        }
    }

    fn channel_mut(&mut self, id: u16) -> Option<&mut ChannelQueue> {
        self.channels.iter_mut().find(|channel| channel.id == id)
    }

    fn replace_hover(
        &mut self,
        channel: u16,
        packet: &[u8],
        generation: Option<&rustrdp::InputGeneration>,
    ) -> bool {
        if self.last_hover_channel == Some(channel)
            && let Some(previous) = self
                .channel_mut(channel)
                .and_then(|entry| entry.packets.back_mut())
            && previous.packet.len() == packet.len()
            && previous.input_generation.as_ref() == generation
        {
            // Absolute moves have a fixed wire length within one activation.
            // The writer owns an in-flight packet and cannot see this replacement.
            previous.packet.copy_from_slice(packet);
            previous.queued_at = std::time::Instant::now();
            return true;
        }
        false
    }

    fn pop(&mut self) -> Option<Queued> {
        self.channels.front_mut()?.packets.pop_front()
    }

    fn finished(&mut self, bytes: usize, latency: Option<std::time::Duration>) {
        // Drop can abort the task while its write completes on another thread.
        if self.stopped.is_none() {
            if let Some(channel) = self.channels.pop_front()
                && !channel.packets.is_empty()
            {
                self.channels.push_back(channel);
            }
            self.bytes -= bytes;
            self.packets -= 1;
            if let Some(elapsed) = latency {
                self.latency.record(elapsed);
            }
        }
    }
}

impl Shared {
    fn stop(&self, reason: WriterStop) {
        let error = reason.error();
        let pending = {
            let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            if queue.stopped.is_some() {
                return;
            }
            queue.stopped = Some(reason);
            queue.bytes = 0;
            queue.packets = 0;
            std::mem::take(&mut queue.channels)
        };
        self.available.notify_waiters();
        for queued in pending.into_iter().flat_map(|channel| channel.packets) {
            if let Some(receipt) = queued.receipt {
                let _ = receipt.send(Err(error.clone()));
            }
        }
    }
}

fn outgoing_channel(packet: &[u8]) -> u16 {
    // These are trusted packets encoded by rustrdp, never inbound network data.
    // TPKT (4) + X.224 Data (3) + MCS SendDataRequest tag (1) + initiator (2)
    // precede the big-endian channel ID at bytes 10..12. Fast-path input and
    // non-MCS control packets share group zero, retaining their own FIFO order.
    if packet.len() >= 12 && packet[..2] == [3, 0] && packet[4..8] == [2, 0xf0, 0x80, 0x64] {
        u16::from_be_bytes([packet[10], packet[11]])
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel_packet(channel: u16, sequence: u8) -> Vec<u8> {
        let [high, low] = channel.to_be_bytes();
        vec![
            3, 0, 0, 15, 2, 0xf0, 0x80, 0x64, 0, 0, high, low, 0x70, 1, sequence,
        ]
    }

    #[tokio::test]
    async fn activation_writes_one_ordered_batch_before_waiting_for_the_server() {
        use std::{
            io,
            pin::Pin,
            task::{Context, Poll},
        };

        #[derive(Default)]
        struct Transport {
            bytes: Vec<u8>,
            writes: usize,
            flushes: usize,
        }
        impl AsyncWrite for Transport {
            fn poll_write(
                mut self: Pin<&mut Self>,
                _: &mut Context<'_>,
                data: &[u8],
            ) -> Poll<io::Result<usize>> {
                self.bytes.extend_from_slice(data);
                self.writes += 1;
                Poll::Ready(Ok(data.len()))
            }
            fn poll_flush(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
                self.flushes += 1;
                Poll::Ready(Ok(()))
            }
            fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }
        }

        let mut connector =
            rustrdp::Connector::new(Default::default(), rustrdp::SecurityProtocol::Hybrid).unwrap();
        connector.start().unwrap();
        let mut server =
            Framed::new(&include_bytes!("../../crates/rustrdp/examples/fixtures/server.rdp")[..]);
        let mut framed = Framed::new(Transport::default());
        loop {
            let output = connector
                .advance(&server.read_pdu().await.unwrap())
                .unwrap();
            let count = output.packets.len();
            let expected = output.packets.concat();
            let transport = framed.get_ref();
            let (offset, writes, flushes) =
                (transport.bytes.len(), transport.writes, transport.flushes);
            framed.write_packets(output.packets).await.unwrap();
            let transport = framed.get_ref();
            assert_eq!(&transport.bytes[offset..], expected);
            // Confirm Active, Synchronize, both Control PDUs and Font List.
            if count == 5 {
                assert_eq!(
                    (transport.writes - writes, transport.flushes - flushes),
                    (1, 1)
                );
                break;
            }
            if count == 0 {
                assert_eq!(transport.flushes, flushes);
            }
        }
    }

    #[tokio::test]
    async fn ordered_batches_preserve_the_limit_on_individual_packets() {
        let mut framed = Framed::new(Vec::new());
        framed
            .write_packets(vec![vec![7; MAX_PDU], vec![9]])
            .await
            .unwrap();
        assert_eq!(framed.get_ref().len(), MAX_PDU + 1);
        assert_eq!(framed.get_ref()[MAX_PDU - 1..], [7, 9]);
        assert!(matches!(
            framed.write_packets(vec![vec![0; MAX_PDU + 1]]).await,
            Err(RdpError::Limit("outgoing transport packet"))
        ));
    }

    #[tokio::test]
    async fn local_close_finishes_the_current_packet_then_disconnects_without_queued_data() {
        let (client, mut server) = tokio::io::duplex(1);
        let (input, output) = Framed::new(client).split();
        let writer = Writer::new(output, Duration::from_secs(5));
        let packet = channel_packet(1004, 1);
        writer.enqueue(packet.clone(), None, None).await.unwrap();
        assert_eq!(server.read_u8().await.unwrap(), packet[0]);
        let (tx, rx) = oneshot::channel();
        writer
            .enqueue(channel_packet(1004, 2), None, Some(tx))
            .await
            .unwrap();
        let mut received = vec![packet[0]];
        let ((), read) = tokio::join!(writer.disconnect(input), async {
            server.read_to_end(&mut received).await?;
            server.shutdown().await
        },);
        read.unwrap();
        let disconnect = [3, 0, 0, 9, 2, 0xf0, 0x80, 0x21, 0x80];
        assert_eq!(received, [packet.as_slice(), &disconnect].concat());
        assert!(matches!(rx.await, Ok(Err(RdpError::Disconnected))));
    }

    #[tokio::test]
    async fn user_disconnect_does_not_wait_for_a_stalled_peer() {
        let (client, mut server) = tokio::io::duplex(1);
        let (input, output) = Framed::new(client).split();
        let writer = Writer::new(output, Duration::from_secs(5));
        writer
            .enqueue(channel_packet(1004, 1), None, None)
            .await
            .unwrap();
        assert_eq!(server.read_u8().await.unwrap(), 3);
        timeout(Duration::from_secs(1), writer.disconnect(input))
            .await
            .unwrap();
        let mut remaining = Vec::new();
        server.read_to_end(&mut remaining).await.unwrap();
        assert_eq!(remaining, [0]);
    }

    #[tokio::test]
    async fn writer_round_robins_channels_without_reordering_their_fragments() {
        let (client, mut server) = tokio::io::duplex(32);
        let writer = Writer::new(Framed::new(client), Duration::from_secs(1));
        for packet in [
            channel_packet(1004, 1),
            channel_packet(1004, 2),
            channel_packet(1004, 3),
            channel_packet(1005, 1),
            channel_packet(1005, 2),
        ] {
            writer.enqueue(packet, None, None).await.unwrap();
        }
        let mut received = Vec::new();
        timeout(Duration::from_secs(1), async {
            for _ in 0..5 {
                let mut packet = [0; 15];
                server.read_exact(&mut packet).await.unwrap();
                received.push((outgoing_channel(&packet), packet[14]));
            }
        })
        .await
        .unwrap();
        assert_eq!(
            received,
            [(1004, 1), (1005, 1), (1004, 2), (1005, 2), (1004, 3)]
        );
    }

    #[tokio::test]
    async fn input_arriving_during_a_channel_write_gets_the_next_turn() {
        let (client, mut peer) = tokio::io::duplex(1);
        let writer = Writer::new(Framed::new(client), Duration::from_secs(2));
        let chunks = [1, 2, 3].map(|sequence| channel_packet(1004, sequence));
        for packet in &chunks {
            writer.enqueue(packet.clone(), None, None).await.unwrap();
        }
        // The first channel PDU is now on the wire and blocked partway through.
        assert_eq!(peer.read_u8().await.unwrap(), chunks[0][0]);
        let session = super::super::input_worker::test_session();
        session.resume_input();
        let input = session.input_controller();
        let mut expected = chunks[0][1..].to_vec();
        for (pressed, chunk) in [true, false].into_iter().zip(&chunks[1..]) {
            let batch = input
                .encode(rustrdp::Input::MouseButton {
                    button: rustrdp::MouseButton::Left,
                    pressed,
                    x: 7,
                    y: 8,
                })
                .unwrap()
                .unwrap();
            assert_eq!(batch.packets.len(), 1);
            expected.extend_from_slice(&batch.packets[0]);
            expected.extend_from_slice(chunk);
            writer
                .sender()
                .enqueue_input(batch, false, None)
                .await
                .unwrap();
        }
        let mut received = vec![0; expected.len()];
        timeout(Duration::from_secs(2), peer.read_exact(&mut received))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received, expected);
    }

    #[tokio::test]
    async fn saturated_bulk_channel_still_admits_input_before_its_next_fragment() {
        use futures_util::FutureExt;

        let session = super::super::input_worker::test_session();
        session.resume_input();
        let input = session.input_controller();
        for (bytes, packets) in [(30, 8), (8192, 2)] {
            let (client, mut peer) = tokio::io::duplex(1);
            let writer =
                Writer::with_limits(Framed::new(client), Duration::from_secs(2), bytes, packets);
            let first = channel_packet(1004, 1);
            let second = channel_packet(1004, 2);
            writer.enqueue(first.clone(), None, None).await.unwrap();
            assert_eq!(peer.read_u8().await.unwrap(), first[0]);
            writer.enqueue(second.clone(), None, None).await.unwrap();
            assert!(
                writer
                    .enqueue(channel_packet(1004, 3), None, None)
                    .now_or_never()
                    .is_none()
            );

            let sender = writer.sender();
            let mut latest = Vec::new();
            for x in [8, 12] {
                let (batch, hover) = input
                    .encode_with_hover(rustrdp::Input::Pointer { x, y: 10 })
                    .unwrap()
                    .unwrap();
                latest.clone_from(&batch.packets[0]);
                sender
                    .enqueue_input(batch, hover, None)
                    .now_or_never()
                    .expect("bulk fragments blocked input admission")
                    .unwrap();
            }
            if packets == 2 {
                sender.end_hover();
                let batch = input
                    .encode(rustrdp::Input::Pointer { x: 16, y: 10 })
                    .unwrap()
                    .unwrap();
                assert!(
                    sender
                        .enqueue_input(batch, true, None)
                        .now_or_never()
                        .is_none()
                );
            }
            let expected = [&first[1..], &latest, &second].concat();
            let mut actual = vec![0; expected.len()];
            timeout(Duration::from_secs(2), peer.read_exact(&mut actual))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(actual, expected);
        }
    }

    #[tokio::test]
    async fn blocked_writer_coalesces_hover_across_other_channels_but_preserves_clicks() {
        let (client, mut peer) = tokio::io::duplex(1);
        let writer = Writer::new(Framed::new(client), Duration::from_secs(2));
        let sender = writer.sender();
        let session = super::super::input_worker::test_session();
        session.resume_input();
        let input = session.input_controller();
        let first = channel_packet(1004, 1);
        writer.enqueue(first.clone(), None, None).await.unwrap();
        assert_eq!(peer.read_u8().await.unwrap(), first[0]);
        let mut expected = first[1..].to_vec();
        for x in [10, 20] {
            let (batch, hover) = input
                .encode_with_hover(rustrdp::Input::Pointer { x, y: 5 })
                .unwrap()
                .unwrap();
            if x == 20 {
                expected.extend_from_slice(&batch.packets[0]);
                expected.extend_from_slice(&channel_packet(1004, 2));
            }
            sender.enqueue_input(batch, hover, None).await.unwrap();
            if x == 10 {
                writer
                    .enqueue(channel_packet(1004, 2), None, None)
                    .await
                    .unwrap();
            }
        }
        for event in [
            rustrdp::Input::MouseButton {
                button: rustrdp::MouseButton::Left,
                pressed: true,
                x: 20,
                y: 5,
            },
            rustrdp::Input::Pointer { x: 25, y: 5 },
            rustrdp::Input::MouseButton {
                button: rustrdp::MouseButton::Left,
                pressed: false,
                x: 25,
                y: 5,
            },
            rustrdp::Input::Pointer { x: 30, y: 5 },
        ] {
            let (batch, hover) = input.encode_with_hover(event).unwrap().unwrap();
            expected.extend_from_slice(&batch.packets[0]);
            sender.enqueue_input(batch, hover, None).await.unwrap();
        }
        let mut received = vec![0; expected.len()];
        timeout(Duration::from_secs(2), peer.read_exact(&mut received))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received, expected);
    }

    #[tokio::test]
    async fn admitting_and_replacing_hover_skip_the_capacity_waiter() {
        use futures_util::FutureExt;

        let session = super::super::input_worker::test_session();
        session.resume_input();
        let input = session.input_controller();
        let (client, mut peer) = tokio::io::duplex(64);
        let writer = Writer::with_limits(Framed::new(client), Duration::from_secs(1), 64, 1);
        let sender = writer.sender();
        let mut expected = Vec::new();
        for x in [5, 9] {
            let (batch, hover) = input
                .encode_with_hover(rustrdp::Input::Pointer { x, y: 10 })
                .unwrap()
                .unwrap();
            expected.clone_from(&batch.packets[0]);
            // A registered waiter would consume this permit even if enqueue
            // succeeds immediately. The writer normally broadcasts capacity.
            writer.shared.available.notify_one();
            sender.enqueue_input(batch, hover, None).await.unwrap();
            assert!(writer.shared.available.notified().now_or_never().is_some());
        }
        let mut received = vec![0; expected.len()];
        timeout(Duration::from_secs(1), peer.read_exact(&mut received))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received, expected);
    }

    #[tokio::test]
    async fn queued_paste_is_cancellable_and_receipts_follow_transport_flush() {
        let (client, mut server) = tokio::io::duplex(8);
        let writer = Writer::with_limits(
            Framed::new(tokio::io::BufWriter::with_capacity(128, client)),
            Duration::from_secs(1),
            15,
            1,
        );
        let cancel = CancellationToken::new();
        let (cancel_tx, cancel_rx) = oneshot::channel();
        writer
            .enqueue(
                channel_packet(1003, 1),
                Some(cancel.clone()),
                Some(cancel_tx),
            )
            .await
            .unwrap();
        cancel.cancel();
        let session = super::super::input_worker::test_session();
        session.resume_input();
        let batch = session
            .input_controller()
            .encode(rustrdp::Input::PasteWithShift)
            .unwrap()
            .unwrap();
        writer
            .sender()
            .enqueue_input(batch, false, Some(cancel))
            .await
            .unwrap();
        let (sent_tx, mut sent_rx) = oneshot::channel();
        writer
            .enqueue(channel_packet(1003, 2), None, Some(sent_tx))
            .await
            .unwrap();
        assert_eq!(
            timeout(Duration::from_secs(1), cancel_rx)
                .await
                .unwrap()
                .unwrap(),
            Err(RdpError::ClipboardUnavailable)
        );
        assert!(matches!(
            sent_rx.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        let mut packet = [0; 15];
        timeout(Duration::from_secs(1), server.read_exact(&mut packet))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(packet, channel_packet(1003, 2).as_slice());
        assert_eq!(
            timeout(Duration::from_secs(1), sent_rx)
                .await
                .unwrap()
                .unwrap(),
            Ok(())
        );
    }

    #[tokio::test]
    async fn obsolete_input_is_discarded_before_the_writer_starts_it() {
        let session = super::super::input_worker::test_session();
        session.resume_input();
        let input = session.input_controller();
        let (batch, is_hover) = input
            .encode_with_hover(rustrdp::Input::Pointer { x: 10, y: 20 })
            .unwrap()
            .unwrap();
        let (client, mut peer) = tokio::io::duplex(1);
        let writer = Writer::new(Framed::new(client), Duration::from_secs(1));
        let first = channel_packet(1004, 1);
        writer.enqueue(first.clone(), None, None).await.unwrap();
        // The first packet is in flight and cannot be cancelled halfway through.
        tokio::task::yield_now().await;
        let generation = batch.generation.clone();
        writer
            .sender()
            .enqueue_input(batch, is_hover, None)
            .await
            .unwrap();
        drop(session);
        assert!(!generation.is_valid());
        let next = super::super::input_worker::test_session();
        next.resume_input();
        let (current, is_hover) = next
            .input_controller()
            .encode_with_hover(rustrdp::Input::Pointer { x: 30, y: 40 })
            .unwrap()
            .unwrap();
        let mut expected = first;
        expected.extend_from_slice(&current.packets[0]);
        writer
            .sender()
            .enqueue_input(current, is_hover, None)
            .await
            .unwrap();
        let mut received = vec![0; expected.len()];
        timeout(Duration::from_secs(1), peer.read_exact(&mut received))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received, expected);
    }

    #[tokio::test]
    async fn writer_waits_for_in_flight_byte_and_packet_capacity() {
        for (byte_limit, packet_limit) in [(15, 8), (1024, 1)] {
            let (client, mut server) = tokio::io::duplex(1);
            let writer = Writer::with_limits(
                Framed::new(client),
                Duration::from_secs(1),
                byte_limit,
                packet_limit,
            );
            writer
                .enqueue(channel_packet(1004, 1), None, None)
                .await
                .unwrap();
            tokio::task::yield_now().await;
            let pending = writer.enqueue(channel_packet(1004, 2), None, None);
            tokio::pin!(pending);
            tokio::select! {
                biased;
                result = &mut pending => panic!("in-flight packet released capacity early: {result:?}"),
                _ = tokio::task::yield_now() => {},
            }
            timeout(Duration::from_secs(1), async {
                let mut received = [0; 15];
                server.read_exact(&mut received).await.unwrap();
                assert_eq!(received, channel_packet(1004, 1).as_slice());
                pending.await.unwrap();
                server.read_exact(&mut received).await.unwrap();
                assert_eq!(received, channel_packet(1004, 2).as_slice());
            })
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    async fn stalled_writer_times_out_instead_of_reporting_queue_overflow() {
        let (client, _server) = tokio::io::duplex(1);
        let writer = Writer::with_limits(Framed::new(client), Duration::from_millis(20), 15, 1);
        writer
            .enqueue(channel_packet(1004, 1), None, None)
            .await
            .unwrap();
        assert_eq!(
            timeout(
                Duration::from_secs(1),
                writer.enqueue(channel_packet(1004, 2), None, None),
            )
            .await
            .unwrap(),
            Err(RdpError::network(
                ConnectionStage::Session,
                ConnectionFailure::TimedOut
            ))
        );
    }

    #[tokio::test]
    async fn packets_that_cannot_fit_are_rejected_without_waiting() {
        let (client, _server) = tokio::io::duplex(1);
        let writer = Writer::with_limits(Framed::new(client), Duration::from_secs(1), 14, 1);
        tokio::select! {
            biased;
            result = writer.enqueue(channel_packet(1004, 1), None, None) => {
                assert_eq!(result, Err(RdpError::Limit("transport writer capacity")));
            }
            _ = tokio::task::yield_now() => panic!("an oversized packet waited for capacity"),
        }
    }

    #[tokio::test]
    async fn writer_failure_wakes_capacity_waiters() {
        let (client, server) = tokio::io::duplex(1);
        let writer = Writer::with_limits(Framed::new(client), Duration::from_secs(1), 15, 1);
        let (receipt, received) = oneshot::channel();
        writer
            .enqueue(channel_packet(1004, 1), None, Some(receipt))
            .await
            .unwrap();
        let pending = writer.enqueue(channel_packet(1004, 2), None, None);
        tokio::pin!(pending);
        tokio::select! {
            biased;
            result = &mut pending => panic!("full queue accepted a packet: {result:?}"),
            _ = tokio::task::yield_now() => {},
        }
        drop(server);
        assert_eq!(
            timeout(Duration::from_secs(1), pending).await.unwrap(),
            Err(RdpError::network(
                ConnectionStage::Session,
                ConnectionFailure::Closed
            ))
        );
        assert_eq!(
            received.await.unwrap(),
            Err(RdpError::network(
                ConnectionStage::Session,
                ConnectionFailure::Closed
            ))
        );
    }

    #[tokio::test]
    async fn writer_failure_rejects_receipts_and_future_enqueue_attempts() {
        let (client, server) = tokio::io::duplex(32);
        drop(server);
        let mut writer = Writer::new(Framed::new(client), Duration::from_secs(1));
        let (first_tx, first_rx) = oneshot::channel();
        let (second_tx, second_rx) = oneshot::channel();
        writer
            .enqueue(channel_packet(1004, 1), None, Some(first_tx))
            .await
            .unwrap();
        writer
            .enqueue(channel_packet(1005, 1), None, Some(second_tx))
            .await
            .unwrap();
        assert_eq!(
            timeout(Duration::from_secs(1), writer.errors.recv())
                .await
                .unwrap(),
            Some(RdpError::network(
                ConnectionStage::Session,
                ConnectionFailure::Closed
            ))
        );
        assert_eq!(
            first_rx.await.unwrap(),
            Err(RdpError::network(
                ConnectionStage::Session,
                ConnectionFailure::Closed
            ))
        );
        assert_eq!(
            second_rx.await.unwrap(),
            Err(RdpError::network(
                ConnectionStage::Session,
                ConnectionFailure::Closed
            ))
        );
        assert_eq!(
            writer.enqueue(channel_packet(1003, 1), None, None).await,
            Err(RdpError::network(
                ConnectionStage::Session,
                ConnectionFailure::Closed
            ))
        );
    }

    #[tokio::test]
    async fn splitting_transport_preserves_already_buffered_incoming_frames() {
        let (client, mut server) = tokio::io::duplex(64);
        server
            .write_all(&[3, 0, 0, 9, 2, 0xf0, 0x80, 0x21, 0x80, 0, 5, 6, 0, 0])
            .await
            .unwrap();
        let mut framed = Framed::new(client);
        assert_eq!(
            framed.read_pdu().await.unwrap().as_ref(),
            &[3, 0, 0, 9, 2, 0xf0, 0x80, 0x21, 0x80]
        );
        assert_eq!(framed.buffered.as_ref(), &[0, 5, 6, 0, 0]);
        let (mut read, mut write) = framed.split();
        assert_eq!(read.read_pdu().await.unwrap().as_ref(), &[0, 5, 6, 0, 0]);
        write.write(&[0, 5, 6, 0, 0]).await.unwrap();
        let mut sent = [0; 5];
        server.read_exact(&mut sent).await.unwrap();
        assert_eq!(sent, [0, 5, 6, 0, 0]);
    }

    #[tokio::test]
    async fn split_transport_retains_authentication_and_session_failure_phases() {
        for stage in [
            ConnectionStage::Authentication,
            ConnectionStage::SessionSetup,
            ConnectionStage::Session,
        ] {
            let (client, server) = tokio::io::duplex(64);
            let mut framed = Framed::new(client);
            framed.set_stage(stage);
            let (mut read, mut write) = framed.split();
            drop(server);
            let expected = RdpError::network(stage, ConnectionFailure::Closed);
            assert_eq!(read.read_pdu().await, Err(expected.clone()));
            assert_eq!(write.write(&[0]).await, Err(expected));
        }
    }

    #[tokio::test]
    async fn writes_flush_buffered_transports_before_waiting_for_a_reply() {
        let (client, mut server) = tokio::io::duplex(64);
        let mut framed = Framed::new(tokio::io::BufWriter::with_capacity(64, client));
        let packet = [0, 5, 6, 0, 0];
        framed.write(&packet).await.unwrap();
        let mut received = [0; 5];
        tokio::time::timeout(
            std::time::Duration::from_millis(50),
            server.read_exact(&mut received),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(received, packet);
    }

    #[tokio::test]
    async fn frames_survive_partial_read_cancellation_and_coalesced_packets() {
        let (client, mut server) = tokio::io::duplex(128);
        let mut framed = Framed::new(client);
        server.write_all(&[3, 0, 0]).await.unwrap();
        tokio::select! {
            biased;
            result = framed.read_pdu() => panic!("incomplete frame returned {result:?}"),
            _ = tokio::task::yield_now() => {},
        }
        assert_eq!(framed.buffered.as_ref(), &[3, 0, 0]);
        server
            .write_all(&[9, 2, 0xf0, 0x80, 0x21, 0x80, 0, 5, 6, 0, 0])
            .await
            .unwrap();
        assert_eq!(
            framed.read_pdu().await.unwrap().as_ref(),
            &[3, 0, 0, 9, 2, 0xf0, 0x80, 0x21, 0x80]
        );
        assert_eq!(framed.read_pdu().await.unwrap().as_ref(), &[0, 5, 6, 0, 0]);
    }

    #[tokio::test]
    async fn credssp_and_early_auth_do_not_consume_the_next_stage() {
        let (client, mut server) = tokio::io::duplex(128);
        let mut framed = Framed::new(client);
        server
            .write_all(&[0x30, 2, 5, 0, 0, 0, 0, 0, 0, 5, 6, 0, 0])
            .await
            .unwrap();
        assert_eq!(framed.read_credssp().await.unwrap(), [0x30, 2, 5, 0]);
        assert_eq!(framed.read_early_auth().await.unwrap(), [0; 4]);
        assert_eq!(framed.read_pdu().await.unwrap().as_ref(), &[0, 5, 6, 0, 0]);
    }

    #[tokio::test]
    async fn rdstls_authentication_preserves_the_following_rdp_frame() {
        let bytes = [
            1, 0, 1, 0, 1, 0, 3, 0, 1, 0, 4, 0, 1, 0, 0, 0, 0, 0, 0, 5, 6, 0, 0,
        ];
        let mut framed = Framed::new(bytes.as_slice());
        framed.read_rdstls_capabilities().await.unwrap();
        framed.read_rdstls_result().await.unwrap();
        assert_eq!(framed.read_pdu().await.unwrap().as_ref(), &[0, 5, 6, 0, 0]);
        let denied = [1, 0, 4, 0, 1, 0, 5, 0, 0, 0];
        assert_eq!(
            Framed::new(denied.as_slice()).read_rdstls_result().await,
            Err(RdpError::Authentication)
        );
        let unsupported = [1, 0, 1, 0, 1, 0, 2, 0];
        assert!(
            Framed::new(unsupported.as_slice())
                .read_rdstls_capabilities()
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn coalesced_frames_share_storage_without_copying_the_remainder() {
        let packets = [0, 5, 6, 0, 0, 0, 5, 7, 0, 0];
        let mut framed = Framed::new(packets.as_slice());
        let first = framed.read_pdu().await.unwrap();
        let remainder = framed.buffered.as_ptr();
        assert_eq!(first.as_ptr().wrapping_add(first.len()), remainder);
        let second = framed.read_pdu().await.unwrap();
        assert_eq!(second.as_ptr(), remainder);
        assert_eq!(first.as_ref(), &packets[..5]);
        assert_eq!(second.as_ref(), &packets[5..]);
        assert!(framed.into_stream().unwrap().is_empty());
    }

    #[tokio::test]
    async fn successive_reads_reuse_spare_storage_while_earlier_updates_are_in_use() {
        let (client, mut server) = tokio::io::duplex(64);
        let mut framed = Framed::new(client);
        server.write_all(&[0, 5, 6, 0, 0]).await.unwrap();
        let first = framed.read_pdu().await.unwrap();
        server.write_all(&[0, 5, 7, 0, 0]).await.unwrap();
        let second = framed.read_pdu().await.unwrap();
        assert_eq!(first.as_ref(), &[0, 5, 6, 0, 0]);
        assert_eq!(second.as_ref(), &[0, 5, 7, 0, 0]);
        assert_eq!(second.as_ptr(), first.as_ptr().wrapping_add(first.len()));
    }

    #[tokio::test]
    async fn retained_frames_survive_receive_buffer_growth() {
        let length = READ_CHUNK + 16;
        let mut packets = vec![0, 5, 6, 0, 0];
        packets.extend_from_slice(&[3, 0]);
        packets.extend_from_slice(&(length as u16).to_be_bytes());
        packets.resize(5 + length, 42);
        packets.extend_from_slice(&[0, 5, 7, 0, 0]);
        let mut framed = Framed::new(packets.as_slice());
        let first = framed.read_pdu().await.unwrap();
        let large = framed.read_pdu().await.unwrap();
        let last = framed.read_pdu().await.unwrap();
        assert_eq!(first.as_ref(), &packets[..5]);
        assert_eq!(large.as_ref(), &packets[5..5 + length]);
        assert_eq!(last.as_ref(), &packets[5 + length..]);
    }

    #[tokio::test]
    async fn oversized_authentication_frame_is_rejected_before_reading_its_body() {
        let oversized = [0x30, 0x83, 0x01, 0x00, 0x01];
        let mut framed = Framed::new(oversized.as_slice());
        assert_eq!(
            framed.read_credssp().await,
            Err(RdpError::Limit("CredSSP message"))
        );
        assert_eq!(framed.buffered.len(), oversized.len());
    }

    #[tokio::test]
    async fn tls_upgrade_rejects_unconsumed_plaintext() {
        let packets = [0, 5, 6, 0, 0, 0, 5, 7, 0, 0];
        let mut framed = Framed::new(packets.as_slice());
        framed.read_pdu().await.unwrap();
        assert_eq!(
            framed.into_stream(),
            Err(RdpError::Protocol("unconsumed transport input"))
        );
    }
}
