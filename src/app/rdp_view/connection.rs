use super::*;
use gpui::PromptLevel;
use rustterm::i18n::messages as i18n_key;
use rustterm::rdp::{CertificateDecision, RdpError, monitors};
use std::time::Duration;

impl RdpView {
    pub(super) fn sync_frame_interval(&self, window: &Window, cx: &App) {
        if self.config.remote_app.is_none()
            && let Some(sender) = &self.sender
        {
            sender.set_display_interval(self.desktop_frame_interval(window, cx));
        }
    }

    fn desktop_frame_interval(&self, window: &Window, cx: &App) -> Duration {
        #[cfg(target_os = "linux")]
        if let wayland_span::AuxiliaryActivity::Focused(refresh) = self.auxiliary_activity() {
            return ui::presentation_interval(refresh, true, ui::power_saving(cx));
        }
        ui::frame_interval(window, cx)
    }

    pub(super) fn connect_after_layout(
        &mut self,
        secret: RdpSecrets,
        ssh: Option<rustterm::session::SshOptions>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_launch = Some(PendingLaunch {
            secret,
            ssh,
            progress: rustterm::connection_progress::Progress::current(),
        });
        if monitors::selection(&self.config).is_some() {
            // Native display queries can wait on the compositor. Credentials
            // stay with the pane so disconnecting cancels the pending launch.
            cx.spawn_in(window, async move |this, cx| {
                let displays = cx
                    .background_executor()
                    .spawn(async { monitors::attached() })
                    .await;
                crate::app::interaction::update_origin(&this, cx, |view, window, cx| {
                    view.connect_pending(displays, window, cx);
                });
            })
            .detach();
            return;
        }
        if self.zoom != Zoom::Dynamic {
            self.connect_pending(Vec::new(), window, cx);
            return;
        }
        cx.on_next_frame(window, move |this, window, cx| {
            if this.closed
                || this.state != State::Connecting
                || this.event_window.get() != window.window_handle()
            {
                return;
            }
            if this.visible
                && resize_dimensions(this.connection_layout(), window.scale_factor()).is_none()
            {
                // Frame callbacks precede layout. Allow one actual layout pass
                // before the handshake; background or zero-sized panes retain
                // their configured fallback and synchronize when shown.
                cx.on_next_frame(window, move |this, window, cx| {
                    this.connect_pending(Vec::new(), window, cx);
                });
                // This callback runs outside drawing. Animation requests need
                // a current rendered view; refreshing the window does not.
                window.refresh();
            } else {
                this.connect_pending(Vec::new(), window, cx);
            }
        });
        window.refresh();
    }

    fn connect_pending(
        &mut self,
        displays: Vec<monitors::Display>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.event_window.get() == window.window_handle()
            && let Some(pending) = self.pending_launch.take()
        {
            pending
                .progress
                .enter(|| self.connect(pending.secret, pending.ssh, displays, window, cx));
        }
    }

    fn record_error(&self, error: &rustterm::rdp::RdpError) {
        if let Some(code) = error.server_code() {
            self.window_state.record_values(
                error.diagnostic_code(),
                [self.index as u64, u64::from(code), 0],
            );
        } else {
            self.window_state.record_with_context(
                error.diagnostic_code(),
                error.diagnostic_context(),
                self.index,
            );
        }
    }

    fn connect(
        &mut self,
        secret: RdpSecrets,
        ssh: Option<rustterm::session::SshOptions>,
        displays: Vec<monitors::Display>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.closed || self.state != State::Connecting {
            return;
        }
        self.physical_layout = None;
        self.displays = Default::default();
        self.shares = Default::default();
        self.cursor.clear(window);
        self.cursor.update(None);
        self.pointer_task = None;
        self.close_application_windows(cx);
        self.applications.shell.clear(window);
        self.applications = remote_app::Applications::default();
        self.cancel_file_clipboard_read();
        self.clipboard = clipboard::ClipboardState::default();
        // Resolve automatic DPI for this session without changing the saved profile.
        self.device_scale = window.scale_factor();
        let mut requested = self.config.clone();
        requested.dynamic_resolution = self.zoom == Zoom::Dynamic;
        let config = connection_config(&requested, self.connection_layout(), self.device_scale);
        self.desktop_scale = config.desktop_scale.expect("session DPI is resolved");
        if config.uses_dynamic_resolution() {
            self.desktop_size = (config.width, config.height);
        }
        self.window_state.record_values(
            "rdp-initial-desktop",
            [
                self.index as u64,
                u64::from(config.width),
                u64::from(config.height),
            ],
        );
        let handle = match RdpClient::connect_with_display_query(
            config,
            secret,
            self.window_state.rdp_directories.clone(),
            ssh,
            rustterm::rdp::RdpLocalDevices {
                audio_muted: self.effective_audio_mute(),
                microphone_paused: self.audio.microphone_paused,
                keyboard: keyboard::layout(cx),
                #[cfg(any(windows, target_os = "linux"))]
                pen_input: self.touch.has_pen(),
                #[cfg(not(any(windows, target_os = "linux")))]
                pen_input: false,
                #[cfg(any(windows, target_os = "linux"))]
                touch_max_contacts: self.touch.capacity(),
                #[cfg(not(any(windows, target_os = "linux")))]
                touch_max_contacts: 0,
            },
            self.reconnect_ticket.clone(),
            || displays,
        ) {
            Ok(handle) => handle,
            Err(error) => {
                self.finish_connection(Err(error));
                cx.emit(PaneEvent::Activity);
                cx.notify();
                return;
            }
        };
        self.physical_layout = handle.physical_layout.clone();
        if let Some(layout) = &self.physical_layout {
            self.desktop_size = layout.size();
            self.desktop_scale = layout.primary_scale();
        }
        self.sender = Some(handle.sender());
        self.sync_frame_interval(window, cx);
        self.ssh_latency = handle.ssh_latency;
        self.sync_display_updates();
        if self.window_state.is_locked() {
            self.set_locked(true, cx);
        }
        self.frames = Some(handle.frames.clone());
        if self.config.remote_app.is_none() {
            let mut pointer = handle.pointer;
            self.pointer_task = Some(cx.spawn(async move |this, cx| {
                while pointer.changed().await.is_ok() {
                    let state = pointer.borrow_and_update().clone();
                    if this
                        .update(cx, |this, cx| {
                            if this.closed {
                                return false;
                            }
                            let repaint = this.cursor.update(state);
                            #[cfg(target_os = "linux")]
                            this.sync_monitor_cursor();
                            this.hide_local_pointer =
                                this.cursor.hides_platform_cursor().unwrap_or(false);
                            if repaint && this.surface_visible() {
                                cx.notify();
                            }
                            true
                        })
                        .ok()
                        != Some(true)
                    {
                        break;
                    }
                }
            }));
        }
        let mut frames = handle.frames;
        self.frame_task = Some(cx.spawn(async move |this, cx| {
            while frames.changed().await.is_ok() {
                // Mark only this receiver's revision. The view independently
                // borrows the newest frame when GPUI is ready to paint it.
                let desktop = frames
                    .borrow_and_update()
                    .as_ref()
                    .map(|frame| ((frame.width, frame.height), frame.bits_per_pixel));
                if this
                    .update(cx, |this, cx| {
                        if this.closed {
                            return false;
                        }
                        let mut activity = false;
                        let mut metadata_changed = false;
                        if let Some((size, depth)) = desktop {
                            metadata_changed = this.desktop_size != size
                                || this.negotiated_color_depth != Some(depth);
                            if this.desktop_size != size {
                                this.desktop_size = size;
                                this.apply_monitor_layout(cx);
                                this.displays.observed(size);
                                this.window_state.record_values(
                                    "rdp-desktop-resized",
                                    [this.index as u64, u64::from(size.0), u64::from(size.1)],
                                );
                                this.request_resize(cx);
                                activity = true;
                            }
                            this.negotiated_color_depth = Some(depth);
                        }
                        this.refresh_application_frames(cx);
                        if this.surface_visible() {
                            if this.should_redraw_desktop(metadata_changed, cx) {
                                cx.notify();
                            }
                        } else if !this.session_visible() && !this.unread {
                            this.set_unread(true);
                            activity = true;
                        }
                        if activity {
                            cx.emit(PaneEvent::Activity);
                        }
                        true
                    })
                    .ok()
                    != Some(true)
                {
                    break;
                }
            }
        }));
        let mut events = handle.events;
        let event_window = self.event_window.clone();
        self.event_task = Some(cx.spawn(async move |this, cx| {
            loop {
                // The event stream owns the final outcome. A closed input queue
                // can precede it. Only a missing outcome needs a generic error.
                let event = events
                    .recv()
                    .await
                    .unwrap_or(RdpEvent::Failed(RdpError::Disconnected));
                if event_window
                    .get()
                    .update(cx, |_, window, cx| {
                        this.update(cx, |this, cx| {
                            if this.closed {
                                return false;
                            }
                            this.handle_event(event, window, cx);
                            this.sender.is_some()
                        })
                    })
                    .ok()
                    .and_then(Result::ok)
                    != Some(true)
                {
                    break;
                }
            }
        }));
    }

    fn worker_ended(&mut self, outcome: Result<(), RdpError>, cx: &mut Context<Self>) {
        self.close_application_windows(cx);
        if self.fullscreen {
            self.show_fullscreen_bar(cx);
        }
        self.finish_connection(outcome);
    }

    pub(super) fn finish_connection(&mut self, outcome: Result<(), RdpError>) {
        // Retire the mailbox before releasing input. Subsequent blur, lock and
        // display changes must not overwrite the reason or the retry decision.
        if let Some(sender) = self.sender.take() {
            sender.close();
        }
        self.pending_launch = None;
        self.displays = Default::default();
        self.shares = Default::default();
        #[cfg(target_os = "linux")]
        {
            self.monitor_windows = None;
            self.monitor_transition = Default::default();
        }
        self.invalidate_frame_acknowledgements();
        self.flush_connection_metrics();
        self.suspend_metrics();
        self.keyboard.clear_remote();
        self.drop_control();
        self.logon = None;
        #[cfg(feature = "rdp-enterprise")]
        {
            self.sharing = None;
        }
        self.notice = None;
        self.feedback = Default::default();
        self.clipboard = clipboard::ClipboardState::default();
        self.content_publication = None;
        self.incoming_files = None;
        self.file_export_snapshot = None;

        match outcome {
            Ok(()) => {
                self.state = State::Disconnected;
                self.reconnect_policy = ReconnectPolicy::Manual;
                self.error = None;
            }
            Err(error) => {
                self.record_error(&error);
                self.state = State::Failed;
                self.reconnect_policy = ReconnectPolicy::after(&error);
                self.error = Some(Message::from_error(error));
            }
        }
        if self.reconnect_policy != ReconnectPolicy::Automatic {
            self.reconnect_ticket = None;
        }
    }

    pub(super) fn handle_event(
        &mut self,
        event: RdpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sender.is_none() {
            return;
        }
        // Clipboard synchronization still updates the UI, but must not consume
        // a hidden tab's first unread frame or suspend its display updates.
        let mut marks_unread = true;
        match event {
            RdpEvent::ReconnectTicket(ticket) => {
                self.reconnect_ticket = ticket;
                return;
            }
            #[cfg(feature = "rdp-enterprise")]
            RdpEvent::SecurityKey { rp, action, answer } => {
                if !answer.is_closed()
                    && self.input_enabled()
                    && self.surface_visible()
                    && window.is_window_active()
                {
                    self.release_control(cx);
                    ui::prompt::security_key(&rp, action, answer, window, cx);
                }
                return;
            }
            #[cfg(all(feature = "rdp-enterprise", windows))]
            RdpEvent::LocationAccess(access) => {
                use windows::Devices::Geolocation::{GeolocationAccessStatus, Geolocator};
                if access.is_closed()
                    || self.window_state.is_locked()
                    || !window.is_window_active()
                    || !self.surface_visible()
                {
                    let _ = access.send(false);
                    return;
                }
                // RequestAccessAsync must be started on the foreground UI thread.
                let request = Geolocator::RequestAccessAsync();
                cx.spawn(async move |_, _| {
                    let allowed = match request {
                        Ok(request) => request
                            .await
                            .is_ok_and(|status| status == GeolocationAccessStatus::Allowed),
                        Err(_) => false,
                    };
                    let _ = access.send(allowed);
                })
                .detach();
                return;
            }
            RdpEvent::TouchReady {
                channel: _channel,
                pen: _pen,
            } => {
                #[cfg(any(windows, target_os = "linux"))]
                self.touch.set_channel(_channel, _pen, self.sender.as_ref());
                cx.notify();
                return;
            }
            RdpEvent::RemoteApp(event) => self.remote_app_event(event, window, cx),
            RdpEvent::ClipboardLengthMismatch(issue) => {
                self.window_state.record_values(
                    "rdp-clipboard-length-mismatch",
                    [
                        self.index as u64,
                        u64::from(issue.message_type),
                        u64::from(issue.flags),
                        u64::from(issue.declared),
                        issue.received as u64,
                        u64::from(issue.format_id.unwrap_or_default()),
                    ],
                );
                return;
            }
            RdpEvent::Performance(sample) => {
                performance::record_backend(&self.window_state, self.index, &sample);
                self.quality = Some(self.performance.quality(sample));
                self.performance.flush(&self.window_state, self.index);
                if self.menu.is_some() && self.menu_page == menu::Page::ConnectionInfo {
                    cx.notify();
                }
                return;
            }
            RdpEvent::Connecting => {
                // Server redirection reuses the view and input mailbox. Retire
                // both menu presses and outstanding confirmations at handoff.
                self.session_epoch = self.session_epoch.wrapping_add(1);
                self.return_from_menu(false, window, cx);
                self.shares = Default::default();
                self.relative = Default::default();
                #[cfg(target_os = "linux")]
                self.clear_monitor_windows(cx);
                self.keyboard.clear_remote();
                self.stale_desktop = !self.images.is_empty();
                self.image_acknowledgement = None;
                self.invalidate_frame_acknowledgements();
                self.suspend_metrics();
                self.cadence = Default::default();
                self.quality = None;
                self.performance = performance::Performance::default();
                self.close_application_windows(cx);
                self.applications.shell.clear(window);
                self.applications = remote_app::Applications::default();
                self.displays = Default::default();
                self.cancel_file_clipboard_read();
                self.content_publication = None;
                self.incoming_files = None;
                self.file_export_snapshot = None;
                self.feedback = Default::default();
                self.clipboard = clipboard::ClipboardState::default();
                self.release_control(cx);
                self.logon = None;
                #[cfg(feature = "rdp-enterprise")]
                {
                    self.sharing = None;
                }
                self.state = State::Connecting;
                if self.config.remote_app.is_none()
                    && self.surface_visible()
                    && self.focus.is_focused(window)
                    && window.is_window_active()
                {
                    let _ = self.keyboard.snapshot(&self.window_state, window);
                }
            }
            RdpEvent::Connected => {
                #[cfg(feature = "rdp-enterprise")]
                {
                    self.sharing = self.config.session.multiparty.then(Default::default);
                }
                self.reconnect_ticket = None;
                self.reconnect_policy = ReconnectPolicy::Manual;
                self.state = State::Connected;
                self.wait_for_first_frame(cx);
                self.error = None;
                if std::mem::take(&mut self.start_fullscreen)
                    && self.surface_visible()
                    && self.focus.is_focused(window)
                    && window.is_window_active()
                    && !window.is_fullscreen()
                {
                    self.toggle_desktop_fullscreen(window, cx);
                }
                self.refresh_keyboard_locks(window, cx);
                self.request_resize(cx);
            }
            RdpEvent::SharedFolders { enabled, folders } => {
                self.update_shared_folders(enabled, folders, cx);
                return;
            }
            RdpEvent::RelativeMouseReady(ready) => {
                if !ready && self.relative.enabled {
                    self.release_control(cx);
                    self.relative = Default::default();
                }
                self.relative.supported = ready
                    && self.config.remote_app.is_none()
                    && cfg!(any(windows, target_os = "linux"));
                cx.notify();
                return;
            }
            #[cfg(feature = "rdp-enterprise")]
            RdpEvent::Sharing(status) => {
                self.sharing = Some(status);
                if !status.interactive || status.paused {
                    self.release_control(cx);
                }
            }
            RdpEvent::RefreshReady(ready) => self.displays.refresh_ready = ready,
            RdpEvent::DisplayControlReady(ready) => {
                self.displays.ready = ready;
                self.sync_monitor_watch(cx);
                cx.notify();
                return;
            }
            RdpEvent::ViewportSent(layout) => {
                self.viewport_sent(layout, cx);
                cx.notify();
                return;
            }
            RdpEvent::ViewportLimited(layout) => {
                self.unmatched_viewport(layout, ResizePhase::Limited);
                cx.notify();
                return;
            }
            RdpEvent::ServerMonitorLayout(rectangles) => {
                self.observe_server_monitors(rectangles, cx);
                return;
            }
            RdpEvent::MonitorLayoutSubmitted => {
                self.displays.submitted();
                self.apply_monitor_layout(cx);
                return;
            }
            RdpEvent::MonitorLayoutRejected => {
                self.reject_monitor_layout(cx);
                return;
            }
            RdpEvent::KeyboardSyncRequired => {
                self.reactivate_keyboard(window, cx);
                return;
            }
            RdpEvent::Logon(message) => self.logon = message.map(logon_message),
            RdpEvent::KeyboardIndicators(locks) => {
                if self.keyboard.remote != Some(locks) && self.config.remote_app.is_none() {
                    self.keyboard.remote = Some(locks);
                    cx.notify();
                }
                return;
            }
            RdpEvent::KeyboardIme(ime) => {
                if self.config.remote_app.is_none() && self.keyboard.remote_ime != Some(ime) {
                    self.keyboard.remote_ime = Some(ime);
                    cx.notify();
                }
                return;
            }
            RdpEvent::Disconnected => self.worker_ended(Ok(()), cx),
            RdpEvent::Failed(error) => self.worker_ended(Err(error), cx),
            RdpEvent::RequestRejected(error) => {
                self.window_state.record("rdp-request-rejected", self.index);
                self.record_error(&error);
                self.error = Some(Message::from_error(error));
            }
            RdpEvent::CertificateAccepted { fingerprint, save } => {
                self.state = State::Connecting;
                if save {
                    self.config.certificate_sha256 = Some(fingerprint.clone());
                    cx.emit(PaneEvent::RdpCertificateTrusted {
                        index: self.index,
                        fingerprint,
                    });
                }
            }
            RdpEvent::SshHostKey(challenge) => {
                self.state = State::WaitingHostKey;
                let prompts = self.window_state.prompts.clone();
                let target = self.config.host.clone();
                let target_port = self.config.port;
                let prompt_window = self.event_window.clone();
                cx.spawn(async move |this, cx| {
                    let permit = loop {
                        if challenge.reply.is_closed() {
                            return;
                        }
                        let current = this
                            .update(cx, |this, _| {
                                (
                                    !this.closed && this.state == State::WaitingHostKey,
                                    this.surface_visible(),
                                )
                            })
                            .ok();
                        match current {
                            Some((true, true)) => {
                                if let Some(permit) = prompts.acquire() {
                                    break permit;
                                }
                            }
                            Some((true, false)) => {}
                            _ => return,
                        }
                        cx.background_executor()
                            .timer(Duration::from_millis(100))
                            .await;
                    };
                    let response = prompt_window.get().update(cx, |_, window, cx| {
                        ui::prompt::confirm_ssh_host(
                            &challenge,
                            ui::prompt::SshHostContext::Rdp(&target, target_port),
                            window,
                            cx,
                        )
                    });
                    let trusted = match response {
                        Ok(response) => response.await,
                        Err(_) => false,
                    };
                    let current = this
                        .update(cx, |this, cx| {
                            let valid = permit.is_valid()
                                && !this.closed
                                && !this.window_state.is_locked()
                                && this.state == State::WaitingHostKey;
                            if valid {
                                this.state = State::Connecting;
                                cx.emit(PaneEvent::Activity);
                                cx.notify();
                            }
                            valid
                        })
                        .unwrap_or(false);
                    let _ = challenge.reply.send(trusted && current);
                    drop(permit);
                })
                .detach();
            }
            RdpEvent::CertificateChallenge {
                host,
                port,
                fingerprint,
                previous_fingerprint,
                reply,
            } => {
                self.release_control(cx);
                self.state = State::WaitingCertificate;
                let prompts = self.window_state.prompts.clone();
                // Only a pending trust challenge waits on a timer. An idle
                // desktop has no polling or redraw timer.
                let prompt_window = self.event_window.clone();
                cx.spawn(async move |this, cx| {
                    let permit = loop {
                        if reply.is_closed() {
                            return;
                        }
                        let current = this
                            .update(cx, |this, _| {
                                (
                                    !this.closed && this.state == State::WaitingCertificate,
                                    this.surface_visible(),
                                )
                            })
                            .ok();
                        match current {
                            Some((true, true)) => {
                                if let Some(permit) = prompts.acquire() {
                                    break permit;
                                }
                            }
                            Some((true, false)) => {}
                            _ => return,
                        }
                        cx.background_executor()
                            .timer(Duration::from_millis(100))
                            .await;
                    };
                    let (title, detail) = ui::prompt::rdp_trust(
                        &host,
                        port,
                        &fingerprint,
                        previous_fingerprint.as_deref(),
                    );
                    let response = prompt_window.get().update(cx, |_, window, cx| {
                        window.prompt(
                            PromptLevel::Warning,
                            tr(title),
                            Some(&detail.render()),
                            &[
                                tr(i18n_key::COMMON_CANCEL),
                                tr(i18n_key::RDP_TRUST_ONCE),
                                tr(i18n_key::TERMINAL_TRUST_AND_SAVE),
                            ],
                            cx,
                        )
                    });
                    let answer = match response {
                        Ok(response) => response.await.ok(),
                        Err(_) => None,
                    };
                    let valid = permit.is_valid();
                    let current = this
                        .update(cx, |this, cx| {
                            let current = valid
                                && !this.window_state.is_locked()
                                && !this.closed
                                && this.state == State::WaitingCertificate;
                            if current {
                                this.state = State::Connecting;
                                cx.emit(PaneEvent::Activity);
                                cx.notify();
                            }
                            current
                        })
                        .unwrap_or(false);
                    let decision = match (current, answer) {
                        (true, Some(1)) => CertificateDecision::Once,
                        (true, Some(2)) => CertificateDecision::Save,
                        _ => CertificateDecision::Reject,
                    };
                    let _ = reply.send(decision);
                    // A native prompt cannot be dismissed programmatically.
                    // Its permit remains exclusive even when its pane closes.
                    drop(permit);
                })
                .detach();
            }
            RdpEvent::Clipboard {
                revision,
                event: RdpClipboardEvent::Offer,
            } => {
                self.receive_clipboard_offer(revision, window, cx);
                marks_unread = false;
            }
            RdpEvent::FileTransfer {
                offer_id,
                files,
                bytes_sent,
                stage,
            } => {
                if !self.update_file_upload(offer_id, files, bytes_sent, stage, cx) {
                    return;
                }
            }
            RdpEvent::RemoteFilesAvailable {
                revision,
                offer_id,
                files,
                total_bytes,
                reader,
            } => {
                self.receive_remote_files(revision, offer_id, files, total_bytes, reader, cx);
                marks_unread = self.incoming_transfer(offer_id).is_some();
            }
            RdpEvent::RemoteFilesProgress {
                offer_id,
                bytes_received,
                ..
            } => {
                let Some(transfer) = self.incoming_transfer(offer_id) else {
                    return;
                };
                transfer.received = bytes_received;
            }
            RdpEvent::RemoteFilesReady {
                offer_id,
                directory,
                paths,
            } => {
                if !self.publish_remote_files(offer_id, directory, paths, cx) {
                    return;
                }
            }
            RdpEvent::RemoteFilesFailed { offer_id, error } => {
                if self.incoming_transfer(offer_id).is_none() {
                    return;
                }
                self.incoming_files = None;
                self.clipboard.feedback = Some(clipboard::Feedback::FileFailed {
                    offer_id,
                    message: Message::from_error(error),
                });
            }
            RdpEvent::RemoteFilesCancelled { offer_id } => {
                // Declined offers also produce a cancellation acknowledgement.
                let Some(transfer) = self.incoming_files.take_if(|transfer| {
                    transfer.offer_id == offer_id && transfer.needs_remote_source()
                }) else {
                    return;
                };
                if transfer.ready() {
                    marks_unread = false;
                } else {
                    self.clipboard.feedback = Some(clipboard::Feedback::Message(
                        i18n_key::COMMON_FILE_TRANSFER_CANCELLED,
                    ));
                }
            }
            RdpEvent::Clipboard { revision, event } => {
                if self.window_state.is_locked() {
                    return;
                }
                let received = matches!(
                    &event,
                    RdpClipboardEvent::Text(_) | RdpClipboardEvent::Content(_)
                );
                let error_code = match &event {
                    RdpClipboardEvent::Rejected(error) => Some(error.diagnostic_code()),
                    _ => None,
                };
                let diagnostic = match &event {
                    RdpClipboardEvent::Published => Some("rdp-clipboard-published"),
                    RdpClipboardEvent::PasteSent => Some("rdp-clipboard-paste-sent"),
                    RdpClipboardEvent::PasteCancelled => Some("rdp-clipboard-paste-cancelled"),
                    RdpClipboardEvent::Rejected(_) => Some("rdp-clipboard-rejected"),
                    RdpClipboardEvent::Offer
                    | RdpClipboardEvent::Text(_)
                    | RdpClipboardEvent::Content(_)
                    | RdpClipboardEvent::Unavailable => None,
                };
                let unavailable = matches!(
                    &event,
                    RdpClipboardEvent::Unavailable | RdpClipboardEvent::Rejected(_)
                );
                let failed = matches!(
                    event,
                    RdpClipboardEvent::PasteCancelled | RdpClipboardEvent::Rejected(_)
                );
                let mut pasted = matches!(event, RdpClipboardEvent::PasteSent);
                let published = matches!(event, RdpClipboardEvent::Published);
                let current = self.clipboard.receive(revision, event);
                if current && failed {
                    self.clipboard.pending_paste = None;
                }
                let empty_reply = unavailable
                    && matches!(
                        self.clipboard.feedback,
                        Some(clipboard::Feedback::RemoteEmpty)
                    );
                marks_unread = current && (failed || empty_reply);
                if current && (pasted || (published && self.clipboard.files_ready())) {
                    for shortcut in self.confirmed_pastes(window, cx) {
                        if !self.send(RdpCommand::PasteRemote(shortcut), cx) {
                            break;
                        }
                        pasted = true;
                    }
                    if pasted {
                        self.wait_for_remote_file_read(cx);
                    }
                }
                if current && let Some(event) = diagnostic {
                    self.window_state.record(event, self.index);
                    if let Some(code) = error_code {
                        self.window_state.record(code, self.index);
                    }
                }
                if current && received && self.clipboard.export_ready() {
                    if let Some(copy) = self.clipboard.native_copy(
                        self.clipboard.export_sequence(),
                        self.auxiliary_keyboard_focused(),
                        cx.compositor_name(),
                    ) {
                        self.publish_remote_content(revision, copy, cx);
                    } else {
                        self.file_export_snapshot = None;
                        self.sync_remote_clipboard(window, cx);
                    }
                } else if current && (received || unavailable) && !self.clipboard.has_export() {
                    self.file_export_snapshot = None;
                }
            }
        }
        if marks_unread && (!self.visible || !self.focus.is_focused(window)) {
            self.set_unread(true);
        }
        cx.emit(PaneEvent::Activity);
        cx.notify();
    }
}

fn logon_message(message: rustrdp::LogonNotification) -> Message {
    use rustrdp::LogonNotification::*;
    let session = |key, id: u32| Message::with_arg(key, "id", id.to_string());
    let status = |key, code: u32| Message::with_arg(key, "status", format!("0x{code:08X}"));
    match message {
        Busy(id) => session(i18n_key::RDP_LOGON_BUSY, id),
        DisconnectRefused(id) => session(i18n_key::RDP_LOGON_REFUSED, id),
        NoPermission(id) => session(i18n_key::RDP_LOGON_PERMISSION, id),
        Contention(id) => session(i18n_key::RDP_LOGON_CONTENTION, id),
        Reconnect(id) => session(i18n_key::RDP_LOGON_RECONNECT, id),
        Terminating(id) => session(i18n_key::RDP_LOGON_TERMINATING, id),
        AccessDenied => Message::new(i18n_key::RDP_LOGON_DENIED),
        InvalidCredentials(s) => status(i18n_key::RDP_LOGON_CREDENTIALS, s),
        ChangePassword(s) => status(i18n_key::RDP_LOGON_CHANGE, s),
        Failure(s) => status(i18n_key::RDP_LOGON_FAILED, s),
        Warning(s) => status(i18n_key::RDP_LOGON_WARNING, s),
    }
}

fn connection_config(saved: &RdpConfig, layout: (f32, f32), device_scale: f32) -> RdpConfig {
    let mut config = saved.clone();
    config.desktop_scale = Some(resolved_desktop_scale(saved.desktop_scale, device_scale));
    if config.uses_dynamic_resolution()
        && let Some((width, height)) = resize_dimensions(layout, device_scale)
    {
        config.width = width;
        config.height = height;
    }
    config
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn physical_monitor_launch_yields_to_the_window_and_can_be_cancelled(
        app: &mut gpui::TestAppContext,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let paths = rustterm::config::AppPaths::discover(Some(directory.path().into())).unwrap();
        for cancel in [false, true] {
            let (view, cx) = app.add_window_view(|window, cx| {
                let launch = RdpLaunch {
                    reconnect: None,
                    config: RdpConfig {
                        host: "127.0.0.1".into(),
                        username: "test".into(),
                        local_monitors: Some(vec!["rustterm-absent-display".into()]),
                        ..Default::default()
                    },
                    secret: rustterm::config::Secret::new(String::new()).into(),
                    ssh: None,
                    view: None,
                };
                let mut view = RdpView::new(
                    0,
                    "Multi-monitor".into(),
                    launch,
                    SessionAudio::default(),
                    WindowState::new(window, &paths),
                    window,
                    cx,
                );
                assert!(
                    view.is_connecting(),
                    "monitor discovery blocked pane creation"
                );
                if cancel {
                    view.disconnect();
                }
                view
            });
            cx.run_until_parked();
            cx.update(|_, cx| {
                let view = view.read(cx);
                if cancel {
                    assert_eq!(view.status_text(), tr(i18n_key::COMMON_DISCONNECTED));
                    assert_eq!(view.status_details(), view.target());
                } else {
                    assert!(view.connection_failed());
                    assert!(
                        view.status_details()
                            .contains(&RdpError::MonitorSelection.to_string())
                    );
                }
            });
        }
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn desktop_outcome_survives_locking_on_either_side_of_a_clean_disconnect(
        app: &mut gpui::TestAppContext,
    ) {
        for lock_first in [true, false] {
            let (view, cx, mut session) = super::super::test_support::connected_desktop(app);
            let event = session.stop_worker();
            assert!(matches!(event, RdpEvent::Disconnected));
            view.update_in(cx, |v, window, cx| {
                if lock_first {
                    v.set_locked(true, cx);
                }
                v.handle_event(event, window, cx);
                if !lock_first {
                    v.set_locked(true, cx);
                }
                v.set_locked(false, cx);
                assert_eq!(v.status_text(), tr(i18n_key::COMMON_DISCONNECTED));
                assert_eq!(v.status_details(), v.target());
                assert!(v.can_retry_now() && !v.may_auto_reconnect());
            });
        }
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn desktop_outcome_keeps_the_retry_policy_when_input_races_the_last_event(
        app: &mut gpui::TestAppContext,
    ) {
        use rustterm::rdp::RdpError;
        use sspi::credssp::NStatusCode;
        for (error, automatic, password) in [
            (RdpError::Timeout, true, false),
            (
                RdpError::CredSspStatus(NStatusCode::LOGON_FAILURE),
                false,
                true,
            ),
        ] {
            let (view, cx, mut session) = super::super::test_support::connected_desktop(app);
            session.stop_worker();
            view.update_in(cx, |v, window, cx| {
                let reason = error.to_string();
                assert!(!v.send(RdpCommand::Unicode("x".into()), cx));
                v.handle_event(RdpEvent::Failed(error), window, cx);
                v.set_locked(true, cx);
                v.set_locked(false, cx);
                assert!(
                    v.status_details().contains(&reason),
                    "{}",
                    v.status_details()
                );
                assert_eq!(v.may_auto_reconnect(), automatic);
                assert_eq!(v.prompts_for_password(&v.config), password);
            });
        }
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn remote_app_launch_failure_keeps_its_result_after_worker_shutdown(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, mut session) = super::super::test_support::connected_desktop(app);
        view.update_in(cx, |view, window, cx| {
            let launch = rustrdp::remote_app::RemoteAppEvent::ExecuteResult {
                result: 5,
                status: 0xc000_0001,
            };
            view.handle_event(RdpEvent::RemoteApp(launch), window, cx);
            view.handle_event(session.stop_worker(), window, cx);
            assert!(view.connection_failed());
            assert!(view.can_retry_now() && !view.may_auto_reconnect());
            let reason = rustterm::trf!(
                i18n_key::RDP_REMOTE_APP_LAUNCH_FAILED,
                result = 5u16,
                status = "0xc0000001"
            );
            assert!(view.status_details().contains(&reason));
        });
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn desktop_outcome_drops_stale_request_errors_on_intentional_disconnect(
        app: &mut gpui::TestAppContext,
    ) {
        for local in [true, false] {
            let (view, cx, _session) = super::super::test_support::connected_desktop(app);
            view.update_in(cx, |v, window, cx| {
                let error = rustterm::rdp::RdpError::ClipboardUnavailable;
                let reason = error.to_string();
                v.handle_event(RdpEvent::RequestRejected(error), window, cx);
                assert!(v.status_details().contains(&reason));
                if local {
                    v.request_disconnect(window, cx);
                } else {
                    v.handle_event(RdpEvent::Disconnected, window, cx);
                }
                assert_eq!(v.status_details(), v.target());
                assert!(v.can_retry_now());
            });
        }
    }

    #[cfg(not(windows))]
    #[gpui::test]
    #[cfg(feature = "rdp-enterprise")]
    fn multiparty_viewers_do_not_send_input_while_waiting_or_paused(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                assert!(view.input_enabled());
                let mut status = rustrdp::multiparty::Status {
                    joined: true,
                    view: true,
                    participants: 2,
                    ..Default::default()
                };
                view.handle_event(RdpEvent::Sharing(status), window, cx);
                assert!(!view.input_enabled());
                status.interactive = true;
                view.handle_event(RdpEvent::Sharing(status), window, cx);
                assert!(view.input_enabled());
                status.paused = true;
                view.handle_event(RdpEvent::Sharing(status), window, cx);
                assert!(!view.input_enabled());
            })
        });
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn winlogon_dialog_can_clear_without_clearing_other_errors(app: &mut gpui::TestAppContext) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.handle_event(
                    RdpEvent::Logon(Some(rustrdp::LogonNotification::Busy(42))),
                    window,
                    cx,
                );
                assert!(view.logon.as_ref().unwrap().render().contains("42"));
                view.error = Some(Message::new(i18n_key::RDP_LOCAL_MONITORS_UNAVAILABLE));
                view.handle_event(RdpEvent::Logon(None), window, cx);
                assert!(view.logon.is_none() && view.error.is_some());
                assert!(view.state == State::Connected);
            });
        });
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn reactivated_desktop_keeps_current_modifiers_and_discards_old_key_presses(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        view.update(&mut cx.cx, |view, _| {
            view.control = control::KeyboardControl::Limited(Message::new(
                i18n_key::RDP_THE_DESKTOP_DID_NOT_GRANT_EXCLUSIVE_KEYBOARD_CONTROL,
            ));
        });
        cx.simulate_modifiers_change(Modifiers::control());
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("ctrl-a").unwrap(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                assert!(view.pressed_keys.contains(&0x1e));
                view.handle_event(RdpEvent::KeyboardSyncRequired, window, cx);
                assert_eq!(view.pressed_keys, BTreeSet::from([0x1d]));
            })
        });
        cx.simulate_modifiers_change(Modifiers::default());
        cx.update(|_, cx| assert!(view.read(cx).pressed_keys.is_empty()));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn switching_tabs_during_copy_only_badges_the_desktop_on_a_real_disconnect(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|_, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("host".into()));
            view.update(cx, |view, _| {
                view.control = control::KeyboardControl::LocalShortcuts;
            });
        });
        cx.simulate_keystrokes("ctrl-c");
        view.update_in(cx, |view, window, cx| {
            assert!(view.clipboard.awaiting_copy_offer());
            let revision = view.clipboard.revision();
            view.set_visible(false, cx);
            assert!(!view.has_unread());
            for event in [
                RdpClipboardEvent::Offer,
                RdpClipboardEvent::Text("remote".into()),
            ] {
                view.handle_event(RdpEvent::Clipboard { revision, event }, window, cx);
                assert!(!view.has_unread(), "late copy lit the inactive tab");
            }
            assert_eq!(view.read_clipboard(cx), Ok(Some("host".into())));
            view.handle_event(RdpEvent::Failed(RdpError::Timeout), window, cx);
            assert!(view.has_unread() && view.connection_failed());
        });
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn switching_tabs_during_copy_does_not_badge_a_declined_file_offer(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::test_support::{connected_desktop, file_offer};
        let (view, cx, _session) = connected_desktop(app);
        view.update_in(cx, |view, window, cx| {
            view.set_visible(false, cx);
            let revision = view.clipboard.revision();
            view.handle_event(file_offer(revision, 7), window, cx);
            assert!(!view.has_unread() && view.active_transfer().is_none());
            view.handle_event(RdpEvent::RemoteFilesCancelled { offer_id: 7 }, window, cx);
            assert!(
                !view.has_unread(),
                "file offer cleanup lit the inactive tab"
            );
            for late in [
                RdpEvent::RemoteFilesProgress {
                    offer_id: 7,
                    bytes_received: 1,
                    total_bytes: 2,
                },
                RdpEvent::RemoteFilesReady {
                    offer_id: 7,
                    directory: std::sync::Arc::new(tempfile::tempdir().unwrap()),
                    paths: Vec::new(),
                },
                RdpEvent::RemoteFilesFailed {
                    offer_id: 7,
                    error: RdpError::ClipboardUnavailable,
                },
            ] {
                view.handle_event(late, window, cx);
                assert!(!view.has_unread(), "stale transfer lit the inactive tab");
            }
            view.handle_event(
                RdpEvent::Clipboard {
                    revision,
                    event: RdpClipboardEvent::Rejected(RdpError::ClipboardUnavailable),
                },
                window,
                cx,
            );
            assert!(view.has_unread());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn menu_copy_during_a_remote_copy_never_publishes_the_previous_selection(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|window, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("host text".into()));
            view.update(cx, |view, cx| {
                let previous = view.clipboard.revision();
                view.clipboard
                    .receive(previous, RdpClipboardEvent::Text("old selection".into()));
                assert!(view.start_remote_copy(cx));
                view.handle_event(
                    RdpEvent::Clipboard {
                        revision: previous,
                        event: RdpClipboardEvent::Text("delayed old reply".into()),
                    },
                    window,
                    cx,
                );
                view.copy_clipboard(cx);
                assert_eq!(view.read_clipboard(cx), Ok(Some("host text".into())));
                let revision = view.clipboard.revision();
                for event in [
                    RdpClipboardEvent::Offer,
                    RdpClipboardEvent::Text("new selection".into()),
                ] {
                    view.handle_event(RdpEvent::Clipboard { revision, event }, window, cx);
                }
                assert_eq!(view.read_clipboard(cx), Ok(Some("new selection".into())));
            });
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn terminal_copy_then_immediate_shift_paste_preserves_the_remote_selection(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|_, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("previous host text".into()));
            view.update(cx, |view, _| {
                view.control = control::KeyboardControl::Limited(Message::new(
                    i18n_key::RDP_THE_DESKTOP_DID_NOT_GRANT_EXCLUSIVE_KEYBOARD_CONTROL,
                ));
            });
        });
        let desktop = cx.update(|_, cx| view.read(cx).bounds.unwrap().center());
        cx.simulate_mouse_down(desktop, gpui::MouseButton::Left, Modifiers::default());
        cx.simulate_keystrokes("ctrl-shift-c");
        let revision = cx.update(|_, cx| view.read(cx).clipboard.revision());
        cx.simulate_keystrokes("ctrl-shift-v");
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                assert!(
                    view.clipboard.awaiting_copy_offer(),
                    "pasting in the terminal must preserve the outstanding remote copy"
                );
                assert!(
                    view.pressed_buttons.contains(&RdpMouseButton::Left),
                    "a paste must not release a mouse button held on the remote desktop"
                );
                for event in [
                    RdpClipboardEvent::Offer,
                    RdpClipboardEvent::Text("selected in the terminal".into()),
                ] {
                    view.handle_event(RdpEvent::Clipboard { revision, event }, window, cx);
                }
                assert_eq!(
                    view.read_clipboard(cx),
                    Ok(Some("selected in the terminal".into()))
                );
            });
        });
        cx.simulate_mouse_up(desktop, gpui::MouseButton::Left, Modifiers::default());
        cx.update(|_, cx| assert!(view.read(cx).pressed_buttons.is_empty()));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn repeated_host_text_pastes_wait_for_a_single_publication(app: &mut gpui::TestAppContext) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|_, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("host text".into()));
            view.update(cx, |view, _| {
                view.control = control::KeyboardControl::Limited(Message::new(
                    i18n_key::RDP_THE_DESKTOP_DID_NOT_GRANT_EXCLUSIVE_KEYBOARD_CONTROL,
                ));
            });
        });
        let hold = |cx: &mut gpui::VisualTestContext, shortcut| {
            let keystroke = gpui::Keystroke::parse(shortcut).unwrap();
            for is_held in [false, true, true] {
                cx.simulate_event(gpui::KeyDownEvent {
                    keystroke: keystroke.clone(),
                    is_held,
                    prefer_character_input: false,
                });
            }
            cx.simulate_event(gpui::KeyUpEvent { keystroke });
        };
        hold(cx, "ctrl-v");
        let first = cx.update(|_, cx| view.read(cx).clipboard.revision());
        hold(cx, "ctrl-v");
        hold(cx, "ctrl-shift-v");
        hold(cx, "shift-insert");
        cx.update(|_, cx| {
            assert_eq!(
                view.read(cx).clipboard.revision(),
                first,
                "repeating a paste must not replace the host clipboard offer awaiting confirmation"
            );
        });
        let confirmed = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| view.update(cx, |view, cx| view.confirmed_pastes(window, cx)))
        };
        assert_eq!(
            confirmed(cx),
            [
                RdpPasteShortcut::CtrlV,
                RdpPasteShortcut::CtrlShiftV,
                RdpPasteShortcut::ShiftInsert,
            ],
            "only distinct presses after the first paste should be replayed"
        );
        assert!(confirmed(cx).is_empty());

        cx.simulate_keystrokes("ctrl-v ctrl-v");
        cx.update(|_, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("new host text".into()))
        });
        assert!(
            confirmed(cx).is_empty(),
            "the host clipboard changed before confirmation"
        );
        cx.simulate_keystrokes("ctrl-v ctrl-v a");
        assert!(
            confirmed(cx).is_empty(),
            "typing supersedes an unconfirmed host paste"
        );
        cx.simulate_keystrokes("ctrl-v ctrl-v");
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.handle_event(
                    RdpEvent::Clipboard {
                        revision: view.clipboard.revision(),
                        event: RdpClipboardEvent::PasteCancelled,
                    },
                    window,
                    cx,
                );
            })
        });
        assert!(confirmed(cx).is_empty());
        cx.simulate_keystrokes("ctrl-v ctrl-v");
        cx.deactivate_window();
        assert!(
            confirmed(cx).is_empty(),
            "never deliver the remaining gestures after focus loss"
        );
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn disabled_clipboard_forwards_copy_and_paste_keys_without_publishing_host_data(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        let revision = cx.update(|_, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("host only".into()));
            view.update(cx, |view, _| {
                view.config.clipboard = false;
                view.control = control::KeyboardControl::Limited(Message::new(
                    i18n_key::RDP_THE_DESKTOP_DID_NOT_GRANT_EXCLUSIVE_KEYBOARD_CONTROL,
                ));
                view.clipboard.revision()
            })
        });
        for (shortcut, scancode) in [
            ("ctrl-c", 0x2e),
            ("ctrl-shift-c", 0x2e),
            ("ctrl-insert", 0xe052),
            ("ctrl-v", 0x2f),
            ("ctrl-shift-v", 0x2f),
            ("shift-insert", 0xe052),
        ] {
            let keystroke = gpui::Keystroke::parse(shortcut).unwrap();
            let modifiers = keystroke.modifiers;
            cx.simulate_event(gpui::KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            cx.update(|_, cx| {
                let view = view.read(cx);
                assert!(view.pressed_keys.contains(&scancode), "{shortcut}");
                assert_eq!(view.pressed_keys.contains(&0x1d), modifiers.control);
                assert_eq!(view.pressed_keys.contains(&0x2a), modifiers.shift);
                assert_eq!(view.clipboard.revision(), revision);
                assert!(view.file_clipboard_read.is_none());
                assert!(!view.clipboard.has_export());
            });
            cx.simulate_event(gpui::KeyUpEvent { keystroke });
            cx.simulate_modifiers_change(Modifiers::default());
            cx.update(|_, cx| assert!(view.read(cx).pressed_keys.is_empty()));
        }
        cx.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("host only")
            );
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn pasting_in_the_remote_desktop_keeps_virtual_files_available_until_revoked(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.clipboard.capture_export(Ok(None), None);
                view.file_export_snapshot =
                    Some(cx.background_executor().spawn(std::future::pending()));
                view.handle_event(
                    super::super::test_support::file_offer(view.clipboard.revision(), 7),
                    window,
                    cx,
                );
                assert!(view.transfer_activity().is_some());
                view.handle_event(
                    RdpEvent::RemoteFilesProgress {
                        offer_id: 7,
                        bytes_received: 3 << 30,
                        total_bytes: (7 << 30) + 123,
                    },
                    window,
                    cx,
                );
                assert_eq!(
                    view.transfer_activity().unwrap().metric.as_deref(),
                    Some("42%")
                );
                let (readers, stream) = watch::channel(0);
                view.incoming_files.as_mut().unwrap().mark_virtual(stream);
                assert!(view.transfer_activity().is_none());
                assert!(view.active_transfer().is_none());
                readers.send_replace(1);
                assert!(view.transfer_activity().is_some());
                assert!(matches!(
                    view.active_transfer(),
                    Some((_, Direction::Download))
                ));
                readers.send_replace(0);
                assert!(view.active_transfer().is_none());
                view.clipboard
                    .remote_files(tokio_util::sync::CancellationToken::new());
                view.start_clipboard_action(Some(RdpPasteShortcut::CtrlV), window, cx);
                assert!(
                    view.incoming_files.is_some(),
                    "remote paste must keep the local offer readable"
                );
                view.handle_event(RdpEvent::RemoteFilesCancelled { offer_id: 6 }, window, cx);
                assert!(view.incoming_files.is_some());
                view.handle_event(RdpEvent::RemoteFilesCancelled { offer_id: 7 }, window, cx);
                assert!(view.incoming_files.is_none());
                assert!(view.clipboard.feedback.is_none());
            });
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn plain_text_without_a_bridge_keeps_the_copy_time_guard(app: &mut gpui::TestAppContext) {
        use super::super::file_clipboard::export::ExportError;
        for (error, newer, expected) in [
            (ExportError::Unavailable, false, "remote"),
            (ExportError::Failed, false, "remote"),
            (ExportError::Unavailable, true, "new host copy"),
            (ExportError::Changed, false, "old host copy"),
        ] {
            let (view, cx, _session) = super::super::test_support::connected_desktop(app);
            cx.update(|_, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string("old host copy".into()));
                view.update(cx, |view, cx| {
                    let revision = view.clipboard.revision();
                    view.clipboard.capture_export(view.read_clipboard(cx), None);
                    view.clipboard
                        .receive(revision, RdpClipboardEvent::Text("remote".into()));
                    view.file_export_snapshot = Some(gpui::Task::ready(Err(error)));
                    let copy = view.clipboard.native_copy(None, false, "Wayland").unwrap();
                    view.publish_remote_content(revision, copy, cx);
                });
                if newer {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string("new host copy".into()));
                }
            });
            cx.run_until_parked();
            cx.update(|_, cx| {
                assert_eq!(view.read(cx).read_clipboard(cx), Ok(Some(expected.into())))
            });
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn a_terminal_copy_finishes_on_the_native_clipboard_after_switching_windows(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|_, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("previous host text".into()));
            view.update(cx, |view, _| {
                view.control = control::KeyboardControl::Limited(Message::new(
                    i18n_key::RDP_THE_DESKTOP_DID_NOT_GRANT_EXCLUSIVE_KEYBOARD_CONTROL,
                ));
            });
        });
        cx.simulate_keystrokes("ctrl-shift-c");
        cx.update(|_, cx| {
            view.update(cx, |view, cx| {
                // Model a Win32 copy-time sequence and keep the native write
                // pending without changing the machine's actual clipboard.
                view.clipboard.remember_native_copy(Some(41));
                view.file_export_snapshot =
                    Some(cx.background_executor().spawn(std::future::pending()));
            });
        });
        cx.deactivate_window();
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                assert!(!window.is_window_active());
                assert!(view.focus.is_focused(window));
                let revision = view.clipboard.revision();
                for event in [
                    RdpClipboardEvent::Offer,
                    RdpClipboardEvent::Text("copied from the terminal".into()),
                ] {
                    view.handle_event(RdpEvent::Clipboard { revision, event }, window, cx);
                }
                assert!(view.content_publication.is_some(), "the native clipboard must receive the pending text while the host application is active");
                view.set_visible(false, cx);
                assert!(view.content_publication.is_none());
                view.set_visible(true, cx);
                for event in [
                    RdpClipboardEvent::Offer,
                    RdpClipboardEvent::Text("unsolicited background change".into()),
                ] {
                    view.handle_event(RdpEvent::Clipboard { revision, event }, window, cx);
                }
                assert!(!view.clipboard.export_ready());
                assert!(view.content_publication.is_none());
            });
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn a_late_clipboard_response_cannot_claim_the_next_copy_after_switching_to_explorer(
        app: &mut gpui::TestAppContext,
    ) {
        // GPUI's simulate_keystrokes sends only key-down. These are separate
        // copies, so release C between them even if Ctrl stays pressed.
        let copy = |cx: &mut gpui::VisualTestContext| {
            cx.simulate_keystrokes("ctrl-c");
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse("ctrl-c").unwrap(),
            });
        };
        for previous_was_text in [true, false] {
            let (view, cx, _session) = super::super::test_support::connected_desktop(app);
            view.update(&mut cx.cx, |view, _| {
                view.control = control::KeyboardControl::Limited(Message::new(
                    i18n_key::RDP_THE_DESKTOP_DID_NOT_GRANT_EXCLUSIVE_KEYBOARD_CONTROL,
                ));
            });
            copy(cx);
            let first = view.read_with(cx, |view, _| view.clipboard.revision());
            cx.update(|window, cx| {
                view.update(cx, |view, cx| {
                    view.handle_event(
                        RdpEvent::Clipboard {
                            revision: view.clipboard.revision(),
                            event: RdpClipboardEvent::Offer,
                        },
                        window,
                        cx,
                    );
                })
            });
            copy(cx);
            cx.deactivate_window();
            cx.update(|window, cx| {
                view.update(cx, |view, cx| {
                    let revision = view.clipboard.revision();
                    assert_ne!(revision, first);
                    assert!(view.clipboard.awaiting_copy_offer());
                    // A response to the previous copy can arrive after the worker saw
                    // the next keypress, carrying the new local revision.
                    let files =
                        |offer_id| super::super::test_support::file_offer(revision, offer_id);
                    let previous = if previous_was_text {
                        RdpEvent::Clipboard {
                            revision,
                            event: RdpClipboardEvent::Text("previous".into()),
                        }
                    } else {
                        files(7)
                    };
                    view.handle_event(previous, window, cx);
                    assert!(view.active_transfer().is_none());
                    assert!(view.file_export_snapshot.is_some());
                    view.handle_event(
                        RdpEvent::Clipboard {
                            revision,
                            event: RdpClipboardEvent::Offer,
                        },
                        window,
                        cx,
                    );
                    view.handle_event(files(8), window, cx);
                    assert_eq!(view.incoming_files.as_ref().unwrap().offer_id, 8);
                })
            });
        }
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn a_redirected_desktop_counts_new_paints_when_the_first_texture_matches_the_preview(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, session) = super::super::test_support::connected_desktop(app);
        view.update(&mut cx.cx, |view, _| view.zoom = Zoom::Actual);
        let fps = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| {
                view.read(cx)
                    .cadence
                    .read(cx.background_executor().now(), None, None)
                    .fps
            })
        };
        session.paint_frame(&view, cx, 95, 10);
        session.frames.send_replace(None);
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.handle_event(RdpEvent::Connecting, window, cx);
                view.handle_event(RdpEvent::Connected, window, cx);
            })
        });
        cx.run_until_parked();
        assert_eq!(fps(cx), None, "the previous desktop is only a preview");
        session.paint_frame(&view, cx, 1, 10);
        session.paint_frame(&view, cx, 2, 30);
        assert_eq!(fps(cx), Some(2));
    }

    #[test]
    fn tunnel_network_loss_can_reconnect_but_login_and_trust_failures_cannot() {
        use rustterm::rdp::{ConnectionFailure, ConnectionStage, RdpError};
        use rustterm::session::FailureKind;
        for failure in [
            ConnectionFailure::Closed,
            ConnectionFailure::Reset,
            ConnectionFailure::TimedOut,
        ] {
            let error = RdpError::Network {
                stage: ConnectionStage::SshTunnel,
                failure,
            };
            assert_eq!(ReconnectPolicy::after(&error), ReconnectPolicy::Automatic);
        }
        for kind in [
            FailureKind::Authentication,
            FailureKind::HostKeyRejected,
            FailureKind::HostKeyMismatch,
        ] {
            let error = RdpError::Ssh {
                kind,
                message: String::new(),
            };
            assert_eq!(ReconnectPolicy::after(&error), ReconnectPolicy::Manual);
        }
    }

    #[test]
    fn manual_reconnect_requests_a_fresh_password_after_a_rejected_logon() {
        use rustterm::{config::CredentialRef, rdp::RdpError};
        use sspi::credssp::NStatusCode;
        let saved = RdpConfig {
            credential: Some(CredentialRef::new()),
            ..RdpConfig::default()
        };
        let changed = RdpConfig {
            credential: Some(CredentialRef::new()),
            ..saved.clone()
        };
        for status in [NStatusCode::LOGON_FAILURE, NStatusCode::WRONG_PASSWORD] {
            let retry = ReconnectPolicy::after(&RdpError::CredSspStatus(status));
            assert!(retry.prompts_for_password(&saved, &saved));
            assert!(!retry.prompts_for_password(&saved, &changed));
        }
        for error in [
            RdpError::CredSspNegotiation(NStatusCode::LOGON_FAILURE),
            RdpError::AuthorizationDenied,
            RdpError::CredSspStatus(NStatusCode::ACCOUNT_LOCKED_OUT),
        ] {
            assert_eq!(ReconnectPolicy::after(&error), ReconnectPolicy::Manual);
        }
        assert_eq!(
            ReconnectPolicy::after(&RdpError::Timeout),
            ReconnectPolicy::Automatic
        );
    }

    #[test]
    fn initial_handshake_uses_the_available_pane_and_keeps_saved_preferences() {
        let saved = RdpConfig::default();
        let before = saved.clone();
        let config = connection_config(&saved, (1441., 900. + ui::PANE_HEADER_HEIGHT), 1.25);
        assert_eq!((config.width, config.height), (1800, 1125));
        assert_eq!(config.desktop_scale, Some(125));
        assert_eq!(saved, before);
    }

    #[test]
    fn initial_and_dynamic_desktops_keep_the_viewport_aspect_at_size_limits() {
        let saved = RdpConfig::default();
        let current = RdpDesktopLayout {
            size: (saved.width, saved.height),
            desktop_scale: 100,
        };
        for (width, height, device_scale, expected) in [
            (2560., 720., 2., (5120, 1440)),
            (2560., 1440., 2., (5120, 2880)),
            (1440., 2560., 2., (2880, 5120)),
            (7680., 4320., 1., (7680, 4320)),
            (12800., 6400., 1., (8192, 4096)),
            (8000., 8000., 1., (5792, 5793)),
            (2160., 3840., 1., (2160, 3840)),
            (1080., 1920., 2., (2160, 3840)),
            (720., 1600., 2., (1440, 3200)),
            (1440., 3200., 2., (2880, 6400)),
            (200., 150., 1., (320, 240)),
        ] {
            let pane = (width, height + ui::PANE_HEADER_HEIGHT);
            let initial = connection_config(&saved, pane, device_scale);
            assert_eq!((initial.width, initial.height), expected);
            let layout = resize_request(pane, device_scale, None, Some(current)).unwrap();
            assert_eq!(layout.size, expected);
            assert_eq!(Some(layout.desktop_scale), initial.desktop_scale);
            assert_eq!(resize_request(pane, device_scale, None, Some(layout)), None);
        }
    }

    #[test]
    fn fixed_remote_app_and_multi_monitor_connections_keep_their_initial_size() {
        let fixed = RdpConfig {
            width: 1920,
            height: 1080,
            dynamic_resolution: false,
            ..Default::default()
        };
        let multi = RdpConfig {
            monitor_count: 2,
            dynamic_resolution: true,
            ..fixed.clone()
        };
        let application = RdpConfig {
            dynamic_resolution: true,
            remote_app: Some(rustterm::config::RdpRemoteApp {
                program: "||notepad".into(),
                ..Default::default()
            }),
            ..fixed.clone()
        };
        for saved in [fixed, multi, application] {
            let config = connection_config(&saved, (800., 600.), 2.);
            assert_eq!((config.width, config.height), (1920, 1080));
        }
    }

    #[test]
    fn unmeasured_panes_keep_the_fallback_and_explicit_desktop_scale() {
        let saved = RdpConfig {
            desktop_scale: Some(100),
            ..Default::default()
        };
        for layout in [(0., 0.), (800., ui::PANE_HEADER_HEIGHT)] {
            let config = connection_config(&saved, layout, 2.);
            assert_eq!((config.width, config.height), (saved.width, saved.height));
            assert_eq!(config.desktop_scale, Some(100));
        }
    }
}
