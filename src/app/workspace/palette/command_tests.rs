use super::super::test_support::workspace;
use super::*;

fn saved() -> QuickCommand {
    QuickCommand {
        id: Uuid::new_v4(),
        name: "List".into(),
        command: "ls".into(),
    }
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn searching_the_command_palette_for_the_files_shortcut_opens_sftp(app: &mut gpui::TestAppContext) {
    let (dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    let (_server, _) = super::super::test_support::open_files(&owner, dir.path(), cx);
    for query in ["Ctrl+Shift+S", "ctrl + shift + s"] {
        owner.update_in(cx, |ws, window, cx| ws.close_utility_panel(window, cx));
        cx.simulate_keystrokes("ctrl-shift-p");
        cx.simulate_input(query);
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.update(|window, cx| {
            let ws = owner.read(cx);
            assert!(
                ws.active_files(window).is_some(),
                "{query} did not open SFTP"
            );
            assert!(!ws.ui_for(window).palette.is_open());
        });
    }
}

#[gpui::test]
fn saved_command_search_prefers_the_exact_name(app: &mut gpui::TestAppContext) {
    let config = AppConfig {
        quick_commands: vec![
            QuickCommand {
                name: "Check API production".into(),
                command: "curl https://prod.example".into(),
                ..saved()
            },
            QuickCommand {
                name: "Check API".into(),
                command: "curl https://dev.example".into(),
                ..saved()
            },
        ],
        ..Default::default()
    };
    let (_dir, owner, ref mut cx) = workspace(app, config);
    cx.update(|window, _| window.activate_window());
    for (query, keys, expected) in [
        ("check api", "enter", "curl https://dev.example"),
        ("api check", "enter", "curl https://dev.example"),
        ("api check", "down enter", "curl https://prod.example"),
        ("check api", "down enter", "curl https://prod.example"),
    ] {
        cx.simulate_keystrokes("ctrl-shift-p");
        cx.simulate_input(query);
        cx.run_until_parked();
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        owner.read_with(cx, |ws, cx| {
            assert_eq!(ws.primary.ui.palette.command.read(cx).value(), expected);
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
    }
}

#[gpui::test]
fn saved_command_search_matches_visible_words_in_any_order(app: &mut gpui::TestAppContext) {
    let command = QuickCommand {
        name: "Check web status".into(),
        command: "systemctl status nginx".into(),
        id: Uuid::new_v4(),
    };
    let id = command.id;
    let config = AppConfig {
        quick_commands: vec![command],
        ..Default::default()
    };
    let (_dir, owner, ref mut cx) = workspace(app, config);
    cx.update(|window, _| window.activate_window());
    cx.simulate_keystrokes("ctrl-shift-p");
    for (query, expected) in [
        ("check status", true),
        ("status CHECK", true),
        ("check nginx", false),
    ] {
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input(query);
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            let items = ws.palette_items(window, cx);
            assert_eq!(
                items
                    .iter()
                    .any(|item| matches!(item.action, Action::Edit(target) if target == id)),
                expected,
                "{query}"
            );
        });
    }
}

fn start_editor(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>, id: Uuid) {
    window.activate_window();
    ws.toggle_palette(PaletteScope::Commands, window, cx);
    ws.edit_quick_command(Some(id), String::new(), window, cx);
}

fn interrupt_space(cx: &mut gpui::VisualTestContext, repeat: bool) {
    cx.simulate_keystrokes("space");
    crate::app::switch_windows(cx);
    if repeat {
        crate::app::repeat_key(cx, "space");
    }
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("space").unwrap(),
    });
    cx.run_until_parked();
}

#[gpui::test]
fn switching_windows_interrupts_command_save_without_losing_the_draft(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    owner.update_in(cx, |ws, window, cx| {
        let command = saved();
        let id = command.id;
        ws.config.quick_commands.push(command);
        start_editor(ws, window, cx, id);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("List files");
    cx.run_until_parked();
    cx.simulate_keystrokes("shift-tab");
    for repeat in [false, true] {
        interrupt_space(cx, repeat);
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.config.quick_commands[0].name, "List", "repeat={repeat}")
        });
    }
    crate::app::interrupt_click(cx, "save-command");
    owner.read_with(cx, |ws, cx| {
        assert_eq!(ws.config.quick_commands[0].name, "List");
        assert_eq!(ws.primary.ui.palette.name.read(cx).value(), "List files");
    });
    let save = cx.debug_bounds("save-command").unwrap().center();
    cx.simulate_click(save, Default::default());
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.config.quick_commands[0].name, "List files")
    });
}

#[gpui::test]
fn a_held_space_cannot_save_a_command_when_clicking_another_action(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    let cmd = saved();
    owner.update_in(cx, |ws, window, cx| {
        ws.config.quick_commands.push(cmd.clone());
        start_editor(ws, window, cx, cmd.id);
    });
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Draft");
    cx.simulate_keystrokes("shift-tab");
    crate::app::interrupt_space_with_click(cx, "delete-saved-command");
    owner.read_with(cx, |ws, _| assert_eq!(ws.config.quick_commands[0], cmd));
    assert!(cx.has_pending_prompt());
}

#[gpui::test]
fn command_editor_reverse_tab_reaches_the_last_available_action(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    let cmd = saved();
    for saving in [true, false] {
        owner.update_in(cx, |ws, window, cx| {
            ws.config.quick_commands = vec![cmd.clone()];
            start_editor(ws, window, cx, cmd.id);
            ws.modal_saving = saving;
        });
        cx.run_until_parked();
        if !saving {
            cx.simulate_keystrokes("ctrl-a");
            cx.simulate_input("List files");
        }
        for (keys, on_name) in [("shift-tab", false), ("tab", true)] {
            cx.simulate_keystrokes(keys);
            cx.run_until_parked();
            cx.update(|window, cx| {
                let panel = &owner.read(cx).primary.ui.palette;
                assert!(panel.focus.contains_focused(window, cx));
                assert_eq!(
                    panel.name.read(cx).focus_handle().is_focused(window),
                    on_name
                );
            });
        }
        cx.simulate_keystrokes("shift-tab enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(
                ws.config.quick_commands[0].name,
                if saving { "List" } else { "List files" }
            );
            assert!(!ws.primary.ui.palette.is_open());
        });
    }
}

#[cfg(target_os = "linux")]
fn command_history(
    app: &mut gpui::TestAppContext,
    path: &str,
) -> (
    tempfile::TempDir,
    tokio::runtime::Runtime,
    Entity<Workspace>,
    gpui::VisualTestContext,
) {
    let (dir, owner, mut cx) = workspace(app, Default::default());
    let output = "\x1b]133;A\x07$ \x1b]133;B\x07cargo check --all-targets\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;0\x07";
    let (server, ssh, [session]) =
        crate::app::test_ssh::with_session_outputs(dir.path(), [(path, output)], |_| {});
    owner.update_in(&mut cx, |ws, window, cx| {
        window.activate_window();
        let slot = ws.reserve_pane(None, None);
        ws.add_session(
            rustterm::config::Profile::ssh("Build", ssh),
            Ok(session),
            slot,
            window,
            cx,
        );
        ws.toggle_palette(PaletteScope::Commands, window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input("projecta cargo");
    cx.run_until_parked();
    (dir, server, owner, cx)
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn history_search_shares_narrow_rows_with_the_working_directory(app: &mut gpui::TestAppContext) {
    let path = "/srv/long-directory-name/another-component/environment/production/ProjectA";
    let (_dir, _server, owner, ref mut cx) = command_history(app, path);
    for width in [340., 400., 860.] {
        cx.simulate_resize(gpui::size(px(width), px(560.)));
        cx.run_until_parked();
        let name = cx.debug_bounds("palette-name-0").unwrap();
        let detail = cx.debug_bounds("palette-detail-0").unwrap();
        let actions = cx.debug_bounds("palette-actions-0").unwrap();
        assert!(
            detail.size.width > px(0.) && name.size.width >= detail.size.width,
            "a long directory crowded out the command: {name:?}, {detail:?}"
        );
        assert!(name.right() <= detail.left() && detail.right() <= actions.left());
        assert!(actions.right() < px(width));
    }
    owner.update_in(cx, |ws, window, cx| {
        let items = ws.palette_items(window, cx);
        assert_eq!(items[0].label, "cargo check --all-targets");
        assert!(items[0].detail.contains(path));
    });
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn history_tab_reveals_the_selected_execution_after_wheel_scrolling(
    app: &mut gpui::TestAppContext,
) {
    for key in ["tab", "shift-tab"] {
        let (_dir, _server, owner, ref mut cx) = command_history(app, "/srv/projecta");
        let scroll = owner.update_in(cx, |ws, _, cx| {
            ws.config.profiles = (0..24)
                .map(|i| {
                    rustterm::config::Profile::ssh(
                        format!("projecta cargo {i}"),
                        Default::default(),
                    )
                })
                .collect();
            ws.primary.ui.palette.invalidate_connections();
            cx.notify();
            ws.primary.ui.palette.scroll.0.borrow().base_handle.clone()
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("palette-actions-0").is_some());
        cx.simulate_event(gpui::ScrollEvent {
            position: scroll.bounds().center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-2000.))),
            ..Default::default()
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("palette-actions-0").is_none());
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        let actions = cx
            .debug_bounds("palette-actions-0")
            .expect("Tab should reveal the history actions");
        assert!(ui::fully_visible(actions, scroll.bounds()));
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.run_until_parked();
        if key == "tab" {
            let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
            assert_eq!(copied.as_deref().map(str::trim), Some("ok"));
        } else {
            owner.read_with(cx, |ws, cx| {
                let panel = &ws.primary.ui.palette;
                assert!(panel.editing_command());
                assert_eq!(panel.command.read(cx).value(), "cargo check --all-targets");
            });
        }
    }
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn history_reverse_tab_reaches_save_for_the_selected_command(app: &mut gpui::TestAppContext) {
    let (_dir, _server, owner, ref mut cx) = command_history(app, "/srv/projecta");
    cx.simulate_input("x");
    cx.run_until_parked();
    assert!(cx.debug_bounds("palette-empty").is_some());
    cx.simulate_keystrokes("shift-tab backspace");
    cx.run_until_parked();
    assert!(cx.debug_bounds("palette-actions-0").is_some());
    cx.simulate_keystrokes("shift-tab");
    interrupt_space(cx, true);
    assert!(!owner.read_with(cx, |ws, _| ws.primary.ui.palette.editing_command()));
    cx.simulate_keystrokes("enter");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        let panel = &ws.primary.ui.palette;
        assert!(panel.editing_command());
        assert_eq!(panel.command.read(cx).value(), "cargo check --all-targets");
    });
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn history_save_press_does_not_follow_a_reused_command_number_after_reconnect(
    app: &mut gpui::TestAppContext,
) {
    let (dir, _server, owner, ref mut cx) = command_history(app, "/srv/projecta");
    let output = "\x1b]133;A\x07$ \x1b]133;B\x07cargo test\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;0\x07";
    let (_next_server, _, [session]) =
        crate::app::test_ssh::with_session_outputs(dir.path(), [("/srv/projecta", output)], |_| {});
    let save =
        cx.debug_bounds("palette-actions-0").unwrap().right_center() - gpui::point(px(10.), px(0.));
    cx.simulate_mouse_down(save, gpui::MouseButton::Left, Default::default());
    owner.update_in(cx, |ws, window, cx| {
        let Pane::Terminal(view) = &ws.panes[&ws.window_focus(window)] else {
            panic!("expected terminal");
        };
        view.update(cx, |terminal, cx| terminal.reconnect(session, cx));
        cx.notify();
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("palette-actions-0")
            .unwrap()
            .contains(&save)
    );
    cx.simulate_mouse_up(save, gpui::MouseButton::Left, Default::default());
    cx.run_until_parked();
    assert!(!owner.read_with(cx, |ws, _| ws.primary.ui.palette.editing_command()));
    cx.simulate_click(save, Default::default());
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        let panel = &ws.primary.ui.palette;
        assert!(panel.editing_command());
        assert_eq!(panel.command.read(cx).value(), "cargo test");
    });
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn history_right_click_keeps_typing_in_the_search_field(app: &mut gpui::TestAppContext) {
    let (_dir, _server, owner, ref mut cx) = command_history(app, "/srv/projecta");
    let actions = cx.debug_bounds("palette-actions-0").unwrap();
    let save = actions.right_center() - gpui::point(px(10.), px(0.));
    cx.simulate_mouse_down(save, MouseButton::Right, Default::default());
    cx.simulate_mouse_up(save, MouseButton::Right, Default::default());
    cx.simulate_keystrokes("backspace");
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        assert_eq!(
            ws.primary.ui.palette.query.read(cx).value(),
            "projecta carg"
        );
    });
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn history_buttons_wait_for_the_replacement_search_before_accepting_clicks(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, _server, owner, ref mut cx) = command_history(app, "/srv/projecta");
    let actions = cx.debug_bounds("palette-actions-0").unwrap();
    let save = actions.right_center() - gpui::point(px(10.), px(0.));
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("ctrl-a ctrl-v");
    cx.simulate_click(save, Default::default());
    cx.run_until_parked();
    cx.update(|_, cx| copy.publish("cargo check".into(), cx));
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        let panel = &ws.primary.ui.palette;
        assert!(panel.is_open() && !panel.editing_command());
        assert_eq!(panel.query.read(cx).value(), "cargo check");
    });
    cx.simulate_click(save, Default::default());
    cx.run_until_parked();
    assert!(owner.read_with(cx, |ws, _| ws.primary.ui.palette.editing_command()));
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn palette_insert_waits_for_release_and_returns_typing_to_the_terminal(
    app: &mut gpui::TestAppContext,
) {
    let mut config = AppConfig::default();
    config.settings.sidebar_visible = true;
    let (dir, owner, ref mut cx) = workspace(app, config);
    let output = concat!(
        "\x1b]133;A\x07$ \x1b]133;B\x07echo history-example\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;0\x07",
        "\x1b[?2004h\x1b]133;A\x07$ \x1b]133;B\x07",
    );
    let (_server, ssh, [session]) = crate::app::test_ssh::with_output(dir.path(), output);
    cx.simulate_resize(gpui::size(px(1320.), px(820.)));
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        let slot = ws.reserve_pane(None, None);
        ws.add_session(
            rustterm::config::Profile::ssh("test", ssh),
            Ok(session),
            slot,
            window,
            cx,
        );
        ws.config.quick_commands = vec![
            saved(),
            QuickCommand {
                name: "lookup-example".into(),
                ..saved()
            },
        ];
    });
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        ws.session_filter.read(cx).focus_handle().focus(window, cx);
        ws.toggle_palette(PaletteScope::Commands, window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input("lookup-example");
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        commands::PASTE_SNAPSHOTS.set(0);
        assert!(matches!(
            ws.palette_items(window, cx)[0].action,
            Action::PasteSaved { .. }
        ));
        assert_eq!(
            commands::PASTE_SNAPSHOTS.get(),
            1,
            "only copy the matching command"
        );
    });
    let enter = gpui::Keystroke::parse("enter").unwrap();
    let release = |cx: &mut gpui::VisualTestContext| {
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: enter.clone(),
        });
        cx.run_until_parked();
    };
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(
        owner.read_with(cx, |ws, _| ws.primary.ui.palette.is_open()),
        "a held Enter must not reach the shell"
    );
    cx.simulate_keystrokes("down");
    cx.simulate_event(KeyDownEvent {
        keystroke: enter.clone(),
        is_held: true,
        prefer_character_input: false,
    });
    release(cx);
    owner.read_with(cx, |ws, _| {
        let panel = &ws.primary.ui.palette;
        assert!(panel.is_open() && !panel.editing_command());
        assert_eq!(panel.selected, Some(1));
    });
    cx.simulate_keystrokes("up enter");
    cx.simulate_event(KeyDownEvent {
        keystroke: enter.clone(),
        is_held: true,
        prefer_character_input: false,
    });
    release(cx);
    assert!(!owner.read_with(cx, |ws, _| ws.primary.ui.palette.is_open()));
    let shell = cx.update(|window, cx| owner.read(cx).session_focus(window, cx));
    assert!(cx.update(|window, _| shell.is_focused(window)));

    for query in ["lookup-example", "history-example"] {
        cx.simulate_keystrokes("ctrl-shift-f");
        cx.run_until_parked();
        let search = cx.update(|window, cx| window.focused(cx).unwrap());
        assert_ne!(search, shell);
        cx.simulate_keystrokes("ctrl-shift-p");
        cx.run_until_parked();
        assert!(owner.read_with(cx, |ws, _| ws.primary.ui.palette.is_open()));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.update(|window, _| search.is_focused(window)));

        cx.simulate_keystrokes("ctrl-shift-p");
        cx.run_until_parked();
        cx.simulate_input(query);
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.simulate_modifiers_change(gpui::Modifiers::shift());
        cx.simulate_modifiers_change(Default::default());
        release(cx);
        assert!(
            owner.read_with(cx, |ws, _| ws.primary.ui.palette.is_open()),
            "interrupted Enter inserted {query}"
        );
        cx.simulate_keystrokes("enter");
        let field = cx.debug_bounds("palette-query").unwrap().center();
        cx.simulate_mouse_down(field, MouseButton::Left, Default::default());
        release(cx);
        cx.simulate_mouse_up(field, MouseButton::Left, Default::default());
        assert!(
            owner.read_with(cx, |ws, _| ws.primary.ui.palette.is_open()),
            "clicking back into the search field inserted {query}"
        );
        cx.simulate_keystrokes("enter");
        release(cx);
        assert!(!owner.read_with(cx, |ws, _| ws.primary.ui.palette.is_open()));
        assert!(cx.update(|window, _| shell.is_focused(window)), "{query}");
    }
}

#[gpui::test]
fn editing_a_command_requires_plain_enter_or_a_click_on_the_same_command(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, Default::default());
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.config.quick_commands = ["edit-example-1", "edit-example-2"]
            .map(|name| QuickCommand {
                name: name.into(),
                ..saved()
            })
            .into();
        ws.toggle_palette(PaletteScope::Commands, window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input("edit-example");
    cx.run_until_parked();
    cx.simulate_keystrokes("shift-enter");
    cx.run_until_parked();
    assert!(!owner.read_with(cx, |ws, _| ws.primary.ui.palette.editing_command()));
    let point = cx.debug_bounds("palette-name-1").unwrap().center();
    cx.simulate_mouse_down(point, MouseButton::Left, Default::default());
    owner.update_in(cx, |ws, _, cx| {
        ws.config.quick_commands[1].id = Uuid::new_v4();
        cx.notify();
    });
    cx.run_until_parked();
    cx.simulate_mouse_up(point, MouseButton::Left, Default::default());
    cx.run_until_parked();
    assert!(!owner.read_with(cx, |ws, _| ws.primary.ui.palette.editing_command()));
    // An unrelated Enter release cannot consume the new mouse press.
    cx.simulate_mouse_down(point, MouseButton::Left, Default::default());
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    cx.simulate_mouse_up(point, MouseButton::Left, Default::default());
    cx.run_until_parked();
    assert!(owner.read_with(cx, |ws, _| ws.primary.ui.palette.editing_command()));
}

#[gpui::test]
fn palette_empty_search_cannot_select_an_invisible_row(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, Default::default());
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.toggle_palette(PaletteScope::Commands, window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input("no-such-command-8137");
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert_eq!(
        owner.read_with(cx, |ws, _| ws.primary.ui.palette.selected),
        None
    );
    assert!(cx.debug_bounds("palette-empty").is_some());
    cx.simulate_keystrokes("ctrl-a backspace");
    cx.run_until_parked();
    assert!(cx.debug_bounds("palette-name-0").is_some());
    owner.read_with(cx, |ws, cx| {
        let panel = &ws.primary.ui.palette;
        assert_eq!(panel.query.read(cx).value(), "");
        assert_eq!(panel.selected, Some(0));
        assert!(!panel.displayed_items.as_ref().unwrap().items.is_empty());
    });
}

#[gpui::test]
fn quick_command_paste_rejected_search_needs_a_new_selection(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, Default::default());
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.config.quick_commands = vec![QuickCommand {
            name: "inspect-previous".into(),
            ..saved()
        }];
        ws.toggle_palette(PaletteScope::Commands, window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input("inspect-previous");
    cx.run_until_parked();
    assert!(cx.debug_bounds("palette-name-0").is_some());
    cx.cx.write_to_clipboard(gpui::ClipboardItem::new_string(
        "x".repeat(crate::app::text_input::MAX_INPUT_BYTES + 1),
    ));
    cx.simulate_keystrokes("ctrl-a ctrl-v enter");
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        let panel = &ws.primary.ui.palette;
        assert!(panel.is_open() && !panel.editing_command());
        assert!(panel.query.read(cx).validation_message().is_some());
        assert_eq!(panel.active_selection(cx), None);
    });
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    assert_eq!(
        owner.read_with(cx, |ws, _| ws.primary.ui.palette.selected),
        Some(0)
    );
}

#[gpui::test]
fn palette_page_keys_follow_the_visible_height_and_skip_headings(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, Default::default());
    cx.simulate_resize(gpui::size(px(440.), px(410.)));
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.config.profiles = (0..60)
            .map(|n| rustterm::config::Profile::local(format!("sample-{n:02}"), Default::default()))
            .collect();
        ws.toggle_palette(PaletteScope::Connections, window, cx);
    });
    cx.run_until_parked();
    let index = |cx: &mut gpui::VisualTestContext| {
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| ws.primary.ui.palette.selected.unwrap())
    };
    cx.simulate_keystrokes("pagedown");
    let narrow = index(cx);
    assert!(narrow > 1 && narrow < 8, "selected row {narrow}");
    cx.simulate_keystrokes("pageup");
    assert_eq!(index(cx), 0);
    cx.simulate_resize(gpui::size(px(1050.), px(800.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("pagedown");
    assert!(index(cx) > narrow);
    cx.simulate_keystrokes("pageup up");
    let last = index(cx);
    assert!(last >= 59);
    cx.simulate_keystrokes("pagedown");
    assert_eq!(index(cx), last);
    cx.simulate_keystrokes("home");
    assert_eq!(index(cx), 0);
    cx.simulate_keystrokes("end");
    assert_eq!(index(cx), last);

    // Once the user types, Home and End belong to the query again.
    cx.simulate_input("sample-");
    cx.simulate_keystrokes("home shift-end");
    cx.update(|window, cx| {
        let panel = &owner.read(cx).primary.ui.palette;
        let input = panel.query.read(cx);
        assert!(input.focus_handle().is_focused(window));
        assert_eq!(input.selected_text(), Some("sample-"));
        assert_eq!(panel.selected, Some(0));
    });
}

#[gpui::test]
fn quick_command_typing_and_undo_reveal_the_scrolled_away_name(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    cx.simulate_resize(gpui::size(px(720.), px(196.)));
    let scroll = owner.update_in(cx, |ws, window, cx| {
        let cmd = saved();
        ws.config.quick_commands = vec![cmd.clone()];
        start_editor(ws, window, cx, cmd.id);
        ws.primary.ui.palette.editor_scroll.clone()
    });
    cx.run_until_parked();
    let name = || scroll.bounds_for_item(0).unwrap() + scroll.offset();
    for (keys, expected) in [("s", "Lists"), ("ctrl-z", "List")] {
        cx.simulate_event(gpui::ScrollEvent {
            position: scroll.bounds().center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-160.))),
            ..Default::default()
        });
        cx.run_until_parked();
        assert!(
            name().bottom() <= scroll.bounds().top(),
            "manual scroll was reset"
        );
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        owner.read_with(cx, |ws, cx| {
            assert_eq!(ws.primary.ui.palette.name.read(cx).value(), expected)
        });
        assert!(
            ui::fully_visible(name(), scroll.bounds()),
            "{keys} edited a hidden field"
        );
    }
}

#[gpui::test]
fn compact_command_editor_follows_the_active_line(app: &mut gpui::TestAppContext) {
    use gpui::EntityInputHandler;
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    cx.simulate_resize(gpui::size(px(720.), px(196.)));
    let (input, scroll) = owner.update_in(cx, |ws, window, cx| {
        let cmd = QuickCommand {
            command: "one\ntwo\nthree".into(),
            ..saved()
        };
        ws.config.quick_commands = vec![cmd.clone()];
        start_editor(ws, window, cx, cmd.id);
        let panel = &ws.primary.ui.palette;
        (panel.command.clone(), panel.editor_scroll.clone())
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    for keys in ["ctrl-home", "a", "ctrl-end", "b"] {
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        let caret = input.update_in(cx, |field, window, cx| {
            let range = field.selected_text_range(false, window, cx).unwrap().range;
            field
                .bounds_for_range(range, Default::default(), window, cx)
                .unwrap()
        });
        assert!(
            ui::fully_visible(caret, scroll.bounds()),
            "{keys} left the cursor at {caret:?} outside {:?}",
            scroll.bounds()
        );
    }
    // The field fits here, but there is little room for padding.
    cx.simulate_resize(gpui::size(px(720.), px(200.)));
    cx.simulate_keystrokes("c");
    cx.run_until_parked();
    let offset = scroll.offset();
    cx.simulate_keystrokes("d");
    cx.run_until_parked();
    assert_eq!(
        scroll.offset(),
        offset,
        "typing on the same line moved the form"
    );
}

#[gpui::test]
fn quick_command_keeps_an_incoming_paste_when_clicking_away(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    owner.update_in(cx, |ws, window, cx| {
        let cmd = saved();
        ws.config.quick_commands = vec![cmd.clone()];
        start_editor(ws, window, cx, cmd.id);
    });
    cx.run_until_parked();
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("enter ctrl-a ctrl-v");
    cx.simulate_click(gpui::point(px(6.), px(6.)), Default::default());
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        let panel = &ws.primary.ui.palette;
        assert!(panel.editing.is_some());
        assert!(panel.command.read(cx).is_pasting());
    });
    let delete = cx.debug_bounds("delete-saved-command").unwrap().center();
    cx.simulate_click(delete, Default::default());
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    owner.read_with(cx, |ws, cx| {
        assert!(
            ws.exit_prompt(cx).is_some(),
            "a pending command edit must be protected on quit"
        );
    });
    let scroll = owner.read_with(cx, |ws, _| ws.primary.ui.palette.editor_scroll.clone());
    let field = |index| scroll.bounds_for_item(index).unwrap().center() + scroll.offset();
    cx.simulate_click(field(0), Default::default());
    cx.run_until_parked();
    cx.update(|_, cx| copy.publish("pwd".into(), cx));
    cx.run_until_parked();
    // Once the command has landed, rename it and try opening the other field's menu.
    cx.simulate_click(field(0), Default::default());
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("ctrl-a ctrl-v");
    cx.simulate_mouse_down(field(1), MouseButton::Right, Default::default());
    cx.simulate_mouse_up(field(1), MouseButton::Right, Default::default());
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        assert!(ws.primary.ui.palette.name.read(cx).is_pasting())
    });
    cx.update(|_, cx| copy.publish("Working directory".into(), cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("enter ctrl-enter");
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.config.quick_commands[0].name, "Working directory");
        assert_eq!(ws.config.quick_commands[0].command, "pwd");
    });
}

#[gpui::test]
fn quick_command_blank_replacement_preserves_the_saved_command(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    let cmd = saved();
    owner.update_in(cx, |ws, window, cx| {
        ws.config.quick_commands = vec![cmd.clone()];
        start_editor(ws, window, cx, cmd.id);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    for blank in ["   ", "\r\n\t"] {
        cx.cx
            .write_to_clipboard(gpui::ClipboardItem::new_string(blank.into()));
        cx.simulate_keystrokes("ctrl-a ctrl-v ctrl-enter");
        cx.run_until_parked();
        cx.update(|window, cx| {
            let ws = owner.read(cx);
            assert_eq!(ws.config.quick_commands[0], cmd);
            let input = ws.primary.ui.palette.command.read(cx);
            assert!(input.focus_handle().is_focused(window));
            assert!(input.validation_message().is_some());
        });
    }
    cx.cx
        .write_to_clipboard(gpui::ClipboardItem::new_string("  pwd\n".into()));
    cx.simulate_keystrokes("ctrl-a ctrl-v ctrl-enter");
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert!(!ws.primary.ui.palette.is_open());
        assert_eq!(ws.config.quick_commands[0].command, "  pwd\n");
    });
}

#[gpui::test]
fn quick_command_paste_accepts_windows_multiline_commands(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    owner.update_in(cx, |ws, window, cx| {
        let cmd = saved();
        ws.config.quick_commands = vec![cmd.clone()];
        start_editor(ws, window, cx, cmd.id);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.cx
        .write_to_clipboard(gpui::ClipboardItem::new_string("pwd\r\n\tls -a".into()));
    cx.simulate_keystrokes("ctrl-a ctrl-v");
    owner.read_with(cx, |ws, cx| {
        let panel = &ws.primary.ui.palette;
        assert_eq!(panel.name.read(cx).value(), "List");
        assert_eq!(panel.command.read(cx).value(), "pwd\n\tls -a");
    });
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert!(!ws.primary.ui.palette.is_open());
        assert_eq!(ws.config.quick_commands[0].command, "pwd\n\tls -a");
    });
}

#[gpui::test]
fn quick_command_paste_keeps_an_existing_windows_command_clean(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    let cmd = QuickCommand {
        command: "pwd\r\nls".into(),
        ..saved()
    };
    owner.update_in(cx, |ws, window, cx| {
        ws.config.quick_commands = vec![cmd.clone()];
        start_editor(ws, window, cx, cmd.id);
    });
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        assert_eq!(ws.primary.ui.palette.command.read(cx).value(), "pwd\nls");
    });
    cx.simulate_keystrokes("shift-escape");
    owner.read_with(cx, |ws, _| assert!(ws.primary.ui.palette.editing_command()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        !cx.cx.has_pending_prompt(),
        "opening a command is not an edit"
    );
    owner.read_with(cx, |ws, _| {
        assert!(!ws.primary.ui.palette.is_open());
        assert_eq!(ws.config.quick_commands[0], cmd);
    });
    owner.update_in(cx, |ws, window, cx| start_editor(ws, window, cx, cmd.id));
    cx.run_until_parked();
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("ctrl-a ctrl-v");
    let save = cx.debug_bounds("save-command").unwrap().center();
    cx.simulate_mouse_down(save, MouseButton::Left, Default::default());
    cx.update(|window, cx| {
        let name = owner.read(cx).primary.ui.palette.name.read(cx);
        assert!(name.focus_handle().is_focused(window) && name.is_pasting());
    });
    cx.simulate_mouse_up(save, MouseButton::Left, Default::default());
    cx.update(|_, cx| copy.publish("Inspect".into(), cx));
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        assert!(ws.primary.ui.palette.editing_command());
        assert_eq!(ws.primary.ui.palette.name.read(cx).value(), "Inspect");
        assert_eq!(ws.config.quick_commands[0], cmd);
    });
    cx.simulate_click(save, Default::default());
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.config.quick_commands[0].name, "Inspect");
        assert_eq!(ws.config.quick_commands[0].command, cmd.command);
    });
}

#[gpui::test]
fn quick_command_paste_rejection_keeps_the_draft_until_corrected(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    cx.simulate_resize(gpui::size(px(420.), px(300.)));
    let cmd = saved();
    owner.update_in(cx, |ws, window, cx| {
        ws.config.quick_commands = vec![cmd.clone()];
        start_editor(ws, window, cx, cmd.id);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Inspect");
    cx.simulate_keystrokes("enter");
    let scroll = owner.read_with(cx, |ws, _| ws.primary.ui.palette.editor_scroll.clone());
    for invalid in [
        "\x1b[32mpwd\x1b[0m".to_owned(),
        "x".repeat(crate::app::text_input::MAX_INPUT_BYTES + 1),
    ] {
        cx.cx
            .write_to_clipboard(gpui::ClipboardItem::new_string(invalid));
        cx.simulate_keystrokes("ctrl-a ctrl-v ctrl-enter");
        cx.run_until_parked();
        let save = cx.debug_bounds("save-command").unwrap();
        let error = cx.debug_bounds("input-validation-error").unwrap();
        assert!(
            save.bottom() <= px(300.) && error.bottom() <= save.top(),
            "{error:?} {save:?}"
        );
        cx.simulate_event(gpui::ScrollEvent {
            position: scroll.bounds().center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(200.))),
            ..Default::default()
        });
        cx.run_until_parked();
        let visible = |cx: &mut gpui::VisualTestContext| {
            ui::fully_visible(
                cx.debug_bounds("input-validation-error").unwrap(),
                scroll.bounds(),
            )
        };
        assert!(!visible(cx), "scrolling should hide the error");
        cx.simulate_click(save.center(), Default::default());
        cx.run_until_parked();
        assert!(visible(cx), "Save left the rejected command out of view");
        owner.read_with(cx, |ws, cx| {
            let panel = &ws.primary.ui.palette;
            assert!(panel.is_open(), "a rejected paste saved the old command");
            assert_eq!(panel.name.read(cx).value(), "Inspect");
            assert_eq!(panel.command.read(cx).value(), "ls");
            assert!(panel.command.read(cx).validation_message().is_some());
            assert_eq!(ws.config.quick_commands[0], cmd);
        });
    }
    cx.cx
        .write_to_clipboard(gpui::ClipboardItem::new_string("pwd".into()));
    cx.simulate_keystrokes("ctrl-a ctrl-v ctrl-enter");
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert!(!ws.primary.ui.palette.is_open());
        assert_eq!(ws.config.quick_commands[0].name, "Inspect");
        assert_eq!(ws.config.quick_commands[0].command, "pwd");
    });
}

#[gpui::test]
fn quick_command_paste_rejects_an_oversized_name_without_overwriting_the_old_entry(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    let cmd = saved();
    owner.update_in(cx, |ws, window, cx| {
        ws.config.quick_commands = vec![cmd.clone()];
        start_editor(ws, window, cx, cmd.id);
    });
    cx.run_until_parked();
    cx.cx.write_to_clipboard(gpui::ClipboardItem::new_string(
        "x".repeat(crate::app::text_input::MAX_INPUT_BYTES + 1),
    ));
    cx.simulate_keystrokes("ctrl-a ctrl-v enter");
    cx.run_until_parked();
    cx.update(|window, cx| {
        let panel = &owner.read(cx).primary.ui.palette;
        assert!(
            panel.name.read(cx).focus_handle().is_focused(window),
            "Enter left the rejected name"
        );
    });
    cx.simulate_keystrokes("tab ctrl-a");
    cx.simulate_input("pwd");
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    cx.update(|window, cx| {
        let ws = owner.read(cx);
        let panel = &ws.primary.ui.palette;
        assert_eq!(ws.config.quick_commands[0], cmd);
        assert_eq!(panel.command.read(cx).value(), "pwd");
        assert!(panel.name.read(cx).validation_message().is_some());
        assert!(panel.name.read(cx).focus_handle().is_focused(window));
    });
    // The original name is valid if the user explicitly pastes it again.
    cx.cx
        .write_to_clipboard(gpui::ClipboardItem::new_string(cmd.name.clone()));
    cx.simulate_keystrokes("ctrl-a ctrl-v tab ctrl-enter");
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert!(!ws.primary.ui.palette.is_open());
        assert_eq!(ws.config.quick_commands[0].command, "pwd");
    });
}

#[gpui::test]
fn quick_command_paste_guard_allows_retry_after_a_duplicate_is_removed(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, Default::default());
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.config.quick_commands = vec![saved()];
        ws.toggle_palette(PaletteScope::Commands, window, cx);
        ws.edit_quick_command(None, "pwd".into(), window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input("List");
    cx.simulate_keystrokes("tab ctrl-enter");
    cx.run_until_parked();
    owner.update(cx, |ws, cx| {
        assert!(
            ws.primary
                .ui
                .palette
                .name
                .read(cx)
                .validation_message()
                .is_some()
        );
        ws.config.quick_commands.clear();
        cx.notify();
    });
    cx.run_until_parked();
    let save = cx.debug_bounds("save-command").unwrap();
    cx.simulate_click(save.center(), Default::default());
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert!(!ws.primary.ui.palette.is_open());
        assert_eq!(ws.config.quick_commands[0].command, "pwd");
    });
}

#[gpui::test]
fn quick_command_duplicate_names_keep_new_and_renamed_drafts(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    owner.update_in(cx, |ws, window, cx| {
        let other = QuickCommand {
            name: "Path".into(),
            command: "pwd".into(),
            ..saved()
        };
        ws.config.quick_commands = vec![saved(), other.clone()];
        for id in [None, Some(other.id)] {
            ws.toggle_palette(PaletteScope::Commands, window, cx);
            ws.edit_quick_command(id, "pwd".into(), window, cx);
            ws.primary
                .ui
                .palette
                .name
                .update(cx, |input, cx| input.set_value("  LIST  ", cx));
            ws.save_quick_command(window, cx);
            assert!(ws.primary.ui.palette.is_open());
            assert!(
                ws.primary
                    .ui
                    .palette
                    .name
                    .read(cx)
                    .validation_message()
                    .is_some()
            );
            assert_eq!(ws.primary.ui.palette.command.read(cx).value(), "pwd");
            assert_eq!(ws.config.quick_commands.len(), 2);
            assert_eq!(ws.config.quick_commands[1], other);
            ws.close_palette(window, cx);
        }
    });
}

#[gpui::test]
fn quick_command_renaming_its_own_case_does_not_conflict(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    owner.update_in(cx, |ws, window, cx| {
        let cmd = saved();
        ws.config.quick_commands = vec![cmd.clone()];
        start_editor(ws, window, cx, cmd.id);
        ws.primary
            .ui
            .palette
            .name
            .update(cx, |input, cx| input.set_value("list", cx));
        ws.save_quick_command(window, cx);
        assert_eq!(ws.config.quick_commands[0].name, "list");
    });
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn quick_command_same_text_keeps_the_selected_paste_row(app: &mut gpui::TestAppContext) {
    let (dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    let (_server, ssh, [session]) =
        crate::app::test_ssh::with_output(dir.path(), "\x1b[?2004h\x1b]133;A\x07$ \x1b]133;B\x07");
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        let slot = ws.reserve_pane(None, None);
        ws.add_session(
            rustterm::config::Profile::ssh("test", ssh),
            Ok(session),
            slot,
            window,
            cx,
        );
        ws.config.quick_commands = vec![saved(), saved()];
        ws.toggle_palette(PaletteScope::Commands, window, cx);
        let items = ws.palette_items(window, cx);
        let second = items
            .iter()
            .enumerate()
            .filter(|(_, item)| matches!(item.action, Action::PasteSaved { .. }))
            .nth(1)
            .unwrap()
            .0;
        let panel = &mut ws.primary.ui.palette;
        panel.display(&items, window, cx);
        panel.selected = Some(second);
        panel.display(&items, window, cx);
        assert_eq!(panel.selected, Some(second));
        assert!(items[second].label.contains("[2/2] List"));
        ws.run_palette_selection(window, cx);
        ws.config.quick_commands[1].command = "pwd".into();
        ws.release_palette_insert(
            &gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse("enter").unwrap(),
            },
            window,
            cx,
        );
        assert!(
            ws.primary.ui.palette.is_open(),
            "a stale result cannot paste a command"
        );
    });
}

#[gpui::test]
fn quick_command_existing_duplicates_are_distinct_and_remain_editable(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    owner.update_in(cx, |ws, window, cx| {
        let first = saved();
        let second = saved();
        ws.config.quick_commands = vec![first.clone(), second.clone()];
        ws.toggle_palette(PaletteScope::Commands, window, cx);
        let items = ws.palette_items(window, cx);
        let edits = items
            .iter()
            .filter(|item| matches!(item.action, Action::Edit(_)))
            .collect::<Vec<_>>();
        assert_eq!(edits.len(), 2);
        assert_ne!(edits[0].label, edits[1].label);
        ws.edit_quick_command(Some(second.id), String::new(), window, cx);
        assert_eq!(ws.primary.ui.palette.name.read(cx).value(), "List");
        ws.primary
            .ui
            .palette
            .command
            .update(cx, |input, cx| input.set_value("ls -l", cx));
        ws.save_quick_command(window, cx);
        assert!(!ws.primary.ui.palette.is_open());
        assert_eq!(ws.config.quick_commands[0], first);
        assert_eq!(ws.config.quick_commands[1].command, "ls -l");
    });
}

#[gpui::test]
fn quick_open_backdrop_protects_an_unsaved_command(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    let cmd = saved();
    owner.update_in(cx, |ws, window, cx| {
        ws.config.quick_commands = vec![cmd.clone()];
        start_editor(ws, window, cx, cmd.id);
        ws.primary
            .ui
            .palette
            .command
            .update(cx, |input, cx| input.set_value("ls -l", cx));
    });
    cx.run_until_parked();
    cx.simulate_click(gpui::point(px(6.), px(6.)), Default::default());
    cx.run_until_parked();
    assert!(cx.cx.has_pending_prompt());
    cx.cx
        .simulate_prompt_answer(tr(i18n_key::WORKSPACE_KEEP_EDITING));
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        assert!(ws.primary.ui.palette.editing_command());
        assert_eq!(ws.primary.ui.palette.command.read(cx).value(), "ls -l");
    });
}

#[gpui::test]
fn quick_command_resumes_the_same_selection_after_declining_discard_or_delete(
    app: &mut gpui::TestAppContext,
) {
    let cmd = saved();
    let (_dir, owner, ref mut cx) = workspace(
        app,
        AppConfig {
            quick_commands: vec![cmd.clone()],
            ..Default::default()
        },
    );
    owner.update_in(cx, |ws, window, cx| start_editor(ws, window, cx, cmd.id));
    cx.run_until_parked();
    cx.simulate_keystrokes("enter ctrl-end");
    cx.simulate_input(" -x");
    for (button, choice, replacement) in [
        ("cancel-command-edit", i18n_key::WORKSPACE_KEEP_EDITING, "l"),
        ("delete-saved-command", i18n_key::COMMON_CANCEL, "a"),
    ] {
        cx.simulate_keystrokes("shift-left");
        cx.run_until_parked();
        let point = cx.debug_bounds(button).unwrap().center();
        cx.simulate_click(point, Default::default());
        cx.run_until_parked();
        cx.simulate_prompt_answer(tr(choice));
        cx.run_until_parked();
        cx.simulate_keystrokes(replacement);
        cx.run_until_parked();
        owner.read_with(cx, |ws, cx| {
            let panel = &ws.primary.ui.palette;
            assert_eq!(
                panel.command.read(cx).value(),
                format!("ls -{replacement}"),
                "{button}"
            );
            assert_eq!(ws.config.quick_commands[0], cmd);
        });
    }
}

#[gpui::test]
fn quick_command_dismissal_only_warns_about_real_edits(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    let cmd = saved();
    owner.update_in(cx, |ws, window, cx| {
        ws.config.quick_commands = vec![cmd.clone()];
        start_editor(ws, window, cx, cmd.id);
        ws.primary
            .ui
            .palette
            .command
            .update(cx, |input, cx| input.set_value("ls -l", cx));
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.cx.has_pending_prompt());
    cx.cx
        .simulate_prompt_answer(tr(i18n_key::WORKSPACE_KEEP_EDITING));
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        assert_eq!(ws.primary.ui.palette.command.read(cx).value(), "ls -l");
        ws.toggle_palette(PaletteScope::Commands, window, cx);
    });
    cx.run_until_parked();
    cx.cx
        .simulate_prompt_answer(tr(i18n_key::WORKSPACE_DISCARD_CHANGES));
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        assert!(!ws.primary.ui.palette.is_open());
        assert_eq!(
            ws.config.quick_commands.as_slice(),
            std::slice::from_ref(&cmd)
        );
        start_editor(ws, window, cx, cmd.id);
        ws.primary.ui.palette.name.update(cx, |input, cx| {
            input.set_value("another name", cx);
            input.set_value("List", cx);
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!cx.cx.has_pending_prompt());
    owner.read_with(cx, |ws, _| assert!(!ws.primary.ui.palette.is_open()));
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn quick_command_another_window_can_save_a_copy_without_overwriting(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    cx.simulate_resize(gpui::size(px(720.), px(228.)));
    let cmd = saved();
    let first = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.config.quick_commands = vec![cmd.clone()];
        let first = ws.primary.focused();
        ws.open_profile(
            rustterm::config::Profile::local("second", Default::default()),
            None,
            window,
            cx,
        );
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
        first
    });
    cx.run_until_parked();
    let handle = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        start_editor(ws, window, cx, cmd.id);
        ws.primary
            .ui
            .palette
            .command
            .update(cx, |input, cx| input.set_value("ls -a", cx));
        ws.pane_window(first).unwrap()
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
        start_editor(ws, window, cx, cmd.id);
        ws.ui_for(window)
            .palette
            .command
            .update(cx, |input, cx| input.set_value("ls -l", cx));
        ws.save_quick_command(window, cx);
    });
    cx.run_until_parked();
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        window.activate_window();
        assert_eq!(ws.config.quick_commands[0].command, "ls -l");
        ws.primary
            .ui
            .palette
            .command
            .read(cx)
            .focus_handle()
            .focus(window, cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-enter");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("ctrl-enter").unwrap(),
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let ws = owner.read(cx);
        assert_eq!(ws.config.quick_commands.len(), 1);
        assert_eq!(ws.config.quick_commands[0].command, "ls -l");
        let panel = &ws.primary.ui.palette;
        assert!(panel.is_open());
        assert_eq!(panel.command.read(cx).value(), "ls -a");
        let scroll = &panel.editor_scroll;
        let notice = scroll.bounds_for_item(2).unwrap() + scroll.offset();
        assert!(ui::fully_visible(notice, scroll.bounds()));
        assert!(panel.editor_save.is_focused(window));
    });
    cx.run_until_parked();
    let copy = cx.debug_bounds("save-command-copy").unwrap();
    cx.simulate_click(copy.center(), Default::default());
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert!(!ws.primary.ui.palette.is_open());
        let commands = &ws.config.quick_commands;
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].id, cmd.id);
        assert_eq!(commands[0].command, "ls -l");
        assert_ne!(commands[1].id, cmd.id);
        assert_eq!(commands[1].name, "List (2)");
        assert_eq!(commands[1].command, "ls -a");
    });
}

#[gpui::test]
fn quick_command_remote_removal_preserves_local_draft(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    let cmd = saved();
    owner.update_in(cx, |ws, window, cx| {
        ws.config.quick_commands = vec![cmd.clone()];
        start_editor(ws, window, cx, cmd.id);
        ws.primary
            .ui
            .palette
            .name
            .update(cx, |input, cx| input.set_value("Mine", cx));
        ws.config.quick_commands.clear();
        ws.save_quick_command(window, cx);
        assert!(ws.primary.ui.palette.is_open());
        assert_eq!(ws.primary.ui.palette.name.read(cx).value(), "Mine");
        assert!(ws.config.quick_commands.is_empty());
    });
}

#[gpui::test]
fn quick_command_delete_rechecks_the_original_after_confirmation(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    let cmd = saved();
    owner.update_in(cx, |ws, window, cx| {
        ws.config.quick_commands = vec![cmd.clone()];
        start_editor(ws, window, cx, cmd.id);
    });
    cx.run_until_parked();
    let delete = cx.debug_bounds("delete-saved-command").unwrap().center();
    cx.simulate_click(delete, Default::default());
    cx.run_until_parked();
    assert!(cx.cx.has_pending_prompt());
    cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_CANCEL));
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| assert_eq!(ws.config.quick_commands.len(), 1));
    cx.simulate_click(delete, Default::default());
    cx.run_until_parked();
    owner.update(cx, |ws, _| {
        ws.config.quick_commands[0].command = "changed".into()
    });
    cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_DELETE));
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.config.quick_commands[0].command, "changed");
        assert!(ws.primary.ui.palette.is_open());
    });
    // Test the replacement action. GPUI keeps old debug rectangles around.
    let copy = cx.debug_bounds("save-command-copy").unwrap();
    cx.simulate_click(copy.center(), Default::default());
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.config.quick_commands.len(), 2);
        assert_eq!(ws.config.quick_commands[0].command, "changed");
        assert_eq!(ws.config.quick_commands[1].command, cmd.command);
    });
}

#[gpui::test]
fn quick_command_lock_does_not_discard_the_open_editor(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    owner.update_in(cx, |ws, window, cx| {
        ws.toggle_palette(PaletteScope::Commands, window, cx);
        ws.edit_quick_command(None, String::new(), window, cx);
        ws.primary
            .ui
            .palette
            .command
            .update(cx, |input, cx| input.set_value("draft", cx));
        ws.primary.ui.suspend();
        assert!(ws.primary.ui.palette.is_open());
        assert_eq!(ws.primary.ui.palette.command.read(cx).value(), "draft");
    });
}

#[gpui::test]
fn quick_command_delete_confirms_and_only_removes_the_selected_command(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    let cmd = saved();
    let other = saved();
    owner.update_in(cx, |ws, window, cx| {
        ws.config.quick_commands = vec![cmd.clone(), other.clone()];
        start_editor(ws, window, cx, cmd.id);
    });
    cx.run_until_parked();
    let delete = cx.debug_bounds("delete-saved-command").unwrap().center();
    cx.simulate_click(delete, Default::default());
    cx.run_until_parked();
    assert!(cx.cx.pending_prompt().unwrap().0.contains("[1/2] List"));
    cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_DELETE));
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.config.quick_commands, [other]);
        assert!(!ws.primary.ui.palette.is_open());
    });
}

#[gpui::test]
fn quick_command_draft_is_included_in_the_quit_warning(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.toggle_palette(PaletteScope::Commands, window, cx);
        ws.edit_quick_command(None, "ls".into(), window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input("list");
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        assert_eq!(ws.primary.ui.palette.name.read(cx).value(), "list");
        ws.request_exit(window, cx);
    });
    cx.run_until_parked();
    let (_, message) = cx.cx.pending_prompt().expect("unsaved command");
    assert!(
        message.contains(tr(i18n_key::WORKSPACE_SAVED_COMMAND)),
        "{message}"
    );
    cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_CANCEL));
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        assert_eq!(ws.primary.ui.palette.name.read(cx).value(), "list");
        assert!(ws.primary.ui.palette.is_open());
    });
}
