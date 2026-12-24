use super::*;

impl<R: tokio::io::AsyncRead + Unpin> Worker<'_, R> {
    fn digitizer(
        &mut self,
        channel: &CancellationToken,
        encode: impl FnOnce(&mut rustrdp::Session) -> rustrdp::Result<Vec<Event>>,
    ) -> rustrdp::Result<Vec<Event>> {
        if channel.is_cancelled() || self.media.locked.load(Ordering::Acquire) {
            return Ok(Vec::new());
        }
        match encode(&mut self.session) {
            // Native input can outlive a release barrier. End the gesture
            // locally without treating it as a malformed server message.
            Err(rustrdp::Error::Invalid(_) | rustrdp::Error::Limit("touch contact count")) => {
                self.session.cancel_digitizers()
            }
            result => result,
        }
    }
    pub(super) async fn command(
        &mut self,
        queued: QueuedCommand,
        command_revision: Option<u64>,
    ) -> Result<Step> {
        let QueuedCommand {
            command,
            paste,
            queued_at,
            ..
        } = queued;
        self.performance.command_latency.record(queued_at.elapsed());
        self.desktop_activity.observe(&command, Instant::now());
        if matches!(command, RdpCommand::Clipboard { .. }) {
            self.clipboard.files.cancel_preparation();
        }
        if let Some(revision) = prepare_command(
            &command,
            &mut self.clipboard.revision,
            &mut self.clipboard.request,
            &mut self.last_rejection,
        ) {
            self.events
                .send(RdpEvent::Clipboard {
                    revision,
                    event: RdpClipboardEvent::PasteCancelled,
                })
                .await
                .map_err(|_| RdpError::Disconnected)?;
        }
        let paste = command
            .paste_shortcut()
            .zip(paste)
            .map(|(shortcut, cancel)| PendingPaste { shortcut, cancel });
        let result = match command {
            RdpCommand::Pen { frame, channel } => self.digitizer(&channel, |s| s.pen_frame(&frame)),
            RdpCommand::Touch { frame, channel } => {
                self.digitizer(&channel, |s| s.touch_frame(&frame))
            }
            RdpCommand::ReleaseAll => {
                let mut events = self.session.cancel_digitizers()?;
                events.extend(self.session.input(Input::ReleaseAll)?);
                Ok(events)
            }
            RdpCommand::ReceiveFiles { offer_id } => {
                let Some(offer) = &self.clipboard.remote_files else {
                    return Ok(Step::Skip);
                };
                if offer.id != offer_id || self.clipboard.download_deadline.is_some() {
                    return Ok(Step::Skip);
                }
                match self
                    .clipboard
                    .downloads
                    .begin(offer_id, offer.files.to_vec())
                {
                    Ok(()) => {
                        self.clipboard.download_deadline = Some(Instant::now() + self.duration);
                        return Ok(Step::Skip);
                    }
                    Err(error) => {
                        self.clipboard.remote_files = None;
                        self.events
                            .send(RdpEvent::RemoteFilesFailed { offer_id, error })
                            .await
                            .map_err(|_| RdpError::Disconnected)?;
                        self.session.cancel_remote_files(offer_id)
                    }
                }
            }
            RdpCommand::CancelReceiveFiles { offer_id } => {
                if self
                    .clipboard
                    .remote_files
                    .as_ref()
                    .is_some_and(|offer| offer.id == offer_id)
                {
                    self.clipboard.downloads.cancel();
                    self.clipboard.download_deadline = None;
                    self.clipboard.progress.remove(&(true, offer_id));
                }
                self.session.cancel_remote_files(offer_id)
            }
            RdpCommand::PasteRemote(_) => {
                let paste = paste.ok_or(RdpError::Protocol(
                    "missing remote paste cancellation token",
                ))?;
                // A preceding publication required protocol cleanup. Resume the
                // same ordered input path used by direct pastes on the input worker.
                let _order = self.input_order.lock().await;
                if let Some(batch) = self
                    .session
                    .input_controller()
                    .encode(paste.shortcut.input())?
                {
                    self.writer
                        .sender()
                        .enqueue_input(batch, false, Some(paste.cancel))
                        .await?;
                }
                return Ok(Step::Skip);
            }
            RdpCommand::ShareFolder(path) => {
                if self.media.locked.load(Ordering::Acquire) {
                    return Ok(Step::Skip);
                }
                if self.media.pending_shares.len() >= rustrdp::MAX_DRIVES {
                    Err(rustrdp::Error::Limit("pending shared folders"))
                } else {
                    // A network mount can take seconds to open. Keep servicing RDP
                    // and never publish the path until its root handle is pinned.
                    let duration = self.duration;
                    self.media.pending_shares.spawn(async move {
                        let open = tokio::task::spawn_blocking(move || {
                            crate::rdp::shared_drives::Root::open(path)
                        });
                        timeout(duration, open)
                            .await
                            .map_err(|_| RdpError::Timeout)?
                            .map_err(|_| RdpError::FileUnavailable)?
                    });
                    return Ok(Step::Skip);
                }
            }
            RdpCommand::UnshareFolder(id) => self.session.detach_drive(id),
            RdpCommand::RemoteApp(command) => self.session.remote_app(command),
            RdpCommand::SetMicrophoneEnabled(_) | RdpCommand::SetLocked(_) => {
                if let Some(device) = &self.media.capture {
                    device.refresh();
                }
                if matches!(command, RdpCommand::SetLocked(true)) {
                    self.media.pending_shares = tokio::task::JoinSet::new();
                    let mut events = self.media.peripherals.cancel(&mut self.session)?;
                    events.extend(self.session.cancel_digitizers()?);
                    Ok(events)
                } else {
                    return Ok(Step::Skip);
                }
            }
            RdpCommand::SetAudioMuted(_) => {
                if let Some(device) = &self.media.playback {
                    device.refresh_mute();
                }
                return Ok(Step::Skip);
            }
            #[cfg(feature = "rdp-enterprise")]
            RdpCommand::RequestInteraction(enable) => {
                let Some(sharing) = &self.sharing else {
                    return Ok(Step::Skip);
                };
                if !sharing.status().joined || self.media.locked.load(Ordering::Acquire) {
                    return Ok(Step::Skip);
                }
                self.session.send_static_channel(
                    rustrdp::StaticChannelName::MULTIPARTY,
                    sharing.request_control(enable)?,
                )
            }
            RdpCommand::RefreshDesktop => {
                let desktop = self.session.graphics();
                let area = rustrdp::graphics::Damage {
                    x: 0,
                    y: 0,
                    width: desktop.width(),
                    height: desktop.height(),
                };
                self.session
                    .refresh_rect(&[area])
                    .map(|packet| packet.into_iter().map(Event::Send).collect())
            }
            RdpCommand::Resize { width, height } => self.session.resize(width & !1, height),
            RdpCommand::SetMonitorLayout(monitors) => {
                // A closed DVC must not retain a stale topology for a later channel.
                let result = if self.session.display_control_ready() {
                    self.session.monitor_layout(monitors)
                } else {
                    Err(rustrdp::Error::Unsupported("display control"))
                };
                let (event, step) = match result {
                    Ok(packets) => {
                        self.viewport = None;
                        (RdpEvent::MonitorLayoutSubmitted, Step::Outputs(packets))
                    }
                    Err(rustrdp::Error::Unsupported(_) | rustrdp::Error::Limit(_)) => {
                        (RdpEvent::MonitorLayoutRejected, Step::Skip)
                    }
                    Err(error) => return Err(error.into()),
                };
                self.events
                    .send(event)
                    .await
                    .map_err(|_| RdpError::Disconnected)?;
                return Ok(step);
            }
            RdpCommand::SetDesktopLayout(layout) => {
                let (width, height) = layout.size;
                // Fit → Dynamic can queue the very same layout again before
                // the cancelled request's transport receipt comes back.
                self.viewport_revision = self.viewport_revision.wrapping_add(1);
                self.viewport = Some(layout);
                match self
                    .session
                    .set_viewport(width, height, layout.desktop_scale)
                {
                    Err(rustrdp::Error::Unsupported(_))
                        if !self.session.display_control_ready() =>
                    {
                        self.viewport = None;
                        return Ok(Step::Skip);
                    }
                    result => result,
                }
            }
            RdpCommand::CancelDesktopLayout => {
                self.viewport = None;
                self.session.cancel_viewport();
                return Ok(Step::Skip);
            }
            RdpCommand::Clipboard { revision, action } => {
                return self.clipboard_command(revision, action, paste).await;
            }
            command => encode_input(command, |input| self.session.input(input)),
        };
        self.command_result(result, command_revision).await
    }
    pub(super) async fn send_paste(&mut self, paste: PendingPaste, revision: u64) -> Result<()> {
        let _order = self.input_order.lock().await;
        // One ordered packet lets cancellation drop the whole shortcut.
        let mut events = self.session.input(paste.shortcut.input())?;
        let [Event::Send(packet)] = events.as_mut_slice() else {
            return Err(RdpError::Protocol("paste input packet count"));
        };
        self.clipboard.queued_paste = Some(paste.cancel.clone());
        send_with_receipt(
            &self.writer,
            &mut self.deliveries,
            std::mem::take(packet),
            Some(paste.cancel),
            Delivery::Paste { revision },
        )
        .await
    }
    pub(super) async fn command_result(
        &mut self,
        result: rustrdp::Result<Vec<Event>>,
        revision: Option<u64>,
    ) -> Result<Step> {
        match result {
            Ok(outputs) => Ok(Step::Outputs(outputs)),
            Err(error @ (rustrdp::Error::Unsupported(_) | rustrdp::Error::Limit(_))) => {
                self.request_rejected(error, revision).await?;
                Ok(Step::Skip)
            }
            Err(error) => Err(error.into()),
        }
    }
    async fn clipboard_command(
        &mut self,
        revision: u64,
        action: RdpClipboardAction,
        paste: Option<PendingPaste>,
    ) -> Result<Step> {
        let result = match action {
            action @ (RdpClipboardAction::SendText(_)
            | RdpClipboardAction::PasteText(..)
            | RdpClipboardAction::SendContent(_)
            | RdpClipboardAction::PasteContent(..)) => {
                if !self.begin_publication(revision, &paste).await? {
                    return Ok(Step::Skip);
                }
                let result = match action {
                    RdpClipboardAction::SendText(text) | RdpClipboardAction::PasteText(text, _) => {
                        self.session.set_clipboard(text)
                    }
                    RdpClipboardAction::SendContent(content)
                    | RdpClipboardAction::PasteContent(content, _) => {
                        self.session.set_clipboard_content(content)
                    }
                    _ => Err(rustrdp::Error::Invalid("clipboard publication action")),
                };
                if result.is_ok() {
                    self.pending_publication(revision, paste);
                }
                result
            }
            RdpClipboardAction::SendFiles(paths) | RdpClipboardAction::PasteFiles(paths, _) => {
                if !self.config.clipboard || !self.config.clipboard_files {
                    notify_rejection(
                        RdpError::ClipboardUnavailable,
                        Some(revision),
                        self.events,
                        &mut self.last_rejection,
                    )
                    .await?;
                    return Ok(Step::Skip);
                }
                if !self.begin_publication(revision, &paste).await? {
                    return Ok(Step::Skip);
                }
                match self.clipboard.files.prepare(revision, paths) {
                    Ok(()) => self.pending_publication(revision, paste),
                    Err(error) => {
                        notify_rejection(
                            error,
                            Some(revision),
                            self.events,
                            &mut self.last_rejection,
                        )
                        .await?
                    }
                }
                return Ok(Step::Skip);
            }
            RdpClipboardAction::CancelFiles => {
                self.clipboard.files.cancel();
                self.session.cancel_clipboard_files()
            }
            RdpClipboardAction::RequestText => self.session.request_clipboard(),
            RdpClipboardAction::Cancel => Ok(Vec::new()),
        };
        self.command_result(result, Some(revision)).await
    }
    fn pending_publication(&mut self, revision: u64, paste: Option<PendingPaste>) {
        self.clipboard.request = Some(ClipboardRequest {
            revision,
            deadline: Instant::now() + self.duration,
            paste,
        });
    }
    async fn begin_publication(
        &mut self,
        revision: u64,
        paste: &Option<PendingPaste>,
    ) -> Result<bool> {
        if paste
            .as_ref()
            .is_some_and(|paste| paste.cancel.is_cancelled())
        {
            // Retain the revision until its already admitted cancellation barrier.
            self.pending_publication(revision, paste.clone());
            return Ok(false);
        }
        if paste.is_some() && !self.session.is_active() {
            notify_rejection(
                RdpError::ClipboardUnavailable,
                Some(revision),
                self.events,
                &mut self.last_rejection,
            )
            .await?;
            return Ok(false);
        }
        Ok(true)
    }
}
