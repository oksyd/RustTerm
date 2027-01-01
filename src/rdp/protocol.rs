mod bitmap_cache;
mod licensing;
mod startup;
mod worker;

pub(super) fn desktop_limits() -> rustrdp::Limits {
    rustrdp::Limits {
        max_width: rustrdp::monitor::MAX_VIRTUAL_AXIS,
        max_height: rustrdp::monitor::MAX_VIRTUAL_AXIS,
        max_bitmap_bytes: MAX_FRAME_PIXELS * 4,
        max_channel_message: crate::rdp::MAX_CLIPBOARD_CONTENT_BYTES + 8,
        ..rustrdp::Limits::default()
    }
}

use super::downloads::{Completed as DownloadCompleted, Downloads, Next as DownloadNext};
use super::file_transfer::{Completed as FileCompleted, Transfers};
use super::frames::{CompletedFrame, FrameClock, FrameSnapshot};
use super::{
    tls,
    transport::{
        DesktopStream, Framed, Writer,
        sidebands::{self, Sidebands},
    },
    *,
};
use crate::connection_progress::Step;
use rustrdp::{
    BulkCompression, ClientConfig, ColorDepth, Connector, Event, Input, MouseButton,
    SecurityProtocol, connection::NegotiationResponse,
};
use std::{collections::BTreeMap, sync::Mutex, time::Duration};
use tokio::{
    net::TcpStream,
    task::JoinSet,
    time::{Instant, sleep_until, timeout},
};
use tokio_rustls::client::TlsStream;
use zeroize::Zeroizing;

use crate::network::{NetworkStream, TunnelConnector};
type Stream = Framed<TlsStream<DesktopStream>>;

#[derive(Clone)]
pub(super) enum Tunnel {
    Ssh(TunnelConnector),
    Vpn(crate::network::VpnRoute),
    #[cfg(feature = "rdp-enterprise")]
    Gateway(Arc<gateway::Gateway>),
}

impl Tunnel {
    async fn configured(
        config: &RdpConfig,
        _password: &Arc<Secret>,
        independent: Option<Secret>,
        route: Option<Self>,
    ) -> Result<Option<Self>> {
        if config.gateway.is_none() {
            if independent.is_some() {
                return Err(RdpError::InvalidConfig);
            }
            return Ok(route);
        }
        #[cfg(not(feature = "rdp-enterprise"))]
        return Err(RdpError::EnterpriseRequired);
        #[cfg(feature = "rdp-enterprise")]
        {
            if route.is_some() {
                return Err(RdpError::InvalidConfig);
            }
            let mut independent = independent;
            if independent.is_none()
                && let Some(reference) = config.gateway_account.as_ref().and_then(|a| a.credential)
            {
                use crate::config::{CredentialStore, ProcessCredentialStore};
                independent = Some(
                    tokio::task::spawn_blocking(move || {
                        ProcessCredentialStore::new().get(reference)
                    })
                    .await
                    .map_err(|_| RdpError::GatewayPassword)?
                    .map_err(|_| RdpError::GatewayPassword)?,
                );
            }
            let gateway = gateway::Gateway::new(config, _password.clone(), independent)?;
            Ok(Some(Self::Gateway(Arc::new(gateway))))
        }
    }

    async fn open(&self, config: &RdpConfig) -> Result<DesktopStream> {
        match self {
            #[cfg(feature = "rdp-enterprise")]
            Self::Gateway(gateway) => gateway.open(config).await,
            Self::Ssh(ssh) => ssh
                .open(config.host.clone(), config.port)
                .await
                .map(NetworkStream::Ssh)
                .map(DesktopStream::from)
                .map_err(|(kind, message)| RdpError::Ssh { kind, message }),
            Self::Vpn(vpn) => vpn
                .open(&config.host, config.port)
                .await
                .map(DesktopStream::from)
                .map_err(RdpError::Vpn),
        }
    }
}

pub(super) fn decode_packet<R>(decode: impl FnOnce() -> R) -> R {
    // A single graphics PDU can run for tens of milliseconds without yielding.
    // Hand off this worker's ready tasks (including its non-stealable LIFO slot)
    // before decoding, so queued input/ACK writes and other sessions keep moving.
    tokio::task::block_in_place(decode)
}

enum Interaction {
    Command(QueuedCommand),
    Presented(Option<rustrdp::FrameToken>),
}

/// Service ready input and frame feedback before decoding more graphics, while
/// bounding each burst so network reads, publication and timers still get polled.
struct InteractionBudget(usize);

impl InteractionBudget {
    const BURST: usize = 8;

    fn new() -> Self {
        Self(Self::BURST)
    }

    fn reset(&mut self) {
        self.0 = Self::BURST;
    }

    fn is_exhausted(&self) -> bool {
        self.0 == 0
    }

    fn next(
        &mut self,
        commands: &mut commands::Receiver,
        presented: &mut watch::Receiver<Option<rustrdp::FrameToken>>,
    ) -> Option<Interaction> {
        if self.is_exhausted() {
            return None;
        }
        let next = if presented.has_changed().unwrap_or(false) {
            Interaction::Presented(presented.borrow_and_update().clone())
        } else {
            // Keep FIFO ordering, including button/key barriers between moves.
            Interaction::Command(commands.try_recv().ok()?)
        };
        self.0 -= 1;
        Some(next)
    }
}

enum Delivery {
    Viewport(u64),
    Paste { revision: u64 },
    File { offer_id: u64, bytes: u64 },
}

type Deliveries = JoinSet<(Delivery, Result<()>)>;

const MAX_DELIVERIES: usize = 256;

async fn send_with_receipt(
    writer: &Writer,
    deliveries: &mut Deliveries,
    packet: Vec<u8>,
    cancel: Option<CancellationToken>,
    delivery: Delivery,
) -> Result<()> {
    let receipt = delivery_receipt(deliveries, delivery)?;
    writer.enqueue(packet, cancel, Some(receipt)).await
}

fn delivery_receipt(
    deliveries: &mut Deliveries,
    delivery: Delivery,
) -> Result<oneshot::Sender<Result<()>>> {
    if deliveries.len() >= MAX_DELIVERIES {
        return Err(RdpError::Limit("pending transport receipts"));
    }
    let (receipt, received) = oneshot::channel();
    deliveries.spawn(async move {
        (
            delivery,
            received.await.unwrap_or(Err(RdpError::Disconnected)),
        )
    });
    Ok(receipt)
}

#[derive(Clone, Debug)]
struct PendingPaste {
    shortcut: RdpPasteShortcut,
    cancel: CancellationToken,
}

#[derive(Clone, Debug)]
struct ClipboardRequest {
    revision: u64,
    deadline: Instant,
    paste: Option<PendingPaste>,
}
impl ClipboardRequest {
    fn paste_cancelled(&self) -> bool {
        self.paste
            .as_ref()
            .is_some_and(|paste| paste.cancel.is_cancelled())
    }
}

#[derive(Clone)]
pub(super) struct RedirectionState {
    pub stop: CancellationToken,
    pub reconnect: Option<RdpReconnectTicket>,
    pub physical_layout: Option<Arc<monitors::PhysicalLayout>>,
    pub local_devices: RdpLocalDevices,
    pub tunnel: Option<Tunnel>,
    pub display_updates: watch::Receiver<DisplayUpdates>,
    pub pointer: watch::Sender<Option<rustrdp::graphics::PointerState>>,
    pub directories: RdpDirectories,
    pub presentation: Arc<Mutex<Presentation>>,
    pub audio_muted: Arc<AtomicBool>,
    pub microphone_enabled: Arc<AtomicBool>,
    pub locked: Arc<AtomicBool>,
    pub capture_transmission: Arc<Mutex<CancellationToken>>,
}

pub(super) async fn run(
    config: RdpConfig,
    secrets: RdpSecrets,
    mut commands: commands::Receiver,
    events: &mpsc::Sender<RdpEvent>,
    frames: watch::Sender<Option<Arc<RdpFrame>>>,
    mut presented: watch::Receiver<Option<rustrdp::FrameToken>>,
    mut redirection: RedirectionState,
) -> Result<()> {
    let password = Arc::new(secrets.desktop);
    redirection.tunnel = while_open(
        &redirection.stop,
        Tunnel::configured(
            &config,
            &password,
            secrets.gateway,
            redirection.tunnel.take(),
        ),
    )
    .await?;
    let mut password = Some(password);
    let mut config = config;
    let mut handoff: Option<super::handoff::Handoff> = None;
    let mut frame_sequence = 0;
    for _ in 0..8 {
        if let Some(next) = &handoff {
            next.apply(&mut config)?;
            if matches!(next, handoff::Handoff::RdsTls(_)) {
                // A delegated identity must never inherit the user's password.
                password = None;
            }
        }
        let attempt = ConnectionAttempt {
            reconnect: redirection.reconnect.clone(),
            config: config.clone(),
            password: if config.broker_targets.is_empty() {
                password.take()
            } else {
                password.clone()
            },
            handoff,
        };
        handoff = run_connection(
            attempt,
            &mut commands,
            events,
            frames.clone(),
            &mut presented,
            redirection.clone(),
            &mut frame_sequence,
        )
        .await?;
        if handoff.is_none() {
            return Ok(());
        }
        // Old-session commands and presentation tokens do not belong to the
        // destination desktop. All connection-owned transfers have been dropped.
        while commands.try_recv().is_ok() {}
        redirection
            .presentation
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reset();
        presented.borrow_and_update();
        frames.send_replace(None);
        while_open(&redirection.stop, async {
            for event in [RdpEvent::ReconnectTicket(None), RdpEvent::Connecting] {
                events
                    .send(event)
                    .await
                    .map_err(|_| RdpError::Disconnected)?;
            }
            Ok(())
        })
        .await?;
    }
    Err(RdpError::Limit("server redirection count"))
}

struct ConnectionAttempt {
    reconnect: Option<RdpReconnectTicket>,
    config: RdpConfig,
    password: Option<Arc<Secret>>,
    handoff: Option<super::handoff::Handoff>,
}

async fn run_connection(
    attempt: ConnectionAttempt,
    commands: &mut commands::Receiver,
    events: &mpsc::Sender<RdpEvent>,
    frames: watch::Sender<Option<Arc<RdpFrame>>>,
    presented: &mut watch::Receiver<Option<rustrdp::FrameToken>>,
    redirection: RedirectionState,
    frame_sequence: &mut u64,
) -> Result<Option<super::handoff::Handoff>> {
    let mut redirection = redirection;
    redirection.pointer.send_replace(None);
    let stop = redirection.stop.clone();
    let ready = match while_open(
        &stop,
        startup::connect(
            attempt,
            redirection.tunnel.take(),
            redirection.physical_layout.as_deref(),
            redirection.local_devices,
            &redirection.directories,
            events,
        ),
    )
    .await?
    {
        startup::Started::Redirect(handoff) => return Ok(Some(handoff)),
        startup::Started::Ready(ready) => ready,
    };
    let frontend = worker::Frontend {
        events,
        frames,
        presented,
        frame_sequence,
        redirection,
    };
    let worker = while_open(&stop, worker::Worker::start(*ready, commands, frontend)).await?;
    worker.run_until_stopped(&stop, commands).await
}

fn bundle_capture(outputs: Vec<Event>) -> Vec<Event> {
    let mut bundled = Vec::new();
    for output in outputs {
        match output {
            Event::Send(packet) => {
                if let Some(Event::Send(previous)) = bundled.last_mut() {
                    previous.extend(packet);
                } else {
                    bundled.push(Event::Send(packet));
                }
            }
            Event::SendTunnel { protocol, payloads } => {
                if let Some(Event::SendTunnel {
                    protocol: prior,
                    payloads: previous,
                }) = bundled.last_mut()
                    && *prior == protocol
                {
                    previous.extend(payloads);
                } else {
                    bundled.push(Event::SendTunnel { protocol, payloads });
                }
            }
            event => bundled.push(event),
        }
    }
    bundled
}

fn handle_audio(
    event: rustrdp::AudioEvent,
    playback: &mut Option<audio::Playback>,
    session: &mut rustrdp::Session,
) -> Result<Vec<rustrdp::Event>> {
    let token = match &event {
        rustrdp::AudioEvent::Samples(samples) => Some(samples.token),
        _ => None,
    };
    if let Some(playback) = playback
        && playback.push(event).is_ok()
    {
        return Ok(Vec::new());
    }
    match token {
        Some(token) => Ok(session.confirm_audio(token, 0)?),
        None => Ok(Vec::new()),
    }
}

fn prepare_command(
    command: &RdpCommand,
    clipboard_revision: &mut u64,
    clipboard_request: &mut Option<ClipboardRequest>,
    last_rejection: &mut Option<(Option<u64>, RdpError)>,
) -> Option<u64> {
    // Each clipboard or layout request needs its own result, even when a retry
    // fails identically. Ordinary input still coalesces capability rejections.
    if matches!(
        command,
        RdpCommand::Clipboard { .. } | RdpCommand::SetDesktopLayout(_)
    ) {
        *last_rejection = None;
    }
    if let RdpCommand::Clipboard { revision, .. } = command {
        let cancelled = clipboard_request
            .take()
            .filter(|request| request.paste.is_some())
            .map(|request| request.revision);
        *clipboard_revision = *revision;
        return cancelled;
    }
    // Navigation, new input and focus loss cancel a deferred paste, so a late
    // clipboard ACK cannot type into a different target. Key-up does not.
    if command.invalidates_paste()
        && clipboard_request
            .as_ref()
            .is_some_and(|request| request.paste.is_some())
    {
        return clipboard_request.take().map(|request| request.revision);
    }
    None
}

pub(super) async fn notify_rejection(
    error: impl Into<RdpError>,
    revision: Option<u64>,
    events: &mpsc::Sender<RdpEvent>,
    previous: &mut Option<(Option<u64>, RdpError)>,
) -> Result<()> {
    let error = error.into();
    // Coalesce only delivered rejections. Wait for the UI to receive the result
    // instead of dropping it and leaving a completed request visibly pending.
    if previous
        .as_ref()
        .is_none_or(|(previous_revision, previous_error)| {
            *previous_revision != revision || previous_error != &error
        })
    {
        let event = match revision {
            Some(revision) => RdpEvent::Clipboard {
                revision,
                event: RdpClipboardEvent::Rejected(error.clone()),
            },
            None => RdpEvent::RequestRejected(error.clone()),
        };
        events
            .send(event)
            .await
            .map_err(|_| RdpError::Disconnected)?;
        *previous = Some((revision, error));
    }
    Ok(())
}

pub(super) async fn probe(
    config: RdpConfig,
    secrets: RdpSecrets,
    events: &mpsc::Sender<RdpEvent>,
    tunnel: Option<Tunnel>,
) -> Result<()> {
    let password = Arc::new(secrets.desktop);
    let tunnel = Tunnel::configured(&config, &password, secrets.gateway, tunnel).await?;
    let (mut framed, negotiation, public_key) =
        begin_trusted(&config, events, tunnel.as_ref()).await?;
    #[cfg(feature = "rdp-enterprise")]
    let mut config = config;
    #[cfg(feature = "rdp-enterprise")]
    if let DesktopStream::Gateway { policy, .. } = framed.get_ref().get_ref().0 {
        gateway::apply_policy(&mut config, policy);
    }
    timeout(
        Duration::from_secs(config.timeout_secs),
        nla(
            &mut framed,
            negotiation.protocol,
            &config,
            &password,
            public_key,
            tunnel.as_ref(),
        ),
    )
    .await
    .map_err(|_| RdpError::network(ConnectionStage::Authentication, ConnectionFailure::TimedOut))?
}

async fn begin_trusted(
    config: &RdpConfig,
    events: &mpsc::Sender<RdpEvent>,
    tunnel: Option<&Tunnel>,
) -> Result<(Stream, NegotiationResponse, Vec<u8>)> {
    let mut pin = config.certificate_sha256.clone();
    let mut accepted = None;
    let connected = loop {
        let challenge = Arc::new(Mutex::new(None));
        let result = begin(config, pin.clone(), challenge.clone(), tunnel).await;
        match result {
            Ok(connected) => {
                if let Some((fingerprint, save)) = accepted.take() {
                    events
                        .send(RdpEvent::CertificateAccepted { fingerprint, save })
                        .await
                        .map_err(|_| RdpError::Disconnected)?;
                }
                break connected;
            }
            Err(error) => {
                let fingerprint = challenge.lock().unwrap_or_else(|e| e.into_inner()).take();
                let Some(fingerprint) = fingerprint else {
                    return Err(error);
                };
                let (reply, answer) = oneshot::channel();
                events
                    .send(RdpEvent::CertificateChallenge {
                        host: config.host.clone(),
                        port: config.port,
                        fingerprint: fingerprint.clone(),
                        previous_fingerprint: pin.clone(),
                        reply,
                    })
                    .await
                    .map_err(|_| RdpError::Disconnected)?;
                let decision = answer.await.unwrap_or(CertificateDecision::Reject);
                if decision == CertificateDecision::Reject {
                    return Err(RdpError::CertificateRejected);
                }
                pin = Some(fingerprint.clone());
                accepted = Some((fingerprint, decision == CertificateDecision::Save));
            }
        }
    };
    Ok(connected)
}

async fn begin(
    config: &RdpConfig,
    pin: Option<String>,
    challenge: tls::Challenge,
    tunnel: Option<&Tunnel>,
) -> Result<(Stream, NegotiationResponse, Vec<u8>)> {
    let request = config
        .security
        .negotiation()
        .request(config.load_balance_info.as_deref().map(str::as_bytes))?;
    begin_with_request(config, pin, challenge, &request, false, tunnel).await
}

async fn begin_with_request(
    config: &RdpConfig,
    pin: Option<String>,
    challenge: tls::Challenge,
    request: &[u8],
    redirected: bool,
    tunnel: Option<&Tunnel>,
) -> Result<(Stream, NegotiationResponse, Vec<u8>)> {
    // One deadline for all pre-authentication steps: reporting the phase must
    // not multiply the configured timeout by the number of phases.
    let deadline = Instant::now() + Duration::from_secs(config.timeout_secs);
    let socket = if let Some(tunnel) = tunnel {
        Step::Destination.begin();
        connection_step(deadline, ConnectionStage::Connect, tunnel.open(config)).await?
    } else {
        Step::Rdp(ConnectionStage::Resolve).begin();
        let addresses = connection_step(deadline, ConnectionStage::Resolve, async {
            let addresses: Vec<_> = tokio::net::lookup_host((config.host.as_str(), config.port))
                .await
                .map_err(|error| {
                    let failure = match ConnectionFailure::from(error.kind()) {
                        ConnectionFailure::Other => ConnectionFailure::NameResolution,
                        failure => failure,
                    };
                    RdpError::network(ConnectionStage::Resolve, failure)
                })?
                .collect();
            if addresses.is_empty() {
                return Err(RdpError::network(
                    ConnectionStage::Resolve,
                    ConnectionFailure::NameResolution,
                ));
            }
            Ok(addresses)
        })
        .await?;
        Step::Rdp(ConnectionStage::Resolve).passed();
        Step::Destination.begin();
        let socket = connection_step(deadline, ConnectionStage::Connect, async {
            TcpStream::connect(addresses.as_slice())
                .await
                .map_err(|error| RdpError::io(ConnectionStage::Connect, error))
        })
        .await?;
        socket
            .set_nodelay(true)
            .map_err(|error| RdpError::io(ConnectionStage::SocketSetup, error))?;
        super::keepalive::configure(&socket, config.keepalive_secs)?;
        DesktopStream::from(NetworkStream::Tcp(socket))
    };
    Step::Destination.passed();
    Step::Rdp(ConnectionStage::Negotiation).begin();
    let mut framed = Framed::new(socket);
    framed.set_stage(ConnectionStage::Negotiation);
    let response = connection_step(deadline, ConnectionStage::Negotiation, async {
        #[cfg(feature = "rdp-enterprise")]
        if !redirected && let Some(preconnection) = config.session.preconnection()? {
            framed.write(&preconnection).await?;
        }
        framed.write(request).await?;
        framed.read_pdu().await
    })
    .await?;
    let negotiation = if redirected {
        rustrdp::connection::parse_redirection_negotiation_response(&response)?
    } else {
        config.security.negotiation().response(&response)?
    };
    let name = rustls::pki_types::ServerName::try_from(config.host.clone())
        .map_err(|_| RdpError::InvalidConfig)?;
    Step::Rdp(ConnectionStage::Negotiation).passed();
    Step::Rdp(ConnectionStage::Tls).begin();
    let stream = connection_step(deadline, ConnectionStage::Tls, async {
        tokio_rustls::TlsConnector::from(tls::config(pin, challenge)?)
            .connect(name, framed.into_stream()?)
            .await
            .map_err(|error| {
                // Certificate/protocol failures retain the existing trust gate.
                // Transport failures during TLS retain their network reason.
                if error
                    .get_ref()
                    .is_some_and(|inner| inner.is::<rustls::Error>())
                {
                    RdpError::Tls
                } else {
                    RdpError::io(ConnectionStage::Tls, error)
                }
            })
    })
    .await?;
    let certificate = stream
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|certs| certs.first())
        .ok_or(RdpError::Tls)?;
    let key = tls::public_key(certificate.as_ref())?;
    Step::Rdp(ConnectionStage::Tls).passed();
    let mut framed = Framed::new(stream);
    framed.set_stage(ConnectionStage::Authentication);
    Ok((framed, negotiation, key))
}

async fn connection_step<T>(
    deadline: Instant,
    stage: ConnectionStage,
    work: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    tokio::time::timeout_at(deadline, work)
        .await
        .map_err(|_| RdpError::network(stage, ConnectionFailure::TimedOut))?
}

async fn nla(
    framed: &mut Stream,
    protocol: SecurityProtocol,
    config: &RdpConfig,
    password: &Secret,
    key: Vec<u8>,
    _tunnel: Option<&Tunnel>,
) -> Result<()> {
    use sspi::credssp::{ClientMode, ClientState, CredSspClient, CredSspMode, TsRequest};
    if protocol == SecurityProtocol::Tls {
        if config.security.uses_nla() {
            return Err(RdpError::Protocol("missing CredSSP"));
        }
        return Ok(());
    }
    Step::Rdp(ConnectionStage::Authentication).begin();
    let password_identity = || -> Result<sspi::Credentials> {
        Ok(sspi::AuthIdentity {
            username: sspi::Username::new(&config.username, config.domain.as_deref())
                .map_err(sspi::Error::from)?,
            password: password.expose().to_owned().into(),
        }
        .into())
    };
    #[cfg(feature = "rdp-enterprise")]
    let (identity, _reader) = if config.security.card_logon() {
        let (identity, reader) = card::credential(config, password).await?;
        (identity, Some(reader))
    } else {
        (password_identity()?, None)
    };
    #[cfg(not(feature = "rdp-enterprise"))]
    let identity = password_identity()?;
    let mode = ClientMode::Ntlm(sspi::ntlm::NtlmConfig::default());
    #[cfg(feature = "rdp-enterprise")]
    let (kdc, mode) = if config.security.kerberos() {
        let url = config.security.kdc_url().ok_or(RdpError::InvalidConfig)?;
        (
            Some(kdc::Kdc::new(url.clone(), _tunnel)),
            ClientMode::Negotiate(kdc::kerberos_config(url)),
        )
    } else {
        (None, mode)
    };
    let mut client = CredSspClient::new(
        key,
        identity,
        if cfg!(feature = "rdp-enterprise") && config.security.restricted_admin {
            CredSspMode::CredentialLess
        } else {
            CredSspMode::WithCredentials
        },
        mode,
        format!("TERMSRV/{}", config.host),
    )?;
    let mut request = TsRequest::default();
    loop {
        #[cfg(not(feature = "rdp-enterprise"))]
        let result = match client.process(request).start() {
            sspi::generator::GeneratorState::Completed(result) => result?,
            sspi::generator::GeneratorState::Suspended(_) => {
                return Err(RdpError::Unsupported("CredSSP outbound request"));
            }
        };
        #[cfg(feature = "rdp-enterprise")]
        let result = kdc::Kdc::resolve(kdc.as_ref(), client.process(request)).await?;
        let (reply, finished) = match result {
            ClientState::ReplyNeeded(reply) => (reply, false),
            ClientState::FinalMessage(reply) => (reply, true),
        };
        let mut buffer = Zeroizing::new(vec![0; usize::from(reply.buffer_len()?)]);
        reply
            .encode_ts_request(buffer.as_mut_slice())
            .map_err(|_| RdpError::Protocol("CredSSP TSRequest encoding"))?;
        framed.write(&buffer).await?;
        if finished {
            break;
        }
        let bytes = Zeroizing::new(framed.read_credssp().await?);
        request = decode_credssp_reply(&bytes, &reply)?;
    }
    if protocol == SecurityProtocol::HybridEx {
        let bytes = framed.read_early_auth().await?;
        check_early_authorization(&bytes)?;
    }
    Step::Rdp(ConnectionStage::Authentication).passed();
    Ok(())
}

fn decode_credssp_reply(
    bytes: &[u8],
    sent: &sspi::credssp::TsRequest,
) -> Result<sspi::credssp::TsRequest> {
    use sspi::credssp::{NStatusCode, TsRequest};
    let status = match TsRequest::from_buffer(bytes) {
        Ok(reply) => match reply.error_code {
            Some(code) if code != NStatusCode::SUCCESS => code,
            _ => return Ok(reply),
        },
        Err(_) => {
            NStatusCode(der_credssp_error(bytes).ok_or(RdpError::Protocol("CredSSP TSRequest"))?)
        }
    };
    // MS-CSSP 3.1.5: with NTLM, pubKeyAuth accompanies the client's
    // AUTHENTICATE_MESSAGE. Earlier rejections precede password verification.
    Err(if sent.pub_key_auth.is_some() {
        RdpError::CredSspStatus(status)
    } else {
        RdpError::CredSspNegotiation(status)
    })
}

// SSPI 0.24 accepts a four-octet NTSTATUS but cannot read the five-octet
// positive DER INTEGER used for the same value when its high bit is set.
fn der_credssp_error(bytes: &[u8]) -> Option<u32> {
    use x509_cert::der::{
        Decode, Reader, TagMode, TagNumber,
        asn1::{AnyRef, OctetStringRef},
    };

    AnyRef::from_der(bytes)
        .ok()?
        .sequence(|fields| -> x509_cert::der::Result<_> {
            let version = fields.context_specific::<u32>(TagNumber(0), TagMode::Explicit)?;
            let code = fields.context_specific::<u32>(TagNumber(4), TagMode::Explicit)?;
            if !fields.is_finished() {
                let nonce =
                    fields.context_specific::<&OctetStringRef>(TagNumber(5), TagMode::Explicit)?;
                if !nonce.is_some_and(|nonce| nonce.as_bytes().len() == 32) {
                    return Ok(None);
                }
            }
            Ok(code.filter(|&code| code != 0 && version.is_some_and(|v| v >= 3)))
        })
        .ok()?
}

fn check_early_authorization(bytes: &[u8]) -> Result<()> {
    use sspi::credssp::EarlyUserAuthResult;
    match EarlyUserAuthResult::from_buffer(bytes) {
        Ok(EarlyUserAuthResult::Success) => Ok(()),
        Ok(EarlyUserAuthResult::AccessDenied) => Err(RdpError::AuthorizationDenied),
        Err(_) => Err(RdpError::Protocol("Early User Authorization Result")),
    }
}

pub(super) fn encode_input<T: Default>(
    command: RdpCommand,
    encode: impl FnOnce(Input) -> rustrdp::Result<T>,
) -> rustrdp::Result<T> {
    let input = input(command)?;
    let optional_mouse = matches!(
        input,
        Input::RelativeMouse(_)
            | Input::Wheel {
                horizontal: true,
                ..
            }
            | Input::MouseButton {
                button: MouseButton::Back | MouseButton::Forward,
                ..
            }
    );
    match encode(input) {
        // Mouse extensions are negotiated independently. Ignore unsupported
        // hardware events and keep delivering the rest of the gesture.
        Err(rustrdp::Error::Unsupported(_)) if optional_mouse => Ok(T::default()),
        result => result,
    }
}

pub(super) fn input(command: RdpCommand) -> rustrdp::Result<Input> {
    Ok(match command {
        RdpCommand::SynchronizeKeyboard(locks) => Input::Synchronize(locks),
        RdpCommand::Key { scancode, pressed } => Input::Key { scancode, pressed },
        RdpCommand::Unicode(text) => Input::Unicode(text),
        RdpCommand::RelativeMouse(mouse) => Input::RelativeMouse(mouse),
        RdpCommand::Pointer { x, y } => Input::Pointer { x, y },
        RdpCommand::MouseButton {
            button,
            pressed,
            x,
            y,
        } => Input::MouseButton {
            button,
            pressed,
            x,
            y,
        },
        RdpCommand::Wheel {
            horizontal,
            delta,
            x,
            y,
        } => Input::Wheel {
            horizontal,
            delta,
            x,
            y,
        },
        RdpCommand::ReleaseAll => Input::ReleaseAll,
        RdpCommand::PasteRemote(shortcut) => shortcut.input(),
        #[cfg(feature = "rdp-enterprise")]
        RdpCommand::RequestInteraction(_) => {
            return Err(rustrdp::Error::Invalid(
                "interaction request is a channel command",
            ));
        }
        RdpCommand::AwaitKeyboardSnapshot(_)
        | RdpCommand::Touch { .. }
        | RdpCommand::Pen { .. }
        | RdpCommand::RefreshDesktop
        | RdpCommand::Resize { .. }
        | RdpCommand::SetDesktopLayout(_)
        | RdpCommand::SetMonitorLayout(_)
        | RdpCommand::CancelDesktopLayout
        | RdpCommand::Clipboard { .. }
        | RdpCommand::SetAudioMuted(_)
        | RdpCommand::SetMicrophoneEnabled(_)
        | RdpCommand::ShareFolder(_)
        | RdpCommand::UnshareFolder(_)
        | RdpCommand::RemoteApp(_)
        | RdpCommand::SetLocked(_)
        | RdpCommand::ReceiveFiles { .. }
        | RdpCommand::CancelReceiveFiles { .. } => {
            return Err(rustrdp::Error::Invalid(
                "non-input command sent to input encoder",
            ));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credssp_reply_preserves_signed_and_unsigned_ntstatus_representations() {
        use sspi::credssp::{NStatusCode, TsRequest};
        let negotiate = TsRequest::default();
        let authenticate = TsRequest {
            pub_key_auth: Some(vec![1]),
            ..Default::default()
        };
        for bytes in [
            &[0x30, 13, 0xa0, 3, 2, 1, 6, 0xa4, 6, 2, 4, 0xc0, 0, 0, 0x6d][..],
            &[
                0x30, 14, 0xa0, 3, 2, 1, 6, 0xa4, 7, 2, 5, 0, 0xc0, 0, 0, 0x6d,
            ],
        ] {
            for (sent, expected) in [
                (
                    &negotiate,
                    RdpError::CredSspNegotiation(NStatusCode::LOGON_FAILURE),
                ),
                (
                    &authenticate,
                    RdpError::CredSspStatus(NStatusCode::LOGON_FAILURE),
                ),
            ] {
                let error = decode_credssp_reply(bytes, sent).unwrap_err();
                assert_eq!(error, expected);
                assert_eq!(error.server_code(), Some(0xc000_006d));
                assert!(error.to_string().contains("STATUS_LOGON_FAILURE"));
            }
        }
        assert_eq!(
            decode_credssp_reply(&[0x30, 2, 5, 0], &negotiate).unwrap_err(),
            RdpError::Protocol("CredSSP TSRequest")
        );
    }

    #[test]
    fn early_authorization_distinguishes_denied_access_from_a_malformed_result() {
        assert!(check_early_authorization(&0u32.to_le_bytes()).is_ok());
        let denied = check_early_authorization(&5u32.to_le_bytes()).unwrap_err();
        assert_eq!(denied.server_code(), Some(5));
        assert_eq!(denied.diagnostic_code(), "rdp-error-authorization-denied");
        assert_eq!(
            check_early_authorization(&42u32.to_le_bytes()),
            Err(RdpError::Protocol("Early User Authorization Result"))
        );
    }

    #[tokio::test]
    async fn full_receipt_queue_rejects_work_without_panicking_or_sending() {
        let (client, mut peer) = tokio::io::duplex(64);
        let writer = transport::Writer::new(transport::Framed::new(client), Duration::from_secs(1));
        let mut deliveries = Deliveries::new();
        for _ in 0..MAX_DELIVERIES {
            deliveries.spawn(std::future::pending());
        }
        assert_eq!(
            send_with_receipt(
                &writer,
                &mut deliveries,
                vec![1],
                None,
                Delivery::Paste { revision: 1 }
            )
            .await,
            Err(RdpError::Limit("pending transport receipts"))
        );
        assert_eq!(deliveries.len(), MAX_DELIVERIES);
        use tokio::io::AsyncReadExt;
        assert!(
            tokio::time::timeout(Duration::from_millis(10), peer.read_u8())
                .await
                .is_err()
        );
    }

    #[test]
    fn input_encoder_rejects_session_commands_without_panicking() {
        assert!(matches!(
            input(RdpCommand::Pointer { x: 4, y: 5 }),
            Ok(Input::Pointer { x: 4, y: 5 })
        ));
        for command in [
            RdpCommand::Resize {
                width: 800,
                height: 600,
            },
            RdpCommand::SetLocked(true),
            RdpCommand::SetAudioMuted(true),
        ] {
            assert!(matches!(input(command), Err(rustrdp::Error::Invalid(_))));
        }
    }

    #[test]
    fn relative_mouse_deltas_are_never_replaced_by_hover_or_absolute_motion() {
        for supported in [true, false] {
            let mut wire =
                include_bytes!("../../crates/rustrdp/examples/fixtures/server.rdp").to_vec();
            let cap = wire
                .windows(6)
                .position(|w| w == [13, 0, 88, 0, 0x35, 1])
                .unwrap();
            if supported {
                wire[cap + 4] |= 0x80;
            }
            let (session, _) = crate::rdp::input_worker::session_from_fixture(&wire);
            assert_eq!(session.info().relative_mouse(), supported);
            session.resume_input();
            let encoder = session.input_controller();
            let command = RdpCommand::RelativeMouse(rustrdp::RelativeMouse::Move { dx: -2, dy: 3 });
            let batch = encode_input(command, |input| encoder.encode_with_hover(input)).unwrap();
            assert_eq!(
                batch.map(|(packet, hover)| (packet.packets, hover, packet.pointer_changed)),
                supported.then(|| (vec![vec![4, 9, 0xa0, 0, 8, 254, 255, 3, 0]], false, false))
            );
        }
    }

    #[test]
    fn navigation_buttons_follow_the_servers_extended_mouse_capability() {
        for supported in [true, false] {
            let mut wire =
                include_bytes!("../../crates/rustrdp/examples/fixtures/server.rdp").to_vec();
            let cap = wire
                .windows(6)
                .position(|w| w == [13, 0, 88, 0, 0x35, 1])
                .unwrap();
            if !supported {
                wire[cap + 4] &= !4; // INPUT_FLAG_MOUSEX
            }
            let (session, _) = crate::rdp::input_worker::session_from_fixture(&wire);
            assert_eq!(session.info().mouse_extended(), supported);
            session.resume_input();
            let encoder = session.input_controller();
            for (button, flag) in [(RdpMouseButton::Back, 1), (RdpMouseButton::Forward, 2)] {
                for pressed in [true, false] {
                    let command = RdpCommand::MouseButton {
                        button,
                        pressed,
                        x: 0,
                        y: 0,
                    };
                    let batch = encode_input(command, |input| encoder.encode(input)).unwrap();
                    let down = if pressed { 0x80 } else { 0 };
                    assert_eq!(
                        batch.map(|batch| batch.packets),
                        supported.then(|| vec![vec![4, 9, 0x40, flag, down, 0, 0, 0, 0]])
                    );
                }
            }
            assert!(session.is_active());
        }
    }

    #[test]
    fn interaction_priority_preserves_drag_edges_and_coalesces_pointer_positions() {
        let (sender, mut commands) = commands::channel(32, 4096);
        let (_feedback, mut presented) = watch::channel(None);
        let button = |pressed, x| RdpCommand::MouseButton {
            button: RdpMouseButton::Left,
            pressed,
            x,
            y: 0,
        };
        for command in [
            button(true, 0),
            RdpCommand::Pointer { x: 10, y: 0 },
            RdpCommand::Pointer { x: 20, y: 0 },
            button(false, 20),
            RdpCommand::Pointer { x: 30, y: 0 },
        ] {
            sender
                .try_send(QueuedCommand::new(command, None), None)
                .unwrap();
        }
        let mut priority = InteractionBudget::new();
        let mut received = Vec::new();
        while let Some(Interaction::Command(queued)) = priority.next(&mut commands, &mut presented)
        {
            match queued.command {
                RdpCommand::MouseButton { pressed, x, .. } => received.push((Some(pressed), x)),
                RdpCommand::Pointer { x, .. } => received.push((None, x)),
                _ => panic!("unexpected drag command"),
            }
        }
        assert_eq!(
            received,
            [(Some(true), 0), (None, 20), (Some(false), 20), (None, 30)]
        );
    }

    #[test]
    fn interaction_flood_yields_to_network_and_frame_publication() {
        let (sender, mut commands) = commands::channel(32, 4096);
        let (feedback, mut presented) = watch::channel(None);
        for scancode in 1..=16 {
            sender
                .try_send(
                    QueuedCommand::new(
                        RdpCommand::Key {
                            scancode,
                            pressed: true,
                        },
                        None,
                    ),
                    None,
                )
                .unwrap();
        }
        let mut priority = InteractionBudget::new();
        // A frame receipt must not wait for an input backlog to drain. Using an
        // empty receipt exercises the watch notification without forging tokens.
        feedback.send_replace(None);
        assert!(matches!(
            priority.next(&mut commands, &mut presented),
            Some(Interaction::Presented(None))
        ));
        for expected in 1..InteractionBudget::BURST {
            let Some(Interaction::Command(queued)) = priority.next(&mut commands, &mut presented)
            else {
                panic!("queued input should precede another graphics decode");
            };
            assert!(
                matches!(queued.command, RdpCommand::Key { scancode, .. } if usize::from(scancode) == expected)
            );
        }
        feedback.send_replace(None);
        assert!(priority.next(&mut commands, &mut presented).is_none());
        assert!(!commands.is_empty());
        assert!(presented.has_changed().unwrap());
        // After giving the fair select a turn, priority resumes.
        priority.reset();
        assert!(matches!(
            priority.next(&mut commands, &mut presented),
            Some(Interaction::Presented(None))
        ));
        let Some(Interaction::Command(queued)) = priority.next(&mut commands, &mut presented)
        else {
            panic!("queued input was lost at the burst boundary");
        };
        assert!(matches!(
            queued.command,
            RdpCommand::Key { scancode: 8, .. }
        ));
    }

    #[tokio::test]
    #[cfg(feature = "rdp-enterprise")]
    async fn session_selection_is_only_sent_to_the_original_host_before_x224() {
        use tokio::io::AsyncReadExt;
        for redirected in [false, true] {
            let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                .await
                .unwrap();
            let address = listener.local_addr().unwrap();
            let peer = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                if !redirected {
                    let mut pre = [0; 32];
                    socket.read_exact(&mut pre).await.unwrap();
                    assert_eq!(
                        pre,
                        [
                            32, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 7, 0, 84, 0, 101, 0,
                            115, 0, 116, 0, 86, 0, 77, 0, 0, 0
                        ]
                    );
                }
                let mut x224 = [0; 19];
                socket.read_exact(&mut x224).await.unwrap();
                assert_eq!(x224.as_slice(), rustrdp::connection::negotiation_request());
            });
            let mut config = RdpConfig {
                host: address.ip().to_string(),
                port: address.port(),
                timeout_secs: 2,
                ..Default::default()
            };
            config.session.preconnection_blob = Some("TestVM".into());
            let request = rustrdp::connection::negotiation_request();
            let _ = begin_with_request(
                &config,
                None,
                Arc::new(Mutex::new(None)),
                &request,
                redirected,
                None,
            )
            .await;
            peer.await.unwrap();
        }
    }

    #[tokio::test]
    async fn peer_closes_during_negotiation_or_tls_reports_the_actual_phase() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for tls_started in [false, true] {
            let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                .await
                .unwrap();
            let address = listener.local_addr().unwrap();
            let peer = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 19];
                socket.read_exact(&mut request).await.unwrap();
                assert_eq!(
                    request.as_slice(),
                    rustrdp::connection::negotiation_request()
                );
                if tls_started {
                    socket
                        .write_all(&[3, 0, 0, 19, 14, 0xd0, 0, 0, 0, 0, 0, 2, 0, 8, 0, 8, 0, 0, 0])
                        .await
                        .unwrap();
                    // Consume the ClientHello so shutdown is a clean EOF rather
                    // than an OS-dependent reset caused by unread socket data.
                    let mut header = [0; 5];
                    socket.read_exact(&mut header).await.unwrap();
                    let length = usize::from(u16::from_be_bytes([header[3], header[4]]));
                    socket.read_exact(&mut vec![0; length]).await.unwrap();
                }
                socket.shutdown().await.unwrap();
            });
            let config = RdpConfig {
                host: address.ip().to_string(),
                port: address.port(),
                timeout_secs: 2,
                ..RdpConfig::default()
            };
            let error = match begin(&config, None, Arc::new(Mutex::new(None)), None).await {
                Ok(_) => panic!("closed peer unexpectedly completed the handshake"),
                Err(error) => error,
            };
            assert_eq!(
                error,
                RdpError::network(
                    if tls_started {
                        ConnectionStage::Tls
                    } else {
                        ConnectionStage::Negotiation
                    },
                    ConnectionFailure::Closed,
                )
            );
            peer.await.unwrap();
        }
    }

    #[tokio::test]
    async fn connection_deadline_preserves_the_timed_out_phase() {
        for stage in [
            ConnectionStage::Resolve,
            ConnectionStage::Connect,
            ConnectionStage::Negotiation,
            ConnectionStage::Tls,
        ] {
            let result =
                connection_step(Instant::now(), stage, std::future::pending::<Result<()>>()).await;
            assert_eq!(
                result,
                Err(RdpError::network(stage, ConnectionFailure::TimedOut))
            );
        }
    }

    #[tokio::test]
    async fn clipboard_retries_each_report_their_rejection() {
        let (events, mut received) = mpsc::channel(4);
        let mut previous = None;
        let mut request = None;
        let mut current_revision = 0;
        for action in [
            RdpClipboardAction::PasteText("local text".into(), RdpPasteShortcut::CtrlV),
            RdpClipboardAction::SendText("local text".into()),
            RdpClipboardAction::RequestText,
        ] {
            let command = RdpCommand::Clipboard {
                revision: 1,
                action,
            };
            for _ in 0..2 {
                prepare_command(&command, &mut current_revision, &mut request, &mut previous);
                for _ in 0..2 {
                    notify_rejection(
                        RdpError::ClipboardUnavailable,
                        Some(current_revision),
                        &events,
                        &mut previous,
                    )
                    .await
                    .unwrap();
                }
                assert!(matches!(
                    received.try_recv(),
                    Ok(RdpEvent::Clipboard {
                        revision: 1,
                        event: RdpClipboardEvent::Rejected(RdpError::ClipboardUnavailable),
                    })
                ));
                assert!(matches!(
                    received.try_recv(),
                    Err(mpsc::error::TryRecvError::Empty)
                ));
            }
        }
    }

    #[tokio::test]
    async fn viewport_retries_each_report_the_display_limit_once() {
        let (events, mut received) = mpsc::channel(4);
        let mut previous = None;
        let mut request = None;
        let mut revision = 0;
        let resize = RdpCommand::SetDesktopLayout(RdpDesktopLayout {
            size: (3840, 2160),
            desktop_scale: 100,
        });
        for _ in 0..2 {
            prepare_command(&resize, &mut revision, &mut request, &mut previous);
            for _ in 0..2 {
                notify_rejection(
                    RdpError::Limit("server display area"),
                    None,
                    &events,
                    &mut previous,
                )
                .await
                .unwrap();
            }
            assert!(matches!(
                received.try_recv(),
                Ok(RdpEvent::RequestRejected(RdpError::Limit(
                    "server display area"
                )))
            ));
            assert!(received.is_empty());
        }
    }

    #[tokio::test]
    async fn rejection_waits_for_event_queue_capacity() {
        let (events, mut received) = mpsc::channel(1);
        let mut previous = None;
        events.try_send(RdpEvent::Connected).unwrap();
        {
            let notification =
                notify_rejection(RdpError::ClipboardUnavailable, None, &events, &mut previous);
            tokio::pin!(notification);
            tokio::select! {
                biased;
                result = &mut notification => panic!("full queue returned {result:?}"),
                _ = std::future::ready(()) => {}
            }
            assert!(matches!(received.try_recv(), Ok(RdpEvent::Connected)));
            notification.await.unwrap();
        }
        assert!(matches!(
            received.try_recv(),
            Ok(RdpEvent::RequestRejected(RdpError::ClipboardUnavailable))
        ));
        assert_eq!(previous, Some((None, RdpError::ClipboardUnavailable)));
    }

    #[test]
    fn queued_barriers_keep_the_worker_revision_until_consumed() {
        let (commands, mut received) = mpsc::channel(2);
        let mut current_revision = 7;
        let mut request = Some(ClipboardRequest {
            revision: 7,
            deadline: Instant::now() + Duration::from_secs(1),
            paste: Some(PendingPaste {
                shortcut: RdpPasteShortcut::CtrlV,
                cancel: CancellationToken::new(),
            }),
        });
        let mut previous = None;
        commands
            .try_send(RdpCommand::Clipboard {
                revision: 7,
                action: RdpClipboardAction::Cancel,
            })
            .unwrap();
        commands
            .try_send(RdpCommand::Clipboard {
                revision: 8,
                action: RdpClipboardAction::Cancel,
            })
            .unwrap();
        assert_eq!(current_revision, 7);
        let cancelled = prepare_command(
            &received.try_recv().unwrap(),
            &mut current_revision,
            &mut request,
            &mut previous,
        );
        assert_eq!(cancelled, Some(7));
        assert_eq!(current_revision, 7);
        assert!(request.is_none());
        assert_eq!(
            prepare_command(
                &received.try_recv().unwrap(),
                &mut current_revision,
                &mut request,
                &mut previous,
            ),
            None
        );
        assert_eq!(current_revision, 8);
    }

    #[tokio::test]
    async fn queued_rejection_keeps_its_request_revision_across_a_new_barrier() {
        let (events, mut received) = mpsc::channel(2);
        let (commands, mut incoming) = mpsc::channel(1);
        let mut previous = None;
        let mut current_revision = 7;
        let mut request = None;
        notify_rejection(
            RdpError::ClipboardUnavailable,
            Some(current_revision),
            &events,
            &mut previous,
        )
        .await
        .unwrap();
        commands
            .try_send(RdpCommand::Clipboard {
                revision: 8,
                action: RdpClipboardAction::Cancel,
            })
            .unwrap();
        prepare_command(
            &incoming.try_recv().unwrap(),
            &mut current_revision,
            &mut request,
            &mut previous,
        );
        notify_rejection(
            RdpError::ClipboardUnavailable,
            Some(current_revision),
            &events,
            &mut previous,
        )
        .await
        .unwrap();
        assert!(matches!(
            received.try_recv(),
            Ok(RdpEvent::Clipboard {
                revision: 7,
                event: RdpClipboardEvent::Rejected(RdpError::ClipboardUnavailable),
            })
        ));
        assert!(matches!(
            received.try_recv(),
            Ok(RdpEvent::Clipboard {
                revision: 8,
                event: RdpClipboardEvent::Rejected(RdpError::ClipboardUnavailable),
            })
        ));
        assert!(received.is_empty());
    }

    #[test]
    fn releasing_paste_keys_preserves_the_pending_request() {
        let pending = Some(ClipboardRequest {
            revision: 1,
            deadline: Instant::now() + Duration::from_secs(1),
            paste: Some(PendingPaste {
                shortcut: RdpPasteShortcut::CtrlV,
                cancel: CancellationToken::new(),
            }),
        });
        let mut request = pending.clone();
        let mut current_revision = 1;
        let mut previous = Some((None, RdpError::ClipboardUnavailable));
        assert_eq!(
            prepare_command(
                &RdpCommand::Key {
                    scancode: 0x1d,
                    pressed: false
                },
                &mut current_revision,
                &mut request,
                &mut previous,
            ),
            None
        );
        assert_eq!(
            request.as_ref().map(|r| r.deadline),
            pending.as_ref().map(|r| r.deadline)
        );
        assert!(request.as_ref().unwrap().paste.is_some());
        assert_eq!(previous, Some((None, RdpError::ClipboardUnavailable)));
        assert_eq!(
            prepare_command(
                &RdpCommand::ReleaseAll,
                &mut current_revision,
                &mut request,
                &mut previous,
            ),
            Some(1)
        );
        assert!(request.is_none());
        assert_eq!(
            prepare_command(
                &RdpCommand::ReleaseAll,
                &mut current_revision,
                &mut request,
                &mut previous,
            ),
            None
        );
    }

    #[test]
    fn sending_clipboard_without_pasting_survives_navigation_and_focus_loss() {
        let pending = Some(ClipboardRequest {
            revision: 1,
            deadline: Instant::now() + Duration::from_secs(1),
            paste: None,
        });
        let mut request = pending.clone();
        let mut current_revision = 1;
        let mut previous = None;
        for command in [
            RdpCommand::Key {
                scancode: 0x0f,
                pressed: true,
            },
            RdpCommand::ReleaseAll,
            RdpCommand::Resize {
                width: 800,
                height: 600,
            },
        ] {
            assert_eq!(
                prepare_command(&command, &mut current_revision, &mut request, &mut previous),
                None
            );
            assert_eq!(
                request.as_ref().map(|r| r.deadline),
                pending.as_ref().map(|r| r.deadline)
            );
            assert!(request.as_ref().unwrap().paste.is_none());
        }
        assert_eq!(
            prepare_command(
                &RdpCommand::Clipboard {
                    revision: 2,
                    action: RdpClipboardAction::RequestText
                },
                &mut current_revision,
                &mut request,
                &mut previous,
            ),
            None
        );
        assert!(request.is_none());
        assert_eq!(current_revision, 2);
    }
}
