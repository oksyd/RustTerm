//! TLS/authentication and activation. Early graphics, channel requests and UDP
//! data belong to this attempt and move into the runtime only after activation.
use super::*;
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
    config.color_depth == 32 && config.remote_app.is_none()
}

pub(super) enum Started {
    Ready(Box<Ready>),
    Redirect(crate::rdp::handoff::Handoff),
}
pub(super) struct Ready<S = TlsStream<NetworkStream>> {
    pub config: RdpConfig,
    pub session: rustrdp::Session,
    pub framed: Framed<S>,
    pub sidebands: Sidebands,
    pub startup_tunnels: std::collections::VecDeque<(
        rustrdp::multitransport::TransportProtocol,
        tokio_util::bytes::Bytes,
    )>,
    pub last_rejection: Option<(Option<u64>, RdpError)>,
    pub startup_audio: Vec<rustrdp::AudioEvent>,
    pub startup_events: Vec<Event>,
    pub frame_snapshot: FrameSnapshot,
    pub completed_frame: Option<CompletedFrame>,
}
struct Handshake<'a> {
    framed: Stream,
    sidebands: Sidebands,
    connector: Connector,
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
    startup_events: Vec<Event>,
    frame_snapshot: FrameSnapshot,
    completed_frame: Option<CompletedFrame>,
}
enum Advance {
    Pending,
    Redirect(crate::rdp::handoff::Handoff),
    Output(Box<rustrdp::HandshakeOutput>),
}

fn client_config(
    config: &RdpConfig,
    tunneled: bool,
    physical_layout: Option<&monitors::PhysicalLayout>,
    devices: RdpLocalDevices,
) -> Result<ClientConfig> {
    let desktop_scale = config.desktop_scale.unwrap_or(100);
    let virtual_count = if config.remote_app.is_some() {
        1
    } else {
        config.monitor_count
    };
    let size = physical_layout.map_or_else(
        || (config.width * u16::from(virtual_count), config.height),
        |layout| layout.size,
    );
    let client_config = ClientConfig {
        auto_reconnect: true,
        pen_input: config.remote_app.is_none() && devices.pen_input,
        touch_max_contacts: if config.remote_app.is_none() {
            devices.touch_max_contacts
        } else {
            0
        },
        username: config.username.clone(),
        domain: config.domain.clone().unwrap_or_default(),
        client_name: "RustTerm".into(),
        remote_app: config
            .remote_app
            .as_ref()
            .map(|app| rustrdp::remote_app::RemoteApp {
                program: app.program.clone(),
                arguments: app.arguments.clone(),
                working_directory: app.working_directory.clone(),
                local_move_size: cfg!(target_os = "linux"),
            }),
        width: size.0,
        height: size.1,
        color_depth: match config.color_depth {
            16 => ColorDepth::Bpp16,
            32 => ColorDepth::Bpp32,
            _ => return Err(RdpError::InvalidConfig),
        },
        desktop_scale,
        clipboard: config.clipboard,
        clipboard_files: config.clipboard && config.clipboard_files,
        audio_output: config.audio_output,
        // Capability is independent of the current local display mode.
        dynamic_resolution: config.supports_window_resize(),
        bulk_compression: config.compression.then_some(BulkCompression::Rdp5),
        allow_lossy_bitmaps: config.allow_lossy_bitmaps,
        // GNOME requires RDPGFX even when AVC/lossy bitmap decoding is disabled.
        graphics_pipeline: uses_graphics_pipeline(config),
        #[cfg(windows)]
        avc_decoder: Some(crate::rdp::video::create),
        #[cfg(not(windows))]
        avc_decoder: None,
        multitransport: !tunneled,
        frame_acknowledgements: if config.remote_app.is_some() {
            None
        } else {
            std::num::NonZeroU32::new(3)
        },
        monitors: if let Some(layout) = physical_layout {
            layout.monitors.clone()
        } else if virtual_count > 1 {
            (0..config.monitor_count)
                .map(|index| rustrdp::Monitor {
                    left: i32::from(config.width) * i32::from(index),
                    top: 0,
                    width: config.width,
                    height: config.height,
                    primary: index == 0,
                    orientation: 0,
                    scale: desktop_scale,
                })
                .collect()
        } else {
            Vec::new()
        },
        audio_input: config.audio_input,
        shared_drives: config
            .shared_folders
            .iter()
            .map(|folder| folder.name.clone())
            .collect(),
        limits: desktop_limits(),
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
    events: &mpsc::Sender<RdpEvent>,
) -> Result<Started> {
    let ConnectionAttempt {
        reconnect,
        config,
        password,
        handoff,
    } = attempt;
    let mut client_config = client_config(&config, tunnel.is_some(), physical_layout, devices)?;
    // Broker handoffs can end at a different security identity. Resume only a
    // direct session with a ticket issued by its authenticated endpoint.
    client_config.auto_reconnect = handoff.is_none();
    let duration = Duration::from_secs(config.timeout_secs);
    let (mut framed, negotiation, public_key) = if let Some(handoff) = &handoff {
        // The authenticated source supplied the destination certificate. It is
        // scoped to this attempt and must never replace the saved profile pin.
        let challenge = Arc::new(Mutex::new(None));
        let request = Zeroizing::new(rustrdp::connection::redirection_request(&handoff.routing)?);
        begin_with_request(
            &config,
            Some(handoff.certificate_pin.clone()),
            challenge,
            &request,
            true,
            tunnel.as_ref(),
        )
        .await?
    } else {
        begin_trusted(&config, events, tunnel.as_ref()).await?
    };
    let (socket, secured) = framed.get_ref().get_ref();
    let peer = socket
        .peer_addr()
        .map_err(|error| RdpError::io(ConnectionStage::SocketSetup, error))?;
    let certificate = secured
        .peer_certificates()
        .and_then(|chain| chain.first())
        .ok_or(RdpError::Tls)?;
    let sidebands = Sidebands::new(
        peer,
        config.host.clone(),
        tls::fingerprint(certificate.as_ref()),
        duration,
    );
    let deadline = Instant::now() + duration;
    tokio::time::timeout_at(
        deadline,
        authenticate(
            &mut framed,
            negotiation,
            &config,
            password.as_ref(),
            handoff.as_ref(),
            public_key,
        ),
    )
    .await
    .map_err(|_| RdpError::network(framed.stage(), ConnectionFailure::TimedOut))??;
    drop(password);
    drop(handoff);
    framed.set_stage(ConnectionStage::SessionSetup);
    let startup_tunnel_limit = client_config.limits.max_channel_message;
    let separate_pointer = config.remote_app.is_none();
    let connector = Connector::from_negotiation(client_config, negotiation)?
        .with_pointer_composition(!separate_pointer)
        .with_standard_graphics_cache();
    let connector =
        match reconnect.and_then(|ticket| ticket.for_peer(&config, sidebands.fingerprint())) {
            Some(cookie) => connector.with_reconnect_cookie(cookie),
            None => connector,
        };
    let handshake = Handshake {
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
        startup_events: Vec::new(),
        frame_snapshot: FrameSnapshot::with_audit(
            std::env::var_os("RUSTTERM_RDP_AUDIT_DAMAGE").is_some_and(|v| v == "1"),
        )
        .with_separate_pointer(separate_pointer),
        completed_frame: None,
    };
    tokio::time::timeout_at(deadline, handshake.activate(config))
        .await
        .map_err(|_| {
            RdpError::network(ConnectionStage::SessionSetup, ConnectionFailure::TimedOut)
        })?
}

async fn authenticate(
    framed: &mut Stream,
    negotiation: NegotiationResponse,
    config: &RdpConfig,
    password: Option<&Secret>,
    handoff: Option<&crate::rdp::handoff::Handoff>,
    public_key: Vec<u8>,
) -> Result<()> {
    if let Some(handoff) = handoff {
        framed.read_rdstls_capabilities().await?;
        framed.write(&handoff.authentication).await?;
        framed.read_rdstls_result().await?;
    } else {
        nla(
            framed,
            negotiation.protocol,
            config,
            password.ok_or(RdpError::Authentication)?,
            public_key,
        )
        .await?;
    }
    Ok(())
}
impl Handshake<'_> {
    async fn activate(mut self, config: RdpConfig) -> Result<Started> {
        self.framed.write(&self.connector.start()?).await?;
        loop {
            let output = match self.next().await? {
                Advance::Pending => continue,
                Advance::Redirect(handoff) => return Ok(Started::Redirect(handoff)),
                Advance::Output(output) => output,
            };
            self.framed.write_packets(output.packets).await?;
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
                    config,
                    session,
                    framed: self.framed,
                    sidebands: self.sidebands,
                    startup_tunnels: self.startup_tunnels,
                    last_rejection: self.last_rejection,
                    startup_audio: self.startup_audio,
                    startup_events: self.startup_events,
                    frame_snapshot: self.frame_snapshot,
                    completed_frame: self.completed_frame,
                })));
            }
        }
    }
    async fn next(&mut self) -> Result<Advance> {
        let output = tokio::select! {
            packet = self.framed.read_pdu() => {
                let packet = packet?;
                if let Some(payload) = self.connector.server_redirection(&packet)? {
                    return Ok(Advance::Redirect(crate::rdp::handoff::Handoff::parse(payload)?));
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
            Event::KeyboardIndicators(_) => {
                self.startup_events
                    .retain(|event| !matches!(event, Event::KeyboardIndicators(_)));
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
            event @ (Event::Capture(_) | Event::DriveRequest(_)) => {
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
                .send(protocol, payloads, None)
                .await
                .map_err(|error| error.at_stage(ConnectionStage::Multitransport))?,
            Event::MultitransportSynchronized { packets } => {
                self.framed.write_packets(packets).await?;
            }
            Event::Deactivated => {
                self.startup_events
                    .retain(|event| !matches!(event, Event::KeyboardIndicators(_)));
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
            client_config(&settings, false, Some(&layout), RdpLocalDevices::default()).unwrap();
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
        assert!(!client.dynamic_resolution);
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
                false,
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
                true,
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
                false,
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
    fn display_control_capability_remains_available_when_initial_resolution_is_fixed() {
        let mut config = RdpConfig {
            dynamic_resolution: false,
            ..Default::default()
        };
        let initial = (config.width, config.height);
        let negotiated = client_config(
            &config,
            false,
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
            !client_config(
                &config,
                false,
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
