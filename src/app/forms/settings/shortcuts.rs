use super::{InputEvent, SettingsForm, SettingsSection, TextInput, section_heading, setting_row};
use crate::app::ui::{self, ButtonStyle, Icon};
use gpui::{
    App, Context, Div, Entity, FocusHandle, KeyDownEvent, Modifiers, Subscription, Window, div,
    prelude::*, px, rgb,
};
use rustterm::config::{ShortcutAction, ShortcutChord, Shortcuts};
use rustterm::i18n::{messages as key, tr};

#[derive(Default)]
enum Edit {
    #[default]
    Idle,
    Recording(ShortcutAction),
    Conflict {
        action: ShortcutAction,
        proposed: Box<Shortcuts>,
        owner: ShortcutAction,
    },
}

pub(super) struct ShortcutEditor {
    edit: Edit,
    pub(super) filter: Entity<TextInput>,
    _filter_changes: Subscription,
    _activation: Subscription,
    buttons: [FocusHandle; ShortcutAction::ALL.len()],
    cancel_conflict: FocusHandle,
    // Consumed on render, even if updating the binding also clears the filter.
    reveal: Option<ShortcutAction>,
    notice: Option<String>,
}

impl ShortcutEditor {
    fn can_clear_filter(&self, cx: &App) -> bool {
        let filter = self.filter.read(cx);
        !filter.value().is_empty() || filter.edit_rejected()
    }

    fn query(&self, cx: &App) -> String {
        self.filter.read(cx).value().trim().to_lowercase()
    }

    pub(super) fn new(window: &mut Window, cx: &mut Context<SettingsForm>) -> Self {
        let filter = cx.new(|cx| TextInput::new(key::SETTINGS_SHORTCUT_SEARCH, false, cx));
        let changes = cx.subscribe(&filter, |this, _, event, cx| {
            if matches!(event, InputEvent::Changed | InputEvent::Rejected(_)) {
                this.shortcut_editor.cancel();
                this.scroll_handle().set_offset(Default::default());
                cx.notify();
            }
        });
        Self {
            filter,
            _filter_changes: changes,
            _activation: cx.observe_window_activation(window, |form, window, cx| {
                if !window.is_window_active()
                    && matches!(form.shortcut_editor.edit, Edit::Recording(_))
                {
                    form.shortcut_editor.cancel();
                    cx.notify();
                }
            }),
            edit: Edit::Idle,
            buttons: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            cancel_conflict: cx.focus_handle().tab_stop(true),
            reveal: None,
            notice: None,
        }
    }
    pub(super) fn cancel(&mut self) {
        self.edit = Edit::Idle;
        self.notice = None;
    }

    fn focus_action(&mut self, action: ShortcutAction, window: &mut Window, cx: &mut App) {
        self.buttons[action as usize].focus(window, cx);
        self.reveal = Some(action);
    }
}

impl SettingsForm {
    fn choose_shortcut(
        &mut self,
        action: ShortcutAction,
        chord: ShortcutChord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shortcut_editor.cancel();
        if let Some(label) = chord.reserved_action() {
            self.shortcut_editor.notice = Some(rustterm::trf!(
                key::SETTINGS_SHORTCUT_FIXED,
                shortcut = chord.label(),
                action = tr(label)
            ));
            self.shortcut_editor.edit = Edit::Recording(action);
        } else if let Some(owner) = self.values.shortcuts.owner(&chord)
            && owner != action
        {
            let mut proposed = Box::new(self.values.shortcuts.clone());
            proposed.assign(action, Some(chord));
            self.shortcut_editor.edit = Edit::Conflict {
                action,
                owner,
                proposed,
            };
            self.shortcut_editor.cancel_conflict.focus(window, cx);
        } else {
            self.values.shortcuts.assign(action, Some(chord));
            self.reveal_binding(action, cx);
        }
        self.shortcut_editor.reveal = Some(action);
        cx.notify();
    }

    fn resolve_conflict(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Edit::Conflict {
            action, proposed, ..
        } = std::mem::take(&mut self.shortcut_editor.edit)
        else {
            return;
        };
        if replace {
            self.values.shortcuts = *proposed;
            self.reveal_binding(action, cx);
        }
        self.shortcut_editor.focus_action(action, window, cx);
        cx.notify();
    }

    fn reveal_binding(&mut self, action: ShortcutAction, cx: &mut Context<Self>) {
        let query = self.shortcut_editor.query(cx);
        if !matches_shortcut(
            &query,
            key::SETTINGS_SHORTCUT_CUSTOMIZABLE,
            action.label(),
            binding_label(&self.values.shortcuts, action),
        ) {
            self.shortcut_editor
                .filter
                .update(cx, |input, cx| input.replace_value("", cx));
        }
    }

    pub fn record_shortcut(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.section != SettingsSection::Shortcuts {
            return false;
        }
        let stroke = &event.keystroke;
        let filter = self.shortcut_editor.filter.read(cx);
        if filter.has_pending_input() {
            return false;
        }
        let searching = filter.focus_handle().is_focused(window);
        let filtered = self.shortcut_editor.can_clear_filter(cx);
        let tab = stroke.key == "tab"
            && (!stroke.modifiers.modified() || stroke.modifiers == Modifiers::shift());
        if let Edit::Recording(action) = self.shortcut_editor.edit
            && (tab || !self.shortcut_editor.buttons[action as usize].is_focused(window))
        {
            self.shortcut_editor.cancel();
            cx.notify();
        }
        if searching {
            // Enter in a reference search must not submit settings.
            if matches!(stroke.key.as_str(), "enter" | "return") {
                return true;
            }
            if !stroke.modifiers.modified()
                && ui::prompt::page_body(&self.scroll_handle(), &stroke.key)
            {
                cx.notify();
                return true;
            }
        }
        if stroke.key == "escape" && !stroke.modifiers.modified() {
            if event.is_held {
                return true;
            }
            match self.shortcut_editor.edit {
                Edit::Conflict { .. } => self.resolve_conflict(false, window, cx),
                Edit::Recording(_) => {
                    self.shortcut_editor.cancel();
                    cx.notify();
                }
                Edit::Idle if filtered => self.reset_shortcut_search(window, cx),
                Edit::Idle => return false,
            }
            return true;
        }
        if matches!(self.shortcut_editor.edit, Edit::Idle)
            && stroke.key == "f"
            && stroke.modifiers == Modifiers::control()
        {
            self.shortcut_editor.filter.update(cx, |input, cx| {
                input.focus_handle().focus(window, cx);
                input.select_all(cx);
            });
            return true;
        }
        let Edit::Recording(action) = self.shortcut_editor.edit else {
            return false;
        };
        if event.is_held {
            return true;
        }
        if let Some(chord) = crate::app::interaction::capture_shortcut(stroke) {
            self.choose_shortcut(action, chord, window, cx);
        } else {
            self.shortcut_editor.notice = Some(tr(key::SETTINGS_SHORTCUT_UNSUPPORTED).to_owned());
            self.shortcut_editor.reveal = Some(action);
            cx.notify();
        }
        true
    }

    fn reset_shortcut_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcut_editor.filter.update(cx, |input, cx| {
            if !input.has_pending_input() {
                input.choose_value("", window, cx);
            }
        });
    }

    pub(super) fn shortcut_filter(&self, cx: &Context<Self>) -> Div {
        let filter = &self.shortcut_editor.filter;
        div()
            .debug_selector(|| "shortcut-filter".into())
            .min_w_0()
            .flex_1()
            .flex()
            .items_center()
            .gap_1()
            .text_size(px(ui::metrics::BODY))
            .font_weight(gpui::FontWeight::NORMAL)
            .child(div().min_w_0().flex_1().child(filter.clone()))
            .when(self.shortcut_editor.can_clear_filter(cx), |row| {
                row.child(
                    ui::icon_button(
                        "shortcut-clear-filter",
                        Icon::Close,
                        key::WORKSPACE_CLEAR_FILTER,
                    )
                    .debug_selector(|| "shortcut-clear-filter".into())
                    .map(ui::preserve_input_focus)
                    .on_click(
                        cx.listener(|this, _, window, cx| this.reset_shortcut_search(window, cx)),
                    ),
                )
            })
    }

    pub(super) fn shortcuts_page(&mut self, window: &Window, cx: &mut Context<Self>) -> Div {
        let reveal = self.shortcut_editor.reveal.take();
        let mut page = div().flex().flex_col().gap_2().child(
            div()
                .pb_2()
                .text_color(rgb(ui::colors().muted))
                .child(tr(key::SETTINGS_SHORTCUT_HINT)),
        );
        let query = self.shortcut_editor.query(cx);
        let mut any = false;
        for action in ShortcutAction::ALL {
            let binding = binding_label(&self.values.shortcuts, action);
            if !matches_shortcut(
                &query,
                key::SETTINGS_SHORTCUT_CUSTOMIZABLE,
                action.label(),
                binding,
            ) {
                continue;
            }
            if !any {
                page = page.child(section_heading(key::SETTINGS_SHORTCUT_CUSTOMIZABLE));
                any = true;
            }
            let handle = &self.shortcut_editor.buttons[action as usize];
            let recording = matches!(self.shortcut_editor.edit, Edit::Recording(a) if a == action)
                && handle.is_focused(window);
            let row = setting_row(
                action.label(),
                None,
                self.shortcut_controls(action, recording, cx),
            );
            let detail = match &self.shortcut_editor.edit {
                Edit::Conflict {
                    action: target,
                    proposed,
                    owner,
                } if *target == action => {
                    Some(self.shortcut_conflict(action, *owner, proposed, cx))
                }
                _ if recording => self.shortcut_editor.notice.as_ref().map(|msg| {
                    div()
                        .text_color(rgb(ui::colors().warning))
                        .child(msg.clone())
                }),
                _ => None,
            };
            let mut binding = self.focus_row(action.label(), row);
            binding.reveal = reveal == Some(action) && detail.is_none();
            page = page.child(binding);
            if let Some(detail) = detail {
                let mut detail = self.focus_row("shortcut-detail", detail);
                detail.reveal = reveal == Some(action);
                page = page.child(detail);
            }
        }
        for (title, items) in shortcut_groups() {
            let mut shown = false;
            for &(label, binding) in items {
                let binding = tr(binding);
                if !matches_shortcut(&query, title, label, binding) {
                    continue;
                }
                if !shown {
                    page = page.child(section_heading(title));
                    shown = true;
                    any = true;
                }
                page = page.child(reference_row(label, binding));
            }
            if shown && title == key::TERMINAL_SHELL_SHORTCUTS {
                page = page.child(
                    div()
                        .text_color(rgb(ui::colors().muted))
                        .child(tr(key::TERMINAL_SHELL_SHORTCUTS_NOTE)),
                );
            }
        }
        page.when(!any, |page| {
            page.child(ui::empty_state(
                Icon::Search,
                tr(key::SETTINGS_SHORTCUT_EMPTY),
            ))
        })
        .capture_any_mouse_down(cx.listener(
            |this, event: &gpui::MouseDownEvent, window, cx| {
                if event.button == gpui::MouseButton::Left
                    && this.shortcut_editor.filter.read(cx).has_pending_input()
                {
                    window.prevent_default();
                    cx.stop_propagation();
                }
            },
        ))
    }

    fn shortcut_controls(
        &self,
        action: ShortcutAction,
        recording: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let binding = self.values.shortcuts.binding(action);
        let handle = &self.shortcut_editor.buttons[action as usize];
        let label = if recording {
            tr(key::SETTINGS_SHORTCUT_RECORD)
        } else {
            binding_label(&self.values.shortcuts, action)
        };
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                ui::text_button_control(
                    ("shortcut-record", action as usize),
                    label.to_owned(),
                    ButtonStyle::Neutral,
                    true,
                )
                .track_focus(handle)
                .debug_selector(move || format!("shortcut-record-{action:?}"))
                .min_w(px(112.))
                .when(recording, |b| b.border_color(rgb(ui::colors().accent)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.shortcut_editor.cancel();
                    this.shortcut_editor.edit = Edit::Recording(action);
                    this.shortcut_editor.focus_action(action, window, cx);
                    cx.notify();
                })),
            )
            .child(
                ui::icon_button_with_reason(
                    ("shortcut-clear", action as usize),
                    Icon::Close,
                    key::SETTINGS_SHORTCUT_CLEAR,
                    binding.is_none().then_some(key::SETTINGS_NO_SHORTCUT),
                )
                .debug_selector(move || format!("shortcut-clear-{action:?}"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.shortcut_editor.cancel();
                    this.values.shortcuts.assign(action, None);
                    this.reveal_binding(action, cx);
                    this.shortcut_editor.focus_action(action, window, cx);
                    cx.notify();
                })),
            )
            .child(
                ui::icon_button_with_reason(
                    ("shortcut-default", action as usize),
                    Icon::Refresh,
                    key::SETTINGS_SHORTCUT_DEFAULT,
                    (binding == Some(&action.default_binding()))
                        .then_some(key::SETTINGS_ALREADY_DEFAULT),
                )
                .debug_selector(move || format!("shortcut-default-{action:?}"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.shortcut_editor.buttons[action as usize].focus(window, cx);
                    this.choose_shortcut(action, action.default_binding(), window, cx)
                })),
            )
    }

    fn shortcut_conflict(
        &self,
        target: ShortcutAction,
        owner: ShortcutAction,
        proposed: &Shortcuts,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = ui::colors();
        let cancel = ui::text_button("shortcut-cancel", key::COMMON_CANCEL, ButtonStyle::Neutral)
            .debug_selector(|| "shortcut-cancel".into())
            .track_focus(&self.shortcut_editor.cancel_conflict)
            .on_click(cx.listener(|this, _, window, cx| this.resolve_conflict(false, window, cx)));
        let replace = ui::text_button(
            "shortcut-replace",
            key::SETTINGS_SHORTCUT_REPLACE,
            ButtonStyle::Primary,
        )
        .debug_selector(|| "shortcut-replace".into())
        .on_click(cx.listener(|this, _, window, cx| this.resolve_conflict(true, window, cx)));
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded(px(4.))
            .bg(rgb(colors.input))
            .child(
                div()
                    .text_color(rgb(colors.warning))
                    .child(tr(key::SETTINGS_SHORTCUT_CONFLICT)),
            )
            .children([target, owner].map(|action| {
                let unassigned = proposed.binding(action).is_none();
                div()
                    .debug_selector(move || {
                        if unassigned {
                            "shortcut-preview-unassigned".into()
                        } else {
                            "shortcut-preview-assigned".into()
                        }
                    })
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .justify_between()
                    .child(tr(action.label()))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                div().text_color(rgb(colors.muted)).child(
                                    binding_label(&self.values.shortcuts, action).to_owned(),
                                ),
                            )
                            .child("→")
                            .child(
                                div()
                                    .when(unassigned, |label| label.text_color(rgb(colors.warning)))
                                    .child(binding_label(proposed, action).to_owned()),
                            ),
                    )
            }))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(cancel)
                    .child(replace),
            )
    }
}

type ReferenceGroup = (&'static str, &'static [(&'static str, &'static str)]);

fn shortcut_groups() -> [ReferenceGroup; 4] {
    [
        (key::SETTINGS_SHORTCUT_WORKSPACE, ShortcutChord::WORKSPACE),
        (key::CONNECTIONS_TERMINAL, ShortcutChord::TERMINAL),
        (
            key::RDP_RDP_KEYBOARD_SHORTCUTS,
            crate::app::rdp_view::DESKTOP_SHORTCUTS,
        ),
        (
            key::TERMINAL_SHELL_SHORTCUTS,
            &[
                (key::TERMINAL_SHELL_SEARCH_HISTORY, "Ctrl+R"),
                (key::TERMINAL_SHELL_KILL_TO_START, "Ctrl+U"),
                (key::TERMINAL_SHELL_KILL_TO_END, "Ctrl+K"),
                (key::TERMINAL_SHELL_YANK, "Ctrl+Y"),
                (key::TERMINAL_SHELL_LINE_START_END, "Ctrl+A / Ctrl+E"),
            ],
        ),
    ]
}

fn matches_shortcut(query: &str, group: &str, label: &str, binding: &str) -> bool {
    query.is_empty()
        || crate::app::interaction::matches_shortcut(
            query,
            &format!("{} {}", tr(group), tr(label)),
            binding,
        )
}

fn reference_row(label: &'static str, binding: &'static str) -> Div {
    div()
        .debug_selector(move || format!("shortcut-{binding}"))
        .flex()
        .items_center()
        .min_h(px(32.))
        .gap_3()
        .pb_1()
        .border_b_1()
        .border_color(rgb(ui::colors().border))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .whitespace_normal()
                .child(tr(label)),
        )
        .child(
            div()
                .flex_shrink_0()
                .px_2()
                .py_1()
                .rounded(px(ui::metrics::RADIUS))
                .bg(rgb(ui::colors().input))
                .child(binding),
        )
}

fn binding_label(shortcuts: &Shortcuts, action: ShortcutAction) -> &str {
    shortcuts
        .binding(action)
        .map_or(tr(key::SETTINGS_SHORTCUT_UNASSIGNED), ShortcutChord::label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::updates::Updates;
    use gpui::Focusable;
    use rustterm::config::{AppLockConfig, Settings};

    fn shortcut_page(
        app: &mut gpui::TestAppContext,
    ) -> (Entity<SettingsForm>, &mut gpui::VisualTestContext) {
        let (form, cx) = app.add_window_view(|window, cx| {
            let settings = Settings {
                check_updates: false,
                ..Settings::default()
            };
            let updates = cx.new(|cx| Updates::new(&settings, cx));
            let mut form =
                SettingsForm::new(&settings, &AppLockConfig::default(), updates, window, cx);
            window.activate_window();
            form.select_section(SettingsSection::Shortcuts, window, cx);
            form.focus_handle(cx).focus(window, cx);
            form
        });
        cx.run_until_parked();
        (form, cx)
    }

    fn click(cx: &mut gpui::VisualTestContext, selector: &'static str) {
        let target = cx.debug_bounds(selector).expect(selector);
        cx.simulate_click(target.center(), Default::default());
        cx.run_until_parked();
    }

    fn shortcut_dialog(
        app: &mut gpui::TestAppContext,
    ) -> (tempfile::TempDir, gpui::VisualTestContext) {
        let (directory, _owner, mut cx) =
            crate::app::workspace::test_support::workspace(app, Default::default());
        cx.simulate_resize(gpui::size(px(1050.), px(800.)));
        cx.update(|window, _| window.activate_window());
        cx.simulate_keystrokes("ctrl-,");
        cx.run_until_parked();
        click(&mut cx, key::SETTINGS_SHORTCUTS);
        (directory, cx)
    }

    #[gpui::test]
    fn switching_windows_stops_recording_without_losing_the_shortcut_filter(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, ref mut cx) = shortcut_dialog(app);
        cx.simulate_keystrokes("ctrl-f");
        cx.simulate_input("ctrl shift p");
        click(cx, "shortcut-record-Palette");
        crate::app::switch_windows(cx);
        assert!(cx.debug_bounds("shortcut-record-QuickOpen").is_none());
        cx.simulate_keystrokes("ctrl-f");
        cx.simulate_input("ctrl shift b");
        assert!(cx.debug_bounds("shortcut-record-Sidebar").is_some());
        assert!(cx.debug_bounds("shortcut-record-Palette").is_none());
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("ctrl shift p");
        assert!(cx.debug_bounds("shortcut-record-Palette").is_some());
    }

    #[gpui::test]
    fn a_shortcut_button_press_cannot_survive_a_window_switch(app: &mut gpui::TestAppContext) {
        let (_dir, ref mut cx) = shortcut_dialog(app);
        crate::app::interrupt_click(cx, "shortcut-clear-Sidebar");
        assert!(cx.debug_bounds("settings-save").is_none());
        click(cx, "shortcut-clear-Sidebar");
        assert!(cx.debug_bounds("settings-save").is_some());
    }

    #[gpui::test]
    fn shortcut_keyboard_tab_leaves_recording_and_returns_to_typing(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, ref mut cx) = shortcut_dialog(app);
        for key in ["tab", "shift-tab"] {
            click(cx, "shortcut-record-QuickOpen");
            let start = cx.update(|window, cx| window.focused(cx).unwrap());
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
            cx.update(|window, _| assert!(!start.is_focused(window), "{key} trapped focus"));
        }
        cx.simulate_input("ctrl shift p");
        assert!(cx.debug_bounds("shortcut-record-Palette").is_some());
        assert!(cx.debug_bounds("shortcut-record-QuickOpen").is_none());
    }

    #[gpui::test]
    fn shortcut_clear_preserves_composition(app: &mut gpui::TestAppContext) {
        use gpui::EntityInputHandler;
        let (form, cx) = shortcut_page(app);
        let filter = form.read_with(cx, |form, _| form.shortcut_editor.filter.clone());
        cx.simulate_input("ctrl shift ");
        filter.update_in(cx, |input, window, cx| {
            input.replace_and_mark_text_in_range(None, "p", None, window, cx)
        });
        cx.run_until_parked();
        click(cx, "shortcut-clear-filter");
        cx.update(|window, cx| {
            let input = filter.read(cx);
            assert!(input.focus_handle().is_focused(window));
            assert!(input.is_composing());
        });
        filter.update_in(cx, |input, window, cx| {
            input.replace_text_in_range(None, "p", window, cx)
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("shortcut-record-Palette").is_some());
        assert!(cx.debug_bounds("shortcut-record-Sidebar").is_none());
    }

    #[gpui::test]
    fn recording_a_filtered_binding_keeps_the_new_key_above_the_footer(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, ref mut cx) = shortcut_dialog(app);
        cx.simulate_resize(gpui::size(px(1050.), px(425.)));
        cx.simulate_keystrokes("ctrl-f");
        cx.simulate_input("ctrl shift b");
        click(cx, "shortcut-record-Sidebar");
        cx.simulate_keystrokes("ctrl-shift-o");
        cx.run_until_parked();
        let binding = cx.debug_bounds("shortcut-record-Sidebar").unwrap();
        assert!(binding.bottom() < cx.debug_bounds("settings-save").unwrap().top());
    }

    #[gpui::test]
    fn undo_restores_the_search_cleared_by_a_binding_change(app: &mut gpui::TestAppContext) {
        let (_dir, ref mut cx) = shortcut_dialog(app);
        cx.simulate_keystrokes("ctrl-f");
        cx.simulate_input("ctrl shift");
        click(cx, "shortcut-clear-Sidebar");
        assert!(cx.debug_bounds("shortcut-Ctrl+R").is_some());
        cx.simulate_keystrokes("ctrl-f ctrl-z");
        assert!(cx.debug_bounds("shortcut-Ctrl+R").is_none());
        assert!(cx.debug_bounds("shortcut-record-QuickOpen").is_some());
        assert!(cx.debug_bounds("shortcut-record-Sidebar").is_none());
        assert!(cx.debug_bounds("settings-save").is_some());
    }

    #[gpui::test]
    fn shortcut_clear_can_be_undone(app: &mut gpui::TestAppContext) {
        let (_dir, ref mut cx) = shortcut_dialog(app);
        cx.simulate_keystrokes("ctrl-f");
        cx.simulate_input("ctrl shift p");
        for mouse in [true, false] {
            if mouse {
                click(cx, "shortcut-clear-filter");
            } else {
                cx.simulate_keystrokes("escape");
            }
            assert!(cx.debug_bounds("shortcut-record-Sidebar").is_some());
            cx.simulate_keystrokes("ctrl-z");
            assert!(cx.debug_bounds("shortcut-record-Palette").is_some());
            assert!(cx.debug_bounds("shortcut-record-Sidebar").is_none());
        }
    }

    #[gpui::test]
    fn rejected_shortcut_search_can_be_cleared_without_dismissing_settings(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, ref mut cx) = shortcut_dialog(app);
        click(cx, "shortcut-filter");
        for mouse in [false, true] {
            crate::app::text_input::paste_oversized_text(cx);
            assert!(cx.debug_bounds("input-validation-error").is_some());
            if mouse {
                click(cx, "shortcut-clear-filter");
            } else {
                cx.simulate_keystrokes("escape");
            }
            assert!(cx.debug_bounds("shortcut-filter").is_some());
            assert!(cx.debug_bounds("input-validation-error").is_none());
        }
        cx.simulate_input("ctrl shift p");
        assert!(cx.debug_bounds("shortcut-record-Palette").is_some());
        assert!(cx.debug_bounds("shortcut-record-Sidebar").is_none());
    }

    #[gpui::test]
    fn shortcut_keyboard_escape_cancels_recording_then_search_then_dialog(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, ref mut cx) = shortcut_dialog(app);
        click(cx, "shortcut-filter");
        cx.simulate_input("ctrl shift p");
        click(cx, "shortcut-record-Palette");
        cx.simulate_keystrokes("escape");
        assert!(cx.debug_bounds("shortcut-record-Palette").is_some());
        assert!(cx.debug_bounds("shortcut-record-QuickOpen").is_none());
        cx.simulate_keystrokes("escape");
        assert!(cx.debug_bounds("shortcut-record-QuickOpen").is_some());
        cx.simulate_input("ctrl shift b");
        assert!(cx.debug_bounds("shortcut-record-Sidebar").is_some());
        assert!(cx.debug_bounds("shortcut-record-Palette").is_none());
        cx.simulate_keystrokes("escape escape");
        assert!(cx.debug_bounds("settings-dialog").is_none());
    }

    #[gpui::test]
    fn shortcut_keyboard_find_selects_the_query_but_remains_recordable(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, ref mut cx) = shortcut_dialog(app);
        click(cx, "shortcut-filter");
        cx.simulate_input("ctrl shift p");
        click(cx, key::SETTINGS_SHORTCUTS);
        cx.simulate_keystrokes("ctrl-f");
        cx.simulate_input("ctrl shift b");
        assert!(cx.debug_bounds("shortcut-record-Sidebar").is_some());
        assert!(cx.debug_bounds("shortcut-record-Palette").is_none());
        click(cx, "shortcut-record-Sidebar");
        cx.simulate_keystrokes("ctrl-f");
        click(cx, "shortcut-filter");
        cx.simulate_input("ctrl+f");
        assert!(cx.debug_bounds("shortcut-record-Sidebar").is_some());
        assert!(cx.debug_bounds("shortcut-record-Palette").is_none());
    }

    #[gpui::test]
    fn shortcut_filter_pages_reference_results_without_losing_the_selection(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, ref mut cx) = shortcut_dialog(app);
        cx.simulate_keystrokes("ctrl-f");
        cx.simulate_input("ctrl");
        let filter = cx.debug_bounds("shortcut-filter").unwrap();
        let first = cx.debug_bounds("shortcut-record-Palette").unwrap();
        cx.simulate_keystrokes("ctrl-a pagedown pagedown pagedown pagedown");
        cx.run_until_parked();
        let shell = cx.debug_bounds("shortcut-Ctrl+R").unwrap();
        assert!(ui::fully_visible(
            shell,
            cx.debug_bounds("settings-dialog").unwrap()
        ));
        assert_eq!(cx.debug_bounds("shortcut-filter"), Some(filter));
        cx.simulate_keystrokes("pageup pageup pageup pageup");
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("shortcut-record-Palette"), Some(first));

        cx.simulate_keystrokes("pagedown");
        cx.simulate_input("ctrl shift b");
        assert!(cx.debug_bounds("shortcut-record-Palette").is_none());
        click(cx, "shortcut-record-Sidebar");
        cx.simulate_keystrokes("alt-pagedown");
        click(cx, "shortcut-filter");
        cx.simulate_input("alt+pagedown");
        assert!(cx.debug_bounds("shortcut-record-Sidebar").is_some());
        assert!(cx.debug_bounds("shortcut-record-Palette").is_none());
    }

    #[gpui::test]
    fn shortcut_keyboard_tab_reveals_the_binding_after_scrolling(app: &mut gpui::TestAppContext) {
        let (form, cx) = shortcut_page(app);
        cx.simulate_resize(gpui::size(px(850.), px(360.)));
        let scroll = form.read_with(cx, |form, _| form.scroll_handle());
        cx.update(|window, _| {
            scroll.scroll_to_bottom();
            window.refresh();
        });
        cx.run_until_parked();
        assert!(scroll.offset().y < px(-100.));
        cx.update(|window, cx| window.focus_next(cx));
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(
                form.read(cx).shortcut_editor.buttons[ShortcutAction::QuickOpen as usize]
                    .is_focused(window)
            )
        });
        let target = cx.debug_bounds("shortcut-record-QuickOpen").unwrap();
        assert!(
            ui::fully_visible(target, scroll.bounds()),
            "{target:?} outside {:?}",
            scroll.bounds()
        );
    }

    #[test]
    fn shortcut_search_combines_visible_labels_with_a_single_binding() {
        let group = key::TERMINAL_SHELL_SHORTCUTS;
        let label = key::TERMINAL_SHELL_SEARCH_HISTORY;
        let heading = tr(group).to_lowercase();
        for query in [
            format!("{heading} ctrl+r"),
            format!("ctrl r {heading}"),
            format!("{} ctrl + r", tr(label).to_lowercase()),
        ] {
            assert!(matches_shortcut(&query, group, label, "Ctrl+R"), "{query}");
            assert!(!matches_shortcut(
                &query,
                group,
                key::TERMINAL_SHELL_KILL_TO_START,
                "Ctrl+U"
            ));
        }
        assert!(!matches_shortcut(
            "ctrl+a ctrl+e",
            group,
            key::TERMINAL_SHELL_LINE_START_END,
            "Ctrl+A / Ctrl+E"
        ));
    }

    #[test]
    fn shortcut_search_accepts_the_displayed_mouse_binding_and_plus_key() {
        let wheel = tr(key::TERMINAL_ZOOM_WHEEL);
        assert!(matches_shortcut(
            &wheel.to_lowercase(),
            key::CONNECTIONS_TERMINAL,
            key::TERMINAL_ZOOM_FONT,
            wheel
        ));
        assert!(matches_shortcut(
            "ctrl + +",
            key::CONNECTIONS_TERMINAL,
            key::WORKSPACE_INCREASE_DECREASE_RESET_FONT_SIZE,
            "Ctrl++ / Ctrl+- / Ctrl+0"
        ));
    }

    #[test]
    fn shortcut_search_understands_spaced_combinations_and_alternate_terminal_bindings() {
        let finds = |q: &str| {
            shortcut_groups().into_iter().any(|(group, items)| {
                items
                    .iter()
                    .any(|&(action, keys)| matches_shortcut(q, group, action, keys))
            })
        };
        for query in [
            "ctrl + shift + r",
            "ctrl insert",
            "shift+insert",
            "shift+pageup",
            "shift+end",
        ] {
            assert!(finds(query), "{query}");
        }
        assert!(!finds("ctrl shift f23"));
        for query in ["shift+f1", "shift f1", "f1"] {
            assert!(!finds(query), "{query} also matched F10");
        }
        assert!(finds("f10"));
    }

    #[gpui::test]
    fn shortcut_search_distinguishes_a_key_from_a_longer_key_name(app: &mut gpui::TestAppContext) {
        let (_form, cx) = shortcut_page(app);
        for (query, target, other) in [
            (
                "Ctrl+Shift+S",
                "shortcut-Ctrl+Shift+S",
                "shortcut-record-QuickOpen",
            ),
            (
                "ctrl + shift + t",
                "shortcut-Ctrl+Shift+T",
                "shortcut-Ctrl+Shift+Tab",
            ),
            (
                "ctrl+shift+sp",
                "shortcut-record-QuickOpen",
                "shortcut-Ctrl+Shift+S",
            ),
            (
                "ctrl+shift+space",
                "shortcut-record-QuickOpen",
                "shortcut-Ctrl+Shift+S",
            ),
        ] {
            cx.simulate_keystrokes("ctrl-a");
            cx.simulate_input(query);
            cx.run_until_parked();
            assert!(cx.debug_bounds(target).is_some(), "{query} missed {target}");
            assert!(
                cx.debug_bounds(other).is_none(),
                "{query} also matched {other}"
            );
        }
    }

    #[gpui::test]
    fn changing_a_filtered_shortcut_keeps_the_result_visible(app: &mut gpui::TestAppContext) {
        let (form, cx) = shortcut_page(app);
        let action = ShortcutAction::Palette;
        cx.simulate_input("ctrl shift p");
        cx.run_until_parked();
        let new = crate::app::interaction::capture_shortcut(
            &gpui::Keystroke::parse("ctrl-shift-o").unwrap(),
        )
        .unwrap();
        form.update_in(cx, |form, window, cx| {
            assert_eq!(form.shortcut_editor.filter.read(cx).value(), "ctrl shift p");
            form.choose_shortcut(action, new.clone(), window, cx);
        });
        cx.run_until_parked();
        form.read_with(cx, |form, cx| {
            assert_eq!(form.values.shortcuts.binding(action), Some(&new));
            assert!(form.shortcut_editor.filter.read(cx).value().is_empty());
        });
        let label = tr(action.label());
        cx.simulate_input(label);
        cx.run_until_parked();
        form.update_in(cx, |form, window, cx| {
            form.choose_shortcut(action, action.default_binding(), window, cx);
            assert_eq!(form.shortcut_editor.filter.read(cx).value(), label);
        });
    }

    #[gpui::test]
    fn shortcut_actions_wait_for_the_filter_paste(app: &mut gpui::TestAppContext) {
        use ShortcutAction::Sidebar;
        let (form, cx) = shortcut_page(app);
        for button in [
            "shortcut-clear-Sidebar",
            "shortcut-record-Sidebar",
            "shortcut-default-Sidebar",
        ] {
            if button == "shortcut-default-Sidebar" {
                click(cx, "shortcut-clear-Sidebar");
            }
            let before = form.read_with(cx, |form, _| {
                form.values.shortcuts.binding(Sidebar).cloned()
            });
            click(cx, "shortcut-filter");
            let copy =
                cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
            cx.simulate_keystrokes("ctrl-a ctrl-v");
            click(cx, button);
            let label = tr(Sidebar.label());
            cx.update(|_, cx| copy.publish(label.to_owned(), cx));
            cx.run_until_parked();
            cx.update(|window, cx| {
                let form = form.read(cx);
                let filter = form.shortcut_editor.filter.read(cx);
                assert_eq!(
                    form.values.shortcuts.binding(Sidebar),
                    before.as_ref(),
                    "{button}"
                );
                assert!(filter.focus_handle().is_focused(window), "{button}");
                assert_eq!(filter.value(), label);
            });
        }
    }

    #[gpui::test]
    fn shortcut_clear_and_reset_keep_a_filtered_action_in_reach(app: &mut gpui::TestAppContext) {
        use ShortcutAction::Sidebar;
        let (form, cx) = shortcut_page(app);
        cx.simulate_resize(gpui::size(px(820.), px(350.)));
        cx.simulate_input("ctrl shift b");
        cx.run_until_parked();
        for (button, assigned) in [
            ("shortcut-clear-Sidebar", false),
            ("shortcut-default-Sidebar", true),
        ] {
            let button = cx.debug_bounds(button).unwrap();
            cx.simulate_click(button.center(), Default::default());
            cx.run_until_parked();
            let row = cx.debug_bounds("shortcut-record-Sidebar").unwrap();
            cx.update(|window, cx| {
                let form = form.read(cx);
                assert_eq!(form.values.shortcuts.binding(Sidebar).is_some(), assigned);
                assert!(row.is_contained_within(&form.scroll_handle().bounds()));
                assert!(form.shortcut_editor.buttons[Sidebar as usize].is_focused(window));
            });
        }
    }

    #[gpui::test]
    fn shortcut_conflict_stays_reachable_in_a_short_window(app: &mut gpui::TestAppContext) {
        use ShortcutAction::{Palette, Sidebar};
        let (form, cx) = shortcut_page(app);
        cx.simulate_resize(gpui::size(px(820.), px(350.)));
        let scroll = form.read_with(cx, |form, _| form.scroll_handle());
        for choice in ["escape", "shortcut-cancel", "shortcut-replace"] {
            form.update_in(cx, |form, window, cx| {
                form.shortcut_editor.buttons[Sidebar as usize].focus(window, cx);
                form.choose_shortcut(Sidebar, Palette.default_binding(), window, cx);
            });
            cx.run_until_parked();
            let viewport = scroll.bounds();
            let assigned = cx.debug_bounds("shortcut-preview-assigned").unwrap();
            let decision = cx.debug_bounds("shortcut-replace").unwrap();
            assert!(
                assigned.is_contained_within(&viewport),
                "{assigned:?} outside {viewport:?}"
            );
            assert!(
                decision.is_contained_within(&viewport),
                "{decision:?} outside {viewport:?}"
            );
            form.update_in(cx, |form, window, cx| {
                assert!(form.shortcut_editor.cancel_conflict.is_focused(window));
                if choice == "escape" {
                    assert!(form.record_shortcut(
                        &KeyDownEvent {
                            keystroke: gpui::Keystroke::parse("escape").unwrap(),
                            is_held: false,
                            prefer_character_input: false,
                        },
                        window,
                        cx
                    ));
                }
            });
            if choice != "escape" {
                let button = cx.debug_bounds(choice).unwrap();
                cx.simulate_click(button.center(), Default::default());
            }
            cx.run_until_parked();
            cx.update(|window, cx| {
                assert!(form.read(cx).shortcut_editor.buttons[Sidebar as usize].is_focused(window));
                assert_eq!(form.read(cx).is_dirty(cx), choice == "shortcut-replace");
            });
        }
        form.read_with(cx, |form, _| {
            assert_eq!(
                form.values.shortcuts.binding(Sidebar),
                Some(&Palette.default_binding())
            )
        });
    }

    #[gpui::test]
    fn shortcut_conflicts_show_both_outcomes_before_replacement(app: &mut gpui::TestAppContext) {
        use ShortcutAction::{Palette, QuickOpen};
        let (form, cx) = shortcut_page(app);
        for button in ["shortcut-cancel", "shortcut-replace"] {
            form.update_in(cx, |form, window, cx| {
                form.choose_shortcut(QuickOpen, Palette.default_binding(), window, cx);
                assert!(!form.is_dirty(cx));
            });
            let assigned = cx.debug_bounds("shortcut-preview-assigned").unwrap();
            let unassigned = cx.debug_bounds("shortcut-preview-unassigned").unwrap();
            let action = cx.debug_bounds(button).unwrap();
            assert!(assigned.bottom() <= unassigned.top() && unassigned.bottom() <= action.top());
            cx.simulate_click(action.center(), Default::default());
            cx.run_until_parked();
            cx.update(|window, cx| {
                let form = form.read(cx);
                assert!(form.shortcut_editor.buttons[QuickOpen as usize].is_focused(window));
                let saved = form.settings(cx).unwrap().shortcuts;
                if button == "shortcut-cancel" {
                    assert_eq!(saved, form.initial.shortcuts);
                } else {
                    assert_eq!(saved.binding(QuickOpen), Some(&Palette.default_binding()));
                    assert!(saved.binding(Palette).is_none());
                }
            });
        }
    }
}
