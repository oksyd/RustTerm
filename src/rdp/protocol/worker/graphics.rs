use super::*;

impl Graphics<'_> {
    fn complete(
        &mut self,
        frame: rustrdp::GraphicsFrame<'_>,
        active_desktop: bool,
        performance: &mut RdpPerformance,
    ) -> Result<()> {
        self.acknowledgement = frame.acknowledgement.clone();
        let Some(completed) = self.snapshot.capture_completed(frame)? else {
            return Ok(());
        };
        // Several ENDs can precede one display slot. Retire the queued
        // snapshot if the last END restores the already displayed pixels.
        if self.completed.is_some()
            && self
                .snapshot
                .restored_output(completed.acknowledgement.as_ref())
        {
            self.completed = None;
            self.clock.suspend();
            return Ok(());
        }
        let now = Instant::now();
        self.clock.graphics_dirty(now);
        if active_desktop && self.replace_unclaimed(&completed) {
            // An outstanding draw can take these pixels even after the deadline.
            // Keep the next publication available for the draw after that one.
            self.completed = None;
            self.clock.suspend();
            performance.replaced_frames += 1;
        } else if active_desktop && self.clock.is_due(now) {
            self.completed = None;
            self.publish(self.snapshot.frame(completed.acknowledgement), now);
            performance.frames += 1;
        } else {
            self.completed = Some(completed);
        }
        Ok(())
    }

    fn replace_unclaimed(&mut self, completed: &CompletedFrame) -> bool {
        if completed
            .acknowledgement
            .as_ref()
            .is_some_and(|token| token.requires_presentation())
            || self
                .presentation
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .unclaimed
                .is_none()
        {
            return false;
        }
        let mut retired = None;
        // Keep the watch version unchanged. The outstanding draw samples the
        // new pixels; only a regular publication schedules another draw.
        self.frames.send_if_modified(|slot| {
            let Some(current) = slot.as_ref() else {
                return false;
            };
            let mut state = self.presentation.lock().unwrap_or_else(|e| e.into_inner());
            if state.unclaimed == Some(current.sequence) && self.snapshot.matches_format(current) {
                let mut frame = self.snapshot.frame(completed.acknowledgement.clone());
                frame.sequence = current.sequence;
                state.receipt = frame.acknowledgement.clone();
                let frame = Arc::new(frame);
                self.snapshot.record_publication(&frame);
                retired = slot.replace(frame);
            }
            false
        });
        retired.is_some()
    }

    fn publish(&mut self, mut frame: RdpFrame, started: Instant) {
        *self.sequence = self.sequence.wrapping_add(1);
        frame.sequence = *self.sequence;
        frame.published_at = std::time::Instant::now();
        {
            let mut state = self.presentation.lock().unwrap_or_else(|e| e.into_inner());
            state.unclaimed = (state.desktop_visible
                && frame
                    .acknowledgement
                    .as_ref()
                    .is_none_or(|token| !token.requires_presentation()))
            .then_some(frame.sequence);
            state.receipt = frame.acknowledgement.clone();
        }
        let frame = Arc::new(frame);
        self.snapshot.record_publication(&frame);
        self.frames.send_replace(Some(frame));
        self.clock.published(started);
    }
}

impl<R: tokio::io::AsyncRead + Unpin> Worker<'_, R> {
    pub(super) async fn publish_frame(&mut self) -> Result<Step> {
        let started = Instant::now();
        let frame = if !self.session.graphics_frame_in_progress() {
            let receipt = self.graphics.acknowledgement.as_ref();
            let skip_unchanged_output = self.graphics.snapshot.separate_pointer()
                && self
                    .graphics
                    .frames
                    .borrow()
                    .as_ref()
                    .is_some_and(|visible| {
                        // A GFX-only receipt is satisfied at output copy. Its new
                        // ID alone must not spend a display slot on identical pixels.
                        receipt.is_some_and(|token| !token.requires_presentation())
                            || visible.acknowledgement.as_ref() == receipt
                    });
            let mut frame = self.graphics.snapshot.capture(
                &mut self.session,
                self.graphics.completed.take(),
                skip_unchanged_output,
            )?;
            if let Some(frame) = &mut frame {
                frame.acknowledgement = self.graphics.acknowledgement.clone();
            }
            frame
        } else {
            self.graphics.completed.take().map(|completed| {
                let mut frame = self.graphics.snapshot.frame(completed.acknowledgement);
                frame.attach_windows(&self.session);
                frame
            })
        };
        let elapsed = started.elapsed();
        self.performance.snapshot_time += elapsed;
        self.performance.max_snapshot_time = self.performance.max_snapshot_time.max(elapsed);
        let Some(frame) = frame else {
            self.graphics.clock.suspend();
            return Ok(Step::Skip);
        };
        self.graphics.publish(frame, started);
        self.performance.frames += 1;
        Ok(Step::Skip)
    }
    pub(super) async fn report_performance(&mut self) -> Result<Step> {
        let now = Instant::now();
        self.performance_deadline = now + Duration::from_secs(5);
        // Reserve before draining either queue. A busy UI keeps the entire interval.
        if let Ok(permit) = self.events.try_reserve() {
            let started = std::mem::replace(&mut self.performance_started, now);
            self.performance.writer_latency = self.writer.take_latency();
            let input_latency = self.input_worker.take_latency();
            self.performance.command_latency.samples += input_latency.samples;
            self.performance.command_latency.total += input_latency.total;
            self.performance.command_latency.max =
                self.performance.command_latency.max.max(input_latency.max);
            // Input and write completion can occur in separate intervals while the peer is silent.
            if self.performance.packets == 0
                && self.performance.frames == 0
                && self.performance.network_rtt.is_none()
                && self.performance.command_latency.samples == 0
                && self.performance.writer_latency.samples == 0
            {
                return Ok(Step::Skip);
            }
            self.performance.interval = now - started;
            self.performance.network_rtt = self.session.network_rtt();
            self.performance.surface_updates = self.session.info().surface_updates();
            self.performance.nscodec = self.session.info().nscodec();
            self.performance.frame_acknowledgements = self.session.info().frame_acknowledgements()
                || self.graphics.acknowledgement.is_some();
            self.performance.graphics_codec = self.session.graphics_codec();
            self.performance.gfx_frame_timing =
                self.session.take_graphics_frame_timing().map(Box::new);
            self.performance.udp_connections = self.sidebands.connected();
            self.performance.snapshot_audit = self
                .graphics
                .snapshot
                .take_audit()
                .map(|audit| (audit.captures, audit.checked_tiles, audit.mismatched_tiles));
            if self.performance.snapshot_audit.is_some() {
                self.performance.avc_decode_audit = Some(self.session.take_avc_decode_counts());
            }
            permit.send(RdpEvent::Performance(std::mem::take(&mut self.performance)));
        }
        Ok(Step::Skip)
    }
    pub(super) async fn process_packet(
        &mut self,
        packet: tokio_util::bytes::Bytes,
        tunnel: Option<rustrdp::multitransport::TransportProtocol>,
    ) -> Result<Step> {
        let outputs = {
            if tunnel.is_none()
                && let Some(payload) = self.session.server_redirection(&packet)?
            {
                return Ok(self
                    .broker
                    .parse(payload)?
                    .map_or(Step::Skip, Step::Redirect));
            }
            let started = Instant::now();
            let mut snapshot_time = Duration::ZERO;
            let mut snapshot_error = None;
            let was_active = self.session.is_active();
            let active_desktop = was_active && self.config.remote_app.is_none();
            let mut received_receipt = false;
            let on_frame = |completed: rustrdp::GraphicsFrame<'_>| {
                // END can be followed by the next frame in the same PDU.
                // Capture here, before those later updates mutate the desktop.
                let capture_started = Instant::now();
                received_receipt |= completed.acknowledgement.is_some();
                self.performance.completed_frames += 1;
                let captured =
                    self.graphics
                        .complete(completed, active_desktop, &mut self.performance);
                let elapsed = capture_started.elapsed();
                snapshot_time += elapsed;
                self.performance.snapshot_time += elapsed;
                self.performance.max_snapshot_time =
                    self.performance.max_snapshot_time.max(elapsed);
                if let Err(error) = captured {
                    snapshot_error = Some(error);
                }
            };
            let decoded = decode_packet(|| {
                if let Some(protocol) = tunnel {
                    self.session
                        .process_tunnel_with_frames(protocol, &packet, on_frame)
                } else {
                    self.session.process_with_frames(&packet, on_frame)
                }
            });
            if let Some(issue) = self.session.take_clipboard_length_mismatch() {
                let _ = self
                    .events
                    .try_send(RdpEvent::ClipboardLengthMismatch(issue));
            }
            let mut outputs = decoded?;
            if let Some(error) = snapshot_error {
                return Err(error);
            }
            if self.graphics.snapshot.separate_pointer() {
                let current = self.session.graphics().pointer();
                // Desktop-only traffic can compare under a shared read lock while
                // the frontend reads its cursor. Only a cursor update needs a write.
                let changed = self.graphics.pointer.borrow().as_ref().is_none_or(|old| {
                    old.image != current.image || old.position_revision != current.position_revision
                });
                if changed {
                    self.graphics.pointer.send_replace(Some(current));
                }
            }
            // MS-RDPEGFX 3.3.5.12: the complete output bitmap has been
            // copied by on_frame. ACK now; monitor refresh is unrelated
            // to receipt, and must not add a display interval to the RTT.
            if self.session.is_active() && (received_receipt || !was_active) {
                let acknowledgements = self.session.acknowledge_all_graphics_output()?;
                self.performance.acknowledged_frames +=
                    self.session.take_acknowledged_frame_count();
                outputs.extend(acknowledgements);
            }
            let elapsed = started.elapsed().saturating_sub(snapshot_time);
            self.performance.packets += 1;
            self.performance.fastpath_packets += u64::from(tunnel.is_none() && packet[0] & 3 == 0);
            self.performance.udp_packets += u64::from(tunnel.is_some());
            self.performance.wire_bytes += packet.len() as u64;
            self.performance.server_graphics_updates += u64::from(
                outputs
                    .iter()
                    .any(|event| matches!(event, Event::GraphicsChanged | Event::Resized { .. })),
            );
            self.performance.process_time += elapsed;
            self.performance.max_process_time = self.performance.max_process_time.max(elapsed);
            outputs
        };
        Ok(Step::Outputs(outputs))
    }
    pub(super) async fn activation(&mut self) -> Result<()> {
        self.session.resume_input();
        let relative = self.session.info().relative_mouse();
        if self.relative_mouse_ready != relative {
            self.relative_mouse_ready = relative;
            self.events
                .send(RdpEvent::RelativeMouseReady(relative))
                .await
                .map_err(|_| RdpError::Disconnected)?;
        }
        let refresh = self.session.info().refresh_rect_supported();
        if self.session.is_active() && self.refresh_ready != refresh {
            self.refresh_ready = refresh;
            self.events
                .send(RdpEvent::RefreshReady(refresh))
                .await
                .map_err(|_| RdpError::Disconnected)?;
        }
        let ready = self.session.display_control_ready();
        if self.display_control_ready != ready {
            self.display_control_ready = ready;
            self.events
                .send(RdpEvent::DisplayControlReady(ready))
                .await
                .map_err(|_| RdpError::Disconnected)?;
        }
        if self.session.is_active() {
            if self.activation_deadline.take().is_some() {
                self.events
                    .send(RdpEvent::KeyboardSyncRequired)
                    .await
                    .map_err(|_| RdpError::Disconnected)?;
            }
            if self.session.graphics_frame_in_progress() && self.graphics.completed.is_none() {
                self.graphics.clock.suspend();
            }
        } else {
            if let Some(cancel) = self.clipboard.queued_paste.take() {
                cancel.cancel();
            }
            if self
                .clipboard
                .request
                .as_ref()
                .is_some_and(|request| request.paste.is_some() && !request.paste_cancelled())
            {
                let request = self
                    .clipboard
                    .request
                    .take()
                    .ok_or(RdpError::Protocol("clipboard paste request state"))?;
                self.events
                    .send(RdpEvent::Clipboard {
                        revision: request.revision,
                        event: RdpClipboardEvent::PasteCancelled,
                    })
                    .await
                    .map_err(|_| RdpError::Disconnected)?;
            }
            self.activation_deadline
                .get_or_insert_with(|| Instant::now() + self.duration);
            self.graphics.clock.suspend();
        }
        Ok(())
    }
}
