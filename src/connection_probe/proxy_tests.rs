use super::*;
use crate::{
    config::{ProxyGateway, ProxyProtocol},
    connection_progress::{Progress, Step},
    session::VpnRoute,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::timeout,
};

async fn fixture(protocol: ProxyProtocol, username: &str) -> (TcpListener, VpnGateway) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway = ProxyGateway {
        protocol,
        endpoint: listener.local_addr().unwrap().to_string(),
        username: username.into(),
        credential: None,
    };
    (listener, VpnGateway::Proxy(gateway))
}

async fn request(socket: &mut (impl tokio::io::AsyncRead + Unpin)) -> String {
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") && bytes.len() < 4096 {
        bytes.push(socket.read_u8().await.unwrap());
    }
    String::from_utf8(bytes).unwrap()
}

#[tokio::test]
async fn proxy_connects_to_ssh_which_resolves_redis_and_reads_its_version() {
    let (listener, gateway) = fixture(ProxyProtocol::Http, "").await;
    super::vpn_tests::redis_over_ssh(gateway, None, "jump.invalid", async {
        let (mut socket, _) = listener.accept().await.unwrap();
        let headers = request(&mut socket).await;
        assert!(headers.starts_with("CONNECT jump.invalid:22 HTTP/1.1\r\n"));
        assert!(!headers.contains("redis.internal"));
        socket.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
        socket
    })
    .await;
}

#[tokio::test]
async fn proxy_http_preserves_the_first_server_bytes_and_basic_auth_is_proxy_only() {
    let (listener, gateway) = fixture(ProxyProtocol::Http, "user").await;
    let route = VpnRoute::for_probe(gateway, Some(Secret::new("pass".into())));
    let peer = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        let headers = request(&mut socket).await.to_ascii_lowercase();
        assert!(headers.starts_with("connect [2001:db8::1]:22 http/1.1\r\n"));
        assert!(headers.contains("\r\nhost: [2001:db8::1]:22\r\n"));
        assert!(headers.contains("\r\nproxy-authorization: basic dxnlcjpwyxnz\r\n"));
        assert!(!headers.contains("\r\nauthorization:"));
        socket
            .write_all(b"HTTP/1.1 200 OK\r\n\r\nSSH-2.0-service\r\n")
            .await
            .unwrap();
        assert_eq!(socket.read_u8().await.unwrap(), 42);
    };
    let client = async {
        let mut stream = route.open("2001:db8::1", 22).await.unwrap();
        let mut greeting = [0; 17];
        stream.read_exact(&mut greeting).await.unwrap();
        assert_eq!(&greeting, b"SSH-2.0-service\r\n");
        stream.write_u8(42).await.unwrap();
    };
    timeout(Duration::from_secs(5), async { tokio::join!(client, peer) })
        .await
        .unwrap();
}

#[tokio::test]
async fn proxy_socks5_never_sends_credentials_or_target_on_a_method_mismatch() {
    let (listener, gateway) = fixture(ProxyProtocol::Socks5, "alice").await;
    let peer = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut hello = [0; 3];
        socket.read_exact(&mut hello).await.unwrap();
        assert_eq!(hello, [5, 1, 2]);
        socket.write_all(&[5, 0]).await.unwrap();
        assert_eq!(socket.read(&mut [0]).await.unwrap(), 0);
    };
    let probe = test_proxy(
        gateway,
        Some(Secret::new("secret".into())),
        CancellationToken::new(),
        ("target.invalid".into(), 22),
    );
    let (outcome, ()) = timeout(Duration::from_secs(5), async { tokio::join!(probe, peer) })
        .await
        .unwrap();
    assert!(matches!(outcome, Err(ProbeError::Vpn(_))));
}

#[tokio::test]
async fn proxy_socks5_encodes_literal_addresses_and_rejects_truncated_replies() {
    for (host, kind, address) in [
        ("127.0.0.1", 1, vec![127, 0, 0, 1]),
        ("[::1]", 4, std::net::Ipv6Addr::LOCALHOST.octets().to_vec()),
    ] {
        let (listener, gateway) = fixture(ProxyProtocol::Socks5, "").await;
        let peer = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut hello = [0; 3];
            socket.read_exact(&mut hello).await.unwrap();
            assert_eq!(hello, [5, 1, 0]);
            socket.write_all(&[5, 0]).await.unwrap();
            let mut request = vec![0; address.len() + 6];
            socket.read_exact(&mut request).await.unwrap();
            assert_eq!(request, [&[5, 1, 0, kind][..], &address, &[0, 22]].concat());
            socket.write_all(&[5, 0, 0, 4, 0]).await.unwrap();
        };
        let probe = test_proxy(gateway, None, CancellationToken::new(), (host.into(), 22));
        let (outcome, ()) = timeout(Duration::from_secs(5), async { tokio::join!(probe, peer) })
            .await
            .unwrap();
        assert!(matches!(outcome, Err(ProbeError::Vpn(_))));
    }
}

#[tokio::test]
async fn proxy_cancellation_closes_a_stalled_handshake() {
    let (listener, gateway) = fixture(ProxyProtocol::Http, "").await;
    let stop = CancellationToken::new();
    let peer = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        request(&mut socket).await;
        stop.cancel();
        assert_eq!(socket.read(&mut [0]).await.unwrap(), 0);
    };
    let probe = test_proxy(gateway, None, stop.clone(), ("target.invalid".into(), 22));
    let (outcome, ()) = timeout(Duration::from_secs(5), async { tokio::join!(probe, peer) })
        .await
        .unwrap();
    assert!(outcome.is_err());
}

#[tokio::test]
async fn proxy_socks5_resolves_names_remotely_and_preserves_payloads() {
    let (listener, gateway) = fixture(ProxyProtocol::Socks5, "alice").await;
    let route = VpnRoute::for_probe(gateway, Some(Secret::new("pass".into())));
    let peer = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        for (expected, reply) in [
            (&b"\x05\x01\x02"[..], &b"\x05\x02"[..]),
            (b"\x01\x05alice\x04pass", b"\x01\x00"),
            (
                b"\x05\x01\x00\x03\x0cdesk.invalid\x0d\x3d",
                b"\x05\x00\x00\x03\x03abc\0\0hi",
            ),
        ] {
            let mut buf = vec![0; expected.len()];
            socket.read_exact(&mut buf).await.unwrap();
            assert_eq!(buf, expected);
            socket.write_all(reply).await.unwrap();
        }
        assert_eq!(socket.read_u8().await.unwrap(), 42);
    };
    let client = async {
        let mut stream = route.open("desk.invalid", 3389).await.unwrap();
        assert_eq!(stream.read_u16().await.unwrap(), u16::from_be_bytes(*b"hi"));
        stream.write_u8(42).await.unwrap();
    };
    timeout(Duration::from_secs(5), async { tokio::join!(client, peer) })
        .await
        .unwrap();
}

#[tokio::test]
async fn proxy_test_opens_only_the_requested_tunnel_then_closes_without_login() {
    let (listener, gateway) = fixture(ProxyProtocol::Http, "").await;
    let peer = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        let headers = request(&mut socket).await;
        assert!(headers.starts_with("CONNECT jump.invalid:2222 HTTP/1.1\r\n"));
        assert!(!headers.to_ascii_lowercase().contains("authorization"));
        socket.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
        assert_eq!(socket.read(&mut [0]).await.unwrap(), 0);
    };
    let probe = test_proxy(
        gateway,
        None,
        CancellationToken::new(),
        ("jump.invalid".into(), 2222),
    );
    let (outcome, ()) = timeout(Duration::from_secs(5), async { tokio::join!(probe, peer) })
        .await
        .unwrap();
    assert_eq!(outcome.unwrap().kind, ProbeKind::ProxyTunnel);
}

#[tokio::test]
async fn proxy_rejections_distinguish_authentication_and_destination_without_echoing_replies() {
    for (status, step) in [(407, Step::Proxy), (502, Step::Destination)] {
        let (listener, gateway) = fixture(ProxyProtocol::Http, "").await;
        let (progress, state) = Progress::channel();
        let peer = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            request(&mut socket).await;
            socket
                .write_all(
                    format!("HTTP/1.1 {status} private-detail\r\nContent-Length: 0\r\n\r\n")
                        .as_bytes(),
                )
                .await
                .unwrap();
        };
        let probe = progress.track(test_proxy(
            gateway,
            None,
            CancellationToken::new(),
            ("target.invalid".into(), 22),
        ));
        let (outcome, ()) = timeout(Duration::from_secs(5), async { tokio::join!(probe, peer) })
            .await
            .unwrap();
        let message = outcome.unwrap_err().to_string();
        assert!(!message.contains("private-detail"));
        assert!(message.contains(&status.to_string()), "{message}");
        assert_eq!(state.borrow().current, Some(step));
    }
}

#[tokio::test]
async fn proxy_socks5_refusal_reports_the_destination_failure() {
    let (listener, gateway) = fixture(ProxyProtocol::Socks5, "").await;
    let peer = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        socket.read_exact(&mut [0; 3]).await.unwrap();
        socket.write_all(&[5, 0]).await.unwrap();
        socket.read_exact(&mut [0; 10]).await.unwrap();
        socket
            .write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0])
            .await
            .unwrap();
    };
    let (progress, state) = Progress::channel();
    let probe = progress.track(test_proxy(
        gateway,
        None,
        CancellationToken::new(),
        ("127.0.0.1".into(), 22),
    ));
    let (result, ()) = timeout(Duration::from_secs(5), async { tokio::join!(probe, peer) })
        .await
        .unwrap();
    let message = result.unwrap_err().to_string();
    assert!(
        message.contains("refused") || message.contains("拒绝"),
        "{message}"
    );
    assert_eq!(state.borrow().current, Some(Step::Destination));
    assert_eq!(state.borrow().completed, [Step::Proxy]);
}
