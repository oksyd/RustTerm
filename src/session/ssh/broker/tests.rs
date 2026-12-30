use super::*;
use crate::config::{ForwardKind, PortForward};
use crate::session::ssh::wire::Traffic;
use crate::session::{ResourceClient, ResourceError};
use russh::{
    Channel, ChannelId, ChannelMsg,
    keys::{Algorithm, PrivateKey, PublicKeyOrCertificate},
    server,
};
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf};
use tokio::{sync::Notify, task::JoinHandle};

type HeldChannel = (Channel<server::Msg>, server::ChannelOpenHandle);

#[derive(Default)]
struct Peer {
    sessions: AtomicUsize,
    downlink: AtomicUsize,
    reads: AtomicUsize,
    fault: OnceLock<WireFault>,
    upload_blocked: Notify,
    ready_for_upload: Notify,
    tunnel_burst: Mutex<Option<Vec<u8>>>,
    tunnel_input: Notify,
    held: Mutex<Vec<HeldChannel>>,
    closed: Mutex<HashSet<ChannelId>>,
    changed: Notify,
    resume: Notify,
    hold_sftp: AtomicBool,
    remote_enabled: AtomicBool,
    remote_requested: Notify,
    remote_release: Notify,
    remote_cancelled: Notify,
    exec_channels: Mutex<HashSet<ChannelId>>,
    exec_commands: Mutex<Vec<Vec<u8>>>,
    exec_started: Notify,
    resource_script: Mutex<Vec<u8>>,
    resource_output: Mutex<Vec<u8>>,
    resource_exit: AtomicUsize,
    stall_exec: AtomicBool,
}

struct Server(Arc<Peer>);
impl server::Handler for Server {
    type Error = russh::Error;

    async fn auth_password(&mut self, _: &str, _: &str) -> Result<server::Auth, Self::Error> {
        Ok(server::Auth::Accept)
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<server::Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        let index = self.0.sessions.fetch_add(1, Ordering::SeqCst);
        if index > 0 && self.0.hold_sftp.load(Ordering::SeqCst) {
            self.0.held.lock().unwrap().push((channel, reply));
            self.0.changed.notify_one();
        } else {
            reply.accept().await;
        }
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<server::Msg>,
        host: &str,
        _: u32,
        _: &str,
        _: u32,
        reply: server::ChannelOpenHandle,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if host == "paused.example" {
            self.0.resume.notified().await;
            reply.accept().await;
        } else if host == "held.example" {
            self.0.held.lock().unwrap().push((channel, reply));
            self.0.changed.notify_one();
        } else {
            reply.accept().await;
        }
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if self.0.exec_channels.lock().unwrap().contains(&channel) {
            self.0
                .resource_script
                .lock()
                .unwrap()
                .extend_from_slice(data);
            return Ok(());
        }
        if data == b"duplex" {
            self.0.ready_for_upload.notify_one();
            self.0.upload_blocked.notified().await;
            session.data(channel, vec![0x55; 256 * 1024])?;
        } else if let Some(burst) = self.0.tunnel_burst.lock().unwrap().take() {
            assert_eq!(data, b"frame");
            for fragment in burst.chunks(1024) {
                session.data(channel, fragment.to_vec())?;
            }
        } else if data == b"input" {
            self.0.tunnel_input.notify_one();
        } else {
            session.data(channel, data.to_vec())?;
        }
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        command: &[u8],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        self.0.exec_channels.lock().unwrap().insert(channel);
        self.0.exec_commands.lock().unwrap().push(command.to_vec());
        session.channel_success(channel)?;
        self.0.exec_started.notify_one();
        Ok(())
    }

    async fn channel_eof(
        &mut self,
        channel: ChannelId,
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if self.0.exec_channels.lock().unwrap().contains(&channel)
            && !self.0.stall_exec.load(Ordering::SeqCst)
        {
            for chunk in self.0.resource_output.lock().unwrap().chunks(8192) {
                session.data(channel, chunk.to_vec())?;
            }
            session
                .exit_status_request(channel, self.0.resource_exit.load(Ordering::SeqCst) as u32)?;
            session.eof(channel)?;
        }
        Ok(())
    }

    async fn channel_close(
        &mut self,
        channel: ChannelId,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        self.0.closed.lock().unwrap().insert(channel);
        self.0.changed.notify_one();
        Ok(())
    }

    async fn tcpip_forward(
        &mut self,
        _: &str,
        _: &mut u32,
        _: &mut server::Session,
    ) -> Result<bool, Self::Error> {
        self.0.remote_requested.notify_one();
        self.0.remote_release.notified().await;
        self.0.remote_enabled.store(true, Ordering::SeqCst);
        Ok(true)
    }

    async fn cancel_tcpip_forward(
        &mut self,
        _: &str,
        _: u32,
        _: &mut server::Session,
    ) -> Result<bool, Self::Error> {
        self.0.remote_enabled.store(false, Ordering::SeqCst);
        self.0.remote_cancelled.notify_one();
        Ok(true)
    }
}

#[derive(Debug)]
enum WireFault {
    Stalled,
    Reset,
    PauseUntil(Mutex<Pin<Box<tokio::time::Sleep>>>),
    PauseFlush(Mutex<Pin<Box<tokio::time::Sleep>>>),
}

// Measure the encrypted stream. A blocked upstream write can be released only
// once the client has made enough room for the server's downstream burst.
struct Wire(DuplexStream, Arc<Peer>);
impl AsyncRead for Wire {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.0).poll_read(cx, buf);
        if buf.filled().len() > before {
            self.1.reads.fetch_add(1, Ordering::Relaxed);
        }
        self.1
            .downlink
            .fetch_add(buf.filled().len() - before, Ordering::SeqCst);
        result
    }
}
impl AsyncWrite for Wire {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let result = match self.1.fault.get() {
            Some(WireFault::Stalled) => Poll::Pending,
            Some(WireFault::Reset) => Poll::Ready(Err(io::ErrorKind::ConnectionReset.into())),
            Some(WireFault::PauseUntil(timer))
                if timer.lock().unwrap().as_mut().poll(cx).is_pending() =>
            {
                Poll::Pending
            }
            None | Some(WireFault::PauseUntil(_) | WireFault::PauseFlush(_)) => {
                Pin::new(&mut self.0).poll_write(cx, buf)
            }
        };
        if result.is_pending() {
            self.1.upload_blocked.notify_one();
        }
        result
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Some(WireFault::PauseFlush(timer)) = self.1.fault.get() {
            std::task::ready!(timer.lock().unwrap().as_mut().poll(cx));
        }
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if matches!(self.1.fault.get(), Some(WireFault::Reset)) {
            return Poll::Ready(Err(io::ErrorKind::NotConnected.into()));
        }
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}
struct Client(CancellationToken);
impl client::Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(&mut self, _: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        Ok(true)
    }

    async fn disconnected(
        &mut self,
        reason: client::DisconnectReason<Self::Error>,
    ) -> Result<(), Self::Error> {
        self.0.cancel();
        match reason {
            client::DisconnectReason::ReceivedDisconnect(_) => Ok(()),
            client::DisconnectReason::Error(error) => Err(error),
        }
    }
}

struct Fixture {
    peer: Arc<Peer>,
    shell: Channel<client::Msg>,
    sftp: mpsc::Sender<OpenRequest>,
    forwards: mpsc::Sender<ForwardRequest>,
    discovery: Option<crate::session::exec::ExecClient>,
    tunnel: crate::network::TunnelConnector,
    latency: tokio::sync::watch::Receiver<super::super::SshLatency>,
    resources: Option<ResourceClient>,
    stop: CancellationToken,
    broker: JoinHandle<Result<(), russh::Error>>,
    server: JoinHandle<()>,
}

impl Fixture {
    async fn new(tunnel_mode: bool) -> Self {
        Self::with_protection(tunnel_mode, Default::default()).await
    }

    async fn with_protection(
        tunnel_mode: bool,
        protection: crate::session::SessionProtection,
    ) -> Self {
        Self::with_config(
            tunnel_mode,
            protection,
            Traffic::Standard,
            Duration::from_millis(40),
        )
        .await
    }

    async fn desktop_tunnel() -> Self {
        Self::with_config(
            true,
            Default::default(),
            Traffic::Desktop,
            Duration::from_secs(2),
        )
        .await
    }

    async fn with_config(
        tunnel_mode: bool,
        protection: crate::session::SessionProtection,
        traffic: Traffic,
        open_timeout: Duration,
    ) -> Self {
        let peer = Arc::new(Peer::default());
        let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        let config = crate::session::ssh::test_server_config(key);
        let (local, remote) = tokio::io::duplex(64 * 1024);
        let local = Wire(local, peer.clone());
        let stop = CancellationToken::new();
        let local = traffic.transport(Box::new(local), stop.clone());
        let upload = local.upload();
        let client_config = traffic.client_config(0, 3);
        let server_peer = peer.clone();
        let server = tokio::spawn(async move {
            let connection = server::run_stream(config, remote, Server(server_peer))
                .await
                .unwrap();
            let _ = connection.await;
        });
        let mut handle =
            client::connect_stream(Arc::new(client_config), local, Client(stop.clone()))
                .await
                .unwrap();
        assert!(
            handle
                .authenticate_password("test", "test")
                .await
                .unwrap()
                .success()
        );
        let shell = handle.channel_open_session().await.unwrap();
        let (sftp, sftp_rx) = mpsc::channel(16);
        let (forwards, forwards_rx) = mpsc::channel(32);
        let (discovery, probes) =
            crate::session::exec::ExecClient::new(protection, stop.clone()).unzip();
        let (tunnel, tunnel_rx) =
            crate::network::TunnelConnector::channel(stop.clone(), Arc::default(), upload);
        let (latency_tx, latency) = tokio::sync::watch::channel(Default::default());
        let (resources, resources_rx) = ResourceClient::new(protection, stop.clone()).unzip();
        let cancelled = stop.clone();
        let broker = tokio::spawn(async move {
            if tunnel_mode {
                run_tunnel(
                    &handle,
                    tunnel_rx,
                    &cancelled,
                    open_timeout,
                    Some(latency_tx),
                )
                .await;
            } else {
                // A shared handle exercises each broker's request semantics;
                // transport isolation is tested with distinct connections.
                tokio::join!(
                    run_shell(&handle, sftp_rx, resources_rx, &cancelled),
                    run_forwarding(&handle, forwards_rx, probes, &cancelled, open_timeout),
                );
            }
            let _ = handle
                .disconnect(russh::Disconnect::ByApplication, "", "")
                .await;
            handle.await
        });
        Self {
            peer,
            shell,
            sftp,
            forwards,
            discovery,
            tunnel,
            latency,
            resources,
            stop,
            broker,
            server,
        }
    }

    async fn desktop(&self) -> crate::network::tunnel::DirectTcpStream {
        self.tunnel
            .open("desktop.example".into(), 3389)
            .await
            .unwrap()
    }

    async fn open_forward(&self, host: &str) -> Result<russh::ChannelStream<client::Msg>, String> {
        let (reply, receive) = oneshot::channel();
        self.forwards
            .send(ForwardRequest::Open(TcpRequest {
                host: host.into(),
                port: 22,
                reply,
            }))
            .await
            .unwrap();
        receive.await.unwrap().map_err(|(_, message)| message)
    }

    async fn remote_forward(&self) -> Result<(), String> {
        let (reply, receive) = oneshot::channel();
        self.forwards
            .send(ForwardRequest::Remote {
                rule: PortForward {
                    id: uuid::Uuid::new_v4(),
                    name: String::new(),
                    protocol: Default::default(),
                    kind: ForwardKind::Remote,
                    bind_host: "127.0.0.1".into(),
                    bind_port: 2222,
                    destination_host: "127.0.0.1".into(),
                    destination_port: 22,
                    enabled: true,
                },
                enabled: true,
                reply,
            })
            .await
            .unwrap();
        receive.await.unwrap()
    }

    async fn echo(&mut self) {
        self.shell.data(&b"shell remains usable"[..]).await.unwrap();
        loop {
            match self.shell.wait().await {
                Some(ChannelMsg::Data { data }) => {
                    assert_eq!(data.as_ref(), b"shell remains usable");
                    break;
                }
                Some(ChannelMsg::WindowAdjusted { .. }) => {}
                other => panic!("shell closed during a channel request: {other:?}"),
            }
        }
    }

    async fn release_held(&self) {
        let held = std::mem::take(&mut *self.peer.held.lock().unwrap());
        let ids: Vec<_> = held.iter().map(|(channel, _)| channel.id()).collect();
        for (_channel, reply) in held {
            reply.accept().await;
        }
        loop {
            let changed = self.peer.changed.notified();
            if ids
                .iter()
                .all(|id| self.peer.closed.lock().unwrap().contains(id))
            {
                break;
            }
            changed.await;
        }
    }

    async fn finish(self) {
        self.stop.cancel();
        let _ = self.broker.await.unwrap();
        self.server.await.unwrap();
    }
}

#[tokio::test]
async fn stalled_sftp_opens_are_bounded_and_do_not_block_forwarding_or_the_shell() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut fixture = Fixture::new(false).await;
        fixture.peer.hold_sftp.store(true, Ordering::SeqCst);
        let mut receivers = Vec::new();
        for _ in 0..MAX_SFTP_OPENS {
            let (reply, receive) = oneshot::channel();
            fixture
                .sftp
                .send(OpenRequest {
                    reply,
                    cancel: CancellationToken::new(),
                })
                .await
                .unwrap();
            receivers.push(receive);
        }
        loop {
            let changed = fixture.peer.changed.notified();
            if fixture.peer.held.lock().unwrap().len() == MAX_SFTP_OPENS {
                break;
            }
            changed.await;
        }
        let (reply, receive) = oneshot::channel();
        fixture
            .sftp
            .send(OpenRequest {
                reply,
                cancel: CancellationToken::new(),
            })
            .await
            .unwrap();
        assert!(matches!(receive.await.unwrap(), Err(SftpError::Busy)));
        let mut sample = Box::pin(fixture.resources.as_ref().unwrap().sample(false));
        loop {
            let changed = fixture.peer.changed.notified();
            if fixture.peer.held.lock().unwrap().len() == MAX_SFTP_OPENS + 1 {
                break;
            }
            tokio::select! {
                result = &mut sample => panic!("resource OPEN shared the SFTP limit: {result:?}"),
                _ = changed => {},
            }
        }
        drop(sample);
        drop(fixture.open_forward("ready.example").await.unwrap());
        fixture.echo().await;
        drop(receivers);
        fixture.release_held().await;
        fixture.peer.hold_sftp.store(false, Ordering::SeqCst);
        let (reply, receive) = oneshot::channel();
        fixture
            .sftp
            .send(OpenRequest {
                reply,
                cancel: CancellationToken::new(),
            })
            .await
            .unwrap();
        drop(receive.await.unwrap().unwrap());
        fixture.finish().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn resource_exec_cancellation_preserves_the_shell_and_allows_resampling() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut fixture = Fixture::new(false).await;
        fixture.peer.stall_exec.store(true, Ordering::SeqCst);
        let client = fixture.resources.as_ref().unwrap().clone();
        let mut sample = Box::pin(client.sample(false));
        tokio::select! {
            result = &mut sample => panic!("exec was not held: {result:?}"),
            _ = fixture.peer.exec_started.notified() => {},
        }
        assert!(matches!(client.sample(false).await, Err(ResourceError::Busy)));
        drop(sample);
        loop {
            let changed = fixture.peer.changed.notified();
            if !fixture.peer.closed.lock().unwrap().is_empty() { break; }
            changed.await;
        }
        fixture.echo().await;
        fixture.peer.stall_exec.store(false, Ordering::SeqCst);
        *fixture.peer.resource_output.lock().unwrap() = b"RTRES\t1\nBOOT\t01234567-89ab-cdef-0123-456789abcdef\nUPTIME\t120.0\nLOAD\t0.2\t0.3\t0.4\nCPU\t2\t10\t0\t0\t90\t0\t0\t0\t0\nMEM\t1000\t400\t100\t25\nNET\teth0\t1024\t2048\nDISKS\nEND\n".to_vec();
        let snapshot = client.sample(true).await.unwrap();
        assert_eq!(snapshot.memory.total_bytes, 1_024_000);
        assert!(snapshot.cpu_percent.is_none());
        assert!(snapshot.disks_sampled_at.is_some());
        assert_eq!(fixture.peer.exec_commands.lock().unwrap().as_slice(), [b"sh -s -- 0".to_vec(), b"sh -s -- 1".to_vec()]);
        assert!(fixture.peer.resource_script.lock().unwrap().windows(b"/proc/stat".len()).any(|bytes| bytes == b"/proc/stat"));
        fixture.finish().await;
        client.closed().await;
        assert!(matches!(client.sample(false).await, Err(ResourceError::Disconnected)));
    }).await.unwrap();
}

#[tokio::test]
async fn unsupported_host_is_probed_once_per_ssh_session() {
    tokio::time::timeout(Duration::from_secs(3), async {
        for _ in 0..2 {
            let fixture = Fixture::new(false).await;
            *fixture.peer.resource_output.lock().unwrap() = b"RTRES_UNSUPPORTED\n".to_vec();
            for disks in [false, true, false] {
                assert!(matches!(
                    fixture.resources.as_ref().unwrap().sample(disks).await,
                    Err(ResourceError::Unsupported)
                ));
            }
            assert_eq!(fixture.peer.exec_commands.lock().unwrap().len(), 1);
            fixture.finish().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn resource_output_limit_and_nonzero_exit_do_not_disconnect_the_shell() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut fixture = Fixture::new(false).await;
        *fixture.peer.resource_output.lock().unwrap() = vec![b'x'; 128 * 1024 + 1];
        assert!(matches!(
            fixture.resources.as_ref().unwrap().sample(false).await,
            Err(ResourceError::OutputLimit)
        ));
        fixture.echo().await;
        fixture.peer.resource_output.lock().unwrap().clear();
        fixture.peer.resource_exit.store(17, Ordering::SeqCst);
        assert!(matches!(
            fixture.resources.as_ref().unwrap().sample(false).await,
            Err(ResourceError::ExitStatus(17))
        ));
        assert!(!fixture.stop.is_cancelled());
        fixture.finish().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn forwarding_timeout_keeps_the_shell_alive_and_closes_late_confirmation() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut fixture = Fixture::new(false).await;
        assert!(fixture.open_forward("held.example").await.is_err());
        assert!(!fixture.stop.is_cancelled());
        fixture.echo().await;
        fixture.release_held().await;
        drop(fixture.open_forward("ready.example").await.unwrap());
        fixture.finish().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn late_remote_listener_is_cancelled_before_the_endpoint_can_be_reused() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut fixture = Fixture::new(false).await;
        assert!(fixture.remote_forward().await.is_err());
        assert_eq!(fixture.remote_forward().await.unwrap_err(), busy());
        assert!(!fixture.stop.is_cancelled());
        fixture.peer.remote_release.notify_one();
        fixture.peer.remote_cancelled.notified().await;
        assert!(!fixture.peer.remote_enabled.load(Ordering::SeqCst));
        fixture.echo().await;
        fixture.peer.remote_release.notify_one();
        fixture.remote_forward().await.unwrap();
        assert!(fixture.peer.remote_enabled.load(Ordering::SeqCst));
        fixture.finish().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn tunnel_latency_uses_the_authenticated_session_and_stops_with_it() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut fixture = Fixture::new(true).await;
        let sample = *fixture
            .latency
            .wait_for(|s| s.last_reply.is_some())
            .await
            .unwrap();
        assert!(sample.pending_since.is_none());
        fixture.echo().await;
        let latency = fixture.latency.clone();
        fixture.finish().await;
        assert!(latency.has_changed().is_err());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn rdp_window_burst_keeps_the_same_ssh_session_responsive_before_reading() {
    tokio::time::timeout(Duration::from_secs(10), async {
        // Exceed both the receive window and the old per-message queue.
        let mut expected = vec![0; 4 * 1024 * 1024];
        for (index, chunk) in expected.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *chunk = (index as u32).to_be_bytes();
        }
        let mut fixture = Fixture::desktop_tunnel().await;
        let mut desktop = fixture.desktop().await;
        let start = fixture.peer.downlink.load(Ordering::SeqCst);
        let initial_reads = fixture.peer.reads.load(Ordering::Relaxed);
        *fixture.peer.tunnel_burst.lock().unwrap() = Some(expected.clone());
        desktop.write_all(b"frame").await.unwrap();
        // The echo crosses the same SSH session after the desktop window fills.
        // Confirm the peer actually received input before draining the desktop.
        fixture.echo().await;
        let ahead = fixture.peer.downlink.load(Ordering::SeqCst) - start;
        let reads = fixture.peer.reads.load(Ordering::Relaxed) - initial_reads;
        assert!(
            reads <= 64,
            "{reads} transport reads for {ahead} bytes of fragmented screen updates"
        );
        // Count the payload plus SSH framing. The lower bound prevents
        // shrinking the receive window to one small packet to pass this test.
        assert!(
            (256 * 1024..=320 * 1024).contains(&ahead),
            "{ahead} bytes ahead of interactive reply"
        );
        desktop.write_all(b"input").await.unwrap();
        fixture.peer.tunnel_input.notified().await;
        // Require a fresh keepalive reply on this very connection even while
        // the desktop is still paused. Do not count the initial probe.
        let after_input = Instant::now();
        fixture
            .latency
            .wait_for(|s| {
                s.last_reply.is_some_and(|(at, elapsed)| {
                    at.saturating_duration_since(after_input) > elapsed
                })
            })
            .await
            .unwrap();
        // Continue sending input as fresh window credit pulls in more frames.
        // Advance only the test clock to exercise multiple probe intervals.
        tokio::time::pause();
        let mut received = vec![0; expected.len()];
        for frame in received.chunks_mut(1024 * 1024) {
            for chunk in frame.chunks_mut(128 * 1024) {
                desktop.read_exact(chunk).await.unwrap();
                desktop.write_all(b"input").await.unwrap();
                fixture.peer.tunnel_input.notified().await;
            }
            fixture.latency.mark_unchanged();
            tokio::time::advance(Duration::from_millis(1010)).await;
            fixture.latency.changed().await.unwrap();
            fixture
                .latency
                .wait_for(|s| s.pending_since.is_none() && s.last_reply.is_some())
                .await
                .unwrap();
        }
        tokio::time::resume();
        assert!(received == expected);
        drop(desktop);
        fixture.finish().await;
    })
    .await
    .expect("an unread desktop frame blocked other traffic on the SSH session");
}

#[tokio::test]
async fn rdp_simultaneous_frame_and_upload_finish_when_both_socket_buffers_fill() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut fixture = Fixture::desktop_tunnel().await;
        let mut stream = fixture.desktop().await;
        stream.write_all(b"duplex").await.unwrap();
        fixture.peer.ready_for_upload.notified().await;
        let upload = vec![0xaa; 256 * 1024];
        let (mut rx, mut tx) = tokio::io::split(stream);
        let mut received = vec![0; 512 * 1024];
        tokio::try_join!(tx.write_all(&upload), rx.read_exact(&mut received)).unwrap();
        assert!(received[..upload.len()].iter().all(|&x| x == 0x55));
        assert!(received[upload.len()..] == upload);
        fixture.echo().await;
        fixture.finish().await;
    })
    .await
    .expect("SSH stopped reading while its socket was write-blocked");
}

#[tokio::test(start_paused = true)]
async fn a_blocked_input_write_does_not_freeze_incoming_desktop_pixels() {
    let fixture = Fixture::desktop_tunnel().await;
    let mut desktop = fixture.desktop().await;
    desktop.write_all(b"duplex").await.unwrap();
    fixture.peer.ready_for_upload.notified().await;
    // The server sends a whole window of desktop updates only after the
    // client's input actually hits a blocked socket. No later upload is needed.
    fixture.peer.fault.set(WireFault::Stalled).unwrap();
    desktop.write_all(b"input").await.unwrap();
    let mut pixels = vec![0; 256 * 1024];
    tokio::time::timeout(Duration::from_millis(500), desktop.read_exact(&mut pixels))
        .await
        .expect("inbound pixels waited for an unrelated outbound write")
        .unwrap();
    assert!(pixels.iter().all(|&byte| byte == 0x55));
    let error = fixture.broker.await.unwrap().unwrap_err();
    assert!(matches!(error, russh::Error::IO(e) if e.kind() == io::ErrorKind::TimedOut));
    fixture.server.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn rdp_bulk_upload_preserves_inbound_pixels_and_recovers_on_the_same_tunnel() {
    for size in [32, 64, 256] {
        let mut fixture = Fixture::desktop_tunnel().await;
        let mut stream = fixture.desktop().await;
        fixture
            .latency
            .wait_for(|s| s.last_reply.is_some())
            .await
            .unwrap();
        stream.write_all(b"duplex").await.unwrap();
        fixture.peer.ready_for_upload.notified().await;
        let pause = tokio::time::sleep(Duration::from_secs(2));
        fixture
            .peer
            .fault
            .set(WireFault::PauseUntil(Mutex::new(Box::pin(pause))))
            .unwrap();
        let (mut rx, mut tx) = tokio::io::split(stream);
        let payload: Vec<_> = (0..size * 1024).map(|n| (n % 251) as u8).collect();
        let upload = async {
            tx.write_all(&payload).await.unwrap();
            tx.write_all(b"input").await.unwrap();
        };
        let download = async {
            let mut pixels = vec![0; 256 * 1024];
            tokio::time::timeout(Duration::from_millis(500), rx.read_exact(&mut pixels))
                .await
                .unwrap_or_else(|_| panic!("{size} KiB upload blocked inbound pixels"))
                .unwrap();
            assert!(pixels.iter().all(|&b| b == 0x55));
            fixture
                .latency
                .wait_for(|s| s.pending_since.is_some())
                .await
                .unwrap();
            let mut echo = vec![0; payload.len()];
            rx.read_exact(&mut echo).await.unwrap();
            assert!(echo == payload);
            fixture.peer.tunnel_input.notified().await;
            fixture
                .latency
                .wait_for(|s| s.pending_since.is_none())
                .await
                .unwrap();
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(upload, download)
        })
        .await
        .expect("upload, input or ping failed to resume");
        fixture.finish().await;
    }
}

#[tokio::test(start_paused = true)]
async fn cancelled_upload_cannot_reserve_the_next_write_of_another_channel() {
    let fixture = Fixture::desktop_tunnel().await;
    let mut first = fixture.desktop().await;
    let mut second = fixture.desktop().await;
    first.write_u8(1).await.unwrap();
    assert!(first.write_u8(2).now_or_never().is_none());
    assert_eq!(first.read_u8().await.unwrap(), 1);
    tokio::time::timeout(Duration::from_millis(500), second.write_u8(3))
        .await
        .expect("cancelled write still holds the next upload slot")
        .unwrap();
    assert_eq!(second.read_u8().await.unwrap(), 3);
    assert!(first.read_u8().now_or_never().is_none());
    fixture.finish().await;
}

#[tokio::test(start_paused = true)]
async fn desktop_releases_an_upload_as_soon_as_the_initial_flush_resumes() {
    let fixture = Fixture::desktop_tunnel().await;
    let mut stream = fixture.desktop().await;
    let pause = tokio::time::sleep(Duration::from_millis(100));
    fixture
        .peer
        .fault
        .set(WireFault::PauseFlush(Mutex::new(Box::pin(pause))))
        .unwrap();
    stream.write_u8(1).await.unwrap();
    assert_eq!(stream.read_u8().await.unwrap(), 1);
    tokio::time::timeout(Duration::from_millis(500), stream.write_u8(2))
        .await
        .expect("upload needed an unrelated ping to resume")
        .unwrap();
    assert_eq!(stream.read_u8().await.unwrap(), 2);
    fixture.finish().await;
}

#[tokio::test(start_paused = true)]
async fn rdp_stalled_socket_closes_the_active_channel_and_reports_the_timeout() {
    desktop_write_failure(WireFault::Stalled, io::ErrorKind::TimedOut).await;
}

#[tokio::test(start_paused = true)]
async fn rdp_socket_reset_reaches_the_tunnel_even_if_shutdown_also_fails() {
    desktop_write_failure(WireFault::Reset, io::ErrorKind::ConnectionReset).await;
}

async fn desktop_write_failure(fault: WireFault, expected: io::ErrorKind) {
    let mut fixture = Fixture::desktop_tunnel().await;
    let mut desktop = fixture.desktop().await;
    fixture.echo().await;
    fixture.peer.fault.set(fault).unwrap();
    // russh accepts and flushes the input into its own queue even though the
    // underlying socket never becomes writable again.
    desktop.write_all(b"input").await.unwrap();
    desktop.flush().await.unwrap();
    tokio::time::timeout(
        super::super::WRITE_STALL_TIMEOUT + Duration::from_secs(1),
        async {
            let error = fixture.broker.await.unwrap().unwrap_err();
            assert!(
                matches!(error, russh::Error::IO(ref e) if e.kind() == expected),
                "{error}"
            );
            assert_eq!(
                desktop.read_u8().await.unwrap_err().kind(),
                io::ErrorKind::UnexpectedEof
            );
            fixture.server.await.unwrap();
        },
    )
    .await
    .expect("SSH write failure never reached the tunnel owner");
}

#[tokio::test]
async fn a_paused_ssh_peer_keeps_one_outstanding_probe_and_recovers() {
    tokio::time::timeout(Duration::from_secs(6), async {
        let mut fixture = Fixture::new(true).await;
        fixture
            .latency
            .wait_for(|s| s.last_reply.is_some())
            .await
            .unwrap();
        assert!(matches!(
            fixture.tunnel.open("paused.example".into(), 3389).await,
            Err((FailureKind::Timeout, _))
        ));
        let pending = *fixture
            .latency
            .wait_for(|s| s.pending_since.is_some())
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(1100), fixture.latency.changed())
                .await
                .is_err()
        );
        fixture.peer.resume.notify_one();
        let sample = *fixture
            .latency
            .wait_for(|s| s.pending_since.is_none())
            .await
            .unwrap();
        let (received, elapsed) = sample.last_reply.unwrap();
        assert_eq!(
            received.duration_since(pending.pending_since.unwrap()),
            elapsed
        );
        fixture.echo().await;
        fixture.finish().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn stalled_tunnel_open_does_not_block_or_disconnect_other_destinations() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    tokio::time::timeout(Duration::from_secs(3), async {
        let fixture = Fixture::new(true).await;
        let tunnel = fixture.tunnel.clone();
        let mut stalled = std::pin::pin!(tunnel.open("held.example".into(), 22));
        assert!(stalled.as_mut().now_or_never().is_none());
        let mut stream = fixture
            .tunnel
            .open("ready.example".into(), 22)
            .await
            .unwrap();
        assert!(matches!(stalled.await, Err((FailureKind::Timeout, _))));
        assert!(!fixture.stop.is_cancelled());
        stream.write_all(b"still connected").await.unwrap();
        let mut echo = [0; 15];
        stream.read_exact(&mut echo).await.unwrap();
        assert_eq!(&echo, b"still connected");
        fixture.release_held().await;
        drop(stream);
        fixture.finish().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn production_forwarding_has_no_discovery_channel_and_supports_manual_forwards() {
    let fixture =
        Fixture::with_protection(false, crate::session::SessionProtection::Production).await;
    let channels = fixture.peer.sessions.load(Ordering::SeqCst);
    assert!(fixture.discovery.is_none());
    fixture.open_forward("manual.example").await.unwrap();
    assert_eq!(fixture.peer.sessions.load(Ordering::SeqCst), channels);
    assert!(fixture.peer.exec_commands.lock().unwrap().is_empty());
    fixture.finish().await;
}

#[tokio::test]
async fn standard_forwarding_can_probe_the_remote_listeners() {
    let fixture = Fixture::new(false).await;
    let discovery = fixture.discovery.as_ref().unwrap();
    let stream = discovery
        .open(crate::session::exec::Probe::Listeners)
        .await
        .unwrap();
    assert_eq!(fixture.peer.exec_commands.lock().unwrap().len(), 1);
    drop(stream);
    fixture.finish().await;
}

#[tokio::test]
async fn production_has_no_monitoring_client_but_can_open_sftp() {
    let fixture =
        Fixture::with_protection(false, crate::session::SessionProtection::Production).await;
    assert!(fixture.resources.is_none());
    let (reply, receive) = oneshot::channel();
    fixture
        .sftp
        .send(OpenRequest {
            reply,
            cancel: CancellationToken::new(),
        })
        .await
        .unwrap();
    drop(receive.await.unwrap().unwrap());
    assert!(fixture.peer.exec_commands.lock().unwrap().is_empty());
    fixture.finish().await;
}
