use super::*;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_rustls::TlsAcceptor;

fn server() -> TlsAcceptor {
    let cert = CertificateDer::from_pem_slice(include_bytes!(
        "../../../../tests/fixtures/elasticsearch/server.pem"
    ))
    .unwrap();
    let key = PrivateKeyDer::from_pem_slice(include_bytes!(
        "../../../../tests/fixtures/elasticsearch/server-key.pem"
    ))
    .unwrap();
    let config = rustls::ServerConfig::builder_with_provider(crate::tls_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    TlsAcceptor::from(Arc::new(config))
}

#[tokio::test]
async fn https_proxy_must_pass_trust_and_identity_checks_before_connect() {
    let ca = CertificateDer::from_pem_slice(include_bytes!(
        "../../../../tests/fixtures/elasticsearch/ca.pem"
    ))
    .unwrap();
    for (host, trusted, accepted) in [
        ("127.0.0.1", true, true),
        ("wrong.invalid", true, false),
        ("127.0.0.1", false, false),
    ] {
        let mut roots = RootCertStore::empty();
        if trusted {
            roots.add(ca.clone()).unwrap();
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let peer = async {
            let (socket, _) = listener.accept().await.unwrap();
            let stream = server().accept(socket).await;
            if !accepted {
                assert!(stream.is_err());
                return;
            }
            let mut stream = stream.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
            }
            assert!(request.starts_with(b"CONNECT desktop.invalid:3389 HTTP/1.1\r\n"));
            stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
            stream.flush().await.unwrap();
        };
        let client = async {
            let socket = TcpStream::connect(endpoint).await.unwrap();
            let tls = secure_with(socket, host.into(), &connector(roots).unwrap()).await?;
            let target = Target {
                host: "desktop.invalid".into(),
                port: 3389,
            };
            connect(tls, &target, Some(("alice", "secret"))).await
        };
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(client, peer)
        })
        .await
        .unwrap();
        assert_eq!(result.is_ok(), accepted, "{host}, trusted = {trusted}");
    }
}
