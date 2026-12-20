//! Read-only Compose discovery over the fixture's SSH forwarding connection.
use super::*;
use rustterm::{config::ssh::ServiceIdentity, session::ForwardController};
use std::{collections::HashMap, sync::OnceLock};
use tokio::sync::mpsc;

#[derive(Clone, Default)]
pub(super) struct Engine {
    requests: Arc<OnceLock<mpsc::UnboundedSender<Request>>>,
    headers: HashMap<ChannelId, Vec<u8>>,
}

impl Engine {
    pub(super) fn open(&mut self, channel: ChannelId) -> bool {
        if self.requests.get().is_none() {
            return false;
        }
        self.headers.insert(channel, Vec::new());
        true
    }

    pub(super) fn receive(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &server::Session,
    ) -> bool {
        let Some(header) = self.headers.get_mut(&channel) else {
            return false;
        };
        header.extend_from_slice(data);
        if header.ends_with(b"\r\n\r\n") {
            let line = std::str::from_utf8(header).unwrap().lines().next().unwrap();
            let _ = self.requests.get().unwrap().send(Request {
                line: line.to_owned(),
                handle: session.handle(),
                channel,
            });
            header.clear();
        }
        true
    }
}

struct Request {
    line: String,
    handle: server::Handle,
    channel: ChannelId,
}

impl Request {
    async fn send(&self, response: String) {
        self.handle.data(self.channel, response).await.unwrap();
    }

    async fn json(&self, value: serde_json::Value) {
        let body = value.to_string();
        self.send(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ))
        .await;
    }
}

async fn publish_web(requests: &mut mpsc::UnboundedReceiver<Request>, port: u16) {
    let list = requests.recv().await.unwrap();
    assert_eq!(list.line, "GET /v1.47/containers/json HTTP/1.1");
    list.json(serde_json::json!([{
        "Id":"web", "Names":["/demo-web-1"], "State":"running", "Image":"fixture", "Status":"Up",
        "Labels":{"com.docker.compose.project":"demo","com.docker.compose.service":"web"},
        "Ports":[{"IP":"0.0.0.0","PrivatePort":80,"PublicPort":port,"Type":"tcp"}]
    }]))
    .await;
}

async fn expect_web(controller: &ForwardController, port: u16) {
    until(|| {
        controller
            .discovery()
            .services
            .iter()
            .any(|s| s.port == port)
    })
    .await;
    let discovery = controller.discovery();
    assert_eq!(discovery.services.len(), 1);
    let web = &discovery.services[0];
    assert!(web.published);
    assert_eq!(web.host, "127.0.0.1");
    assert_eq!(
        web.identity,
        ServiceIdentity::Compose {
            project: "demo".into(),
            service: "web".into(),
            replica: "1".into(),
            port: 80,
        }
    );
}

#[tokio::test]
async fn compose_discovery_only_reads_docker_and_refreshes_published_ports_on_events() {
    let server = Fixture::new(None).await;
    let directory = private_directory();
    let path = directory.path().join("hosts");
    server.trust(&path);
    *server.handler.port_snapshot.lock().unwrap() =
        Some("RUSTTERM_PORTS_V1 1000\nRUSTTERM_PORTS_END\n".into());
    let (sender, mut requests) = mpsc::unbounded_channel();
    server.handler.docker.requests.set(sender).unwrap();
    let mut options = server.options(&path, SshAuth::Password("secret".into()));
    options.auto_forward.enabled = true;
    let session = Session::spawn_ssh(options, 80, 24, 100).unwrap();
    until(|| session.forwarding().is_some()).await;
    let controller = session.forwarding().unwrap();

    // The periodic Docker poll takes 30 seconds. Only a live event can update
    // the listing within this deadline, without a manual refresh or stream EOF.
    tokio::time::timeout(Duration::from_secs(10), async {
        let version = requests.recv().await.unwrap();
        assert_eq!(version.line, "GET /version HTTP/1.1");
        version
            .json(serde_json::json!({
                "Version":"29.0.0", "ApiVersion":"1.55", "MinAPIVersion":"1.40"
            }))
            .await;
        publish_web(&mut requests, 18080).await;
        let events = requests.recv().await.unwrap();
        assert!(
            events.line.starts_with("GET /v1.47/events?filters="),
            "{}",
            events.line
        );
        events
            .send("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".into())
            .await;
        expect_web(&controller, 18080).await;

        let event = "{\"Type\":\"container\",\"Action\":\"start\"}\n";
        events
            .send(format!("{:x}\r\n{event}\r\n", event.len()))
            .await;
        publish_web(&mut requests, 18081).await;
        expect_web(&controller, 18081).await;
        session
            .send(Command::Input(b"still connected".to_vec()))
            .unwrap();
        until(|| server.handler.received.lock().unwrap().as_slice() == b"still connected").await;
    })
    .await
    .unwrap();
    assert!(requests.try_recv().is_err());
    assert!(
        server
            .handler
            .exec_commands
            .lock()
            .unwrap()
            .iter()
            .all(|command| {
                command.contains("RUSTTERM_PORTS_V1")
                    || command
                        .ends_with("docker --host 'unix:///var/run/docker.sock' system dial-stdio")
            })
    );
    session.close();
}
