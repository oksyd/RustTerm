//! Wayland assigns fullscreen state per output. All surfaces here share the
//! desktop session, including its framebuffer, input sender and clipboard.
use super::{
    wayland_span::{AuxiliaryActivity, Span, SpanEvent, shared_receipt},
    *,
};
use anyhow::{Context as _, Result};
use std::{ops::ControlFlow, time::Duration};

#[derive(Default, PartialEq, Eq)]
pub(super) enum FullscreenTransition {
    #[default]
    Ready,
    Leaving,
    Minimized,
}

pub(super) struct Presentation {
    main: Option<(uuid::Uuid, [i32; 4])>,
    size: (u16, u16),
    auxiliary: Option<Auxiliary>,
    activity: AuxiliaryActivity,
}

struct Auxiliary {
    span: Span,
    presented: Option<rustrdp::FrameToken>,
    cursor_changed: watch::Sender<()>,
    _pump: Task<()>,
}

impl Presentation {
    pub(super) fn main_drag_position(&self, point: Point<Pixels>) -> Option<(u16, u16)> {
        let (_, remote) = self.main?;
        self.auxiliary.as_ref()?.span.main_drag_position(
            remote,
            [f32::from(point.x).into(), f32::from(point.y).into()],
        )
    }
}

impl RdpView {
    pub(super) fn monitor_region(&self) -> Option<[i32; 4]> {
        let presentation = self.monitor_windows.as_ref()?;
        (self.fullscreen && self.image_size == presentation.size)
            .then_some(presentation.main?)
            .map(|(_, rect)| rect)
    }

    pub(super) fn native_monitor_renders_desktop(&self) -> bool {
        self.monitor_windows
            .as_ref()
            .is_some_and(|presentation| presentation.main.is_none())
            && self.auxiliary_activity().visible()
    }

    pub(super) fn auxiliary_activity(&self) -> AuxiliaryActivity {
        if !self.visible || self.window_state.is_locked() {
            return AuxiliaryActivity::Hidden;
        }
        self.monitor_windows
            .as_ref()
            .map_or(AuxiliaryActivity::Hidden, |p| p.activity)
    }

    pub(super) fn auxiliary_keyboard_focused(&self) -> bool {
        matches!(self.auxiliary_activity(), AuxiliaryActivity::Focused(_))
    }

    pub(super) fn minimize_monitor_windows(&mut self, cx: &mut Context<Self>) {
        if self.monitor_windows.is_some() {
            self.clear_monitor_windows(cx);
            self.monitor_transition = FullscreenTransition::Minimized;
        }
    }

    pub(super) fn clear_monitor_windows(&mut self, cx: &mut Context<Self>) {
        self.monitor_transition = FullscreenTransition::Ready;
        let visible = self.session_visible();
        if self.monitor_windows.take().is_some() {
            self.release_input();
            self.invalidate_frame_acknowledgements();
            if visible != self.session_visible() {
                self.sync_surface_visibility(cx);
            }
        }
    }

    fn end_monitor_windows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let main = self
            .monitor_windows
            .as_ref()
            .is_some_and(|p| p.main.is_some());
        self.clear_monitor_windows(cx);
        if main && window.is_fullscreen() {
            self.monitor_transition = FullscreenTransition::Leaving;
            window.toggle_fullscreen();
        }
        cx.notify();
    }

    pub(super) fn observe_monitor_fullscreen(
        &mut self,
        fullscreen: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        // A compositor can repaint between our exit request and its configure.
        // Keep that old fullscreen state from reopening the surfaces we just closed.
        match self.monitor_transition {
            FullscreenTransition::Minimized => return,
            FullscreenTransition::Leaving if fullscreen => return,
            _ => self.monitor_transition = FullscreenTransition::Ready,
        }
        if let Some(presentation) = &self.monitor_windows {
            if presentation.main.is_some()
                && self.frames.as_ref().is_some_and(|frames| {
                    frames
                        .borrow()
                        .as_ref()
                        .is_some_and(|f| (f.width, f.height) != presentation.size)
                })
            {
                cx.defer_in(window, |this, window, cx| this.monitor_failure(window, cx));
            } else if let Some((id, _)) = presentation.main {
                if self.fullscreen && !fullscreen {
                    self.clear_monitor_windows(cx);
                } else if fullscreen
                    && window
                        .display(cx)
                        .and_then(|d| d.uuid().ok())
                        .is_some_and(|current| current != id)
                {
                    cx.defer_in(window, |this, window, cx| this.monitor_failure(window, cx));
                }
            }
        } else if fullscreen
            && self.notice != Some(i18n_key::RDP_LOCAL_MONITORS_UNAVAILABLE)
            && self.use_wayland_monitors(cx)
        {
            cx.defer_in(window, |this, window, cx| {
                if window.is_fullscreen()
                    && this.monitor_windows.is_none()
                    && this.monitor_transition == FullscreenTransition::Ready
                    && this.use_wayland_monitors(cx)
                {
                    this.start_monitor_windows(window, cx);
                }
            });
        }
    }

    fn use_wayland_monitors(&self, cx: &Context<Self>) -> bool {
        self.physical_layout.is_some()
            && !self.displays.switching()
            && self.input_enabled()
            && cx.compositor_name() == "Wayland"
    }

    pub(super) fn toggle_monitor_windows(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.monitor_transition == FullscreenTransition::Leaving {
            return true;
        }
        if self.monitor_windows.is_some() {
            self.end_monitor_windows(window, cx);
        } else if !window.is_fullscreen() && self.use_wayland_monitors(cx) {
            self.start_monitor_windows(window, cx);
        } else {
            return false;
        }
        true
    }

    fn start_monitor_windows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.open_monitor_windows(window, cx) {
            Ok(presentation) => {
                let main = presentation.main.is_some();
                if self.notice == Some(i18n_key::RDP_LOCAL_MONITORS_UNAVAILABLE) {
                    self.notice = None;
                }
                self.invalidate_frame_acknowledgements();
                self.monitor_windows = Some(presentation);
                if window.is_fullscreen() != main {
                    window.toggle_fullscreen();
                }
                cx.notify();
            }
            Err(_) => self.monitor_failure(window, cx),
        }
    }

    pub(in crate::app) fn monitor_failure(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_monitor_windows(cx);
        if window.is_fullscreen() {
            self.monitor_transition = FullscreenTransition::Leaving;
            window.toggle_fullscreen();
        }
        self.notice = Some(i18n_key::RDP_LOCAL_MONITORS_UNAVAILABLE);
        cx.notify();
    }

    fn open_monitor_windows(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Result<Presentation> {
        let layout = self
            .physical_layout
            .as_ref()
            .context("No local displays selected")?;
        let current = window.display(cx).and_then(|display| display.uuid().ok());
        let main = layout
            .display_ids()
            .iter()
            .zip(layout.client_rects())
            .find_map(|(id, rect)| {
                let uuid = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_DNS, id.as_bytes());
                (Some(uuid) == current).then_some((id.as_str(), uuid, rect))
            });
        let [left, top, right, bottom] = layout.bounds();
        let size = (u16::try_from(right - left)?, u16::try_from(bottom - top)?);
        let mut frames = self.frames.clone().context("No desktop frame stream")?;
        let renderer = self.sender.clone().context("No desktop renderer")?;
        let initial = RdpFrame::current_for_presentation(&mut frames, &renderer);
        if let Some(frame) = &initial {
            anyhow::ensure!(
                (frame.width, frame.height) == size,
                "Remote monitor layout differs"
            );
        }
        let mut presentation = Presentation {
            main: main.map(|(_, id, rect)| (id, rect)),
            size,
            auxiliary: None,
            activity: AuxiliaryActivity::Hidden,
        };
        if layout.display_ids().len() == usize::from(main.is_some()) {
            return Ok(presentation);
        }
        let mut span = Span::open(
            layout,
            window,
            main.map(|(id, _, _)| id),
            self.config.clipboard,
        )?;
        span.set_cursor(self.cursor.state());
        let fd = async_io::Async::new(span.poll_fd()?)?;
        let (cursor_changed, mut cursor_updates) = watch::channel(());
        let task = cx.spawn_in(window, async move |view, cx| {
            let mut frame = initial;
            loop {
                let result = cx.update(|window, cx| {
                    view.update(cx, |view, cx| {
                        view.pump_monitors(frame.as_ref(), window, cx)
                    })
                });
                let Ok(Ok(ControlFlow::Continue(deadline))) = result else {
                    break;
                };
                frame = None;
                let timer = async {
                    if let Some(delay) = deadline {
                        async_io::Timer::after(delay).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                };
                tokio::select! {
                    ready = fd.readable() => {
                        if ready.is_err() {
                            crate::app::interaction::update_origin(&view, cx, RdpView::monitor_failure);
                            break;
                        }
                    },
                    received = frames.changed() => {
                        if received.is_err() { break; }
                        frame = RdpFrame::current_for_presentation(&mut frames, &renderer);
                    },
                    changed = cursor_updates.changed() => { if changed.is_err() { break; } },
                    () = timer => {}
                }
            }
        });
        presentation.auxiliary = Some(Auxiliary {
            span,
            _pump: task,
            presented: None,
            cursor_changed,
        });
        Ok(presentation)
    }

    fn pump_monitors(
        &mut self,
        frame: Option<&Arc<RdpFrame>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ControlFlow<(), Option<Duration>> {
        if self.closed
            || !self.visible
            || self.window_state.is_locked()
            || self.state != State::Connected
        {
            self.clear_monitor_windows(cx);
            return ControlFlow::Break(());
        }
        let Some(Presentation {
            auxiliary: Some(auxiliary),
            activity,
            ..
        }) = &mut self.monitor_windows
        else {
            return ControlFlow::Break(());
        };
        let span = &mut auxiliary.span;
        let events = match span.update(frame) {
            Ok(events) => events,
            Err(_) => {
                self.monitor_failure(window, cx);
                return ControlFlow::Break(());
            }
        };
        let deadline = span.wake_after();
        let current = span.activity();
        let previous = std::mem::replace(activity, current);
        let presented = span.presented();
        let painted = presented != auxiliary.presented.as_ref();
        if painted {
            auxiliary.presented = presented.cloned();
        }
        if previous != current {
            self.sync_frame_interval(window, cx);
            if previous.visible() != current.visible() && !self.surface_visible() {
                self.sync_surface_visibility(cx);
            }
        }
        if painted || previous.visible() != current.visible() {
            self.report_monitor_presentation();
        }
        for event in events {
            if matches!(event, SpanEvent::Exit) {
                self.end_monitor_windows(window, cx);
                return ControlFlow::Break(());
            }
            if matches!(event, SpanEvent::Input(RdpCommand::ReleaseAll)) {
                self.release_input();
                continue;
            }
            if !self.input_enabled() {
                continue;
            }
            if !matches!(event, SpanEvent::Input(RdpCommand::SynchronizeKeyboard(_))) {
                self.window_state.note_input();
            }
            match event {
                SpanEvent::Input(command) => {
                    if !self.send_monitor_input(command, cx) {
                        self.end_monitor_windows(window, cx);
                        return ControlFlow::Break(());
                    }
                }
                SpanEvent::Copy => {
                    self.start_remote_copy(cx);
                }
                SpanEvent::Paste(shortcut) => {
                    self.start_clipboard_action(Some(shortcut), window, cx)
                }
                SpanEvent::SecureAttention => self.send_secure_attention(cx),
                SpanEvent::Exit => {}
            }
        }
        ControlFlow::Continue(deadline)
    }

    fn send_monitor_input(&mut self, command: RdpCommand, cx: &mut Context<Self>) -> bool {
        if let RdpCommand::Key { scancode, pressed } = command {
            if !self.send(command, cx) {
                return false;
            }
            if pressed {
                self.pressed_keys.insert(scancode);
            } else {
                self.pressed_keys.remove(&scancode);
            }
            true
        } else {
            self.send(command, cx)
        }
    }

    pub(super) fn reactivate_monitor_keyboard(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.auxiliary_keyboard_focused() || !self.input_enabled() {
            return false;
        }
        let Some(commands) = self
            .monitor_windows
            .as_mut()
            .and_then(|p| p.auxiliary.as_mut())
            .map(|auxiliary| auxiliary.span.reactivate_keyboard())
        else {
            return false;
        };
        for command in commands {
            if !self.send_monitor_input(command, cx) {
                break;
            }
        }
        true
    }

    pub(super) fn report_monitor_presentation(&self) -> bool {
        let Some(peer) = self
            .monitor_windows
            .as_ref()
            .and_then(|p| p.auxiliary.as_ref())
        else {
            return false;
        };
        let receipt = shared_receipt([
            (
                self.surface_visible() && !self.native_monitor_renders_desktop(),
                self.consumed_acknowledgement.as_ref(),
            ),
            (self.auxiliary_activity().visible(), peer.presented.as_ref()),
        ]);
        if let Some(receipt) = receipt.filter(|t| t.requires_presentation())
            && let Some(sender) = &self.sender
        {
            sender.frame_presented(receipt.clone());
        }
        true
    }

    pub(super) fn sync_monitor_cursor(&mut self) {
        if let Some(auxiliary) = self
            .monitor_windows
            .as_mut()
            .and_then(|p| p.auxiliary.as_mut())
            && auxiliary.span.set_cursor(self.cursor.state())
        {
            auxiliary.cursor_changed.send_replace(());
        }
    }
}

#[cfg(test)]
mod presentation_tests {
    use super::*;

    // Inject the same activity snapshot the private Wayland connection reports.
    fn auxiliary_desktop(activity: AuxiliaryActivity) -> Presentation {
        Presentation {
            main: None,
            size: (128, 96),
            auxiliary: None,
            activity,
        }
    }

    #[gpui::test]
    fn hiding_the_host_keeps_a_visible_auxiliary_desktop_interactive(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        view.update_in(cx, |view, _, cx| {
            view.monitor_windows = Some(auxiliary_desktop(AuxiliaryActivity::Visible));
            view.config.audio_output = true.into();
            view.config.mute_audio_in_background = true;
            view.toggle_audio_mute(cx);
            view.window_state.visibility.simulate_visibility(false);
        });
        cx.run_until_parked();
        view.update_in(cx, |view, _, cx| {
            assert!(!view.surface_visible());
            assert!(
                view.input_enabled(),
                "the other monitor still shows the desktop"
            );
            assert!(!view.effective_audio_mute());
            view.window_state.set_locked(true);
            assert!(!view.input_enabled());
            assert!(view.effective_audio_mute());
            view.window_state.set_locked(false);
            view.set_visible(false, cx);
            assert!(!view.input_enabled());
            assert!(view.effective_audio_mute());
        });
    }

    #[gpui::test]
    fn focused_auxiliary_desktop_uses_its_own_display_interval(app: &mut gpui::TestAppContext) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.deactivate_window();
        view.update_in(cx, |view, window, cx| {
            let interval = Duration::from_secs(1) / 120;
            view.monitor_windows = Some(auxiliary_desktop(AuxiliaryActivity::Focused(Some(
                interval,
            ))));
            view.sync_frame_interval(window, cx);
            let sender = view.sender.as_ref().unwrap();
            assert_eq!(sender.display_interval(), Some(interval));
            view.monitor_windows.as_mut().unwrap().activity = AuxiliaryActivity::Visible;
            view.sync_frame_interval(window, cx);
            assert_eq!(
                sender.display_interval(),
                Some(ui::frame_interval(window, cx))
            );
        });
    }

    #[gpui::test]
    fn the_visible_host_resumes_presenting_when_all_selected_screens_are_suspended(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        view.update_in(cx, |view, _, _| {
            view.monitor_windows = Some(auxiliary_desktop(AuxiliaryActivity::Visible));
            assert!(view.native_monitor_renders_desktop());
            view.monitor_windows.as_mut().unwrap().activity = AuxiliaryActivity::Hidden;
            assert!(view.surface_visible());
            assert!(
                !view.native_monitor_renders_desktop(),
                "the host must consume the desktop"
            );
        });
    }

    #[gpui::test]
    fn minimizing_a_selected_monitor_withdraws_the_presentation_and_keeps_the_session(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        cx.update(|window, cx| {
            window.toggle_fullscreen();
            let id = window.display(cx).unwrap().uuid().unwrap();
            view.update(cx, |view, cx| {
                view.toolbar_pinned = true;
                view.monitor_windows = Some(Presentation {
                    main: Some((id, [0, 0, 128, 96])),
                    size: (128, 96),
                    auxiliary: None,
                    activity: AuxiliaryActivity::Hidden,
                });
                cx.notify();
            });
        });
        let button = cx.debug_bounds("rdp-toolbar-minimize").unwrap();
        cx.simulate_click(button.center(), gpui::Modifiers::default());
        cx.update(|window, cx| {
            let view = view.read(cx);
            assert!(
                view.monitor_windows.is_none(),
                "the secondary surfaces must be withdrawn"
            );
            assert!(window.is_fullscreen() && view.state == State::Connected);
        });
    }

    #[test]
    fn legacy_receipts_wait_for_every_output_and_allow_skipped_frames() {
        for (main, peer, expected) in [
            (None, Some(&2), None),
            (Some(&1), None, None),
            (Some(&1), Some(&2), Some(&1)),
            (Some(&4), Some(&2), Some(&2)),
            (Some(&4), Some(&4), Some(&4)),
        ] {
            assert_eq!(shared_receipt([(true, main), (true, peer)]), expected);
        }
        assert_eq!(
            shared_receipt([(true, Some(&f64::NAN)), (true, Some(&4.))]),
            None
        );
    }

    #[test]
    fn suspended_outputs_do_not_hold_up_visible_monitors_or_acknowledge_hidden_frames() {
        assert_eq!(shared_receipt([(false, None), (true, Some(&2))]), Some(&2));
        assert_eq!(
            shared_receipt([(true, Some(&4)), (false, Some(&2))]),
            Some(&4)
        );
        assert_eq!(shared_receipt([(false, Some(&4)), (false, Some(&2))]), None);
    }
}
