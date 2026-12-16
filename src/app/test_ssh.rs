use russh::{
    Channel, ChannelId, Pty,
    keys::{Algorithm, PrivateKey},
    server,
};
use rustterm::config::{KnownHosts, Secret, SshConfig};
use rustterm::session::{Session, SshOptions};
use std::{path::Path, sync::Arc, time::Duration};

struct Shell(Vec<u8>);
impl server::Handler for Shell {
    type Error = russh::Error;
    async fn auth_password(&mut self, _: &str, _: &str) -> Result<server::Auth, Self::Error> {
        Ok(server::Auth::Accept)
    }
    async fn channel_open_session(
        &mut self,
        _: Channel<server::Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }
    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _: &str,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
        _: &[(Pty, u32)],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)
    }
    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        session.data(channel, std::mem::take(&mut self.0))
    }
}

/// Use the real session lifecycle without an external SSH daemon or user configuration.
pub fn sessions(dir: &Path) -> (tokio::runtime::Runtime, SshConfig, [Session; 2]) {
    with_output(dir, "Ready\r\n")
}

pub fn with_output<const N: usize>(
    dir: &Path,
    output: &str,
) -> (tokio::runtime::Runtime, SshConfig, [Session; N]) {
    with_options(dir, output, |_| {})
}

pub fn with_options<const N: usize>(
    dir: &Path,
    output: &str,
    configure: impl Fn(&mut SshOptions),
) -> (tokio::runtime::Runtime, SshConfig, [Session; N]) {
    let bytes = format!("\x1b]7;file://test/srv/build\x07{output}").into_bytes();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (config, sessions) = runtime.block_on(async {
        let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let config = SshConfig {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            username: "test".into(),
            shell_integration: false,
            ..Default::default()
        };
        let public = key.public_key();
        let mut hosts = KnownHosts::default();
        hosts
            .trust(
                &config.host,
                config.port,
                public.algorithm().as_ref(),
                &public.to_openssh().unwrap(),
            )
            .unwrap();
        let path = dir.join("ssh/known_hosts.toml");
        hosts.save(&path).unwrap();
        let server = Arc::new(server::Config {
            keys: vec![key],
            ..Default::default()
        });
        tokio::spawn(async move {
            for _ in 0..N {
                let (stream, _) = listener.accept().await.unwrap();
                let server = server.clone();
                let shell = Shell(bytes.clone());
                tokio::spawn(async move {
                    if let Ok(session) = server::run_stream(server, stream, shell).await {
                        let _ = session.await;
                    }
                });
            }
        });
        let sessions: [Session; N] = std::array::from_fn(|_| {
            let mut options =
                SshOptions::from_config(&config, &Secret::new("test".into()), path.clone());
            configure(&mut options);
            Session::spawn_ssh(options, 80, 24, 100).unwrap()
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while sessions
                .iter()
                .any(|session| session.sftp().is_none() || session.current_directory().is_none())
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        (config, sessions)
    });
    (runtime, config, sessions)
}
