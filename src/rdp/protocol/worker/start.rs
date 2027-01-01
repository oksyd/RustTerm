use super::*;

impl<'a, S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static>
    Worker<'a, tokio::io::ReadHalf<S>>
{
    pub(in crate::rdp::protocol) async fn start(
        ready: startup::Ready<S>,
        commands: &mut commands::Receiver,
        frontend: Frontend<'a>,
    ) -> Result<Self> {
        let Frontend {
            events,
            frames,
            presented,
            frame_sequence,
            redirection,
        } = frontend;
        let RedirectionState {
            display_updates,
            pointer,
            directories,
            presentation,
            audio_muted,
            microphone_enabled,
            locked,
            capture_transmission,
            ..
        } = redirection;
        let startup::Ready {
            config,
            broker,
            gateway_idle,
            mut session,
            bitmap_cache,
            mut framed,
            sidebands,
            startup_tunnels,
            mut last_rejection,
            startup_audio,
            peripherals,
            startup_events,
            frame_snapshot,
            completed_frame,
        } = ready;
        let duration = Duration::from_secs(config.timeout_secs);
        let frame_interval = config.frame_interval(display_updates.borrow().interval);
        let clipboard_revision = 0;
        if frame_snapshot.separate_pointer() {
            pointer.send_replace(Some(session.graphics().pointer()));
        }
        framed.set_stage(ConnectionStage::Session);
        let (framed, outgoing) = framed.split();
        let writer = Writer::new(outgoing, duration);
        let frame_clock = FrameClock::new(frame_interval, Instant::now());
        let mut performance = RdpPerformance {
            network_rtt: session.network_rtt(),
            ..Default::default()
        };
        let performance_started = Instant::now();
        let performance_deadline = if performance.network_rtt.is_some() {
            performance_started
        } else {
            performance_started + Duration::from_secs(5)
        };
        let activation_deadline = None;
        let desktop_activity =
            crate::rdp::keepalive::DesktopActivity::new(config.prevent_idle, Instant::now())
                .with_gateway_timeout(gateway_idle, Instant::now());
        let clipboard_request: Option<ClipboardRequest> = None;
        let queued_paste: Option<CancellationToken> = None;
        let files = Transfers::new();
        let downloads = Downloads::new(directories.cache);
        let download_deadline = None;
        let progress = BTreeMap::new();
        let progress_deadline = None;
        let capture: Option<audio::Capture> = None;
        let drives = if config.shared_folders.is_empty() {
            None
        } else {
            let folders = config.shared_folders.clone();
            let share_lock = locked.clone();
            Some(
                timeout(
                    duration,
                    tokio::task::spawn_blocking(move || {
                        crate::rdp::shared_drives::SharedDrives::new(&folders, share_lock)
                    }),
                )
                .await
                .map_err(|_| RdpError::Timeout)?
                .map_err(|_| RdpError::Runtime)??,
            )
        };
        let mut playback = if config.audio_output.local() {
            audio::Playback::new(audio_muted).ok()
        } else {
            None
        };
        let mut initial_outputs = std::collections::VecDeque::new();
        #[cfg(feature = "rdp-enterprise")]
        let sharing = if config.session.multiparty {
            if !session.static_channel_open(rustrdp::StaticChannelName::MULTIPARTY) {
                return Err(RdpError::Protocol("multiparty channel unavailable"));
            }
            initial_outputs.extend(session.set_view_only(true)?);
            Some(Box::default())
        } else {
            None
        };
        session.resume_input();
        crate::connection_progress::Progress::ready();
        events
            .send(RdpEvent::Connected)
            .await
            .map_err(|_| RdpError::Disconnected)?;
        let refresh_ready = session.info().refresh_rect_supported();
        if refresh_ready {
            events
                .send(RdpEvent::RefreshReady(true))
                .await
                .map_err(|_| RdpError::Disconnected)?;
        }
        let relative_mouse_ready = session.info().relative_mouse();
        if relative_mouse_ready {
            events
                .send(RdpEvent::RelativeMouseReady(true))
                .await
                .map_err(|_| RdpError::Disconnected)?;
        }
        let display_control_ready = session.display_control_ready();
        if display_control_ready {
            events
                .send(RdpEvent::DisplayControlReady(true))
                .await
                .map_err(|_| RdpError::Disconnected)?;
        }
        let acknowledgements = session.acknowledge_all_graphics_output()?;
        performance.acknowledged_frames += session.take_acknowledged_frame_count();
        initial_outputs.extend(acknowledgements);
        if session.touch_ready() {
            initial_outputs.push_back(Event::TouchReady(true));
        }
        initial_outputs.extend(startup_events);
        for event in startup_audio {
            initial_outputs.extend(handle_audio(event, &mut playback, &mut session)?);
        }
        for &device in &peripherals.unavailable {
            notify_rejection(
                RdpError::DeviceUnavailable(device),
                None,
                events,
                &mut last_rejection,
            )
            .await?;
        }
        if config.audio_output.local() && playback.is_none() {
            notify_rejection(
                RdpError::AudioUnavailable,
                None,
                events,
                &mut last_rejection,
            )
            .await?;
        }
        let input_worker = crate::rdp::input_worker::InputWorker::start(
            commands,
            session.input_controller(),
            writer.sender(),
            events.clone(),
        );
        let input_order = input_worker.order.clone();
        let worker = Worker {
            config,
            broker,
            events,
            presented,
            session: bitmap_cache::CachedSession::new(session, bitmap_cache),
            framed,
            writer,
            sidebands,
            duration,
            input_worker,
            deliveries: Deliveries::new(),
            viewport: None,
            viewport_revision: 0,
            input_order,
            last_rejection,
            touch_channel: None,
            display_control_ready,
            relative_mouse_ready,
            refresh_ready,
            #[cfg(feature = "rdp-enterprise")]
            sharing,
            desktop_activity,
            activation_deadline,
            performance,
            performance_started,
            performance_deadline,
            startup_tunnels,
            initial_outputs,
            graphics: Graphics {
                display_updates,
                clock: frame_clock,
                snapshot: frame_snapshot,
                acknowledgement: completed_frame
                    .as_ref()
                    .and_then(|frame| frame.acknowledgement.clone()),
                completed: completed_frame,
                sequence: frame_sequence,
                frames,
                pointer,
                presentation,
            },
            clipboard: Clipboard {
                revision: clipboard_revision,
                request: clipboard_request,
                queued_paste,
                files,
                downloads,
                remote_files: None,
                pending_sizes: None,
                download_deadline,
                progress,
                progress_deadline,
            },
            media: Media {
                capture,
                peripherals,
                drives,
                pending_shares: tokio::task::JoinSet::new(),
                playback,
                microphone_enabled,
                locked,
                capture_transmission,
            },
        };
        Ok(worker)
    }
}
