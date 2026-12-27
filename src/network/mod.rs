//! Shared transports. Protocol clients own authentication and session lifetimes.
//! A live SSH tunnel is a channel handle, independent of the terminal actor.
pub(crate) mod http;
mod proxy;
mod route;
mod stream;
pub(crate) mod tunnel;
mod vpn;
pub(crate) mod wireguard;

pub(crate) use route::{NetworkRoute, OpenError, Prepared, Route};
pub(crate) use stream::NetworkStream;
pub(crate) use tunnel::TunnelConnector;
pub use vpn::VpnRoute;

/// Failure categories shared by live connections and session state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureKind {
    Spawn,
    Read,
    Write,
    Resize,
    Process,
    Backpressure,
    Dns,
    Network,
    Timeout,
    Authentication,
    HostKeyMismatch,
    HostKeyRejected,
    KnownHosts,
    PrivateKey,
    RemoteClosed,
    ShellIntegrationRefused,
    Protocol,
}
