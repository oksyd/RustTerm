//! IME-aware form input with an optional multiline mode for text values.
//! Password text is only rendered when explicitly revealed, and is never exposed
//! to the clipboard, IME surrounding text or emitted events.

use rustterm::i18n::messages as i18n_key;
mod history;
#[cfg(test)]
mod history_tests;
mod menu;
mod selection;
#[cfg(test)]
mod selection_tests;
mod sql;
pub(super) use sql::SqlCompletions;

use self::history::{Edit, History, Snapshot};
use crate::app::ui;
use gpui::{
    App, Bounds, ClipboardItem, ContentMask, Context, CursorStyle, ElementInputHandler,
    EntityInputHandler, EventEmitter, FocusHandle, Focusable, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point, Render, ShapedLine, SharedString,
    Subscription, TextRun, UTF16Selection, Window, canvas, div, fill, font, point, prelude::*, px,
    rgb, size,
};
use rustterm::i18n::{Message, tr};
use std::{collections::VecDeque, ops::Range};
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};
use zeroize::Zeroizing;

pub(super) const MAX_INPUT_BYTES: usize = 65_536;
pub(super) const MIN_MULTILINE_HEIGHT: f32 = 80.;

#[cfg(test)]
pub(super) fn paste_oversized_text(cx: &mut gpui::VisualTestContext) {
    cx.update(|_, cx| {
        let oversized = "x".repeat(MAX_INPUT_BYTES + 1);
        cx.write_to_clipboard(ClipboardItem::new_string(oversized));
    });
    cx.simulate_keystrokes("ctrl-a ctrl-v");
    cx.run_until_parked();
}

pub(super) fn can_edit_literal(value: &str) -> bool {
    value.len() <= MAX_INPUT_BYTES && supports_literal_text(value, true)
}

pub(super) fn can_edit_inline_literal(value: &str) -> bool {
    value.len() <= MAX_INPUT_BYTES && supports_literal_text(value, false)
}

pub(super) fn alt_gr_text(key: &gpui::Keystroke) -> Option<&str> {
    if key.modifiers.control && key.modifiers.alt && !key.modifiers.platform {
        key.key_char.as_deref()
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug)]
pub enum InputEvent {
    Changed,
    Submit,
    Rejected(&'static str),
}

enum FieldError {
    // A rejected edit leaves the previous value in the field. Submitting
    // that value is different from rechecking a form against updated data.
    Rejected {
        reason: &'static str,
        // Fixed-height toolbars display the reason in their own status area.
        inline: Option<Message>,
    },
    Validation(Message),
}

struct InputLine {
    range: Range<usize>,
    row: usize,
    shaped: ShapedLine,
}

impl InputLine {
    fn contains_caret(&self, offset: usize) -> bool {
        (self.range.start..=self.range.end).contains(&offset)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputSize {
    Inline,
    Compact,
    Normal,
    Large,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextMode {
    Plain,
    Literal,
    LocalPath,
    TerminalPaste,
}

pub struct TextInput {
    focus: FocusHandle,
    content: Zeroizing<String>,
    placeholder: SharedString,
    password: bool,
    password_visibility_toggle: bool,
    password_revealed: bool,
    read_only: bool,
    borderless: bool,
    size: InputSize,
    multiline: bool,
    line_breaks: Vec<usize>,
    multiline_height: f32,
    mode: TextMode,
    reveal_cursor: bool,
    anchor: usize,
    cursor: usize,
    marked: Option<Range<usize>>,
    original: Option<Snapshot>,
    history: History,
    menu: Option<Box<menu::Menu>>,
    bounds: Option<Bounds<Pixels>>,
    layout: VecDeque<InputLine>,
    layout_style: Option<(rustterm::config::AppTheme, f32)>,
    #[cfg(test)]
    rows_shaped: usize,
    scroll_x: Pixels,
    scroll_y: Pixels,
    interaction: selection::Interaction,
    clipboard_keys: super::interaction::ShortcutKeys,
    bound_window: Option<gpui::WindowId>,
    blur_subscription: Option<Subscription>,
    was_focused: bool,
    activation_subscription: Option<Subscription>,
    scroll_container: Option<gpui::ScrollHandle>,
    reveal_field: bool,
    validation_error: Option<FieldError>,
    invalid: bool,
    sql: Option<sql::Editor>,
}

impl EventEmitter<InputEvent> for TextInput {}

impl TextInput {
    pub fn new(
        placeholder: impl Into<SharedString>,
        password: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            // GPUI uses the tracked handle's tab-stop flag, not the div's.
            focus: cx.focus_handle().tab_stop(true),
            content: Zeroizing::new(String::new()),
            placeholder: placeholder.into(),
            password,
            password_visibility_toggle: false,
            password_revealed: false,
            read_only: false,
            borderless: false,
            size: InputSize::Normal,
            multiline: false,
            line_breaks: Vec::new(),
            multiline_height: 180.,
            mode: TextMode::Plain,
            reveal_cursor: true,
            anchor: 0,
            cursor: 0,
            marked: None,
            original: None,
            history: History::default(),
            menu: None,
            bounds: None,
            layout: VecDeque::new(),
            layout_style: None,
            #[cfg(test)]
            rows_shaped: 0,
            scroll_x: px(0.),
            scroll_y: px(0.),
            interaction: selection::Interaction::Idle,
            clipboard_keys: Default::default(),
            bound_window: None,
            blur_subscription: None,
            was_focused: false,
            activation_subscription: None,
            scroll_container: None,
            reveal_field: false,
            validation_error: None,
            invalid: false,
            sql: None,
        }
    }

    /// Callers must not log this value, especially for credential inputs.
    pub fn value(&self) -> &str {
        self.original
            .as_ref()
            .map(|original| original.text.as_str())
            .unwrap_or(&self.content)
    }

    pub fn selected_text(&self) -> Option<&str> {
        let selected = self.selection();
        (!self.password && !selected.is_empty()).then(|| &self.content[selected])
    }

    pub fn set_placeholder(
        &mut self,
        placeholder: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        let placeholder = placeholder.into();
        if self.placeholder != placeholder {
            self.placeholder = placeholder;
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(super) fn assert_placeholder(&self, key: &str) {
        assert!(self.content.is_empty());
        assert_eq!(self.layout[0].shaped.text.as_ref(), tr(key));
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.select_prefix(self.content.len(), cx);
    }

    pub fn select_prefix(&mut self, end: usize, cx: &mut Context<Self>) {
        // Refocusing an editor should not replace the selection of an in-flight paste.
        if self.has_pending_input() {
            return;
        }
        self.anchor = 0;
        self.move_cursor(grapheme_boundary(&self.content, end), true, cx);
    }

    // A read-only preview can be scrolled independently of its selection.
    // Explicit caret movement still schedules a reveal through move_cursor.
    fn reveal_edit_cursor(&mut self) {
        if !self.read_only || !self.multiline {
            self.reveal_cursor = true;
        }
    }

    pub fn set_multiline_height(&mut self, height: f32, cx: &mut Context<Self>) {
        let height = height.clamp(MIN_MULTILINE_HEIGHT, 2000.);
        if (self.multiline_height - height).abs() > 0.5 {
            self.multiline_height = height;
            cx.notify();
        }
    }

    pub(super) fn set_sql_editor(&mut self, catalog: SqlCompletions, cx: &mut Context<Self>) {
        if self.password {
            return;
        }
        if let Some(editor) = &mut self.sql
            && editor.catalog.engine == catalog.engine
        {
            editor.catalog = catalog;
            editor.completion = None;
            cx.notify();
            return;
        }
        self.mode = TextMode::Literal;
        self.multiline = true;
        self.index_lines();
        if self.size == InputSize::Inline {
            self.size = InputSize::Normal;
        }
        self.sql = Some(sql::Editor::new(catalog, &self.content));
        self.reveal_cursor = true;
        cx.notify();
    }

    pub fn execution_sql(&self) -> Result<&str, &'static str> {
        if self.is_composing() {
            return Err(i18n_key::DATABASE_FINISH_COMPOSING_TEXT_BEFORE_RUNNING_SQL);
        }
        if let Some(selected) = self.selected_text() {
            return Ok(selected);
        }
        if let Some(editor) = &self.sql {
            let range = rustterm::database::sql::statement_range(
                &self.content,
                self.cursor,
                editor.catalog.engine,
            )?;
            Ok(&self.content[range])
        } else {
            Ok(self.value())
        }
    }

    pub fn insert_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.edit_text(self.selection(), text, cx);
    }

    /// Replace the entire value as one edit, retaining the prior selection for Undo.
    pub(super) fn replace_value(&mut self, text: &str, cx: &mut Context<Self>) {
        self.edit_text(0..self.content.len(), text, cx);
    }

    pub(super) fn choose_value(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.replace_value(text, cx);
        self.focus.focus(window, cx);
    }

    fn edit_text(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        if self.replace(range, text, cx) {
            cx.emit(InputEvent::Changed);
            cx.notify();
        }
    }

    /// Remove a suffix without moving the reader to the end of the document.
    pub(super) fn truncate(&mut self, end: usize, cx: &mut Context<Self>) {
        let len = self.content.len();
        if self.is_composing() || end >= len || grapheme_boundary(&self.content, end) != end {
            return;
        }
        let (anchor, cursor, reveal) = (self.anchor, self.cursor, self.reveal_cursor);
        if self.replace(end..len, "", cx) {
            self.anchor = anchor.min(end);
            self.cursor = cursor.min(end);
            self.reveal_cursor = reveal;
            cx.emit(InputEvent::Changed);
            cx.notify();
        }
    }

    /// Select the stem when a new name is supplied. Refocusing keeps the user's selection.
    pub(super) fn set_filename(
        &mut self,
        name: Option<&str>,
        is_dir: bool,
        invalid: &'static str,
        cx: &mut Context<Self>,
    ) {
        self.set_exact_line(name, invalid, cx);
        self.select_filename_stem(is_dir, cx);
    }

    pub(super) fn select_filename_stem(&mut self, is_dir: bool, cx: &mut Context<Self>) {
        let (stem, _) = rustterm::session::sftp_filename_parts(self.value(), is_dir);
        self.select_prefix(stem.len(), cx);
    }

    /// Never substitute a display label or a previous value for an uneditable path or name.
    pub(super) fn set_exact_line(
        &mut self,
        value: Option<&str>,
        invalid: &'static str,
        cx: &mut Context<Self>,
    ) {
        if let Some(text) = value.filter(|text| can_edit_inline_literal(text)) {
            self.set_value(text, cx);
        } else {
            self.clear(cx);
            self.show_rejection(invalid, cx);
        }
    }

    pub fn set_value(&mut self, value: impl AsRef<str>, cx: &mut Context<Self>) {
        let value = value.as_ref();
        if value.len() > MAX_INPUT_BYTES {
            return;
        }
        let Some(text) = self.prepare(value) else {
            return;
        };
        self.menu = None;
        self.interaction = selection::Interaction::Idle;
        self.content = text;
        self.index_lines();
        self.hide_password();
        self.validation_error = None;
        self.invalid = false;
        self.reveal_cursor = true;
        self.cursor = self.content.len();
        self.anchor = self.cursor;
        self.marked = None;
        self.original = None;
        self.history = History::default();
        if let Some(editor) = &mut self.sql {
            editor.refresh(&self.content);
        }
        cx.notify();
    }

    pub fn set_validation_error(&mut self, message: Message, cx: &mut Context<Self>) {
        self.show_error(FieldError::Validation(message), cx);
    }

    pub(super) fn show_rejection(&mut self, reason: &'static str, cx: &mut Context<Self>) {
        self.show_error(
            FieldError::Rejected {
                reason,
                inline: Some(reason.into()),
            },
            cx,
        );
    }

    fn reject_edit(&mut self, reason: &'static str, cx: &mut Context<Self>) {
        if self.is_composing() {
            self.cancel_composition();
        }
        // Record the failed replacement before notifying the owner. The old
        // text is still editable but must not be submitted as the new value.
        self.show_error(
            FieldError::Rejected {
                reason,
                inline: None,
            },
            cx,
        );
        cx.emit(InputEvent::Rejected(reason));
    }

    fn show_error(&mut self, error: FieldError, cx: &mut Context<Self>) {
        self.validation_error = Some(error);
        self.reveal_field = true;
        cx.notify();
    }

    pub(super) fn edit_rejected(&self) -> bool {
        self.rejection().is_some()
    }

    /// A field can still own focus after the user scrolls its error out of view.
    pub(super) fn focus_rejected(
        field: &gpui::Entity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let Some(reason) = field.read(cx).rejection() else {
            return false;
        };
        field.update(cx, |input, cx| {
            input.show_rejection(reason, cx);
            input.focus.focus(window, cx);
        });
        true
    }

    pub(super) fn accepted_value(&self) -> Option<&str> {
        (!self.edit_rejected()).then(|| self.value())
    }

    pub(super) fn rejection(&self) -> Option<&'static str> {
        match self.validation_error.as_ref()? {
            FieldError::Rejected { reason, .. } => Some(reason),
            FieldError::Validation(_) => None,
        }
    }

    pub(super) fn submission_blocker(&self) -> Option<&'static str> {
        self.rejection().or_else(|| {
            self.has_pending_input()
                .then_some(i18n_key::COMMON_FINISH_THE_CURRENT_INPUT_OR_DIALOG_FIRST)
        })
    }

    pub(super) fn validation_message(&self) -> Option<&Message> {
        match self.validation_error.as_ref()? {
            FieldError::Rejected { inline, .. } => inline.as_ref(),
            FieldError::Validation(message) => Some(message),
        }
    }

    pub fn clear_validation_error(&mut self, cx: &mut Context<Self>) {
        if self.validation_error.take().is_some() {
            cx.notify();
        }
    }

    /// Mark a field whose error message is rendered by its containing form.
    pub fn set_invalid(&mut self, invalid: bool, cx: &mut Context<Self>) {
        if self.invalid != invalid {
            self.invalid = invalid;
            cx.notify();
        }
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.set_value("", cx);
    }

    /// Start a plain-text preview at its first line, with an empty selection.
    pub(super) fn read_only_preview(text: &str, cx: &mut Context<Self>) -> Self {
        let mut input = Self::new("", false, cx);
        input.set_literal(true, cx);
        input.set_value(text, cx);
        input.select_prefix(0, cx);
        input.set_read_only(true, cx);
        input
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn set_read_only(&mut self, read_only: bool, cx: &mut Context<Self>) {
        if self.read_only != read_only {
            self.menu = None;
            if read_only {
                self.interaction = selection::Interaction::Idle;
                self.history = History::default();
                self.cancel_composition();
                self.hide_password();
            }
            self.read_only = read_only;
            cx.notify();
        }
    }

    /// Embed the input in a composite control that draws its own focus border.
    pub fn set_borderless(&mut self, borderless: bool, cx: &mut Context<Self>) {
        self.borderless = borderless;
        cx.notify();
    }

    /// Use compact geometry without changing selection, focus or composition.
    pub fn set_compact(&mut self, compact: bool, cx: &mut Context<Self>) {
        self.set_size(
            if compact {
                InputSize::Compact
            } else {
                InputSize::Normal
            },
            cx,
        );
    }

    pub fn set_large(&mut self, large: bool, cx: &mut Context<Self>) {
        self.set_size(
            if large {
                InputSize::Large
            } else {
                InputSize::Normal
            },
            cx,
        );
    }

    fn set_size(&mut self, size: InputSize, cx: &mut Context<Self>) {
        if self.size != size {
            self.size = size;
            self.layout.clear();
            cx.notify();
        }
    }

    pub fn set_password_visibility_toggle(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.password_visibility_toggle = enabled && self.password;
        if !self.password_visibility_toggle {
            self.hide_password();
        }
        cx.notify();
    }

    fn hide_password(&mut self) {
        if self.password_revealed {
            self.password_revealed = false;
            self.layout.clear();
            self.reveal_cursor = true;
        }
    }

    fn password_masked(&self) -> bool {
        self.password && !self.password_revealed
    }
    pub fn set_terminal_paste(&mut self, cx: &mut Context<Self>) {
        self.set_literal(true, cx);
        self.mode = TextMode::TerminalPaste;
    }

    /// Literal data rejects unsupported control characters instead of normalizing them.
    /// Set this before assigning a value; ordinary form fields keep their existing policy.
    pub fn set_literal(&mut self, multiline: bool, cx: &mut Context<Self>) {
        if self.multiline && !multiline {
            // A single-line editor must never restore multiline snapshots.
            self.history = History::default();
        }
        self.mode = TextMode::Literal;
        self.multiline = multiline && !self.password;
        self.index_lines();
        if self.size == InputSize::Inline {
            self.size = InputSize::Normal;
        }
        self.reveal_cursor = true;
        self.scroll_y = px(0.);
        cx.notify();
    }

    /// Configure a single-line cell editor before assigning its value.
    /// Newlines and control characters are rejected without changing the original text.
    pub fn set_inline_literal(&mut self, cx: &mut Context<Self>) {
        self.set_literal(false, cx);
        self.sql = None;
        self.size = InputSize::Inline;
    }

    pub(super) fn set_local_path(&mut self, cx: &mut Context<Self>) {
        self.set_inline_literal(cx);
        self.mode = TextMode::LocalPath;
    }

    fn prepare(&self, text: &str) -> Option<Zeroizing<String>> {
        match self.mode {
            TextMode::Plain => Some(prepare_text(text, self.password)),
            TextMode::TerminalPaste if text.contains('\r') => {
                let text = normalize_line_endings(text);
                supports_literal_text(&text, true).then(|| Zeroizing::new(text))
            }
            _ => literal_text(text, self.multiline),
        }
    }

    pub fn set_scroll_container(&mut self, scroll: gpui::ScrollHandle) {
        self.scroll_container = Some(scroll);
    }

    pub(super) fn scroll_offset(&self) -> Point<Pixels> {
        point(self.scroll_x, self.scroll_y)
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }
    pub fn is_composing(&self) -> bool {
        self.marked.is_some()
    }

    pub(super) fn is_pasting(&self) -> bool {
        matches!(self.interaction, selection::Interaction::Pasting { .. })
    }

    /// Blur cancels an asynchronous paste before the new control receives the click.
    /// Clicking inside the original field can still move the caret and cancel it.
    pub(super) fn preserve_paste(
        inputs: &[gpui::Entity<Self>],
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut App,
    ) {
        if inputs.iter().any(|field| {
            let input = field.read(cx);
            input.is_pasting() && !input.bounds.is_some_and(|b| b.contains(&event.position))
        }) {
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    /// Parent lists capture navigation keys before the field sees them.
    /// Their highlighted row still belongs to the previous text at this point.
    pub(super) fn has_pending_input(&self) -> bool {
        self.is_composing() || self.is_pasting()
    }

    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor)
    }

    fn cancel_composition(&mut self) {
        if let Some(original) = self.original.take() {
            self.content = original.text;
            self.index_lines();
            self.anchor = original.anchor;
            self.cursor = original.cursor;
            self.reveal_edit_cursor();
            if let Some(editor) = &mut self.sql {
                editor.refresh(&self.content);
            }
        } else if let Some(editor) = &mut self.sql {
            editor.completion = None;
        }
        self.marked = None;
    }

    fn accepts_text(&self, window: &Window) -> bool {
        !self.read_only && window.is_window_active() && self.focus.is_focused(window)
    }

    fn blocks_ime(&self) -> bool {
        cfg!(any(windows, target_os = "linux")) && self.password
    }

    fn cancel_interaction(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        self.clipboard_keys.clear();
        self.cancel_composition();
        self.interaction = selection::Interaction::Idle;
        self.history.boundary();
        cx.notify();
    }

    fn replace(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) -> bool {
        self.apply_edit(range, text, Edit::Single, cx)
    }

    fn unsupported_text(&self) -> &'static str {
        if self.mode == TextMode::TerminalPaste {
            i18n_key::COMMON_COMMANDS_WITH_CONTROL_CHARACTERS_CANNOT_BE_INSERTED
        } else {
            i18n_key::REDIS_THIS_TEXT_CONTAINS_CONTROL_CHARACTERS_USE_ESCAPED_TEXT_TO_PRESERVE
        }
    }

    fn apply_edit(
        &mut self,
        range: Range<usize>,
        text: &str,
        edit: Edit,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.read_only {
            return false;
        }
        self.interaction = selection::Interaction::Idle;
        if text.len() > MAX_INPUT_BYTES {
            self.reject_edit(i18n_key::REDIS_TEXT_IS_LIMITED_TO_64_KIB, cx);
            return false;
        }
        let Some(text) = self.prepare(text) else {
            self.reject_edit(
                if self.size == InputSize::Inline && text.contains(['\n', '\r', '\t']) {
                    i18n_key::DATABASE_USE_THE_EXPANDED_EDITOR_FOR_MULTILINE_TEXT
                } else {
                    self.unsupported_text()
                },
                cx,
            );
            return false;
        };
        if self.content.len() - range.len() + text.len() > MAX_INPUT_BYTES {
            self.reject_edit(i18n_key::REDIS_TEXT_IS_LIMITED_TO_64_KIB, cx);
            return false;
        }
        self.commit_text(range.clone(), &text, edit, cx);
        self.reveal_cursor = true;
        let recolor_end = self.sql.as_mut().map_or(0, |editor| {
            editor.edit(
                &self.content,
                range.clone(),
                self.original.is_none().then_some(self.cursor),
            )
        });
        if self.multiline {
            self.update_lines(&range, &text, recolor_end);
        } else {
            self.layout.clear();
        }
        true
    }

    fn edit_buffer(
        &mut self,
        range: Range<usize>,
        text: &str,
        edit: Edit,
        reuse: bool,
    ) -> Option<Snapshot> {
        let len = self.content.len() - range.len() + text.len();
        if reuse && len <= self.content.capacity() {
            self.content.replace_range(range, text);
            return None;
        }
        // Leave space for a typing burst. Allocate a fresh string on growth
        // so Zeroizing still wipes the previous allocation.
        let capacity = if !self.password && matches!(edit, Edit::Typing | Edit::Preedit) {
            (len + 64).min(MAX_INPUT_BYTES)
        } else {
            len
        };
        let mut next = String::with_capacity(capacity);
        next.push_str(&self.content[..range.start]);
        next.push_str(text);
        next.push_str(&self.content[range.end..]);
        let old = std::mem::replace(&mut self.content, Zeroizing::new(next));
        (!reuse).then_some(Snapshot {
            text: old,
            anchor: self.anchor,
            cursor: self.cursor,
        })
    }

    fn commit_text(&mut self, range: Range<usize>, text: &str, edit: Edit, cx: &Context<Self>) {
        self.menu = None;
        let now = cx.background_executor().now();
        let cursor = range.start + text.len();
        // The initial composition or undo step already owns the original value.
        let reuse = !self.password
            && (self.original.is_some() || self.history.continues(edit, self.selection(), now));
        let changed = self.content[range.clone()] != *text;
        let previous = self.edit_buffer(range, text, edit, reuse);
        self.cursor = cursor;
        self.anchor = cursor;
        if edit == Edit::Preedit {
            if self.original.is_none() {
                self.original = previous;
            }
            return;
        }
        // A committed composition replaces the original selection in one step.
        let changed = self
            .original
            .as_ref()
            .map_or(changed, |original| self.content != original.text);
        let before = self.original.take().or(previous);
        // A valid replacement confirms the previous value even if it is identical.
        if !changed {
            if self.edit_rejected() {
                self.validation_error = None;
            }
            return;
        }
        self.validation_error = None;
        if !self.password {
            self.history.record(before, edit, cursor, now);
        }
    }

    fn move_cursor(&mut self, offset: usize, extend: bool, cx: &mut Context<Self>) {
        self.interaction = selection::Interaction::Idle;
        if let Some(editor) = &mut self.sql {
            editor.completion = None;
        }
        self.history.boundary();
        self.cursor = offset;
        self.reveal_cursor = true;
        if !extend {
            self.anchor = offset;
        }
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_window_active() || !self.focus.is_focused(window) {
            return;
        }
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        if self.repeats_clipboard_action(event, cx) {
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if key == "escape" && self.has_pending_input() {
            if ui::popup::command_key(event).is_some() {
                if self.is_composing() {
                    self.cancel_composition();
                }
                self.interaction = selection::Interaction::Idle;
                cx.notify();
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if self.is_composing() {
            return;
        }
        if self.is_pasting() && matches!(key, "enter" | "return" | "tab") {
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        let selected = self.selection();
        if let Some(text) = alt_gr_text(&event.keystroke) {
            // Windows must translate AltGr dead keys before committing WM_CHAR.
            // Linux supplies the character here without a later text commit.
            if event.prefer_character_input {
                return;
            }
            if self.apply_edit(selected, text, Edit::Typing, cx) {
                cx.emit(InputEvent::Changed);
                cx.notify();
            }
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        if modifiers.alt {
            return;
        }
        let command = modifiers.control || modifiers.platform;
        if self.sql_key_down(key, command, modifiers.shift, cx)
            || self.edit_shortcut(&event.keystroke, window, cx)
        {
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        let by_word = modifiers.control
            && !modifiers.platform
            && matches!(key, "left" | "right" | "backspace" | "delete");
        let submit = if command {
            self.mode != TextMode::Plain
        } else {
            !self.multiline
        };
        if key == "enter" && submit {
            // A held key can outlive the menu that consumed the initial press.
            if !self.read_only && !event.is_held && !modifiers.shift {
                cx.emit(InputEvent::Submit);
            }
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        if command && !by_word {
            match key {
                "home" => self.move_cursor(0, modifiers.shift, cx),
                "end" => self.move_cursor(self.content.len(), modifiers.shift, cx),
                _ => return,
            }
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        match key {
            "enter" if self.multiline => {
                if self.replace(selected, "\n", cx) {
                    cx.emit(InputEvent::Changed);
                    cx.notify();
                }
            }
            "up" | "down" | "pageup" | "page-up" | "pagedown" | "page-down" if self.multiline => {
                self.move_vertical(key, modifiers.shift, cx);
            }
            "left" | "right" => {
                let forward = key == "right";
                let target = if modifiers.shift || selected.is_empty() {
                    self.horizontal_offset(forward, by_word)
                } else if forward {
                    selected.end
                } else {
                    selected.start
                };
                self.move_cursor(target, modifiers.shift, cx);
            }
            "home" => {
                let start = if self.multiline {
                    line_range(&self.content, self.cursor).start
                } else {
                    0
                };
                self.move_cursor(start, modifiers.shift, cx);
            }
            "end" => {
                let end = if self.multiline {
                    line_range(&self.content, self.cursor).end
                } else {
                    self.content.len()
                };
                self.move_cursor(end, modifiers.shift, cx);
            }
            "backspace" | "delete" => {
                let edit = if !selected.is_empty() || by_word {
                    Edit::Single
                } else if key == "delete" {
                    Edit::Delete
                } else {
                    Edit::Backspace
                };
                let range = if selected.is_empty() {
                    let end = self.horizontal_offset(key == "delete", by_word);
                    self.cursor.min(end)..self.cursor.max(end)
                } else {
                    selected
                };
                if !range.is_empty() && self.apply_edit(range, "", edit, cx) {
                    cx.emit(InputEvent::Changed);
                    cx.notify();
                }
            }
            _ => return, // Printable text arrives once through EntityInputHandler.
        }
        cx.stop_propagation();
        window.prevent_default();
    }

    fn display_index(&self, byte: usize) -> usize {
        if self.password_masked() {
            self.content[..byte].graphemes(true).count() * '•'.len_utf8()
        } else {
            byte
        }
    }
    fn content_index(&self, display_byte: usize) -> usize {
        if self.password_masked() {
            self.content
                .grapheme_indices(true)
                .nth(display_byte / '•'.len_utf8())
                .map(|(byte, _)| byte)
                .unwrap_or(self.content.len())
        } else {
            let mut byte = display_byte.min(self.content.len());
            while !self.content.is_char_boundary(byte) {
                byte -= 1;
            }
            byte
        }
    }

    // Byte offsets refer to the displayed text, including any IME preedit.
    // The first line and a trailing empty line need no extra sentinel entries.
    fn index_lines(&mut self) {
        self.layout.clear();
        self.layout_style = None;
        self.line_breaks.clear();
        if self.multiline {
            self.line_breaks
                .extend(self.content.match_indices('\n').map(|(offset, _)| offset));
        }
    }

    fn update_lines(&mut self, range: &Range<usize>, inserted: &str, recolor_end: usize) {
        let first = self.line_breaks.partition_point(|&i| i < range.start);
        let tail = self.line_breaks.partition_point(|&i| i < range.end);
        let suffix = self.line_breaks.len() - tail;
        if range.len() != inserted.len() {
            for offset in &mut self.line_breaks[tail..] {
                *offset = *offset - range.len() + inserted.len();
            }
        }
        self.line_breaks.splice(
            first..tail,
            inserted.match_indices('\n').map(|(i, _)| range.start + i),
        );
        if self.layout_style.is_none() {
            return;
        }
        // The glyphs are line-relative. Move unchanged suffix lines to their
        // new offsets, except where an SQL comment or literal changed color.
        let new_tail = self.line_breaks.len() - suffix;
        self.layout.retain_mut(|line| {
            if line.row <= tail {
                return line.row < first;
            }
            line.row = line.row - tail + new_tail;
            line.range.start = line.range.start - range.len() + inserted.len();
            line.range.end = line.range.end - range.len() + inserted.len();
            line.range.start >= recolor_end
        });
    }

    fn row_range(&self, row: usize) -> Range<usize> {
        let start = if row == 0 {
            0
        } else {
            self.line_breaks[row - 1] + 1
        };
        let end = self
            .line_breaks
            .get(row)
            .copied()
            .unwrap_or(self.content.len());
        start..end
    }

    fn line_count(&self) -> usize {
        self.line_breaks.len() + 1
    }

    fn line_height(&self, bounds: Bounds<Pixels>) -> Pixels {
        if self.multiline {
            px(20.)
        } else {
            bounds.size.height.max(px(1.))
        }
    }

    fn index_at(&self, position: Point<Pixels>, unit: selection::Unit) -> usize {
        let Some(bounds) = self.bounds else {
            return self.cursor;
        };
        if self.content.is_empty() {
            return 0;
        }
        let row = if self.multiline {
            (f32::from(position.y - bounds.top() + self.scroll_y) / 20.).max(0.) as usize
        } else {
            0
        };
        let Some(line) = self.layout.iter().min_by_key(|line| line.row.abs_diff(row)) else {
            return self.cursor;
        };
        if row > line.row && line.range.end == self.content.len() {
            return self.content.len();
        }
        let x = position.x - bounds.left() + self.scroll_x;
        let index = match unit {
            selection::Unit::Caret => line.shaped.closest_index_for_x(x),
            selection::Unit::Word => line.shaped.index_for_x(x).unwrap_or(line.range.len()),
            selection::Unit::Line => 0,
        };
        let byte = if self.multiline {
            line.range.start + index.min(line.range.len())
        } else {
            self.content_index(index)
        };
        grapheme_boundary(&self.content, byte)
    }

    fn line_x(&self, line: &InputLine, index: usize) -> Pixels {
        let byte = if self.multiline {
            index.clamp(line.range.start, line.range.end) - line.range.start
        } else {
            self.display_index(index)
        };
        line.shaped.x_for_index(byte)
    }

    fn shape_row(&mut self, row: usize, window: &Window) -> InputLine {
        let empty = self.content.is_empty();
        #[cfg(test)]
        {
            self.rows_shaped += 1;
        }
        let range = self.row_range(row);
        let text: SharedString = if empty {
            tr(self.placeholder.as_ref()).to_owned().into()
        } else if self.password_masked() {
            "•".repeat(self.content.graphemes(true).count()).into()
        } else {
            self.content[range.clone()].to_owned().into()
        };
        let run = TextRun {
            len: text.len(),
            font: font(if self.multiline || self.size == InputSize::Inline {
                crate::app::ui::MONOSPACE_FONT
            } else {
                ".SystemUIFont"
            }),
            color: rgb(if empty {
                ui::colors().faint
            } else {
                ui::colors().text
            })
            .into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = if empty {
            vec![run]
        } else {
            self.sql_runs(range.clone(), &run)
        };
        let shaped = window.text_system().shape_line(
            text,
            px(if self.multiline {
                13.
            } else {
                match self.size {
                    InputSize::Inline | InputSize::Normal => 12.,
                    InputSize::Compact => 11.,
                    InputSize::Large => 14.,
                }
            }),
            &runs,
            None,
        );
        InputLine { range, row, shaped }
    }

    // Multiline rows have fixed typography and never wrap. Edits leave gaps
    // in the ordered visible rows until the next layout.
    fn layout_rows(&mut self, bounds: Bounds<Pixels>, window: &Window) {
        let height = f32::from(self.line_height(bounds));
        let first = (f32::from(self.scroll_y) / height).max(0.) as usize;
        let visible = (f32::from(bounds.size.height) / height).ceil() as usize + 1;
        let rows = first..(first + visible).min(self.line_count());
        let style =
            (!self.content.is_empty()).then(|| (ui::current_theme(), window.scale_factor()));
        if style.is_none() || self.layout_style != style {
            self.layout.clear();
        }
        self.layout_style = style;

        while self
            .layout
            .front()
            .is_some_and(|line| line.row < rows.start)
        {
            self.layout.pop_front();
        }
        while self.layout.back().is_some_and(|line| line.row >= rows.end) {
            self.layout.pop_back();
        }
        let first = self.layout.front().map_or(rows.start, |line| line.row);
        for row in (rows.start..first).rev() {
            let line = self.shape_row(row, window);
            self.layout.push_front(line);
        }
        if self.layout.len() < rows.len() {
            for (index, row) in rows.enumerate() {
                if self.layout.get(index).is_none_or(|line| line.row != row) {
                    let line = self.shape_row(row, window);
                    self.layout.insert(index, line);
                }
            }
        }
    }

    fn layout_for_input(&mut self, window: &mut Window, cx: &App) -> Option<Bounds<Pixels>> {
        let bounds = self.bounds?;
        // IME and completion popups need current glyphs and scroll offsets
        // before the next paint, even when an edit invalidated the caret row.
        if self.reveal_cursor && self.focus.is_focused(window) {
            self.layout(bounds, window, cx);
        } else {
            self.layout_rows(bounds, window);
        }
        Some(bounds)
    }

    fn layout(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &App) {
        // On resize, follow the caret only on axes where it was still visible.
        let previous = self.bounds.replace(bounds).filter(|old| {
            (old.size.height > bounds.size.height || old.size.width > bounds.size.width)
                && !self.read_only
                && self.focus.is_focused(window)
        });
        let height = self.line_height(bounds);
        let cursor_row = self
            .line_breaks
            .partition_point(|&offset| offset < self.cursor);
        let line_count = self.line_count();
        let reveal = std::mem::take(&mut self.reveal_cursor);
        // Reading elsewhere in the form is independent of the caret until
        // the user edits or moves it again.
        if reveal && self.scroll_container.is_some() && self.accepts_text(window) {
            self.reveal_field = true;
        }
        let y = height * cursor_row as f32;
        if reveal
            || previous.is_some_and(|old| {
                old.size.height > bounds.size.height
                    && y >= self.scroll_y
                    && y + height <= self.scroll_y + old.size.height
            })
        {
            self.scroll_y = self
                .scroll_y
                .min(y)
                .max(y + height - bounds.size.height)
                .max(px(0.));
        }
        let max_y = (height * line_count as f32 - bounds.size.height).max(px(0.));
        self.scroll_y = self.scroll_y.clamp(px(0.), max_y);
        let pointer = self.scroll_selection(bounds, max_y, window, cx);
        self.layout_rows(bounds, window);
        let narrowed = previous.filter(|old| old.size.width > bounds.size.width);
        if (reveal || narrowed.is_some())
            && let Some(line) = self.layout.iter().find(|line| line.row == cursor_row)
        {
            let cursor_x = self.line_x(line, self.cursor);
            if reveal
                || narrowed.is_some_and(|old| {
                    (px(0.)..old.size.width).contains(&(cursor_x - self.scroll_x))
                })
            {
                self.scroll_x = self
                    .scroll_x
                    .min(cursor_x)
                    .max(cursor_x - bounds.size.width + px(3.))
                    .max(px(0.));
            }
        }
        self.scroll_x = self.scroll_x.min(self.horizontal_scroll_limit(bounds));
        if let Some(pointer) = pointer {
            self.extend_selection(pointer);
        }
    }

    fn visible_lines(&self, bounds: Bounds<Pixels>) -> impl Iterator<Item = &InputLine> {
        let bottom = self.scroll_y + bounds.size.height;
        let height = self.line_height(bounds);
        self.layout
            .iter()
            .take_while(move |line| height * (line.row as f32) < bottom)
    }

    fn horizontal_scroll_limit(&self, bounds: Bounds<Pixels>) -> Pixels {
        if self.content.is_empty() {
            return px(0.);
        }
        let marker = if self.mode == TextMode::TerminalPaste {
            px(16.)
        } else {
            px(0.)
        };
        let width = self
            .visible_lines(bounds)
            .map(|line| line.shaped.width + marker)
            .max()
            .unwrap_or(px(0.));
        (width + px(3.) - bounds.size.width).max(px(0.))
    }

    fn scroll(&mut self, event: &gpui::ScrollEvent, cx: &mut Context<Self>) {
        let Some(bounds) = self.bounds else { return };
        let delta = event.delta.pixel_delta(px(20.));
        let x = scrolled_offset(self.scroll_x, delta.x, self.horizontal_scroll_limit(bounds));
        let y = if self.multiline {
            let lines = self.line_count();
            let limit = (px(20.) * lines as f32 - bounds.size.height).max(px(0.));
            scrolled_offset(self.scroll_y, delta.y, limit)
        } else {
            self.scroll_y
        };
        if x != self.scroll_x || y != self.scroll_y {
            self.scroll_x = x;
            self.scroll_y = y;
            self.scrolled_by_user(cx);
            cx.stop_propagation();
        }
    }

    fn scrolled_by_user(&mut self, cx: &mut Context<Self>) {
        self.reveal_cursor = false;
        if let Some(editor) = &mut self.sql {
            editor.completion = None;
        }
        cx.notify();
    }

    fn scroll_metrics(&self, axis: ui::ScrollAxis) -> ui::ScrollMetrics {
        let Some(bounds) = self.bounds.filter(|_| self.multiline) else {
            return ui::ScrollMetrics::default();
        };
        match axis {
            ui::ScrollAxis::Horizontal => ui::ScrollMetrics {
                viewport: f32::from(bounds.size.width),
                content: f32::from(bounds.size.width + self.horizontal_scroll_limit(bounds)),
                offset: f32::from(self.scroll_x),
            },
            ui::ScrollAxis::Vertical => {
                let lines = self.line_count();
                ui::ScrollMetrics {
                    viewport: f32::from(bounds.size.height),
                    content: lines as f32 * f32::from(self.line_height(bounds)),
                    offset: f32::from(self.scroll_y),
                }
            }
        }
    }

    fn render_scrollbar(&self, axis: ui::ScrollAxis, cx: &Context<Self>) -> gpui::AnyElement {
        let input = cx.entity().downgrade();
        let metrics_input = input.clone();
        ui::scrollbar(
            match axis {
                ui::ScrollAxis::Horizontal => "input-horizontal-scrollbar",
                ui::ScrollAxis::Vertical => "input-vertical-scrollbar",
            },
            axis,
            move |cx| {
                metrics_input
                    .upgrade()
                    .map(|input| input.read(cx).scroll_metrics(axis))
                    .unwrap_or_default()
            },
            move |offset, _, cx| {
                let _ = input.update(cx, |input, cx| {
                    let metrics = input.scroll_metrics(axis);
                    let offset = px(offset.clamp(0., (metrics.content - metrics.viewport).max(0.)));
                    match axis {
                        ui::ScrollAxis::Horizontal => input.scroll_x = offset,
                        ui::ScrollAxis::Vertical => input.scroll_y = offset,
                    }
                    input.scrolled_by_user(cx);
                });
            },
        )
        .into_any_element()
    }

    fn scroll_into_view(&mut self, mut bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        if !std::mem::take(&mut self.reveal_field) {
            return;
        }
        let Some(scroll) = &self.scroll_container else {
            return;
        };
        // A tall editor cannot fit in a short dialog. Reveal the line being edited.
        if self.multiline
            && self.validation_error.is_none()
            && bounds.size.height > scroll.bounds().size.height
            && let Some(line) = self
                .layout
                .iter()
                .find(|line| line.contains_caret(self.cursor))
        {
            let height = self.line_height(bounds);
            bounds.origin.y += height * line.row as f32 - self.scroll_y;
            bounds.size.height = height;
        }
        ui::reveal_bounds(scroll, bounds, self.validation_error.is_some(), window, cx);
    }

    fn paint(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let selected = self.selection();
        let height = self.line_height(bounds);
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for line in &self.layout {
                let origin = point(
                    bounds.left() - self.scroll_x,
                    bounds.top() + height * line.row as f32 - self.scroll_y,
                );
                if !selected.is_empty()
                    && selected.start <= line.range.end
                    && selected.end > line.range.start
                {
                    let left = origin.x + self.line_x(line, selected.start.max(line.range.start));
                    let mut right = origin.x + self.line_x(line, selected.end.min(line.range.end));
                    if selected.end > line.range.end {
                        right += px(8.);
                    }
                    window.paint_quad(fill(
                        Bounds::new(point(left, origin.y), size(right - left, height)),
                        rgb(ui::colors().selected),
                    ));
                }
                let _ = line
                    .shaped
                    .paint(origin, height, gpui::TextAlign::Left, None, window, cx);
                if self.mode == TextMode::TerminalPaste
                    && self.multiline
                    && self.content.as_bytes().get(line.range.end) == Some(&b'\n')
                {
                    let marker: SharedString = "↵".into();
                    let run = TextRun {
                        len: marker.len(),
                        font: font(ui::MONOSPACE_FONT),
                        color: rgb(ui::colors().muted).into(),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let marker = window
                        .text_system()
                        .shape_line(marker, px(12.), &[run], None);
                    let _ = marker.paint(
                        point(origin.x + line.shaped.width, origin.y),
                        height,
                        gpui::TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                }
                if let Some(marked) = &self.marked
                    && marked.start <= line.range.end
                    && marked.end >= line.range.start
                {
                    let left = origin.x + self.line_x(line, marked.start.max(line.range.start));
                    let right = origin.x + self.line_x(line, marked.end.min(line.range.end));
                    window.paint_quad(fill(
                        Bounds::new(
                            point(left, origin.y + height - px(2.)),
                            size(right - left, px(1.)),
                        ),
                        rgb(ui::colors().accent),
                    ));
                }
                if self.focus.is_focused(window) && line.contains_caret(self.cursor) {
                    let x = origin.x + self.line_x(line, self.cursor);
                    window.paint_quad(fill(
                        Bounds::new(point(x, origin.y), size(px(1.), height)),
                        rgb(ui::colors().accent),
                    ));
                }
            }
        });
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let host = window.window_handle().window_id();
        if self.bound_window != Some(host) {
            if self.bound_window.replace(host).is_some() {
                self.layout_style = None;
                self.hide_password();
                self.cancel_interaction(cx);
            }
            self.blur_subscription = Some(cx.on_blur(&self.focus, window, |this, _, cx| {
                this.cancel_interaction(cx);
            }));
            self.was_focused = false;
            self.activation_subscription =
                Some(cx.observe_window_activation(window, |this, window, cx| {
                    if !window.is_window_active() {
                        // Roll back locally before rejecting late XIM commits.
                        // Window deactivation does not clear the logical focus.
                        this.hide_password();
                        this.cancel_interaction(cx);
                    }
                }));
        }
        // Handle focus in the frame that paints it. A delayed focus callback
        // would undo the first wheel gesture after the dialog opens.
        let focused = self.focus.is_focused(window);
        if focused && !self.was_focused {
            self.reveal_field = true;
            self.reveal_edit_cursor();
        }
        self.was_focused = focused;
        // The eye has its own tab stop. Mask before painting the first frame
        // with focus outside the field, including when focus leaves the eye.
        if self.password_revealed && !self.focus.contains_focused(window, cx) {
            self.hide_password();
        }
        let input = cx.entity();
        let paint_input = input.clone();
        let height = if self.multiline {
            self.multiline_height
        } else {
            match self.size {
                InputSize::Inline => ui::metrics::ROW,
                InputSize::Compact => ui::metrics::CONTROL_COMPACT,
                InputSize::Normal => ui::metrics::INPUT,
                InputSize::Large => 44.,
            }
        };
        let horizontal_padding = match self.size {
            InputSize::Inline | InputSize::Compact => 7.,
            InputSize::Normal => 9.,
            InputSize::Large => 12.,
        };
        let vertical_padding = match self.size {
            InputSize::Inline | InputSize::Compact => 3.,
            InputSize::Normal => 5.,
            InputSize::Large => 10.,
        };
        let completions = self.render_sql_completions(window, cx);
        let password_focused = self.password && self.accepts_text(window);
        let caps_lock = password_focused && window.capslock().on;
        let field = div()
            .relative()
            .w_full()
            .h(px(height))
            .when(self.multiline, |d| d.flex_shrink_0())
            .min_w_0()
            .px(px(horizontal_padding))
            .when(self.password_visibility_toggle, |d| d.pr(px(42.)))
            .py(px(vertical_padding))
            .when(self.multiline, |field| {
                field
                    .pr(px(horizontal_padding + ui::SCROLLBAR_WIDTH))
                    .pb(px(5. + ui::SCROLLBAR_WIDTH))
            })
            .rounded(px(match self.size {
                InputSize::Inline => 0.,
                InputSize::Large => 6.,
                _ => ui::metrics::RADIUS,
            }))
            .border_1()
            .border_color(rgb(if self.invalid || self.validation_error.is_some() {
                crate::app::ui::colors().danger
            } else if focused {
                ui::colors().accent
            } else {
                ui::colors().border
            }))
            .when(self.borderless, |d| d.border_0().rounded_none())
            .bg(rgb(crate::app::ui::colors().input))
            .when(self.read_only && !self.multiline, |d| d.opacity(0.65))
            .cursor(CursorStyle::IBeam)
            .track_focus(&self.focus)
            .tab_index(0)
            .when(password_focused, |field| {
                field.on_modifiers_changed(cx.listener(
                    move |this, event: &gpui::ModifiersChangedEvent, _, cx| {
                        if event.capslock.on != caps_lock {
                            this.reveal_edit_cursor();
                            cx.notify();
                        }
                    },
                ))
            })
            .when(caps_lock, |field| field.flex().items_center().gap_1())
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(|this, event: &gpui::KeyUpEvent, _, _| {
                this.clipboard_keys.release(&event.keystroke.key);
            }))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::right_click))
            .on_scroll(cx.listener(|this, event, _, cx| this.scroll(event, cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    this.start_selection(event, cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_up(MouseButton::Left, cx.listener(Self::finish_selection))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::finish_selection))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        input.update(cx, |this, cx| {
                            this.layout(bounds, window, cx);
                            if this.validation_error.is_none() {
                                this.scroll_into_view(bounds, window, cx);
                            }
                        });
                    },
                    move |bounds, _, window, cx| {
                        paint_input.update(cx, |this, cx| {
                            this.capture_selection(window, cx);
                            if !this.read_only {
                                window.handle_input(
                                    &this.focus,
                                    ElementInputHandler::new(bounds, paint_input.clone()),
                                    cx,
                                );
                            }
                            this.paint(bounds, window, cx);
                        });
                    },
                )
                .size_full()
                .when(caps_lock, |canvas| canvas.flex_1().min_w_0())
                // A percentage height can collapse to zero in the SQL pane's
                // flex layout. The editor already has a fixed outer height.
                .when(self.multiline, |canvas| {
                    canvas.h(px(height
                        - vertical_padding
                        - 5.
                        - ui::SCROLLBAR_WIDTH
                        - 2.))
                }),
            )
            .when(self.multiline, |field| {
                field
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left_0()
                            .right(px(ui::SCROLLBAR_WIDTH))
                            .child(self.render_scrollbar(ui::ScrollAxis::Horizontal, cx)),
                    )
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom(px(ui::SCROLLBAR_WIDTH))
                            .left_0()
                            .right_0()
                            .child(self.render_scrollbar(ui::ScrollAxis::Vertical, cx)),
                    )
            })
            .when(caps_lock, |field| {
                field.child(
                    div()
                        .id("password-caps-lock")
                        .debug_selector(|| "password-caps-lock".into())
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .text_size(px(11.))
                        .text_color(rgb(ui::colors().warning))
                        .tooltip(ui::hint(tr(i18n_key::COMMON_CAPS_LOCK_ON)))
                        .child(tr(i18n_key::COMMON_CAPS_LOCK)),
                )
            })
            .when(self.password_visibility_toggle, |field| {
                let (icon, label) = if self.password_revealed {
                    (
                        crate::app::ui::Icon::EyeOff,
                        i18n_key::SETTINGS_HIDE_PASSWORD,
                    )
                } else {
                    (crate::app::ui::Icon::Eye, i18n_key::SETTINGS_SHOW_PASSWORD)
                };
                field.child(
                    crate::app::ui::icon_button_with_reason(
                        "password-visibility",
                        icon,
                        label,
                        self.read_only.then_some(i18n_key::COMMON_READ_ONLY),
                    )
                    .absolute()
                    .right(px(6.))
                    .top(px((height - 28.) / 2. - 1.))
                    .rounded(px(4.))
                    .focus(|style| style.bg(rgb(crate::app::ui::colors().hover)))
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(|this, event, window, cx| {
                        if this.read_only || this.is_composing() {
                            return;
                        }
                        this.password_revealed = !this.password_revealed;
                        this.layout.clear();
                        this.reveal_cursor = true;
                        if matches!(event, gpui::ClickEvent::Mouse(_)) {
                            this.focus.focus(window, cx);
                        }
                        cx.stop_propagation();
                        cx.notify();
                    })),
                )
            })
            .children(completions)
            .children(self.edit_menu(window, cx));
        if let Some(message) = self.validation_message() {
            let error_input = cx.entity();
            div()
                .relative()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(field)
                .child(
                    div()
                        .debug_selector(|| "input-validation-error".into())
                        .text_size(px(11.))
                        .text_color(rgb(crate::app::ui::colors().danger))
                        .child(message.render()),
                )
                .child(
                    canvas(
                        move |bounds, window, cx| {
                            error_input.update(cx, |this, cx| {
                                this.scroll_into_view(bounds, window, cx);
                            });
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
                .into_any_element()
        } else {
            field.into_any_element()
        }
    }
}

impl EntityInputHandler for TextInput {
    fn accepts_text_input(&self, _: &mut Window, _: &mut Context<Self>) -> bool {
        // GPUI uses this preference for Windows and Wayland IMEs. Direct typing still
        // reaches replace_text_in_range through the installed input handler.
        !self.blocks_ime()
    }

    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = from_utf16(&self.content, range);
        let mapped = to_utf16(&self.content, range.clone());
        *actual = Some(mapped.clone());
        if self.password {
            Some("•".repeat(mapped.len()))
        } else {
            Some(self.content[range].to_owned())
        }
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: to_utf16(&self.content, self.selection()),
            reversed: self.cursor < self.anchor,
        })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked
            .clone()
            .map(|range| to_utf16(&self.content, range))
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_composition();
        cx.notify();
    }
    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.accepts_text(window) {
            return;
        }
        // Win32 can finish cancelling a previous field's composition with an
        // empty replacement. It must not delete the selected password.
        if self.blocks_ime() && text.is_empty() && range.is_none() {
            return;
        }
        let explicit_range = range.is_some();
        let range = range
            .map(|range| from_utf16(&self.content, range))
            .or(self.marked.clone())
            .unwrap_or_else(|| self.selection());
        // IME cancellation replaces the preedit with empty text. Windows leaves
        // the range implicit, while Wayland and X11 send the marked range.
        if text.is_empty() && self.marked.as_ref() == Some(&range) {
            self.cancel_composition();
            cx.notify();
            return;
        }
        let edit = if self.original.is_none()
            && !explicit_range
            && text.chars().take(2).count() == 1
            && text != "\n"
        {
            Edit::Typing
        } else {
            Edit::Single
        };
        if self.apply_edit(range, text, edit, cx) {
            self.marked = None;
            cx.emit(InputEvent::Changed);
            cx.notify();
        }
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.accepts_text(window) || self.blocks_ime() {
            return;
        }
        if text.chars().any(char::is_control) {
            if self.mode != TextMode::Plain {
                self.reject_edit(self.unsupported_text(), cx);
            }
            return;
        }
        if text.is_empty() {
            self.cancel_composition();
            cx.notify();
            return;
        }
        let range = range
            .map(|range| from_utf16(&self.content, range))
            .or(self.marked.clone())
            .unwrap_or_else(|| self.selection());
        let start = range.start;
        if self.apply_edit(range, text, Edit::Preedit, cx) {
            self.marked = Some(start..start + text.len());
            if let Some(selected) = selected {
                let selected = from_utf16(text, selected);
                self.anchor = start + selected.start;
                self.cursor = start + selected.end;
            }
            cx.notify(); // Composition does not emit Changed/Submit to the form.
        }
    }
    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let bounds = self.layout_for_input(window, cx)?;
        let range = from_utf16(&self.content, range);
        let line = self
            .layout
            .iter()
            .find(|line| line.contains_caret(range.start))?;
        let left = (bounds.left() + self.line_x(line, range.start) - self.scroll_x)
            .clamp(bounds.left(), bounds.right());
        let right = (bounds.left() + self.line_x(line, range.end.min(line.range.end))
            - self.scroll_x)
            .clamp(left, bounds.right());
        let height = self.line_height(bounds);
        Some(Bounds::new(
            point(
                left,
                bounds.top() + height * line.row as f32 - self.scroll_y,
            ),
            size((right - left).max(px(1.)), height),
        ))
    }
    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        self.layout_for_input(window, cx)?;
        Some(
            self.content[..self.index_at(point, selection::Unit::Caret)]
                .encode_utf16()
                .count(),
        )
    }
}

fn scrolled_offset(current: Pixels, delta: Pixels, limit: Pixels) -> Pixels {
    if delta == px(0.) {
        current
    } else {
        (current - delta).clamp(px(0.), limit)
    }
}

pub(super) fn normalize_line_endings(text: &str) -> String {
    let mut normalized = String::with_capacity(text.len());
    let mut chunks = text.split('\r');
    normalized.push_str(chunks.next().unwrap_or_default());
    for chunk in chunks {
        normalized.push('\n');
        normalized.push_str(chunk.strip_prefix('\n').unwrap_or(chunk));
    }
    normalized
}

fn supports_literal_text(text: &str, multiline: bool) -> bool {
    !text
        .chars()
        .any(|ch| ch.is_control() && !(multiline && matches!(ch, '\n' | '\t')))
}

fn literal_text(text: &str, multiline: bool) -> Option<Zeroizing<String>> {
    supports_literal_text(text, multiline).then(|| Zeroizing::new(text.to_owned()))
}

fn line_range(text: &str, cursor: usize) -> Range<usize> {
    let start = text[..cursor].rfind('\n').map_or(0, |offset| offset + 1);
    let end = text[cursor..]
        .find('\n')
        .map_or(text.len(), |offset| cursor + offset);
    start..end
}

fn prepare_text(text: &str, password: bool) -> Zeroizing<String> {
    // Passwords are opaque values: trimming or normalizing even a newline changes the
    // credential. They remain visually single-line because only bullets are shaped.
    Zeroizing::new(if password {
        text.to_owned()
    } else {
        single_line(text)
    })
}

fn grapheme_boundary(text: &str, byte: usize) -> usize {
    if byte >= text.len() {
        return text.len();
    }
    // Search backwards from the character containing this byte, not from EOF.
    let after = text.ceil_char_boundary(byte + 1);
    GraphemeCursor::new(after, text.len(), true)
        .prev_boundary(text, 0)
        .ok()
        .flatten()
        .unwrap_or(0)
}

pub(super) fn single_line(text: &str) -> String {
    let normalized;
    let text = if text.contains('\r') {
        normalized = normalize_line_endings(text);
        normalized.as_str()
    } else {
        text
    };
    text.chars()
        .filter_map(|c| match c {
            '\n' | '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect()
}
pub(super) fn from_utf16(text: &str, range: Range<usize>) -> Range<usize> {
    fn offset(text: &str, target: usize) -> usize {
        let mut count = 0;
        for (index, ch) in text.char_indices() {
            if count >= target {
                return index;
            }
            count += ch.len_utf16();
        }
        text.len()
    }
    let start = offset(text, range.start);
    start..offset(text, range.end).max(start)
}
fn to_utf16(text: &str, range: Range<usize>) -> Range<usize> {
    text[..range.start].encode_utf16().count()..text[..range.end].encode_utf16().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn password_input_rejects_preedit_but_accepts_typing_and_paste(app: &mut gpui::TestAppContext) {
        let (input, cx) = app.add_window_view(|_, cx| TextInput::new("", true, cx));
        cx.update(|window, cx| {
            window.activate_window();
            input.read(cx).focus_handle().focus(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("abc");
        input.update_in(cx, |field, window, cx| {
            assert_eq!(field.value(), "abc");
            field.select_all(cx);
            for revealed in [false, true] {
                field.password_revealed = revealed;
                #[cfg(any(target_os = "linux", windows))]
                assert!(!EntityInputHandler::accepts_text_input(field, window, cx));
                field.replace_and_mark_text_in_range(None, "ni", None, window, cx);
                assert!(!field.is_composing());
                field.replace_text_in_range(None, "", window, cx);
                assert_eq!(field.selection(), 0..3);
                assert_eq!(field.value(), "abc");
            }
            cx.write_to_clipboard(ClipboardItem::new_string("中!😀".into()));
        });
        cx.simulate_keystrokes("ctrl-v");
        input.read_with(cx, |field, _| assert_eq!(field.value(), "中!😀"));
    }

    #[gpui::test]
    fn leaving_the_visibility_button_masks_the_password(app: &mut gpui::TestAppContext) {
        let (password, cx) = app.add_window_view(|window, cx| {
            let mut field = TextInput::new("", true, cx);
            field.set_password_visibility_toggle(true, cx);
            field.set_value("sample", cx);
            window.activate_window();
            field.focus_handle().focus(window, cx);
            field
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.focus_next(cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("space");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("space").unwrap(),
        });
        cx.run_until_parked();
        password.read_with(cx, |field, _| {
            assert_eq!(field.layout[0].shaped.text.as_ref(), "sample");
        });
        cx.update(|window, cx| window.blur(cx));
        cx.run_until_parked();
        password.read_with(cx, |field, _| {
            assert_eq!(field.layout[0].shaped.text.as_ref(), "••••••");
            assert_eq!(field.value(), "sample");
        });
    }

    #[gpui::test]
    fn caps_lock_hint_tracks_the_active_password_field(app: &mut gpui::TestAppContext) {
        let (password, cx) = app.add_window_view(|_, cx| {
            let mut field = TextInput::new("", true, cx);
            field.set_password_visibility_toggle(true, cx);
            field
        });
        cx.simulate_resize(size(px(180.), px(52.)));
        cx.update(|window, cx| {
            window.activate_window();
            password.read(cx).focus_handle().focus(window, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("password-caps-lock").is_none());
        let normal = password.read_with(cx, |field, _| field.bounds.unwrap());
        cx.simulate_input("long-password-for-a-narrow-field");
        cx.simulate_capslock_change(true);
        cx.run_until_parked();
        let hint = cx.debug_bounds("password-caps-lock").expect("Caps Lock on");
        assert!(hint.right() <= normal.right());
        password.read_with(cx, |field, _| {
            let text = field.bounds.unwrap();
            assert!(text.right() <= hint.left());
            assert_eq!(text.size.height, normal.size.height);
            let caret = field.line_x(&field.layout[0], field.cursor) - field.scroll_x;
            assert!(caret < text.size.width);
            assert!(field.password_masked());
        });
        cx.update(|window, cx| window.blur(cx));
        cx.run_until_parked();
        password.read_with(cx, |field, _| assert_eq!(field.bounds, Some(normal)));
        cx.update(|window, cx| password.read(cx).focus_handle().focus(window, cx));
        cx.run_until_parked();
        password.read_with(cx, |field, _| {
            assert!(field.bounds.unwrap().right() <= hint.left())
        });
        cx.simulate_capslock_change(false);
        cx.run_until_parked();
        password.read_with(cx, |field, _| {
            assert_eq!(field.bounds, Some(normal));
            assert_eq!(field.value(), "long-password-for-a-narrow-field");
        });
    }

    #[gpui::test]
    fn ime_follows_focus_between_tunnel_password_desktop_password_and_username(
        app: &mut gpui::TestAppContext,
    ) {
        struct Fields(Vec<gpui::Entity<TextInput>>);
        impl Render for Fields {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().flex().flex_col().children(self.0.iter().cloned())
            }
        }

        let (form, cx) = app.add_window_view(|window, cx| {
            let fields =
                [true, true, false].map(|secret| cx.new(|cx| TextInput::new("", secret, cx)));
            window.activate_window();
            fields[0].read(cx).focus_handle().focus(window, cx);
            Fields(fields.into())
        });
        let fields = form.read_with(cx, |form, _| form.0.clone());
        let check = |cx: &mut gpui::VisualTestContext, expected: [bool; 3]| {
            cx.run_until_parked();
            cx.update(|window, cx| {
                for (input, expected) in fields.iter().zip(expected) {
                    let blocked = input.update(cx, |field, cx| {
                        field.focus.is_rendered(window)
                            && field.accepts_text(window)
                            && !field.accepts_text_input(window, cx)
                    });
                    assert_eq!(blocked, expected);
                }
            });
        };
        check(cx, [true, false, false]);
        cx.update(|window, cx| fields[1].read(cx).focus_handle().focus(window, cx));
        check(cx, [false, true, false]);
        cx.deactivate_window();
        check(cx, [false; 3]);
        cx.update(|window, _| window.activate_window());
        check(cx, [false, true, false]);
        cx.update(|window, cx| fields[0].read(cx).focus_handle().focus(window, cx));
        check(cx, [true, false, false]);
        // A dismissed dialog can retain its inputs without rendering them.
        form.update_in(cx, |form, _, cx| {
            form.0.remove(0);
            cx.notify();
        });
        check(cx, [false; 3]);
        cx.deactivate_window();
        cx.update(|window, _| window.activate_window());
        check(cx, [false; 3]);
        cx.update(|window, cx| fields[2].read(cx).focus_handle().focus(window, cx));
        check(cx, [false; 3]);
        fields[2].update_in(cx, |field, window, cx| {
            assert!(EntityInputHandler::accepts_text_input(field, window, cx));
            field.replace_and_mark_text_in_range(None, "ni", None, window, cx);
            assert!(field.is_composing());
            field.replace_text_in_range(None, "你", window, cx);
            assert_eq!(field.value(), "你");
        });
    }

    #[gpui::test]
    fn read_only_text_allows_copy_and_rejects_keyboard_paste_and_ime_edits(
        app: &mut gpui::TestAppContext,
    ) {
        let source = "name=数据库\nlog_level=debug";
        let (input, cx) = app.add_window_view(|_, cx| TextInput::read_only_preview(source, cx));
        cx.update(|window, cx| {
            window.activate_window();
            input.read(cx).focus_handle().focus(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-a ctrl-c");
        cx.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some(source)
            );
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("replacement".into()));
        });
        cx.simulate_keystrokes("backspace ctrl-v enter");
        cx.simulate_input("改");
        cx.update(|_, cx| assert_eq!(input.read(cx).value(), source));
    }

    #[gpui::test]
    fn preview_keeps_the_reading_position_until_the_user_moves_the_cursor(
        app: &mut gpui::TestAppContext,
    ) {
        let (input, cx) = app.add_window_view(|_, cx| {
            let mut input = TextInput::new("", false, cx);
            input.set_literal(true, cx);
            input.set_value("example line\n".repeat(100), cx);
            input.select_prefix(7, cx);
            input.set_read_only(true, cx);
            input.set_multiline_height(190., cx);
            input
        });
        cx.update(|window, cx| {
            window.activate_window();
            input.read(cx).focus_handle().focus(window, cx);
        });
        cx.run_until_parked();
        let position = input.read_with(cx, |input, _| input.bounds.unwrap().center());
        cx.simulate_event(gpui::ScrollEvent {
            position,
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-350.))),
            ..Default::default()
        });
        cx.run_until_parked();
        let offset = input.read_with(cx, |input, _| input.scroll_y);
        assert!(offset > px(0.));
        input.update_in(cx, |input, _, cx| input.set_multiline_height(110., cx));
        cx.run_until_parked();
        input.read_with(cx, |input, _| assert_eq!(input.scroll_y, offset, "resize"));
        cx.update(|window, cx| window.blur(cx));
        cx.run_until_parked();
        cx.update(|window, cx| input.read(cx).focus_handle().focus(window, cx));
        cx.run_until_parked();
        input.read_with(cx, |input, _| {
            assert_eq!(input.scroll_y, offset, "refocus");
            assert_eq!(input.selected_text(), Some("example"));
        });
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        input.read_with(cx, |input, _| assert_eq!(input.scroll_y, px(0.)));
    }

    #[test]
    fn wheel_axes_stay_independent_and_stop_at_content_edges() {
        assert_eq!(scrolled_offset(px(25.), px(0.), px(10.)), px(25.));
        assert_eq!(scrolled_offset(px(0.), px(30.), px(100.)), px(0.));
        assert_eq!(scrolled_offset(px(100.), px(-30.), px(100.)), px(100.));
        assert_eq!(scrolled_offset(px(25.), px(-4.), px(100.)), px(29.));
        assert_eq!(scrolled_offset(px(25.), px(4.), px(100.)), px(21.));
        assert_eq!(scrolled_offset(px(0.), px(-30.), px(0.)), px(0.));
    }

    #[test]
    fn utf16_ranges_keep_surrogates_and_cjk_valid() {
        let text = "a😀中e\u{301}";
        assert_eq!(&text[from_utf16(text, 1..3)], "😀");
        assert_eq!(&text[from_utf16(text, 3..4)], "中");
        assert!(text.is_char_boundary(from_utf16(text, 2..2).start));
        assert_eq!(to_utf16(text, 1..5), 1..3);
    }
    #[test]
    fn form_paste_cannot_insert_control_sequences_or_newlines() {
        assert_eq!(single_line("a\n中\t\x1b[31m\0"), "a 中 [31m");
    }
    #[test]
    fn passwords_are_not_silently_normalized() {
        let password = " leading\t中\r\n\0trailing ";
        assert_eq!(prepare_text(password, true).as_str(), password);
        assert_eq!(prepare_text("name\nvalue", false).as_str(), "name value");
    }
    #[test]
    fn literal_editors_preserve_text_and_reject_lossy_pastes() {
        let text = "  {\"s\":\"中\\path\"}\n\tsecond line  ";
        assert_eq!(literal_text(text, true).unwrap().as_str(), text);
        assert!(literal_text(text, false).is_none());
        for control in ["a\0b", "a\rb", "a\u{85}b"] {
            assert!(literal_text(control, true).is_none());
        }
        assert_eq!(
            literal_text("  unquoted\\value  ", false).unwrap().as_str(),
            "  unquoted\\value  "
        );
    }

    #[test]
    fn inline_literal_eligibility_preserves_whitespace_and_rejects_multiline() {
        for value in ["", "  +001.2300  ", "中😀\\path", "NULL"] {
            assert!(can_edit_inline_literal(value));
            assert_eq!(literal_text(value, false).unwrap().as_str(), value);
        }
        for value in ["a\nb", "a\rb", "a\tb", "a\0b", "a\x1bb"] {
            assert!(!can_edit_inline_literal(value));
        }
        assert!(can_edit_inline_literal(&"x".repeat(MAX_INPUT_BYTES)));
        assert!(!can_edit_inline_literal(&"x".repeat(MAX_INPUT_BYTES + 1)));
        assert!(can_edit_literal("a\nb"));
    }

    #[test]
    fn multiline_navigation_keeps_graphemes_and_line_edges() {
        let vertical_offset = |text: &str, cursor, down| {
            selection::Interaction::Idle
                .vertical_offset(text, cursor, down, 1)
                .0
        };
        let text = "a😀中\ne\u{301}z\n\nlast";
        let second = text.find('e').unwrap();
        assert_eq!(vertical_offset(text, 5, true), second + "e\u{301}z".len());
        assert_eq!(vertical_offset(text, second, false), 0);
        assert_eq!(line_range(text, second), second..second + "e\u{301}z".len());
        assert_eq!(line_range("first\n", 6), 6..6);
        assert_eq!(vertical_offset("first\n", 6, false), 0);
        assert_eq!(vertical_offset("first\n", 6, true), 6);
    }

    #[test]
    fn pointer_selection_cannot_split_a_grapheme() {
        let text = "e\u{301}😀x";
        assert_eq!(grapheme_boundary(text, 1), 0);
        assert_eq!(grapheme_boundary(text, 3), 3);
        assert_eq!(grapheme_boundary(text, 7), 7);
        assert_eq!(grapheme_boundary(text, usize::MAX), text.len());
    }
}
