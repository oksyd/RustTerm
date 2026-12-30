use super::*;

#[gpui::test]
fn single_line_ime_tracks_the_caret_before_paint(app: &mut gpui::TestAppContext) {
    let prefix = "中🙂";
    let (input, cx) = app.add_window_view(|window, cx| {
        let mut field = TextInput::new("", false, cx);
        field.set_value(prefix, cx);
        window.activate_window();
        field.focus_handle().focus(window, cx);
        field
    });
    cx.simulate_resize(size(px(125.), px(48.)));
    cx.run_until_parked();
    for preedit in ["n", "ni", "ni hao shi jie zhong wen shu ru fa", "你好"] {
        let end = prefix.encode_utf16().count() + preedit.encode_utf16().count();
        let before = input.read_with(cx, |field, _| field.rows_shaped);
        let caret = input.update_in(cx, |field, window, cx| {
            field.replace_and_mark_text_in_range(None, preedit, None, window, cx);
            let caret = field
                .bounds_for_range(end..end, field.bounds.unwrap(), window, cx)
                .expect("the IME needs a caret for its candidate window before paint");
            assert_eq!(
                field.character_index_for_point(caret.center(), window, cx),
                Some(end)
            );
            caret
        });
        cx.run_until_parked();
        input.update_in(cx, |field, window, cx| {
            assert_eq!(
                field.bounds_for_range(end..end, field.bounds.unwrap(), window, cx),
                Some(caret)
            );
            assert_eq!(field.rows_shaped - before, 1);
        });
    }
}

#[gpui::test]
fn clicking_during_ime_places_a_caret_without_selecting_the_rest_of_the_field(
    app: &mut gpui::TestAppContext,
) {
    for suffix in ["example:22", "example\nnext line"] {
        let (input, cx) = app.add_window_view(|window, cx| {
            let mut field = TextInput::new("", false, cx);
            if suffix.contains('\n') {
                field.set_terminal_paste(cx);
            }
            field.set_value(format!("host.{suffix}"), cx);
            window.activate_window();
            field.focus_handle().focus(window, cx);
            field
        });
        cx.run_until_parked();
        input.update_in(cx, |field, window, cx| {
            field.replace_and_mark_text_in_range(None, "ni", None, window, cx);
        });
        cx.run_until_parked();
        let at_dot = input.read_with(cx, |field, _| {
            let bounds = field.bounds.unwrap();
            bounds.origin + point(field.layout[0].shaped.x_for_index(4), px(10.))
        });
        cx.simulate_click(at_dot, Default::default());
        input.read_with(cx, |field, _| {
            assert!(!field.is_composing());
            assert_eq!(field.selected_text(), None);
        });
        cx.simulate_input("2");
        input.read_with(cx, |field, _| {
            assert_eq!(field.value(), format!("host2.{suffix}"));
        });
    }
}

#[gpui::test]
fn cancelling_a_preedit_keeps_the_hit_on_the_visible_suffix(app: &mut gpui::TestAppContext) {
    let (input, cx) = app.add_window_view(|window, cx| {
        let mut field = TextInput::new("", false, cx);
        field.set_value("生产环境.example:22", cx);
        field.select_prefix("生产环境".len(), cx);
        window.activate_window();
        field.focus_handle().focus(window, cx);
        field
    });
    cx.run_until_parked();
    input.update_in(cx, |field, window, cx| {
        field.replace_and_mark_text_in_range(None, "ni", None, window, cx);
    });
    cx.run_until_parked();
    let before_port = input.read_with(cx, |field, _| {
        let x = field.layout[0].shaped.x_for_index("ni.example".len());
        field.bounds.unwrap().origin + point(x, px(10.))
    });
    cx.simulate_click(before_port, Default::default());
    cx.simulate_input("2");
    input.read_with(cx, |field, _| {
        assert_eq!(field.value(), "生产环境.example2:22")
    });
    cx.simulate_keystrokes("ctrl-z");
    input.read_with(cx, |field, _| {
        assert_eq!(field.value(), "生产环境.example:22")
    });
}

#[gpui::test]
fn navigating_long_text_visits_only_the_visible_lines(app: &mut gpui::TestAppContext) {
    let (input, cx) = app.add_window_view(|window, cx| {
        let mut field = TextInput::new("", false, cx);
        field.set_terminal_paste(cx);
        field.set_multiline_height(130., cx);
        field.set_value("示例 e\u{301}\n".repeat(1024), cx);
        window.activate_window();
        field.focus_handle().focus(window, cx);
        field
    });
    cx.simulate_keystrokes("ctrl-home");
    cx.run_until_parked();
    let before = input.read_with(cx, |field, _| field.rows_shaped);
    cx.simulate_keystrokes("ctrl-end left shift-left");
    cx.run_until_parked();
    input.read_with(cx, |field, _| {
        assert_eq!(field.selected_text(), Some("e\u{301}"));
        let tail = field.layout.back().unwrap();
        assert_eq!(tail.row, 1024);
        assert_eq!(tail.range, field.value().len()..field.value().len());
        assert_eq!(field.rows_shaped - before, field.layout.len());
    });
}

#[gpui::test]
fn sql_selection_and_scrolling_only_shape_newly_exposed_lines(app: &mut gpui::TestAppContext) {
    let query = (0..40)
        .map(|row| format!("SELECT {row} FROM users\n"))
        .collect::<String>();
    let (input, cx) = sql_suggestions(app, 130., &query);
    cx.simulate_keystrokes("escape ctrl-home");
    cx.run_until_parked();
    let position = input.read_with(cx, |field, _| field.bounds.unwrap().center());
    let mut before = input.read_with(cx, |field, _| field.rows_shaped);
    cx.simulate_keystrokes("shift-end");
    cx.run_until_parked();
    input.read_with(cx, |field, _| {
        assert_eq!(field.selected_text(), Some("SELECT 0 FROM users"));
        assert_eq!(field.rows_shaped, before, "selection rebuilt visible lines");
    });
    for (delta, first) in [(-5., 0), (-20., 1), (20., 0)] {
        cx.simulate_event(gpui::ScrollEvent {
            position,
            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(delta))),
            ..Default::default()
        });
        cx.run_until_parked();
        input.read_with(cx, |field, _| {
            assert_eq!(field.layout[0].row, first);
            assert_eq!(field.rows_shaped - before, usize::from(delta.abs() >= 20.));
            before = field.rows_shaped;
            for (offset, line) in field.layout.iter().enumerate() {
                assert_eq!(line.row, first + offset);
                assert_eq!(
                    line.shaped.text.as_ref(),
                    format!("SELECT {} FROM users", line.row)
                );
            }
        });
    }
    cx.simulate_input("SELECT 9 FROM users");
    cx.run_until_parked();
    input.read_with(cx, |field, _| {
        assert_eq!(field.layout[0].shaped.text.as_ref(), "SELECT 9 FROM users");
    });
}

#[gpui::test]
fn multiline_typing_and_preedit_reuse_unaffected_rows(app: &mut gpui::TestAppContext) {
    let (input, cx) = app.add_window_view(|window, cx| {
        let mut field = TextInput::new("", false, cx);
        field.set_terminal_paste(cx);
        field.set_multiline_height(150., cx);
        field.set_value("start\n中\n🙂\nend", cx);
        window.activate_window();
        field.focus_handle().focus(window, cx);
        field
    });
    cx.simulate_keystrokes("ctrl-home down end");
    cx.run_until_parked();
    let mut before = input.read_with(cx, |field, _| field.rows_shaped);
    let mut check = |cx: &mut gpui::VisualTestContext, text: &str, shaped| {
        cx.run_until_parked();
        input.read_with(cx, |field, _| {
            assert_eq!(field.content.as_str(), text);
            assert_eq!(field.layout.len(), field.line_count());
            for (row, line) in field.layout.iter().enumerate() {
                assert_eq!(line.row, row);
                assert_eq!(line.range, field.row_range(row));
                assert_eq!(line.shaped.text.as_ref(), &text[line.range.clone()]);
            }
            assert_eq!(field.rows_shaped - before, shaped);
            before = field.rows_shaped;
        });
    };
    for preedit in ["n", "ni"] {
        let caret = input.update_in(cx, |field, window, cx| {
            field.replace_and_mark_text_in_range(None, preedit, None, window, cx);
            let selected = field.selected_text_range(false, window, cx).unwrap();
            field
                .bounds_for_range(selected.range, field.bounds.unwrap(), window, cx)
                .expect("the IME can query the caret before the next paint")
        });
        check(cx, &format!("start\n中{preedit}\n🙂\nend"), 1);
        input.update_in(cx, |field, window, cx| {
            let selected = field.selected_text_range(false, window, cx).unwrap();
            assert_eq!(
                field.bounds_for_range(selected.range, field.bounds.unwrap(), window, cx),
                Some(caret)
            );
        });
    }
    cx.simulate_input("你");
    check(cx, "start\n中你\n🙂\nend", 1);
    cx.simulate_keystrokes("enter");
    check(cx, "start\n中你\n\n🙂\nend", 2);
    cx.simulate_keystrokes("backspace");
    check(cx, "start\n中你\n🙂\nend", 1);
}

#[gpui::test]
fn sql_edits_repaint_until_multiline_colors_are_stable(app: &mut gpui::TestAppContext) {
    let (input, cx) = sql_suggestions(
        app,
        150.,
        "SELECT * FROM users\nWHERE a = 2\nORDER BY a\nLIMIT 3",
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let mut before = input.read_with(cx, |field, _| field.rows_shaped);
    for (text, shaped) in [("1", 1), ("/*", 4), ("*/", 4)] {
        input.update_in(cx, |field, window, cx| {
            field.replace_text_in_range(None, text, window, cx);
        });
        cx.run_until_parked();
        input.read_with(cx, |field, _| {
            assert!(field.layout[0].shaped.text.ends_with(text));
            assert_eq!(field.rows_shaped - before, shaped, "inserted {text}");
            before = field.rows_shaped;
        });
    }
}

#[gpui::test]
fn multiline_rows_refresh_on_theme_preview_and_display_change(app: &mut gpui::TestAppContext) {
    use rustterm::config::AppTheme;

    let (input, cx) = sql_suggestions(app, 130., "SELECT 1\n-- example");
    let mut previous = input.read_with(cx, |field, _| field.rows_shaped);
    let original = ui::current_theme();
    let preview = if original == AppTheme::Light {
        AppTheme::Dark
    } else {
        AppTheme::Light
    };
    for theme in [preview, original] {
        cx.update(|_, cx| ui::set_theme(theme, cx));
        cx.run_until_parked();
        input.read_with(cx, |field, _| {
            assert_eq!(field.rows_shaped - previous, 2);
            previous = field.rows_shaped;
        });
    }
    cx.simulate_scale_factor_change(1.25);
    cx.run_until_parked();
    input.read_with(cx, |field, _| assert_eq!(field.rows_shaped - previous, 2));
}

#[gpui::test]
fn multiline_layout_tracks_composition_cancellation_undo_and_redo(app: &mut gpui::TestAppContext) {
    let (input, cx) = app.add_window_view(|window, cx| {
        let mut field = TextInput::new("", false, cx);
        field.set_terminal_paste(cx);
        field.set_value("中\r\n\r\n🙂\n", cx);
        window.activate_window();
        field.focus_handle().focus(window, cx);
        field
    });
    let lines = |cx: &mut gpui::VisualTestContext| {
        cx.run_until_parked();
        input.read_with(cx, |field, _| {
            field
                .layout
                .iter()
                .map(|line| {
                    assert_eq!(
                        line.shaped.text.as_ref(),
                        &field.content[line.range.clone()]
                    );
                    line.shaped.text.to_string()
                })
                .collect::<Vec<_>>()
        })
    };
    let original = ["中", "", "🙂", ""];
    assert_eq!(lines(cx), original);
    cx.simulate_keystrokes("ctrl-a");
    input.update_in(cx, |field, window, cx| {
        field.replace_and_mark_text_in_range(None, "ni", None, window, cx);
    });
    assert_eq!(lines(cx), ["ni"]);
    input.update_in(cx, |field, window, cx| field.unmark_text(window, cx));
    assert_eq!(lines(cx), original);
    cx.simulate_input("你");
    assert_eq!(lines(cx), ["你"]);
    cx.simulate_keystrokes("ctrl-z");
    assert_eq!(lines(cx), original);
    cx.simulate_keystrokes("ctrl-y");
    assert_eq!(lines(cx), ["你"]);
}

#[gpui::test]
fn switching_windows_keeps_the_scrolled_editor_and_selection_until_typing(
    app: &mut gpui::TestAppContext,
) {
    let (input, cx) = app.add_window_view(|window, cx| {
        let mut field = TextInput::new("", false, cx);
        field.set_terminal_paste(cx);
        field.set_value(
            format!("command {}\n", "argument ".repeat(80)).repeat(50),
            cx,
        );
        window.activate_window();
        field.focus_handle().focus(window, cx);
        field
    });
    cx.simulate_resize(size(px(400.), px(260.)));
    cx.simulate_keystrokes("ctrl-home ctrl-shift-right");
    cx.run_until_parked();
    let position = input.read_with(cx, |field, _| field.bounds.unwrap().center());
    cx.simulate_event(gpui::ScrollEvent {
        position,
        delta: gpui::ScrollDelta::Pixels(point(px(-200.), px(-350.))),
        ..Default::default()
    });
    cx.run_until_parked();
    let offset = input.read_with(cx, |field, _| field.scroll_offset());
    assert!(offset.x > px(0.) && offset.y > px(0.));

    crate::app::switch_windows(cx);
    input.read_with(cx, |field, _| {
        assert_eq!(field.scroll_offset(), offset);
        assert_eq!(field.selected_text(), Some("command "));
    });
    cx.simulate_input("show ");
    cx.run_until_parked();
    input.read_with(cx, |field, _| {
        assert!(field.value().starts_with("show argument"));
        assert_eq!(field.scroll_y, px(0.));
        let caret = field.line_x(&field.layout[0], field.cursor) - field.scroll_x;
        assert!((px(0.)..field.bounds.unwrap().size.width).contains(&caret));
    });
}

#[gpui::test]
fn resizing_an_editor_keeps_a_visible_caret_without_interrupting_reading(
    app: &mut gpui::TestAppContext,
) {
    let (input, cx) = app.add_window_view(|window, cx| {
        let mut field = TextInput::new("", false, cx);
        field.set_terminal_paste(cx);
        field.set_multiline_height(190., cx);
        field.set_value("example line\n".repeat(100), cx);
        window.activate_window();
        field.focus_handle().focus(window, cx);
        field
    });
    cx.simulate_keystrokes("ctrl-home down down down down down down");
    input.update(cx, |field, cx| field.set_multiline_height(110., cx));
    cx.run_until_parked();
    let position = input.read_with(cx, |field, _| {
        let bounds = field.bounds.unwrap();
        assert_eq!(field.cursor, "example line\n".len() * 6);
        assert!(field.scroll_y + bounds.size.height >= px(140.));
        bounds.center()
    });
    cx.simulate_event(gpui::ScrollEvent {
        position,
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-350.))),
        ..Default::default()
    });
    cx.run_until_parked();
    let offset = input.read_with(cx, |field, _| field.scroll_y);
    assert!(offset > px(140.));
    for height in [190., 110.] {
        input.update(cx, |field, cx| field.set_multiline_height(height, cx));
        cx.run_until_parked();
        input.read_with(cx, |field, _| assert_eq!(field.scroll_y, offset));
    }
    cx.simulate_keystrokes("right");
    input.read_with(cx, |field, _| assert!(field.scroll_y <= px(120.)));
}

fn sql_suggestions<'a>(
    app: &'a mut gpui::TestAppContext,
    height: f32,
    text: &str,
) -> (gpui::Entity<TextInput>, &'a mut gpui::VisualTestContext) {
    let (input, cx) = app.add_window_view(|window, cx| {
        let mut field = TextInput::new("", false, cx);
        field.set_sql_editor(
            SqlCompletions::new(
                rustterm::config::SqlEngine::Postgres,
                (0..30).map(|i| format!("customer_{i:02}")).collect(),
            ),
            cx,
        );
        field.set_multiline_height(height, cx);
        field.set_value(text, cx);
        window.activate_window();
        field.focus_handle().focus(window, cx);
        field
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-home end ctrl-space");
    cx.run_until_parked();
    (input, cx)
}

#[gpui::test]
fn sql_page_keys_navigate_completions_without_moving_the_query_caret(
    app: &mut gpui::TestAppContext,
) {
    let (input, cx) = sql_suggestions(app, 180., "SELECT * FROM cust\nWHERE active");
    cx.simulate_keystrokes("pagedown pagedown pageup enter");
    input.read_with(cx, |field, _| {
        assert_eq!(field.value(), "SELECT * FROM customer_06\nWHERE active")
    });
}

#[gpui::test]
fn sql_wheel_reaches_more_candidates_without_scrolling_the_query(app: &mut gpui::TestAppContext) {
    let query = format!("SELECT * FROM cust{}", "\n-- comment".repeat(20));
    let (input, cx) = sql_suggestions(app, 180., &query);
    let menu = cx.debug_bounds("sql-completion-menu").unwrap();
    let scroll = |cx: &mut gpui::VisualTestContext| {
        cx.simulate_event(gpui::ScrollEvent {
            position: menu.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-168.))),
            ..Default::default()
        });
        cx.run_until_parked();
    };
    scroll(cx);
    assert!(cx.debug_bounds("sql-completion-8").is_some());
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    input.read_with(cx, |field, _| assert_eq!(field.value(), query));
    assert!(cx.debug_bounds("sql-completion-0").is_some());
    scroll(cx);
    let target = cx
        .debug_bounds("sql-completion-8")
        .filter(|bounds| ui::fully_visible(*bounds, menu))
        .expect("scrolling the suggestions should reveal the ninth item");
    input.read_with(cx, |field, _| assert_eq!(field.scroll_y, px(0.)));
    cx.simulate_click(target.center(), Default::default());
    cx.run_until_parked();
    input.read_with(cx, |field, _| {
        assert_eq!(field.value(), query.replacen("cust", "customer_08", 1))
    });
}

#[gpui::test]
fn compact_sql_completion_pages_fit_below_the_current_line(app: &mut gpui::TestAppContext) {
    let (input, cx) = sql_suggestions(app, 90., "SELECT * FROM cust");
    let menu = cx.debug_bounds("sql-completion-menu").unwrap();
    let bounds = input.read_with(cx, |field, _| field.bounds.unwrap());
    assert!(
        menu.top() >= bounds.top() + px(20.),
        "menu covers the current line"
    );
    assert!(menu.bottom() <= bounds.bottom() + px(5.));
    cx.simulate_keystrokes("pagedown tab");
    input.read_with(cx, |field, _| {
        assert_eq!(field.value(), "SELECT * FROM customer_02")
    });
}

#[gpui::test]
fn sql_suggestions_close_on_blur(app: &mut gpui::TestAppContext) {
    let (input, cx) = sql_suggestions(app, 180., "SELECT * FROM cust");
    assert!(cx.debug_bounds("sql-completion-menu").is_some());
    cx.update(|window, cx| window.blur(cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("sql-completion-menu").is_none());
    cx.update(|window, cx| input.read(cx).focus_handle().focus(window, cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("sql-completion-menu").is_none());
}

fn scroll_past_sql_caret(input: &gpui::Entity<TextInput>, cx: &mut gpui::VisualTestContext) {
    let bounds = input.read_with(cx, |field, _| field.bounds.unwrap());
    cx.simulate_event(gpui::ScrollEvent {
        position: bounds.origin + point(px(5.), px(5.)),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-280.))),
        ..Default::default()
    });
    cx.run_until_parked();
    input.read_with(cx, |field, _| assert!(field.scroll_y > px(0.)));
    assert!(cx.debug_bounds("sql-completion-menu").is_none());
}

#[gpui::test]
fn requesting_sql_suggestions_returns_to_the_caret_before_accepting(
    app: &mut gpui::TestAppContext,
) {
    let query = format!("SELECT * FROM cust{}", "\n-- comment".repeat(20));
    let (input, cx) = sql_suggestions(app, 180., &query);
    scroll_past_sql_caret(&input, cx);
    cx.simulate_keystrokes("ctrl-space");
    cx.run_until_parked();
    let menu = cx
        .debug_bounds("sql-completion-menu")
        .expect("suggestions at the caret");
    assert!(ui::fully_visible(
        cx.debug_bounds("sql-completion-0").unwrap(),
        menu
    ));
    input.read_with(cx, |field, _| assert_eq!(field.scroll_y, px(0.)));
    cx.simulate_keystrokes("enter");
    input.read_with(cx, |field, _| {
        assert_eq!(field.value(), query.replacen("cust", "customer_00", 1))
    });
}

#[gpui::test]
fn typing_a_sql_prefix_keeps_the_filtered_suggestions_visible(app: &mut gpui::TestAppContext) {
    let (input, cx) = sql_suggestions(app, 180., "SELECT * FROM cust");
    cx.simulate_input("omer_2");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("sql-completion-0").is_some(),
        "invisible completion after typing"
    );
    cx.simulate_keystrokes("down enter");
    input.read_with(cx, |field, _| {
        assert_eq!(field.value(), "SELECT * FROM customer_21")
    });
}

#[gpui::test]
fn scrolling_the_query_dismisses_suggestions_and_returns_enter_to_the_editor(
    app: &mut gpui::TestAppContext,
) {
    let query = format!("SELECT * FROM cust{}", "\n-- comment".repeat(20));
    let (input, cx) = sql_suggestions(app, 180., &query);
    scroll_past_sql_caret(&input, cx);
    cx.simulate_keystrokes("enter");
    input.read_with(cx, |field, _| {
        assert_eq!(field.value(), query.replacen("cust", "cust\n", 1))
    });
}

#[gpui::test]
fn editor_page_keys_keep_the_caret_column_and_extend_the_selection(app: &mut gpui::TestAppContext) {
    let (input, cx) = app.add_window_view(|window, cx| {
        let mut field = TextInput::new("", false, cx);
        field.set_terminal_paste(cx);
        field.set_multiline_height(132., cx);
        window.activate_window();
        field.focus_handle().focus(window, cx);
        field
    });
    cx.run_until_parked();
    let page = input.read_with(cx, |field, _| {
        (f32::from(field.bounds.unwrap().size.height) / 20.).floor() as usize - 1
    });
    let mut lines = vec!["a中e\u{301}z"; 3 * page + 1];
    lines[page] = "";
    input.update(cx, |field, cx| field.set_value(lines.join("\n"), cx));
    cx.simulate_keystrokes("ctrl-home right right right shift-pagedown");
    input.read_with(cx, |field, _| {
        assert_eq!(
            field.selected_text(),
            Some(format!("z\n{}", "a中e\u{301}z\n".repeat(page - 1)).as_str())
        );
        assert_eq!(field.scroll_y, px(20. * page as f32));
    });
    cx.simulate_keystrokes("shift-pagedown");
    input.read_with(cx, |field, _| {
        let selected = field.selected_text().unwrap();
        assert_eq!(selected.matches('\n').count(), 2 * page);
        assert!(selected.ends_with("a中e\u{301}"));
    });
    cx.simulate_keystrokes("shift-pageup shift-pageup");
    input.read_with(cx, |field, _| {
        assert_eq!(field.selected_text(), None);
        assert_eq!(field.scroll_y, px(0.));
    });
}

#[gpui::test]
fn preview_pages_from_the_viewport_without_losing_selected_text(app: &mut gpui::TestAppContext) {
    let (input, cx) = app.add_window_view(|window, cx| {
        let mut field = TextInput::read_only_preview(&"record\n".repeat(50), cx);
        field.set_multiline_height(126., cx);
        field.select_prefix(6, cx);
        window.activate_window();
        field.focus_handle().focus(window, cx);
        field
    });
    cx.run_until_parked();
    let position = input.read_with(cx, |field, _| field.bounds.unwrap().center());
    cx.simulate_event(gpui::ScrollEvent {
        position,
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-320.))),
        ..Default::default()
    });
    cx.run_until_parked();
    let start = input.read_with(cx, |field, _| field.scroll_y);
    assert!(start > px(0.));
    cx.simulate_keystrokes("pagedown");
    let page = input.read_with(cx, |field, _| {
        assert!(field.scroll_y > start);
        assert!(field.scroll_y - start < field.bounds.unwrap().size.height);
        assert_eq!(field.selected_text(), Some("record"));
        field.scroll_y
    });
    cx.simulate_keystrokes("down");
    input.read_with(cx, |field, _| {
        assert_eq!(
            field.scroll_y,
            page + field.line_height(field.bounds.unwrap())
        );
        assert_eq!(field.selected_text(), Some("record"));
    });
    cx.simulate_keystrokes("up pageup ctrl-c");
    input.read_with(cx, |field, _| assert_eq!(field.scroll_y, start));
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
            .as_deref(),
        Some("record")
    );

    cx.simulate_keystrokes("ctrl-home down shift-end");
    input.read_with(cx, |field, _| {
        assert_eq!(field.selection(), 7..13);
    });
}

#[gpui::test]
fn preview_reveals_short_lines_after_scrolling_past_a_wide_line(app: &mut gpui::TestAppContext) {
    let (input, cx) = app.add_window_view(|_, cx| {
        TextInput::read_only_preview(
            &format!("{}\n{}", "x".repeat(350), "short\n".repeat(55)),
            cx,
        )
    });
    cx.simulate_resize(size(px(315.), px(260.)));
    cx.run_until_parked();
    let position = input.read_with(cx, |field, _| field.bounds.unwrap().center());
    for (x, y) in [(-400., 0.), (0., -420.)] {
        cx.simulate_event(gpui::ScrollEvent {
            position,
            delta: gpui::ScrollDelta::Pixels(point(px(x), px(y))),
            ..Default::default()
        });
        cx.run_until_parked();
        input.read_with(cx, |field, _| {
            if x != 0. {
                assert!(field.scroll_x > px(100.));
            } else {
                assert!(field.scroll_y > px(300.));
                assert_eq!(
                    field.scroll_x,
                    px(0.),
                    "no visible row can be reached horizontally"
                );
            }
        });
    }
}

#[gpui::test]
fn copying_a_selection_across_a_short_line_preserves_the_caret_column(
    app: &mut gpui::TestAppContext,
) {
    let (input, cx) = app.add_window_view(|window, cx| {
        let field = TextInput::read_only_preview("abcd\nx\n12345", cx);
        window.activate_window();
        field.focus_handle().focus(window, cx);
        field
    });
    cx.run_until_parked();
    for copy in ["ctrl-c", "shift-f10 enter"] {
        cx.cx
            .write_to_clipboard(ClipboardItem::new_string("old".into()));
        cx.simulate_keystrokes("ctrl-home end shift-down");
        for key in copy.split_whitespace() {
            cx.simulate_keystrokes(key);
        }
        assert_eq!(
            cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
                .as_deref(),
            Some("\nx"),
            "{copy}"
        );
        cx.simulate_keystrokes("shift-down");
        input.read_with(cx, |field, _| {
            assert_eq!(field.selected_text(), Some("\nx\n1234"), "{copy}")
        });
    }
}

#[gpui::test]
fn multiline_selection_reaches_the_document_edges_from_the_first_and_last_lines(
    app: &mut gpui::TestAppContext,
) {
    let (input, cx) = app.add_window_view(|window, cx| {
        let mut input = TextInput::new("", false, cx);
        input.set_terminal_paste(cx);
        input.set_multiline_height(158., cx);
        input.set_value("前缀\n中间\n末尾", cx);
        window.activate_window();
        input.focus_handle().focus(window, cx);
        input
    });
    cx.run_until_parked();
    for (keys, selection) in [
        ("ctrl-home right shift-up", "前"),
        ("ctrl-end left shift-down", "尾"),
        ("ctrl-home right down shift-pageup", "前缀\n中"),
        ("ctrl-end left up shift-pagedown", "间\n末尾"),
    ] {
        cx.simulate_keystrokes(keys);
        input.read_with(cx, |field, _| {
            assert_eq!(field.selected_text(), Some(selection), "{keys}")
        });
    }
}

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
fn narrowing_an_editor_keeps_the_active_end_of_a_selection_visible(app: &mut gpui::TestAppContext) {
    let (input, cx) = app.add_window_view(|window, cx| {
        let mut field = TextInput::new("", false, cx);
        field.set_value(format!("{}report.pdf", "/project/data".repeat(12)), cx);
        window.activate_window();
        field.focus_handle().focus(window, cx);
        field
    });
    cx.simulate_resize(size(px(845.), px(200.)));
    cx.simulate_keystrokes("ctrl-shift-left");
    cx.run_until_parked();
    let selected = input.read_with(cx, |field, _| field.selected_text().unwrap().to_owned());
    cx.simulate_resize(size(px(255.), px(200.)));
    cx.run_until_parked();
    input.read_with(cx, |field, _| {
        let bounds = field.bounds.unwrap();
        let x = field.line_x(&field.layout[0], field.cursor) - field.scroll_x;
        assert!(
            x >= px(0.) && x < bounds.size.width,
            "caret at {x:?} outside {bounds:?}"
        );
        assert_eq!(field.selected_text(), Some(selected.as_str()));
    });
    // Scrolling back to inspect the path prefix takes precedence over caret tracking.
    let position = input.read_with(cx, |field, _| field.bounds.unwrap().center());
    cx.simulate_event(gpui::ScrollEvent {
        position,
        delta: gpui::ScrollDelta::Pixels(point(px(3000.), px(0.))),
        ..Default::default()
    });
    cx.run_until_parked();
    cx.simulate_resize(size(px(213.), px(200.)));
    cx.run_until_parked();
    input.read_with(cx, |field, _| assert_eq!(field.scroll_x, px(0.)));
}

#[gpui::test]
fn single_line_document_keys_select_and_replace_either_end_of_a_path(
    app: &mut gpui::TestAppContext,
) {
    let (input, cx) = app.add_window_view(|window, cx| {
        let mut input = TextInput::new("", false, cx);
        input.set_value("/旧目录/logs", cx);
        window.activate_window();
        input.focus_handle().focus(window, cx);
        input
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-home right right right right ctrl-shift-home");
    input.read_with(cx, |field, _| {
        assert_eq!(field.selected_text(), Some("/旧目录"))
    });
    cx.simulate_input("/srv");
    cx.simulate_keystrokes("ctrl-end ctrl-left ctrl-shift-end");
    input.read_with(cx, |field, _| {
        assert_eq!(field.selected_text(), Some("logs"))
    });
    cx.simulate_input("releases");
    input.read_with(cx, |field, _| assert_eq!(field.value(), "/srv/releases"));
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
fn field_drag_follows_the_pointer_past_a_long_path_and_stops_on_release(
    app: &mut gpui::TestAppContext,
) {
    let (input, cx) = app.add_window_view(|window, cx| {
        let mut field = TextInput::new("", false, cx);
        field.set_value(format!("/{}report.pdf", "项目/log/".repeat(22)), cx);
        window.activate_window();
        field.focus_handle().focus(window, cx);
        field
    });
    cx.simulate_resize(size(px(312.), px(220.)));
    cx.simulate_keystrokes("home");
    let bounds = input.read_with(cx, |field, _| {
        let bounds = field.bounds.unwrap();
        assert!(field.layout[0].shaped.width > 2. * bounds.size.width);
        assert_eq!(field.scroll_x, px(0.));
        bounds
    });
    let start = point(bounds.left(), bounds.center().y);
    let right = point(bounds.right() + px(90.), start.y);
    // Fast drags may only deliver the press and release, with no intervening move.
    cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
    cx.simulate_mouse_up(right, MouseButton::Left, Default::default());
    advance_drag(cx);
    input.read_with(cx, |field, _| {
        let selected = field.selected_text().unwrap();
        assert!(selected.starts_with("/项目/log/") && !selected.ends_with("report.pdf"));
        assert_eq!(field.scroll_x, px(0.));
    });
    cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
    cx.simulate_mouse_move(right, MouseButton::Left, Default::default());
    advance_drag(cx);
    input.read_with(cx, |field, _| {
        assert!(field.scroll_x > px(0.));
        assert_eq!(field.selected_text(), Some(field.value()));
    });
    cx.simulate_mouse_up(right, MouseButton::Left, Default::default());
    cx.simulate_mouse_move(start, MouseButton::Left, Default::default());
    advance_drag(cx);
    input.read_with(cx, |field, _| {
        assert_eq!(field.selected_text(), Some(field.value()))
    });
}

#[gpui::test]
fn field_drag_scrolls_multiline_output_in_both_directions_until_focus_is_lost(
    app: &mut gpui::TestAppContext,
) {
    let (input, cx) = app.add_window_view(|window, cx| {
        let mut field = TextInput::read_only_preview(&("row\n".repeat(24) + "last"), cx);
        field.set_multiline_height(135., cx);
        window.activate_window();
        field.focus_handle().focus(window, cx);
        field
    });
    cx.run_until_parked();
    let bounds = input.read_with(cx, |field, _| field.bounds.unwrap());
    let start = bounds.origin + point(px(0.), px(50.));
    let below = point(bounds.center().x, bounds.bottom() + px(80.));
    let above = point(start.x, bounds.top() - px(80.));
    cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
    cx.simulate_mouse_move(below, MouseButton::Left, Default::default());
    advance_drag(cx);
    input.read_with(cx, |field, _| {
        assert_eq!(field.selected_text(), Some(&field.value()[8..]));
    });
    cx.simulate_mouse_move(above, MouseButton::Left, Default::default());
    advance_drag(cx);
    input.read_with(cx, |field, _| {
        assert_eq!(field.scroll_y, px(0.));
        assert_eq!(field.selected_text(), Some("row\nrow\n"));
    });
    cx.simulate_mouse_move(below, MouseButton::Left, Default::default());
    cx.deactivate_window();
    let selected = input.read_with(cx, |field, _| field.selection());
    advance_drag(cx);
    input.read_with(cx, |field, _| assert_eq!(field.selection(), selected));
}

fn advance_drag(cx: &mut gpui::VisualTestContext) {
    for _ in 0..80 {
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(20));
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
    }
}

#[gpui::test]
fn masked_password_clicks_and_deletions_follow_visible_characters(app: &mut gpui::TestAppContext) {
    let (input, cx) = app.add_window_view(|window, cx| {
        let mut field = TextInput::new("", true, cx);
        field.set_value("e\u{301}👩‍💻中", cx);
        window.activate_window();
        field.focus_handle().focus(window, cx);
        field
    });
    cx.run_until_parked();
    let caret = input.read_with(cx, |field, _| {
        let line = &field.layout[0];
        assert_eq!(line.shaped.text.as_ref(), "•••");
        let bounds = field.bounds.unwrap();
        point(
            bounds.left() + line.shaped.x_for_index("••".len()),
            bounds.center().y,
        )
    });
    cx.simulate_click(caret, Default::default());
    cx.simulate_keystrokes("backspace");
    input.read_with(cx, |field, _| {
        assert_eq!(field.value(), "e\u{301}中");
        let line = &field.layout[0];
        assert_eq!(line.shaped.text.as_ref(), "••");
        assert_eq!(
            field.line_x(line, field.cursor),
            line.shaped.x_for_index("•".len())
        );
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
