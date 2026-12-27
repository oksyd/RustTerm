//! RFC 9110 §9.3.6. Keep the upgraded connection, including any bytes hyper
//! already read beyond the successful CONNECT response.
use super::{NetworkStream, Target, invalid_response, key, target_failure, tr};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use http_body_util::Empty;
use hyper::{
    Request, StatusCode,
    body::Bytes,
    client::conn::http1,
    header::{HOST, HeaderValue, PROXY_AUTHORIZATION},
};
use hyper_util::rt::TokioIo;
use rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
use std::sync::Arc;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    sync::OnceCell,
};
use tokio_rustls::{TlsConnector, client::TlsStream};
use zeroize::Zeroizing;

pub(super) async fn secure(
    stream: TcpStream,
    host: String,
) -> Result<TlsStream<TcpStream>, String> {
    static TLS: OnceCell<TlsConnector> = OnceCell::const_new();
    let connector = TLS
        .get_or_try_init(|| async {
            let mut roots = RootCertStore::empty();
            let certs = tokio::task::spawn_blocking(rustls_native_certs::load_native_certs)
                .await
                .map_err(|_| tr(key::PROXY_TLS))?;
            roots.add_parsable_certificates(certs.certs);
            connector(roots)
        })
        .await?;
    secure_with(stream, host, connector).await
}

fn connector(roots: RootCertStore) -> Result<TlsConnector, String> {
    let config = ClientConfig::builder_with_provider(crate::tls_provider())
        .with_safe_default_protocol_versions()
        .map_err(|_| tr(key::PROXY_TLS))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(config)))
}

async fn secure_with(
    stream: TcpStream,
    host: String,
    connector: &TlsConnector,
) -> Result<TlsStream<TcpStream>, String> {
    let name = ServerName::try_from(host).map_err(|_| tr(key::PROXY_INVALID_ENDPOINT))?;
    connector
        .connect(name, stream)
        .await
        .map_err(|_| tr(key::PROXY_TLS).into())
}

pub(super) async fn connect(
    stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
    target: &Target,
    auth: Option<(&str, &str)>,
) -> Result<NetworkStream, String> {
    let authority = crate::config::ssh::endpoint(&target.host, target.port);
    let mut request = Request::connect(&authority)
        .header(HOST, &authority)
        .body(Empty::<Bytes>::new())
        .map_err(|_| tr(key::CONNECTIONS_PROXY_TEST_TARGET))?;
    if let Some((username, password)) = auth {
        let pair = Zeroizing::new(format!("{username}:{password}"));
        let mut value = Zeroizing::new(String::from("Basic "));
        STANDARD.encode_string(pair.as_bytes(), &mut value);
        let mut header =
            HeaderValue::from_str(&value).map_err(|_| tr(key::PROXY_INVALID_PASSWORD))?;
        header.set_sensitive(true);
        request.headers_mut().insert(PROXY_AUTHORIZATION, header);
    }
    let (mut sender, connection) = http1::Builder::new()
        .max_buf_size(32 * 1024)
        .handshake(TokioIo::new(stream))
        .await
        .map_err(|_| invalid_response())?;
    let response = async {
        let response = sender
            .send_request(request)
            .await
            .map_err(|_| invalid_response())?;
        let status = response.status();
        if !status.is_success() {
            return Err(rejection(status));
        }
        hyper::upgrade::on(response)
            .await
            .map_err(|_| invalid_response())
    };
    let ((), tunnel) = tokio::try_join!(
        async {
            connection
                .with_upgrades()
                .await
                .map_err(|_| invalid_response())
        },
        response
    )?;
    Ok(NetworkStream::HttpConnect(sync_wrapper::SyncWrapper::new(
        TokioIo::new(tunnel),
    )))
}

fn rejection(status: StatusCode) -> String {
    let message = crate::trf!(key::PROXY_HTTP_STATUS, status = status.as_u16());
    match status.as_u16() {
        403 | 502 | 504 => target_failure(message),
        _ => message,
    }
}

#[cfg(test)]
mod tests;
