//! Wayland assigns fullscreen state per output. All surfaces here share the
//! desktop session, including its framebuffer, input sender and clipboard.
use super::{
    wayland_span::{Span, SpanEvent},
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
    }

    pub(super) fn auxiliary_keyboard_focused(&self) -> bool {
        self.monitor_windows
            .as_ref()
            .and_then(|presentation| presentation.auxiliary.as_ref())
            .is_some_and(|auxiliary| auxiliary.span.keyboard_focused())
    }

    pub(super) fn minimize_monitor_windows(&mut self) {
        if self.monitor_windows.is_some() {
            self.clear_monitor_windows();
            self.monitor_transition = FullscreenTransition::Minimized;
        }
    }

    pub(super) fn clear_monitor_windows(&mut self) {
        self.monitor_transition = FullscreenTransition::Ready;
        if self.monitor_windows.take().is_some() {
            self.release_input();
        }
    }

    fn end_monitor_windows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let main = self
            .monitor_windows
            .as_ref()
            .is_some_and(|p| p.main.is_some());
        self.clear_monitor_windows();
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
                    self.clear_monitor_windows();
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
        self.clear_monitor_windows();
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
                            let _ = cx.update(|window, cx| view.update(cx, |view, cx| view.monitor_failure(window, cx)));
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
            self.clear_monitor_windows();
            return ControlFlow::Break(());
        }
        let Some(auxiliary) = self
            .monitor_windows
            .as_mut()
            .and_then(|p| p.auxiliary.as_mut())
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
        if let Some(token) = span.take_presented() {
            auxiliary.presented = Some(token);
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
        if !self.input_enabled() {
            return false;
        }
        let Some(commands) = self
            .monitor_windows
            .as_mut()
            .and_then(|p| p.auxiliary.as_mut())
            .and_then(|auxiliary| auxiliary.span.reactivate_keyboard())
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

    /// Each legacy receipt covers the whole desktop. With two renderers,
    /// release only frames through the earlier of their consumed receipts.
    pub(super) fn report_monitor_presentation(&self) -> bool {
        let Some((outputs, peer)) = self
            .monitor_windows
            .as_ref()
            .and_then(|p| Some((p, p.auxiliary.as_ref()?)))
        else {
            return false;
        };
        let auxiliary = peer.presented.as_ref();
        let receipt = if outputs.main.is_some() {
            shared_receipt(self.consumed_acknowledgement.as_ref(), auxiliary)
        } else {
            auxiliary
        };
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

fn shared_receipt<'a, T: PartialOrd>(
    main: Option<&'a T>,
    auxiliary: Option<&'a T>,
) -> Option<&'a T> {
    let (main, auxiliary) = (main?, auxiliary?);
    match main.partial_cmp(auxiliary)? {
        std::cmp::Ordering::Greater => Some(auxiliary),
        _ => Some(main),
    }
}

#[cfg(test)]
mod presentation_tests {
    use super::*;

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
        assert_eq!(shared_receipt(None, Some(&2)), None);
        assert_eq!(shared_receipt(Some(&1), None), None);
        assert_eq!(shared_receipt(Some(&1), Some(&2)), Some(&1));
        assert_eq!(shared_receipt(Some(&4), Some(&2)), Some(&2));
        assert_eq!(shared_receipt(Some(&4), Some(&4)), Some(&4));
        assert_eq!(shared_receipt(Some(&f64::NAN), Some(&4.)), None);
    }
}
