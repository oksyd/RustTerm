//! Native remote desktop pane. Frames are latest-value snapshots, never a queue.
//! The connection and input protocol remain independent of terminal sessions.
use super::transfer::{self, Direction, Source};
use super::{interaction::WindowState, pane::PaneEvent, ui};
use gpui::{
    App, Bounds, Context, EventEmitter, FocusHandle, Modifiers, Pixels, Point, RenderImage,
    Subscription, Task, Window, prelude::*,
};
use rustterm::i18n::messages as i18n_key;
use rustterm::{
    config::{RdpConfig, RdpViewMode as Zoom, RdpViewState, Settings},
    i18n::{Message, tr},
    rdp::{
        RdpClient, RdpClipboardAction, RdpClipboardEvent, RdpCommand, RdpDesktopLayout, RdpEvent,
        RdpFrame, RdpMouseButton, RdpPasteShortcut, RdpSecrets, RdpSender,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::watch;

mod cadence;
mod clipboard;
mod connection;
mod connection_state;
pub(super) use connection_state::DesktopRetry;
mod control;
mod cursor;
mod displays;
mod feedback;
mod file_clipboard;
mod fullscreen;
mod input;
mod keyboard;
mod menu;
#[cfg(target_os = "linux")]
mod monitor_windows;
mod performance;
mod relative;
mod remote_app;
#[cfg(feature = "rdp-enterprise")]
fn sharing_text(status: rustrdp::multiparty::Status) -> &'static str {
    tr(if status.paused {
        i18n_key::RDP_SHARING_PAUSED
    } else if !status.joined {
        i18n_key::RDP_SHARING_WAITING
    } else if status.response.is_some_and(|code| code != 0) {
        i18n_key::RDP_SHARING_DENIED
    } else if status.interactive {
        i18n_key::RDP_SHARING_ACTIVE
    } else {
        i18n_key::RDP_SHARING_VIEW
    })
}
mod remote_files;
mod render;
mod shortcuts;
pub(super) mod staging;
pub(super) use shortcuts::DESKTOP_SHORTCUTS;
#[cfg(any(windows, target_os = "linux", test))]
mod digitizer;
mod switcher;
#[cfg(any(windows, target_os = "linux", test))]
mod touch;
#[cfg(target_os = "linux")]
mod wayland_span;
use switcher::DesktopSession;
#[cfg(test)]
mod test_support;

pub struct RdpLaunch {
    pub reconnect: Option<rustterm::rdp::RdpReconnectTicket>,
    pub ssh: Option<rustterm::session::SshOptions>,
    pub config: RdpConfig,
    pub view: Option<RdpViewState>,
    pub secret: RdpSecrets,
}

/// Manual choices follow a pane through reconnects and never change its profile.
#[derive(Clone, Copy, Default)]
pub struct SessionAudio {
    muted: bool,
    microphone_paused: bool,
}

struct PendingLaunch {
    secret: RdpSecrets,
    ssh: Option<rustterm::session::SshOptions>,
    progress: rustterm::connection_progress::Progress,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Connecting,
    WaitingCertificate,
    WaitingHostKey,
    Connected,
    Disconnected,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReconnectPolicy {
    Manual,
    Automatic,
    ReenterPassword,
}

impl ReconnectPolicy {
    fn after(error: &rustterm::rdp::RdpError) -> Self {
        use rustterm::rdp::RdpError;
        match error {
            RdpError::Connection | RdpError::Network { .. } | RdpError::Timeout => Self::Automatic,
            error if error.credentials_rejected() => Self::ReenterPassword,
            _ => Self::Manual,
        }
    }

    fn prompts_for_password(self, previous: &RdpConfig, next: &RdpConfig) -> bool {
        self == Self::ReenterPassword
            && previous.credential == next.credential
            && previous.same_auth_identity(next)
    }
}

struct FileClipboardRead {
    cancel: Arc<AtomicBool>,
    _task: Task<()>,
}

impl Drop for FileClipboardRead {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub struct DesktopPreview {
    images: render::DesktopImages,
    size: (u16, u16),
}

#[derive(Clone, Copy, Default)]
enum LastResize {
    #[default]
    Settled,
    Pending((u16, u16), ResizePhase),
    Cancelled,
}

#[derive(Clone, Copy)]
enum ResizePhase {
    Queued,
    Sent,
    TimedOut,
    Limited,
}

impl LastResize {
    fn queued(&mut self, requested: (u16, u16), displayed: (u16, u16)) {
        // A scale-only update need not change framebuffer dimensions. When
        // reversing a pending resize, its intermediate size can still arrive.
        *self = if requested != displayed || matches!(self, Self::Pending(..)) {
            Self::Pending(requested, ResizePhase::Queued)
        } else {
            Self::Settled
        };
    }

    fn observed(&mut self, size: (u16, u16)) {
        if matches!(*self, Self::Pending(target, _) if target == size) {
            *self = Self::Settled;
        }
    }

    fn current(self, size: (u16, u16), desktop_scale: u32) -> Option<RdpDesktopLayout> {
        let size = match self {
            Self::Settled => size,
            Self::Pending(size, _) => size,
            Self::Cancelled => return None,
        };
        Some(RdpDesktopLayout {
            size,
            desktop_scale,
        })
    }
}

pub struct RdpView {
    index: usize,
    title: String,
    pane_close_visible: bool,
    config: RdpConfig,
    window_state: WindowState,
    focus: FocusHandle,
    menu_focus: FocusHandle,
    menu: Option<menu::OpenMenu>,
    prompt_resume: Option<control::ResumeControl>,
    menu_keys_down: BTreeMap<input::MenuKey, Modifiers>,
    menu_page: menu::Page,
    menu_anchors: [Option<Bounds<Pixels>>; 4],
    windowed_fullscreen_button: Option<Bounds<Pixels>>,
    desktop_sessions: Vec<DesktopSession>,
    desktop_labels_dirty: bool,
    menu_index: usize,
    menu_scroll: gpui::ScrollHandle,
    state: State,
    session_epoch: u64,
    start_fullscreen: bool,
    applications: remote_app::Applications,
    sender: Option<RdpSender>,
    frames: Option<watch::Receiver<Option<Arc<RdpFrame>>>>,
    images: render::DesktopImages,
    image_size: (u16, u16),
    stale_desktop: bool,
    image_acknowledgement: Option<rustrdp::FrameToken>,
    consumed_acknowledgement: Option<rustrdp::FrameToken>,
    performance: performance::Performance,
    cadence: cadence::Cadence,
    live_metrics: cadence::Readout,
    metrics_task: Option<Task<()>>,
    metrics_on_bar: bool,
    ssh_latency: Option<watch::Receiver<rustterm::session::SshLatency>>,
    quality: Option<performance::Quality>,
    hide_local_pointer: bool,
    cursor: cursor::CursorOverlay,
    #[cfg(any(windows, target_os = "linux"))]
    touch: touch::DesktopTouch,
    desktop_size: (u16, u16),
    negotiated_color_depth: Option<u16>,
    desktop_scale: u32,
    device_scale: f32,
    bounds: Option<Bounds<Pixels>>,
    layout_size: (f32, f32),
    zoom: Zoom,
    pan: ViewportPan,
    pan_save: Option<Task<()>>,
    toolbar_pinned: bool,
    toolbar_metrics: bool,
    toolbar_position: fullscreen::ToolbarPosition,
    toolbar_focus: fullscreen::ToolbarFocus,
    fullscreen: bool,
    displays: displays::LiveDisplays,
    shares: menu::SessionShares,
    physical_layout: Option<Arc<rustterm::rdp::monitors::PhysicalLayout>>,
    #[cfg(target_os = "linux")]
    monitor_windows: Option<monitor_windows::Presentation>,
    #[cfg(target_os = "linux")]
    monitor_transition: monitor_windows::FullscreenTransition,
    toolbar_visible: bool,
    toolbar_hovered: bool,
    toolbar_task: Option<Task<()>>,
    visible: bool,
    unread: bool,
    closed: bool,
    error: Option<Message>,
    feedback: feedback::Presentation,
    notice: Option<&'static str>,
    logon: Option<Message>,
    #[cfg(feature = "rdp-enterprise")]
    sharing: Option<rustrdp::multiparty::Status>,
    clipboard: clipboard::ClipboardState,
    file_clipboard_read: Option<FileClipboardRead>,
    file_export_snapshot:
        Option<Task<Result<file_clipboard::export::Snapshot, file_clipboard::export::ExportError>>>,
    incoming_files: Option<remote_files::Transfer>,
    content_publication: Option<remote_files::ContentPublication>,
    audio: SessionAudio,
    reconnect_policy: ReconnectPolicy,
    retry: Option<DesktopRetry>,
    connection_note: Option<crate::app::connection_progress::Note>,
    reconnect_ticket: Option<rustterm::rdp::RdpReconnectTicket>,
    control: control::KeyboardControl,
    relative: relative::RelativeInput,
    keyboard: keyboard::KeyboardState,
    capture_task: Option<Task<()>>,
    release_gesture: super::input_capture::release_gesture::ReleaseGesture,
    physical_modifiers: Modifiers,
    physical_buttons: Vec<RdpMouseButton>,
    pressed_keys: BTreeSet<u16>,
    consumed_end: bool,
    pressed_buttons: Vec<RdpMouseButton>,
    wheel_remainder: (f32, f32),
    preedit: String,
    preedit_selection: Range<usize>,
    _subscriptions: Vec<Subscription>,
    _visibility_task: Task<()>,
    event_window: std::rc::Rc<std::cell::Cell<gpui::AnyWindowHandle>>,
    pending_launch: Option<PendingLaunch>,
    event_task: Option<Task<()>>,
    frame_task: Option<Task<()>>,
    pointer_task: Option<Task<()>>,
}

impl EventEmitter<PaneEvent> for RdpView {}

impl RdpView {
    pub fn new(
        index: usize,
        title: String,
        launch: RdpLaunch,
        audio: SessionAudio,
        window_state: WindowState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        #[cfg(windows)]
        input::win32_wheel::install(window);
        let focus = cx.focus_handle();
        let menu_focus = cx.focus_handle();
        let (subscriptions, visibility_task) =
            Self::bind_window(&focus, &menu_focus, &window_state, window, cx);
        let locked = window_state.is_locked();
        let preferences = launch.view.unwrap_or_default();
        let mut view = Self {
            index,
            title,
            pane_close_visible: false,
            // A failed launch still needs a nonzero placeholder for its error view.
            desktop_size: launch.config.desktop_size().unwrap_or((320, 200)),
            config: launch.config.clone(),
            desktop_scale: resolved_desktop_scale(
                launch.config.desktop_scale,
                window.scale_factor(),
            ),
            device_scale: window.scale_factor(),
            negotiated_color_depth: None,
            #[cfg(any(windows, target_os = "linux"))]
            touch: touch::DesktopTouch::new(
                window,
                &window_state,
                launch.config.remote_app.is_none(),
                cx,
            ),
            window_state,
            focus,
            menu_focus,
            menu: None,
            prompt_resume: None,
            menu_keys_down: BTreeMap::new(),
            menu_page: menu::Page::Actions,
            menu_anchors: [None; 4],
            windowed_fullscreen_button: None,
            desktop_sessions: Vec::new(),
            desktop_labels_dirty: false,
            menu_index: 0,
            menu_scroll: gpui::ScrollHandle::new(),
            state: State::Connecting,
            session_epoch: 0,
            start_fullscreen: launch.config.session.fullscreen
                && launch.config.remote_app.is_none()
                && launch.reconnect.is_none(),
            applications: remote_app::Applications::default(),
            sender: None,
            frames: None,
            images: render::DesktopImages::default(),
            image_size: (0, 0),
            stale_desktop: false,
            image_acknowledgement: None,
            consumed_acknowledgement: None,
            performance: performance::Performance::default(),
            cadence: Default::default(),
            live_metrics: Default::default(),
            metrics_task: None,
            metrics_on_bar: false,
            ssh_latency: None,
            quality: None,
            hide_local_pointer: false,
            cursor: cursor::CursorOverlay::default(),
            bounds: None,
            layout_size: (0., 0.),
            zoom: launch
                .view
                .map(|view| view.mode)
                .filter(|mode| *mode != Zoom::Dynamic || launch.config.supports_window_resize())
                .unwrap_or_else(|| {
                    if launch.config.uses_dynamic_resolution() {
                        Zoom::Dynamic
                    } else {
                        Zoom::Fit
                    }
                }),
            pan: ViewportPan::from_saved(preferences.pan),
            pan_save: None,
            toolbar_pinned: preferences.toolbar_pinned,
            toolbar_metrics: preferences.toolbar_metrics,
            toolbar_position: fullscreen::ToolbarPosition::default(),
            toolbar_focus: fullscreen::ToolbarFocus::new(cx),
            fullscreen: false,
            displays: Default::default(),
            shares: Default::default(),
            physical_layout: None,
            #[cfg(target_os = "linux")]
            monitor_windows: None,
            #[cfg(target_os = "linux")]
            monitor_transition: Default::default(),
            toolbar_visible: true,
            toolbar_hovered: false,
            toolbar_task: None,
            visible: false, // Workspace sets the actual pane visibility after placement.
            unread: false,
            closed: false,
            error: None,
            feedback: Default::default(),
            notice: None,
            logon: None,
            #[cfg(feature = "rdp-enterprise")]
            sharing: None,
            clipboard: clipboard::ClipboardState::default(),
            file_clipboard_read: None,
            file_export_snapshot: None,
            incoming_files: None,
            content_publication: None,
            audio,
            reconnect_policy: ReconnectPolicy::Manual,
            retry: None,
            connection_note: None,
            reconnect_ticket: launch.reconnect,
            control: control::KeyboardControl::Released,
            relative: Default::default(),
            keyboard: Default::default(),
            capture_task: None,
            release_gesture: super::input_capture::release_gesture::ReleaseGesture::default(),
            physical_modifiers: window.modifiers(),
            physical_buttons: Vec::new(),
            pressed_keys: BTreeSet::new(),
            consumed_end: false,
            pressed_buttons: Vec::new(),
            wheel_remainder: (0., 0.),
            preedit: String::new(),
            preedit_selection: 0..0,
            _subscriptions: subscriptions,
            _visibility_task: visibility_task,
            event_window: std::rc::Rc::new(std::cell::Cell::new(window.window_handle())),
            pending_launch: None,
            event_task: None,
            frame_task: None,
            pointer_task: None,
        };
        view.connect_after_layout(launch.secret, launch.ssh, window, cx);
        if locked {
            view.set_locked(true, cx);
        }
        view
    }

    pub fn take_desktop_preview(&mut self, config: &RdpConfig) -> Option<DesktopPreview> {
        if !self.config.same_server(config) || config.remote_app.is_some() || self.images.is_empty()
        {
            return None;
        }
        self.invalidate_frame_acknowledgements();
        Some(DesktopPreview {
            images: std::mem::take(&mut self.images),
            size: self.image_size,
        })
    }

    pub fn restore_desktop_preview(&mut self, preview: DesktopPreview, cx: &mut Context<Self>) {
        self.images = preview.images;
        self.image_size = preview.size;
        self.stale_desktop = true;
        cx.notify();
    }

    fn bind_window(
        focus: &FocusHandle,
        menu_focus: &FocusHandle,
        window_state: &WindowState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Vec<Subscription>, Task<()>) {
        let subscriptions = vec![
            cx.on_app_quit(|this: &mut Self, _| {
                this.drop_control();
                async {}
            }),
            cx.on_focus_out(focus, window, |this: &mut Self, _, window, cx| {
                this.menu_keys_down.clear();
                // A clipboard command can start on a toolbar button, without
                // the desktop ever receiving (or losing) keyboard focus.
                if !this.focus.contains_focused(window, cx) {
                    this.cancel_clipboard_export();
                    this.cancel_file_clipboard_read();
                    cx.notify();
                }
            }),
            cx.on_blur(menu_focus, window, |this: &mut Self, _, cx| {
                if this.menu.take().is_some() {
                    cx.emit(PaneEvent::Activity);
                    cx.notify();
                }
            }),
            cx.on_focus(focus, window, |this: &mut Self, window, cx| {
                this.toolbar_focus.reset_return();
                if this.window_state.is_locked() {
                    return;
                }
                this.physical_modifiers = window.modifiers();
                this.set_unread(false);
                cx.emit(PaneEvent::Focused(this.index));
                cx.notify();
            }),
            cx.on_blur(focus, window, |this: &mut Self, window, cx| {
                // Opening our menu has already released all remote input. Keep
                // its return destination only while this menu owns the focus.
                if this.menu.is_none() || !this.menu_focus.is_focused(window) {
                    this.suspend_control(cx);
                }
                this.physical_buttons.clear();
                // Window deactivation also emits blur; keep pending copies when
                // switching to the local file manager without changing panes.
                if !this.focus.is_focused(window) {
                    this.cancel_clipboard_export();
                }
                cx.notify();
            }),
            cx.observe_window_activation(window, |this: &mut Self, window, cx| {
                if this.window_state.is_locked() {
                    this.release_control(cx);
                    return;
                }
                #[cfg(target_os = "linux")]
                if window.is_window_active()
                    && this.monitor_transition == monitor_windows::FullscreenTransition::Minimized
                {
                    this.monitor_transition = monitor_windows::FullscreenTransition::Ready;
                    cx.notify();
                }
                this.physical_modifiers = window.modifiers();
                if !window.is_window_active() {
                    this.prompt_resume = None;
                    if this.menu_focus.is_focused(window)
                        || this.toolbar_focus.focused(window).is_some()
                    {
                        this.focus.focus(window, cx);
                        this.hide_fullscreen_bar_later(cx);
                    }
                    this.menu = None;
                    this.suspend_control(cx);
                    this.physical_buttons.clear();
                } else {
                    // Let Wayland deliver the new selection offer before reading
                    // it; a clipboard result that arrived while inactive stays cached.
                    cx.on_next_frame(window, |this, window, cx| {
                        if this.event_window.get() == window.window_handle()
                            && this.sync_remote_clipboard(window, cx)
                        {
                            cx.emit(PaneEvent::Activity);
                        }
                    });
                }
                // Restoring a window presents the latest snapshot even when the
                // server has become idle since the window was hidden.
                if this.visible {
                    cx.notify();
                }
            }),
            cx.observe_window_bounds(window, Self::sync_window_scale),
            cx.observe_window_display(window, Self::sync_window_scale),
            cx.on_release_in(window, |this: &mut Self, window, cx| {
                this.close_application_windows(cx);
                this.applications.shell.clear(window);
                this.drop_control();
                if let Some(sender) = this.sender.take() {
                    sender.close();
                }
                this.clear_images(window);
                this.performance.flush(&this.window_state, this.index);
            }),
        ];
        let mut visibility = window_state.visibility.subscribe();
        let visibility_task = cx.spawn(async move |this, cx| {
            while visibility.changed().await.is_ok() {
                let visible = *visibility.borrow_and_update();
                if this
                    .update(cx, |this, cx| {
                        if this.closed {
                            return false;
                        }
                        if !visible {
                            this.suspend_metrics();
                        }
                        this.invalidate_frame_acknowledgements();
                        this.sync_surface_visibility(cx);
                        #[cfg(target_os = "linux")]
                        if !visible {
                            // An auxiliary display may already have painted a
                            // frame that was waiting for this window's receipt.
                            this.report_monitor_presentation();
                        }
                        this.request_resize(cx);
                        // Repaint the retained desktop on restore even if the
                        // server is waiting for outstanding frame ACKs.
                        if visible && this.surface_visible() {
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
        });
        (subscriptions, visibility_task)
    }

    pub(in crate::app) fn leave_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.release_control(cx);
        self.menu_keys_down.clear();
        #[cfg(target_os = "linux")]
        self.clear_monitor_windows(cx);
        #[cfg(any(windows, target_os = "linux"))]
        self.touch.deactivate();
        self.toolbar_task = None;
        self.toolbar_focus.reset_return();
        self.menu = None;
        self.fullscreen = false;
        self.clear_images(window);
        self.cadence = Default::default();
    }

    pub(in crate::app) fn rehost(
        &mut self,
        state: &WindowState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.window_state = state.clone();
        self.event_window.set(window.window_handle());
        if let Some(frames) = &mut self.frames {
            // The previous window already consumed this revision. The new window
            // needs its own textures even when the remote desktop stays idle.
            frames.mark_changed();
        }
        self.applications.parent = Some(window.window_handle());
        self.device_scale = window.scale_factor();
        self.physical_modifiers = window.modifiers();
        #[cfg(windows)]
        input::win32_wheel::install(window);
        #[cfg(any(windows, target_os = "linux"))]
        self.touch
            .rehost(window, state, self.config.remote_app.is_none(), cx);
        (self._subscriptions, self._visibility_task) =
            Self::bind_window(&self.focus, &self.menu_focus, state, window, cx);
        if let Some(pending) = self.pending_launch.take() {
            pending
                .progress
                .enter(|| self.connect_after_layout(pending.secret, pending.ssh, window, cx));
        }
        self.sync_surface_visibility(cx);
        self.request_resize(cx);
        cx.notify();
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    pub fn reconnect_ticket(
        &self,
        config: &RdpConfig,
    ) -> Option<rustterm::rdp::RdpReconnectTicket> {
        if self.may_auto_reconnect()
            && self.config.same_auth_identity(config)
            && self.config.remote_app == config.remote_app
        {
            self.reconnect_ticket.clone()
        } else {
            None
        }
    }

    pub fn may_auto_reconnect(&self) -> bool {
        self.reconnect_policy == ReconnectPolicy::Automatic && !self.closed
    }

    pub fn prompts_for_password(&self, target: &RdpConfig) -> bool {
        self.reconnect_policy
            .prompts_for_password(&self.config, target)
    }

    pub(in crate::app) fn connection_failed(&self) -> bool {
        self.state == State::Failed
    }

    pub(in crate::app) fn is_connecting(&self) -> bool {
        matches!(self.state, State::Connecting)
    }

    pub fn is_running(&self) -> bool {
        matches!(
            self.state,
            State::Connecting
                | State::WaitingCertificate
                | State::WaitingHostKey
                | State::Connected
        )
    }

    pub(in crate::app) fn session_epoch(&self) -> u64 {
        self.session_epoch
    }

    pub fn has_unread(&self) -> bool {
        self.unread
    }

    fn status_key(&self) -> &'static str {
        match self.state {
            State::Connecting => i18n_key::COMMON_CONNECTING_PROGRESS,
            State::WaitingCertificate => i18n_key::RDP_VERIFY_SERVER_CERTIFICATE,
            State::WaitingHostKey => i18n_key::TERMINAL_WAITING_FOR_HOST_CONFIRMATION,
            State::Connected => i18n_key::COMMON_CONNECTED,
            State::Disconnected => i18n_key::COMMON_DISCONNECTED,
            State::Failed => i18n_key::COMMON_CONNECTION_FAILED,
        }
    }

    pub fn status_text(&self) -> String {
        tr(self.status_key()).into()
    }

    pub fn status_color(&self) -> u32 {
        match self.state {
            State::Connected => ui::colors().success,
            State::Connecting | State::WaitingCertificate | State::WaitingHostKey => {
                ui::colors().warning
            }
            State::Failed => ui::colors().danger,
            State::Disconnected => ui::colors().muted,
        }
    }

    pub fn status_details(&self) -> String {
        let mut detail = self.target();
        if self.state == State::Connected {
            detail.push_str(&format!(
                " · {} × {}",
                self.desktop_size.0, self.desktop_size.1
            ));
        }
        if let Some(error) = &self.error {
            detail.push_str(&format!(" · {error}"));
        }
        detail
    }

    pub fn diagnostic_state(&self) -> &'static str {
        match self.state {
            State::Connecting => "connecting",
            State::WaitingCertificate => "waiting-certificate",
            State::WaitingHostKey => "waiting-ssh-host-key",
            State::Connected => "connected",
            State::Disconnected => "disconnected",
            State::Failed => "failed",
        }
    }

    pub fn input_composing(&self, _: &App) -> bool {
        !self.preedit.is_empty()
    }

    pub fn set_pane_close_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.pane_close_visible != visible {
            self.pane_close_visible = visible;
            cx.notify();
        }
    }

    pub(in crate::app) const MINIMUM_SIZE: (f32, f32) = (320., ui::PANE_HEADER_HEIGHT + 160.);

    pub fn session_audio(&self) -> SessionAudio {
        self.audio
    }

    fn effective_audio_mute(&self) -> bool {
        self.config.playback_muted(
            self.audio.muted,
            self.session_visible(),
            self.window_state.is_locked(),
        )
    }

    fn sync_audio_mute(&mut self, cx: &mut Context<Self>) {
        if self.config.audio_output.local() && self.is_running() {
            self.send(RdpCommand::SetAudioMuted(self.effective_audio_mute()), cx);
        }
    }

    pub(in crate::app) fn apply_live_profile(
        &mut self,
        title: &str,
        saved: &RdpConfig,
        cx: &mut Context<Self>,
    ) {
        title.clone_into(&mut self.title);
        if self.config.mute_audio_in_background != saved.mute_audio_in_background {
            self.config.mute_audio_in_background = saved.mute_audio_in_background;
            self.sync_audio_mute(cx);
        }
    }

    fn sync_surface_visibility(&mut self, cx: &mut Context<Self>) {
        self.sync_display_updates();
        self.sync_monitor_watch(cx);
        if self.config.mute_audio_in_background {
            self.sync_audio_mute(cx);
        }
    }

    fn cancel_clipboard_export(&mut self) {
        self.clipboard.cancel_export();
        self.file_export_snapshot = None;
        self.content_publication = None;
    }

    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible != visible {
            self.visible = visible;
            self.sync_surface_visibility(cx);
            if !visible {
                self.prompt_resume = None;
                self.flush_pending_view(cx);
                #[cfg(target_os = "linux")]
                self.clear_monitor_windows(cx);
                self.desktop_sessions = Vec::new();
                self.toolbar_focus.reset_return();
                self.suspend_metrics();
                self.invalidate_frame_acknowledgements();
                self.menu = None;
                self.cancel_clipboard_export();
                self.suspend_control(cx);
                self.displays.cancel_debounce();
            } else {
                self.request_resize(cx);
            }
            cx.notify();
        }
    }

    pub fn set_locked(&mut self, locked: bool, cx: &mut Context<Self>) {
        self.sync_display_updates();
        self.sync_monitor_watch(cx);
        self.notify_application_lock(locked, cx);
        self.send(RdpCommand::SetLocked(locked), cx);
        if locked {
            #[cfg(target_os = "linux")]
            self.clear_monitor_windows(cx);
            self.toolbar_focus.reset_return();
            self.suspend_metrics();
            self.invalidate_frame_acknowledgements();
            self.menu = None;
            self.release_control(cx);
            self.cancel_remote_file_receive(cx);
            let revision = self.clipboard.begin();
            self.clipboard.remote = None;
            self.clipboard.remote_content = None;
            self.clipboard.clear_files();
            self.send(
                RdpCommand::Clipboard {
                    revision,
                    action: RdpClipboardAction::CancelFiles,
                },
                cx,
            );
            self.displays.cancel_debounce();
        } else {
            self.request_resize(cx);
        }
        self.sync_audio_mute(cx);
        cx.notify();
    }

    pub fn apply_settings(&mut self, _: &Settings, cx: &mut Context<Self>) {
        // Keep the selected session while refreshing desktop, group and tunnel names.
        self.desktop_labels_dirty = true;
        cx.notify();
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.flush_pending_view(cx);
        self.close_application_windows(cx);
        self.disconnect();
        self.closed = true;
        self.event_task = None;
        self.frame_task = None;
        self.pointer_task = None;
        self.frames = None;
        // on_release_in removes the texture with access to the current window.
        cx.notify();
    }

    pub(in crate::app) fn active_transfer(&self) -> Option<(Source, Direction)> {
        if self.closed || self.state != State::Connected {
            return None;
        }
        if let Some(download) = &self.incoming_files
            && download.active()
        {
            return Some((Source::RdpReceive(download.offer_id), Direction::Download));
        }
        self.clipboard
            .active_upload()
            .map(|source| (source, Direction::Upload))
    }

    pub(in crate::app) fn request_reconnect(&self, cx: &mut Context<Self>) {
        if self.can_retry_now() {
            cx.emit(PaneEvent::Reconnect(self.index));
        }
    }

    pub(in crate::app) fn request_disconnect(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.confirm_disconnect(self.menu_control(), window, cx);
    }

    fn confirm_disconnect(
        &mut self,
        resume: Option<control::ResumeControl>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((source, direction)) = self.active_transfer() else {
            self.disconnect_if_running(cx);
            return;
        };
        let Some(permit) = self.begin_local_prompt(resume, cx) else {
            return;
        };
        let session_epoch = self.session_epoch;
        let mut warnings = Vec::new();
        direction.append_warning(&mut warnings);
        transfer::confirm_disconnect(
            &self.operation_target(),
            warnings,
            permit,
            window,
            cx,
            move |view, decision, window, cx| {
                if view.window_state.handle != window.window_handle()
                    || view.session_epoch != session_epoch
                {
                    return;
                }
                if decision == transfer::DisconnectDecision::Cancel {
                    view.resume_after_prompt(window, cx);
                    return;
                }
                view.prompt_resume = None;
                if decision == transfer::DisconnectDecision::Confirm
                    && view
                        .active_transfer()
                        .is_none_or(|(current, _)| current == source)
                {
                    view.disconnect_if_running(cx);
                }
            },
        );
    }

    pub(in crate::app) fn disconnect_if_running(&mut self, cx: &mut Context<Self>) {
        if self.is_running() {
            self.close_application_windows(cx);
            self.disconnect();
            cx.emit(PaneEvent::Activity);
            cx.notify();
        }
    }

    pub fn set_layout_size(&mut self, size: (f32, f32), cx: &mut Context<Self>) {
        if self.layout_size != size {
            self.layout_size = size;
            self.request_resize(cx);
            cx.notify();
        }
    }

    pub(in crate::app) fn operation_target(&self) -> String {
        format!(
            "{} · {}",
            ui::display_name(&self.title),
            ui::escaped_name(&self.target())
        )
    }

    fn target(&self) -> String {
        use crate::app::route_labels::{host, rdp_login};
        rdp_login(&self.config, host(&self.config.host, self.config.port))
    }

    fn set_unread(&mut self, unread: bool) {
        if self.unread != unread {
            self.unread = unread;
            self.sync_display_updates();
        }
    }

    fn sync_display_updates(&self) {
        if let Some(sender) = &self.sender {
            let visible = self.desktop_window_visible();
            sender.set_desktop_renderer_visible(
                self.config.remote_app.is_none() && self.visible && visible,
            );
            sender.set_display_updates(desktop_updates_allowed(visible, self.visible, self.unread));
        }
    }

    fn toggle_desktop_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "linux")]
        if self.toggle_monitor_windows(window, cx) {
            return;
        }
        let _ = cx;
        window.toggle_fullscreen();
    }

    fn surface_visible(&self) -> bool {
        self.visible && self.window_state.content_visible()
    }

    /// Main-window painting is local to GPUI. A second Wayland surface can
    /// keep consuming the desktop while the compositor suspends that window.
    fn desktop_window_visible(&self) -> bool {
        #[cfg(target_os = "linux")]
        if self.auxiliary_activity().visible() {
            return true;
        }
        self.window_state.content_visible()
    }

    fn application_active(&self) -> bool {
        self.config.remote_app.is_some() && self.applications.active.is_some()
    }

    fn session_visible(&self) -> bool {
        (self.visible && self.desktop_window_visible())
            || (self.application_active() && !self.window_state.is_locked())
    }

    fn input_enabled(&self) -> bool {
        #[cfg(feature = "rdp-enterprise")]
        if self.sharing.is_some_and(|s| !s.interactive || s.paused) {
            return false;
        }
        self.session_visible()
            && self.menu.is_none()
            && self.state == State::Connected
            && !self.stale_desktop
            && !self.window_state.prompts.is_busy()
            && !self.closed
    }

    fn send(&mut self, command: RdpCommand, cx: &mut Context<Self>) -> bool {
        if self.window_state.is_locked()
            && !matches!(
                &command,
                RdpCommand::ReleaseAll
                    | RdpCommand::SetLocked(_)
                    | RdpCommand::SetAudioMuted(true)
                    | RdpCommand::CancelReceiveFiles { .. }
                    | RdpCommand::Clipboard {
                        action: RdpClipboardAction::Cancel | RdpClipboardAction::CancelFiles,
                        ..
                    }
            )
        {
            return false;
        }
        if command.interrupts_clipboard_read() || matches!(command, RdpCommand::PasteRemote(_)) {
            let pending = self.file_clipboard_read.is_some();
            self.cancel_file_clipboard_read();
            if pending {
                cx.emit(PaneEvent::Activity);
                cx.notify();
            }
        }
        let Some(sender) = &self.sender else {
            return false;
        };
        use rustterm::rdp::RdpError;
        match sender.try_send(command) {
            Ok(()) => return true,
            // The command receiver closes before the worker delivers its final
            // event. Keep that event authoritative for diagnostics and retries.
            Err(RdpError::Disconnected) => return false,
            Err(error @ RdpError::FileSelection) => {
                self.window_state
                    .record(error.diagnostic_code(), self.index);
                self.clipboard.feedback = Some(clipboard::Feedback::Rejected(error));
            }
            Err(error @ RdpError::InputBusy) => {
                self.window_state
                    .record(error.diagnostic_code(), self.index);
                // The mailbox reserves a release after accepted input. Release
                // local capture too, so a rejected key cannot leave held state
                // or an unfinished clipboard gesture on either side.
                self.drop_control();
                self.clipboard.begin();
                self.file_export_snapshot = None;
                self.notice = Some(i18n_key::RDP_RDP_INPUT_IS_TEMPORARILY_BUSY_PLEASE_RETRY);
            }
            Err(error) => {
                self.close_application_windows(cx);
                self.finish_connection(Err(error));
            }
        }
        cx.emit(PaneEvent::Activity);
        cx.notify();
        false
    }

    fn disconnect(&mut self) {
        self.menu = None;
        self.finish_connection(Ok(()));
    }

    fn presentation_failed(&mut self, error: rustterm::rdp::RdpError) {
        self.menu = None;
        self.finish_connection(Err(error));
    }

    #[cfg(any(windows, target_os = "linux"))]
    pub(in crate::app) fn physical_layout(
        &self,
    ) -> Option<&Arc<rustterm::rdp::monitors::PhysicalLayout>> {
        self.physical_layout.as_ref()
    }

    pub fn has_desktop(&self) -> bool {
        self.config.remote_app.is_none()
    }

    pub fn view_state(&self) -> RdpViewState {
        RdpViewState {
            mode: self.zoom,
            pan: self.pan.saved(),
            toolbar_pinned: self.toolbar_pinned,
            toolbar_metrics: self.toolbar_metrics,
        }
    }

    pub(in crate::app) fn take_pending_view(&mut self) -> Option<RdpViewState> {
        self.pan_save.take().map(|_| self.view_state())
    }

    fn flush_pending_view(&mut self, cx: &mut Context<Self>) {
        if self.pan_save.is_some() {
            self.save_view(cx);
        }
    }

    fn display_changed(&mut self, cx: &mut Context<Self>) {
        self.save_view(cx);
        cx.notify();
    }

    fn save_view(&mut self, cx: &mut Context<Self>) {
        self.pan_save = None;
        cx.emit(PaneEvent::RdpViewChanged {
            index: self.index,
            view: self.view_state(),
        });
    }

    fn pan_changed(&mut self, cx: &mut Context<Self>) {
        // Repaint every movement, but save the configuration once the gesture stops.
        self.pan_save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(180))
                .await;
            let _ = this.update(cx, |view, cx| view.save_view(cx));
        }));
        cx.notify();
    }

    fn pan_limits(&self, viewport: Bounds<Pixels>) -> (f32, f32) {
        if self.zoom != Zoom::Actual {
            return (0., 0.);
        }
        // A resize announcement can precede its frame. Use the same extent as painting
        // and pointer hit testing, including the one-point minimum for a tiny pane.
        let overflow = |pixels: u16, extent: Pixels| {
            (f32::from(pixels) - f32::from(extent).max(1.) * self.device_scale).max(0.)
        };
        (
            overflow(self.image_size.0, viewport.size.width),
            overflow(self.image_size.1, viewport.size.height),
        )
    }

    fn pan_offset(&self, viewport: Bounds<Pixels>) -> (f32, f32) {
        let (width, height) = self.pan_limits(viewport);
        (self.pan.x * width, self.pan.y * height)
    }
}

// Retain each axis as a fraction of its overflow, even when a larger viewport
// temporarily fits the desktop. Quantize only when persisting the view.
#[derive(Default)]
struct ViewportPan {
    x: f32,
    y: f32,
}

impl ViewportPan {
    fn from_saved((x, y): (u16, u16)) -> Self {
        Self {
            x: f32::from(x) / f32::from(u16::MAX),
            y: f32::from(y) / f32::from(u16::MAX),
        }
    }

    fn saved(&self) -> (u16, u16) {
        let encode = |fraction: f32| (fraction * f32::from(u16::MAX)).round() as u16;
        (encode(self.x), encode(self.y))
    }

    fn scroll(&mut self, delta: (f32, f32), limits: (f32, f32)) -> bool {
        let shift = |fraction: f32, distance: f32, limit: f32| {
            if limit > 0. && distance.is_finite() {
                (fraction - distance / limit).clamp(0., 1.)
            } else {
                fraction
            }
        };
        let x = shift(self.x, delta.0, limits.0);
        let y = shift(self.y, delta.1, limits.1);
        let changed = (x, y) != (self.x, self.y);
        (self.x, self.y) = (x, y);
        changed
    }
}

fn desktop_updates_allowed(window_visible: bool, pane_visible: bool, unread: bool) -> bool {
    // Hidden tabs still receive their first change so they can mark unread.
    window_visible && (pane_visible || !unread)
}

fn resolved_desktop_scale(configured: Option<u32>, device_scale: f32) -> u32 {
    configured.unwrap_or_else(|| (device_scale * 100.).round().clamp(100., 500.) as u32)
}

fn resize_request(
    layout: (f32, f32),
    device_scale: f32,
    configured_scale: Option<u32>,
    current: Option<RdpDesktopLayout>,
) -> Option<RdpDesktopLayout> {
    let next = RdpDesktopLayout {
        size: resize_dimensions(layout, device_scale)?,
        desktop_scale: resolved_desktop_scale(configured_scale, device_scale),
    };
    (Some(next) != current).then_some(next)
}

fn resize_dimensions((width, height): (f32, f32), device_scale: f32) -> Option<(u16, u16)> {
    let height = height - ui::PANE_HEADER_HEIGHT;
    (width > 0. && height > 0. && width.is_finite() && height.is_finite()).then(|| {
        let (width, height) = (f64::from(width), f64::from(height));
        let min_scale = (320. / width).max(200. / height);
        let max_axis = f64::from(RdpConfig::MAX_DESKTOP_AXIS);
        let max_area_scale = (RdpConfig::MAX_DESKTOP_PIXELS as f64 / (width * height)).sqrt();
        let scale = f64::from(device_scale)
            .max(min_scale)
            .min(max_axis / width.max(height))
            .min(max_area_scale);
        // MS-RDPEDISP requires even widths. Cap height using the final width so
        // rounding either axis cannot put the frame over the allocation budget.
        let width = (width * scale).round().clamp(320., max_axis) as u16 & !1;
        let max_height = RdpConfig::MAX_DESKTOP_PIXELS / usize::from(width);
        let height = (height * scale)
            .round()
            .clamp(200., max_axis.min(max_height as f64));
        (width, height as u16)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_tabs_keep_their_first_unread_change_and_hidden_windows_pause_immediately() {
        for unread in [false, true] {
            for pane_visible in [false, true] {
                assert!(!desktop_updates_allowed(false, pane_visible, unread));
            }
            assert!(desktop_updates_allowed(true, true, unread));
        }
        assert!(desktop_updates_allowed(true, false, false));
        assert!(!desktop_updates_allowed(true, false, true));
    }

    #[test]
    fn remote_resize_excludes_one_connection_bar() {
        let header = ui::PANE_HEADER_HEIGHT;
        assert_eq!(
            resize_dimensions((1280., 720. + header), 1.),
            Some((1280, 720))
        );
        assert_eq!(
            resize_dimensions((1280., 680. + header), 1.),
            Some((1280, 680))
        );
        assert_eq!(resize_dimensions((0., 720. + header), 1.), None);
        assert_eq!(resize_dimensions((1280., header), 1.), None);
    }

    #[test]
    fn dynamic_layout_follows_server_size_changes_after_the_requested_size_is_displayed() {
        let mut last = LastResize::Settled;
        let viewport = (1280., 720. + ui::PANE_HEADER_HEIGHT);
        let requested = RdpDesktopLayout {
            size: (1280, 720),
            desktop_scale: 100,
        };
        last.queued(requested.size, (800, 600));
        for (received, next) in [
            ((800, 600), None),
            ((1024, 768), None),
            (requested.size, None),
            ((800, 600), Some(requested)),
        ] {
            last.observed(received);
            assert_eq!(
                resize_request(viewport, 1., None, last.current(received, 100)),
                next,
                "received {received:?}"
            );
            if let Some(request) = next {
                last.queued(request.size, received);
            }
        }
        assert_eq!(
            resize_request(viewport, 1., None, last.current((800, 600), 100)),
            None
        );
    }

    #[test]
    fn changing_only_dpi_and_reversing_an_in_flight_resize_track_the_displayed_size() {
        let small = (800, 600);
        let large = (1280, 720);
        let mut last = LastResize::Settled;
        last.queued(small, small);
        assert_eq!(last.current(large, 150).unwrap().size, large);
        last.queued(large, small);
        last.queued(small, small);
        last.observed(large);
        assert_eq!(last.current(large, 150).unwrap().size, small);
        last.observed(small);
        assert_eq!(last.current(large, 150).unwrap().size, large);
    }

    #[test]
    fn moving_to_a_different_dpi_monitor_updates_the_layout_at_the_same_pixel_size() {
        let current = RdpDesktopLayout {
            size: (1920, 1080),
            desktop_scale: 100,
        };
        let viewport = (1280., 720. + ui::PANE_HEADER_HEIGHT);
        let expected = RdpDesktopLayout {
            desktop_scale: 150,
            ..current
        };
        assert_eq!(
            resize_request(viewport, 1.5, None, Some(current)),
            Some(expected)
        );
        assert_eq!(resize_request(viewport, 1.5, None, Some(expected)), None);
        assert_eq!(
            resize_request(viewport, 1.5, Some(100), Some(current)),
            None
        );
        let after_cancellation =
            LastResize::Cancelled.current(expected.size, expected.desktop_scale);
        assert_eq!(
            resize_request(viewport, 1.5, None, after_cancellation),
            Some(expected)
        );
    }

    #[test]
    fn hidpi_desktop_uses_physical_pixels_without_scaling_the_connection_bar() {
        assert_eq!(resolved_desktop_scale(None, 1.25), 125);
        assert_eq!(resolved_desktop_scale(None, 2.), 200);
        let height = 720. + ui::PANE_HEADER_HEIGHT;
        assert_eq!(resize_dimensions((1280., height), 2.), Some((2560, 1440)));
        assert_eq!(resize_dimensions((1281., height), 1.25), Some((1600, 900)));
        assert_eq!(
            resize_dimensions((2560., 1440. + ui::PANE_HEADER_HEIGHT), 2.),
            Some((5120, 2880))
        );
    }
}
