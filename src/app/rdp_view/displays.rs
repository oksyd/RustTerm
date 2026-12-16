//! Live MS-RDPEDISP changes. Keep the current desktop visible until the
//! server supplies the new framebuffer. Never rewrite a saved screen selection.
use super::*;
use rustterm::rdp::monitors::{self, PhysicalLayout, Snapshot};
use std::time::Duration;

#[derive(Default)]
pub(super) struct LiveDisplays {
    pub(super) ready: bool,
    pub(super) refresh_ready: bool,
    single_window: bool,
    watch: Option<Task<()>>,
    pending: Option<Pending>,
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
        let selected = self.config.local_monitors.clone().unwrap_or_default();
        self.displays.watch = Some(cx.spawn(async move |this, cx| {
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
                gpui::Timer::after(Duration::from_millis(180)).await;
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
        self.resize_task = None;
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
                gpui::Timer::after(timeout).await;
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
        self.desktop_scale = pending.desktop.desktop_scale;
        self.displays.single_window = pending.local.is_none() && pending.expected.len() == 1;
        self.physical_layout = pending.local;
        self.zoom = match (self.displays.single_window, self.zoom) {
            (true, _) => Zoom::Dynamic,
            (false, Zoom::Actual) => Zoom::Actual,
            _ => Zoom::Fit,
        };
        self.pan = (0., 0.);
        self.restore_pan = None;
        self.last_resize = LastResize::Settled;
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
