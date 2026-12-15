//! MS-TSGU 3.3.5.1. One streaming HTTP response carries gateway packets,
//! one chunked request carries client packets. HTTP chunks do not delimit PDUs.
use super::*;
use hyper::body::Incoming;
use tokio_util::bytes::{Buf, BytesMut};

type Driver = http1::Connection<TokioIo<Secure>, Empty<Bytes>>;

struct Authenticated {
    response: Incoming,
    driver: Driver,
    extended: bool,
}

async fn authenticate(
    peer: &Peer,
    gateway: &Gateway,
    id: &str,
    method: &'static str,
) -> Result<Authenticated> {
    let mut authentication = auth::Exchange::new(gateway, &peer.host, &peer.cert)?;
    let (mut sender, mut driver) = http1::handshake(TokioIo::new(peer.reopen().await?))
        .await
        .map_err(|_| RdpError::Connection)?;
    let exchange = async {
        let mut authorization = None;
        loop {
            let mut request = Request::builder()
                .method(method)
                .uri("/remoteDesktopGateway/")
                .header(HOST, &gateway.endpoint)
                .header("RDG-Connection-Id", id)
                .header(ACCEPT, "*/*")
                .header(CACHE_CONTROL, "no-cache")
                .header(CONNECTION, "Keep-Alive")
                .header(CONTENT_LENGTH, "0")
                .body(Empty::<Bytes>::new())
                .map_err(|_| RdpError::InvalidConfig)?;
            if let Some(value) = authorization.take() {
                request.headers_mut().insert(AUTHORIZATION, value);
            }
            let response = sender
                .send_request(request)
                .await
                .map_err(|_| RdpError::Connection)?;
            match response.status() {
                StatusCode::UNAUTHORIZED => {
                    authorization =
                        Some(authentication.respond(response.headers(), gateway).await?);
                    Limited::new(response.into_body(), 64 * 1024)
                        .collect()
                        .await
                        .map_err(|_| RdpError::Connection)?;
                }
                StatusCode::OK => {
                    authentication.confirm(response.headers()).await?;
                    return Ok(response.into_body());
                }
                StatusCode::FORBIDDEN => return Err(RdpError::AuthorizationDenied),
                _ => return Err(RdpError::Protocol("RD Gateway HTTP status")),
            }
        }
    };
    let response = tokio::select! {
        biased;
        result=exchange=>result?,
        _=&mut driver=>return Err(RdpError::Connection),
    };
    Ok(Authenticated {
        driver,
        response,
        extended: authentication.extended(),
    })
}

pub(super) async fn connect(peer: &Peer, gateway: &Gateway) -> Result<(Outbound, Inbound, bool)> {
    let id = uuid::Uuid::new_v4().braced().to_string();
    let out = authenticate(peer, gateway, &id, "RDG_OUT_DATA").await?;
    let inbound = Reader {
        stream: out.response,
        driver: tokio::spawn(out.driver),
        buffer: BytesMut::new(),
        seed: Some(0),
    };
    let input = authenticate(peer, gateway, &id, "RDG_IN_DATA").await?;
    if input.extended != out.extended {
        return Err(RdpError::Authentication);
    }
    // The final IN authentication response need not have a length. Its
    // limited seed is not the start of a second HTTP response to be parsed.
    let mut stream = input.driver.into_parts().io.into_inner();
    let header = format!(
        "RDG_IN_DATA /remoteDesktopGateway/ HTTP/1.1\r\nHost: {}\r\nRDG-Connection-Id: {id}\r\nAccept: */*\r\nCache-Control: no-cache\r\nConnection: Keep-Alive\r\nTransfer-Encoding: chunked\r\n\r\n",
        gateway.endpoint
    );
    stream
        .write_all(header.as_bytes())
        .await
        .map_err(|_| RdpError::Connection)?;
    Ok((
        Outbound::Http(Box::new(stream)),
        Inbound::Http(inbound),
        out.extended,
    ))
}

pub(super) struct Reader {
    stream: Incoming,
    driver: tokio::task::JoinHandle<hyper::Result<()>>,
    buffer: BytesMut,
    seed: Option<usize>,
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

impl Reader {
    async fn fill(&mut self, size: usize) -> Result<()> {
        while self.buffer.len() < size {
            let frame = self
                .stream
                .frame()
                .await
                .ok_or(RdpError::Connection)?
                .map_err(|_| RdpError::Connection)?;
            let data = frame.data_ref().ok_or(RdpError::Connection)?;
            self.buffer.extend_from_slice(data);
        }
        Ok(())
    }
    pub(super) async fn packet(&mut self) -> Result<Bytes> {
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
            return Err(RdpError::Protocol("gateway HTTP packet length"));
        }
        self.fill(size).await?;
        Ok(self.buffer.split_to(size).freeze())
    }
}

pub(super) async fn chunk(stream: &mut Secure, packet: &[u8]) -> Result<()> {
    let mut bytes = Vec::with_capacity(packet.len() + 12);
    bytes.extend_from_slice(format!("{:X}\r\n", packet.len()).as_bytes());
    bytes.extend_from_slice(packet);
    bytes.extend_from_slice(b"\r\n");
    stream
        .write_all(&bytes)
        .await
        .map_err(|_| RdpError::Connection)
}
