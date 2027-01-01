//! Connection-owned runtime. The outer loop only orders input barriers,
//! protocol effects and activation; handlers own each domain's state changes.
use super::*;

mod clipboard;
mod graphics;
mod input;
mod media;
mod output;
mod start;
#[cfg(test)]
mod tests;

pub(super) struct Frontend<'a> {
    pub events: &'a mpsc::Sender<RdpEvent>,
    pub frames: watch::Sender<Option<Arc<RdpFrame>>>,
    pub presented: &'a mut watch::Receiver<Option<rustrdp::FrameToken>>,
    pub frame_sequence: &'a mut u64,
    pub redirection: RedirectionState,
}

enum Incoming {
    Pdu {
        packet: tokio_util::bytes::Bytes,
        tunnel: Option<rustrdp::multitransport::TransportProtocol>,
    },
    TunnelConnected(u32, Result<()>),
    TunnelClosed(rustrdp::multitransport::TransportProtocol),
    Command(QueuedCommand),
    Publish,
    Performance,
    DesktopActivity,
    Presented(Option<rustrdp::FrameToken>),
    InputActivity,
    DisplayChanged,
    Progress,
    Download(Option<DownloadCompleted>),
    ReadRemoteFile(RemoteFileRead),
    DownloadTimedOut,
    ClipboardTimedOut,
    Outputs(Vec<rustrdp::Event>),
    File(Option<std::result::Result<FileCompleted, tokio::task::JoinError>>),
    Audio(Option<audio::Completion>),
    Capture(Option<audio::Captured>),
    Device(Option<peripherals::Reply>),
    Drive(Option<rustrdp::DriveCompletion>),
    Share(Result<crate::rdp::shared_drives::Root>),
    Delivered(Option<std::result::Result<(Delivery, Result<()>), tokio::task::JoinError>>),
}

enum Step {
    Skip,
    Outputs(Vec<Event>),
    Capture(Vec<Event>, CancellationToken),
    Redirect(crate::rdp::handoff::Handoff),
}

pub(super) struct Worker<'a, R> {
    config: RdpConfig,
    broker: handoff::BrokerSession,
    events: &'a mpsc::Sender<RdpEvent>,
    presented: &'a mut watch::Receiver<Option<rustrdp::FrameToken>>,
    session: bitmap_cache::CachedSession,
    framed: Framed<R>,
    writer: Writer,
    deliveries: Deliveries,
    viewport: Option<RdpDesktopLayout>,
    viewport_revision: u64,
    sidebands: Sidebands,
    duration: Duration,
    input_worker: crate::rdp::input_worker::InputWorker,
    input_order: Arc<tokio::sync::Mutex<()>>,
    last_rejection: Option<(Option<u64>, RdpError)>,
    touch_channel: Option<tokio_util::sync::DropGuard>,
    display_control_ready: bool,
    relative_mouse_ready: bool,
    refresh_ready: bool,
    #[cfg(feature = "rdp-enterprise")]
    sharing: Option<Box<rustrdp::multiparty::Sharing>>,
    desktop_activity: crate::rdp::keepalive::DesktopActivity,
    activation_deadline: Option<Instant>,
    performance: RdpPerformance,
    performance_started: Instant,
    performance_deadline: Instant,
    startup_tunnels: std::collections::VecDeque<(
        rustrdp::multitransport::TransportProtocol,
        tokio_util::bytes::Bytes,
    )>,
    initial_outputs: std::collections::VecDeque<Event>,
    graphics: Graphics<'a>,
    clipboard: Clipboard,
    media: Media,
}
pub(super) struct Graphics<'a> {
    display_updates: watch::Receiver<DisplayUpdates>,
    clock: FrameClock,
    snapshot: FrameSnapshot,
    completed: Option<CompletedFrame>,
    acknowledgement: Option<rustrdp::FrameToken>,
    sequence: &'a mut u64,
    frames: watch::Sender<Option<Arc<RdpFrame>>>,
    pointer: watch::Sender<Option<rustrdp::graphics::PointerState>>,
    presentation: Arc<Mutex<Presentation>>,
}
pub(super) struct Clipboard {
    revision: u64,
    request: Option<ClipboardRequest>,
    queued_paste: Option<CancellationToken>,
    files: Transfers,
    downloads: Downloads,
    remote_files: Option<RemoteOffer>,
    pending_sizes: Option<(u64, usize)>,
    download_deadline: Option<Instant>,
    progress: BTreeMap<(bool, u64), RdpEvent>,
    progress_deadline: Option<Instant>,
}
struct RemoteOffer {
    id: u64,
    files: Arc<[rustrdp::ClipboardFile]>,
    requests: mpsc::Receiver<RemoteFileRead>,
    read: Option<RemoteFileRead>,
    ahead: Option<clipboard::ReadAhead>,
}
pub(super) struct Media {
    capture: Option<audio::Capture>,
    peripherals: peripherals::Host,
    drives: Option<crate::rdp::shared_drives::SharedDrives>,
    pending_shares: tokio::task::JoinSet<Result<crate::rdp::shared_drives::Root>>,
    playback: Option<audio::Playback>,
    microphone_enabled: Arc<AtomicBool>,
    locked: Arc<AtomicBool>,
    capture_transmission: Arc<Mutex<CancellationToken>>,
}
impl<R: tokio::io::AsyncRead + Unpin> Worker<'_, R> {
    pub(super) async fn run_until_stopped(
        mut self,
        stop: &CancellationToken,
        commands: &mut commands::Receiver,
    ) -> Result<Option<crate::rdp::handoff::Handoff>> {
        let result = tokio::select! {
            biased;
            _ = stop.cancelled() => {
                drop(self.input_worker);
                self.writer.disconnect(self.framed).await;
                return Ok(None);
            }
            result = self.run() => result,
        };
        while_open(stop, self.input_worker.finish(commands)).await?;
        result
    }

    async fn run(&mut self) -> Result<Option<crate::rdp::handoff::Handoff>> {
        let mut yield_deadline = Instant::now() + Duration::from_millis(2);
        let mut interaction_budget = InteractionBudget::new();
        loop {
            if Instant::now() >= yield_deadline {
                tokio::task::yield_now().await;
                yield_deadline = Instant::now() + Duration::from_millis(2);
            }
            let Some(mut incoming) = self.next(&mut interaction_budget).await? else {
                return Ok(None);
            };
            // Keep input ordering through every effect, early return and error.
            let _completion = match &mut incoming {
                Incoming::Command(command) => command.completion.take(),
                _ => None,
            };
            let revision = match &incoming {
                Incoming::Command(QueuedCommand {
                    command: RdpCommand::Clipboard { revision, .. },
                    ..
                }) => Some(*revision),
                _ => None,
            };
            let server_update = matches!(incoming, Incoming::Pdu { .. });
            let order = self.input_order.clone();
            let _activity_order = if matches!(incoming, Incoming::DesktopActivity) {
                Some(order.lock().await)
            } else {
                None
            };
            let (outputs, capture_packet) = match self.dispatch(incoming, revision).await? {
                Step::Skip => continue,
                Step::Redirect(handoff) => return Ok(Some(handoff)),
                Step::Outputs(outputs) => (outputs, None),
                Step::Capture(outputs, cancel) => (outputs, Some(cancel)),
            };
            if !self
                .output(outputs, capture_packet, revision, server_update)
                .await?
            {
                return Ok(None);
            }
            self.activation().await?;
        }
    }
    async fn next(
        &mut self,
        interaction_budget: &mut InteractionBudget,
    ) -> Result<Option<Incoming>> {
        let display = *self.graphics.display_updates.borrow_and_update();
        self.graphics
            .clock
            .set_interval(self.config.frame_interval(display.interval));
        // Each iteration adds at most one receipt. Reap completions first and
        // apply backpressure before accepting work when all slots are occupied.
        let incoming = if let Some(delivered) = self.deliveries.try_join_next() {
            Incoming::Delivered(Some(delivered))
        } else if self.deliveries.len() >= MAX_DELIVERIES {
            Incoming::Delivered(self.deliveries.join_next().await)
        } else if let Some(completed) = self
            .media
            .playback
            .as_mut()
            .and_then(|device| device.completions.try_recv().ok())
        {
            // Acknowledge consumed/dropped sound before accepting another block.
            Incoming::Audio(Some(completed))
        } else if let Some(completed) = self
            .media
            .drives
            .as_mut()
            .and_then(|device| device.completions.try_recv().ok())
        {
            Incoming::Drive(Some(completed))
        } else if !self.initial_outputs.is_empty() {
            // Queue ACKs for frames copied during activation before a buffered
            // tunnel frame can generate a newer ACK on the same graphics channel.
            Incoming::Outputs(self.initial_outputs.drain(..).collect())
        } else if let Some((protocol, packet)) = self.startup_tunnels.pop_front() {
            Incoming::Pdu {
                packet,
                tunnel: Some(protocol),
            }
        } else if self.config.remote_app.is_none()
            && let Some(packet) = self.session.set_display_updates(display.allowed)?
        {
            Incoming::Outputs(vec![Event::Send(packet)])
        } else if self
            .clipboard
            .request
            .as_ref()
            .is_some_and(ClipboardRequest::paste_cancelled)
        {
            // Drain to the already accepted cancellation. A replacement paste
            // owns its feedback; the old ACK or timeout must not overwrite it.
            match self.input_worker.commands.recv().await {
                Some(command) => Incoming::Command(command),
                None => return self.input_worker.failures.try_recv().map_or(Ok(None), Err),
            }
        } else if let Some(interaction) =
            interaction_budget.next(&mut self.input_worker.commands, self.presented)
        {
            match interaction {
                Interaction::Command(command) => Incoming::Command(command),
                Interaction::Presented(token) => Incoming::Presented(token),
            }
        } else if !interaction_budget.is_exhausted() && self.graphics.clock.is_due(Instant::now()) {
            Incoming::Publish
        } else {
            // After a full interaction burst, poll every source fairly, including
            // a due publication. Publishing alone must not replenish the budget.
            interaction_budget.reset();
            tokio::select! {
                error = self.input_worker.failures.recv() => return error.map_or(Ok(None), Err),
                changed = self.input_worker.activity.changed(), if !self.graphics.snapshot.separate_pointer() => {
                    if changed.is_err() { return self.input_worker.failures.try_recv().map_or(Ok(None), Err); }
                    Incoming::InputActivity
                },
                Ok(()) = self.graphics.display_updates.changed(), if self.config.remote_app.is_none() => Incoming::DisplayChanged,
                result = self.framed.read_pdu() => Incoming::Pdu { packet: result?, tunnel: None },
                Some(update) = self.sidebands.next() => match update {
                    sidebands::Update::Connected { request_id, result } => Incoming::TunnelConnected(request_id, result),
                    sidebands::Update::Data { protocol, packet } => Incoming::Pdu { packet, tunnel: Some(protocol) },
                    sidebands::Update::Closed { protocol } => Incoming::TunnelClosed(protocol),
                },
                command = self.input_worker.commands.recv() => match command { Some(command) => Incoming::Command(command), None => return self.input_worker.failures.try_recv().map_or(Ok(None), Err) },
                changed = self.presented.changed() => {
                    if changed.is_err() { return Ok(None); }
                    Incoming::Presented(self.presented.borrow_and_update().clone())
                },
                _ = sleep_until(self.graphics.clock.deadline().unwrap_or_else(Instant::now)), if self.graphics.clock.deadline().is_some() => Incoming::Publish,
                _ = sleep_until(self.performance_deadline) => Incoming::Performance,
                _ = sleep_until(self.desktop_activity.deadline().unwrap_or_else(Instant::now)), if self.desktop_activity.deadline().is_some() => Incoming::DesktopActivity,
                _ = sleep_until(self.clipboard.progress_deadline.unwrap_or_else(Instant::now)), if self.clipboard.progress_deadline.is_some() => Incoming::Progress,
                _ = sleep_until(self.clipboard.download_deadline.unwrap_or_else(Instant::now)), if self.clipboard.download_deadline.is_some() => Incoming::DownloadTimedOut,
                _ = sleep_until(self.activation_deadline.unwrap_or_else(Instant::now)), if self.activation_deadline.is_some() => return Err(RdpError::Timeout),
                _ = sleep_until(self.clipboard.request.as_ref().map_or_else(Instant::now, |request| request.deadline)), if self.clipboard.request.is_some() => Incoming::ClipboardTimedOut,
                file = self.clipboard.files.next(), if self.clipboard.files.is_busy() => Incoming::File(file),
                completed = self.clipboard.downloads.next(), if self.clipboard.downloads.is_busy() => Incoming::Download(completed),
                Some(read) = async { match &mut self.clipboard.remote_files {
                    Some(offer) => offer.requests.recv().await,
                    None => std::future::pending().await,
                } }, if self.clipboard.download_deadline.is_none() => Incoming::ReadRemoteFile(read),
                delivered = self.deliveries.join_next(), if !self.deliveries.is_empty() => Incoming::Delivered(delivered),
                error = self.writer.errors.recv() => return Err(error.unwrap_or(RdpError::Disconnected)),
                captured = async { match &mut self.media.capture { Some(device) => device.events.recv().await, None => std::future::pending().await } } => Incoming::Capture(captured),
                Some(result) = self.media.pending_shares.join_next(), if !self.media.pending_shares.is_empty() => {
                    Incoming::Share(result.unwrap_or(Err(RdpError::FileUnavailable)))
                }
                reply = self.media.peripherals.receive() => Incoming::Device(reply),
                completion = async { match &mut self.media.drives { Some(device) => device.completions.recv().await, None => std::future::pending().await } } => Incoming::Drive(completion),
                completed = async {
                    match &mut self.media.playback {
                        Some(device) => device.completions.recv().await,
                        None => std::future::pending().await,
                    }
                } => Incoming::Audio(completed),
            }
        };
        Ok(Some(incoming))
    }
    async fn dispatch(
        &mut self,
        incoming: Incoming,
        command_revision: Option<u64>,
    ) -> Result<Step> {
        // The desktop frontend already moved its cursor. Consume pending motion
        // before a server update can reposition it, or idle prevention needs it.
        if self.graphics.snapshot.separate_pointer()
            && matches!(incoming, Incoming::Pdu { .. } | Incoming::DesktopActivity)
            && self.input_worker.activity.has_changed().unwrap_or(false)
        {
            self.input_worker.activity.mark_unchanged();
            self.session.sync_input_pointer()?;
        }
        let outputs = match incoming {
            Incoming::DisplayChanged => return Ok(Step::Skip),
            Incoming::InputActivity => {
                if let Some(at) = *self.input_worker.activity.borrow_and_update() {
                    self.desktop_activity.input_at(at);
                }
                self.session.sync_input_pointer()?
            }
            Incoming::DesktopActivity => {
                if let Some(at) = *self.input_worker.activity.borrow() {
                    self.desktop_activity.input_at(at);
                }
                if self.desktop_activity.gateway_expired(Instant::now()) {
                    return Err(RdpError::Timeout);
                }
                if !self.desktop_activity.poll(
                    Instant::now(),
                    self.session.is_active(),
                    self.media.locked.load(Ordering::Acquire),
                ) {
                    return Ok(Step::Skip);
                }
                self.session.keep_awake()?
            }
            Incoming::Outputs(outputs) => outputs,
            Incoming::TunnelConnected(id, result) => self
                .session
                .complete_multitransport(id, if result.is_ok() { 0 } else { 0x8000_4004 })?,
            Incoming::TunnelClosed(protocol) => {
                self.session.close_multitransport(protocol).map_err(|_| {
                    RdpError::network(ConnectionStage::Multitransport, ConnectionFailure::Closed)
                })?
            }
            Incoming::Presented(Some(token)) => {
                let outputs = self.session.acknowledge_frame(&token)?;
                self.performance.acknowledged_frames +=
                    self.session.take_acknowledged_frame_count();
                outputs
            }
            Incoming::Presented(None) => return Ok(Step::Skip),
            Incoming::Delivered(value) => return self.delivered(value).await,
            Incoming::Capture(value) => return self.captured(value).await,
            #[cfg(feature = "rdp-enterprise")]
            Incoming::Device(Some(peripherals::Reply::UserEvent(id, epoch, event))) => {
                if !self.media.locked.load(Ordering::Acquire)
                    && self.media.peripherals.current(id, epoch)
                {
                    self.events
                        .send(*event)
                        .await
                        .map_err(|_| RdpError::Disconnected)?;
                }
                return Ok(Step::Skip);
            }
            Incoming::Device(reply) => {
                let reply = if self.media.locked.load(Ordering::Acquire) {
                    None
                } else {
                    reply
                };
                self.media.peripherals.apply(reply, &mut self.session)?
            }
            Incoming::Drive(value) => return self.drive(value).await,
            Incoming::Share(root) => return self.share_folder(root).await,
            Incoming::Audio(value) => return self.audio_completed(value).await,
            Incoming::File(value) => return self.file_completed(value).await,
            Incoming::Download(value) => return self.download_completed(value).await,
            Incoming::ReadRemoteFile(read) => return Ok(self.read_remote_file(read)),
            Incoming::DownloadTimedOut => {
                if let Some((id, _)) = self.clipboard.pending_sizes {
                    let mut outputs = self.session.cancel_remote_files(id)?;
                    outputs.extend(self.session.request_clipboard()?);
                    return Ok(Step::Outputs(outputs));
                }
                let error = self
                    .clipboard
                    .remote_files
                    .as_ref()
                    .and_then(|offer| offer.read.as_ref())
                    .map_or(RdpError::Timeout, |read| RdpError::FileRangeTimeout {
                        offset: read.offset,
                    });
                self.fail_remote_files(error).await?
            }
            Incoming::Progress => return self.publish_progress().await,
            Incoming::Publish => return self.publish_frame().await,
            Incoming::Performance => return self.report_performance().await,
            Incoming::Pdu { packet, tunnel } => return self.process_packet(packet, tunnel).await,
            Incoming::ClipboardTimedOut => return self.clipboard_timeout().await,
            Incoming::Command(queued) => return self.command(queued, command_revision).await,
        };
        Ok(Step::Outputs(outputs))
    }
}
