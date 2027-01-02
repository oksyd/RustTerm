use super::paint::terminal_font;
use super::{EvictedConnection, TerminalKind, TerminalView};
use crate::app::{
    interaction::WindowState,
    pane::PaneEvent,
    resize::ResizeScheduler,
    text_input::{InputEvent, TextInput},
    ui,
};
use futures_util::FutureExt;
use gpui::{Context, ScrollHandle, Window, prelude::*};
use rustterm::config::Settings;
use rustterm::i18n::messages as i18n_key;
use rustterm::i18n::tr;
use rustterm::session::{Command, FailureKind, ResizeReceipt, Session, SessionState, ZmodemPhase};
use rustterm::terminal::{ShellInteraction, Snapshot};
use std::time::{Duration, Instant};

type SessionChanges = Option<(rustterm::config::Uuid, tokio::sync::watch::Receiver<u64>)>;

fn apply_view_settings(session: &Session, settings: &Settings) {
    let _ = session.send(Command::SetHighlight(settings.highlight));
    let _ = session.send(Command::SetSelectionHighlight(
        settings.highlight_selection_matches,
    ));
    let _ = session.send(Command::SetWordDelimiters(settings.word_delimiters.clone()));
    session.set_command_output_cache(settings.cache_command_output);
    let _ = session.send(Command::SetTheme(settings.theme.clone()));
}

fn visible_shell_interaction(
    state: Option<SessionState>,
    blocked: bool,
    snapshot: Option<&Snapshot>,
) -> ShellInteraction {
    snapshot
        .filter(|snapshot| {
            state == Some(SessionState::Connected)
                && !blocked
                && !snapshot.is_read_only
                && !snapshot.alternate_screen
                && snapshot.shell.shell.is_some()
        })
        .map_or(ShellInteraction::Unknown, |snapshot| {
            snapshot.shell.interaction
        })
}

fn shell_status_key(interaction: ShellInteraction) -> Option<&'static str> {
    match interaction {
        ShellInteraction::Executing => Some(i18n_key::TERMINAL_STATUS_EXECUTING),
        ShellInteraction::HistorySearch => Some(i18n_key::TERMINAL_STATUS_HISTORY_SEARCH),
        ShellInteraction::Prompt | ShellInteraction::Editing | ShellInteraction::Unknown => None,
    }
}

fn observe_session(changes: &mut SessionChanges, session: Option<&Session>) {
    if changes.as_ref().map(|(id, _)| *id) != session.map(Session::id) {
        *changes = session.map(|session| (session.id(), session.subscribe_changes()));
    }
    if let Some((_, receiver)) = changes {
        // Mark before reading state; changes arriving during the refresh must wake us again.
        receiver.borrow_and_update();
    }
}

async fn session_changed(changes: &mut SessionChanges) {
    if let Some((_, receiver)) = changes {
        let _ = receiver.changed().await;
    } else {
        std::future::pending::<()>().await;
    }
}

const MAINTENANCE: Duration = Duration::from_millis(250);

enum NextPoll {
    // An idle live session needs no timer.
    Change,
    // Archive eviction, deferred prompts and transfer expiry can be silent.
    Maintenance,
    Frame,
    Coalesce(Duration),
}

impl NextPoll {
    fn watch_session(&self) -> bool {
        matches!(self, Self::Change | Self::Maintenance)
    }

    async fn timeout(&self, executor: &gpui::BackgroundExecutor) {
        let delay = match self {
            Self::Change => return std::future::pending().await,
            Self::Frame | Self::Maintenance => MAINTENANCE,
            Self::Coalesce(delay) => *delay,
        };
        executor.timer(delay).await;
    }
}

pub(super) struct WindowBindings {
    _subscriptions: [gpui::Subscription; 5],
    _poll: gpui::Task<()>,
}

impl TerminalView {
    pub fn new(
        index: usize,
        shell: String,
        session: anyhow::Result<Session>,
        settings: &Settings,
        window_state: WindowState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (session, error) = match session {
            Ok(session) => (Some(session), None),
            Err(error) => (
                None,
                Some(rustterm::i18n::Message::with_arg(
                    i18n_key::TERMINAL_COULD_NOT_START_ERROR,
                    "error",
                    format!("{error:#}"),
                )),
            ),
        };
        let snapshot = session.as_ref().map(Session::snapshot);
        let font = terminal_font(&settings.font_family);
        let font_size = settings.font_size;
        let (cell_width, line_height) = Self::initial_cell(settings);
        if let Some(session) = &session {
            apply_view_settings(session, settings);
            let _ = session.send(Command::SetHistoryBudget {
                lines: settings.history_lines,
                bytes: settings.history_bytes,
            });
        }
        let search_input = cx.new(|cx| {
            TextInput::new(
                i18n_key::TERMINAL_SEARCH_CURRENT_CONNECTION_OUTPUT,
                false,
                cx,
            )
        });
        search_input.update(cx, |input, cx| input.set_compact(true, cx));
        let search_subscription = cx.subscribe(&search_input, |this, _, event, cx| {
            if this.search_origin.is_some()
                && matches!(event, InputEvent::Changed | InputEvent::Rejected(_))
            {
                this.search_seed = super::search::Seed::Idle;
                this.sync_search(cx);
            }
            cx.notify();
        });
        let focus = cx.focus_handle();
        let menu_focus = cx.focus_handle();
        let poll_wake = std::sync::Arc::new(tokio::sync::Notify::new());
        let host = Self::bind_window(
            &focus,
            &menu_focus,
            &window_state,
            poll_wake.clone(),
            window,
            cx,
        );
        let output_activity = super::activity::OutputActivity::new(
            session
                .as_ref()
                .map(|run| (run.id(), run.output_revision())),
            true,
        );
        let mut view = Self {
            runs: session.into_iter().collect(),
            evicted_connection: None,
            viewed_run: 0,
            awaiting_reconnect: false,
            retry_progress: None,
            failure_card_visible: false,
            generation: 0,
            settings: settings.clone(),
            unread: false,
            output_activity,
            observed_view_revision: 0,
            observed_insert_ready: false,
            observed_alternate_screen: false,
            observed_directory: None,
            sftp_follow_override: None,
            trust_prompt: None,
            zmodem_prompt: None,
            zmodem: None,
            transfer_feedback: Default::default(),
            window_state,
            selection_drag: None,
            search_input,
            search_focus: cx.focus_handle(),
            search_command_focus: cx.focus_handle().tab_stop(true),
            search_history_focus: cx.focus_handle().tab_stop(true),
            search_navigation_focus: cx.focus_handle(),
            search_seed: super::search::Seed::Idle,
            search_origin: None,
            search_enter_pressed: false,
            search_case: false,
            search_scope: Default::default(),
            show_final_alternate: false,
            _search_subscription: search_subscription,
            snapshot,
            snapshot_task: None,
            row_cache: Default::default(),
            gutter_cache: Default::default(),
            command_task: None,
            focus,
            menu_focus,
            menu: None,
            local_keys_down: Default::default(),
            layout_actions: Default::default(),
            selected_pane_action: super::chrome::PaneMenuAction::Pane(
                crate::app::pane::PaneCommand::Split(crate::app::layout::Axis::Horizontal),
            ),
            context_menu_index: 0,
            menu_scroll: ScrollHandle::default(),
            index,
            configured_production: false,
            display_name: shell.clone(),
            shell,
            target: None,
            local_shell: None,
            kind: TerminalKind::Local,
            active_tool: None,
            header_external: false,
            compact_header: true,
            external_header: None,
            manually_disconnected: false,
            previous_directory: None,
            font,
            metrics_font_size: None,
            font_size,
            cell_width,
            line_height,
            bounds: None,
            header_bounds: None,
            menu_button: None,
            resize: ResizeScheduler::new((80, 24)),
            resize_receipt: None,
            requested_revision: 0,
            state: i18n_key::COMMON_CONNECTING.into(),
            notices: super::feedback::Notices::new(error),
            visible: true,
            surface_visible: true,
            preedit: Default::default(),
            link_pointer: None,
            link_press: None,
            paste_preview: None,
            pending_paste: None,
            copy_task: None,
            primary_copy_task: None,
            mouse_buttons: [false; 3],
            last_mouse: (0, 0),
            wheel: Default::default(),
            frame_motion: Default::default(),
            poll_wake,
            host,
        };
        view.watch_snapshot(cx);
        view.watch_command_completions(cx);
        view
    }

    fn bind_window(
        focus: &gpui::FocusHandle,
        menu_focus: &gpui::FocusHandle,
        window_state: &WindowState,
        wake: std::sync::Arc<tokio::sync::Notify>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> WindowBindings {
        // Search and other child controls select their pane. Only the terminal
        // surface itself reports focus to the running program.
        let pane_focus = cx.on_focus_in(focus, window, |this, _, cx| {
            cx.emit(PaneEvent::Focused(this.index));
        });
        let on_focus = cx.on_focus(focus, window, |this, window, cx| {
            this.poll_wake.notify_one();
            if this.visible && window.is_window_active() {
                this.report_focus(true);
            }
            cx.notify();
        });
        let on_blur = cx.on_blur(focus, window, |this: &mut Self, _, cx| {
            this.release_input();
            this.report_focus(false);
            cx.notify();
        });
        let activation = cx.observe_window_activation(window, |this: &mut Self, window, cx| {
            this.poll_wake.notify_one();
            let active = window.is_window_active();
            if !active {
                this.local_keys_down.clear();
                this.search_enter_pressed = false;
                this.primary_copy_task.take();
                this.release_input();
            }
            if this.visible && this.focus.is_focused(window) {
                this.report_focus(active);
            }
            cx.notify();
        });
        let menu_blur = cx.on_blur(menu_focus, window, |this: &mut Self, window, cx| {
            if this.menu.is_some() {
                // Deactivation blurs the menu without moving logical focus.
                // An explicit focus change to another control wins.
                if this.menu_focus.is_focused(window) {
                    this.restore_input_focus(window, cx);
                }
                this.dismiss_menu();
                cx.notify();
            }
        });
        let mut visibility = window_state.visibility.subscribe();
        let poll = cx.spawn_in(window, async move |this, cx| {
            let mut viewed_changes = None;
            let mut live_changes = None;
            let frame_pending = std::rc::Rc::new(std::cell::Cell::new(false));
            let frame_ready = std::sync::Arc::new(tokio::sync::Notify::new());
            loop {
                let Ok(Ok(next)) = cx.update(|window, cx| {
                    this.update(cx, |this, cx| {
                        let viewed = this.runs.get(this.viewed_run);
                        observe_session(&mut viewed_changes, viewed);
                        observe_session(
                            &mut live_changes,
                            this.current_run().filter(|live| {
                                viewed.is_none_or(|viewed| viewed.id() != live.id())
                            }),
                        );
                        // An eviction is a session change too. Subscribe before
                        // checking it so a concurrent eviction cannot be missed.
                        this.prune_evicted(window, cx);
                        let next = this.poll(window, cx);
                        if matches!(next, NextPoll::Frame) && !frame_pending.replace(true) {
                            let pending = frame_pending.clone();
                            let ready = frame_ready.clone();
                            window.on_next_frame(move |_, _| {
                                pending.set(false);
                                ready.notify_one();
                            });
                        }
                        next
                    })
                }) else {
                    break;
                };
                // First output after idle is handled immediately. Subsequent bursts
                // coalesce at the window's actual frame cadence, including high Hz.
                // Keep one callback if an occluded window stops delivering frames.
                tokio::select! {
                    _ = session_changed(&mut viewed_changes), if next.watch_session() => {},
                    _ = session_changed(&mut live_changes), if next.watch_session() => {},
                    _ = frame_ready.notified(), if matches!(next, NextPoll::Frame) => {},
                    _ = visibility.changed() => {},
                    _ = wake.notified() => {},
                    _ = next.timeout(cx.background_executor()) => {},
                }
            }
        });
        WindowBindings {
            _poll: poll,
            _subscriptions: [pane_focus, on_focus, on_blur, activation, menu_blur],
        }
    }

    fn next_poll(
        &self,
        view_changed: bool,
        background_output: bool,
        waiting_for_key: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> NextPoll {
        if self.surface_visible {
            if self.selection_scroll_distance() != 0.
                || (!self.show_final_alternate && self.resize.is_pending())
            {
                return NextPoll::Frame;
            }
            if view_changed {
                if !window.is_window_active() && ui::power_saving(cx) {
                    return NextPoll::Coalesce(ui::frame_interval(window, cx));
                }
                return NextPoll::Frame;
            }
        } else if background_output {
            // Update unread state immediately, then batch sustained hidden output.
            return NextPoll::Coalesce(if ui::power_saving(cx) {
                MAINTENANCE * 2
            } else {
                MAINTENANCE
            });
        }
        if self.runs.len() > 1
            || self.surface_visible
                && (waiting_for_key
                    || self.zmodem.as_ref().is_some_and(|(_, status)| {
                        matches!(status.phase, ZmodemPhase::Waiting | ZmodemPhase::Completed)
                    }))
        {
            NextPoll::Maintenance
        } else {
            NextPoll::Change
        }
    }

    pub(in crate::app) fn leave_window(&mut self) {
        self.primary_copy_task.take();
        self.release_input();
        self.report_focus(false);
        self.dismiss_menu();
    }

    pub(in crate::app) fn rehost(
        &mut self,
        state: &WindowState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.window_state = state.clone();
        self.host = Self::bind_window(
            &self.focus,
            &self.menu_focus,
            state,
            self.poll_wake.clone(),
            window,
            cx,
        );
        self.bounds = None;
        self.header_bounds = None;
        self.metrics_font_size = None;
        self.poll_wake.notify_one();
        cx.notify();
    }

    /// A tab can move or merge while file metadata or a preview is in flight.
    pub(in crate::app) fn complete_in_current_window<T: 'static>(
        terminal: &gpui::Entity<Self>,
        task: gpui::Task<T>,
        cx: &gpui::App,
        ready: impl FnOnce(T, &mut Window, &mut gpui::App) + 'static,
    ) -> gpui::Task<()> {
        let terminal = terminal.downgrade();
        cx.spawn(async move |cx| {
            let result = task.await;
            if let Ok(host) = terminal.read_with(cx, |terminal, _| terminal.window_state.handle) {
                let _ = host.update(cx, |_, window, cx| ready(result, window, cx));
            }
        })
    }

    pub fn sftp_client(&self) -> Option<rustterm::session::SftpClient> {
        // The file browser belongs to the live session, even while reading an earlier run.
        self.current_run().and_then(Session::sftp)
    }

    pub(super) fn connection_state(&self) -> Option<SessionState> {
        self.evicted_connection
            .as_ref()
            .map(|connection| connection.state.clone())
            .or_else(|| self.current_run().map(Session::state))
    }

    pub(in crate::app) fn connection_failed(&self) -> bool {
        matches!(self.connection_state(), Some(SessionState::Failed { .. }))
    }

    pub(in crate::app) fn connection_error(&self) -> Option<String> {
        match self.connection_state()? {
            SessionState::Failed { kind, message } if message.is_empty() => {
                Some(failure_label(kind).into())
            }
            SessionState::Failed { message, .. } => Some(message),
            _ => None,
        }
    }

    pub(in crate::app) fn is_connecting(&self) -> bool {
        matches!(self.connection_state(), Some(SessionState::Connecting))
    }

    pub(in crate::app) fn is_authenticating(&self) -> bool {
        matches!(
            self.connection_state(),
            Some(SessionState::WaitingAuthentication)
        )
    }

    pub fn is_running(&self) -> bool {
        self.connection_state()
            .is_some_and(|state| state.is_running())
    }

    pub fn refused_shell_run(&self) -> Option<rustterm::config::Uuid> {
        let SessionState::Failed {
            kind: FailureKind::ShellIntegrationRefused,
            ..
        } = self.connection_state()?
        else {
            return None;
        };
        self.connection_run()
    }

    pub(in crate::app) fn connection_run(&self) -> Option<rustterm::config::Uuid> {
        self.evicted_connection
            .as_ref()
            .map(|connection| connection.id)
            .or_else(|| self.current_run().map(Session::id))
    }

    /// The newest run owns the connection even while the user browses an older run.
    pub fn connection_status_text(&self) -> String {
        self.connection_state()
            .map(|state| match state {
                SessionState::Failed { .. } if self.is_ssh() => {
                    tr(i18n_key::COMMON_CONNECTION_FAILED).into()
                }
                state => state_label(state),
            })
            .unwrap_or_else(|| {
                if self.is_ssh() && self.notices.error().is_some() {
                    tr(i18n_key::COMMON_CONNECTION_FAILED).to_owned()
                } else {
                    tr(&self.state).to_owned()
                }
            })
    }

    fn needs_attention(&self) -> bool {
        // Before the first run the error is the connection state itself.
        if self.runs.is_empty() {
            self.notices.error().is_some()
        } else {
            self.notices.active_error().is_some()
        }
    }

    /// The status bar also describes the buffer currently on screen.
    pub fn status_text(&self) -> String {
        let mut label = self.connection_status_text();
        let attention = self.needs_attention();
        if attention && !(self.is_ssh() && self.runs.is_empty()) {
            label.push_str(tr(i18n_key::TERMINAL_STATUS_ATTENTION_NEEDED));
        }
        if self.show_final_alternate {
            label.push_str(tr(i18n_key::TERMINAL_STATUS_FINAL_ALTERNATE_READ_ONLY));
        } else if self.viewing_archive()
            || self
                .runs
                .get(self.viewed_run)
                .is_some_and(Session::is_read_only)
        {
            label.push_str(tr(i18n_key::TERMINAL_STATUS_READ_ONLY_HISTORY));
        } else if !attention
            && self
                .runs
                .get(self.viewed_run)
                .is_some_and(|run| run.state() == SessionState::Connected)
            && self.snapshot.as_ref().is_some_and(|s| s.alternate_screen)
        {
            label.push_str(tr(i18n_key::TERMINAL_STATUS_ALTERNATE_SCREEN));
        } else if let Some(key) = shell_status_key(self.shell_interaction()) {
            label.push_str(tr(key));
        }
        if let Some(snapshot) = &self.snapshot {
            if snapshot.viewport_evicted {
                label.push_str(tr(i18n_key::TERMINAL_STATUS_VIEW_POSITION_EVICTED));
            } else if snapshot.display_offset > 0 {
                label.push_str(tr(i18n_key::TERMINAL_STATUS_FOLLOWING_PAUSED));
            }
            if snapshot.selection_invalidated {
                label.push_str(tr(i18n_key::TERMINAL_STATUS_SELECTION_CANCELLED));
            }
        }
        label
    }

    fn shell_interaction(&self) -> ShellInteraction {
        let run = self.runs.get(self.viewed_run);
        visible_shell_interaction(
            run.map(Session::state),
            self.needs_attention()
                || self.show_final_alternate
                || run.is_some_and(Session::is_read_only),
            self.snapshot.as_deref(),
        )
    }

    pub fn status_color(&self) -> u32 {
        let state = self.connection_state();
        if self.needs_attention() || matches!(state, Some(SessionState::Failed { .. })) {
            ui::colors().danger
        } else if self.viewing_archive() {
            connection_color(state)
        } else if self
            .snapshot
            .as_ref()
            .is_some_and(|s| s.viewport_evicted || s.selection_invalidated || s.display_offset > 0)
        {
            ui::colors().warning
        } else if self.show_final_alternate
            || self
                .runs
                .get(self.viewed_run)
                .is_some_and(Session::is_read_only)
            || self.snapshot.as_ref().is_some_and(|s| s.alternate_screen)
            || self.shell_interaction() == ShellInteraction::HistorySearch
        {
            ui::colors().accent
        } else {
            connection_color(state)
        }
    }

    /// Output volume deliberately does not affect this text or parent refreshes.
    pub fn status_details(&self) -> String {
        let (columns, rows) = self
            .snapshot
            .as_ref()
            .map_or(self.resize.requested_size(), |s| (s.columns, s.rows));
        let mut details = rustterm::trf!(
            i18n_key::TERMINAL_COLUMNS_ROWS_UTF_8_LINE_NUMBERS_LINE_NUMBERS_TIMESTAMPS_TIMESTAMPS_HIGHLIGHT_HIGHLIGHT,
            columns = columns,
            rows = rows,
            line_numbers = if self.settings.line_numbers {
                tr(i18n_key::COMMON_ON)
            } else {
                tr(i18n_key::COMMON_OFF)
            },
            timestamps = if self.settings.line_timestamps {
                tr(i18n_key::COMMON_ON)
            } else {
                tr(i18n_key::COMMON_OFF)
            },
            highlight = if self.settings.highlight {
                tr(i18n_key::COMMON_ON)
            } else {
                tr(i18n_key::COMMON_OFF)
            },
        );
        if self.shell_interaction() != ShellInteraction::Unknown {
            let key = if self
                .snapshot
                .as_ref()
                .is_some_and(|s| s.shell.history_search_supported)
            {
                i18n_key::TERMINAL_INTERACTION_HISTORY_SUPPORTED
            } else {
                i18n_key::TERMINAL_INTERACTION_HISTORY_UNAVAILABLE
            };
            details.push('\n');
            details.push_str(tr(key));
        }
        details
    }

    pub fn may_auto_reconnect(&self) -> bool {
        if self.manually_disconnected
            || self.protection_pending()
            || self.kind == TerminalKind::Local
        {
            return false;
        }
        self.connection_state().is_some_and(|state| {
            matches!(
                state,
                SessionState::Failed {
                    kind: FailureKind::Dns
                        | FailureKind::Network
                        | FailureKind::Timeout
                        | FailureKind::Read
                        | FailureKind::Write
                        | FailureKind::RemoteClosed,
                    ..
                } | SessionState::Disconnected { exit_code: None }
            )
        })
    }

    pub(in crate::app) fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.manually_disconnected = true;
        if let Some(session) = self.current_run() {
            session.disconnect();
        }
        cx.notify();
    }

    pub(super) fn viewing_archive(&self) -> bool {
        self.viewed_run + 1 < self.runs.len()
    }

    /// A pending reconnect keeps the old grid visible until the new one is usable.
    pub(in crate::app) fn following_connection(&self) -> bool {
        self.awaiting_reconnect || !self.viewing_archive()
    }

    /// A retry action must never toggle an active connection into disconnecting.
    pub fn reconnect_ended(
        &mut self,
        plain_shell: Option<rustterm::config::Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.visible || self.chrome_blocked(cx) || self.is_running() {
            return false;
        }
        let event = match plain_shell {
            Some(run) if self.refused_shell_run() == Some(run) => PaneEvent::ReconnectPlainShell {
                index: self.index,
                run,
            },
            Some(_) => return false,
            None => PaneEvent::Reconnect(self.index),
        };
        self.close_menu(window, cx);
        cx.emit(PaneEvent::Focused(self.index));
        cx.emit(event);
        true
    }

    pub fn diagnostic_state(&self) -> &'static str {
        self.connection_state()
            .map(diagnostic_label)
            .unwrap_or("not_started")
    }

    fn prune_evicted(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.runs.iter().any(Session::is_evicted) {
            return;
        }
        let viewed_id = self.runs.get(self.viewed_run).map(Session::id);
        let newest = self.current_run().map(Session::id);
        self.runs.retain(|run| {
            if !run.is_evicted() {
                return true;
            }
            if Some(run.id()) == newest {
                self.evicted_connection = Some(Box::new(EvictedConnection {
                    id: run.id(),
                    state: run.state(),
                    production: run.protection().is_production(),
                }));
            }
            false
        });
        if let Some(index) =
            viewed_id.and_then(|id| self.runs.iter().position(|run| run.id() == id))
        {
            // Removing another archive only changes this session's index. Its
            // search, input capture and in-flight resize still belong to it.
            self.viewed_run = index;
            if self.search_scope.includes_history() {
                self.resume_search(cx);
            }
        } else {
            // The evicted session is already stopped. Discard its capture before
            // clearing local input, so no release can reach a retained session.
            self.mouse_buttons.fill(false);
            self.release_input();
            self.viewed_run = self.runs.len().saturating_sub(1);
            self.paste_preview = None;
            self.generation += 1;
            self.trust_prompt = None;
            self.show_final_alternate = false;
            self.resume_search(cx);
            self.reset_viewport();
            self.watch_snapshot(cx);
            self.notices.report(
                i18n_key::TERMINAL_HISTORY_FROM_AN_EARLIER_CONNECTION_WAS_EVICTED_BY_THE_HISTORY
                    .into(),
            );
            if self.runs.is_empty() {
                self.state = i18n_key::TERMINAL_HISTORY_EVICTED.into();
            } else if self.visible && window.is_window_active() && self.focus.is_focused(window) {
                self.report_focus(true);
            }
        }
        self.sync_run_visibility(self.content_visible());
        self.apply_history_budget();
        cx.emit(PaneEvent::Activity);
        cx.notify();
    }

    fn reset_viewport(&mut self) {
        self.snapshot = self.runs.get(self.viewed_run).map(Session::snapshot);
        self.requested_revision = 0;
        self.observed_view_revision = 0;
        self.resize = ResizeScheduler::new((0, 0));
        self.resize_receipt = None;
    }

    pub(super) fn toggle_final_alternate(&mut self, cx: &mut Context<Self>) {
        self.poll_wake.notify_one();
        self.copy_task.take();
        self.primary_copy_task.take();
        self.frame_motion.discard();
        self.close_search(cx);
        self.link_press = None;
        self.selection_drag = None;
        if self.show_final_alternate {
            self.show_final_alternate = false;
            self.reset_viewport();
        } else if let Some(snapshot) = self
            .runs
            .get(self.viewed_run)
            .and_then(Session::final_alt_snapshot)
        {
            self.show_final_alternate = true;
            self.snapshot = Some(snapshot);
        }
        cx.emit(PaneEvent::Activity);
        cx.notify();
    }

    fn report_focus(&self, focused: bool) {
        if self.viewed_run + 1 == self.runs.len()
            && !self.show_final_alternate
            && let Some(run) = self.runs.get(self.viewed_run)
            && !run.is_read_only()
            && run.state() == SessionState::Connected
        {
            // Lifecycle notifications must not replace feedback from a user
            // operation. The actor applies the terminal's focus-reporting mode.
            let _ = run.send(Command::Focus(focused));
        }
    }

    pub(super) fn content_visible(&self) -> bool {
        self.visible && self.window_state.content_visible()
    }

    fn sync_run_visibility(&mut self, visible: bool) {
        // Reconnect and history navigation can observe a window change before
        // the next poll. Keep the snapshot cache and history priority in step.
        if visible != self.surface_visible {
            self.surface_visible = visible;
            if visible {
                self.unread = false;
                self.requested_revision = 0;
                self.observed_view_revision = 0;
            } else {
                self.frame_motion.discard();
                self.row_cache.clear();
                self.gutter_cache = Default::default();
            }
        }
        for (index, run) in self.runs.iter().enumerate() {
            run.set_visible(visible && index == self.viewed_run);
        }
    }

    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        if !visible {
            self.flush_motion(cx);
        }
        self.release_input();
        if !visible {
            self.search_seed.cancel_read();
            self.paste_preview = None;
            self.report_focus(false);
        }
        self.visible = visible;
        self.poll_wake.notify_one();
        if !visible {
            self.dismiss_menu();
        }
        self.sync_run_visibility(self.content_visible());
        self.observe_output(cx);
        if visible {
            self.unread = false;
        }
        cx.notify();
    }

    fn apply_history_budget(&self) {
        let count = self.runs.len().max(1);
        for run in &self.runs {
            let _ = run.send(Command::SetHistoryBudget {
                lines: self.settings.history_lines / count,
                bytes: self.settings.history_bytes / count,
            });
        }
    }

    pub fn apply_settings(&mut self, settings: &Settings, cx: &mut Context<Self>) {
        if self.settings.font_family != settings.font_family {
            self.font = terminal_font(&settings.font_family);
            self.metrics_font_size = None;
        }
        // Zoom belongs to this pane until the configured default size changes.
        if self.settings.font_size != settings.font_size {
            self.set_font_size(settings.font_size);
        }
        self.settings = settings.clone();
        self.search_input.update(cx, |_, cx| cx.notify());
        for run in &self.runs {
            apply_view_settings(run, settings);
        }
        self.apply_history_budget();
        self.requested_revision = 0;
        cx.emit(PaneEvent::Activity);
        cx.notify();
    }

    pub fn reconnect(&mut self, session: Session, cx: &mut Context<Self>) {
        self.poll_wake.notify_one();
        self.manually_disconnected = false;
        let viewed_id = self.history_run();
        let following_live = self.following_connection();
        self.release_input();
        self.show_final_alternate = false;
        if let Some(old) = self.current_run() {
            old.disconnect();
        }
        self.paste_preview = None;
        self.generation += 1;
        if self.runs.len() >= super::MAX_RETAINED_RUNS {
            self.runs.remove(0).close();
            self.viewed_run = self.viewed_run.saturating_sub(1);
        }
        apply_view_settings(&session, &self.settings);
        self.evicted_connection = None;
        self.runs.push(session);
        self.sync_run_visibility(self.content_visible());
        self.observe_output(cx);
        self.awaiting_reconnect = following_live && self.runs.len() > 1;
        self.reset_viewport();
        self.notices.clear_error();
        if self.history_run() != viewed_id || self.search_scope.includes_history() {
            self.resume_search(cx);
        }
        self.trust_prompt = None;
        self.apply_history_budget();
        self.watch_snapshot(cx);
        self.watch_command_completions(cx);
        cx.emit(PaneEvent::Activity);
        cx.notify();
    }

    pub(super) fn choose_run(&mut self, run: usize, window: &Window, cx: &mut Context<Self>) {
        self.awaiting_reconnect = false;
        self.poll_wake.notify_one();
        self.release_input();
        self.report_focus(false);
        self.show_final_alternate = false;
        self.paste_preview = None;
        self.generation += 1;
        self.trust_prompt = None;
        self.viewed_run = run.min(self.runs.len().saturating_sub(1));
        self.switch_search_run(cx);
        self.sync_run_visibility(self.content_visible());
        self.reset_viewport();
        self.watch_snapshot(cx);
        if self.visible && window.is_window_active() && self.focus.is_focused(window) {
            self.report_focus(true);
        }
        cx.emit(PaneEvent::Activity);
        cx.notify();
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.frame_motion.discard();
        self.search_seed = super::search::Seed::Idle;
        self.paste_preview = None;
        self.link_press = None;
        self.copy_task.take();
        self.primary_copy_task.take();
        self.selection_drag = None;
        self.snapshot_task.take();
        self.command_task.take();
        self.preedit = Default::default();
        for session in &self.runs {
            session.close();
        }
        cx.notify();
    }

    pub(super) fn prompt_host_key(
        &mut self,
        state: SessionState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.visible
            || !self.window_state.visibility.is_visible()
            || !window.is_window_active()
            || self.chrome_blocked(cx)
        {
            return;
        }
        let Some(session) = self.current_run() else {
            return;
        };
        let SessionState::WaitingHostKey {
            review_id,
            previous,
            is_jump,
            host,
            port,
            algorithm,
            fingerprint,
        } = state
        else {
            return;
        };
        if self.trust_prompt == Some(review_id) {
            return;
        }
        let Some(permit) = self.window_state.prompts.acquire() else {
            return;
        };
        let session_id = session.id();
        if self.viewed_run + 1 < self.runs.len() {
            self.choose_run(self.runs.len() - 1, window, cx);
        }
        if !previous.is_empty() {
            cx.emit(PaneEvent::Focused(self.index));
            self.focus.focus(window, cx);
        }
        let generation = self.generation;
        self.trust_prompt = Some(review_id);
        let answer = if previous.is_empty() {
            ui::prompt::first_ssh_host_key(
                (&host, port),
                &algorithm,
                &fingerprint,
                ui::prompt::SshHostContext::Terminal,
                window,
                cx,
            )
            .left_future()
        } else {
            ui::prompt::review_ssh_host_key(
                (&host, port),
                is_jump,
                &previous,
                &algorithm,
                &fingerprint,
                window,
                cx,
            )
            .right_future()
        };
        cx.spawn_in(window, async move |this, cx| {
            let confirmed = answer.await;
            crate::app::interaction::update_origin(&this, cx, |this, window, cx| {
                let accept = confirmed
                    && this.window_state.handle == window.window_handle()
                    && permit.is_valid()
                    && this.visible
                    && this.window_state.visibility.is_visible()
                    && window.is_window_active()
                    && this.generation == generation;
                if let Some(run) = this.runs.iter().find(|run| run.id() == session_id) {
                    let _ = run.send(Command::TrustHostKey { review_id, accept });
                }
                drop(permit);
                cx.notify();
            });
        })
        .detach();
    }

    fn observe_output(&mut self, cx: &mut Context<Self>) -> bool {
        let output = self
            .current_run()
            .map(|run| (run.id(), run.output_revision()));
        let background_output = self.output_activity.observe(output, self.surface_visible);
        if background_output && !self.unread {
            self.unread = true;
            cx.emit(PaneEvent::Activity);
        }
        background_output
    }

    fn poll(&mut self, window: &mut Window, cx: &mut Context<Self>) -> NextPoll {
        if self.awaiting_reconnect
            && self.current_run().is_some_and(|run| {
                matches!(
                    run.state(),
                    SessionState::Connected | SessionState::WaitingHostKey { .. }
                )
            })
        {
            self.choose_run(self.runs.len() - 1, window, cx);
        }
        if self.window_state.is_locked() {
            self.search_seed = super::search::Seed::Idle;
            self.paste_preview = None;
            self.link_press = None;
            self.link_pointer = None;
            self.copy_task.take();
            self.primary_copy_task.take();
            self.dismiss_menu();
            self.selection_drag = None;
        }
        let surface_visible = self.content_visible();
        if surface_visible != self.surface_visible {
            self.sync_run_visibility(surface_visible);
            if surface_visible {
                cx.notify();
            }
        }
        if surface_visible && !self.chrome_blocked(cx) {
            self.poll_history_search(window, cx);
        }
        self.poll_transfer(window, cx);
        let background_output = self.observe_output(cx);
        let (Some(session), Some(session_state)) =
            (self.runs.get(self.viewed_run), self.connection_state())
        else {
            return NextPoll::Change;
        };
        let previous_status = self.status_text();
        // A remote disconnect can end composition without a local focus change.
        if self.composing() && session_state != SessionState::Connected {
            self.preedit = Default::default();
        }
        let state = state_label(session_state.clone());
        let state_changed = state != self.state;
        let insert_ready = self.can_insert_history_command(session.id());
        let alternate_screen = session.alternate_screen();
        let directory = self
            .current_run()
            .and_then(|live| live.current_directory().map(|path| (live.id(), path)));
        // Keep the run identity: reconnecting to the same path must still
        // synchronize the replacement SFTP channel, without requesting a grid.
        // Locked workspaces reject pane events, so defer observing until unlock.
        let directory_changed =
            !self.window_state.is_locked() && directory != self.observed_directory;
        if directory_changed {
            self.observed_directory = directory;
            if let Some((_, path)) = &self.observed_directory
                && self.previous_directory.as_ref() == Some(path)
            {
                self.previous_directory = None;
            }
            cx.emit(PaneEvent::DirectoryChanged(self.index));
        }
        let mut changed = state_changed
            || insert_ready != self.observed_insert_ready
            || alternate_screen != self.observed_alternate_screen
            || directory_changed;
        self.observed_insert_ready = insert_ready;
        self.observed_alternate_screen = alternate_screen;
        self.state = state;
        let previous_revision = self.observed_view_revision;
        if surface_visible && !self.show_final_alternate {
            let revision = session.revision();
            // Ask GPUI for a frame; only actual canvas prepaint requests grid data.
            // A minimized window can keep receiving output without generating snapshots.
            if revision != self.observed_view_revision {
                self.observed_view_revision = revision;
                changed = true;
            }
            let snapshot = session.snapshot();
            changed |= self.apply_snapshot(snapshot, cx);
        }
        // No notify on each output batch, and no snapshot requests for hidden panes.
        if changed {
            cx.notify();
        }
        if state_changed || previous_status != self.status_text() {
            cx.emit(PaneEvent::connection_result(
                state_changed && session_state == SessionState::Connected,
            ));
        }
        let waiting_for_key = matches!(session_state, SessionState::WaitingHostKey { .. });
        if let SessionState::WaitingHostKey {
            review_id,
            previous,
            ..
        } = &session_state
            && previous.is_empty()
            && self.trust_prompt != Some(*review_id)
            && surface_visible
            && self.focus.is_focused(window)
        {
            self.prompt_host_key(session_state, window, cx);
        }
        let distance = self.selection_scroll_distance();
        let direction = self
            .selection_drag
            .as_mut()
            .map_or(0, |drag| drag.scroll.step(distance, Instant::now()));
        if direction != 0 {
            self.scroll_selection(direction, cx);
        }
        self.flush_resize(window, cx);
        self.next_poll(
            self.observed_view_revision != previous_revision,
            background_output,
            waiting_for_key,
            window,
            cx,
        )
    }

    pub(super) fn selection_scroll_distance(&self) -> f32 {
        if !self.visible || self.window_state.is_locked() || self.show_final_alternate {
            return 0.;
        }
        let Some(snapshot) = self.snapshot.as_ref().filter(|s| !s.alternate_screen) else {
            return 0.;
        };
        let distance = match (&self.selection_drag, self.bounds) {
            (Some(drag), Some(bounds)) => {
                drag.scroll_distance(drag.pointer, bounds, self.line_height)
            }
            _ => 0.,
        };
        // The oldest row can still be clipped after a fractional scroll.
        let can_scroll_up =
            snapshot.display_offset < snapshot.history_size || snapshot.scroll_fraction > 0.;
        if (distance > 0. && can_scroll_up) || (distance < 0. && snapshot.display_offset > 0) {
            distance
        } else {
            0.
        }
    }

    pub(super) fn flush_resize(&mut self, window: &Window, cx: &Context<Self>) {
        if self
            .resize_receipt
            .as_ref()
            .is_some_and(ResizeReceipt::is_complete)
        {
            self.resize_receipt = None;
            self.resize.complete();
        }
        if !self.resize.is_pending() || !self.content_visible() || self.show_final_alternate {
            return;
        }
        let now = Instant::now();
        let Some(session) = self.runs.get(self.viewed_run) else {
            return;
        };
        if let Some((columns, rows)) = self.resize.next(now, ui::frame_interval(window, cx))
            && let Ok(receipt) = session.resize(columns, rows)
        {
            self.resize.sent((columns, rows), now);
            self.resize_receipt = Some(receipt);
        }
    }

    pub(super) fn send(&mut self, command: Command, cx: &mut Context<Self>) {
        self.flush_motion(cx);
        self.send_input(command, cx);
    }

    pub(super) fn send_input(&mut self, command: Command, cx: &mut Context<Self>) -> bool {
        if self.window_state.is_locked() {
            self.paste_preview = None;
            return false;
        }
        let remote_input = command.is_terminal_input();
        let direct_input = remote_input && !matches!(command, Command::Mouse { motion: true, .. });
        let selecting = command.selects_text();
        let navigating = command.navigates_commands()
            || matches!(
                command,
                Command::Scroll(_)
                    | Command::ScrollFractional(_)
                    | Command::ScrollTo(_)
                    | Command::SelectSearchMarker { .. }
                    | Command::ScrollToBottom
            );
        if remote_input {
            if self.show_final_alternate || self.viewed_run + 1 < self.runs.len() {
                return false;
            }
            if direct_input {
                self.pending_paste.take();
            }
        } else if self.show_final_alternate
            && (selecting
                || navigating
                || matches!(
                    command,
                    Command::Search { .. }
                        | Command::SearchScoped { .. }
                        | Command::NextMatch { .. }
                        | Command::ToggleCommandFold { .. }
                ))
        {
            return false;
        }
        if let Some(session) = self.runs.get(self.viewed_run) {
            let clearing = matches!(command, Command::ClearSelection);
            let reviewed = matches!(command, Command::ReviewedPaste { .. });
            let result = session.send(command);
            let accepted = result.is_ok();
            if accepted {
                if selecting {
                    self.search_seed = super::search::Seed::Pending;
                } else if clearing {
                    self.search_seed = super::search::Seed::Idle;
                }
                if self.search_origin.is_some() && (navigating || selecting || direct_input) {
                    self.cancel_search_navigation();
                }
            }
            if let Err(error) = result {
                let message = rustterm::i18n::Message::with_arg(
                    i18n_key::TERMINAL_INPUT_WAS_NOT_ACCEPTED_ERROR,
                    "error",
                    rustterm::i18n::Message::from_error(error),
                );
                if reviewed && let Some(preview) = &mut self.paste_preview {
                    preview.send_error = Some(message);
                } else {
                    self.notices.report(message);
                    cx.emit(PaneEvent::Activity);
                }
                cx.notify();
            } else if direct_input && self.notices.clear_error() {
                cx.emit(PaneEvent::Activity);
                cx.notify();
            }
            return accepted;
        }
        false
    }
}

fn diagnostic_label(state: SessionState) -> &'static str {
    match state {
        SessionState::Connecting => "connecting",
        SessionState::WaitingHostKey { .. } => "waiting_host_key",
        SessionState::WaitingAuthentication => "waiting_authentication",
        SessionState::Connected => "connected",
        SessionState::Closing => "closing",
        SessionState::Disconnected { .. } => "disconnected",
        SessionState::Failed { kind, .. } => match kind {
            FailureKind::Spawn => "failed_spawn",
            FailureKind::Read => "failed_read",
            FailureKind::Write => "failed_write",
            FailureKind::Resize => "failed_resize",
            FailureKind::Process => "failed_process",
            FailureKind::Backpressure => "failed_backpressure",
            FailureKind::Dns => "failed_dns",
            FailureKind::Network => "failed_network",
            FailureKind::Timeout => "failed_timeout",
            FailureKind::Authentication => "failed_authentication",
            FailureKind::HostKeyMismatch => "failed_host_key_mismatch",
            FailureKind::HostKeyRejected => "failed_host_key_rejected",
            FailureKind::KnownHosts => "failed_known_hosts",
            FailureKind::PrivateKey => "failed_private_key",
            FailureKind::RemoteClosed => "failed_remote_closed",
            FailureKind::ShellIntegrationRefused => "failed_shell_integration_refused",
            FailureKind::Protocol => "failed_protocol",
        },
    }
}

fn failure_label(kind: FailureKind) -> &'static str {
    match kind {
        FailureKind::Spawn => tr(i18n_key::TERMINAL_PROCESS_START),
        FailureKind::Read => tr(i18n_key::TERMINAL_TERMINAL_READ),
        FailureKind::Write => tr(i18n_key::TERMINAL_TERMINAL_WRITE),
        FailureKind::Resize => tr(i18n_key::TERMINAL_TERMINAL_RESIZE),
        FailureKind::Process => tr(i18n_key::TERMINAL_PROCESS),
        FailureKind::Backpressure => tr(i18n_key::TERMINAL_TERMINAL_INPUT_QUEUE),
        FailureKind::Dns => tr(i18n_key::TERMINAL_NAME_RESOLUTION),
        FailureKind::Network => tr(i18n_key::TERMINAL_NETWORK),
        FailureKind::Timeout => tr(i18n_key::TERMINAL_TIMEOUT),
        FailureKind::Authentication => tr(i18n_key::COMMON_AUTHENTICATION),
        FailureKind::HostKeyMismatch => tr(i18n_key::TERMINAL_HOST_KEY_CHANGED),
        FailureKind::HostKeyRejected => tr(i18n_key::TERMINAL_HOST_KEY_REJECTED),
        FailureKind::KnownHosts => tr(i18n_key::TERMINAL_KNOWN_HOSTS),
        FailureKind::PrivateKey => tr(i18n_key::COMMON_PRIVATE_KEY),
        FailureKind::RemoteClosed => tr(i18n_key::TERMINAL_REMOTE_CONNECTION_CLOSED),
        FailureKind::ShellIntegrationRefused => tr(i18n_key::CONNECTIONS_SHELL_INTEGRATION),
        FailureKind::Protocol => tr(i18n_key::TERMINAL_PROTOCOL),
    }
}

fn connection_color(state: Option<SessionState>) -> u32 {
    match state {
        Some(SessionState::Connected) => ui::colors().success,
        Some(
            SessionState::Connecting
            | SessionState::WaitingHostKey { .. }
            | SessionState::WaitingAuthentication,
        ) => ui::colors().warning,
        _ => ui::colors().muted,
    }
}

pub(super) fn state_label(state: SessionState) -> String {
    match state {
        SessionState::Connecting => tr(i18n_key::COMMON_CONNECTING).into(),
        SessionState::WaitingHostKey {
            previous,
            host,
            port,
            is_jump,
            ..
        } if !previous.is_empty() => ui::prompt::changed_ssh_host_title(&host, port, is_jump),
        SessionState::WaitingHostKey { .. } => {
            tr(i18n_key::TERMINAL_WAITING_FOR_HOST_CONFIRMATION).into()
        }
        SessionState::WaitingAuthentication => {
            tr(i18n_key::TERMINAL_WAITING_FOR_AUTHENTICATION).into()
        }
        SessionState::Connected => tr(i18n_key::COMMON_CONNECTED).into(),
        SessionState::Closing => tr(i18n_key::TERMINAL_CLOSING).into(),
        SessionState::Disconnected { exit_code } => match exit_code {
            Some(code) => rustterm::trf!(i18n_key::TERMINAL_EXITED_CODE, code = code),
            None => tr(i18n_key::TERMINAL_EXITED).into(),
        },
        SessionState::Failed { kind, message } => rustterm::trf!(
            i18n_key::TERMINAL_FAILED_KIND_MESSAGE,
            kind = failure_label(kind),
            message = message
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn first_ssh_host_copy_does_not_answer_the_terminal_prompt(app: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (view, ref mut cx, _peer) = super::super::test_support::focused_terminal(app, &dir);
        let fingerprint = "SHA256:host+key/123";
        view.update_in(cx, |view, window, cx| {
            ui::prompt::install(cx);
            view.prompt_host_key(
                SessionState::WaitingHostKey {
                    review_id: rustterm::config::Uuid::new_v4(),
                    previous: vec![],
                    is_jump: false,
                    host: "dev.example".into(),
                    port: 2222,
                    algorithm: "ssh-ed25519".into(),
                    fingerprint: fingerprint.into(),
                },
                window,
                cx,
            );
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-c");
        assert_eq!(
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some(fingerprint)
        );
        assert!(cx.debug_bounds("prompt-answer-0").is_some());
        cx.simulate_keystrokes("escape");
    }

    #[gpui::test]
    fn dragging_to_the_top_reveals_and_copies_a_partially_hidden_first_line(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::test_support::{focused_terminal, wait_for_terminal};
        use gpui::{Modifiers, MouseButton};
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let (view, ref mut cx, mut peer) = focused_terminal(app, &dir);
        write!(peer, "first\r\nsecond\r\nthird\r\n{}", "log\r\n".repeat(90)).unwrap();
        wait_for_terminal(&view, cx, "scrollback", |view, _| {
            view.snapshot.as_ref().unwrap().history_size > 0
        });
        cx.simulate_keystrokes("shift-home");
        wait_for_terminal(&view, cx, "first line", |view, _| {
            let frame = view.snapshot.as_ref().unwrap();
            frame.display_offset == frame.history_size && frame.lines[0].cells[0].text == "f"
        });
        let (top, line) = view.read_with(cx, |view, _| {
            let origin = view.cell_origin(view.bounds.unwrap(), 0, 0);
            (
                origin + gpui::point(view.cell_width * 0.2, view.line_height * 0.5),
                view.line_height,
            )
        });
        view.update(cx, |view, cx| {
            view.send(Command::ScrollFractional(-0.75), cx)
        });
        wait_for_terminal(&view, cx, "clipped first line", |view, _| {
            view.snapshot.as_ref().unwrap().scroll_fraction > 0.5
        });
        let start = view.read_with(cx, |view, _| {
            view.cell_origin(view.bounds.unwrap(), 2, 4)
                + gpui::point(view.cell_width * 0.8, line * 0.5)
        });
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(top, MouseButton::Left, Modifiers::none());
        wait_for_terminal(&view, cx, "end of drag scrolling", |view, _| {
            view.selection_scroll_distance() == 0.
        });
        cx.simulate_mouse_up(top, MouseButton::Left, Modifiers::none());
        cx.simulate_keystrokes("ctrl-shift-c");
        wait_for_terminal(&view, cx, "copy", |_, cx| {
            cx.read_from_clipboard().is_some()
        });
        assert_eq!(
            cx.update(|_, cx| cx.read_from_clipboard().unwrap().text())
                .as_deref(),
            Some("first\nsecond\nthird")
        );
    }

    #[gpui::test]
    fn reconnect_reserves_foreground_history_only_for_the_viewed_run(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::test_support::{ready_terminal_pair, terminal};
        let directory = tempfile::tempdir().unwrap();
        let (first, _first_peer) = ready_terminal_pair();
        let (second, _second_peer) = ready_terminal_pair();
        let (third, _third_peer) = ready_terminal_pair();
        let (pane, ref mut cx) = terminal(app, first, &directory);
        pane.update_in(cx, |view, window, cx| {
            view.reconnect(second, cx);
            assert!(view.runs[0].is_visible());
            assert!(!view.runs[1].is_visible());
            view.poll(window, cx);
            assert!(!view.runs[0].is_visible());
            assert!(view.runs[1].is_visible());
            view.choose_run(0, window, cx);
            view.window_state.visibility.simulate_visibility(false);
            view.reconnect(third, cx);
            assert!(!view.runs.iter().any(Session::is_visible));
            // The window can reappear before the next visibility poll.
            view.window_state.visibility.simulate_visibility(true);
            view.poll(window, cx);
            assert!(view.runs[0].is_visible());
            assert!(!view.runs[1..].iter().any(Session::is_visible));
            view.close(cx);
        });
    }

    #[gpui::test]
    fn an_idle_hidden_terminal_signals_first_output_without_waiting_for_maintenance(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::test_support::{connected_pair, terminal};
        use std::io::Write;
        let directory = tempfile::tempdir().unwrap();
        let (session, mut peer) = connected_pair();
        let (pane, ref mut cx) = terminal(app, session, &directory);
        cx.run_until_parked();
        pane.update(&mut cx.cx, |pane, cx| pane.set_visible(false, cx));
        cx.run_until_parked();
        assert!(!pane.read_with(cx, |pane, _| pane.has_unread()));
        // Leave the UI clock parked. Only the transport can wake the pane.
        peer.write_all(b"new output\r\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !pane.read_with(cx, |pane, _| pane.has_unread()) {
            cx.run_until_parked();
            assert!(Instant::now() < deadline, "missing background activity");
            std::thread::sleep(Duration::from_millis(5));
        }
        pane.update(&mut cx.cx, |pane, cx| pane.set_visible(true, cx));
        assert!(!pane.read_with(cx, |pane, _| pane.has_unread()));
        pane.update(&mut cx.cx, |pane, cx| pane.close(cx));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn link_hover_tracks_ctrl_under_a_stationary_pointer(app: &mut gpui::TestAppContext) {
        use super::super::PADDING;
        use gpui::{Modifiers, point, px};
        use rustterm::config::AppPaths;
        use rustterm::terminal::TerminalLink;
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::discover(Some(dir.path().to_owned())).unwrap();
        let url = "https://example.org";
        let (_server, _, [session]) =
            crate::app::test_ssh::with_output(dir.path(), &format!("{url}\r\n"));
        app.background_executor.allow_parking();
        let (pane, ref mut cx) = crate::app::test_window(app, |window, cx| {
            TerminalView::new(
                1,
                "Build".into(),
                Ok(session),
                &Settings::default(),
                WindowState::new(window, &paths),
                window,
                cx,
            )
        });
        cx.update(|window, cx| {
            window.activate_window();
            pane.read(cx).focus.clone().focus(window, cx);
        });
        let deadline = Instant::now() + Duration::from_secs(4);
        let pointer = loop {
            cx.run_until_parked();
            if let Some(hit) = pane.update_in(cx, |view, window, cx| {
                view.poll(window, cx);
                let area = view.bounds?;
                let hit = point(
                    area.left() + px(PADDING) + view.gutter_width() + view.cell_width * 4.5,
                    area.top() + px(PADDING) + view.line_height * 0.5,
                );
                view.link_at_position(hit, cx).map(|_| hit)
            }) {
                break hit;
            }
            assert!(Instant::now() < deadline, "URL did not reach the terminal");
            std::thread::sleep(Duration::from_millis(5));
        };
        cx.simulate_mouse_move(pointer, None, Modifiers::default());
        for modifiers in [Modifiers::control(), Modifiers::default()] {
            cx.simulate_modifiers_change(modifiers);
            cx.run_until_parked();
            pane.read_with(cx, |v, cx| {
                let expected = modifiers.control.then(|| TerminalLink::Url(url.into()));
                assert_eq!(v.hovered_link(cx), expected);
            });
        }
        cx.simulate_modifiers_change(Modifiers::control());
        pane.update(cx, |view, cx| {
            assert!(view.hovered_link(cx).is_some());
            view.set_visible(false, cx);
            assert!(view.hovered_link(cx).is_none());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn pane_zoom_survives_other_settings_and_resets_to_the_new_default(
        app: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let paths = rustterm::config::AppPaths::discover(Some(dir.path().to_owned())).unwrap();
        let (_server, _, [session]) = crate::app::test_ssh::with_output::<1>(dir.path(), "Ready");
        let mut settings = Settings::default();
        app.background_executor.allow_parking();
        let (pane, ref mut cx) = crate::app::test_window(app, |window, cx| {
            TerminalView::new(
                1,
                "Build".into(),
                Ok(session),
                &settings,
                WindowState::new(window, &paths),
                window,
                cx,
            )
        });
        pane.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.focus.focus(window, cx);
        });
        cx.run_until_parked();
        let zoom = |delta| gpui::ScrollEvent {
            position: gpui::point(gpui::px(100.), gpui::px(120.)),
            modifiers: gpui::Modifiers::control(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(delta))),
            ..Default::default()
        };
        cx.simulate_event(zoom(70.));
        pane.update_in(cx, |view, _, cx| {
            let enlarged = settings.font_size + 1.;
            assert_eq!(view.font_size, enlarged);
            settings.line_numbers = !settings.line_numbers;
            view.apply_settings(&settings, cx);
            assert_eq!(view.font_size, enlarged, "line numbers reset the zoom");
            settings.font_size += 3.;
            view.apply_settings(&settings, cx);
            assert_eq!(view.font_size, settings.font_size);
        });
        cx.simulate_event(zoom(10.));
        pane.read_with(cx, |view, _| assert_eq!(view.font_size, settings.font_size));
        cx.simulate_keystrokes("ctrl-=");
        cx.simulate_event(zoom(30.));
        pane.read_with(cx, |view, _| {
            assert_eq!(view.font_size, settings.font_size + 1.)
        });
        cx.simulate_keystrokes("ctrl-0");
        cx.simulate_event(zoom(10.));
        pane.read_with(cx, |view, _| assert_eq!(view.font_size, settings.font_size));
        cx.simulate_event(zoom(30.));
        pane.read_with(cx, |view, _| {
            assert_eq!(view.font_size, settings.font_size + 1.)
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn evicting_the_latest_run_keeps_older_output_out_of_the_live_connection(
        app: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (_server, config, [first, second]) = crate::app::test_ssh::sessions(dir.path());
        let original = first.id();
        let (pane, ref mut cx) = super::super::test_support::terminal(app, first, &dir);
        pane.update_in(cx, |view, _, cx| {
            view.set_profile(&rustterm::config::Profile::ssh("Build", config), cx);
            view.reconnect(second, cx);
            let latest = view.runs.last().unwrap();
            latest
                .send(Command::SetHistoryBudget { lines: 0, bytes: 0 })
                .unwrap();
            latest.disconnect();
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            if pane.read_with(cx, |view, _| view.runs.len() < 2) {
                break;
            }
            assert!(Instant::now() < deadline, "latest grid was not reclaimed");
            std::thread::sleep(Duration::from_millis(5));
            cx.background_executor
                .advance_clock(Duration::from_millis(30));
        }
        pane.read_with(cx, |view, _| {
            assert_eq!(view.history_run(), Some(original));
            assert!(view.resource_session().is_none());
            assert!(view.reconnect_directory().is_none());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn failed_retry_keeps_following_live_unless_the_user_chose_history(
        app: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let paths = rustterm::config::AppPaths::discover(Some(dir.path().to_owned())).unwrap();
        let (_server, _, [first, interrupted, second, third]) =
            crate::app::test_ssh::with_output::<4>(dir.path(), "Ready\r\n");
        app.background_executor.allow_parking();
        let (pane, ref mut cx) = crate::app::test_window(app, |window, cx| {
            TerminalView::new(
                2,
                "Build".into(),
                Ok(first),
                &Settings::default(),
                WindowState::new(window, &paths),
                window,
                cx,
            )
        });
        pane.update_in(cx, |view, window, cx| {
            interrupted.disconnect();
            view.reconnect(interrupted, cx);
            view.poll(window, cx);
            assert_eq!(view.viewed_run, 0);
            assert!(view.following_connection());
            view.reconnect(second, cx);
            view.poll(window, cx);
            assert_eq!(view.viewed_run, 2);
            view.choose_run(0, window, cx);
            view.reconnect(third, cx);
            view.poll(window, cx);
            assert_eq!(view.viewed_run, 0);
            assert!(!view.following_connection());
            view.close(cx);
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn reconnect_keeps_the_query_and_the_archived_match_and_scroll_position(
        app: &mut gpui::TestAppContext,
    ) {
        use rustterm::terminal::SearchHighlight;

        let dir = tempfile::tempdir().unwrap();
        let output = format!("Ready\r\nReady\r\n{}", "line\r\n".repeat(80));
        let (_server, config, [first, second]) =
            crate::app::test_ssh::with_output::<2>(dir.path(), &output);
        let original = first.id();
        let (pane, ref mut cx) = super::super::test_support::terminal_pane(
            app,
            first,
            &dir,
            2,
            Some(rustterm::config::Profile::ssh("Build", config)),
        );
        pane.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.open_search(window, cx);
            view.search_case = true;
            view.search_input
                .update(cx, |input, cx| input.insert_text("Ready", cx));
        });
        let wait = |cx: &mut gpui::VisualTestContext, current: Option<usize>, archive: bool| {
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                cx.run_until_parked();
                let (snapshot, grid_ready) = pane.update_in(cx, |view, window, cx| {
                    view.poll(window, cx);
                    let snapshot = view.snapshot.clone().unwrap();
                    let grid_ready = !view.resize.is_pending()
                        && view.resize.requested_size() == (snapshot.columns, snapshot.rows);
                    (snapshot, grid_ready)
                });
                if grid_ready
                    && snapshot.is_read_only == archive
                    && snapshot.search.complete
                    && snapshot.search.matches == 2
                    && snapshot.search.current == current
                {
                    assert_eq!(snapshot.search.query, "Ready");
                    assert!(snapshot.search.case_sensitive);
                    if let Some(row) = current {
                        // Both matches are at the top. The offset from the bottom
                        // changes with the grid height, even when the top row stays put.
                        assert!(snapshot.history_size > 0);
                        assert_eq!(snapshot.display_offset, snapshot.history_size);
                        assert_eq!(
                            snapshot.lines[row].cells[0].search_highlight,
                            Some(SearchHighlight::Current)
                        );
                    }
                    break snapshot.rows;
                }
                assert!(Instant::now() < deadline, "{:?}", snapshot.search);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        wait(cx, None, false);
        cx.simulate_keystrokes("enter enter");
        wait(cx, Some(1), false);
        pane.update_in(cx, |view, window, cx| {
            view.reconnect(second, cx);
            view.poll(window, cx);
            assert!(view.search_origin.is_some());
            assert_eq!(view.search_input.read(cx).value(), "Ready");
            assert_eq!(view.viewed_run, 1);
        });
        wait(cx, None, false);
        pane.update_in(cx, |view, window, cx| view.choose_run(0, window, cx));
        let rows = wait(cx, Some(1), true);
        pane.read_with(cx, |view, _| {
            let status = view.status_text();
            assert_eq!(
                view.connection_status_text(),
                tr(i18n_key::COMMON_CONNECTED)
            );
            assert_eq!(view.status_color(), ui::colors().success);
            assert!(
                status.starts_with(tr(i18n_key::COMMON_CONNECTED)),
                "{status}"
            );
            assert!(
                status.contains(tr(i18n_key::TERMINAL_STATUS_READ_ONLY_HISTORY)),
                "{status}"
            );
        });
        cx.simulate_resize(gpui::size(gpui::px(352.), gpui::px(600.)));
        assert!(wait(cx, Some(1), true) < rows);
        let input = cx.debug_bounds("terminal-search-input").unwrap();
        assert!(
            input.size.width >= gpui::px(120.),
            "narrow search input {input:?}"
        );
        let history = cx.debug_bounds("search-retained-runs").unwrap();
        cx.simulate_click(history.center(), Default::default());
        cx.simulate_keystrokes("enter");
        wait(cx, Some(0), false);
        cx.simulate_keystrokes("shift-enter");
        wait(cx, Some(1), true);
        pane.update_in(cx, |view, _, cx| {
            assert!(!view.send_input(Command::Text("old".into()), cx));
            view.set_sftp_follow(true);
            assert_eq!(view.sftp_follow().target(), Some("/srv/build"));
        });
        cx.simulate_keystrokes("ctrl-a");
        pane.update_in(cx, |view, _, cx| {
            view.search_input
                .update(cx, |input, cx| input.insert_text(&"字".repeat(1500), cx));
        });
        pane.update_in(cx, |view, _, cx| {
            assert_eq!(
                view.search_status_label(cx),
                tr(i18n_key::TERMINAL_SEARCH_QUERY_TOO_LONG)
            );
        });
        pane.update_in(cx, |view, window, cx| view.choose_run(1, window, cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        pane.update_in(cx, |view, _, _| {
            assert!(view.search_origin.is_none());
            assert_eq!(view.runs[view.viewed_run].id(), original);
        });
        for archived in [true, false] {
            // The replacement shell joined while Find was open. Revisiting it
            // after Escape should follow live output again, not the old hit.
            if !archived {
                pane.update_in(cx, |view, window, cx| view.choose_run(1, window, cx));
            }
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                cx.run_until_parked();
                if pane.update_in(cx, |view, window, cx| {
                    view.poll(window, cx);
                    let snapshot = view.snapshot.as_ref().unwrap();
                    snapshot.search.query.is_empty()
                        && snapshot.is_read_only == archived
                        && snapshot.display_offset == 0
                }) {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "Escape did not restore the viewport (archived={archived})"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        pane.update_in(cx, |view, _, cx| view.close(cx));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn cancelling_retained_search_restores_the_live_prompt_when_returning_from_history(
        app: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let output = format!("start build\r\n{}done", "line\r\n".repeat(80));
        let (_server, _, [first, second]) = crate::app::test_ssh::with_session_outputs(
            dir.path(),
            [("/srv/one", "archive"), ("/srv/two", &output)],
            |_| {},
        );
        let (pane, ref mut cx) = super::super::test_support::terminal(app, first, &dir);
        pane.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.reconnect(second, cx);
            view.choose_run(0, window, cx);
            view.open_search(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("start build");
        let history = cx.debug_bounds("search-retained-runs").unwrap();
        cx.simulate_click(history.center(), Default::default());
        cx.simulate_keystrokes("enter");
        let wait = |cx: &mut gpui::VisualTestContext, hit: Option<usize>| {
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                cx.run_until_parked();
                let snapshot = pane.update_in(cx, |view, window, cx| {
                    view.poll(window, cx);
                    view.snapshot.clone().unwrap()
                });
                if !snapshot.is_read_only
                    && snapshot.search.current == hit
                    && snapshot.search.query.is_empty() == hit.is_none()
                {
                    return snapshot.display_offset;
                }
                assert!(Instant::now() < deadline, "{:?}", snapshot.search);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        assert!(wait(cx, Some(0)) > 0);
        cx.simulate_keystrokes("escape");
        pane.update_in(cx, |view, window, cx| {
            assert!(view.viewing_archive());
            view.run_connection_action(view.connection_command().0, window, cx);
        });
        assert_eq!(wait(cx, None), 0, "the live shell stayed on the old hit");
        pane.update_in(cx, |view, _, cx| view.close(cx));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn search_shortcuts_follow_focus_between_the_bar_and_ssh(app: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let output = format!("match\r\nmatch\r\nmatch\r\n{}", "line\r\n".repeat(80));
        let (_server, config, [session]) = crate::app::test_ssh::with_output(dir.path(), &output);
        let (pane, ref mut cx) = super::super::test_support::terminal_pane(
            app,
            session,
            &dir,
            0,
            Some(rustterm::config::Profile::ssh("Build", config)),
        );
        pane.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.open_search(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("match");
        let wait = |cx: &mut gpui::VisualTestContext, current: Option<usize>, live: bool| {
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                cx.run_until_parked();
                let snapshot = pane.update_in(cx, |view, window, cx| {
                    view.poll(window, cx);
                    assert!(
                        view.search_origin.is_some(),
                        "search closed while typing in SSH"
                    );
                    view.snapshot.clone().unwrap()
                });
                if snapshot.search.complete
                    && snapshot.search.matches == 3
                    && snapshot.search.current == current
                    && (snapshot.display_offset == 0) == live
                {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "{:?} offset={}",
                    snapshot.search,
                    snapshot.display_offset
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        wait(cx, None, true);
        for (find, current, key) in [
            ("f3", 0, "escape"),
            ("shift-f3", 2, "f3"),
            ("f3", 0, "shift-f3"),
        ] {
            cx.simulate_keystrokes(find);
            wait(cx, Some(current), false);
            let canvas = pane.read_with(cx, |view, _| view.bounds.unwrap());
            cx.simulate_click(canvas.center(), Default::default());
            cx.simulate_keystrokes(key);
            // Input returns to the live prompt without navigating the search results.
            wait(cx, Some(current), true);
            let input = cx.debug_bounds("terminal-search-input").unwrap();
            cx.simulate_click(input.center(), Default::default());
        }
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        pane.update_in(cx, |view, window, cx| {
            assert!(view.search_origin.is_none());
            assert!(view.focus.is_focused(window));
            view.close(cx);
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn clicking_search_close_keeps_the_chosen_connection_and_keyboard_focus(
        app: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let paths = rustterm::config::AppPaths::discover(Some(dir.path().to_owned())).unwrap();
        let (_server, _, [first, second]) = crate::app::test_ssh::sessions(dir.path());
        let destination = second.id();
        app.background_executor.allow_parking();
        let (pane, ref mut cx) = crate::app::test_window(app, |window, cx| {
            TerminalView::new(
                2,
                "Build".into(),
                Ok(first),
                &Settings::default(),
                WindowState::new(window, &paths),
                window,
                cx,
            )
        });
        pane.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.open_search(window, cx);
            view.reconnect(second, cx);
            view.poll(window, cx);
            assert_eq!(view.runs[view.viewed_run].id(), destination);
        });
        cx.run_until_parked();
        let close = cx.debug_bounds("terminal-search-close").unwrap();
        cx.simulate_click(close.center(), Default::default());
        cx.run_until_parked();
        pane.update_in(cx, |view, window, cx| {
            assert!(view.search_origin.is_none());
            assert_eq!(view.runs[view.viewed_run].id(), destination);
            assert!(view.focus.is_focused(window));
            view.close(cx);
        });
    }

    #[gpui::test]
    async fn moving_a_terminal_preserves_its_run_and_rebinds_focus(app: &mut gpui::TestAppContext) {
        use std::net::{Ipv4Addr, TcpListener};
        let dir = tempfile::tempdir().unwrap();
        let paths = rustterm::config::AppPaths::discover(Some(dir.path().to_owned())).unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let session = Session::spawn_telnet(
            rustterm::session::TelnetOptions {
                host: Ipv4Addr::LOCALHOST.to_string(),
                port: listener.local_addr().unwrap().port(),
                timeout_secs: 5,
            },
            80,
            24,
            100,
        )
        .unwrap();
        let (_peer, _) = listener.accept().unwrap();
        let id = session.id();
        app.background_executor.allow_parking();
        let source = app.add_window(|window, cx| {
            TerminalView::new(
                2,
                "Terminal".into(),
                Ok(session),
                &Settings::default(),
                WindowState::new(window, &paths),
                window,
                cx,
            )
        });
        let pane = source.entity(app).unwrap();
        let events = std::rc::Rc::new(std::cell::Cell::new(0));
        let seen = events.clone();
        let _sub = app.update(|cx| {
            cx.subscribe(&pane, move |_, event: &PaneEvent, _| {
                if matches!(event, PaneEvent::Focused(2)) {
                    seen.set(seen.get() + 1);
                }
            })
        });
        let target = app
            .update(|cx| {
                cx.open_window(Default::default(), move |window, cx| {
                    pane.update(cx, |view, cx| {
                        view.rehost(&WindowState::new(window, &paths), window, cx)
                    });
                    pane.clone()
                })
            })
            .await
            .unwrap();
        source
            .update(app, |_, window, _| window.remove_window())
            .unwrap();
        app.run_until_parked();
        target
            .update(app, |view, window, cx| {
                window.activate_window();
                view.focus.focus(window, cx);
                window.refresh();
            })
            .unwrap();
        app.run_until_parked();
        assert!(events.get() > 0);
        target
            .update(app, |view, _, _| {
                assert_eq!(view.runs[0].id(), id);
                assert!(view.is_running());
                view.runs[0].close();
            })
            .unwrap();
    }

    #[test]
    fn status_bar_only_names_shell_modes_that_change_what_the_user_can_do() {
        for mode in [
            ShellInteraction::Prompt,
            ShellInteraction::Editing,
            ShellInteraction::Unknown,
        ] {
            assert_eq!(shell_status_key(mode), None);
        }
        assert_eq!(
            shell_status_key(ShellInteraction::HistorySearch),
            Some(i18n_key::TERMINAL_STATUS_HISTORY_SEARCH)
        );
        assert_eq!(
            shell_status_key(ShellInteraction::Executing),
            Some(i18n_key::TERMINAL_STATUS_EXECUTING)
        );
    }

    #[test]
    fn shell_mode_is_hidden_by_disconnect_errors_archives_and_fullscreen_programs() {
        let mut terminal = rustterm::terminal::Terminal::new(80, 24, 100);
        terminal.feed(b"\x1b]133;P;RustTerm=zsh\x07\x1b]133;P;RustTermHistorySearch=1\x07\x1b]133;B\x07\x1b]133;P;RustTermInput=history-search\x07");
        let snapshot = terminal.snapshot();
        assert_eq!(
            visible_shell_interaction(Some(SessionState::Connected), false, Some(&snapshot)),
            ShellInteraction::HistorySearch
        );
        for state in [
            None,
            Some(SessionState::Connecting),
            Some(SessionState::Closing),
            Some(SessionState::Disconnected { exit_code: None }),
            Some(SessionState::Failed {
                kind: FailureKind::Protocol,
                message: "test".into(),
            }),
        ] {
            assert_eq!(
                visible_shell_interaction(state, false, Some(&snapshot)),
                ShellInteraction::Unknown
            );
        }
        assert_eq!(
            visible_shell_interaction(Some(SessionState::Connected), true, Some(&snapshot)),
            ShellInteraction::Unknown
        );
        terminal.feed(b"\x1b[?1049h");
        assert_eq!(
            visible_shell_interaction(
                Some(SessionState::Connected),
                false,
                Some(&terminal.snapshot())
            ),
            ShellInteraction::Unknown
        );
    }
}
