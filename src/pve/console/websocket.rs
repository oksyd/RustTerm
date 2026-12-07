use futures_util::{SinkExt, StreamExt};
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream};
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};

/// Keep the authenticated HTTP upgrade in hyper: tungstenite's client handshake
/// traces the serialized request, which includes both the API token and ticket.
pub(super) async fn upgrade<S>(
    stream: S,
    url: &url::Url,
    auth: hyper::HeaderMap,
) -> io::Result<WebSocketStream<hyper_util::rt::TokioIo<hyper::upgrade::Upgraded>>>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    use http_body_util::Empty;
    use hyper::{Request, StatusCode, body::Bytes, client::conn::http1, header::*};
    use hyper_util::rt::TokioIo;
    use tokio_tungstenite::tungstenite::{
        handshake::{client::generate_key, derive_accept_key},
        protocol::Role,
    };
    use url::Position;
    let key = generate_key();
    let mut request = Request::get(&url[Position::BeforePath..Position::AfterQuery])
        .header(HOST, &url[Position::BeforeHost..Position::AfterPort])
        .header(CONNECTION, "Upgrade")
        .header(UPGRADE, "websocket")
        .header(SEC_WEBSOCKET_VERSION, "13")
        .header(SEC_WEBSOCKET_PROTOCOL, "binary")
        .header(SEC_WEBSOCKET_KEY, &key)
        .body(Empty::<Bytes>::new())
        .map_err(io::Error::other)?;
    request.headers_mut().extend(auth);
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(io::Error::other)?;
    let response = async {
        let response = sender
            .send_request(request)
            .await
            .map_err(io::Error::other)?;
        let headers = response.headers();
        let token = |name: HeaderName, value: &str| {
            headers
                .get_all(name)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .flat_map(|v| v.split(','))
                .any(|v| v.trim().eq_ignore_ascii_case(value))
        };
        if response.status() != StatusCode::SWITCHING_PROTOCOLS
            || !token(CONNECTION, "Upgrade")
            || !token(UPGRADE, "websocket")
            || headers
                .get(SEC_WEBSOCKET_ACCEPT)
                .and_then(|v| v.to_str().ok())
                != Some(derive_accept_key(key.as_bytes()).as_str())
            || headers
                .get(SEC_WEBSOCKET_PROTOCOL)
                .and_then(|v| v.to_str().ok())
                != Some("binary")
            || headers.contains_key(SEC_WEBSOCKET_EXTENSIONS)
        {
            return Err(io::Error::other("Console upgrade refused"));
        }
        hyper::upgrade::on(response).await.map_err(io::Error::other)
    };
    let ((), stream) = tokio::try_join!(
        async { connection.with_upgrades().await.map_err(io::Error::other) },
        response
    )?;
    Ok(WebSocketStream::from_raw_socket(TokioIo::new(stream), Role::Client, None).await)
}

/// Proxmox's binary WebSocket carries one continuous RFB byte stream.
pub(super) async fn bridge<S>(socket: WebSocketStream<S>, stream: DuplexStream) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (mut messages, mut incoming) = socket.split();
    let (mut source, mut destination) = tokio::io::split(stream);
    let pong = tokio::sync::Notify::new();
    let from_server = async {
        while let Some(message) = incoming.next().await {
            match message.map_err(io::Error::other)? {
                Message::Binary(bytes) => destination.write_all(&bytes).await?,
                Message::Close(_) => break,
                Message::Ping(_) => pong.notify_one(),
                Message::Pong(_) => {}
                _ => return Err(io::Error::other("Expected binary console data")),
            }
        }
        destination.shutdown().await
    };
    let to_server = async {
        let mut buffer = [0; 16 * 1024];
        loop {
            tokio::select! {
                _ = pong.notified() => messages.flush().await.map_err(io::Error::other)?,
                read = source.read(&mut buffer) => {
                    let read = read?;
                    if read == 0 {
                        return messages.close().await.map_err(io::Error::other);
                    }
                    messages.send(Message::binary(buffer[..read].to_vec())).await.map_err(io::Error::other)?;
                }
            }
        }
    };
    tokio::select! {
        result = from_server => {
            result?;
            // tungstenite queues the peer's Close acknowledgement while reading.
            messages.flush().await.map_err(io::Error::other)
        },
        result = to_server => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::tungstenite::protocol::Role;

    #[tokio::test]
    async fn upgrade_sends_the_api_token_encoded_ticket_and_preserves_early_rfb_bytes() {
        use tokio::io::{AsyncBufReadExt, BufReader};
        use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
        let (local, peer) = tokio::io::duplex(4096);
        let server = tokio::spawn(async move {
            let mut request = BufReader::new(peer);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert_ne!(request.read_line(&mut headers).await.unwrap(), 0);
            }
            assert_eq!(
                headers.lines().next().unwrap(),
                "GET /api2/json/example?port=5901&vncticket=abc%2Bdef HTTP/1.1"
            );
            let headers: std::collections::BTreeMap<_, _> = headers
                .lines()
                .skip(1)
                .filter_map(|line| line.split_once(": "))
                .map(|(name, value)| (name.to_ascii_lowercase(), value))
                .collect();
            assert_eq!(headers["host"], "example.test:8006");
            assert_eq!(headers["authorization"], "PVEAPIToken=test@pve!vm=token");
            assert_eq!(headers["sec-websocket-protocol"], "binary");
            let accept = derive_accept_key(headers["sec-websocket-key"].as_bytes());
            let response = format!(
                "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Protocol: binary\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            let mut bytes = response.into_bytes();
            bytes.extend_from_slice(b"\x82\x0cRFB 003.008\n");
            request.into_inner().write_all(&bytes).await.unwrap();
        });
        let url = url::Url::parse(
            "wss://example.test:8006/api2/json/example?port=5901&vncticket=abc%2Bdef",
        )
        .unwrap();
        let mut socket = upgrade(
            local,
            &url,
            [(
                hyper::header::AUTHORIZATION,
                hyper::header::HeaderValue::from_static("PVEAPIToken=test@pve!vm=token"),
            )]
            .into_iter()
            .collect(),
        )
        .await
        .unwrap();
        assert_eq!(
            socket.next().await.unwrap().unwrap().into_data().as_ref(),
            b"RFB 003.008\n"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn binary_messages_form_a_single_bidirectional_rfb_stream() {
        let (client, server) = tokio::io::duplex(4096);
        let mut server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        let client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
        let (mut rfb, relay) = tokio::io::duplex(64);
        let task = tokio::spawn(bridge(client, relay));
        server
            .send(Message::binary(b"RFB ".to_vec()))
            .await
            .unwrap();
        server
            .send(Message::binary(b"003.008\n".to_vec()))
            .await
            .unwrap();
        let mut version = [0; 12];
        rfb.read_exact(&mut version).await.unwrap();
        assert_eq!(&version, b"RFB 003.008\n");
        rfb.write_all(&[1, 2, 3]).await.unwrap();
        assert_eq!(
            server.next().await.unwrap().unwrap().into_data().as_ref(),
            &[1, 2, 3]
        );
        server.send(Message::Ping(vec![4, 5].into())).await.unwrap();
        let pong = tokio::time::timeout(std::time::Duration::from_secs(2), server.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(pong, Message::Pong(vec![4, 5].into()));
        server.close(None).await.unwrap();
        assert!(matches!(server.next().await, Some(Ok(Message::Close(_)))));
        task.await.unwrap().unwrap();
        assert_eq!(rfb.read(&mut version).await.unwrap(), 0);
    }
}
