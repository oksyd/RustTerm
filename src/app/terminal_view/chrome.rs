use super::lifecycle::state_label;
use super::{TerminalKind, TerminalView};
use crate::app::{
    layout::Axis,
    pane::{PaneCommand, PaneEvent, RetryProgress, SessionTool},
    ui::{self, Icon},
};
use gpui::{
    AnyElement, App, Context, KeyDownEvent, MouseButton, PromptLevel, Window, div, prelude::*, px,
    rgb,
};
use rustterm::i18n::messages as i18n_key;
use rustterm::i18n::tr;
use rustterm::session::{Session, SessionState};

#[derive(Clone, Copy, PartialEq, Eq)]
enum MenuKey {
    Escape,
    Enter,
    Space,
}

impl MenuKey {
    fn from_key(key: &str) -> Option<Self> {
        match key {
            "escape" => Some(Self::Escape),
            "enter" | "return" => Some(Self::Enter),
            "space" => Some(Self::Space),
            _ => None,
        }
    }
}

pub(super) struct MenuPress {
    key: MenuKey,
    epoch: u64,
    interrupted: bool,
}

pub(super) struct TerminalMenu {
    pub(super) context: Option<super::context_menu::ContextTarget>,
    return_to_search: bool,
    pub(super) pressed: Option<MenuPress>,
}

impl TerminalMenu {
    pub(super) fn cancelling(&self) -> bool {
        self.pressed
            .as_ref()
            .is_some_and(|press| press.key == MenuKey::Escape)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PaneMenuAction {
    Pane(PaneCommand),
    Disconnect,
    Reconnect,
    ReturnToLive,
    PreviousRun,
    FinalScreen,
    Details,
    PreviousCommand,
    NextCommand,
    PreviousFailedCommand,
    SelectCommandOutput,
    RestoreDirectory,
    ShowLastDownload,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) struct ConnectionTarget {
    pane: usize,
    generation: usize,
    action: PaneMenuAction,
}

impl ConnectionTarget {
    pub(in crate::app) fn element_id(self) -> gpui::ElementId {
        gpui::ElementId::NamedInteger(
            format!("terminal-{:?}-{}", self.action, self.generation).into(),
            self.pane as u64,
        )
    }
}

enum MenuSelection {
    Context(super::context_menu::Action),
    Pane(PaneMenuAction),
}

pub(in crate::app) struct PaneMenuItem {
    action: PaneMenuAction,
    pub(in crate::app) label: &'static str,
    pub(in crate::app) shortcut: &'static str,
    icon: Icon,
}

impl TerminalView {
    fn connection_record(&self) -> String {
        let Some(run) = self.runs.get(self.viewed_run) else {
            return String::new();
        };
        let age = |time: std::time::SystemTime| {
            let seconds = time.elapsed().map(|d| d.as_secs()).unwrap_or(0);
            if seconds < 60 {
                rustterm::trf!(i18n_key::COMMON_TIME_SECONDS_AGO, count = seconds)
            } else if seconds < 3600 {
                rustterm::trf!(i18n_key::COMMON_TIME_MINUTES_AGO, count = seconds / 60)
            } else {
                rustterm::trf!(i18n_key::COMMON_TIME_HOURS_AGO, count = seconds / 3600)
            }
        };
        let ended = run
            .ended_at()
            .map(age)
            .unwrap_or_else(|| tr(i18n_key::TERMINAL_IN_PROGRESS).into());
        rustterm::trf!(
            i18n_key::TERMINAL_CONNECTION_ID_STARTED_STARTED_ENDED_ENDED_STATE,
            id = &run.id().to_string()[..8],
            started = age(run.created_at()),
            ended = ended,
            state = state_label(run.state())
        )
    }

    pub(super) fn feedback_text(&self) -> Option<String> {
        let mut notes = Vec::new();
        if self.protection_pending() {
            notes.push(tr(i18n_key::CONNECTIONS_PRODUCTION_PENDING).into());
        }
        if let Some(error) = self.notices.error() {
            notes.push(error.render());
        }
        if let Some(snapshot) = &self.snapshot {
            notes.extend(
                super::feedback::warnings(Some(snapshot)).map(|warning| tr(warning.key).to_owned()),
            );
            if self.show_final_alternate {
                notes.push(tr(i18n_key::TERMINAL_FINAL_ALTERNATE_SCREEN_SNAPSHOT_READ_ONLY).into());
            } else if snapshot.alternate_screen {
                notes
                    .push(tr(i18n_key::TERMINAL_ALTERNATE_SCREEN_MAIN_BUFFER_SEARCH_PAUSED).into());
            } else if snapshot.display_offset > 0 {
                notes.push(
                    tr(i18n_key::TERMINAL_BROWSING_HISTORY_OUTPUT_IS_STILL_BEING_RECEIVED).into(),
                );
            }
        }
        if self.refused_shell_run().is_some() {
            notes.push(tr(i18n_key::CONNECTIONS_SSH_SHELL_INTEGRATION_REFUSED).into());
        } else if self
            .runs
            .get(self.viewed_run)
            .is_some_and(Session::is_read_only)
        {
            notes.push(self.connection_record());
        }
        (!notes.is_empty()).then(|| notes.join(" · "))
    }

    pub(super) fn chrome_blocked(&self, cx: &App) -> bool {
        self.input_composing(cx)
            || self.paste_preview.is_some()
            || self.window_state.prompts.is_busy()
            || self.window_state.prompts.is_blocked()
    }

    pub(super) fn begin_menu(
        &mut self,
        context: Option<super::context_menu::ContextTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.menu = Some(TerminalMenu {
            context,
            return_to_search: self.search_focus.contains_focused(window, cx),
            pressed: None,
        });
        cx.emit(PaneEvent::Focused(self.index));
        self.menu_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn toggle_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.chrome_blocked(cx) {
            return;
        }
        if self
            .menu
            .as_ref()
            .is_some_and(|menu| menu.context.is_none())
        {
            self.close_menu_restoring_focus(window, cx);
        } else {
            self.begin_menu(None, window, cx);
            if let Some(item) = self
                .menu_items()
                .into_iter()
                .find(|item| self.menu_action_enabled(item.action))
            {
                self.selected_pane_action = item.action;
            }
            self.menu_scroll.scroll_to_item(0);
        }
    }

    pub(super) fn dismiss_menu(&mut self) {
        self.menu = None;
    }

    pub(super) fn close_menu_restoring_focus(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.restore_input_focus(window, cx);
        self.dismiss_menu();
        cx.notify();
    }

    pub(super) fn restore_input_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.window_state.is_locked() {
            return;
        }
        if self.search_origin.is_some()
            && (self.search_focus.contains_focused(window, cx)
                || self.menu.as_ref().is_some_and(|menu| menu.return_to_search))
        {
            self.search_input.read(cx).focus_handle().focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
    }

    pub(super) fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_menu();
        if !self.window_state.is_locked() {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    pub(in crate::app) fn connection_menu_item(&self) -> PaneMenuItem {
        if !self.is_running() {
            return PaneMenuItem {
                action: PaneMenuAction::Reconnect,
                label: i18n_key::COMMON_RECONNECT,
                shortcut: rustterm::config::ShortcutChord::fixed_label(
                    i18n_key::SETTINGS_SHORTCUT_RECONNECT,
                ),
                icon: Icon::Refresh,
            };
        }
        if self.viewing_archive() {
            return PaneMenuItem {
                action: PaneMenuAction::ReturnToLive,
                label: i18n_key::TERMINAL_RETURN_TO_LIVE_CONNECTION,
                shortcut: "",
                icon: Icon::ChevronRight,
            };
        }
        PaneMenuItem {
            action: PaneMenuAction::Disconnect,
            label: i18n_key::COMMON_DISCONNECT,
            shortcut: "",
            icon: Icon::Disconnect,
        }
    }

    pub(in crate::app) fn connection_command(&self) -> (ConnectionTarget, PaneMenuItem) {
        let item = self.connection_menu_item();
        let target = ConnectionTarget {
            pane: self.index,
            generation: self.generation,
            action: item.action,
        };
        (target, item)
    }

    pub(in crate::app) fn run_connection_action(
        &mut self,
        target: ConnectionTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.connection_command().0 == target {
            self.menu_action(target.action, window, cx);
        }
    }

    fn menu_items(&self) -> Vec<PaneMenuItem> {
        use PaneMenuAction::*;
        let mut items = vec![
            PaneMenuItem {
                action: Pane(PaneCommand::Split(Axis::Horizontal)),
                label: i18n_key::TERMINAL_SPLIT_LEFT_RIGHT,
                shortcut: PaneCommand::Split(Axis::Horizontal).shortcut(),
                icon: Icon::SplitHorizontal,
            },
            PaneMenuItem {
                action: Pane(PaneCommand::Split(Axis::Vertical)),
                label: i18n_key::TERMINAL_SPLIT_TOP_BOTTOM,
                shortcut: PaneCommand::Split(Axis::Vertical).shortcut(),
                icon: Icon::SplitVertical,
            },
            PaneMenuItem {
                action: Pane(PaneCommand::Zoom),
                label: i18n_key::WORKSPACE_ZOOM_RESTORE_PANE,
                shortcut: PaneCommand::Zoom.shortcut(),
                icon: Icon::Maximize,
            },
        ];
        for (action, label, shortcut) in [
            (
                PreviousCommand,
                i18n_key::TERMINAL_PREVIOUS_COMMAND,
                "Ctrl+Shift+↑",
            ),
            (NextCommand, i18n_key::TERMINAL_NEXT_COMMAND, "Ctrl+Shift+↓"),
            (
                PreviousFailedCommand,
                i18n_key::TERMINAL_PREVIOUS_FAILED_COMMAND,
                "",
            ),
            (
                SelectCommandOutput,
                i18n_key::TERMINAL_SELECT_COMMAND_OUTPUT,
                "",
            ),
        ] {
            if action == PreviousFailedCommand && !self.menu_action_enabled(action) {
                continue;
            }
            items.push(PaneMenuItem {
                action,
                label,
                shortcut,
                icon: Icon::Terminal,
            });
        }
        if self.previous_directory.is_some() {
            items.push(PaneMenuItem {
                action: RestoreDirectory,
                label: i18n_key::TERMINAL_RESTORE_DIRECTORY_DIALOG,
                shortcut: "",
                icon: Icon::Folder,
            });
        }
        if self.runs.len() > 1 {
            items.push(PaneMenuItem {
                action: PreviousRun,
                label: i18n_key::TERMINAL_VIEW_EARLIER_CONNECTIONS,
                shortcut: "",
                icon: Icon::Folder,
            });
        }
        if self.zmodem.is_none() && self.last_download().is_some() {
            items.push(PaneMenuItem {
                action: ShowLastDownload,
                label: i18n_key::TERMINAL_SHOW_LAST_DOWNLOAD,
                shortcut: "",
                icon: Icon::Folder,
            });
        }
        if self
            .runs
            .get(self.viewed_run)
            .and_then(Session::final_alt_snapshot)
            .is_some()
        {
            items.push(PaneMenuItem {
                action: FinalScreen,
                label: if self.show_final_alternate {
                    i18n_key::TERMINAL_VIEW_MAIN_BUFFER
                } else {
                    i18n_key::TERMINAL_VIEW_FINAL_ALTERNATE_SCREEN
                },
                shortcut: "",
                icon: Icon::Terminal,
            });
        }
        items.push(PaneMenuItem {
            action: Details,
            label: i18n_key::TERMINAL_CONNECTION_AND_STATUS_DETAILS,
            shortcut: "",
            icon: Icon::More,
        });
        items.push(self.connection_menu_item());
        items.push(PaneMenuItem {
            action: Pane(PaneCommand::Close),
            label: i18n_key::TERMINAL_CLOSE_PANE,
            shortcut: PaneCommand::Close.shortcut(),
            icon: Icon::Close,
        });
        items
    }

    fn menu_disabled_reason(&self, action: PaneMenuAction) -> &'static str {
        match action {
            PaneMenuAction::Pane(command) => self
                .layout_actions
                .disabled_reason(command)
                .unwrap_or(i18n_key::WORKSPACE_ACTION_NOT_SUPPORTED),
            PaneMenuAction::RestoreDirectory => i18n_key::TERMINAL_NEEDS_LIVE_INPUT,
            _ if self.show_final_alternate => {
                i18n_key::TERMINAL_FINAL_ALTERNATE_SCREEN_SNAPSHOT_READ_ONLY
            }
            _ if self.snapshot.as_ref().is_some_and(|s| s.alternate_screen) => {
                i18n_key::TERMINAL_STATUS_ALTERNATE_SCREEN
            }
            PaneMenuAction::PreviousFailedCommand => i18n_key::TERMINAL_NO_FAILURE,
            _ => i18n_key::TERMINAL_NO_COMMANDS_RECORDED_YET,
        }
    }

    fn menu_action_enabled(&self, action: PaneMenuAction) -> bool {
        match action {
            PaneMenuAction::Pane(command) => self.layout_actions.disabled_reason(command).is_none(),
            PaneMenuAction::ReturnToLive => self.viewing_archive() && self.visible,
            PaneMenuAction::Disconnect => self.is_running() && !self.viewing_archive(),
            PaneMenuAction::Reconnect => !self.is_running(),
            PaneMenuAction::PreviousFailedCommand => {
                !self.show_final_alternate
                    && self
                        .snapshot
                        .as_ref()
                        .is_some_and(|snapshot| snapshot.shell.can_navigate_to_previous_failure)
            }
            PaneMenuAction::PreviousCommand
            | PaneMenuAction::NextCommand
            | PaneMenuAction::SelectCommandOutput => {
                !self.show_final_alternate
                    && self.snapshot.as_ref().is_some_and(|snapshot| {
                        !snapshot.alternate_screen && !snapshot.shell.commands.is_empty()
                    })
            }
            PaneMenuAction::RestoreDirectory => self.can_restore_directory(),
            _ => true,
        }
    }

    fn menu_action(&mut self, action: PaneMenuAction, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.as_ref().is_some_and(TerminalMenu::cancelling)
            || self.chrome_blocked(cx)
            || !self.menu_action_enabled(action)
        {
            return;
        }
        if matches!(
            action,
            PaneMenuAction::Pane(PaneCommand::Zoom)
                | PaneMenuAction::PreviousRun
                | PaneMenuAction::ReturnToLive
                | PaneMenuAction::PreviousCommand
                | PaneMenuAction::NextCommand
                | PaneMenuAction::PreviousFailedCommand
                | PaneMenuAction::Details
                | PaneMenuAction::ShowLastDownload
        ) {
            self.close_menu_restoring_focus(window, cx);
        } else {
            self.close_menu(window, cx);
        }
        cx.emit(PaneEvent::Focused(self.index));
        match action {
            PaneMenuAction::Pane(command) => cx.emit(command.event(self.index)),
            PaneMenuAction::Disconnect => cx.emit(PaneEvent::DisconnectTerminal(self.index)),
            PaneMenuAction::Reconnect => cx.emit(PaneEvent::Reconnect(self.index)),
            PaneMenuAction::ReturnToLive => self.choose_run(self.runs.len() - 1, window, cx),
            PaneMenuAction::PreviousRun => self.choose_run(
                if self.viewed_run == 0 {
                    self.runs.len() - 1
                } else {
                    self.viewed_run - 1
                },
                window,
                cx,
            ),
            PaneMenuAction::FinalScreen => self.toggle_final_alternate(cx),
            PaneMenuAction::Details => self.show_feedback(window, cx),
            PaneMenuAction::PreviousCommand => self.navigate_command(true, false, cx),
            PaneMenuAction::NextCommand => self.navigate_command(false, false, cx),
            PaneMenuAction::PreviousFailedCommand => self.navigate_command(true, true, cx),
            PaneMenuAction::SelectCommandOutput => self.select_command_output(cx),
            PaneMenuAction::RestoreDirectory => self.restore_previous_directory(window, cx),
            PaneMenuAction::ShowLastDownload => self.show_last_download(cx),
        }
    }

    fn visible_menu_selection(&self, cx: &mut Context<Self>) -> Option<MenuSelection> {
        let (row, selection) = if self.menu.as_ref()?.context.is_some() {
            (
                self.context_menu_index,
                MenuSelection::Context(self.selected_context_action()?),
            )
        } else {
            let action = self.selected_pane_action;
            let row = self
                .menu_items()
                .iter()
                .position(|item| item.action == action && self.menu_action_enabled(action))?;
            (row, MenuSelection::Pane(action))
        };
        ui::popup::ensure_selection_visible(&self.menu_scroll, row, cx).then_some(selection)
    }

    pub(super) fn capture_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        // A held key can outlive the editor that received the press. Allow
        // repeats inside the editor, but never pass them on to the shell.
        let shell = self.focus.is_focused(window);
        let repeat = self
            .local_keys_down
            .is_repeat(event, self.menu.is_some() || !shell, cx);
        let Some(menu) = self.menu.as_mut() else {
            if repeat && (shell || key == "escape") {
                cx.stop_propagation();
                window.prevent_default();
            }
            return;
        };
        cx.stop_propagation();
        window.prevent_default();
        // Keep the cancellation pending until Escape is released, regardless of
        // overlapping keyboard activation, navigation or mouse gestures.
        if menu.cancelling() {
            return;
        }
        // A different key interrupts confirmation. It may move the highlight
        // or cancel, but must not run a shortcut or arm a second action.
        let confirming = menu.pressed.is_some();
        if !repeat {
            menu.pressed = None;
        }
        if menu.context.is_some()
            && !confirming
            && !repeat
            && window.is_window_active()
            && self.menu_focus.is_focused(window)
            && let Some(action) = self.context_shortcut(&event.keystroke)
        {
            if self.window_state.shortcuts.press(event, cx) {
                self.context_menu_action(action, window, cx);
            }
            return;
        }
        if !ui::popup::accepts_modifiers(&event.keystroke) {
            return;
        }
        if let Some(activation) = MenuKey::from_key(key) {
            if window.is_window_active()
                && self.menu_focus.is_focused(window)
                && self.window_state.shortcuts.press(event, cx)
                && (activation == MenuKey::Escape
                    || (!confirming && self.visible_menu_selection(cx).is_some()))
                && let Some(menu) = &mut self.menu
            {
                menu.pressed = Some(MenuPress {
                    key: activation,
                    epoch: self.window_state.prompts.lock_epoch(),
                    interrupted: false,
                });
            }
        } else if matches!(key, "up" | "down" | "tab" | "home" | "end")
            && let Some(menu) = &mut self.menu
        {
            menu.pressed = None;
            if menu.context.is_some() {
                self.navigate_context_menu(event);
            } else {
                self.navigate_pane_menu(event);
            }
            cx.notify();
        }
    }

    fn navigate_pane_menu(&mut self, event: &KeyDownEvent) {
        let items = self.menu_items();
        let selected = items
            .iter()
            .position(|item| item.action == self.selected_pane_action);
        let enabled: Vec<_> = items
            .iter()
            .map(|item| self.menu_action_enabled(item.action))
            .collect();
        if let Some(index) = ui::popup::next_index(event, selected.unwrap_or(usize::MAX), &enabled)
        {
            self.selected_pane_action = items[index].action;
            self.menu_scroll.scroll_to_item(index);
        }
    }

    pub(super) fn capture_key_up(
        &mut self,
        event: &gpui::KeyUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.local_keys_down.release(&event.keystroke.key);
        if matches!(event.keystroke.key.as_str(), "enter" | "return") {
            self.search_enter_pressed = false;
        }
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        cx.stop_propagation();
        window.prevent_default();
        let Some(press) = menu
            .pressed
            .take_if(|press| Some(press.key) == MenuKey::from_key(&event.keystroke.key))
        else {
            return;
        };
        if !self.menu_focus.is_focused(window)
            || !window.is_window_active()
            || press.epoch != self.window_state.prompts.lock_epoch()
            || !self.content_visible()
        {
            return;
        }
        if press.key == MenuKey::Escape {
            self.close_menu_restoring_focus(window, cx);
        } else if let Some(selection) = self.visible_menu_selection(cx)
            && !press.interrupted
        {
            match selection {
                MenuSelection::Context(action) => self.context_menu_action(action, window, cx),
                MenuSelection::Pane(action) => self.menu_action(action, window, cx),
            }
        }
    }

    pub(super) fn recovery_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.failure_card_visible {
            return None;
        }
        let state = self.connection_state();
        let progress = self.retry_progress;
        if !ssh_recovery_visible(
            self.kind,
            state.as_ref(),
            progress,
            self.notices.error().is_some(),
        ) {
            return None;
        }
        let review = host_key_changed(state.as_ref());
        let changed = progress == Some(RetryProgress::TargetChanged);
        let plain = self.refused_shell_run().filter(|_| !changed);
        let message = self.recovery_message(state, review, plain.is_some());
        let enabled = self.visible && !self.chrome_blocked(cx);
        let reason =
            (!enabled).then_some(i18n_key::COMMON_FINISH_THE_CURRENT_INPUT_OR_DIALOG_FIRST);
        let bar = div()
            .id(("ssh-recovery", self.index))
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .flex()
            .items_center()
            .flex_wrap()
            .gap_1()
            .px_2()
            .py_1()
            .bg(rgb(ui::colors().raised))
            .border_b_1()
            .border_color(rgb(ui::colors().border))
            .text_size(px(11.))
            .child(
                div()
                    .id(("ssh-recovery-reason", self.index))
                    .min_w(px(80.))
                    .flex_1()
                    .truncate()
                    .child(message.clone())
                    .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(message.clone())).into()),
            );
        if review {
            return Some(
                bar.child(
                    ui::text_button_with_reason(
                        ("ssh-review-host", self.index),
                        i18n_key::TERMINAL_SSH_REVIEW_HOST_KEY,
                        ui::ButtonStyle::Neutral,
                        reason,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(state) = this.connection_state()
                            && host_key_changed(Some(&state))
                        {
                            this.prompt_host_key(state, window, cx);
                        }
                    })),
                )
                .into_any_element(),
            );
        }
        Some(self.recovery_actions(bar, plain, reason, cx))
    }

    fn recovery_message(&self, state: Option<SessionState>, review: bool, plain: bool) -> String {
        if plain {
            tr(i18n_key::CONNECTIONS_SSH_SHELL_INTEGRATION_REFUSED).to_owned()
        } else {
            state
                .filter(|state| !state.is_running() || review)
                .map(state_label)
                .or_else(|| self.notices.error().map(|error| error.render()))
                .unwrap_or_default()
        }
    }

    fn recovery_actions(
        &self,
        mut bar: gpui::Stateful<gpui::Div>,
        plain: Option<rustterm::config::Uuid>,
        reason: Option<&'static str>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let progress = self.retry_progress;
        if let Some(progress) = progress {
            bar = bar.child(div().flex_shrink_0().child(progress.label()));
        }
        if !self.is_running() && !progress.is_some_and(RetryProgress::in_flight) {
            let label = match (progress, plain) {
                (Some(RetryProgress::TargetChanged), _) => i18n_key::WORKSPACE_OPEN_UPDATED_PROFILE,
                (_, Some(_)) => i18n_key::TERMINAL_RETRY_PLAIN_SHELL,
                _ => i18n_key::COMMON_RECONNECT,
            };
            bar = bar.child(
                ui::text_button_with_reason(
                    ("ssh-retry", self.index),
                    label,
                    ui::ButtonStyle::Neutral,
                    reason,
                )
                .debug_selector(|| "ssh-retry".into())
                .when(reason.is_none() && plain.is_some(), |button| {
                    button.tooltip(|_, cx| {
                        cx.new(|_| {
                            ui::Tooltip(tr(i18n_key::TERMINAL_RETRY_PLAIN_SHELL_ONCE).to_owned())
                        })
                        .into()
                    })
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.reconnect_ended(plain, window, cx);
                })),
            );
        }
        if progress.is_some_and(RetryProgress::can_stop) {
            bar = bar.child(
                ui::text_button_with_reason(
                    ("ssh-stop-retry", self.index),
                    i18n_key::WORKSPACE_RETRY_STOP,
                    ui::ButtonStyle::Neutral,
                    reason,
                )
                .debug_selector(|| "ssh-stop-retry".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    if this.visible && !this.chrome_blocked(cx) {
                        cx.emit(PaneEvent::StopReconnect(this.index));
                    }
                })),
            );
        }
        bar.into_any_element()
    }

    fn session_header_actions(&self, interactive: bool, cx: &Context<Self>) -> gpui::Div {
        let index = self.index;
        let terminal_visible = self.visible && interactive;
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(4.))
            .when_some(
                self.previous_directory
                    .as_ref()
                    .filter(|_| self.is_ssh() && self.can_restore_directory()),
                |bar, path| {
                    let label = tr(i18n_key::TERMINAL_CHANGE_DIRECTORY);
                    bar.child(
                        ui::icon_button_enabled(
                            ("ssh-restore-directory", index),
                            Icon::Folder,
                            format!("{label}\n{}", ui::escaped_name(path)),
                            terminal_visible,
                        )
                        .debug_selector(|| "ssh-restore-directory".into())
                        .when(!self.compact_header, |button| {
                            button
                                .w_auto()
                                .px_2()
                                .gap_1()
                                .text_size(px(11.))
                                .child(label)
                        })
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.menu_action(PaneMenuAction::RestoreDirectory, window, cx)
                        })),
                    )
                },
            )
            .when(
                !self.is_ssh() && !self.is_running() && !self.failure_card_visible,
                |d| {
                    d.child(
                        ui::icon_button_enabled(
                            ("reconnect", index),
                            Icon::Refresh,
                            if interactive {
                                i18n_key::TERMINAL_RECONNECT_IN_THIS_TAB
                            } else {
                                i18n_key::COMMON_FINISH_THE_CURRENT_INPUT_OR_DIALOG_FIRST
                            },
                            terminal_visible,
                        )
                        .debug_selector(|| "terminal-header-reconnect".into())
                        .w_auto()
                        .px_2()
                        .gap_1()
                        .text_size(px(11.))
                        .text_color(rgb(ui::colors().accent))
                        .child(tr(i18n_key::COMMON_RECONNECT))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.reconnect_ended(None, window, cx);
                        })),
                    )
                },
            )
            .when(self.viewing_archive(), |d| {
                d.child(
                    ui::icon_button_with_reason(
                        ("live", index),
                        Icon::ChevronRight,
                        i18n_key::TERMINAL_RETURN_TO_LIVE_CONNECTION,
                        (!terminal_visible)
                            .then_some(i18n_key::COMMON_FINISH_THE_CURRENT_INPUT_OR_DIALOG_FIRST),
                    )
                    .debug_selector(|| "terminal-return-to-live".into())
                    .map(ui::preserve_input_focus)
                    .when(!self.compact_header, |button| {
                        button
                            .w_auto()
                            .px_2()
                            .gap_1()
                            .text_size(px(11.))
                            .child(tr(i18n_key::TERMINAL_LIVE))
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.menu_action(PaneMenuAction::ReturnToLive, window, cx);
                    })),
                )
            })
    }

    pub(super) fn header_actions(&self, cx: &mut Context<Self>) -> gpui::Div {
        let index = self.index;
        let interactive = !self.chrome_blocked(cx);
        let terminal_visible = self.visible && interactive;
        self.session_header_actions(interactive, cx)
            .child(self.tool_button(SessionTool::Commands, cx))
            .when(self.is_ssh(), |d| {
                d.child(self.tool_button(SessionTool::Resources, cx))
            })
            .child(
                ui::icon_button_enabled(
                    ("search-open", index),
                    Icon::Search,
                    match (interactive, self.visible) {
                        (false, _) => {
                            tr(i18n_key::COMMON_FINISH_THE_CURRENT_INPUT_OR_DIALOG_FIRST).to_owned()
                        }
                        (_, false) => {
                            tr(i18n_key::COMMON_SHOW_THE_TERMINAL_TO_SEARCH_ITS_OUTPUT).to_owned()
                        }
                        (true, true) => self.settings.shortcuts.hint(
                            rustterm::config::ShortcutAction::Search,
                            i18n_key::WORKSPACE_SEARCH_OUTPUT,
                        ),
                    },
                    terminal_visible,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    if this.visible && !this.chrome_blocked(cx) {
                        this.open_search(window, cx);
                    }
                })),
            )
            .child(
                ui::icon_button_enabled(
                    ("more", index),
                    Icon::More,
                    if interactive {
                        i18n_key::WORKSPACE_PANE_ACTIONS
                    } else {
                        i18n_key::COMMON_FINISH_THE_CURRENT_INPUT_OR_DIALOG_FIRST
                    },
                    terminal_visible,
                )
                .relative()
                .child(ui::popup::measure_button(cx, |this, bounds| {
                    this.menu_button.replace(bounds) != Some(bounds) && this.menu.is_some()
                }))
                .debug_selector(|| "terminal-menu-trigger".into())
                .when(
                    self.menu
                        .as_ref()
                        .is_some_and(|menu| menu.context.is_none()),
                    |d| d.bg(rgb(ui::colors().selected)),
                )
                // Capture the current input owner on click before GPUI moves focus to the button.
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(|this, _, window, cx| {
                    if this.visible && !this.chrome_blocked(cx) {
                        this.toggle_menu(window, cx);
                    }
                })),
            )
    }

    fn tool_unavailable_reason(&self, tool: SessionTool, cx: &App) -> Option<&'static str> {
        if self.chrome_blocked(cx) {
            return Some(i18n_key::COMMON_FINISH_THE_CURRENT_INPUT_OR_DIALOG_FIRST);
        }
        if tool == SessionTool::Commands {
            return None;
        }
        if self.viewing_archive() {
            return Some(i18n_key::COMMON_RETURN_TO_THE_LIVE_CONNECTION_TO_USE_THIS_TOOL);
        }
        match self.runs.get(self.viewed_run).map(Session::state) {
            Some(SessionState::Connecting) => {
                return Some(i18n_key::COMMON_AVAILABLE_AFTER_THE_SSH_CONNECTION_IS_ESTABLISHED);
            }
            Some(SessionState::WaitingHostKey { .. }) => {
                return Some(i18n_key::COMMON_CONFIRM_THE_SSH_HOST_BEFORE_USING_THIS_TOOL);
            }
            Some(SessionState::WaitingAuthentication) => {
                return Some(i18n_key::COMMON_FINISH_SSH_AUTHENTICATION_BEFORE_USING_THIS_TOOL);
            }
            Some(SessionState::Connected) => {}
            _ => return Some(i18n_key::COMMON_RECONNECT_SSH_TO_USE_THIS_TOOL),
        }
        match tool {
            SessionTool::Files if self.sftp_client().is_none() => {
                Some(i18n_key::COMMON_SFTP_IS_NOT_AVAILABLE_FOR_THIS_CONNECTION)
            }
            SessionTool::Resources if self.production_protected() => {
                Some(i18n_key::CONNECTIONS_PRODUCTION_BLOCKED)
            }
            SessionTool::Resources
                if self
                    .resource_session()
                    .and_then(Session::resources)
                    .is_none() =>
            {
                Some(i18n_key::COMMON_RESOURCE_MONITORING_IS_NOT_AVAILABLE_FOR_THIS_CONNECTION)
            }
            _ => None,
        }
    }

    fn tool_button(&self, tool: SessionTool, cx: &Context<Self>) -> AnyElement {
        let (id, label, glyph) = match tool {
            SessionTool::Ports => ("session-ports", i18n_key::PORTS_TITLE, Icon::Link),
            SessionTool::Files => ("session-files", i18n_key::TERMINAL_FILES, Icon::Folder),
            SessionTool::Commands => (
                "session-commands",
                i18n_key::WORKSPACE_COMMANDS,
                Icon::Terminal,
            ),
            SessionTool::Resources => (
                "session-resources",
                i18n_key::RESOURCES_RESOURCES,
                Icon::Pulse,
            ),
        };
        let reason = self.tool_unavailable_reason(tool, cx);
        let enabled = reason.is_none();
        ui::icon_button_enabled((id, self.index), glyph, reason.unwrap_or(label), enabled)
            .when(!self.compact_header, |button| {
                button
                    .w_auto()
                    .px_2()
                    .gap_1()
                    .text_size(px(11.))
                    .child(tr(label))
            })
            .when(self.active_tool == Some(tool), |button| {
                button
                    .bg(rgb(ui::colors().selected))
                    .text_color(rgb(ui::colors().text))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.tool_unavailable_reason(tool, cx).is_some() {
                    return;
                }
                cx.emit(PaneEvent::Focused(this.index));
                cx.emit(PaneEvent::Tool(tool));
            }))
            .into_any_element()
    }

    pub(super) fn menu_surface(
        &self,
        id: &'static str,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        ui::popup::surface(self.window_state.rendering(cx), (id, self.index))
            .overflow_y_scroll()
            .map(ui::preserve_scroll_axes)
            .track_scroll(&self.menu_scroll)
            .track_focus(&self.menu_focus)
            .map(ui::popup::cancel_on_interrupt(cx, |this, _| {
                // Key-up still reveals a scrolled-away row or completes Escape.
                if let Some(press) = this.menu.as_mut().and_then(|menu| menu.pressed.as_mut()) {
                    press.interrupted = true;
                }
            }))
    }

    pub(super) fn render_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.menu.as_ref()?.context.is_some() {
            return None;
        }
        // The canvas excludes the toolbar and search/transfer rows. The toolbar
        // may also span a docked utility panel, so anchor to its actual bounds.
        let (width, height) = match (self.header_bounds, self.bounds) {
            (Some(header), Some(canvas)) => (
                f32::from(header.size.width),
                f32::from(canvas.bottom() - header.top()).max(ui::PANE_HEADER_HEIGHT),
            ),
            _ => (300., 240.),
        };
        let items = self.menu_items();
        let bounds = ui::popup::in_pane(
            self.menu_button,
            None,
            gpui::Bounds::new(
                self.header_bounds?.origin,
                gpui::size(px(width), px(height)),
            ),
            gpui::size(
                px(320.),
                px(items.len() as f32 * ui::metrics::ROW + 2. * ui::popup::PADDING),
            ),
        );
        let mut popup = self
            .menu_surface("pane-menu", cx)
            .debug_selector(|| "terminal-menu-popup".into())
            .absolute()
            .left(bounds.origin.x)
            .top(bounds.origin.y)
            .w(bounds.size.width)
            .max_h(bounds.size.height);
        for item in items {
            let action = item.action;
            let enabled = self.menu_action_enabled(action);
            popup = popup.child(
                ui::popup::row(
                    (item.label, self.index),
                    enabled,
                    action == self.selected_pane_action,
                )
                .when(!enabled, |row| {
                    row.tooltip(ui::hint(tr(self.menu_disabled_reason(action))))
                })
                .on_mouse_move(ui::popup::select_on_hover(cx, move |this, _, cx| {
                    if enabled
                        && this.selected_pane_action != action
                        && let Some(menu) = &mut this.menu
                        && !menu.cancelling()
                    {
                        menu.pressed = None;
                        this.selected_pane_action = action;
                        cx.notify();
                    }
                }))
                .child(ui::icon(item.icon))
                .child(div().flex_1().min_w_0().truncate().child(tr(item.label)))
                .when(width >= 290., |d| {
                    d.child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(9.))
                            .text_color(rgb(ui::colors().muted))
                            .child(item.shortcut),
                    )
                })
                .on_click(
                    cx.listener(move |this, _, window, cx| this.menu_action(action, window, cx)),
                ),
            );
        }
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .w(px(width))
                .h(px(height))
                .occlude()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_any_mouse_down(cx.listener(|this, _, window, cx| {
                    this.close_menu_restoring_focus(window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                }))
                .child(ui::scrollable(popup, Some(self.menu_scroll.clone())))
                .into_any_element(),
        )
    }

    pub(super) fn show_feedback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let detail = self.feedback_text().unwrap_or_else(|| {
            format!(
                "{}\n{}\n{}",
                self.status_text(),
                self.status_details(),
                self.connection_record()
            )
        });
        let Some(permit) = self.window_state.prompts.acquire() else {
            return;
        };
        let answer = window.prompt(
            PromptLevel::Info,
            tr(i18n_key::TERMINAL_TERMINAL_STATUS),
            Some(&detail),
            &[tr(i18n_key::COMMON_CLOSE)],
            cx,
        );
        cx.spawn_in(window, async move |_, _| {
            let _ = answer.await;
            drop(permit);
        })
        .detach();
    }
}

pub(super) fn pane_button(
    action: &'static str,
    pane: usize,
    glyph: Icon,
) -> gpui::Stateful<gpui::Div> {
    let label = match action {
        "more" => i18n_key::WORKSPACE_PANE_ACTIONS,
        "live" => i18n_key::TERMINAL_RETURN_TO_LIVE_CONNECTION,
        "feedback-dismiss" => i18n_key::TERMINAL_DISMISS_NOTICE,
        "search-close" => i18n_key::TERMINAL_CLOSE_SEARCH_ESCAPE,
        _ => i18n_key::TERMINAL_TERMINAL_ACTION,
    };
    ui::icon_button((action, pane), glyph, label)
        .w_auto()
        .min_w(px(24.))
        .px(px(4.))
        .gap(px(4.))
        .text_size(px(10.))
}

fn host_key_changed(state: Option<&SessionState>) -> bool {
    matches!(state, Some(SessionState::WaitingHostKey { previous, .. }) if !previous.is_empty())
}

fn ssh_recovery_visible(
    kind: TerminalKind,
    state: Option<&SessionState>,
    progress: Option<RetryProgress>,
    startup_error: bool,
) -> bool {
    if host_key_changed(state) {
        return true;
    }
    if kind != TerminalKind::Ssh {
        return false;
    }
    match state {
        Some(SessionState::Connected | SessionState::Closing) => false,
        Some(state) => !state.is_running() || progress.is_some_and(RetryProgress::in_flight),
        None => startup_error || progress.is_some(),
    }
}

#[cfg(test)]
mod menu_tests {
    use super::super::test_support::{captured_input, connected_pair, terminal};
    use super::*;

    fn release(cx: &mut gpui::VisualTestContext, chord: &'static str) {
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse(chord).unwrap(),
        });
        cx.run_until_parked();
    }

    fn scroll_away(
        cx: &mut gpui::VisualTestContext,
        scroll: &gpui::ScrollHandle,
        row: usize,
        delta: f32,
    ) {
        let bounds = scroll.bounds_for_item(row).unwrap();
        assert!(ui::fully_visible(bounds + scroll.offset(), scroll.bounds()));
        cx.simulate_event(gpui::ScrollEvent {
            position: scroll.bounds().center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(delta))),
            ..Default::default()
        });
        cx.run_until_parked();
        assert!(!ui::fully_visible(
            bounds + scroll.offset(),
            scroll.bounds()
        ));
    }

    #[gpui::test]
    fn terminal_menu_reveals_offscreen_paste_before_accepting_enter(
        app: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (session, _peer) = super::super::test_support::ready_terminal_pair();
        let (pane, ref mut cx) = terminal(app, session, &dir);
        cx.simulate_resize(gpui::size(px(440.), px(130.)));
        cx.update(|window, cx| {
            window.activate_window();
            pane.read(cx).focus.clone().focus(window, cx);
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("first\nsecond".into()));
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("shift-f10");
        let scroll = pane.read_with(cx, |view, _| view.menu_scroll.clone());
        scroll_away(cx, &scroll, 1, -400.);
        cx.simulate_keystrokes("enter");
        release(cx, "enter");
        pane.read_with(cx, |view, _| {
            assert!(view.paste_preview.is_none(), "activated an offscreen Paste");
            assert!(view.menu.is_some());
        });
        cx.simulate_keystrokes("enter");
        release(cx, "enter");
        assert!(pane.read_with(cx, |view, _| view.paste_preview.is_some()));
    }

    #[gpui::test]
    fn terminal_menu_reveals_offscreen_close_after_scrolling_with_space_held(
        app: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (session, _peer) = connected_pair();
        let (pane, ref mut cx) = terminal(app, session, &dir);
        let mut events = cx.cx.events(&pane);
        let mut close_requested = || {
            std::iter::from_fn(|| events.try_recv().ok())
                .any(|event| matches!(event, PaneEvent::Close(0)))
        };
        cx.simulate_resize(gpui::size(px(440.), px(150.)));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let trigger = cx.debug_bounds("terminal-menu-trigger").unwrap();
        cx.simulate_click(trigger.center(), Default::default());
        cx.simulate_keystrokes("end");
        cx.simulate_keystrokes("space");
        let (scroll, last) = pane.read_with(cx, |view, _| {
            (view.menu_scroll.clone(), view.menu_items().len() - 1)
        });
        scroll_away(cx, &scroll, last, 400.);
        release(cx, "space");
        assert!(!close_requested(), "activated an offscreen Close");
        assert!(pane.read_with(cx, |view, _| view.menu.is_some()));
        cx.simulate_keystrokes("space");
        release(cx, "space");
        assert!(close_requested());
    }

    #[gpui::test]
    fn context_shortcuts_copy_selected_output_and_open_find(app: &mut gpui::TestAppContext) {
        use super::super::test_support::{focused_terminal, wait_for_terminal};
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, mut peer) = focused_terminal(app, &dir);
        peer.write_all(b"release started").unwrap();
        wait_for_terminal(&pane, cx, "output", |view, _| {
            view.snapshot.as_ref().is_some_and(|s| s.has_content)
        });
        cx.simulate_keystrokes("shift-f10 ctrl-shift-a");
        assert!(pane.read_with(cx, |view, _| view.menu.is_none()));
        wait_for_terminal(&pane, cx, "selected output", |view, _| {
            view.snapshot.as_ref().unwrap().has_selection
        });
        cx.simulate_keystrokes("shift-f10 ctrl-shift-c");
        wait_for_terminal(&pane, cx, "copied output", |_, cx| {
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .is_some_and(|text| text.trim_end() == "release started")
        });
        cx.simulate_keystrokes("shift-f10 ctrl-shift-f");
        cx.update(|window, cx| {
            let view = pane.read(cx);
            assert!(view.menu.is_none());
            assert!(view.search_input.read(cx).focus_handle().is_focused(window));
        });
    }

    #[gpui::test]
    fn context_shortcuts_paste_once_and_respect_cancellation(app: &mut gpui::TestAppContext) {
        let sent = super::super::test_support::capture_terminal_input(app, |pane, cx, _| {
            cx.update(|_, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string("demo".into()))
            });
            cx.simulate_keystrokes("shift-f10 escape ctrl-shift-v");
            release(cx, "escape");
            for shortcut in ["ctrl-shift-v", "shift-insert"] {
                cx.simulate_keystrokes("shift-f10 ctrl-v");
                assert!(pane.read_with(cx, |view, _| view.menu.is_some()));
                cx.simulate_keystrokes(shortcut);
                assert!(pane.read_with(cx, |view, _| view.menu.is_none()));
                crate::app::repeat_key(cx, shortcut);
                release(cx, shortcut);
            }
            cx.simulate_keystrokes("ctrl-c ctrl-a ctrl-v insert");
        });
        assert_eq!(sent, b"demodemo\x03\x01\x16\x1b[2~");
    }

    #[gpui::test]
    fn interrupted_menu_confirmation_cannot_paste_into_the_shell(app: &mut gpui::TestAppContext) {
        let sent = super::super::test_support::capture_terminal_input(app, |pane, cx, _| {
            cx.update(|_, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string("sample".into()))
            });
            for (confirm, interrupt) in [("enter", "ctrl-shift-c"), ("space", "enter")] {
                cx.simulate_keystrokes("shift-f10");
                cx.simulate_keystrokes(confirm);
                cx.simulate_keystrokes(interrupt);
                release(cx, interrupt);
                release(cx, confirm);
                if pane.read_with(cx, |view, _| view.menu.is_some()) {
                    cx.simulate_keystrokes("escape");
                    release(cx, "escape");
                }
            }
            cx.simulate_keystrokes("shift-f10 enter");
            let find = cx
                .debug_bounds("terminal-context-workspace-search-terminal-output")
                .unwrap()
                .center();
            cx.simulate_mouse_down(find, MouseButton::Left, Default::default());
            release(cx, "enter");
            cx.simulate_mouse_up(find, MouseButton::Left, Default::default());
            assert!(pane.read_with(cx, |view, _| view.search_origin.is_some()));
            cx.simulate_keystrokes("escape");
            release(cx, "escape");
            cx.simulate_keystrokes("shift-f10 enter");
            release(cx, "enter");
        });
        assert_eq!(sent, b"sample");
    }

    #[gpui::test]
    fn context_paste_never_sends_the_held_menu_enter_to_the_shell(app: &mut gpui::TestAppContext) {
        let sent = captured_input(app, |cx| {
            cx.update(|_, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string("echo test".into()))
            });
            cx.simulate_keystrokes("shift-f10");
            cx.simulate_keystrokes("enter");
            for _ in 0..2 {
                cx.simulate_event(KeyDownEvent {
                    keystroke: gpui::Keystroke::parse("enter").unwrap(),
                    is_held: true,
                    prefer_character_input: false,
                });
            }
            release(cx, "enter");
            cx.simulate_input("2");
            cx.simulate_keystrokes("enter");
        });
        assert_eq!(sent, b"echo test2\r\n");
    }

    #[gpui::test]
    fn escape_cancels_terminal_menu_activation_in_either_release_order(
        app: &mut gpui::TestAppContext,
    ) {
        let sent = captured_input(app, |cx| {
            cx.update(|_, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string("do not paste".into()))
            });
            for key in ["enter", "space"] {
                cx.simulate_keystrokes("shift-f10 escape");
                cx.simulate_keystrokes(key);
                release(cx, key);
                release(cx, "escape");

                cx.simulate_keystrokes("shift-f10");
                cx.simulate_keystrokes(key);
                cx.simulate_keystrokes("escape");
                release(cx, "escape");
                cx.simulate_event(KeyDownEvent {
                    keystroke: gpui::Keystroke::parse(key).unwrap(),
                    is_held: true,
                    prefer_character_input: false,
                });
                release(cx, key);
            }
            cx.simulate_keystrokes("enter");
        });
        assert_eq!(sent, b"\r\n");
    }

    #[gpui::test]
    fn escape_cancels_terminal_menu_navigation_and_mouse_activation(
        app: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (session, _peer) = connected_pair();
        let (pane, ref mut cx) = terminal(app, session, &dir);
        let mut events = cx.cx.events(&pane);
        let mut close_requested = || {
            std::iter::from_fn(|| events.try_recv().ok())
                .any(|event| matches!(event, PaneEvent::Close(0)))
        };
        for gesture in ["navigation", "hover", "press", "click", "normal"] {
            pane.update_in(cx, |pane, window, cx| {
                window.activate_window();
                pane.toggle_menu(window, cx);
            });
            cx.run_until_parked();
            let close = pane.read_with(cx, |pane, _| {
                let index = pane.menu_items().len() - 1;
                pane.menu_scroll.bounds_for_item(index).unwrap().center()
                    + pane.menu_scroll.offset()
            });
            if gesture == "press" {
                cx.simulate_mouse_down(close, MouseButton::Left, Default::default());
            }
            if gesture != "normal" {
                cx.simulate_keystrokes("escape");
            }
            match gesture {
                "navigation" => cx.simulate_keystrokes("end"),
                "hover" => cx.simulate_mouse_move(close, None, Default::default()),
                "press" => cx.simulate_mouse_up(close, MouseButton::Left, Default::default()),
                _ => cx.simulate_click(close, Default::default()),
            }
            release(cx, "escape");
            assert_eq!(close_requested(), gesture == "normal", "{gesture}");
            assert!(
                pane.read_with(cx, |pane, _| pane.menu.is_none()),
                "{gesture}"
            );
        }
    }

    #[gpui::test]
    fn cancelling_terminal_context_menu_preserves_the_query_and_blocks_paste(
        app: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (session, _peer) = connected_pair();
        let (pane, ref mut cx) = terminal(app, session, &dir);
        pane.update_in(cx, |pane, window, cx| {
            window.activate_window();
            pane.open_search(window, cx);
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("one\ntwo".into()));
        });
        cx.run_until_parked();
        cx.simulate_input("error X");
        for cancel in ["escape", "outside", "pending paste"] {
            cx.simulate_keystrokes("shift-left");
            let canvas = pane.read_with(cx, |pane, _| pane.bounds.unwrap());
            cx.simulate_mouse_down(canvas.center(), MouseButton::Right, Default::default());
            cx.simulate_mouse_up(canvas.center(), MouseButton::Right, Default::default());
            cx.run_until_parked();
            let paste = pane.read_with(cx, |pane, _| {
                assert!(
                    pane.menu
                        .as_ref()
                        .is_some_and(|menu| menu.context.is_some())
                );
                pane.menu_scroll.bounds_for_item(1).unwrap().center() + pane.menu_scroll.offset()
            });
            if cancel == "outside" {
                cx.simulate_click(
                    canvas.origin + gpui::point(px(4.), px(4.)),
                    Default::default(),
                );
            } else {
                if cancel == "pending paste" {
                    cx.simulate_mouse_down(paste, MouseButton::Left, Default::default());
                }
                cx.simulate_keystrokes("escape");
                if cancel == "pending paste" {
                    cx.simulate_mouse_up(paste, MouseButton::Left, Default::default());
                }
                release(cx, "escape");
            }
            cx.run_until_parked();
            pane.update_in(cx, |pane, window, cx| {
                assert!(
                    pane.menu.is_none() && pane.paste_preview.is_none(),
                    "{cancel}"
                );
                let query = pane.search_input.read(cx);
                assert!(query.focus_handle().is_focused(window), "{cancel}");
                assert_eq!(query.selected_text(), Some("X"));
            });
            cx.simulate_keystrokes("right");
        }
    }

    #[gpui::test]
    fn terminal_menu_waits_for_a_paste_into_find(app: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (session, _peer) = connected_pair();
        let (pane, ref mut cx) = terminal(app, session, &dir);
        pane.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.open_search(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("error X");
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("shift-left ctrl-v");
        let trigger = cx.debug_bounds("terminal-menu-trigger").unwrap().center();
        cx.simulate_click(trigger, Default::default());
        cx.update(|_, cx| copy.publish("500".into(), cx));
        cx.run_until_parked();
        cx.update(|window, cx| {
            let view = pane.read(cx);
            let query = view.search_input.read(cx);
            assert_eq!(query.value(), "error 500");
            assert!(query.focus_handle().is_focused(window));
            assert!(view.menu.is_none());
        });
        cx.simulate_click(trigger, Default::default());
        cx.run_until_parked();
        assert!(pane.read_with(cx, |view, _| view.menu.is_some()));
    }

    #[gpui::test]
    fn cancelling_pane_menu_restores_find_instead_of_typing_into_the_shell(
        app: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (session, _peer) = connected_pair();
        let (pane, ref mut cx) = terminal(app, session, &dir);
        pane.update_in(cx, |pane, window, cx| {
            window.activate_window();
            pane.open_search(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("error X");
        cx.simulate_keystrokes("shift-left");
        let trigger = cx.debug_bounds("terminal-menu-trigger").unwrap().center();
        cx.simulate_click(trigger, Default::default());
        cx.run_until_parked();
        assert!(pane.read_with(cx, |pane, _| pane.menu.is_some()));
        cx.simulate_keystrokes("escape");
        release(cx, "escape");
        assert!(pane.read_with(cx, |pane, _| pane.menu.is_none()));
        cx.simulate_input("500");
        pane.read_with(cx, |pane, cx| {
            assert_eq!(pane.search_input.read(cx).value(), "error 500");
        });

        // The bar may also be visible while the terminal itself had focus.
        pane.update_in(cx, |pane, window, cx| pane.focus.focus(window, cx));
        cx.run_until_parked();
        cx.simulate_click(trigger, Default::default());
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        release(cx, "escape");
        cx.update(|window, cx| assert!(pane.read(cx).focus.is_focused(window)));
    }

    #[gpui::test]
    fn pane_menu_zoom_returns_typing_to_the_active_search(app: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (session, _peer) = connected_pair();
        let (pane, ref mut cx) = terminal(app, session, &dir);
        let mut events = cx.cx.events(&pane);
        pane.update_in(cx, |pane, window, cx| {
            window.activate_window();
            pane.layout_actions.multiple = true;
            pane.open_search(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("error X");
        cx.simulate_keystrokes("shift-left");
        let trigger = cx.debug_bounds("terminal-menu-trigger").unwrap().center();
        cx.simulate_click(trigger, Default::default());
        cx.run_until_parked();
        cx.simulate_keystrokes("home enter");
        release(cx, "enter");
        assert!(
            std::iter::from_fn(|| events.try_recv().ok())
                .any(|event| matches!(event, PaneEvent::Zoom))
        );
        cx.simulate_input("500");
        pane.read_with(cx, |pane, cx| {
            assert_eq!(pane.search_input.read(cx).value(), "error 500")
        });
    }

    #[gpui::test]
    fn live_button_keeps_typing_in_find_after_browsing_history(app: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (previous, _peer1) = connected_pair();
        let (current, _peer2) = connected_pair();
        let (pane, ref mut cx) = terminal(app, previous, &dir);
        pane.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.reconnect(current, cx);
            view.choose_run(0, window, cx);
            view.open_search(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("error X");
        cx.simulate_keystrokes("shift-left");
        cx.update(|window, cx| window.focus_next(cx));
        cx.run_until_parked();
        let live = cx.debug_bounds("terminal-return-to-live").unwrap();
        cx.simulate_click(live.center(), Default::default());
        cx.simulate_input("42");
        pane.read_with(cx, |view, cx| {
            assert!(!view.viewing_archive());
            assert_eq!(view.search_input.read(cx).value(), "error 42");
        });

        pane.update_in(cx, |view, window, cx| {
            view.choose_run(0, window, cx);
            view.focus.focus(window, cx);
        });
        cx.run_until_parked();
        let live = cx.debug_bounds("terminal-return-to-live").unwrap();
        cx.simulate_click(live.center(), Default::default());
        cx.update(|window, cx| {
            let view = pane.read(cx);
            assert!(!view.viewing_archive());
            assert!(view.focus.is_focused(window));
        });
    }

    #[gpui::test]
    fn switching_runs_from_the_menu_preserves_typing_in_find(app: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (previous, _peer1) = connected_pair();
        let (current, _peer2) = connected_pair();
        let (pane, ref mut cx) = terminal(app, previous, &dir);
        pane.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.reconnect(current, cx);
            view.choose_run(1, window, cx);
            view.open_search(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("error X");
        cx.simulate_keystrokes("shift-left");
        for (action, archive) in [
            (PaneMenuAction::PreviousRun, true),
            (PaneMenuAction::ReturnToLive, false),
        ] {
            let trigger = cx.debug_bounds("terminal-menu-trigger").unwrap().center();
            cx.simulate_click(trigger, Default::default());
            pane.update_in(cx, |view, window, cx| {
                assert!(view.menu.is_some());
                view.menu_action(action, window, cx);
                assert_eq!(view.viewing_archive(), archive);
                assert!(view.search_input.read(cx).focus_handle().is_focused(window));
            });
            cx.run_until_parked();
        }
        cx.simulate_input("42");
        pane.read_with(cx, |view, cx| {
            assert_eq!(view.search_input.read(cx).value(), "error 42")
        });
    }

    #[gpui::test]
    fn pane_menu_release_never_activates_a_different_row(app: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (session, _peer) = connected_pair();
        let (pane, ref mut cx) = terminal(app, session, &dir);
        let mut events = cx.cx.events(&pane);
        let mut close_requested = || {
            std::iter::from_fn(|| events.try_recv().ok())
                .any(|event| matches!(event, PaneEvent::Close(0)))
        };
        pane.update_in(cx, |pane, window, cx| {
            window.activate_window();
            pane.toggle_menu(window, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("terminal-menu-popup").is_some());
        cx.simulate_keystrokes("end enter");
        cx.simulate_modifiers_change(gpui::Modifiers::shift());
        cx.simulate_modifiers_change(gpui::Modifiers::none());
        release(cx, "enter");
        assert!(!close_requested(), "interrupted Enter closed the pane");
        cx.simulate_keystrokes("end space");
        assert!(!close_requested());
        cx.simulate_keystrokes("up");
        release(cx, "space");
        assert!(pane.read_with(cx, |pane, _| pane.menu.is_some()));
        cx.simulate_keystrokes("end enter");
        cx.deactivate_window();
        cx.run_until_parked();
        cx.update(|window, _| window.activate_window());
        pane.update_in(cx, |pane, window, cx| {
            if pane.menu.is_none() {
                pane.toggle_menu(window, cx);
            }
        });
        cx.run_until_parked();
        release(cx, "enter");
        assert!(!close_requested());
        cx.simulate_keystrokes("end enter");
        pane.read_with(cx, |pane, _| {
            pane.window_state.set_locked(true);
            pane.window_state.set_locked(false);
        });
        release(cx, "enter");
        assert!(!close_requested(), "a lock must invalidate the menu press");
        cx.simulate_keystrokes("end space");
        release(cx, "space");
        assert!(close_requested());
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn archived_ssh_pane_returns_to_the_live_shell_before_allowing_disconnect(
        app: &mut gpui::TestAppContext,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let (_server, config, [previous, current]) =
            crate::app::test_ssh::sessions(directory.path());
        let live = current.id();
        let (pane, ref mut cx) = super::super::test_support::terminal_pane(
            app,
            previous,
            &directory,
            2,
            Some(rustterm::config::Profile::ssh("Build", config)),
        );
        let mut events = cx.cx.events(&pane);
        pane.update_in(cx, |pane, window, cx| {
            window.activate_window();
            pane.reconnect(current, cx);
            pane.choose_run(1, window, cx);
            pane.menu_action(PaneMenuAction::PreviousRun, window, cx);
            pane.toggle_menu(window, cx);
            let items = pane.menu_items();
            assert!(
                !items
                    .iter()
                    .any(|item| item.label == i18n_key::COMMON_DISCONNECT)
            );
            let item = items
                .iter()
                .find(|item| item.label == i18n_key::TERMINAL_RETURN_TO_LIVE_CONNECTION)
                .unwrap();
            pane.menu_action(item.action, window, cx);
            assert_eq!(pane.history_run(), Some(live));
            assert!(pane.focus.is_focused(window));

            // A delayed disconnect must not follow the user into an archive.
            let disconnect = pane.connection_menu_item();
            pane.menu_action(PaneMenuAction::PreviousRun, window, cx);
            pane.menu_action(disconnect.action, window, cx);
            assert_ne!(pane.history_run(), Some(live));
            pane.run_connection_action(pane.connection_command().0, window, cx);
            assert_eq!(pane.history_run(), Some(live));
        });
        assert!(
            !std::iter::from_fn(|| events.try_recv().ok())
                .any(|event| matches!(event, PaneEvent::DisconnectTerminal(_)))
        );
        pane.update_in(cx, |pane, window, cx| {
            assert_eq!(
                pane.connection_menu_item().label,
                i18n_key::COMMON_DISCONNECT
            );
            pane.run_connection_action(pane.connection_command().0, window, cx);
        });
        assert!(
            std::iter::from_fn(|| events.try_recv().ok())
                .any(|event| matches!(event, PaneEvent::DisconnectTerminal(2)))
        );
        pane.update_in(cx, |pane, _, cx| pane.close(cx));
    }

    #[test]
    fn shift_f10_is_listed_for_the_terminal_context_menu_only() {
        use rustterm::config::ShortcutChord;
        assert_eq!(
            ShortcutChord::fixed_label(i18n_key::TERMINAL_CONTEXT_MENU),
            "Shift+F10"
        );
        assert_eq!(
            ShortcutChord::fixed_label(i18n_key::WORKSPACE_PANE_ACTIONS),
            ""
        );
    }

    #[test]
    fn changed_host_has_a_review_action_even_on_the_first_connection_attempt() {
        let mut state = SessionState::WaitingHostKey {
            review_id: rustterm::config::Uuid::new_v4(),
            host: "jump.example".into(),
            port: 2222,
            is_jump: true,
            previous: vec![],
            algorithm: "ssh-ed25519".into(),
            fingerprint: "SHA256:offered".into(),
        };
        assert!(!ssh_recovery_visible(
            TerminalKind::Ssh,
            Some(&state),
            None,
            false
        ));
        if let SessionState::WaitingHostKey { previous, .. } = &mut state {
            previous.push(rustterm::session::HostKeyFingerprint {
                algorithm: "ssh-rsa".into(),
                fingerprint: "SHA256:saved".into(),
            });
        }
        assert!(ssh_recovery_visible(
            TerminalKind::Ssh,
            Some(&state),
            None,
            false
        ));
        assert!(ssh_recovery_visible(
            TerminalKind::Telnet,
            Some(&state),
            None,
            false
        ));
        assert!(!ssh_recovery_visible(
            TerminalKind::Telnet,
            Some(&SessionState::Disconnected { exit_code: None }),
            None,
            false
        ));
        assert!(state_label(state).contains("jump.example:2222"));
    }

    #[test]
    fn ssh_recovery_is_visible_after_exit_and_during_retry_but_clears_on_success() {
        let retry = Some(RetryProgress::Connecting { attempt: 2 });
        assert!(!ssh_recovery_visible(
            TerminalKind::Ssh,
            Some(&SessionState::Connecting),
            None,
            false
        ));
        assert!(ssh_recovery_visible(
            TerminalKind::Ssh,
            Some(&SessionState::Connecting),
            retry,
            false
        ));
        assert!(!ssh_recovery_visible(
            TerminalKind::Ssh,
            Some(&SessionState::Connected),
            retry,
            false
        ));
        assert!(ssh_recovery_visible(
            TerminalKind::Ssh,
            Some(&SessionState::Disconnected { exit_code: Some(0) }),
            None,
            false
        ));
        assert!(ssh_recovery_visible(TerminalKind::Ssh, None, None, true));
        assert!(!ssh_recovery_visible(TerminalKind::Ssh, None, None, false));
    }
}
