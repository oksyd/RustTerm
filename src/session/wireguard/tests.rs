use super::*;
use crate::{
    config::{Secret, VpnGateway, WireGuardGateway},
    session::{VpnRoute, stream::NetworkStream},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use boringtun::x25519;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UdpSocket as OuterSocket,
};

fn profile(endpoint: SocketAddr, local: u8, remote: u8) -> String {
    let public = x25519::PublicKey::from(&x25519::StaticSecret::from([remote; 32]));
    let private = STANDARD.encode([local; 32]);
    let public = STANDARD.encode(public.as_bytes());
    let psk = STANDARD.encode([23; 32]);
    format!(
        "[Interface]\nAddress=10.42.0.{local}/32\nPrivateKey={private}\n[Peer]\nPublicKey={public}\nPresharedKey={psk}\nAllowedIPs=10.42.0.{remote}/32\nEndpoint={endpoint}"
    )
}
fn route(conf: String) -> VpnRoute {
    VpnRoute::for_probe(
        VpnGateway::WireGuard(WireGuardGateway::from_config(&conf).unwrap()),
        Some(Secret::new(conf)),
    )
}

#[tokio::test]
async fn verification_requires_a_valid_handshake_and_cancels_cleanly() {
    let server = OuterSocket::bind("127.0.0.1:0").await.unwrap();
    let route = route(profile(server.local_addr().unwrap(), 15, 16));
    let mut input = [0; 256];
    let result = tokio::time::timeout(Duration::from_secs(2), async {
        let verify = route.verify_gateway();
        tokio::pin!(verify);
        let (len, src) = tokio::select! {
            result = &mut verify => panic!("premature result {result:?}"),
            packet = server.recv_from(&mut input) => packet.unwrap(),
        };
        assert_eq!(len, 148);
        server.send_to(&[0; 92], src).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(40), verify)
                .await
                .is_err()
        );
    })
    .await;
    result.unwrap();
}

#[tokio::test]
async fn tcp_and_udp_use_one_authenticated_session_and_never_go_direct() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let server = OuterSocket::bind("127.0.0.1:0").await.unwrap();
        let client_text = profile(server.local_addr().unwrap(), 2, 3);
        let a = route(client_text.clone());
        let b = route(client_text);
        let (server, a_result) = tokio::join!(accept(server, 3, 2), a.verify_gateway());
        a_result.unwrap();
        let mut remote = server.listen_test_tcp(3389).unwrap();
        let mut stream = b.open("10.42.0.3", 3389).await.unwrap();
        std::future::poll_fn(|cx| remote.poll_connected(cx))
            .await
            .unwrap();
        let NetworkStream::WireGuard { session, peer, .. } = &stream else {
            panic!("direct fallback")
        };
        let mut udp = session.open_udp(*peer).await.unwrap();
        let mut peer_udp = server.open_udp(udp.local_addr()).await.unwrap();
        assert!(
            session
                .open_udp("127.0.0.1:3389".parse().unwrap())
                .await
                .is_err()
        );
        assert!(a.open("127.0.0.1", 3389).await.is_err());
        assert!(a.open("localhost", 3389).await.is_err());
        assert!(udp.send(&[0; 1420]).await.is_err());
        assert_eq!(peer_udp.local_addr().ip().to_string(), "10.42.0.3");
        let mut actual = [0; 1232];
        stream.write_all(b"rdp").await.unwrap();
        remote.read_exact(&mut actual[..3]).await.unwrap();
        assert_eq!(&actual[..3], b"rdp");
        remote.write_all(b"ack").await.unwrap();
        stream.read_exact(&mut actual[..3]).await.unwrap();
        assert_eq!(&actual[..3], b"ack");
        let mut receiver = server.bind_test_udp(3389, udp.local_addr()).unwrap();
        udp.send(&[41; 1232]).await.unwrap();
        assert_eq!(receiver.recv(&mut actual).await.unwrap(), 1232);
        assert_eq!(actual, [41; 1232]);
        peer_udp.send(b"unexpected port").await.unwrap();
        receiver.send(b"desktop").await.unwrap();
        let len = udp.recv(&mut actual).await.unwrap();
        assert_eq!(&actual[..len], b"desktop");
    })
    .await
    .unwrap();
}

impl Session {
    fn listen_test_tcp(&self, port: u16) -> io::Result<TcpStream> {
        self.tcp_socket(|_, sock| sock.listen(port).map_err(io::Error::other))
    }
    pub(crate) fn bind_test_udp(&self, port: u16, peer: SocketAddr) -> io::Result<UdpSocket> {
        self.bind_udp(Some(port), peer)
    }
}

async fn accept(socket: OuterSocket, local: u8, remote: u8) -> Session {
    let mut packet = [0; 256];
    let (_, src) = socket.peek_from(&mut packet).await.unwrap();
    let config = WireGuardConfig::parse(&profile(src, local, remote)).unwrap();
    socket.connect(src).await.unwrap();
    let transport = driver::Transport::new(socket, &config).unwrap();
    Session::start(config, transport).unwrap()
}

pub(crate) async fn service(local: u8) -> (VpnGateway, Secret, impl Future<Output = Session>) {
    let socket = OuterSocket::bind("127.0.0.1:0").await.unwrap();
    let conf = profile(socket.local_addr().unwrap(), local, 99);
    let gateway = VpnGateway::WireGuard(WireGuardGateway::from_config(&conf).unwrap());
    (gateway, Secret::new(conf), accept(socket, 99, local))
}

impl Session {
    pub(crate) async fn accept_service(&self, port: u16) -> TcpStream {
        let mut tcp = self.listen_test_tcp(port).unwrap();
        std::future::poll_fn(|cx| tcp.poll_connected(cx))
            .await
            .unwrap();
        tcp
    }
}

pub(crate) async fn desktop() -> (NetworkStream, TcpStream, Session) {
    let socket = OuterSocket::bind("127.0.0.1:0").await.unwrap();
    let conf = profile(socket.local_addr().unwrap(), 10, 11);
    let client = route(conf);
    let (server, result) = tokio::join!(accept(socket, 11, 10), client.verify_gateway());
    result.unwrap();
    let mut remote = server.listen_test_tcp(3390).unwrap();
    let stream = client.open("10.42.0.11", 3390).await.unwrap();
    std::future::poll_fn(|cx| remote.poll_connected(cx))
        .await
        .unwrap();
    (stream, remote, server)
}

#[tokio::test]
async fn a_conflicting_active_peer_cannot_replace_the_original_routing_policy() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let server = OuterSocket::bind("127.0.0.1:0").await.unwrap();
        let conf = profile(server.local_addr().unwrap(), 18, 19);
        let a = route(conf.clone());
        let b = route(conf.replace("10.42.0.19/32", "0.0.0.0/0"));
        let (server, result) = tokio::join!(accept(server, 19, 18), a.verify_gateway());
        result.unwrap();
        let result = b.verify_gateway().await;
        assert!(
            result
                .unwrap_err()
                .contains(tr(key::CONNECTIONS_WG_CONFLICT))
        );
        assert!(a.open("192.0.2.3", 3389).await.is_err());
        assert!(!server.is_closed());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn tunnel_dns_cannot_expand_allowed_ips_or_use_host_resolution() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let socket = OuterSocket::bind("127.0.0.1:0").await.unwrap();
        let conf = profile(socket.local_addr().unwrap(), 8, 9)
            .replace("[Interface]", "[Interface]\nDNS=10.42.0.9");
        let client = route(conf);
        let (server, result) = tokio::join!(accept(socket, 9, 8), client.verify_gateway());
        result.unwrap();
        let dns = {
            let buffer =
                || udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 4], vec![0; 4096]);
            let mut socket = udp::Socket::new(buffer(), buffer());
            socket.bind(53).unwrap();
            server.0.state.lock().unwrap().sockets.add(socket)
        };
        let reply = |address: Option<[u8; 4]>| {
            let state = &server.0.state;
            std::future::poll_fn(move |cx| {
                let mut stack = state.lock().unwrap();
                let socket = stack.sockets.get_mut::<udp::Socket>(dns);
                let Ok((message, source)) = socket.recv() else {
                    socket.register_recv_waker(cx.waker());
                    return std::task::Poll::Pending;
                };
                let Some(address) = address else {
                    return std::task::Poll::Ready(());
                };
                let mut answer = message.to_vec();
                answer[2..4].copy_from_slice(&0x8180u16.to_be_bytes());
                answer[6..8].copy_from_slice(&1u16.to_be_bytes());
                answer.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
                answer.extend_from_slice(&address);
                socket.send_slice(&answer, source.endpoint).unwrap();
                state.wake.notify_one();
                std::task::Poll::Ready(())
            })
        };
        // Leave a first lookup pending. A reply for a different query must
        // not be swallowed by a socket waiting for the first name.
        let first = client.open("pending.invalid", 3389);
        tokio::pin!(first);
        tokio::select! {
            () = reply(None) => {},
            _ = &mut first => panic!("first lookup completed without a reply"),
        }
        let ((), denied) = tokio::join!(
            reply(Some([192, 0, 2, 25])),
            client.open("desktop.invalid", 3389)
        );
        assert!(matches!(denied,Err(message) if message.contains(tr(key::CONNECTIONS_WG_ROUTES))));
        let _listener = server.listen_test_tcp(3389).unwrap();
        let ((), stream) = tokio::join!(
            reply(Some([10, 42, 0, 9])),
            client.open("desktop.invalid", 3389)
        );
        let NetworkStream::WireGuard { peer, .. } = stream.unwrap() else {
            panic!("direct connection")
        };
        assert_eq!(peer, "10.42.0.9:3389".parse::<SocketAddr>().unwrap());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn gateway_probe_does_not_report_a_stale_shared_tunnel_as_reachable() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let socket = OuterSocket::bind("127.0.0.1:0").await.unwrap();
        let text = profile(socket.local_addr().unwrap(), 32, 33);
        let a = route(text.clone());
        let (server, result) = tokio::join!(accept(socket, 33, 32), a.verify_gateway());
        result.unwrap();
        let test = route(text);
        test.verify_gateway().await.unwrap();
        drop(server);
        tokio::task::yield_now().await;
        let probe = tokio::time::timeout(Duration::from_millis(200), test.verify_gateway()).await;
        assert!(
            !matches!(probe, Ok(Ok(()))),
            "stale session reported a new successful handshake"
        );
    })
    .await
    .unwrap();
}
