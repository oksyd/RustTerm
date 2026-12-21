//! Async sockets inside one WireGuard peer. Only the peer task polls the IP
//! interface. Socket operations release the stack lock before returning Pending.
use super::*;
use smoltcp::{
    socket::{Socket as IpSocket, dns},
    wire::{DnsQueryType, IpEndpoint},
};
use std::{
    future::poll_fn,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

impl Stack {
    fn allocate(&mut self) -> io::Result<u16> {
        if self.sockets.iter().count() >= 128 {
            return Err(io::Error::other("Too many active WireGuard sockets"));
        }
        loop {
            let port = self.next_port;
            self.next_port = port.checked_add(1).unwrap_or(49152);
            if !self.sockets.iter().any(|(_, sock)| match sock {
                IpSocket::Tcp(t) => t.local_endpoint().is_some_and(|ep| ep.port == port),
                IpSocket::Udp(u) => u.endpoint().port == port,
                _ => false,
            }) {
                return Ok(port);
            }
        }
    }
}

struct Socket {
    session: Session,
    handle: SocketHandle,
}
impl Socket {
    fn new(session: &Session, handle: SocketHandle) -> Self {
        session.0.state.wake.notify_one();
        Self {
            session: session.clone(),
            handle,
        }
    }
    fn state(&self) -> &State {
        &self.session.0.state
    }
}
impl Drop for Socket {
    fn drop(&mut self) {
        if let Ok(mut stack) = self.state().lock() {
            stack.sockets.remove(self.handle);
        }
    }
}

struct Lookup<'a> {
    state: &'a State,
    socket: SocketHandle,
    pending: Option<dns::QueryHandle>,
}

impl Drop for Lookup<'_> {
    fn drop(&mut self) {
        if let Some(query) = self.pending.take()
            && let Ok(mut stack) = self.state.lock()
        {
            stack
                .sockets
                .get_mut::<dns::Socket>(self.socket)
                .cancel_query(query);
        }
    }
}

impl Session {
    async fn resolve(&self, host: &str) -> io::Result<Vec<Ipv4Addr>> {
        let state = &self.0.state;
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Ok(vec![state.check(ip)?]);
        }
        let _permit = state.lookups.try_acquire().map_err(io::Error::other)?;
        let (socket, query) = {
            let mut stack = state.lock()?;
            let socket = stack.dns.ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, tr(key::CONNECTIONS_WG_NO_DNS))
            })?;
            let Stack { sockets, iface, .. } = &mut *stack;
            let query = sockets
                .get_mut::<dns::Socket>(socket)
                .start_query(iface.context(), host, DnsQueryType::A)
                .map_err(io::Error::other)?;
            (socket, query)
        };
        let mut lookup = Lookup {
            state,
            socket,
            pending: Some(query),
        };
        state.wake.notify_one();
        let answer = poll_fn(|cx| {
            let mut stack = state.lock()?;
            let dns = stack.sockets.get_mut::<dns::Socket>(socket);
            let result = dns.get_query_result(query);
            if matches!(result, Err(dns::GetQueryResultError::Pending)) {
                dns.register_query_waker(query, cx.waker());
                return Poll::Pending;
            }
            // get_query_result consumes a completed or failed query.
            lookup.pending = None;
            Poll::Ready(result.map_err(|_| io::Error::from(io::ErrorKind::NotFound)))
        });
        let ips = tokio::select! {
            _ = state.closed.cancelled() => return Err(io::ErrorKind::ConnectionAborted.into()),
            result = answer => result?,
        };
        let allowed: Vec<_> = ips
            .into_iter()
            .filter_map(|ip| state.check(ip.into()).ok())
            .collect();
        if allowed.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                tr(key::CONNECTIONS_WG_ROUTES),
            ));
        }
        Ok(allowed)
    }

    pub(in crate::session) async fn open_tcp(
        &self,
        host: &str,
        port: u16,
    ) -> io::Result<(TcpStream, SocketAddr)> {
        if port == 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut last = io::ErrorKind::NotFound.into();
        let mut addresses = self.resolve(host).await?.into_iter().peekable();
        while let Some(ip) = addresses.next() {
            let mut stream = self.tcp_socket(|stack, sock| {
                let local = stack.allocate()?;
                sock.connect(stack.iface.context(), (ip, port), local)
                    .map_err(io::Error::other)
            })?;
            let handshake = poll_fn(|cx| stream.poll_connected(cx));
            let budget = if addresses.peek().is_some() {
                Duration::from_secs(3)
            } else {
                Duration::from_secs(30)
            };
            match tokio::time::timeout(budget, handshake).await {
                Ok(Ok(())) => return Ok((stream, (ip, port).into())),
                Ok(Err(err)) => last = err,
                Err(_) => last = io::ErrorKind::TimedOut.into(),
            }
        }
        Err(last)
    }

    pub(super) fn tcp_socket(
        &self,
        open: impl FnOnce(&mut Stack, &mut tcp::Socket<'static>) -> io::Result<()>,
    ) -> io::Result<TcpStream> {
        let mut stack = self.0.state.lock()?;
        let buffer = || tcp::SocketBuffer::new(vec![0; 256 * 1024]);
        let mut sock = tcp::Socket::new(buffer(), buffer());
        sock.set_nagle_enabled(false);
        open(&mut stack, &mut sock)?;
        let handle = stack.sockets.add(sock);
        self.0.state.wake.notify_one();
        Ok(TcpStream {
            session: self.clone(),
            handle,
        })
    }

    pub(crate) async fn open_udp(&self, peer: SocketAddr) -> io::Result<UdpSocket> {
        self.bind_udp(None, peer)
    }

    pub(super) fn bind_udp(&self, local: Option<u16>, peer: SocketAddr) -> io::Result<UdpSocket> {
        let state = &self.0.state;
        let ip = state.check(peer.ip())?;
        if peer.port() == 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut stack = state.lock()?;
        let port = match local {
            Some(port) => port,
            None => stack.allocate()?,
        };
        let buffer = || {
            udp::PacketBuffer::new(
                vec![udp::PacketMetadata::EMPTY; 64],
                vec![0; self.mtu() * 64],
            )
        };
        let mut sock = udp::Socket::new(buffer(), buffer());
        sock.bind((state.config.address, port))
            .map_err(io::Error::other)?;
        Ok(UdpSocket {
            socket: Socket::new(self, stack.sockets.add(sock)),
            local: (state.config.address, port).into(),
            peer: (ip, peer.port()).into(),
        })
    }
}

pub(crate) struct UdpSocket {
    socket: Socket,
    local: SocketAddr,
    peer: IpEndpoint,
}
impl UdpSocket {
    pub(crate) fn local_addr(&self) -> SocketAddr {
        self.local
    }
    pub(crate) async fn send(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let state = self.socket.state();
        if bytes.len() > state.config.mtu - 28 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        poll_fn(|cx| {
            let mut stack = state.lock()?;
            let sock = stack.sockets.get_mut::<udp::Socket>(self.socket.handle);
            match sock.send_slice(bytes, self.peer) {
                Ok(()) => {
                    state.wake.notify_one();
                    Poll::Ready(Ok(bytes.len()))
                }
                Err(udp::SendError::BufferFull) => {
                    sock.register_send_waker(cx.waker());
                    Poll::Pending
                }
                Err(e) => Poll::Ready(Err(io::Error::other(e))),
            }
        })
        .await
    }

    pub(crate) async fn recv(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let state = self.socket.state();
        poll_fn(|cx| {
            let mut stack = state.lock()?;
            let sock = stack.sockets.get_mut::<udp::Socket>(self.socket.handle);
            while let Ok((data, meta)) = sock.recv() {
                if meta.endpoint == self.peer {
                    let n = bytes.len().min(data.len());
                    bytes[..n].copy_from_slice(&data[..n]);
                    return Poll::Ready(Ok(n));
                }
            }
            sock.register_recv_waker(cx.waker());
            Poll::Pending
        })
        .await
    }
}

pub(crate) struct TcpStream {
    session: Session,
    handle: SocketHandle,
}
impl TcpStream {
    pub(super) fn poll_connected(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut stack = self.session.0.state.lock()?;
        let sock = stack.sockets.get_mut::<tcp::Socket>(self.handle);
        match sock.state() {
            tcp::State::Established | tcp::State::CloseWait => Poll::Ready(Ok(())),
            #[cfg(test)]
            tcp::State::Listen => {
                sock.register_send_waker(cx.waker());
                Poll::Pending
            }
            tcp::State::SynSent | tcp::State::SynReceived => {
                sock.register_send_waker(cx.waker());
                Poll::Pending
            }
            _ => Poll::Ready(Err(io::ErrorKind::ConnectionRefused.into())),
        }
    }
}

impl AsyncRead for TcpStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let state = &self.session.0.state;
        let mut stack = state.lock()?;
        let sock = stack.sockets.get_mut::<tcp::Socket>(self.handle);
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        if sock.can_recv() {
            let n = sock
                .recv_slice(buf.initialize_unfilled())
                .map_err(io::Error::other)?;
            buf.advance(n);
            state.wake.notify_one();
            return Poll::Ready(Ok(()));
        }
        if sock.may_recv() {
            sock.register_recv_waker(cx.waker());
            return Poll::Pending;
        }
        match sock.recv_slice(&mut []) {
            Err(tcp::RecvError::Finished) => Poll::Ready(Ok(())),
            _ => Poll::Ready(Err(io::ErrorKind::ConnectionReset.into())),
        }
    }
}
impl AsyncWrite for TcpStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let state = &self.session.0.state;
        let mut stack = state.lock()?;
        let sock = stack.sockets.get_mut::<tcp::Socket>(self.handle);
        if !sock.may_send() {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        if !bytes.is_empty() && !sock.can_send() {
            sock.register_send_waker(cx.waker());
            return Poll::Pending;
        }
        let n = sock.send_slice(bytes).map_err(io::Error::other)?;
        state.wake.notify_one();
        Poll::Ready(Ok(n))
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(self.session.0.state.lock().map(drop))
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let state = &self.session.0.state;
        let mut stack = state.lock()?;
        let sock = stack.sockets.get_mut::<tcp::Socket>(self.handle);
        if sock.may_send() {
            sock.close();
            sock.set_timeout(Some(smoltcp::time::Duration::from_secs(30)));
            state.wake.notify_one();
        }
        match sock.state() {
            tcp::State::FinWait1 | tcp::State::Closing | tcp::State::LastAck => {
                sock.register_send_waker(cx.waker());
                Poll::Pending
            }
            tcp::State::Closed if sock.recv_slice(&mut []) == Err(tcp::RecvError::InvalidState) => {
                Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()))
            }
            _ => {
                sock.set_timeout(None);
                Poll::Ready(Ok(()))
            }
        }
    }
}
impl Drop for TcpStream {
    fn drop(&mut self) {
        let state = &self.session.0.state;
        if let Ok(mut stack) = state.lock() {
            let sock = stack.sockets.get_mut::<tcp::Socket>(self.handle);
            match sock.state() {
                tcp::State::FinWait1
                | tcp::State::FinWait2
                | tcp::State::Closing
                | tcp::State::LastAck => {
                    sock.set_timeout(Some(smoltcp::time::Duration::from_secs(30)))
                }
                tcp::State::TimeWait | tcp::State::Closed => {}
                _ => sock.abort(),
            }
            stack.closing.push(self.handle);
            state.wake.notify_one();
        }
    }
}
