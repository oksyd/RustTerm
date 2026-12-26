//! Real userspace WireGuard peers on loopback, with in-process service fixtures.
use super::*;
use crate::config::{RedisConfig, TelnetConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(super) fn service_profile(
    protocol: &str,
    host: &str,
    port: u16,
    vpn: Option<VpnGateway>,
) -> Option<Profile> {
    use crate::config::{ElasticsearchConfig, SqlConfig};
    let host = host.to_owned();
    Some(match protocol {
        "telnet" => Profile::telnet(
            protocol,
            TelnetConfig {
                host,
                port,
                vpn,
                ..Default::default()
            },
        ),
        "redis" => Profile::redis(
            protocol,
            RedisConfig {
                host,
                port,
                vpn,
                ..Default::default()
            },
        ),
        "elasticsearch" => Profile::elasticsearch(
            protocol,
            ElasticsearchConfig {
                endpoint: format!("http://{host}:{port}"),
                vpn,
                ..Default::default()
            },
        ),
        "mysql" => Profile::mysql(
            protocol,
            SqlConfig {
                host,
                port,
                vpn,
                ..SqlConfig::mysql()
            },
        ),
        "postgres" => Profile::postgres(
            protocol,
            SqlConfig {
                host,
                port,
                vpn,
                ..SqlConfig::postgres()
            },
        ),
        "clickhouse" => Profile::clickhouse(
            protocol,
            SqlConfig {
                host,
                port,
                vpn,
                database: String::new(),
                ..SqlConfig::clickhouse()
            },
        ),
        _ => return None,
    })
}

#[tokio::test]
async fn wireguard_probes_reach_services_and_read_versions_inside_the_tunnel() {
    for (index, protocol) in [
        "telnet",
        "redis",
        "elasticsearch",
        "mysql",
        "postgres",
        "clickhouse",
    ]
    .into_iter()
    .enumerate()
    {
        let (gateway, secret, peer) =
            crate::session::wireguard::tests::service(100 + index as u8).await;
        let request = ProbeRequest {
            profile: service_profile(protocol, "10.42.0.99", 1234, Some(gateway)).unwrap(),
            secret: Secret::new(String::new()),
            vpn_secret: Some(secret),
            ssh: None,
            sentinel_secret: None,
        };
        let service = async {
            let session = peer.await;
            let mut stream = session.accept_service(1234).await;
            match protocol {
                "telnet" => {}
                "redis" => redis_service(&mut stream).await,
                "mysql" | "postgres" => {
                    let mut wire =
                        crate::database::test_wire::Wire::new(&mut stream, protocol == "mysql");
                    if wire.mysql {
                        wire.greeting(false).await;
                    }
                    wire.login().await;
                    assert!(wire.query().await.ends_with("SELECT 1"));
                    wire.rows(&[("one", false)], &[vec![Some(b"1")]], false)
                        .await;
                    assert!(wire.query().await.ends_with(if wire.mysql {
                        "SELECT VERSION()"
                    } else {
                        "SHOW server_version"
                    }));
                    wire.rows(&[("version", false)], &[vec![Some(b"8.0.1")]], false)
                        .await;
                }
                "elasticsearch" => {
                    http_reply(
                        &mut stream,
                        r#"{"cluster_name":"fixture","version":{"number":"8.0.1"}}"#,
                    )
                    .await;
                }
                "clickhouse" => {
                    for (n, value) in ["8.0.1", "1", "8.0.1"].into_iter().enumerate() {
                        let body = serde_json::json!({"meta":[{"name":"v","type":"String"}],"data":[[value]],"rows":1});
                        http_reply(&mut stream, &body.to_string()).await;
                        if n < 2 {
                            stream = session.accept_service(1234).await;
                        }
                    }
                }
                _ => panic!("missing service"),
            }
            stream
        };
        let probe = test(
            request,
            mpsc::channel(1).0,
            mpsc::channel(1).0,
            CancellationToken::new(),
        );
        let (_stream, result) = tokio::time::timeout(Duration::from_secs(6), async {
            tokio::join!(service, probe)
        })
        .await
        .unwrap_or_else(|_| panic!("{protocol} did not reach the WireGuard service"));
        let result = result.unwrap_or_else(|error| panic!("{protocol} probe failed: {error}"));
        if protocol == "telnet" {
            assert_eq!(result.kind, ProbeKind::TelnetReachable);
        } else {
            assert_eq!(
                result.server.unwrap().version.as_deref(),
                Some("8.0.1"),
                "{protocol}"
            );
        }
    }
}

async fn http_reply(stream: &mut crate::session::wireguard::TcpStream, body: &str) {
    let mut headers = Vec::new();
    while !headers.ends_with(b"\r\n\r\n") {
        headers.push(stream.read_u8().await.unwrap());
        assert!(headers.len() < 8192);
    }
    let headers = String::from_utf8(headers).unwrap().to_ascii_lowercase();
    assert!(headers.contains("host: 10.42.0.99:1234"));
    let size = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .map_or(0, |n| n.parse().unwrap());
    stream.read_exact(&mut vec![0; size]).await.unwrap();
    stream
        .write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
}

async fn redis_service(stream: &mut (impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin)) {
    for (command, reply) in [
        ("*1\r\n$4\r\nPING\r\n", "+PONG\r\n"),
        (
            "*2\r\n$4\r\nINFO\r\n$6\r\nserver\r\n",
            "$21\r\nredis_version:8.0.1\r\n\r\n",
        ),
    ] {
        let mut bytes = vec![0; command.len()];
        stream.read_exact(&mut bytes).await.unwrap();
        assert_eq!(bytes, command.as_bytes());
        stream.write_all(reply.as_bytes()).await.unwrap();
    }
}

struct JumpHost;
impl russh::server::Handler for JumpHost {
    type Error = russh::Error;
    async fn auth_password(
        &mut self,
        user: &str,
        password: &str,
    ) -> Result<russh::server::Auth, Self::Error> {
        assert_eq!((user, password), ("jump", "fixture"));
        Ok(russh::server::Auth::Accept)
    }
    async fn channel_open_direct_tcpip(
        &mut self,
        channel: russh::Channel<russh::server::Msg>,
        host: &str,
        port: u32,
        _: &str,
        _: u32,
        reply: russh::server::ChannelOpenHandle,
        _: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        assert_eq!((host, port), ("redis.internal.invalid", 6380));
        reply.accept().await;
        tokio::spawn(async move {
            redis_service(&mut channel.into_stream()).await;
        });
        Ok(())
    }
}

#[tokio::test]
async fn wireguard_reaches_the_ssh_jump_host_which_resolves_the_redis_destination() {
    let (gateway, secret, peer) = crate::session::wireguard::tests::service(106).await;
    redis_over_ssh(gateway, Some(secret), "10.42.0.99", async {
        peer.await.accept_service(22).await
    })
    .await;
}

pub(super) async fn redis_over_ssh<S>(
    gateway: VpnGateway,
    password: Option<Secret>,
    host: &str,
    accept: impl Future<Output = S>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin + 'static,
{
    use russh::{
        keys::{Algorithm, PrivateKey},
        server,
    };
    let directory = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let config = crate::config::SshConfig {
        host: host.into(),
        username: "jump".into(),
        vpn: Some(gateway.clone()),
        ..Default::default()
    };
    let mut ssh = SshOptions::from_config(
        &config,
        &Secret::new("fixture".into()),
        directory.path().join("hosts.toml"),
    );
    ssh.vpn = Some(crate::session::VpnRoute::for_probe(gateway, password));
    let (trust, mut prompts) = mpsc::channel::<HostKeyChallenge>(1);
    let request = ProbeRequest {
        profile: Profile::redis(
            "Redis",
            RedisConfig {
                host: "redis.internal.invalid".into(),
                port: 6380,
                ssh_profile: Some(crate::config::Uuid::new_v4()),
                ..Default::default()
            },
        ),
        secret: Secret::new(String::new()),
        vpn_secret: None,
        ssh: Some(ssh),
        sentinel_secret: None,
    };
    tokio::time::timeout(Duration::from_secs(8), async {
        let service = async {
            let tcp = accept.await;
            let mut config = server::Config::default();
            config
                .keys
                .push(PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap());
            let server = server::run_stream(config.into(), tcp, JumpHost)
                .await
                .unwrap();
            let question = prompts.recv().await.unwrap();
            assert_eq!(question.host, host);
            question.reply.send(true).unwrap();
            let _ = server.await;
        };
        let probe = test(request, trust, mpsc::channel(1).0, CancellationToken::new());
        let ((), result) = tokio::join!(service, probe);
        assert_eq!(
            result.unwrap().server.unwrap().version.as_deref(),
            Some("8.0.1")
        );
    })
    .await
    .unwrap();
}
