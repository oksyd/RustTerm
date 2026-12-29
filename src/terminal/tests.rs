use super::*;

#[test]
fn fragmented_untrusted_output_keeps_snapshots_valid_during_resize_and_search() {
    let fragments: &[&[u8]] = &[
        b"https://google.com\r\n",
        "中文🙂e\u{301}".as_bytes(),
        b"\xff\xfe\xf0\x80\x80",
        b"\x1b[999999999999999999999;1H\x1b[2K",
        b"\x1b[38;2;255;0;127mcolor\x1b[0m",
        b"\x1b]133;A\x07$ \x1b]133;B\x07test\r\n\x1b]133;C\x07",
        b"\x1b]133;D;0\x07\x1b[?1049halternate\x1b[?1049l",
        b"\x1b[2A\rprogress\x1b[0K\r\n",
    ];
    let mut terminal = Terminal::new(40, 8, 80);
    for index in 0..128 {
        let fragment = fragments[index % fragments.len()];
        for chunk in fragment.chunks(1 + index % 7) {
            terminal.feed(chunk);
        }
        terminal.resize(1 + (index % 40) as u16, 1 + (index % 12) as u16);
        terminal.start_search("o".into(), false);
        terminal.search_step(16);
        terminal.search_next(index % 2 == 0);
        let snapshot = terminal.snapshot();
        assert_eq!(snapshot.lines.len(), usize::from(snapshot.rows));
        assert!(
            snapshot
                .lines
                .iter()
                .all(|line| line.cells.len() == usize::from(snapshot.columns))
        );
        if snapshot.cursor.visible {
            assert!(snapshot.cursor.row < usize::from(snapshot.rows));
            assert!(snapshot.cursor.column < usize::from(snapshot.columns));
        }
    }
}

#[test]
fn progress_redraws_hide_numbers_until_the_command_finishes() {
    let mut terminal = Terminal::new(32, 8, 100);
    terminal.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07pull\r\n\x1b]133;C\x07one 0%\r\ntwo 0%\r\n");
    for percent in [10, 20] {
        terminal.feed(
            format!("\x1b[2A\r\x1b[2Kone {percent}%\r\n\x1b[2Ktwo {percent}%\r\n").as_bytes(),
        );
    }
    let snapshot = terminal.snapshot();
    assert_eq!(snapshot.lines[0].number, Some(1));
    assert_eq!(snapshot.lines[1].number, None);
    assert_eq!(snapshot.lines[2].number, None);
    assert!(snapshot.lines[1].received_at.is_some());
    terminal.feed(b"\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07");
    let snapshot = terminal.snapshot();
    assert_eq!(snapshot.lines[1].number, Some(2));
    assert_eq!(snapshot.lines[2].number, Some(3));
    assert_eq!(snapshot.lines[4].number, None);
}

#[test]
fn prompt_edits_and_output_blank_lines_keep_their_numbers() {
    let mut terminal = Terminal::new(32, 8, 100);
    terminal.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07a\r$ b\r$ c\r\n\x1b]133;C\x07first\r\n\r\nlast\r\n\x1b]133;D;0\x07");
    let snapshot = terminal.snapshot();
    assert_eq!(
        snapshot.lines[..4]
            .iter()
            .map(|line| line.number)
            .collect::<Vec<_>>(),
        vec![Some(1), Some(2), Some(3), Some(4)]
    );
    assert_eq!(snapshot.lines[4].number, None);
}

fn text(term: &Terminal) -> Vec<String> {
    term.snapshot()
        .lines
        .iter()
        .map(|line| {
            line.cells
                .iter()
                .map(|c| c.text.as_str())
                .collect::<String>()
        })
        .collect()
}

#[test]
fn transfer_output_resumes_on_a_fresh_line_once() {
    for banner in ["rz waiting to receive.", "lrz waiting to receive."] {
        for (before, after) in [
            ("", "$ "),
            ("\r", "$ "),
            ("", "\r$ "),
            ("", "\r\n$ "),
            ("", "\n$ "),
            ("\r\n", "$ "),
            ("", "\x1b[32m$ \x1b[0m"),
        ] {
            // Fill the last cell to exercise a pending automatic wrap.
            let mut term = Terminal::new(banner.len() as u16, 4, 10);
            term.feed(banner.as_bytes());
            term.feed(before.as_bytes());
            term.mark_rz_upload();
            for byte in after.as_bytes() {
                assert!(term.feed(std::slice::from_ref(byte)).is_empty());
            }
            term.feed(b"ok");
            let screen = text(&term);
            assert_eq!(screen[0], banner);
            assert_eq!(screen[1].trim_end(), "$ ok", "after={after:?}");
            assert_eq!(term.snapshot().cursor.row, 1);
        }
    }
}

#[test]
fn an_upload_preserves_unrelated_text_and_only_separates_a_complete_wrapped_rz_notice() {
    // A prefixed message ends in exactly the same visible rows as the real notice.
    for (before, separate) in [
        ("status: ", false),
        ("rz waiting", false),
        ("prefix: rz waiting to receive.", false),
        ("rz waiting to receive. ", false),
        ("rz waiting to receive.\x1b[2D", false),
        ("rz waiting to receive.", true),
    ] {
        let mut term = Terminal::new(8, 10, 10);
        term.feed(before.as_bytes());
        term.mark_rz_upload();
        term.feed(b"done");
        let mut expected = Terminal::new(8, 10, 10);
        expected.feed(before.as_bytes());
        if separate {
            expected.feed(b"\r\n");
        }
        expected.feed(b"done");
        assert_eq!(text(&term), text(&expected), "before={before:?}");
    }
}

#[test]
fn a_transfer_does_not_move_a_blank_or_fullscreen_cursor() {
    for (before, expected) in [
        ("", "$"),
        (
            "\x1b[?1049hrz waiting to receive.",
            "rz waiting to receive.$",
        ),
    ] {
        let mut term = Terminal::new(40, 3, 10);
        term.feed(before.as_bytes());
        term.mark_rz_upload();
        term.feed(b"$");
        assert_eq!(text(&term)[0].trim_end(), expected);
    }
}

#[test]
fn carriage_return_and_ansi_overwrite_cells() {
    let mut t = Terminal::new(10, 3, 100);
    t.feed(b"abc\r\x1b[31mX\x1b[0m");
    assert_eq!(&text(&t)[0][..3], "Xbc");
    let s = t.snapshot();
    assert_ne!(
        s.lines[0].cells[0].foreground,
        s.lines[0].cells[1].foreground
    );
    assert_eq!(s.lines[0].number, Some(1));
}
#[test]
fn chunk_boundaries_preserve_utf8_and_control_sequences() {
    let input = "a中e\u{301}🙂\x1b[31m红\x1b[0m\r\nlast".as_bytes();
    let mut reference = Terminal::new(9, 4, 30);
    reference.feed(input);
    for split in 0..=input.len() {
        let mut t = Terminal::new(9, 4, 30);
        t.feed(&input[..split]);
        t.feed(&input[split..]);
        assert_eq!(text(&t), text(&reference), "split={split}");
        assert_eq!(
            t.snapshot().lines[0].cells,
            reference.snapshot().lines[0].cells
        );
    }
}
#[test]
fn wide_character_has_exactly_one_payload_and_two_cells() {
    let mut t = Terminal::new(8, 2, 20);
    t.feed("中e\u{301}".as_bytes());
    let s = t.snapshot();
    assert_eq!(
        (s.lines[0].cells[0].width, s.lines[0].cells[1].width),
        (2, 0)
    );
    assert_eq!(s.lines[0].cells[1].text, "");
    assert_eq!(s.lines[0].cells[2].text, "e\u{301}");
}
#[test]
fn alternate_screen_preserves_main_and_hides_line_numbers() {
    let mut t = Terminal::new(10, 3, 10);
    t.feed(b"main\x1b[?1049halt");
    assert!(t.snapshot().alternate_screen);
    assert_eq!(t.snapshot().lines[0].number, None);
    t.feed(b"\x1b[?1049l");
    assert!(!t.snapshot().alternate_screen);
    assert!(text(&t)[0].starts_with("main"));
}
#[test]
fn queries_reply_but_clipboard_queries_do_not() {
    let mut t = Terminal::new(10, 3, 10);
    assert_eq!(t.feed(b"abc\x1b[6n"), vec![b"\x1b[1;4R".to_vec()]);
    assert!(t.feed(b"\x1b]52;c;?\x07\x1b]52;c;aGVsbG8=\x07").is_empty());
    assert!(t.feed(b"\x1b[c").iter().any(|r| r.starts_with(b"\x1b[?")));
}
#[test]
fn history_is_bounded_by_lines_and_bytes_and_scroll_does_not_follow() {
    let bytes = row_charge(10) * 4;
    let mut t = Terminal::with_history_budget(10, 3, 100, bytes);
    for i in 0..20 {
        t.feed(format!("{i}\r\n").as_bytes());
    }
    assert_eq!(t.snapshot().history_limit, 4);
    assert!(t.snapshot().history_size <= 4);
    t.scroll(2);
    let first = text(&t)[0].clone();
    t.feed(b"next\r\n");
    assert_eq!(text(&t)[0], first);
    t.scroll_to_bottom();
    assert_eq!(t.snapshot().display_offset, 0);
}

#[test]
fn absolute_history_scroll_does_not_accumulate_drag_requests() {
    let mut terminal = Terminal::new(10, 3, 20);
    for index in 0..15 {
        terminal.feed(format!("{index}\r\n").as_bytes());
    }
    terminal.scroll_to(4);
    assert_eq!(terminal.snapshot().display_offset, 4);
    terminal.scroll_to(4);
    assert_eq!(terminal.snapshot().display_offset, 4);
    terminal.scroll_to(2);
    assert_eq!(terminal.snapshot().display_offset, 2);
    terminal.scroll_to(usize::MAX);
    let snapshot = terminal.snapshot();
    assert_eq!(snapshot.display_offset, snapshot.history_size);

    terminal.scroll_to(4);
    let first = text(&terminal)[0].clone();
    terminal.feed(b"new\r\n");
    assert_eq!(text(&terminal)[0], first);
    terminal.scroll_to(0);
    assert_eq!(terminal.snapshot().display_offset, 0);

    terminal.feed(b"\x1b[?1049h");
    terminal.scroll_to(usize::MAX);
    assert_eq!(terminal.snapshot().display_offset, 0);
}

#[test]
fn resize_reflows_and_recalculates_budget() {
    let mut t = Terminal::with_history_budget(4, 3, 100, row_charge(4) * 10);
    t.feed(b"abcdef");
    assert!(t.snapshot().lines[0].wrapped);
    t.resize(8, 3);
    assert!(text(&t)[0].starts_with("abcdef"));
    assert!(t.snapshot().history_limit < 10);
}
#[test]
fn keyboard_and_paste_follow_modes() {
    let mut t = Terminal::new(10, 3, 10);
    assert_eq!(t.encode_key("up", false, false, false), b"\x1b[A");
    assert_eq!(t.encode_key("c", true, false, false), vec![3]);
    assert!(t.encode_key("a", false, false, false).is_empty());
    t.feed(b"\x1b[?1h\x1b[?2004h");
    assert_eq!(t.encode_key("up", false, false, false), b"\x1bOA");
    assert_eq!(
        t.encode_paste("a\r\nb\x1b[201~"),
        b"\x1b[200~a\nb[201~\x1b[201~"
    );
}

#[test]
fn modified_navigation_and_focus_reporting_follow_terminal_modes() {
    let mut terminal = Terminal::new(10, 3, 10);
    assert_eq!(terminal.encode_key("left", true, true, false), b"\x1b[1;7D");
    assert_eq!(terminal.encode_key("f2", true, true, true), b"\x1b[1;8Q");
    assert!(terminal.encode_focus(true).is_empty());
    assert!(terminal.encode_focus(false).is_empty());
    terminal.feed(b"\x1b[?1004h");
    assert_eq!(terminal.encode_focus(true), b"\x1b[I");
    assert_eq!(terminal.encode_focus(false), b"\x1b[O");
    terminal.feed(b"\x1b[?1004l");
    assert!(terminal.encode_focus(false).is_empty());
}

#[test]
fn alternate_scroll_follows_live_modes_without_injecting_keys_into_the_shell() {
    let mut terminal = Terminal::new(80, 24, 10);
    assert!(terminal.modes().alternate_scroll);
    assert!(terminal.encode_alternate_scroll(3).is_empty());
    terminal.feed(b"\x1b[?1049h");
    assert_eq!(terminal.encode_alternate_scroll(2), b"\x1b[A\x1b[A");
    assert_eq!(terminal.encode_alternate_scroll(-1), b"\x1b[B");
    terminal.feed(b"\x1b[?1h");
    assert_eq!(terminal.encode_alternate_scroll(1), b"\x1bOA");
    assert_eq!(terminal.encode_alternate_scroll(-2), b"\x1bOB\x1bOB");
    assert_eq!(terminal.encode_alternate_scroll(i32::MIN).len(), 300);
    terminal.feed(b"\x1b[?1007l");
    assert!(!terminal.snapshot().modes.alternate_scroll);
    assert!(terminal.encode_alternate_scroll(1).is_empty());
    terminal.feed(b"\x1b[?1007h\x1b[?1000h");
    assert!(terminal.encode_alternate_scroll(1).is_empty());
    terminal.feed(b"\x1b[?1000l\x1b[?1049l");
    assert!(terminal.encode_alternate_scroll(1).is_empty());
}

#[test]
fn cursor_snapshot_preserves_application_shapes_and_wide_character_extent() {
    let mut terminal = Terminal::new(10, 3, 10);
    assert_eq!(terminal.snapshot().cursor.shape, CursorShape::Block);
    for (sequence, shape) in [
        (b"\x1b[4 q".as_slice(), CursorShape::Underline),
        (b"\x1b[6 q".as_slice(), CursorShape::Beam),
        (b"\x1b[2 q".as_slice(), CursorShape::Block),
    ] {
        terminal.feed(sequence);
        assert_eq!(terminal.snapshot().cursor.shape, shape);
        assert!(terminal.snapshot().cursor.visible);
    }
    terminal.feed("中\x1b[1;2H".as_bytes());
    let cursor = terminal.snapshot().cursor;
    assert_eq!((cursor.row, cursor.column, cursor.width), (0, 0, 2));
    terminal.feed(b"\x1b[?25l");
    assert_eq!(terminal.snapshot().cursor.shape, CursorShape::Hidden);
    assert!(!terminal.snapshot().cursor.visible);
    terminal.feed(b"\x1b[?25h\x1b[1;3H");
    assert_eq!(terminal.snapshot().cursor.width, 1);
}

#[test]
fn paste_normalizes_line_endings_and_filters_controls_in_one_payload() {
    let mut terminal = Terminal::new(10, 3, 10);
    let text = "中\r\nä\r\rb\n\t\x00\x07\x1b\u{009b}z";
    assert_eq!(terminal.encode_paste(text), "中\rä\r\rb\r\tz".as_bytes());
    terminal.feed(b"\x1b[?2004h");
    assert_eq!(
        terminal.encode_paste(text),
        "\x1b[200~中\nä\n\nb\n\tz\x1b[201~".as_bytes()
    );
}

#[test]
fn malformed_utf8_does_not_break_later_protocol() {
    let mut t = Terminal::new(10, 3, 10);
    t.feed(b"\xff\xfe\x1b[2;1HX");
    assert_eq!(t.snapshot().lines[1].cells[0].text, "X");
}
#[test]
fn malicious_metadata_and_combining_marks_are_bounded() {
    let mut t = Terminal::new(10, 3, 10);
    let osc = format!("\x1b]2;{}\x07OK", "a".repeat(20_000));
    t.feed(osc.as_bytes());
    assert!(t.snapshot().title.len() <= MAX_STRING_BYTES);
    assert!(text(&t)[0].starts_with("OK"));
    t.feed(format!("e{}", "\u{301}".repeat(10_000)).as_bytes());
    assert!(t.snapshot().lines[0].cells[2].text.chars().count() <= MAX_COMBINING + 1);
}
#[test]
fn sgr_mouse_and_shift_local_override() {
    let mut t = Terminal::new(80, 24, 10);
    t.feed(b"\x1b[?1002h\x1b[?1006h");
    let mut e = MouseEvent {
        button: 0,
        column: 9,
        row: 4,
        pressed: true,
        motion: false,
        shift: false,
        alt: false,
        ctrl: false,
    };
    assert_eq!(t.encode_mouse(e), b"\x1b[<0;10;5M");
    e.pressed = false;
    assert_eq!(t.encode_mouse(e), b"\x1b[<0;10;5m");
    e.shift = true;
    assert!(t.encode_mouse(e).is_empty());
}

#[test]
fn horizontal_wheel_uses_distinct_sgr_and_legacy_mouse_codes() {
    let mut terminal = Terminal::new(80, 24, 10);
    terminal.feed(b"\x1b[?1000h\x1b[?1006h");
    for button in 64..=67 {
        let event = MouseEvent {
            button,
            column: 9,
            row: 4,
            pressed: true,
            motion: false,
            shift: false,
            alt: false,
            ctrl: false,
        };
        assert_eq!(
            terminal.encode_mouse(event),
            format!("\x1b[<{button};10;5M").as_bytes()
        );
        terminal.feed(b"\x1b[?1006l");
        assert_eq!(
            terminal.encode_mouse(event),
            [27, b'[', b'M', button + 32, 42, 37]
        );
        terminal.feed(b"\x1b[?1006h");
        assert!(
            terminal
                .encode_mouse(MouseEvent {
                    shift: true,
                    ..event
                })
                .is_empty()
        );
    }
}

#[test]
fn utf8_mouse_supports_wide_terminals_and_wheel_reports_are_press_only() {
    let mut terminal = Terminal::new(500, 200, 10);
    terminal.feed(b"\x1b[?1000h\x1b[?1005h");
    let event = MouseEvent {
        button: 0,
        column: 250,
        row: 120,
        pressed: true,
        motion: false,
        shift: false,
        alt: false,
        ctrl: false,
    };
    assert!(terminal.modes().utf8_mouse);
    assert_eq!(terminal.encode_mouse(event), b"\x1b[M \xc4\x9b\xc2\x99");
    terminal.feed(b"\x1b[?1006h");
    assert_eq!(terminal.encode_mouse(event), b"\x1b[<0;251;121M");
    terminal.feed(b"\x1b[?1006l");
    assert!(terminal.encode_mouse(event).is_empty());
    for mode in [b"\x1b[?1005h".as_slice(), b"\x1b[?1006h".as_slice()] {
        terminal.feed(mode);
        for button in 64..=67 {
            assert!(
                terminal
                    .encode_mouse(MouseEvent {
                        button,
                        pressed: false,
                        ..event
                    })
                    .is_empty()
            );
            assert!(
                terminal
                    .encode_mouse(MouseEvent {
                        button,
                        motion: true,
                        ..event
                    })
                    .is_empty()
            );
        }
    }
}

#[test]
fn scroll_region_does_not_move_header_or_footer() {
    let mut t = Terminal::new(8, 4, 100);
    t.feed(b"header\r\na\r\nb\r\nfooter\x1b[2;3r\x1b[3;1H\nnew");
    let lines = text(&t);
    assert!(lines[0].starts_with("header"));
    assert!(lines[3].starts_with("footer"));
    assert_eq!(t.snapshot().history_size, 0);
}

#[test]
fn inverse_and_hidden_styles_are_preserved_for_renderer() {
    let mut t = Terminal::new(8, 2, 10);
    t.feed(b"\x1b[31;44;7mX\x1b[0;8mY");
    let s = t.snapshot();
    assert_eq!(s.lines[0].cells[0].foreground, t.theme.indexed_color(4));
    assert_eq!(s.lines[0].cells[0].background, t.theme.indexed_color(1));
    assert!(s.lines[0].cells[1].hidden);
}

#[test]
fn saved_terminal_palettes_recolor_existing_ansi_output() {
    let mut t = Terminal::new(16, 2, 0);
    t.feed(b"\x1b[31;104mR\x1b[0mT\x1b[38;2;1;2;3mX");
    for (name, fg, bg, red, bright_blue) in [
        ("solarized_light", 0x586e75, 0xfdf6e3, 0xdc322f, 0x839496),
        ("gruvbox_dark", 0xebdbb2, 0x282828, 0xcc241d, 0x83a598),
        ("nord", 0xd8dee9, 0x2e3440, 0xbf616a, 0x81a1c1),
    ] {
        let selection: Theme = toml::from_str(&format!("ansi = '{name}'")).unwrap();
        let preset = selection.ansi.preset();
        let saved = toml::to_string(&preset).unwrap();
        let restored: Theme = toml::from_str(&saved).unwrap();
        assert_eq!(restored, preset);
        assert_eq!(restored.ansi, selection.ansi);
        t.set_theme(restored);
        let snapshot = t.snapshot();
        let cells = &snapshot.lines[0].cells;
        assert_eq!(
            (cells[0].foreground, cells[0].background),
            (red, bright_blue)
        );
        assert_eq!((cells[1].foreground, cells[1].background), (fg, bg));
        assert_eq!(cells[2].foreground, 0x010203);
    }
}

#[test]
fn windterm_colors_apply_to_existing_output_and_terminal_queries() {
    let mut t = Terminal::new(10, 2, 0);
    t.feed(b"A\x1b[31;104mB\x1b[38;5;196mC\x1b[38;2;1;2;3mD");
    let default = t.snapshot();
    t.set_theme(Theme::windterm_dige_black());
    let windterm = t.snapshot();
    let cells = &windterm.lines[0].cells;
    assert_eq!(
        (cells[0].foreground, cells[0].background),
        (0xf8f8f2, 0x1c1c1c)
    );
    assert_eq!(
        (cells[1].foreground, cells[1].background),
        (0xc4265e, 0x819aff)
    );
    assert_eq!(cells[2].foreground, 0xff0000);
    assert_eq!(cells[3].foreground, 0x010203);
    assert_eq!(
        t.feed(b"\x1b]4;1;?\x07\x1b]10;?\x07\x1b]11;?\x07\x1b]12;?\x07"),
        [
            b"\x1b]4;1;rgb:c4c4/2626/5e5e\x07".as_slice(),
            b"\x1b]10;rgb:f8f8/f8f8/f2f2\x07",
            b"\x1b]11;rgb:1c1c/1c1c/1c1c\x07",
            b"\x1b]12;rgb:ffff/ffff/ffff\x07",
        ]
    );
    t.feed(b"\x1b]4;1;#abcdef\x07");
    assert_eq!(t.snapshot().lines[0].cells[1].foreground, 0xabcdef);
    t.feed(b"\x1b]104;1\x07");
    assert_eq!(t.snapshot().lines[0].cells[1].foreground, 0xc4265e);
    t.set_theme(Theme::default());
    assert_eq!(t.snapshot().lines[0].cells, default.lines[0].cells);
}

#[test]
fn synchronized_update_without_end_does_not_stall_terminal() {
    let mut t = Terminal::new(8, 2, 10);
    t.feed(b"\x1b[?2026hhello");
    assert!(text(&t)[0].starts_with("hello"));
}

#[test]
fn shrinking_width_does_not_undercharge_retained_allocations() {
    let mut t = Terminal::new(80, 4, 50_000);
    for _ in 0..100 {
        t.feed(b"hello\r\n");
    }
    let limit = t.snapshot().history_limit;
    t.feed(b"\x1b[?1049h");
    t.resize(20, 4);
    t.feed(b"\x1b[?1049l");
    assert_eq!(t.snapshot().history_limit, limit);
    assert!(t.snapshot().history_size <= limit);
}

fn finish_search(t: &mut Terminal) -> SearchStatus {
    for _ in 0..10_000 {
        let status = t.search_step(8);
        if status.complete || status.paused {
            return status;
        }
    }
    panic!("search failed to finish bounded waterline");
}

#[test]
fn fractional_history_scroll_moves_subrows_and_retains_the_exposed_bottom_row() {
    let mut t = Terminal::new(12, 3, 100);
    for row in 0..12 {
        t.feed(format!("line {row:02}\r\n").as_bytes());
    }
    t.feed(b"prompt");
    t.start_search("prompt".into(), true);
    finish_search(&mut t);
    let original = text(&t)[0].clone();
    t.scroll_fractional(0.25);
    let s = t.snapshot();
    assert_eq!(s.display_offset, 1);
    assert_eq!(s.scroll_fraction, 0.75);
    assert_eq!(s.lines.len(), 4);
    assert_eq!(
        s.lines[3].cells[0].search_highlight,
        Some(SearchHighlight::Match)
    );
    assert_eq!(text(&t)[1], original);
    t.begin_selection(1, 3, SelectionKind::Word);
    assert_eq!(t.selected_text().as_deref(), Some("prompt"));
    for _ in 0..3 {
        t.scroll_fractional(0.25);
    }
    assert_eq!(t.snapshot().display_offset, 1);
    assert_eq!(t.snapshot().scroll_fraction, 0.);
    t.scroll_fractional(-0.125);
    assert_eq!(t.snapshot().scroll_fraction, 0.125);
    let top = text(&t)[0].clone();
    t.feed(b"new output\r\n");
    assert_eq!(text(&t)[0], top);
    assert_eq!(t.snapshot().scroll_fraction, 0.125);
    t.scroll_fractional(-1000.);
    assert_eq!(t.snapshot().display_offset, 0);
    assert_eq!(t.snapshot().scroll_fraction, 0.);
    t.scroll_fractional(f64::NAN);
    assert_eq!(t.snapshot().display_offset, 0);
    t.scroll_fractional(0.5);
    t.feed(b"\x1b[?1049h");
    assert_eq!(t.snapshot().scroll_fraction, 0.);
}

#[test]
fn budgeted_search_makes_bounded_progress_without_losing_matches() {
    let mut terminal = Terminal::new(20, 3, 100);
    for _ in 0..30 {
        terminal.feed(b"needle\r\n");
    }
    terminal.start_search("needle".into(), true);
    let status = terminal.search_step_budgeted(256, std::time::Duration::ZERO);
    assert_eq!(status.scanned_rows, 1);
    assert!(!status.complete);
    assert_eq!(finish_search(&mut terminal).matches, 30);
}

#[test]
fn unused_grid_cells_cannot_form_a_drag_selection() {
    for output in [b"".as_slice(), b"alpha\r\n  beta\r\n$ "] {
        for (start, end) in [((10, 5), (20, 7)), ((15, 0), (20, 0))] {
            let mut terminal = Terminal::new(24, 8, 16);
            terminal.feed(output);
            terminal.begin_selection(start.0, start.1, SelectionKind::Character);
            terminal.update_selection(end.0, end.1);
            let snapshot = terminal.snapshot();
            assert!(!snapshot.has_selection, "{output:?}: {start:?} to {end:?}");
            assert_eq!(terminal.selected_text(), None);
            assert!(
                snapshot
                    .lines
                    .iter()
                    .all(|line| line.cells.iter().all(|cell| !cell.selected))
            );
        }
    }
    for kind in [
        SelectionKind::Word,
        SelectionKind::Enclosed,
        SelectionKind::Line,
    ] {
        let mut terminal = Terminal::new(24, 8, 16);
        terminal.feed(b"alpha");
        terminal.begin_selection(15, 5, kind);
        assert_eq!(terminal.selected_text(), None);
        assert!(!terminal.snapshot().has_selection);
    }
}

#[test]
fn dragging_into_unused_space_stops_at_content_and_preserves_output_whitespace() {
    let mut terminal = Terminal::new(24, 8, 16);
    terminal.feed(b"one   \r\n\r\n  two  \r\n$ ");
    terminal.begin_selection(0, 0, SelectionKind::Character);
    terminal.update_selection(23, 7);
    assert_eq!(
        terminal.selected_text().as_deref(),
        Some("one   \n\n  two  \n$ ")
    );
    let snapshot = terminal.snapshot();
    for (row, length) in [(0, 6), (1, 1), (2, 7), (3, 2), (4, 0), (7, 0)] {
        assert!(
            snapshot.lines[row].cells[..length]
                .iter()
                .all(|cell| cell.selected)
        );
        assert!(
            snapshot.lines[row].cells[length..]
                .iter()
                .all(|cell| !cell.selected)
        );
    }
    terminal.begin_selection(20, 7, SelectionKind::Character);
    terminal.update_selection(10, 6);
    assert_eq!(terminal.selected_text(), None);
    terminal.update_selection(1, 0);
    assert_eq!(
        terminal.selected_text().as_deref(),
        Some("ne   \n\n  two  \n$ ")
    );
    terminal.update_selection(10, 6);
    assert_eq!(terminal.selected_text(), None);
}

#[test]
fn erasing_selected_spaces_retires_the_selection_even_when_cells_look_unchanged() {
    let mut terminal = Terminal::new(24, 6, 16);
    terminal.feed(b"      ");
    terminal.begin_selection(2, 0, SelectionKind::Character);
    terminal.update_selection(5, 0);
    assert_eq!(terminal.selected_text().as_deref(), Some("    "));
    terminal.feed(b"\r\x1b[2K");
    assert!(!terminal.snapshot().has_selection);
    assert!(terminal.snapshot().selection_invalidated);
    assert_eq!(terminal.selected_text(), None);
}

#[test]
fn content_boundaries_follow_erase_insert_delete_and_reflow() {
    for (output, expected) in [
        ("ab   \r\x1b[2C\x1b[K", Some("ab")),
        ("ab   \r\x1b[2C\x1b[P", Some("ab  ")),
        ("  \r\x1b[2@", Some("    ")),
        ("ab   \r\x1b[2C\x1b[5X", Some("ab")),
        ("x\n\n\rend", Some("x\n\nend")),
        ("ab   \x1b[2J\x1b[3J", None),
        ("ab   \x1bc", None),
    ] {
        let mut terminal = Terminal::new(24, 8, 16);
        terminal.feed(output.as_bytes());
        terminal.select_all();
        assert_eq!(terminal.selected_text().as_deref(), expected, "{output:?}");
    }
    let mut terminal = Terminal::new(24, 8, 16);
    terminal.feed(b"retained history\x1b[2J");
    terminal.begin_selection(2, 2, SelectionKind::Character);
    terminal.update_selection(20, 7);
    assert_eq!(terminal.selected_text(), None);
    assert!(!terminal.snapshot().has_selection);
    let mut terminal = Terminal::new(8, 4, 16);
    terminal.feed("a中  \r\n  ".as_bytes());
    for columns in [12, 7, 8] {
        terminal.resize(columns, 4);
        terminal.select_all();
        assert_eq!(terminal.selected_text().as_deref(), Some("a中  \n  "));
        let snapshot = terminal.snapshot();
        assert!(
            snapshot.lines[0].cells[..5]
                .iter()
                .all(|cell| cell.selected)
        );
        assert!(
            snapshot.lines[0].cells[5..]
                .iter()
                .all(|cell| !cell.selected)
        );
        assert!(
            snapshot.lines[1].cells[2..]
                .iter()
                .all(|cell| !cell.selected)
        );
        assert!(
            snapshot.lines[2..]
                .iter()
                .all(|line| line.cells.iter().all(|cell| !cell.selected))
        );
    }
}

#[test]
fn single_press_records_a_drag_origin_without_selecting_text_or_blank_cells() {
    for (column, row) in [(1, 0), (5, 0), (16, 0), (2, 3)] {
        let mut terminal = Terminal::new(24, 5, 16);
        terminal.feed(b"alpha beta");
        terminal.begin_selection(0, 0, SelectionKind::Word);
        assert_eq!(terminal.selected_text().as_deref(), Some("alpha"));
        terminal.begin_selection(column, row, SelectionKind::Character);
        for _ in 0..2 {
            let snapshot = terminal.snapshot();
            assert!(!snapshot.has_selection, "press at {column}, {row}");
            assert!(!snapshot.selection_invalidated);
            assert!(
                snapshot
                    .lines
                    .iter()
                    .all(|line| line.cells.iter().all(|cell| !cell.selected))
            );
            assert_eq!(terminal.selected_text(), None);
            // Mouse movement inside the same cell and mouse-up must not create a selection.
            terminal.update_selection(column, row);
        }
        terminal.clear_selection();
        assert!(!terminal.snapshot().has_selection);
    }
}

#[test]
fn pending_drag_anchors_follow_scrolling_and_reject_overwritten_or_evicted_text() {
    let mut terminal = Terminal::new(24, 2, 16);
    terminal.feed(b"alpha beta\r\nlive");
    terminal.begin_selection(0, 0, SelectionKind::Character);
    terminal.feed(b"\r\nnext");
    assert!(!terminal.snapshot().has_selection);
    terminal.scroll(1);
    terminal.update_selection(4, 0);
    assert_eq!(terminal.selected_text().as_deref(), Some("alpha"));

    for change in [
        b"\rX".as_slice(),
        b"\r\nnext\r\nlast\x1b[3J",
        b"\x1b[?1049h",
    ] {
        let mut terminal = Terminal::new(24, 2, 16);
        terminal.feed(b"alpha beta");
        terminal.begin_selection(0, 0, SelectionKind::Character);
        terminal.feed(change);
        terminal.update_selection(4, 0);
        assert_eq!(terminal.selected_text(), None);
        assert!(!terminal.snapshot().has_selection);
        assert!(!terminal.snapshot().selection_invalidated);
    }
}

#[test]
fn pending_drag_validates_both_halves_of_wide_glyphs_and_cancels_on_reflow() {
    for column in [0, 1] {
        let mut terminal = Terminal::new(8, 4, 16);
        terminal.feed("prefix(中文)".as_bytes());
        terminal.begin_selection(column, 1, SelectionKind::Character);
        assert!(!terminal.snapshot().has_selection);
        terminal.feed("\x1b[2;1H换".as_bytes());
        terminal.update_selection(3, 1);
        assert_eq!(terminal.selected_text(), None);
        assert!(!terminal.snapshot().selection_invalidated);
    }
    let mut terminal = Terminal::new(8, 4, 16);
    terminal.feed(b"alpha beta");
    terminal.begin_selection(0, 0, SelectionKind::Character);
    terminal.resize(10, 4);
    terminal.update_selection(4, 0);
    assert_eq!(terminal.selected_text(), None);
    assert!(!terminal.snapshot().selection_invalidated);
}

#[test]
fn selection_copies_soft_wrap_wide_characters_and_explicit_spaces() {
    let mut t = Terminal::new(4, 3, 100);
    t.feed(b"abcdef");
    t.begin_selection(0, 0, SelectionKind::Character);
    t.update_selection(1, 1);
    assert_eq!(t.selected_text().as_deref(), Some("abcdef"));
    t.clear_selection();
    t.feed(b"\x1b[H\x1b[2J");
    t.feed("中  ".as_bytes());
    t.begin_selection(1, 0, SelectionKind::Character);
    t.update_selection(0, 0);
    assert_eq!(t.selected_text().as_deref(), Some("中"));
    t.begin_selection(2, 0, SelectionKind::Character);
    t.update_selection(3, 0);
    assert_eq!(t.selected_text().as_deref(), Some("  "));
}

#[test]
fn reverse_character_selection_includes_both_endpoints_and_reverses_again() {
    let mut terminal = Terminal::new(8, 3, 10);
    terminal.feed(b"abcdefgh");
    terminal.begin_selection(4, 0, SelectionKind::Character);
    terminal.update_selection(1, 0);
    assert_eq!(terminal.selected_text().as_deref(), Some("bcde"));
    terminal.update_selection(6, 0);
    assert_eq!(terminal.selected_text().as_deref(), Some("efg"));

    let mut terminal = Terminal::new(4, 3, 10);
    terminal.feed(b"abcdefgh");
    terminal.begin_selection(1, 1, SelectionKind::Character);
    terminal.update_selection(2, 0);
    assert_eq!(terminal.selected_text().as_deref(), Some("cdef"));

    let mut terminal = Terminal::new(8, 3, 10);
    terminal.feed("a中bc".as_bytes());
    terminal.begin_selection(4, 0, SelectionKind::Character);
    terminal.update_selection(2, 0);
    assert_eq!(terminal.selected_text().as_deref(), Some("中bc"));
}

#[test]
fn select_all_excludes_unused_bottom_rows_without_dropping_output_blank_lines() {
    for (output, expected) in [
        ("", None),
        ("one", Some("one")),
        ("one\r\n\r\nlast\r\n", Some("one\n\nlast\n")),
        ("one\r\n\r\nlast\x1b[H", Some("one\n\nlast")),
    ] {
        let mut terminal = Terminal::new(24, 10, 100);
        terminal.feed(output.as_bytes());
        terminal.select_all();
        assert_eq!(terminal.selected_text().as_deref(), expected);
    }
}

#[test]
fn select_all_includes_retained_history_and_stays_inside_the_active_screen() {
    let mut terminal = Terminal::new(4, 2, 10);
    terminal.feed(b"one\r\ntwo\r\nlast");
    terminal.select_all();
    assert!(terminal.snapshot().has_selection);
    assert_eq!(terminal.selected_text().as_deref(), Some("one\ntwo\nlast"));
    terminal.feed(b"\x1b[?1049h\x1b[HALT");
    terminal.select_all();
    assert_eq!(terminal.selected_text().as_deref(), Some("ALT"));
    terminal.feed(b"\x1b[?1049l");
    terminal.select_all();
    assert_eq!(terminal.selected_text().as_deref(), Some("one\ntwo\nlast"));
    terminal.clear_selection();
    assert!(!terminal.snapshot().has_selection);
}
#[test]
fn selection_copies_text_without_grid_padding_and_preserves_output_blank_lines() {
    let mut terminal = Terminal::new(24, 6, 100);
    terminal.feed("first\r\n\r\n  中文e\u{301}\r\nlast".as_bytes());
    terminal.begin_selection(0, 0, SelectionKind::Character);
    terminal.update_selection(3, 3);
    assert_eq!(
        terminal.selected_text().as_deref(),
        Some("first\n\n  中文e\u{301}\nlast")
    );
}

#[test]
fn selection_preserves_spaces_at_soft_wraps_without_adding_line_breaks() {
    let mut terminal = Terminal::new(8, 4, 100);
    terminal.feed("abc     中文e\u{301}f\r\nend".as_bytes());
    terminal.begin_selection(0, 0, SelectionKind::Character);
    terminal.update_selection(2, 2);
    assert_eq!(
        terminal.selected_text().as_deref(),
        Some("abc     中文e\u{301}f\nend")
    );
}

#[test]
fn selection_copies_tab_spans_as_visual_spaces() {
    let mut t = Terminal::new(16, 3, 100);
    t.feed(b"a\tb");
    t.begin_selection(0, 0, SelectionKind::Character);
    t.update_selection(8, 0);
    assert_eq!(t.selected_text().as_deref(), Some("a       b"));
    t.start_search(t.selection_search_query().unwrap(), true);
    assert_eq!(finish_search(&mut t).matches, 1);

    // Starting at the tab marker or inside its span copies only selected cells.
    t.begin_selection(1, 0, SelectionKind::Character);
    t.update_selection(3, 0);
    assert_eq!(t.selected_text().as_deref(), Some("   "));
    t.begin_selection(5, 0, SelectionKind::Character);
    t.update_selection(8, 0);
    assert_eq!(t.selected_text().as_deref(), Some("   b"));

    // A custom stop at column five must not be mistaken for the default eighth.
    t.feed(b"\x1b[2;1H\x1b[3g\x1b[5G\x1bH\rX\tY");
    t.begin_selection(0, 1, SelectionKind::Character);
    t.update_selection(4, 1);
    assert_eq!(t.selected_text().as_deref(), Some("X   Y"));
}
#[test]
fn semantic_and_visual_line_selection_are_distinct() {
    let mut t = Terminal::new(8, 3, 100);
    t.feed(b"foo bar more");
    t.begin_selection(5, 0, SelectionKind::Word);
    assert_eq!(t.selected_text().as_deref(), Some("bar"));
    t.begin_selection(0, 0, SelectionKind::Line);
    assert_eq!(t.selected_text().as_deref(), Some("foo bar "));
}
#[test]
fn selection_survives_append_but_not_overwrite_or_eviction() {
    let mut t = Terminal::new(10, 3, 10);
    t.feed(b"keep\r\n");
    t.begin_selection(0, 0, SelectionKind::Word);
    t.feed(b"next\r\nmore\r\n");
    assert_eq!(t.selected_text().as_deref(), Some("keep"));
    t.feed(b"\x1b[3J");
    assert!(t.selected_text().is_none());
    let mut t = Terminal::new(10, 3, 10);
    t.feed(b"keep");
    t.begin_selection(0, 0, SelectionKind::Word);
    t.feed(b"\rX");
    assert!(t.selected_text().is_none());
    assert!(t.snapshot().selection_invalidated);
}

#[test]
fn selection_revalidates_live_rows_after_they_scroll_into_history() {
    for overwrite in [false, true] {
        let mut terminal = Terminal::new(6, 2, 10);
        terminal.feed(b"old\r\nkeep\r\nlive");
        terminal.select_all();
        let live_row = terminal.selection_anchor.as_ref().unwrap().stamps[1].id;
        terminal.feed(if overwrite {
            b"\x1b[HX\x1b[2;1H\r\n"
        } else {
            b"\x1b[2;1H\r\n"
        });
        assert!(terminal.point_for(live_row, 0).unwrap().line.0 < 0);
        let snapshot = terminal.snapshot();
        assert_eq!(snapshot.selection_invalidated, overwrite);
        assert_eq!(snapshot.has_selection, !overwrite);
        if overwrite {
            assert!(terminal.selected_text().is_none());
        } else {
            assert_eq!(terminal.selected_text().as_deref(), Some("old\nkeep\nlive"));
            assert!(
                snapshot.lines[0].cells[..4]
                    .iter()
                    .all(|cell| cell.selected)
            );
            assert!(
                snapshot.lines[0].cells[4..]
                    .iter()
                    .all(|cell| !cell.selected)
            );
            assert!(snapshot.lines[1].cells.iter().all(|cell| !cell.selected));
            terminal.feed(b"\x1b[3J");
            assert!(terminal.snapshot().selection_invalidated);
        }
    }
}

#[test]
fn search_crosses_soft_wrap_and_respects_hard_breaks() {
    let mut t = Terminal::new(4, 4, 100);
    t.feed(b"abcdef\r\nxy");
    t.start_search("cde".into(), true);
    assert_eq!(finish_search(&mut t).matches, 1);
    assert!(t.search_next(false));
    t.start_search("fxy".into(), true);
    assert_eq!(finish_search(&mut t).matches, 0);
    t.start_search("CDE".into(), false);
    assert_eq!(finish_search(&mut t).matches, 1);
}

#[test]
fn search_reveals_the_whole_wrapped_hit_at_the_bottom_of_the_viewport() {
    for width in [8, 12] {
        let mut t = Terminal::new(width, 3, 100);
        t.feed(b"zero\r\none\r\n12345needle\r\nafter");
        t.scroll_to(usize::MAX);
        t.start_search("needle".into(), true);
        assert_eq!(finish_search(&mut t).matches, 1);
        assert!(t.search_next(false));
        if width == 12 {
            // Shrinking the pane wraps a previously visible match.
            assert!(text(&t)[0].starts_with("zero"));
            t.resize(8, 3);
            assert_eq!(finish_search(&mut t).current, Some(0));
        }
        let snapshot = t.snapshot();
        assert!(text(&t)[0].starts_with("one"), "width={width}");
        let highlighted: String = snapshot
            .lines
            .iter()
            .flat_map(|line| line.cells.iter())
            .filter(|cell| cell.search_highlight == Some(SearchHighlight::Current))
            .map(|cell| cell.text.as_str())
            .collect();
        assert_eq!(highlighted, "needle", "width={width}");
    }
}

#[test]
fn search_keeps_the_start_of_a_hit_taller_than_the_viewport() {
    let mut t = Terminal::new(4, 2, 100);
    t.feed(b"zero\r\nABCDEFGHIJKL\r\nlast");
    t.scroll_to(usize::MAX);
    t.start_search("ABCDEFGHIJKL".into(), true);
    assert_eq!(finish_search(&mut t).matches, 1);
    assert!(t.search_next(true));
    assert_eq!(text(&t), ["ABCD", "EFGH"]);
}

#[test]
fn scrollbar_search_markers_follow_results_across_the_whole_history() {
    let mut t = Terminal::new(12, 3, 100);
    t.feed(b"hit hit\r\n1\r\n2\r\nhit\r\n4\r\n5");
    t.start_search("hit".into(), true);
    assert_eq!(t.search_step(1).matches, 2);
    assert_eq!(t.snapshot().search_markers.positions(), &[0]);
    assert_eq!(finish_search(&mut t).matches, 3);
    assert!(t.search_next(false));
    let marks = t.snapshot().search_markers;
    assert_eq!(marks.positions(), &[0, 3]);
    assert_eq!(marks.current, Some(3));
    assert!(t.search_next(false));
    assert_eq!(t.snapshot().search_markers.current, Some(0));
    t.feed(b"\r\nhit");
    finish_search(&mut t);
    assert_eq!(t.snapshot().search_markers.positions(), &[0, 3, 6]);
    t.feed(b"\x1b[?1049h");
    assert!(t.snapshot().search_markers.rows.is_empty());
    t.feed(b"\x1b[?1049l");
    t.start_search("missing".into(), true);
    assert!(t.snapshot().search_markers.rows.is_empty());
    t.cancel_search();
    assert!(t.snapshot().search_markers.current.is_none());
}

#[test]
fn a_search_tick_tracks_its_line_across_eviction_without_reusing_the_old_index() {
    let mut t = Terminal::new(20, 3, 3);
    t.feed(b"hit old\r\nline\r\nhit target\r\nhit later\r\nmore\r\nend");
    let query = t.start_search("hit".into(), true);
    assert_eq!(finish_search(&mut t).matches, 3);
    let marks = t.snapshot().search_markers;
    t.feed(b"\r\nnew");
    assert_eq!(finish_search(&mut t).matches, 2);
    assert!(!t.select_search_marker(query, marks.rows[0].line_id));
    assert!(t.select_search_marker(query, marks.rows[1].line_id));
    assert_eq!(t.search_status().current, Some(0));
    assert!(text(&t)[0].starts_with("hit target"));
    t.start_search("later".into(), true);
    finish_search(&mut t);
    assert!(!t.select_search_marker(query, marks.rows[2].line_id));
    assert_eq!(t.search_status().current, None);
}

#[test]
fn leaving_search_restores_the_reading_row_and_partial_scroll_after_new_output() {
    let mut t = Terminal::new(16, 3, 100);
    t.feed(b"start\r\none\r\ntwo\r\nthree\r\nfour\r\nfive\r\nhit");
    t.scroll_fractional(2.5);
    assert!(text(&t)[0].starts_with("one"));
    t.begin_search_navigation();
    t.start_search("hit".into(), true);
    finish_search(&mut t);
    assert!(t.search_next(false));
    assert_eq!(t.snapshot().display_offset, 0);
    t.feed(b"\r\nsix\r\nseven");
    t.cancel_search();
    t.start_search("start".into(), true);
    finish_search(&mut t);
    assert!(t.search_next(false));
    t.finish_search_navigation(true);
    let restored = t.snapshot();
    assert_eq!(restored.scroll_fraction, 0.5);
    assert!(text(&t)[0].starts_with("one"));
    assert!(restored.new_output);
    assert!(restored.search.query.is_empty());
    assert!(!restored.viewport_evicted);
}

#[test]
fn search_origin_survives_reflow_and_reports_eviction_instead_of_following() {
    let mut t = Terminal::new(20, 3, 40);
    t.feed(b"hit\r\none\r\nreading\r\nthree\r\nfour\r\nfive\r\nsix");
    t.scroll_to(2);
    assert!(text(&t)[0].starts_with("reading"));
    t.begin_search_navigation();
    t.scroll_to_bottom();
    t.resize(12, 4);
    t.finish_search_navigation(true);
    assert!(text(&t)[0].starts_with("reading"));
    assert!(!t.snapshot().viewport_evicted);
    t.begin_search_navigation();
    t.scroll_to_bottom();
    t.feed(b"\r\neight");
    t.set_history_limits(1, DEFAULT_HISTORY_BYTES);
    t.finish_search_navigation(true);
    assert!(t.snapshot().viewport_evicted);
    assert_eq!(t.snapshot().display_offset, 1);
}

#[test]
fn escaping_search_in_a_fullscreen_program_restores_the_main_screen_when_it_returns() {
    for offset in [0., 1.5] {
        let mut t = Terminal::new(12, 2, 12);
        t.feed(b"first\r\nsecond\r\nthird\r\nfourth\r\nlast");
        t.scroll_fractional(offset);
        let before = t.snapshot();
        t.begin_search_navigation();
        t.start_search("first".into(), true);
        finish_search(&mut t);
        assert!(t.search_next(false));
        assert!(text(&t)[0].starts_with("first"));
        t.feed(b"\x1b[?1049h\x1b[HALT");
        t.finish_search_navigation(true);
        assert!(text(&t)[0].starts_with("ALT"));
        t.feed(b"\x1b[?1049l");
        let after = t.snapshot();
        assert_eq!(after.display_offset, before.display_offset);
        assert_eq!(after.scroll_fraction, before.scroll_fraction);
    }
}

#[test]
fn closing_search_keeps_the_result_while_escape_restores_live_following() {
    let mut t = Terminal::new(12, 2, 12);
    t.feed(b"first\r\nsecond\r\nthird\r\nlast");
    for restore in [true, false] {
        t.begin_search_navigation();
        t.start_search("first".into(), true);
        finish_search(&mut t);
        assert!(t.search_next(false));
        t.feed(b"\r\nmore");
        t.finish_search_navigation(restore);
        assert_eq!(t.snapshot().display_offset == 0, restore);
        assert!(t.snapshot().search.query.is_empty());
        if !restore {
            assert!(text(&t)[0].starts_with("first"));
        }
    }
}

#[test]
fn search_starts_in_the_viewport_and_distinguishes_the_current_match() {
    let mut terminal = Terminal::new(12, 3, 100);
    for row in 0..8 {
        if row != 0 {
            terminal.feed(b"\r\n");
        }
        terminal.feed(format!("needle {row}").as_bytes());
    }
    terminal.scroll_to(3);
    assert!(text(&terminal)[0].starts_with("needle 2"));
    for (backwards, expected, row) in [(false, 2, 0), (true, 4, 2)] {
        terminal.start_search("needle".into(), true);
        assert_eq!(finish_search(&mut terminal).matches, 8);
        assert!(terminal.search_next(backwards));
        assert_eq!(terminal.search_status().current, Some(expected));
        let snapshot = terminal.snapshot();
        assert_eq!(snapshot.display_offset, 3);
        for (index, line) in snapshot.lines.iter().enumerate() {
            let expected = if index == row {
                SearchHighlight::Current
            } else {
                SearchHighlight::Match
            };
            assert!(
                line.cells[..6]
                    .iter()
                    .all(|cell| cell.search_highlight == Some(expected))
            );
            assert!(
                line.cells[6..]
                    .iter()
                    .all(|cell| cell.search_highlight.is_none())
            );
        }
    }
    terminal.cancel_search();
    assert!(terminal.snapshot().lines.iter().all(|line| {
        line.cells
            .iter()
            .all(|cell| cell.search_highlight.is_none())
    }));
}

#[test]
fn navigating_into_another_run_starts_at_the_boundary_and_rejects_stale_queries() {
    let mut terminal = Terminal::new(12, 3, 100);
    for _ in 0..8 {
        terminal.feed(b"hit\r\n");
    }
    terminal.scroll_to(3);
    let id = terminal.start_search("hit".into(), true);
    assert_eq!(finish_search(&mut terminal).matches, 8);
    assert!(terminal.select_search_match(id, 7));
    assert_eq!(terminal.snapshot().search.current, Some(7));
    assert!(terminal.select_search_match(id, 0));
    assert_eq!(terminal.snapshot().search.current, Some(0));
    let offset = terminal.snapshot().display_offset;
    assert!(!terminal.select_search_match(id, 8));
    terminal.start_search("hi".into(), true);
    assert_eq!(finish_search(&mut terminal).matches, 8);
    assert!(!terminal.select_search_match(id, 7));
    assert_eq!(terminal.snapshot().search.current, None);
    assert_eq!(terminal.snapshot().display_offset, offset);
}

#[test]
fn search_navigation_wraps_when_no_match_is_visible() {
    let mut terminal = Terminal::new(12, 3, 100);
    terminal.feed(b"needle old\r\n1\r\n2\r\n3\r\n4\r\n5\r\n6\r\nneedle new");
    for (backwards, expected) in [(false, 1), (true, 0)] {
        terminal.scroll_to(3);
        terminal.start_search("needle".into(), true);
        assert_eq!(finish_search(&mut terminal).matches, 2);
        assert!(terminal.search_next(backwards));
        assert_eq!(terminal.search_status().current, Some(expected));
        assert!(terminal.search_next(backwards));
        assert_eq!(terminal.search_status().current, Some(1 - expected));
    }
}

#[test]
fn search_navigation_keeps_every_step_before_the_first_visible_hit() {
    for (keys, expected) in [
        ([false, false, false], 11),
        ([true, true, true], 9),
        ([false, false, true], 9),
        ([true, false, false], 1),
    ] {
        let mut t = Terminal::new(12, 3, 40);
        t.feed("hit\r\n".repeat(11).as_bytes());
        t.feed(b"hit");
        t.start_search("hit".into(), true);
        for backwards in keys {
            assert!(!t.search_step(1).complete);
            assert!(!t.search_next(backwards));
        }
        assert_eq!(finish_search(&mut t).current, Some(expected), "{keys:?}");
    }
}

#[test]
fn search_navigation_after_reflow_waits_for_the_actual_neighbor_of_the_restored_hit() {
    let mut t = Terminal::new(12, 4, 20);
    t.feed(b"hit\r\nhit\r\nhit\r\nhit");
    t.start_search("hit".into(), true);
    assert_eq!(finish_search(&mut t).matches, 4);
    assert!(t.search_next(true));
    assert_eq!(t.search_status().current, Some(3));
    t.resize(10, 4);
    assert_eq!(t.search_step(1).matches, 2);
    assert!(
        !t.search_next(true),
        "jumped from the last hit straight to the first"
    );
    assert_eq!(finish_search(&mut t).current, Some(2));
}

#[test]
fn search_navigation_never_wraps_at_a_partial_result_boundary() {
    for (backwards, expected) in [(false, 1), (true, 3)] {
        let mut t = Terminal::new(12, 4, 20);
        t.feed(b"hit\r\nhit\r\nhit\r\nhit");
        t.start_search("hit".into(), true);
        assert_eq!(t.search_step(1).matches, 1);
        assert!(t.search_next(false));
        assert!(
            !t.search_next(backwards),
            "premature wrap to the only known hit"
        );
        assert_eq!(t.search_status().current, Some(0));
        assert_eq!(finish_search(&mut t).current, Some(expected));
    }
}

#[test]
fn search_navigation_waits_for_the_scan_to_reach_the_viewport() {
    for (backwards, expected) in [(false, 147), (true, 149)] {
        let mut terminal = Terminal::new(12, 3, 200);
        for row in 0..150 {
            if row != 0 {
                terminal.feed(b"\r\n");
            }
            terminal.feed(format!("needle {row}").as_bytes());
        }
        terminal.start_search("needle".into(), true);
        assert_eq!(terminal.search_step(1).matches, 1);
        assert!(!terminal.search_next(backwards));
        assert_eq!(terminal.snapshot().display_offset, 0);
        assert_eq!(terminal.search_status().current, None);
        let status = finish_search(&mut terminal);
        assert_eq!(status.current, Some(expected));
        assert_eq!(terminal.snapshot().display_offset, 0);
    }
}

#[test]
fn manual_scroll_supersedes_pending_search_navigation() {
    for fractional in [false, true] {
        let mut t = Terminal::new(12, 3, 40);
        t.feed(b"hit\r\n");
        t.feed("line\r\n".repeat(12).as_bytes());
        t.start_search("hit".into(), true);
        assert_eq!(t.search_step(1).matches, 1);
        assert!(!t.search_next(false));

        if fractional {
            t.scroll_fractional(2.25);
        } else {
            t.scroll_to(3);
        }
        let status = finish_search(&mut t);
        let frame = t.snapshot();
        assert_eq!(frame.display_offset, 3);
        assert_eq!(frame.scroll_fraction, if fractional { 0.75 } else { 0. });
        assert_eq!(status.current, None);
        assert!(t.search_next(false));
        assert_eq!(t.search_status().current, Some(0));
        assert!(text(&t)[0].starts_with("hit"));
    }
}

#[test]
fn search_keeps_results_while_output_continues_and_rejects_stale_matches() {
    let mut t = Terminal::new(20, 3, 100);
    t.feed(b"needle\r\n");
    t.start_search("needle".into(), true);
    assert_eq!(finish_search(&mut t).matches, 1);
    for _ in 0..10 {
        t.feed(b"more\r\n");
        t.search_step(1);
        assert!(t.search_next(false));
    }
    t.feed(b"\x1b[3J");
    assert!(!t.search_next(false));
    let mut t = Terminal::new(20, 3, 100);
    t.feed(b"needle");
    t.start_search("needle".into(), true);
    finish_search(&mut t);
    t.feed(b"\rxxxxxx");
    assert!(!t.search_next(false));
    assert_eq!(finish_search(&mut t).matches, 0);
}

#[test]
fn search_refresh_only_needs_the_live_tail_after_history_is_searched() {
    let mut terminal = Terminal::new(20, 4, 512);
    terminal.feed(b"needle\r\n");
    terminal.feed(&b"other\r\n".repeat(480));
    terminal.start_search("needle".into(), true);
    assert_eq!(finish_search(&mut terminal).matches, 1);

    // A former screen row may be edited and scroll into history before the
    // actor gets to refresh the search. Both writes must be discovered.
    terminal.feed(b"\x1b[Hneedle\x1b[4;1H");
    terminal.feed(b"\r\nneedle");
    let status = terminal.search_step(5);
    assert!(status.complete, "a short append re-scanned stable history");
    assert_eq!(status.matches, 3);
    assert_eq!(status.scanned_rows, status.total_rows);

    terminal.feed(b"\rxxxxxx");
    let status = terminal.search_step(4);
    assert!(status.complete);
    assert_eq!(status.matches, 2);
}

#[test]
fn search_refresh_follows_a_wrapped_match_across_the_history_boundary() {
    let mut terminal = Terminal::new(6, 2, 512);
    terminal.feed(&b"---\r\n".repeat(300));
    terminal.feed(b"123neeabc\r\nnext");
    terminal.start_search("needle".into(), true);
    assert_eq!(finish_search(&mut terminal).matches, 0);
    terminal.feed(b"\x1b[Hdle");
    let status = terminal.search_step(3);
    assert_eq!(status.matches, 1);
    assert!(status.complete);
    terminal.feed(b"\x1b[Habc");
    assert_eq!(finish_search(&mut terminal).matches, 0);
}

#[test]
fn search_refresh_replaces_a_match_shadowed_by_an_earlier_overwrite() {
    let mut terminal = Terminal::new(8, 3, 32);
    terminal.feed(b"baa");
    terminal.start_search("aa".into(), true);
    assert_eq!(finish_search(&mut terminal).matches, 1);
    assert!(terminal.search_next(false));
    assert_eq!(terminal.search_results()[0].start_column, 1);

    terminal.feed(b"\ra");
    let status = finish_search(&mut terminal);
    assert_eq!(status.matches, 1);
    assert_eq!(status.current, None);
    assert_eq!(terminal.search_results()[0].start_column, 0);
}

#[test]
fn incremental_search_replaces_results_and_preserves_buffer_order() {
    let mut terminal = Terminal::new(8, 4, 10);
    terminal.feed(b"needle\r\nneedle\r\nneedle\r\nother");
    terminal.start_search("needle".into(), true);
    assert_eq!(terminal.search_step(1).matches, 1);
    assert!(terminal.search_next(false));
    assert_eq!(terminal.search_step(1).current, Some(0));

    terminal.feed(b"\x1b[Hxxxxxx\x1b[4;1Hneedle");
    let snapshot = terminal.snapshot();
    assert!(snapshot.lines[0].cells[0].search_highlight.is_none());
    assert!(snapshot.lines[1].cells[0].search_highlight.is_some());
    let progress = terminal.search_step(1);
    assert_eq!(progress.matches, 2);
    assert_eq!(progress.current, None);
    assert_eq!(finish_search(&mut terminal).matches, 3);
    for expected in 0..3 {
        assert!(terminal.search_next(false));
        assert_eq!(terminal.search_status().current, Some(expected));
    }

    // Reusing the removed match's location must not be blocked by a stale key.
    terminal.feed(b"\x1b[Hneedle\x1b[4;1Hxxxxxx");
    assert_eq!(finish_search(&mut terminal).matches, 3);
    let results = terminal.search_results();
    let rows: Vec<_> = results
        .iter()
        .map(|item| terminal.point_for(item.rows[0].id, 0).unwrap().line.0)
        .collect();
    assert_eq!(rows, [0, 1, 2]);
    let snapshot = terminal.snapshot();
    assert!(snapshot.lines[0].cells[0].search_highlight.is_some());
    assert!(snapshot.lines[3].cells[0].search_highlight.is_none());
}

#[test]
fn search_rejects_a_soft_wrapped_match_changed_between_slices() {
    let mut terminal = Terminal::new(4, 3, 10);
    terminal.feed(b"abcdefgh");
    terminal.start_search("cde".into(), true);
    assert_eq!(terminal.search_step(1).matches, 0);
    terminal.feed(b"\x1b[1;3HX");
    assert_eq!(terminal.search_step(1).matches, 0);
    assert_eq!(finish_search(&mut terminal).matches, 0);
    assert!(terminal.snapshot().lines.iter().all(|line| {
        line.cells
            .iter()
            .all(|cell| cell.search_highlight.is_none())
    }));
    terminal.feed(b"\x1b[1;3Hc");
    assert_eq!(finish_search(&mut terminal).matches, 1);
    assert!(
        terminal.snapshot().lines[0].cells[2]
            .search_highlight
            .is_some()
    );
}

#[test]
fn replacement_query_cancels_old_work_and_unicode_maps_to_cells() {
    let mut t = Terminal::new(8, 4, 100);
    t.feed("中Ä\r\nold\r\nnew".as_bytes());
    let old = t.start_search("old".into(), true);
    t.search_step(1);
    let new = t.start_search("中ä".into(), false);
    assert_ne!(old, new);
    assert_eq!(finish_search(&mut t).matches, 1);
    let snapshot = t.snapshot();
    assert!(snapshot.lines[0].cells[0].search_highlight.is_some());
    assert!(snapshot.lines[0].cells[1].search_highlight.is_some());
    assert!(snapshot.lines[0].cells[2].search_highlight.is_some());
    t.cancel_search();
    assert_eq!(t.search_status().matches, 0);
}

#[test]
fn search_case_folding_matches_unicode_equivalents_consistently() {
    for (text, query) in [
        ("ΟΣ", "ΟΣ"),
        ("ος", "οσ"),
        ("οσ", "ος"),
        ("S", "ſ"),
        ("K", "k"),
    ] {
        let mut terminal = Terminal::new(8, 2, 10);
        terminal.feed(text.as_bytes());
        terminal.start_search(query.into(), false);
        assert_eq!(
            finish_search(&mut terminal).matches,
            1,
            "{text:?} / {query:?}"
        );
        terminal.start_search(query.into(), true);
        assert_eq!(
            finish_search(&mut terminal).matches,
            usize::from(text == query)
        );
    }
}

#[test]
fn search_case_folding_preserves_wide_combining_and_wrapped_cell_ranges() {
    let mut terminal = Terminal::new(4, 3, 10);
    terminal.feed("中Οςe\u{301}!".as_bytes());
    terminal.start_search("中οσE\u{301}".into(), false);
    assert_eq!(finish_search(&mut terminal).matches, 1);
    let matches = terminal.search_results();
    assert_eq!(matches[0].start_column, 0);
    assert_eq!(matches[0].end_column, 0);
    assert_eq!(matches[0].rows.len(), 2);
    let snapshot = terminal.snapshot();
    assert!(
        snapshot.lines[0]
            .cells
            .iter()
            .all(|cell| cell.search_highlight.is_some())
    );
    assert!(snapshot.lines[1].cells[0].search_highlight.is_some());
    assert!(snapshot.lines[1].cells[1].search_highlight.is_none());
}

#[test]
fn search_keeps_regex_metacharacters_literal_in_both_case_modes() {
    let mut terminal = Terminal::new(32, 2, 10);
    terminal.feed(br"[A-Z]+\path (a.b)");
    for case_sensitive in [false, true] {
        for query in [r"[A-Z]+\path", "(a.b)"] {
            terminal.start_search(query.into(), case_sensitive);
            assert_eq!(finish_search(&mut terminal).matches, 1);
        }
        terminal.start_search(".*".into(), case_sensitive);
        assert_eq!(finish_search(&mut terminal).matches, 0);
    }
}

#[test]
fn search_finds_matches_across_long_wrapped_output_and_the_prompts_after_it() {
    let mut terminal = Terminal::new(128, 4, 800);
    let boundary = 64 * 1024;
    let mut line = String::from("hit");
    line.push_str(&"x".repeat(boundary - line.len() - 2));
    line.push_str("hit more hit\r\n$ hit");
    terminal.feed(line.as_bytes());
    terminal.start_search("hit".into(), true);
    let status = finish_search(&mut terminal);
    assert_eq!(status.matches, 4);
    assert!(!status.truncated);
    assert!(terminal.search_next(true));
    assert_eq!(terminal.search_status().current, Some(3));
    assert!(terminal.search_next(false));
    assert_eq!(terminal.search_status().current, Some(0));
    terminal.feed(b"\r\nnew hit");
    assert_eq!(finish_search(&mut terminal).matches, 5);
}

#[test]
fn search_keeps_non_overlapping_unicode_matches_across_long_lines() {
    let mut terminal = Terminal::new(128, 4, 800);
    let prefix = "x".repeat(65_000);
    let value = "K".repeat(13 * 42);
    terminal.feed(format!("{prefix}{value}").as_bytes());
    terminal.start_search("k".repeat(13), false);
    assert_eq!(finish_search(&mut terminal).matches, 42);
    for (i, hit) in terminal.search_results().iter().enumerate() {
        let column = (prefix.len() + 13 * i) % 128;
        assert_eq!(hit.start_column, column);
        assert_eq!(hit.end_column, (column + 12) % 128);
    }
}

#[test]
fn search_accepts_unicode_queries_at_the_byte_limit_without_expanding_grid_text() {
    let query = "ſ".repeat(2048);
    let mut terminal = Terminal::new(500, 10, 10);
    terminal.feed(query.as_bytes());
    for case_sensitive in [false, true] {
        terminal.start_search(query.clone(), case_sensitive);
        let status = finish_search(&mut terminal);
        assert!(!status.truncated);
        assert_eq!(status.matches, 1);
    }
    terminal.start_search(format!("{query}s"), false);
    let status = finish_search(&mut terminal);
    assert!(status.complete && status.truncated);
    assert_eq!(status.matches, 0);
}
#[test]
fn search_waterline_completes_despite_continuous_appends() {
    let mut t = Terminal::new(20, 4, 500);
    for _ in 0..200 {
        t.feed(b"old\r\n");
    }
    t.start_search("old".into(), true);
    let mut completed = false;
    for _ in 0..100 {
        t.feed(b"new\r\n");
        if t.search_step(4).complete {
            completed = true;
            break;
        }
    }
    assert!(completed);
}
#[test]
fn semantic_highlight_respects_ansi_and_overwrites() {
    let mut t = Terminal::new(40, 3, 100);
    t.feed(b"ERROR \x1b[31mERROR\x1b[0m WARN");
    let snapshot = t.snapshot();
    assert_eq!(snapshot.lines[0].cells[0].foreground, t.theme.error);
    assert_eq!(
        snapshot.lines[0].cells[6].foreground,
        t.theme.indexed_color(1)
    );
    assert_eq!(snapshot.lines[0].cells[12].foreground, t.theme.warn);
    t.feed(b"\rOK   ");
    assert_eq!(
        t.snapshot().lines[0].cells[0].foreground,
        t.theme.foreground
    );
    t.set_highlight(false);
    assert_eq!(
        t.snapshot().lines[0].cells[12].foreground,
        t.theme.foreground
    );
}
#[test]
fn highlight_matches_soft_wrap_and_theme_changes_clear_cache() {
    let mut t = Terminal::new(4, 4, 100);
    t.feed(b"ERROR");
    assert_eq!(t.snapshot().lines[0].cells[0].foreground, t.theme.error);
    assert_eq!(t.snapshot().lines[1].cells[0].foreground, t.theme.error);
    let mut theme = t.theme.clone();
    theme.error = 0x123456;
    theme.foreground = 0xabcdef;
    t.set_theme(theme);
    assert_eq!(t.snapshot().lines[1].cells[0].foreground, 0x123456);
    t.feed(b"\x1b[?1049h\x1b[HERROR");
    let alternate = t.snapshot();
    assert!(alternate.alternate_screen);
    assert_eq!(alternate.lines[0].cells[0].text, "E");
    assert_eq!(alternate.lines[0].cells[0].foreground, 0x123456);
    assert_eq!(alternate.lines[1].cells[0].foreground, 0x123456);
}
#[test]
fn disconnection_keeps_the_main_selection_copyable_and_extendable() {
    let mut t = Terminal::new(16, 3, 100);
    t.feed(b"one two three");
    t.begin_selection(4, 0, SelectionKind::Word);
    assert_eq!(t.selected_text().as_deref(), Some("two"));
    t.freeze();
    assert!(t.snapshot().is_read_only);
    assert!(t.snapshot().has_selection);
    assert_eq!(t.selected_text().as_deref(), Some("two"));
    t.update_selection(10, 0);
    assert_eq!(t.selected_text().as_deref(), Some("two three"));
}

#[test]
fn disconnection_never_maps_an_alternate_selection_onto_the_shell() {
    let mut t = Terminal::new(16, 3, 100);
    t.feed(b"main\x1b[?1049h\ralt");
    t.begin_selection(1, 0, SelectionKind::Word);
    assert_eq!(t.selected_text().as_deref(), Some("alt"));
    t.freeze();
    assert!(t.final_alt_snapshot().unwrap().has_selection);
    assert!(!t.snapshot().has_selection);
    assert_eq!(t.selected_text(), None);
}

#[test]
fn frozen_session_retains_main_history_and_final_alternate_without_protocol_execution() {
    let mut t = Terminal::new(12, 3, 100);
    t.feed(b"main\x1b[?1049halt");
    t.freeze();
    assert!(t.snapshot().is_read_only);
    assert!(!t.snapshot().alternate_screen);
    assert!(text(&t)[0].starts_with("main"));
    assert!(t.final_alt_snapshot().unwrap().alternate_screen);
    let before = text(&t);
    assert!(t.feed(b"overwrite\x1b[6n").is_empty());
    assert_eq!(text(&t), before);
    t.start_search("main".into(), true);
    assert_eq!(finish_search(&mut t).matches, 1);
}
#[test]
fn shrinking_budget_invalidates_evicted_anchors_and_results() {
    let mut t = Terminal::new(20, 3, 100);
    t.feed(b"needle\r\n1\r\n2\r\n3\r\n");
    t.scroll(100);
    t.begin_selection(0, 0, SelectionKind::Word);
    t.start_search("needle".into(), true);
    assert_eq!(finish_search(&mut t).matches, 1);
    t.set_history_budget(0);
    assert_eq!(t.snapshot().history_size, 0);
    assert!(t.selected_text().is_none());
    assert!(!t.search_next(false));
}

#[test]
fn unrelated_append_on_same_row_preserves_selection_and_match() {
    let mut t = Terminal::new(40, 3, 100);
    t.feed(b"needle ");
    t.begin_selection(0, 0, SelectionKind::Word);
    t.start_search("needle".into(), true);
    finish_search(&mut t);
    t.feed(b"unrelated suffix");
    assert_eq!(t.selected_text().as_deref(), Some("needle"));
    assert!(t.search_next(false));
    assert_eq!(finish_search(&mut t).matches, 1);
    assert!(t.snapshot().lines[0].cells[0].search_highlight.is_some());
}

#[test]
fn visual_line_selection_survives_mouse_release_and_drag() {
    let mut t = Terminal::new(8, 3, 100);
    t.feed(b"foo bar\r\nnext");
    t.begin_selection(4, 0, SelectionKind::Line);
    t.update_selection(4, 0);
    assert_eq!(t.selected_text().as_deref(), Some("foo bar"));
    t.update_selection(2, 1);
    assert_eq!(t.selected_text().as_deref(), Some("foo bar\nnext"));
}

#[test]
fn idle_and_cancelled_searches_have_no_pending_work() {
    let mut terminal = Terminal::new(80, 24, 100);
    assert!(terminal.search_status().complete);
    terminal.start_search("".into(), false);
    assert!(terminal.search_status().complete);
    terminal.start_search("query".into(), false);
    assert!(!terminal.search_status().complete);
    terminal.cancel_search();
    assert!(terminal.search_status().complete);
    assert!(terminal.search_step(1).complete);
}

#[test]
fn paused_viewport_keeps_its_row_and_reports_eviction_until_navigation() {
    let mut t = Terminal::new(8, 2, 3);
    t.feed(b"0\r\n1\r\n2\r\n3");
    t.scroll(2);
    assert!(text(&t)[0].starts_with('0'));
    t.feed(b"\r\n4");
    assert!(text(&t)[0].starts_with('0'));
    assert!(!t.snapshot().viewport_evicted);
    t.feed(b"\r\n5");
    assert!(text(&t)[0].starts_with('1'));
    assert!(t.snapshot().viewport_evicted);
    t.scroll(-1);
    assert!(!t.snapshot().viewport_evicted);
    t.set_history_limits(0, DEFAULT_HISTORY_BYTES);
    assert!(t.snapshot().viewport_evicted);
    assert_eq!(t.snapshot().history_size, 0);
    t.scroll_to_bottom();
    assert!(!t.snapshot().viewport_evicted);
}

#[test]
fn primary_viewport_eviction_during_alternate_screen_is_reported_on_return() {
    let mut t = Terminal::new(8, 2, 10);
    t.feed(b"0\r\n1\r\n2\r\n3\r\n4");
    t.scroll(20);
    t.feed(b"\x1b[?1049h\x1b[Halt");
    t.set_history_limits(1, DEFAULT_HISTORY_BYTES);
    assert!(text(&t)[0].starts_with("alt"));
    assert!(!t.snapshot().viewport_evicted);
    t.feed(b"\x1b[?1049l");
    assert!(t.snapshot().viewport_evicted);
    assert!(text(&t)[0].starts_with('2'));
}

#[test]
fn search_navigation_tracks_the_match_after_an_earlier_result_disappears() {
    let mut t = Terminal::new(8, 4, 10);
    t.feed(b"x\r\nx\r\nx");
    t.start_search("x".into(), true);
    assert_eq!(finish_search(&mut t).matches, 3);
    assert!(t.search_next(false));
    assert!(t.search_next(false));
    t.feed(b"\x1b[H.");
    assert!(t.search_next(false));
    assert_eq!(t.search_status().current, Some(1));
    let result = &t.search_results()[1];
    assert_eq!(t.main_tracker.positions.get(&result.rows[0].id).unwrap(), 2);
}

#[test]
fn newly_discovered_search_results_are_ordered_without_changing_current_match() {
    let mut t = Terminal::new(8, 4, 10);
    t.feed(b".\r\nx\r\nx");
    t.start_search("x".into(), true);
    finish_search(&mut t);
    assert!(t.search_next(false));
    t.feed(b"\x1b[Hx");
    assert!(
        !t.search_status().complete,
        "new output must wake the search actor"
    );
    assert_eq!(finish_search(&mut t).matches, 3);
    assert_eq!(t.search_status().current, Some(1));
    let positions: Vec<_> = t
        .search_results()
        .iter()
        .map(|m| t.main_tracker.positions.get(&m.rows[0].id).unwrap())
        .collect();
    assert_eq!(positions, vec![0, 1, 2]);
}

#[test]
fn oversized_search_query_is_rejected_without_searching_its_prefix() {
    let mut t = Terminal::new(8, 2, 10);
    t.feed(b"a");
    t.start_search("a".repeat(10_000), true);
    let status = t.search_step(1);
    assert!(status.complete && status.truncated);
    assert!(status.query.len() <= 4096);
    assert!(t.search.as_ref().unwrap().matcher.is_none());
    assert_eq!(status.matches, 0);
}

#[test]
fn mouse_release_does_not_erase_selection_invalidation_feedback() {
    let mut t = Terminal::new(8, 2, 10);
    t.feed(b"keep");
    t.begin_selection(0, 0, SelectionKind::Word);
    t.feed(b"\rX");
    t.update_selection(3, 0);
    assert!(t.snapshot().selection_invalidated);
    assert!(t.selected_text().is_none());
}

#[test]
fn repeated_combining_marks_are_bounded_even_when_rep_finishes_in_ascii() {
    let mut t = Terminal::new(8, 2, 10);
    t.feed("e\u{301}\x1b[99b".as_bytes());
    assert_eq!(
        t.snapshot().lines[0].cells[0].text.chars().count(),
        MAX_COMBINING + 1
    );
}

#[test]
fn string_gate_follows_escape_interrupts_and_embedded_controls() {
    let mut t = Terminal::new(8, 2, 10);
    t.feed(b"\x1b]2;title\x1b[H");
    t.feed("a".repeat(MAX_STRING_BYTES + 20).as_bytes());
    t.feed(b"\rOK");
    assert!(text(&t)[1].starts_with("OK"));
    let mut t = Terminal::new(8, 2, 10);
    let input = format!("\x1b\x01]2;{}\x07OK", "a".repeat(MAX_STRING_BYTES + 20));
    t.feed(input.as_bytes());
    assert!(t.snapshot().title.len() <= MAX_STRING_BYTES);
    assert!(text(&t)[0].starts_with("OK"));
    t.feed(b"\x1b]\x01\x028;id=test;https://example.test\x07x");
    assert!(
        t.term.grid()[Point::new(Line(0), Column(2))]
            .hyperlink()
            .is_none()
    );
}

#[test]
fn dim_semantic_text_keeps_ansi_dim_intensity() {
    let mut t = Terminal::new(10, 2, 10);
    t.feed(b"\x1b[2mERROR");
    assert_eq!(
        t.snapshot().lines[0].cells[0].foreground,
        dim(Theme::default().error)
    );
}

#[test]
fn alternate_budget_reduction_preserves_screens_and_drop_releases_cached_extras() {
    let mut t = Terminal::new(8, 2, 30);
    let row = format!("e{}\r\n", "\u{301}".repeat(MAX_COMBINING));
    for _ in 0..12 {
        t.feed(row.as_bytes());
    }
    let removed: Vec<_> = (t.term.grid().topmost_line().0..0)
        .map(|line| {
            Arc::downgrade(
                t.term.grid()[Point::new(Line(line), Column(0))]
                    .extra
                    .as_ref()
                    .unwrap(),
            )
        })
        .collect();
    assert!(!removed.is_empty());
    let main_cursor = t.term.grid().cursor.point;
    t.feed(b"\x1b[?1049h\x1b[1;2H\x1b[31mALT\x1b[?1h");
    let alternate = t.snapshot();
    // Shrinking history must preserve the active alternate screen and saved
    // main cursor. Upstream is allowed to cache the removed cell allocations.
    t.set_history_limits(0, DEFAULT_HISTORY_BYTES);
    let after = t.snapshot();
    assert!(after.alternate_screen && after.modes.application_cursor);
    assert_eq!(after.cursor.row, alternate.cursor.row);
    assert_eq!(after.cursor.column, alternate.cursor.column);
    assert_eq!(after.lines[0].cells, alternate.lines[0].cells);
    t.feed(b"\x1b[?1049l");
    assert_eq!(t.term.grid().cursor.point, main_cursor);
    assert_eq!(t.snapshot().history_size, 0);
    assert_eq!(t.snapshot().history_limit, 0);
    t.feed(row.as_bytes());
    assert_eq!(t.snapshot().history_size, 0);
    drop(t);
    assert!(removed.iter().all(|extra| extra.upgrade().is_none()));
}

#[test]
fn soft_wrap_appended_after_a_match_preserves_selection_and_search_identity() {
    let mut t = Terminal::new(4, 3, 10);
    t.feed(b"abcd");
    t.begin_selection(3, 0, SelectionKind::Character);
    t.update_selection(2, 0);
    t.update_selection(3, 0);
    t.start_search("d".into(), true);
    assert_eq!(finish_search(&mut t).matches, 1);
    t.feed(b"e");
    assert_eq!(t.selected_text().as_deref(), Some("d"));
    assert!(t.search_next(false));
    assert!(t.snapshot().lines[0].cells[3].search_highlight.is_some());
}

#[test]
fn height_resize_preserves_history_selection_search_and_viewport_identity() {
    let mut t = Terminal::new(12, 3, 30);
    t.feed(b"keep\r\none\r\ntwo\r\nthree\r\nfour");
    t.scroll(2);
    t.begin_selection(1, 0, SelectionKind::Word);
    let row_id = t.selection_anchor.as_ref().unwrap().start.0;
    let query_id = t.start_search("keep".into(), true);
    assert_eq!(finish_search(&mut t).matches, 1);
    let history_limit = t.snapshot().history_limit;
    for rows in [4, 3] {
        t.resize(12, rows);
        assert_eq!(t.selected_text().as_deref(), Some("keep"));
        assert_eq!(t.selection_anchor.as_ref().unwrap().start.0, row_id);
        assert_eq!(t.search_status().query_id, query_id);
        assert_eq!(t.snapshot().history_limit, history_limit);
        assert!(!t.snapshot().selection_invalidated);
        assert!(!t.snapshot().viewport_evicted);
        assert!(text(&t)[0].starts_with("keep"));
        assert!(t.search_next(false));
    }
}

#[test]
fn height_resize_keeps_alternate_selection_and_paused_primary_search() {
    let mut t = Terminal::new(8, 3, 20);
    t.feed(b"needle\r\none\r\ntwo\r\nthree");
    let query_id = t.start_search("needle".into(), true);
    assert_eq!(finish_search(&mut t).matches, 1);
    t.feed(b"\x1b[?1049h\x1b[HALT");
    t.begin_selection(1, 0, SelectionKind::Word);
    t.resize(8, 4);
    assert_eq!(t.selected_text().as_deref(), Some("ALT"));
    assert!(t.search_status().paused);
    assert_eq!(t.search_status().query_id, query_id);
    t.resize(8, 3);
    assert_eq!(t.selected_text().as_deref(), Some("ALT"));
    t.feed(b"\x1b[?1049l");
    assert!(!t.search_status().paused);
    assert_eq!(t.search_status().query_id, query_id);
    assert_eq!(finish_search(&mut t).matches, 1);
    assert!(t.search_next(false));
}

#[test]
fn height_resize_invalidates_selection_and_matches_for_removed_rows() {
    let mut t = Terminal::new(8, 4, 0);
    t.feed(b"top\r\none\r\ntwo\r\nbottom\x1b[H");
    t.begin_selection(1, 3, SelectionKind::Word);
    let query_id = t.start_search("bottom".into(), true);
    assert_eq!(finish_search(&mut t).matches, 1);
    t.resize(8, 3);
    assert!(t.selected_text().is_none());
    assert!(t.snapshot().selection_invalidated);
    assert_eq!(t.search_status().query_id, query_id);
    assert!(!t.search_next(false));
}

#[test]
fn width_resize_preserves_selected_text_and_restarts_soft_wrap_search() {
    let mut t = Terminal::new(4, 3, 20);
    t.feed(b"abcdef");
    t.begin_selection(2, 0, SelectionKind::Character);
    t.update_selection(0, 1);
    assert_eq!(t.selected_text().as_deref(), Some("cde"));
    let query_id = t.start_search("cde".into(), true);
    assert_eq!(finish_search(&mut t).matches, 1);
    t.resize(6, 3);
    assert_eq!(t.selected_text().as_deref(), Some("cde"));
    assert!(!t.snapshot().selection_invalidated);
    assert_ne!(t.search_status().query_id, query_id);
    assert_eq!(finish_search(&mut t).matches, 1);
    assert!(text(&t)[0].starts_with("abcdef"));
    t.start_search("x".repeat(5000), true);
    t.resize(7, 3);
    assert!(t.search_status().truncated);
    assert!(t.search.as_ref().unwrap().matcher.is_none());
}

#[test]
fn width_resize_keeps_the_reading_line_without_a_selection() {
    let mut t = Terminal::new(24, 4, 200);
    for row in 0..30 {
        t.feed(format!("{row:02}:abcdefghijklmnopqr\r\n").as_bytes());
    }
    t.scroll(15);
    let expected = text(&t)[0][..3].to_owned();
    assert!(!t.snapshot().has_selection);
    for (columns, rows) in [(12, 5), (36, 3), (8, 6), (24, 4)] {
        t.resize(columns, rows);
        assert!(
            text(&t)[0].starts_with(&expected),
            "{columns}x{rows}: {:?}",
            text(&t)
        );
        assert!(!t.snapshot().viewport_evicted);
        t.feed(b"more output\r\n");
        assert!(text(&t)[0].starts_with(&expected));
    }
    t.scroll_to_bottom();
    t.resize(12, 4);
    assert_eq!(t.snapshot().display_offset, 0);
}

#[test]
fn width_resize_keeps_the_current_repeated_search_match_while_rescanning() {
    let mut t = Terminal::new(24, 4, 200);
    for _ in 0..12 {
        t.feed("中文😀 needle e\u{301} needle\r\n".as_bytes());
    }
    t.scroll_to(usize::MAX);
    t.start_search("needle".into(), true);
    assert_eq!(finish_search(&mut t).matches, 24);
    for _ in 0..10 {
        assert!(t.search_next(false));
    }
    assert_eq!(t.search_status().current, Some(9));
    t.resize(10, 6);
    t.search_step(1);
    t.resize(18, 5);
    assert_eq!(finish_search(&mut t).current, Some(9));
    for (columns, rows) in [(11, 6), (32, 4), (7, 8), (24, 4)] {
        t.resize(columns, rows);
        assert!(
            t.search_status().current.is_some(),
            "current match vanished before rescan"
        );
        assert!(t.snapshot().lines.iter().any(|line| {
            line.cells
                .iter()
                .any(|cell| cell.search_highlight == Some(SearchHighlight::Current))
        }));
        while !t.search_step(1).complete {
            assert!(t.search_status().current.is_some());
        }
        assert_eq!(t.search_status().matches, 24);
        assert_eq!(t.search_status().current, Some(9));
    }
    assert!(t.search_next(false));
    assert_eq!(t.search_status().current, Some(10));
    t.resize(16, 4);
    t.start_search("absent".into(), true);
    let status = finish_search(&mut t);
    assert_eq!(status.matches, 0);
    assert_eq!(status.current, None);
    assert!(!status.current_unavailable);
}

#[test]
fn reflow_search_keeps_retained_tail_matches_and_rejects_removed_duplicate_rows() {
    let mut tail = Terminal::new(24, 3, 2);
    tail.feed(b"abcdefghijklmnopqrstuvwxyz0123456789 needle");
    tail.start_search("needle".into(), true);
    assert_eq!(finish_search(&mut tail).matches, 1);
    assert!(tail.search_next(false));
    tail.resize(8, 3);
    let status = finish_search(&mut tail);
    assert_eq!(status.matches, 1);
    assert_eq!(
        status.current,
        Some(0),
        "the matched suffix is still retained"
    );
    assert!(!status.current_unavailable);

    let mut duplicate = Terminal::new(12, 5, 0);
    duplicate.feed(b"needle\r\nneedle\r\nneedle\r\nneedle\r\nneedle\x1b[H");
    duplicate.start_search("needle".into(), true);
    assert_eq!(finish_search(&mut duplicate).matches, 5);
    for _ in 0..4 {
        assert!(duplicate.search_next(false));
    }
    duplicate.resize(10, 3);
    let status = finish_search(&mut duplicate);
    assert_eq!(status.matches, 3);
    assert_eq!(
        status.current, None,
        "a removed row must not become a different identical row"
    );
    assert!(status.current_unavailable);
    assert!(duplicate.search_next(false));
    assert!(!duplicate.search_status().current_unavailable);
}

#[test]
fn reflow_does_not_drag_a_reader_back_to_an_offscreen_search_match() {
    let mut t = Terminal::new(24, 4, 200);
    for row in 0..30 {
        t.feed(format!("{row:02}:needle abcdefghijk\r\n").as_bytes());
    }
    t.scroll_to(usize::MAX);
    t.start_search("needle".into(), true);
    finish_search(&mut t);
    assert!(t.search_next(false));
    t.scroll_to(10);
    let expected = text(&t)[0][..3].to_owned();
    t.feed(b"new\r\n");
    assert!(t.snapshot().new_output);
    t.resize(12, 6);
    assert!(text(&t)[0].starts_with(&expected));
    assert!(t.snapshot().new_output);
    assert_eq!(finish_search(&mut t).current, Some(0));
    assert!(t.snapshot().lines.iter().all(|line| {
        line.cells
            .iter()
            .all(|cell| cell.search_highlight != Some(SearchHighlight::Current))
    }));
}

#[test]
fn reflow_reports_evicted_reading_and_search_positions_without_reselecting_text() {
    let mut t = Terminal::new(24, 3, 2);
    t.feed(b"old needle\r\nsecond line\r\nthird line\r\nfourth line\r\nfifth line");
    t.scroll_to(usize::MAX);
    t.start_search("needle".into(), true);
    finish_search(&mut t);
    assert!(t.search_next(false));
    t.resize(6, 3);
    let status = finish_search(&mut t);
    assert_eq!(status.current, None);
    assert!(status.current_unavailable);
    assert!(t.snapshot().viewport_evicted);
    t.feed(b"\r\nneedle");
    let status = finish_search(&mut t);
    assert_eq!(status.matches, 1);
    assert_eq!(status.current, None);
    assert!(status.current_unavailable);
    t.start_search("needle".into(), true);
    assert!(!t.search_status().current_unavailable);
}

#[test]
fn reflow_does_not_revive_a_search_match_split_by_inserted_rows() {
    let mut t = Terminal::new(4, 5, 16);
    t.feed(b"needle");
    t.start_search("needle".into(), true);
    assert_eq!(finish_search(&mut t).matches, 1);
    assert!(t.search_next(false));
    t.feed(b"\x1b[2;1H\x1b[L");
    t.resize(6, 5);
    let status = finish_search(&mut t);
    assert_eq!(status.matches, 0);
    assert_eq!(status.current, None);
    assert!(status.current_unavailable);
}

#[test]
fn resizing_keeps_a_visible_search_match_without_rewinding_inside_a_long_match() {
    let query = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let mut t = Terminal::new(12, 4, 100);
    t.feed(format!("{query}\r\n{}", "tail\r\n".repeat(12)).as_bytes());
    t.scroll_to(usize::MAX);
    t.start_search(query.into(), true);
    finish_search(&mut t);
    assert!(t.search_next(false));
    t.scroll(-2);
    let expected = text(&t)[0][..6].to_owned();
    t.resize(6, 4);
    assert_eq!(text(&t)[0], expected);
    assert_eq!(finish_search(&mut t).current, Some(0));

    let mut t = Terminal::new(12, 8, 100);
    for _ in 0..20 {
        t.feed(b"needle\r\n");
    }
    t.scroll_to(usize::MAX);
    t.start_search("needle".into(), true);
    finish_search(&mut t);
    for _ in 0..6 {
        assert!(t.search_next(false));
    }
    t.resize(12, 3);
    assert_eq!(finish_search(&mut t).current, Some(5));
    assert!(t.snapshot().lines.iter().any(|line| {
        line.cells
            .iter()
            .any(|cell| cell.search_highlight == Some(SearchHighlight::Current))
    }));
}

#[test]
fn selection_reflow_retains_wide_glyphs_spaces_blank_lines_and_repeated_text() {
    for value in [
        "prefix中文😀e\u{301}suffix",
        "alpha  \r\n\r\nbeta  ",
        "same\r\nsame\r\nsame",
        "\r\n",
        "  \r\n\r\n",
    ] {
        let mut terminal = Terminal::new(12, 8, 128);
        terminal.feed(value.as_bytes());
        terminal.select_all();
        let expected = terminal.selected_text().unwrap();
        for width in [7, 20, 4, 12] {
            terminal.resize(width, 8);
            assert_eq!(
                terminal.selected_text().as_deref(),
                Some(expected.as_str()),
                "{value:?} at width {width}"
            );
            assert!(
                terminal
                    .snapshot()
                    .lines
                    .iter()
                    .any(|line| line.cells.iter().any(|cell| cell.selected)),
                "selection must remain visible after resizing {value:?} to {width}"
            );
        }
    }
    let mut terminal = Terminal::new(8, 3, 0);
    terminal.feed(b"12345678abcdefgh");
    terminal.select_all();
    terminal.resize(2, 3);
    assert!(
        terminal.selected_text().is_none(),
        "evicted selection must not attach to different text"
    );
    assert!(terminal.snapshot().selection_invalidated);
}
#[test]
fn selectable_content_includes_offscreen_history_and_emitted_whitespace_only() {
    let mut terminal = Terminal::new(12, 3, 30);
    assert!(!terminal.snapshot().has_content);
    terminal.feed(b"\x1b[3;8H");
    assert!(!terminal.snapshot().has_content);
    terminal.feed(b" ");
    assert!(terminal.snapshot().has_content);
    terminal.feed(b"\x1bc\n");
    assert!(terminal.snapshot().has_content);
    terminal.feed(b"\x1bcold\r\n\r\n\r\n\x1b[2J");
    assert!(
        terminal.snapshot().has_content,
        "history remains selectable"
    );
    terminal.feed(b"\x1b[3J");
    assert!(!terminal.snapshot().has_content);
    terminal.feed(b"\x1b[?1049h");
    assert!(!terminal.snapshot().has_content);
    terminal.feed(b"app");
    assert!(terminal.snapshot().has_content);
}

#[test]
fn search_uses_visible_text_and_maps_combining_characters_back_to_the_right_columns() {
    let mut t = Terminal::new(32, 3, 100);
    t.feed("中\x1b[8mxyz\u{301}\x1b[28me\u{301}".as_bytes());
    t.begin_selection(0, 0, SelectionKind::Character);
    t.update_selection(5, 0);
    let query = t.selection_search_query().unwrap();
    assert_eq!(query, "中   e\u{301}");
    t.start_search(query, true);
    assert_eq!(finish_search(&mut t).matches, 1);
    let result = &t.search_results()[0];
    assert_eq!((result.start_column, result.end_column), (0, 5));
    t.start_search("xyz".into(), true);
    assert_eq!(finish_search(&mut t).matches, 0);
}

#[test]
fn search_seed_uses_a_short_logical_line_and_preserves_literal_selection() {
    let mut terminal = Terminal::new(8, 4, 100);
    assert_eq!(terminal.selection_search_query(), None);
    terminal.feed("  中hello world ".as_bytes());
    terminal.select_all();
    assert_eq!(
        terminal.selection_search_query().as_deref(),
        Some("  中hello world ")
    );
    terminal.start_search(terminal.selection_search_query().unwrap(), true);
    assert_eq!(finish_search(&mut terminal).matches, 1);
    terminal.start_search("world  ".into(), true);
    assert_eq!(finish_search(&mut terminal).matches, 0);
    terminal.feed(b"\r\nnext");
    terminal.select_all();
    assert_eq!(terminal.selection_search_query(), None);
    terminal.feed(b"\x1bc   ");
    terminal.select_all();
    assert_eq!(terminal.selection_search_query(), None);
    terminal.feed(b"\x1bc");
    terminal.feed("中".repeat(256).as_bytes());
    terminal.select_all();
    assert_eq!(terminal.selection_search_query(), Some("中".repeat(256)));
    terminal.feed(b"x");
    terminal.select_all();
    assert_eq!(terminal.selection_search_query(), None);
}
#[test]
fn pointer_selection_uses_character_edges_and_shift_click_keeps_its_anchor() {
    use super::{
        SelectionPoint as P,
        SelectionSide::{Left, Right},
    };
    let mut terminal = Terminal::new(24, 4, 30);
    terminal.feed("alpha 中文😀 beta".as_bytes());
    terminal.begin_selection_at(P::new(0, 0, Left), SelectionKind::Character, false);
    terminal.update_selection_at(P::new(4, 0, Left));
    assert_eq!(terminal.selected_text().as_deref(), Some("alph"));
    terminal.update_selection_at(P::new(4, 0, Right));
    assert_eq!(terminal.selected_text().as_deref(), Some("alpha"));
    terminal.begin_selection_at(P::new(11, 0, Right), SelectionKind::Character, true);
    assert_eq!(terminal.selected_text().as_deref(), Some("alpha 中文😀"));
    terminal.begin_selection_at(P::new(2, 0, Right), SelectionKind::Character, true);
    assert_eq!(terminal.selected_text().as_deref(), Some("alp"));
    terminal.begin_selection_at(P::new(4, 0, Right), SelectionKind::Character, false);
    terminal.update_selection_at(P::new(1, 0, Left));
    assert_eq!(terminal.selected_text().as_deref(), Some("lpha"));
    terminal.begin_selection_at(P::new(6, 0, Left), SelectionKind::Character, true);
    assert_eq!(terminal.selected_text().as_deref(), Some(" "));
    terminal.feed(b"\rchanged");
    terminal.begin_selection_at(P::new(11, 0, Right), SelectionKind::Character, true);
    assert_eq!(
        terminal.selected_text(),
        None,
        "an invalidated anchor must not select different content"
    );
}

#[test]
fn reversed_selection_keeps_its_fixed_edge_after_reflow_and_rejects_a_changed_pending_anchor() {
    use super::{
        SelectionPoint as P,
        SelectionSide::{Left, Right},
    };
    let mut terminal = Terminal::new(16, 5, 20);
    terminal.feed(b"alpha beta");
    terminal.begin_selection_at(P::new(4, 0, Right), SelectionKind::Character, false);
    terminal.update_selection_at(P::new(1, 0, Left));
    terminal.resize(12, 5);
    assert_eq!(terminal.selected_text().as_deref(), Some("lpha"));
    terminal.begin_selection_at(P::new(9, 0, Right), SelectionKind::Character, true);
    assert_eq!(terminal.selected_text().as_deref(), Some(" beta"));
    terminal.clear_selection();
    terminal.begin_selection_at(P::new(0, 0, Left), SelectionKind::Character, false);
    terminal.feed(b"\rX");
    terminal.begin_selection_at(P::new(4, 0, Right), SelectionKind::Character, true);
    assert_eq!(terminal.selected_text(), None);
}
#[test]
fn snapshots_share_unchanged_rows_without_reusing_changed_selection_or_text() {
    let mut t = Terminal::new(40, 4, 20);
    t.feed(b"https://example.com\r\nsecond\r\nthird");
    let first = t.snapshot();
    let same = t.snapshot();
    assert_eq!(first.lines[0].cells.as_ptr(), same.lines[0].cells.as_ptr());
    t.feed(b"!");
    let changed = t.snapshot();
    assert_eq!(
        first.lines[0].cells.as_ptr(),
        changed.lines[0].cells.as_ptr()
    );
    assert_ne!(
        first.lines[2].cells.as_ptr(),
        changed.lines[2].cells.as_ptr()
    );
    assert_eq!(changed.lines[2].cells[5].text, "!");
    t.start_search("second".into(), true);
    while !t.search_step(256).complete {}
    let searched = t.snapshot();
    assert!(searched.lines[1].cells[0].search_highlight.is_some());
    assert!(first.lines[1].cells[0].search_highlight.is_none());
    assert_eq!(
        first.lines[0].cells.as_ptr(),
        searched.lines[0].cells.as_ptr()
    );
}

#[test]
fn utf8_logs_batch_text_without_skipping_a_wide_character_or_a_split_cluster() {
    let mut term = Terminal::new(200, 3, 0);
    let payload = "中".repeat(100);
    term.feed(payload.as_bytes());
    let observations = term.line_times.observations;
    let second = "文\u{301}\x1b[31m警告\x1b[0m";
    term.feed(&second.as_bytes()[..2]);
    term.feed(&second.as_bytes()[2..]);
    let snapshot = term.snapshot();
    assert!(snapshot.lines[0].wrapped);
    assert_eq!(snapshot.lines[0].cells[198].text, "中");
    assert_eq!(snapshot.lines[1].cells[0].text, "文\u{301}");
    assert_eq!(snapshot.lines[1].cells[4].text, "告");
    assert_ne!(
        snapshot.lines[1].cells[2].foreground,
        snapshot.lines[1].cells[0].foreground
    );
    assert!(observations <= 3, "{observations} per-byte observations");
}

#[test]
fn plain_output_batches_metadata_without_changing_terminal_semantics() {
    let mut t = Terminal::new(80, 4, 20);
    t.feed(b"ordinary text with numbers 12345 and punctuation ()[] followed by more text");
    assert!(t.line_times.observations <= 2);
    let examples: &[&[u8]] = &[
        b"long ascii line that wraps across many rows\r\nnext\ttext\x1b[2D!!\x1b[31mred\x1b[0m",
        "中文😀e\u{301} ASCII\r\nmore words\x1b[2;3Hoverwrite".as_bytes(),
        "一二三四五A六七\u{301}八九\x1b[31m十\x1b[0m１２３".as_bytes(),
        "aΔ🌳文\x1b[3b\x1b]0;中\x07\r\n中\u{200d}文\x1b[?7l文字很长不换行".as_bytes(),
        b"\x1b(0lqqqk\x1b(Bnormal\x1b[4hinsert text\x1b[4l\x1b[?7lno wrapping text",
        b"\x1b]133;A\x07$ \x1b]133;B\x07echo text\r\n\x1b]133;C\x07output\r\n\x1b]133;D;0\x07",
        b"\x1b]8;;https://example.invalid\x07label\x1b]8;;\x07\x1bPignored\x1b\\text\x1b[?1049halt\x1b[?1049lmain",
        b"\xf0\x9fASCII\xc2\x1b[31mcolored\xffplain\x1b[2Jfresh\x1b[3J",
    ];
    for &input in examples {
        let mut bulk = Terminal::new(12, 4, 20);
        let mut single = Terminal::new(12, 4, 20);
        let now = LineTimestamp::at(10);
        let actual = bulk.feed_at(input, now);
        let expected: Vec<_> = input
            .iter()
            .flat_map(|byte| single.feed_at(&[*byte], now))
            .collect();
        assert_eq!(actual, expected);
        let a = bulk.snapshot();
        let b = single.snapshot();
        for (a, b) in a.lines.iter().zip(&b.lines) {
            assert_eq!(a.cells, b.cells, "{input:?}");
            assert_eq!(a.received_at, b.received_at);
            assert_eq!(a.number, b.number);
        }
        assert_eq!(
            (a.cursor.row, a.cursor.column),
            (b.cursor.row, b.cursor.column)
        );
        assert_eq!(a.shell.interaction, b.shell.interaction);
    }
}
