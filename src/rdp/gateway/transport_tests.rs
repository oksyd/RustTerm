//! Local HTTPS + WebSocket gateway. Exercise the actual transport, including
//! trust verification, the destination port and short writes of TLS records.
use super::*;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::server::TlsStream;

const FIXTURE: &str = "RUSTTERM_TEST_GATEWAY_CA";
const RECORD_LEN: usize = 16_400;

#[test]
fn gateway_trust_and_tunnel_data() {
    // Isolate platform trust roots and proxy settings from concurrent tests.
    let (_, module) = module_path!().split_once("::").unwrap();
    let test = format!("{module}::gateway_https_child");
    for pem in ["server.pem", "ca.pem"] {
        let outcome = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "--format=pretty",
                "--color=never",
                &test,
            ])
            .env_remove("HTTPS_PROXY")
            .env_remove("https_proxy")
            .env_remove("SSL_CERT_DIR")
            .env_remove("SSLKEYLOGFILE")
            .env(
                "SSL_CERT_FILE",
                format!(
                    "{}/tests/fixtures/elasticsearch/{pem}",
                    env!("CARGO_MANIFEST_DIR")
                ),
            )
            .env(FIXTURE, pem)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&outcome.stdout);
        assert!(
            outcome.status.success() && stdout.contains("1 passed"),
            "{stdout} {}",
            String::from_utf8_lossy(&outcome.stderr)
        );
    }
}

#[tokio::test]
#[ignore = "run by gateway_trust_and_tunnel_data with isolated trust roots"]
async fn gateway_https_child() {
    let trusted = std::env::var(FIXTURE).unwrap() == "ca.pem";
    let cert = CertificateDer::from_pem_slice(include_bytes!(
        "../../../tests/fixtures/elasticsearch/server.pem"
    ))
    .unwrap();
    let key = PrivateKeyDer::from_pem_slice(include_bytes!(
        "../../../tests/fixtures/elasticsearch/server-key.pem"
    ))
    .unwrap();
    let tls = rustls::ServerConfig::builder_with_provider(crate::tls_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let config = RdpConfig {
        username: "user".into(),
        host: "target.example".into(),
        port: 3390,
        gateway: Some(listener.local_addr().unwrap().to_string()),
        ..Default::default()
    };
    let client = Gateway::new(&config, Arc::new(Secret::new("temporary".into())), None).unwrap();
    let tls = Arc::new(tls);
    let (done, finished) = tokio::sync::oneshot::channel();
    let server = async {
        let (stream, _) = listener.accept().await.unwrap();
        let handshake = tokio_rustls::TlsAcceptor::from(tls.clone())
            .accept(stream)
            .await;
        if !trusted {
            assert!(handshake.is_err(), "unexpected HTTP access before trust");
            return;
        }
        let mut stream = handshake.unwrap();
        upgrade(&mut stream).await;
        exchange(&mut stream).await;
        finished.await.unwrap();
        let close = packet(&mut stream).await;
        assert_eq!(close[0], 16);
        // Do not close WebSocket before receiving PKT_TYPE_CLOSE_CHANNEL_RESPONSE.
        assert!(
            tokio::time::timeout(Duration::from_millis(40), stream.read_u8())
                .await
                .is_err()
        );
        stream
            .write_all(&[130, 12, 17, 0, 0, 0, 12, 0, 0, 0, 0, 0, 0, 0])
            .await
            .unwrap();
        assert_eq!(stream.read_u8().await.unwrap(), 0x88);
    };
    let desktop = async {
        let result = client.open(&config).await;
        if !trusted {
            assert!(matches!(result, Err(RdpError::Tls)));
            return;
        }
        let mut stream = result.unwrap();
        let DesktopStream::Gateway { policy, .. } = &stream else {
            panic!("missing tunnel")
        };
        assert_eq!(policy.redirection_flags, Some(8));
        assert_eq!(policy.idle_timeout_minutes, Some(2));
        stream.write_all(&[73; RECORD_LEN]).await.unwrap();
        let mut data = [0; 3];
        stream.read_exact(&mut data).await.unwrap();
        assert_eq!(data, [1, 2, 3]);
        done.send(()).unwrap();
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(desktop, server)
    })
    .await
    .unwrap();
    if trusted {
        for length in [7u32, 128 * 1024 + 1] {
            let server = async {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = tokio_rustls::TlsAcceptor::from(tls.clone())
                    .accept(stream)
                    .await
                    .unwrap();
                upgrade(&mut stream).await;
                assert_eq!(packet(&mut stream).await[0], 1);
                // Only send the header. A bad length must fail before reading a body.
                stream.write_all(&[130, 8, 2, 0, 0, 0]).await.unwrap();
                stream.write_all(&length.to_le_bytes()).await.unwrap();
                let _ = stream.read_u8().await;
            };
            let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(client.open(&config), server)
            })
            .await
            .unwrap();
            assert!(matches!(
                result,
                Err(RdpError::Protocol("gateway packet length"))
            ));
        }
        for body in [
            HttpBody::Plain(100),
            HttpBody::Chunked(0),
            HttpBody::Chunked(10),
            HttpBody::Chunked(101),
            HttpBody::Trailers,
        ] {
            tokio::time::timeout(
                Duration::from_secs(5),
                paired_gateway(&listener, tls.clone(), &client, &config, body),
            )
            .await
            .unwrap();
        }
    }
}

async fn upgrade(stream: &mut TlsStream<TcpStream>) {
    for authenticated in [false, true] {
        let mut header = Vec::new();
        while !header.ends_with(b"\r\n\r\n") {
            header.push(stream.read_u8().await.unwrap());
        }
        let original = String::from_utf8(header).unwrap();
        let request = original.to_lowercase();
        assert!(request.starts_with("get /remotedesktopgateway/ http/1.1"));
        assert_eq!(request.contains("authorization: basic "), authenticated);
        let response = if authenticated {
            let key = original
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(header, _)| header.eq_ignore_ascii_case("Sec-WebSocket-Key"))
                .unwrap()
                .1
                .trim();
            let accept =
                tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes());
            format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            )
        } else {
            "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nWWW-Authenticate: Basic realm=\"gateway\"\r\n\r\n".to_owned()
        };
        stream.write_all(response.as_bytes()).await.unwrap();
    }
}

async fn packet(stream: &mut TlsStream<TcpStream>) -> Vec<u8> {
    // A masked binary WebSocket frame containing a single HTTP_PACKET_HEADER.
    let header = stream.read_u16().await.unwrap();
    assert_eq!(header & 0xff80, 0x8280);
    let mut len = header & 127;
    if len == 126 {
        len = stream.read_u16().await.unwrap();
    }
    let mask = stream.read_u32().await.unwrap().to_be_bytes();
    let mut buf = vec![0; usize::from(len)];
    stream.read_exact(&mut buf).await.unwrap();
    for (i, b) in buf.iter_mut().enumerate() {
        *b ^= mask[i % 4];
    }
    assert_eq!(&buf[4..8], &u32::from(len).to_le_bytes());
    buf
}

async fn exchange(stream: &mut TlsStream<TcpStream>) {
    // Handshake, tunnel creation, authorization, then channel creation.
    for (kind, body) in [
        (1, vec![0, 0, 0, 0, 1, 0, 0, 0, 0, 0]),
        (4, vec![0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0, 0]),
        (6, vec![0, 0, 0, 0, 3, 0, 0, 0, 8, 0, 0, 0, 2, 0, 0, 0]),
        (8, vec![0; 8]),
    ] {
        let buf = packet(stream).await;
        assert_eq!(buf[0], kind);
        if kind == 8 {
            assert_eq!(&buf[10..12], &3390u16.to_le_bytes());
            let name: Vec<_> = "target.example\0"
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect();
            assert_eq!(buf[16..], name);
        }
        let size = (body.len() + 8) as u8;
        let mut reply = vec![130, size, kind + 1, 0, 0, 0, size, 0, 0, 0];
        reply.extend(body);
        stream.write_all(&reply).await.unwrap();
    }
    let mut total = 0;
    while total < RECORD_LEN {
        let buf = packet(stream).await;
        assert_eq!(buf[0], 10);
        assert!(buf[10..].iter().all(|&b| b == 73));
        total += buf.len() - 10;
    }
    assert_eq!(total, RECORD_LEN);
    // Split the first DATA header across binary messages, then coalesce its
    // tail, a KEEPALIVE and the next DATA packet in the second message.
    stream
        .write_all(&[
            130, 5, 10, 0, 0, 0, 11, // First WebSocket message, partial header.
            130, 26, 0, 0, 0, 1, 0, 1, // Second message, remaining header and data.
            13, 0, 0, 0, 8, 0, 0, 0, // KEEPALIVE.
            10, 0, 0, 0, 12, 0, 0, 0, 2, 0, 2, 3, // DATA.
        ])
        .await
        .unwrap();
}

#[test]
fn ntlm_authentication_is_bound_to_one_exchange_and_cannot_downgrade() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use hyper::{HeaderMap, header::WWW_AUTHENTICATE};
    use sspi::{
        AuthIdentity, BufferType, CredentialUse, DataRepresentation, Ntlm, SecurityBuffer,
        SecurityStatus, ServerRequestFlags, Sspi, SspiImpl, Username,
    };
    let gateway = Gateway {
        endpoint: "gw.example".into(),
        account: r"EXAMPLE\tester".into(),
        password: Arc::new(Secret::new("temporary".into())),
        kerberos: None,
    };
    let cert = CertificateDer::from_pem_slice(include_bytes!(
        "../../../tests/fixtures/elasticsearch/server.pem"
    ))
    .unwrap();
    let mut ntlm = auth::ntlm(&gateway, "gw.example", &cert).unwrap();
    let identity = AuthIdentity {
        username: Username::parse(&gateway.account).unwrap(),
        password: "temporary".to_owned().into(),
    };
    let mut server = Ntlm::new();
    let mut cred = server
        .acquire_credentials_handle()
        .with_credential_use(CredentialUse::Inbound)
        .with_auth_data(&identity)
        .execute(&mut server)
        .unwrap()
        .credentials_handle;
    let mut phase = auth::Phase::Anonymous;
    let mut headers = HeaderMap::new();
    headers.insert(WWW_AUTHENTICATE, "Basic, NTLM".parse().unwrap());
    for second in [false, true] {
        let value = phase.request(&headers, &gateway, &mut ntlm).unwrap();
        assert!(value.is_sensitive());
        let raw = value.to_str().unwrap().strip_prefix("NTLM ").unwrap();
        let mut input = [SecurityBuffer::new(
            STANDARD.decode(raw).unwrap(),
            BufferType::Token,
        )];
        let mut output = [SecurityBuffer::new(Vec::new(), BufferType::Token)];
        let builder = server
            .accept_security_context()
            .with_credentials_handle(&mut cred)
            .with_context_requirements(ServerRequestFlags::ALLOCATE_MEMORY)
            .with_target_data_representation(DataRepresentation::Native)
            .with_input(&mut input)
            .with_output(&mut output);
        let status = server
            .accept_security_context_impl(builder)
            .unwrap()
            .resolve_to_result()
            .unwrap()
            .status;
        if second {
            assert_eq!(status, SecurityStatus::CompleteNeeded);
            server.complete_auth_token(&mut output).unwrap();
        } else {
            assert_eq!(status, SecurityStatus::ContinueNeeded);
            let challenge = format!("NTLM {}", STANDARD.encode(&output[0].buffer));
            headers.insert(WWW_AUTHENTICATE, challenge.parse().unwrap());
        }
    }
    headers.insert(WWW_AUTHENTICATE, "Basic".parse().unwrap());
    assert!(phase.request(&headers, &gateway, &mut ntlm).is_err());
}

async fn http_head(stream: &mut TlsStream<TcpStream>) -> String {
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        bytes.push(stream.read_u8().await.unwrap());
        assert!(bytes.len() < 16384);
    }
    String::from_utf8(bytes).unwrap().to_ascii_lowercase()
}

async fn authenticate_http(stream: &mut TlsStream<TcpStream>, method: &str) -> String {
    let mut id = String::new();
    for authenticated in [false, true] {
        let head = http_head(stream).await;
        assert!(head.starts_with(&format!("{method} /remotedesktopgateway/ http/1.1\r\n")));
        assert_eq!(head.contains("authorization: basic "), authenticated);
        let guid = head
            .lines()
            .find_map(|l| l.strip_prefix("rdg-connection-id: "))
            .unwrap()
            .to_owned();
        if !authenticated {
            id = guid;
            stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic\r\nContent-Length: 3\r\n\r\nabc").await.unwrap();
        } else {
            assert_eq!(guid, id);
        }
    }
    id
}

async fn http_chunk(s: &mut TlsStream<TcpStream>) -> Vec<u8> {
    let mut n = String::new();
    loop {
        let byte = s.read_u8().await.unwrap();
        if byte == 13 {
            break;
        }
        n.push(byte as char);
    }
    assert_eq!(s.read_u8().await.unwrap(), 10);
    let mut packet = vec![0; usize::from_str_radix(&n, 16).unwrap()];
    s.read_exact(&mut packet).await.unwrap();
    assert_eq!(s.read_u16().await.unwrap(), 0x0d0a);
    packet
}

async fn respond(stream: &mut TlsStream<TcpStream>, chunked: bool, data: &[u8]) {
    if chunked {
        stream
            .write_all(format!("{:x}\r\n", data.len()).as_bytes())
            .await
            .unwrap();
    }
    stream.write_all(data).await.unwrap();
    if chunked {
        stream.write_all(b"\r\n").await.unwrap();
    }
}

enum HttpBody {
    Plain(usize),
    Chunked(usize),
    Trailers,
}

async fn paired_gateway(
    listener: &TcpListener,
    tls: Arc<rustls::ServerConfig>,
    client: &Gateway,
    config: &RdpConfig,
    body: HttpBody,
) {
    let (seed, chunked) = match body {
        HttpBody::Plain(n) => (n, false),
        HttpBody::Chunked(n) => (n, true),
        HttpBody::Trailers => (0, true),
    };
    let acceptor = tokio_rustls::TlsAcceptor::from(tls);
    let accept = async || {
        acceptor
            .accept(listener.accept().await.unwrap().0)
            .await
            .unwrap()
    };
    let server = async {
        let mut websocket = accept().await;
        assert!(
            http_head(&mut websocket)
                .await
                .contains("upgrade: websocket")
        );
        websocket
            .write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
        drop(websocket);
        let mut out = accept().await;
        let id = authenticate_http(&mut out, "rdg_out_data").await;
        let headers = if chunked {
            "Transfer-Encoding: chunked\r\n"
        } else {
            ""
        };
        out.write_all(format!("HTTP/1.1 200 OK\r\n{headers}\r\n").as_bytes())
            .await
            .unwrap();
        if seed > 0 {
            respond(&mut out, chunked, &vec![0x42; seed]).await;
        }
        let mut input = accept().await;
        assert_eq!(authenticate_http(&mut input, "rdg_in_data").await, id);
        input
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
        let stream = http_head(&mut input).await;
        assert!(stream.starts_with("rdg_in_data /remotedesktopgateway/ http/1.1"));
        assert!(stream.contains("transfer-encoding: chunked") && stream.contains(&id));
        if matches!(body, HttpBody::Trailers) {
            assert_eq!(http_chunk(&mut input).await[0], 1);
            out.write_all(b"0\r\nX-End: closed\r\n\r\n").await.unwrap();
            return;
        }
        if seed > 100 {
            assert_eq!(http_chunk(&mut input).await[0], 1);
            respond(&mut out, chunked, &[2, 0, 0, 0, 18, 0, 0, 0]).await;
            return;
        }
        for (kind, body) in [
            (1, vec![0, 0, 0, 0, 1, 0, 0, 0, 0, 0]),
            (4, vec![0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0, 0]),
            (6, vec![0, 0, 0, 0, 3, 0, 0, 0, 8, 0, 0, 0, 2, 0, 0, 0]),
            (8, vec![0; 8]),
        ] {
            let request = http_chunk(&mut input).await;
            assert_eq!(request[0], kind);
            if kind == 4 {
                assert_eq!(request[8] & 0x20, 0x20);
            }
            let mut reply = vec![kind + 1, 0, 0, 0, (body.len() + 8) as u8, 0, 0, 0];
            reply.extend(body);
            for fragment in reply.chunks(3) {
                respond(&mut out, chunked, fragment).await;
            }
        }
        assert_eq!(&http_chunk(&mut input).await[10..], b"abc");
        let mut coalesced = rustrdp::gateway::encode_data(b"hello").unwrap();
        coalesced.extend(rustrdp::gateway::encode_data(b"!").unwrap());
        respond(&mut out, chunked, &coalesced).await;
        assert_eq!(http_chunk(&mut input).await[0], 16);
        respond(&mut out, chunked, &rustrdp::gateway::close(true)).await;
        assert!(http_chunk(&mut input).await.is_empty());
    };
    let desktop = async {
        let result = client.open(config).await;
        if matches!(body, HttpBody::Trailers) {
            assert!(matches!(result, Err(RdpError::Connection)));
            return;
        }
        if seed > 100 {
            assert!(matches!(
                result,
                Err(RdpError::Protocol("gateway HTTP response prefix"))
            ));
            return;
        }
        let mut stream = result.unwrap();
        let DesktopStream::Gateway { policy, .. } = &stream else {
            panic!()
        };
        assert_eq!(policy.redirection_flags, Some(8));
        stream.write_all(b"abc").await.unwrap();
        let mut data = [0; 6];
        stream.read_exact(&mut data).await.unwrap();
        assert_eq!(&data, b"hello!");
    };
    tokio::join!(desktop, server);
}

#[tokio::test]
async fn gateway_kerberos_offers_only_negotiate_and_requires_mutual_authentication() {
    use hyper::header::{HeaderMap, WWW_AUTHENTICATE};
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let mut config = RdpConfig {
        host: "192.0.2.1".into(),
        username: "user".into(),
        gateway: Some("edge.example.org".into()),
        gateway_account: Some(Box::new(crate::config::RdpGatewayAccount {
            username: "edge@example.org".into(),
            credential: None,
        })),
        ..Default::default()
    };
    config.security.gateway_mode = crate::config::RdpGatewayMode::Kerberos;
    config.security.kdc = Some(format!("tcp://{}", listener.local_addr().unwrap()));
    config.validate().unwrap();
    let gateway = Gateway::new(
        &config,
        Arc::new(Secret::new("desktop".into())),
        Some(Secret::new("gateway".into())),
    )
    .unwrap();
    let cert = CertificateDer::from_pem_slice(include_bytes!(
        "../../../tests/fixtures/elasticsearch/server.pem"
    ))
    .unwrap();
    let mut exchange = auth::Exchange::new(&gateway, "edge.example.org", &cert).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(WWW_AUTHENTICATE, "Negotiate, NTLM, Basic".parse().unwrap());
    // HTTP Negotiate uses an optimistic service ticket. An unavailable
    // KDC must fail the request, even when Basic and NTLM were also offered.
    let receive = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        let len = stream.read_u32().await.unwrap();
        assert!((1..65536).contains(&len));
        let mut bytes = vec![0; len as usize];
        stream.read_exact(&mut bytes).await.unwrap();
        assert_eq!(bytes[0], 0x6a);
        assert!(bytes.windows(11).any(|s| s == b"EXAMPLE.ORG"));
        assert!(bytes.windows(4).any(|s| s == b"edge"));
        assert!(
            !bytes
                .windows(7)
                .any(|s| s == b"NTLMSSP" || s == b"desktop" || s == b"gateway")
        );
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        tokio::join!(exchange.respond(&headers, &gateway), receive)
    })
    .await
    .unwrap();
    assert!(matches!(result, Err(RdpError::Kdc)));
    assert!(exchange.confirm(&HeaderMap::new()).await.is_err());
    headers.insert(WWW_AUTHENTICATE, "SSPI_NTLM, NTLM, Basic".parse().unwrap());
    assert!(exchange.respond(&headers, &gateway).await.is_err());
    config.gateway = None;
    assert!(config.validate().is_err());
}
