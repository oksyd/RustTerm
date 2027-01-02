//! MS-TSGU 1.3.2.1.1, 3.3.5.1 and 3.3.5.3. WebSocket and paired HTTPS
//! use the same authenticated tunnel and desktop policy.
mod http;
use super::{DesktopStream, Gateway, RdpConfig, RdpError, Result, auth};
use crate::rdp::tls;
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Empty, Limited};
use hyper::{HeaderMap, Request, StatusCode, body::Bytes, client::conn::http1, header::*};
use hyper_util::rt::TokioIo;
use rustrdp::gateway::{self, Incoming, Opening};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream},
    net::TcpStream,
};
use tokio_rustls::{TlsConnector, client::TlsStream};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Message,
        handshake::{client::generate_key, derive_accept_key},
        protocol::{Role, WebSocketConfig},
    },
};
use tokio_util::{
    bytes::{Buf, BytesMut},
    sync::CancellationToken,
};

type Socket = WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>;
const MAX_MESSAGE: usize = 128 * 1024;

type Secure = TlsStream<TcpStream>;
struct Peer {
    host: String,
    address: std::net::SocketAddr,
    cert: rustls::pki_types::CertificateDer<'static>,
    connector: TlsConnector,
}
impl Peer {
    async fn reopen(&self) -> Result<Secure> {
        let tcp = TcpStream::connect(self.address)
            .await
            .map_err(|_| RdpError::Connection)?;
        tcp.set_nodelay(true).map_err(|_| RdpError::Connection)?;
        let name = rustls::pki_types::ServerName::try_from(self.host.clone())
            .map_err(|_| RdpError::InvalidConfig)?;
        let stream = self
            .connector
            .connect(name, tcp)
            .await
            .map_err(|_| RdpError::Tls)?;
        if stream
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|chain| chain.first())
            != Some(&self.cert)
        {
            return Err(RdpError::Tls);
        }
        Ok(stream)
    }
}

enum Outbound {
    WebSocket(futures_util::stream::SplitSink<Socket, Message>),
    Http(Box<Secure>),
}
struct Inbound {
    source: Source,
    buffer: BytesMut,
    seed: Option<usize>,
}
enum Source {
    WebSocket(futures_util::stream::SplitStream<Socket>),
    Http(http::Reader),
}
impl Outbound {
    async fn send(&mut self, packet: Vec<u8>) -> Result<()> {
        match self {
            Self::WebSocket(s) => s
                .send(Message::Binary(packet.into()))
                .await
                .map_err(|_| RdpError::Connection),
            Self::Http(s) => http::chunk(s, &packet).await,
        }
    }
    async fn close(&mut self) -> Result<()> {
        match self {
            Self::WebSocket(s) => s.close().await.map_err(|_| RdpError::Connection),
            Self::Http(s) => http::chunk(s, &[]).await,
        }
    }
}
impl Source {
    async fn read(&mut self) -> Result<Bytes> {
        match self {
            Self::Http(reader) => reader.read().await,
            Self::WebSocket(s) => loop {
                match s.next().await {
                    Some(Ok(Message::Binary(bytes))) => return Ok(bytes),
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    _ => return Err(RdpError::Connection),
                }
            },
        }
    }
}

impl Inbound {
    fn new(source: Source) -> Self {
        Self {
            seed: matches!(source, Source::Http(_)).then_some(0),
            source,
            buffer: BytesMut::new(),
        }
    }

    async fn fill(&mut self, size: usize) -> Result<()> {
        while self.buffer.len() < size {
            let bytes = self.source.read().await?;
            if self.buffer.is_empty() {
                self.buffer = bytes.into();
            } else {
                self.buffer.extend_from_slice(&bytes);
            }
        }
        Ok(())
    }

    // MS-TSGU 2.2.10.9. Only packetLength delimits packets in the stream.
    async fn receive(&mut self) -> Result<Bytes> {
        // A proxy-flushing random prefix of at most 100 bytes can precede the
        // fixed handshake response. Never resynchronize within the data stream.
        self.fill(8).await?;
        while let Some(skipped) = self.seed {
            if self.buffer[..2] == [2, 0] && self.buffer[4..8] == 18u32.to_le_bytes() {
                self.seed = None;
                break;
            }
            if skipped >= 100 {
                return Err(RdpError::Protocol("gateway HTTP response prefix"));
            }
            self.buffer.advance(1);
            self.seed = Some(skipped + 1);
            self.fill(8).await?;
        }
        let size = (&self.buffer[4..]).get_u32_le() as usize;
        if !(8..=MAX_MESSAGE).contains(&size) {
            return Err(RdpError::Protocol("gateway packet length"));
        }
        self.fill(size).await?;
        Ok(self.buffer.split_to(size).freeze())
    }
}

pub(super) async fn connect(gateway: &Gateway, config: &RdpConfig) -> Result<DesktopStream> {
    let authority = gateway
        .endpoint
        .parse::<hyper::http::uri::Authority>()
        .map_err(|_| RdpError::InvalidConfig)?;
    let host = authority.host().trim_matches(['[', ']']);
    let name = rustls::pki_types::ServerName::try_from(host.to_owned())
        .map_err(|_| RdpError::InvalidConfig)?;
    let tcp = TcpStream::connect((host, authority.port_u16().unwrap_or(443)))
        .await
        .map_err(|_| RdpError::Connection)?;
    tcp.set_nodelay(true).map_err(|_| RdpError::Connection)?;
    let connector = TlsConnector::from(tls::config(None, Arc::new(Mutex::new(None)))?);
    let stream = connector
        .connect(name, tcp)
        .await
        .map_err(|_| RdpError::Tls)?;
    let cert = stream
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|chain| chain.first())
        .ok_or(RdpError::Tls)?;
    let address = stream
        .get_ref()
        .0
        .peer_addr()
        .map_err(|_| RdpError::Connection)?;
    let peer = Peer {
        host: host.to_owned(),
        address,
        cert: cert.clone(),
        connector,
    };
    let exchange = auth::Exchange::new(gateway, &peer.host, &peer.cert)?;
    let (mut sender, mut receiver, extended) = match upgrade(stream, gateway, exchange).await? {
        Some((socket, extended)) => {
            let (send, receive) = socket.split();
            (
                Outbound::WebSocket(send),
                Inbound::new(Source::WebSocket(receive)),
                extended,
            )
        }
        None => http::connect(&peer, gateway).await?,
    };
    let mut ntlm = extended
        .then(|| auth::ntlm(gateway, &peer.host, &peer.cert))
        .transpose()?;
    let (mut opening, mut outbound) = if extended {
        Opening::start_ntlm(&config.host, config.port)?
    } else {
        Opening::start(&config.host, config.port)?
    };
    opening.enable_udp();
    loop {
        sender.send(outbound).await?;
        let bytes = receiver.receive().await?;
        let next = match &mut ntlm {
            Some(provider) => opening.accept_with_ntlm(&bytes, provider)?,
            None => opening.accept(&bytes)?,
        };
        let Some(next) = next else {
            break;
        };
        outbound = next;
    }
    let policy = opening
        .policy()
        .ok_or(RdpError::Protocol("gateway policy"))?;
    let (stream, bridge) = tokio::io::duplex(64 * 1024);
    let stop = CancellationToken::new();
    let guard = stop.clone().drop_guard();
    tokio::spawn(relay(sender, receiver, bridge, stop));
    Ok(DesktopStream::Gateway {
        stream,
        policy,
        sideband: opening.take_udp().map(|authorization| {
            Arc::new(crate::rdp::transport::udp::GatewayUdp::new(
                peer.address,
                peer.host,
                tls::fingerprint(&peer.cert),
                config.port,
                authorization,
            ))
        }),
        _stop: guard,
    })
}

fn verify_upgrade(headers: &HeaderMap, key: &str) -> Result<()> {
    let token = |name: HeaderName, value: &str| {
        headers
            .get_all(name)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|s| s.split(','))
            .any(|s| s.trim().eq_ignore_ascii_case(value))
    };
    if !token(CONNECTION, "upgrade")
        || !token(UPGRADE, "websocket")
        || headers
            .get(SEC_WEBSOCKET_ACCEPT)
            .and_then(|v| v.to_str().ok())
            != Some(derive_accept_key(key.as_bytes()).as_str())
        || headers.contains_key(SEC_WEBSOCKET_EXTENSIONS)
        || headers.contains_key(SEC_WEBSOCKET_PROTOCOL)
    {
        return Err(RdpError::Protocol("gateway WebSocket upgrade"));
    }
    Ok(())
}

async fn upgrade(
    stream: TlsStream<TcpStream>,
    gateway: &Gateway,
    mut exchange: auth::Exchange,
) -> Result<Option<(Socket, bool)>> {
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|_| RdpError::Connection)?;
    let requests = async {
        let connection_id = uuid::Uuid::new_v4().braced().to_string();
        let mut authorization = None;
        loop {
            let key = generate_key();
            // MS-TSGU 1.3.2.1.1 uses RFC 6455 for the duplex upgrade.
            // RDG_OUT_DATA is the separate HTTP transport method.
            let mut request = Request::get("/remoteDesktopGateway/")
                .header(HOST, &gateway.endpoint)
                .header("RDG-Connection-Id", &connection_id)
                .header(ACCEPT, "*/*")
                .header(CACHE_CONTROL, "no-cache")
                .header(CONNECTION, "Upgrade")
                .header(UPGRADE, "websocket")
                .header(SEC_WEBSOCKET_VERSION, "13")
                .header(SEC_WEBSOCKET_KEY, &key)
                .body(Empty::<Bytes>::new())
                .map_err(|_| RdpError::InvalidConfig)?;
            if let Some(header) = authorization.take() {
                request.headers_mut().insert(AUTHORIZATION, header);
            }
            let response = sender
                .send_request(request)
                .await
                .map_err(|_| RdpError::Connection)?;
            match response.status() {
                StatusCode::UNAUTHORIZED => {
                    authorization = Some(exchange.respond(response.headers(), gateway).await?);
                    Limited::new(response.into_body(), 64 * 1024)
                        .collect()
                        .await
                        .map_err(|_| RdpError::Connection)?;
                }
                StatusCode::SWITCHING_PROTOCOLS => {
                    exchange.confirm(response.headers()).await?;
                    verify_upgrade(response.headers(), &key)?;
                    return hyper::upgrade::on(response)
                        .await
                        .map(Some)
                        .map_err(|_| RdpError::Connection);
                }
                StatusCode::FORBIDDEN => return Err(RdpError::AuthorizationDenied),
                StatusCode::OK
                | StatusCode::METHOD_NOT_ALLOWED
                | StatusCode::NOT_FOUND
                | StatusCode::UPGRADE_REQUIRED
                | StatusCode::NOT_IMPLEMENTED
                | StatusCode::BAD_REQUEST
                    if exchange.can_switch() =>
                {
                    return Ok(None);
                }
                _ => return Err(RdpError::Protocol("gateway HTTP status")),
            }
        }
    };
    let io = {
        tokio::pin!(requests);
        tokio::select! {
            biased;
            result=&mut requests=>result?,
            _=connection.with_upgrades()=>requests.await?,
        }
    };
    let Some(io) = io else {
        return Ok(None);
    };
    let limits = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let socket =
        WebSocketStream::from_raw_socket(TokioIo::new(io), Role::Client, Some(limits)).await;
    Ok(Some((socket, exchange.extended())))
}

async fn relay(
    mut sender: Outbound,
    mut receiver: Inbound,
    bridge: DuplexStream,
    stop: CancellationToken,
) {
    let (mut reader, mut writer) = tokio::io::split(bridge);
    let inbound = async {
        while let Ok(bytes) = receiver.receive().await {
            match gateway::decode(&bytes).ok()? {
                Incoming::Data(data) => writer.write_all(data).await.ok()?,
                Incoming::KeepAlive => {}
                Incoming::Close(_) => return Some(true),
                Incoming::Closed(_) => return None,
            }
        }
        None
    };
    let outbound = async {
        let mut buf = [0; 16384];
        loop {
            let packet =
                match tokio::time::timeout(Duration::from_secs(15 * 60), reader.read(&mut buf))
                    .await
                {
                    Ok(Ok(0)) => return Some(false),
                    Ok(Ok(n)) => gateway::encode_data(&buf[..n]).ok()?,
                    Err(_) => gateway::keepalive(),
                    Ok(Err(_)) => return None,
                };
            sender.send(packet).await.ok()?;
        }
    };
    let response = tokio::select! {
        _ = stop.cancelled() => Some(false),
        result = inbound => result,
        result = outbound => result,
    };
    if let Some(reply) = response {
        let _ = tokio::time::timeout(Duration::from_secs(1), async {
            sender.send(gateway::close(reply)).await?;
            if !reply {
                while let Ok(bytes) = receiver.receive().await {
                    if matches!(gateway::decode(&bytes), Ok(Incoming::Closed(_))) {
                        break;
                    }
                }
            }
            sender.close().await
        })
        .await;
    }
}
