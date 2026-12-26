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
fn edit_history_treats_sql_completion_as_a_single_edit(app: &mut gpui::TestAppContext) {
    let (input, ref mut cx) = test_window(app, |window, cx| {
        let mut input = TextInput::new("", false, cx);
        input.set_sql_dialect(rustterm::config::SqlEngine::Postgres, cx);
        input.set_sql_completions(vec!["customers".into()], cx);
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
