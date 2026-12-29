use super::*;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};

type Script = Vec<(&'static str, &'static str, &'static str)>;

pub(super) async fn endpoint() -> (PveConfig, TcpListener, tokio_rustls::TlsAcceptor) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let endpoint = format!("https://{}", listener.local_addr().unwrap());
    let config = PveConfig {
        endpoint,
        auth: crate::config::PveAuth::ApiToken("operator@pve!desk".into()),
        ca_file: Some("tests/fixtures/elasticsearch/ca.pem".into()),
        timeout_secs: 3,
        ..Default::default()
    };
    (config, listener, acceptor_for_leaf(fixture_leaf()))
}

fn fixture_leaf() -> CertificateDer<'static> {
    CertificateDer::from_pem_slice(include_bytes!(
        "../../tests/fixtures/elasticsearch/server.pem"
    ))
    .unwrap()
}

fn acceptor_for_leaf(leaf: CertificateDer<'static>) -> tokio_rustls::TlsAcceptor {
    let server = rustls::ServerConfig::builder_with_provider(crate::tls_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf],
            PrivateKeyDer::from_pem_slice(include_bytes!(
                "../../tests/fixtures/elasticsearch/server-key.pem"
            ))
            .unwrap(),
        )
        .unwrap();
    tokio_rustls::TlsAcceptor::from(Arc::new(server))
}

async fn read_request(
    stream: &mut BufReader<tokio_rustls::server::TlsStream<tokio::net::TcpStream>>,
    request: &str,
    form: &str,
) {
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert_ne!(stream.read_line(&mut headers).await.unwrap(), 0);
    }
    assert_eq!(
        headers.lines().next().unwrap(),
        format!("{request} HTTP/1.1")
    );
    assert!(headers.lines().any(|line| {
        line.eq_ignore_ascii_case("authorization: PVEAPIToken=operator@pve!desk=sample")
    }));
    let mut body = vec![0; form.len()];
    stream.read_exact(&mut body).await.unwrap();
    assert_eq!(body, form.as_bytes());
}

async fn respond(listener: &TcpListener, acceptor: &tokio_rustls::TlsAcceptor, script: Script) {
    for (request, form, response) in script {
        let (socket, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(acceptor.accept(socket).await.unwrap());
        read_request(&mut stream, request, form).await;
        let body = format!(r#"{{"data":{response}}}"#);
        stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        stream.shutdown().await.unwrap();
    }
}

async fn api(script: Script) -> (PveConfig, tokio::task::JoinHandle<()>) {
    let (config, listener, acceptor) = endpoint().await;
    (
        config,
        tokio::spawn(async move { respond(&listener, &acceptor, script).await }),
    )
}

#[tokio::test]
async fn inventory_permissions_and_graceful_shutdown_use_the_authenticated_pve_task() {
    let (config, server) = api(vec![
        ("GET /api2/json/version","",r#"{"version":"9.1.0"}"#),
        ("GET /api2/json/cluster/resources?type=vm","",r#"[
                {"type":"lxc","vmid":103,"maxcpu":0.5},
                {"type":"qemu","vmid":102,"template":1},
                {"type":"qemu","vmid":104,"template":true},
                {"type":"qemu","vmid":101,"node":"alpha","name":"guest","status":"running","maxcpu":4,"maxmem":4096}
            ]"#),
        ("GET /api2/json/access/permissions?path=%2Fvms%2F101","",r#"{"/vms/101":{"VM.PowerMgmt":0}}"#),
        ("POST /api2/json/nodes/alpha/qemu/101/status/shutdown","forceStop=0",r#""UPID:alpha:1:2:3:qmshutdown:101:operator@pve!desk:""#),
        ("GET /api2/json/nodes/alpha/tasks/UPID:alpha:1:2:3:qmshutdown:101:operator@pve!desk:/status","",r#"{"status":"stopped","exitstatus":"OK"}"#),
        ("GET /api2/json/nodes/alpha/qemu/101/status/current","",r#"{"status":"stopped"}"#),
    ]).await;
    let client = PveClient::connect(config, Secret::new("sample".into()), None)
        .await
        .unwrap();
    assert_eq!(client.server_version(), "9.1.0");
    let guests = client.vms().await.unwrap();
    let [vm] = guests.as_slice() else {
        panic!("expected one QEMU guest")
    };
    assert_eq!(
        (vm.id, vm.name.as_str(), vm.max_memory, vm.status),
        (101, "guest", 4096, VmStatus::Running)
    );
    let rights = client.permissions(vm).await.unwrap();
    assert!(rights.power && !rights.console);
    client.power(vm, PowerAction::Shutdown).await.unwrap();
    server.await.unwrap();
}

pub(super) fn sample_vm() -> Vm {
    Vm {
        id: 101,
        node: "alpha".into(),
        name: "guest".into(),
        status: VmStatus::Running,
        cpus: 2,
        max_memory: 4096,
    }
}

#[tokio::test]
async fn unnamed_inventory_guests_use_their_own_id_in_titles() {
    let (config, server) = api(vec![
        ("GET /api2/json/version", "", r#"{"version":"9.1"}"#),
        (
            "GET /api2/json/cluster/resources?type=vm",
            "",
            r#"[
            {"type":"qemu","vmid":101,"node":"alpha","name":"  "},
            {"type":"qemu","vmid":102,"node":"alpha"},
            {"type":"qemu","vmid":103,"node":"alpha","name":null},
            {"type":"qemu","vmid":104,"node":"alpha","name":" build-one "}
        ]"#,
        ),
    ])
    .await;
    let client = PveClient::connect(config, Secret::new("sample".into()), None)
        .await
        .unwrap();
    let guests = client.vms().await.unwrap();
    let labels: Vec<_> = guests
        .iter()
        .map(|vm| (vm.display_name(), vm.label_with_id()))
        .collect();
    let expected = [
        ("VM 101", "VM 101"),
        ("VM 102", "VM 102"),
        ("VM 103", "VM 103"),
        ("build-one", "build-one (VM 104)"),
    ]
    .map(|(name, label)| (name.to_owned(), label.to_owned()));
    assert_eq!(labels, expected);
    server.await.unwrap();
}

#[tokio::test]
async fn guests_that_reject_shutdown_report_the_task_error_without_forcing_a_stop() {
    let (config, server)=api(vec![
        ("GET /api2/json/version", "", r#"{"version":"9.1"}"#),
        ("POST /api2/json/nodes/alpha/qemu/101/status/shutdown","forceStop=0", r#""UPID:alpha:1:2:3:qmshutdown:101:operator@pve!desk:""#),
        ("GET /api2/json/nodes/alpha/tasks/UPID:alpha:1:2:3:qmshutdown:101:operator@pve!desk:/status","", r#"{"status":"running"}"#),
        ("GET /api2/json/nodes/alpha/tasks/UPID:alpha:1:2:3:qmshutdown:101:operator@pve!desk:/status","", r#"{"status":"stopped","exitstatus":"guest shutdown timed out"}"#),
    ]).await;
    let client = PveClient::connect(config, Secret::new("sample".into()), None)
        .await
        .unwrap();
    assert!(
        matches!(client.power(&sample_vm(),PowerAction::Shutdown).await,Err(PveError::Task(message)) if message == "guest shutdown timed out")
    );
    server.await.unwrap();
}

#[tokio::test]
async fn a_wrong_tls_name_blocks_credentials_and_redirects_remain_on_the_original_endpoint() {
    for valid_name in [false, true] {
        let (mut config, listener, acceptor) = endpoint().await;
        if !valid_name {
            config.endpoint = config.endpoint.replace("127.0.0.1", "localhost");
        }
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let socket = acceptor.accept(socket).await;
            if !valid_name {
                assert!(socket.is_err());
                return;
            }
            let mut socket = BufReader::new(socket.unwrap());
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert_ne!(socket.read_line(&mut headers).await.unwrap(), 0);
            }
            socket.write_all(b"HTTP/1.1 302 Found\r\nLocation: https://unrelated.invalid/api2/json/version\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
        });
        let result = PveClient::connect(config, Secret::new("sample".into()), None).await;
        if valid_name {
            assert!(matches!(result, Err(PveError::Http(302))));
        } else {
            assert!(matches!(result, Err(PveError::CertificateName)));
        }
        server.await.unwrap();
    }
}

#[tokio::test]
async fn console_reuses_the_verified_endpoint_and_encodes_the_api_ticket_without_changing_the_password()
 {
    for (wire, expected_password) in [
        (
            r#"{"port":"5900","ticket":"short123:PVEVNC:+/=%","password":"short123"}"#,
            "short123",
        ),
        (r#"{"port":5900,"ticket":"PVEVNC:+/=%"}"#, "PVEVNC:+/=%"),
    ] {
        let (config, listener, acceptor) = endpoint().await;
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            respond(
                &listener,
                &acceptor,
                vec![
                    ("GET /api2/json/version", "", r#"{"version":"8.4"}"#),
                    (
                        "POST /api2/json/nodes/alpha/qemu/101/vncproxy",
                        "websocket=1",
                        wire,
                    ),
                ],
            )
            .await;
            let (stream, _) = listener.accept().await.unwrap();
            acceptor.accept(stream).await.unwrap();
        });
        let client = PveClient::connect(config, Secret::new("sample".into()), None)
            .await
            .unwrap();
        let transport = client.open_console_transport(&sample_vm()).await.unwrap();
        assert_eq!(transport.url.scheme(), "wss");
        assert_eq!(transport.url.port(), Some(port));
        assert_eq!(
            transport.url.path(),
            "/api2/json/nodes/alpha/qemu/101/vncwebsocket"
        );
        let query = transport.url.query_pairs().collect::<HashMap<_, _>>();
        assert_eq!(query["port"], "5900");
        assert_eq!(
            query["vncticket"],
            serde_json::from_str::<ConsoleTicket>(wire).unwrap().ticket
        );
        assert_eq!(transport.password.expose(), expected_password);
        assert!(transport.headers[hyper::header::AUTHORIZATION].is_sensitive());
        server.await.unwrap();
    }
}

#[tokio::test]
async fn starting_and_forcibly_stopping_each_issue_one_explicit_action() {
    for (action, post, status) in [
        (
            PowerAction::Start,
            "POST /api2/json/nodes/alpha/qemu/101/status/start",
            r#"{"status":"running"}"#,
        ),
        (
            PowerAction::Stop,
            "POST /api2/json/nodes/alpha/qemu/101/status/stop",
            r#"{"status":"stopped"}"#,
        ),
    ] {
        let (config,server)=api(vec![
            ("GET /api2/json/version","",r#"{"version":"9.1"}"#),
            (post,"",r#""UPID:alpha:1:2:3:qm:101:operator@pve!desk:""#),
            ("GET /api2/json/nodes/alpha/tasks/UPID:alpha:1:2:3:qm:101:operator@pve!desk:/status","",r#"{"status":"stopped","exitstatus":"OK"}"#),
            ("GET /api2/json/nodes/alpha/qemu/101/status/current","",status),
        ]).await;
        let client = PveClient::connect(config, Secret::new("sample".into()), None)
            .await
            .unwrap();
        client.power(&sample_vm(), action).await.unwrap();
        server.await.unwrap();
    }
}

#[tokio::test]
async fn unsaved_profile_probe_authenticates_and_returns_the_api_version() {
    use crate::connection_probe::{self, ProbeKind, ProbeRequest};
    let (config, server) = api(vec![(
        "GET /api2/json/version",
        "",
        r#"{"version":"8.4.1"}"#,
    )])
    .await;
    let profile = crate::config::Profile::pve("Lab", config);
    let result = connection_probe::test(
        ProbeRequest {
            profile,
            secret: Secret::new("sample".into()),
            vpn_secret: None,
            sentinel_secret: None,
            ssh: None,
        },
        mpsc::channel(1).0,
        mpsc::channel(1).0,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(result.kind, ProbeKind::PveReady);
    assert_eq!(result.server.unwrap().version.as_deref(), Some("8.4.1"));
    server.await.unwrap();
}

#[tokio::test]
async fn shutdown_with_a_lost_reply_reports_an_uncertain_outcome_without_resending() {
    let (config, listener, acceptor) = endpoint().await;
    let server = tokio::spawn(async move {
        respond(
            &listener,
            &acceptor,
            vec![("GET /api2/json/version", "", r#"{"version":"9.1"}"#)],
        )
        .await;
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(acceptor.accept(stream).await.unwrap());
        read_request(
            &mut stream,
            "POST /api2/json/nodes/alpha/qemu/101/status/shutdown",
            "forceStop=0",
        )
        .await;
        stream.shutdown().await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(90), listener.accept())
                .await
                .is_err()
        );
    });
    let client = PveClient::connect(config, Secret::new("sample".into()), None)
        .await
        .unwrap();
    assert!(matches!(
        client.power(&sample_vm(), PowerAction::Shutdown).await,
        Err(PveError::Unconfirmed)
    ));
    server.await.unwrap();
}

#[tokio::test]
async fn opening_a_console_uses_the_api_ticket_to_display_the_guest_frame() {
    check_console_login(crate::config::PveAuth::ApiToken("operator@pve!desk".into())).await;
}

#[tokio::test]
async fn password_login_opens_the_guest_console_with_the_session_cookie_and_csrf_token() {
    check_console_login(crate::config::PveAuth::Password("operator@pve".into())).await;
}

const SESSION_TICKET: &str = "PVE:operator@pve:1234::signed+/=";
const PROXY_DATA: &str = r#"{"port":5901,"ticket":"PVEVNC:a+/b","password":"12345678"}"#;

async fn check_console_login(auth: crate::config::PveAuth) {
    use console::{Console, Display};

    let (mut config, listener, acceptor) = endpoint().await;
    let password = matches!(&auth, crate::config::PveAuth::Password(_));
    config.ca_file = None;
    if !password {
        config.certificate_sha256 = Some(FIXTURE_SHA256.into());
    }
    config.auth = auth;
    let server = tokio::spawn(async move {
        if password {
            serve_password_console_api(&listener, &acceptor).await;
        } else {
            respond(
                &listener,
                &acceptor,
                vec![
                    ("GET /api2/json/version", "", r#"{"version":"9.1"}"#),
                    (
                        "POST /api2/json/nodes/alpha/qemu/101/vncproxy",
                        "websocket=1",
                        PROXY_DATA,
                    ),
                ],
            )
            .await;
        }
        let (socket, _) = listener.accept().await.unwrap();
        let tls = acceptor.accept(socket).await.unwrap();
        serve_console_frame(tls, password).await;
    });
    let (tx, mut challenges) = mpsc::channel(1);
    let login = PveClient::connect_with_prompts(
        config,
        Secret::new("sample".into()),
        None,
        mpsc::channel(1).0,
        password.then_some(tx),
    );
    let approve = async {
        if password {
            let challenge = challenges.recv().await.unwrap();
            assert_eq!(challenge.fingerprint, FIXTURE_SHA256);
            assert!(challenge.previous_fingerprint.is_none());
            challenge.reply.send(true).unwrap();
        }
    };
    let (result, ()) = tokio::join!(login, approve);
    let client = result.unwrap();
    // The API and WebSocket now share the established trust policy. Any repeat prompt fails.
    drop(challenges);
    let (console, mut display) = Console::open(Arc::new(client), sample_vm());
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            display.changed().await.unwrap();
            match &*display.borrow_and_update() {
                Display::Frame(image) if image.tiles[0].bgra.as_slice() == [1, 2, 3, 255] => {
                    assert_eq!((image.width, image.height), (1, 1));
                    break;
                }
                Display::Failed(error) => panic!("console failed before first frame: {error}"),
                Display::Closed => panic!("console closed before first frame"),
                _ => {}
            }
        }
        console.close();
        server.await.unwrap();
    })
    .await
    .unwrap();
}

fn assert_session_cookie(cookie: &str) {
    let ticket = cookie.strip_prefix("PVEAuthCookie=").unwrap();
    assert_eq!(
        percent_encoding::percent_decode_str(ticket)
            .decode_utf8()
            .unwrap(),
        SESSION_TICKET
    );
}

pub(super) struct ApiRequest {
    pub(super) headers: HashMap<String, String>,
    pub(super) body: Vec<u8>,
}

pub(super) async fn exchange(
    listener: &TcpListener,
    acceptor: &tokio_rustls::TlsAcceptor,
    route: &str,
    status: &str,
    data: &str,
) -> ApiRequest {
    let (socket, _) = listener.accept().await.unwrap();
    let tls = acceptor.accept(socket).await.unwrap();
    exchange_on(tls, route, status, data).await
}

pub(super) async fn exchange_on(
    tls: tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
    route: &str,
    status: &str,
    data: &str,
) -> ApiRequest {
    let mut stream = BufReader::new(tls);
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        assert_ne!(stream.read_line(&mut head).await.unwrap(), 0);
    }
    assert_eq!(head.lines().next().unwrap(), format!("{route} HTTP/1.1"));
    let headers: HashMap<_, _> = head
        .lines()
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    let length = headers
        .get("content-length")
        .map_or(0, |value| value.parse().unwrap());
    let mut body = vec![0; length];
    stream.read_exact(&mut body).await.unwrap();
    let json = format!(r#"{{"data":{data}}}"#);
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
        json.len()
    );
    stream.write_all(response.as_bytes()).await.unwrap();
    stream.shutdown().await.unwrap();
    ApiRequest { headers, body }
}

async fn serve_password_console_api(listener: &TcpListener, acceptor: &tokio_rustls::TlsAcceptor) {
    let session = serde_json::json!({"username":"operator@pve", "ticket":SESSION_TICKET, "CSRFPreventionToken":"csrf-fixture"}).to_string();
    for (route, response) in [
        ("POST /api2/json/access/ticket", session.as_str()),
        ("GET /api2/json/version", r#"{"version":"9.1"}"#),
        ("POST /api2/json/nodes/alpha/qemu/101/vncproxy", PROXY_DATA),
    ] {
        let ApiRequest { headers, body } =
            exchange(listener, acceptor, route, "200 OK", response).await;
        assert!(!headers.contains_key("authorization"));
        if route.ends_with("/access/ticket") {
            assert!(!headers.contains_key("cookie"));
            let fields: HashMap<_, _> = url::form_urlencoded::parse(&body).collect();
            assert_eq!(fields["username"], "operator@pve");
            assert_eq!(fields["password"], "sample");
        } else {
            assert_session_cookie(&headers["cookie"]);
            if route.starts_with("POST") {
                assert_eq!(headers["csrfpreventiontoken"], "csrf-fixture");
                assert_eq!(&body, b"websocket=1");
            } else {
                assert!(body.is_empty());
            }
        }
    }
}

async fn serve_console_frame(
    tls: tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
    password: bool,
) {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::{
        Message,
        handshake::server::{Callback, ErrorResponse, Request, Response},
    };

    struct VerifyUpgrade {
        password: bool,
    }
    impl Callback for VerifyUpgrade {
        fn on_request(
            self,
            request: &Request,
            mut response: Response,
        ) -> std::result::Result<Response, ErrorResponse> {
            assert_eq!(
                request.uri().path(),
                "/api2/json/nodes/alpha/qemu/101/vncwebsocket"
            );
            let query: HashMap<_, _> =
                url::form_urlencoded::parse(request.uri().query().unwrap().as_bytes()).collect();
            assert_eq!(query["vncticket"], "PVEVNC:a+/b");
            assert_eq!(query["port"], "5901");
            if self.password {
                assert_session_cookie(request.headers()["cookie"].to_str().unwrap());
                assert!(!request.headers().contains_key("authorization"));
                assert!(!request.headers().contains_key("csrfpreventiontoken"));
            } else {
                assert_eq!(
                    request.headers()["authorization"],
                    "PVEAPIToken=operator@pve!desk=sample"
                );
                assert!(!request.headers().contains_key("cookie"));
            }
            assert_eq!(request.headers()["sec-websocket-protocol"], "binary");
            response.headers_mut().insert(
                "sec-websocket-protocol",
                hyper::header::HeaderValue::from_static("binary"),
            );
            Ok(response)
        }
    }
    let socket = tokio_tungstenite::accept_hdr_async(tls, VerifyUpgrade { password })
        .await
        .unwrap();
    let (mut writer, mut reader) = socket.split();
    let mut pending = Vec::new();
    let mut receive = async |length: usize| {
        while pending.len() < length {
            let message = reader.next().await.unwrap().unwrap();
            assert!(message.is_binary());
            pending.extend_from_slice(&message.into_data());
        }
        pending.drain(..length).collect::<Vec<_>>()
    };
    let mut send = async |bytes: &[u8]| {
        writer
            .send(Message::binary(bytes.to_owned()))
            .await
            .unwrap();
    };
    send(b"RFB 003.008\n").await;
    assert_eq!(receive(12).await, b"RFB 003.008\n");
    send(&[1, 2]).await;
    assert_eq!(receive(1).await, [2]);
    send(&(0u8..16).collect::<Vec<_>>()).await;
    // Independent DES challenge vector for the vncproxy password, which differs from the ticket.
    assert_eq!(
        receive(16).await,
        [
            131, 221, 43, 77, 189, 4, 54, 127, 40, 87, 143, 221, 91, 20, 39, 64
        ]
    );
    send(&[0; 4]).await;
    assert_eq!(receive(1).await, [1]);
    let mut init = vec![0, 1, 0, 1];
    init.extend(Vec::from(vnc::PixelFormat::bgra()));
    init.extend_from_slice(&[0, 0, 0, 4, b'g', b'u', b'e', b's']);
    send(&init).await;
    assert_eq!(receive(20).await[0], 0); // SetPixelFormat
    let encodings = receive(4).await;
    assert_eq!(encodings[0], 2); // SetEncodings
    receive(usize::from(u16::from_be_bytes([encodings[2], encodings[3]])) * 4).await;
    assert_eq!(receive(10).await, [3, 0, 0, 0, 0, 0, 0, 1, 0, 1]); // FramebufferUpdateRequest
    send(&[0, 0, 0, 1, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0, 1, 2, 3, 0]).await;
    // Keep the server alive until the UI has consumed the guest pixels and closed the console.
    while let Some(Ok(message)) = reader.next().await {
        if message.is_close() {
            writer.flush().await.unwrap();
            break;
        }
    }
}

// SHA-256 of tests/fixtures/elasticsearch/server.pem in DER form.
pub(super) const FIXTURE_SHA256: &str =
    "834f7ab2ffd3db9ba6a7a82b883304eaa240ef4b087a688d1823c0b65a8c3277";

pub(super) async fn assert_closed_without_http(
    mut tls: tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
) {
    use std::io::ErrorKind::{ConnectionReset, UnexpectedEof};
    match tls.read(&mut [0; 1]).await {
        Ok(bytes) => assert_eq!(bytes, 0, "received HTTP data before certificate approval"),
        Err(error) => assert!(
            matches!(error.kind(), UnexpectedEof | ConnectionReset),
            "unexpected TLS read error after certificate rejection: {error}"
        ),
    }
}

#[tokio::test]
async fn private_ca_can_complete_tls_before_requesting_permission_to_send_credentials() {
    for previous in [None, Some("ab".repeat(32))] {
        let (mut config, listener, acceptor) = endpoint().await;
        config.ca_file = None;
        config.certificate_sha256 = previous.clone();
        let port = listener.local_addr().unwrap().port();
        let (tx, mut challenges) = mpsc::channel(1);
        let login = tokio::spawn(PveClient::connect_with_prompts(
            config,
            Secret::new("sample".into()),
            None,
            mpsc::channel(1).0,
            Some(tx),
        ));
        let stream = listener.accept().await.unwrap().0;
        let mut server = acceptor
            .accept(stream)
            .await
            .expect("the peer must prove ownership before confirmation");
        let challenge = challenges.recv().await.unwrap();
        assert_eq!(challenge.host, "127.0.0.1");
        assert_eq!(challenge.port, port);
        assert_eq!(challenge.fingerprint, FIXTURE_SHA256);
        assert_eq!(challenge.previous_fingerprint, previous);
        let mut byte = [0];
        assert!(
            tokio::time::timeout(Duration::from_millis(50), server.read(&mut byte))
                .await
                .is_err()
        );
        challenge.reply.send(false).unwrap();
        assert!(matches!(login.await.unwrap(), Err(PveError::Cancelled)));
        assert_closed_without_http(server).await;
        assert!(challenge.cancelled.is_cancelled());
    }
}

#[tokio::test]
async fn interactive_connection_rejects_wrong_host_even_with_the_saved_leaf_fingerprint() {
    let (mut config, listener, acceptor) = endpoint().await;
    config.endpoint = config.endpoint.replace("127.0.0.1", "localhost");
    config.certificate_sha256 = Some(FIXTURE_SHA256.into());
    config.ca_file = None;
    let (tx, mut challenges) = mpsc::channel(1);
    let login = tokio::spawn(PveClient::connect_with_prompts(
        config,
        Secret::new("sample".into()),
        None,
        mpsc::channel(1).0,
        Some(tx),
    ));
    let stream = listener.accept().await.unwrap().0;
    assert!(acceptor.accept(stream).await.is_err());
    assert!(matches!(
        login.await.unwrap(),
        Err(PveError::CertificateName)
    ));
    assert!(challenges.recv().await.is_none());
}

#[tokio::test]
async fn explicit_ca_keeps_untrusted_issuers_out_of_the_interactive_exception_flow() {
    let (mut config, listener, acceptor) = endpoint().await;
    config.ca_file = Some("tests/fixtures/elasticsearch/server.pem".into());
    let (tx, mut challenges) = mpsc::channel(1);
    let login = tokio::spawn(PveClient::connect_with_prompts(
        config,
        Secret::new("sample".into()),
        None,
        mpsc::channel(1).0,
        Some(tx),
    ));
    let socket = listener.accept().await.unwrap().0;
    assert!(acceptor.accept(socket).await.is_err());
    assert!(matches!(login.await.unwrap(), Err(PveError::Certificate)));
    assert!(challenges.recv().await.is_none());
}

#[tokio::test]
async fn a_pinned_session_rejects_a_different_leaf_without_prompting_during_an_api_request() {
    let (mut config, listener, acceptor) = endpoint().await;
    config.ca_file = None;
    config.certificate_sha256 = Some(FIXTURE_SHA256.into());
    let server = tokio::spawn(async move {
        respond(
            &listener,
            &acceptor,
            vec![("GET /api2/json/version", "", r#"{"version":"9.1"}"#)],
        )
        .await;
        // Keep the key, SAN and validity intact, but change the leaf fingerprint.
        let mut other = fixture_leaf().to_vec();
        *other.last_mut().unwrap() ^= 1;
        let socket = listener.accept().await.unwrap().0;
        assert!(
            acceptor_for_leaf(other.into())
                .accept(socket)
                .await
                .is_err()
        );
    });
    let (certificates, mut challenges) = mpsc::channel(1);
    let client = PveClient::connect_with_prompts(
        config,
        Secret::new("sample".into()),
        None,
        mpsc::channel(1).0,
        Some(certificates),
    )
    .await
    .unwrap();
    assert!(matches!(
        client.vms().await,
        Err(PveError::CertificateChanged)
    ));
    assert!(challenges.try_recv().is_err());
    server.await.unwrap();
}
