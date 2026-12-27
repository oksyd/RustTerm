//! One transport per CONNECT. Only the proxy endpoint is resolved locally.
mod http;
mod socks5;

use super::stream::NetworkStream;
use crate::{
    config::{ProxyGateway, ProxyProtocol, Secret, known_hosts::normalize_host},
    connection_progress::Step,
    i18n::{messages as key, tr},
};
use tokio::net::TcpStream;

struct Target {
    host: String,
    port: u16,
}

pub(super) async fn connect(
    proxy: &ProxyGateway,
    password: Option<&Secret>,
    host: &str,
    port: u16,
) -> Result<NetworkStream, String> {
    let (endpoint, proxy_port) = proxy.address().map_err(|e| e.to_string())?;
    let auth = match password {
        Some(secret) => {
            proxy
                .validate_password(secret.expose())
                .map_err(|e| e.to_string())?;
            Some((proxy.username.as_str(), secret.expose()))
        }
        None if proxy.requires_credential() => {
            return Err(tr(key::CONNECTIONS_PROXY_ENTER_PASSWORD).into());
        }
        None => None,
    };
    let target = Target {
        host: normalize_host(host).map_err(|e| e.to_string())?,
        port,
    };
    if port == 0 {
        return Err(tr(key::CONNECTIONS_PROXY_TEST_TARGET).into());
    }
    let stream = TcpStream::connect((endpoint.as_str(), proxy_port))
        .await
        .map_err(|e| crate::trf!(key::PROXY_TRANSPORT, reason = e.to_string()))?;
    let _ = stream.set_nodelay(true);
    match proxy.protocol {
        ProxyProtocol::Socks5 => socks5::connect(stream, &target, auth).await,
        ProxyProtocol::Http => http::connect(stream, &target, auth).await,
        ProxyProtocol::Https => {
            let tls = http::secure(stream, endpoint).await?;
            http::connect(tls, &target, auth).await
        }
    }
}

fn invalid_response() -> String {
    tr(key::PROXY_RESPONSE).into()
}

fn target_failure(message: String) -> String {
    Step::Proxy.passed();
    Step::Destination.begin();
    message
}
