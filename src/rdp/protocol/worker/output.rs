use super::*;

impl<R: tokio::io::AsyncRead + Unpin> Worker<'_, R> {
    pub(super) async fn output(
        &mut self,
        outputs: Vec<Event>,
        capture_packet: Option<CancellationToken>,
        command_revision: Option<u64>,
        server_update: bool,
    ) -> Result<bool> {
        let mut outputs = std::collections::VecDeque::from(outputs);
        while let Some(output) = outputs.pop_front() {
            match output {
                Event::ServerMonitorLayout(layout) => {
                    self.events
                        .send(RdpEvent::ServerMonitorLayout(layout))
                        .await
                        .map_err(|_| RdpError::Disconnected)?;
                }
                Event::Logon(message) => {
                    self.events
                        .send(RdpEvent::Logon(message))
                        .await
                        .map_err(|_| RdpError::Disconnected)?;
                }
                Event::KeyboardIme(ime) => {
                    self.events
                        .send(RdpEvent::KeyboardIme(ime))
                        .await
                        .map_err(|_| RdpError::Disconnected)?;
                }
                Event::KeyboardIndicators(locks) => {
                    self.events
                        .send(RdpEvent::KeyboardIndicators(locks))
                        .await
                        .map_err(|_| RdpError::Disconnected)?;
                }
                Event::AutoReconnect(cookie) => {
                    self.events
                        .send(RdpEvent::ReconnectTicket(cookie.map(|cookie| {
                            RdpReconnectTicket {
                                cookie,
                                broker_session: self.broker.id,
                                config: Arc::new(self.config.clone()),
                                fingerprint: self.sidebands.fingerprint().to_owned(),
                            }
                        })))
                        .await
                        .map_err(|_| RdpError::Disconnected)?;
                }
                Event::TouchReady(ready) => {
                    let channel = ready.then(CancellationToken::new);
                    self.touch_channel = channel.clone().map(CancellationToken::drop_guard);
                    self.events
                        .send(RdpEvent::TouchReady {
                            channel,
                            pen: self.session.pen_capacity(),
                        })
                        .await
                        .map_err(|_| RdpError::Disconnected)?;
                }
                Event::RemoteApp(event) => {
                    if matches!(&event, rustrdp::remote_app::RemoteAppEvent::Window(_)) {
                        self.graphics.clock.graphics_dirty(Instant::now());
                    }
                    self.events
                        .send(RdpEvent::RemoteApp(event))
                        .await
                        .map_err(|_| RdpError::Disconnected)?;
                }
                Event::Capture(rustrdp::CaptureEvent::Open(request)) => {
                    let changing_format = self.media.capture.take().is_some();
                    match audio::Capture::new(
                        request,
                        self.media.microphone_enabled.clone(),
                        self.media.locked.clone(),
                        self.media.capture_transmission.clone(),
                        changing_format,
                    ) {
                        Ok(worker) => self.media.capture = Some(worker),
                        Err(error) => {
                            outputs
                                .extend(self.session.confirm_capture(request.generation, false)?);
                            notify_rejection(error, None, self.events, &mut self.last_rejection)
                                .await?;
                        }
                    }
                }
                Event::Capture(rustrdp::CaptureEvent::Close) => {
                    self.media.capture = None;
                }
                Event::Drives(state) => {
                    #[cfg(feature = "rdp-enterprise")]
                    self.media.peripherals.reset(state.generation);
                    if !state.hotplug {
                        self.media.pending_shares = tokio::task::JoinSet::new();
                    }
                    let folders = self
                        .media
                        .drives
                        .as_mut()
                        .map(|drives| drives.synchronize(&state))
                        .unwrap_or_default();
                    if folders.is_empty() {
                        self.media.drives = None;
                    }
                    self.events
                        .send(RdpEvent::SharedFolders {
                            enabled: state.hotplug,
                            folders,
                        })
                        .await
                        .map_err(|_| RdpError::Disconnected)?;
                }
                #[cfg(feature = "rdp-enterprise")]
                Event::StaticChannel {
                    name: rustrdp::StaticChannelName::MULTIPARTY,
                    data,
                } => {
                    let sharing = self
                        .sharing
                        .as_mut()
                        .ok_or(RdpError::Protocol("unsolicited sharing update"))?;
                    let before = sharing.status();
                    sharing.receive(&data)?;
                    let after = sharing.status();
                    if after.interactive != before.interactive {
                        outputs.extend(self.session.set_view_only(!after.interactive)?);
                        if after.interactive {
                            self.session.resume_input();
                        } else {
                            self.input_worker.desktop_deactivated();
                        }
                    }
                    if after != before || after.response.is_some() {
                        self.events
                            .send(RdpEvent::Sharing(after))
                            .await
                            .map_err(|_| RdpError::Disconnected)?;
                    }
                }
                Event::StaticChannel { .. } => {
                    return Err(RdpError::Protocol("unregistered static channel"));
                }
                #[cfg(feature = "rdp-enterprise")]
                Event::PrinterXps {
                    device_id,
                    generation,
                } => {
                    outputs.extend(self.media.peripherals.enable_xps(
                        device_id,
                        generation,
                        &mut self.session,
                    )?);
                }
                #[cfg(not(feature = "rdp-enterprise"))]
                Event::PrinterXps { .. } => return Err(RdpError::Protocol("unregistered printer")),
                Event::DynamicChannel(event) => {
                    if self.media.locked.load(Ordering::Acquire) {
                        outputs.extend(self.media.peripherals.cancel(&mut self.session)?);
                    }
                    outputs.extend(self.media.peripherals.channel(event, &mut self.session)?);
                }
                #[cfg(feature = "rdp-enterprise")]
                Event::DriveRequest(request) if rustrdp::Peripheral::owns(request.device_id) => {
                    if self.media.locked.load(Ordering::Acquire) {
                        outputs.extend(self.media.peripherals.cancel(&mut self.session)?);
                    }
                    if let Some(error) = self.media.peripherals.submit(request) {
                        outputs.extend(self.session.complete_drive(error)?);
                    }
                }
                Event::DriveRequest(request) => {
                    if let Some(device) = &self.media.drives {
                        device.request(request)?;
                    } else {
                        return Err(RdpError::Protocol("drive request without redirection"));
                    }
                }
                Event::Send(packet) => {
                    self.writer
                        .enqueue(packet, capture_packet.clone(), None)
                        .await?
                }
                Event::MultitransportRequest(request) => {
                    let id = request.id;
                    if !self.sidebands.open(request, None) {
                        outputs.extend(self.session.complete_multitransport(id, 0x8000_4004)?);
                    }
                }
                Event::SendTunnel { protocol, payloads } => self
                    .sidebands
                    .send(protocol, payloads, capture_packet.clone())
                    .await
                    .map_err(|error| error.at_stage(ConnectionStage::Multitransport))?,
                Event::MultitransportSynchronized { mut packets } => {
                    let last = packets
                        .pop()
                        .ok_or(RdpError::Protocol("empty multitransport synchronization"))?;
                    for packet in packets {
                        self.writer.enqueue(packet, None, None).await?;
                    }
                    let (receipt, flushed) = oneshot::channel();
                    self.writer.enqueue(last, None, Some(receipt)).await?;
                    timeout(self.duration, flushed)
                        .await
                        .map_err(|_| RdpError::Timeout)?
                        .map_err(|_| RdpError::Connection)??;
                }
                Event::Deactivated => {
                    self.input_worker.desktop_deactivated();
                    // The same MCS packet can also finish the next activation.
                    self.activation_deadline
                        .get_or_insert_with(|| Instant::now() + self.duration);
                    self.graphics
                        .presentation
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .reset();
                    self.graphics.completed = None;
                    self.graphics.acknowledgement = None;
                    self.graphics.clock.deactivate();
                    self.graphics.snapshot.invalidate();
                }
                Event::GraphicsChanged | Event::Resized { .. } => {
                    if server_update {
                        // An END callback can already have delivered all changed
                        // pixels. Desktop pointer metadata uses its own watch channel.
                        if self.graphics.completed.is_some()
                            || !self.graphics.snapshot.separate_pointer()
                            || !self.session.graphics().damage_regions().is_empty()
                        {
                            self.graphics.clock.graphics_dirty(Instant::now());
                        }
                    } else {
                        self.graphics.clock.dirty(Instant::now());
                    }
                }
                // Frame boundaries are handled by process_with_frames. A logical
                // frame can span packets, including across SUPPRESS and ALLOW.
                Event::GraphicsFrameBegin { .. } | Event::GraphicsFrameEnd { .. } => {}
                Event::Audio(event) => outputs.extend(handle_audio(
                    event,
                    &mut self.media.playback,
                    &mut self.session,
                )?),
                Event::RequestRejected(error) => {
                    notify_rejection(
                        error,
                        command_revision,
                        self.events,
                        &mut self.last_rejection,
                    )
                    .await?
                }
                Event::Disconnected { .. } => return Ok(false),
                event @ (Event::ClipboardFileRequest(_)
                | Event::ClipboardFilesReleased { .. }
                | Event::ClipboardFiles { .. }
                | Event::ClipboardFileContents { .. }
                | Event::ClipboardRemoteFilesCancelled { .. }
                | Event::ClipboardOffer
                | Event::ClipboardText(_)
                | Event::ClipboardContent(_)
                | Event::ClipboardUnavailable
                | Event::ClipboardPublished
                | Event::ClipboardPublishRejected) => {
                    self.clipboard_output(event, &mut outputs).await?
                }
            }
        }
        Ok(true)
    }
}
