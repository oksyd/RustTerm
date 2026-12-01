//! Per-VPN TCP and DNS sockets on an IP-only smoltcp interface.
mod device;
mod driver;
#[cfg(test)]
pub(crate) mod tests;

use crate::Lease;
use device::Device;
use smoltcp::{
    iface::{Config, Interface, SocketHandle, SocketSet},
    socket::{dns, tcp},
    time::Instant as NetworkTime,
    wire::{DnsQueryType, HardwareAddress, IpAddress, IpCidr},
};
use std::{
    collections::BTreeSet,
    future::poll_fn,
    io,
    net::{IpAddr, Ipv4Addr},
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::{Notify, mpsc, watch},
    task::JoinHandle,
    time::Instant,
};

const SOCKET_BUFFER: usize = 128 * 1024;
const MAX_SOCKETS: usize = 128;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

struct Network {
    device: Device,
    interface: Interface,
    sockets: SocketSet<'static>,
    dns: Option<SocketHandle>,
    routes: crate::protocol::Routes,
    ports: BTreeSet<u16>,
    next_port: u16,
    retiring: Vec<(SocketHandle, u16)>,
    epoch: Instant,
    failure: Option<Arc<io::Error>>,
}

impl Network {
    fn new(lease: &mut Lease, tx: mpsc::Sender<device::Frame>) -> io::Result<Self> {
        if !(576..=65535).contains(&lease.mtu)
            || lease.address.is_unspecified()
            || lease.address.is_multicast()
            || lease.address.is_broadcast()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid IPv4 tunnel lease",
            ));
        }
        let mut seed = [0; 8];
        getrandom::fill(&mut seed)
            .map_err(|_| io::Error::other("VPN socket randomness unavailable"))?;
        let epoch = Instant::now();
        let mut device = Device {
            incoming: None,
            tx,
            mtu: lease.mtu,
            last_send: epoch,
        };
        let mut config = Config::new(HardwareAddress::Ip);
        config.random_seed = u64::from_ne_bytes(seed);
        let mut interface = Interface::new(config, &mut device, NetworkTime::ZERO);
        interface.update_ip_addrs(|addrs| {
            let _ = addrs.push(IpCidr::new(lease.address.into(), 32));
        });
        // An IP-only tunnel has no next-hop MAC. Every target uses the same link.
        interface
            .routes_mut()
            .add_default_ipv4_route(lease.address)
            .map_err(io::Error::other)?;
        let mut sockets = SocketSet::new(Vec::new());
        let servers: Vec<_> = lease
            .dns
            .iter()
            .take(smoltcp::config::DNS_MAX_SERVER_COUNT)
            .copied()
            .map(IpAddress::from)
            .collect();
        let dns =
            (!servers.is_empty()).then(|| sockets.add(dns::Socket::new(&servers, Vec::new())));
        Ok(Self {
            device,
            interface,
            sockets,
            dns,
            routes: std::mem::take(&mut lease.routes),
            ports: BTreeSet::new(),
            next_port: 49152 + (u16::from_be_bytes([seed[0], seed[1]]) % 16384),
            retiring: Vec::new(),
            epoch,
            failure: None,
        })
    }
    fn live(&self) -> io::Result<()> {
        match &self.failure {
            Some(error) => Err(io::Error::new(error.kind(), error.clone())),
            None => Ok(()),
        }
    }
    fn tcp(&mut self, handle: SocketHandle) -> &mut tcp::Socket<'static> {
        self.sockets.get_mut(handle)
    }
    fn dial(&mut self, ip: Ipv4Addr, port: u16) -> io::Result<(SocketHandle, u16)> {
        self.live()?;
        if self.ports.len() >= MAX_SOCKETS {
            return Err(io::Error::other("too many active VPN sockets"));
        }
        while self.ports.contains(&self.next_port) {
            self.next_port = self.next_port.checked_add(1).unwrap_or(49152);
        }
        let local = self.next_port;
        self.next_port = self.next_port.checked_add(1).unwrap_or(49152);
        let buffer = || tcp::SocketBuffer::new(vec![0; SOCKET_BUFFER]);
        let mut sock = tcp::Socket::new(buffer(), buffer());
        sock.set_nagle_enabled(false);
        sock.connect(self.interface.context(), (ip, port), local)
            .map_err(io::Error::other)?;
        self.ports.insert(local);
        Ok((self.sockets.add(sock), local))
    }
    fn poll(&mut self, now: Instant) -> Option<Duration> {
        let timestamp = NetworkTime::from_micros(
            now.duration_since(self.epoch)
                .as_micros()
                .min(i64::MAX as u128) as i64,
        );
        self.interface
            .poll(timestamp, &mut self.device, &mut self.sockets);
        self.retiring.retain(|&(handle, port)| {
            if self
                .sockets
                .get::<tcp::Socket>(handle)
                .remote_endpoint()
                .is_some()
            {
                return true;
            }
            self.sockets.remove(handle);
            self.ports.remove(&port);
            false
        });
        self.interface
            .poll_delay(timestamp, &self.sockets)
            .map(|d| Duration::from_micros(d.total_micros()))
    }
}

struct Shared {
    network: Mutex<Network>,
    wake: Notify,
    stop: Notify,
    failed: watch::Sender<bool>,
    queries: tokio::sync::Semaphore,
}
impl Shared {
    fn lock(&self) -> io::Result<MutexGuard<'_, Network>> {
        self.network
            .lock()
            .map_err(|_| io::Error::other("VPN network state unavailable"))
    }
}
struct Owner {
    shared: Arc<Shared>,
    worker: JoinHandle<()>,
}
impl Drop for Owner {
    fn drop(&mut self) {
        self.shared.stop.notify_one();
    }
}

/// One authenticated gateway session. Only sockets opened through this handle use its routes.
#[derive(Clone)]
pub struct Session(Arc<Owner>);

impl Session {
    pub(crate) fn start<S>(io: S, mut lease: Lease) -> io::Result<Self>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let (tx, rx) = mpsc::channel(32);
        let shared = Arc::new(Shared {
            network: Mutex::new(Network::new(&mut lease, tx.clone())?),
            wake: Notify::new(),
            stop: Notify::new(),
            failed: watch::channel(false).0,
            queries: tokio::sync::Semaphore::new(MAX_SOCKETS),
        });
        let state = shared.clone();
        let worker = tokio::spawn(async move {
            let err = driver::run(io, &state, rx, tx, &lease)
                .await
                .err()
                .unwrap_or_else(|| {
                    io::Error::new(io::ErrorKind::UnexpectedEof, "VPN session closed")
                });
            if let Ok(mut network) = state.lock() {
                network.failure = Some(Arc::new(err));
                for (_, socket) in network.sockets.iter_mut() {
                    if let smoltcp::socket::Socket::Tcp(socket) = socket {
                        socket.abort()
                    }
                }
            }
            state.failed.send_replace(true);
        });
        Ok(Self(Arc::new(Owner { shared, worker })))
    }
    /// Whether the authenticated tunnel has ended.
    pub fn is_closed(&self) -> bool {
        *self.0.shared.failed.borrow() || self.0.worker.is_finished()
    }

    /// Resolve a target with the gateway's DNS servers and open a TCP stream over CSTP.
    /// Supply an IPv4 literal or a full DNS name. Queries use the name as entered.
    pub async fn open_tcp(&self, host: &str, port: u16) -> io::Result<Stream> {
        if port == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid VPN target port",
            ));
        }
        let addresses = match host.parse::<IpAddr>() {
            Ok(IpAddr::V4(ip)) => vec![ip],
            Ok(IpAddr::V6(_)) => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "VPN supports IPv4 destinations",
                ));
            }
            Err(_) => self.resolve(host).await?,
        };
        let mut error = io::Error::new(
            io::ErrorKind::NotFound,
            "VPN DNS returned no IPv4 addresses",
        );
        for ip in addresses {
            if !self.0.shared.lock()?.routes.allows(ip) {
                error = io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "destination outside VPN gateway split routes",
                );
                continue;
            }
            match self.connect_ipv4(ip, port).await {
                Ok(stream) => return Ok(stream),
                Err(err) => error = err,
            }
        }
        Err(error)
    }

    async fn connect_ipv4(&self, ip: Ipv4Addr, port: u16) -> io::Result<Stream> {
        let shared = &self.0.shared;
        let (handle, port) = shared.lock()?.dial(ip, port)?;
        let stream = Stream {
            session: self.clone(),
            handle,
            port,
        };
        shared.wake.notify_one();
        let handshake = poll_fn(|cx| {
            let mut network = shared.lock()?;
            network.live()?;
            let socket = network.tcp(handle);
            match socket.state() {
                tcp::State::Established | tcp::State::CloseWait => Poll::Ready(Ok(())),
                tcp::State::SynSent | tcp::State::SynReceived => {
                    socket.register_send_waker(cx.waker());
                    Poll::Pending
                }
                _ => Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::ConnectionRefused,
                    "VPN target TCP connection failed",
                ))),
            }
        });
        tokio::time::timeout(CONNECT_TIMEOUT, handshake).await??;
        Ok(stream)
    }
    async fn resolve(&self, host: &str) -> io::Result<Vec<Ipv4Addr>> {
        let _slot = self
            .0
            .shared
            .queries
            .try_acquire()
            .map_err(|_| io::Error::other("too many pending VPN DNS queries"))?;
        let (socket, query) = {
            let mut network = self.0.shared.lock()?;
            network.live()?;
            let handle = network.dns.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "VPN gateway supplied no IPv4 DNS server",
                )
            })?;
            let Network {
                sockets, interface, ..
            } = &mut *network;
            let query = sockets
                .get_mut::<dns::Socket>(handle)
                .start_query(interface.context(), host, DnsQueryType::A)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
            (handle, query)
        };
        let mut pending = PendingQuery {
            shared: &self.0.shared,
            socket,
            query: Some(query),
        };
        let mut failure = self.0.shared.failed.subscribe();
        self.0.shared.wake.notify_one();
        let lookup = poll_fn(|cx| {
            let mut network = self.0.shared.lock()?;
            network.live()?;
            let dns = network.sockets.get_mut::<dns::Socket>(socket);
            match dns.get_query_result(query) {
                Ok(addresses) => {
                    pending.query = None;
                    let ips = addresses
                        .into_iter()
                        .filter_map(|address| match IpAddr::from(address) {
                            IpAddr::V4(ip) => Some(ip),
                            IpAddr::V6(_) => None,
                        })
                        .collect();
                    Poll::Ready(Ok(ips))
                }
                Err(dns::GetQueryResultError::Failed) => {
                    pending.query = None;
                    Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        "VPN DNS lookup failed",
                    )))
                }
                Err(dns::GetQueryResultError::Pending) => {
                    dns.register_query_waker(query, cx.waker());
                    Poll::Pending
                }
            }
        });
        tokio::select! {
            _ = failure.wait_for(|failed| *failed) => {
                self.0.shared.lock()?.live()?;
                Err(io::Error::other("VPN session closed"))
            }
            result = lookup => result,
        }
    }
}

struct PendingQuery<'a> {
    shared: &'a Shared,
    socket: SocketHandle,
    query: Option<dns::QueryHandle>,
}
impl Drop for PendingQuery<'_> {
    fn drop(&mut self) {
        if let Some(query) = self.query
            && let Ok(mut network) = self.shared.lock()
        {
            network
                .sockets
                .get_mut::<dns::Socket>(self.socket)
                .cancel_query(query);
        }
    }
}

/// A bounded TCP stream inside one authenticated gateway session.
pub struct Stream {
    session: Session,
    handle: SocketHandle,
    port: u16,
}
impl Drop for Stream {
    fn drop(&mut self) {
        let shared = &self.session.0.shared;
        if let Ok(mut network) = shared.lock() {
            let socket = network.tcp(self.handle);
            match socket.state() {
                // Allow a requested half-close to drain; bound abandoned FIN-WAIT-2 sockets.
                tcp::State::FinWait1
                | tcp::State::FinWait2
                | tcp::State::Closing
                | tcp::State::LastAck => {
                    socket.set_timeout(Some(smoltcp::time::Duration::from_secs(30)));
                }
                tcp::State::TimeWait | tcp::State::Closed => {}
                _ => socket.abort(),
            }
            network.retiring.push((self.handle, self.port));
        }
        shared.wake.notify_one();
    }
}

impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let shared = &self.session.0.shared;
        let mut network = shared.lock()?;
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        let socket = network.tcp(self.handle);
        if socket.can_recv() {
            let count = socket
                .recv_slice(buf.initialize_unfilled())
                .map_err(io::Error::other)?;
            buf.advance(count);
            shared.wake.notify_one();
            return Poll::Ready(Ok(()));
        }
        network.live()?;
        let socket = network.tcp(self.handle);
        if socket.may_recv() {
            socket.register_recv_waker(cx.waker());
            Poll::Pending
        } else {
            match socket.recv_slice(&mut []) {
                Err(tcp::RecvError::Finished) => Poll::Ready(Ok(())),
                _ => Poll::Ready(Err(io::ErrorKind::ConnectionReset.into())),
            }
        }
    }
}
impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let shared = &self.session.0.shared;
        let mut network = shared.lock()?;
        network.live()?;
        let socket = network.tcp(self.handle);
        if !socket.may_send() {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        if bytes.is_empty() || socket.can_send() {
            let count = socket.send_slice(bytes).map_err(io::Error::other)?;
            shared.wake.notify_one();
            Poll::Ready(Ok(count))
        } else {
            socket.register_send_waker(cx.waker());
            Poll::Pending
        }
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(self.session.0.shared.lock()?.live())
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let shared = &self.session.0.shared;
        let mut network = shared.lock()?;
        network.live()?;
        let socket = network.tcp(self.handle);
        if socket.may_send() {
            socket.close();
            socket.set_timeout(Some(smoltcp::time::Duration::from_secs(30)));
            shared.wake.notify_one();
        }
        match socket.state() {
            tcp::State::FinWait1 | tcp::State::Closing | tcp::State::LastAck => {
                socket.register_send_waker(cx.waker());
                Poll::Pending
            }
            tcp::State::Closed
                if socket.recv_slice(&mut []) == Err(tcp::RecvError::InvalidState) =>
            {
                Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()))
            }
            _ => {
                // Our FIN was acknowledged. The remote half may stay idle indefinitely.
                socket.set_timeout(None);
                Poll::Ready(Ok(()))
            }
        }
    }
}
