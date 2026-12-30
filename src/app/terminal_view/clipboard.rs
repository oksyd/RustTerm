use super::TerminalView;
use crate::app::clipboard::SelectionBuffer;
use crate::app::pane::PaneEvent;
use gpui::{AppContext, Context, Window};
use rustterm::i18n::messages as i18n_key;
use rustterm::session::{Command, MAX_INPUT_BYTES};

#[derive(Clone, Copy)]
enum CopySource {
    Selection,
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    WholeHistory,
    Block(u64, rustterm::terminal::BlockCopy),
}

fn copy_reply(
    result: Result<Option<String>, ()>,
    block: bool,
    expected_selection: bool,
) -> Result<Option<String>, &'static str> {
    match result {
        Err(()) => Err(i18n_key::TERMINAL_COPY_INTERRUPTED),
        Ok(None) if block => {
            Err(i18n_key::TERMINAL_COMMAND_OUTPUT_IS_NO_LONGER_RETAINED_OR_EXCEEDS_64_KIB)
        }
        Ok(None) if expected_selection => Err(i18n_key::TERMINAL_COPY_SELECTION_UNAVAILABLE),
        Ok(text) => Ok(text.filter(|text| !text.is_empty())),
    }
}

impl TerminalView {
    pub fn copy_selection(&mut self, cx: &mut Context<Self>) {
        self.copy_to(SelectionBuffer::Clipboard, CopySource::Selection, cx);
    }

    pub(super) fn select(&mut self, command: Command, cx: &mut Context<Self>) {
        if self.chrome_blocked(cx) || self.show_final_alternate {
            return;
        }
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        let source = if matches!(command, Command::SelectAll) {
            CopySource::WholeHistory
        } else {
            CopySource::Selection
        };
        if self.flush_motion(cx) && self.send_input(command, cx) {
            self.selection_drag = None;
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            self.copy_to(SelectionBuffer::Primary, source, cx);
        }
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    pub(super) fn copy_primary(&mut self, cx: &mut Context<Self>) {
        self.copy_to(SelectionBuffer::Primary, CopySource::Selection, cx);
    }

    pub(super) fn copy_block(
        &mut self,
        id: u64,
        part: rustterm::terminal::BlockCopy,
        cx: &mut Context<Self>,
    ) {
        self.copy_to(SelectionBuffer::Clipboard, CopySource::Block(id, part), cx);
    }

    fn copy_to(&mut self, target: SelectionBuffer, source: CopySource, cx: &mut Context<Self>) {
        match target {
            SelectionBuffer::Clipboard => self.copy_task.take(),
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            SelectionBuffer::Primary => self.primary_copy_task.take(),
        };
        if self.chrome_blocked(cx) || !self.visible || self.show_final_alternate {
            return;
        }
        if !self.flush_motion(cx) {
            return;
        }
        let Some(run) = self.runs.get(self.viewed_run) else {
            return;
        };
        let run_id = run.id();
        let generation = self.generation;
        let expected_selection = self
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.has_selection || snapshot.selection_invalidated);
        let lock_epoch = self.window_state.prompts.lock_epoch();
        let ticket = target.request(cx);
        let receipt = match source {
            CopySource::Selection => run.copy_selection(),
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            CopySource::WholeHistory => run.selection_for_paste(),
            CopySource::Block(id, part) => run.copy_command_block(id, part),
        };
        let receipt = match receipt {
            Ok(receipt) => receipt,
            Err(error) => {
                if !matches!(target, SelectionBuffer::Clipboard) {
                    ticket.publish(String::new(), cx);
                    return;
                }
                self.notices.report(rustterm::i18n::Message::with_arg(
                    i18n_key::TERMINAL_COPY_FAILED_ERROR,
                    "error",
                    rustterm::i18n::Message::from_error(error),
                ));
                cx.emit(PaneEvent::Activity);
                cx.notify();
                return;
            }
        };
        if matches!(target, SelectionBuffer::Clipboard) && self.notices.clear_error() {
            cx.emit(PaneEvent::Activity);
            cx.notify();
        }
        let task = cx.spawn(async move |this, cx| {
            let result = receipt.await.map_err(|_| ());
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation
                    && this.window_state.prompts.lock_epoch() == lock_epoch
                    && !this.window_state.is_locked()
                    && ticket.is_current(cx)
                    && (matches!(target, SelectionBuffer::Clipboard)
                        || (this.window_state.visibility.is_visible() && !this.chrome_blocked(cx)))
                    && !this.show_final_alternate
                    && this
                        .runs
                        .get(this.viewed_run)
                        .is_some_and(|run| run.id() == run_id && !run.is_evicted())
                {
                    let text = match copy_reply(
                        result,
                        matches!(source, CopySource::Block(..)),
                        expected_selection,
                    ) {
                        Ok(Some(text)) => text,
                        // An unavailable or oversized selection must not paste its predecessor.
                        Ok(None) | Err(_) if !matches!(target, SelectionBuffer::Clipboard) => {
                            String::new()
                        }
                        Ok(None) => return,
                        Err(message) => {
                            this.notices.report(message.into());
                            cx.emit(PaneEvent::Activity);
                            cx.notify();
                            return;
                        }
                    };
                    ticket.publish(text, cx);
                }
            });
        });
        match target {
            SelectionBuffer::Clipboard => self.copy_task = Some(task),
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            SelectionBuffer::Primary => self.primary_copy_task = Some(task),
        }
    }

    pub fn paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.paste_from(SelectionBuffer::Clipboard, window, cx);
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    pub(super) fn paste_primary(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // PRIMARY still contains the previous selection until the left button is released.
        if self.selection_drag.is_none() {
            self.paste_from(SelectionBuffer::Primary, window, cx);
        }
    }

    fn accepts_paste(&self, window: &Window, cx: &gpui::App) -> bool {
        self.accepts_text_input(window) && !self.input_composing(cx)
    }

    fn paste_from(&mut self, buffer: SelectionBuffer, window: &mut Window, cx: &mut Context<Self>) {
        if !self.accepts_paste(window, cx) {
            return;
        }
        self.pending_paste.take();
        if let Some(copy) = buffer.pending_paste(cx) {
            let epoch = self.window_state.prompts.lock_epoch();
            let generation = self.generation;
            self.pending_paste = Some(cx.spawn_in(window, async move |this, cx| {
                let Ok(selection) = copy.await else { return };
                crate::app::interaction::update_origin(&this, cx, |view, window, cx| {
                    if view.window_state.handle == window.window_handle()
                        && view.generation == generation
                        && view.window_state.prompts.lock_epoch() == epoch
                        && view.accepts_paste(window, cx)
                        && let Some(text) = selection.current(cx)
                    {
                        view.paste_selection(buffer, text, window, cx);
                    }
                });
            }));
            return;
        }
        if let Some(text) = buffer.read_text(cx) {
            self.paste_selection(buffer, text, window, cx);
        }
    }

    fn paste_selection(
        &mut self,
        buffer: SelectionBuffer,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if text.is_empty() && !matches!(buffer, SelectionBuffer::Clipboard) {
            self.paste_notice(i18n_key::TERMINAL_PRIMARY_PASTE_UNAVAILABLE, cx);
            return;
        }
        self.paste_text(text, window, cx);
    }

    fn paste_notice(&mut self, message: &'static str, cx: &mut Context<Self>) {
        self.notices.report(message.into());
        cx.emit(PaneEvent::Activity);
        cx.notify();
    }

    pub(super) fn paste_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_paste.take();
        if text.len() > MAX_INPUT_BYTES {
            self.paste_notice(
                i18n_key::TERMINAL_PASTE_NOT_SENT_A_SINGLE_PASTE_IS_LIMITED_TO_64,
                cx,
            );
            return;
        }
        let (text, filtered) = clean_paste(text);
        if text.is_empty() {
            if filtered {
                self.paste_notice(i18n_key::TERMINAL_CONTROL_CHARACTERS_WERE_REMOVED, cx);
            }
            return;
        }
        if !filtered
            && (!text.contains('\n')
                || (!self.settings.confirm_multiline_paste && !self.production_protected()))
        {
            self.send(Command::Paste(text), cx);
            return;
        }
        let Some(permit) = self.window_state.prompts.acquire() else {
            return;
        };
        let scroll = gpui::ScrollHandle::new();
        let input = cx.new(|cx| {
            let mut input = crate::app::text_input::TextInput::new("", false, cx);
            input.set_terminal_paste(cx);
            input.set_scroll_container(scroll.clone());
            input.set_value(&text, cx);
            input.select_prefix(0, cx);
            input
        });
        let subscription = cx.subscribe(&input, |this, input, event, cx| {
            use crate::app::text_input::InputEvent;
            if let InputEvent::Rejected(message) = event {
                let reason = match *message {
                    i18n_key::REDIS_TEXT_IS_LIMITED_TO_64_KIB => {
                        i18n_key::TERMINAL_PASTE_EDIT_TOO_LARGE
                    }
                    _ => i18n_key::TERMINAL_PASTE_EDIT_UNSUPPORTED,
                };
                input.update(cx, |input, cx| input.show_rejection(reason, cx));
            }
            if let Some(preview) = &mut this.paste_preview {
                preview.send_error = None;
                preview.interrupt_actions();
            }
        });
        // The editor consumes wheel events that move the text. Its other
        // notifications (including a caret blink) must not cancel confirmation.
        let mut offset = input.read(cx).scroll_offset();
        let observer = cx.observe(&input, move |this, input, cx| {
            let next = input.read(cx).scroll_offset();
            if next != offset
                && let Some(preview) = &mut this.paste_preview
            {
                offset = next;
                preview.interrupt_actions();
            }
            cx.notify();
        });
        let blur = cx.on_blur(&input.read(cx).focus_handle(), window, |this, _, _| {
            if let Some(preview) = &mut this.paste_preview {
                // Tab can already have moved focus to a button in this review.
                // Only the editor's Ctrl+Enter belongs to the previous focus.
                preview.confirm_pressed = false;
            }
        });
        input.read(cx).focus_handle().focus(window, cx);
        self.paste_preview = Some(super::paste_preview::PastePreview {
            input,
            trim_focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle().tab_stop(true),
            confirm_focus: cx.focus_handle().tab_stop(true),
            scroll,
            permit,
            generation: self.generation,
            run: self.runs[self.viewed_run].id(),
            filtered,
            send_error: None,
            confirm_pressed: false,
            actions_revision: 0,
            _input_subscriptions: [subscription, observer, blur],
        });
        cx.notify();
    }
}

fn clean_paste(mut clean: String) -> (String, bool) {
    if clean.contains('\r') {
        clean = crate::app::text_input::normalize_line_endings(&clean);
    }
    let original_len = clean.len();
    clean.retain(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'));
    let filtered = clean.len() != original_len;
    (clean, filtered)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use crate::app::clipboard;

    #[cfg(target_os = "linux")]
    fn middle_click(cx: &mut gpui::VisualTestContext, position: gpui::Point<gpui::Pixels>) {
        use gpui::{Modifiers, MouseButton};
        cx.simulate_mouse_down(position, MouseButton::Middle, Modifiers::none());
        cx.simulate_mouse_up(position, MouseButton::Middle, Modifiers::none());
    }

    #[gpui::test]
    fn a_fully_filtered_paste_reports_why_nothing_reached_the_terminal(
        app: &mut gpui::TestAppContext,
    ) {
        let sent = super::super::test_support::capture_terminal_input(app, |pane, cx, _| {
            for (text, warn) in [("", false), ("\x1b\x7f", true), ("safe", false)] {
                cx.update(|_, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.into()))
                });
                cx.simulate_keystrokes("ctrl-shift-v");
                cx.run_until_parked();
                assert_eq!(
                    cx.debug_bounds("terminal-dismiss-notice").is_some(),
                    warn,
                    "{text:?}"
                );
                if warn {
                    pane.read_with(cx, |view, _| {
                        assert!(view.feedback_text().unwrap().contains(rustterm::i18n::tr(
                            i18n_key::TERMINAL_CONTROL_CHARACTERS_WERE_REMOVED,
                        )));
                    });
                }
            }
        });
        assert_eq!(sent, b"safe");
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn middle_click_cannot_paste_ahead_of_an_unfinished_ime_commit(app: &mut gpui::TestAppContext) {
        use super::super::test_support::capture_terminal_input;
        use gpui::EntityInputHandler;

        let sent = capture_terminal_input(app, |pane, cx, _| {
            let position = pane.update_in(cx, |view, window, cx| {
                cx.write_to_primary(gpui::ClipboardItem::new_string("after".into()));
                view.replace_and_mark_text_in_range(None, "ni", None, window, cx);
                view.bounds.unwrap().center()
            });
            middle_click(cx, position);
            pane.update_in(cx, |view, window, cx| {
                assert!(view.composing());
                view.replace_text_in_range(None, "你", window, cx);
            });
            middle_click(cx, position);
        });
        assert_eq!(sent, "你after".as_bytes());
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn middle_click_during_a_drag_cannot_paste_the_previous_selection(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::test_support::{capture_terminal_input, wait_for_terminal};
        use gpui::{Modifiers, MouseButton};
        use std::io::Write;

        let sent = capture_terminal_input(app, |pane, cx, mut peer| {
            cx.update(|_, cx| cx.write_to_primary(gpui::ClipboardItem::new_string("old".into())));
            wait_for_terminal(pane, cx, "initial size", |view, _| {
                !view.resize.is_pending()
            });
            peer.write_all(b"\x1b[H\x1b[2Jfresh").unwrap();
            wait_for_terminal(pane, cx, "selectable text", |view, _| {
                view.snapshot.as_ref().unwrap().lines[0].cells[4].text == "h"
            });
            let [start, end] = pane.read_with(cx, |view, _| {
                let origin = view.cell_origin(view.bounds.unwrap(), 0, 0);
                [0.2, 4.8]
                    .map(|x| origin + gpui::point(view.cell_width * x, view.line_height * 0.5))
            });
            cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
            middle_click(cx, end);
            cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
            wait_for_terminal(pane, cx, "new primary selection", |_, cx| {
                SelectionBuffer::Primary.read_text(cx).as_deref() == Some("fresh")
            });
            middle_click(cx, end);
        });
        assert_eq!(sent, b"fresh");
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn select_all_then_middle_paste_uses_the_new_selection_without_changing_clipboard(
        app: &mut gpui::TestAppContext,
    ) {
        check_primary_paste(
            app,
            "new first\r\nnew second\r\n",
            |pane, window, cx| {
                pane.key_down(
                    &gpui::KeyDownEvent {
                        keystroke: gpui::Keystroke::parse("ctrl-shift-a").unwrap(),
                        is_held: false,
                        prefer_character_input: false,
                    },
                    window,
                    cx,
                );
            },
            Some("new first\nnew second"),
        );
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn oversized_select_all_cannot_replay_the_previous_primary_text(
        app: &mut gpui::TestAppContext,
    ) {
        check_primary_paste(
            app,
            &"x".repeat(MAX_INPUT_BYTES + 1),
            |pane, _, cx| pane.select(Command::SelectAll, cx),
            None,
        );
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn selecting_command_output_publishes_just_the_output(app: &mut gpui::TestAppContext) {
        check_primary_paste(
            app,
            "\x1b]133;A\x07$ \x1b]133;B\x07list\r\n\x1b]133;C\x07new first\r\nnew second\r\n\x1b]133;D;0\x07",
            |pane, _, cx| pane.select_command_output(cx),
            Some("new first\nnew second"),
        );
    }

    #[cfg(target_os = "linux")]
    fn check_primary_paste(
        app: &mut gpui::TestAppContext,
        output: &str,
        select: impl FnOnce(&mut TerminalView, &mut Window, &mut Context<TerminalView>),
        expected: Option<&str>,
    ) {
        use super::super::test_support::{connected_pair, terminal};
        use std::io::Write;
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let (session, mut peer) = connected_pair();
        let (pane, ref mut cx) = terminal(app, session, &dir);
        cx.update(|window, cx| {
            window.activate_window();
            pane.read(cx).focus.clone().focus(window, cx);
            cx.write_to_primary(gpui::ClipboardItem::new_string("old\nselection".into()));
            clipboard::write(cx, gpui::ClipboardItem::new_string("regular".into()));
        });
        cx.run_until_parked();
        // Reflow invalidates command anchors. Produce output after the initial layout.
        let deadline = Instant::now() + Duration::from_secs(4);
        while pane.update_in(cx, |pane, window, cx| {
            pane.flush_resize(window, cx);
            pane.resize.is_pending()
        }) {
            assert!(
                Instant::now() < deadline,
                "initial terminal layout did not settle"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        write!(peer, "{output}\x1b]7;file://test/ready\x07").unwrap();
        while !pane.read_with(cx, |pane, _| {
            pane.runs[0].current_directory().as_deref() == Some("/ready")
        }) {
            assert!(
                Instant::now() < deadline,
                "terminal did not receive the fixture"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        pane.update_in(cx, |pane, window, cx| {
            assert!(pane.accepts_text_input(window));
            select(pane, window, cx);
            pane.paste_primary(window, cx);
            assert!(
                pane.paste_preview.is_none(),
                "pasted the old primary selection"
            );
        });
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            cx.run_until_parked();
            if pane.read_with(cx, |view, cx| {
                let primary = SelectionBuffer::Primary.read_text(cx).unwrap();
                if let Some(expected) = expected {
                    let Some(preview) = &view.paste_preview else {
                        return false;
                    };
                    let text = preview.input.read(cx).value();
                    assert_eq!(text.trim_end(), expected);
                    assert_eq!(primary, text);
                } else {
                    assert!(view.paste_preview.is_none());
                    if primary == "old\nselection" || view.notices.error().is_none() {
                        return false;
                    }
                    assert!(primary.is_empty());
                    assert!(view.feedback_text().unwrap().contains("Ctrl+Shift+C"));
                }
                assert_eq!(cx.read_from_clipboard().unwrap().text().unwrap(), "regular");
                true
            }) {
                break;
            }
            assert!(Instant::now() < deadline, "missing middle-click paste");
            std::thread::sleep(Duration::from_millis(5));
        }
        pane.update_in(cx, |pane, _, cx| pane.close(cx));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn cross_tab_paste_waits_for_the_selected_output_and_keeps_multiline_confirmation(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::interaction::WindowState;
        use rustterm::config::{AppPaths, Settings};
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::discover(Some(dir.path().to_owned())).unwrap();
        let (_server, _, [first, second]) =
            crate::app::test_ssh::with_output(dir.path(), "new first\r\nnew second\r\n");
        app.background_executor.allow_parking();
        let (target, ref mut cx) = crate::app::test_window(app, |window, cx| {
            TerminalView::new(
                1,
                "Target".into(),
                Ok(second),
                &Settings::default(),
                WindowState::new(window, &paths),
                window,
                cx,
            )
        });
        cx.update(|window, cx| {
            window.activate_window();
            target.read(cx).focus.clone().focus(window, cx);
        });
        cx.run_until_parked();
        // Copy and paste in one UI turn so the selection reply is still in flight.
        let source = target.update_in(cx, |view, window, cx| {
            clipboard::write(cx, gpui::ClipboardItem::new_string("old\nclipboard".into()));
            let source = cx.new(|cx| {
                TerminalView::new(
                    0,
                    "Source".into(),
                    Ok(first),
                    &Settings::default(),
                    view.window_state.clone(),
                    window,
                    cx,
                )
            });
            source.update(cx, |source, cx| {
                source.send(Command::SelectAll, cx);
                source.copy_selection(cx);
                source.set_visible(false, cx);
            });
            view.paste(window, cx);
            assert!(
                view.paste_preview.is_none(),
                "pasted the previous clipboard"
            );
            source
        });
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            cx.run_until_parked();
            if let Some(text) = target.read_with(cx, |view, cx| {
                view.paste_preview
                    .as_ref()
                    .map(|p| p.input.read(cx).value().to_owned())
            }) {
                assert_eq!(text.trim_end(), "new first\nnew second");
                break;
            }
            assert!(Instant::now() < deadline, "paste did not reach the new tab");
            std::thread::sleep(Duration::from_millis(5));
        }
        source.update_in(cx, |view, _, cx| view.close(cx));
        target.update_in(cx, |view, _, cx| view.close(cx));
    }

    #[test]
    fn explicit_copy_reports_interruption_and_expiry_but_keeps_empty_selection_quiet() {
        assert_eq!(
            copy_reply(Err(()), false, true),
            Err(i18n_key::TERMINAL_COPY_INTERRUPTED)
        );
        assert_eq!(
            copy_reply(Ok(None), false, true),
            Err(i18n_key::TERMINAL_COPY_SELECTION_UNAVAILABLE)
        );
        assert_eq!(
            copy_reply(Ok(None), true, false),
            Err(i18n_key::TERMINAL_COMMAND_OUTPUT_IS_NO_LONGER_RETAINED_OR_EXCEEDS_64_KIB)
        );
        assert_eq!(copy_reply(Ok(None), false, false), Ok(None));
        assert_eq!(copy_reply(Ok(Some(String::new())), true, false), Ok(None));
        assert_eq!(
            copy_reply(Ok(Some(" \n".into())), false, true),
            Ok(Some(" \n".into()))
        );
    }

    #[test]
    fn paste_cannot_inject_a_bracketed_paste_terminator() {
        let (text, filtered) = clean_paste("a\r\nb\rc\x1b[201~\0\t".into());
        assert_eq!(text, "a\nb\nc[201~\t");
        assert!(filtered);
        assert_eq!(
            clean_paste("中文\r\n\t🙂\r".into()),
            ("中文\n\t🙂\n".into(), false)
        );
    }
}
