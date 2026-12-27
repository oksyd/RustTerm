use crate::i18n::messages as i18n_key;

use crate::{
    config::{Connection, Profile, Secret, SqlEngine, VpnGateway},
    database::{DatabaseClient, DatabaseError, QueryOutput},
    network::{FailureKind, OpenError, Prepared},
    pve::CertificateChallenge,
    rdp::{RdpError, RdpEvent},
    redis::{RedisClient, RedisError, RedisValue},
    session::{AuthenticationChallenge, HostKeyChallenge, SshOptions},
};
use std::{sync::OnceLock, time::Duration};
use tokio::{
    runtime::Runtime,
    sync::{mpsc, oneshot},
};
use tokio_util::sync::CancellationToken;

pub struct ProbeRequest {
    pub profile: Profile,
    pub secret: Secret,
    pub vpn_secret: Option<Secret>,
    pub sentinel_secret: Option<Secret>,
    /// The target SSH options, or another remote connection's SSH route.
    pub ssh: Option<SshOptions>,
}

pub struct ProbePrompts {
    pub host_keys: mpsc::Sender<HostKeyChallenge>,
    pub rdp_certificates: mpsc::Sender<RdpEvent>,
    pub authentication: Option<mpsc::Sender<AuthenticationChallenge>>,
    pub pve_certificates: Option<mpsc::Sender<CertificateChallenge>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeKind {
    Authenticated,
    DatabaseReady,
    ElasticsearchReady,
    PveReady,
    SqliteReady,
    TelnetReachable,
    RdpAuthenticated,
    VpnGateway,
    ProxyTunnel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeOutcome {
    pub kind: ProbeKind,
    pub server: Option<ServerVersion>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerVersion {
    pub product: &'static str,
    pub version: Option<String>,
}

impl ProbeOutcome {
    fn new(kind: ProbeKind) -> Self {
        Self { kind, server: None }
    }

    fn with_server(kind: ProbeKind, product: &'static str, version: Option<&str>) -> Self {
        Self {
            kind,
            server: Some(ServerVersion {
                product,
                version: version.and_then(display_version),
            }),
        }
    }
}

// Version lookup is optional metadata: it must not turn an authenticated,
// queryable connection into a failed test or add a full query-timeout delay.
const VERSION_TIMEOUT: Duration = Duration::from_secs(2);

fn display_version(value: &str) -> Option<String> {
    let value: String = value.trim().chars()
        .filter(|c| !c.is_control() && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .take(160)
        .collect();
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn scalar(output: &QueryOutput) -> Option<&str> {
    let [set] = output.results.as_slice() else {
        return None;
    };
    let [row] = set.rows.as_slice() else {
        return None;
    };
    let [Some(value)] = row.as_slice() else {
        return None;
    };
    (!set.truncated).then_some(value.as_str())
}

fn redis_version(reply: &RedisValue) -> Option<&str> {
    let RedisValue::Bytes(bytes) = reply else {
        return None;
    };
    std::str::from_utf8(bytes).ok()?.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        (key == "redis_version").then_some(value.trim())
    })
}

#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("{}", crate::i18n::tr(i18n_key::CONNECTIONS_CONNECTION_TEST_CANCELLED))]
    Cancelled,
    #[error("{}", crate::i18n::tr(i18n_key::CONNECTIONS_CONNECTION_TEST_TIMED_OUT))]
    Timeout,
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::CONNECTIONS_COULD_NOT_START_THE_CONNECTION_TEST)
    )]
    Runtime,
    #[error(
        "{}",
        crate::i18n::tr(
            i18n_key::CONNECTIONS_THIS_CONNECTION_TYPE_DOES_NOT_SUPPORT_A_CONNECTION_TEST
        )
    )]
    Unsupported,
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::CONNECTIONS_INVALID_CONNECTION_TEST_SETTINGS)
    )]
    InvalidConfig,
    #[error(
        "{}",
        crate::i18n::tr(i18n_key::CONNECTIONS_COULD_NOT_REACH_THE_SERVER)
    )]
    Network,
    #[error("{message}")]
    Ssh { kind: FailureKind, message: String },
    #[error("{0}")]
    Vpn(String),
    #[error(transparent)]
    Redis(#[from] RedisError),
    #[error(transparent)]
    Database(#[from] DatabaseError),
    #[error(transparent)]
    Rdp(#[from] RdpError),
    #[error(transparent)]
    Elasticsearch(#[from] crate::elasticsearch::ElasticsearchError),
    #[error(transparent)]
    Pve(#[from] crate::pve::PveError),
}

/// Tests an unsaved connection draft without storing credentials or starting a
/// shell/desktop. Dropping this future cancels its worker and any pending prompt.
pub async fn test(
    request: ProbeRequest,
    host_keys: mpsc::Sender<HostKeyChallenge>,
    certificate_events: mpsc::Sender<RdpEvent>,
    cancel: CancellationToken,
) -> Result<ProbeOutcome, ProbeError> {
    test_with_authentication(request, host_keys, certificate_events, None, cancel).await
}

/// Uses the window's challenge queue when the destination requests a second factor.
pub async fn test_with_authentication(
    request: ProbeRequest,
    host_keys: mpsc::Sender<HostKeyChallenge>,
    certificate_events: mpsc::Sender<RdpEvent>,
    authentication: Option<mpsc::Sender<AuthenticationChallenge>>,
    cancel: CancellationToken,
) -> Result<ProbeOutcome, ProbeError> {
    test_with_prompts(
        request,
        ProbePrompts {
            host_keys,
            rdp_certificates: certificate_events,
            authentication,
            pve_certificates: None,
        },
        cancel,
    )
    .await
}

pub async fn test_with_prompts(
    request: ProbeRequest,
    prompts: ProbePrompts,
    cancel: CancellationToken,
) -> Result<ProbeOutcome, ProbeError> {
    let stop = cancel.child_token();
    on_probe_runtime(stop.clone(), run(request, prompts, stop)).await
}

/// Verify the VPN gateway. No destination socket is opened.
pub async fn test_gateway(
    gateway: VpnGateway,
    password: Option<Secret>,
    cancel: CancellationToken,
) -> Result<ProbeOutcome, ProbeError> {
    if matches!(gateway, VpnGateway::Proxy(_)) {
        return Err(ProbeError::InvalidConfig);
    }
    on_probe_runtime(cancel.child_token(), async move {
        let route = crate::network::VpnRoute::for_probe(gateway, password);
        tokio::time::timeout(Duration::from_secs(30), route.verify_gateway())
            .await
            .map_err(|_| ProbeError::Timeout)?
            .map_err(ProbeError::Vpn)?;
        Ok(ProbeOutcome::new(ProbeKind::VpnGateway))
    })
    .await
}

/// Establish the proxy tunnel to the first hop without starting the target protocol.
pub async fn test_proxy(
    gateway: VpnGateway,
    password: Option<Secret>,
    cancel: CancellationToken,
    target: (String, u16),
) -> Result<ProbeOutcome, ProbeError> {
    if !matches!(gateway, VpnGateway::Proxy(_)) {
        return Err(ProbeError::InvalidConfig);
    }
    on_probe_runtime(cancel.child_token(), async move {
        let route = crate::network::VpnRoute::for_probe(gateway, password);
        route
            .open(&target.0, target.1)
            .await
            .map_err(ProbeError::Vpn)?;
        Ok(ProbeOutcome::new(ProbeKind::ProxyTunnel))
    })
    .await
}

async fn on_probe_runtime(
    stop: CancellationToken,
    probe: impl Future<Output = Result<ProbeOutcome, ProbeError>> + Send + 'static,
) -> Result<ProbeOutcome, ProbeError> {
    let _guard = stop.clone().drop_guard();
    let (reply, result) = oneshot::channel();
    let probe = crate::connection_progress::Progress::connecting(probe);
    runtime()?.spawn(async move {
        let result = tokio::select! {
            biased;
            _ = stop.cancelled() => Err(ProbeError::Cancelled),
            result = probe => result,
        };
        let _ = reply.send(result);
    });
    result.await.map_err(|_| ProbeError::Runtime)?
}

async fn run(
    request: ProbeRequest,
    prompts: ProbePrompts,
    stop: CancellationToken,
) -> Result<ProbeOutcome, ProbeError> {
    let ProbePrompts {
        host_keys,
        rdp_certificates,
        authentication,
        pve_certificates,
    } = prompts;
    let ProbeRequest {
        profile,
        secret,
        sentinel_secret,
        vpn_secret,
        ssh,
    } = request;
    if vpn_secret.is_some()
        && profile.connection.vpn_gateway().is_none()
        && profile.connection.rdp_gateway_account().is_none()
    {
        return Err(ProbeError::InvalidConfig);
    }
    match profile.connection {
        Connection::Local(_) => Err(ProbeError::Unsupported),
        Connection::Ssh(config) => {
            config.validate().map_err(|_| ProbeError::InvalidConfig)?;
            let mut options = ssh.ok_or(ProbeError::InvalidConfig)?;
            options.vpn = config
                .vpn
                .map(|gateway| crate::network::VpnRoute::for_probe(gateway, vpn_secret));
            let connection = crate::session::connect_tunnel(options, host_keys, stop.child_token())
                .await
                .map_err(|(kind, message)| ProbeError::Ssh { kind, message })?;
            let version = connection.server_identification().map(|id| {
                id.strip_prefix("SSH-2.0-")
                    .or_else(|| id.strip_prefix("SSH-1.99-"))
                    .unwrap_or(id)
            });
            let outcome = ProbeOutcome::with_server(ProbeKind::Authenticated, "SSH", version);
            drop(connection);
            Ok(outcome)
        }
        Connection::Telnet(config) => {
            config.validate().map_err(|_| ProbeError::InvalidConfig)?;
            let host = crate::config::known_hosts::normalize_host(&config.host)
                .map_err(|_| ProbeError::InvalidConfig)?;
            let (config, route) =
                Prepared::for_probe(config, ssh.map(|ssh| (ssh, host_keys)), vpn_secret)
                    .map_err(|_| ProbeError::InvalidConfig)?
                    .connect_ssh(stop)
                    .await
                    .map_err(|(kind, message)| ProbeError::Ssh { kind, message })?;
            use crate::session::telnet::{DestinationError, open_destination};
            open_destination(&route, &host, config.port, config.timeout_secs)
                .await
                .map_err(|error| match error {
                    DestinationError::Timeout => ProbeError::Timeout,
                    DestinationError::Dns(_) | DestinationError::Open(OpenError::Direct(_)) => {
                        ProbeError::Network
                    }
                    DestinationError::Open(OpenError::Ssh(kind, message)) => {
                        ProbeError::Ssh { kind, message }
                    }
                    DestinationError::Open(OpenError::Vpn(message)) => ProbeError::Vpn(message),
                })?;
            Ok(ProbeOutcome::new(ProbeKind::TelnetReachable))
        }
        Connection::Pve(config) => {
            let client = crate::pve::PveClient::connect_for_probe(
                config,
                secret,
                ssh.map(|options| (options, host_keys)),
                vpn_secret,
                authentication,
                pve_certificates,
            )
            .await?;
            Ok(ProbeOutcome::with_server(
                ProbeKind::PveReady,
                "Proxmox VE",
                Some(client.server_version()),
            ))
        }
        Connection::Rdp(config) => {
            crate::rdp::check_support(&config)?;
            let (vpn_secret, gateway_secret) = if config.gateway_account.is_some() {
                (None, vpn_secret)
            } else {
                (vpn_secret, None)
            };
            let connection = Prepared::for_probe(*config, ssh, vpn_secret)
                .map_err(|_| ProbeError::InvalidConfig)?;
            let connection = connection
                .try_map_ssh(async |ssh| {
                    crate::session::connect_desktop_tunnel(ssh, host_keys, stop, None)
                        .await
                        .map_err(|(kind, message)| ProbeError::Ssh { kind, message })
                })
                .await?;
            crate::rdp::probe(connection, secret, gateway_secret, &rdp_certificates).await?;
            Ok(ProbeOutcome::new(ProbeKind::RdpAuthenticated))
        }
        Connection::Redis(config) => {
            let database = config.database;
            let password =
                (!secret.expose().is_empty() || config.credential.is_some()).then_some(secret);
            let connection =
                Prepared::for_probe(config, ssh.map(|ssh| (ssh, host_keys)), vpn_secret)
                    .map_err(|_| ProbeError::InvalidConfig)?;
            let client =
                RedisClient::connect_prepared(connection, password, sentinel_secret).await?;
            let result = client.command(database, vec![b"PING".to_vec()]).await;
            if result.as_ref() != Ok(&RedisValue::Bytes(b"PONG".to_vec())) {
                client.close();
                result?;
                return Err(RedisError::Protocol.into());
            }
            let info = tokio::time::timeout(
                VERSION_TIMEOUT,
                client.command(database, vec![b"INFO".to_vec(), b"server".to_vec()]),
            )
            .await
            .ok()
            .and_then(Result::ok);
            let outcome = ProbeOutcome::with_server(
                ProbeKind::DatabaseReady,
                "Redis",
                info.as_ref().and_then(redis_version),
            );
            client.close();
            Ok(outcome)
        }
        Connection::Elasticsearch(config) => {
            let connection =
                Prepared::for_probe(config, ssh.map(|ssh| (ssh, host_keys)), vpn_secret)
                    .map_err(|_| ProbeError::InvalidConfig)?;
            let client =
                crate::elasticsearch::ElasticsearchClient::connect_prepared(connection, secret)
                    .await?;
            let outcome = ProbeOutcome::with_server(
                ProbeKind::ElasticsearchReady,
                "Elasticsearch",
                Some(client.server_version()),
            );
            client.close();
            Ok(outcome)
        }
        connection @ (Connection::Mysql(_)
        | Connection::Postgres(_)
        | Connection::ClickHouse(_)
        | Connection::Sqlite(_)) => {
            let local = matches!(connection, Connection::Sqlite(_));
            let config = connection.database().expect("database connection");
            let engine = config.engine();
            let connection =
                Prepared::for_probe(config, ssh.map(|ssh| (ssh, host_keys)), vpn_secret)
                    .map_err(|_| ProbeError::InvalidConfig)?;
            let client = DatabaseClient::connect_prepared(connection, secret).await?;
            let result = client.execute("SELECT 1".into(), 1).await;
            if result.as_ref().ok().and_then(scalar) != Some("1") {
                client.close();
                result?;
                return Err(DatabaseError::Protocol.into());
            }
            let query = match engine {
                SqlEngine::Mysql | SqlEngine::ClickHouse => "SELECT VERSION()",
                SqlEngine::Postgres => "SHOW server_version",
                SqlEngine::Sqlite => "SELECT sqlite_version()",
            };
            let version = tokio::time::timeout(VERSION_TIMEOUT, client.execute(query.into(), 1))
                .await
                .ok()
                .and_then(Result::ok);
            let outcome = ProbeOutcome::with_server(
                if local {
                    ProbeKind::SqliteReady
                } else {
                    ProbeKind::DatabaseReady
                },
                engine.label(),
                version.as_ref().and_then(scalar),
            );
            client.close();
            Ok(outcome)
        }
    }
}

fn runtime() -> Result<&'static Runtime, ProbeError> {
    static RUNTIME: OnceLock<Result<Runtime, std::io::Error>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .thread_name("rustterm-probe")
                .enable_all()
                .build()
        })
        .as_ref()
        .map_err(|_| ProbeError::Runtime)
}

#[cfg(test)]
mod proxy_tests;
#[cfg(test)]
mod vpn_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{RdpConfig, RedisConfig, TelnetConfig, Uuid};
    use tokio::{io::AsyncReadExt, net::TcpListener};

    #[test]
    fn displayed_versions_are_bounded_and_cannot_inject_control_text() {
        assert_eq!(
            display_version(" 8.0.36-ubuntu "),
            Some("8.0.36-ubuntu".into())
        );
        assert_eq!(
            display_version("\r\n\u{202e}7.4.2\u{2069}\0"),
            Some("7.4.2".into())
        );
        assert_eq!(display_version("\r\n \t"), None);
        assert_eq!(
            display_version(&"界".repeat(1000)).unwrap().chars().count(),
            160
        );
    }

    #[tokio::test]
    async fn redis_probe_reports_version_and_keeps_success_if_info_is_denied_or_stalls() {
        use std::io::Write;
        for reply in [
            Some("# Server\r\nredis_version:7.2.4\r\n"),
            Some("NOPERM"),
            Some("# Server\r\nother_field:unknown\r\n"),
            None,
        ] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let profile = Profile::redis(
                "Redis",
                RedisConfig {
                    host: "127.0.0.1".into(),
                    port: listener.local_addr().unwrap().port(),
                    timeout_secs: 10,
                    ..Default::default()
                },
            );
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut parser = redis::Parser::new();
                for name in [b"PING".as_slice(), b"INFO"] {
                    let redis::Value::Array(args) = parser.parse_value(&mut stream).unwrap() else {
                        panic!("expected array")
                    };
                    assert_eq!(args[0], redis::Value::BulkString(name.to_vec()));
                    if name == b"PING" {
                        stream.write_all(b"+PONG\r\n").unwrap();
                    } else {
                        assert_eq!(args[1], redis::Value::BulkString(b"server".to_vec()));
                        match reply {
                            Some("NOPERM") => stream
                                .write_all(b"-NOPERM INFO is not allowed\r\n")
                                .unwrap(),
                            Some(body) => stream
                                .write_all(format!("${}\r\n{body}\r\n", body.len()).as_bytes())
                                .unwrap(),
                            None => {}
                        }
                    }
                }
                let mut byte = [0];
                assert_eq!(std::io::Read::read(&mut stream, &mut byte).unwrap(), 0);
            });
            let outcome = tokio::time::timeout(
                Duration::from_secs(4),
                probe(profile, CancellationToken::new()),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(outcome.kind, ProbeKind::DatabaseReady);
            let server_version = outcome.server.unwrap();
            assert_eq!(server_version.product, "Redis");
            assert_eq!(
                server_version.version.as_deref(),
                reply
                    .filter(|value| value.contains("redis_version:"))
                    .map(|_| "7.2.4")
            );
            server.join().unwrap();
        }
    }

    pub(super) async fn probe(
        profile: Profile,
        cancel: CancellationToken,
    ) -> Result<ProbeOutcome, ProbeError> {
        let (host_keys, _host_keys) = mpsc::channel(1);
        let (certificates, _certificates) = mpsc::channel(1);
        test(
            ProbeRequest {
                profile,
                secret: Secret::new(String::new()),
                vpn_secret: None,
                sentinel_secret: None,
                ssh: None,
            },
            host_keys,
            certificates,
            cancel,
        )
        .await
    }

    #[cfg(not(feature = "rdp-enterprise"))]
    #[tokio::test]
    async fn rdp_feature_check_precedes_ssh_route_resolution() {
        let profile = Profile::rdp(
            "Office",
            RdpConfig {
                smart_card: true,
                ssh_profile: Some(uuid::Uuid::new_v4()),
                username: "desktop".into(),
                ..Default::default()
            },
        );
        let error = probe(profile, CancellationToken::new()).await.unwrap_err();
        assert!(
            matches!(error, ProbeError::Rdp(RdpError::EnterpriseRequired)),
            "{error}"
        );
    }

    #[tokio::test]
    async fn rdp_with_a_missing_vpn_password_never_reaches_the_direct_target() {
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let profile = Profile::rdp(
            "Office",
            RdpConfig {
                host: "127.0.0.1".into(),
                port: target.local_addr().unwrap().port(),
                username: "desktop".into(),
                timeout_secs: 1,
                vpn: Some(VpnGateway::AnyConnect(crate::config::CstpGateway {
                    url: "https://vpn.example.test/".into(),
                    username: "vpn-user".into(),
                    credential: None,
                })),
                ..Default::default()
            },
        );
        let result = probe(profile, CancellationToken::new()).await.unwrap_err();
        assert!(
            matches!(result, ProbeError::Rdp(RdpError::Vpn(_))),
            "{result}"
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(30), target.accept())
                .await
                .is_err(),
            "a VPN-only probe reached the direct target"
        );
    }

    #[tokio::test]
    async fn gateway_only_probe_requires_tls_and_cancels_a_pending_handshake() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let gateway = TcpListener::bind("127.0.0.1:0").await.unwrap();
            for cancel_handshake in [false, true] {
                let cancel = CancellationToken::new();
                let probe = test_gateway(
                    VpnGateway::AnyConnect(crate::config::CstpGateway {
                        url: format!("https://{}/staff", gateway.local_addr().unwrap()),
                        username: "vpn-user".into(),
                        credential: None,
                    }),
                    Some(Secret::new("draft-password".into())),
                    cancel.clone(),
                );
                let (result, ()) = tokio::join!(probe, async {
                    let (mut socket, _) = gateway.accept().await.unwrap();
                    assert_eq!(socket.read_u8().await.unwrap(), 0x16);
                    if cancel_handshake {
                        cancel.cancel();
                        let mut remaining = Vec::new();
                        socket.read_to_end(&mut remaining).await.unwrap();
                    }
                });
                if cancel_handshake {
                    assert!(matches!(result, Err(ProbeError::Cancelled)));
                } else {
                    assert!(matches!(result, Err(ProbeError::Vpn(_))), "{result:?}");
                }
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn all_network_probes_use_the_vpn_gateway_without_direct_fallback() {
        check_network_routes(crate::connection_progress::Step::Vpn).await;
    }

    #[tokio::test]
    async fn all_network_probes_use_the_proxy_without_direct_fallback() {
        check_network_routes(crate::connection_progress::Step::Proxy).await;
    }

    async fn check_network_routes(step: crate::connection_progress::Step) {
        use crate::config::{CstpGateway, ProxyGateway, ProxyProtocol, SshConfig, SshJumpHost};
        use tokio::io::AsyncWriteExt;
        for protocol in [
            "telnet",
            "redis",
            "elasticsearch",
            "mysql",
            "postgres",
            "clickhouse",
            "ssh",
            "ssh-with-jump",
            "rdp",
            "pve",
        ] {
            let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = target.local_addr().unwrap().port();
            let gateway = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let proxy = step == crate::connection_progress::Step::Proxy;
            let vpn = Some(if proxy {
                VpnGateway::Proxy(ProxyGateway {
                    protocol: ProxyProtocol::Http,
                    endpoint: gateway.local_addr().unwrap().to_string(),
                    username: "proxy-user".into(),
                    credential: None,
                })
            } else {
                VpnGateway::AnyConnect(CstpGateway {
                    url: format!("https://{}/", gateway.local_addr().unwrap()),
                    username: "vpn-user".into(),
                    credential: None,
                })
            });
            let secret = Secret::new("target-secret".into());
            let (profile, options) = if let Some(profile) =
                super::vpn_tests::service_profile(protocol, "127.0.0.1", port, vpn.clone())
            {
                (profile, None)
            } else if protocol == "pve" {
                (
                    Profile::pve(
                        "Datacenter",
                        crate::config::PveConfig {
                            endpoint: format!("https://127.0.0.1:{port}"),
                            auth: crate::config::PveAuth::ApiToken("operator@pve!client".into()),
                            vpn,
                            ..Default::default()
                        },
                    ),
                    None,
                )
            } else if protocol == "rdp" {
                (
                    Profile::rdp(
                        "Desktop",
                        RdpConfig {
                            host: "127.0.0.1".into(),
                            port,
                            username: "desktop".into(),
                            vpn,
                            ..Default::default()
                        },
                    ),
                    None,
                )
            } else {
                let mut config = SshConfig {
                    host: "127.0.0.1".into(),
                    port,
                    username: "ssh-user".into(),
                    vpn,
                    ..Default::default()
                };
                if protocol == "ssh-with-jump" {
                    config.jump_hosts.push(SshJumpHost {
                        host: "127.0.0.1".into(),
                        port,
                        username: "jump-user".into(),
                        identity_file: None,
                        managed_key: None,
                        unbound_identity: false,
                        agent_socket: None,
                    });
                }
                let options = SshOptions::from_config(&config, &secret, Default::default());
                (Profile::ssh("Terminal", config), Some(options))
            };
            let (attempt, path) = crate::connection_progress::Progress::channel();
            let failure = tokio::time::timeout(Duration::from_secs(5), async {
                let (host_keys, _trust) = mpsc::channel(1);
                let (certificates, _decisions) = mpsc::channel(1);
                let request = ProbeRequest {
                    profile,
                    secret,
                    vpn_secret: Some(Secret::new("gateway password".into())),
                    ssh: options,
                    sentinel_secret: None,
                };
                let (_, outcome) = tokio::join!(
                    async {
                        let (mut socket, _) = gateway.accept().await.unwrap();
                        if proxy {
                            let mut headers = Vec::new();
                            while !headers.ends_with(b"\r\n\r\n") && headers.len() < 4096 {
                                headers.push(socket.read_u8().await.unwrap());
                            }
                            let headers = String::from_utf8(headers).unwrap();
                            assert!(headers.starts_with(&format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\n")), "{protocol}");
                            assert!(headers.to_ascii_lowercase().contains("proxy-authorization: basic "));
                            socket.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n").await.unwrap();
                            return;
                        }
                        assert_eq!(
                            socket.read_u8().await.unwrap(),
                            0x16,
                            "expected a TLS handshake"
                        );
                    },
                    attempt.track(test(
                        request,
                        host_keys,
                        certificates,
                        CancellationToken::new()
                    ))
                );
                assert_eq!(
                    path.borrow().current,
                    Some(step),
                    "{protocol}"
                );
                outcome.unwrap_err()
            })
            .await
            .expect("the probe must contact the selected gateway");
            assert!(
                matches!(
                    failure,
                    ProbeError::Ssh { .. }
                        | ProbeError::Rdp(RdpError::Vpn(_))
                        | ProbeError::Pve(crate::pve::PveError::Gateway(_))
                        | ProbeError::Vpn(_)
                        | ProbeError::Database(DatabaseError::Vpn(_))
                        | ProbeError::Redis(RedisError::Vpn(_))
                        | ProbeError::Elasticsearch(crate::elasticsearch::ElasticsearchError::Vpn(
                            _
                        ))
                ),
                "{failure}"
            );
            assert!(
                tokio::time::timeout(Duration::from_millis(30), target.accept())
                    .await
                    .is_err(),
                "{protocol} bypassed the gateway"
            );
        }
    }

    #[tokio::test]
    async fn sqlite_probe_opens_existing_files_without_credentials_or_creation() {
        let directory = tempfile::tempdir().unwrap();
        let mut config = crate::config::SqliteConfig {
            path: directory.path().join("probe.sqlite"),
            ..Default::default()
        };
        let profile = Profile::sqlite("Local database", config.clone());
        let (attempt, path) = crate::connection_progress::Progress::channel();
        assert!(
            attempt
                .track(probe(profile, CancellationToken::new()))
                .await
                .is_err()
        );
        assert_eq!(
            path.borrow().current,
            Some(crate::connection_progress::Step::DatabaseFile)
        );
        assert!(!config.path.exists());
        config.read_only = false;
        crate::database::create_sqlite(config.clone())
            .await
            .unwrap();
        for read_only in [true, false] {
            config.read_only = read_only;
            let profile = Profile::sqlite("Local database", config.clone());
            assert_eq!(
                probe(profile, CancellationToken::new()).await.unwrap(),
                ProbeOutcome::with_server(
                    ProbeKind::SqliteReady,
                    "SQLite",
                    Some(rusqlite::version())
                ),
            );
        }
    }

    #[tokio::test]
    async fn telnet_probe_checks_reachability_without_sending_login_input() {
        tokio::time::timeout(Duration::from_secs(3), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let profile = Profile::telnet(
                "test",
                TelnetConfig {
                    host: "127.0.0.1".into(),
                    port: listener.local_addr().unwrap().port(),
                    ..TelnetConfig::default()
                },
            );
            let outcome = probe(profile, CancellationToken::new()).await.unwrap();
            assert_eq!(outcome, ProbeOutcome::new(ProbeKind::TelnetReachable));
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut received = [0; 1];
            assert_eq!(socket.read(&mut received).await.unwrap(), 0);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn cancelled_or_invalid_probes_do_not_attempt_a_connection() {
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let invalid = Profile::telnet(
            "test",
            TelnetConfig {
                host: "127.0.0.1".into(),
                port: 0,
                ..TelnetConfig::default()
            },
        );
        assert!(matches!(
            probe(invalid.clone(), cancelled).await,
            Err(ProbeError::Cancelled)
        ));
        assert!(matches!(
            probe(invalid, CancellationToken::new()).await,
            Err(ProbeError::InvalidConfig)
        ));
        let missing_route = Profile::redis(
            "test",
            RedisConfig {
                host: "127.0.0.1".into(),
                ssh_profile: Some(Uuid::new_v4()),
                ..RedisConfig::default()
            },
        );
        assert!(matches!(
            probe(missing_route, CancellationToken::new()).await,
            Err(ProbeError::InvalidConfig)
        ));
    }

    #[tokio::test]
    async fn dropping_an_inflight_probe_closes_the_handshake_socket() {
        tokio::time::timeout(Duration::from_secs(3), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let profile = Profile::rdp(
                "test",
                RdpConfig {
                    host: "127.0.0.1".into(),
                    port: listener.local_addr().unwrap().port(),
                    username: "test".into(),
                    ..RdpConfig::default()
                },
            );
            let task = tokio::spawn(probe(profile, CancellationToken::new()));
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut negotiation = vec![0; rustrdp::connection::negotiation_request().len()];
            socket.read_exact(&mut negotiation).await.unwrap();
            assert_eq!(negotiation, rustrdp::connection::negotiation_request());
            task.abort();
            let mut received = [0; 1];
            assert_eq!(socket.read(&mut received).await.unwrap(), 0);
        })
        .await
        .unwrap();
    }
}
