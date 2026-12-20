use crate::session::exec::ExecClient;
use anyhow::{Result, ensure};
use http_body_util::{BodyExt, Empty};
use hyper::{
    Request,
    body::{Bytes, Incoming},
    client::conn::http1::SendRequest,
};
use hyper_util::rt::TokioIo;
use std::sync::{Arc, Mutex};

const COMMAND: &str = "DOCKER_CONTEXT= DOCKER_HOST= DOCKER_TLS= DOCKER_TLS_VERIFY= DOCKER_CERT_PATH= DOCKER_API_VERSION= docker --host 'unix:///var/run/docker.sock' system dial-stdio";

pub(super) struct Connection {
    send: SendRequest<Empty<Bytes>>,
    driver: tokio::task::JoinHandle<()>,
    diagnostic: Arc<Mutex<Vec<u8>>>,
}
impl Drop for Connection {
    fn drop(&mut self) {
        self.driver.abort();
    }
}
impl Connection {
    pub(super) async fn open(exec: &ExecClient) -> Result<Self> {
        let io = exec.open(COMMAND.to_owned()).await?;
        let diagnostic = io.diagnostic();
        let (send, connection) = hyper::client::conn::http1::Builder::new()
            .max_buf_size(64 * 1024)
            .handshake(TokioIo::new(io))
            .await?;
        let driver = tokio::spawn(async move {
            let _ = connection.await;
        });
        Ok(Self {
            send,
            driver,
            diagnostic,
        })
    }
    pub(super) fn is_closed(&self) -> bool {
        self.send.is_closed()
    }
    pub(super) async fn get(&mut self, path: &str) -> Result<Incoming> {
        let request = Request::get(path)
            .header("Host", "docker")
            .body(Empty::new())?;
        // The previous response body can finish before the driver becomes reusable.
        self.send.ready().await?;
        let response = self.send.send_request(request).await.map_err(|error| {
            let stderr = self.diagnostic.lock().unwrap_or_else(|e| e.into_inner());
            if stderr.is_empty() {
                anyhow::Error::new(error)
            } else {
                anyhow::Error::new(error)
                    .context(String::from_utf8_lossy(&stderr).trim().to_owned())
            }
        })?;
        ensure!(
            response.status().is_success(),
            "Docker HTTP {}",
            response.status()
        );
        Ok(response.into_body())
    }
}

pub(super) async fn collect(mut body: Incoming, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(frame) = body.frame().await {
        if let Ok(data) = frame?.into_data() {
            ensure!(
                bytes.len().saturating_add(data.len()) <= limit,
                "Docker response too large"
            );
            bytes.extend_from_slice(&data);
        }
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[tokio::test]
    async fn reused_connection_waits_for_the_previous_response_to_finish() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (io, peer) = tokio::io::duplex(4096);
            let (send, connection) = hyper::client::conn::http1::handshake(TokioIo::new(io))
                .await
                .unwrap();
            let mut connection = Connection {
                send,
                driver: tokio::spawn(async move {
                    connection.await.unwrap();
                }),
                diagnostic: Arc::new(Mutex::new(Vec::new())),
            };
            let (release_body, body_ready) = tokio::sync::oneshot::channel();
            let peer = tokio::spawn(async move {
                let mut peer = BufReader::new(peer);
                let mut body_ready = Some(body_ready);
                for path in ["/first", "/second"] {
                    let mut line = String::new();
                    peer.read_line(&mut line).await.unwrap();
                    assert_eq!(line, format!("GET {path} HTTP/1.1\r\n"));
                    loop {
                        line.clear();
                        assert_ne!(peer.read_line(&mut line).await.unwrap(), 0);
                        if line == "\r\n" {
                            break;
                        }
                    }
                    peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n")
                        .await
                        .unwrap();
                    if let Some(body_ready) = body_ready.take() {
                        body_ready.await.unwrap();
                    }
                    peer.write_all(b"ok").await.unwrap();
                }
            });
            let first = connection.get("/first").await.unwrap();
            let second = connection.get("/second");
            tokio::pin!(second);
            // Pause the peer mid-response so the next request must wait for
            // readiness, independent of how the runtime schedules the driver.
            let polled = futures_util::poll!(&mut second);
            assert!(
                polled.is_pending(),
                "request was sent before readiness: {polled:?}"
            );
            release_body.send(()).unwrap();
            assert_eq!(collect(first, 16).await.unwrap(), b"ok");
            assert_eq!(collect(second.await.unwrap(), 16).await.unwrap(), b"ok");
            peer.await.unwrap();
        })
        .await
        .expect("HTTP connection did not become reusable");
    }
}
