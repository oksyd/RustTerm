//! TLS/authentication and activation. Early graphics, channel requests and UDP
//! data belong to this attempt and move into the runtime only after activation.
use super::*;
use crate::rdp::transport::udp;
use rayon_core::{ThreadPool, ThreadPoolBuilder};
use std::sync::LazyLock;

static GRAPHICS_THREAD_POOL: LazyLock<Option<Arc<ThreadPool>>> = LazyLock::new(|| {
    build_graphics_thread_pool(std::thread::available_parallelism().ok()?.get()).map(Arc::new)
});

fn build_graphics_thread_pool(cpus: usize) -> Option<ThreadPool> {
    // The decoding thread renders one chunk itself. Leave another CPU for the UI.
    let helpers = std::num::NonZeroUsize::new(cpus.saturating_sub(2).min(3))?;
    ThreadPoolBuilder::new()
        .num_threads(helpers.get())
        .thread_name(|index| format!("rdp-raster-{index}"))
        .build()
        .ok()
}

fn uses_graphics_pipeline(config: &RdpConfig) -> bool {
    config.color_depth == 32
}

pub(super) enum Started {
    Ready(Box<Ready>),
    Redirect(crate::rdp::handoff::Handoff),
}
pub(super) struct Ready<S = TlsStream<DesktopStream>> {
    pub config: RdpConfig,
    pub broker: handoff::BrokerSession,
    pub gateway_idle: Option<Duration>,
    pub session: rustrdp::Session,
    pub bitmap_cache: Option<bitmap_cache::Store>,
    pub framed: Framed<S>,
    pub sidebands: Sidebands,
    pub startup_tunnels: std::collections::VecDeque<(
        rustrdp::multitransport::TransportProtocol,
        tokio_util::bytes::Bytes,
    )>,
    pub last_rejection: Option<(Option<u64>, RdpError)>,
    pub startup_audio: Vec<rustrdp::AudioEvent>,
    pub peripherals: peripherals::Host,
    pub startup_events: Vec<Event>,
    pub frame_snapshot: FrameSnapshot,
    pub completed_frame: Option<CompletedFrame>,
}
struct Handshake<'a> {
    broker: handoff::BrokerSession,
    framed: Stream,
    license_store: Option<licensing::Store>,
    gateway_idle: Option<Duration>,
    sidebands: Sidebands,
    connector: Connector,
    bitmap_cache: Option<bitmap_cache::Store>,
    events: &'a mpsc::Sender<RdpEvent>,
    handshake_deadline: Instant,
    startup_tunnels: std::collections::VecDeque<(
        rustrdp::multitransport::TransportProtocol,
        tokio_util::bytes::Bytes,
    )>,
    startup_tunnel_bytes: usize,
    startup_tunnel_limit: usize,
    last_rejection: Option<(Option<u64>, RdpError)>,
    startup_audio: Vec<rustrdp::AudioEvent>,
    peripherals: peripherals::Host,
    startup_events: Vec<Event>,
    frame_snapshot: FrameSnapshot,
    completed_frame: Option<CompletedFrame>,
}
enum Advance {
    Pending,
    Redirect(crate::rdp::handoff::Handoff),
    Output(Box<rustrdp::HandshakeOutput>),
}

pub(super) fn client_config(
    config: &RdpConfig,
    udp_route: Option<&udp::Route>,
    physical_layout: Option<&monitors::PhysicalLayout>,
    devices: RdpLocalDevices,
) -> Result<ClientConfig> {
    let desktop_scale = config.desktop_scale.unwrap_or(100);
    let virtual_count = if config.remote_app.is_some() {
        1
    } else {
        config.monitor_count
    };
    let size = match physical_layout {
        Some(layout) => layout.size,
        None => config.desktop_size().ok_or(RdpError::InvalidConfig)?,
    };
    let client_config = ClientConfig {
        auto_reconnect: true,
        #[cfg(feature = "rdp-enterprise")]
        static_channels: config
            .session
            .multiparty
            .then_some(rustrdp::StaticChannelName::MULTIPARTY)
            .into_iter()
            .collect(),
        pen_input: config.remote_app.is_none() && devices.pen_input,
        touch_max_contacts: if config.remote_app.is_none() {
            devices.touch_max_contacts
        } else {
            0
        },
        username: config.username.clone(),
        domain: config.domain.clone().unwrap_or_default(),
        client_name: "RustTerm".into(),
        license_code_page: config.license_code_page,
        desktop: config.session.desktop(devices.keyboard),
        time_zone: if config.redirect_time_zone {
            crate::rdp::time_zone::local()
        } else {
            None
        },
        remote_app: config
            .remote_app
            .as_ref()
            .map(|app| rustrdp::remote_app::RemoteApp {
                program: app.program.clone(),
                arguments: app.arguments.clone(),
                working_directory: app.working_directory.clone(),
                local_move_size: cfg!(any(windows, target_os = "linux")),
            }),
        width: size.0,
        height: size.1,
        color_depth: match config.color_depth {
            8 => ColorDepth::Bpp8,
            15 => ColorDepth::Bpp15,
            16 => ColorDepth::Bpp16,
            24 => ColorDepth::Bpp24,
            32 => ColorDepth::Bpp32,
            _ => return Err(RdpError::InvalidConfig),
        },
        desktop_scale,
        clipboard: config.clipboard,
        clipboard_files: config.clipboard && config.clipboard_files,
        audio_output: config.audio_output,
        // Capability is independent of the current local display mode.
        dynamic_resolution: config.remote_app.is_none(),
        bulk_compression: config.compression.then_some(BulkCompression::Rdp61),
        allow_lossy_bitmaps: config.allow_lossy_bitmaps,
        // GNOME requires RDPGFX even when AVC/lossy bitmap decoding is disabled.
        graphics_pipeline: uses_graphics_pipeline(config),
        graphics_qoe: config.session.graphics_qoe && uses_graphics_pipeline(config),
        #[cfg(any(windows, target_os = "linux"))]
        avc_decoder: Some(crate::rdp::video::create),
        #[cfg(not(any(windows, target_os = "linux")))]
        avc_decoder: None,
        multitransport: udp_route.is_some(),
        frame_acknowledgements: if config.remote_app.is_some() && !uses_graphics_pipeline(config) {
            None
        } else {
            std::num::NonZeroU32::new(3)
        },
        monitors: if let Some(layout) = physical_layout {
            layout.monitors.clone()
        } else if virtual_count > 1 {
            monitors::virtual_layout(virtual_count, config.width, config.height, desktop_scale)
        } else {
            Vec::new()
        },
        audio_input: config.audio_input,
        live_drives: cfg!(any(target_os = "linux", windows)) && config.remote_app.is_none(),
        shared_drives: config
            .shared_folders
            .iter()
            .map(|folder| folder.name.clone())
            .collect(),
        limits: desktop_limits(),
        ..ClientConfig::default()
    };
    client_config
        .validate()
        .map_err(|_| RdpError::InvalidConfig)?;
    Ok(client_config)
}
pub(super) async fn connect(
    attempt: ConnectionAttempt,
    tunnel: Option<Tunnel>,
    physical_layout: Option<&monitors::PhysicalLayout>,
    devices: RdpLocalDevices,
    directories: &RdpDirectories,
    events: &mpsc::Sender<RdpEvent>,
) -> Result<Started> {
    let ConnectionAttempt {
        reconnect,
        config,
        password,
        handoff,
    } = attempt;
    let duration = Duration::from_secs(config.timeout_secs);
    let (mut framed, negotiation, public_key) = if let Some(handoff) = &handoff {
        // Broker targets require system trust. RDSTLS has its own delegated
        // certificate. Neither can prompt to replace the broker's saved pin.
        let challenge = Arc::new(Mutex::new(None));
        let request = handoff.request(config.security.negotiation())?;
        begin_with_request(
            &config,
            config.certificate_sha256.clone(),
            challenge,
            &request,
            matches!(handoff, handoff::Handoff::RdsTls(_)),
            tunnel.as_ref(),
        )
        .await?
    } else {
        begin_trusted(&config, events, tunnel.as_ref()).await?
    };
    let socket = framed.get_ref().get_ref().0;
    #[cfg(feature = "rdp-enterprise")]
    let mut config = config;
    #[cfg(feature = "rdp-enterprise")]
    let policy = match socket {
        DesktopStream::Gateway { policy, .. } => Some(gateway::apply_policy(&mut config, policy)),
        _ => None,
    };
    let udp_route = udp::Route::from_stream(socket)
        .map_err(|error| RdpError::io(ConnectionStage::SocketSetup, error))?;
    let mut client_config = client_config(&config, udp_route.as_ref(), physical_layout, devices)?;
    #[cfg(feature = "rdp-enterprise")]
    if let Some(ref policy) = policy {
        client_config.live_drives &= policy.live_drives;
    }
    let delegated = matches!(handoff, Some(handoff::Handoff::RdsTls(_)));
    client_config.auto_reconnect &= !delegated;
    let deadline = Instant::now() + duration;
    tokio::time::timeout_at(
        deadline,
        authenticate(
            &mut framed,
            negotiation,
            &config,
            password.as_deref(),
            handoff.as_ref(),
            public_key,
            tunnel.as_ref(),
        ),
    )
    .await
    .map_err(|_| RdpError::network(framed.stage(), ConnectionFailure::TimedOut))??;
    drop(password);
    let broker = handoff::BrokerSession::new(&config, handoff.as_ref());
    let session_id = broker.id;
    let persistent = config.persistent_bitmap_cache
        && config.remote_app.is_none()
        && !delegated
        && !config.session.public_mode;
    drop(handoff);
    Step::Rdp(ConnectionStage::SessionSetup).begin();
    framed.set_stage(ConnectionStage::SessionSetup);
    let peripherals = peripherals::Host::prepare(&config, &mut client_config).await?;
    let startup_tunnel_limit = client_config.limits.max_channel_message;
    let separate_pointer = config.remote_app.is_none();
    let connector = Connector::from_negotiation(client_config, negotiation)?
        .with_pointer_composition(!separate_pointer)
        .with_standard_graphics_cache();
    let connector = if session_id.is_some()
        || config.load_balance_info.is_some()
        || !config.broker_targets.is_empty()
    {
        connector.with_server_redirection(session_id)
    } else {
        connector
    };
    let certificate = framed
        .get_ref()
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|chain| chain.first())
        .ok_or(RdpError::Tls)?;
    let fingerprint = tls::fingerprint(certificate.as_ref());
    let sidebands = Sidebands::new(udp_route, config.host.clone(), fingerprint, duration);
    let (connector, bitmap_cache) = if persistent
        && let Some(directory) = directories.cache.as_deref()
        && let Some((store, entries)) =
            bitmap_cache::load(directory, &config, sidebands.fingerprint()).await
    {
        (connector.with_persistent_bitmap_cache(entries), Some(store))
    } else {
        (connector, None)
    };
    let connector = match reconnect
        .filter(|_| !delegated)
        .and_then(|ticket| ticket.for_peer(&config, sidebands.fingerprint(), session_id))
    {
        Some(cookie) => connector.with_reconnect_cookie(cookie),
        None => connector,
    };
    let handshake = Handshake {
        broker,
        license_store: None,
        #[cfg(feature = "rdp-enterprise")]
        gateway_idle: policy.and_then(|p| p.idle_timeout),
        #[cfg(not(feature = "rdp-enterprise"))]
        gateway_idle: None,
        bitmap_cache,
        framed,
        sidebands,
        connector,
        events,
        handshake_deadline: deadline,
        startup_tunnels: Default::default(),
        startup_tunnel_bytes: 0,
        startup_tunnel_limit,
        last_rejection: None,
        startup_audio: Vec::new(),
        peripherals,
        startup_events: Vec::new(),
        frame_snapshot: FrameSnapshot::with_audit(
            std::env::var_os("RUSTTERM_RDP_AUDIT_DAMAGE").is_some_and(|v| v == "1"),
        )
        .with_separate_pointer(separate_pointer),
        completed_frame: None,
    };
    tokio::time::timeout_at(
        deadline,
        handshake.activate(config, directories.state.as_deref()),
    )
    .await
    .map_err(|_| RdpError::network(ConnectionStage::SessionSetup, ConnectionFailure::TimedOut))?
}

async fn authenticate(
    framed: &mut Stream,
    negotiation: NegotiationResponse,
    config: &RdpConfig,
    password: Option<&Secret>,
    handoff: Option<&crate::rdp::handoff::Handoff>,
    public_key: Vec<u8>,
    tunnel: Option<&Tunnel>,
) -> Result<()> {
    if let Some(handoff::Handoff::RdsTls(handoff)) = handoff {
        Step::Rdp(ConnectionStage::Authentication).begin();
        framed.read_rdstls_capabilities().await?;
        framed.write(&handoff.authentication).await?;
        framed.read_rdstls_result().await?;
        Step::Rdp(ConnectionStage::Authentication).passed();
    } else {
        nla(
            framed,
            negotiation.protocol,
            config,
            password.ok_or(RdpError::Authentication)?,
            public_key,
            tunnel,
        )
        .await?;
    }
    Ok(())
}
impl Handshake<'_> {
    async fn activate(
        mut self,
        config: RdpConfig,
        state: Option<&std::path::Path>,
    ) -> Result<Started> {
        self.framed.write(&self.connector.start()?).await?;
        loop {
            let output = match self.next(&config, state).await? {
                Advance::Pending => continue,
                Advance::Redirect(handoff) => return Ok(Started::Redirect(handoff)),
                Advance::Output(output) => output,
            };
            self.framed.write_packets(output.packets).await?;
            if let Some(license) = output.issued_license {
                let store = self.license_store.take().ok_or(RdpError::LicenseStore)?;
                if let Err(error) = store.persist(license).await {
                    notify_rejection(error, None, self.events, &mut self.last_rejection).await?;
                }
            }
            for event in output.events {
                self.event(event).await?;
            }
            if let Some(mut session) = output.session {
                if uses_graphics_pipeline(&config)
                    && let Some(pool) = GRAPHICS_THREAD_POOL.as_ref()
                {
                    session.set_graphics_thread_pool(pool.clone());
                }
                return Ok(Started::Ready(Box::new(Ready {
                    gateway_idle: self.gateway_idle,
                    broker: self.broker,
                    config,
                    session,
                    framed: self.framed,
                    sidebands: self.sidebands,
                    bitmap_cache: self.bitmap_cache,
                    startup_tunnels: self.startup_tunnels,
                    last_rejection: self.last_rejection,
                    startup_audio: self.startup_audio,
                    peripherals: self.peripherals,
                    startup_events: self.startup_events,
                    frame_snapshot: self.frame_snapshot,
                    completed_frame: self.completed_frame,
                })));
            }
        }
    }
    async fn next(
        &mut self,
        config: &RdpConfig,
        state: Option<&std::path::Path>,
    ) -> Result<Advance> {
        let output = tokio::select! {
            packet = self.framed.read_pdu() => {
                let packet = packet?;
                if let Some(payload) = self.connector.server_redirection(&packet)? {
                    return Ok(self.broker.parse(payload)?.map_or(Advance::Pending, Advance::Redirect));
                }
                if self.connector.license_requested(&packet) {
                    self.license_store = Some(licensing::Store::prepare(
                        state, config, self.sidebands.fingerprint(), &mut self.connector
                    ).await?);
                }
                let mut snapshot_error = None;
                let output = self.connector.advance_with_frames(&packet, |completed| {
                    match self.frame_snapshot.capture_completed(completed) {
                        Ok(Some(frame)) => self.completed_frame = Some(frame),
                        Ok(None) => {}
                        Err(error) => snapshot_error = Some(error),
                    }
                })?;
                if let Some(error) = snapshot_error { return Err(error); }
                output
            },
            Some(update) = self.sidebands.next() => match update {
                sidebands::Update::Connected { request_id, result } => rustrdp::HandshakeOutput {
                    events: self.connector.complete_multitransport(request_id, if result.is_ok() { 0 } else { 0x8000_4004 })?,
                    ..rustrdp::HandshakeOutput::default()
                },
                sidebands::Update::Data { protocol, packet } => {
                    self.startup_tunnel_bytes = self.startup_tunnel_bytes.checked_add(packet.len()).filter(|bytes| *bytes <= self.startup_tunnel_limit).ok_or(RdpError::Limit("startup tunnel bytes"))?;
                    if self.startup_tunnels.len() >= 4096 { return Err(RdpError::Limit("startup tunnel packet count")); }
                    self.startup_tunnels.push_back((protocol, packet));
                    return Ok(Advance::Pending);
                }
                sidebands::Update::Closed { .. } => return Err(RdpError::network(ConnectionStage::Multitransport, ConnectionFailure::Closed)),
            },
        };
        Ok(Advance::Output(Box::new(output)))
    }
    async fn event(&mut self, event: Event) -> Result<()> {
        match event {
            // The active worker publishes the negotiated state after Connected.
            Event::TouchReady(_) => {}
            Event::Logon(_)
            | Event::KeyboardIndicators(_)
            | Event::KeyboardIme(_)
            | Event::ServerMonitorLayout(_) => {
                self.startup_events.retain(|queued| {
                    std::mem::discriminant(queued) != std::mem::discriminant(&event)
                });
                self.startup_events.push(event);
            }
            Event::AutoReconnect(_) => {
                // Only the newest ticket is usable. Publish it after Connected.
                self.startup_events
                    .retain(|event| !matches!(event, Event::AutoReconnect(_)));
                if matches!(event, Event::AutoReconnect(None)) {
                    self.events
                        .send(RdpEvent::ReconnectTicket(None))
                        .await
                        .map_err(|_| RdpError::Disconnected)?;
                } else {
                    self.startup_events.push(event);
                }
            }
            Event::RemoteApp(event) => self
                .events
                .send(RdpEvent::RemoteApp(event))
                .await
                .map_err(|_| RdpError::Disconnected)?,
            Event::ClipboardOffer => self
                .events
                .send(RdpEvent::Clipboard {
                    revision: 0,
                    event: RdpClipboardEvent::Offer,
                })
                .await
                .map_err(|_| RdpError::Disconnected)?,
            Event::ClipboardText(text) => self
                .events
                .send(RdpEvent::Clipboard {
                    revision: 0,
                    event: RdpClipboardEvent::Text(text),
                })
                .await
                .map_err(|_| RdpError::Disconnected)?,
            Event::ClipboardContent(content) => self
                .events
                .send(RdpEvent::Clipboard {
                    revision: 0,
                    event: RdpClipboardEvent::Content(content),
                })
                .await
                .map_err(|_| RdpError::Disconnected)?,
            Event::ClipboardUnavailable => self
                .events
                .send(RdpEvent::Clipboard {
                    revision: 0,
                    event: RdpClipboardEvent::Unavailable,
                })
                .await
                .map_err(|_| RdpError::Disconnected)?,
            Event::RequestRejected(error) => {
                notify_rejection(error, None, self.events, &mut self.last_rejection).await?
            }
            Event::Disconnected { .. } => return Err(RdpError::Disconnected),
            event @ (Event::PrinterXps { .. }
            | Event::StaticChannel { .. }
            | Event::DynamicChannel(_)
            | Event::Capture(_)
            | Event::Drives(_)
            | Event::DriveRequest(_)) => {
                if self.startup_events.len() >= 128 {
                    return Err(RdpError::Limit("startup redirection request count"));
                }
                self.startup_events.push(event);
            }
            Event::Audio(event) => {
                if self.startup_audio.len() >= 128 {
                    return Err(RdpError::Limit("startup audio event count"));
                }
                self.startup_audio.push(event);
            }
            Event::ClipboardFileRequest(_) | Event::ClipboardFilesReleased { .. } => {}
            event @ (Event::ClipboardFiles { .. }
            | Event::ClipboardFileContents { .. }
            | Event::ClipboardRemoteFilesCancelled { .. }) => {
                if self.startup_events.len() >= 32 {
                    return Err(RdpError::Limit("startup clipboard file event count"));
                }
                self.startup_events.push(event);
            }
            Event::Send(packet) => self.framed.write(&packet).await?,
            Event::MultitransportRequest(request) => {
                let id = request.id;
                if !self.sidebands.open(request, Some(self.handshake_deadline)) {
                    for response in self.connector.complete_multitransport(id, 0x8000_4004)? {
                        if let Event::Send(packet) = response {
                            self.framed.write(&packet).await?;
                        }
                    }
                }
            }
            Event::SendTunnel { protocol, payloads } => self
                .sidebands
                .send(protocol, payloads, None, None)
                .await
                .map_err(|error| error.at_stage(ConnectionStage::Multitransport))?,
            Event::MultitransportSynchronized { packets } => {
                self.framed.write_packets(packets).await?;
            }
            Event::Deactivated => {
                self.startup_events.retain(|event| {
                    !matches!(
                        event,
                        Event::KeyboardIndicators(_)
                            | Event::KeyboardIme(_)
                            | Event::ServerMonitorLayout(_)
                    )
                });
                self.completed_frame = None;
                self.frame_snapshot.invalidate();
            }
            Event::GraphicsChanged
            | Event::Resized { .. }
            | Event::GraphicsFrameBegin { .. }
            | Event::GraphicsFrameEnd { .. }
            | Event::ClipboardPublished
            | Event::ClipboardPublishRejected => {}
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn multitransport_is_advertised_only_with_a_udp_route_for_the_connected_peer() {
        use crate::rdp::transport::udp::Route;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let peer = listener.local_addr().unwrap();
        let socket =
            DesktopStream::Network(NetworkStream::Tcp(TcpStream::connect(peer).await.unwrap()));
        let route = Route::from_stream(&socket).unwrap();
        assert!(matches!(route, Some(Route::Direct(addr)) if addr == peer));
        let profile = RdpConfig::default();
        let advertises = |route| {
            client_config(&profile, route, None, Default::default())
                .unwrap()
                .multitransport
        };
        assert!(advertises(route.as_ref()));
        assert!(!advertises(None));
    }

    #[test]
    fn qoe_is_an_explicit_graphics_diagnostics_option() {
        let mut profile: RdpConfig = toml::from_str("").unwrap();
        let options = |p: &RdpConfig| client_config(p, None, None, Default::default()).unwrap();
        assert!(!options(&profile).graphics_qoe);
        profile.session.graphics_qoe = true;
        let restored = toml::from_str(&toml::to_string(&profile).unwrap()).unwrap();
        assert!(options(&restored).graphics_qoe);
    }

    #[test]
    fn bulk_compression_offers_all_supported_packages_only_when_enabled() {
        for compression in [true, false] {
            let config = RdpConfig {
                compression,
                ..Default::default()
            };
            let client = client_config(&config, None, None, Default::default()).unwrap();
            assert_eq!(
                client.bulk_compression,
                compression.then_some(BulkCompression::Rdp61)
            );
        }
    }

    #[test]
    fn time_zone_is_only_disclosed_for_opted_in_profiles() {
        let mut profile: RdpConfig = toml::from_str("").unwrap();
        let zone = |profile: &RdpConfig| {
            client_config(profile, None, None, Default::default())
                .unwrap()
                .time_zone
        };
        assert!(zone(&profile).is_none());
        profile.redirect_time_zone = true;
        let restored = toml::from_str(&toml::to_string(&profile).unwrap()).unwrap();
        assert!(zone(&restored).is_some());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_offers_the_platform_avc_decoder_without_overriding_quality() {
        for allow_lossy_bitmaps in [true, false] {
            let config = RdpConfig {
                allow_lossy_bitmaps,
                ..Default::default()
            };
            let client = client_config(&config, None, None, RdpLocalDevices::default()).unwrap();
            assert_eq!(client.allow_lossy_bitmaps, allow_lossy_bitmaps);
            assert!(client.avc_decoder.is_some());
        }
    }

    #[test]
    fn local_monitor_selection_drives_session_geometry_including_an_external_primary() {
        let displays = [
            monitors::Display {
                id: "internal".into(),
                name: String::new(),
                bounds: [0, 0, 1920, 1080],
                scale: 150,
                orientation: 0,
                primary: true,
            },
            monitors::Display {
                id: "portrait".into(),
                name: String::new(),
                bounds: [-1440, -400, 0, 2160],
                scale: 125,
                orientation: 90,
                primary: false,
            },
        ];
        let settings = RdpConfig {
            local_monitors: Some(vec!["portrait".into(), "internal".into()]),
            ..Default::default()
        };
        let layout = monitors::PhysicalLayout::resolve(
            &displays,
            settings.local_monitors.as_deref().unwrap(),
        )
        .unwrap();
        let client =
            client_config(&settings, None, Some(&layout), RdpLocalDevices::default()).unwrap();
        assert_eq!((client.width, client.height), (3360, 2560));
        assert_eq!(
            (
                client.monitors[0].left,
                client.monitors[0].top,
                client.monitors[0].orientation
            ),
            (0, 0, 90)
        );
        assert_eq!(
            (
                client.monitors[1].left,
                client.monitors[1].top,
                client.monitors[1].scale
            ),
            (1440, 400, 150)
        );
        assert!(
            client.dynamic_resolution,
            "local monitors require Display Control for hotplug"
        );
    }

    #[test]
    fn graphics_pool_leaves_capacity_for_the_decoder_and_ui() {
        for (cpus, helpers) in [(1, 0), (2, 0), (3, 1), (4, 2), (32, 3)] {
            let pool = build_graphics_thread_pool(cpus);
            assert_eq!(pool.map_or(0, |pool| pool.current_num_threads()), helpers);
        }
    }

    #[test]
    fn touch_channel_uses_the_attached_desktop_digitizer_capacity() {
        let desktop = RdpConfig::default();
        assert_eq!(
            client_config(
                &desktop,
                None,
                None,
                RdpLocalDevices {
                    touch_max_contacts: 0,
                    ..Default::default()
                }
            )
            .unwrap()
            .touch_max_contacts,
            0
        );
        assert_eq!(
            client_config(
                &desktop,
                None,
                None,
                RdpLocalDevices {
                    touch_max_contacts: 10,
                    ..Default::default()
                }
            )
            .unwrap()
            .touch_max_contacts,
            10
        );
    }

    #[test]
    fn enhanced_remote_app_requests_gfx_only_at_full_color_depth() {
        let mut config = RdpConfig {
            remote_app: Some(crate::config::RdpRemoteApp {
                program: "||notepad".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        for depth in [32, 16] {
            config.color_depth = depth;
            let client = client_config(&config, None, None, Default::default()).unwrap();
            assert_eq!(client.graphics_pipeline, depth == 32);
            assert_eq!(client.frame_acknowledgements.is_some(), depth == 32);
        }
    }

    #[test]
    #[cfg(feature = "rdp-enterprise")]
    fn multiparty_is_only_requested_for_explicit_sharing_profiles() {
        let mut config = RdpConfig::default();
        let channels = |config: &RdpConfig| {
            client_config(config, None, None, Default::default())
                .unwrap()
                .static_channels
        };
        assert!(channels(&config).is_empty());
        config.session.preconnection_id = Some(42);
        assert!(channels(&config).is_empty());
        config.session.multiparty = true;
        assert_eq!(channels(&config), [rustrdp::StaticChannelName::MULTIPARTY]);
    }

    #[test]
    fn remote_app_does_not_advertise_a_desktop_touch_surface() {
        let config = RdpConfig {
            remote_app: Some(crate::config::RdpRemoteApp {
                program: "||notepad".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            client_config(
                &config,
                None,
                None,
                RdpLocalDevices {
                    touch_max_contacts: 10,
                    ..Default::default()
                }
            )
            .unwrap()
            .touch_max_contacts,
            0
        );
    }

    #[test]
    fn administrative_session_requests_session_zero_without_overriding_broker_session() {
        let mut settings = RdpConfig::default();
        settings.session.admin = true;
        let client = client_config(&settings, None, None, Default::default()).unwrap();
        for id in [None, Some(42u32)] {
            let mut connector = Connector::new(client.clone(), SecurityProtocol::Hybrid).unwrap();
            if id.is_some() {
                connector = connector.with_server_redirection(id);
            }
            let hello = connector.start().unwrap();
            let mut cluster = vec![4, 192, 12, 0, 23, 0, 0, 0];
            cluster.extend(id.unwrap_or_default().to_le_bytes());
            assert!(hello.windows(cluster.len()).any(|p| p == cluster));
        }
    }

    #[test]
    fn three_4k_displays_use_one_wide_desktop_without_expanding_the_frame_budget() {
        let settings = RdpConfig {
            width: 3840,
            height: 2160,
            monitor_count: 3,
            ..Default::default()
        };
        let client = client_config(&settings, None, None, Default::default()).unwrap();
        assert_eq!((client.width, client.height), (11520, 2160));
        assert_eq!(
            rustrdp::monitor::validate(&client.monitors, client.limits).unwrap(),
            (11520, 2160)
        );
        assert!(client.limits.frame_bytes(16384, 2160).is_err());
        assert!(client.limits.frame_bytes(32767, 200).is_err());
    }

    #[test]
    fn virtual_monitor_layout_obeys_protocol_count_and_never_wraps_the_desktop_width() {
        let mut profile = RdpConfig {
            monitor_count: 16,
            width: 1920,
            height: 1080,
            ..Default::default()
        };
        let client = client_config(&profile, None, None, Default::default()).unwrap();
        assert_eq!(client.monitors.len(), 16);
        assert_eq!(client.monitors[15].left, 28800);
        assert_eq!((client.width, client.height), (30720, 1080));

        profile.width = 8192;
        assert!(client_config(&profile, None, None, Default::default()).is_err());
    }

    #[test]
    fn display_control_capability_remains_available_when_initial_resolution_is_fixed() {
        let mut config = RdpConfig {
            dynamic_resolution: false,
            ..Default::default()
        };
        let initial = (config.width, config.height);
        let negotiated = client_config(
            &config,
            None,
            None,
            RdpLocalDevices {
                touch_max_contacts: 0,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(negotiated.dynamic_resolution);
        assert_eq!((negotiated.width, negotiated.height), initial);
        assert!(!config.uses_dynamic_resolution());
        config.monitor_count = 2;
        assert!(
            client_config(
                &config,
                None,
                None,
                RdpLocalDevices {
                    touch_max_contacts: 0,
                    ..Default::default()
                }
            )
            .unwrap()
            .dynamic_resolution
        );
    }
}
