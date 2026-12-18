use super::{
    CertificateSender, Method, PromptSender, PveConfig, PveError, Result, Secret, SshRoute,
    auth::{Authentication, Login},
};
use crate::{
    connection_route::Prepared,
    session::{CstpRoute, TunnelConnector, stream::NetworkStream},
};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Request, StatusCode,
    body::Bytes,
    client::conn::http1,
    header::{self, HeaderMap},
};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, de::DeserializeOwned};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_util::sync::CancellationToken;
use url::{Position, Url};

const MAX_JSON: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(super) enum ApiCall {
    Get,
    Post,
    SubmitTask,
}

enum Route {
    Direct,
    Ssh(TunnelConnector),
    Vpn(CstpRoute),
}
pub(super) struct Transport {
    pub(super) endpoint: Endpoint,
    pub(super) authentication: Authentication,
}

pub(super) struct Endpoint {
    pub(super) origin: Url,
    route: Route,
    tls: super::tls::ClientTls,
    timeout: Duration,
}

impl Transport {
    pub(super) async fn new(
        config: PveConfig,
        secret: Secret,
        ssh: Option<SshRoute>,
        probe: Option<Option<Secret>>,
        prompts: Option<PromptSender>,
        certificates: Option<CertificateSender>,
    ) -> Result<Self> {
        config.validate()?;
        let origin = config.url()?;
        let login = Login::new(&config.auth, secret)?;
        let prepared = Prepared::resolve(config, ssh).map_err(|_| PveError::Route)?;
        let (config, route) = prepared
            .try_map_ssh(async |(options, trust)| {
                let stop = CancellationToken::new();
                let guard = stop.clone().drop_guard();
                let tunnel = crate::session::connect_tunnel(options, trust, stop)
                    .await
                    .map_err(|(_, m)| PveError::Gateway(m))?;
                guard.disarm();
                Ok::<_, PveError>(tunnel)
            })
            .await?
            .into_parts();
        crate::connection_progress::Step::Service.begin();
        let route = match (route.into_option(), config.vpn) {
            (Some(tunnel), None) => Route::Ssh(tunnel),
            (None, Some(gateway)) => Route::Vpn(match probe {
                Some(password) => CstpRoute::for_probe(gateway, password),
                None => gateway.into(),
            }),
            (None, None) => Route::Direct,
            (Some(_), Some(_)) => return Err(PveError::Route),
        };
        let tls = tokio::task::spawn_blocking(move || {
            super::tls::ClientTls::new(
                config.ca_file.as_deref(),
                config.certificate_sha256,
                certificates,
            )
        })
        .await
        .map_err(|_| PveError::Runtime)??;
        let endpoint = Endpoint {
            origin,
            route,
            tls,
            timeout: Duration::from_secs(config.timeout_secs),
        };
        let authentication = login.authenticate(&endpoint, prompts).await?;
        Ok(Self {
            endpoint,
            authentication,
        })
    }

    pub(super) async fn get<T: DeserializeOwned>(
        &self,
        segments: &[&str],
        query: &[(&str, &str)],
    ) -> Result<T> {
        self.request(ApiCall::Get, self.endpoint.url(segments, query)?, "")
            .await
    }
    pub(super) async fn post<T: DeserializeOwned>(
        &self,
        segments: &[&str],
        form: &'static str,
    ) -> Result<T> {
        self.request(ApiCall::Post, self.endpoint.url(segments, &[])?, form)
            .await
    }

    pub(super) async fn submit_task(
        &self,
        segments: &[&str],
        form: &'static str,
    ) -> Result<String> {
        self.request(ApiCall::SubmitTask, self.endpoint.url(segments, &[])?, form)
            .await
    }

    async fn request<T: DeserializeOwned>(
        &self,
        call: ApiCall,
        url: Url,
        form: &'static str,
    ) -> Result<T> {
        let headers = self
            .authentication
            .headers(&self.endpoint, !matches!(call, ApiCall::Get))
            .await?;
        let cookie = headers.get(header::COOKIE).cloned();
        let result = self
            .endpoint
            .request(call, url, headers, Bytes::from_static(form.as_bytes()))
            .await;
        if matches!(result, Err(PveError::Unauthorized))
            && let Some(cookie) = cookie
        {
            return Err(self.authentication.reject_cookie(&cookie).await);
        }
        result
    }
}

impl Endpoint {
    pub(super) fn url(&self, segments: &[&str], query: &[(&str, &str)]) -> Result<Url> {
        if segments.iter().any(|s| {
            s.is_empty()
                || matches!(*s, "." | "..")
                || s.contains(['/', '\\'])
                || s.chars().any(char::is_control)
        }) {
            return Err(PveError::Response);
        }
        let mut url = self.origin.clone();
        url.path_segments_mut()
            .map_err(|_| PveError::Response)?
            .clear()
            .extend(["api2", "json"])
            .extend(segments);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        Ok(url)
    }

    pub(super) async fn open_tls(&self) -> Result<TlsStream<NetworkStream>> {
        let host = self
            .origin
            .host_str()
            .ok_or(PveError::Response)?
            .trim_matches(['[', ']']);
        let port = self
            .origin
            .port_or_known_default()
            .ok_or(PveError::Response)?;
        self.tls
            .connect(host, port, self.timeout, async {
                match &self.route {
                    Route::Direct => TcpStream::connect((host, port))
                        .await
                        .map(NetworkStream::Tcp)
                        .map_err(|_| PveError::Network),
                    Route::Ssh(t) => t
                        .open(host.to_owned(), port)
                        .await
                        .map(NetworkStream::Ssh)
                        .map_err(|(_, m)| PveError::Gateway(m)),
                    Route::Vpn(vpn) => vpn.open(host, port).await.map_err(PveError::Gateway),
                }
            })
            .await
    }

    pub(super) async fn request<T: DeserializeOwned>(
        &self,
        call: ApiCall,
        url: Url,
        headers: HeaderMap,
        form: Bytes,
    ) -> Result<T> {
        let mut builder = Request::builder()
            .uri(&url[Position::BeforePath..])
            .header(
                header::HOST,
                &url[Position::BeforeHost..Position::AfterPort],
            )
            .header(header::ACCEPT, "application/json")
            .header(header::CONNECTION, "close");
        builder
            .headers_mut()
            .ok_or(PveError::Response)?
            .extend(headers);
        let method = if matches!(call, ApiCall::Get) {
            Method::GET
        } else {
            Method::POST
        };
        if method == Method::POST {
            builder = builder.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        }
        let request = builder
            .method(method)
            .body(Full::new(form))
            .map_err(|_| PveError::Response)?;
        let tls = self.open_tls().await?;
        let deadline = tokio::time::Instant::now() + self.timeout;
        let (mut sender, connection) =
            tokio::time::timeout_at(deadline, http1::handshake(TokioIo::new(tls)))
                .await
                .map_err(|_| PveError::Timeout)?
                .map_err(|_| PveError::Network)?;
        let result = tokio::time::timeout_at(deadline, async {
            let response = async move {
                let response = sender
                    .send_request(request)
                    .await
                    .map_err(|_| PveError::Network)?;
                match response.status() {
                    StatusCode::UNAUTHORIZED => return Err(PveError::Unauthorized),
                    StatusCode::FORBIDDEN => return Err(PveError::Forbidden),
                    code if !code.is_success() => return Err(PveError::Http(code.as_u16())),
                    _ => {}
                }
                let bytes = Limited::new(response.into_body(), MAX_JSON)
                    .collect()
                    .await
                    .map_err(|_| PveError::Response)?
                    .to_bytes();
                #[derive(Deserialize)]
                struct Envelope<T> {
                    data: T,
                }
                serde_json::from_slice::<Envelope<T>>(&bytes)
                    .map(|r| r.data)
                    .map_err(|_| PveError::Response)
            };
            tokio::pin!(response);
            tokio::select! {
                result = &mut response => result,
                done = connection => {
                    done.map_err(|_| PveError::Network)?;
                    response.await
                }
            }
        })
        .await
        .unwrap_or(Err(PveError::Timeout));
        if matches!(call, ApiCall::SubmitTask)
            && matches!(
                result,
                Err(PveError::Response
                    | PveError::Timeout
                    | PveError::Network
                    | PveError::Http(500..=599))
            )
        {
            return Err(PveError::Unconfirmed);
        }
        result
    }
}
