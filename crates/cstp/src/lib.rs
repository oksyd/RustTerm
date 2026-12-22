#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

mod auth;
mod protocol;
mod stack;
mod wire;

use std::{io, net::Ipv4Addr, sync::Arc, time::Duration};
use tokio_rustls::rustls::ClientConfig;
use url::Url;

pub use auth::Login;
pub use stack::{Session, Stream};

/// A gateway response that rejected the CSTP tunnel after login.
#[derive(Debug)]
pub struct TunnelRejected {
    /// HTTP response status. Gateway-supplied text and headers are not retained.
    pub status: u16,
}

impl std::fmt::Display for TunnelRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "VPN gateway rejected CSTP CONNECT (HTTP {})",
            self.status
        )
    }
}

impl std::error::Error for TunnelRejected {}

struct Lease {
    routes: protocol::Routes,
    address: Ipv4Addr,
    mtu: usize,
    dns: Vec<Ipv4Addr>,
    keepalive: Option<Duration>,
    dpd: Option<Duration>,
}

impl Login<'_> {
    /// Open a session using the system trust roots.
    pub async fn connect(self, gateway: &Url) -> io::Result<Session> {
        self.connect_with_tls(gateway, protocol::system_config().await?)
            .await
    }

    /// Open a session using a caller-supplied TLS trust configuration.
    pub async fn connect_with_tls(
        self,
        gateway: &Url,
        config: Arc<ClientConfig>,
    ) -> io::Result<Session> {
        let (tls, lease) = protocol::connect_with_tls(gateway, self, config).await?;
        Session::start(tls, lease)
    }
}

impl Session {
    /// Authenticate with a username and password and verify the gateway using system trust roots.
    pub async fn connect(gateway: &Url, username: &str, password: &str) -> io::Result<Self> {
        Login::new(username, password).connect(gateway).await
    }

    /// Authenticate using a caller-supplied TLS trust configuration (for example, a private CA).
    pub async fn connect_with_tls(
        gateway: &Url,
        username: &str,
        password: &str,
        config: Arc<ClientConfig>,
    ) -> io::Result<Self> {
        Login::new(username, password)
            .connect_with_tls(gateway, config)
            .await
    }
}
