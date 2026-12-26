//! Live MS-RDPEDISP changes. Keep the current desktop visible until the
//! server supplies the new framebuffer. Never rewrite a saved screen selection.
use super::*;
use rustterm::rdp::monitors::{self, PhysicalLayout, Snapshot};
use std::time::Duration;

#[derive(Default)]
pub(super) struct LiveDisplays {
    pub(super) ready: bool,
    pub(super) refresh_ready: bool,
    pub(super) first_frame: FirstFrame,
    single_window: bool,
    watch: Option<Task<()>>,
    pending: Option<Pending>,
    viewport: LastResize,
    debounce: Option<Task<()>>,
    response: Option<Task<()>>,
}

#[derive(Default)]
pub(super) enum FirstFrame {
    #[default]
    Idle,
    Waiting {
        _timer: Task<()>,
    },
    Delayed,
}

struct Pending {
    local: Option<Arc<PhysicalLayout>>,
    expected: Vec<[i32; 4]>,
    geometry_matches: bool,
    desktop: RdpDesktopLayout,
    submitted: bool,
    _timeout: Task<()>,
}

impl LiveDisplays {
    pub(super) fn cancel_debounce(&mut self) {
        self.debounce = None;
    }

    pub(super) fn reset_viewport(&mut self, state: LastResize) {
        self.cancel_debounce();
        self.response = None;
        self.viewport = state;
    }

    pub(super) fn observed(&mut self, size: (u16, u16)) {
        self.viewport.observed(size);
        if matches!(self.viewport, LastResize::Settled) {
            self.response = None;
        }
    }

    pub(super) fn switching(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn submitted(&mut self) {
        if let Some(pending) = &mut self.pending {
            pending.submitted = true;
        }
    }
}

fn same_layout(local: &[[i32; 4]], remote: &[[i32; 4]]) -> bool {
    // The primary must match. The server can reorder the secondary displays.
    local.len() == remote.len()
        && local.first() == remote.first()
        && local.iter().all(|rect| remote.contains(rect))
}

impl RdpView {
    pub(super) fn wait_for_first_frame(&mut self, cx: &mut Context<Self>) {
        if !self.has_desktop() || self.has_live_desktop() {
            return;
        }
        // Only a new connection starts this timer. Idle desktops never rearm it.
        let delay = cx.background_executor().timer(Duration::from_secs(3));
        self.displays.first_frame = FirstFrame::Waiting {
            _timer: cx.spawn(async move |this, cx| {
                delay.await;
                let _ = this.update(cx, |view, cx| {
                    view.displays.first_frame = FirstFrame::Delayed;
                    cx.notify();
                });
            }),
        };
    }

    pub(super) fn can_refresh_desktop(&self) -> bool {
        self.state == State::Connected && self.displays.refresh_ready
    }

    pub(super) fn request_desktop_refresh(&mut self, cx: &mut Context<Self>) {
        if self.can_refresh_desktop() {
            self.send(RdpCommand::RefreshDesktop, cx);
        }
    }

    pub(super) fn sync_window_scale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A display switch and its new bounds can arrive in either order.
        // Refresh-rate-only changes must not restart a pending resize.
        let scale = window.scale_factor();
        if self.device_scale != scale {
            self.device_scale = scale;
            self.request_resize(cx);
            cx.notify();
        }
    }

    pub(super) fn request_resize(&mut self, cx: &mut Context<Self>) {
        // Returning to the last sent size must also cancel an intermediate size
        // still waiting in the debounce timer.
        self.displays.debounce = None;
        if self.zoom != Zoom::Dynamic
            || !self.follows_window()
            || self.displays.switching()
            || self.state != State::Connected
            || !self.surface_visible()
        {
            return;
        }
        let current = self
            .displays
            .viewport
            .current(self.desktop_size, self.desktop_scale);
        let Some(requested) = resize_request(
            self.connection_layout(),
            self.device_scale,
            self.config.desktop_scale,
            current,
        ) else {
            return;
        };
        // Replace a pending resize instead of queueing every pixel of a drag.
        // This timer exists only while the viewport is actually changing.
        self.displays.debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(120))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.displays.cancel_debounce();
                if this.surface_visible()
                    && this.zoom == Zoom::Dynamic
                    && this.state == State::Connected
                    && this.send(RdpCommand::SetDesktopLayout(requested), cx)
                {
                    this.displays.response = None;
                    this.displays
                        .viewport
                        .queued(requested.size, this.desktop_size);
                    this.desktop_scale = requested.desktop_scale;
                }
                cx.notify();
            });
        }));
    }

    // A queued request can remain in rustrdp until capabilities are received
    // or extended. Only a write receipt for this exact layout starts the timer.
    pub(super) fn viewport_sent(&mut self, layout: RdpDesktopLayout, cx: &mut Context<Self>) {
        if !matches!(self.displays.viewport, LastResize::Pending(size, ResizePhase::Queued | ResizePhase::Limited)
            if size == layout.size && self.desktop_scale == layout.desktop_scale)
        {
            return;
        }
        self.displays.viewport = LastResize::Pending(layout.size, ResizePhase::Sent);
        self.window_state.record_values(
            "rdp-resize-requested",
            [
                self.index as u64,
                u64::from(layout.size.0),
                u64::from(layout.size.1),
            ],
        );
        let timeout = Duration::from_secs(self.config.timeout_secs);
        self.displays.response = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(timeout).await;
            let _ = this.update(cx, |view, cx| {
                view.unmatched_viewport(layout, ResizePhase::TimedOut);
                cx.notify();
            });
        }));
    }

    pub(super) fn unmatched_viewport(&mut self, layout: RdpDesktopLayout, phase: ResizePhase) {
        if !matches!(self.displays.viewport, LastResize::Pending(size, _)
            if size == layout.size && self.desktop_scale == layout.desktop_scale)
        {
            return;
        }
        self.displays.viewport = LastResize::Pending(layout.size, phase);
        self.displays.response = None;
        self.displays.observed(self.desktop_size);
    }

    fn viewport_phase(&self) -> Option<ResizePhase> {
        if self.zoom == Zoom::Dynamic
            && self.follows_window()
            && self.state == State::Connected
            && !self.displays.switching()
            && self.displays.debounce.is_none()
            && let LastResize::Pending(target, phase) = self.displays.viewport
            && target != self.desktop_size
        {
            Some(phase)
        } else {
            None
        }
    }

    pub(super) fn can_retry_viewport(&self) -> bool {
        self.displays.ready && matches!(self.viewport_phase(), Some(ResizePhase::TimedOut))
    }

    pub(super) fn using_local_scaling(&self) -> bool {
        self.viewport_phase().is_some_and(|phase| {
            !self.displays.ready || matches!(phase, ResizePhase::TimedOut | ResizePhase::Limited)
        })
    }

    pub(super) fn display_status(&self) -> Option<&'static str> {
        if let Some(pending) = &self.displays.pending {
            return Some(if pending.submitted {
                i18n_key::RDP_DISPLAY_WAITING
            } else {
                i18n_key::RDP_DISPLAY_ADJUSTING
            });
        }
        if self.zoom != Zoom::Dynamic || !self.follows_window() || self.state != State::Connected {
            return None;
        }
        if self.displays.debounce.is_some() {
            return Some(i18n_key::RDP_DISPLAY_ADJUSTING);
        }
        Some(match self.viewport_phase() {
            Some(_) if !self.displays.ready => i18n_key::RDP_DISPLAY_LOCAL_SCALING,
            Some(ResizePhase::Queued) => i18n_key::RDP_DISPLAY_ADJUSTING,
            Some(ResizePhase::Sent) => i18n_key::RDP_DISPLAY_WAITING,
            Some(ResizePhase::Limited) => i18n_key::RDP_DISPLAY_LIMITED,
            Some(ResizePhase::TimedOut) => i18n_key::RDP_DISPLAY_UNANSWERED,
            None => i18n_key::RDP_DISPLAY_MATCHED,
        })
    }

    pub(super) fn follows_window(&self) -> bool {
        self.physical_layout.is_none()
            && (self.displays.single_window || self.config.supports_window_resize())
    }

    pub(super) fn sync_monitor_watch(&mut self, cx: &mut Context<Self>) {
        self.displays.watch = None;
        if self.physical_layout.is_some() && !self.displays.switching() {
            self.select_local_displays(cx);
        }
    }

    pub(super) fn select_local_displays(&mut self, cx: &mut Context<Self>) {
        if !self.can_watch_displays() {
            return;
        }
        let mut changes = self.window_state.visibility.subscribe_displays();
        let topology = self.window_state.visibility.observe_topology(cx);
        let selected = self.config.local_monitors.clone().unwrap_or_default();
        self.displays.watch = Some(cx.spawn(async move |this, cx| {
            let _topology = topology;
            loop {
                let snapshot = cx
                    .background_executor()
                    .spawn(async { Snapshot::capture() })
                    .await;
                let result = PhysicalLayout::connected(&snapshot.displays, &selected);
                let watching = this.update(cx, |this, cx| {
                    if !this.can_watch_displays() {
                        return false;
                    }
                    match result {
                        Ok(layout) if this.physical_layout.as_deref() != Some(&layout) => {
                            this.request_local_layout(Arc::new(layout), cx);
                        }
                        Ok(_) if this.notice == Some(i18n_key::RDP_LOCAL_MONITORS_UNAVAILABLE) => {
                            this.notice = None;
                            cx.notify();
                        }
                        Err(_) => {
                            this.notice = Some(i18n_key::RDP_LOCAL_MONITORS_UNAVAILABLE);
                            cx.notify();
                        }
                        _ => {}
                    }
                    this.physical_layout.is_some() || this.displays.switching()
                });
                if watching.ok() != Some(true) || !snapshot.changed(&mut changes).await {
                    break;
                }
                // Docks often announce several outputs during one reconfiguration.
                cx.background_executor()
                    .timer(Duration::from_millis(180))
                    .await;
                changes.borrow_and_update();
            }
        }));
    }

    fn can_watch_displays(&self) -> bool {
        self.displays.ready
            && !self.displays.switching()
            && self.state == State::Connected
            && self.surface_visible()
            && !self.window_state.is_locked()
            && !self.closed
    }

    pub(super) fn request_local_layout(
        &mut self,
        layout: Arc<PhysicalLayout>,
        cx: &mut Context<Self>,
    ) {
        // The server only knows primary-relative monitor rectangles. Moving
        // the entire span or replacing a connector can be a local-only change.
        if let Some(current) = &self.physical_layout
            && current.monitors() == layout.monitors()
        {
            #[cfg(target_os = "linux")]
            self.clear_monitor_windows();
            self.physical_layout = Some(layout);
            if self.notice == Some(i18n_key::RDP_LOCAL_MONITORS_UNAVAILABLE) {
                self.notice = None;
            }
            cx.emit(PaneEvent::Activity);
            cx.notify();
            return;
        }
        let desktop = RdpDesktopLayout {
            size: layout.size(),
            desktop_scale: layout.primary_scale(),
        };
        self.submit_layout(layout.monitors().to_vec(), desktop, Some(layout), cx);
    }

    pub(super) fn request_window_layout(&mut self, cx: &mut Context<Self>) {
        let Some(mut desktop) = resize_request(
            self.connection_layout(),
            self.device_scale,
            self.config.desktop_scale,
            None,
        ) else {
            return;
        };
        if self.fullscreen
            && let Some(layout) = &self.physical_layout
            && let Some(primary) = layout.monitors().first()
        {
            // The fullscreen HWND may currently span several screens.
            desktop.size = (primary.width, primary.height);
            desktop.desktop_scale = self.config.desktop_scale.unwrap_or(primary.scale);
        }
        let (w, h) = desktop.size;
        self.submit_layout(
            monitors::virtual_layout(1, w, h, desktop.desktop_scale),
            desktop,
            None,
            cx,
        );
    }

    pub(super) fn request_virtual_layout(&mut self, cx: &mut Context<Self>) {
        let Some(size) = self.config.desktop_size() else {
            self.notice = Some(i18n_key::RDP_DESKTOP_LAYOUT_LIMITS);
            cx.notify();
            return;
        };
        if self.notice == Some(i18n_key::RDP_DESKTOP_LAYOUT_LIMITS) {
            self.notice = None;
        }
        let (count, w, h) = (
            self.config.monitor_count,
            self.config.width,
            self.config.height,
        );
        let scale = resolved_desktop_scale(self.config.desktop_scale, self.device_scale);
        let desktop = RdpDesktopLayout {
            size,
            desktop_scale: scale,
        };
        self.submit_layout(
            monitors::virtual_layout(count, w, h, scale),
            desktop,
            None,
            cx,
        );
    }

    fn submit_layout(
        &mut self,
        monitors: Vec<rustrdp::Monitor>,
        desktop: RdpDesktopLayout,
        local: Option<Arc<PhysicalLayout>>,
        cx: &mut Context<Self>,
    ) {
        let expected: Vec<_> = if let Some(layout) = &local {
            layout.client_rects().collect()
        } else {
            monitors
                .iter()
                .map(|m| [m.left, 0, m.left + i32::from(m.width), i32::from(m.height)])
                .collect()
        };
        // A different-sized framebuffer can confirm a resize on servers
        // that omit the optional monitor definitions. For a rearrangement
        // with identical bounds only a fresh layout report can distinguish it.
        let geometry_matches = self.desktop_size != desktop.size
            || match &self.physical_layout {
                Some(previous) => {
                    same_layout(&expected, &previous.client_rects().collect::<Vec<_>>())
                }
                None if self.follows_window() => expected.len() == 1,
                None => local.is_none() && expected.len() == usize::from(self.config.monitor_count),
            };
        if !self.displays.ready
            || self.displays.switching()
            || !self.send(RdpCommand::SetMonitorLayout(monitors), cx)
        {
            return;
        }
        self.displays.cancel_debounce();
        #[cfg(target_os = "linux")]
        self.clear_monitor_windows();
        let timeout = Duration::from_secs(self.config.timeout_secs);
        self.displays.pending = Some(Pending {
            local,
            desktop,
            expected,
            geometry_matches,
            submitted: false,
            _timeout: cx.spawn(async move |this, cx| {
                cx.background_executor().timer(timeout).await;
                let _ = this.update(cx, |this, cx| this.reject_monitor_layout(cx));
            }),
        });
        cx.notify();
    }

    pub(super) fn reject_monitor_layout(&mut self, cx: &mut Context<Self>) {
        if self.displays.pending.take().is_some() {
            if self.physical_layout.is_none() {
                self.displays.watch = None;
            }
            self.notice = Some(i18n_key::RDP_DISPLAY_LAYOUT_DECLINED);
            self.request_resize(cx);
            cx.notify();
        }
    }

    pub(super) fn observe_server_monitors(
        &mut self,
        rectangles: Vec<[i32; 4]>,
        cx: &mut Context<Self>,
    ) {
        if let Some(pending) = &mut self.displays.pending
            && pending.submitted
        {
            pending.geometry_matches = same_layout(&pending.expected, &rectangles);
            self.apply_monitor_layout(cx);
        }
    }

    pub(super) fn apply_monitor_layout(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = &self.displays.pending else {
            return;
        };
        if !pending.submitted
            || !pending.geometry_matches
            || self.desktop_size != pending.desktop.size
        {
            return;
        }
        let Some(pending) = self.displays.pending.take() else {
            return;
        };
        self.flush_pending_view(cx);
        self.desktop_scale = pending.desktop.desktop_scale;
        self.displays.single_window = pending.local.is_none() && pending.expected.len() == 1;
        self.physical_layout = pending.local;
        self.zoom = match (self.displays.single_window, self.zoom) {
            (true, _) => Zoom::Dynamic,
            (false, Zoom::Actual) => Zoom::Actual,
            _ => Zoom::Fit,
        };
        self.pan = ViewportPan::default();
        self.displays.reset_viewport(LastResize::Settled);
        if matches!(
            self.notice,
            Some(
                i18n_key::RDP_DISPLAY_LAYOUT_DECLINED
                    | i18n_key::RDP_DESKTOP_LAYOUT_LIMITS
                    | i18n_key::RDP_LOCAL_MONITORS_UNAVAILABLE
            )
        ) {
            self.notice = None;
        }
        self.sync_monitor_watch(cx);
        // Refresh the fullscreen host without persisting a temporary display change.
        cx.emit(PaneEvent::Activity);
        cx.notify();
        self.request_resize(cx);
    }
}

#[cfg(test)]
#[gpui::test]
fn minimized_desktop_waits_for_the_final_screen_scale_before_resizing(
    app: &mut gpui::TestAppContext,
) {
    let (desktop, cx, _session) = super::test_support::connected_desktop(app);
    let (visibility, initial_scale) = desktop.read_with(cx, |view, _| {
        (view.window_state.visibility.clone(), view.desktop_scale)
    });
    visibility.simulate_visibility(false);
    cx.run_until_parked();
    desktop.update(&mut cx.cx, |view, cx| {
        view.set_layout_size((960., 640. + ui::PANE_HEADER_HEIGHT), cx);
    });
    cx.simulate_scale_factor_change(1.25);
    cx.run_until_parked();
    cx.background_executor
        .advance_clock(Duration::from_millis(200));
    cx.run_until_parked();
    desktop.read_with(cx, |view, _| {
        assert_eq!(view.desktop_scale, initial_scale);
        assert!(matches!(view.displays.viewport, LastResize::Settled));
    });
    cx.simulate_scale_factor_change(1.5);
    visibility.simulate_visibility(true);
    cx.run_until_parked();
    cx.background_executor
        .advance_clock(Duration::from_millis(200));
    cx.run_until_parked();
    desktop.read_with(cx, |view, _| {
        assert_eq!(view.desktop_scale, 150);
        assert!(matches!(
            view.displays.viewport,
            LastResize::Pending((1440, 960), _)
        ));
    });
}

#[cfg(test)]
#[gpui::test]
fn translating_the_selected_display_moves_the_local_span_without_renegotiation(
    app: &mut gpui::TestAppContext,
) {
    let (desktop, cx, _session) = super::test_support::connected_desktop(app);
    let layout = |x| {
        let display = monitors::Display {
            id: "external".into(),
            name: "External".into(),
            primary: false,
            bounds: [x, 0, x + 1920, 1080],
            scale: 125,
            orientation: 0,
        };
        Arc::new(PhysicalLayout::resolve(&[display], &[]).unwrap())
    };
    desktop.update(&mut cx.cx, |view, cx| {
        view.displays.ready = true;
        view.physical_layout = Some(layout(1920));
        let moved = layout(-1920);
        view.request_local_layout(moved.clone(), cx);
        assert_eq!(view.physical_layout.as_ref(), Some(&moved));
        assert!(!view.displays.switching());
    });
}

#[cfg(test)]
#[gpui::test]
fn virtual_layout_switch_uses_the_same_frame_budget_as_connection_startup(
    app: &mut gpui::TestAppContext,
) {
    let (desktop, cx, _session) = super::test_support::connected_desktop(app);
    cx.update(|window, cx| {
        desktop.update(cx, |view, cx| {
            view.handle_event(RdpEvent::DisplayControlReady(true), window, cx);
            let before = view.desktop_size;
            view.config.monitor_count = 16;
            view.config.width = 1920;
            view.config.height = 1200;
            view.request_virtual_layout(cx);
            assert!(!view.displays.switching());
            assert_eq!(view.desktop_size, before);
            assert_eq!(view.notice, Some(i18n_key::RDP_DESKTOP_LAYOUT_LIMITS));

            view.config.height = 1080;
            view.request_virtual_layout(cx);
            let pending = view.displays.pending.as_ref().unwrap();
            assert_eq!(pending.expected.len(), 16);
            assert_eq!(pending.desktop.size, (30720, 1080));
            assert_eq!(view.desktop_size, before);
            assert_ne!(view.notice, Some(i18n_key::RDP_DESKTOP_LAYOUT_LIMITS));
        });
    });
}
