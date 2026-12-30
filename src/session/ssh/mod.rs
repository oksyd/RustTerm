use crate::session::state::LifecycleEvent;

use crate::i18n::messages as i18n_key;

mod broker;
pub(super) mod connection;
mod dial;
mod forwarding;
mod wire;

const OUTPUT_CHUNK_BYTES: usize = 8 * 1024;

#[cfg(test)]
mod isolation_tests;

#[cfg(test)]
pub(super) fn test_server_config(key: russh::keys::PrivateKey) -> Arc<russh::server::Config> {
    let mut config = russh::server::Config::default();
    config.keys.push(key);
    config.auth_rejection_time = Duration::ZERO;
    config.auth_rejection_time_initial = Some(Duration::ZERO);
    Arc::new(config)
}

pub use connection::HostKeyChallenge;
pub(crate) use connection::{SshRoute, connect_desktop_tunnel, connect_tunnel};
pub use forwarding::{
    DiscoveredService, DiscoveryStatus, ForwardController, ForwardRegistry, ForwardSettings,
    ForwardState, ForwardStatus,
};

use super::{
    ActorCommand, AuthenticationChallenge, FailureKind, SessionState, actor,
    protection::ShellStartup,
    state::Shared,
    transport::{
        IO_TIMEOUT, OUTPUT_CAPACITY, Output, Transport, WRITE_CAPACITY, WRITE_STALL_TIMEOUT,
        WriteCommand, write_all_cancellable,
    },
};
use crate::config::{AuthMethod, ForwardKind, Secret, SshConfig, known_hosts::normalize_host};
use crate::network::tunnel::SshResult;
use crate::terminal::Terminal;
use connection::{Ui, connect_authenticated};
use russh::{ChannelMsg, client};
use std::future::Future;
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};
use zeroize::Zeroize;

/// Response time on the authenticated SSH session, up to the forwarding host.
#[derive(Clone, Copy, Default)]
pub struct SshLatency {
    /// Local receipt time and elapsed time of the last completed probe.
    pub last_reply: Option<(Instant, Duration)>,
    pub pending_since: Option<Instant>,
}

/// Secrets are intentionally excluded from Debug and serialization.
#[derive(Clone)]
pub enum SshAuth {
    Password(String),
    PrivateKey {
        path: PathBuf,
        passphrase: Option<String>,
    },
    ManagedKey {
        id: crate::config::Uuid,
        passphrase: Option<String>,
    },
    UnboundPrivateKey,
    Agent {
        socket: Option<PathBuf>,
    },
    KeyboardInteractive,
}
impl Drop for SshAuth {
    fn drop(&mut self) {
        match self {
            Self::Password(value) => value.zeroize(),
            Self::PrivateKey { passphrase, .. } | Self::ManagedKey { passphrase, .. } => {
                if let Some(value) = passphrase {
                    value.zeroize();
                }
            }
            Self::UnboundPrivateKey | Self::Agent { .. } | Self::KeyboardInteractive => {}
        }
    }
}
#[derive(Clone)]
pub struct SshOptions {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth: SshAuth,
    pub vpn: Option<super::VpnRoute>,
    pub known_hosts_path: PathBuf,
    pub timeout_secs: u64,
    pub keepalive_secs: u64,
    pub keepalive_max: usize,
    pub shell_integration: bool,
    pub production_protection: bool,
    pub jump_hosts: Vec<crate::config::SshJumpHost>,
    pub forwards: Vec<crate::config::PortForward>,
    pub auto_forward: crate::config::ssh::AutoForwardConfig,
    pub forwarding_registry: Option<(ForwardRegistry, crate::config::Uuid)>,
    pub authentication: Option<mpsc::Sender<AuthenticationChallenge>>,
}
impl SshOptions {
    pub fn from_config(config: &SshConfig, secret: &Secret, known_hosts_path: PathBuf) -> Self {
        let auth = match &config.auth {
            AuthMethod::Password { .. } => SshAuth::Password(secret.expose().to_owned()),
            AuthMethod::PrivateKey { path, .. } => SshAuth::PrivateKey {
                path: path.clone(),
                passphrase: (!secret.expose().is_empty()).then(|| secret.expose().to_owned()),
            },
            AuthMethod::ManagedKey { id, .. } => SshAuth::ManagedKey {
                id: *id,
                passphrase: (!secret.expose().is_empty()).then(|| secret.expose().to_owned()),
            },
            AuthMethod::UnboundPrivateKey => SshAuth::UnboundPrivateKey,
            AuthMethod::Agent { socket } => SshAuth::Agent {
                socket: socket.clone(),
            },
            AuthMethod::KeyboardInteractive => SshAuth::KeyboardInteractive,
        };
        Self {
            host: config.host.clone(),
            port: config.port,
            username: config.username.clone(),
            auth,
            vpn: config.vpn.clone().map(Into::into),
            known_hosts_path,
            timeout_secs: config.timeout_secs,
            keepalive_secs: config.keepalive_secs,
            keepalive_max: config.keepalive_max,
            shell_integration: config.shell_integration,
            production_protection: config.production_protection,
            jump_hosts: config.jump_hosts.clone(),
            forwards: config.forwards.clone(),
            auto_forward: config.auto_forward.clone(),
            forwarding_registry: None,
            authentication: None,
        }
    }
}

pub(super) async fn run(
    options: SshOptions,
    terminal: Terminal,
    columns: u16,
    rows: u16,
    commands: mpsc::Receiver<ActorCommand>,
    shared: Arc<Shared>,
) {
    let result = connect(options, columns, rows, shared.clone()).await;
    let transport = match result {
        Ok(transport) => Some(transport),
        Err((kind, message)) => {
            if !matches!(shared.current_state(), SessionState::Failed { .. }) {
                if shared.io_stop.is_cancelled() {
                    shared.transition(LifecycleEvent::Disconnected { exit_code: None });
                } else {
                    shared.transition(LifecycleEvent::failed(kind, message));
                }
            }
            None
        }
    };
    actor::run(terminal, commands, shared, transport).await;
}

async fn stage<T, E: std::fmt::Display>(
    future: impl Future<Output = std::result::Result<T, E>>,
    timeout: Duration,
    kind: FailureKind,
    shared: &Shared,
) -> SshResult<T> {
    connection::stage(future, timeout, kind, &shared.io_stop).await
}
async fn connect(
    mut options: SshOptions,
    columns: u16,
    rows: u16,
    shared: Arc<Shared>,
) -> SshResult<Transport> {
    let timeout = Duration::from_secs(options.timeout_secs.clamp(1, 600));
    let protection = super::SessionProtection::from(options.production_protection);
    for rule in &mut options.forwards {
        rule.bind_host = normalize_host(&rule.bind_host)
            .map_err(|error| (FailureKind::Protocol, error.to_string()))?;
        if rule.kind != ForwardKind::Dynamic {
            rule.destination_host = normalize_host(&rule.destination_host)
                .map_err(|error| (FailureKind::Protocol, error.to_string()))?;
        }
    }
    let mut handle = connect_authenticated(
        options.clone(),
        Ui::Terminal(shared.clone()),
        shared.io_stop.child_token(),
    )
    .await?
    .handle;
    crate::connection_progress::Step::Shell.begin();
    let mut startup_output = Vec::new();
    let mut channel = stage(
        handle.channel_open_session(),
        timeout,
        FailureKind::Protocol,
        &shared,
    )
    .await?;
    stage(
        channel.request_pty(
            true,
            "xterm-256color",
            u32::from(columns),
            u32::from(rows),
            0,
            0,
            &[(russh::Pty::IUTF8, 1)],
        ),
        timeout,
        FailureKind::Protocol,
        &shared,
    )
    .await?;
    expect_success(
        &mut channel,
        timeout,
        &shared,
        (
            FailureKind::Protocol,
            i18n_key::CONNECTIONS_THE_SERVER_REFUSED_TO_ALLOCATE_A_PTY,
        ),
        &mut startup_output,
    )
    .await?;
    let refusal = match protection.shell_startup(options.shell_integration) {
        ShellStartup::Integrated => {
            stage(
                channel.exec(true, crate::terminal::integration::remote_command()),
                timeout,
                FailureKind::Protocol,
                &shared,
            )
            .await?;
            (
                FailureKind::ShellIntegrationRefused,
                i18n_key::CONNECTIONS_SSH_SHELL_INTEGRATION_REFUSED,
            )
        }
        ShellStartup::Plain => {
            stage(
                channel.request_shell(true),
                timeout,
                FailureKind::Protocol,
                &shared,
            )
            .await?;
            (
                FailureKind::Protocol,
                i18n_key::CONNECTIONS_THE_SERVER_REFUSED_TO_START_A_SHELL,
            )
        }
    };
    expect_success(&mut channel, timeout, &shared, refusal, &mut startup_output).await?;
    let (mut reader, writer) = channel.split();
    let (output_tx, output) = mpsc::channel(OUTPUT_CAPACITY);
    let (input, mut write_rx) = mpsc::channel(WRITE_CAPACITY);
    let (exit_tx, exit) = oneshot::channel();
    let read_output = output_tx.clone();
    let read_shared = shared.clone();
    let reader_task = tokio::spawn(async move {
        for bytes in startup_output {
            if !send_output(&read_output, Output::Data(bytes), &read_shared).await {
                break;
            }
        }
        let mut code = None;
        let mut exit_tx = Some(exit_tx);
        let mut eof_sent = false;
        loop {
            // WireStream closes the underlying transport. Drain messages
            // already accepted by russh before observing channel closure.
            let message = reader.wait().await;
            match message {
                Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                    if !send_data(&read_output, &data).await {
                        break;
                    }
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => {
                    code = Some(exit_status);
                    if let Some(exit_tx) = exit_tx.take() {
                        let _ = exit_tx.send(Ok(code));
                    }
                }
                Some(ChannelMsg::ExitSignal { .. }) => {
                    code = None;
                    if let Some(exit_tx) = exit_tx.take() {
                        let _ = exit_tx.send(Ok(code));
                    }
                    *read_shared
                        .remote_failure
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some((
                        FailureKind::RemoteClosed,
                        crate::i18n::tr(
                            i18n_key::CONNECTIONS_THE_REMOTE_SHELL_WAS_TERMINATED_BY_A_SIGNAL,
                        )
                        .into(),
                    ));
                }
                Some(ChannelMsg::Close) | None => break,
                // EOF and exit-status are independent SSH messages. Forward
                // each immediately so the actor can bound an incomplete close.
                Some(ChannelMsg::Eof) if !eof_sent => {
                    send_output(&read_output, Output::Eof, &read_shared).await;
                    eof_sent = true;
                }
                _ => {}
            }
        }
        if let Some(exit_tx) = exit_tx.take() {
            let _ = exit_tx.send(Ok(code));
        }
        if !eof_sent {
            send_output(&read_output, Output::Eof, &read_shared).await;
        }
    });
    let write_shared = shared.clone();
    let write_output = output_tx.clone();
    let writer_task = tokio::spawn(async move {
        let mut data_writer = writer.make_writer();
        loop {
            let command = tokio::select! { _=write_shared.io_stop.cancelled()=>break, command=write_rx.recv()=>command };
            let Some(command) = command else {
                break;
            };
            let tracked = matches!(&command, WriteCommand::UserInput(_));
            let result = match command {
                WriteCommand::Data(bytes) | WriteCommand::UserInput(bytes) => {
                    write_all_cancellable(
                        &mut data_writer,
                        &bytes,
                        &write_shared.io_stop,
                        WRITE_STALL_TIMEOUT,
                    )
                    .await
                    .map_err(|error| {
                        let kind = if error.kind() == std::io::ErrorKind::TimedOut {
                            FailureKind::Timeout
                        } else {
                            FailureKind::Write
                        };
                        (kind, error.to_string())
                    })
                }
                WriteCommand::Resize(cols, rows) => {
                    stage(
                        writer.window_change(u32::from(cols), u32::from(rows), 0, 0),
                        WRITE_STALL_TIMEOUT,
                        FailureKind::Resize,
                        &write_shared,
                    )
                    .await
                }
            };
            if tracked && result.is_ok() {
                write_shared.input_completed();
            }
            if let Err((kind, message)) = result {
                if !write_shared.io_stop.is_cancelled() {
                    send_output(&write_output, Output::Error(kind, message), &write_shared).await;
                }
                break;
            }
        }
    });
    drop(output_tx);
    let (sftp, sftp_open) = crate::session::sftp::SftpClient::new(shared.io_stop.clone());
    *shared.sftp.lock().unwrap_or_else(|e| e.into_inner()) = Some(sftp);
    let (resources, resource_requests) =
        crate::session::ResourceClient::new(protection, shared.io_stop.clone()).unzip();
    *shared.resources.lock().unwrap_or_else(|e| e.into_inner()) = resources;
    let (forwarding, forwarding_task) = match options.forwarding_registry.take() {
        Some((registry, id)) => (
            registry.acquire(id, options, shared.io_stop.clone()).await,
            None,
        ),
        None => {
            let (controller, task) = forwarding::start(options, shared.io_stop.clone());
            (controller, Some(task))
        }
    };
    *shared.forwarding.lock().unwrap_or_else(|e| e.into_inner()) = Some(forwarding);
    let monitor_shared = shared.clone();
    let monitor = tokio::spawn(async move {
        // The shell reader observes connection closure and wakes the actor;
        // HostVerifier records its cause before russh releases that reader.
        // Pending control requests borrow the handle until cancellation, then
        // release it so its I/O task can be joined below.
        broker::run_shell(
            &handle,
            sftp_open,
            resource_requests,
            &monitor_shared.io_stop,
        )
        .await;
        monitor_shared
            .sftp
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        monitor_shared
            .resources
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        // WireStream wakes russh's internal I/O task even if the peer never
        // reads again. Waiting for the handle observes its actual shutdown.
        let _ = tokio::time::timeout(IO_TIMEOUT, &mut handle).await;
    });
    crate::connection_progress::Progress::ready();
    shared.transition(LifecycleEvent::Connected);
    Ok(Transport {
        output,
        input,
        exit,
        tasks: [
            Some(reader_task),
            Some(writer_task),
            Some(monitor),
            forwarding_task,
        ]
        .into_iter()
        .flatten()
        .collect(),
        reaper: None,
    })
}
async fn expect_success(
    channel: &mut russh::Channel<client::Msg>,
    timeout: Duration,
    shared: &Shared,
    refusal: (FailureKind, &'static str),
    pending: &mut Vec<Vec<u8>>,
) -> SshResult<()> {
    let accepted = stage(
        async {
            loop {
                match channel.wait().await {
                    Some(ChannelMsg::Success) => return Ok(true),
                    Some(ChannelMsg::Failure) => return Ok(false),
                    // Flow-control notifications are independent of request
                    // acknowledgements; Ctrl-S/Ctrl-Q stay owned by the remote PTY.
                    Some(ChannelMsg::WindowAdjusted { .. } | ChannelMsg::XonXoff { .. }) => {}
                    Some(ChannelMsg::Data { data })
                    | Some(ChannelMsg::ExtendedData { data, .. }) => {
                        let used: usize = pending.iter().map(Vec::len).sum();
                        if used.saturating_add(data.len()) > OUTPUT_CAPACITY * OUTPUT_CHUNK_BYTES {
                            return Err(crate::i18n::tr(
                                i18n_key::CONNECTIONS_SSH_STARTUP_OUTPUT_EXCEEDED_THE_BUFFER_LIMIT,
                            ));
                        }
                        pending.push(data.to_vec());
                    }
                    Some(ChannelMsg::Close | ChannelMsg::Eof) | None => {
                        return Err(crate::i18n::tr(
                            i18n_key::CONNECTIONS_SSH_STARTUP_CHANNEL_CLOSED,
                        ));
                    }
                    _ => {
                        return Err(crate::i18n::tr(
                            i18n_key::CONNECTIONS_SSH_STARTUP_UNEXPECTED_REPLY,
                        ));
                    }
                }
            }
        },
        timeout,
        FailureKind::Protocol,
        shared,
    )
    .await?;
    if accepted {
        Ok(())
    } else {
        Err((refusal.0, crate::i18n::tr(refusal.1).to_owned()))
    }
}
async fn send_data(sender: &mpsc::Sender<Output>, data: &[u8]) -> bool {
    for chunk in data.chunks(OUTPUT_CHUNK_BYTES) {
        if sender.send(Output::Data(chunk.to_vec())).await.is_err() {
            return false;
        }
    }
    true
}

async fn send_output(sender: &mpsc::Sender<Output>, output: Output, _shared: &Shared) -> bool {
    // Shutdown continues draining this bounded queue while joining workers.
    // Cancelling here would silently discard an already received output chunk.
    sender.send(output).await.is_ok()
}
