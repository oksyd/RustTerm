use russh::{
    Channel, ChannelId, Pty,
    keys::{Algorithm, PrivateKey},
    server,
};
use rustterm::config::{KnownHosts, Secret, SshConfig};
use rustterm::session::{Session, SshOptions};
use std::{path::Path, sync::Arc, time::Duration};

mod files;

struct Shell {
    output: Vec<u8>,
    channels: std::collections::HashMap<ChannelId, Channel<server::Msg>>,
    files: files::Files,
}
impl server::Handler for Shell {
    type Error = russh::Error;
    async fn auth_password(&mut self, _: &str, _: &str) -> Result<server::Auth, Self::Error> {
        Ok(server::Auth::Accept)
    }
    async fn channel_open_session(
        &mut self,
        channel: Channel<server::Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), channel);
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
        self.channels.remove(&channel);
        session.data(channel, std::mem::take(&mut self.output))
    }
    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        let stream = self.channels.remove(&channel).unwrap().into_stream();
        if name != "sftp" {
            return session.channel_failure(channel);
        }
        session.channel_success(channel)?;
        russh_sftp::server::run(stream, self.files.clone()).await;
        Ok(())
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
    with_session_outputs(dir, [("/srv/build", output); N], configure)
}

pub fn with_session_outputs<const N: usize>(
    dir: &Path,
    outputs: [(&str, &str); N],
    configure: impl Fn(&mut SshOptions),
) -> (tokio::runtime::Runtime, SshConfig, [Session; N]) {
    let bytes =
        outputs.map(|(path, output)| format!("\x1b]7;file://test{path}\x07{output}").into_bytes());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let path = dir.join("ssh/known_hosts.toml");
    let config = runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        serve(listener, &path, bytes)
    });
    // The server assigns outputs in accept order. Wait for each shell's OSC 7
    // before spawning the next client so the returned array keeps that order.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let sessions = std::array::from_fn(|_| {
        let mut options =
            SshOptions::from_config(&config, &Secret::new("test".into()), path.clone());
        configure(&mut options);
        let session = Session::spawn_ssh(options, 80, 24, 100).unwrap();
        let mut changes = session.subscribe_changes();
        runtime.block_on(async {
            while session.sftp().is_none() || session.current_directory().is_none() {
                tokio::time::timeout_at(deadline, changes.changed())
                    .await
                    .expect("SSH fixture did not publish its working directory")
                    .unwrap();
            }
        });
        session
    });
    (runtime, config, sessions)
}

/// Start listening on the same endpoint that previously refused the connection.
pub fn recover_gateway(socket: tokio::net::TcpSocket, path: &Path) -> tokio::runtime::Runtime {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        serve(socket.listen(2).unwrap(), path, [Vec::new(), Vec::new()]);
    });
    runtime
}

fn serve<const N: usize>(
    listener: tokio::net::TcpListener,
    path: &Path,
    bytes: [Vec<u8>; N],
) -> SshConfig {
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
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
    hosts.save(path).unwrap();
    let mut server = server::Config::default();
    server.keys.push(key);
    let server = Arc::new(server);
    tokio::spawn(async move {
        for output in bytes {
            let (stream, _) = listener.accept().await.unwrap();
            let server = server.clone();
            let shell = Shell {
                output,
                channels: Default::default(),
                files: Default::default(),
            };
            tokio::spawn(async move {
                if let Ok(session) = server::run_stream(server, stream, shell).await {
                    let _ = session.await;
                }
            });
        }
    });
    config
}
