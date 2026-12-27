use super::*;
use rustterm::{
    config::{DatabaseConfig, RdpConfig, SqlConfig},
    connection_progress::{Progress, Step},
    database::{DatabaseClient, DatabaseError},
    rdp::{ConnectionStage, RdpClient, RdpError, RdpEvent},
    session::{Command, Session, SessionState, TelnetOptions},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn target(fixture: &Fixture, host: &str, port: u32) -> TcpListener {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    fixture
        .events
        .routes
        .lock()
        .unwrap()
        .insert((host.into(), port), listener.local_addr().unwrap());
    listener
}
fn ssh(fixture: &Fixture, directory: &Path) -> SshOptions {
    let path = directory.join("hosts.toml");
    fixture.trust(&path, &fixture.host_key);
    fixture.ssh(&path, SshAuth::Password("ssh-secret".into()))
}

fn fixture_tls() -> tokio_rustls::TlsAcceptor {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
    let cert =
        CertificateDer::from_pem_slice(include_bytes!("../fixtures/elasticsearch/server.pem"))
            .unwrap();
    let key =
        PrivateKeyDer::from_pem_slice(include_bytes!("../fixtures/elasticsearch/server-key.pem"))
            .unwrap();
    tokio_rustls::TlsAcceptor::from(Arc::new(
        rustls::ServerConfig::builder_with_provider(rustterm::tls_provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap(),
    ))
}

#[tokio::test]
async fn telnet_over_ssh_honors_the_destination_timeout() {
    let fixture = Fixture::new(None, false).await;
    let directory = private_directory();
    let mut gateway = ssh(&fixture, directory.path());
    gateway.timeout_secs = 10;
    *fixture.events.forwarding_delay.lock().unwrap() = Duration::from_secs(2);
    let host = "slow.internal.invalid";
    let _listener = target(&fixture, host, 23).await;
    let config = rustterm::config::TelnetConfig {
        host: host.into(),
        ssh_profile: Some(Uuid::new_v4()),
        timeout_secs: 1,
        ..Default::default()
    };
    let session = Session::spawn_telnet_profile(config, Some(gateway), 80, 24, 100).unwrap();
    let mut changes = session.subscribe_changes();
    let state = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = session.state();
            if matches!(state, SessionState::Connected | SessionState::Failed { .. }) {
                return state;
            }
            changes.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    session.close();
    assert_eq!(
        *fixture.events.destinations.lock().unwrap(),
        [(host.into(), 23)]
    );
    assert!(
        matches!(
            state,
            SessionState::Failed {
                kind: rustterm::session::FailureKind::Timeout,
                ..
            }
        ),
        "unexpected Telnet state {state:?}"
    );
}

#[tokio::test]
async fn telnet_routes_session_and_probe_without_local_dns_or_a_remote_shell() {
    tokio::time::timeout(Duration::from_secs(8), async {
        let fixture = Fixture::new(None, false).await;
        let directory = private_directory();
        let listener = target(&fixture, "telnet.internal.invalid", 23).await;
        let config = rustterm::config::TelnetConfig {
            host: "telnet.internal.invalid".into(),
            ssh_profile: Some(Uuid::new_v4()),
            timeout_secs: 2,
            ..Default::default()
        };
        let session = Session::spawn_telnet_profile(
            config.clone(),
            Some(ssh(&fixture, directory.path())),
            80,
            24,
            100,
        )
        .unwrap();
        let (mut socket, _) = listener.accept().await.unwrap();
        while session.state() != SessionState::Connected {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        session
            .send(Command::Input(b"telnet-via-ssh\r\n".to_vec()))
            .unwrap();
        let mut received = Vec::new();
        while !received
            .windows(b"telnet-via-ssh\r".len())
            .any(|b| b == b"telnet-via-ssh\r")
        {
            let mut bytes = [0; 256];
            let count = socket.read(&mut bytes).await.unwrap();
            assert!(count > 0);
            received.extend_from_slice(&bytes[..count]);
        }
        session.close();
        drop(socket);
        let (trust, _) = mpsc::channel(1);
        let (certificates, _) = mpsc::channel(1);
        let profile = rustterm::config::Profile::telnet("fixture", config);
        let request = rustterm::connection_probe::ProbeRequest {
            profile,
            secret: Secret::new(String::new()),
            vpn_secret: None,
            sentinel_secret: None,
            ssh: Some(ssh(&fixture, directory.path())),
        };
        let (attempt, path) = Progress::channel();
        let outcome = attempt
            .track(rustterm::connection_probe::test(
                request,
                trust,
                certificates,
                tokio_util::sync::CancellationToken::new(),
            ))
            .await
            .unwrap();
        assert!(path.borrow().completed.contains(&Step::SshAuthentication));
        assert!(path.borrow().ready);
        assert_eq!(
            outcome.kind,
            rustterm::connection_probe::ProbeKind::TelnetReachable
        );
        assert_eq!(fixture.events.destinations.lock().unwrap().len(), 2);
        assert_eq!(fixture.events.shell_channels.load(Ordering::SeqCst), 0);
    })
    .await
    .unwrap();
}

fn connect_rdp(ssh: SshOptions) -> rustterm::rdp::RdpHandle {
    RdpClient::connect_with_ssh(
        RdpConfig {
            host: "rdp.internal.invalid".into(),
            username: "user".into(),
            ssh_profile: Some(Uuid::new_v4()),
            ..Default::default()
        },
        Secret::new("rdp-secret".into()),
        None,
        Some(ssh),
    )
    .unwrap()
}

async fn accept_rdp_request(listener: &TcpListener) -> tokio::net::TcpStream {
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut header = [0; 4];
    stream.read_exact(&mut header).await.unwrap();
    let mut request = vec![0; u16::from_be_bytes([header[2], header[3]]) as usize - 4];
    stream.read_exact(&mut request).await.unwrap();
    stream
}

#[tokio::test]
async fn rdp_distinguishes_gateway_loss_from_target_eof_and_user_close() {
    use rustterm::rdp::ConnectionFailure;

    enum Close {
        User,
        Target,
        Gateway,
    }
    tokio::time::timeout(Duration::from_secs(10), async {
        for cause in [Close::User, Close::Target, Close::Gateway] {
            let fixture = Fixture::new(None, false).await;
            let directory = private_directory();
            let listener = target(&fixture, "rdp.internal.invalid", 3389).await;
            let mut handle = connect_rdp(ssh(&fixture, directory.path()));
            let desktop = accept_rdp_request(&listener).await;
            let expected = match cause {
                Close::Gateway => {
                    let gateway = fixture.events.gateway.lock().unwrap().take().unwrap();
                    gateway
                        .disconnect(
                            russh::Disconnect::ByApplication,
                            "private diagnostic".into(),
                            "en".into(),
                        )
                        .await
                        .unwrap();
                    Some("ssh-tunnel")
                }
                Close::Target => {
                    drop(desktop);
                    Some("rdp-negotiation")
                }
                Close::User => {
                    handle.close();
                    None
                }
            };
            let stage = loop {
                match handle.events.recv().await.unwrap() {
                    RdpEvent::Disconnected => break None,
                    RdpEvent::Failed(error) => {
                        assert!(!error.to_string().contains("private diagnostic"));
                        assert!(matches!(
                            error,
                            RdpError::Network {
                                failure: ConnectionFailure::Closed,
                                ..
                            }
                        ));
                        break error.diagnostic_context();
                    }
                    _ => {}
                }
            };
            assert_eq!(stage, expected);
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn rdp_waits_for_ssh_trust_and_reports_the_tunneled_servers_negotiation_error() {
    tokio::time::timeout(Duration::from_secs(8), async {
        let fixture = Fixture::new(None, false).await;
        let directory = private_directory();
        let listener = target(&fixture, "rdp.internal.invalid", 3389).await;
        let ssh = fixture.ssh(
            &directory.path().join("hosts.toml"),
            SshAuth::Password("ssh-secret".into()),
        );
        let (attempt, path) = Progress::channel();
        let mut handle = attempt.enter(|| connect_rdp(ssh));
        let challenge = loop {
            if let RdpEvent::SshHostKey(challenge) = handle.events.recv().await.unwrap() {
                break challenge;
            }
        };
        assert_eq!(fixture.events.authentications.load(Ordering::SeqCst), 0);
        challenge.reply.send(true).unwrap();
        let mut stream = accept_rdp_request(&listener).await;
        stream
            .write_all(&[3, 0, 0, 19, 14, 0xd0, 0, 0, 0, 0, 0, 3, 0, 8, 0, 1, 0, 0, 0])
            .await
            .unwrap();
        loop {
            if let RdpEvent::Failed(error) = handle.events.recv().await.unwrap() {
                assert_eq!(error, RdpError::ServerNegotiation { code: 1 });
                break;
            }
        }
        assert_eq!(
            *fixture.events.destinations.lock().unwrap(),
            [("rdp.internal.invalid".into(), 3389)]
        );
        assert_eq!(fixture.events.shell_channels.load(Ordering::SeqCst), 0);
        assert_eq!(
            path.borrow().current,
            Some(Step::Rdp(ConnectionStage::Negotiation))
        );
        assert!(path.borrow().completed.contains(&Step::SshAuthentication));
        assert!(path.borrow().completed.contains(&Step::Destination));
        assert!(!path.borrow().ready);
        handle.close();
    })
    .await
    .unwrap();
}

async fn mysql_packet(stream: &mut tokio::net::TcpStream, sequence: u8, body: &[u8]) {
    let mut packet = (body.len() as u32).to_le_bytes().to_vec();
    packet[3] = sequence;
    packet.extend(body);
    stream.write_all(&packet).await.unwrap();
}

#[tokio::test]
async fn rdp_certificate_retry_keeps_the_ssh_route_and_reports_the_targets_credssp_status() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let tls = fixture_tls();
        let fixture = Fixture::new(None, false).await;
        let directory = private_directory();
        let desktop_port = 3390;
        let listener = target(
            &fixture,
            "desktop.internal.invalid",
            u32::from(desktop_port),
        )
        .await;
        let server = tokio::spawn(async move {
            for trusted in [false, true] {
                let mut stream = accept_rdp_request(&listener).await;
                stream
                    .write_all(&[3, 0, 0, 19, 14, 0xd0, 0, 0, 0, 0, 0, 2, 0, 8, 0, 2, 0, 0, 0])
                    .await
                    .unwrap();
                let accepted = tls.accept(stream).await;
                assert_eq!(accepted.is_ok(), trusted);
                if let Ok(mut secured) = accepted {
                    let mut first_request = [0; 1024];
                    assert!(secured.read(&mut first_request).await.unwrap() > 0);
                    let rejection = sspi::credssp::TsRequest {
                        error_code: Some(sspi::credssp::NStatusCode::LOGON_FAILURE),
                        ..Default::default()
                    };
                    let mut reply = Vec::new();
                    rejection.encode_ts_request(&mut reply).unwrap();
                    secured.write_all(&reply).await.unwrap();
                    secured.shutdown().await.unwrap();
                }
            }
        });
        let (attempt, path) = Progress::channel();
        let mut handle = attempt
            .enter(|| {
                RdpClient::connect_with_ssh(
                    RdpConfig {
                        host: "desktop.internal.invalid".into(),
                        port: desktop_port,
                        username: "operator".into(),
                        ssh_profile: Some(Uuid::new_v4()),
                        ..Default::default()
                    },
                    Secret::new("secret".into()),
                    None,
                    Some(ssh(&fixture, directory.path())),
                )
            })
            .unwrap();
        let mut challenged = false;
        let mut accepted = false;
        loop {
            match handle.events.recv().await.unwrap() {
                RdpEvent::CertificateChallenge {
                    host,
                    port,
                    previous_fingerprint,
                    reply,
                    ..
                } => {
                    assert!(!challenged);
                    assert_eq!(
                        (host.as_str(), port),
                        ("desktop.internal.invalid", desktop_port)
                    );
                    assert_eq!(previous_fingerprint, None);
                    challenged = true;
                    reply
                        .send(rustterm::rdp::CertificateDecision::Once)
                        .unwrap();
                }
                RdpEvent::CertificateAccepted { save, .. } => {
                    assert!(!save);
                    accepted = true;
                }
                RdpEvent::Failed(error) => {
                    assert_eq!(error.server_code(), Some(0xc000_006d), "{error:?}");
                    assert!(error.to_string().contains("0xc000006d"));
                    assert_eq!(error.diagnostic_code(), "rdp-error-credssp-negotiation");
                    break;
                }
                _ => {}
            }
        }
        assert!(challenged && accepted);
        assert_eq!(
            path.borrow().current,
            Some(Step::Rdp(ConnectionStage::Authentication))
        );
        assert_eq!(
            path.borrow()
                .completed
                .iter()
                .filter(|step| **step == Step::Destination)
                .count(),
            1
        );
        assert!(
            path.borrow()
                .completed
                .contains(&Step::Rdp(ConnectionStage::Tls))
        );
        server.await.unwrap();
        assert_eq!(
            *fixture.events.destinations.lock().unwrap(),
            [
                ("desktop.internal.invalid".into(), u32::from(desktop_port)),
                ("desktop.internal.invalid".into(), u32::from(desktop_port))
            ]
        );
        handle.close();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn remote_protocols_never_fall_back_to_direct_when_the_gateway_rejects_forwarding() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let fixture = Fixture::new(None, true).await;
        let directory = private_directory();
        let decoy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = decoy.local_addr().unwrap().port();
        let mut rdp = RdpClient::connect_with_ssh(
            RdpConfig {
                host: "127.0.0.1".into(),
                username: "fixture".into(),
                port,
                ssh_profile: Some(Uuid::new_v4()),
                ..Default::default()
            },
            Secret::new("secret".into()),
            None,
            Some(ssh(&fixture, directory.path())),
        )
        .unwrap();
        loop {
            if let RdpEvent::Failed(error) = rdp.events.recv().await.unwrap() {
                assert!(matches!(error, RdpError::Ssh { .. }));
                break;
            }
        }
        rdp.close();
        let telnet = Session::spawn_telnet_with_ssh(
            TelnetOptions {
                host: "127.0.0.1".into(),
                port,
                timeout_secs: 2,
            },
            Some(ssh(&fixture, directory.path())),
            80,
            24,
            100,
        )
        .unwrap();
        while !matches!(telnet.state(), SessionState::Failed { .. }) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        telnet.close();
        for mysql in [true, false] {
            let config = SqlConfig {
                host: "127.0.0.1".into(),
                port,
                tls: false,
                ssh_profile: Some(Uuid::new_v4()),
                ..if mysql {
                    SqlConfig::mysql()
                } else {
                    SqlConfig::postgres()
                }
            };
            let config = if mysql {
                DatabaseConfig::Mysql(config)
            } else {
                DatabaseConfig::Postgres(config)
            };
            let (trust, _) = mpsc::channel(1);
            let (attempt, path) = Progress::channel();
            assert!(
                attempt
                    .track(DatabaseClient::connect(
                        config,
                        Secret::new("secret".into()),
                        Some((ssh(&fixture, directory.path()), trust))
                    ))
                    .await
                    .is_err()
            );
            assert_eq!(path.borrow().current, Some(Step::Destination));
            assert!(path.borrow().completed.contains(&Step::SshAuthentication));
        }
        assert_eq!(fixture.events.destinations.lock().unwrap().len(), 4);
        assert!(
            tokio::time::timeout(Duration::from_millis(100), decoy.accept())
                .await
                .is_err()
        );
    })
    .await
    .unwrap();
}
async fn mysql_read(stream: &mut tokio::net::TcpStream) -> Vec<u8> {
    let query = super::sql_wire::Wire::new(stream, true).query().await;
    let mut packet = vec![3];
    packet.extend(query.into_bytes());
    packet
}

async fn mysql_start(stream: &mut tokio::net::TcpStream) {
    let mut wire = super::sql_wire::Wire::new(stream, true);
    wire.greeting(false).await;
    wire.login().await;
    assert_eq!(
        wire.read_packet().await,
        b"\x03SELECT @@max_allowed_packet,@@wait_timeout"
    );
    wire.rows(
        &[("@@max_allowed_packet", false), ("@@wait_timeout", false)],
        &[vec![Some(b"67108864"), Some(b"28800")]],
        false,
    )
    .await;
    assert_eq!(wire.read_packet().await, b"\x03SET NAMES utf8mb4");
    wire.complete(0, false).await;
}

async fn pg_message(stream: &mut tokio::net::TcpStream, tag: u8, body: &[u8]) {
    let mut packet = vec![tag];
    packet.extend((body.len() as u32 + 4).to_be_bytes());
    packet.extend(body);
    stream.write_all(&packet).await.unwrap();
}

async fn pg_start(stream: &mut tokio::net::TcpStream) {
    let len = stream.read_u32().await.unwrap();
    let mut startup = vec![0; len as usize - 4];
    stream.read_exact(&mut startup).await.unwrap();
    pg_message(stream, b'R', &0u32.to_be_bytes()).await;
    pg_message(stream, b'K', &[0, 0, 0, 1, 0, 0, 0, 2]).await;
    pg_message(stream, b'Z', b"I").await;
}
async fn pg_read(stream: &mut tokio::net::TcpStream) -> Vec<u8> {
    assert_eq!(stream.read_u8().await.unwrap(), b'Q');
    let len = stream.read_u32().await.unwrap();
    let mut query = vec![0; len as usize - 4];
    stream.read_exact(&mut query).await.unwrap();
    query
}

#[tokio::test]
async fn sql_cancellation_uses_the_same_ssh_gateway_as_the_running_query() {
    tokio::time::timeout(Duration::from_secs(10), async {
        for mysql in [true, false] {
            let fixture = Fixture::new(None, false).await;
            let directory = private_directory();
            let host = "database.internal.invalid";
            let mut config = if mysql {
                SqlConfig::mysql()
            } else {
                SqlConfig::postgres()
            };
            let listener = target(&fixture, host, config.port.into()).await;
            let (started, running) = tokio::sync::oneshot::channel();
            let server = tokio::spawn(async move {
                let (mut query, _) = listener.accept().await.unwrap();
                if mysql {
                    mysql_start(&mut query).await;
                    mysql_read(&mut query).await;
                } else {
                    pg_start(&mut query).await;
                    pg_read(&mut query).await;
                }
                started.send(()).unwrap();
                let (mut control, _) = listener.accept().await.unwrap();
                let cancellation = if mysql {
                    mysql_start(&mut control).await;
                    mysql_read(&mut control).await
                } else {
                    pg_start(&mut control).await;
                    pg_read(&mut control).await
                };
                let sql = String::from_utf8(cancellation).unwrap();
                assert!(sql.contains("/* rustterm:"));
                assert!(sql.contains(if mysql {
                    "information_schema.PROCESSLIST"
                } else {
                    "pg_catalog.pg_cancel_backend"
                }));
                // A permission error still proves that the cancellation reaches
                // the original database through a second channel, not direct TCP.
                if mysql {
                    mysql_packet(&mut control, 1, b"\xff\x12\x04#42000fixture denied").await;
                } else {
                    pg_message(&mut control, b'E', b"SERROR\0C42501\0Mfixture denied\0\0").await;
                    pg_message(&mut control, b'Z', b"I").await;
                }
                let mut end = [0; 1];
                let _ = query.read(&mut end).await;
            });
            config.host = host.into();
            config.tls = false;
            config.ssh_profile = Some(Uuid::new_v4());
            let config = if mysql {
                DatabaseConfig::Mysql(config)
            } else {
                DatabaseConfig::Postgres(config)
            };
            let (trust, _) = mpsc::channel(1);
            let client = DatabaseClient::connect(
                config,
                Secret::new(String::new()),
                Some((ssh(&fixture, directory.path()), trust)),
            )
            .await
            .unwrap();
            let query_client = client.clone();
            let query =
                tokio::spawn(async move { query_client.execute("long query".into(), 10).await });
            running.await.unwrap();
            client.cancel();
            assert_eq!(
                query.await.unwrap().unwrap_err(),
                DatabaseError::OutcomeUnknown
            );
            client.close();
            server.await.unwrap();
            assert_eq!(fixture.events.destinations.lock().unwrap().len(), 2);
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn sql_sessions_and_mysql_monitor_use_ssh_channels_on_every_platform() {
    tokio::time::timeout(Duration::from_secs(10), async {
        for mysql in [true, false] {
            let fixture = Fixture::new(None, false).await;
            let directory = private_directory();
            let host = if mysql {
                "mysql.internal.invalid"
            } else {
                "postgres.internal.invalid"
            };
            let port = if mysql { 3306 } else { 5432 };
            let listener = target(&fixture, host, port).await;
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                if mysql {
                    mysql_start(&mut stream).await;
                    assert!(mysql_read(&mut stream).await.ends_with(b"fixture"));
                    mysql_packet(&mut stream, 1, &[0, 1, 0, 2, 0, 0, 0]).await;
                    let (mut monitor, _) = listener.accept().await.unwrap();
                    mysql_start(&mut monitor).await;
                    assert!(
                        mysql_read(&mut monitor)
                            .await
                            .ends_with(b"SHOW FULL PROCESSLIST")
                    );
                    mysql_packet(&mut monitor, 1, b"\xff\x12\x04#42000fixture denied").await;
                } else {
                    let len = stream.read_u32().await.unwrap();
                    let mut startup = vec![0; len as usize - 4];
                    stream.read_exact(&mut startup).await.unwrap();
                    pg_message(&mut stream, b'R', &0u32.to_be_bytes()).await;
                    pg_message(&mut stream, b'K', &[0, 0, 0, 1, 0, 0, 0, 2]).await;
                    pg_message(&mut stream, b'Z', b"I").await;
                    assert_eq!(stream.read_u8().await.unwrap(), b'Q');
                    let len = stream.read_u32().await.unwrap();
                    let mut query = vec![0; len as usize - 4];
                    stream.read_exact(&mut query).await.unwrap();
                    assert!(query.ends_with(b"fixture\0"));
                    pg_message(&mut stream, b'C', b"UPDATE 1\0").await;
                    pg_message(&mut stream, b'Z', b"I").await;
                    let mut end = [0; 1];
                    let _ = stream.read(&mut end).await;
                }
            });
            let mut config = if mysql {
                SqlConfig::mysql()
            } else {
                SqlConfig::postgres()
            };
            config.host = host.into();
            config.tls = false;
            config.ssh_profile = Some(Uuid::new_v4());
            let config = if mysql {
                DatabaseConfig::Mysql(config)
            } else {
                DatabaseConfig::Postgres(config)
            };
            let (trust, _) = mpsc::channel(1);
            let client = DatabaseClient::connect(
                config,
                Secret::new("database-secret".into()),
                Some((ssh(&fixture, directory.path()), trust)),
            )
            .await
            .unwrap();
            assert_eq!(
                client.execute("fixture".into(), 10).await.unwrap().results[0].affected_rows,
                1
            );
            if mysql {
                assert!(matches!(
                    client.mysql_monitor().unwrap().snapshot().await,
                    Err(DatabaseError::Server { .. })
                ));
            }
            client.close();
            server.await.unwrap();
            assert_eq!(
                fixture.events.destinations.lock().unwrap().len(),
                if mysql { 2 } else { 1 }
            );
            assert!(
                fixture
                    .events
                    .destinations
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|(name, p)| name == host && *p == port)
            );
            assert_eq!(fixture.events.shell_channels.load(Ordering::SeqCst), 0);
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn pve_tunnels_verified_https_to_the_destination_for_every_api_request() {
    use rustterm::{
        config::{PveAuth, PveConfig},
        pve::{PveClient, PveError},
    };
    use tokio::io::{AsyncBufReadExt, BufReader};

    let fixture = Fixture::new(None, false).await;
    let directory = private_directory();
    // Both names reach the TLS fixture through SSH. Only the IP is a certificate SAN.
    for (host, auth, secret) in [
        (
            "127.0.0.1",
            PveAuth::ApiToken("console@pve!test".into()),
            "fixture-token",
        ),
        (
            "127.0.0.1",
            PveAuth::Password("reader@pam".into()),
            " 边 +&=% ",
        ),
        (
            "pve.internal.invalid",
            PveAuth::Password("reader@pam".into()),
            "private",
        ),
    ] {
        let account = matches!(&auth, PveAuth::Password(_));
        let listener = target(&fixture, host, 8006).await;
        let server = tokio::spawn(async move {
            let tls = fixture_tls();
            let login = (
                "POST /api2/json/access/ticket",
                r#"{"username":"reader@pam","ticket":"PVE:reader@pam:1234::abc","CSRFPreventionToken":"sample-csrf"}"#,
            );
            for (request, data) in account.then_some(login).into_iter().chain([
                ("GET /api2/json/version", r#"{"version":"9.1"}"#),
                (
                    "GET /api2/json/cluster/resources?type=vm",
                    r#"[{"type":"qemu","vmid":101,"name":"tunneled","node":"alpha","status":"running"}]"#,
                ),
            ]) {
                let (socket, _) = listener.accept().await.unwrap();
                let secured = tls.accept(socket).await;
                if host != "127.0.0.1" {
                    assert!(secured.is_err());
                    return;
                }
                let mut secure = BufReader::new(secured.unwrap());
                let mut headers = String::new();
                while !headers.ends_with("\r\n\r\n") {
                    assert_ne!(secure.read_line(&mut headers).await.unwrap(), 0);
                }
                assert_eq!(
                    headers.lines().next().unwrap(),
                    format!("{request} HTTP/1.1")
                );
                let fields: std::collections::HashMap<_, _> = headers
                    .lines()
                    .skip(1)
                    .filter_map(|line| line.split_once(':'))
                    .map(|(key, value)| (key.to_ascii_lowercase(), value.trim()))
                    .collect();
                assert_eq!(fields["host"], "127.0.0.1:8006");
                if request == login.0 {
                    assert!(!fields.contains_key("authorization") && !fields.contains_key("cookie"));
                    let mut body = vec![0; fields["content-length"].parse().unwrap()];
                    secure.read_exact(&mut body).await.unwrap();
                    let form: std::collections::HashMap<_, _> =
                        url::form_urlencoded::parse(&body).collect();
                    assert_eq!(form["username"], "reader@pam");
                    assert_eq!(form["password"], secret);
                } else if account {
                    let value = fields["cookie"].strip_prefix("PVEAuthCookie=").unwrap();
                    assert_eq!(
                        percent_encoding::percent_decode_str(value).decode_utf8().unwrap(),
                        "PVE:reader@pam:1234::abc"
                    );
                    assert!(!fields.contains_key("authorization"));
                } else {
                    assert_eq!(
                        fields["authorization"],
                        "PVEAPIToken=console@pve!test=fixture-token"
                    );
                }
                let json = format!(r#"{{"data":{data}}}"#);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                    json.len(),
                );
                secure.write_all(response.as_bytes()).await.unwrap();
                secure.shutdown().await.unwrap();
            }
        });
        let config = PveConfig {
            endpoint: format!("https://{host}:8006"),
            auth,
            ca_file: (!account).then(|| "tests/fixtures/elasticsearch/ca.pem".into()),
            timeout_secs: 3,
            ssh_profile: Some(Uuid::new_v4()),
            ..Default::default()
        };
        let (certificates, mut challenges) =
            mpsc::channel::<rustterm::pve::CertificateChallenge>(1);
        let approve = tokio::spawn(async move {
            if account && host == "127.0.0.1" {
                let challenge = tokio::time::timeout(Duration::from_secs(5), challenges.recv())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(challenge.host, host);
                assert_eq!(challenge.port, 8006);
                assert_eq!(challenge.fingerprint.len(), 64);
                assert!(challenge.previous_fingerprint.is_none());
                challenge.reply.send(true).unwrap();
            }
            assert!(challenges.recv().await.is_none());
        });
        let result = PveClient::connect_with_prompts(
            config,
            Secret::new(secret.into()),
            Some((ssh(&fixture, directory.path()), mpsc::channel(1).0)),
            mpsc::channel(1).0,
            Some(certificates),
        )
        .await;
        if host == "127.0.0.1" {
            let client = result.unwrap();
            let vms = client.vms().await.unwrap();
            assert_eq!(
                vms.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(),
                ["tunneled"]
            );
        } else {
            assert!(matches!(result, Err(PveError::CertificateName)));
        }
        tokio::time::timeout(Duration::from_secs(5), approve)
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
    }
    let destinations = fixture.events.destinations.lock().unwrap().clone();
    assert_eq!(destinations.len(), 6);
    assert!(
        destinations[..5]
            .iter()
            .all(|(host, port)| host == "127.0.0.1" && *port == 8006)
    );
    assert_eq!(destinations[5], ("pve.internal.invalid".into(), 8006));
    assert_eq!(fixture.events.shell_channels.load(Ordering::SeqCst), 0);
}
