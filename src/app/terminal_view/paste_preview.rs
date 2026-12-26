use super::TerminalView;
use crate::app::{interaction::PromptPermit, text_input::TextInput, ui};
use gpui::{AnyElement, Context, Entity, KeyDownEvent, Window, div, prelude::*, px, rgb};
use rustterm::{
    config::Uuid,
    i18n::{messages as key, tr},
};

pub(super) struct PastePreview {
    pub input: Entity<TextInput>,
    pub permit: PromptPermit,
    pub run: Uuid,
    pub generation: usize,
    pub filtered: bool,
    pub send_error: Option<rustterm::i18n::Message>,
    pub confirm_pressed: bool,
    pub _input_subscriptions: [gpui::Subscription; 3],
}

impl PastePreview {
    fn can_confirm(&self, cx: &gpui::App) -> bool {
        let input = self.input.read(cx);
        !input.is_composing() && input.validation_message().is_none() && !input.value().is_empty()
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
        if preview.input.read(cx).is_composing() {
            preview.confirm_pressed = false;
            return;
        }
        let key = &event.keystroke;
        if key.key == "escape" {
            if !event.is_held {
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

    pub(super) fn render_paste_preview(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let preview = self.paste_preview.as_ref()?;
        let height = self
            .bounds
            .map_or(400., |bounds| f32::from(bounds.size.height))
            .max(80.);
        preview.input.update(cx, |input, cx| {
            input.set_multiline_height((height * 0.45).clamp(80., 340.), cx)
        });
        let target = self.operation_target();
        let can_confirm = preview.can_confirm(cx);
        let actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .child(
                ui::text_button_enabled(
                    "paste-trim-newline",
                    key::TERMINAL_REMOVE_TRAILING_NEWLINES,
                    ui::ButtonStyle::Neutral,
                    preview.trim_at(cx).is_some(),
                )
                .debug_selector(|| "paste-trim-newline".into())
                .on_mouse_down(gpui::MouseButton::Left, |_, window, _| {
                    window.prevent_default()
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
            .child(div().flex_1())
            .child(
                ui::text_button("paste-cancel", key::COMMON_CANCEL, ui::ButtonStyle::Neutral)
                    .on_click(
                        cx.listener(|this, _, window, cx| this.finish_paste(false, window, cx)),
                    ),
            )
            .child(
                ui::text_button_enabled(
                    "paste-confirm",
                    key::COMMON_PASTE,
                    ui::ButtonStyle::Primary,
                    can_confirm,
                )
                .debug_selector(|| "paste-confirm".into())
                .tooltip(ui::hint("Ctrl+Enter"))
                .on_click(cx.listener(|this, _, window, cx| this.finish_paste(true, window, cx))),
            );
        let content = div()
            .flex()
            .flex_col()
            .gap(px(10.))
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
            })
            .child(actions);
        let card = div()
            .id(("paste-preview", self.index))
            .w_full()
            .max_w(px(640.))
            .min_w_0()
            .max_h(px((height - 24.).max(56.)))
            .overflow_y_scroll()
            .p(px(16.))
            .rounded(px(8.))
            .border_1()
            .border_color(rgb(ui::colors().border))
            .bg(rgb(ui::colors().raised))
            .when(self.window_state.rendering(cx).shadows(), |card| {
                card.shadow_lg()
            })
            .child(content);
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::rgba(0x00000080))
                .p(px(12.))
                .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
                .on_mouse_move(|_, _, cx| cx.stop_propagation())
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .capture_key_down(cx.listener(Self::paste_preview_key))
                .capture_key_up(cx.listener(Self::paste_preview_key_up))
                .child(ui::scrollable(card, None))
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
    fn rejected_paste_survives_noop_delete(app: &mut gpui::TestAppContext) {
        let (_dir, _server, pane, ref mut cx) = open_preview(app);
        cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("bad\x1b".into())));
        cx.simulate_keystrokes("ctrl-end ctrl-v delete");
        confirm(cx);
        pane.update_in(cx, |view, _, _| assert!(view.paste_preview.is_some()));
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
