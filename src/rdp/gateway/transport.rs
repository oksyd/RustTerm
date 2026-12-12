//! MS-TSGU 1.3.2.1.1, 3.3.5.1 and 3.3.5.3. One verified TLS connection
//! carries the duplex channel. The inner CredSSP exchange is independent.
use super::{Gateway, NetworkStream, RdpConfig, RdpError, Result, auth};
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
use tokio_util::sync::CancellationToken;

type Socket = WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>;
const MAX_MESSAGE: usize = 128 * 1024;

pub(super) async fn connect(gateway: &Gateway, config: &RdpConfig) -> Result<NetworkStream> {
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
    let mut ntlm = auth::ntlm(gateway, host, cert)?;
    let (mut socket, extended) = upgrade(stream, gateway, &mut ntlm).await?;
    let (mut opening, mut outbound) = if extended {
        Opening::start_ntlm(&config.host, config.port)?
    } else {
        Opening::start(&config.host, config.port)?
    };
    loop {
        socket
            .send(Message::Binary(outbound.into()))
            .await
            .map_err(|_| RdpError::Connection)?;
        let bytes = receive(&mut socket).await?;
        let Some(next) = opening.accept_with_ntlm(&bytes, &mut ntlm)? else {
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
    tokio::spawn(relay(socket, bridge, stop));
    Ok(NetworkStream::Gateway {
        stream,
        policy,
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
    ntlm: &mut impl FnMut(&[u8]) -> rustrdp::Result<Vec<u8>>,
) -> Result<(Socket, bool)> {
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|_| RdpError::Connection)?;
    let mut phase = auth::Phase::Anonymous;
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
                    authorization = Some(phase.request(response.headers(), gateway, ntlm)?);
                    Limited::new(response.into_body(), 64 * 1024)
                        .collect()
                        .await
                        .map_err(|_| RdpError::Connection)?;
                }
                StatusCode::SWITCHING_PROTOCOLS if phase != auth::Phase::Challenge => {
                    verify_upgrade(response.headers(), &key)?;
                    return hyper::upgrade::on(response)
                        .await
                        .map_err(|_| RdpError::Connection);
                }
                StatusCode::FORBIDDEN => return Err(RdpError::AuthorizationDenied),
                StatusCode::OK => return Err(RdpError::Unsupported("gateway without WebSocket")),
                _ => return Err(RdpError::Protocol("gateway HTTP status")),
            }
        }
    };
    let ((), io) = tokio::try_join!(
        async {
            connection
                .with_upgrades()
                .await
                .map_err(|_| RdpError::Connection)
        },
        requests
    )?;
    let limits = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let socket =
        WebSocketStream::from_raw_socket(TokioIo::new(io), Role::Client, Some(limits)).await;
    Ok((socket, phase == auth::Phase::Extended))
}

async fn receive(socket: &mut Socket) -> Result<Bytes> {
    loop {
        match socket.next().await {
            Some(Ok(Message::Binary(bytes))) => return Ok(bytes),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            _ => return Err(RdpError::Connection),
        }
    }
}

async fn relay(socket: Socket, bridge: DuplexStream, stop: CancellationToken) {
    let (mut sender, mut receiver) = socket.split();
    let (mut reader, mut writer) = tokio::io::split(bridge);
    let inbound = async {
        while let Some(Ok(record)) = receiver.next().await {
            let bytes = match record {
                Message::Binary(bytes) => bytes,
                Message::Ping(_) | Message::Pong(_) => continue,
                _ => return None,
            };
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
            sender.send(Message::Binary(packet.into())).await.ok()?;
        }
    };
    let response = tokio::select! {
        _ = stop.cancelled() => Some(false),
        result = inbound => result,
        result = outbound => result,
    };
    if let Some(reply) = response {
        let _ = tokio::time::timeout(Duration::from_secs(1), async {
            sender
                .send(Message::Binary(gateway::close(reply).into()))
                .await?;
            if !reply {
                // MS-TSGU 3.7.5.4. Discard subsequent channel data until the
                // server acknowledges, bounded in case the transport stalls.
                while let Some(Ok(record)) = receiver.next().await {
                    match record {
                        Message::Binary(bytes)
                            if matches!(gateway::decode(&bytes), Ok(Incoming::Closed(_))) =>
                        {
                            break;
                        }
                        Message::Close(_) => break,
                        _ => {}
                    }
                }
            }
            sender.close().await
        })
        .await;
    }
}
