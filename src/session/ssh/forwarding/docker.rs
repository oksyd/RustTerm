//! Read-only Docker discovery for the SSH forwarding worker.
mod http;
mod model;
#[cfg(test)]
mod tests;

use crate::session::exec::ExecClient;
use anyhow::{Result, ensure};
use http_body_util::BodyExt;
use hyper::body::Incoming;
pub(super) use model::Container;
use model::EngineVersion;
use serde::de::DeserializeOwned;

pub(super) struct DockerClient<'a> {
    exec: &'a ExecClient,
    api: Option<String>,
    connection: Option<http::Connection>,
}

impl<'a> DockerClient<'a> {
    pub(super) fn new(exec: &'a ExecClient) -> Self {
        Self {
            exec,
            api: None,
            connection: None,
        }
    }

    async fn get<T: DeserializeOwned>(&mut self, path: &str) -> Result<T> {
        // A cancelled or incomplete request must drop its channel.
        let mut channel = match self.connection.take() {
            Some(connection) if !connection.is_closed() => connection,
            _ => http::Connection::open(self.exec).await?,
        };
        let body = channel.get(path).await?;
        let bytes = http::collect(body, 8 * 1024 * 1024).await?;
        self.connection = Some(channel);
        Ok(serde_json::from_slice(&bytes)?)
    }

    async fn path(&mut self, resource: &str) -> Result<String> {
        let api = match &self.api {
            Some(api) => api,
            None => {
                let version = self.get::<EngineVersion>("/version").await?.negotiate()?;
                self.api.insert(version)
            }
        };
        Ok(format!("/v{api}{resource}"))
    }

    pub(super) async fn containers(&mut self) -> Result<Vec<Container>> {
        let path = self.path("/containers/json").await?;
        let containers: Vec<Container> = self.get(&path).await?;
        ensure!(containers.len() <= 20_000, "too many containers");
        Ok(containers)
    }

    pub(super) async fn container_events(&mut self) -> Result<ContainerEvents> {
        let filters = url::form_urlencoded::Serializer::new(String::new())
            .append_pair(
                "filters",
                r#"{"type":["container"],"event":["start","die","destroy","rename"]}"#,
            )
            .finish();
        let path = self.path(&format!("/events?{filters}")).await?;
        let mut connection = http::Connection::open(self.exec).await?;
        let body = connection.get(&path).await?;
        Ok(ContainerEvents {
            body,
            _connection: connection,
        })
    }
}

pub(super) struct ContainerEvents {
    body: Incoming,
    _connection: http::Connection,
}

impl ContainerEvents {
    /// Only the wake-up matters. Dropping the stream closes its dedicated SSH channel.
    pub(super) async fn changed(&mut self) -> bool {
        while let Some(Ok(frame)) = self.body.frame().await {
            if frame.data_ref().is_some_and(|data| !data.is_empty()) {
                return true;
            }
        }
        false
    }
}
