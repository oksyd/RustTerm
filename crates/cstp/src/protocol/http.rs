use super::{USER_AGENT, invalid, open_tls};
use crate::auth::{self, Login, Reply};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    HeaderMap, Request, Response, StatusCode, body::Incoming, client::conn::http1, header,
};
use hyper_util::rt::TokioIo;
use std::{collections::BTreeMap, io};
use tokio::task::JoinHandle;
use tokio_rustls::TlsConnector;
use url::{Position, Url};
use zeroize::Zeroizing;

struct Http {
    sender: http1::SendRequest<Full<Bytes>>,
    task: JoinHandle<()>,
}

impl Drop for Http {
    fn drop(&mut self) {
        self.task.abort()
    }
}

impl Http {
    async fn open(url: &Url, connector: &TlsConnector) -> io::Result<Self> {
        let tls = open_tls(url, connector).await?;
        let (sender, conn) = http1::handshake(TokioIo::new(tls))
            .await
            .map_err(io::Error::other)?;
        let task = tokio::spawn(async move {
            let _ = conn.await;
        });
        Ok(Self { sender, task })
    }
}

struct Body(Zeroizing<String>);
impl AsRef<[u8]> for Body {
    fn as_ref(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

pub(super) async fn authenticate(
    gateway: &Url,
    connector: &TlsConnector,
    username: &str,
    password: &str,
) -> io::Result<Zeroizing<String>> {
    let mut login = Login::new(username, password);
    let mut url = gateway.clone();
    let mut body = auth::init(gateway)?;
    let mut http = None::<Http>;
    let mut cookies = Cookies::default();
    let mut initializing = true;
    for _ in 0..8 {
        if let Some(c) = http.as_mut()
            && c.sender.ready().await.is_err()
        {
            http = None;
        }
        if http.is_none() {
            http = Some(Http::open(&url, connector).await?);
        }
        let conn = http
            .as_mut()
            .ok_or_else(|| invalid("missing VPN authentication connection"))?;
        let mut req = Request::post(&url[Position::BeforePath..Position::AfterQuery])
            .header(
                header::HOST,
                &url[Position::BeforeHost..Position::AfterPort],
            )
            .header(header::USER_AGENT, USER_AGENT)
            .header(header::ACCEPT, "*/*")
            .header(header::ACCEPT_ENCODING, "identity")
            .header(header::CONTENT_TYPE, "text/xml; charset=utf-8")
            .header("X-Transcend-Version", "1")
            .header("X-Aggregate-Auth", "1");
        let cookie = cookies.header(url.path());
        if !cookie.is_empty() {
            req = req.header(header::COOKIE, cookie.as_str());
        }
        let request = req
            .body(Full::new(Bytes::from_owner(Body(body))))
            .map_err(|_| invalid("invalid VPN authentication request"))?;
        let response = conn
            .sender
            .send_request(request)
            .await
            .map_err(io::Error::other)?;
        let status = response.status();
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "VPN authentication was rejected",
            ));
        }
        cookies.update(&url, response.headers())?;
        if initializing && matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| invalid("missing VPN redirect location"))?;
            url = auth::same_gateway(&url, location)?;
            body = auth::init(&url)?;
            http = None;
            continue;
        }
        if !status.is_success() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("VPN authentication returned HTTP {}", status.as_u16()),
            ));
        }
        let close = response
            .headers()
            .get(header::CONNECTION)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.split(',').any(|s| s.trim().eq_ignore_ascii_case("close")));
        let response = read_body(response).await?;
        if close {
            http = None;
        }
        let xml = std::str::from_utf8(&response)
            .map_err(|_| invalid("invalid VPN authentication XML encoding"))?;
        match login.respond(xml, &url)? {
            Reply::Form { action, body: next } => {
                initializing = false;
                url = action;
                body = next;
            }
            Reply::Complete { token } => {
                let token = token
                    .or_else(|| cookies.get("webvpn", "/CSCOSSLC/tunnel"))
                    .filter(|s| valid_value(s) && !s.is_empty());
                return token
                    .ok_or_else(|| invalid("VPN gateway did not provide a valid session cookie"));
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "too many VPN authentication exchanges",
    ))
}

async fn read_body(response: Response<Incoming>) -> io::Result<Zeroizing<Vec<u8>>> {
    let data = Limited::new(response.into_body(), 512 * 1024)
        .collect()
        .await
        .map_err(|_| invalid("invalid or oversized VPN authentication response"))?;
    Ok(Zeroizing::new(data.to_bytes().to_vec()))
}

// Session cookies are held only for this HTTPS origin. The CONNECT request
// receives just the VPN session token, never the login form's other cookies.
#[derive(Default)]
struct Cookies(BTreeMap<(String, String), Zeroizing<String>>);

fn valid_value(value: &str) -> bool {
    value
        .bytes()
        .all(|b| matches!(b,0x21 | 0x23..=0x2b | 0x2d..=0x3a | 0x3c..=0x5b | 0x5d..=0x7e))
}

impl Cookies {
    fn update(&mut self, url: &Url, headers: &HeaderMap) -> io::Result<()> {
        for value in headers.get_all(header::SET_COOKIE) {
            let raw = value
                .to_str()
                .map_err(|_| invalid("invalid VPN cookie header"))?;
            let mut attrs = raw.split(';');
            let Some((name, val)) = attrs.next().and_then(|p| p.split_once('=')) else {
                continue;
            };
            if !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
                || name.is_empty()
            {
                continue;
            }
            let val = val.trim().trim_matches('"');
            if !valid_value(val) {
                return Err(invalid("invalid VPN cookie value"));
            }
            let mut path = url
                .path()
                .rsplit_once('/')
                .map(|(dir, _)| dir)
                .filter(|s| !s.is_empty())
                .unwrap_or("/");
            let mut expired = val.is_empty();
            for attr in attrs {
                if let Some((key, value)) = attr.trim().split_once('=') {
                    if key.eq_ignore_ascii_case("path") && value.starts_with('/') {
                        path = value;
                    }
                    if key.eq_ignore_ascii_case("max-age")
                        && value.parse::<i64>().is_ok_and(|n| n <= 0)
                    {
                        expired = true;
                    }
                }
            }
            let key = (name.to_owned(), path.to_owned());
            if expired {
                self.0.remove(&key);
            } else {
                self.0.insert(key, Zeroizing::new(val.to_owned()));
            }
        }
        if self.0.len() > 64 {
            return Err(invalid("too many VPN authentication cookies"));
        }
        Ok(())
    }

    fn matches(path: &str, scope: &str) -> bool {
        path == scope
            || path
                .strip_prefix(scope)
                .is_some_and(|suffix| scope.ends_with('/') || suffix.starts_with('/'))
    }

    fn header(&self, path: &str) -> Zeroizing<String> {
        let mut out = Zeroizing::new(String::new());
        for ((name, scope), value) in &self.0 {
            if !Self::matches(path, scope) {
                continue;
            }
            if !out.is_empty() {
                out.push_str("; ");
            }
            out.push_str(name);
            out.push('=');
            out.push_str(value);
        }
        out
    }

    fn get(&self, name: &str, path: &str) -> Option<Zeroizing<String>> {
        self.0
            .iter()
            .filter(|((n, p), _)| n == name && Self::matches(path, p))
            .max_by_key(|((_, p), _)| p.len())
            .map(|(_, value)| value.clone())
    }
}
