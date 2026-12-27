use super::TerminalView;
use crate::app::{interaction::PromptPermit, text_input::TextInput, ui};
use gpui::{AnyElement, Context, Entity, KeyDownEvent, Window, div, prelude::*, px, rgb};
use rustterm::{
    config::Uuid,
    i18n::{messages as key, tr},
};

pub(super) struct PastePreview {
    pub input: Entity<TextInput>,
    pub cancel_focus: gpui::FocusHandle,
    pub confirm_focus: gpui::FocusHandle,
    pub scroll: gpui::ScrollHandle,
    pub permit: PromptPermit,
    pub run: Uuid,
    pub generation: usize,
    pub filtered: bool,
    pub send_error: Option<rustterm::i18n::Message>,
    pub confirm_pressed: bool,
    pub _input_subscriptions: [gpui::Subscription; 3],
}

impl PastePreview {
    fn cycle_focus(&self, backwards: bool, window: &mut Window, cx: &mut gpui::App) {
        let editor = self.input.read(cx).focus_handle();
        let last = if self.can_confirm(cx) {
            &self.confirm_focus
        } else {
            &self.cancel_focus
        };
        if backwards && editor.is_focused(window) {
            last.focus(window, cx);
        } else if !backwards && last.is_focused(window) {
            editor.focus(window, cx);
        } else if backwards {
            window.focus_prev(cx);
        } else {
            window.focus_next(cx);
        }
    }

    fn can_confirm(&self, cx: &gpui::App) -> bool {
        let input = self.input.read(cx);
        !input.has_pending_input()
            && input.validation_message().is_none()
            && !input.value().is_empty()
    }

    fn trim_at(&self, cx: &gpui::App) -> Option<usize> {
        if !self.can_confirm(cx) {
            return None;
        }
        let text = self.input.read(cx).value();
        // Preserve spaces on the last command. Indentation on blank lines can go.
        let start = text.trim_end_matches([' ', '\t', '\n']).len();
        text[start..].find('\n').map(|offset| start + offset)
    }

    fn newline_warning(&self, cx: &gpui::App) -> Option<String> {
        let count = self.input.read(cx).value().matches('\n').count();
        (count > 0).then(|| rustterm::trf!(key::TERMINAL_PASTE_LINE_BREAKS, count = count))
    }
}

impl TerminalView {
    fn finish_paste(&mut self, confirm: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(preview) = self.paste_preview.as_ref() else {
            return;
        };
        let valid = preview.permit.is_valid()
            && self.generation == preview.generation
            && self.visible
            && self.window_state.visibility.is_visible()
            && self
                .runs
                .get(self.viewed_run)
                .is_some_and(|run| run.id() == preview.run)
            && self.is_running();
        if confirm && valid {
            if !preview.can_confirm(cx) {
                return;
            }
            let text = preview.input.read(cx).value().to_owned();
            if !self.send_confirmed_paste(text, cx) {
                return;
            }
        }
        self.paste_preview = None;
        if self.visible && !self.window_state.is_locked() {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    fn paste_preview_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(preview) = &mut self.paste_preview else {
            return;
        };
        let key = &event.keystroke;
        let input = preview.input.read(cx);
        if key.key == "tab"
            && (key.modifiers == gpui::Modifiers::default()
                || key.modifiers == gpui::Modifiers::shift())
        {
            preview.confirm_pressed = false;
            // An unhandled Tab can replace the IME preedit with a literal tab.
            if !input.has_pending_input() {
                preview.cycle_focus(key.modifiers.shift, window, cx);
            }
        } else if input.is_composing() || (key.key == "escape" && input.is_pasting()) {
            preview.confirm_pressed = false;
            return;
        } else if TextInput::is_paste_shortcut(key) {
            // The terminal may have handled the initial press before focus moved here.
            preview.confirm_pressed = false;
            if self.window_state.shortcuts.press(event, cx) {
                return;
            }
        } else if key.key == "escape" {
            preview.confirm_pressed = false;
            if ui::popup::command_key(event).is_some() {
                self.finish_paste(false, window, cx);
            }
        } else if matches!(key.key.as_str(), "enter" | "return")
            && (key.modifiers == gpui::Modifiers::control() || preview.confirm_pressed)
        {
            if !preview.confirm_pressed && self.window_state.shortcuts.press(event, cx) {
                preview.confirm_pressed = window.is_window_active() && preview.can_confirm(cx);
            }
        } else {
            preview.confirm_pressed = false;
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn paste_preview_key_up(
        &mut self,
        event: &gpui::KeyUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event.keystroke.key.as_str(), "enter" | "return")
            && let Some(preview) = &mut self.paste_preview
            && std::mem::take(&mut preview.confirm_pressed)
            && window.is_window_active()
            && preview.input.read(cx).focus_handle().is_focused(window)
        {
            self.finish_paste(true, window, cx);
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    fn paste_actions(
        &self,
        preview: &PastePreview,
        compact: bool,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let enabled = preview.can_confirm(cx);
        let buttons = div()
            .flex()
            .flex_grow(1.)
            .flex_shrink_0()
            .justify_end()
            .gap(px(ui::metrics::GAP))
            .child(
                ui::text_button("paste-cancel", key::COMMON_CANCEL, ui::ButtonStyle::Neutral)
                    .track_focus(&preview.cancel_focus)
                    .on_click(
                        cx.listener(|this, _, window, cx| this.finish_paste(false, window, cx)),
                    ),
            )
            .child(
                ui::text_button_enabled(
                    "paste-confirm",
                    key::COMMON_PASTE,
                    ui::ButtonStyle::Primary,
                    enabled,
                )
                .track_focus(&preview.confirm_focus.clone().tab_stop(enabled))
                .debug_selector(|| "paste-confirm".into())
                .tooltip(ui::hint("Ctrl+Enter"))
                .on_click(cx.listener(|this, _, window, cx| this.finish_paste(true, window, cx))),
            );
        div()
            .flex()
            .flex_shrink_0()
            .flex_wrap()
            .map(ui::preserve_input_focus)
            .items_center()
            .gap(px(ui::metrics::GAP))
            .child(
                ui::text_button_enabled(
                    "paste-trim-newline",
                    if compact {
                        key::TERMINAL_TRIM_NEWLINES_COMPACT
                    } else {
                        key::TERMINAL_REMOVE_TRAILING_NEWLINES
                    },
                    ui::ButtonStyle::Neutral,
                    preview.trim_at(cx).is_some(),
                )
                .debug_selector(|| "paste-trim-newline".into())
                .when(compact, |button| {
                    button.tooltip(ui::hint(tr(key::TERMINAL_REMOVE_TRAILING_NEWLINES)))
                })
                .on_click(cx.listener(|this, _, window, cx| {
                    if let Some(preview) = &this.paste_preview
                        && let Some(end) = preview.trim_at(cx)
                    {
                        preview.input.update(cx, |input, cx| {
                            input.truncate(end, cx);
                            input.focus_handle().focus(window, cx);
                        });
                    }
                })),
            )
            .child(buttons)
    }

    pub(super) fn render_paste_preview(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let preview = self.paste_preview.as_ref()?;
        let viewport = window.viewport_size();
        let pane = self.bounds.map_or(viewport, |bounds| bounds.size);
        let height = pane.height.min(viewport.height);
        let compact = pane.width.min(viewport.width) < px(380.) || height < px(220.);
        let inset = px(if compact {
            ui::metrics::GAP
        } else {
            ui::metrics::INSET
        });
        preview.input.update(cx, |input, cx| {
            input.set_multiline_height((f32::from(height) * 0.4).min(340.), cx)
        });
        let target = self.operation_target();
        let content = div()
            .flex()
            .flex_col()
            .gap(px(ui::metrics::GAP))
            .flex_shrink_0()
            .child(div().text_size(px(14.)).child(rustterm::trf!(
                key::TERMINAL_PASTE_INTO_TARGET,
                target = target
            )))
            .when_some(preview.newline_warning(cx), |d, warning| {
                d.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(ui::colors().muted))
                        .child(warning),
                )
            })
            .when(preview.filtered, |d| {
                d.child(
                    div()
                        .text_size(px(12.))
                        .child(tr(key::TERMINAL_CONTROL_CHARACTERS_WERE_REMOVED)),
                )
            })
            .child(preview.input.clone())
            .when_some(preview.send_error.as_ref(), |d, error| {
                d.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(ui::colors().danger))
                        .child(error.render()),
                )
            });
        let body = div()
            .id(("paste-preview", self.index))
            .w_full()
            .min_h_0()
            .overflow_y_scroll()
            .map(ui::preserve_scroll_axes)
            .child(content);
        let card = ui::dialog_surface(self.window_state.rendering(cx))
            .w_full()
            .max_w(px(640.))
            .max_h_full()
            .gap(px(ui::metrics::GAP))
            .p(inset)
            .child(ui::scrollable(body, Some(preview.scroll.clone())))
            .child(self.paste_actions(preview, compact, cx));
        Some(
            div()
                .absolute()
                .inset_0()
                .tab_group()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::rgba(0x00000080))
                .p(inset)
                .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
                .on_mouse_move(|_, _, cx| cx.stop_propagation())
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .capture_key_down(cx.listener(Self::paste_preview_key))
                .capture_key_up(cx.listener(Self::paste_preview_key_up))
                .child(card)
                .into_any_element(),
        )
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::app::interaction::WindowState;
    use gpui::EntityInputHandler;
    use rustterm::config::{AppPaths, Settings};
    use rustterm::session::MAX_INPUT_BYTES;

    fn open_preview(
        app: &mut gpui::TestAppContext,
    ) -> (
        tempfile::TempDir,
        tokio::runtime::Runtime,
        Entity<TerminalView>,
        gpui::VisualTestContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::discover(Some(dir.path().to_owned())).unwrap();
        let (server, _, [first]) = crate::app::test_ssh::with_output::<1>(dir.path(), "Ready\r\n");
        app.background_executor.allow_parking();
        let (pane, mut cx) = crate::app::test_window(app, |window, cx| {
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
        pane.update_in(&mut cx, |view, window, cx| {
            window.activate_window();
            view.paste_text("first\nsecond\n".into(), window, cx);
        });
        cx.run_until_parked();
        (dir, server, pane, cx)
    }

    #[gpui::test]
    fn pending_paste_cannot_interrupt_subsequent_input_or_follow_a_focus_change(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::clipboard;
        let (_dir, _server, pane, ref mut cx) = open_preview(app);
        cx.simulate_keystrokes("escape");
        let start_paste = |cx: &mut gpui::VisualTestContext| {
            let copy = cx.update(|window, cx| {
                assert!(pane.read(cx).accepts_text_input(window));
                clipboard::SelectionBuffer::Clipboard.request(cx)
            });
            cx.simulate_keystrokes("ctrl-shift-v");
            copy
        };

        let copy = start_paste(cx);
        cx.update(|window, cx| window.blur(cx));
        cx.run_until_parked();
        cx.update(|window, cx| pane.read(cx).focus.clone().focus(window, cx));
        cx.update(|_, cx| copy.publish("after\nblur".into(), cx));
        cx.run_until_parked();
        pane.read_with(cx, |view, _| assert!(view.paste_preview.is_none()));

        let copy = start_paste(cx);
        cx.simulate_input("a");
        cx.update(|_, cx| copy.publish("after\ntyping".into(), cx));
        cx.run_until_parked();
        pane.read_with(cx, |view, _| assert!(view.paste_preview.is_none()));

        cx.simulate_keystrokes("ctrl-shift-v");
        pane.read_with(cx, |view, cx| {
            let preview = view.paste_preview.as_ref().unwrap();
            assert_eq!(preview.input.read(cx).value(), "after\ntyping");
        });
    }

    #[gpui::test]
    fn pending_paste_ignores_an_intervening_clipboard_write(app: &mut gpui::TestAppContext) {
        use crate::app::clipboard;
        let (_dir, _server, pane, ref mut cx) = open_preview(app);
        cx.simulate_keystrokes("escape");
        let copy = cx.update(|_, cx| clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-shift-v");
        cx.update(|_, cx| {
            copy.publish("superseded\nselection".into(), cx);
            clipboard::write(cx, gpui::ClipboardItem::new_string("new\nitem".into()));
        });
        cx.run_until_parked();
        pane.read_with(cx, |view, _| assert!(view.paste_preview.is_none()));
        cx.simulate_keystrokes("ctrl-shift-v");
        pane.read_with(cx, |view, cx| {
            let preview = view.paste_preview.as_ref().unwrap();
            assert_eq!(preview.input.read(cx).value(), "new\nitem");
        });
    }

    #[gpui::test]
    fn paste_review_tab_does_not_move_focus_behind_the_editor(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, owner, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, _files) = test_support::open_files(&owner, dir.path(), cx);
        let header = cx.debug_bounds("terminal-menu-trigger").unwrap();
        cx.simulate_click(
            gpui::point(header.left() - px(100.), header.bottom() + px(60.)),
            Default::default(),
        );
        cx.update(|_, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("first\nsecond\n".into()))
        });
        cx.simulate_keystrokes("ctrl-shift-v");
        cx.run_until_parked();
        assert!(cx.debug_bounds("paste-confirm").is_some());
        let editor = cx.update(|window, cx| window.focused(cx).unwrap());
        cx.simulate_keystrokes("shift-tab");
        cx.update(|window, _| assert!(!editor.is_focused(window)));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("paste-confirm").is_none(),
            "Escape did not reach the paste review after Shift+Tab"
        );
    }

    #[gpui::test]
    fn paste_review_skips_disabled_actions_when_cycling_focus(app: &mut gpui::TestAppContext) {
        let (_dir, _server, pane, ref mut cx) = open_preview(app);
        let editor = pane.read_with(cx, |view, cx| {
            view.paste_preview
                .as_ref()
                .unwrap()
                .input
                .read(cx)
                .focus_handle()
        });
        cx.simulate_keystrokes("ctrl-a backspace");
        cx.run_until_parked();
        for key in ["tab", "shift-tab"] {
            cx.simulate_keystrokes(key);
            cx.update(|window, _| {
                assert!(!editor.is_focused(window), "expected Cancel after {key}")
            });
            cx.simulate_keystrokes(key);
            cx.update(|window, _| {
                assert!(editor.is_focused(window), "expected editor after {key}")
            });
        }
        cx.simulate_keystrokes("shift-tab enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.update(|window, cx| {
            assert!(pane.read(cx).paste_preview.is_none());
            assert!(pane.read(cx).focus.is_focused(window));
        });
    }

    #[gpui::test]
    fn paste_review_reports_active_ime_until_composition_ends(app: &mut gpui::TestAppContext) {
        let (_dir, _server, pane, ref mut cx) = open_preview(app);
        let editor = pane.read_with(cx, |view, _| {
            view.paste_preview.as_ref().unwrap().input.clone()
        });
        editor.update_in(cx, |editor, window, cx| {
            editor.replace_and_mark_text_in_range(None, "ni", None, window, cx);
        });
        assert!(pane.read_with(cx, |view, cx| view.input_composing(cx)));
        cx.simulate_keystrokes("tab shift-escape");
        cx.update(|window, cx| {
            assert!(editor.read(cx).focus_handle().is_focused(window));
            assert!(editor.read(cx).is_composing());
        });
        cx.simulate_keystrokes("escape");
        pane.read_with(cx, |view, cx| {
            assert!(!view.input_composing(cx));
            assert!(view.paste_preview.is_some());
            assert_eq!(editor.read(cx).value(), "first\nsecond\n");
        });
    }

    #[gpui::test]
    fn only_plain_escape_discards_an_edited_paste(app: &mut gpui::TestAppContext) {
        let (_dir, _server, pane, ref mut cx) = open_preview(app);
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("edited");
        for shortcut in ["shift-escape", "ctrl-escape", "alt-escape"] {
            cx.simulate_keystrokes(shortcut);
            cx.update(|window, cx| {
                let preview = pane.read(cx).paste_preview.as_ref().expect(shortcut);
                assert!(preview.input.read(cx).focus_handle().is_focused(window));
                assert_eq!(preview.input.read(cx).value(), "edited");
            });
        }
        cx.simulate_keystrokes("escape");
        pane.read_with(cx, |view, _| assert!(view.paste_preview.is_none()));
    }

    #[gpui::test]
    fn escape_cancels_a_pending_replacement_before_dismissing_paste_review(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, _server, pane, ref mut cx) = open_preview(app);
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-a ctrl-v shift-escape");
        cx.run_until_parked();
        pane.read_with(cx, |view, cx| {
            assert!(
                view.input_composing(cx),
                "the workspace must wait for the replacement"
            );
        });
        cx.simulate_keystrokes("escape");
        cx.update(|_, cx| copy.publish("late".into(), cx));
        cx.run_until_parked();
        pane.read_with(cx, |view, cx| {
            assert!(!view.input_composing(cx));
            let preview = view
                .paste_preview
                .as_ref()
                .expect("review should stay open");
            assert_eq!(
                preview.input.read(cx).selected_text(),
                Some("first\nsecond\n")
            );
            assert!(preview.can_confirm(cx));
        });
        cx.simulate_keystrokes("escape");
        pane.read_with(cx, |view, _| assert!(view.paste_preview.is_none()));
    }

    #[gpui::test]
    fn paste_confirmation_requires_a_fresh_exact_ctrl_enter(app: &mut gpui::TestAppContext) {
        let (_dir, _server, pane, ref mut cx) = open_preview(app);
        for (chord, is_held) in [
            ("ctrl-shift-enter", false),
            ("ctrl-alt-enter", false),
            ("ctrl-enter", true),
        ] {
            cx.simulate_event(KeyDownEvent {
                keystroke: gpui::Keystroke::parse(chord).unwrap(),
                is_held,
                prefer_character_input: false,
            });
            pane.read_with(cx, |view, cx| {
                let preview = view.paste_preview.as_ref().expect("paste must stay open");
                assert_eq!(preview.input.read(cx).value(), "first\nsecond\n");
            });
        }
        cx.simulate_keystrokes("ctrl-enter");
        pane.read_with(cx, |view, _| assert!(view.paste_preview.is_some()));
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        pane.read_with(cx, |view, _| assert!(view.paste_preview.is_none()));
    }

    fn confirm(cx: &mut gpui::VisualTestContext) {
        cx.simulate_keystrokes("ctrl-enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("ctrl-enter").unwrap(),
        });
    }

    #[gpui::test]
    fn paste_review_never_sends_the_previous_command_while_a_replacement_is_pending(
        app: &mut gpui::TestAppContext,
    ) {
        let sent = super::super::test_support::capture_terminal_input(app, |pane, cx, _| {
            pane.update_in(cx, |view, window, cx| {
                view.paste_text("first\nsecond\n".into(), window, cx);
            });
            cx.run_until_parked();
            let copy =
                cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
            cx.simulate_keystrokes("ctrl-a ctrl-v");
            cx.run_until_parked();
            confirm(cx);
            assert!(pane.read_with(cx, |view, _| view.paste_preview.is_some()));
            for button in ["paste-trim-newline", "paste-confirm"] {
                let bounds = cx.debug_bounds(button).unwrap();
                cx.simulate_click(bounds.center(), Default::default());
            }
            cx.simulate_keystrokes("tab");
            cx.update(|_, cx| copy.publish("replacement".into(), cx));
            cx.run_until_parked();
            pane.read_with(cx, |view, cx| {
                let preview = view.paste_preview.as_ref().expect("review must stay open");
                assert_eq!(preview.input.read(cx).value(), "replacement");
            });
            confirm(cx);
            assert!(pane.read_with(cx, |view, _| view.paste_preview.is_none()));
        });
        assert_eq!(sent, b"replacement");
    }

    #[gpui::test]
    fn short_paste_review_keeps_trim_and_confirmation_visible_during_edits(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, _server, pane, ref mut cx) = open_preview(app);
        cx.simulate_resize(gpui::size(px(360.), px(260.)));
        cx.run_until_parked();
        let button = |cx: &mut gpui::VisualTestContext, id: &'static str| {
            let bounds = cx.debug_bounds(id).expect("paste action must be rendered");
            let viewport = cx
                .update(|window, _| gpui::Bounds::new(Default::default(), window.viewport_size()));
            assert!(
                ui::fully_visible(bounds, viewport),
                "{id} outside pane: {bounds:?}"
            );
            bounds
        };
        let trim = button(cx, "paste-trim-newline");
        button(cx, "paste-confirm");
        cx.simulate_click(trim.center(), Default::default());
        pane.read_with(cx, |view, cx| {
            assert_eq!(
                view.paste_preview.as_ref().unwrap().input.read(cx).value(),
                "first\nsecond"
            );
        });
        cx.simulate_resize(gpui::size(px(320.), px(210.)));
        cx.run_until_parked();
        let trim = button(cx, "paste-trim-newline");
        let paste = button(cx, "paste-confirm");
        assert!(
            (paste.top()..paste.bottom()).contains(&trim.center().y),
            "keep one row for actions in a short pane: {trim:?} vs {paste:?}"
        );
        cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("bad\x1b".into())));
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        let disabled = button(cx, "paste-confirm");
        let error = cx.debug_bounds("input-validation-error").unwrap();
        assert!(
            error.bottom() <= disabled.top(),
            "the rejection reason must remain above the actions: {error:?} vs {disabled:?}"
        );
        cx.simulate_click(disabled.center(), Default::default());
        pane.read_with(cx, |view, _| assert!(view.paste_preview.is_some()));
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("echo done");
        let confirm = button(cx, "paste-confirm");
        cx.simulate_click(confirm.center(), Default::default());
        pane.read_with(cx, |view, _| assert!(view.paste_preview.is_none()));
    }

    #[gpui::test]
    fn reviewing_a_script_starts_at_the_first_command(app: &mut gpui::TestAppContext) {
        let (_dir, _server, pane, ref mut cx) = open_preview(app);
        cx.simulate_keystrokes("escape");
        let script = format!("{}echo 完成  ", "echo step\n".repeat(80));
        let input = pane.update_in(cx, |view, window, cx| {
            view.paste_text(format!("{script}\n \t\n  "), window, cx);
            view.paste_preview.as_ref().unwrap().input.clone()
        });
        cx.run_until_parked();
        input.update_in(cx, |editor, window, cx| {
            assert_eq!(
                editor.selected_text_range(false, window, cx).unwrap().range,
                0..0
            );
        });
    }

    #[gpui::test]
    fn trimming_a_script_preserves_the_review_selection(app: &mut gpui::TestAppContext) {
        let (_dir, _server, pane, ref mut cx) = open_preview(app);
        let input = pane.read_with(cx, |view, _| {
            view.paste_preview.as_ref().unwrap().input.clone()
        });
        cx.simulate_keystrokes("ctrl-home shift-end");
        input.read_with(cx, |editor, _| {
            assert_eq!(editor.selected_text(), Some("first"))
        });
        let trim = cx.debug_bounds("paste-trim-newline").unwrap();
        cx.simulate_click(trim.center(), Default::default());
        input.read_with(cx, |editor, _| {
            assert_eq!(editor.value(), "first\nsecond");
            assert_eq!(editor.selected_text(), Some("first"));
        });
    }

    #[gpui::test]
    fn paste_warning_tracks_newlines_during_review(app: &mut gpui::TestAppContext) {
        let (_dir, _server, pane, ref mut cx) = open_preview(app);
        let warning = |cx: &mut gpui::VisualTestContext| {
            pane.read_with(cx, |view, cx| {
                view.paste_preview.as_ref().unwrap().newline_warning(cx)
            })
        };
        assert_eq!(
            warning(cx),
            Some(rustterm::trf!(key::TERMINAL_PASTE_LINE_BREAKS, count = 2))
        );
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("echo ok");
        assert_eq!(warning(cx), None);
        cx.simulate_keystrokes("enter");
        assert_eq!(
            warning(cx),
            Some(rustterm::trf!(key::TERMINAL_PASTE_LINE_BREAKS, count = 1))
        );
    }

    #[gpui::test]
    fn trim_removes_only_terminal_blank_lines(app: &mut gpui::TestAppContext) {
        let (_dir, _server, pane, ref mut cx) = open_preview(app);
        let input = pane.read_with(cx, |view, _| {
            view.paste_preview.as_ref().unwrap().input.clone()
        });
        let script = "first\n\necho 完成  ";
        input.update_in(cx, |editor, _, cx| {
            editor.set_value(format!("{script}\n \t\n  "), cx)
        });
        cx.run_until_parked();
        let trim = cx.debug_bounds("paste-trim-newline").unwrap();
        cx.simulate_click(trim.center(), Default::default());
        input.read_with(cx, |editor, _| assert_eq!(editor.value(), script));
    }

    #[gpui::test]
    fn trimming_a_paste_returns_focus_for_a_fresh_confirmation(app: &mut gpui::TestAppContext) {
        let (_dir, _server, pane, ref mut cx) = open_preview(app);
        cx.simulate_keystrokes("ctrl-enter");
        let trim = cx.debug_bounds("paste-trim-newline").unwrap();
        cx.simulate_click(trim.center(), Default::default());
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        pane.update_in(cx, |view, window, cx| {
            let edited = view
                .paste_preview
                .as_ref()
                .expect("review the edit before sending");
            assert_eq!(edited.input.read(cx).value(), "first\nsecond");
            assert!(edited.input.read(cx).focus_handle().is_focused(window));
        });
        confirm(cx);
        pane.read_with(cx, |view, _| assert!(view.paste_preview.is_none()));
    }

    #[gpui::test]
    fn paste_release_after_blur_or_edit_does_not_approve_the_preview(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, _server, pane, ref mut cx) = open_preview(app);
        let input = pane.read_with(cx, |view, _| {
            view.paste_preview.as_ref().unwrap().input.clone()
        });
        for change in ["blur", "edit"] {
            cx.simulate_keystrokes("ctrl-enter");
            if change == "blur" {
                cx.update(|window, cx| window.blur(cx));
                cx.run_until_parked();
                cx.update(|window, cx| input.read(cx).focus_handle().focus(window, cx));
            } else {
                cx.simulate_input("x");
            }
            cx.run_until_parked();
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse("enter").unwrap(),
            });
            pane.read_with(cx, |view, _| {
                assert!(view.paste_preview.is_some(), "{change}")
            });
        }
        confirm(cx);
        pane.read_with(cx, |view, _| assert!(view.paste_preview.is_none()));
    }

    #[gpui::test]
    fn rejected_paste_survives_cancelled_ime_preedit(app: &mut gpui::TestAppContext) {
        let (_dir, _server, pane, ref mut cx) = open_preview(app);
        let input = pane.read_with(cx, |view, _| {
            view.paste_preview.as_ref().unwrap().input.clone()
        });
        cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("bad\x1b".into())));
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        input.update_in(cx, |editor, window, cx| {
            assert!(editor.validation_message().is_some());
            editor.replace_and_mark_text_in_range(None, "ni", None, window, cx);
            assert!(editor.is_composing());
        });
        confirm(cx);
        input.update_in(cx, |editor, window, cx| {
            let marked = editor.marked_text_range(window, cx).unwrap();
            editor.replace_text_in_range(Some(marked), "", window, cx);
            assert!(!editor.is_composing());
            assert_eq!(editor.value(), "first\nsecond\n");
            assert!(
                editor.validation_message().is_some(),
                "cancelled preedit must not approve the old command"
            );
        });
        confirm(cx);
        pane.update_in(cx, |view, _, _| assert!(view.paste_preview.is_some()));
        input.update_in(cx, |editor, window, cx| {
            editor.replace_and_mark_text_in_range(None, "ni", None, window, cx);
            editor.replace_text_in_range(None, "你", window, cx);
        });
        confirm(cx);
        pane.update_in(cx, |view, _, _| assert!(view.paste_preview.is_none()));
    }

    #[gpui::test]
    fn rejected_paste_survives_noop_delete_until_the_original_text_is_pasted_again(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, _server, pane, ref mut cx) = open_preview(app);
        cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("bad\x1b".into())));
        cx.simulate_keystrokes("ctrl-end ctrl-v delete");
        confirm(cx);
        pane.update_in(cx, |view, _, _| assert!(view.paste_preview.is_some()));
        cx.update(|_, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                "first\r\nsecond\r\n".into(),
            ))
        });
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        pane.read_with(cx, |view, cx| {
            let preview = view.paste_preview.as_ref().unwrap();
            assert_eq!(preview.input.read(cx).value(), "first\nsecond\n");
            assert!(preview.input.read(cx).validation_message().is_none());
        });
        confirm(cx);
        pane.read_with(cx, |view, _| assert!(view.paste_preview.is_none()));
    }

    #[gpui::test]
    fn a_rejected_edit_blocks_both_submit_paths_until_replaced(app: &mut gpui::TestAppContext) {
        let (_dir, _server, pane, ref mut cx) = open_preview(app);
        for invalid in ["bad\x1btext".to_owned(), "x".repeat(MAX_INPUT_BYTES + 1)] {
            cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(invalid)));
            cx.simulate_keystrokes("ctrl-a ctrl-v");
            pane.update_in(cx, |view, _, cx| {
                let input = view.paste_preview.as_ref().unwrap().input.read(cx);
                assert!(input.validation_message().is_some());
            });
            confirm(cx);
            pane.update_in(cx, |view, _, _| assert!(view.paste_preview.is_some()));
            for button in ["paste-trim-newline", "paste-confirm"] {
                let bounds = cx.debug_bounds(button).unwrap();
                cx.simulate_click(bounds.center(), Default::default());
            }
            pane.update_in(cx, |view, _, cx| {
                let input = view.paste_preview.as_ref().unwrap().input.read(cx);
                assert_eq!(input.value(), "first\nsecond\n");
                assert!(input.validation_message().is_some());
            });
        }
        cx.update(|_, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("new\r\nvalue\r".into()))
        });
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        pane.update_in(cx, |view, _, cx| {
            let input = view.paste_preview.as_ref().unwrap().input.read(cx);
            assert_eq!(input.value(), "new\nvalue\n");
            assert!(input.validation_message().is_none());
        });
        confirm(cx);
        pane.update_in(cx, |view, _, _| assert!(view.paste_preview.is_none()));
    }
}
