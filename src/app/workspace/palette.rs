use crate::app::workspace::NoticeSource;
#[cfg(test)]
mod command_tests;
mod commands;
mod history;
mod quick_open;
mod results;
#[cfg(test)]
mod route_tests;
use super::Workspace;
use super::menus::MenuAction;
use crate::app::forms::SettingsSection;
use crate::app::pane::{Pane, PaneCommand, PaneEvent, SessionTool};
use crate::app::route_labels::{ConnectionQuery, ConnectionRank, matches_terms};
use crate::app::text_input::{InputEvent, TextInput};
use crate::app::ui;
use crate::app::window_frame::WindowFrame;
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, KeyDownEvent, MouseButton, SharedString,
    Subscription, Window, div, px, rgb, rgba,
};
use history::{HistoryAction, HistoryRecord, history_items};
use quick_open::QuickOpenResults;
#[cfg(test)]
use quick_open::connection_items;
use results::Results;
use rustterm::config::{
    AppConfig, Connection, Group, QuickCommand, QuickOpenOrder, ShortcutAction, Uuid,
};
use rustterm::i18n::messages as i18n_key;
use rustterm::i18n::{Message, tr};

use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PaletteScope {
    Commands,
    Connections,
    Sessions(Uuid),
    TunnelUsers(Uuid),
}

impl PaletteScope {
    fn placeholder(self) -> &'static str {
        match self {
            Self::Commands => i18n_key::WORKSPACE_SEARCH_CONNECTIONS_COMMANDS_AND_ACTIONS,
            Self::Connections | Self::TunnelUsers(_) => {
                i18n_key::WORKSPACE_FILTER_BY_NAME_HOST_OR_GROUP
            }
            Self::Sessions(_) => i18n_key::WORKSPACE_FILTER_SESSIONS,
        }
    }

    fn empty_message(self, config: &AppConfig) -> &'static str {
        match self {
            Self::Commands => i18n_key::CONNECTIONS_PICKER_NO_MATCHES,
            Self::Sessions(_) => i18n_key::WORKSPACE_NO_MATCHING_SESSIONS,
            Self::Connections if config.profiles.is_empty() => {
                i18n_key::WORKSPACE_NO_SAVED_CONNECTIONS_YET_CHOOSE_NEW_CONNECTION_TO_ADD_ONE
            }
            Self::Connections | Self::TunnelUsers(_) => {
                i18n_key::WORKSPACE_NO_MATCHING_CONNECTION_PROFILES
            }
        }
    }
}

pub(super) fn is_reconnect_shortcut(key: &gpui::Keystroke) -> bool {
    key.key.eq_ignore_ascii_case("r")
        && key.modifiers.control
        && key.modifiers.shift
        && !key.modifiers.alt
        && !key.modifiers.platform
}

pub(super) struct Palette {
    open: bool,
    scope: PaletteScope,
    query: Entity<TextInput>,
    quick_open: QuickOpenResults,
    displayed_items: Option<Displayed>,
    name: Entity<TextInput>,
    command: Entity<TextInput>,
    editing: Option<commands::Draft>,
    editor_scroll: gpui::ScrollHandle,
    editor_cancel: FocusHandle,
    editor_save: FocusHandle,
    history_copy: FocusHandle,
    history_save: FocusHandle,
    selected: Option<usize>,
    pressed: Option<Pressed>,
    scroll: gpui::UniformListScrollHandle,
    focus: FocusHandle,
    _subscriptions: [Subscription; 3],
}

enum Pressed {
    Insert(Action),
    Mouse(Action),
}

struct Displayed {
    query: String,
    items: Results,
    viewport: gpui::Size<gpui::Pixels>,
    row_height: gpui::Pixels,
}

fn matches_label(label: &str, detail: &str, query: &str) -> bool {
    query.is_empty() || matches_terms(&format!("{label} {detail}").to_lowercase(), query)
}

// A focusable child can cancel the original edit before its click handler runs.
fn preserve_pending_input(
    field: &Entity<TextInput>,
) -> impl Fn(&gpui::MouseDownEvent, &mut Window, &mut App) + 'static {
    let field = field.clone();
    move |event, window, cx| {
        if matches!(event.button, MouseButton::Left | MouseButton::Right)
            && field.read(cx).has_pending_input()
        {
            window.prevent_default();
            cx.stop_propagation();
        }
    }
}

#[derive(Clone)]
struct Item {
    label: SharedString,
    detail: SharedString,
    action: Action,
}

impl Item {
    fn element_id(&self, index: usize) -> gpui::ElementId {
        match self.action {
            Action::Connect { id, .. } | Action::EditRoute { id, .. } => id.into(),
            Action::Switch { pane, .. } => ("palette-session", pane).into(),
            _ => ("palette-item", index).into(),
        }
    }

    fn history_record(&self) -> Option<HistoryRecord> {
        match self.action {
            Action::History(record) => Some(record),
            _ => None,
        }
    }
}

#[derive(Clone)]
enum Action {
    EditRoute {
        index: usize,
        id: Uuid,
        tunnel: Uuid,
    },
    Connect {
        index: usize,
        id: Uuid,
    },
    Switch {
        profile: Uuid,
        pane: usize,
    },
    Command {
        action: MenuAction,
        target: Option<usize>,
    },
    PasteSaved {
        run: Uuid,
        command: QuickCommand,
    },
    OpenHistory(usize),
    History(HistoryRecord),
    Edit(Uuid),
    SyncFiles(usize),
    AddCommand,
}
impl Action {
    fn same_target(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::History(a), Self::History(b)) => a.same_execution(*b),
            (
                Self::Command {
                    action: a,
                    target: ta,
                },
                Self::Command {
                    action: b,
                    target: tb,
                },
            ) => a == b && ta == tb,
            (
                Self::Switch {
                    pane: a,
                    profile: pa,
                },
                Self::Switch {
                    pane: b,
                    profile: pb,
                },
            ) => a == b && pa == pb,
            (
                Self::EditRoute {
                    id: a, tunnel: ta, ..
                },
                Self::EditRoute {
                    id: b, tunnel: tb, ..
                },
            ) => a == b && ta == tb,
            (Self::Connect { id: a, .. }, Self::Connect { id: b, .. })
            | (Self::Edit(a), Self::Edit(b)) => a == b,
            (
                Self::PasteSaved {
                    run: a,
                    command: ca,
                },
                Self::PasteSaved {
                    run: b,
                    command: cb,
                },
            ) => a == b && ca == cb,
            (Self::OpenHistory(a), Self::OpenHistory(b))
            | (Self::SyncFiles(a), Self::SyncFiles(b)) => a == b,
            (Self::AddCommand, Self::AddCommand) => true,
            _ => false,
        }
    }
}

impl Palette {
    fn take_insert(&mut self) -> Option<Action> {
        match self
            .pressed
            .take_if(|press| matches!(press, Pressed::Insert(_)))
        {
            Some(Pressed::Insert(action)) => Some(action),
            _ => None,
        }
    }

    // A rejected replacement leaves the same results on screen. Keep tracking
    // the chosen target, but do not highlight or accept it until the query is valid.
    fn active_selection(&self, cx: &App) -> Option<usize> {
        self.query.read(cx).accepted_value().and(self.selected)
    }

    fn contains_focus(&self, window: &Window, cx: &App) -> bool {
        // A tabbed-to action joins the focus tree when the queued scroll is laid out.
        self.focus.contains_focused(window, cx)
            || ((self.history_copy.is_focused(window) || self.history_save.is_focused(window))
                && self.scroll.0.borrow().deferred_scroll_to_item.is_some())
    }

    fn keep_filtered_selection(&self, cx: &App) -> bool {
        let Some(shown) = &self.displayed_items else {
            return false;
        };
        if shown.query.trim().is_empty() || shown.query != self.query.read(cx).value() {
            return false;
        }
        match self.active_selection(cx) {
            Some(index) => shown
                .items
                .get(index)
                .is_some_and(|item| matches!(item.action, Action::Connect { .. })),
            // A cleared selection among remaining matches still needs a fresh choice.
            None => !shown.items.is_empty(),
        }
    }

    fn reset_selection(&mut self, cx: &App) {
        self.pressed = None;
        let input = self.query.read(cx).accepted_value();
        // Equivalent edits keep the chosen target, including a cleared
        // selection after another window changed the destination.
        if let (Some(displayed), Some(query)) = (&mut self.displayed_items, input)
            && ConnectionQuery::new(&displayed.query) == ConnectionQuery::new(query)
        {
            query.clone_into(&mut displayed.query);
            return;
        }
        self.selected = input.map(|_| 0);
        self.scroll
            .scroll_to_item_strict(0, gpui::ScrollStrategy::Top);
    }

    fn display(&mut self, items: &Results, window: &Window, cx: &App) {
        let query = self.query.read(cx).value();
        let viewport = window.viewport_size();
        let row_height = self.scope.row_height(window);
        if items.is_empty() {
            self.selected = None;
        } else if let Some(displayed) = &self.displayed_items
            && displayed.query == query
        {
            // Never replace a vanished selection with the action now at its index.
            let previous = self.selected;
            self.selected = previous.and_then(|index| items.match_index(&displayed.items, index));
            if !displayed.keep_browsing(previous, items, row_height, &self.scroll)
                && let (Some(index), Some(next)) = (previous, self.selected)
                && (viewport != displayed.viewport
                    || items.item_row(next) != displayed.items.item_row(index))
            {
                items.reveal(next, &self.scroll);
            }
        }
        self.displayed_items = Some(Displayed {
            query: query.to_owned(),
            items: items.clone(),
            viewport,
            row_height,
        });
    }

    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    pub(super) fn editing_command(&self) -> bool {
        self.editing.is_some()
    }

    pub(super) fn hide(&mut self) {
        self.open = false;
        self.pressed = None;
        self.displayed_items = None;
        self.invalidate_connections();
    }

    pub(super) fn invalidate_connections(&mut self) {
        self.quick_open.invalidate();
    }

    pub(super) fn has_pending_input(&self, cx: &App) -> bool {
        self.is_open()
            && if self.editing.is_some() {
                self.name.read(cx).has_pending_input() || self.command.read(cx).has_pending_input()
            } else {
                self.query.read(cx).has_pending_input()
            }
    }

    pub fn new(host: gpui::AnyWindowHandle, cx: &mut Context<Workspace>) -> Self {
        let query = cx.new(|cx| {
            TextInput::new(
                i18n_key::WORKSPACE_SEARCH_CONNECTIONS_COMMANDS_AND_ACTIONS,
                false,
                cx,
            )
        });
        let editor_scroll = gpui::ScrollHandle::new();
        let name = cx.new(|cx| {
            let mut input = TextInput::new(i18n_key::WORKSPACE_COMMAND_NAME, false, cx);
            input.set_scroll_container(editor_scroll.clone());
            input
        });
        let command = cx.new(|cx| {
            let mut input = TextInput::new(i18n_key::WORKSPACE_COMMAND_TEXT, false, cx);
            input.set_terminal_paste(cx);
            input.set_scroll_container(editor_scroll.clone());
            input
        });
        let subscriptions = [&query, &name, &command].map(|input| {
            Workspace::subscribe_hosted(move |_| Some(host), input, cx, Workspace::palette_input)
        });
        Self {
            open: false,
            scope: PaletteScope::Commands,
            query,
            quick_open: QuickOpenResults::default(),
            displayed_items: None,
            name,
            command,
            editing: None,
            editor_scroll,
            editor_cancel: cx.focus_handle().tab_stop(true),
            editor_save: cx.focus_handle(),
            history_copy: cx.focus_handle().tab_stop(true),
            history_save: cx.focus_handle().tab_stop(true),
            selected: Some(0),
            pressed: None,
            scroll: gpui::UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }
}
impl Workspace {
    fn palette_input(
        &mut self,
        field: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.lock_screen.locked {
            return;
        }
        let panel = &mut self.ui_for_mut(window).palette;
        let searching = field == &panel.query;
        if !panel.is_open() || searching == panel.editing_command() {
            return;
        }
        match event {
            InputEvent::Changed if searching => {
                panel.reset_selection(cx);
                window.refresh();
            }
            InputEvent::Submit if searching => self.run_palette_selection(window, cx),
            InputEvent::Submit if field == &panel.name => {
                if !TextInput::focus_rejected(field, window, cx) {
                    panel.command.read(cx).focus_handle().focus(window, cx);
                }
            }
            InputEvent::Submit if field == &panel.command => self.save_quick_command(window, cx),
            InputEvent::Rejected(message) => {
                if searching {
                    panel.pressed = None;
                }
                field.update(cx, |input, cx| input.show_rejection(message, cx));
                window.refresh();
            }
            _ => {}
        }
    }

    pub(super) fn toggle_palette(
        &mut self,
        scope: PaletteScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.lock_screen.locked
            || self.closing
            || self.modal_in(window).is_some()
            || self.active_authentication(window, cx).is_some()
            || self.host_state(window).prompts.is_busy()
        {
            return;
        }
        let panel = &self.ui_for(window).palette;
        let switching = panel.is_open();
        if switching {
            if panel.scope == scope {
                self.request_palette_close(window, cx);
                return;
            }
            if panel.editing.is_some() {
                return;
            }
        }
        self.remember_popup_focus(window, cx);
        let ui = self.ui_for_mut(window);
        ui.menu.close();
        let panel = &mut ui.palette;
        panel.open = true;
        if !matches!(scope, PaletteScope::Commands | PaletteScope::Connections)
            || !panel.keep_filtered_selection(cx)
        {
            panel.displayed_items = None;
        }
        panel.invalidate_connections();
        panel.scope = scope;
        panel.editing = None;
        panel.query.update(cx, |input, cx| {
            input.set_placeholder(scope.placeholder(), cx);
            if !switching {
                input.clear(cx);
            } else if !input.edit_rejected() {
                // Navigation errors belong to the old action. A rejected edit
                // still belongs to the query shared by both pickers.
                input.clear_validation_error(cx);
            }
        });
        panel.reset_selection(cx);
        panel.query.read(cx).focus_handle().focus(window, cx);
        if panel.displayed_items.is_some() {
            // The same login may move past commands or sessions. Remap it
            // before another key can navigate the old picker's rows.
            let items = self.palette_items(window, cx);
            self.ui_for_mut(window).palette.display(&items, window, cx);
        }
        window.refresh();
    }
    pub(super) fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = &mut self.ui_for_mut(window).palette;
        panel.hide();
        panel.editing = None;
        panel.name.update(cx, |input, cx| input.clear(cx));
        panel.command.update(cx, |input, cx| input.clear(cx));
        self.restore_popup_focus(window, cx);
        window.refresh();
    }
    pub(super) fn focus_palette(&self, window: &mut Window, cx: &mut App) {
        let panel = &self.ui_for(window).palette;
        if panel.editing.is_some() {
            panel.name.read(cx).focus_handle().focus(window, cx);
        } else {
            panel.query.read(cx).focus_handle().focus(window, cx);
        }
    }

    fn cycle_palette_focus(&self, backwards: bool, window: &mut Window, cx: &mut App) {
        let panel = &self.ui_for(window).palette;
        if panel.editing_command() {
            let first = panel.name.read(cx).focus_handle();
            let last = if self.modal_saving {
                &panel.editor_cancel
            } else {
                &panel.editor_save
            };
            if backwards && first.is_focused(window) {
                return last.focus(window, cx);
            }
            if !backwards && last.is_focused(window) {
                return first.focus(window, cx);
            }
        } else if panel.query.read(cx).focus_handle().is_focused(window)
            && let Some(index) = panel.active_selection(cx)
            && let Some(shown) = &panel.displayed_items
            && let Some(history) = shown.items.get(index).and_then(Item::history_record)
        {
            panel
                .scroll
                .scroll_to_item(shown.items.item_row(index), gpui::ScrollStrategy::Nearest);
            let action = if backwards || !history.has_output {
                &panel.history_save
            } else {
                &panel.history_copy
            };
            return action.focus(window, cx);
        }
        if backwards {
            window.focus_prev(cx);
        } else {
            window.focus_next(cx);
        }
        if !panel.contains_focus(window, cx) {
            self.focus_palette(window, cx);
        }
    }

    pub(super) fn open_general_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Check the invoking window before settings activates the primary window.
        if window.window_handle() != self.primary.state.handle && self.input_composing(window, cx) {
            return;
        }
        self.in_workspace_window(self.primary.state.handle, window, cx, |ws, window, cx| {
            ws.open_settings(SettingsSection::General, window, cx)
        });
    }

    fn picker_owns_key(&self, confirm_or_cancel: bool, window: &Window, cx: &App) -> bool {
        let ui = self.ui_for(window);
        // Only confirmation and dismissal compete with an in-progress IME edit.
        if ui.dialog.modal.is_some() {
            return !confirm_or_cancel || !ui.dialog.has_pending_input(cx);
        }
        if ui.palette.is_open() {
            return !confirm_or_cancel || !ui.palette.has_pending_input(cx);
        }
        if ui.menu.open.is_some() {
            return ui.menu.focus.contains_focused(window, cx)
                && (!confirm_or_cancel || !ui.menu.has_pending_input(cx));
        }
        window.window_handle() == self.primary.state.handle
            && [&self.session_filter, &self.library_search.query]
                .into_iter()
                .any(|field| {
                    let input = field.read(cx);
                    input.focus_handle().is_focused(window)
                        && (!confirm_or_cancel || !input.has_pending_input())
                })
    }

    pub(super) fn workspace_shortcuts(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = &event.keystroke;
        let lock = Self::is_lock_shortcut(event);
        let previewing_tabs = self.host(window).history.preview().is_some();
        let cycling = key.key == "tab"
            && key.modifiers.control
            && !key.modifiers.alt
            && !key.modifiers.platform;
        // The picker owns each press until key-up. Ctrl+Tab is claimed by
        // navigate_session only when the workspace handles the switch.
        let cancelled_drag =
            key.key == "escape" && (self.cancel_resize(window) || cx.stop_active_drag(window));
        let confirm_or_cancel = matches!(key.key.as_str(), "enter" | "return" | "escape");
        let in_picker = !cycling && self.picker_owns_key(confirm_or_cancel, window, cx);
        let repeat = self.navigation_keys.is_repeat(
            event,
            cancelled_drag || previewing_tabs || in_picker,
            cx,
        );
        if cancelled_drag
            || self
                .host_state(window)
                .shortcuts
                .is_repeat(event, false, cx)
            || (repeat
                && !(cycling
                    || (in_picker && !confirm_or_cancel)
                    || PaneCommand::from_key(key) == Some(PaneCommand::NextPane)))
        {
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if !cycling && previewing_tabs {
            // The original pane still owns focus until Ctrl is released.
            if lock {
                self.cancel_tab_switch(window);
            } else {
                if key.key == "escape" {
                    self.cancel_tab_switch(window);
                }
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
        }
        if !self.lock_screen.locked && self.rdp_captures_keyboard(window, cx) {
            self.note_activity();
            return;
        }
        if !lock && self.menu_key(event, window, cx) {
            self.note_activity();
            return;
        }
        if let Some(super::Modal::Settings(form)) = self.modal_in(window)
            && !self.lock_screen.locked
            && !self.modal_saving
            && !self.host_state(window).prompts.is_busy()
            && form.update(cx, |form, cx| form.record_shortcut(event, window, cx))
        {
            self.note_activity();
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        self.lock_key(event, window, cx);
        if !self.lock_screen.locked
            && !self.closing
            && !lock
            && !self.authentication_key(event, window, cx)
            && !self.navigate_session(event, window, cx)
        {
            self.session_shortcuts(event, window, cx);
        }
    }

    pub(super) fn navigate_session(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let modifiers = event.keystroke.modifiers;
        if !modifiers.control
            || modifiers.alt
            || modifiers.platform
            || self.modal_in(window).is_some()
            || self.host_state(window).prompts.is_busy()
            || self.input_composing(window, cx)
            || self.ui_for(window).palette.is_open()
        {
            return false;
        }
        if event.keystroke.key == "tab" {
            let repeat = self.navigation_keys.is_repeat(event, true, cx);
            if !repeat || self.host(window).history.preview().is_some() {
                self.preview_tab_switch(modifiers.shift, window, cx);
            }
        } else if let Some(
            command @ (PaneCommand::NextPane | PaneCommand::Zoom | PaneCommand::NewTab),
        ) = PaneCommand::from_key(&event.keystroke)
        {
            // A focused session owns its keystrokes, including remote consoles.
            if command == PaneCommand::NewTab
                && self
                    .panes
                    .get(&self.window_focus(window))
                    .is_some_and(|pane| pane.focus_handle(cx).contains_focused(window, cx))
            {
                return false;
            }
            if command == PaneCommand::NextPane {
                self.navigation_keys.is_repeat(event, true, cx);
            }
            if let Some(action) = command.key_event(
                event,
                self.window_focus(window),
                self.host_state(window),
                cx,
            ) {
                self.pane_event(&action, window, cx);
            }
        } else {
            return false;
        }
        window.prevent_default();
        cx.stop_propagation();
        true
    }

    pub(super) fn session_shortcuts(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ui = self.ui_for(window);
        let modifiers = event.keystroke.modifiers;
        if event.keystroke.key == ","
            && modifiers.control
            && !modifiers.shift
            && !modifiers.alt
            && !modifiers.platform
        {
            if self.host_state(window).shortcuts.consume(event, window, cx) {
                self.open_general_settings(window, cx);
            }
        } else if let Some(action) = crate::app::interaction::shortcut_action(
            &self.config.settings.shortcuts,
            &event.keystroke,
        ) && self.modal_in(window).is_none()
            && !self.host_state(window).prompts.is_busy()
            && !self.input_composing(window, cx)
        {
            let command = match action {
                ShortcutAction::QuickOpen => MenuAction::QuickOpen,
                ShortcutAction::Palette => MenuAction::Palette,
                ShortcutAction::Sidebar
                    if window.window_handle() == self.primary.state.handle
                        && !ui.palette.is_open()
                        && ui.menu.open.is_none() =>
                {
                    MenuAction::Sidebar
                }
                ShortcutAction::Search if !ui.palette.is_open() && ui.menu.open.is_none() => {
                    let Some(pane) = self.panes.get(&self.window_focus(window)) else {
                        return;
                    };
                    // The terminal handles search after its paste, menu and IME checks.
                    if matches!(pane, Pane::Terminal(_))
                        || !self.action_enabled(MenuAction::Search, window, cx)
                        || !pane.focus_handle(cx).contains_focused(window, cx)
                    {
                        return;
                    }
                    if self.host_state(window).shortcuts.consume(event, window, cx) {
                        pane.open_search(window, cx);
                    }
                    return;
                }
                _ => return,
            };
            if self.host_state(window).shortcuts.consume(event, window, cx) {
                self.menu_action(command, window, cx);
            }
        } else if is_reconnect_shortcut(&event.keystroke)
            && !ui.palette.is_open()
            && self.modal_in(window).is_none()
            && !self.window_dock(window).overlay
            && let Some(pane) = self.panes.get(&self.window_focus(window))
            && pane.focus_handle(cx).contains_focused(window, cx)
        {
            let ready = window.is_window_active()
                && !self.closing
                && !self.modal_saving
                && !self.input_composing(window, cx)
                && !self.host_state(window).prompts.is_busy()
                && !self.primary.state.prompts.is_blocked()
                && self.host_state(window).shortcuts.press(event, cx);
            let started = match pane {
                // Even on a live terminal, don't let the chord become Ctrl+R.
                Pane::Terminal(view) => {
                    ready && view.update(cx, |view, cx| view.reconnect_ended(None, window, cx))
                }
                Pane::Rdp(view) if ready && view.read(cx).can_retry_now() => {
                    self.pane_event(&PaneEvent::Reconnect(self.window_focus(window)), window, cx);
                    true
                }
                _ => return,
            };
            if started {
                self.ui_for_mut(window).menu.close();
                cx.notify();
            }
            window.prevent_default();
            cx.stop_propagation();
        } else if ui.palette.is_open() && !ui.palette.contains_focus(window, cx) {
            self.focus_palette(window, cx);
            window.prevent_default();
            cx.stop_propagation();
        }
    }
    pub(super) fn choose_open_session(
        &mut self,
        profile: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.lock_screen.locked
            || self.closing
            || self.modal_in(window).is_some()
            || self.host_state(window).prompts.is_busy()
            || self.active_authentication(window, cx).is_some()
            || self.input_composing(window, cx)
        {
            return;
        }
        let mut matches = self.picker_sessions(Some(profile));
        let Some((_, first, _, _)) = matches.next() else {
            return;
        };
        let multiple = matches.next().is_some();
        drop(matches);
        if multiple {
            self.release_rdp_control(cx);
            self.toggle_palette(PaletteScope::Sessions(profile), window, cx);
        } else {
            self.open_existing_session(first, profile, window, cx);
        }
    }

    fn open_existing_session(
        &mut self,
        pane: usize,
        profile: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panel = &self.ui_for(window).palette;
        let from_sidebar = !panel.is_open() || matches!(panel.scope, PaletteScope::Sessions(_));
        let result = if self
            .pane_profiles
            .get(&pane)
            .is_some_and(|opened| opened.id == profile)
        {
            self.switch_session(pane, window, cx)
        } else {
            Err(i18n_key::WORKSPACE_SESSION_NO_LONGER_OPEN)
        };
        if self.finish_navigation(result, window, cx) && from_sidebar {
            self.sidebar_overlay_requested = false;
            self.clear_library_search(cx);
        }
    }

    pub(super) fn finish_navigation(
        &mut self,
        result: Result<(), &'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let source = NoticeSource::Navigation;
        let Err(reason) = result else {
            self.notices
                .resolve_in(window.window_handle().window_id(), source);
            return true;
        };
        if self.ui_for(window).palette.is_open() {
            self.palette_error(reason, window, cx);
        } else {
            self.notices.report_in(window, source, reason.into());
            cx.notify();
        }
        false
    }

    fn palette_error(&self, reason: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let query = &self.ui_for(window).palette.query;
        query.update(cx, |input, cx| {
            input.set_validation_error(reason.into(), cx)
        });
        query.read(cx).focus_handle().focus(window, cx);
        window.refresh();
    }

    fn palette_items(&mut self, window: &Window, cx: &App) -> Results {
        let panel = &self.ui_for(window).palette;
        let input = panel.query.read(cx).value();
        let destination_query = ConnectionQuery::new(input);
        match panel.scope {
            PaletteScope::Connections => {
                return self.quick_open_items(&destination_query, window, cx);
            }
            scope @ PaletteScope::TunnelUsers(_) => {
                return Results::plain(
                    self.saved_matches(scope, &destination_query, window, Default::default())
                        .items,
                    Rc::default(),
                );
            }
            PaletteScope::Sessions(id) => {
                return Results::plain(
                    self.session_items(Some(id), &destination_query, window, cx)
                        .items,
                    Rc::default(),
                );
            }
            PaletteScope::Commands => {}
        }
        let connections = self
            .saved_matches(
                PaletteScope::Commands,
                &destination_query,
                window,
                Default::default(),
            )
            .items;
        let query = input.trim().to_lowercase();
        let focused = self.window_focus(window);
        let commands = self
            .palette_commands()
            .into_iter()
            .filter(|&(_, label, shortcut)| {
                query.is_empty()
                    || crate::app::interaction::matches_shortcut(&query, tr(label), shortcut)
            })
            .map(|(action, label, shortcut)| Item {
                label: tr(label).into(),
                detail: shortcut.to_owned().into(),
                action: Action::Command {
                    action,
                    target: action.targets_pane().then_some(focused),
                },
            });
        let mut items = Vec::new();
        for (label, detail, action) in [
            (
                i18n_key::WORKSPACE_ADD_SAVED_COMMAND,
                "",
                Action::AddCommand,
            ),
            (
                i18n_key::WORKSPACE_COMMAND_HISTORY,
                "",
                Action::OpenHistory(focused),
            ),
            (
                match self.panes.get(&focused) {
                    Some(Pane::Terminal(terminal)) => terminal.read(cx).sftp_follow().toggle_hint(),
                    _ => i18n_key::WORKSPACE_FOLLOW_TERMINAL_DIRECTORY_IN_SFTP,
                },
                "SFTP",
                Action::SyncFiles(focused),
            ),
        ] {
            items.push(Item {
                label: tr(label).into(),
                detail: detail.to_owned().into(),
                action,
            });
        }
        items.retain(|item| matches_label(&item.label, &item.detail, &query));
        let closed = self.recent_tabs(!query.is_empty());
        let limit = if query.is_empty() { 1 } else { closed.len() };
        let label = tr(i18n_key::WORKSPACE_REOPEN_CLOSED_TAB);
        let mut closed = closed
            .take(limit)
            .filter_map(|(id, mut title, details)| {
                for detail in &details {
                    title.push_str(" · ");
                    title.push_str(detail);
                }
                let rank = self.recovery.closed_match(
                    id,
                    &destination_query,
                    &format!("{label} {title}"),
                )?;
                Some((
                    rank,
                    Item {
                        label: label.into(),
                        detail: title.into(),
                        action: Action::Command {
                            action: MenuAction::ReopenClosedTab(id),
                            target: None,
                        },
                    },
                ))
            })
            .collect::<Vec<_>>();
        closed.sort_by_key(|(rank, _)| *rank);
        let actions = commands
            .chain(items)
            .chain(closed.into_iter().map(|(_, item)| item))
            .filter(|item| self.palette_action_available(&item.action, window, cx));
        let paste_run = self.saved_command_run(window, cx);
        let saved = commands::saved_items(&self.config.quick_commands, &query, paste_run);
        let history = if !query.is_empty()
            && let Some(Pane::Terminal(view)) = self.panes.get(&focused)
            && let terminal = view.read(cx)
            && let Some(run) = terminal.history_run()
            && terminal.history_actions_allowed(cx)
        {
            history_items(
                run,
                &terminal.command_records(),
                &query,
                paste_run == Some(run),
            )
        } else {
            Vec::new()
        };
        Results::plain(actions.chain(saved).chain(history).collect(), connections)
    }

    fn saved_command_run(&self, window: &Window, cx: &App) -> Option<Uuid> {
        let Pane::Terminal(view) = self.panes.get(&self.window_focus(window))? else {
            return None;
        };
        let terminal = view.read(cx);
        let run = terminal.history_run()?;
        (!self.window_dock(window).overlay
            && terminal.history_actions_allowed(cx)
            && terminal.can_insert_history_command(run))
        .then_some(run)
    }

    fn palette_action_available(&self, action: &Action, window: &Window, cx: &App) -> bool {
        match action {
            Action::Command { action, target } => {
                target.is_none_or(|pane| pane == self.window_focus(window))
                    && self.action_enabled(*action, window, cx)
            }
            Action::PasteSaved { run, .. } => self.saved_command_run(window, cx) == Some(*run),
            Action::SyncFiles(_) | Action::OpenHistory(_) => {
                let Some(Pane::Terminal(terminal)) = self.panes.get(&self.window_focus(window))
                else {
                    return false;
                };
                let terminal = terminal.read(cx);
                match action {
                    Action::SyncFiles(pane) => {
                        *pane == self.window_focus(window)
                            && terminal.sftp_follow().next_choice().is_ok()
                    }
                    Action::OpenHistory(pane) => {
                        *pane == self.window_focus(window) && terminal.history_actions_allowed(cx)
                    }
                    _ => false,
                }
            }
            _ => true,
        }
    }
    fn palette_selection(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<Action> {
        let panel = &self.ui_for(window).palette;
        if !panel.is_open()
            || panel.editing.is_some()
            || self.lock_screen.locked
            || self.host_state(window).prompts.is_busy()
            || panel.query.read(cx).has_pending_input()
        {
            return None;
        }
        let index = panel.active_selection(cx)?;
        if let Some(displayed) = &panel.displayed_items
            && displayed.query == panel.query.read(cx).value()
            && !ui::ensure_uniform_selection_visible(
                &panel.scroll,
                displayed.items.item_row(index),
                panel.scope.row_height(window),
                cx,
            )
        {
            return None;
        }
        Some(
            self.palette_navigation_items(window, cx)
                .get(index)?
                .action
                .clone(),
        )
    }

    fn run_palette_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(action) = self.palette_selection(window, cx) else {
            return;
        };
        // Keep Enter repeats in the query until the user releases the key.
        if matches!(action, Action::PasteSaved { .. } | Action::History(_)) {
            self.ui_for_mut(window).palette.pressed = Some(Pressed::Insert(action));
        } else {
            self.run_palette_action(action, window, cx);
        }
    }

    fn release_palette_insert(
        &mut self,
        event: &gpui::KeyUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.key != "enter" {
            return;
        }
        let panel = &mut self.ui_for_mut(window).palette;
        let Some(original) = panel.take_insert() else {
            return;
        };
        window.prevent_default();
        cx.stop_propagation();
        if window.is_window_active()
            && ui::popup::accepts_modifiers(&event.keystroke)
            && panel.query.read(cx).focus_handle().is_focused(window)
            && let Some(action) = self.palette_selection(window, cx)
            && original.same_target(&action)
        {
            self.run_palette_action(action, window, cx);
        }
    }

    fn palette_navigation_items(&mut self, window: &Window, cx: &App) -> Results {
        let panel = &self.ui_for(window).palette;
        if let Some(displayed) = &panel.displayed_items
            && displayed.query == panel.query.read(cx).value()
        {
            return displayed.items.clone();
        }
        self.palette_items(window, cx)
    }
    fn run_palette_action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ui_for(window).palette.is_open()
            || self.lock_screen.locked
            || !self.palette_action_available(&action, window, cx)
        {
            return;
        }
        match action {
            Action::Command {
                action: MenuAction::QuickOpen,
                ..
            } => {
                self.ui_for(window)
                    .palette
                    .query
                    .update(cx, |input, cx| input.clear(cx));
                self.menu_action(MenuAction::QuickOpen, window, cx);
                return;
            }
            Action::AddCommand => {
                self.edit_quick_command(None, String::new(), window, cx);
                return;
            }
            Action::PasteSaved { ref command, .. }
                if !self.config.quick_commands.contains(command) =>
            {
                cx.notify();
                return;
            }
            Action::Edit(id) => {
                self.edit_quick_command(Some(id), String::new(), window, cx);
                return;
            }
            Action::History(record) => {
                self.run_history_action(record, HistoryAction::Insert, window, cx);
                return;
            }
            Action::Switch { profile, pane } => {
                self.open_existing_session(pane, profile, window, cx);
                return;
            }
            Action::EditRoute { id, tunnel, .. } => {
                if self.ui_for(window).palette.scope != PaletteScope::TunnelUsers(tunnel) {
                    return;
                }
                let Some(profile) = self
                    .config
                    .profiles
                    .iter()
                    .find(|profile| {
                        profile.id == id && profile.connection.ssh_profile() == Some(tunnel)
                    })
                    .cloned()
                else {
                    self.palette_error(i18n_key::WORKSPACE_CONNECTION_UNAVAILABLE, window, cx);
                    return;
                };
                self.close_palette(window, cx);
                self.edit_profile(profile.into(), window, cx);
                if let Some(super::Modal::Profile { form, .. }) = self.modal_in(window) {
                    form.update(cx, |form, cx| form.focus_route(window, cx));
                }
                return;
            }
            Action::Connect { id, .. } => {
                if let Some(profile) = self
                    .config
                    .profiles
                    .iter()
                    .find(|profile| profile.id == id)
                    .cloned()
                {
                    self.open_or_focus_profile(profile, window, cx);
                } else {
                    self.palette_error(i18n_key::WORKSPACE_CONNECTION_UNAVAILABLE, window, cx);
                }
                return;
            }
            _ => self.close_palette(window, cx),
        }
        match action {
            Action::PasteSaved { run, command } => {
                self.focus_pane(self.window_focus(window), window, cx);
                if let Some(Pane::Terminal(terminal)) = self.panes.get(&self.window_focus(window)) {
                    terminal.update(cx, |terminal, cx| {
                        terminal.insert_saved_command(run, command.command, window, cx);
                    });
                }
            }
            Action::OpenHistory(_) => self.open_session_tool(SessionTool::Commands, window, cx),
            Action::Command { action, .. } => self.menu_action(action, window, cx),
            Action::SyncFiles(_) => self.follow_terminal_directory(window, cx),
            _ => {}
        }
        cx.notify();
    }
    pub(super) fn follow_terminal_directory(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.lock_screen.locked
            || self.modal_in(window).is_some()
            || self.host_state(window).prompts.is_busy()
            || self.input_composing(window, cx)
        {
            return;
        }
        let Some(Pane::Terminal(terminal)) = self.panes.get(&self.window_focus(window)) else {
            return;
        };
        let enable = match terminal.read(cx).sftp_follow().next_choice() {
            Ok(enable) => enable,
            Err(reason) => {
                self.notices.report(
                    NoticeSource::Session(self.window_focus(window)),
                    reason.into(),
                );
                cx.notify();
                return;
            }
        };
        terminal.update(cx, |terminal, _| terminal.set_sftp_follow(enable));
        if enable && self.active_files(window).is_none() {
            self.open_session_tool(SessionTool::Files, window, cx);
        }
        cx.notify();
    }
    fn palette_description(
        &self,
        window: &Window,
        item: &Item,
        index: usize,
        selected: bool,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let scope = self.ui_for(window).palette.scope;
        let connection = scope != PaletteScope::Commands;
        let target = self.palette_connection(item);
        let saved_ssh = match (&item.action, target) {
            (Action::Connect { .. }, Some(Connection::Ssh(ssh))) => Some(ssh),
            _ => None,
        };
        let (protected, pending) = if let Action::Switch { pane, .. } = item.action
            && let Some(Pane::Terminal(view)) = self.panes.get(&pane)
        {
            let terminal = view.read(cx);
            (
                terminal.production_protected(),
                terminal.protection_pending(),
            )
        } else {
            (
                saved_ssh.is_some_and(|ssh| ssh.production_protection),
                false,
            )
        };
        let title = div()
            .flex()
            .items_center()
            .gap_2()
            .when_some(target.filter(|_| connection), |row, target| {
                row.child(
                    ui::icon(ui::Icon::for_connection(target))
                        .size(px(14.))
                        .flex_shrink_0(),
                )
            })
            .child(
                div()
                    .debug_selector(move || format!("palette-name-{index}"))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(item.label.clone()),
            )
            .when(protected, |row| {
                row.child(
                    ui::production_badge()
                        .debug_selector(move || format!("palette-production-{index}")),
                )
            })
            .when(pending, |row| {
                row.child(
                    ui::protection_pending_badge()
                        .debug_selector(move || format!("palette-reconnect-{index}")),
                )
            });
        let detail = div()
            .debug_selector(move || format!("palette-detail-{index}"))
            .min_w_0()
            .truncate()
            .text_size(px(11.))
            .text_color(rgb(ui::colors().muted))
            .child(item.detail.clone());
        if let Some(record) = item.history_record() {
            // Reserve the actions first. Only the remaining width is shared
            // between the command and its execution details.
            let details = detail.max_w(gpui::relative(0.4)).text_ellipsis_middle();
            let buttons = self
                .history_buttons(record, selected.then_some(&self.ui_for(window).palette), cx)
                .debug_selector(move || format!("palette-actions-{index}"))
                .when(!selected, |buttons| {
                    buttons
                        .opacity(0.)
                        .group_hover("palette-history-row", |style| style.opacity(1.))
                });
            return div()
                .flex()
                .items_center()
                .gap_2()
                .child(title.flex_1().min_w_0().child(details))
                .child(buttons);
        }
        let detail = if connection {
            detail.flex_1()
        } else {
            detail.max_w(gpui::relative(0.65))
        };
        let new_session = (scope == PaletteScope::Connections && saved_ssh.is_some()).then(|| {
            div()
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_size(px(11.))
                .text_color(rgb(ui::colors().accent))
                .child(tr(i18n_key::WORKSPACE_QUICK_OPEN_NEW_SSH))
        });
        if scope.stacked(window) {
            div().flex().flex_col().gap_1().child(title).child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .pl(px(22.))
                    .child(detail)
                    .children(new_session),
            )
        } else {
            title.child(detail).children(new_session)
        }
    }

    pub(super) fn render_palette(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !window.is_window_active() || self.host_state(window).prompts.is_busy() {
            self.ui_for_mut(window).palette.pressed = None;
        }
        let panel = &self.ui_for(window).palette;
        if !self.host_state(window).prompts.is_busy() && !panel.contains_focus(window, cx) {
            self.focus_palette(window, cx);
        }
        let mut card = div()
            .id("command-palette-card")
            .occlude()
            .map(ui::popup::cancel_on_interrupt(cx, |this, window| {
                this.ui_for_mut(window).palette.take_insert();
            }))
            .w(px(640.))
            .max_w_full()
            .max_h_full()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .bg(rgb(ui::colors().surface))
            .border_1()
            .border_color(rgb(ui::colors().border))
            .rounded_lg();
        if let Some(draft) = &panel.editing {
            // Leave room for the name, validation text and actions in short windows.
            let height = f32::from(window.viewport_size().height) / 3.;
            panel.command.update(cx, |input, cx| {
                input.set_multiline_height(height.min(150.), cx)
            });
            card = self.command_editor(card, panel, draft, window, cx);
        } else {
            let items = self.palette_items(window, cx);
            self.ui_for_mut(window).palette.display(&items, window, cx);
            let panel = &self.ui_for(window).palette;
            let selected_hint = panel
                .active_selection(cx)
                .and_then(|index| items.get(index))
                .map_or_else(
                    || Some(tr(i18n_key::WORKSPACE_PICK_AGAIN).to_owned()),
                    |item| {
                        if panel.query.read(cx).validation_message().is_some() {
                            return None;
                        }
                        if let (PaletteScope::Connections, Action::Connect { index, id }) =
                            (panel.scope, &item.action)
                        {
                            let profile = self
                                .config
                                .profiles
                                .get(*index)
                                .filter(|profile| profile.id == *id)?;
                            self.profile_open_action(profile, window, cx)
                                .hint(&profile.connection)
                        } else if matches!(item.action, Action::EditRoute { .. }) {
                            Some(tr(i18n_key::WORKSPACE_EDIT_TUNNEL_ROUTE).to_owned())
                        } else if matches!(item.action, Action::Switch { .. }) {
                            Some(tr(i18n_key::WORKSPACE_QUICK_OPEN_SWITCH_SESSION).to_owned())
                        } else {
                            item.history_record()
                                .map(|record| tr(record.hint()).to_owned())
                        }
                    },
                );
            let sessions_only = matches!(panel.scope, PaletteScope::Sessions(_));
            let query = div()
                .debug_selector(|| "palette-query".into())
                .flex()
                .items_center()
                .gap_2()
                .when(panel.scope == PaletteScope::Connections, |row| {
                    row.child(ui::icon(ui::Icon::Connections))
                        .child(tr(i18n_key::WORKSPACE_CONNECTIONS))
                })
                .when(sessions_only, |row| {
                    row.child(ui::icon(ui::Icon::Terminal))
                        .child(tr(i18n_key::WORKSPACE_OPEN_SESSIONS))
                })
                .when(matches!(panel.scope, PaletteScope::TunnelUsers(_)), |row| {
                    row.child(ui::icon(ui::Icon::Ssh))
                        .child(tr(i18n_key::WORKSPACE_TUNNEL_USERS))
                })
                .child(div().flex_1().min_w_0().child(panel.query.clone()));
            card = card.child(query);
            if items.is_empty() {
                card = card.child(
                    div()
                        .debug_selector(|| "palette-empty".into())
                        .p_3()
                        .text_color(rgb(ui::colors().muted))
                        .child(tr(panel.scope.empty_message(&self.config))),
                );
            } else {
                card = card
                    .child(self.palette_results(items, window, cx))
                    .when_some(selected_hint, |card, hint| {
                        card.child(
                            div()
                                .px_3()
                                .text_size(px(11.))
                                .text_color(rgb(ui::colors().muted))
                                .child(hint),
                        )
                    });
            }
        }
        div()
            .track_focus(&self.ui_for(window).palette.focus)
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .justify_center()
            .items_start()
            .p_6()
            .bg(rgba(0x101114bb))
            .map(|backdrop| WindowFrame::new(window).rounded(backdrop))
            .id(ui::press_scope("palette", window, cx))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let panel = &mut this.ui_for_mut(window).palette;
                if event.keystroke.key != "enter" || !event.is_held {
                    panel.pressed = None;
                } else if !panel.has_pending_input(cx) {
                    window.prevent_default();
                    cx.stop_propagation();
                }
                let Some(key) = ui::popup::command_key(event) else {
                    return;
                };
                if panel.editing.is_some() || panel.has_pending_input(cx) {
                    return;
                }
                // Home and End belong to the caret as soon as the query has text.
                if ui::speed_search::navigation_key(key)
                    || matches!(key, "home" | "end") && panel.query.read(cx).value().is_empty()
                {
                    if ui::can_move_selection(event, panel.active_selection(cx)) {
                        let items = this.palette_navigation_items(window, cx);
                        let panel = &mut this.ui_for_mut(window).palette;
                        panel.navigate(&items, key, window, cx);
                        panel
                            .query
                            .update(cx, |input, cx| input.clear_validation_error(cx));
                        panel.query.read(cx).focus_handle().focus(window, cx);
                        window.refresh();
                    }
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }))
            .on_key_up(cx.listener(Self::release_palette_insert))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.ui_for(window).palette.has_pending_input(cx) {
                    return;
                }
                let Some(key) = ui::popup::command_key(event) else {
                    return;
                };
                if key == "escape" {
                    this.request_palette_close(window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                    return;
                }
                if key == "tab" {
                    this.cycle_palette_focus(event.keystroke.modifiers.shift, window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .id("palette-backdrop")
                    .absolute()
                    .inset_0()
                    .map(ui::preserve_input_focus)
                    .on_any_mouse_down(cx.listener(|this, _, window, _| {
                        this.ui_for_mut(window).palette.take_insert();
                    }))
                    .on_click(cx.listener(|this, _, window, cx| {
                        if !this.host_state(window).prompts.is_busy() {
                            this.request_palette_close(window, cx);
                        }
                        cx.stop_propagation();
                    })),
            )
            .child(card)
            .into_any_element()
    }
}

#[cfg(test)]
mod shortcut_tests {
    use super::*;
    use gpui::{Keystroke, Modifiers};

    #[gpui::test]
    fn reconnect_respects_focus_in_the_connection_filter(app: &mut gpui::TestAppContext) {
        let mut config = AppConfig::default();
        config.settings.sidebar_visible = true;
        config.settings.auto_reconnect = false;
        let (_dir, owner, ref mut cx) = super::super::test_support::workspace(app, config);
        cx.simulate_resize(gpui::size(px(1320.), px(820.)));
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            let slot = ws.reserve_pane(None, None);
            ws.add_session(
                rustterm::config::Profile::ssh("Server", Default::default()),
                Err(anyhow::anyhow!("offline")),
                slot,
                window,
                cx,
            );
        });
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            ws.session_filter.read(cx).focus_handle().focus(window, cx);
        });
        cx.simulate_input("dev");
        cx.simulate_keystrokes("ctrl-shift-r");
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert!(ws.modal_in(window).is_none());
            let input = ws.session_filter.read(cx);
            assert!(input.focus_handle().is_focused(window));
            assert_eq!(input.value(), "dev");
            ws.panes[&ws.window_focus(window)]
                .focus_handle(cx)
                .clone()
                .focus(window, cx);
        });
        cx.simulate_keystrokes("ctrl-shift-r");
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, _| {
            assert!(matches!(
                ws.modal_in(window),
                Some(super::super::Modal::Auth { .. })
            ));
        });
    }

    fn observe_repeats(
        cx: &mut gpui::VisualTestContext,
        peer: std::net::TcpStream,
    ) -> impl FnMut(&mut gpui::VisualTestContext, &'static str) -> Vec<u8> + use<> {
        use std::io::{BufRead, BufReader};

        let mut reader = BufReader::new(peer);
        cx.run_until_parked();
        cx.simulate_input("draft!");
        let mut bytes = Vec::new();
        reader.read_until(b'!', &mut bytes).unwrap();
        assert!(bytes.ends_with(b"draft!"));
        move |cx, key| {
            let keystroke = Keystroke::parse(key).unwrap();
            cx.simulate_event(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: true,
                prefer_character_input: false,
            });
            cx.simulate_event(gpui::KeyUpEvent { keystroke });
            cx.simulate_input("x!");
            let mut bytes = Vec::new();
            reader.read_until(b'!', &mut bytes).unwrap();
            bytes
        }
    }

    #[gpui::test]
    fn held_navigation_keys_never_reach_the_terminal_draft(app: &mut gpui::TestAppContext) {
        let profile = rustterm::config::Profile::telnet(
            "Console",
            rustterm::config::TelnetConfig {
                host: "console.example".into(),
                ..Default::default()
            },
        );
        let command_id = Uuid::new_v4();
        let config = AppConfig {
            profiles: vec![profile.clone()],
            quick_commands: vec![QuickCommand {
                id: command_id,
                name: "List".into(),
                command: "ls".into(),
            }],
            ..Default::default()
        };
        let (_dir, owner, ref mut cx) = super::super::test_support::workspace(app, config);
        let (session, peer) = crate::app::terminal_view::ready_terminal_pair();
        let id = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            let slot = ws.reserve_pane(None, None);
            ws.add_session(profile, Ok(session), slot, window, cx);
            slot.id
        });
        let mut after_repeat = observe_repeats(cx, peer);
        for key in ["enter", "escape"] {
            cx.simulate_keystrokes("ctrl-shift-space");
            cx.simulate_input("Console");
            cx.run_until_parked();
            assert!(owner.read_with(cx, |ws, _| ws.primary.ui.palette.is_open()));
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
            owner.read_with(cx, |ws, _| {
                assert!(!ws.primary.ui.palette.is_open());
                assert_eq!(ws.primary.focused(), id);
            });
            assert_eq!(
                after_repeat(cx, key),
                b"x!",
                "held {key} escaped quick open"
            );
        }
        for (press, repeat) in [("escape", "escape"), ("tab ctrl-enter", "enter")] {
            owner.update_in(cx, |ws, window, cx| {
                ws.toggle_palette(PaletteScope::Commands, window, cx);
                ws.edit_quick_command(Some(command_id), String::new(), window, cx);
            });
            cx.run_until_parked();
            cx.simulate_keystrokes(press);
            cx.run_until_parked();
            assert!(
                !owner.read_with(cx, |ws, _| ws.primary.ui.palette.is_open()),
                "{press}"
            );
            assert_eq!(
                after_repeat(cx, repeat),
                b"x!",
                "held {press} escaped the command editor"
            );
        }
        for key in ["escape", "enter"] {
            owner.update_in(cx, |ws, window, cx| ws.edit_group(None, None, window, cx));
            cx.run_until_parked();
            if key == "enter" {
                cx.simulate_input("Build");
            }
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
            owner.read_with(cx, |ws, _| {
                assert!(ws.primary.ui.dialog.modal.is_none());
                assert_eq!(ws.config.groups.len(), usize::from(key == "enter"));
            });
            assert_eq!(
                after_repeat(cx, key),
                b"x!",
                "held {key} escaped the group editor"
            );
        }
        cx.simulate_modifiers_change(Modifiers::control());
        cx.simulate_keystrokes("ctrl-tab");
        assert!(owner.read_with(cx, |ws, _| ws.primary.history.preview().is_some()));
        cx.simulate_event(KeyDownEvent {
            keystroke: Keystroke::parse("ctrl-escape").unwrap(),
            is_held: false,
            prefer_character_input: false,
        });
        assert!(owner.read_with(cx, |ws, _| ws.primary.history.preview().is_none()));
        cx.simulate_modifiers_change(Default::default());
        assert_eq!(
            after_repeat(cx, "escape"),
            b"x!",
            "held Escape escaped tab preview"
        );

        cx.simulate_modifiers_change(Modifiers::control());
        cx.simulate_keystrokes("ctrl-tab ctrl-d escape");
        assert_eq!(
            after_repeat(cx, "ctrl-d"),
            b"x!",
            "a key blocked by the cancelled preview reached the original shell"
        );
        cx.simulate_modifiers_change(Default::default());

        cx.simulate_keystrokes("enter");
        assert_eq!(
            after_repeat(cx, "enter"),
            b"\r\n\r\nx!",
            "the terminal owns a new press and its repeats"
        );

        owner.update_in(cx, |ws, window, cx| {
            ws.move_dragged_tab(ws.primary.selected().unwrap().id, None, None, window, cx);
        });
        cx.run_until_parked();
        let handle = owner.read_with(cx, |ws, _| ws.pane_window(id).unwrap());
        let mut detached = gpui::VisualTestContext::from_window(handle, cx);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-shift-space");
        cx.simulate_input("Console");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(owner.read_with(cx, |_, cx| cx.active_window() == Some(handle)));
        assert_eq!(
            after_repeat(&mut detached, "enter"),
            b"x!",
            "held Enter followed the session across windows"
        );
    }

    #[gpui::test]
    fn holding_the_unlock_key_does_not_submit_the_terminal_draft(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        let (session, peer) = crate::app::terminal_view::ready_terminal_pair();
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.config.app_lock.password_hash =
                Some(rustterm::app_lock::create("test lock").unwrap());
            let slot = ws.reserve_pane(None, None);
            let profile = rustterm::config::Profile::telnet("Console", Default::default());
            ws.add_session(profile, Ok(session), slot, window, cx);
        });
        let mut repeat = observe_repeats(cx, peer);
        cx.simulate_keystrokes("ctrl-shift-l");
        cx.run_until_parked();
        assert!(owner.read_with(cx, |ws, _| ws.lock_screen.locked));
        cx.simulate_input("test lock");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(!owner.read_with(cx, |ws, _| ws.lock_screen.locked));
        assert_eq!(repeat(cx, "enter"), b"x!");
        cx.simulate_keystrokes("enter");
        assert_eq!(repeat(cx, "enter"), b"\r\n\r\nx!");
    }

    #[gpui::test]
    fn editing_and_navigation_repeats_stop_when_quick_open_returns_to_the_terminal(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        let (session, peer) = crate::app::terminal_view::ready_terminal_pair();
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            let slot = ws.reserve_pane(None, None);
            let profile = rustterm::config::Profile::telnet("Console", Default::default());
            ws.config.profiles.push(profile.clone());
            ws.add_session(profile, Ok(session), slot, window, cx);
        });
        let mut repeat = observe_repeats(cx, peer);
        cx.simulate_keystrokes("ctrl-shift-space");
        cx.simulate_input("ConsoleXX");
        cx.simulate_keystrokes("backspace");
        cx.simulate_event(KeyDownEvent {
            keystroke: Keystroke::parse("backspace").unwrap(),
            is_held: true,
            prefer_character_input: false,
        });
        owner.read_with(cx, |ws, cx| {
            assert_eq!(ws.primary.ui.palette.query.read(cx).value(), "Console");
        });
        cx.simulate_keystrokes("ctrl-a ctrl-c");
        let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.as_deref(), Some("Console"));
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert!(!owner.read_with(cx, |ws, _| ws.primary.ui.palette.is_open()));
        let mut sent = repeat(cx, "down");
        sent.extend(repeat(cx, "backspace"));
        sent.extend(repeat(cx, "ctrl-c"));
        assert_eq!(sent, b"x!x!x!");
        cx.simulate_keystrokes("down");
        assert_eq!(repeat(cx, "down"), b"\x1b[B\x1b[Bx!");
    }

    #[gpui::test]
    fn releasing_shift_after_local_actions_cannot_interrupt_or_exit_the_shell(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        cx.simulate_resize(gpui::size(px(430.), px(600.)));
        let (session, peer) = crate::app::terminal_view::ready_terminal_pair();
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            let slot = ws.reserve_pane(None, None);
            let profile = rustterm::config::Profile::telnet("Console", Default::default());
            ws.add_session(profile, Ok(session), slot, window, cx);
            assert!(!ws.layout_actions(window, slot.id, cx).right);
        });
        let mut repeat = observe_repeats(cx, peer);
        let mut sent = Vec::new();
        for (action, key) in [
            ("ctrl-shift-c", "ctrl-c"),
            ("ctrl-shift-r", "ctrl-r"),
            ("ctrl-shift-d", "ctrl-d"),
        ] {
            cx.simulate_keystrokes(action);
            sent.extend(repeat(cx, key));
        }
        assert_eq!(sent, b"x!x!x!");
        cx.simulate_keystrokes("ctrl-c ctrl-d");
        assert_eq!(repeat(cx, "ctrl-d"), b"\x03\x04\x04x!");
    }

    #[gpui::test]
    fn releasing_modifiers_first_keeps_session_navigation_out_of_the_shell(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::layout::Axis;

        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        cx.simulate_resize(gpui::size(px(1580.), px(800.)));
        let (session, peer) = crate::app::terminal_view::ready_terminal_pair();
        let target = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            let slot = ws.reserve_pane(None, Some((ws.primary.focused(), Axis::Horizontal)));
            let profile = rustterm::config::Profile::telnet("Console", Default::default());
            ws.add_session(profile, Ok(session), slot, window, cx);
            slot.id
        });
        let mut repeat = observe_repeats(cx, peer);
        cx.simulate_keystrokes("ctrl-shift-t");
        assert_ne!(owner.read_with(cx, |ws, _| ws.primary.focused()), target);
        cx.simulate_modifiers_change(Modifiers::control());
        cx.simulate_keystrokes("ctrl-tab ctrl-backspace");
        cx.simulate_modifiers_change(Default::default());
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), target);
        assert_eq!(
            repeat(cx, "backspace"),
            b"x!",
            "deleted text in the destination"
        );
        cx.simulate_keystrokes("backspace");
        assert_eq!(repeat(cx, "backspace"), b"\x7f\x7fx!");
        assert_eq!(repeat(cx, "tab"), b"x!", "completion in the destination");
        cx.simulate_keystrokes("tab");
        assert_eq!(repeat(cx, "tab"), b"\t\tx!");

        cx.simulate_keystrokes("ctrl-shift-enter");
        assert_eq!(
            owner.read_with(cx, |ws, _| ws.primary.visible_ids().count()),
            1
        );
        assert_eq!(repeat(cx, "enter"), b"x!", "zoom submitted the draft");

        cx.simulate_keystrokes("ctrl-shift-j");
        assert_ne!(owner.read_with(cx, |ws, _| ws.primary.focused()), target);
        cx.simulate_event(KeyDownEvent {
            keystroke: Keystroke::parse("ctrl-shift-j").unwrap(),
            is_held: true,
            prefer_character_input: false,
        });
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), target);
        assert_eq!(repeat(cx, "ctrl-j"), b"x!", "switching panes sent LF");
    }

    #[gpui::test]
    fn quick_open_uncovers_the_target_session_in_a_narrow_detached_window(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::pane::SessionTool;
        let (_dir, owner, ref mut main) =
            super::super::test_support::workspace(app, Default::default());
        let pane = owner.update_in(main, |ws, window, cx| {
            window.activate_window();
            let profile = rustterm::config::Profile::ssh("Build host", Default::default());
            let slot = ws.reserve_pane(None, None);
            ws.add_session(profile, Err(anyhow::anyhow!("offline")), slot, window, cx);
            let tab = ws.primary.selected().unwrap().id;
            ws.move_dragged_tab(tab, None, None, window, cx);
            slot.id
        });
        main.run_until_parked();
        let handle = owner.read_with(main, |ws, _| ws.pane_window(pane).unwrap());
        let mut other = gpui::VisualTestContext::from_window(handle, main);
        other.simulate_resize(gpui::size(gpui::px(450.), gpui::px(600.)));
        Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
            window.activate_window();
            ws.open_session_tool(SessionTool::Commands, window, cx);
        });
        other.run_until_parked();
        assert!(other.debug_bounds("session-utility").is_some());
        Workspace::in_test_window(&owner, main, |ws, window, cx| {
            window.activate_window();
            ws.toggle_palette(PaletteScope::Connections, window, cx);
        });
        main.run_until_parked();
        main.simulate_input("Build host");
        main.run_until_parked();
        main.simulate_keystrokes("enter");
        main.run_until_parked();
        other.run_until_parked();
        owner.read_with(main, |ws, cx| {
            assert!(!ws.primary.ui.palette.is_open());
            assert!(cx.active_window() == Some(handle));
        });
        other.update(|window, cx| {
            let ws = owner.read(cx);
            assert_eq!(ws.window_focus(window), pane);
            assert!(!ws.window_dock(window).overlay);
            assert!(ws.session_focus(window, cx).contains_focused(window, cx));
        });
    }

    #[gpui::test]
    fn quick_open_backdrop_restores_focus_and_clicking_the_card_keeps_it_open(
        app: &mut gpui::TestAppContext,
    ) {
        let mut config = AppConfig::default();
        config.settings.sidebar_visible = true;
        let (_dir, owner, ref mut cx) = super::super::test_support::workspace(app, config);
        cx.simulate_resize(gpui::size(px(1320.), px(820.)));
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.session_filter.read(cx).focus_handle().focus(window, cx);
            ws.toggle_palette(PaletteScope::Connections, window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("no-such-host");
        cx.run_until_parked();
        let empty = cx.debug_bounds("palette-empty").unwrap();
        cx.simulate_click(empty.center(), Default::default());
        cx.run_until_parked();
        assert!(owner.read_with(cx, |ws, _| ws.primary.ui.palette.is_open()));
        let backdrop = gpui::point(px(30.), px(600.));
        cx.simulate_mouse_down(backdrop, MouseButton::Left, Default::default());
        crate::app::switch_windows(cx);
        cx.simulate_mouse_up(backdrop, MouseButton::Left, Default::default());
        cx.run_until_parked();
        cx.update(|window, cx| {
            let panel = &owner.read(cx).ui_for(window).palette;
            assert!(panel.is_open());
            assert!(panel.query.read(cx).focus_handle().is_focused(window));
            assert_eq!(panel.query.read(cx).value(), "no-such-host");
        });
        cx.simulate_click(backdrop, Default::default());
        cx.run_until_parked();
        cx.update(|window, cx| {
            let ws = owner.read(cx);
            assert!(!ws.ui_for(window).palette.is_open());
            assert!(ws.session_filter.read(cx).focus_handle().is_focused(window));
        });
    }

    #[test]
    fn quick_open_matches_the_login_and_authority_of_url_connections() {
        use rustterm::config::{
            ElasticsearchAuth, ElasticsearchConfig, Profile, PveAuth, PveConfig,
        };
        let mut config = AppConfig {
            profiles: vec![],
            ..Default::default()
        };
        for user in ["admin", "reader"] {
            config.profiles.push(Profile::elasticsearch(
                "Logs",
                ElasticsearchConfig {
                    endpoint: "https://search.example:9200/".into(),
                    auth: ElasticsearchAuth::Basic,
                    username: user.into(),
                    ..Default::default()
                },
            ));
            config.profiles.push(Profile::pve(
                "Lab",
                PveConfig {
                    endpoint: "https://node.example:8006".into(),
                    auth: PveAuth::Password(format!("{user}@pam")),
                    ..Default::default()
                },
            ));
        }
        for (query, expected) in [
            ("Logs reader@search.example:9200", 2),
            ("reader@pam@node.example:8006", 3),
            ("PVE reader", 3),
            ("reader ES", 2),
        ] {
            let found = connection_items(&config, &[], query, PaletteScope::Connections);
            assert_eq!(found.len(), 1, "{query}");
            assert!(
                matches!(&found[0].action, Action::Connect { id, .. } if *id == config.profiles[expected].id)
            );
        }
    }

    #[test]
    fn quick_open_identifies_same_named_database_accounts() {
        use rustterm::config::{Profile, RedisConfig, SqlConfig};
        let mut config = AppConfig::default();
        for username in ["reader", "admin"] {
            config.profiles.push(Profile::mysql(
                "Orders",
                SqlConfig {
                    host: "sql.test".into(),
                    username: username.into(),
                    database: "orders".into(),
                    ..SqlConfig::mysql()
                },
            ));
            config.profiles.push(Profile::redis(
                "Cache",
                RedisConfig {
                    host: "cache.test".into(),
                    username: Some(username.into()),
                    ..Default::default()
                },
            ));
        }
        let found = connection_items(&config, &[], "reader", PaletteScope::Connections);
        assert_eq!(found.len(), 2);
        assert!(
            found
                .iter()
                .any(|item| item.detail.contains("reader@sql.test:3306 / orders"))
        );
        assert!(
            found
                .iter()
                .any(|item| item.detail.contains("reader@cache.test:6379"))
        );
    }

    #[gpui::test]
    fn quick_open_requires_a_new_choice_when_the_saved_destination_changes(
        app: &mut gpui::TestAppContext,
    ) {
        use rustterm::config::{Profile, SshConfig};
        let profile = Profile::ssh(
            "Reports",
            SshConfig {
                host: "before.test".into(),
                ..Default::default()
            },
        );
        let config = AppConfig {
            profiles: vec![profile],
            ..Default::default()
        };
        let (_dir, owner, ref mut cx) = super::super::test_support::workspace(app, config);
        cx.update(|window, _| window.activate_window());
        cx.simulate_keystrokes("ctrl-shift-space");
        cx.run_until_parked();
        cx.simulate_input("Reports");
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert!(matches!(
                ws.palette_selection(window, cx),
                Some(Action::Connect { .. })
            ));
            let mut config = ws.config.clone();
            let Connection::Ssh(ssh) = &mut config.profiles[0].connection else {
                panic!("expected SSH");
            };
            ssh.host = "after.test".into();
            ws.adopt_committed_config(config, true, cx);
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_input(" ");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(owner.read_with(cx, |ws, _| ws.primary.ui.palette.is_open()));
        crate::app::repeat_key(cx, "down");
        owner.update_in(cx, |ws, window, cx| {
            assert!(ws.palette_selection(window, cx).is_none());
        });
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert!(matches!(
                ws.palette_selection(window, cx),
                Some(Action::Connect { .. })
            ));
        });
    }

    #[gpui::test]
    fn a_held_workspace_shortcut_cannot_reopen_or_dismiss_a_panel(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        cx.update(|window, _| window.activate_window());
        for chord in ["ctrl-shift-space", "ctrl-shift-p", "ctrl-,"] {
            let keystroke = Keystroke::parse(chord).unwrap();
            let press = |cx: &mut gpui::VisualTestContext, is_held| {
                cx.simulate_event(KeyDownEvent {
                    keystroke: keystroke.clone(),
                    is_held,
                    prefer_character_input: false,
                });
                cx.run_until_parked();
            };
            let open = |cx: &mut gpui::VisualTestContext| {
                owner.read_with(cx, |ws, _| {
                    ws.primary.ui.palette.is_open() || ws.primary.ui.dialog.modal.is_some()
                })
            };
            press(cx, false);
            assert!(open(cx), "{chord}");
            press(cx, true);
            assert!(open(cx), "{chord}");
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            assert!(!open(cx), "{chord}");
            press(cx, true);
            assert!(!open(cx), "{chord} repeated after dismiss");
            cx.simulate_event(gpui::KeyUpEvent { keystroke });
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn terminal_tool_commands_do_not_follow_focus_to_another_session(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        owner.update_in(cx, |ws, window, cx| {
            ws.toggle_palette(PaletteScope::Commands, window, cx);
            let history = ws
                .palette_items(window, cx)
                .iter()
                .find(|item| item.label == tr(i18n_key::WORKSPACE_COMMAND_HISTORY))
                .expect("history of the original terminal")
                .action
                .clone();
            ws.close_palette(window, cx);
            ws.open_profile(
                rustterm::config::Profile::local("other", Default::default()),
                None,
                window,
                cx,
            );
            ws.toggle_palette(PaletteScope::Commands, window, cx);
            ws.run_palette_action(history, window, cx);
            assert!(ws.ui_for(window).palette.is_open());
            assert!(ws.window_dock(window).tool().is_none());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn shared_actions_in_commands_use_the_invoking_windows_menu_rules(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        cx.simulate_resize(gpui::size(px(1500.), px(760.)));
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            ws.toggle_palette(PaletteScope::Commands, window, cx);
            let items = ws.palette_items(window, cx);
            let has = |key| items.iter().any(|item| item.label == tr(key));
            assert!(has(i18n_key::CONNECTIONS_MANAGE_PORT_FORWARDS));
            assert!(!has(i18n_key::SFTP_FILE_MANAGER_DIALOG));
            assert!(!has(i18n_key::WORKSPACE_ZOOM_CURRENT_PANE));
            let split = items
                .iter()
                .find(|item| {
                    item.label == tr(i18n_key::WORKSPACE_DUPLICATE_CONNECTION_TO_THE_RIGHT)
                })
                .unwrap();
            assert_eq!(split.detail.as_ref(), "Ctrl+Shift+D");
            ws.run_palette_action(split.action.clone(), window, cx);
            assert!(ws.primary.selected().unwrap().layout.is_split());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn cancelling_quick_open_keeps_typing_in_the_connection_filter(app: &mut gpui::TestAppContext) {
        let mut config = AppConfig::default();
        config.settings.sidebar_visible = true;
        let (_dir, owner, ref mut cx) = super::super::test_support::workspace(app, config);
        cx.simulate_resize(gpui::size(px(1320.), px(820.)));
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert!(ws.sidebar_visible);
            ws.session_filter.read(cx).focus_handle().focus(window, cx);
        });
        cx.simulate_keystrokes("ctrl-shift-space");
        cx.run_until_parked();
        cx.update(|_, cx| assert!(owner.read(cx).primary.ui.palette.is_open()));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| {
            let ws = owner.read(cx);
            assert!(!ws.ui_for(window).palette.is_open());
            assert!(gpui::Focusable::focus_handle(&ws.session_filter, cx).is_focused(window));
        });
    }

    #[gpui::test]
    fn cancelling_the_session_picker_keeps_the_narrow_connection_filter(
        app: &mut gpui::TestAppContext,
    ) {
        let profile = rustterm::config::Profile::ssh("Build", Default::default());
        let config = AppConfig {
            profiles: vec![profile.clone()],
            ..Default::default()
        };
        let (_dir, owner, ref mut cx) = super::super::test_support::workspace(app, config);
        cx.simulate_resize(gpui::size(px(480.), px(520.)));
        let [first, second] = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            [0, 1].map(|_| {
                let slot = ws.reserve_pane(None, None);
                ws.add_session(
                    profile.clone(),
                    Err(anyhow::anyhow!("offline")),
                    slot,
                    window,
                    cx,
                );
                slot.id
            })
        });
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            ws.menu_action(MenuAction::Filter, window, cx)
        });
        cx.simulate_input("Bui");
        cx.run_until_parked();
        let open = |cx: &mut gpui::VisualTestContext| {
            let badge = cx.debug_bounds("open-sessions-0").unwrap();
            cx.simulate_click(badge.center(), Default::default());
            cx.run_until_parked();
            assert!(cx.debug_bounds("palette-name-1").is_some());
        };
        open(cx);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("open-sessions-0").is_some());
        cx.simulate_input("ld");
        owner.read_with(cx, |ws, cx| {
            assert_eq!(ws.primary.focused(), second);
            assert_eq!(ws.session_filter.read(cx).value(), "Build");
        });
        open(cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("open-sessions-0").is_none());
        cx.update(|window, cx| {
            let ws = owner.read(cx);
            assert_eq!(ws.primary.focused(), first);
            assert!(ws.panes[&first].focus_handle(cx).is_focused(window));
        });
    }

    #[gpui::test]
    fn a_busy_sign_in_window_keeps_quick_open_until_the_login_can_be_revealed(
        app: &mut gpui::TestAppContext,
    ) {
        let profile = rustterm::config::Profile::rdp(
            "Desktop",
            rustterm::config::RdpConfig {
                host: "example.invalid".into(),
                username: "user".into(),
                ..Default::default()
            },
        );
        let config = AppConfig {
            profiles: vec![profile.clone()],
            ..Default::default()
        };
        let (_dir, owner, ref mut cx) = super::super::test_support::workspace(app, config);
        let tab = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            let tab = ws.primary.selected().unwrap().id;
            ws.move_dragged_tab(tab, None, None, window, cx);
            tab
        });
        cx.run_until_parked();
        let handle = owner.read_with(cx, |ws, _| ws.host_of_tab(tab).unwrap());
        let mut other = gpui::VisualTestContext::from_window(handle, cx);
        let gate = Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
            ws.open_or_focus_profile(profile.clone(), window, cx);
            assert!(matches!(
                ws.modal_in(window),
                Some(super::super::Modal::Auth { .. })
            ));
            ws.host_state(window).prompts.clone()
        });
        let permit = gate.acquire().unwrap();
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            window.activate_window();
            ws.toggle_palette(PaletteScope::Connections, window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("desk");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        owner.read_with(cx, |ws, cx| {
            let panel = &ws.primary.ui.palette;
            assert!(panel.is_open());
            assert_eq!(panel.query.read(cx).value(), "desk");
            assert!(panel.query.read(cx).validation_message().is_some());
            assert!(cx.active_window() == Some(handle));
        });
        drop(permit);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(!owner.read_with(cx, |ws, _| ws.primary.ui.palette.is_open()));
        assert!(other.debug_bounds("connection-auth-dialog").is_some());
        assert!(cx.debug_bounds("connection-auth-dialog").is_none());
    }

    #[gpui::test]
    fn quick_open_keeps_the_connection_query_when_reconnect_would_displace_a_dialog(
        app: &mut gpui::TestAppContext,
    ) {
        use rustterm::config::Profile;
        let profile = Profile::local("Reports", Default::default());
        let config = AppConfig {
            profiles: vec![profile.clone()],
            ..Default::default()
        };
        let (_dir, owner, ref mut cx) = super::super::test_support::workspace(app, config);
        let pane = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            let slot = ws.reserve_pane(None, None);
            let pane = slot.id;
            ws.add_session(
                profile.clone(),
                Err(anyhow::anyhow!("offline")),
                slot,
                window,
                cx,
            );
            ws.move_dragged_tab(ws.primary.selected().unwrap().id, None, None, window, cx);
            pane
        });
        cx.run_until_parked();
        let target = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            assert_eq!(
                ws.profile_open_action(&profile, window, cx),
                super::super::panes::ProfileOpen::Reconnect(pane)
            );
            ws.pane_window(pane).unwrap()
        });
        let mut other = gpui::VisualTestContext::from_window(target, cx);
        Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
            ws.toggle_palette(PaletteScope::Commands, window, cx);
        });
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            window.activate_window();
            ws.toggle_palette(PaletteScope::Connections, window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("reports");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        owner.read_with(cx, |ws, cx| {
            assert_eq!(ws.panes.len(), 2);
            let panel = &ws.primary.ui.palette;
            assert!(panel.is_open());
            assert_eq!(panel.query.read(cx).value(), "reports");
            assert!(panel.query.read(cx).validation_message().is_some());
            assert!(ws.detached[&target.window_id()].ui.palette.is_open());
        });
        cx.update(|window, _| window.activate_window());
        cx.simulate_keystrokes("ctrl-shift-p");
        cx.run_until_parked();
        owner.read_with(cx, |ws, cx| {
            let panel = &ws.primary.ui.palette;
            assert!(panel.is_open() && panel.scope == PaletteScope::Commands);
            let query = panel.query.read(cx);
            assert_eq!(query.value(), "reports");
            assert!(
                query.validation_message().is_none(),
                "the blocked connection's warning followed the query into Commands"
            );
        });
    }

    #[gpui::test]
    fn blocked_window_is_raised_and_keeps_quick_open_query_and_selection_until_retry(
        app: &mut gpui::TestAppContext,
    ) {
        use rustterm::config::{Profile, SshConfig};
        let profile = Profile::ssh(
            "Build",
            SshConfig {
                host: "build.example.org".into(),
                ..Default::default()
            },
        );
        let config = AppConfig {
            profiles: vec![profile.clone()],
            ..Default::default()
        };
        let (_dir, owner, ref mut cx) = super::super::test_support::workspace(app, config);
        let pane = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            let slot = ws.reserve_pane(None, None);
            let pane = slot.id;
            ws.add_session(
                profile.clone(),
                Err(anyhow::anyhow!("offline")),
                slot,
                window,
                cx,
            );
            ws.move_dragged_tab(ws.primary.selected().unwrap().id, None, None, window, cx);
            pane
        });
        cx.run_until_parked();
        let (target, pane) = owner.read_with(cx, |ws, _| (ws.pane_window(pane).unwrap(), pane));
        let mut other = gpui::VisualTestContext::from_window(target, cx);
        Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
            ws.toggle_palette(PaletteScope::Commands, window, cx);
        });
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            window.activate_window();
            ws.toggle_palette(PaletteScope::Connections, window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("build");
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        let check = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                assert!(
                    cx.active_window() == Some(target),
                    "reveal the blocking dialog"
                );
                let ws = owner.read(cx);
                let panel = &ws.ui_for(window).palette;
                assert!(
                    panel.is_open(),
                    "blocked navigation must not dismiss the picker"
                );
                assert_eq!(panel.query.read(cx).value(), "build");
                assert_eq!(panel.selected, Some(1));
                assert_eq!(
                    panel.query.read(cx).validation_message().unwrap().render(),
                    tr(i18n_key::WORKSPACE_FINISH_WINDOW_DIALOG)
                );
                assert!(panel.query.read(cx).focus_handle().is_focused(window));
                assert_eq!(ws.panes.len(), 2);
                assert!(ws.pane_window(pane) == Some(target));
            });
        };
        check(cx);
        let permit = Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
            assert!(ws.ui_for(window).palette.is_open());
            assert!(
                ws.ui_for(window)
                    .palette
                    .query
                    .read(cx)
                    .focus_handle()
                    .is_focused(window)
            );
            ws.close_palette(window, cx);
            ws.host_state(window).prompts.acquire().unwrap()
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        check(cx);
        drop(permit);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(!owner.read_with(cx, |ws, _| ws.primary.ui.palette.is_open()));
        other.update(|window, cx| {
            assert!(
                owner.read(cx).panes[&pane]
                    .focus_handle(cx)
                    .is_focused(window)
            );
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn quick_open_queries_and_dismissal_are_local_to_each_window(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, AppConfig::default());
        let first = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            let first = ws.primary.focused();
            ws.open_profile(
                rustterm::config::Profile::local("second", Default::default()),
                None,
                window,
                cx,
            );
            ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
            first
        });
        cx.run_until_parked();
        let handle = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            ws.toggle_palette(PaletteScope::Connections, window, cx);
            ws.ui_for(window)
                .palette
                .query
                .update(cx, |input, cx| input.set_value("reports", cx));
            ws.pane_window(first).unwrap()
        });
        let mut other = gpui::VisualTestContext::from_window(handle, cx);
        other.update(|window, _| window.activate_window());
        other.simulate_keystrokes("ctrl-shift-space");
        other.run_until_parked();
        other.update(|window, cx| {
            let ws = owner.read(cx);
            assert!(ws.ui_for(window).palette.is_open());
            assert!(ws.ui_for(window).palette.query.read(cx).value().is_empty());
        });
        other.simulate_keystrokes("escape");
        other.run_until_parked();
        cx.update(|window, cx| {
            let ws = owner.read(cx);
            assert!(ws.ui_for(window).palette.is_open());
            assert_eq!(ws.ui_for(window).palette.query.read(cx).value(), "reports");
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn edited_target_keeps_old_sessions_searchable_but_out_of_the_saved_connection(
        app: &mut gpui::TestAppContext,
    ) {
        use rustterm::config::{Connection, LocalConfig, Profile, SshConfig};
        let mut profile = Profile::ssh(
            "node",
            SshConfig {
                host: "192.0.2.8".into(),
                ..Default::default()
            },
        );
        let config = AppConfig {
            profiles: vec![profile.clone()],
            ..Default::default()
        };
        let (_dir, owner, ref mut cx) = super::super::test_support::workspace(app, config);
        let old = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            let old = ws.primary.focused();
            ws.pane_profiles
                .bind(old, profile.clone(), &ws.config.profiles);
            let Connection::Ssh(ssh) = &mut profile.connection else {
                panic!("expected SSH")
            };
            ssh.host = "192.0.2.80".into();
            let mut config = ws.config.clone();
            config.profiles[0] = profile.clone();
            ws.adopt_committed_config(config, true, cx);
            ws.open_profile(
                Profile::local("current", LocalConfig::default()),
                None,
                window,
                cx,
            );
            let current = ws.primary.focused();
            ws.pane_profiles
                .bind(current, profile.clone(), &ws.config.profiles);
            ws.focus_pane(old, window, cx);
            assert_eq!(
                super::super::tab_groups::group_tabs(&ws.primary.tabs, &ws.pane_profiles).len(),
                2,
                "different destinations must not fold into one group"
            );
            let all = ws
                .session_items(None, &ConnectionQuery::new("192.0.2.8"), window, cx)
                .items;
            assert_eq!(all.len(), 2);
            assert!(matches!(all[0].action, Action::Switch { pane, .. } if pane == old));
            let by_name = ws
                .session_items(None, &ConnectionQuery::new("node"), window, cx)
                .items;
            assert!(matches!(by_name[0].action, Action::Switch { pane, .. } if pane == current));
            let saved = ws
                .session_items(Some(profile.id), &ConnectionQuery::new(""), window, cx)
                .items;
            assert_eq!(saved.len(), 1);
            assert!(matches!(saved[0].action, Action::Switch { pane, .. } if pane == current));
            ws.choose_open_session(profile.id, window, cx);
            assert_eq!(ws.primary.focused(), current);
            assert!(!ws.ui_for(window).palette.is_open());
            ws.toggle_palette(PaletteScope::Connections, window, cx);
            old
        });
        cx.run_until_parked();
        cx.simulate_input("192.0.2.8");
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert_eq!(ws.ui_for(window).palette.query.read(cx).value(), "192.0.2.8");
            assert!(matches!(ws.palette_selection(window, cx), Some(Action::Switch { pane, .. }) if pane == old));
        });
        cx.simulate_keystrokes("enter");
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.focused(), old);
            assert!(ws.primary.ui.dialog.modal.is_none());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn session_pickers_prefer_a_complete_ssh_directory_including_its_case(
        app: &mut gpui::TestAppContext,
    ) {
        let (dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        let (_server, ssh, sessions) = crate::app::test_ssh::with_session_outputs(
            dir.path(),
            [
                ("/srv/build-old", "Ready"),
                ("/srv/build/logs", "Ready"),
                ("/srv/Build", "Ready"),
                ("/srv/build", "Ready"),
            ],
            |_| {},
        );
        cx.simulate_resize(gpui::size(gpui::px(420.), gpui::px(440.)));
        let [older, _nested, upper, target] = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.config.profiles.push(rustterm::config::Profile::local(
                "/srv/build/docs",
                Default::default(),
            ));
            let profile = rustterm::config::Profile::ssh("Dev", ssh);
            ws.config.profiles.push(profile.clone());
            sessions.map(|session| {
                let slot = ws.reserve_pane(None, None);
                ws.add_session(profile.clone(), Ok(session), slot, window, cx);
                slot.id
            })
        });
        for (query, expected) in [
            ("dev /srv/build", target),
            ("/srv/build", target),
            ("/srv/build/", target),
            ("dev /srv/build/", target),
            ("/srv/build/ dev", target),
            ("/srv/Build", upper),
        ] {
            for quick_open in [false, true] {
                owner.update_in(cx, |ws, window, cx| ws.focus_pane(older, window, cx));
                cx.run_until_parked();
                if quick_open {
                    cx.simulate_keystrokes("ctrl-shift-space");
                } else {
                    let trigger = cx.debug_bounds("all-workspace-tabs").unwrap();
                    cx.simulate_click(trigger.center(), Default::default());
                }
                // Replacing just the case must also refresh the suggested session.
                cx.simulate_input(if expected == target {
                    "/srv/Build"
                } else {
                    "/srv/build"
                });
                cx.run_until_parked();
                cx.update(|_, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(query.into()))
                });
                cx.simulate_keystrokes("ctrl-a ctrl-v");
                cx.run_until_parked();
                assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), older);
                cx.simulate_keystrokes("enter");
                cx.run_until_parked();
                assert_eq!(
                    owner.read_with(cx, |ws, _| ws.primary.focused()),
                    expected,
                    "{query}, quick_open={quick_open}"
                );
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn quick_open_finds_a_live_ssh_session_by_reported_directory(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, owner, ref mut cx) = test_support::workspace(app, AppConfig::default());
        let (_server, config, [first, _other]) = crate::app::test_ssh::sessions(dir.path());
        owner.update_in(cx, |ws, window, cx| {
            let slot = ws.reserve_pane(None, None);
            ws.add_session(
                rustterm::config::Profile::ssh("Test", config),
                Ok(first),
                slot,
                window,
                cx,
            );
            ws.session_names.set_alias(slot.id, "编译");
            let tooltip = ws
                .tab_tooltip(ws.primary.tabs[ws.primary.active].id, cx)
                .unwrap();
            for term in ["编译", "Test", "/srv/build"] {
                assert!(tooltip.contains(term));
            }
            let items = ws
                .session_items(
                    None,
                    &ConnectionQuery::new("test 编译 /srv/build"),
                    window,
                    cx,
                )
                .items;
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].label.as_ref(), "编译");
            assert!(items[0].detail.contains("/srv/build"));
            assert!(matches!(items[0].action,Action::Switch{pane,..} if pane==slot.id));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn quick_open_does_not_turn_a_vanished_session_into_a_new_login(
        app: &mut gpui::TestAppContext,
    ) {
        let (dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        let (_server, ssh, [session]) = crate::app::test_ssh::with_output(dir.path(), "Ready");
        let profile = rustterm::config::Profile::ssh("build", ssh);
        let id = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.config.profiles = vec![profile.clone()];
            let slot = ws.reserve_pane(None, None);
            ws.add_session(profile, Ok(session), slot, window, cx);
            ws.toggle_palette(PaletteScope::Connections, window, cx);
            slot.id
        });
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert!(matches!(
                ws.palette_navigation_items(window, cx)[0].action,
                Action::Switch { .. }
            ));
            ws.remove_hosted_panes(&[id], window, cx);
        });
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert!(ws.primary.ui.palette.is_open());
            ws.run_palette_selection(window, cx);
            assert!(ws.primary.ui.palette.is_open());
            assert!(ws.modal_in(window).is_none());
            assert_eq!(ws.panes.len(), 1);
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn quick_open_returns_to_the_previous_ssh_instance_when_no_query_is_given(
        app: &mut gpui::TestAppContext,
    ) {
        let (dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        let (_server, ssh, sessions) = crate::app::test_ssh::with_output::<3>(dir.path(), "Ready");
        let profile = rustterm::config::Profile::ssh("build", ssh);
        let [first, second, third] = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.config.profiles = vec![profile.clone()];
            sessions.map(|session| {
                let slot = ws.reserve_pane(None, None);
                ws.add_session(profile.clone(), Ok(session), slot, window, cx);
                slot.id
            })
        });
        cx.run_until_parked();
        for id in [second, third, first] {
            owner.update_in(cx, |ws, window, cx| ws.focus_pane(id, window, cx));
            cx.run_until_parked();
        }
        cx.simulate_keystrokes("ctrl-shift-space");
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            let items = ws.palette_items(window, cx);
            let names = items
                .iter()
                .map(|item| item.label.as_ref())
                .collect::<Vec<_>>();
            assert_eq!(names, ["build:3", "build:2", "build", "build"]);
            assert!(matches!(items[3].action, Action::Connect { id, .. } if id == profile.id));
            ws.config.settings.quick_open_order = QuickOpenOrder::ConnectionList;
            let list = ws
                .session_items(None, &ConnectionQuery::new(""), window, cx)
                .items;
            assert_eq!(
                list.iter()
                    .map(|item| item.label.as_ref())
                    .collect::<Vec<_>>(),
                ["build:2", "build:3", "build"]
            );
            ws.config.settings.quick_open_order = QuickOpenOrder::RecentlyUsed;
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.focused(), third);
            assert_eq!(ws.panes.len(), 4);
        });
        cx.simulate_keystrokes("ctrl-shift-space");
        cx.simulate_input("build:3");
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            let items = ws.palette_items(window, cx);
            assert!(matches!(items[0].action, Action::Switch { pane, .. } if pane == third));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn quick_open_distinguishes_active_ssh_protection_from_saved_changes(
        app: &mut gpui::TestAppContext,
    ) {
        let (dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        let (_server, ssh, [session]) = crate::app::test_ssh::with_output(dir.path(), "Ready");
        let profile = rustterm::config::Profile::ssh("build", ssh);
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.config.profiles = vec![profile.clone()];
            let slot = ws.reserve_pane(None, None);
            ws.add_session(profile, Ok(session), slot, window, cx);
            let mut config = ws.config.clone();
            let Connection::Ssh(ssh) = &mut config.profiles[0].connection else {
                panic!("expected SSH")
            };
            ssh.production_protection = true;
            ws.adopt_committed_config(config, true, cx);
            ws.toggle_palette(PaletteScope::Connections, window, cx);
            let items = ws.palette_items(window, cx);
            assert!(matches!(items[0].action, Action::Switch { .. }));
            assert!(matches!(items[1].action, Action::Connect { .. }));
        });
        cx.simulate_resize(gpui::size(px(440.), px(590.)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("palette-production-0").is_none());
        assert!(cx.debug_bounds("palette-reconnect-0").is_some());
        assert!(cx.debug_bounds("palette-production-1").is_some());
        assert!(cx.debug_bounds("palette-reconnect-1").is_none());
        for (name, detail) in [
            ("palette-name-0", "palette-detail-0"),
            ("palette-name-1", "palette-detail-1"),
        ] {
            let name = cx.debug_bounds(name).unwrap();
            let detail = cx.debug_bounds(detail).unwrap();
            assert!(name.size.width >= px(64.), "{name:?}");
            assert!(detail.size.width >= px(64.), "{detail:?}");
            assert!(detail.top() >= name.bottom());
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn quick_open_prefers_the_live_ssh_group_and_keeps_new_session_explicit(
        app: &mut gpui::TestAppContext,
    ) {
        let (dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        let (_server, ssh, sessions) = crate::app::test_ssh::sessions(dir.path());
        let org = Group::new("Engineering");
        let mut project = Group::new("项目");
        project.parent = Some(org.id);
        let mut profile = rustterm::config::Profile::ssh("build", ssh);
        profile.group = Some(project.id);
        let first = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.config.groups = vec![org, project];
            ws.config.profiles = vec![profile.clone()];
            let panes = sessions.map(|session| {
                let slot = ws.reserve_pane(None, None);
                ws.add_session(profile.clone(), Ok(session), slot, window, cx);
                slot.id
            });
            ws.toggle_palette(PaletteScope::Connections, window, cx);
            for query in ["", "build", "engineering 项目 build"] {
                ws.ui_for(window)
                    .palette
                    .query
                    .update(cx, |input, cx| input.set_value(query, cx));
                let items = ws.palette_items(window, cx);
                assert_eq!(items.len(), 3, "open and saved results for {query}");
                assert!(matches!(items[0].action, Action::Switch { .. }));
                assert!(matches!(items[1].action, Action::Switch { .. }));
                assert!(matches!(items[2].action, Action::Connect { id, .. } if id == profile.id));
            }
            panes[0]
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("quick-open-sessions").is_some());
        assert!(cx.debug_bounds("quick-open-saved").is_some());
        cx.simulate_resize(gpui::size(px(440.), px(590.)));
        cx.run_until_parked();
        let name = cx.debug_bounds("palette-name-2").unwrap();
        assert!(
            name.size.width >= px(64.),
            "leave room for the SSH name beside its action and group path: {name:?}"
        );
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.focused(), first);
            assert_eq!(ws.panes.len(), 3);
            assert!(!ws.primary.ui.palette.is_open());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn quick_open_locates_an_existing_numbered_session_in_another_window(
        app: &mut gpui::TestAppContext,
    ) {
        use rustterm::config::{LocalConfig, Profile, SshConfig};
        let profile = Profile::ssh(
            "example",
            SshConfig {
                host: "2001:db8::8".into(),
                username: "deploy".into(),
                ..Default::default()
            },
        );
        let config = AppConfig {
            profiles: vec![profile.clone()],
            ..Default::default()
        };
        let (_dir, owner, ref mut cx) = super::super::test_support::workspace(app, config);
        let (local, second) = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            let first = ws.primary.focused();
            let local = || {
                Profile::local(
                    "local",
                    LocalConfig {
                        shell: "/bin/true".into(),
                        ..Default::default()
                    },
                )
            };
            ws.open_profile(local(), None, window, cx);
            let second = ws.primary.focused();
            for id in [first, second] {
                ws.pane_profiles
                    .bind(id, profile.clone(), &ws.config.profiles);
                ws.session_names.assign(id, &profile, None);
            }
            ws.move_dragged_tab(
                ws.primary.tabs[ws.primary.active].id,
                None,
                None,
                window,
                cx,
            );
            (local, second)
        });
        cx.run_until_parked();
        let (host, second) = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            let host = ws.tab_host_for_pane(second).unwrap();
            ws.open_profile(local(), None, window, cx);
            ws.move_dragged_tab(
                ws.primary.tabs[ws.primary.active].id,
                Some(host),
                None,
                window,
                cx,
            );
            assert_ne!(
                ws.detached[&host].selected().map(|tab| tab.focused),
                Some(second)
            );
            ws.toggle_palette(PaletteScope::Connections, window, cx);
            ws.ui_for(window)
                .palette
                .query
                .update(cx, |input, cx| input.set_value("example:2", cx));
            (host, second)
        });
        cx.run_until_parked();
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            for query in ["example", ":2", "example:2", "example :2", ":2 ssh example"] {
                ws.ui_for(window)
                    .palette
                    .query
                    .update(cx, |input, cx| input.set_value(query, cx));
                let items = ws.palette_items(window, cx);
                if query == "example" {
                    assert_eq!(
                        items
                            .iter()
                            .filter(|i| matches!(i.action, Action::Connect { .. }))
                            .count(),
                        1
                    );
                    assert_eq!(
                        items
                            .iter()
                            .filter(|i| matches!(i.action, Action::Switch { .. }))
                            .count(),
                        2
                    );
                } else {
                    assert!(
                        matches!(items[0].action, Action::Switch { pane, .. } if pane == second),
                        "the session suffix {query} should rank above port 22"
                    );
                }
            }
            ws.session_names.set_alias(second, "Logs");
            for query in [":2", "example:2", "logs", "example :2", "deploy :2"] {
                ws.ui_for(window)
                    .palette
                    .query
                    .update(cx, |input, cx| input.set_value(query, cx));
                let items = ws.palette_items(window, cx);
                assert!(
                    matches!(items[0].action, Action::Switch { pane, .. } if pane == second),
                    "the alias and original number must outrank a port match for {query}"
                );
            }
            ws.session_names.set_alias(second, "");
            ws.ui_for(window)
                .palette
                .query
                .update(cx, |input, cx| input.set_value("example:2", cx));
            let matches = ws
                .session_items(
                    None,
                    &ConnectionQuery::new("ssh deploy example:2"),
                    window,
                    cx,
                )
                .items;
            assert_eq!(matches.len(), 1);
            assert!(matches[0].detail.contains("deploy@[2001:db8::8]"));
            let items = ws.palette_items(window, cx);
            assert_eq!(
                items.get(0).map(|item| item.label.as_ref()),
                Some("example:2")
            );
            ws.run_palette_selection(window, cx);
            assert_eq!(
                ws.detached[&host].selected().map(|tab| tab.focused),
                Some(second)
            );
            assert_eq!(ws.panes.len(), 3);
            assert!(!ws.ui_for(window).palette.is_open());
        });
        cx.simulate_resize(gpui::size(px(480.), px(520.)));
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.menu_action(MenuAction::Filter, window, cx);
        });
        cx.run_until_parked();
        let badge = cx
            .debug_bounds("open-sessions-0")
            .expect("open session count");
        cx.simulate_click(badge.center(), Default::default());
        cx.run_until_parked();
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            assert!(ws.ui_for(window).palette.is_open());
            let rows = ws.palette_items(window, cx);
            assert_eq!(
                rows.iter()
                    .map(|row| row.label.as_ref())
                    .collect::<Vec<_>>(),
                ["example", "example:2"]
            );
        });
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("open-sessions-0").is_none());

        let handle = cx.read(|cx| owner.read(cx).detached[&host].state.handle);
        let mut other = gpui::VisualTestContext::from_window(handle, cx);
        other.update(|window, cx| {
            window.activate_window();
            owner.update(cx, |ws, cx| ws.restore_focus(window, cx));
        });
        other.simulate_keystrokes("ctrl-shift-space");
        other.run_until_parked();
        other.update(|window, cx| {
            let ws = owner.read(cx);
            assert!(
                ws.ui_for(window)
                    .palette
                    .query
                    .read(cx)
                    .focus_handle()
                    .is_focused(window)
            );
        });
        other.simulate_input("example:2");
        other.simulate_keystrokes("enter");
        other.run_until_parked();
        other.update(|window, cx| {
            let ws = owner.read(cx);
            assert!(!ws.ui_for(window).palette.is_open());
            assert!(ws.panes[&second].focus_handle(cx).is_focused(window));
            assert_eq!(ws.panes.len(), 3);
        });
        other.simulate_keystrokes("ctrl-shift-p enter");
        other.run_until_parked();
        other.update(|window, cx| {
            let ws = owner.read(cx);
            assert!(!ws.ui_for(window).palette.is_open());
            assert_eq!(ws.detached[&host].tabs.len(), 3);
            assert_eq!(ws.primary.tabs.len(), 1);
            assert_ne!(ws.window_focus(window), second);
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn a_command_draft_survives_a_concurrent_settings_save(app: &mut gpui::TestAppContext) {
        let (_directory, workspace, ref mut cx) =
            super::super::test_support::workspace(app, AppConfig::default());
        workspace.update_in(cx, |ws, window, cx| {
            ws.toggle_palette(PaletteScope::Commands, window, cx);
            ws.edit_quick_command(None, "ls".into(), window, cx);
            ws.ui_for(window)
                .palette
                .name
                .update(cx, |field, cx| field.set_value("List", cx));
            let count = ws.config.quick_commands.len();
            ws.modal_saving = true;
            ws.save_quick_command(window, cx);
            assert!(ws.ui_for(window).palette.is_open());
            assert_eq!(ws.config.quick_commands.len(), count);
            ws.modal_saving = false;
            ws.save_quick_command(window, cx);
            assert!(!ws.ui_for(window).palette.is_open());
            assert_eq!(ws.config.quick_commands.len(), count + 1);
            assert_eq!(ws.config.quick_commands.last().unwrap().command, "ls");
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn quick_command_validation_never_escapes_the_palette(app: &mut gpui::TestAppContext) {
        let (_directory, workspace, ref mut cx) =
            super::super::test_support::workspace(app, AppConfig::default());
        workspace.update_in(cx, |ws, window, cx| {
            ws.toggle_palette(PaletteScope::Commands, window, cx);
            ws.edit_quick_command(None, String::new(), window, cx);
            ws.save_quick_command(window, cx);
            assert!(ws.notices.latest().is_none());
            assert!(
                ws.ui_for(window)
                    .palette
                    .name
                    .read(cx)
                    .validation_message()
                    .is_some()
            );
            ws.ui_for(window)
                .palette
                .name
                .update(cx, |field, cx| field.set_value("List", cx));
            ws.save_quick_command(window, cx);
            assert!(
                ws.ui_for(window)
                    .palette
                    .command
                    .read(cx)
                    .validation_message()
                    .is_some()
            );
            ws.close_palette(window, cx);
            assert!(ws.notices.latest().is_none());
            assert!(
                ws.ui_for(window)
                    .palette
                    .command
                    .read(cx)
                    .validation_message()
                    .is_none()
            );
        });
    }

    #[gpui::test]
    fn quick_open_reveals_an_offscreen_target_before_opening_its_login(
        app: &mut gpui::TestAppContext,
    ) {
        use rustterm::config::{Profile, SshConfig};
        let config = AppConfig {
            profiles: (0..32)
                .map(|i| {
                    Profile::ssh(
                        format!("Build {i:02}"),
                        SshConfig {
                            host: "build.example".into(),
                            username: "dev".into(),
                            ..Default::default()
                        },
                    )
                })
                .collect(),
            ..Default::default()
        };
        let (_dir, owner, ref mut cx) = super::super::test_support::workspace(app, config);
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.toggle_palette(PaletteScope::Connections, window, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("up");
        cx.run_until_parked();
        let scroll = owner.read_with(cx, |ws, _| {
            ws.primary.ui.palette.scroll.0.borrow().base_handle.clone()
        });
        assert!(scroll.offset().y < px(0.));
        cx.simulate_event(gpui::ScrollEvent {
            position: scroll.bounds().center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(2000.))),
            ..Default::default()
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("palette-name-31").is_none());
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(owner.read_with(cx, |ws, _| ws.primary.ui.palette.is_open()));
        assert!(cx.debug_bounds("palette-name-31").is_some());
        cx.simulate_keystrokes("shift-enter");
        cx.run_until_parked();
        assert!(owner.read_with(cx, |ws, _| ws.primary.ui.palette.is_open()));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(!owner.read_with(cx, |ws, _| ws.primary.ui.palette.is_open()));
    }

    #[gpui::test]
    fn quick_open_keeps_the_browsed_connection_when_the_list_reflows(
        app: &mut gpui::TestAppContext,
    ) {
        use rustterm::config::Profile;
        let config = AppConfig {
            profiles: (0..64)
                .map(|i| Profile::local(format!("build-{i:02}"), Default::default()))
                .collect(),
            ..Default::default()
        };
        let (_dir, owner, ref mut cx) = super::super::test_support::workspace(app, config);
        cx.simulate_resize(gpui::size(px(960.), px(680.)));
        cx.update(|window, _| window.activate_window());
        cx.simulate_keystrokes("ctrl-shift-space");
        cx.run_until_parked();
        let scroll = owner.read_with(cx, |ws, _| {
            ws.primary.ui.palette.scroll.0.borrow().base_handle.clone()
        });
        cx.simulate_event(gpui::ScrollEvent {
            position: scroll.bounds().center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-502.))),
            ..Default::default()
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("palette-name-13").is_some());
        assert!(cx.debug_bounds("palette-name-0").is_none());

        // A narrow window switches to two-line rows. The user is reading
        // build-13, not the keyboard selection at the top of the list.
        cx.simulate_resize(gpui::size(px(440.), px(560.)));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("palette-name-13").is_some(),
            "resizing lost the browsed connection"
        );
        assert!(cx.debug_bounds("palette-name-0").is_none());
        let before = cx.debug_bounds("palette-name-13").unwrap();
        owner.update_in(cx, |ws, _, cx| {
            let mut config = ws.config.clone();
            config
                .profiles
                .insert(0, Profile::local("another", Default::default()));
            ws.adopt_committed_config(config, true, cx);
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("palette-name-14"), Some(before));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(owner.read_with(cx, |ws, _| ws.primary.ui.palette.is_open()));
        assert!(cx.debug_bounds("palette-name-1").is_some());
    }

    #[gpui::test]
    fn quick_open_arrows_scroll_one_row_at_the_edge(app: &mut gpui::TestAppContext) {
        let config = AppConfig {
            profiles: (0..40)
                .map(|n| {
                    rustterm::config::Profile::local(format!("node-{n:02}"), Default::default())
                })
                .collect(),
            ..Default::default()
        };
        let (_dir, owner, mut cx) = crate::app::workspace::test_support::workspace(app, config);
        let (scroll, height) = owner.update_in(&mut cx, |ws, window, cx| {
            window.activate_window();
            ws.toggle_palette(PaletteScope::Connections, window, cx);
            let panel = &ws.primary.ui.palette;
            (panel.scroll.clone(), panel.scope.row_height(window))
        });
        cx.run_until_parked();
        let page = ui::page_rows(&scroll, f32::from(height));
        // One row is occupied by the heading above the first connection.
        for _ in 1..page {
            cx.simulate_keystrokes("down");
        }
        let offset = scroll.0.borrow().base_handle.offset().y;
        assert!(offset < px(0.) && offset >= -height, "{offset:?}");
        owner.read_with(&cx, |ws, _| {
            assert_eq!(ws.primary.ui.palette.selected, Some(page - 1))
        });
    }

    #[gpui::test]
    fn large_palette_keeps_all_matches_and_reveals_the_same_target_after_reordering(
        app: &mut gpui::TestAppContext,
    ) {
        use rustterm::config::Profile;
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.config.profiles = (0..300)
                .map(|n| Profile::local(format!("cluster-{n:03}"), Default::default()))
                .collect();
            ws.toggle_palette(PaletteScope::Connections, window, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("quick-open-saved").is_some());
        assert!(cx.debug_bounds("palette-name-100").is_none());
        cx.simulate_keystrokes("up");
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            let items = ws.palette_navigation_items(window, cx);
            assert_eq!(items.len(), 300);
            assert_eq!(
                items[ws.primary.ui.palette.selected.unwrap()].label,
                "cluster-299"
            );
            ws.config.profiles.swap(150, 299);
            ws.invalidate_connection_results();
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("palette-name-150").is_some());
        cx.simulate_resize(gpui::size(px(440.), px(540.)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("palette-name-150").is_some());
        owner.update_in(cx, |ws, window, cx| {
            assert_eq!(ws.primary.ui.palette.selected, Some(150));
            ws.toggle_palette(PaletteScope::Commands, window, cx);
            ws.primary
                .ui
                .palette
                .query
                .update(cx, |input, cx| input.set_value("cluster-", cx));
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("palette-name-0").is_some());
        cx.simulate_keystrokes("up");
        cx.run_until_parked();
        assert!(cx.debug_bounds("palette-name-299").is_some());
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        assert!(cx.debug_bounds("palette-name-0").is_some());
    }

    #[test]
    fn quick_open_reuses_ranked_results_until_the_search_or_connections_change() {
        use rustterm::config::{LocalConfig, Profile};
        let mut config = AppConfig {
            profiles: ["alpha", "beta"]
                .map(|name| Profile::local(name, LocalConfig::default()))
                .into(),
            ..Default::default()
        };
        let mut results = QuickOpenResults::default();
        let lookup = |results: &mut QuickOpenResults, config: &AppConfig, query: &str| {
            results
                .items(
                    config,
                    &mut Default::default(),
                    &[],
                    &ConnectionQuery::new(query),
                    PaletteScope::Connections,
                    Default::default(),
                )
                .items
        };
        let visible = lookup(&mut results, &config, "");
        assert_eq!(visible.len(), 2);
        assert!(Rc::ptr_eq(&visible, &lookup(&mut results, &config, "")));

        let filtered = lookup(&mut results, &config, "beta");
        assert_eq!(filtered.len(), 1);
        assert!(
            matches!(filtered[0].action, Action::Connect { index: 1, id } if id == config.profiles[1].id)
        );
        quick_open::PROFILES_VISITED.set(0);
        assert!(lookup(&mut results, &config, "betax").is_empty());
        assert_eq!(quick_open::PROFILES_VISITED.get(), 1);
        assert_eq!(lookup(&mut results, &config, "a").len(), 2);
        assert!(lookup(&mut results, &config, "missing").is_empty());

        config.profiles[0].name = "missing".into();
        results.invalidate();
        let updated = lookup(&mut results, &config, "missing");
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].label, "missing");
    }

    #[test]
    fn quick_open_prefix_refinement_matches_a_fresh_search_and_preserves_config_order() {
        use rustterm::config::{LocalConfig, Profile, SshConfig};
        let config = AppConfig {
            profiles: vec![
                Profile::local(
                    "worker",
                    LocalConfig {
                        shell: "beta".into(),
                        ..Default::default()
                    },
                ),
                Profile::ssh(
                    "be",
                    SshConfig {
                        username: "operator".into(),
                        host: "beta.test".into(),
                        ..Default::default()
                    },
                ),
                Profile::local(
                    "team / build",
                    LocalConfig {
                        shell: "sh".into(),
                        ..Default::default()
                    },
                ),
            ],
            ..Default::default()
        };
        let mut labels = Default::default();
        let mut picker = QuickOpenResults::default();
        let scope = PaletteScope::Connections;
        let excluded = config.profiles[0].id;
        let mut check = |query: &str, scope, skip: Option<Uuid>| {
            let names =
                |results: &mut QuickOpenResults,
                 labels: &mut super::super::connection_labels::SavedLabels| {
                    results
                        .items(
                            &config,
                            labels,
                            &[],
                            &ConnectionQuery::new(query),
                            scope,
                            skip.into_iter().collect(),
                        )
                        .items
                        .iter()
                        .map(|item| item.label.to_string())
                        .collect::<Vec<_>>()
                };
            let found = names(&mut picker, &mut labels);
            assert_eq!(
                found,
                names(&mut QuickOpenResults::default(), &mut Default::default()),
                "{query}"
            );
            found
        };
        assert_eq!(check("be", scope, None), ["be", "worker"]);
        assert_eq!(check("bet", scope, None), ["worker", "be"]);
        assert_eq!(check("bet", scope, Some(excluded)), ["be"]);
        assert_eq!(check("beta", scope, None), ["worker", "be"]);
        for query in [
            "team/",
            "team/b",
            "team/bu",
            "operator@",
            "operator@beta.test",
            "ssh://beta",
            "ssh://beta.test",
            "ssh b",
            "ssh be",
            "ssh bet",
        ] {
            check(query, scope, None);
        }
        check("be", PaletteScope::Commands, Some(excluded));
        check("bet", scope, None);
    }

    #[test]
    fn quick_open_ranks_recent_connections_only_for_an_empty_picker() {
        use rustterm::config::{LocalConfig, Profile, QuickOpenOrder};
        let group = Group::new("Team");
        let mut grouped = Profile::local("api-backup", LocalConfig::default());
        grouped.group = Some(group.id);
        let exact = Profile::local("api", LocalConfig::default());
        let other = Profile::local("worker", LocalConfig::default());
        let mut config = AppConfig {
            groups: vec![group],
            profiles: vec![grouped.clone(), exact.clone(), other.clone()],
            ..Default::default()
        };
        let mut recent = rustterm::config::RecentConnections::default();
        recent.remember(grouped.id);
        recent.remember(other.id);
        let order = |config: &AppConfig, query| {
            connection_items(config, recent.ids(), query, PaletteScope::Connections)
                .into_iter()
                .map(|item| item.label)
                .collect::<Vec<_>>()
        };
        assert_eq!(order(&config, ""), ["worker", "api-backup", "api"]);
        assert_eq!(order(&config, "api"), ["api", "api-backup"]);
        config.settings.quick_open_order = QuickOpenOrder::ConnectionList;
        assert_eq!(order(&config, ""), ["api", "worker", "api-backup"]);
    }

    #[test]
    fn quick_open_finds_saved_connections_by_name_address_protocol_and_nested_group() {
        use rustterm::config::{AppConfig, Group, LocalConfig, Profile, SshConfig};

        let org = Group::new("Example");
        let mut group = Group::new("生产");
        group.parent = Some(org.id);
        let mut api = Profile::ssh(
            "api",
            SshConfig {
                host: "web.example.test".into(),
                username: "deploy".into(),
                ..Default::default()
            },
        );
        api.group = Some(group.id);
        let other = Profile::local("api-backup", LocalConfig::default());
        let config = AppConfig {
            profiles: vec![other, api.clone()],
            groups: vec![org, group],
            ..Default::default()
        };
        let matches = connection_items(&config, &[], "API", PaletteScope::Connections);
        assert_eq!(matches.len(), 2);
        assert!(matches!(matches[0].action, Action::Connect { id, .. } if id == api.id));
        let matches = connection_items(&config, &[], "生产 ssh WEB", PaletteScope::Connections);
        assert_eq!(matches.len(), 1);
        assert!(matches[0].detail.contains("Example / 生产"));
        assert!(matches[0].detail.contains("deploy@web.example.test"));
        assert!(
            connection_items(&config, &[], "missing host", PaletteScope::Connections).is_empty()
        );
    }

    #[test]
    fn reconnect_does_not_capture_shell_history_search_or_altgr() {
        let mut key = Keystroke {
            modifiers: Modifiers {
                control: true,
                ..Default::default()
            },
            key: "r".into(),
            key_char: Some("r".into()),
        };
        assert!(!is_reconnect_shortcut(&key), "Ctrl+R belongs to the shell");
        key.modifiers.shift = true;
        assert!(is_reconnect_shortcut(&key));
        key.key = "R".into();
        key.key_char = Some("R".into());
        assert!(is_reconnect_shortcut(&key));
        key.modifiers.alt = true;
        key.key_char = Some("®".into());
        assert!(!is_reconnect_shortcut(&key), "AltGr text must remain input");
        key.modifiers.alt = false;
        key.modifiers.platform = true;
        assert!(!is_reconnect_shortcut(&key));
        key.modifiers.platform = false;
        key.modifiers.control = false;
        assert!(!is_reconnect_shortcut(&key), "typing R must remain input");
    }
}
