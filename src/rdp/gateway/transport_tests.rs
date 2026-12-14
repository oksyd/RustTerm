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
    let client = Gateway::new(&config, Arc::new(Secret::new("temporary".into()))).unwrap();
    let (done, finished) = tokio::sync::oneshot::channel();
    let server = async {
        let (stream, _) = listener.accept().await.unwrap();
        let handshake = tokio_rustls::TlsAcceptor::from(Arc::new(tls))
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
        let NetworkStream::Gateway { policy, .. } = &stream else {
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
    stream
        .write_all(&[130, 13, 10, 0, 0, 0, 13, 0, 0, 0, 3, 0, 1, 2, 3])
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
