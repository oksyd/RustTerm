//! Shared SSH authentication and pinned-host verification for terminal and
//! direct-tcpip transports. This module never starts a shell or allocates a PTY.
use crate::session::state::LifecycleEvent;

use crate::connection_progress::{Progress, Step};
use crate::i18n::messages as i18n_key;

use super::{
    SshAuth, SshOptions,
    broker::{self, TcpRequest},
    forwarding::ForwardController,
};
use crate::config::{HostKey, HostKeyStatus, KnownHosts};
#[cfg(test)]
use crate::session::SessionState;
use crate::session::{
    AuthenticationChallenge, AuthenticationPrompt, AuthenticationService, FailureKind,
    HostKeyFingerprint, state::Shared,
};
use anyhow::Result;
use russh::{
    client,
    keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate},
};
use std::{
    future::Future,
    io::ErrorKind,
    pin::Pin,
    task::{Context as TaskContext, Poll},
};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

/// Approve only after independently verifying the fingerprint. Dropping the
/// reply rejects this connection; no authentication precedes a true reply.
pub struct HostKeyChallenge {
    pub previous: Vec<HostKeyFingerprint>,
    pub is_jump: bool,
    pub host: String,
    pub port: u16,
    pub algorithm: String,
    pub fingerprint: String,
    pub reply: oneshot::Sender<bool>,
}

// Keep network credit separate from queued application output. The library's
// receive-window default supports high-bandwidth links; queued terminal messages
// remain bounded to one MiB of maximum-size data packets per channel.
pub(super) fn receive_config() -> client::Config {
    client::Config {
        channel_buffer_size: 32,
        maximum_packet_size: 32 * 1024,
        ..Default::default()
    }
}

// russh awaits channel delivery on the SSH read loop. A dedicated tunnel
// must be able to absorb a window of full-size packets before the consumer
// runs, or even replies to SSH control requests can get stuck behind it.
pub(super) fn tunnel_receive_config() -> client::Config {
    let mut config = receive_config();
    config.channel_buffer_size = config.window_size.div_ceil(config.maximum_packet_size) as usize;
    config
}

pub(super) type SshResult<T> = std::result::Result<T, (FailureKind, String)>;

#[derive(Default)]
pub(in crate::session) struct TunnelInfo {
    server_identification: OnceLock<String>,
    failure: OnceLock<ErrorKind>,
}

#[derive(Clone)]
pub(in crate::session) enum Ui {
    Terminal(Arc<Shared>),
    Tunnel {
        trust: mpsc::Sender<HostKeyChallenge>,
        closed: CancellationToken,
        info: Arc<TunnelInfo>,
    },
    Forwarding {
        controller: ForwardController,
        closed: CancellationToken,
    },
}
struct Verification {
    ui: Ui,
    stop: CancellationToken,
    review_time: tokio::sync::Mutex<Duration>,
    failure: Mutex<Option<(FailureKind, String)>>,
}
impl Verification {
    async fn handshake_timeout(&self, timeout: Duration) {
        let original = Instant::now() + timeout;
        let mut deadline = original;
        loop {
            tokio::time::sleep_until(deadline).await;
            // If a review is open, wait for its full duration to be recorded.
            deadline = original + *self.review_time.lock().await;
            if Instant::now() >= deadline {
                return;
            }
        }
    }

    fn fail(&self, kind: FailureKind, message: impl Into<String>) {
        let message = message.into();
        if let Ui::Terminal(shared) = &self.ui {
            shared.transition(LifecycleEvent::failed(kind, message.clone()));
        }
        *self.failure.lock().unwrap_or_else(|e| e.into_inner()) = Some((kind, message));
    }
}
pub(super) struct HostVerifier {
    progress: Progress,
    is_jump: bool,
    host: String,
    port: u16,
    path: PathBuf,
    verification: Arc<Verification>,
    _parents: Vec<client::Handle<HostVerifier>>,
    forwarding: Option<ForwardController>,
}
impl HostVerifier {
    async fn verify_pin(&self, presented: &HostKey, fingerprint: String) -> Result<bool> {
        let state = &self.verification;
        let port = self.port;
        loop {
            let (path, host, key) = (self.path.clone(), self.host.clone(), presented.clone());
            let status = tokio::task::spawn_blocking(move || {
                KnownHosts::load(&path)
                    .map(|known| known.check(&host, port, &key.algorithm, &key.public_key))
            })
            .await??;
            if state.stop.is_cancelled() {
                return Ok(false);
            }
            let trusted = match status {
                HostKeyStatus::Trusted => return Ok(true),
                HostKeyStatus::Changed { trusted } => trusted,
                HostKeyStatus::Unknown => Vec::new(),
            };
            if matches!(&state.ui, Ui::Forwarding { .. }) {
                self.reject_unverified_forward(
                    &presented.algorithm,
                    &fingerprint,
                    !trusted.is_empty(),
                );
                return Ok(false);
            }
            let previous = trusted
                .iter()
                .map(|key| {
                    Ok(HostKeyFingerprint {
                        algorithm: key.algorithm.clone(),
                        fingerprint: key.fingerprint()?,
                    })
                })
                .collect::<crate::config::Result<Vec<_>>>()?;
            if !self
                .confirm(&presented.algorithm, fingerprint.clone(), previous)
                .await
            {
                if !state.stop.is_cancelled() {
                    state.fail(
                        FailureKind::HostKeyRejected,
                        crate::i18n::tr(i18n_key::CONNECTIONS_THE_HOST_KEY_WAS_REJECTED),
                    );
                }
                return Ok(false);
            }
            let (path, host, key) = (self.path.clone(), self.host.clone(), presented.clone());
            let saved = tokio::task::spawn_blocking(move || {
                KnownHosts::replace_if_unchanged_and_save(&path, &host, port, &trusted, &key)
            })
            .await??;
            if state.stop.is_cancelled() {
                return Ok(false);
            }
            if saved {
                return Ok(match &state.ui {
                    Ui::Terminal(shared) => shared.transition(LifecycleEvent::Connecting),
                    Ui::Tunnel { .. } | Ui::Forwarding { .. } => true,
                });
            }
            // The record changed during review. Only a new decision can replace it.
        }
    }

    fn reject_unverified_forward(&self, algorithm: &str, fingerprint: &str, changed: bool) {
        let (kind, message) = if changed {
            (FailureKind::HostKeyMismatch, crate::trf!(
                i18n_key::CONNECTIONS_THE_KEY_FOR_HOST_PORT_HAS_CHANGED_ALGORITHM_FINGERPRINT_AUTHENTICATION,
                host = self.host, port = self.port, algorithm = algorithm, fingerprint = fingerprint
            ))
        } else {
            (FailureKind::HostKeyRejected, crate::trf!(
                i18n_key::CONNECTIONS_THE_FORWARDING_CONNECTION_DOES_NOT_TRUST_HOST_PORT_ALGORITHM_FINGERPRINT,
                host = self.host, port = self.port, algorithm = algorithm, fingerprint = fingerprint
            ))
        };
        self.verification.fail(kind, message);
    }

    async fn confirm(
        &self,
        algorithm: &str,
        fingerprint: String,
        previous: Vec<HostKeyFingerprint>,
    ) -> bool {
        let state = &self.verification;
        let (reply, answer) = oneshot::channel();
        // Only the handshake timer shares this lock. Cancellation stays independent.
        let mut review_time = state.review_time.lock().await;
        let started = Instant::now();
        let delivered = match &state.ui {
            Ui::Terminal(shared) => {
                let review_id = uuid::Uuid::new_v4();
                *shared.trust.lock().unwrap_or_else(|e| e.into_inner()) = Some((review_id, reply));
                shared.transition(LifecycleEvent::WaitingHostKey {
                    review_id,
                    previous,
                    is_jump: self.is_jump,
                    host: self.host.clone(),
                    port: self.port,
                    algorithm: algorithm.into(),
                    fingerprint,
                })
            }
            Ui::Tunnel { trust, .. } => {
                let challenge = HostKeyChallenge {
                    previous,
                    is_jump: self.is_jump,
                    host: self.host.clone(),
                    port: self.port,
                    algorithm: algorithm.into(),
                    fingerprint,
                    reply,
                };
                tokio::select! { biased; _ = state.stop.cancelled() => false, sent = trust.send(challenge) => sent.is_ok() }
            }
            Ui::Forwarding { .. } => false,
        };
        let accepted = delivered
            && tokio::select! {
                biased;
                _ = state.stop.cancelled() => false,
                accepted = answer => accepted.unwrap_or(false),
            };
        *review_time += started.elapsed();
        drop(review_time);
        if let Ui::Terminal(shared) = &state.ui {
            shared
                .trust
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
        }
        accepted && !state.stop.is_cancelled()
    }
}

impl client::Handler for HostVerifier {
    type Error = anyhow::Error;
    async fn kex_done(
        &mut self,
        _: Option<&[u8]>,
        _: &russh::Names,
        session: &mut client::Session,
    ) -> Result<()> {
        if !self.is_jump
            && let Ui::Tunnel { info, .. } = &self.verification.ui
            && let Ok(id) = std::str::from_utf8(session.remote_sshid())
        {
            let _ = info
                .server_identification
                .set(id.chars().take(255).collect());
        }
        Ok(())
    }
    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: russh::Channel<client::Msg>,
        connected_address: &str,
        connected_port: u32,
        _: &str,
        _: u32,
        reply: client::ChannelOpenHandle,
        _: &mut client::Session,
    ) -> Result<()> {
        if !self.verification.stop.is_cancelled()
            && let Some(forwarding) = &self.forwarding
        {
            forwarding.incoming(channel, connected_address, connected_port, reply);
        }
        Ok(())
    }
    async fn check_server_key(&mut self, server_key: &PublicKeyOrCertificate) -> Result<bool> {
        let state = &self.verification;
        if state.stop.is_cancelled() {
            return Ok(false);
        }
        if server_key.certificate().is_some() {
            state.fail(FailureKind::HostKeyRejected, crate::i18n::tr(i18n_key::CONNECTIONS_ONLY_PINNED_HOST_PUBLIC_KEYS_ARE_SUPPORTED_HOST_CERTIFICATES_ARE));
            return Ok(false);
        }
        let key = server_key.public_key();
        let presented = HostKey {
            algorithm: key.algorithm().to_string(),
            public_key: key.to_openssh()?,
        };
        match self
            .verify_pin(&presented, key.fingerprint(HashAlg::Sha256).to_string())
            .await
        {
            Ok(verified) => Ok(verified),
            Err(error) => {
                state.fail(FailureKind::KnownHosts, error.to_string());
                Ok(false)
            }
        }
    }

    async fn disconnected(&mut self, reason: client::DisconnectReason<Self::Error>) -> Result<()> {
        if !self.verification.stop.is_cancelled() {
            if let Ui::Tunnel { info, .. } = &self.verification.ui {
                // Record the first hop failure before waking the broker or
                // releasing channel readers. Don't retain the peer's text.
                let _ = info.failure.set(tunnel_failure(&reason));
            }
            self.progress.tunnel_lost();
        }
        if let Ui::Tunnel { closed, .. } | Ui::Forwarding { closed, .. } = &self.verification.ui {
            // Connection completion is separate from user cancellation so an
            // authentication error is not replaced by a cancelled-stage error.
            closed.cancel();
        }
        match reason {
            client::DisconnectReason::ReceivedDisconnect(_) => Ok(()),
            client::DisconnectReason::Error(error) => {
                // Record the cause before russh releases the channel readers.
                // Their EOF can otherwise make actor cleanup cancel the monitor
                // before it observes the completed connection handle.
                if !self.verification.stop.is_cancelled()
                    && let Ui::Terminal(shared) = &self.verification.ui
                {
                    shared
                        .remote_failure
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get_or_insert_with(|| (FailureKind::RemoteClosed, error.to_string()));
                }
                Err(error)
            }
        }
    }
}

fn tunnel_failure(reason: &client::DisconnectReason<anyhow::Error>) -> ErrorKind {
    let client::DisconnectReason::Error(error) = reason else {
        return ErrorKind::UnexpectedEof;
    };
    match error.downcast_ref::<russh::Error>() {
        Some(russh::Error::KeepaliveTimeout | russh::Error::InactivityTimeout) => {
            ErrorKind::TimedOut
        }
        Some(russh::Error::Disconnect) => ErrorKind::UnexpectedEof,
        Some(russh::Error::IO(error)) => error.kind(),
        _ => error
            .downcast_ref::<std::io::Error>()
            .map_or(ErrorKind::Other, std::io::Error::kind),
    }
}

pub(super) async fn stage<T, E: std::fmt::Display>(
    future: impl Future<Output = std::result::Result<T, E>>,
    timeout: Duration,
    kind: FailureKind,
    stop: &CancellationToken,
) -> SshResult<T> {
    let result = tokio::select! {
        biased;
        _ = stop.cancelled() => return Err((FailureKind::Network, crate::i18n::tr(i18n_key::CONNECTIONS_CONNECTION_CANCELLED).into())),
        result = tokio::time::timeout(timeout, future) => match result {
            Ok(Ok(value)) => Ok(value), Ok(Err(error)) => Err((kind, error.to_string())),
            Err(_) => Err((FailureKind::Timeout, crate::i18n::tr(i18n_key::CONNECTIONS_AN_SSH_CONNECTION_STAGE_TIMED_OUT).into())),
        }
    };
    if result.is_err() && matches!(kind, FailureKind::Dns | FailureKind::Network) {
        Progress::ssh_unreachable();
    }
    result
}

pub(super) async fn connect_authenticated(
    mut options: SshOptions,
    ui: Ui,
    stop: CancellationToken,
) -> SshResult<client::Handle<HostVerifier>> {
    let guard = stop.clone().drop_guard();
    Step::Ssh.begin();
    if options.jump_hosts.len() > 8 {
        return Err((
            FailureKind::Protocol,
            crate::i18n::tr(i18n_key::CONNECTIONS_TOO_MANY_SSH_JUMP_HOSTS_OR_PORT_FORWARDS).into(),
        ));
    }
    options.host = crate::config::known_hosts::normalize_host(&options.host)
        .map_err(|error| (FailureKind::Dns, error.to_string()))?;
    for hop in &mut options.jump_hosts {
        hop.validate()
            .map_err(|error| (FailureKind::Protocol, error.to_string()))?;
        hop.host = crate::config::known_hosts::normalize_host(&hop.host)
            .map_err(|error| (FailureKind::Dns, error.to_string()))?;
    }
    crate::config::ssh::validate_forwards(&options.forwards)
        .map_err(|error| (FailureKind::Protocol, error.to_string()))?;
    options
        .auto_forward
        .validate()
        .map_err(|error| (FailureKind::Protocol, error.to_string()))?;
    let timeout = Duration::from_secs(options.timeout_secs.clamp(1, 600));
    let mut parents: Vec<client::Handle<HostVerifier>> = Vec::new();
    for (index, hop) in options.jump_hosts.iter().enumerate() {
        let step = Step::Jump(index + 1);
        step.begin();
        let stream = if let Some(parent) = parents.last() {
            let channel = stage(
                parent.channel_open_direct_tcpip(&hop.host, u32::from(hop.port), "127.0.0.1", 0),
                timeout,
                FailureKind::Network,
                &stop,
            )
            .await?;
            Some(Box::new(channel.into_stream()) as Box<dyn SshStream>)
        } else {
            None
        };
        let auth = if hop.unbound_identity {
            SshAuth::UnboundPrivateKey
        } else if let Some(id) = hop.managed_key {
            SshAuth::ManagedKey {
                id,
                passphrase: None,
            }
        } else {
            match &hop.identity_file {
                Some(path) => SshAuth::PrivateKey {
                    path: path.clone(),
                    passphrase: None,
                },
                None => SshAuth::Agent {
                    socket: hop.agent_socket.clone(),
                },
            }
        };
        let hop_options = SshOptions {
            host: hop.host.clone(),
            port: hop.port,
            username: hop.username.clone(),
            auth,
            vpn: options.vpn.clone(),
            known_hosts_path: options.known_hosts_path.clone(),
            timeout_secs: options.timeout_secs,
            keepalive_secs: options.keepalive_secs,
            keepalive_max: options.keepalive_max,
            shell_integration: false,
            production_protection: false,
            jump_hosts: Vec::new(),
            forwards: Vec::new(),
            auto_forward: Default::default(),
            forwarding_registry: None,
            authentication: options.authentication.clone(),
        };
        parents.push(
            connect_one(
                hop_options,
                ui.clone(),
                stop.clone(),
                stream,
                Vec::new(),
                None,
                true,
            )
            .await?,
        );
        step.passed();
    }
    Step::Ssh.begin();
    let stream = if let Some(parent) = parents.last() {
        let channel = stage(
            parent.channel_open_direct_tcpip(
                &options.host,
                u32::from(options.port),
                "127.0.0.1",
                0,
            ),
            timeout,
            FailureKind::Network,
            &stop,
        )
        .await?;
        Some(Box::new(channel.into_stream()) as Box<dyn SshStream>)
    } else {
        None
    };
    // Only the final host owns the remote listeners. Jump hosts cannot route
    // unsolicited forwarded channels through the target's listener registry.
    let forwarding = match &ui {
        Ui::Forwarding { controller, .. } => Some(controller.clone()),
        _ => None,
    };
    let handle = connect_one(options, ui, stop, stream, parents, forwarding, false).await?;
    guard.disarm();
    Ok(handle)
}

trait SshStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> SshStream for T {}

async fn connect_one(
    mut options: SshOptions,
    ui: Ui,
    stop: CancellationToken,
    stream: Option<Box<dyn SshStream>>,
    parents: Vec<client::Handle<HostVerifier>>,
    forwarding: Option<ForwardController>,
    is_jump: bool,
) -> SshResult<client::Handle<HostVerifier>> {
    let guard = stop.clone().drop_guard();
    let timeout = Duration::from_secs(options.timeout_secs.clamp(1, 600));
    let stream: Box<dyn SshStream> = if let Some(stream) = stream {
        stream
    } else if let Some(vpn) = &options.vpn {
        Box::new(
            stage(
                vpn.open(&options.host, options.port),
                timeout,
                FailureKind::Network,
                &stop,
            )
            .await?,
        )
    } else {
        let addresses = stage(
            tokio::net::lookup_host((options.host.as_str(), options.port)),
            timeout,
            FailureKind::Dns,
            &stop,
        )
        .await?
        .collect::<Vec<_>>();
        if addresses.is_empty() {
            Progress::ssh_unreachable();
            return Err((
                FailureKind::Dns,
                crate::i18n::tr(i18n_key::CONNECTIONS_THE_HOSTNAME_DID_NOT_RESOLVE_TO_AN_ADDRESS)
                    .into(),
            ));
        }
        let stream = stage(
            super::dial::connect(addresses),
            timeout,
            FailureKind::Network,
            &stop,
        )
        .await?;
        stream
            .set_nodelay(true)
            .map_err(|error| (FailureKind::Network, error.to_string()))?;
        Box::new(stream)
    };
    let config = Arc::new(client::Config {
        keepalive_interval: (options.keepalive_secs > 0)
            .then(|| Duration::from_secs(options.keepalive_secs)),
        keepalive_max: options.keepalive_max.max(1),
        nodelay: true,
        ..match &ui {
            Ui::Tunnel { .. } => tunnel_receive_config(),
            _ => receive_config(),
        }
    });
    let verification = Arc::new(Verification {
        ui,
        stop: stop.clone(),
        review_time: Default::default(),
        failure: Mutex::new(None),
    });
    let verifier = HostVerifier {
        progress: Progress::current(),
        is_jump,
        host: options.host.clone(),
        port: options.port,
        path: options.known_hosts_path.clone(),
        verification: verification.clone(),
        _parents: parents,
        forwarding,
    };
    let connection =
        client::connect_stream(config, CancelStream::new(stream, stop.clone()), verifier);
    let mut handle = tokio::select! {
        biased;
        _ = stop.cancelled() => return Err((FailureKind::Network, crate::i18n::tr(i18n_key::CONNECTIONS_CONNECTION_CANCELLED).into())),
        result = connection => result.map_err(|error| verification.failure.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or((FailureKind::Protocol, error.to_string())))?,
        _ = verification.handshake_timeout(timeout) => return Err((FailureKind::Timeout, crate::i18n::tr(i18n_key::CONNECTIONS_SSH_HANDSHAKE_TIMED_OUT).into())),
    };
    if !is_jump {
        Step::Ssh.passed();
        Step::SshAuthentication.begin();
    }
    if let Ui::Terminal(shared) = &verification.ui
        && !shared.transition(LifecycleEvent::WaitingAuthentication)
    {
        return Err((
            FailureKind::Network,
            crate::i18n::tr(i18n_key::CONNECTIONS_CONNECTION_CANCELLED).into(),
        ));
    }
    let authenticated = match &mut options.auth {
        SshAuth::Password(password) => {
            let password = Zeroizing::new(std::mem::take(password));
            stage(
                handle.authenticate_password(&options.username, password.as_str()),
                timeout,
                FailureKind::Authentication,
                &stop,
            )
            .await?
        }
        SshAuth::PrivateKey { path, passphrase } => {
            let source = KeySource::External(path.clone());
            let passphrase = passphrase.take().map(Zeroizing::new);
            authenticate_key(
                source,
                passphrase,
                &mut handle,
                &options,
                &verification.ui,
                timeout,
                &stop,
            )
            .await?
        }
        SshAuth::ManagedKey { id, passphrase } => {
            let directory = options
                .known_hosts_path
                .parent()
                .filter(|p| p.is_absolute())
                .ok_or_else(|| {
                    (
                        FailureKind::PrivateKey,
                        crate::i18n::tr(i18n_key::CONNECTIONS_MANAGED_KEY_MISSING).into(),
                    )
                })?;
            let source = KeySource::Managed(crate::config::ManagedKeys::new(directory), *id);
            let passphrase = passphrase.take().map(Zeroizing::new);
            authenticate_key(
                source,
                passphrase,
                &mut handle,
                &options,
                &verification.ui,
                timeout,
                &stop,
            )
            .await?
        }
        SshAuth::UnboundPrivateKey => {
            return Err((
                FailureKind::PrivateKey,
                crate::i18n::tr(i18n_key::CONNECTIONS_KEY_BIND_REQUIRED).into(),
            ));
        }
        SshAuth::Agent { socket } => {
            authenticate_agent(
                &mut handle,
                &options.username,
                socket.as_deref(),
                timeout,
                &stop,
            )
            .await?
        }
        SshAuth::KeyboardInteractive => {
            keyboard_authenticate(&mut handle, &options, &verification.ui, timeout, &stop).await?;
            russh::client::AuthResult::Success
        }
    };
    if !authenticated.success() {
        if matches!(
            authenticated,
            russh::client::AuthResult::Failure {
                partial_success: true,
                ..
            }
        ) {
            keyboard_authenticate(&mut handle, &options, &verification.ui, timeout, &stop).await?;
        } else {
            if !is_jump && matches!(options.auth, SshAuth::Password(_)) {
                Progress::ssh_password_rejected();
            }
            return Err((
                FailureKind::Authentication,
                crate::i18n::tr(i18n_key::CONNECTIONS_SSH_AUTHENTICATION_FAILED).into(),
            ));
        }
    }
    if !is_jump {
        Step::SshAuthentication.passed();
    }
    guard.disarm();
    Ok(handle)
}

#[derive(Clone)]
pub(crate) struct TunnelConnector(Arc<TunnelConnection>);
struct TunnelConnection {
    requests: mpsc::Sender<TcpRequest>,
    stop: CancellationToken,
    info: Arc<TunnelInfo>,
}
impl Drop for TunnelConnection {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}
impl TunnelConnector {
    pub(crate) fn server_identification(&self) -> Option<&str> {
        self.0.info.server_identification.get().map(String::as_str)
    }
    pub(crate) fn failure(&self) -> Option<ErrorKind> {
        self.0.info.failure.get().copied()
    }
    pub(crate) async fn closed(&self) {
        self.0.stop.cancelled().await;
    }
    pub(crate) async fn open(&self, host: String, port: u16) -> SshResult<DirectTcpStream> {
        Step::Destination
            .during(self.open_channel(host, port))
            .await
    }

    async fn open_channel(&self, host: String, port: u16) -> SshResult<DirectTcpStream> {
        let host = crate::config::known_hosts::normalize_host(&host)
            .map_err(|e| (FailureKind::Dns, e.to_string()))?;
        if port == 0 {
            return Err((
                FailureKind::Network,
                crate::i18n::tr(i18n_key::CONNECTIONS_INVALID_SSH_ENDPOINT).into(),
            ));
        }
        let (reply, response) = oneshot::channel();
        tokio::select! { biased; _=self.0.stop.cancelled()=>return Err((FailureKind::Network,crate::i18n::tr(i18n_key::CONNECTIONS_CONNECTION_CANCELLED).into())), result=self.0.requests.send(TcpRequest {host,port,reply})=>result.map_err(|e|(FailureKind::Network,e.to_string()))? }
        let stream = tokio::select! { biased; _=self.0.stop.cancelled()=>return Err((FailureKind::Network,crate::i18n::tr(i18n_key::CONNECTIONS_CONNECTION_CANCELLED).into())), result=response=>result.map_err(|e|(FailureKind::Network,e.to_string()))?? };
        Ok(DirectTcpStream {
            stream,
            _connection: self.clone(),
        })
    }
}
pub(crate) struct DirectTcpStream {
    stream: russh::ChannelStream<client::Msg>,
    _connection: TunnelConnector,
}
impl AsyncRead for DirectTcpStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        bytes: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_read(cx, bytes)
    }
}
impl AsyncWrite for DirectTcpStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.get_mut().stream).poll_write(cx, bytes)
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_flush(cx)
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_shutdown(cx)
    }
}
pub(crate) async fn connect_tunnel(
    options: SshOptions,
    trust: mpsc::Sender<HostKeyChallenge>,
    stop: CancellationToken,
) -> SshResult<TunnelConnector> {
    connect_tunnel_with_latency(options, trust, stop, None).await
}

pub(crate) async fn connect_tunnel_with_latency(
    options: SshOptions,
    trust: mpsc::Sender<HostKeyChallenge>,
    stop: CancellationToken,
    latency: Option<tokio::sync::watch::Sender<super::SshLatency>>,
) -> SshResult<TunnelConnector> {
    let ui = Ui::Tunnel {
        trust,
        closed: stop.child_token(),
        info: Arc::default(),
    };
    connect_tunnel_ui(options, ui, stop, latency).await
}

pub(in crate::session) async fn connect_tunnel_ui(
    options: SshOptions,
    ui: Ui,
    stop: CancellationToken,
    latency: Option<tokio::sync::watch::Sender<super::SshLatency>>,
) -> SshResult<TunnelConnector> {
    let timeout = Duration::from_secs(options.timeout_secs.clamp(1, 600));
    let (closed, info) = match &ui {
        Ui::Tunnel { closed, info, .. } => (closed.clone(), info.clone()),
        Ui::Terminal(shared) => (shared.io_stop.clone(), Arc::default()),
        Ui::Forwarding { closed, .. } => (closed.clone(), Arc::default()),
    };
    let mut handle = connect_authenticated(options, ui, stop.clone()).await?;
    let (requests, receiver) = mpsc::channel::<TcpRequest>(32);
    let connection = TunnelConnector(Arc::new(TunnelConnection {
        requests,
        stop: stop.clone(),
        info,
    }));
    tokio::spawn(async move {
        let _guard = stop.clone().drop_guard();
        broker::run_tunnel(&handle, receiver, &closed, timeout, latency).await;
        stop.cancel();
        let _ = tokio::time::timeout(crate::session::transport::IO_TIMEOUT, &mut handle).await;
    });
    Ok(connection)
}
async fn authenticate_agent(
    handle: &mut client::Handle<HostVerifier>,
    username: &str,
    socket: Option<&std::path::Path>,
    timeout: Duration,
    stop: &CancellationToken,
) -> SshResult<client::AuthResult> {
    use russh::keys::agent::{AgentIdentity, client::AgentClient};
    #[cfg(unix)]
    let mut agent = match socket {
        Some(path) => {
            stage(
                AgentClient::connect_uds(path),
                timeout,
                FailureKind::Authentication,
                stop,
            )
            .await?
        }
        None => {
            stage(
                AgentClient::connect_env(),
                timeout,
                FailureKind::Authentication,
                stop,
            )
            .await?
        }
    };
    #[cfg(windows)]
    let mut agent = stage(
        AgentClient::connect_named_pipe(
            socket.unwrap_or_else(|| std::path::Path::new(r"\\.\pipe\openssh-ssh-agent")),
        ),
        timeout,
        FailureKind::Authentication,
        stop,
    )
    .await?;
    if let Some(binding) = handle.agent_session_binding() {
        stage(
            async {
                match agent.bind_session(binding, false).await {
                    // Legacy agents reject the optional extension. Constrained keys
                    // remain protected by the agent's own signing authorization.
                    Ok(()) | Err(russh::keys::Error::AgentFailure) => Ok(()),
                    Err(error) => Err(error),
                }
            },
            timeout,
            FailureKind::Authentication,
            stop,
        )
        .await?;
    }
    let identities = stage(
        agent.request_identities(),
        timeout,
        FailureKind::Authentication,
        stop,
    )
    .await?;
    let hash = stage(
        handle.best_supported_rsa_hash(),
        timeout,
        FailureKind::Authentication,
        stop,
    )
    .await?
    .flatten();
    for identity in identities.into_iter().take(32) {
        let result = match identity {
            AgentIdentity::PublicKey { key, .. } => {
                stage(
                    handle.authenticate_publickey_with(username, key, hash, &mut agent),
                    timeout,
                    FailureKind::Authentication,
                    stop,
                )
                .await?
            }
            AgentIdentity::Certificate { certificate, .. } => {
                stage(
                    handle.authenticate_certificate_with(username, certificate, hash, &mut agent),
                    timeout,
                    FailureKind::Authentication,
                    stop,
                )
                .await?
            }
        };
        if result.success()
            || matches!(
                result,
                client::AuthResult::Failure {
                    partial_success: true,
                    ..
                }
            )
        {
            return Ok(result);
        }
    }
    Err((
        FailureKind::Authentication,
        crate::i18n::tr(
            i18n_key::CONNECTIONS_THE_SSH_AGENT_HAS_NO_IDENTITY_ACCEPTED_BY_THIS_SERVER,
        )
        .into(),
    ))
}
async fn request_authentication(
    options: &SshOptions,
    ui: &Ui,
    name: String,
    instructions: String,
    prompts: Vec<AuthenticationPrompt>,
    stop: &CancellationToken,
) -> SshResult<Vec<crate::config::Secret>> {
    if prompts.len() > 16
        || name.len() > 4096
        || instructions.len() > 16384
        || prompts.iter().any(|p| p.label.len() > 4096)
    {
        return Err((
            FailureKind::Protocol,
            crate::i18n::tr(
                i18n_key::CONNECTIONS_THE_SSH_AUTHENTICATION_CHALLENGE_EXCEEDS_ITS_LIMITS,
            )
            .into(),
        ));
    }
    let Some(sender) = &options.authentication else {
        return Err((
            FailureKind::Authentication,
            crate::i18n::tr(
                i18n_key::CONNECTIONS_INTERACTIVE_SSH_AUTHENTICATION_REQUIRES_AN_AVAILABLE_PROMPT,
            )
            .into(),
        ));
    };
    let count = prompts.len();
    let (reply, response) = oneshot::channel();
    let instructions = if matches!(ui, Ui::Forwarding { .. }) {
        let purpose = crate::i18n::tr(
            i18n_key::CONNECTIONS_AUTHENTICATE_THE_SEPARATE_SSH_CONNECTION_USED_FOR_PORT_FORWARDING_THE,
        );
        if instructions.is_empty() {
            purpose.to_owned()
        } else {
            format!("{purpose}\n\n{instructions}")
        }
    } else {
        instructions
    };
    let challenge = AuthenticationChallenge {
        service: AuthenticationService::Ssh,
        host: options.host.clone(),
        username: options.username.clone(),
        name,
        instructions,
        prompts,
        reply,
        cancelled: stop.clone(),
    };
    tokio::select! { biased; _=stop.cancelled()=>return Err((FailureKind::Authentication,crate::i18n::tr(i18n_key::CONNECTIONS_AUTHENTICATION_CANCELLED).into())), sent=sender.send(challenge)=>sent.map_err(|e|(FailureKind::Authentication,e.to_string()))? }
    let answers = tokio::select! { biased; _=stop.cancelled()=>return Err((FailureKind::Authentication,crate::i18n::tr(i18n_key::CONNECTIONS_AUTHENTICATION_CANCELLED).into())), response=response=>response.map_err(|_|(FailureKind::Authentication,crate::i18n::tr(i18n_key::CONNECTIONS_AUTHENTICATION_CANCELLED).into()))? };
    if answers.len() != count || answers.iter().any(|a| a.expose().len() > 4096) {
        return Err((
            FailureKind::Authentication,
            crate::i18n::tr(i18n_key::CONNECTIONS_INVALID_SSH_AUTHENTICATION_RESPONSE).into(),
        ));
    }
    Ok(answers)
}
async fn keyboard_authenticate(
    handle: &mut client::Handle<HostVerifier>,
    options: &SshOptions,
    ui: &Ui,
    timeout: Duration,
    stop: &CancellationToken,
) -> SshResult<()> {
    use client::KeyboardInteractiveAuthResponse as Response;
    let mut response = stage(
        handle.authenticate_keyboard_interactive_start(&options.username, None),
        timeout,
        FailureKind::Authentication,
        stop,
    )
    .await?;
    for _ in 0..16 {
        match response {
            Response::Success => return Ok(()),
            Response::Failure { .. } => {
                return Err((
                    FailureKind::Authentication,
                    crate::i18n::tr(i18n_key::CONNECTIONS_SSH_AUTHENTICATION_FAILED).into(),
                ));
            }
            Response::InfoRequest {
                name,
                instructions,
                prompts,
            } => {
                let answers = request_authentication(
                    options,
                    ui,
                    name,
                    instructions,
                    prompts
                        .into_iter()
                        .map(|p| AuthenticationPrompt {
                            label: p.prompt,
                            echo: p.echo,
                        })
                        .collect(),
                    stop,
                )
                .await?;
                let answers: Vec<_> = answers.iter().map(|a| a.expose().to_owned()).collect();
                response = stage(
                    handle.authenticate_keyboard_interactive_respond(answers),
                    timeout,
                    FailureKind::Authentication,
                    stop,
                )
                .await?;
            }
        }
    }
    Err((
        FailureKind::Authentication,
        crate::i18n::tr(i18n_key::CONNECTIONS_TOO_MANY_SSH_AUTHENTICATION_ROUNDS).into(),
    ))
}

enum KeySource {
    External(std::path::PathBuf),
    Managed(crate::config::ManagedKeys, crate::config::Uuid),
}

async fn authenticate_key(
    source: KeySource,
    supplied: Option<Zeroizing<String>>,
    handle: &mut client::Handle<HostVerifier>,
    options: &SshOptions,
    ui: &Ui,
    timeout: Duration,
    stop: &CancellationToken,
) -> SshResult<client::AuthResult> {
    use crate::config::managed_keys::{decode_key, read_key_file};
    let label = match &source {
        KeySource::External(path) => path.display().to_string(),
        KeySource::Managed(..) => crate::i18n::tr(i18n_key::CONNECTIONS_MANAGED_KEY).to_owned(),
    };
    let (bytes, decoded) = stage(
        tokio::task::spawn_blocking(move || {
            let bytes = match source {
                KeySource::External(path) => read_key_file(&path),
                KeySource::Managed(store, id) => store.read(id),
            }?;
            let decoded = decode_key(&bytes, supplied.as_deref().map(String::as_str));
            anyhow::Ok((bytes, decoded))
        }),
        timeout,
        FailureKind::PrivateKey,
        stop,
    )
    .await?
    .map_err(|e| (FailureKind::PrivateKey, e.to_string()))?;
    let key = match decoded {
        Ok(key) => key,
        Err(error)
            if options.authentication.is_some()
                && matches!(
                    error.downcast_ref::<russh::keys::Error>(),
                    Some(russh::keys::Error::KeyIsEncrypted)
                ) =>
        {
            let prompt = crate::i18n::tr(i18n_key::CONNECTIONS_PRIVATE_KEY_PASSPHRASE);
            let secret = request_authentication(
                options,
                ui,
                prompt.into(),
                label,
                vec![AuthenticationPrompt {
                    label: prompt.into(),
                    echo: false,
                }],
                stop,
            )
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| (FailureKind::Authentication, error.to_string()))?;
            stage(
                tokio::task::spawn_blocking(move || decode_key(&bytes, Some(secret.expose()))),
                timeout,
                FailureKind::PrivateKey,
                stop,
            )
            .await?
            .map_err(|e| (FailureKind::PrivateKey, e.to_string()))?
        }
        Err(error) => return Err((FailureKind::PrivateKey, error.to_string())),
    };
    let hash = stage(
        handle.best_supported_rsa_hash(),
        timeout,
        FailureKind::Authentication,
        stop,
    )
    .await?
    .flatten();
    stage(
        handle.authenticate_publickey(
            &options.username,
            PrivateKeyWithHashAlg::new(Arc::new(key), hash),
        ),
        timeout,
        FailureKind::Authentication,
        stop,
    )
    .await
}

/// Cancellation is part of the underlying socket's readiness, so dropping a
/// stalled handshake/auth operation cannot leave russh's task holding the TCP
/// connection indefinitely.
struct CancelStream<S> {
    stream: S,
    cancelled: Pin<Box<dyn Future<Output = ()> + Send>>,
    token: CancellationToken,
}
impl<S> CancelStream<S> {
    fn new(stream: S, token: CancellationToken) -> Self {
        Self {
            stream,
            cancelled: Box::pin(token.clone().cancelled_owned()),
            token,
        }
    }
    fn cancelled(&mut self, cx: &mut TaskContext<'_>) -> bool {
        self.token.is_cancelled() || self.cancelled.as_mut().poll(cx).is_ready()
    }
}
impl<S: AsyncRead + Unpin> AsyncRead for CancelStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if self.cancelled(cx) {
            return Poll::Ready(Err(std::io::ErrorKind::ConnectionAborted.into()));
        }
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}
impl<S: AsyncWrite + Unpin> AsyncWrite for CancelStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        if self.cancelled(cx) {
            return Poll::Ready(Err(std::io::ErrorKind::ConnectionAborted.into()));
        }
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        if self.cancelled(cx) {
            return Poll::Ready(Err(std::io::ErrorKind::ConnectionAborted.into()));
        }
        Pin::new(&mut self.stream).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{
        Session, actor,
        transport::{Output, Transport},
    };
    use crate::terminal::Terminal;
    use tokio::task::JoinHandle;

    fn test_options() -> SshOptions {
        SshOptions {
            host: "server.example".into(),
            port: 22,
            username: "operator".into(),
            auth: SshAuth::Password(String::new()),
            vpn: None,
            known_hosts_path: PathBuf::new(),
            timeout_secs: 15,
            keepalive_secs: 30,
            keepalive_max: 3,
            shell_integration: false,
            production_protection: false,
            jump_hosts: Vec::new(),
            forwards: Vec::new(),
            auto_forward: Default::default(),
            forwarding_registry: None,
            authentication: None,
        }
    }

    fn forwarding_ui(options: SshOptions, stop: &CancellationToken) -> (Ui, JoinHandle<()>) {
        assert!(options.forwards.is_empty());
        let (controller, task) = super::super::forwarding::start(options, stop.child_token());
        (
            Ui::Forwarding {
                controller,
                closed: stop.clone(),
            },
            task,
        )
    }

    #[test]
    fn tunnel_failure_preserves_timeout_and_reset_categories_without_error_text() {
        for (error, kind) in [
            (russh::Error::KeepaliveTimeout, ErrorKind::TimedOut),
            (russh::Error::InactivityTimeout, ErrorKind::TimedOut),
            (
                russh::Error::IO(ErrorKind::ConnectionReset.into()),
                ErrorKind::ConnectionReset,
            ),
            (russh::Error::Disconnect, ErrorKind::UnexpectedEof),
        ] {
            assert_eq!(
                tunnel_failure(&client::DisconnectReason::Error(error.into())),
                kind
            );
        }
    }

    #[test]
    fn duplicate_forward_options_are_rejected_before_connection_io() {
        use futures_util::FutureExt as _;

        let mut options = test_options();
        options.forwards = crate::config::ssh::parse_forwards("R 127.0.0.1:2222 host:22").unwrap();
        options.forwards.push(options.forwards[0].clone());
        let (trust, _challenges) = mpsc::channel(1);
        let stop = CancellationToken::new();
        let result = connect_authenticated(
            options,
            Ui::Tunnel {
                trust,
                closed: stop.child_token(),
                info: Arc::default(),
            },
            stop.clone(),
        )
        .now_or_never()
        .expect("invalid options must fail before starting connection I/O");
        let Err((kind, message)) = result else {
            panic!("duplicate forwarding listeners were accepted");
        };
        assert_eq!(kind, FailureKind::Protocol);
        assert!(message.contains(crate::i18n::tr(
            i18n_key::CONNECTIONS_DUPLICATE_SSH_FORWARDING_LISTENER
        )));
        assert!(stop.is_cancelled());
    }

    fn terminal_verifier(shared: &Arc<Shared>) -> HostVerifier {
        HostVerifier {
            progress: Progress::current(),
            is_jump: false,
            host: "example.test".into(),
            port: 22,
            path: PathBuf::new(),
            _parents: Vec::new(),
            forwarding: None,
            verification: Arc::new(Verification {
                ui: Ui::Terminal(shared.clone()),
                stop: shared.io_stop.child_token(),
                review_time: Default::default(),
                failure: Mutex::new(None),
            }),
        }
    }

    #[tokio::test]
    async fn ssh_handshake_ignores_the_whole_host_key_review_even_if_the_timer_was_not_polled() {
        use futures_util::FutureExt as _;

        let shared = Shared::new(&Terminal::new(10, 2, 0));
        let verifier = terminal_verifier(&shared);
        let budget = Duration::from_millis(200);
        let deadline = verifier.verification.handshake_timeout(budget);
        tokio::pin!(deadline);
        assert!(deadline.as_mut().now_or_never().is_none());
        let prompt = verifier.confirm("ssh-ed25519", "test".into(), Vec::new());
        tokio::pin!(prompt);
        assert!(prompt.as_mut().now_or_never().is_none());
        let (_, reply) = shared.trust.lock().unwrap().take().unwrap();

        // Simulate the verifier finishing the review before the network task runs again.
        tokio::time::sleep(budget + Duration::from_millis(25)).await;
        reply.send(true).unwrap();
        assert!(prompt.await);
        assert!(
            deadline.as_mut().now_or_never().is_none(),
            "the host key review consumed the SSH handshake timeout"
        );
        tokio::time::timeout(Duration::from_secs(2), deadline)
            .await
            .expect("the handshake still has a deadline after approval");
    }

    #[tokio::test]
    async fn terminal_tunnel_reports_remote_disconnect_but_not_local_close() {
        for cancelled in [true, false] {
            let shared = Shared::new(&Terminal::new(10, 2, 0));
            let (progress, path) = Progress::channel();
            let mut verifier = progress.enter(|| terminal_verifier(&shared));
            progress.enter(Progress::ready);
            if cancelled {
                shared.io_stop.cancel();
            }
            client::Handler::disconnected(
                &mut verifier,
                client::DisconnectReason::Error(anyhow::anyhow!("connection reset by peer")),
            )
            .await
            .unwrap_err();
            assert_eq!(path.borrow().ssh_outage.is_some(), !cancelled);
        }
    }

    #[tokio::test]
    async fn forwarding_verifier_requires_existing_trust_without_changing_terminal() {
        const KEY: &str =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILM+rvN+ot98qgEN796jTiQfZfG1KaT0PtFDJ/XFSqti";
        const OTHER: &str =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFhmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZm";
        let key: PublicKeyOrCertificate = russh::keys::PublicKey::from_openssh(KEY).unwrap().into();
        let directory = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        let path = directory.path().join("known-hosts.toml");
        let shared = Shared::new(&Terminal::new(10, 2, 0));
        shared.transition(LifecycleEvent::Connected);
        let terminal_revision = *shared.revision.borrow();

        for (trusted, failure) in [
            (None, Some(FailureKind::HostKeyRejected)),
            (Some(KEY), None),
            (Some(OTHER), Some(FailureKind::HostKeyMismatch)),
        ] {
            KnownHosts::default().save(&path).unwrap();
            if let Some(trusted) = trusted {
                KnownHosts::trust_and_save(&path, "example.test", 22, "ssh-ed25519", trusted)
                    .unwrap();
            }
            let original = std::fs::read(&path).unwrap();
            let stop = shared.io_stop.child_token();
            let (ui, task) = forwarding_ui(test_options(), &stop);
            let mut verifier = terminal_verifier(&shared);
            verifier.path = path.clone();
            verifier.verification = Arc::new(Verification {
                ui,
                stop: stop.clone(),
                review_time: Default::default(),
                failure: Mutex::new(None),
            });

            let accepted = tokio::time::timeout(
                Duration::from_secs(1),
                client::Handler::check_server_key(&mut verifier, &key),
            )
            .await
            .expect("auxiliary trust verification must not wait for a user prompt")
            .unwrap();
            assert_eq!(accepted, failure.is_none());
            assert_eq!(
                verifier
                    .verification
                    .failure
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|(kind, _)| *kind),
                failure,
            );
            assert_eq!(std::fs::read(&path).unwrap(), original);
            assert!(shared.trust.lock().unwrap().is_none());
            assert!(!shared.io_stop.is_cancelled());
            assert_eq!(shared.current_state(), SessionState::Connected);
            assert_eq!(*shared.revision.borrow(), terminal_revision);
            stop.cancel();
            task.await.unwrap();
            assert!(!shared.io_stop.is_cancelled());
        }
    }

    #[tokio::test]
    async fn forwarding_authentication_preserves_server_context_and_isolates_cancellation() {
        let shared = Shared::new(&Terminal::new(10, 2, 0));
        shared.transition(LifecycleEvent::Connected);
        let terminal_revision = *shared.revision.borrow();
        for outcome in ["reply", "dismiss", "cancel"] {
            let stop = shared.io_stop.child_token();
            let (sender, mut challenges) = mpsc::channel(1);
            let mut options = test_options();
            options.authentication = Some(sender);
            let (ui, task) = forwarding_ui(options.clone(), &stop);
            let request = request_authentication(
                &options,
                &ui,
                "Server MFA".into(),
                "Enter the current token.\nDo not reuse a previous code.".into(),
                vec![AuthenticationPrompt {
                    label: "One-time code".into(),
                    echo: false,
                }],
                &stop,
            );
            tokio::pin!(request);
            let challenge = tokio::select! {
                challenge = challenges.recv() => challenge.unwrap(),
                _ = &mut request => panic!("authentication ended before its challenge"),
            };
            assert_eq!(challenge.host, options.host);
            assert_eq!(challenge.username, options.username);
            assert_eq!(challenge.name, "Server MFA");
            assert_eq!(
                challenge.instructions,
                format!(
                    "{}\n\nEnter the current token.\nDo not reuse a previous code.",
                    crate::i18n::tr(
                        i18n_key::CONNECTIONS_AUTHENTICATE_THE_SEPARATE_SSH_CONNECTION_USED_FOR_PORT_FORWARDING_THE
                    ),
                ),
            );
            assert_eq!(challenge.prompts.len(), 1);
            assert_eq!(challenge.prompts[0].label, "One-time code");
            assert!(!challenge.prompts[0].echo);
            match outcome {
                "reply" => {
                    assert!(
                        challenge
                            .reply
                            .send(vec![crate::config::Secret::new("123456".into())])
                            .is_ok()
                    );
                    let answers = request.await.unwrap();
                    assert_eq!(answers[0].expose(), "123456");
                    assert!(!stop.is_cancelled());
                }
                "dismiss" => {
                    drop(challenge.reply);
                    assert!(matches!(
                        request.await,
                        Err((FailureKind::Authentication, _))
                    ));
                    assert!(!stop.is_cancelled());
                }
                "cancel" => {
                    challenge.cancelled.cancel();
                    assert!(matches!(
                        request.await,
                        Err((FailureKind::Authentication, _))
                    ));
                    assert!(stop.is_cancelled());
                }
                _ => unreachable!(),
            }
            assert!(!shared.io_stop.is_cancelled());
            assert_eq!(shared.current_state(), SessionState::Connected);
            assert_eq!(*shared.revision.borrow(), terminal_revision);
            stop.cancel();
            task.await.unwrap();
        }
    }

    async fn finish_transport(
        terminal: Terminal,
        shared: Arc<Shared>,
        code: Option<u32>,
        tasks: Vec<JoinHandle<()>>,
    ) {
        let (_commands, receive) = mpsc::channel(1);
        let (output_tx, output) = mpsc::channel(1);
        let (input, _input_rx) = mpsc::channel(1);
        let (exit_tx, exit) = oneshot::channel();
        output_tx.send(Output::Eof).await.unwrap();
        exit_tx.send(Ok(code)).unwrap();
        // Finish the transport normally, then exit the frozen archive loop.
        shared.actor_stop.cancel();
        tokio::time::timeout(
            Duration::from_secs(1),
            actor::run(
                terminal,
                receive,
                shared,
                Some(Transport {
                    output,
                    input,
                    exit,
                    tasks,
                    reaper: None,
                }),
            ),
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn ssh_disconnect_failure_survives_actor_cleanup() {
        let terminal = Terminal::new(10, 2, 0);
        let shared = Shared::new(&terminal);
        shared.transition(LifecycleEvent::Connected);
        let mut verifier = terminal_verifier(&shared);
        // russh invokes this hook before releasing channel readers. The actor
        // then receives their EOF and cancels io_stop before joining the monitor.
        client::Handler::disconnected(
            &mut verifier,
            client::DisconnectReason::Error(anyhow::anyhow!("connection reset by peer")),
        )
        .await
        .unwrap_err();
        finish_transport(terminal, shared.clone(), None, Vec::new()).await;
        assert!(shared.io_stop.is_cancelled());
        assert_eq!(
            shared.current_state(),
            SessionState::Failed {
                kind: FailureKind::RemoteClosed,
                message: "connection reset by peer".into(),
            }
        );
    }

    #[tokio::test]
    async fn ssh_disconnect_cleanup_keeps_normal_exit_and_user_cancellation() {
        for (user_cancelled, exit_code) in [(false, Some(7)), (true, None)] {
            let terminal = Terminal::new(10, 2, 0);
            let shared = Shared::new(&terminal);
            shared.transition(LifecycleEvent::Connected);
            let mut verifier = terminal_verifier(&shared);
            let (commands, _receive) = mpsc::channel(1);
            let session = Session {
                protection: Default::default(),
                commands,
                shared: shared.clone(),
            };
            if user_cancelled {
                session.disconnect();
            }
            let teardown = tokio::spawn(async move {
                verifier.verification.stop.cancelled().await;
                client::Handler::disconnected(
                    &mut verifier,
                    client::DisconnectReason::Error(anyhow::anyhow!("connection aborted")),
                )
                .await
                .unwrap_err();
            });
            finish_transport(terminal, shared.clone(), exit_code, vec![teardown]).await;
            assert_eq!(
                shared.current_state(),
                SessionState::Disconnected { exit_code }
            );
        }
    }

    #[tokio::test]
    async fn ssh_disconnect_preserves_shell_signal_reason() {
        let terminal = Terminal::new(10, 2, 0);
        let shared = Shared::new(&terminal);
        shared.transition(LifecycleEvent::Connected);
        *shared.remote_failure.lock().unwrap() = Some((
            FailureKind::RemoteClosed,
            "shell terminated by SIGTERM".into(),
        ));
        let mut verifier = terminal_verifier(&shared);
        client::Handler::disconnected(
            &mut verifier,
            client::DisconnectReason::Error(anyhow::anyhow!("connection reset by peer")),
        )
        .await
        .unwrap_err();
        finish_transport(terminal, shared.clone(), None, Vec::new()).await;
        assert_eq!(
            shared.current_state(),
            SessionState::Failed {
                kind: FailureKind::RemoteClosed,
                message: "shell terminated by SIGTERM".into(),
            }
        );
    }

    #[test]
    fn private_key_loader_rejects_large_files_without_reading_them() {
        let file = tempfile::NamedTempFile::new().unwrap();
        file.as_file()
            .set_len(crate::config::managed_keys::MAX_KEY_BYTES + 1)
            .unwrap();
        let error = crate::config::managed_keys::read_key_file(file.path()).unwrap_err();
        assert!(error.to_string().contains("1 MiB"));
    }
    #[cfg(unix)]
    #[test]
    fn private_key_loader_rejects_fifo_without_waiting_for_writer() {
        use std::os::unix::ffi::OsStrExt;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("key.fifo");
        let path_c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: path_c is a valid NUL-terminated path in our private test directory.
        assert_eq!(unsafe { libc::mkfifo(path_c.as_ptr(), 0o600) }, 0);
        let error = crate::config::managed_keys::read_key_file(&path).unwrap_err();
        assert!(error.to_string().contains(crate::i18n::tr(
            i18n_key::CONNECTIONS_THE_PRIVATE_KEY_MUST_BE_A_REGULAR_FILE
        )));
    }
}
