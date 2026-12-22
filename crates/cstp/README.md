# cstp

[![crates.io version](https://img.shields.io/crates/v/cstp)](https://crates.io/crates/cstp)
[![Rust 1.100.0+](https://img.shields.io/badge/rust-1.100.0%2B-orange.svg)](Cargo.toml)
[![Apache-2.0 license](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](LICENSE)

A Rust client for the TLS tunnel used by Cisco AnyConnect-compatible VPN gateways. Each session provides asynchronous TCP streams over a userspace IPv4 stack. The session owns its network interface, routes and resolver in process memory and runs with ordinary user permissions.

```rust
use cstp::{Session, Stream};
use std::io;
use url::Url;

async fn connect_ssh(gateway: &Url, username: &str, password: &str) -> io::Result<Stream> {
    let session = Session::connect(gateway, username, password).await?;
    session.open_tcp("build.example.internal", 22).await
}
```

Keep the session to open additional streams over the same tunnel. Each stream implements Tokio’s `AsyncRead` and `AsyncWrite` and keeps its session alive. Use an HTTPS gateway URL, including the group path when applicable. By default, the client verifies the gateway’s hostname against the system trust roots. `Session::connect_with_tls` accepts a rustls configuration for applications that manage their own trust roots.

For gateways that reuse device leases, call `Login::new(username, password).with_device_id(id).connect(gateway)`. Supply a stable 16-byte identifier scoped to the gateway. The library leaves storage to the caller and omits the identifier by default.

## Protocol coverage

- XML username and password authentication, including separate login forms, same-origin group URLs and gateway-selected groups.
- CSTP over TLS, gateway-assigned IPv4 addresses, MTU, keepalives and dead peer detection.
- Static IPv4 split-includes and split-excludes. Excluded destinations return an error. Destination hostnames use the gateway’s DNS servers inside the tunnel.

This client targets password-authenticated TCP connections. Interactive MFA, browser SAML, endpoint posture assessment, DTLS, IPv6 destinations, compression and dynamic domain-based split routing are outside this implementation. Gateway compatibility is tested with a local TLS gateway and TCP peer. See the [OpenConnect protocol description](https://datatracker.ietf.org/doc/html/draft-mavrogiannopoulos-openconnect-04).
