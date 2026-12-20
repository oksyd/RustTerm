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
    pub _input_subscriptions: [gpui::Subscription; 2],
}

impl PastePreview {
    fn can_confirm(&self, cx: &gpui::App) -> bool {
        let input = self.input.read(cx);
        !input.is_composing() && input.validation_message().is_none() && !input.value().is_empty()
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
            self.focus.focus(window);
        }
        cx.notify();
    }

    fn paste_preview_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .paste_preview
            .as_ref()
            .is_some_and(|preview| preview.input.read(cx).is_composing())
        {
            return;
        }
        let key = &event.keystroke;
        if key.key == "escape"
            || (key.key == "enter"
                && key.modifiers.control
                && !key.modifiers.alt
                && !key.modifiers.platform)
        {
            self.finish_paste(key.key == "enter", window, cx);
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
        let can_trim = can_confirm && preview.input.read(cx).value().ends_with('\n');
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
                    can_trim,
                )
                .debug_selector(|| "paste-trim-newline".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(preview) = &this.paste_preview
                        && preview.can_confirm(cx)
                    {
                        preview.input.update(cx, |input, cx| {
                            let text = input.value().trim_end_matches('\n').to_owned();
                            input.set_value(text, cx);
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
                .on_click(cx.listener(|this, _, window, cx| this.finish_paste(true, window, cx))),
            );
        let content = div().flex().flex_col().gap(px(10.)).flex_shrink_0()
            .child(div().text_size(px(14.)).child(rustterm::trf!(key::TERMINAL_PASTE_INTO_TARGET, target = target)))
            .child(div().text_size(px(12.)).text_color(rgb(ui::colors().muted))
                .child(tr(key::TERMINAL_NEWLINES_MAY_EXECUTE_COMMANDS_IMMEDIATELY_CHECK_THE_TARGET_AND_CONTENT)))
            .when(preview.filtered, |d| d.child(div().text_size(px(12.))
                .child(tr(key::TERMINAL_CONTROL_CHARACTERS_WERE_REMOVED))))
            .child(preview.input.clone())
            .when_some(preview.send_error.as_ref(), |d, error| {
                d.child(div().text_size(px(12.)).text_color(rgb(ui::colors().danger)).child(error.render()))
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
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .capture_key_down(cx.listener(Self::paste_preview_key))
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
        &mut gpui::VisualTestContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::discover(Some(dir.path().to_owned())).unwrap();
        let (server, _, [first]) = crate::app::test_ssh::with_output::<1>(dir.path(), "Ready\r\n");
        let (pane, cx) = app.add_window_view(|window, cx| {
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
            view.paste_text("first\nsecond\n".into(), window, cx);
        });
        cx.run_until_parked();
        (dir, server, pane, cx)
    }

    #[gpui::test]
    fn rejected_paste_survives_cancelled_ime_preedit(app: &mut gpui::TestAppContext) {
        let (_dir, _server, pane, cx) = open_preview(app);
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
        cx.simulate_keystrokes("ctrl-enter");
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
        cx.simulate_keystrokes("ctrl-enter");
        pane.update_in(cx, |view, _, _| assert!(view.paste_preview.is_some()));
        input.update_in(cx, |editor, window, cx| {
            editor.replace_and_mark_text_in_range(None, "ni", None, window, cx);
            editor.replace_text_in_range(None, "你", window, cx);
        });
        cx.simulate_keystrokes("ctrl-enter");
        pane.update_in(cx, |view, _, _| assert!(view.paste_preview.is_none()));
    }

    #[gpui::test]
    fn rejected_paste_survives_noop_delete(app: &mut gpui::TestAppContext) {
        let (_dir, _server, pane, cx) = open_preview(app);
        cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("bad\x1b".into())));
        cx.simulate_keystrokes("ctrl-v delete ctrl-enter");
        pane.update_in(cx, |view, _, _| assert!(view.paste_preview.is_some()));
    }

    #[gpui::test]
    fn a_rejected_edit_blocks_both_submit_paths_until_replaced(app: &mut gpui::TestAppContext) {
        let (_dir, _server, pane, cx) = open_preview(app);
        for invalid in ["bad\x1btext".to_owned(), "x".repeat(MAX_INPUT_BYTES + 1)] {
            cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(invalid)));
            cx.simulate_keystrokes("ctrl-a ctrl-v");
            pane.update_in(cx, |view, _, cx| {
                let input = view.paste_preview.as_ref().unwrap().input.read(cx);
                assert!(input.validation_message().is_some());
            });
            cx.simulate_keystrokes("ctrl-enter");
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
        cx.simulate_keystrokes("ctrl-enter");
        pane.update_in(cx, |view, _, _| assert!(view.paste_preview.is_none()));
    }
}
