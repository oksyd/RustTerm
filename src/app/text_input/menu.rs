use super::*;
use crate::app::clipboard::{LocalPaste, SelectionBuffer};
use gpui::{Modifiers, ScrollHandle};
use ui::popup;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
}

impl Action {
    const ALL: [Self; 6] = [
        Self::Undo,
        Self::Redo,
        Self::Cut,
        Self::Copy,
        Self::Paste,
        Self::SelectAll,
    ];

    fn label(self) -> (&'static str, &'static str) {
        match self {
            Self::Undo => (i18n_key::COMMON_UNDO, "Ctrl+Z"),
            Self::Redo => (i18n_key::COMMON_REDO, "Ctrl+Y"),
            Self::Cut => (i18n_key::COMMON_CUT, "Ctrl+X"),
            Self::Copy => (i18n_key::COMMON_COPY, "Ctrl+C"),
            Self::Paste => (i18n_key::COMMON_PASTE, "Ctrl+V"),
            Self::SelectAll => (i18n_key::COMMON_SELECT_ALL, "Ctrl+A"),
        }
    }

    fn shortcut(key: &gpui::Keystroke) -> Option<Self> {
        let mods = key.modifiers;
        if mods == Modifiers::shift() {
            return match key.key.as_str() {
                "insert" => Some(Self::Paste),
                "delete" => Some(Self::Cut),
                _ => None,
            };
        }
        if !(mods.control || mods.platform) || mods.alt {
            return None;
        }
        match key.key.as_str() {
            "a" => Some(Self::SelectAll),
            "c" | "insert" => Some(Self::Copy),
            "x" => Some(Self::Cut),
            "v" => Some(Self::Paste),
            "z" if !mods.shift => Some(Self::Undo),
            "z" => Some(Self::Redo),
            "y" if !mods.shift => Some(Self::Redo),
            _ => None,
        }
    }

    fn available(self, input: &TextInput) -> bool {
        match self {
            Self::Undo | Self::Redo | Self::Cut => !input.password && !input.read_only,
            Self::Copy => !input.password,
            Self::Paste => !input.read_only,
            Self::SelectAll => true,
        }
    }

    fn enabled(self, input: &TextInput) -> bool {
        self.available(input)
            && match self {
                Self::Undo | Self::Redo => input.history.can_step(self == Self::Redo),
                Self::Copy | Self::Cut => !input.selection().is_empty(),
                Self::SelectAll => !input.content.is_empty(),
                Self::Paste => true,
            }
    }
}

pub(super) struct Menu {
    position: Point<Pixels>,
    in_prompt: bool,
    scroll: ScrollHandle,
    selected: Option<Action>,
    _keys: Subscription,
}

fn opens_menu(stroke: &gpui::Keystroke) -> bool {
    (stroke.key == "f10" && stroke.modifiers == Modifiers::shift())
        || (stroke.key == "menu" && !stroke.modifiers.modified())
}

impl TextInput {
    fn edit_actions(&self) -> impl Iterator<Item = Action> + '_ {
        Action::ALL
            .into_iter()
            .filter(|action| action.available(self))
    }

    fn perform(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        // A deferred paste is the newest edit, but has no history entry yet.
        if action == Action::Undo && self.is_pasting() {
            self.interaction = selection::Interaction::Idle;
            self.history.boundary();
            cx.notify();
            return;
        }
        if !action.enabled(self) || self.is_composing() {
            return;
        }
        self.interaction.cancel_drag_or_paste();
        match action {
            Action::Undo | Action::Redo => {
                self.interaction = selection::Interaction::Idle;
                self.restore_edit(action == Action::Redo, cx);
            }
            Action::SelectAll => self.select_all(cx),
            Action::Copy | Action::Cut => {
                let range = self.selection();
                crate::app::clipboard::write(
                    cx,
                    ClipboardItem::new_string(self.content[range.clone()].to_owned()),
                );
                if action == Action::Cut && self.replace(range, "", cx) {
                    cx.emit(InputEvent::Changed);
                    cx.notify();
                }
            }
            Action::Paste => {
                self.paste(window, cx);
            }
        }
    }

    /// Return whether a text paste started so callers can focus the destination.
    pub(in crate::app) fn paste(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.read_only || self.is_composing() {
            return false;
        }
        let field = cx.weak_entity();
        if self.wait_for_paste(window, cx, move |text, _, cx| {
            let _ = field.update(cx, |field, cx| field.paste_value(text, cx));
        }) {
            true
        } else if self.mode == TextMode::LocalPath {
            self.paste_item(LocalPaste::read(cx), cx)
        } else {
            self.paste_value(SelectionBuffer::Clipboard.read_text(cx), cx)
        }
    }

    pub(in crate::app) fn wait_for_paste(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        receive: impl FnOnce(Option<String>, &mut Window, &mut App) + 'static,
    ) -> bool {
        let Some(copy) = SelectionBuffer::Clipboard.pending_paste(cx) else {
            return false;
        };
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = copy.await;
            let _ = cx.update(|window, cx| {
                // The recipient can route the paste back into this field.
                let ready = this.update(cx, |field, cx| {
                    field.interaction = selection::Interaction::Idle;
                    cx.notify();
                    field.accepts_text(window)
                });
                if matches!(ready, Ok(true)) {
                    receive(result.ok().and_then(|copy| copy.current(cx)), window, cx);
                }
            });
        });
        self.interaction = selection::Interaction::Pasting { _task: task };
        cx.notify();
        true
    }

    pub(in crate::app) fn paste_item(
        &mut self,
        item: Option<LocalPaste>,
        cx: &mut Context<Self>,
    ) -> bool {
        let text = item.and_then(|item| match item {
            LocalPaste::Text(text) => Some(text),
            LocalPaste::File(path) if self.mode == TextMode::LocalPath => path,
            LocalPaste::File(_) => None,
        });
        self.paste_value(text, cx)
    }

    fn paste_value(&mut self, text: Option<String>, cx: &mut Context<Self>) -> bool {
        if let Some(text) = text.filter(|text| !text.is_empty()) {
            self.insert_text(&text, cx);
            return true;
        }
        // Enter must not confirm the old selection after an unusable path paste.
        if self.mode == TextMode::LocalPath {
            self.reject_edit(i18n_key::PICKER_INVALID_PATH, cx);
        }
        false
    }

    pub(in crate::app) fn is_paste_shortcut(stroke: &gpui::Keystroke) -> bool {
        Action::shortcut(stroke) == Some(Action::Paste)
    }

    pub(in crate::app) fn repeats_clipboard_action(&self, event: &KeyDownEvent, cx: &App) -> bool {
        // A held Shift+Delete must not turn into Delete when Shift is released.
        let claim = matches!(
            Action::shortcut(&event.keystroke),
            Some(Action::Cut | Action::Copy | Action::Paste)
        );
        self.clipboard_keys.is_repeat(event, claim, cx)
    }

    pub(super) fn edit_shortcut(
        &mut self,
        stroke: &gpui::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(action) = Action::shortcut(stroke) {
            self.perform(action, window, cx);
            return true;
        }
        if opens_menu(stroke) {
            if let Some(bounds) = self.bounds {
                let cursor = to_utf16(&self.content, self.cursor..self.cursor);
                let caret = self
                    .bounds_for_range(cursor, bounds, window, cx)
                    .unwrap_or(bounds);
                self.open_edit_menu(
                    point(
                        caret.left(),
                        caret.bottom().clamp(bounds.top(), bounds.bottom()),
                    ),
                    true,
                    window,
                    cx,
                );
            }
            return true;
        }
        false
    }

    pub(super) fn right_click(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.prevent_default();
        cx.stop_propagation();
        if self.is_composing() {
            return;
        }
        self.focus.focus(window, cx);
        let at = self.index_at(event.position, selection::Unit::Caret);
        let selection = self.selection();
        if at < selection.start || at > selection.end {
            self.move_cursor(at, false, cx);
        }
        self.open_edit_menu(event.position, false, window, cx);
    }

    fn open_edit_menu(
        &mut self,
        position: Point<Pixels>,
        keyboard: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = &mut self.sql {
            editor.completion = None;
        }
        self.interaction.cancel_drag_or_paste();
        self.history.boundary();
        let owner = cx.weak_entity();
        let host = window.window_handle();
        // The field keeps focus. Let the menu handle navigation before parent
        // dialogs can interpret Enter or Escape as submit or cancel.
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() == host && window.is_window_active() {
                let _ = owner.update(cx, |field, cx| field.menu_key(&event.keystroke, window, cx));
            }
        });
        let selected = self
            .edit_actions()
            .find(|action| keyboard && action.enabled(self));
        self.menu = Some(Box::new(Menu {
            position,
            in_prompt: window.has_active_prompt(),
            selected,
            scroll: ScrollHandle::new(),
            _keys: keys,
        }));
        cx.notify();
    }

    fn menu_key(&mut self, stroke: &gpui::Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window) || self.menu.is_none() {
            return;
        }
        let rows: Vec<_> = self.edit_actions().collect();
        let enabled: Vec<_> = rows.iter().map(|a| a.enabled(self)).collect();
        let Some(menu) = &mut self.menu else { return };
        let current = rows.iter().position(|a| Some(*a) == menu.selected);
        let key = stroke.key.as_str();
        if popup::accepts_modifiers(stroke)
            && let Some(index) =
                popup::navigation_index(stroke, current.unwrap_or(usize::MAX), &enabled)
        {
            menu.selected = Some(rows[index]);
            menu.scroll.scroll_to_item(index);
            cx.notify();
        } else if !stroke.modifiers.modified() && matches!(key, "enter" | "return" | "space") {
            if let Some(index) = current
                && popup::ensure_selection_visible(&menu.scroll, index, cx)
            {
                self.dismiss_menu(cx);
                self.perform(rows[index], window, cx);
            }
        } else if !opens_menu(stroke) {
            self.dismiss_menu(cx);
            if key != "escape" {
                return;
            }
        }
        cx.stop_propagation();
        window.prevent_default();
    }

    fn dismiss_menu(&mut self, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
            cx.notify();
        }
    }

    fn dismiss_on_click(
        &mut self,
        _: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_menu(cx);
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn edit_menu(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let menu = self.menu.as_deref().filter(|menu| !menu.in_prompt)?;
        Some(gpui::deferred(self.menu_surface(menu, window, cx)).into_any_element())
    }

    // GPUI lays out prompts after prepainting deferred elements. Render a
    // prompt's menu last on its root so it also escapes scrollable fields.
    pub(in crate::app) fn prompt_menu<'a>(
        inputs: impl IntoIterator<Item = &'a gpui::Entity<Self>>,
        window: &Window,
        cx: &mut App,
    ) -> Option<gpui::AnyElement> {
        let input = inputs
            .into_iter()
            .find(|input| input.read(cx).menu.is_some())?;
        input.update(cx, |field, cx| {
            let menu = field.menu.as_deref().filter(|menu| menu.in_prompt)?;
            // GPUI disables outside-click handlers inside a prompt. Consume
            // that click before it can activate a button under the menu.
            Some(
                div()
                    .absolute()
                    .inset_0()
                    .occlude()
                    .on_any_mouse_down(cx.listener(Self::dismiss_on_click))
                    .child(field.menu_surface(menu, window, cx))
                    .into_any_element(),
            )
        })
    }

    fn menu_surface(&self, menu: &Menu, window: &Window, cx: &Context<Self>) -> gpui::AnyElement {
        let selected = self
            .edit_actions()
            .position(|action| Some(action) == menu.selected);
        let rows = self.edit_actions().map(|action| {
            let (label, shortcut) = action.label();
            let enabled = action.enabled(self);
            popup::row(label, enabled, menu.selected == Some(action))
                .debug_selector(move || {
                    format!("input-edit-{}", label.trim_start_matches("common-"))
                })
                .child(div().min_w_0().flex_1().truncate().child(tr(label)))
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(if enabled {
                            ui::colors().muted
                        } else {
                            ui::colors().faint
                        }))
                        .child(shortcut),
                )
                .when(enabled, |row| {
                    row.on_mouse_move(popup::select_on_hover(cx, move |field, _, cx| {
                        if let Some(menu) = &mut field.menu
                            && menu.selected != Some(action)
                        {
                            menu.selected = Some(action);
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |field, _, window, cx| {
                        cx.stop_propagation();
                        if field.menu.is_some()
                            && field.focus.is_focused(window)
                            && window.is_window_active()
                        {
                            field.dismiss_menu(cx);
                            field.perform(action, window, cx);
                        }
                    }))
                })
        });
        let viewport = window.viewport_size();
        let surface = popup::surface(ui::RenderPolicy::for_window(window, cx), "input-edit")
            .w(px(196.).min((viewport.width - px(8.)).max(px(0.))))
            .max_h((viewport.height - px(8.)).max(px(0.)))
            .on_mouse_down_out(cx.listener(Self::dismiss_on_click))
            .child(
                div()
                    .when_some(selected, |list, index| {
                        ui::reveal_on_resize(list, &menu.scroll, index, cx)
                    })
                    .id("input-edit-rows")
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&menu.scroll)
                    .children(rows),
            );
        gpui::anchored()
            .position(menu.position)
            .snap_to_window_with_margin(px(4.))
            .child(surface)
            .into_any_element()
    }
}
