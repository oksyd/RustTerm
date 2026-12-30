use super::*;
use crate::app::test_window;

fn focused_input(
    app: &mut gpui::TestAppContext,
    value: &str,
    password: bool,
) -> (gpui::Entity<TextInput>, gpui::VisualTestContext) {
    test_window(app, |window, cx| {
        let mut input = TextInput::new("", password, cx);
        input.set_value(value, cx);
        window.activate_window();
        input.focus_handle().focus(window, cx);
        input
    })
}

#[gpui::test]
fn single_line_paste_treats_each_windows_line_break_as_one_space(app: &mut gpui::TestAppContext) {
    let (input, ref mut cx) = focused_input(app, "draft", false);
    cx.update(|_, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(
            "first\r\nsecond\r\n\r\nthird  word\nlast\rtab\tend".into(),
        ))
    });
    cx.simulate_keystrokes("ctrl-a ctrl-v");
    input.read_with(cx, |field, _| {
        assert_eq!(field.value(), "first second  third  word last tab end")
    });
    cx.simulate_keystrokes("ctrl-z");
    input.read_with(cx, |field, _| {
        assert_eq!(field.selected_text(), Some("draft"))
    });
}

#[gpui::test]
fn paste_waits_for_the_latest_terminal_copy_and_undo_restores_the_selection(
    app: &mut gpui::TestAppContext,
) {
    let (input, ref mut cx) = focused_input(app, "draft", false);
    let mut events = cx.cx.events(&input);
    let copy = cx.update(|_, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string("old clipboard".into()));
        crate::app::clipboard::SelectionBuffer::Clipboard.request(cx)
    });
    cx.simulate_keystrokes("ctrl-a ctrl-v enter");
    assert!(
        events.try_recv().is_err(),
        "a pending paste must not edit or submit the old value"
    );
    input.read_with(cx, |field, _| {
        assert_eq!(field.selected_text(), Some("draft"))
    });
    cx.update(|_, cx| copy.publish("new selection".into(), cx));
    cx.run_until_parked();
    input.read_with(cx, |field, _| assert_eq!(field.value(), "new selection"));
    assert!(matches!(events.try_recv(), Ok(InputEvent::Changed)));
    assert!(events.try_recv().is_err());
    cx.simulate_keystrokes("ctrl-z");
    input.read_with(cx, |field, _| {
        assert_eq!(field.selected_text(), Some("draft"))
    });
}

#[gpui::test]
fn undo_cancels_a_pending_paste_even_without_prior_edits(app: &mut gpui::TestAppContext) {
    let (input, ref mut cx) = focused_input(app, "server", false);
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("ctrl-a ctrl-v ctrl-z");
    cx.update(|_, cx| copy.publish("late".into(), cx));
    cx.run_until_parked();
    input.read_with(cx, |field, _| {
        assert_eq!(field.value(), "server");
        assert_eq!(field.selected_text(), Some("server"));
    });
}

#[gpui::test]
fn undo_of_a_pending_paste_does_not_undo_the_previous_edit(app: &mut gpui::TestAppContext) {
    let (input, ref mut cx) = focused_input(app, "server", false);
    cx.simulate_input("2");
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("shift-insert ctrl-z");
    cx.update(|_, cx| copy.publish("late".into(), cx));
    cx.run_until_parked();
    input.read_with(cx, |field, _| assert_eq!(field.value(), "server2"));
    cx.simulate_keystrokes("ctrl-z");
    input.read_with(cx, |field, _| assert_eq!(field.value(), "server"));
}

#[gpui::test]
fn unhandled_keys_leave_the_pending_paste_on_its_original_selection(
    app: &mut gpui::TestAppContext,
) {
    let (input, ref mut cx) = focused_input(app, "draft", false);
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("ctrl-a ctrl-v f3 ctrl-shift-space");
    cx.update(|_, cx| copy.publish("replacement".into(), cx));
    cx.run_until_parked();
    input.read_with(cx, |field, _| assert_eq!(field.value(), "replacement"));
}

#[gpui::test]
fn a_delayed_paste_cannot_follow_a_changed_selection_or_refocused_field(
    app: &mut gpui::TestAppContext,
) {
    let (input, ref mut cx) = focused_input(app, "draft", false);
    for action in ["left", "type", "refocus"] {
        input.update(cx, |field, cx| field.set_value("draft", cx));
        let copy = cx.update(|_, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string("old clipboard".into()));
            crate::app::clipboard::SelectionBuffer::Clipboard.request(cx)
        });
        cx.simulate_keystrokes("shift-insert");
        match action {
            "left" => cx.simulate_keystrokes("left"),
            "type" => cx.simulate_input("x"),
            _ => {
                cx.update(|window, cx| window.blur(cx));
                input.update_in(cx, |field, window, cx| {
                    field.focus_handle().focus(window, cx)
                });
            }
        }
        cx.update(|_, cx| copy.publish("late".into(), cx));
        cx.run_until_parked();
        input.read_with(cx, |field, _| {
            assert_eq!(
                field.value(),
                if action == "type" { "draftx" } else { "draft" }
            );
        });
    }
}

#[gpui::test]
fn retyping_the_same_value_resolves_a_rejected_edit(app: &mut gpui::TestAppContext) {
    let (input, ref mut cx) = focused_input(app, "server.example", false);
    input.update(cx, |field, cx| {
        field.show_rejection(i18n_key::REDIS_TEXT_IS_LIMITED_TO_64_KIB, cx)
    });
    cx.simulate_keystrokes("ctrl-a");
    input.update_in(cx, |field, window, cx| {
        field.replace_text_in_range(None, "server.example", window, cx)
    });
    input.read_with(cx, |field, _| {
        assert_eq!(field.value(), "server.example");
        assert!(field.validation_message().is_none());
    });
}

#[gpui::test]
fn keyboard_edit_menu_reveals_paste_on_open_and_keeps_it_visible_on_resize(
    app: &mut gpui::TestAppContext,
) {
    let (input, ref mut cx) = focused_input(app, "host", false);
    cx.cx
        .write_to_clipboard(ClipboardItem::new_string(".example".into()));
    let compact = size(px(310.), px(120.));
    for resize in [false, true] {
        cx.simulate_resize(if resize {
            size(px(420.), px(360.))
        } else {
            compact
        });
        cx.simulate_keystrokes("end shift-f10");
        cx.run_until_parked();
        if resize {
            cx.simulate_resize(compact);
            cx.run_until_parked();
        }
        let paste = cx.debug_bounds("input-edit-paste").unwrap();
        let viewport = gpui::Bounds::new(point(px(0.), px(0.)), compact);
        assert!(
            ui::fully_visible(paste, viewport),
            "resize={resize}: {paste:?} outside {viewport:?}"
        );
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        input.read_with(cx, |field, _| assert_eq!(field.value(), "host.example"));
        input.update(cx, |field, cx| field.set_value("host", cx));
    }
}

#[gpui::test]
fn edit_menu_cut_and_undo_keep_the_original_selection(app: &mut gpui::TestAppContext) {
    let (input, ref mut cx) = focused_input(app, "server.example", false);
    cx.simulate_resize(size(px(302.), px(210.)));
    cx.simulate_keystrokes("ctrl-a");
    cx.run_until_parked();
    let pos = input.read_with(cx, |input, _| {
        input.bounds.unwrap().origin + point(px(8.), px(6.))
    });
    cx.simulate_mouse_down(pos, MouseButton::Right, Default::default());
    cx.simulate_mouse_up(pos, MouseButton::Right, Default::default());
    cx.run_until_parked();
    let cut = cx
        .debug_bounds("input-edit-cut")
        .expect("missing Cut on right-click");
    cx.simulate_click(cut.center(), Default::default());
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()))
            .as_deref(),
        Some("server.example")
    );
    input.read_with(cx, |field, _| assert!(field.value().is_empty()));
    assert!(cx.debug_bounds("input-edit-cut").is_none());
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    let undo = cx.debug_bounds("input-edit-undo").unwrap();
    cx.simulate_click(undo.center(), Default::default());
    cx.run_until_parked();
    input.read_with(cx, |field, _| {
        assert_eq!(field.selected_text(), Some("server.example"))
    });
    cx.simulate_keystrokes("ctrl-y");
    input.read_with(cx, |field, _| assert_eq!(field.value(), ""));
}

#[gpui::test]
fn edit_menu_respects_protected_and_read_only_fields(app: &mut gpui::TestAppContext) {
    let (input, ref mut cx) = focused_input(app, "old", true);
    cx.cx
        .write_to_clipboard(ClipboardItem::new_string("new".into()));
    cx.simulate_keystrokes("ctrl-a shift-f10");
    cx.run_until_parked();
    assert!(cx.debug_bounds("input-edit-copy").is_none());
    assert!(cx.debug_bounds("input-edit-cut").is_none());
    assert!(cx.debug_bounds("input-edit-undo").is_none());
    let paste = cx
        .debug_bounds("input-edit-paste")
        .expect("missing Paste in password field");
    cx.simulate_click(paste.center(), Default::default());
    cx.run_until_parked();
    input.read_with(cx, |field, _| assert_eq!(field.value(), "new"));

    let (input, ref mut cx) = focused_input(app, "preview", false);
    input.update(&mut cx.cx, |field, cx| field.set_read_only(true, cx));
    cx.simulate_keystrokes("ctrl-a shift-f10");
    cx.run_until_parked();
    assert!(cx.debug_bounds("input-edit-copy").is_some());
    assert!(cx.debug_bounds("input-edit-paste").is_none());
    assert!(cx.debug_bounds("input-edit-cut").is_none());
    cx.simulate_keystrokes("home enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("input-edit-copy").is_none());
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()))
            .as_deref(),
        Some("preview")
    );
}

#[gpui::test]
fn dragging_from_copy_to_cut_does_not_change_what_enter_does(app: &mut gpui::TestAppContext) {
    let (input, ref mut cx) = focused_input(app, "server.example", false);
    cx.simulate_keystrokes("ctrl-a shift-f10");
    cx.run_until_parked();
    let copy = cx.debug_bounds("input-edit-copy").unwrap().center();
    let cut = cx.debug_bounds("input-edit-cut").unwrap().center();
    cx.simulate_mouse_move(copy, None, Default::default());
    cx.simulate_mouse_down(copy, MouseButton::Left, Default::default());
    cx.simulate_mouse_move(cut, MouseButton::Left, Default::default());
    cx.simulate_mouse_up(cut, MouseButton::Left, Default::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("input-edit-copy").is_some());
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    input.read_with(cx, |field, _| assert_eq!(field.value(), "server.example"));
    assert_eq!(
        cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()))
            .as_deref(),
        Some("server.example")
    );
}

#[gpui::test]
fn edit_menu_expires_when_the_field_becomes_read_only_or_inactive(app: &mut gpui::TestAppContext) {
    let (input, ref mut cx) = focused_input(app, "server", false);
    cx.simulate_keystrokes("ctrl-a shift-f10");
    cx.run_until_parked();
    assert!(cx.debug_bounds("input-edit-cut").is_some());
    input.update(&mut cx.cx, |field, cx| field.set_read_only(true, cx));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("input-edit-copy").is_none(),
        "stale menu survived a change to read-only"
    );
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    assert!(cx.debug_bounds("input-edit-copy").is_some());
    cx.deactivate_window();
    cx.run_until_parked();
    assert!(cx.debug_bounds("input-edit-copy").is_none());
}

#[gpui::test]
fn edit_menu_stays_open_when_the_menu_key_repeats(app: &mut gpui::TestAppContext) {
    let (_input, ref mut cx) = focused_input(app, "value", false);
    for is_held in [false, true] {
        cx.simulate_event(KeyDownEvent {
            keystroke: gpui::Keystroke::parse("shift-f10").unwrap(),
            is_held,
            prefer_character_input: false,
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("input-edit-paste").is_some());
    }
}

#[gpui::test]
fn edit_menu_holding_enter_after_paste_never_submits_a_form(app: &mut gpui::TestAppContext) {
    let (input, ref mut cx) = focused_input(app, "old", false);
    let mut events = cx.cx.events(&input);
    cx.cx
        .write_to_clipboard(ClipboardItem::new_string("replacement".into()));
    cx.simulate_keystrokes("ctrl-a shift-f10");
    cx.run_until_parked();
    cx.simulate_keystrokes("end up");
    for is_held in [false, true] {
        cx.simulate_event(KeyDownEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
            is_held,
            prefer_character_input: false,
        });
        cx.run_until_parked();
    }
    input.read_with(cx, |field, _| assert_eq!(field.value(), "replacement"));
    assert!(matches!(events.try_recv(), Ok(InputEvent::Changed)));
    assert!(
        events.try_recv().is_err(),
        "holding Enter submitted the form"
    );
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    cx.simulate_keystrokes("enter");
    assert!(matches!(events.try_recv(), Ok(InputEvent::Submit)));
}

#[gpui::test]
fn alt_shortcuts_preserve_the_selection_and_allow_altgr_text(app: &mut gpui::TestAppContext) {
    let (input, ref mut cx) = focused_input(app, "/srv/release", false);
    cx.simulate_keystrokes("ctrl-a");
    for key in [
        "alt-backspace",
        "alt-delete",
        "alt-left",
        "alt-right",
        "alt-home",
        "alt-end",
    ] {
        cx.simulate_keystrokes(key);
        input.read_with(cx, |field, _| {
            assert_eq!(field.selected_text(), Some("/srv/release"), "{key}");
        });
    }
    let mut keystroke = gpui::Keystroke::parse("ctrl-alt-q").unwrap();
    keystroke.key_char = Some("@".into());
    cx.simulate_event(KeyDownEvent {
        keystroke,
        is_held: false,
        prefer_character_input: false,
    });
    input.read_with(cx, |field, _| assert_eq!(field.value(), "@"));
}

#[gpui::test]
fn native_altgr_waits_for_composed_text_even_in_password_fields(app: &mut gpui::TestAppContext) {
    for password in [false, true] {
        let (input, ref mut cx) = focused_input(app, "draft", password);
        cx.simulate_keystrokes("ctrl-a");
        let mut keystroke = gpui::Keystroke::parse("ctrl-alt-7").unwrap();
        keystroke.key_char = Some("`".into());
        let dead_key = gpui::PlatformInput::KeyDown(KeyDownEvent {
            keystroke,
            is_held: false,
            prefer_character_input: true,
        });
        let result = cx.update(|window, cx| window.dispatch_event(dead_key, cx));
        assert!(result.propagate, "Windows must receive the dead key");
        input.read_with(cx, |field, _| assert_eq!(field.value(), "draft"));
        input.update_in(cx, |field, window, cx| {
            field.replace_text_in_range(None, "è", window, cx);
            assert_eq!(field.value(), "è");
        });
    }
}

#[gpui::test]
fn modified_enter_preserves_single_line_fields_and_sql_shortcuts(app: &mut gpui::TestAppContext) {
    let (input, ref mut cx) = focused_input(app, "SELECT 1", false);
    let mut events = cx.cx.events(&input);
    cx.simulate_keystrokes("ctrl-a alt-enter shift-enter");
    input.read_with(cx, |field, _| {
        assert_eq!(field.selected_text(), Some("SELECT 1"))
    });
    assert!(events.try_recv().is_err());
    cx.simulate_keystrokes("enter");
    assert!(matches!(events.try_recv(), Ok(InputEvent::Submit)));

    input.update(cx, |field, cx| {
        field.set_sql_editor(
            SqlCompletions::new(rustterm::config::SqlEngine::Postgres, vec![]),
            cx,
        );
    });
    cx.simulate_keystrokes("ctrl-a alt-enter");
    input.read_with(cx, |field, _| {
        assert_eq!(field.selected_text(), Some("SELECT 1"))
    });
    assert!(events.try_recv().is_err());
    cx.simulate_keystrokes("ctrl-enter");
    assert!(matches!(events.try_recv(), Ok(InputEvent::Submit)));
    cx.simulate_keystrokes("end enter shift-enter");
    input.read_with(cx, |field, _| assert_eq!(field.value(), "SELECT 1\n\n"));
}

#[gpui::test]
fn paste_shortcuts_insert_once_per_press(app: &mut gpui::TestAppContext) {
    let (input, ref mut cx) = focused_input(app, "", false);
    cx.cx
        .write_to_clipboard(ClipboardItem::new_string("x".into()));
    for shortcut in [
        "ctrl-v",
        "ctrl-shift-v",
        "cmd-v",
        "cmd-shift-v",
        "shift-insert",
    ] {
        input.update(cx, |field, cx| field.clear(cx));
        let keystroke = gpui::Keystroke::parse(shortcut).unwrap();
        for is_held in [false, true, true] {
            cx.simulate_event(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held,
                prefer_character_input: false,
            });
        }
        input.read_with(cx, |field, _| assert_eq!(field.value(), "x", "{shortcut}"));
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
        cx.simulate_keystrokes(shortcut);
        input.read_with(cx, |field, _| assert_eq!(field.value(), "xx", "{shortcut}"));
        cx.simulate_keystrokes("ctrl-z");
        input.read_with(cx, |field, _| assert_eq!(field.value(), "x", "{shortcut}"));
    }
}

#[gpui::test]
fn releasing_shift_after_cut_does_not_delete_more_text(app: &mut gpui::TestAppContext) {
    let (input, ref mut cx) = focused_input(app, "old.host", false);
    cx.simulate_keystrokes("home shift-right shift-right shift-right shift-delete");
    input.read_with(cx, |field, _| assert_eq!(field.value(), ".host"));
    crate::app::repeat_key(cx, "delete");
    input.read_with(cx, |field, _| assert_eq!(field.value(), ".host"));
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("delete").unwrap(),
    });
    cx.simulate_keystrokes("delete");
    crate::app::repeat_key(cx, "delete");
    input.read_with(cx, |field, _| assert_eq!(field.value(), "ost"));
}

#[gpui::test]
fn holding_insert_cannot_change_copy_into_paste_or_paste_into_copy(app: &mut gpui::TestAppContext) {
    let (input, ref mut cx) = focused_input(app, "host", false);
    cx.simulate_keystrokes("ctrl-a ctrl-insert end");
    crate::app::repeat_key(cx, "shift-insert");
    input.read_with(cx, |field, _| assert_eq!(field.value(), "host"));
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("insert").unwrap(),
    });
    cx.simulate_keystrokes("shift-insert shift-left");
    crate::app::repeat_key(cx, "ctrl-insert");
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
            .as_deref(),
        Some("host")
    );
}

#[gpui::test]
fn edit_insert_shortcuts_share_clipboard_and_history(app: &mut gpui::TestAppContext) {
    let (input, ref mut cx) = focused_input(app, "client", false);
    cx.simulate_keystrokes("ctrl-a ctrl-insert end shift-insert");
    input.read_with(cx, |field, _| assert_eq!(field.value(), "clientclient"));
    cx.simulate_keystrokes("shift-left shift-delete ctrl-z");
    input.read_with(cx, |field, _| assert_eq!(field.selected_text(), Some("t")));
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()))
            .as_deref(),
        Some("t")
    );
}

#[gpui::test]
fn continuous_sql_edits_reuse_the_working_text_and_keep_undo_boundaries(
    app: &mut gpui::TestAppContext,
) {
    let (input, ref mut cx) = focused_input(app, "", false);
    let sql = "SELECT 1234;\n".repeat(512);
    input.update_in(cx, |field, window, cx| {
        field.set_sql_editor(
            SqlCompletions::new(rustterm::config::SqlEngine::Postgres, vec![]),
            cx,
        );
        field.set_value(&sql, cx);
        field.replace_text_in_range(None, "a", window, cx);
        let typing = field.content.as_ptr();
        for ch in ["b", "c", "d"] {
            field.replace_text_in_range(None, ch, window, cx);
            assert_eq!(
                field.content.as_ptr(),
                typing,
                "typing rebuilt the document"
            );
        }
        assert_eq!(field.value(), format!("{sql}abcd"));
        field.replace_and_mark_text_in_range(None, "ni", None, window, cx);
        let composing = field.content.as_ptr();
        field.replace_and_mark_text_in_range(None, "nin", None, window, cx);
        assert_eq!(
            field.content.as_ptr(),
            composing,
            "preedit rebuilt the document"
        );
        field.replace_text_in_range(None, "您", window, cx);
        assert_eq!(field.value(), format!("{sql}abcd您"));
        field.restore_edit(false, cx);
        assert_eq!(field.value(), format!("{sql}abcd"));
        field.restore_edit(false, cx);
        assert_eq!(field.value(), sql);
        field.restore_edit(true, cx);
        assert_eq!(field.value(), format!("{sql}abcd"));
    });
    cx.simulate_keystrokes("backspace");
    let deleting = input.read_with(cx, |field, _| field.content.as_ptr());
    cx.simulate_keystrokes("backspace backspace");
    input.read_with(cx, |field, _| {
        assert_eq!(field.value(), format!("{sql}a"));
        assert_eq!(
            field.content.as_ptr(),
            deleting,
            "deleting rebuilt the document"
        );
    });
    cx.simulate_keystrokes("ctrl-z");
    input.read_with(cx, |field, _| {
        assert_eq!(field.value(), format!("{sql}abcd"))
    });
}

#[gpui::test]
fn a_typing_burst_that_grows_the_buffer_is_one_undo_step(app: &mut gpui::TestAppContext) {
    let (input, ref mut cx) = focused_input(app, "prefix", false);
    input.update_in(cx, |field, window, cx| {
        for _ in 0..32 {
            field.replace_text_in_range(None, "词", window, cx);
        }
        field.restore_edit(false, cx);
        assert_eq!(field.value(), "prefix");
        field.restore_edit(true, cx);
        assert_eq!(field.value(), format!("prefix{}", "词".repeat(32)));
    });
}

#[gpui::test]
fn edit_history_preserves_selection_and_groups_typing_separately_from_paste(
    app: &mut gpui::TestAppContext,
) {
    let (input, ref mut cx) = focused_input(app, "/srv/旧", false);
    cx.simulate_keystrokes("shift-left");
    cx.simulate_input("a");
    cx.simulate_input("b");
    cx.simulate_input("c");
    cx.cx
        .write_to_clipboard(ClipboardItem::new_string("!".into()));
    cx.simulate_keystrokes("ctrl-v ctrl-z");
    input.read_with(cx, |field, _| assert_eq!(field.value(), "/srv/abc"));
    cx.simulate_keystrokes("ctrl-z");
    input.read_with(cx, |field, _| {
        assert_eq!(field.value(), "/srv/旧");
        assert_eq!(field.selected_text(), Some("旧"));
        assert!(field.cursor < field.anchor);
    });
    cx.simulate_keystrokes("ctrl-shift-z ctrl-y");
    input.read_with(cx, |field, _| assert_eq!(field.value(), "/srv/abc!"));
    cx.simulate_keystrokes("ctrl-z");
    cx.simulate_input("x");
    cx.simulate_keystrokes("ctrl-y");
    input.read_with(cx, |field, _| assert_eq!(field.value(), "/srv/abcx"));
}

#[gpui::test]
fn cancelling_ime_preserves_selected_text_and_undo_history(app: &mut gpui::TestAppContext) {
    let (input, ref mut cx) = focused_input(app, "build ", false);
    cx.simulate_input("旧");
    cx.simulate_keystrokes("shift-left");
    let mut events = cx.cx.events(&input);
    for explicit_range in [false, true] {
        input.update_in(cx, |field, window, cx| {
            field.replace_and_mark_text_in_range(None, "xin", None, window, cx);
            let marked = field.marked_text_range(window, cx).unwrap();
            field.replace_text_in_range(explicit_range.then_some(marked), "", window, cx);
            assert!(!field.is_composing());
            assert_eq!(field.value(), "build 旧");
            assert_eq!(field.selected_text(), Some("旧"));
        });
    }
    assert!(events.try_recv().is_err());
    cx.simulate_keystrokes("ctrl-z");
    input.read_with(cx, |field, _| assert_eq!(field.value(), "build "));
}

#[gpui::test]
fn rejected_ime_commit_restores_the_selection_for_retry(app: &mut gpui::TestAppContext) {
    let (input, ref mut cx) = focused_input(app, "build 旧", false);
    cx.simulate_keystrokes("shift-left");
    let mut events = cx.cx.events(&input);
    input.update_in(cx, |field, window, cx| {
        field.replace_and_mark_text_in_range(None, "xin", None, window, cx);
        let oversized = "新".repeat(MAX_INPUT_BYTES / 3);
        field.replace_text_in_range(None, &oversized, window, cx);
        assert!(!field.has_pending_input());
        assert_eq!(field.selected_text(), Some("旧"));
        assert!(field.accepted_value().is_none());
    });
    assert!(matches!(events.try_recv(), Ok(InputEvent::Rejected(_))));
    assert!(events.try_recv().is_err());
    cx.simulate_input("新");
    input.read_with(cx, |field, _| {
        assert_eq!(field.accepted_value(), Some("build 新"))
    });
    cx.simulate_keystrokes("ctrl-z");
    input.read_with(cx, |field, _| {
        assert_eq!(field.value(), "build 旧");
        assert_eq!(field.selected_text(), Some("旧"));
    });
}

#[gpui::test]
fn edit_history_commits_ime_once_and_does_not_replay_cancelled_preedit(
    app: &mut gpui::TestAppContext,
) {
    let (input, ref mut cx) = focused_input(app, "build X", false);
    cx.simulate_keystrokes("shift-left");
    input.update_in(cx, |field, window, cx| {
        for preedit in ["n", "ni"] {
            field.replace_and_mark_text_in_range(None, preedit, None, window, cx);
        }
        field.replace_text_in_range(None, "你", window, cx);
        field.replace_and_mark_text_in_range(None, "hao", None, window, cx);
    });
    cx.simulate_keystrokes("escape ctrl-z");
    input.read_with(cx, |field, _| {
        assert_eq!(field.value(), "build X");
        assert_eq!(field.selected_text(), Some("X"));
    });
    cx.simulate_keystrokes("ctrl-y");
    input.read_with(cx, |field, _| assert_eq!(field.value(), "build 你"));
}

#[gpui::test]
fn edit_history_stops_at_value_resets_read_only_and_password_fields(
    app: &mut gpui::TestAppContext,
) {
    for password in [false, true] {
        let (input, ref mut cx) = focused_input(app, "start", password);
        cx.simulate_input("!");
        cx.simulate_keystrokes("ctrl-z");
        input.read_with(cx, |field, _| {
            assert_eq!(field.value(), if password { "start!" } else { "start" })
        });
        input.update(&mut cx.cx, |field, cx| field.set_value("new", cx));
        cx.simulate_keystrokes("ctrl-y ctrl-z");
        input.read_with(cx, |field, _| assert_eq!(field.value(), "new"));
        cx.simulate_input("!");
        input.update(&mut cx.cx, |field, cx| field.set_read_only(true, cx));
        cx.simulate_keystrokes("ctrl-z");
        input.read_with(cx, |field, _| assert_eq!(field.value(), "new!"));
    }
}

#[gpui::test]
fn edit_history_groups_repeated_deletions_but_not_earlier_typing(app: &mut gpui::TestAppContext) {
    let (input, ref mut cx) = focused_input(app, "item", false);
    cx.simulate_input("a");
    cx.simulate_input("b");
    cx.simulate_keystrokes("backspace backspace ctrl-z");
    input.read_with(cx, |field, _| assert_eq!(field.value(), "itemab"));
    cx.simulate_keystrokes("ctrl-z");
    input.read_with(cx, |field, _| assert_eq!(field.value(), "item"));
    cx.simulate_keystrokes("home delete delete");
    input.read_with(cx, |field, _| assert_eq!(field.value(), "em"));
    cx.simulate_keystrokes("ctrl-z");
    input.read_with(cx, |field, _| assert_eq!(field.value(), "item"));
}

#[gpui::test]
fn edit_history_cannot_restore_a_line_break_in_a_single_line_cell(app: &mut gpui::TestAppContext) {
    let (input, ref mut cx) = test_window(app, |window, cx| {
        let mut input = TextInput::new("", false, cx);
        input.set_literal(true, cx);
        input.set_value("first\nsecond", cx);
        window.activate_window();
        input.focus_handle().focus(window, cx);
        input
    });
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("cell");
    input.update(&mut cx.cx, |field, cx| field.set_inline_literal(cx));
    cx.simulate_keystrokes("ctrl-z");
    input.read_with(cx, |field, _| assert_eq!(field.value(), "cell"));
}

#[gpui::test]
fn sql_line_and_token_indexes_track_edits_composition_and_undo(app: &mut gpui::TestAppContext) {
    use rustterm::{config::SqlEngine, database::sql::lex};

    let (input, ref mut cx) = focused_input(app, "", false);
    let check = |input: &TextInput, expected: &str| {
        assert_eq!(input.content.as_str(), expected);
        let offsets: Vec<_> = expected.match_indices('\n').map(|(i, _)| i).collect();
        assert_eq!(input.line_breaks, offsets);
        assert_eq!(
            input.sql.as_ref().unwrap().tokens,
            lex(expected, SqlEngine::Postgres)
        );
    };
    input.update_in(cx, |input, window, cx| {
        input.set_sql_editor(SqlCompletions::new(SqlEngine::Postgres, vec![]), cx);
        input.set_value("SELECT 1;\nSELECT 2;\n", cx);
        input.replace(7..10, "名;\n\n", cx);
        check(input, "SELECT 名;\n\nSELECT 2;\n");
        input.replace_and_mark_text_in_range(Some(7..11), "字", None, window, cx);
        check(input, "SELECT 字SELECT 2;\n");
        input.replace_and_mark_text_in_range(None, "字段", None, window, cx);
        check(input, "SELECT 字段SELECT 2;\n");
        input.cancel_composition();
        check(input, "SELECT 名;\n\nSELECT 2;\n");
        input.restore_edit(false, cx);
        check(input, "SELECT 1;\nSELECT 2;\n");
        input.restore_edit(true, cx);
        check(input, "SELECT 名;\n\nSELECT 2;\n");
    });
}

#[gpui::test]
fn edit_history_treats_sql_completion_as_a_single_edit(app: &mut gpui::TestAppContext) {
    let (input, ref mut cx) = test_window(app, |window, cx| {
        let mut input = TextInput::new("", false, cx);
        input.set_sql_editor(
            SqlCompletions::new(
                rustterm::config::SqlEngine::Postgres,
                vec!["customers".into()],
            ),
            cx,
        );
        input.set_value("SELECT * FROM cu", cx);
        window.activate_window();
        input.focus_handle().focus(window, cx);
        input
    });
    cx.simulate_keystrokes("ctrl-space enter");
    input.read_with(cx, |field, _| {
        assert_eq!(field.execution_sql(), Ok("SELECT * FROM customers"))
    });
    cx.simulate_keystrokes("ctrl-z");
    input.read_with(cx, |field, _| {
        assert_eq!(field.execution_sql(), Ok("SELECT * FROM cu"))
    });
    cx.simulate_keystrokes("ctrl-shift-z");
    input.read_with(cx, |field, _| {
        assert_eq!(field.execution_sql(), Ok("SELECT * FROM customers"))
    });
}

#[gpui::test]
fn edit_history_pauses_and_navigation_start_a_new_step(app: &mut gpui::TestAppContext) {
    let (input, ref mut cx) = focused_input(app, "", false);
    cx.simulate_input("a");
    cx.background_executor
        .advance_clock(std::time::Duration::from_secs(1));
    cx.simulate_input("b");
    cx.simulate_keystrokes("left right");
    cx.simulate_input("c");
    for expected in ["ab", "a", ""] {
        cx.simulate_keystrokes("ctrl-z");
        input.read_with(cx, |field, _| assert_eq!(field.value(), expected));
    }
}
