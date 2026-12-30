use super::{Modal, Workspace};
use crate::app::Startup;
use crate::app::forms::SettingsSection;
use crate::app::layout::Axis;
use crate::app::pane::Pane;
use crate::app::text_input::{InputEvent, TextInput};
use crate::app::ui;
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Entity, KeyDownEvent, MouseDownEvent, MouseMoveEvent, Subscription,
    Window, canvas, div, px, rgb,
};
use rustterm::config::Secret;
use rustterm::i18n::messages as i18n_key;
use rustterm::i18n::{Message, tr};
use std::time::Duration;

use crate::app::forms::LockChange;
use gpui::{DispatchPhase, ScrollEvent, Task};
use rustterm::{app_lock, config::AppLockConfig};
use std::time::Instant;

pub(super) struct LockState {
    pub(super) locked: bool,
    password: Entity<TextInput>,
    sidebar_input: Option<gpui::WeakFocusHandle>,
    unlock_hash: Option<String>,
    pending_initial: Option<Startup>,
    busy: bool,
    pub(super) error: Option<Message>,
    failures: u32,
    retry_at: Instant,
    _subscription: Subscription,
    idle_task: Option<Task<()>>,
    retry_task: Option<Task<()>>,
    operation: Option<Task<()>>,
}

impl LockState {
    pub(super) fn new(config: &AppLockConfig, cx: &mut Context<Workspace>) -> Self {
        let password = cx.new(|cx| {
            let mut input = TextInput::new("", true, cx);
            input.set_large(true, cx);
            input.set_password_visibility_toggle(true, cx);
            input
        });
        let subscription = Workspace::subscribe_hosted(
            |ws| Some(ws.primary.state.handle),
            &password,
            cx,
            |this, field, event, window, cx| match event {
                InputEvent::Submit => this.unlock_workspace(window, cx),
                InputEvent::Changed => {
                    this.lock_screen.error = None;
                    field.update(cx, |input, cx| input.set_invalid(false, cx));
                    cx.notify();
                }
                InputEvent::Rejected(message) => {
                    this.lock_screen.error = Some((*message).into());
                    cx.notify();
                }
            },
        );
        Self {
            locked: config.password_hash.is_some(),
            unlock_hash: config.password_hash.clone(),
            password,
            sidebar_input: None,
            pending_initial: None,
            busy: false,
            error: None,
            failures: 0,
            retry_at: Instant::now(),
            _subscription: subscription,
            idle_task: None,
            retry_task: None,
            operation: None,
        }
    }
}

impl Workspace {
    pub(super) fn can_change_lock_settings(&mut self, cx: &mut Context<Self>) -> bool {
        if self.can_verify_lock(cx) {
            true
        } else {
            self.primary.ui.dialog.error = self.lock_screen.error.take();
            false
        }
    }

    pub(super) fn reject_lock_change(
        &mut self,
        generation: usize,
        error: LockChangeError,
        field: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Count failed attempts even when the originating settings dialog has closed.
        let incorrect = matches!(error, LockChangeError::IncorrectPassword);
        let message = if incorrect {
            self.rejected_password();
            self.lock_screen.error.take()
        } else {
            Some(Message::from_error(error))
        };
        if generation != self.modal_generation {
            return;
        }
        if incorrect
            && !self.lock_screen.locked
            && let Some(Modal::Settings(form)) = &self.primary.ui.dialog.modal
            && let Some(message) = &message
            && form.update(cx, |form, cx| {
                form.reveal_field(field, message.clone(), window, cx)
            })
        {
            self.primary.ui.dialog.error = None;
            return;
        }
        self.primary.ui.dialog.error = message;
        self.restore_focus(window, cx);
    }

    pub(super) fn apply_lock_settings(&mut self, settings: AppLockConfig, cx: &mut Context<Self>) {
        self.config.app_lock = settings;
        if self.lock_screen.locked && self.config.app_lock.password_hash.is_some() {
            self.lock_screen.unlock_hash = self.config.app_lock.password_hash.clone();
        }
        self.lock_screen.failures = 0;
        self.lock_screen.retry_at = Instant::now();
        self.lock_screen.retry_task = None;
        self.note_activity();
        self.schedule_idle_lock(cx);
    }

    pub(super) fn focus_lock_password(&self, window: &mut Window, cx: &mut App) {
        self.lock_screen
            .password
            .read(cx)
            .focus_handle()
            .focus(window, cx);
    }

    fn set_lock_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        self.lock_screen.busy = busy;
        self.lock_screen
            .password
            .update(cx, |input, cx| input.set_read_only(busy, cx));
    }

    pub(super) fn close_locked(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.lock_screen.busy
            || self.modal_saving
            || self.pending_credentials > 0
            || self.confirming_close
        {
            return false;
        }
        if self.save_failed() && !self.pending_saves() {
            self.lock_screen.error = Some(
                i18n_key::TERMINAL_COULD_NOT_SAVE_SETTINGS_UNLOCK_TO_REVIEW_THE_ERROR_AND.into(),
            );
            cx.notify();
            return false;
        }
        if self.flush_pending_workspace(cx) || self.pending_saves() {
            self.confirming_close = true;
            self.set_lock_busy(true, cx);
            cx.spawn_in(window, async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(100))
                        .await;
                    let waiting = this
                        .update(cx, |this, _| this.pending_saves())
                        .unwrap_or(false);
                    if !waiting {
                        break;
                    }
                }
                let _ = Self::update_host(&this, cx.window_handle(), cx, |this, window, cx| {
                    this.confirming_close = false;
                    this.set_lock_busy(false, cx);
                    this.close_locked(window, cx);
                });
            })
            .detach();
            cx.notify();
            return false;
        }
        self.begin_shutdown(cx);
        self.finish_exit(false, window, cx)
    }
    pub(super) fn initialize_lock(
        &mut self,
        startup: Startup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.lock_screen.locked {
            self.primary.state.set_locked(true);
            self.lock_screen.pending_initial = Some(startup);
            window.set_window_title(&format!("RustTerm — {}", tr(i18n_key::SETTINGS_LOCKED)));
            self.lock_screen
                .password
                .read(cx)
                .focus_handle()
                .focus(window, cx);
        } else {
            self.open_initial(startup, window, cx);
            self.schedule_idle_lock(cx);
        }
    }

    fn open_initial(&mut self, startup: Startup, window: &mut Window, cx: &mut Context<Self>) {
        let Startup {
            profile: initial,
            rdp_file,
            panes,
            restore,
            ..
        } = startup;
        if self.restore_saved_workspace(restore, window, cx) {
            return;
        }
        self.opening_initial_tabs = true;
        self.open_profile(initial.clone(), None, window, cx);
        if panes == 4 {
            let first = self.primary.focused();
            for (target, axis) in [(first, Axis::Horizontal), (first, Axis::Vertical)] {
                self.open_profile_at(initial.clone(), None, Some((target, axis)), window, cx);
            }
            let second = self
                .primary
                .visible_ids()
                .find(|id| *id != first && *id != self.primary.focused());
            if let Some(target) = second {
                self.open_profile_at(initial, None, Some((target, Axis::Vertical)), window, cx);
            }
        }
        self.opening_initial_tabs = false;
        if let Some(path) = rdp_file {
            self.open_rdp_file(path, window, cx);
        }
    }

    pub(super) fn note_activity(&mut self) {
        if !self.lock_screen.locked {
            self.primary.state.note_input();
        }
    }

    fn schedule_idle_lock(&mut self, cx: &mut Context<Self>) {
        self.lock_screen.idle_task = None;
        if self.lock_screen.locked
            || self.config.app_lock.password_hash.is_none()
            || self.config.app_lock.idle_minutes == 0
        {
            return;
        }
        self.lock_screen.idle_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let remaining = this
                    .update(cx, |this, _| {
                        if this.lock_screen.locked || this.config.app_lock.idle_minutes == 0 {
                            None
                        } else {
                            Some(
                                Duration::from_secs(
                                    u64::from(this.config.app_lock.idle_minutes) * 60,
                                )
                                .saturating_sub(this.primary.state.idle_time()),
                            )
                        }
                    })
                    .ok()
                    .flatten();
                let Some(remaining) = remaining else { return };
                if remaining.is_zero() {
                    let _ = Self::update_primary(&this, cx, Self::lock_workspace);
                    return;
                }
                cx.background_executor().timer(remaining).await;
            }
        }));
    }

    pub(super) fn lock_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.lock_screen.locked || self.closing {
            return;
        }
        self.release_rdp_control(cx);
        let Some(hash) = self.config.app_lock.password_hash.clone() else {
            self.open_settings(SettingsSection::Security, window, cx);
            return;
        };
        cx.stop_active_drag(window);
        self.remember_pane_input(window, cx);
        self.lock_screen.sidebar_input = window
            .focused(cx)
            .filter(|input| self.sidebar_focus.contains(input, window))
            .map(|input| input.downgrade());
        self.persist_workspace(cx);
        self.lock_git_sync();
        self.lock_screen.locked = true;
        self.primary.history.cancel();
        self.primary.ui.suspend();
        self.probe_auth
            .prompt
            .update(cx, |prompt, cx| prompt.suspend(cx));
        for entry in self.panes.entries_mut() {
            entry.ui.login_saves.clear();
            if let Some(auth) = &entry.authentication {
                auth.prompt.update(cx, |prompt, cx| prompt.suspend(cx));
            }
        }
        self.lock_screen.unlock_hash = Some(hash);
        self.lock_screen.error = None;
        self.lock_screen
            .password
            .update(cx, |input, cx| input.clear(cx));
        self.primary.state.set_locked(true);
        for host in self.detached.values() {
            let handle = host.state.handle;
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, cx| {
                    crate::app::ui::prompt::dismiss(window, cx);
                    window
                        .set_window_title(&format!("RustTerm — {}", tr(i18n_key::SETTINGS_LOCKED)));
                    window.refresh();
                });
            });
        }
        if crate::app::ui::prompt::dismiss(window, cx) {
            // GPUI restores the focus that preceded a prompt when it closes.
            let owner = cx.weak_entity();
            window.defer(cx, move |window, cx| {
                let _ = owner.update(cx, |ws, cx| {
                    if ws.lock_screen.locked {
                        ws.focus_lock_password(window, cx);
                    }
                });
            });
        }
        self.cancel_profile_test(cx);
        for pane in self.panes.values() {
            pane.set_locked(true, cx);
            pane.set_visible(false, cx);
        }
        if let Some(Modal::Settings(form)) = &self.primary.ui.dialog.modal {
            form.update(cx, |form, cx| form.clear_lock_secrets(cx));
        }
        if let Some(Modal::Profile { form, .. }) = &self.primary.ui.dialog.modal {
            form.update(cx, |form, cx| form.clear_sensitive(cx));
        }
        self.sidebar_overlay_requested = false;
        for host in self.detached.values_mut() {
            host.history.cancel();
            host.ui.suspend();
        }
        window.set_window_title(&format!("RustTerm — {}", tr(i18n_key::SETTINGS_LOCKED)));
        self.lock_screen
            .password
            .read(cx)
            .focus_handle()
            .focus(window, cx);
        self.refresh_lock_retry(cx);
        cx.notify();
    }

    fn can_verify_lock(&mut self, cx: &mut Context<Self>) -> bool {
        if self.lock_screen.busy {
            return false;
        }
        if Instant::now() < self.lock_screen.retry_at {
            self.lock_screen.error =
                Some(i18n_key::SETTINGS_TOO_MANY_ATTEMPTS_WAIT_A_MOMENT_AND_TRY_AGAIN.into());
            cx.notify();
            return false;
        }
        true
    }

    fn rejected_password(&mut self) {
        self.lock_screen.failures = self.lock_screen.failures.saturating_add(1);
        self.lock_screen.retry_at = Instant::now() + retry_delay(self.lock_screen.failures);
        self.lock_screen.error = Some(i18n_key::SETTINGS_INCORRECT_LOCK_PASSWORD.into());
    }

    fn refresh_lock_retry(&mut self, cx: &mut Context<Self>) {
        self.lock_screen.retry_task = None;
        let deadline = self.lock_screen.retry_at;
        if deadline <= Instant::now() {
            return;
        }
        self.lock_screen.retry_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                cx.background_executor()
                    .timer(remaining.min(Duration::from_secs(1)))
                    .await;
                let locked = this.update(cx, |this, cx| {
                    cx.notify();
                    this.lock_screen.locked
                });
                if !matches!(locked, Ok(true)) {
                    break;
                }
            }
        }));
    }

    fn unlock_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let password = self.lock_screen.password.read(cx);
        if !self.lock_screen.locked
            || self.modal_saving
            || password.has_pending_input()
            || password.accepted_value().is_none_or(str::is_empty)
            || Instant::now() < self.lock_screen.retry_at
            || !self.can_verify_lock(cx)
        {
            return;
        }
        let Some(hash) = self.lock_screen.unlock_hash.clone() else {
            return;
        };
        let password = Secret::new(self.lock_screen.password.read(cx).value().to_owned());
        self.set_lock_busy(true, cx);
        self.lock_screen.error = None;
        let task = cx
            .background_executor()
            .spawn(async move { (app_lock::verify(password.expose(), &hash), password) });
        self.lock_screen.operation = Some(cx.spawn_in(window, async move |this, cx| {
            let (result, password) = task.await;
            let _ = Self::update_host(&this, cx.window_handle(), cx, |this, window, cx| {
                this.lock_screen
                    .password
                    .update(cx, |input, cx| input.clear(cx));
                this.set_lock_busy(false, cx);
                match result {
                    Ok(true) => {
                        this.lock_screen.locked = false;
                        this.lock_screen.unlock_hash = None;
                        this.lock_screen.failures = 0;
                        this.lock_screen.retry_at = Instant::now();
                        this.lock_screen.retry_task = None;
                        this.primary.state.set_locked(false);
                        this.unlock_git_sync(password, cx);
                        for pane in this.panes.values() {
                            pane.set_locked(false, cx);
                        }
                        if let Some(startup) = this.lock_screen.pending_initial.take() {
                            this.open_initial(startup, window, cx);
                        } else {
                            this.resume_workspace(window, cx);
                        }
                        this.note_activity();
                        this.schedule_idle_lock(cx);
                    }
                    Ok(false) => {
                        this.rejected_password();
                        this.lock_screen
                            .password
                            .update(cx, |input, cx| input.set_invalid(true, cx));
                        this.refresh_lock_retry(cx);
                    }
                    Err(error) => this.lock_screen.error = Some(Message::from_error(error)),
                }
                if this.lock_screen.locked {
                    this.lock_screen
                        .password
                        .read(cx)
                        .focus_handle()
                        .focus(window, cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn resume_workspace(&mut self, window: &mut Window, cx: &mut App) {
        // The sidebar can disappear if the window was resized while locked.
        let sidebar = self
            .lock_screen
            .sidebar_input
            .take()
            .and_then(|input| input.upgrade())
            .filter(|_| {
                !self.primary.immersive
                    && self
                        .panel_layout(window, self.utility_is_open(), cx)
                        .sidebar_visible
            });
        self.sync_tab_selection(sidebar.is_none(), window, cx);
        if let Some(input) = sidebar
            && !self.focus_foreground(window, cx)
        {
            input.focus(window, cx);
        }
    }

    pub(super) fn is_lock_shortcut(event: &KeyDownEvent) -> bool {
        let modifiers = event.keystroke.modifiers;
        event.keystroke.key == "l"
            && modifiers.control
            && modifiers.shift
            && !modifiers.alt
            && !modifiers.platform
    }

    pub(super) fn lock_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.note_activity();
        if self.lock_screen.locked {
            self.focus_lock_password(window, cx);
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if Self::is_lock_shortcut(event) {
            self.in_workspace_window(self.primary.state.handle, window, cx, Self::lock_workspace);
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    pub(super) fn render_locked(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let retry = retry_seconds(self.lock_screen.retry_at, Instant::now());
        let saving = self.modal_saving || self.confirming_close;
        let ready = !saving && !self.lock_screen.busy && retry == 0;
        let enabled = ready && !self.lock_screen.password.read(cx).value().is_empty();
        let label = if saving {
            tr(i18n_key::WORKSPACE_SAVING_CHANGES).to_owned()
        } else if self.lock_screen.busy {
            tr(i18n_key::SETTINGS_UNLOCKING).to_owned()
        } else if retry > 0 {
            rustterm::trf!(i18n_key::SETTINGS_RETRY_IN_SECONDS_S, seconds = retry)
        } else {
            tr(i18n_key::SETTINGS_UNLOCK).to_owned()
        };
        let action =
            ui::text_button_control("unlock-workspace", label, ui::ButtonStyle::Primary, enabled)
                .debug_selector(|| "unlock-workspace".into())
                .relative()
                .w_full()
                .h(px(42.))
                .flex_shrink_0()
                .rounded(px(6.))
                .text_size(px(14.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .on_mouse_down(gpui::MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(cx.listener(|this, _, window, cx| this.unlock_workspace(window, cx)))
                .when(ready && !enabled, |button| {
                    button.tooltip(ui::hint(tr(i18n_key::SETTINGS_ENTER_LOCK_PASSWORD)))
                })
                .when(ready, |button| {
                    button.child(
                        ui::icon(ui::Icon::Enter)
                            .absolute()
                            .right(px(14.))
                            .size(px(20.))
                            .text_color(rgb(ui::colors().on_accent)),
                    )
                });
        let form = div()
            .w(px(344.))
            .max_w_full()
            .my_auto()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .items_center()
            .child(
                div()
                    .h(px(32.))
                    .mb(px(28.))
                    .text_size(px(25.))
                    .line_height(px(32.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child(tr(i18n_key::SETTINGS_LOCKED)),
            )
            .child(
                div()
                    .w_full()
                    .h(px(16.))
                    .mb(px(12.))
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .text_color(rgb(ui::colors().muted))
                    .child(tr(i18n_key::SETTINGS_LOCK_PASSWORD)),
            )
            .child(self.lock_screen.password.clone())
            .child(
                div()
                    .w_full()
                    .min_h(px(36.))
                    .flex()
                    .items_center()
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .text_color(rgb(ui::colors().danger))
                    .children(self.lock_screen.error.as_ref().map(Message::render)),
            )
            .child(action);
        let frame = crate::app::window_frame::WindowFrame::new(window);
        let navigation = self.navigation_keys.clone();
        self.input_root(window, cx)
            .capture_key_down(move |event, _, cx| {
                // A successful unlock can replace this form before key-up.
                // Track form controls only, never the typed password.
                if matches!(
                    event.keystroke.key.as_str(),
                    "enter" | "return" | "space" | "tab"
                ) {
                    navigation.press(event, cx);
                }
            })
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(ui::colors().bg))
            .map(|d| frame.rounded(d))
            .overflow_hidden()
            .pb(frame.corners.bottom_left.max(frame.corners.bottom_right))
            .text_color(rgb(ui::colors().text))
            .font_family(".SystemUIFont")
            .text_size(px(13.))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if !window.default_prevented() {
                        this.focus_lock_password(window, cx);
                        window.prevent_default();
                    }
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let modifiers = event.keystroke.modifiers;
                if event.keystroke.key == "tab"
                    && !modifiers.control
                    && !modifiers.alt
                    && !modifiers.platform
                    && !this.lock_screen.password.read(cx).is_composing()
                {
                    if modifiers.shift {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                    if !this.primary.ui.root.contains_focused(window, cx) {
                        this.focus_lock_password(window, cx);
                    }
                    window.prevent_default();
                    cx.stop_propagation();
                }
                // Linux commits text through EntityInputHandler only for unconsumed keys.
            }))
            .child(self.render_titlebar(window, cx))
            .child(
                div()
                    .id("lock-scroll")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .p(px(24.))
                    .overflow_y_scroll()
                    .map(ui::preserve_scroll_axes)
                    .child(form)
                    .map(|content| ui::scrollable(content, None)),
            )
            .into_any_element()
    }

    // Register in canvas paint, before child handlers, to count scroll/motion even
    // when terminal/remote-desktop views consume the event. No redraw per motion.
    pub(super) fn activity_listener(&self, cx: &Context<Self>) -> impl IntoElement {
        let weak = cx.weak_entity();
        canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                let press = weak.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    let _ = press.update(cx, |this, cx| {
                        this.note_activity();
                        let host = this.host(window);
                        let main = window.window_handle() == this.primary.state.handle;
                        let covered = this.closing
                            || (main && (this.modal_saving || this.sidebar_overlay_active()))
                            || host.ui.menu.open.is_some()
                            || host.ui.blocks_session_change()
                            || this.active_authentication(window, cx).is_some()
                            || host.dock.overlay
                            || host.state.prompts.is_busy();
                        for id in host
                            .selected()
                            .into_iter()
                            .flat_map(|tab| tab.layout.pane_ids())
                        {
                            if let Some(Pane::Rdp(view)) = this.panes.get(&id) {
                                let release = {
                                    let view = view.read(cx);
                                    view.captures_keyboard()
                                        && (covered || !view.keeps_control_on_press(event))
                                };
                                if release {
                                    view.update(cx, |view, cx| {
                                        if covered {
                                            view.release_control(cx);
                                        } else {
                                            view.suspend_control(cx);
                                        }
                                    });
                                }
                            }
                        }
                    });
                });
                let motion = weak.clone();
                window.on_mouse_event(move |_: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = motion.update(cx, |this, _| this.note_activity());
                    }
                });
                let scroll = weak.clone();
                window.on_mouse_event(move |_: &ScrollEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = scroll.update(cx, |this, _| this.note_activity());
                    }
                });
            },
        )
        .absolute()
        .size_full()
    }
}

fn retry_delay(failures: u32) -> Duration {
    Duration::from_secs(1_u64 << failures.saturating_sub(1).min(5))
}

fn retry_seconds(deadline: Instant, now: Instant) -> u64 {
    let remaining = deadline.saturating_duration_since(now);
    remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0)
}

#[derive(Debug, thiserror::Error)]
pub(super) enum LockChangeError {
    #[error("{}", tr(i18n_key::SETTINGS_INCORRECT_LOCK_PASSWORD))]
    IncorrectPassword,
    #[error(transparent)]
    Password(#[from] app_lock::Error),
}

pub(super) fn resolve_lock_change(
    previous: &AppLockConfig,
    change: &LockChange,
) -> Result<AppLockConfig, LockChangeError> {
    if let Some(hash) = &previous.password_hash
        && !app_lock::verify(change.current.expose(), hash)?
    {
        return Err(LockChangeError::IncorrectPassword);
    }
    if !change.enabled {
        return Ok(AppLockConfig::default());
    }
    let password_hash = if change.password.expose().is_empty() && previous.password_hash.is_some() {
        previous.password_hash.clone()
    } else {
        Some(app_lock::create(change.password.expose())?)
    };
    Ok(AppLockConfig {
        password_hash,
        idle_minutes: change.idle_minutes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unlock(owner: &Entity<Workspace>, cx: &mut gpui::VisualTestContext) {
        assert!(owner.read_with(cx, |ws, _| ws.lock_screen.locked));
        cx.simulate_input("test lock");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(!owner.read_with(cx, |ws, _| ws.lock_screen.locked));
    }

    #[gpui::test]
    fn unlocking_keeps_typing_in_the_visible_connection_filter(app: &mut gpui::TestAppContext) {
        let mut config = rustterm::config::AppConfig::default();
        config.settings.sidebar_visible = true;
        let (_dir, owner, ref mut cx) = super::super::test_support::workspace(app, config);
        cx.simulate_resize(gpui::size(px(1320.), px(820.)));
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.config.app_lock.password_hash = Some(app_lock::create("test lock").unwrap());
            assert!(ws.sidebar_visible);
            ws.session_filter.read(cx).focus_handle().focus(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("build");
        owner.read_with(cx, |ws, cx| {
            assert_eq!(ws.session_filter.read(cx).value(), "build")
        });
        cx.simulate_keystrokes("ctrl-shift-l");
        cx.run_until_parked();
        unlock(&owner, cx);
        cx.simulate_input("-2");
        owner.read_with(cx, |ws, cx| {
            assert_eq!(ws.session_filter.read(cx).value(), "build-2")
        });
        cx.simulate_keystrokes("ctrl-shift-l");
        cx.run_until_parked();
        cx.simulate_resize(gpui::size(px(520.), px(720.)));
        unlock(&owner, cx);
        cx.update(|window, cx| {
            let ws = owner.read(cx);
            assert!(!ws.sidebar_visible);
            assert!(ws.session_focus(window, cx).is_focused(window));
        });
    }

    #[gpui::test]
    fn unlocking_preserves_search_in_a_detached_terminal(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.config.app_lock.password_hash = Some(app_lock::create("test lock").unwrap());
            ws.move_dragged_tab(ws.primary.selected().unwrap().id, None, None, window, cx);
        });
        cx.run_until_parked();
        let other = owner.read_with(cx, |ws, _| {
            ws.detached.values().next().unwrap().state.handle
        });
        let mut other = gpui::VisualTestContext::from_window(other, cx);
        Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
            window.activate_window();
            ws.panes[&ws.window_focus(window)].open_search(window, cx);
        });
        other.run_until_parked();
        other.simulate_input("build");
        other.simulate_keystrokes("ctrl-shift-l");
        cx.run_until_parked();
        cx.update(|window, _| window.activate_window());
        unlock(&owner, cx);
        other.update(|window, _| window.activate_window());
        other.run_until_parked();
        other.simulate_input("-2");
        other.simulate_keystrokes("ctrl-a ctrl-c");
        let copied = other.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.as_deref(), Some("build-2"));
    }

    #[gpui::test]
    fn unlocking_keeps_the_terminal_search_selection_instead_of_typing_in_the_shell(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.config.app_lock.password_hash = Some(app_lock::create("test lock").unwrap());
            ws.panes[&ws.primary.focused()].open_search(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("error X");
        cx.simulate_keystrokes("shift-left ctrl-shift-l");
        cx.run_until_parked();
        unlock(&owner, cx);
        cx.simulate_input("42");
        cx.simulate_keystrokes("ctrl-a ctrl-c");
        let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.as_deref(), Some("error 42"));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn unlocking_restores_the_detached_rdp_desktop_and_its_actions(app: &mut gpui::TestAppContext) {
        use crate::app::rdp_view::RdpLaunch;
        use rustterm::config::{Profile, RdpConfig};

        const PASSWORD: &str = "fixture-password";
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        let (desktop, publish, id) = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            ws.config.app_lock.password_hash = Some(app_lock::create(PASSWORD).unwrap());
            let config = RdpConfig::default();
            let slot = ws.reserve_pane(Some(ws.primary.focused()), None);
            ws.add_rdp(
                Profile::rdp("Desktop", config.clone()),
                RdpLaunch {
                    config,
                    reconnect: None,
                    ssh: None,
                    view: None,
                    secret: Secret::new(String::new()).into(),
                },
                slot,
                window,
                cx,
            );
            let id = ws.primary.focused();
            let Pane::Rdp(view) = &ws.panes[&id] else {
                panic!("expected desktop")
            };
            let desktop = view.clone();
            let publish = desktop.update(cx, |view, _| view.simulate_desktop());
            publish(1, 255);
            ws.move_dragged_tab(
                ws.primary.tabs[ws.primary.active].id,
                None,
                None,
                window,
                cx,
            );
            (desktop, publish, id)
        });
        cx.run_until_parked();
        let host = owner.read_with(cx, |ws, _| {
            assert!(ws.primary.tabs.is_empty());
            ws.pane_window(id).unwrap()
        });
        let mut other = gpui::VisualTestContext::from_window(host, cx);
        other.update(|window, _| window.activate_window());
        other.run_until_parked();
        let painted = |cx: &gpui::VisualTestContext| {
            desktop.read_with(cx, |view, cx| {
                view.painted_recently(cx.background_executor().now())
            })
        };
        assert!(painted(&other));

        Workspace::in_test_window(&owner, cx, |ws, window, cx| ws.lock_workspace(window, cx));
        cx.run_until_parked();
        let unlock = cx.debug_bounds("unlock-workspace").unwrap();
        cx.background_executor
            .advance_clock(Duration::from_secs(7200));
        publish(2, 96);
        desktop.update(&mut cx.cx, |_, cx| cx.notify());
        other.run_until_parked();
        assert!(!painted(&other));

        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.simulate_input(PASSWORD);
        cx.simulate_click(unlock.center(), Default::default());
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| assert!(!ws.lock_screen.locked));

        other.update(|window, _| window.activate_window());
        other.run_until_parked();
        assert!(
            painted(&other),
            "new desktop frame was not painted after unlock"
        );
        let actions = other.debug_bounds("rdp-actions").unwrap();
        other.simulate_click(actions.center(), Default::default());
        // Disconnect is the last action and commits on key release.
        for key in ["end", "enter"] {
            other.simulate_keystrokes(key);
            other.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse(key).unwrap(),
            });
        }
        other.run_until_parked();
        assert!(
            !desktop.read_with(cx, |view, _| view.is_running()),
            "Disconnect did not run"
        );
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn unlock_skips_pending_and_rejected_password_replacements(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.config.app_lock.password_hash = Some(app_lock::create("fixture password").unwrap());
            ws.lock_workspace(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("previous");
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        let button = cx.debug_bounds("unlock-workspace").unwrap();
        cx.simulate_click(button.center(), Default::default());
        cx.run_until_parked();
        let no_attempt = |cx: &mut gpui::VisualTestContext| {
            owner.read_with(cx, |ws, _| {
                assert!(ws.lock_screen.locked && !ws.lock_screen.busy);
                assert_eq!(ws.lock_screen.failures, 0);
            });
        };
        no_attempt(cx);
        cx.update(|_, cx| copy.publish("replacement".into(), cx));
        cx.run_until_parked();
        owner.read_with(cx, |ws, cx| {
            assert_eq!(ws.lock_screen.password.read(cx).value(), "replacement")
        });
        crate::app::text_input::paste_oversized_text(cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        no_attempt(cx);
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn empty_password_explains_unlock_without_starting_verification(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        owner.update_in(cx, |ws, window, cx| {
            ws.config.app_lock.password_hash = Some(app_lock::create("fixture password").unwrap());
            ws.lock_workspace(window, cx);
        });
        cx.run_until_parked();
        let unlock = cx.debug_bounds("unlock-workspace").unwrap();
        cx.simulate_mouse_move(unlock.center(), None, Default::default());
        cx.run_until_parked();
        cx.background_executor.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert!(cx.debug_bounds("ui-tooltip").is_some());
        cx.simulate_click(unlock.center(), Default::default());
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert!(ws.lock_screen.locked && !ws.lock_screen.busy);
            assert_eq!(ws.lock_screen.failures, 0);
        });
    }

    #[test]
    fn countdown_stays_positive_until_retry_is_allowed() {
        let now = Instant::now();
        assert_eq!(retry_seconds(now + Duration::from_millis(1001), now), 2);
        assert_eq!(retry_seconds(now + Duration::from_secs(1), now), 1);
        assert_eq!(retry_seconds(now + Duration::from_nanos(1), now), 1);
        assert_eq!(retry_seconds(now, now), 0);
        assert_eq!(retry_seconds(now, now + Duration::from_secs(1)), 0);
    }

    #[test]
    fn repeated_password_attempts_have_a_bounded_delay() {
        assert_eq!(retry_delay(1), Duration::from_secs(1));
        assert_eq!(retry_delay(3), Duration::from_secs(4));
        assert_eq!(retry_delay(u32::MAX), Duration::from_secs(32));
    }

    #[test]
    fn lock_settings_require_current_password_and_keep_hash_for_timeout_changes() {
        let password = "settings test password";
        let previous = AppLockConfig {
            password_hash: Some(app_lock::create(password).unwrap()),
            idle_minutes: 10,
        };
        let change = |current: &str, enabled, idle_minutes| LockChange {
            current: Secret::new(current.to_owned()),
            password: Secret::new(String::new()),
            enabled,
            idle_minutes,
        };
        assert!(matches!(
            resolve_lock_change(&previous, &change("incorrect", false, 0)),
            Err(LockChangeError::IncorrectPassword)
        ));
        let updated = resolve_lock_change(&previous, &change(password, true, 20)).unwrap();
        assert_eq!(updated.password_hash, previous.password_hash);
        assert_eq!(updated.idle_minutes, 20);
        let removed = resolve_lock_change(&updated, &change(password, false, 0)).unwrap();
        assert!(removed.password_hash.is_none());
        assert_eq!(removed.idle_minutes, 0);
    }
}
