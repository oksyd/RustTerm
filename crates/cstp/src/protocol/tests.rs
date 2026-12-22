use super::*;
use rcgen::{CertifiedKey, generate_simple_self_signed};
use std::{net::Ipv4Addr, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::{
    TlsAcceptor,
    rustls::{RootCertStore, ServerConfig, pki_types::PrivatePkcs8KeyDer},
};

async fn request(stream: &mut (impl AsyncRead + Unpin)) -> (String, String) {
    let mut buf = Vec::new();
    while !buf.ends_with(b"\r\n\r\n") {
        buf.push(stream.read_u8().await.unwrap());
        assert!(buf.len() < 65536);
    }
    let header = String::from_utf8(buf).unwrap();
    let len = header
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().unwrap())
        })
        .unwrap_or(0);
    let mut body = vec![0; len];
    stream.read_exact(&mut body).await.unwrap();
    (header, String::from_utf8(body).unwrap())
}

const DEVICE_ID: [u8; 16] = 0x0123456789abcdef0011223344556677_u128.to_be_bytes();
const DEVICE_ID_TEXT: &str = "0123456789abcdef0011223344556677";

fn assert_device_id(xml: &str, expected: Option<&str>) {
    let doc = roxmltree::Document::parse(xml).unwrap();
    let device = doc
        .root_element()
        .children()
        .find(|node| node.has_tag_name("device-id"))
        .unwrap();
    assert_eq!(device.attribute("unique-id-global"), expected);
    assert_eq!(
        device.text(),
        Some(if cfg!(windows) { "win" } else { "linux-64" })
    );
}

fn tls_pair() -> (Arc<ClientConfig>, TlsAcceptor) {
    let CertifiedKey { cert, signing_key } =
        generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let cert = cert.der().clone();
    let key = PrivatePkcs8KeyDer::from(signing_key.serialize_der());
    let provider = provider();
    let server = ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], key.into())
        .unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(cert).unwrap();
    let client = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    (Arc::new(client), TlsAcceptor::from(Arc::new(server)))
}

#[tokio::test]
async fn password_gateway_carries_tcp_and_accepts_a_frame_with_the_connect_response() {
    tokio::time::timeout(Duration::from_secs(5), password_gateway_session())
        .await
        .unwrap();
}

async fn password_gateway_session() {
    let (trust, acceptor) = tls_pair();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let gateway: Url = format!(
        "https://localhost:{}/staff",
        listener.local_addr().unwrap().port()
    )
    .parse()
    .unwrap();
    let (probed, probe_reply) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let mut tls = acceptor
            .accept(listener.accept().await.unwrap().0)
            .await
            .unwrap();
        let (headers, init) = request(&mut tls).await;
        assert!(headers.starts_with("POST /staff HTTP/1.1"));
        assert!(init.contains("type=\"init\""));
        assert_device_id(&init, Some(DEVICE_ID_TEXT));
        let body = r#"<?xml version="1.0"?><!DOCTYPE config-auth SYSTEM "config-auth.dtd"><config-auth type="auth-request"><opaque><ticket>relay</ticket></opaque><auth id="main"><form method="post" action="/login"><input name="username" type="text"/><input name="password" type="password"/></form></auth></config-auth>"#;
        tls.write_all(format!("HTTP/1.1 200 OK\r\nSet-Cookie: webvpncontext=round1; Secure; Path=/\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",body.len()).as_bytes()).await.unwrap();
        let (headers, reply) = request(&mut tls).await;
        assert!(headers.starts_with("POST /login HTTP/1.1"));
        assert!(headers.contains("webvpncontext=round1"));
        assert_device_id(&reply, Some(DEVICE_ID_TEXT));
        assert!(reply.contains("<username>u&amp;v</username>"));
        assert!(reply.contains("<password>p&lt;q</password>"));
        assert!(reply.contains("<opaque><ticket>relay</ticket></opaque>"));
        let complete = r#"<config-auth type="complete"><session-token>test-session</session-token><auth id="success"/></config-auth>"#;
        tls.write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{complete}",
                complete.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        tls.shutdown().await.unwrap();
        let mut tunnel = acceptor
            .accept(listener.accept().await.unwrap().0)
            .await
            .unwrap();
        let (headers, _) = request(&mut tunnel).await;
        assert!(headers.starts_with("CONNECT /CSCOSSLC/tunnel HTTP/1.1"));
        assert!(headers.contains("webvpn=test-session"));
        assert!(
            headers
                .to_ascii_lowercase()
                .contains("x-cstp-address-type: ipv4\r\n")
        );
        let bytes = b"HTTP/1.1 200 CONNECTED\r\nX-CSTP-Address: 10.0.0.2\r\nX-CSTP-Split-Exclude: 10.99.0.0/16\r\nX-CSTP-Netmask: 255.255.255.255\r\nX-CSTP-MTU: 1350\r\nX-CSTP-DNS: 10.0.0.2\r\nX-CSTP-DPD: 45\r\n\r\nSTF\x01\x00\x03\x03\x00abc";
        tunnel.write_all(bytes).await.unwrap();
        tunnel.flush().await.unwrap();
        assert_eq!(
            crate::wire::read(&mut tunnel).await.unwrap(),
            (4, b"abc".to_vec())
        );
        probed.send(()).unwrap();
        crate::stack::tests::serve_peer(tunnel, 22).await;
    });
    let session = crate::Login::new("u&v", "p<q")
        .with_device_id(DEVICE_ID)
        .connect_with_tls(&gateway, trust)
        .await
        .unwrap();
    probe_reply.await.unwrap();
    assert_eq!(
        session
            .open_tcp("10.99.0.1", 22)
            .await
            .err()
            .unwrap()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
    let mut stream = session.open_tcp("10.0.1.1", 22).await.unwrap();
    stream.write_all(b"ssh request").await.unwrap();
    stream.shutdown().await.unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).await.unwrap();
    assert_eq!(reply, b"remote reply");
    drop(stream);
    drop(session);
    server.await.unwrap();
}

#[test]
fn password_is_sent_once_and_only_on_a_same_origin_password_form() {
    use crate::auth::{Login, Reply};
    let gateway = Url::parse("https://example.invalid/staff").unwrap();
    let form = |path: &str, fields: &str| {
        format!(
            r#"<config-auth type="auth-request"><auth><form action="{path}" method="post">{fields}</form></auth></config-auth>"#
        )
    };
    let username = r#"<input name="username" type="text"/>"#;
    let password = r#"<input name="password" type="password"/>"#;
    let mut login = Login::new("alice", "secret");
    assert_device_id(&login.init(&gateway).unwrap(), None);
    assert!(
        matches!(login.respond(&form("/first",username),&gateway),Ok(Reply::Form {body,..}) if !body.contains("secret"))
    );
    let combined = format!("{username}{password}");
    assert!(
        matches!(login.respond(&form("/next",&combined),&gateway),Ok(Reply::Form {body,..}) if body.contains("<password>secret</password>"))
    );
    assert!(login.respond(&form("/mfa", password), &gateway).is_err());

    for (action, fields) in [
        ("//other.invalid/login", password),
        ("http://example.invalid/login", password),
        (
            "/extra",
            r#"<input name="secondary_password" type="password"/>"#,
        ),
        ("/extra", r#"<input name="sso-token" type="sso"/>"#),
    ] {
        assert!(
            Login::new("alice", "secret")
                .respond(&form(action, fields), &gateway)
                .is_err()
        );
    }
}

#[tokio::test]
async fn certificate_from_another_authority_stops_before_the_first_request() {
    let (wrong_trust, _) = tls_pair();
    let (_, acceptor) = tls_pair();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let gateway = Url::parse(&format!(
        "https://localhost:{}",
        listener.local_addr().unwrap().port()
    ))
    .unwrap();
    let server = tokio::spawn(async move {
        assert!(
            acceptor
                .accept(listener.accept().await.unwrap().0)
                .await
                .is_err()
        );
    });
    assert!(
        crate::Session::connect_with_tls(&gateway, "user", "pass", wrong_trust)
            .await
            .is_err()
    );
    server.await.unwrap();
}

#[tokio::test]
async fn initial_redirect_can_select_a_group_on_the_same_gateway() {
    let (trust, acceptor) = tls_pair();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let gateway = Url::parse(&format!(
        "https://localhost:{}",
        listener.local_addr().unwrap().port()
    ))
    .unwrap();
    let server = tokio::spawn(async move {
        let mut tls = acceptor
            .accept(listener.accept().await.unwrap().0)
            .await
            .unwrap();
        let (_, init) = request(&mut tls).await;
        assert_device_id(&init, Some(DEVICE_ID_TEXT));
        tls.write_all(b"HTTP/1.1 302 Found\r\nLocation: /staff\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
        tls.shutdown().await.unwrap();
        let mut tls = acceptor
            .accept(listener.accept().await.unwrap().0)
            .await
            .unwrap();
        let (head, body) = request(&mut tls).await;
        assert!(head.starts_with("POST /staff "));
        assert!(body.contains("/staff</group-access>"));
        assert_device_id(&body, Some(DEVICE_ID_TEXT));
        let complete = r#"<config-auth type="complete"><auth id="success"/></config-auth>"#;
        tls.write_all(format!("HTTP/1.1 200 OK\r\nSet-Cookie: webvpn=from-cookie; Secure; Path=/\r\nContent-Length: {}\r\n\r\n{complete}",complete.len()).as_bytes()).await.unwrap();
    });
    let actual = http::authenticate(
        &gateway,
        &TlsConnector::from(trust),
        crate::Login::new("user", "pass").with_device_id(DEVICE_ID),
    )
    .await
    .unwrap();
    assert_eq!(actual.as_str(), "from-cookie");
    server.await.unwrap();
}

#[tokio::test]
async fn rejected_connect_reports_http_status_without_gateway_content() {
    use io::ErrorKind::{InvalidData, PermissionDenied};
    for (status, kind) in [
        (400, InvalidData),
        (401, PermissionDenied),
        (403, PermissionDenied),
        (503, InvalidData),
    ] {
        let response = format!(
            "HTTP/1.1 {status} private-reason\r\nSet-Cookie: webvpn=private-cookie\r\n\r\nprivate-body"
        );
        let error = read_lease(&mut response.as_bytes())
            .await
            .err()
            .expect("gateway rejection");
        assert_eq!(error.kind(), kind);
        assert_eq!(
            error
                .get_ref()
                .and_then(|e| e.downcast_ref::<crate::TunnelRejected>())
                .map(|e| e.status),
            Some(status)
        );
        assert_eq!(
            error.to_string(),
            format!("VPN gateway rejected CSTP CONNECT (HTTP {status})")
        );
    }
}

#[tokio::test]
async fn invalid_lease_or_unadvertised_compression_refuses_the_tunnel() {
    for headers in [
        "X-CSTP-MTU: 1406",
        "X-CSTP-MTU: 255\r\nX-CSTP-Address: 10.1.2.3",
        "X-CSTP-MTU: 1406\r\nX-CSTP-Address: 255.255.255.255",
        "X-CSTP-MTU: 1406\r\nX-CSTP-Address: 10.1.2.3\r\nX-CSTP-Content-Encoding: deflate",
    ] {
        let head = format!("HTTP/1.1 200 Connected\r\n{headers}\r\n\r\n");
        assert!(read_lease(&mut head.as_bytes()).await.is_err());
    }
}

#[tokio::test]
async fn split_routes_accept_cidr_or_netmask_and_exclusions_take_precedence() {
    let policy = "X-CSTP-Split-Include: 10.0.0.0/8\r\nX-CSTP-Split-Include: 192.0.2.3/255.255.255.255\r\nX-CSTP-Split-Exclude: 10.9.0.0/255.255.0.0";
    let head = format!(
        "HTTP/1.1 200 Connected\r\nX-CSTP-Address: 10.0.0.1\r\nX-CSTP-MTU: 1406\r\n{policy}\r\n\r\n"
    );
    let lease = read_lease(&mut head.as_bytes()).await.unwrap();
    for (address, allowed) in [
        ("10.255.0.1", true),
        ("10.9.0.1", false),
        ("192.0.2.3", true),
        ("192.0.2.4", false),
    ] {
        assert_eq!(
            lease.routes.allows(address.parse().unwrap()),
            allowed,
            "{address}"
        );
    }
    for (network, ok) in [
        ("0.0.0.0/0.0.0.0", true),
        ("10.0.0.1/255.0.255.0", false),
        ("10.0.0.1/999", false),
        ("example.invalid", false),
    ] {
        let head = format!(
            "HTTP/1.1 200 Connected\r\nX-CSTP-Address: 10.0.0.1\r\nX-CSTP-MTU: 1406\r\nX-CSTP-Split-Include: {network}\r\n\r\n"
        );
        assert_eq!(
            read_lease(&mut head.as_bytes()).await.is_ok(),
            ok,
            "{network}"
        );
    }
}

#[test]
fn additional_authentication_and_dynamic_route_requirements_stop_login() {
    use crate::auth::Login;
    let gateway = Url::parse("https://example.invalid/").unwrap();
    for xml in [
        r#"<config-auth type="complete"><session-token>test</session-token><custom-attr><dynamic-split-include-domains><![CDATA[example.invalid]]></dynamic-split-include-domains></custom-attr></config-auth>"#,
        r#"<config-auth type="auth-request"><host-scan><host-scan-ticket>test</host-scan-ticket></host-scan><auth><form><input name="password" type="password"/></form></auth></config-auth>"#,
        r#"<config-auth type="auth-request"><auth id="challenge"><form><input name="password" type="password"/></form></auth></config-auth>"#,
    ] {
        assert!(Login::new("user", "pass").respond(xml, &gateway).is_err());
    }
}

#[test]
fn group_selection_only_submits_fields_enabled_by_the_gateway() {
    use crate::auth::{Login, Reply};
    let gateway = Url::parse("https://example.invalid/staff").unwrap();
    let prompt = r#"<config-auth type="auth-request"><auth id="main"><form>
      <input name="secondary_password" type="password" second-auth="1"/>
      <input name="password" type="password"/><input type="submit"/>
      <select name="group_list"><option value="guest">Guest</option><option selected="true" value="staff">Staff</option></select>
    </form></auth></config-auth>"#;
    let reply = Login::new("user", "secret")
        .respond(prompt, &gateway)
        .unwrap();
    assert!(
        matches!(reply, Reply::Form {body,..} if body.contains("<group-select>staff</group-select>") && body.contains("<password>secret</password>") && !body.contains("secondary_password"))
    );
    let requires_otp = prompt.replace("selected=\"true\"", "selected=\"true\" second-auth=\"1\"");
    assert!(
        Login::new("user", "secret")
            .respond(&requires_otp, &gateway)
            .is_err()
    );
    let ambiguous = prompt.replace("selected=\"true\"", "");
    assert!(
        Login::new("user", "secret")
            .respond(&ambiguous, &gateway)
            .is_err()
    );
}
