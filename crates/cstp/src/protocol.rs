//! Password authentication and establishment of the primary Cisco SSL tunnel.
//! See draft-mavrogiannopoulos-openconnect-04, sections 2.2 and 2.3.
use crate::Lease;
use std::{
    io,
    net::{IpAddr, Ipv4Addr},
    sync::Arc,
    time::Duration,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::{
    TlsConnector,
    client::TlsStream,
    rustls::{self, ClientConfig, RootCertStore, pki_types::ServerName},
};
use url::{Position, Url};
use zeroize::Zeroizing;

mod http;
mod routes;
pub(crate) use routes::Routes;
#[cfg(test)]
mod tests;

const USER_AGENT: &str = "AnyConnect-compatible RustTerm CSTP client";

pub(crate) fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    #[expect(
        deprecated,
        reason = "rustls 0.23 exposes only this explicit ring provider for standalone CSTP"
    )]
    Arc::new(rustls::crypto::ring::default_provider())
}

pub(crate) async fn connect(
    gateway: &Url,
    username: &str,
    password: &str,
) -> io::Result<(TlsStream<TcpStream>, Lease)> {
    let config = tokio::task::spawn_blocking(|| {
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        if roots.is_empty() {
            return Err(invalid("no trusted system certificates for VPN gateway"));
        }
        ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(io::Error::other)
            .map(|builder| builder.with_root_certificates(roots).with_no_client_auth())
    })
    .await
    .map_err(io::Error::other)??;
    connect_with_tls(gateway, username, password, Arc::new(config)).await
}

pub(crate) async fn connect_with_tls(
    gateway: &Url,
    username: &str,
    password: &str,
    config: Arc<ClientConfig>,
) -> io::Result<(TlsStream<TcpStream>, Lease)> {
    if gateway.scheme() != "https"
        || gateway.host().is_none()
        || !gateway.username().is_empty()
        || gateway.password().is_some()
        || gateway.fragment().is_some()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "VPN gateway must be an HTTPS URL without embedded credentials or fragment",
        ));
    }
    let connector = TlsConnector::from(config);
    let token = http::authenticate(gateway, &connector, username, password).await?;
    let mut stream = open_tls(gateway, &connector).await?;
    let authority = &gateway[Position::BeforeHost..Position::AfterPort];
    let request = Zeroizing::new(format!(
        "CONNECT /CSCOSSLC/tunnel HTTP/1.1\r\nHost: {authority}\r\nUser-Agent: {USER_AGENT}\r\nCookie: webvpn={}\r\nX-CSTP-Version: 1\r\nX-CSTP-Address-Type: IPv4\r\nX-CSTP-Base-MTU: 1500\r\nX-CSTP-MTU: 1406\r\n\r\n",
        token.as_str()
    ));
    stream.write_all(request.as_bytes()).await?;
    stream.flush().await?;
    let lease = read_lease(&mut stream).await?;
    Ok((stream, lease))
}

async fn open_tls(gateway: &Url, connector: &TlsConnector) -> io::Result<TlsStream<TcpStream>> {
    let host = gateway
        .host()
        .ok_or_else(|| invalid("missing VPN gateway hostname"))?;
    let hostname = match host {
        url::Host::Domain(name) => name.to_owned(),
        url::Host::Ipv4(ip) => ip.to_string(),
        url::Host::Ipv6(ip) => ip.to_string(),
    };
    let server_name = ServerName::try_from(hostname.clone())
        .map_err(|_| invalid("invalid VPN gateway hostname"))?;
    let socket = TcpStream::connect((
        hostname.as_str(),
        gateway.port_or_known_default().unwrap_or(443),
    ))
    .await?;
    socket.set_nodelay(true)?;
    connector.connect(server_name, socket).await
}

async fn read_lease(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<Lease> {
    // Stop exactly at the HTTP/CSTP boundary: the first packet can share the TLS
    // record containing the CONNECT response. Rustls buffers decrypted records.
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        if bytes.len() == 128 * 1024 {
            return Err(invalid("VPN tunnel response headers too large"));
        }
        bytes.push(stream.read_u8().await?);
    }
    let mut headers = vec![httparse::EMPTY_HEADER; 1024];
    let mut head = httparse::Response::new(&mut headers);
    if !head
        .parse(&bytes)
        .map_err(|_| invalid("malformed VPN tunnel response"))?
        .is_complete()
    {
        return Err(invalid("incomplete VPN tunnel response"));
    }
    match head.code {
        Some(200) => {}
        Some(401 | 403) => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "VPN gateway rejected tunnel credentials",
            ));
        }
        _ => return Err(invalid("VPN gateway rejected CSTP CONNECT")),
    }
    let mut address = None;
    let mut dns = Vec::new();
    let mut mtu = None;
    let mut keepalive = None;
    let mut dpd = None;
    for h in head.headers.iter() {
        if h.name.eq_ignore_ascii_case("X-CSTP-Address") {
            let value = parse_header::<Ipv4Addr>(h.value)?;
            if value.is_unspecified()
                || value.is_broadcast()
                || value.is_multicast()
                || address.replace(value).is_some()
            {
                return Err(invalid("invalid VPN IPv4 address"));
            }
        } else if h.name.eq_ignore_ascii_case("X-CSTP-DNS") {
            if let IpAddr::V4(ip) = parse_header(h.value)?
                && !ip.is_unspecified()
                && !ip.is_broadcast()
                && !ip.is_multicast()
                && !dns.contains(&ip)
            {
                dns.push(ip);
            }
        } else if h.name.eq_ignore_ascii_case("X-CSTP-MTU") {
            let value = parse_header::<u16>(h.value)?;
            if value < 576 {
                return Err(invalid("invalid VPN MTU"));
            }
            mtu = Some(usize::from(value));
        } else if h.name.eq_ignore_ascii_case("X-CSTP-Keepalive") {
            keepalive = interval(h.value)?;
        } else if h.name.eq_ignore_ascii_case("X-CSTP-DPD") {
            dpd = interval(h.value)?;
        } else if h.name.eq_ignore_ascii_case("X-CSTP-Content-Encoding")
            && !h.value.eq_ignore_ascii_case(b"identity")
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "gateway selected unadvertised CSTP compression",
            ));
        }
    }
    Ok(Lease {
        routes: Routes::parse(head.headers)?,
        address: address.ok_or_else(|| invalid("VPN gateway did not assign an IPv4 address"))?,
        mtu: mtu.ok_or_else(|| invalid("VPN gateway did not provide an MTU"))?,
        dns,
        keepalive,
        dpd,
    })
}

fn parse_header<T: std::str::FromStr>(bytes: &[u8]) -> io::Result<T> {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .ok_or_else(|| invalid("invalid VPN network configuration header"))
}

fn interval(bytes: &[u8]) -> io::Result<Option<Duration>> {
    let seconds = parse_header::<u32>(bytes)?;
    Ok((seconds != 0).then_some(Duration::from_secs(u64::from(seconds))))
}
