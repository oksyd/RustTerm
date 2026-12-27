//! Single-peer WireGuard, scoped to the opted-in connections. No TUN device,
//! system routes or host resolver for destinations inside the tunnel.
mod driver;
mod sockets;
#[cfg(test)]
pub(crate) mod tests;

use crate::{
    config::WireGuardConfig,
    i18n::{messages as key, tr},
};
use smoltcp::{
    iface::{Config, Interface, SocketHandle, SocketSet},
    socket::{dns, tcp, udp},
    time::Instant as NetworkTime,
    wire::{HardwareAddress, IpCidr},
};
pub(crate) use sockets::{TcpStream, UdpSocket};
use std::{
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::{sync::Notify, time::Instant};
use tokio_util::sync::CancellationToken;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(12);

struct Stack {
    iface: Interface,
    sockets: SocketSet<'static>,
    dns: Option<SocketHandle>,
    closing: Vec<SocketHandle>,
    next_port: u16,
    epoch: Instant,
}

struct State {
    stack: Mutex<Stack>,
    wake: Notify,
    probe: Notify,
    handshakes: tokio::sync::watch::Receiver<()>,
    closed: CancellationToken,
    lookups: tokio::sync::Semaphore,
    config: WireGuardConfig,
}

impl State {
    fn lock(&self) -> io::Result<MutexGuard<'_, Stack>> {
        let stack = self
            .stack
            .lock()
            .map_err(|_| io::Error::other("WireGuard network unavailable"))?;
        if self.closed.is_cancelled() {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        Ok(stack)
    }

    fn fail(&self) {
        self.closed.cancel();
        if let Ok(mut stack) = self.stack.lock() {
            for (_, socket) in stack.sockets.iter_mut() {
                match socket {
                    smoltcp::socket::Socket::Tcp(s) => s.abort(),
                    smoltcp::socket::Socket::Udp(s) => s.close(),
                    _ => {}
                }
            }
        }
    }

    fn check(&self, addr: IpAddr) -> io::Result<Ipv4Addr> {
        match addr {
            IpAddr::V4(ip) if self.config.allows(ip) => Ok(ip),
            _ => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                tr(key::CONNECTIONS_WG_ROUTES),
            )),
        }
    }
}

struct Owner {
    state: Arc<State>,
    worker: tokio::task::JoinHandle<()>,
}
impl Drop for Owner {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

#[derive(Clone)]
pub(crate) struct Session(Arc<Owner>);

impl Session {
    pub(crate) async fn connect(config: WireGuardConfig) -> io::Result<Self> {
        let transport = driver::Transport::connect(&config).await?;
        Self::start(config, transport)
    }

    fn start(config: WireGuardConfig, transport: driver::Transport) -> io::Result<Self> {
        let mut device = driver::Device::new(config.mtu);
        let mut settings = Config::new(HardwareAddress::Ip);
        settings.random_seed = getrandom::u64().map_err(io::Error::other)?;
        let next_port = 49152 + (settings.random_seed % 16384) as u16;
        let mut iface = Interface::new(settings, &mut device, NetworkTime::ZERO);
        iface.update_ip_addrs(|a| {
            let _ = a.push(IpCidr::new(config.address.into(), 32));
        });
        iface
            .routes_mut()
            .add_default_ipv4_route(config.address)
            .map_err(io::Error::other)?;
        // smoltcp dispatches responses to the first matching DNS socket.
        // All concurrent lookups must share it, each with its own query handle.
        let mut sockets = SocketSet::new(Vec::new());
        let servers: Vec<_> = config
            .dns
            .iter()
            .copied()
            .filter(|ip| config.allows(*ip))
            .map(Into::into)
            .collect();
        let dns =
            (!servers.is_empty()).then(|| sockets.add(dns::Socket::new(&servers, Vec::new())));
        let state = Arc::new(State {
            config,
            stack: Mutex::new(Stack {
                iface,
                sockets,
                dns,
                closing: Vec::new(),
                next_port,
                epoch: Instant::now(),
            }),
            closed: CancellationToken::new(),
            lookups: tokio::sync::Semaphore::new(64),
            wake: Notify::new(),
            probe: Notify::new(),
            handshakes: transport.handshakes.subscribe(),
        });
        let io = state.clone();
        let worker = tokio::spawn(async move {
            let _ = transport.run(&io, device).await;
            io.fail();
        });
        Ok(Self(Arc::new(Owner { state, worker })))
    }

    pub(super) async fn verify(&self) -> io::Result<()> {
        let state = &self.0.state;
        let mut replies = state.handshakes.clone();
        replies.mark_unchanged();
        state.probe.notify_one();
        tokio::time::timeout(HANDSHAKE_TIMEOUT, replies.changed())
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, tr(key::CONNECTIONS_WG_TIMEOUT)))?
            .map_err(|_| io::Error::from(io::ErrorKind::ConnectionAborted))
    }

    pub(crate) fn mtu(&self) -> usize {
        self.0.state.config.mtu
    }
    pub(super) fn matches(&self, config: &WireGuardConfig) -> bool {
        &self.0.state.config == config
    }
    pub(super) fn is_closed(&self) -> bool {
        self.0.worker.is_finished() || self.0.state.closed.is_cancelled()
    }
}
