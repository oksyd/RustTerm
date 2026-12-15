//! Explicit Kerberos transport. The SSPI producer handles AS, TGS and KKDCP
//! encoding. Only the endpoint selected before connecting may receive a request.
use super::{RdpError, Result, protocol::Tunnel, tls};
use crate::session::stream::NetworkStream;
use sspi::{
    NetworkProtocol,
    generator::{GeneratorState, NetworkRequest},
};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use url::Url;

const MAX_MESSAGE: usize = 4 * 1024 * 1024;
pub(super) fn kerberos_config(url: Url) -> sspi::NegotiateConfig {
    let computer = "RustTerm".to_owned();
    let config =
        sspi::KerberosConfig::new(sspi::KdcResolution::KdcUrl(Some(url)), computer.clone())
            .with_enforce_kdc_ca_cert(true);
    sspi::NegotiateConfig::new(Box::new(config), Some("kerberos".to_owned()), computer)
}

pub(super) struct Kdc<'a> {
    url: Url,
    tunnel: Option<&'a Tunnel>,
}

impl<'a> Kdc<'a> {
    pub fn new(url: Url, tunnel: Option<&'a Tunnel>) -> Self {
        Self { url, tunnel }
    }

    async fn open(&self, host: &str, port: u16) -> Result<NetworkStream> {
        match self.tunnel {
            Some(Tunnel::Ssh(ssh)) => ssh
                .open(host.to_owned(), port)
                .await
                .map(NetworkStream::Ssh)
                .map_err(|(kind, message)| RdpError::Ssh { kind, message }),
            Some(Tunnel::Vpn(vpn)) => vpn.open(host, port).await.map_err(RdpError::Vpn),
            // RD Gateway only authorizes its configured RDP target. Its KDC
            // proxy is a separate, explicitly configured HTTPS service.
            None | Some(Tunnel::Gateway(_)) => TcpStream::connect((host, port))
                .await
                .map(NetworkStream::Tcp)
                .map_err(|_| RdpError::Kdc),
        }
    }

    pub async fn send(&self, request: NetworkRequest) -> Result<Vec<u8>> {
        if request.url != self.url || request.data.is_empty() || request.data.len() > MAX_MESSAGE {
            return Err(RdpError::Kdc);
        }
        let host = self
            .url
            .host_str()
            .ok_or(RdpError::Kdc)?
            .trim_matches(['[', ']']);
        match (request.protocol, self.url.scheme()) {
            (NetworkProtocol::Tcp, "tcp") => {
                let mut stream = self.open(host, self.url.port().unwrap_or(88)).await?;
                stream
                    .write_all(&request.data)
                    .await
                    .map_err(|_| RdpError::Kdc)?;
                let size = stream.read_u32().await.map_err(|_| RdpError::Kdc)?;
                if size == 0 || size as usize > MAX_MESSAGE {
                    return Err(RdpError::Kdc);
                }
                let mut reply = vec![0; 4 + size as usize];
                reply[..4].copy_from_slice(&size.to_be_bytes());
                stream
                    .read_exact(&mut reply[4..])
                    .await
                    .map_err(|_| RdpError::Kdc)?;
                Ok(reply)
            }
            (NetworkProtocol::Https, "https") => {
                let stream = self.open(host, self.url.port().unwrap_or(443)).await?;
                let name = rustls::pki_types::ServerName::try_from(host.to_owned())
                    .map_err(|_| RdpError::Kdc)?;
                let connector = tokio_rustls::TlsConnector::from(tls::config(
                    None,
                    Arc::new(Mutex::new(None)),
                )?);
                let stream = connector
                    .connect(name, stream)
                    .await
                    .map_err(|_| RdpError::Kdc)?;
                proxy(stream, &self.url, request.data).await
            }
            _ => Err(RdpError::Kdc),
        }
    }

    pub async fn resolve<T: Send>(
        kdc: Option<&Self>,
        mut producer: sspi::generator::Generator<
            '_,
            NetworkRequest,
            sspi::Result<Vec<u8>>,
            sspi::Result<T>,
        >,
    ) -> Result<T> {
        let mut state = producer.start();
        for _ in 0..16 {
            match state {
                GeneratorState::Completed(result) => return result.map_err(Into::into),
                GeneratorState::Suspended(request) => {
                    let bytes = kdc.ok_or(RdpError::Kdc)?.send(request).await?;
                    state = producer.resume(Ok(bytes));
                }
            }
        }
        Err(RdpError::Limit("Kerberos exchanges"))
    }
}

async fn proxy<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: S,
    url: &Url,
    body: Vec<u8>,
) -> Result<Vec<u8>> {
    use http_body_util::{BodyExt, Full, Limited};
    use hyper::{Request, StatusCode, body::Bytes, client::conn::http1, header};
    use hyper_util::rt::TokioIo;
    let request = Request::post(url.path())
        .header(
            header::HOST,
            &url[url::Position::BeforeHost..url::Position::AfterPort],
        )
        .header(header::CONTENT_TYPE, "application/kerberos")
        .header(header::CONNECTION, "close")
        .body(Full::new(Bytes::from(body)))
        .map_err(|_| RdpError::Kdc)?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|_| RdpError::Kdc)?;
    let exchange = async move {
        let response = sender
            .send_request(request)
            .await
            .map_err(|_| RdpError::Kdc)?;
        if response.status() != StatusCode::OK {
            return Err(RdpError::Kdc);
        }
        let bytes = Limited::new(response.into_body(), MAX_MESSAGE)
            .collect()
            .await
            .map_err(|_| RdpError::Kdc)?
            .to_bytes();
        if bytes.is_empty() {
            return Err(RdpError::Kdc);
        }
        Ok(bytes.to_vec())
    };
    tokio::pin!(exchange);
    tokio::select! {
        result=&mut exchange=>result,
        _=connection=>exchange.await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sspi::credssp::{CredSspClient, CredSspMode, TsRequest};
    use std::time::Duration;
    use tokio::net::TcpListener;
    #[tokio::test]
    async fn kerberos_forwards_only_to_the_chosen_kdc_and_preserves_tcp_framing() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("tcp://{}", listener.local_addr().unwrap())).unwrap();
        let kdc = Kdc::new(url.clone(), None);
        let mut query = NetworkRequest {
            url: url.clone(),
            protocol: NetworkProtocol::Tcp,
            data: vec![0, 0, 0, 1, 7],
        };
        query.url.set_port(Some(2)).unwrap();
        assert!(matches!(kdc.send(query.clone()).await, Err(RdpError::Kdc)));
        query.url = url;
        let server = async {
            for size in [1u32, u32::MAX] {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut request = [0; 5];
                s.read_exact(&mut request).await.unwrap();
                assert_eq!(request, [0, 0, 0, 1, 7]);
                s.write_u32(size).await.unwrap();
                if size == 1 {
                    s.write_u8(8).await.unwrap();
                }
            }
        };
        let client = async {
            assert_eq!(kdc.send(query.clone()).await.unwrap(), [0, 0, 0, 1, 8]);
            assert!(kdc.send(query.clone()).await.is_err());
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(server, client);
        })
        .await
        .unwrap();
    }
    #[tokio::test]
    async fn kerberos_proxy_posts_binary_to_selected_uri_and_never_follows_redirects() {
        let url = Url::parse("https://dc.example.org:8443/KdcProxy").unwrap();
        for (status, accepted) in [("200 OK", true), ("307 Temporary Redirect", false)] {
            let (client, mut server) = tokio::io::duplex(8192);
            let request = proxy(client, &url, vec![0, 1, 2, 3]);
            let receive = async {
                let mut header = Vec::new();
                while !header.ends_with(b"\r\n\r\n") {
                    header.push(server.read_u8().await.unwrap());
                }
                let headers = std::str::from_utf8(&header).unwrap().to_ascii_lowercase();
                assert!(headers.starts_with("post /kdcproxy http/1.1"));
                assert!(headers.contains("host: dc.example.org:8443"));
                assert!(headers.contains("content-type: application/kerberos"));
                assert_eq!(server.read_u32().await.unwrap(), 0x00010203);
                server.write_all(format!("HTTP/1.1 {status}\r\nLocation: https://other.example\r\nContent-Length: 2\r\n\r\nOK").as_bytes()).await.unwrap();
            };
            let (result, ()) = tokio::join!(request, receive);
            if accepted {
                assert_eq!(result.unwrap(), b"OK");
            } else {
                assert!(result.is_err());
            }
        }
    }

    #[test]
    fn kerberos_credssp_uses_the_configured_proxy_and_never_offers_ntlm() {
        let url = Url::parse("https://proxy.example.org/KdcProxy").unwrap();
        let credentials = sspi::AuthIdentity {
            username: sspi::Username::new("operator@example.org", None).unwrap(),
            password: "test".to_string().into(),
        };
        let mut client = CredSspClient::new(
            vec![1, 2, 3],
            credentials.into(),
            CredSspMode::WithCredentials,
            sspi::credssp::ClientMode::Negotiate(kerberos_config(url.clone())),
            "TERMSRV/desktop.example.org".to_string(),
        )
        .unwrap();
        let init = client
            .process(TsRequest::default())
            .resolve_to_result()
            .unwrap();
        let sspi::credssp::ClientState::ReplyNeeded(offer) = init else {
            panic!()
        };
        let token = offer.nego_tokens.unwrap();
        let kerberos = [6, 9, 42, 134, 72, 134, 247, 18, 1, 2, 2];
        let ntlm = [6, 10, 43, 6, 1, 4, 1, 130, 55, 2, 2, 10];
        assert!(token.windows(kerberos.len()).any(|oid| oid == kerberos));
        assert!(!token.windows(ntlm.len()).any(|oid| oid == ntlm));
        // SPNEGO accept-incomplete, server selecting the normal Kerberos V5 OID.
        let mut selected = vec![0xa1, 20, 0x30, 18, 0xa0, 3, 10, 1, 1, 0xa1, 11];
        selected.extend(kerberos);
        let mut generator = client.process(TsRequest {
            nego_tokens: Some(selected),
            ..Default::default()
        });
        let GeneratorState::Suspended(request) = generator.start() else {
            panic!("missing AS-REQ")
        };
        assert_eq!(request.url, url);
        assert!(matches!(request.protocol, NetworkProtocol::Https));
        assert!(request.data.windows(11).any(|buf| buf == b"EXAMPLE.ORG"));
        assert!(!request.data.windows(7).any(|buf| buf == b"NTLMSSP"));
        assert!(matches!(
            generator.resume(Err(sspi::Error::new(
                sspi::ErrorKind::NoAuthenticatingAuthority,
                "test"
            ))),
            GeneratorState::Completed(Err(_))
        ));
    }
}
