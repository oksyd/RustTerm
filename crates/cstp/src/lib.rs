#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

mod auth;
mod protocol;
mod stack;
mod wire;

use std::{io, net::Ipv4Addr, sync::Arc, time::Duration};
use tokio_rustls::rustls::ClientConfig;
use url::Url;

pub use stack::{Session, Stream};

struct Lease {
    routes: protocol::Routes,
    address: Ipv4Addr,
    mtu: usize,
    dns: Vec<Ipv4Addr>,
    keepalive: Option<Duration>,
    dpd: Option<Duration>,
}

impl Session {
    /// Authenticate with a username and password and verify the gateway using system trust roots.
    pub async fn connect(gateway: &Url, username: &str, password: &str) -> io::Result<Self> {
        let (tls, lease) = protocol::connect(gateway, username, password).await?;
        Self::start(tls, lease)
    }

    /// Authenticate using a caller-supplied TLS trust configuration (for example, a private CA).
    pub async fn connect_with_tls(
        gateway: &Url,
        username: &str,
        password: &str,
        config: Arc<ClientConfig>,
    ) -> io::Result<Self> {
        let (tls, lease) = protocol::connect_with_tls(gateway, username, password, config).await?;
        Self::start(tls, lease)
    }
}
