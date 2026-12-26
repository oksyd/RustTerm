use super::*;

#[gpui::test]
fn vertical_selection_recovers_its_column_after_empty_and_short_lines(
    app: &mut gpui::TestAppContext,
) {
    let (input, cx) = app.add_window_view(|window, cx| {
        let mut input = TextInput::new("", false, cx);
        input.set_terminal_paste(cx);
        input.set_value("a中e\u{301}\n\nx\n123456", cx);
        window.activate_window();
        input.focus_handle().focus(window, cx);
        input
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-home end shift-down shift-down shift-down");
    input.read_with(cx, |field, _| {
        assert_eq!(field.selected_text(), Some("\n\nx\n123"))
    });
    cx.simulate_keystrokes("shift-up shift-up shift-up");
    input.read_with(cx, |field, _| assert_eq!(field.selected_text(), None));
    cx.simulate_keystrokes("left down down down");
    cx.simulate_input("!");
    input.read_with(cx, |field, _| assert!(field.value().ends_with("12!3456")));
    cx.simulate_keystrokes("up up up");
    cx.simulate_input("!");
    input.read_with(cx, |field, _| {
        assert!(field.value().starts_with("a中e\u{301}!"))
    });
}

#[gpui::test]
fn word_keys_edit_a_path_component_and_preserve_the_selection_anchor(
    app: &mut gpui::TestAppContext,
) {
    let (input, cx) = app.add_window_view(|window, cx| {
        let mut input = TextInput::new("", false, cx);
        input.set_value("/srv/logs/e\u{301}quipe", cx);
        window.activate_window();
        input.focus_handle().focus(window, cx);
        input
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-shift-left");
    input.read_with(cx, |field, _| {
        assert_eq!(field.selected_text(), Some("e\u{301}quipe"))
    });
    cx.simulate_keystrokes("ctrl-shift-right");
    input.read_with(cx, |field, _| assert_eq!(field.selected_text(), None));
    cx.simulate_keystrokes("ctrl-backspace");
    input.read_with(cx, |field, _| assert_eq!(field.value(), "/srv/logs/"));
    cx.simulate_keystrokes("shift-left ctrl-delete");
    input.read_with(cx, |field, _| assert_eq!(field.value(), "/srv/logs"));
    cx.simulate_keystrokes("ctrl-left");
    cx.simulate_input("old_");
    input.read_with(cx, |field, _| assert_eq!(field.value(), "/srv/old_logs"));
}

#[gpui::test]
fn word_deletion_stops_at_line_breaks_and_respects_read_only_and_preedit(
    app: &mut gpui::TestAppContext,
) {
    let (input, cx) = app.add_window_view(|window, cx| {
        let input = TextInput::read_only_preview("alpha   beta\n下一行", cx);
        window.activate_window();
        input.focus_handle().focus(window, cx);
        input
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-right ctrl-delete ctrl-shift-right");
    input.read_with(cx, |field, _| {
        assert_eq!(field.selected_text(), Some("beta"))
    });
    input.update_in(cx, |field, _, cx| field.set_read_only(false, cx));
    cx.simulate_keystrokes("left ctrl-delete");
    input.read_with(cx, |field, _| assert_eq!(field.value(), "alpha   \n下一行"));
    cx.simulate_keystrokes("ctrl-delete");
    input.read_with(cx, |field, _| assert_eq!(field.value(), "alpha   下一行"));
    input.update_in(cx, |field, window, cx| {
        field.replace_and_mark_text_in_range(None, "ni", None, window, cx);
    });
    cx.simulate_keystrokes("ctrl-left ctrl-backspace");
    input.read_with(cx, |field, _| {
        assert!(field.is_composing());
        assert_eq!(field.value(), "alpha   下一行");
        assert_eq!(field.content.as_str(), "alpha   ni下一行");
    });
}

#[gpui::test]
fn repeated_clicks_and_drags_select_whole_words_or_lines(app: &mut gpui::TestAppContext) {
    let (input, cx) = app.add_window_view(|window, cx| {
        let input = TextInput::read_only_preview("first\none two three\nlast", cx);
        window.activate_window();
        input.focus_handle().focus(window, cx);
        input
    });
    cx.run_until_parked();
    let [one, two, three] = input.read_with(cx, |field, _| {
        let line = &field.layout[1];
        let origin = field.bounds.unwrap().origin;
        [1, 7, 10].map(|index| origin + point(line.shaped.x_for_index(index) - px(1.), px(30.)))
    });
    let press = |click_count| MouseDownEvent {
        position: two,
        modifiers: Default::default(),
        button: MouseButton::Left,
        click_count,
        first_mouse: false,
    };
    cx.simulate_event(press(2));
    input.read_with(cx, |field, _| {
        assert_eq!(field.selected_text(), Some("two"))
    });
    cx.simulate_mouse_move(three, MouseButton::Left, Default::default());
    input.read_with(cx, |field, _| {
        assert_eq!(field.selected_text(), Some("two three"))
    });
    cx.simulate_mouse_move(one, MouseButton::Left, Default::default());
    input.read_with(cx, |field, _| {
        assert_eq!(field.selected_text(), Some("one two"))
    });
    cx.simulate_mouse_up(one, MouseButton::Left, Default::default());
    cx.simulate_event(press(3));
    input.read_with(cx, |field, _| {
        assert_eq!(field.selected_text(), Some("one two three"))
    });
    cx.simulate_mouse_up(two, MouseButton::Left, Default::default());
    let unused_row = point(one.x, one.y + px(60.));
    cx.simulate_event(MouseDownEvent {
        position: unused_row,
        ..press(2)
    });
    input.read_with(cx, |field, _| {
        assert_eq!(field.selected_text(), None, "clicked below the final line");
        assert_eq!(field.cursor, field.value().len());
    });
    cx.simulate_mouse_up(unused_row, MouseButton::Left, Default::default());
    let trailing_space = input.read_with(cx, |field, _| {
        let bounds = field.bounds.unwrap();
        point(bounds.right() - px(10.), two.y)
    });
    cx.simulate_event(MouseDownEvent {
        position: trailing_space,
        ..press(2)
    });
    input.read_with(cx, |field, _| {
        assert_eq!(field.selected_text(), None, "clicked beyond the last glyph");
        assert_eq!(field.cursor, "first\none two three".len());
    });
    cx.simulate_mouse_up(trailing_space, MouseButton::Left, Default::default());
    cx.simulate_keystrokes("ctrl-a");
    input.read_with(cx, |field, _| {
        assert_eq!(field.selected_text(), Some(field.value()))
    });
}

#[gpui::test]
fn secret_fields_are_a_single_opaque_word(app: &mut gpui::TestAppContext) {
    let (input, cx) = app.add_window_view(|window, cx| {
        let mut input = TextInput::new("", true, cx);
        input.set_value("a word/123", cx);
        window.activate_window();
        input.focus_handle().focus(window, cx);
        input
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-shift-left");
    input.read_with(cx, |field, _| {
        assert_eq!(field.selection(), 0..field.value().len());
        assert_eq!(field.selected_text(), None);
    });
}
