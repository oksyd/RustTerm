use super::{CommandHistoryEvent, CommandHistoryView, CommandMenu, Execution};
use crate::app::ui::{self, Icon};
use gpui::{
    AnyElement, App, ClipboardItem, Context, KeyDownEvent, KeyUpEvent, Pixels, Point, Window,
    anchored, div, prelude::*, px,
};
use rustterm::{config::Uuid, i18n::messages as i18n_key, i18n::tr, terminal::ShellCommand};

#[derive(Clone, Copy)]
enum Action {
    Reveal,
    Insert,
    CopyCommand,
    CopyOutput,
}

// Only hand focus back to the shell after the activation key is released.
pub(super) enum Pressed {
    Close,
    Reveal(Execution),
    Menu { menu: CommandMenu, space: bool },
}

impl Pressed {
    fn matches(&self, key: &str) -> bool {
        match self {
            Self::Close => key == "escape",
            Self::Menu { space: true, .. } => key == "space",
            _ => matches!(key, "enter" | "return"),
        }
    }
}

const ACTIONS: [(Action, &str, Icon); 4] = [
    (
        Action::Reveal,
        i18n_key::TERMINAL_LOCATE_COMMAND,
        Icon::Search,
    ),
    (
        Action::Insert,
        i18n_key::TERMINAL_INSERT_INTO_TERMINAL,
        Icon::Enter,
    ),
    (
        Action::CopyCommand,
        i18n_key::TERMINAL_COPY_COMMAND,
        Icon::Copy,
    ),
    (
        Action::CopyOutput,
        i18n_key::TERMINAL_COPY_COMMAND_OUTPUT,
        Icon::Copy,
    ),
];

impl CommandHistoryView {
    fn output_focus(&self, target: Execution) -> Option<&gpui::FocusHandle> {
        let (output, focus) = self.focused_output.as_ref()?;
        (*output == target).then_some(focus)
    }

    pub(super) fn open_menu(
        &mut self,
        run: Uuid,
        command: u64,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = Execution { run, command };
        // Re-selecting the current command resets its scroll and output pin.
        if self.selection_target() == Some(target) {
            self.sync(cx);
            self.pressed = None;
        } else {
            self.select(run, command, cx);
        }
        let Some(index) = ACTIONS
            .iter()
            .position(|(action, _, _)| self.command_for_action(target, *action, cx).is_ok())
        else {
            return;
        };
        self.menu = Some(CommandMenu {
            target,
            position,
            index,
            // A second right-click can reopen the menu before focus returns to the preview.
            return_to_output: self
                .output_focus(target)
                .is_some_and(|focus| self.resume_output || focus.is_focused(window)),
        });
        self.menu_scroll.scroll_to_item(index);
        self.menu_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.take() else {
            return;
        };
        self.pressed = None;
        // Window deactivation blurs the menu without moving logical focus.
        // Respect an explicit focus change to another control.
        if self.menu_focus.is_focused(window) {
            // The preview may have disappeared while the menu was open.
            self.resume_output = menu.return_to_output;
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    fn command_for_action(
        &self,
        target: Execution,
        action: Action,
        cx: &App,
    ) -> Result<&ShellCommand, &'static str> {
        let Some(command) = self.selected_record(target, cx) else {
            return Err(i18n_key::TERMINAL_THE_SELECTED_COMMAND_IS_NO_LONGER_RETAINED_SELECT_ANOTHER_COMMAND);
        };
        let terminal = self.terminal.read(cx);
        let reason = match action {
            Action::Reveal => terminal.command_location_unavailable(),
            Action::Insert if command.command.chars().any(char::is_control) => {
                Some(i18n_key::COMMON_COMMANDS_WITH_CONTROL_CHARACTERS_CANNOT_BE_INSERTED)
            }
            Action::Insert if !terminal.is_running() => {
                Some(i18n_key::COMMON_CONNECT_THE_TERMINAL_BEFORE_INSERTING_COMMANDS)
            }
            Action::Insert if !terminal.can_insert_history_command(target.run) => {
                Some(i18n_key::TERMINAL_INSERT_REQUIRES_A_SINGLE_LINE_COMMAND_AND_AN_IDLE_SHELL)
            }
            Action::CopyOutput => super::command_output(command).err(),
            _ => None,
        };
        reason.map_or(Ok(command), Err)
    }

    fn run_action(
        &mut self,
        target: Execution,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Revalidate after a reconnect, a new command or history eviction.
        self.sync(cx);
        let Ok(command) = self.command_for_action(target, action, cx) else {
            return;
        };
        match action {
            Action::CopyCommand => {
                crate::app::clipboard::write(
                    cx,
                    ClipboardItem::new_string(command.command.clone()),
                );
            }
            Action::CopyOutput => {
                if let Ok(output) = super::command_output(command) {
                    crate::app::clipboard::write(cx, ClipboardItem::new_string(output.to_string()));
                }
            }
            Action::Reveal | Action::Insert => {}
        }
        if self.menu.is_some() {
            self.close_menu(window, cx);
        }
        match action {
            Action::Reveal => cx.emit(CommandHistoryEvent::Reveal {
                run: target.run,
                command: target.command,
            }),
            Action::Insert => cx.emit(CommandHistoryEvent::Insert {
                run: target.run,
                command: target.command,
            }),
            Action::CopyCommand | Action::CopyOutput => {}
        }
    }

    pub(super) fn action_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mods = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        let copy = crate::app::clipboard::copy_shortcut(
            &event.keystroke,
            mods == gpui::Modifiers::secondary_key(cx),
        );
        let enter = matches!(key, "enter" | "return") && !mods.modified();
        let space = key == "space" && !mods.modified() && self.menu.is_some();
        // A different key cancels a pending activation. Overlapping Enter and
        // Space must not arm the second key or confirm the first on release.
        let interrupted = self
            .pressed
            .take_if(|pressed| !matches!(pressed, Pressed::Close) && !pressed.matches(key))
            .is_some();
        if self.menu.is_none()
            && key != "escape"
            && !(self.focus.is_focused(window) && (copy || enter))
        {
            return false;
        }
        window.prevent_default();
        cx.stop_propagation();
        if !window.is_window_active() || matches!(self.pressed, Some(Pressed::Close)) {
            return true;
        }
        if matches!(key, "up" | "down" | "tab" | "home" | "end") {
            self.navigate_menu(event, cx);
        } else if ui::popup::command_key(event) == Some("escape") {
            self.pressed = Some(Pressed::Close);
        } else if !event.is_held
            && copy
            && let Some(target) = self.selection_target()
        {
            self.pressed = None;
            if self.menu.is_none() {
                // Reveal the source without making a second copy keystroke necessary.
                self.ensure_command_visible(cx);
            }
            self.run_action(target, Action::CopyCommand, window, cx);
        } else if !event.is_held && (enter || space) && !interrupted && self.pressed.is_none() {
            self.pressed = self.pending_activation(space, cx);
        }
        true
    }

    fn pending_activation(&self, space: bool, cx: &App) -> Option<Pressed> {
        let target = self.selection_target()?;
        if let Some(menu) = self.menu {
            self.command_for_action(target, ACTIONS[menu.index].0, cx)
                .ok()?;
            Some(Pressed::Menu { menu, space })
        } else {
            self.command_for_action(target, Action::Reveal, cx).ok()?;
            Some(Pressed::Reveal(target))
        }
    }

    pub(super) fn action_key_up(
        &mut self,
        event: &KeyUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pressed) = self.pressed.take_if(|p| p.matches(&event.keystroke.key)) else {
            return;
        };
        window.prevent_default();
        cx.stop_propagation();
        if !window.is_window_active() || !ui::popup::accepts_modifiers(&event.keystroke) {
            return;
        }
        match pressed {
            Pressed::Close if self.menu.is_some() => self.close_menu(window, cx),
            Pressed::Close => cx.emit(CommandHistoryEvent::Close),
            Pressed::Reveal(target)
                if self.focus.is_focused(window)
                    && self.selection_target() == Some(target)
                    && self.ensure_command_visible(cx) =>
            {
                self.run_action(target, Action::Reveal, window, cx);
            }
            Pressed::Menu { menu, .. }
                if self.menu_focus.is_focused(window)
                    && self.menu.is_some_and(|current| {
                        current.target == menu.target && current.index == menu.index
                    })
                    && ui::popup::ensure_selection_visible(&self.menu_scroll, menu.index, cx) =>
            {
                self.run_action(menu.target, ACTIONS[menu.index].0, window, cx);
            }
            _ => {}
        }
    }

    fn navigate_menu(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let Some(menu) = self.menu else {
            return;
        };
        let enabled =
            ACTIONS.map(|(action, _, _)| self.command_for_action(menu.target, action, cx).is_ok());
        if let Some(index) = ui::popup::next_index(event, menu.index, &enabled) {
            self.menu = Some(CommandMenu { index, ..menu });
            self.menu_scroll.scroll_to_item(index);
            cx.notify();
        }
    }

    fn menu_row(
        &self,
        menu: CommandMenu,
        index: usize,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let (action, label, icon) = ACTIONS[index];
        let reason = self.command_for_action(menu.target, action, cx).err();
        let shortcut = match action {
            Action::Reveal => Some("Enter"),
            Action::CopyCommand if cfg!(target_os = "macos") => Some("⌘C"),
            Action::CopyCommand => Some("Ctrl+C"),
            _ => None,
        };
        let hint = reason.or(matches!(action, Action::Insert)
            .then_some(i18n_key::TERMINAL_INSERTS_A_DRAFT_AT_THE_SHELL_PROMPT_PRESS_ENTER_TO));
        ui::popup::row(
            ("command-context-action", index),
            reason.is_none(),
            menu.index == index,
        )
        .when(reason.is_none(), |row| {
            row.on_mouse_move(ui::popup::select_on_hover(cx, move |this, _, cx| {
                if let Some(menu) = &mut this.menu
                    && menu.index != index
                    && !matches!(this.pressed, Some(Pressed::Close))
                {
                    this.pressed = None;
                    menu.index = index;
                    cx.notify();
                }
            }))
        })
        .when_some(hint, |row, hint| {
            row.tooltip(move |_, cx| cx.new(|_| ui::Tooltip(tr(hint).into())).into())
        })
        .child(ui::icon(icon))
        .child(div().flex_1().min_w_0().truncate().child(tr(label)))
        .when_some(shortcut, |row, shortcut| {
            row.child(
                div()
                    .text_size(px(11.))
                    .text_color(gpui::rgb(ui::colors().muted))
                    .child(shortcut),
            )
        })
        .on_click(cx.listener(move |this, _, window, cx| {
            if !matches!(this.pressed, Some(Pressed::Close))
                && this
                    .menu
                    .is_some_and(|current| current.target == menu.target)
            {
                this.run_action(menu.target, action, window, cx);
            }
            cx.stop_propagation();
        }))
    }

    pub(super) fn render_menu(&self, window: &Window, cx: &Context<Self>) -> Option<AnyElement> {
        let menu = self.menu?;
        let bounds = self.bounds?;
        let width = (bounds.size.width - px(8.)).clamp(px(1.), px(280.));
        let height = (bounds.size.height - px(8.)).clamp(px(1.), px(130.));
        let position = ui::popup::fit(menu.position, gpui::size(width, height), bounds).origin;
        let rendering = ui::RenderPolicy::for_window(window, cx);
        let items = ui::keep_selection_visible(div(), &self.menu_scroll, menu.index, cx)
            .id("command-context-actions")
            .flex()
            .flex_col()
            .min_h_0()
            .overflow_y_scroll()
            .map(ui::preserve_scroll_axes)
            .children((0..ACTIONS.len()).map(|index| self.menu_row(menu, index, cx)));
        let popup = ui::popup::surface(rendering, "command-context-menu")
            .w(width)
            .max_h(height)
            .track_focus(&self.menu_focus)
            .map(ui::popup::cancel_on_interrupt(cx, |this, _| {
                this.pressed
                    .take_if(|key| matches!(key, Pressed::Menu { .. }));
            }))
            .on_mouse_down_out(cx.listener(|this, event, window, cx| {
                this.close_menu(window, cx);
                ui::popup::consume_dismiss_click(event, window, cx);
            }))
            .child(ui::scrollable(items, Some(self.menu_scroll.clone())));
        Some(
            anchored()
                .position(position)
                .child(popup)
                .into_any_element(),
        )
    }
}
