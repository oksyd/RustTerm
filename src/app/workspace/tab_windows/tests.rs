use super::super::test_support::press_ctrl_tab;
use super::*;
use gpui::MouseButton;
use rustterm::config::{AppPaths, LocalConfig};
use rustterm::session::{AuthenticationChallenge, AuthenticationPrompt, AuthenticationService};

#[test]
fn dragging_respects_the_pin_boundary_and_keeps_both_partitions_reorderable() {
    let mut tabs = (1..=4)
        .map(|id| Tab::single(id, id, id.to_string()))
        .collect::<Vec<_>>();
    tabs[0].pinned = true;
    tabs[1].pinned = true;
    let mut active = 0;
    for (id, before, expected) in [
        (2, Some(1), [2, 1, 3, 4]),
        (4, Some(3), [2, 1, 4, 3]),
        (1, None, [2, 1, 4, 3]),
        (4, Some(2), [2, 1, 4, 3]),
    ] {
        let dragged = take_tab(&mut tabs, &mut active, id).unwrap();
        insert_tab(&mut tabs, dragged, before);
        assert!(tabs.iter().map(|tab| tab.id).eq(expected));
    }
}

fn request_code(
    sender: &crate::app::auth_prompt::ChallengeSender,
    service: AuthenticationService,
) -> tokio::sync::oneshot::Receiver<Vec<rustterm::config::Secret>> {
    request_login(sender, service, &[("Code", false)])
}

fn request_login(
    sender: &crate::app::auth_prompt::ChallengeSender,
    service: AuthenticationService,
    fields: &[(&str, bool)],
) -> tokio::sync::oneshot::Receiver<Vec<rustterm::config::Secret>> {
    let (reply, result) = tokio::sync::oneshot::channel();
    sender
        .try_send(AuthenticationChallenge {
            service,
            host: "example.invalid".into(),
            username: "tester".into(),
            name: "Login".into(),
            prompts: fields
                .iter()
                .map(|&(label, echo)| AuthenticationPrompt {
                    label: label.into(),
                    echo,
                })
                .collect(),
            instructions: String::new(),
            reply,
            cancelled: Default::default(),
        })
        .unwrap();
    result
}

#[cfg(unix)]
#[gpui::test]
fn new_tab_shortcut_from_the_empty_window_and_connection_filter(app: &mut gpui::TestAppContext) {
    let mut config = AppConfig {
        profiles: vec![Profile::local(
            "Test",
            LocalConfig {
                shell: "/bin/true".into(),
                ..Default::default()
            },
        )],
        ..Default::default()
    };
    config.settings.sidebar_visible = true;
    let (_dir, owner, ref mut cx) = super::super::test_support::workspace(app, config);
    cx.simulate_resize(size(px(1320.), px(820.)));
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.remove_hosted_panes(&[ws.primary.focused()], window, cx);
    });
    cx.run_until_parked();
    assert!(owner.read_with(cx, |ws, _| ws.primary.tabs.is_empty()));
    cx.simulate_keystrokes("ctrl-shift-t");
    cx.run_until_parked();
    cx.update(|window, cx| {
        let ws = owner.read(cx);
        assert_eq!(ws.primary.tabs.len(), 1);
        assert!(
            ws.panes[&ws.primary.focused()]
                .focus_handle(cx)
                .is_focused(window)
        );
    });
    owner.update_in(cx, |ws, window, cx| {
        ws.session_filter.read(cx).focus_handle().focus(window, cx);
    });
    cx.simulate_input("Test");
    cx.simulate_keystrokes("ctrl-shift-t");
    cx.run_until_parked();
    cx.update(|window, cx| {
        let ws = owner.read(cx);
        assert_eq!(ws.session_filter.read(cx).value(), "Test");
        assert_eq!(ws.primary.tabs.len(), 2);
        assert!(
            ws.panes[&ws.primary.focused()]
                .focus_handle(cx)
                .is_focused(window)
        );
    });
}

#[gpui::test]
fn detached_plus_opens_and_focuses_a_local_tab_in_its_own_window(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let first = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let tab = ws.primary.tabs[0].id;
        ws.open_profile(
            Profile::local("Main", LocalConfig::default()),
            None,
            window,
            cx,
        );
        ws.move_dragged_tab(tab, None, None, window, cx);
        tab
    });
    cx.run_until_parked();
    let (host, main) = owner.read_with(cx, |ws, _| {
        (ws.host_of_tab(first).unwrap(), ws.primary.focused())
    });
    let mut other = gpui::VisualTestContext::from_window(host, cx);
    other.update(|window, _| window.activate_window());
    other.simulate_resize(size(px(430.), px(480.)));
    other.run_until_parked();
    let plus = other
        .debug_bounds("new-workspace-tab")
        .expect("new tab in detached titlebar");
    other.simulate_click(plus.center(), Default::default());
    other.run_until_parked();
    let drag = other.debug_bounds("detached-window-drag-area").unwrap();
    assert!(drag.left() >= other.debug_bounds("new-workspace-tab").unwrap().right());
    assert!(drag.right() <= px(430.) && drag.size.width >= px(40.));
    other.update(|window, cx| {
        let ws = owner.read(cx);
        assert_eq!(ws.primary.tabs.len(), 1);
        assert_eq!(ws.primary.focused(), main);
        assert_eq!(ws.host(window).tabs.len(), 2);
        assert_ne!(ws.host(window).selected().unwrap().id, first);
        assert!(
            ws.panes[&ws.window_focus(window)]
                .focus_handle(cx)
                .is_focused(window)
        );
    });
}

#[gpui::test]
fn tab_close_waits_for_a_paste_in_the_current_session(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    cx.simulate_resize(size(px(1450.), px(850.)));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-shift-t");
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        assert_eq!(ws.primary.tabs.len(), 2);
        ws.panes[&ws.primary.focused()].open_search(window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input("log X");
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("shift-left ctrl-v");
    assert_tab_close_waits(&owner, cx);
    cx.update(|_, cx| copy.publish("42".into(), cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-a ctrl-c");
    let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(copied.as_deref(), Some("log 42"));
    let close = cx.debug_bounds("active-tab-close").unwrap();
    cx.simulate_click(close.center(), Default::default());
    cx.run_until_parked();
    assert!(cx.cx.has_pending_prompt());
}

fn assert_tab_close_waits(owner: &Entity<Workspace>, cx: &mut gpui::VisualTestContext) {
    let pane = owner.read_with(cx, |ws, _| ws.primary.focused());
    let input = cx.update(|window, cx| window.focused(cx).unwrap());
    for (button, selector) in [
        (MouseButton::Left, "active-tab-close"),
        (MouseButton::Middle, "active-workspace-tab"),
    ] {
        let position = cx.debug_bounds(selector).unwrap().center();
        cx.simulate_mouse_down(position, button, Default::default());
        cx.simulate_mouse_up(position, button, Default::default());
        cx.run_until_parked();
        assert!(!cx.cx.has_pending_prompt(), "{selector}");
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), pane);
        assert!(cx.update(|window, _| input.is_focused(window)));
    }
}

#[gpui::test]
fn closing_the_active_tab_keeps_typing_in_the_connection_filter(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    cx.simulate_resize(size(px(1450.), px(850.)));
    let original = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        let original = ws.primary.focused();
        let slot = ws.reserve_pane(None, None);
        ws.add_session(
            Profile::local("Other", LocalConfig::default()),
            Err(anyhow::anyhow!("offline")),
            slot,
            window,
            cx,
        );
        original
    });
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        ws.session_filter.read(cx).focus_handle().focus(window, cx);
    });
    cx.simulate_input("prod");
    let close = cx.debug_bounds("active-tab-close").unwrap();
    cx.simulate_click(close.center(), Default::default());
    cx.run_until_parked();
    cx.update(|window, cx| {
        let ws = owner.read(cx);
        assert_eq!(ws.primary.tabs.len(), 1);
        assert_eq!(ws.primary.focused(), original);
        assert!(ws.session_filter.read(cx).focus_handle().is_focused(window));
    });
    cx.simulate_input("1");
    owner.read_with(cx, |ws, cx| {
        assert_eq!(ws.session_filter.read(cx).value(), "prod1");
    });
}

#[gpui::test]
fn closing_the_focused_split_follows_its_replacement(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    cx.simulate_resize(size(px(1700.), px(1000.)));
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        let left = ws.primary.focused();
        ws.split(Axis::Horizontal, window, cx);
        let upper = ws.primary.focused();
        ws.split(Axis::Vertical, window, cx);
        let lower = ws.primary.focused();
        assert_eq!(
            ws.primary.selected().unwrap().layout.leaves(),
            [left, upper, lower]
        );
        ws.remove_hosted_panes(&[lower], window, cx);
        assert_eq!(ws.window_focus(window), upper);
        ws.remove_hosted_panes(&[left], window, cx);
        assert_eq!(ws.window_focus(window), upper);
    });
}

#[gpui::test]
fn replacing_a_pane_retires_the_previous_login_challenge(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let (id, mut reply) = owner.update_in(cx, |ws, _, cx| {
        let id = ws.primary.focused();
        (
            id,
            request_code(&ws.start_authentication(id, cx), AuthenticationService::Ssh),
        )
    });
    cx.run_until_parked();
    owner.update_in(cx, |ws, _, cx| {
        assert!(ws.awaiting_verification(id, cx));
        let pending = cx.new(|cx| {
            crate::app::pane::PendingSession::new(id, "New session".into(), Default::default(), cx)
        });
        ws.install_pane(id, Pane::Pending(pending), cx);
        assert!(!ws.awaiting_verification(id, cx));
    });
    cx.run_until_parked();
    assert!(matches!(
        reply.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Closed)
    ));
}

#[gpui::test]
fn a_challenge_in_one_split_keeps_the_neighboring_session_accessible(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    cx.simulate_resize(size(px(1580.), px(800.)));
    let (left, right, mut reply) = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        let left = ws.primary.focused();
        ws.split(Axis::Horizontal, window, cx);
        let right = ws.primary.focused();
        assert_ne!(left, right);
        (
            left,
            right,
            request_code(
                &ws.start_authentication(right, cx),
                AuthenticationService::Ssh,
            ),
        )
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("auth-continue").is_some());
    cx.simulate_click(point(px(120.), px(220.)), Default::default());
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        assert_eq!(ws.primary.focused(), left);
        assert!(ws.active_authentication(window, cx).is_none());
        assert!(ws.awaiting_verification(right, cx));
    });
    cx.simulate_click(point(px(950.), px(220.)), Default::default());
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        assert_eq!(ws.primary.focused(), right);
        assert!(
            ws.panes
                .mounted(right)
                .unwrap()
                .authentication
                .as_ref()
                .unwrap()
                .prompt
                .read(cx)
                .owns_focus(window, cx)
        );
    });
    cx.simulate_keystrokes("ctrl-shift-j");
    cx.run_until_parked();
    assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), left);
    cx.simulate_keystrokes("ctrl-shift-j");
    cx.run_until_parked();
    cx.simulate_input("one");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(reply.try_recv().unwrap()[0].expose(), "one");
}

#[gpui::test]
fn tab_switch_restores_the_last_input_without_stealing_focus_from_the_shell(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let pane = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.open_profile(
            Profile::local("other", LocalConfig::default()),
            None,
            window,
            cx,
        );
        ws.panes[&ws.primary.focused()].open_search(window, cx);
        ws.primary.focused()
    });
    cx.run_until_parked();
    cx.simulate_input("query");
    let search = cx.update(|window, cx| window.focused(cx).unwrap());
    let round_trip = |cx: &mut gpui::VisualTestContext| {
        press_ctrl_tab(cx);
        assert_ne!(owner.read_with(cx, |ws, _| ws.primary.focused()), pane);
        press_ctrl_tab(cx);
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), pane);
    };
    round_trip(cx);
    assert!(cx.update(|window, _| search.is_focused(window)));
    owner.update_in(cx, |ws, window, cx| ws.toggle_menu(Menu::View, window, cx));
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        ws.menu_action(menus::MenuAction::NextTab, window, cx);
    });
    cx.run_until_parked();
    assert_ne!(owner.read_with(cx, |ws, _| ws.primary.focused()), pane);
    press_ctrl_tab(cx);
    assert!(
        cx.update(|window, _| search.is_focused(window)),
        "the menu discarded the previous search focus"
    );
    cx.simulate_keystrokes("enter");
    assert!(cx.update(|window, _| search.is_focused(window)));
    cx.simulate_click(point(px(160.), px(220.)), Default::default());
    cx.run_until_parked();
    round_trip(cx);
    assert!(cx.update(|window, cx| {
        owner.read(cx).panes[&pane]
            .focus_handle(cx)
            .is_focused(window)
    }));
}

#[gpui::test]
fn dismissing_the_connection_overlay_returns_to_terminal_search(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    cx.simulate_resize(size(px(550.), px(720.)));
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.panes[&ws.primary.focused()].open_search(window, cx);
    });
    cx.run_until_parked();
    let search = cx.update(|window, cx| window.focused(cx).unwrap());
    for dismiss in ["escape", "ctrl-shift-b", "backdrop"] {
        cx.simulate_keystrokes("ctrl-shift-b");
        cx.run_until_parked();
        cx.simulate_input("local");
        owner.read_with(cx, |ws, cx| {
            assert_eq!(ws.library_search.query.read(cx).value(), "local");
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("add-connection").is_some());
        if dismiss == "backdrop" {
            cx.simulate_click(point(px(30.), px(185.)), Default::default());
        } else {
            cx.simulate_keystrokes(dismiss);
        }
        cx.run_until_parked();
        assert!(cx.debug_bounds("add-connection").is_none());
        assert!(cx.update(|window, _| search.is_focused(window)));
    }

    owner.update_in(cx, |ws, window, cx| {
        ws.menu_action(menus::MenuAction::Filter, window, cx)
    });
    cx.run_until_parked();
    cx.simulate_input("local");
    cx.run_until_parked();
    assert!(cx.debug_bounds("clear-filter").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("clear-filter").is_none());
    assert!(cx.debug_bounds("add-connection").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("add-connection").is_none());
    assert!(cx.update(|window, _| search.is_focused(window)));
}

#[gpui::test]
fn returning_to_a_split_by_keyboard_or_click_keeps_search_and_zoom_in_that_pane(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    cx.simulate_resize(size(px(1580.), px(760.)));
    let right = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.split(Axis::Horizontal, window, cx);
        ws.panes[&ws.primary.focused()].open_search(window, cx);
        ws.primary.focused()
    });
    cx.run_until_parked();
    let input = cx.update(|window, cx| window.focused(cx).unwrap());
    for by_keyboard in [true, false] {
        cx.simulate_click(point(px(140.), px(220.)), Default::default());
        cx.run_until_parked();
        assert_ne!(owner.read_with(cx, |ws, _| ws.primary.focused()), right);
        if by_keyboard {
            cx.simulate_keystrokes("ctrl-shift-j");
        } else {
            let field = cx.debug_bounds("terminal-search-input").unwrap();
            cx.simulate_click(field.center(), Default::default());
        }
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), right);
        assert!(cx.update(|window, _| input.is_focused(window)));
    }
    cx.simulate_keystrokes("ctrl-shift-enter");
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.primary.visible_ids().collect::<Vec<_>>(), vec![right]);
    });
    assert!(cx.update(|window, _| input.is_focused(window)));
}

#[gpui::test]
fn a_hidden_search_field_cannot_hold_keyboard_focus_after_return(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let first = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.panes[&ws.primary.focused()].open_search(window, cx);
        ws.primary.focused()
    });
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        ws.open_profile(
            Profile::local("other", LocalConfig::default()),
            None,
            window,
            cx,
        );
    });
    cx.run_until_parked();
    owner.update_in(cx, |ws, _, cx| {
        let Pane::Terminal(terminal) = &ws.panes[&first] else {
            panic!("expected terminal")
        };
        terminal.update(cx, |view, cx| view.reset_search(cx));
    });
    press_ctrl_tab(cx);
    cx.update(|window, cx| {
        let ws = owner.read(cx);
        assert_eq!(ws.primary.focused(), first);
        assert!(ws.panes[&first].focus_handle(cx).is_focused(window));
    });
}

#[gpui::test]
fn search_focus_survives_detaching_switching_and_merging_a_tab(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let tab = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        window.activate_window();
        ws.panes[&ws.primary.focused()].open_search(window, cx);
        ws.primary.tabs[ws.primary.active].id
    });
    cx.run_until_parked();
    cx.simulate_input("ready");
    let search = cx.update(|window, cx| window.focused(cx).unwrap());
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.move_dragged_tab(tab, None, None, window, cx);
    });
    cx.run_until_parked();
    let (main, other) = owner.read_with(cx, |ws, _| {
        (
            ws.primary.state.handle,
            ws.detached.values().next().unwrap().state.handle,
        )
    });
    let mut detached = gpui::VisualTestContext::from_window(other, cx);
    detached.run_until_parked();
    detached.update(|window, _| window.activate_window());
    assert!(detached.update(|window, _| search.is_focused(window)));
    detached.simulate_keystrokes("ctrl-shift-t");
    detached.run_until_parked();
    detached.update(|window, cx| {
        let ws = owner.read(cx);
        assert_eq!(ws.host(window).tabs.len(), 2);
        assert!(ws.session_focus(window, cx).contains_focused(window, cx));
        assert!(!search.is_focused(window));
    });
    press_ctrl_tab(&mut detached);
    assert!(detached.update(|window, _| search.is_focused(window)));
    cx.simulate_resize(size(px(550.), px(720.)));
    cx.update(|window, _| window.activate_window());
    cx.simulate_keystrokes("ctrl-shift-b");
    cx.run_until_parked();
    assert!(cx.debug_bounds("add-connection").is_some());
    Workspace::in_test_window(&owner, &mut detached, |ws, window, cx| {
        ws.move_dragged_tab(tab, Some(main.window_id()), None, window, cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("add-connection").is_none());
    assert!(cx.update(|window, _| search.is_focused(window)));
}

#[gpui::test]
fn closing_a_tab_waits_for_the_login_code_paste(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let mut reply = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        request_code(
            &ws.start_authentication(ws.primary.focused(), cx),
            AuthenticationService::Ssh,
        )
    });
    cx.run_until_parked();
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("1 2 ctrl-a ctrl-v");
    cx.update(|window, cx| {
        let login = owner.read(cx).active_authentication(window, cx).unwrap();
        assert!(login.read(cx).has_pending_input(cx));
    });
    assert_tab_close_waits(&owner, cx);
    cx.update(|_, cx| copy.publish("34".into(), cx));
    cx.run_until_parked();
    let close = cx.debug_bounds("active-tab-close").unwrap();
    cx.simulate_click(close.center(), Default::default());
    assert!(cx.cx.has_pending_prompt());
    cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_CANCEL));
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    assert_eq!(reply.try_recv().unwrap()[0].expose(), "34");
}

#[gpui::test]
fn login_field_focus_survives_tab_switching_and_detaching(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let (first, tab, mut reply) = owner.update_in(cx, |ws, window, cx| {
        let first = ws.primary.selected().unwrap().id;
        ws.open_profile(
            Profile::local("other", LocalConfig::default()),
            None,
            window,
            cx,
        );
        let sender = ws.start_authentication(ws.primary.focused(), cx);
        let reply = request_login(
            &sender,
            AuthenticationService::Ssh,
            &[("Account", true), ("Code", false)],
        );
        (first, ws.primary.selected().unwrap().id, reply)
    });
    assert_ne!(first, tab);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let account = cx.update(|window, cx| window.focused(cx).unwrap());
    cx.simulate_keystrokes("d e v enter 1");
    let code = cx.update(|window, cx| window.focused(cx).unwrap());
    assert!(account != code);
    press_ctrl_tab(cx);
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.primary.selected().unwrap().id, first)
    });
    press_ctrl_tab(cx);
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.primary.selected().unwrap().id, tab)
    });
    assert!(cx.update(|window, _| code.is_focused(window)));
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("ctrl-v");
    owner.update_in(cx, |ws, window, cx| {
        let prompt = ws.active_authentication(window, cx).unwrap().read(cx);
        assert!(prompt.has_pending_input(cx));
        ws.move_dragged_tab(tab, None, None, window, cx);
    });
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert!(ws.detached.is_empty(), "moved during code paste")
    });
    cx.update(|_, cx| copy.publish("2".into(), cx));
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        ws.move_dragged_tab(tab, None, None, window, cx);
    });
    cx.run_until_parked();
    let handle = owner.read_with(cx, |ws, _| {
        let handle = ws.host_of_tab(tab).unwrap();
        assert!(handle != ws.primary.state.handle);
        handle
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    other.update(|window, _| window.activate_window());
    other.run_until_parked();
    assert!(other.update(|window, _| code.is_focused(window)));
    other.simulate_keystrokes("3 enter");
    let answers = reply.try_recv().unwrap();
    assert_eq!(answers[0].expose(), "dev");
    assert_eq!(answers[1].expose(), "123");
}

#[gpui::test]
fn switching_between_two_pending_logins_keeps_each_response_in_its_tab(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let (mut first, mut second) = owner.update_in(cx, |ws, window, cx| {
        let a = ws.primary.focused();
        ws.open_profile(
            Profile::local("other", LocalConfig::default()),
            None,
            window,
            cx,
        );
        let b = ws.primary.focused();
        (
            request_code(&ws.start_authentication(a, cx), AuthenticationService::Ssh),
            request_code(&ws.start_authentication(b, cx), AuthenticationService::Pve),
        )
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let verify_focus = |window: &mut Window, cx: &mut gpui::App| {
        let ws = owner.read(cx);
        assert_eq!(
            ws.primary.focused(),
            ws.primary.tabs[ws.primary.active].focused
        );
        let prompt = ws.active_authentication(window, cx).expect("current login");
        assert!(
            prompt.read(cx).owns_focus(window, cx),
            "login owns keyboard focus"
        );
    };
    cx.update(verify_focus);
    cx.simulate_input("second");
    press_ctrl_tab(cx);
    assert_eq!(owner.read_with(cx, |ws, _| ws.primary.active), 0);
    cx.update(verify_focus);
    cx.simulate_input("first");
    cx.update(verify_focus);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(first.try_recv().unwrap()[0].expose(), "first");
    assert!(matches!(
        second.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    press_ctrl_tab(cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(second.try_recv().unwrap()[0].expose(), "second");
}

#[gpui::test]
fn replacing_a_transport_invalidates_the_previous_login_conversation(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let (sender, mut result) = owner.update_in(cx, |ws, _, cx| {
        let sender = ws.start_authentication(ws.primary.focused(), cx);
        let result = request_code(&sender, AuthenticationService::Ssh);
        (sender, result)
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("auth-continue").is_some());
    owner.update_in(cx, |ws, window, cx| {
        let id = ws.primary.focused();
        let profile = ws.pane_profiles.get(&id).unwrap().clone();
        ws.panes[&id].close(cx);
        ws.reconnect_with_credentials(
            profile,
            id,
            crate::app::workspace::connections::Login::empty(),
            window,
            cx,
        );
    });
    cx.run_until_parked();
    assert!(sender.is_closed());
    assert!(matches!(
        result.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Closed)
    ));
    owner.update_in(cx, |ws, window, cx| {
        assert!(ws.active_authentication(window, cx).is_none());
        assert!(
            ws.panes[&ws.primary.focused()]
                .focus_handle(cx)
                .contains_focused(window, cx)
        );
    });
}

#[gpui::test]
fn a_background_retry_does_not_refocus_its_previous_challenge(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let (background, foreground, sender) = owner.update_in(cx, |ws, window, cx| {
        let id = ws.primary.focused();
        let sender = ws.start_authentication(id, cx);
        ws.open_profile(
            Profile::local("Foreground", LocalConfig::default()),
            None,
            window,
            cx,
        );
        (id, ws.primary.focused(), sender)
    });
    let mut reply = request_code(&sender, AuthenticationService::Ssh);
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        assert_ne!(foreground, background);
        assert!(ws.awaiting_verification(background, cx));
        let profile = ws.pane_profiles.get(&background).unwrap().clone();
        ws.panes[&background].close(cx);
        ws.reconnect_with_credentials(
            profile,
            background,
            crate::app::workspace::connections::Login::empty(),
            window,
            cx,
        );
    });
    cx.run_until_parked();
    assert!(matches!(
        reply.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Closed)
    ));
    owner.update_in(cx, |ws, window, cx| {
        assert_eq!(ws.primary.focused(), foreground);
        assert!(ws.active_authentication(window, cx).is_none());
        assert!(
            ws.panes[&foreground]
                .focus_handle(cx)
                .contains_focused(window, cx)
        );
    });
}

#[gpui::test]
fn interactive_authentication_moves_with_the_session_and_closing_it_cancels_the_request(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let (tab, pane, sender) = Workspace::in_test_window(&owner, cx, |ws, _, cx| {
        (
            ws.primary.tabs[0].id,
            ws.primary.focused(),
            ws.start_authentication(ws.primary.focused(), cx),
        )
    });
    let mut result = request_code(&sender, AuthenticationService::Ssh);
    cx.run_until_parked();
    let origin = cx.debug_bounds("active-workspace-tab").unwrap().center();
    let outside = origin + point(px(0.), px(90.));
    cx.simulate_mouse_down(origin, MouseButton::Left, Default::default());
    cx.simulate_mouse_move(
        origin + point(px(6.), px(1.)),
        MouseButton::Left,
        Default::default(),
    );
    cx.simulate_mouse_move(outside, MouseButton::Left, Default::default());
    cx.simulate_mouse_up(outside, MouseButton::Left, Default::default());
    let handle = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let handle = ws.pane_window(pane).unwrap();
        assert!(ws.host_of_tab(tab) == Some(handle));
        assert!(handle != window.window_handle());
        assert!(ws.active_authentication(window, cx).is_none());
        handle
    });
    cx.run_until_parked();
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    other.run_until_parked();
    assert!(other.debug_bounds("auth-continue").is_some());
    cx.update(|window, _| window.activate_window());
    cx.simulate_keystrokes("ctrl-shift-space");
    assert!(owner.read_with(cx, |ws, _| ws.primary.ui.palette.is_open()));
    cx.simulate_keystrokes("escape");
    assert!(matches!(
        result.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    other.update(|window, _| window.activate_window());
    other.run_until_parked();
    Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
        assert!(window.is_window_active());
        assert!(
            ws.active_authentication(window, cx)
                .unwrap()
                .read(cx)
                .owns_focus(window, cx)
        );
    });
    other.simulate_input("42");
    other.simulate_keystrokes("enter");
    other.run_until_parked();
    assert_eq!(result.try_recv().unwrap()[0].expose(), "42");
    let mut result = request_code(&sender, AuthenticationService::Pve);
    other.run_until_parked();
    Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
        assert!(ws.active_authentication(window, cx).is_some());
        ws.remove_hosted_panes(&[pane], window, cx);
    });
    cx.run_until_parked();
    assert!(matches!(
        result.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Closed)
    ));
    assert!(sender.is_closed());
}

#[gpui::test]
fn closing_the_original_window_keeps_workspace_controls_in_the_last_used_window(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut main) = workspace(app, 1);
    let [first, second] = owner.update_in(main, |ws, window, cx| {
        window.activate_window();
        ws.open_profile(
            Profile::local("Second", LocalConfig::default()),
            None,
            window,
            cx,
        );
        let tabs = [ws.primary.tabs[0].id, ws.primary.tabs[1].id];
        for tab in tabs {
            ws.move_dragged_tab(tab, None, None, window, cx);
        }
        tabs
    });
    main.run_until_parked();
    let [other, recent] = owner.read_with(main, |ws, _| {
        assert!(ws.primary.tabs.is_empty());
        [first, second].map(|id| ws.host_of_tab(id).unwrap())
    });
    for handle in [other, recent] {
        let mut detached = gpui::VisualTestContext::from_window(handle, main);
        detached.update(|window, _| window.activate_window());
        detached.run_until_parked();
    }
    main.update(|window, _| window.activate_window());
    main.run_until_parked();
    assert!(!main.simulate_close());
    main.run_until_parked();
    let mut recent_cx = gpui::VisualTestContext::from_window(recent, main);
    owner.read_with(&recent_cx, |ws, _| {
        assert!(ws.primary.state.handle == recent);
        assert!(ws.host_of_tab(first) == Some(other));
        assert!(ws.host_of_tab(second) == Some(recent));
    });
    assert!(recent_cx.debug_bounds("new-workspace-tab").is_some());
}

#[gpui::test]
fn closing_an_empty_original_window_keeps_the_other_window_and_its_sessions(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 4);
    let (active, panes, terminal) = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let active = ws.primary.focused();
        let panes = ws.primary.tabs[0].layout.leaves();
        let Pane::Terminal(view) = &ws.panes[&active] else {
            panic!("terminal")
        };
        let terminal = view.entity_id();
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
        (active, panes, terminal)
    });
    cx.run_until_parked();
    let (host, active, panes, terminal) = owner.read_with(cx, |ws, _| {
        (ws.pane_window(active).unwrap(), active, panes, terminal)
    });
    let weak = owner.downgrade();
    drop(owner);
    assert!(!cx.simulate_close());
    cx.run_until_parked();
    assert!(
        !cx.cx.has_pending_prompt(),
        "no other window's sessions are at risk"
    );
    assert!(cx.cx.windows() == vec![host]);
    let owner = weak.upgrade().expect("remaining windows own the workspace");
    let mut other = gpui::VisualTestContext::from_window(host, cx);
    Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
        assert!(!ws.closing);
        assert_eq!(ws.window_focus(window), active);
        assert!(ws.primary.state.handle == host);
        assert_eq!(ws.host(window).selected().unwrap().layout.leaves(), panes);
        let Pane::Terminal(view) = &ws.panes[&active] else {
            panic!("terminal")
        };
        assert_eq!(view.entity_id(), terminal);
        ws.persist_workspace(cx);
        assert_eq!(ws.local.snapshot.windows.len(), 1);
        ws.config.app_lock.password_hash = Some(rustterm::app_lock::create("test lock").unwrap());
        ws.lock_workspace(window, cx);
        assert!(ws.lock_screen.locked);
    });
    other.run_until_parked();
    other.update(|window, _| window.activate_window());
    other.run_until_parked();
    assert!(other.debug_bounds("unlock-workspace").is_some());
    other.simulate_input("test lock");
    other.simulate_keystrokes("enter");
    other.run_until_parked();
    assert!(!owner.read_with(&other, |ws, _| ws.lock_screen.locked));
}

#[gpui::test]
fn quitting_from_a_secondary_window_includes_the_original_window(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let first = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let first = ws.primary.focused();
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
        first
    });
    cx.run_until_parked();
    let handle = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.open_profile(
            Profile::local("Primary", LocalConfig::default()),
            None,
            window,
            cx,
        );
        ws.pane_window(first).unwrap()
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    other.run_until_parked();
    Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
        ws.menu_action(crate::app::workspace::menus::MenuAction::Quit, window, cx);
    });
    other.run_until_parked();
    let (title, detail) = other
        .cx
        .pending_prompt()
        .expect("both sessions are running");
    owner.read_with(cx, |ws, _| {
        assert!(
            ws.hosts().all(|host| host.state.prompts.is_busy()),
            "do not start another transfer or login while quitting all windows"
        );
    });
    assert_eq!(
        title,
        rustterm::trf!(
            i18n_key::WORKSPACE_END_RUNNING_SESSIONS_AND_QUIT,
            running = 2
        )
    );
    assert_eq!(detail, tr(i18n_key::WORKSPACE_QUIT_ALL_WINDOWS));
    other.cx.simulate_prompt_answer(tr(i18n_key::COMMON_CANCEL));
    other.run_until_parked();
    assert_eq!(other.cx.windows().len(), 2);
    // Exercise the last phase separately, without waiting for real processes.
    Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
        assert!(!ws.confirming_close);
        assert!(ws.hosts().all(|host| !host.state.prompts.is_busy()));
        assert!(ws.try_finish_exit(false, window, cx));
    });
    other.run_until_parked();
    assert!(other.cx.windows().is_empty());
}

#[gpui::test]
fn cancelling_one_window_close_keeps_the_other_confirmation_open(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let pane = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        crate::app::ui::prompt::install(cx);
        let pane = ws.primary.focused();
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
        pane
    });
    cx.run_until_parked();
    let handle = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.open_profile(
            Profile::local("Primary", LocalConfig::default()),
            None,
            window,
            cx,
        );
        ws.pane_window(pane).unwrap()
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    assert!(!cx.simulate_close());
    assert!(!other.simulate_close());
    other.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert!(ws.hosts().all(|host| host.state.prompts.is_busy()));
    });
    other.simulate_keystrokes("escape");
    other.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert!(ws.primary.state.prompts.is_busy());
        assert!(!ws.detached[&handle.window_id()].state.prompts.is_busy());
        assert_eq!(ws.panes.len(), 2);
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert!(ws.hosts().all(|host| !host.state.prompts.is_busy()));
        assert_eq!(ws.panes.len(), 2);
    });
}

#[gpui::test]
fn closing_one_live_window_confirms_only_its_sessions_and_can_be_cancelled(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let first = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let first = ws.primary.focused();
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
        first
    });
    cx.run_until_parked();
    let (remaining, closing) = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.open_profile(
            Profile::local("Only here", LocalConfig::default()),
            None,
            window,
            cx,
        );
        (first, ws.primary.focused())
    });
    cx.run_until_parked();
    assert!(!cx.simulate_close());
    let (title, _) = cx.cx.pending_prompt().unwrap();
    assert!(title.contains("Only here"), "{title}");
    cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_CANCEL));
    cx.run_until_parked();
    assert_eq!(cx.cx.windows().len(), 2);
    assert!(!cx.simulate_close());
    cx.cx
        .simulate_prompt_answer(tr(i18n_key::WORKSPACE_END_AND_CLOSE));
    cx.run_until_parked();
    assert_eq!(cx.cx.windows().len(), 1);
    owner.read_with(cx, |ws, _| {
        assert!(!ws.closing);
        assert!(!ws.panes.contains_key(&closing));
        assert!(ws.panes.contains_key(&remaining));
        assert_eq!(ws.primary.focused(), remaining);
    });
}

#[gpui::test]
fn session_actions_use_the_invoking_windows_overlay_and_split(app: &mut gpui::TestAppContext) {
    use crate::app::{layout::Axis, pane::PaneCommand, workspace::menus::MenuAction};
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let first = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let first = ws.primary.focused();
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
        first
    });
    cx.run_until_parked();
    let handle = owner.read_with(cx, |ws, _| ws.pane_window(first).unwrap());
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
        let id = handle.window_id();
        ws.primary.dock.overlay = true;
        ws.menu_action(
            MenuAction::Session(PaneCommand::Split(Axis::Horizontal)),
            window,
            cx,
        );
        assert!(ws.detached[&id].tabs[0].layout.is_split());
        ws.menu_action(MenuAction::Session(PaneCommand::Zoom), window, cx);
        assert_eq!(
            ws.detached[&id].single_pane(false, false),
            Some(ws.window_focus(window))
        );
        assert!(ws.primary.tabs.is_empty());
        ws.primary.dock.overlay = false;
        ws.detached.get_mut(&id).unwrap().dock.overlay = true;
        ws.menu_action(MenuAction::Session(PaneCommand::Zoom), window, cx);
        assert!(ws.detached[&id].selected().unwrap().zoomed);
    });
}

#[gpui::test]
fn quick_open_prefers_a_matching_tab_in_the_invoking_window(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let (profile, matching) = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let profile = Profile::local("repeated", LocalConfig::default());
        ws.open_profile(profile.clone(), None, window, cx);
        let matching = ws.primary.focused();
        ws.move_dragged_tab(
            ws.primary.tabs[ws.primary.active].id,
            None,
            None,
            window,
            cx,
        );
        (profile, matching)
    });
    cx.run_until_parked();
    let (handle, profile, matching) = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.open_profile(profile.clone(), None, window, cx);
        (ws.pane_window(matching).unwrap(), profile, matching)
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
        ws.open_profile(
            Profile::local("unrelated", LocalConfig::default()),
            None,
            window,
            cx,
        );
        assert_ne!(ws.window_focus(window), matching);
        let main = ws.primary.focused();
        ws.open_or_focus_profile(profile, window, cx);
        assert_eq!(ws.window_focus(window), matching);
        assert_eq!(ws.primary.focused(), main);
        assert_eq!(ws.panes.len(), 4);
    });
}

fn open_folded_ssh_group(owner: &Entity<Workspace>, cx: &mut gpui::VisualTestContext) -> usize {
    let pane = Workspace::in_test_window(owner, cx, |ws, window, cx| {
        window.activate_window();
        let profile = Profile::ssh("Build", Default::default());
        ws.config.profiles.push(profile.clone());
        for _ in 0..2 {
            let slot = ws.reserve_pane(None, None);
            ws.add_session(
                profile.clone(),
                Err(anyhow::anyhow!("offline")),
                slot,
                window,
                cx,
            );
        }
        ws.primary.focused()
    });
    cx.run_until_parked();
    let group = cx.debug_bounds("ssh-tab-group-expanded").unwrap();
    cx.simulate_click(group.center(), Default::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("ssh-tab-group-collapsed").is_some());
    pane
}

#[gpui::test]
fn cancelling_a_folded_tab_preview_preserves_the_overflow_query(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    cx.simulate_resize(size(px(1500.), px(760.)));
    let (local, target) = owner.update(cx, |ws, _| {
        ws.config.settings.tab_switch_order = rustterm::config::TabSwitchOrder::RecentlyUsed;
        (ws.primary.focused(), ws.primary.tabs[0].title.clone())
    });
    let active = open_folded_ssh_group(&owner, cx);
    let trigger = cx.debug_bounds("all-workspace-tabs").unwrap();
    cx.simulate_click(trigger.center(), Default::default());
    cx.simulate_input(&target);
    cx.run_until_parked();
    cx.simulate_modifiers_change(gpui::Modifiers::control());
    cx.simulate_keystrokes("ctrl-tab");
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.primary.history.preview(), Some(ws.primary.tabs[1].id));
    });
    cx.simulate_keystrokes("escape");
    cx.simulate_modifiers_change(Default::default());
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.primary.focused(), active);
        assert!(matches!(ws.primary.ui.menu.open, Some(Menu::Tabs(_))));
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| assert_eq!(ws.primary.focused(), local));
}

#[gpui::test]
fn pinning_a_background_tab_preserves_the_active_ssh_groups_fold(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let local = owner.read_with(cx, |ws, _| ws.primary.tabs[0].id);
    let active = open_folded_ssh_group(&owner, cx);
    for pinned in [true, false] {
        owner.update_in(cx, |ws, window, cx| {
            ws.open_tab_menu(local, gpui::point(px(120.), px(24.)), window, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(
                ws.primary
                    .tabs
                    .iter()
                    .find(|tab| tab.id == local)
                    .unwrap()
                    .pinned,
                pinned
            );
            assert_eq!(ws.primary.focused(), active);
        });
        assert!(
            cx.debug_bounds("ssh-tab-group-collapsed").is_some(),
            "changing a background pin unfolded the active SSH group"
        );
    }
}

#[gpui::test]
fn quick_open_reveals_the_current_ssh_tab_without_expanding_it_on_cancel(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let pane = open_folded_ssh_group(&owner, cx);
    for key in ["escape", "enter"] {
        assert!(cx.debug_bounds("ssh-tab-group-collapsed").is_some());
        cx.simulate_keystrokes("ctrl-shift-space");
        cx.simulate_input("Build:2");
        cx.run_until_parked();
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert!(!ws.primary.ui.palette.is_open());
            assert_eq!(ws.primary.focused(), pane);
        });
    }
    assert!(cx.debug_bounds("active-workspace-tab").is_some());
    assert!(cx.debug_bounds("ssh-tab-group-expanded").is_some());
}

#[gpui::test]
fn ssh_groups_fold_and_reorder_only_in_the_window_that_owns_the_tabs(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let profile = Profile::ssh(
        "Build",
        rustterm::config::SshConfig {
            host: "build.example.org".into(),
            ..Default::default()
        },
    );
    let open = |ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>| {
        let slot = ws.reserve_pane(None, None);
        ws.add_session(
            profile.clone(),
            Err(anyhow::anyhow!("offline")),
            slot,
            window,
            cx,
        );
        ws.host(window).selected().unwrap().id
    };
    let (first, second) = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.config.profiles.push(profile.clone());
        open(ws, window, cx);
        open(ws, window, cx);
        let first = open(ws, window, cx);
        let second = open(ws, window, cx);
        ws.move_dragged_tab(first, None, None, window, cx);
        (first, second)
    });
    cx.run_until_parked();
    let (handle, first, second, main_tabs) =
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            let handle = ws.host_of_tab(first).unwrap();
            ws.move_dragged_tab(second, Some(handle.window_id()), None, window, cx);
            let main_tabs = ws.primary.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>();
            (handle, first, second, main_tabs)
        });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    other.update(|window, _| window.activate_window());
    other.run_until_parked();
    assert!(cx.debug_bounds("ssh-tab-group-expanded").is_some());
    let heading = other
        .debug_bounds("ssh-tab-group-expanded")
        .expect("same group on the other tab strip");
    other.simulate_click(heading.center(), Default::default());
    other.run_until_parked();
    assert!(other.debug_bounds("ssh-tab-group-collapsed").is_some());
    assert!(cx.debug_bounds("ssh-tab-group-collapsed").is_none());

    other.simulate_modifiers_change(gpui::Modifiers {
        control: true,
        ..Default::default()
    });
    other.simulate_keystrokes("ctrl-tab");
    other.run_until_parked();
    assert!(other.debug_bounds("ssh-tab-group-expanded").is_some());
    other.update(|window, cx| {
        let host = owner.read(cx).host(window);
        assert_eq!(host.history.preview(), Some(first));
        assert_eq!(host.selected().unwrap().id, second);
        assert!(host.collapsed_tab_groups.contains(&profile.id));
    });
    other.simulate_keystrokes("escape");
    other.simulate_modifiers_change(Default::default());
    other.run_until_parked();
    assert!(other.debug_bounds("ssh-tab-group-collapsed").is_some());
    Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
        assert_eq!(ws.host(window).history.preview(), None);
        assert!(ws.host(window).collapsed_tab_groups.contains(&profile.id));
        ws.move_dragged_tab(
            second,
            Some(window.window_handle().window_id()),
            Some(first),
            window,
            cx,
        );
        let host = ws.host(window);
        assert_eq!(
            host.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>(),
            [second, first]
        );
        assert_eq!(host.selected().unwrap().id, second);
        assert_eq!(
            ws.primary.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>(),
            main_tabs
        );
        ws.set_tab_pinned(first, true, cx);
        assert!(ws.host(window).tabs[0].pinned);
        assert_eq!(ws.host(window).selected().unwrap().id, second);
    });
}

#[gpui::test]
fn pointer_activity_in_a_detached_window_prevents_an_idle_lock(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
    });
    cx.run_until_parked();
    let handle = owner.read_with(cx, |ws, _| {
        ws.detached.values().next().unwrap().state.handle
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    other.update(|window, _| window.activate_window());
    other.run_until_parked();
    let before = std::time::Instant::now();
    other.simulate_event(gpui::MouseMoveEvent {
        position: point(px(128.), px(182.)),
        ..Default::default()
    });
    let idle = owner.read_with(cx, |ws, _| ws.primary.state.idle_time());
    assert!(
        idle <= before.elapsed(),
        "the lock timer ignored movement in the detached desktop"
    );
}

#[gpui::test]
fn detached_lock_shortcut_also_locks_a_main_window_editing_settings(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let first = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.config.app_lock.password_hash = Some(rustterm::app_lock::create("test lock").unwrap());
        let first = ws.primary.focused();
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
        first
    });
    cx.run_until_parked();
    let handle = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.open_settings(crate::app::forms::SettingsSection::General, window, cx);
        ws.pane_window(first).unwrap()
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    other.update(|window, _| window.activate_window());
    other.run_until_parked();
    other.simulate_keystrokes("ctrl-shift-l");
    other.run_until_parked();
    cx.update(|window, cx| {
        let ws = owner.read(cx);
        assert!(ws.lock_screen.locked);
        assert!(ws.modal_in(window).is_some());
        assert!(!ws.detached[&handle.window_id()].state.content_visible());
    });
}

#[gpui::test]
fn cross_window_selection_keeps_a_pending_popup_attached_to_its_pane(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let first = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let first = ws.primary.focused();
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
        first
    });
    cx.run_until_parked();
    let (handle, first, second) = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let host = ws.tab_host_for_pane(first).unwrap();
        ws.open_profile(
            Profile::local("two", LocalConfig::default()),
            None,
            window,
            cx,
        );
        let second = ws.primary.focused();
        ws.move_dragged_tab(ws.primary.tabs[0].id, Some(host), None, window, cx);
        ws.open_profile(
            Profile::local("main", LocalConfig::default()),
            None,
            window,
            cx,
        );
        (ws.pane_window(first).unwrap(), first, second)
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    other.update(|window, _| window.activate_window());
    other.run_until_parked();
    other.simulate_keystrokes("ctrl-shift-space");
    other.run_until_parked();
    let query = other.update(|window, cx| window.focused(cx).unwrap());
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.focus_pane(first, window, cx)
    });
    other.run_until_parked();
    other.update(|window, cx| {
        let ws = owner.read(cx);
        assert!(ws.ui_for(window).palette.is_open());
        assert_eq!(ws.window_focus(window), second);
        assert!(query.is_focused(window));
    });
    other.simulate_keystrokes("escape");
    other.run_until_parked();
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.focus_pane(first, window, cx)
    });
    other.run_until_parked();
    other.update(|window, cx| {
        let ws = owner.read(cx);
        assert_eq!(ws.window_focus(window), first);
        assert!(ws.panes[&first].focus_handle(cx).is_focused(window));
    });
}

#[gpui::test]
fn detached_tab_menu_pins_only_its_own_tab_while_main_settings_are_open(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let first = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let first = ws.primary.focused();
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
        first
    });
    cx.run_until_parked();
    let (handle, tab) = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let host = ws.tab_host_for_pane(first).unwrap();
        ws.open_profile(
            Profile::local("two", LocalConfig::default()),
            None,
            window,
            cx,
        );
        let tab = ws.primary.tabs[0].id;
        ws.move_dragged_tab(tab, Some(host), None, window, cx);
        ws.open_profile(
            Profile::local("main", LocalConfig::default()),
            None,
            window,
            cx,
        );
        ws.open_settings(crate::app::forms::SettingsSection::General, window, cx);
        (ws.pane_window(first).unwrap(), tab)
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    other.update(|window, _| window.activate_window());
    other.run_until_parked();
    let active = other.debug_bounds("active-workspace-tab").unwrap();
    other.simulate_mouse_down(active.center(), MouseButton::Right, Default::default());
    other.simulate_mouse_up(active.center(), MouseButton::Right, Default::default());
    other.run_until_parked();
    other.update(|window, cx| {
        assert!(matches!(owner.read(cx).menu_in(window), Some(Menu::Tab(_))));
    });
    other.simulate_keystrokes("down enter");
    other.run_until_parked();
    cx.update(|window, cx| {
        let ws = owner.read(cx);
        let detached = &ws.detached[&handle.window_id()];
        assert_eq!(detached.tabs[0].id, tab);
        assert!(detached.tabs[0].pinned);
        assert_eq!(detached.active, 0);
        assert!(!ws.primary.tabs[0].pinned);
        assert!(ws.modal_in(window).is_some());
        assert!(ws.menu_in(window).is_none());
    });
}

#[gpui::test]
fn moving_tabs_between_two_detached_windows_ignores_an_unrelated_main_dialog(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let first = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let first = ws.primary.tabs[0].id;
        ws.move_dragged_tab(first, None, None, window, cx);
        first
    });
    cx.run_until_parked();
    let second = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.open_profile(
            Profile::local("two", LocalConfig::default()),
            None,
            window,
            cx,
        );
        let second = ws.primary.tabs[0].id;
        ws.move_dragged_tab(second, None, None, window, cx);
        second
    });
    cx.run_until_parked();
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let destination = ws.host_of_tab(second).unwrap().window_id();
        ws.open_profile(
            Profile::local("main", LocalConfig::default()),
            None,
            window,
            cx,
        );
        ws.open_settings(crate::app::forms::SettingsSection::General, window, cx);
        ws.move_dragged_tab(first, Some(destination), Some(second), window, cx);
        assert_eq!(ws.detached.len(), 1);
        assert_eq!(ws.detached[&destination].tabs[0].id, first);
        ws.move_dragged_tab(
            first,
            Some(ws.primary.state.handle.window_id()),
            None,
            window,
            cx,
        );
        assert_eq!(ws.detached[&destination].tabs.len(), 2);
        assert!(ws.modal_in(window).is_some());
    });
}

#[gpui::test]
fn merging_a_detached_tab_waits_for_the_connection_filter_paste(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    cx.simulate_resize(size(px(1450.), px(850.)));
    let tab = owner.update_in(cx, |ws, window, cx| {
        let tab = ws.primary.tabs[0].id;
        ws.move_dragged_tab(tab, None, None, window, cx);
        tab
    });
    cx.run_until_parked();
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        assert_eq!(ws.detached.len(), 1);
        window.activate_window();
        ws.session_filter.read(cx).focus_handle().focus(window, cx);
    });
    cx.run_until_parked();
    let merge = |cx: &mut gpui::VisualTestContext| {
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            ws.move_dragged_tab(
                tab,
                Some(window.window_handle().window_id()),
                None,
                window,
                cx,
            );
        });
        cx.run_until_parked();
    };
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("ctrl-v");
    assert!(owner.read_with(cx, |ws, cx| ws.session_filter.read(cx).is_pasting()));
    merge(cx);
    cx.update(|_, cx| copy.publish("prod".into(), cx));
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        assert_eq!(ws.session_filter.read(cx).value(), "prod");
        assert_eq!(ws.detached.len(), 1);
    });
    merge(cx);
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.primary.selected().unwrap().id, tab)
    });
}

#[gpui::test]
fn detaching_tabs_preserves_the_source_windows_connection_filter(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    cx.simulate_resize(size(px(1450.), px(850.)));
    let (background, active) = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        let background = ws.primary.tabs[0].id;
        ws.open_profile(
            Profile::local("Other", LocalConfig::default()),
            None,
            window,
            cx,
        );
        (background, ws.primary.focused())
    });
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        assert!(ws.sidebar_visible);
        ws.session_filter.read(cx).focus_handle().focus(window, cx);
    });
    cx.simulate_input("prod");
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.move_dragged_tab(background, None, None, window, cx);
    });
    cx.run_until_parked();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.update(|window, cx| {
        let ws = owner.read(cx);
        assert_eq!(ws.detached.len(), 1);
        assert_eq!(ws.primary.focused(), active);
        assert!(ws.session_filter.read(cx).focus_handle().is_focused(window));
    });
    cx.simulate_input("1");
    owner.read_with(cx, |ws, cx| {
        assert_eq!(ws.session_filter.read(cx).value(), "prod1")
    });
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.move_dragged_tab(ws.primary.selected().unwrap().id, None, None, window, cx);
    });
    cx.run_until_parked();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.update(|window, cx| {
        let ws = owner.read(cx);
        assert!(ws.primary.tabs.is_empty());
        assert!(ws.session_filter.read(cx).focus_handle().is_focused(window));
    });
}

#[gpui::test]
fn detaching_a_tab_reveals_a_folded_group_only_when_focus_moves_into_it(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let ssh = open_folded_ssh_group(&owner, cx);
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.config.settings.tab_switch_order = rustterm::config::TabSwitchOrder::RecentlyUsed;
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("ssh-tab-group-collapsed").is_some());
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        assert_eq!(ws.detached.len(), 1);
        assert_eq!(ws.primary.focused(), ssh);
        window.activate_window();
        ws.open_profile(
            Profile::local("Other", LocalConfig::default()),
            None,
            window,
            cx,
        );
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("ssh-tab-group-collapsed").is_some());
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let active = ws.primary.selected().unwrap().id;
        ws.move_dragged_tab(active, None, None, window, cx);
    });
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.detached.len(), 2);
        assert_eq!(ws.primary.focused(), ssh);
    });
    assert!(cx.debug_bounds("ssh-tab-group-expanded").is_some());
    assert!(cx.debug_bounds("active-workspace-tab").is_some());
}

#[gpui::test]
fn dragging_the_active_tab_out_restores_recent_focus_in_the_source_window(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let (first, third) = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.config.settings.tab_switch_order = rustterm::config::TabSwitchOrder::RecentlyUsed;
        let first = ws.window_focus(window);
        for name in ["second", "third"] {
            ws.open_profile(
                Profile::local(name, LocalConfig::default()),
                None,
                window,
                cx,
            );
        }
        let third = ws.window_focus(window);
        ws.focus_pane(first, window, cx);
        ws.focus_pane(third, window, cx);
        ws.move_dragged_tab(ws.primary.tabs[2].id, None, None, window, cx);
        (first, third)
    });
    cx.run_until_parked();
    Workspace::in_test_window(&owner, cx, |ws, window, _| {
        assert_eq!(ws.window_focus(window), first);
        assert_eq!(ws.detached.values().next().unwrap().focused(), third);
    });
}

#[gpui::test]
fn closing_a_detached_tab_respects_the_selected_switch_order(app: &mut gpui::TestAppContext) {
    use rustterm::config::TabSwitchOrder;
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
    });
    cx.run_until_parked();
    let handle = owner.read_with(cx, |ws, _| {
        ws.detached.values().next().unwrap().state.handle
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
        let first = ws.window_focus(window);
        for order in [TabSwitchOrder::RecentlyUsed, TabSwitchOrder::TabBar] {
            ws.config.settings.tab_switch_order = order;
            let mut open = |name: &str| {
                ws.open_profile(
                    Profile::local(name, LocalConfig::default()),
                    None,
                    window,
                    cx,
                );
                ws.window_focus(window)
            };
            let second = open("second");
            let third = open("third");
            ws.focus_pane(first, window, cx);
            ws.focus_pane(third, window, cx);
            ws.remove_hosted_panes(&[third], window, cx);
            let expected = if order == TabSwitchOrder::RecentlyUsed {
                first
            } else {
                second
            };
            assert_eq!(ws.window_focus(window), expected);
            ws.remove_hosted_panes(&[second], window, cx);
            assert_eq!(ws.window_focus(window), first);
        }
    });
}

#[gpui::test]
fn a_prompt_limits_dragging_to_unblocked_windows_and_blocks_application_exit(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let first = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let first = ws.primary.tabs[0].id;
        ws.move_dragged_tab(first, None, None, window, cx);
        first
    });
    cx.run_until_parked();
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let other = ws.host_of_tab(first).unwrap().window_id();
        ws.open_profile(
            Profile::local("second", LocalConfig::default()),
            None,
            window,
            cx,
        );
        let second = ws.primary.tabs[0].id;
        let _permit = ws.detached[&other].state.prompts.acquire().unwrap();
        let can_move = |tab, dest| {
            ws.plan_move(Dragged::Tab(tab), dest, Destination::Strip(None), cx)
                .is_some()
        };
        assert!(can_move(second, None), "another window can detach");
        assert!(!can_move(first, None), "prompt protects its source");
        assert!(
            !can_move(second, Some(other)),
            "prompt protects its destination"
        );
        assert!(!ws.request_exit(window, cx));
        assert!(!ws.confirming_close);
    });
}

#[gpui::test]
fn detached_quick_open_finishes_pasting_before_settings_can_take_focus(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
    });
    cx.run_until_parked();
    let handle = owner.read_with(cx, |ws, _| {
        ws.detached.values().next().unwrap().state.handle
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    other.update(|window, _| window.activate_window());
    other.run_until_parked();
    other.simulate_keystrokes("ctrl-shift-space");
    let copy = other.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    other.simulate_keystrokes("ctrl-v ctrl-,");
    other.run_until_parked();
    other.update(|window, cx| {
        let ws = owner.read(cx);
        assert!(ws.primary.ui.dialog.modal.is_none());
        assert!(ws.ui_for(window).palette.has_pending_input(cx));
        copy.publish("local".into(), cx);
    });
    other.run_until_parked();
    other.simulate_keystrokes("ctrl-,");
    other.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert!(matches!(
            ws.primary.ui.dialog.modal,
            Some(Modal::Settings(_))
        ));
    });
}

#[gpui::test]
fn searching_and_resizing_repaint_only_the_window_in_use(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    cx.simulate_resize(size(px(1450.), px(850.)));
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        // Keep background shell output out of both windows' repaint counts.
        ws.remove_hosted_panes(&[ws.primary.focused()], window, cx);
        let slot = ws.reserve_pane(None, None);
        ws.add_session(
            Profile::local("Detached", LocalConfig::default()),
            Err(anyhow::anyhow!("offline")),
            slot,
            window,
            cx,
        );
        ws.move_dragged_tab(ws.primary.selected().unwrap().id, None, None, window, cx);
    });
    cx.run_until_parked();
    let handle = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        window.activate_window();
        ws.session_filter.read(cx).focus_handle().focus(window, cx);
        ws.detached.values().next().unwrap().state.handle
    });
    let id = handle.window_id();
    cx.run_until_parked();
    let before = owner.read_with(cx, |ws, _| ws.detached[&id].ui.renders);
    cx.simulate_input("prod");
    assert_eq!(
        owner.read_with(cx, |ws, _| ws.detached[&id].ui.renders),
        before,
        "filter input"
    );
    cx.simulate_keystrokes("down");
    assert_eq!(
        owner.read_with(cx, |ws, _| ws.detached[&id].ui.renders),
        before,
        "filter navigation"
    );
    cx.simulate_resize(size(px(1380.), px(840.)));
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.connection_query.text, "prod");
        assert_eq!(
            ws.detached[&id].ui.renders, before,
            "unrelated detached window"
        );
    });

    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    other.update(|window, _| window.activate_window());
    other.run_until_parked();
    let before = owner.read_with(cx, |ws, _| ws.primary.ui.renders);
    other.simulate_keystrokes("ctrl-shift-space");
    other.simulate_input("zzmissing");
    other.run_until_parked();
    assert!(other.debug_bounds("palette-empty").is_some());
    owner.read_with(cx, |ws, _| {
        assert!(ws.detached[&id].ui.palette.is_open());
        assert_eq!(ws.primary.ui.renders, before, "unrelated main window");
    });
}

#[gpui::test]
fn a_main_window_prompt_does_not_block_detached_quick_open(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
    });
    cx.run_until_parked();
    let (handle, _permit) = Workspace::in_test_window(&owner, cx, |ws, window, _| {
        (
            ws.detached.values().next().unwrap().state.handle,
            ws.host_state(window).prompts.acquire().unwrap(),
        )
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    other.update(|window, _| window.activate_window());
    other.run_until_parked();
    other.simulate_keystrokes("ctrl-shift-space");
    other.update(|window, cx| assert!(owner.read(cx).ui_for(window).palette.is_open()));
}

#[gpui::test]
fn main_settings_do_not_block_switching_detached_tabs(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let first = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let first = ws.primary.focused();
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
        first
    });
    cx.run_until_parked();
    let (handle, first) = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let host = ws.tab_host_for_pane(first).unwrap();
        ws.open_profile(
            Profile::local("two", LocalConfig::default()),
            None,
            window,
            cx,
        );
        ws.move_dragged_tab(ws.primary.tabs[0].id, Some(host), None, window, cx);
        ws.open_profile(
            Profile::local("main", LocalConfig::default()),
            None,
            window,
            cx,
        );
        ws.open_settings(crate::app::forms::SettingsSection::General, window, cx);
        assert!(ws.modal_in(window).is_some());
        (ws.detached[&host].state.handle, first)
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    other.update(|window, _| window.activate_window());
    other.run_until_parked();
    other.update(|window, cx| assert_ne!(owner.read(cx).window_focus(window), first));
    press_ctrl_tab(&mut other);
    other.update(|window, cx| assert_eq!(owner.read(cx).window_focus(window), first));
    other.simulate_keystrokes("ctrl-shift-space");
    other.run_until_parked();
    other.update(|window, cx| assert!(owner.read(cx).ui_for(window).palette.is_open()));
    other.simulate_keystrokes("escape");
    other.run_until_parked();
    cx.update(|window, cx| assert!(owner.read(cx).modal_in(window).is_some()));
}

#[gpui::test]
fn cancelling_a_detached_login_keeps_the_main_settings_open(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let first = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let first = ws.primary.focused();
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
        first
    });
    cx.run_until_parked();
    let handle = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.open_profile(
            Profile::local("main", LocalConfig::default()),
            None,
            window,
            cx,
        );
        ws.open_settings(crate::app::forms::SettingsSection::General, window, cx);
        ws.pane_window(first).unwrap()
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
        window.activate_window();
        ws.open_or_focus_profile(
            Profile::rdp(
                "Lab",
                rustterm::config::RdpConfig {
                    host: "desktop.example.org".into(),
                    username: "user".into(),
                    ..Default::default()
                },
            ),
            window,
            cx,
        );
    });
    other.run_until_parked();
    assert!(other.debug_bounds("connection-auth-dialog").is_some());
    assert!(cx.debug_bounds("connection-auth-dialog").is_none());
    other.update(|window, cx| {
        let ws = owner.read(cx);
        assert!(ws.modal_in(window).is_some());
        assert!(ws.ui_for(window).dialog.focus.contains_focused(window, cx));
    });
    Workspace::in_test_window(&owner, cx, |ws, _, _| ws.modal_saving = true);
    other.simulate_keystrokes("escape");
    other.run_until_parked();
    other.update(|window, cx| {
        let ws = owner.read(cx);
        assert!(ws.modal_in(window).is_none());
        assert!(
            ws.panes[&ws.window_focus(window)]
                .focus_handle(cx)
                .is_focused(window)
        );
    });
    cx.update(|window, cx| {
        assert!(matches!(
            owner.read(cx).modal_in(window),
            Some(Modal::Settings(_))
        ))
    });
}

#[gpui::test]
fn a_detached_transfer_menu_keeps_its_own_focus_and_selection(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let first = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let first = ws.primary.focused();
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
        first
    });
    cx.run_until_parked();
    let (handle, first) = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.open_profile(
            Profile::local("main", LocalConfig::default()),
            None,
            window,
            cx,
        );
        (ws.pane_window(first).unwrap(), first)
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    cx.run_until_parked();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        assert!(window.is_window_active());
        ws.toggle_menu(Menu::View, window, cx);
    });
    cx.run_until_parked();
    cx.update(|window, cx| assert_eq!(owner.read(cx).menu_in(window), Some(Menu::View)));
    Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
        ws.toggle_menu(Menu::Transfers(handle.window_id()), window, cx);
        assert_eq!(
            ws.menu_in(window),
            Some(Menu::Transfers(handle.window_id()))
        );
        ws.dismiss_menu(window, cx);
        assert!(ws.panes[&first].focus_handle(cx).is_focused(window));
    });
    cx.update(|window, cx| assert_eq!(owner.read(cx).menu_in(window), Some(Menu::View)));
}

#[gpui::test]
fn overflow_keeps_the_keyboard_target_when_another_tab_moves(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let (first, last) = open_tab_list(&owner, cx);
    cx.simulate_keystrokes("home");
    owner.update(cx, |ws, cx| ws.set_tab_pinned(last, true, cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.primary.selected().unwrap().id, first)
    });
}

#[gpui::test]
fn overflow_never_activates_a_replacement_under_the_pointer(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let (_, last) = open_tab_list(&owner, cx);
    let row = owner.read_with(cx, |ws, _| {
        let scroll = &ws.primary.ui.menu.scroll;
        let row = scroll.bounds_for_item(1).unwrap().center() + scroll.offset();
        assert!(scroll.bounds().contains(&row));
        row
    });
    cx.simulate_mouse_down(row, MouseButton::Left, Default::default());
    owner.update(cx, |ws, cx| ws.set_tab_pinned(last, true, cx));
    cx.run_until_parked();
    cx.simulate_mouse_up(row, MouseButton::Left, Default::default());
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.primary.selected().unwrap().id, last)
    });
}

fn open_tab_list(
    owner: &gpui::Entity<Workspace>,
    cx: &mut gpui::VisualTestContext,
) -> (usize, usize) {
    let tabs = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        for i in 1..6 {
            ws.open_profile(
                Profile::local(format!("Session {i}"), LocalConfig::default()),
                None,
                window,
                cx,
            );
        }
        (ws.primary.tabs[0].id, ws.primary.selected().unwrap().id)
    });
    cx.simulate_resize(size(px(520.), px(520.)));
    cx.run_until_parked();
    let trigger = cx.debug_bounds("all-workspace-tabs").unwrap();
    cx.simulate_click(trigger.center(), Default::default());
    cx.run_until_parked();
    tabs
}

#[gpui::test]
fn overflow_reveals_a_scrolled_away_selection_before_confirming_the_switch(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let (first, active) = open_tab_list(&owner, cx);
    cx.simulate_resize(size(px(520.), px(176.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("home");
    cx.run_until_parked();
    owner.update(cx, |ws, cx| {
        let scroll = &ws.primary.ui.menu.scroll;
        scroll.set_offset(gpui::point(px(0.), -scroll.handle.max_offset().y));
        cx.notify();
    });
    cx.run_until_parked();
    let selection_visible = |ws: &Workspace| {
        let scroll = &ws.primary.ui.menu.scroll;
        let first = scroll.bounds_for_item(0).unwrap() + scroll.offset();
        crate::app::ui::fully_visible(first, scroll.bounds())
    };
    assert!(!owner.read_with(cx, |ws, _| selection_visible(ws)));
    cx.simulate_resize(size(px(520.), px(160.)));
    cx.run_until_parked();
    assert!(
        !owner.read_with(cx, |ws, _| selection_visible(ws)),
        "resize undid manual scrolling"
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.primary.selected().unwrap().id, active);
        assert!(ws.primary.ui.menu.open.is_some());
        assert!(selection_visible(ws));
    });
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
        is_held: true,
        prefer_character_input: false,
    });
    cx.run_until_parked();
    assert!(owner.read_with(cx, |ws, _| ws.primary.ui.menu.open.is_some()));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        owner.read_with(cx, |ws, _| ws.primary.selected().unwrap().id),
        first
    );
}

#[gpui::test]
fn overflow_pages_with_the_viewport_without_switching_until_enter(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let (_, active) = open_tab_list(&owner, cx);
    cx.simulate_resize(size(px(520.), px(176.)));
    cx.run_until_parked();
    let page = owner.read_with(cx, |ws, _| {
        let scroll = &ws.primary.ui.menu.scroll;
        let row = scroll.bounds_for_item(0).unwrap().size.height;
        (f32::from(scroll.bounds().size.height) / f32::from(row)).floor() as usize
    });
    assert!(
        (2..5).contains(&page),
        "expected a partial list, got {page} rows"
    );
    for (keys, expected) in [
        ("pageup", 5 - page),
        ("pageup pageup pageup", 0),
        ("pagedown pagedown pagedown", 5),
        ("home pagedown", page),
    ] {
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.selected().unwrap().id, active);
            let menu = &ws.primary.ui.menu;
            assert_eq!(menu.index, expected, "{keys}");
            let scroll = &menu.scroll;
            let row = scroll.bounds_for_item(expected).unwrap() + scroll.offset();
            assert!(crate::app::ui::fully_visible(row, scroll.bounds()));
        });
    }
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(owner.read_with(cx, |ws, _| ws.primary.active), page);
}

#[gpui::test]
fn navigation_overflow_starts_at_the_current_tab_and_keeps_it_visible(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        for i in 1..8 {
            ws.open_profile(
                Profile::local(format!("Session {i}"), LocalConfig::default()),
                None,
                window,
                cx,
            );
        }
        ws.set_active(6, window, cx);
    });
    cx.simulate_resize(size(px(700.), px(220.)));
    cx.run_until_parked();
    let trigger = cx.debug_bounds("all-workspace-tabs").unwrap();
    cx.simulate_click(trigger.center(), Default::default());
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        let menu = &ws.primary.ui.menu;
        assert_eq!(menu.index, 6);
        let row = menu.scroll.bounds_for_item(6).unwrap();
        let offset = menu.scroll.offset();
        assert!(offset.y < px(0.));
        assert!(crate::app::ui::fully_visible(
            row + offset,
            menu.scroll.bounds()
        ));
    });
    cx.simulate_keystrokes("enter");
    assert_eq!(owner.read_with(cx, |ws, _| ws.primary.active), 6);
    cx.simulate_click(trigger.center(), Default::default());
    cx.run_until_parked();
    cx.simulate_keystrokes("down enter");
    assert_eq!(owner.read_with(cx, |ws, _| ws.primary.active), 7);
}

#[gpui::test]
fn navigation_compact_switcher_follows_pane_and_width_changes_but_allows_manual_scroll(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut main) = workspace(app, 4);
    let panes = Workspace::in_test_window(&owner, main, |ws, window, cx| {
        let panes = ws.primary.tabs[0].layout.leaves();
        for &id in &panes {
            let mut profile = ws.pane_profiles.get(&id).unwrap().clone();
            profile.name = format!("Long project workspace session {id}");
            ws.pane_profiles.bind(id, profile, &[]);
        }
        ws.focus_pane(panes[0], window, cx);
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
        panes
    });
    main.run_until_parked();
    let handle = owner.read_with(main, |ws, _| ws.pane_window(panes[0]).unwrap());
    let mut cx = gpui::VisualTestContext::from_window(handle, main);
    cx.update(|window, _| window.activate_window());
    cx.simulate_resize(size(px(480.), px(300.)));
    cx.run_until_parked();
    let visible = |cx: &mut gpui::VisualTestContext, selector| {
        let strip = cx.debug_bounds("compact-pane-switcher").unwrap();
        let item = cx.debug_bounds(selector).unwrap();
        item.left() >= strip.left() && item.right() <= strip.right()
    };
    assert!(!visible(&mut cx, "compact-pane-3"));
    for selector in ["compact-pane-1", "compact-pane-2", "compact-pane-3"] {
        cx.simulate_keystrokes("ctrl-shift-j");
        cx.run_until_parked();
        assert!(visible(&mut cx, selector), "{selector} should be visible");
    }
    let strip = cx.debug_bounds("compact-pane-switcher").unwrap();
    cx.simulate_event(gpui::ScrollEvent {
        position: strip.center(),
        delta: gpui::ScrollDelta::Pixels(point(px(270.), px(0.))),
        ..Default::default()
    });
    cx.run_until_parked();
    owner.update(&mut cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert!(
        !visible(&mut cx, "compact-pane-3"),
        "redraw must preserve manual scrolling"
    );
    cx.simulate_resize(size(px(410.), px(300.)));
    cx.run_until_parked();
    assert!(visible(&mut cx, "compact-pane-3"));
    cx.simulate_resize(size(px(1600.), px(1000.)));
    cx.run_until_parked();
    assert!(!cx.update(|window, cx| owner.read(cx).ui_for(window).compact));
    cx.simulate_resize(size(px(480.), px(300.)));
    cx.run_until_parked();
    assert!(visible(&mut cx, "compact-pane-3"));
    cx.simulate_keystrokes("ctrl-shift-j");
    cx.run_until_parked();
    assert!(visible(&mut cx, "compact-pane-0"));
}

#[gpui::test]
fn shrinking_a_detached_split_shows_a_pane_switcher_and_preserves_the_tree(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut main) = workspace(app, 4);
    let panes = Workspace::in_test_window(&owner, main, |ws, window, cx| {
        let panes = ws.primary.tabs[0].layout.leaves();
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
        panes
    });
    main.run_until_parked();
    let (handle, panes) = owner.read_with(main, |ws, _| (ws.pane_window(panes[0]).unwrap(), panes));
    let mut other = gpui::VisualTestContext::from_window(handle, main);
    other.update(|window, _| window.activate_window());
    other.simulate_resize(size(px(410.), px(300.)));
    other.run_until_parked();
    let strip = other
        .debug_bounds("compact-pane-switcher")
        .expect("pane switcher");
    assert!(strip.size.width > px(0.));
    let first = other.debug_bounds("compact-pane-0").expect("first pane");
    other.simulate_click(first.center(), Default::default());
    other.run_until_parked();
    other.update(|window, cx| {
        let ws = owner.read(cx);
        assert!(ws.ui_for(window).compact);
        assert_eq!(ws.window_focus(window), panes[0]);
        assert!(
            ws.panes[&panes[0]]
                .focus_handle(cx)
                .contains_focused(window, cx)
        );
    });
    other.simulate_resize(size(px(1600.), px(1000.)));
    other.run_until_parked();
    other.update(|window, cx| {
        let ws = owner.read(cx);
        assert!(!ws.ui_for(window).compact);
        assert_eq!(
            ws.detached[&handle.window_id()].tabs[0].layout.leaves(),
            panes
        );
        assert_eq!(ws.window_focus(window), panes[0]);
    });
}

#[gpui::test]
fn detached_tool_resize_persists_and_limits_a_pending_split(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let id = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let id = ws.primary.focused();
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
        id
    });
    cx.run_until_parked();
    let (id, host) = owner.read_with(cx, |ws, _| (id, ws.pane_window(id).unwrap()));
    let mut other = gpui::VisualTestContext::from_window(host, cx);
    other.simulate_resize(size(px(1110.), px(760.)));
    Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
        window.activate_window();
        ws.open_session_tool(SessionTool::Commands, window, cx);
    });
    other.run_until_parked();
    let dock = other.debug_bounds("session-utility").unwrap();
    let start = point(dock.left() - px(2.), dock.center().y);
    let end = point(px(364.), start.y);
    other.simulate_mouse_down(start, MouseButton::Left, Default::default());
    other.simulate_mouse_move(
        point(px(596.), start.y),
        MouseButton::Left,
        Default::default(),
    );
    other.simulate_mouse_up(end, MouseButton::Left, Default::default());
    other.run_until_parked();
    let wide = other.debug_bounds("session-utility").unwrap().size.width;
    other.simulate_resize(size(px(820.), px(760.)));
    other.run_until_parked();
    let dock = other.debug_bounds("session-utility").unwrap();
    assert!(dock.size.width < wide);
    let start = point(dock.left() - px(2.), dock.center().y);
    other.simulate_mouse_down(start, MouseButton::Left, Default::default());
    other.simulate_mouse_up(
        start + point(px(0.), px(3.)),
        MouseButton::Left,
        Default::default(),
    );
    other.simulate_resize(size(px(1110.), px(760.)));
    other.run_until_parked();
    assert_eq!(
        other.debug_bounds("session-utility").unwrap().size.width,
        wide
    );
    Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
        let width = ws.session_layout(window, false, cx).dock_width().unwrap();
        assert!(
            width > 650.,
            "the detached panel should resize, got {width}"
        );
        assert!(
            !ws.paths.config.join("config.toml").exists(),
            "resizing a panel wrote global preferences"
        );
        assert!(ws.config.settings.files_width < width);
        ws.persist_workspace(cx);
        ws.flush_pending_workspace(cx);
        // A connection initiated before resizing must recheck the real pane area on arrival.
        let local = LocalConfig::default();
        let slot = ws.reserve_pane(None, Some((id, Axis::Horizontal)));
        ws.add_session(
            Profile::local("new", local.clone()),
            ws.local_session(&local),
            slot,
            window,
            cx,
        );
        assert_eq!(
            ws.detached[&host.window_id()].tabs[0].layout.leaves(),
            vec![id]
        );
    });
    other.run_until_parked();
    owner.read_with(&other, |ws, _| {
        let saved = ws.paths.load_workspace().0.snapshot;
        assert_eq!(saved.windows.len(), 2);
        assert_eq!(saved.windows[0].panels, Some(ws.primary.ui.panels));
        assert!(saved.windows[1].panels.unwrap().files_width > 650.);
        assert!(ws.primary.ui.panels.files_width < 650.);
    });
}

fn escape_commands(owner: &gpui::Entity<Workspace>, cx: &mut gpui::VisualTestContext, pane: usize) {
    cx.simulate_keystrokes("escape");
    // Keep repeat events in the panel until the user releases Escape.
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.active_tool(pane), Some(SessionTool::Commands));
    });
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("escape").unwrap(),
    });
    cx.run_until_parked();
}

#[gpui::test]
fn detached_tools_open_in_place_without_disturbing_the_main_window(app: &mut gpui::TestAppContext) {
    use crate::app::pane::PaneEvent;
    let (_directory, owner, ref mut cx) = workspace(app, 1);
    let (id, terminal) = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let tab = ws.primary.tabs[0].id;
        let id = ws.primary.tabs[0].focused;
        let Pane::Terminal(terminal) = &ws.panes[&id] else {
            panic!("expected a local terminal");
        };
        let terminal = terminal.clone();
        ws.move_dragged_tab(tab, None, None, window, cx);
        (id, terminal)
    });
    cx.run_until_parked();
    let (id, terminal, host) =
        owner.read_with(cx, |ws, _| (id, terminal, ws.pane_window(id).unwrap()));
    cx.update(|_, cx| {
        terminal.update(cx, |_, cx| {
            cx.emit(PaneEvent::RevealRemotePath {
                index: id,
                run: Uuid::new_v4(),
                path: "/".into(),
            })
        });
    });
    cx.run_until_parked();
    assert!(!cx.cx.has_pending_prompt());
    assert!(cx.read(|cx| owner.read(cx).pane_window(id) == Some(host)));
    let mut other = gpui::VisualTestContext::from_window(
        cx.read(|cx| owner.read(cx).detached[&host.window_id()].state.handle),
        cx,
    );
    other.simulate_resize(size(px(1280.), px(760.)));
    other.update(|window, cx| {
        window.activate_window();
        terminal.update(cx, |_, cx| cx.emit(PaneEvent::Tool(SessionTool::Commands)));
    });
    other.run_until_parked();
    assert!(!cx.cx.has_pending_prompt());
    assert!(cx.read(|cx| owner.read(cx).pane_window(id) == Some(host)));
    let dock = other.debug_bounds("session-utility").unwrap();
    let content = other.debug_bounds("detached-content").unwrap();
    assert!(content.right() <= dock.left());
    assert!(other.debug_bounds("dock-ports").is_some());
    assert!(cx.debug_bounds("session-utility").is_none());
    other.update(|window, cx| {
        let ws = owner.read(cx);
        assert_eq!(ws.active_tool(id), Some(SessionTool::Commands));
        assert!(
            ws.window_dock(window).focus.contains_focused(window, cx),
            "opening the tool should focus it"
        );
    });
    escape_commands(&owner, &mut other, id);
    other.update(|window, cx| {
        let ws = owner.read(cx);
        assert_eq!(ws.active_tool(id), None);
        assert!(ws.panes[&id].focus_handle(cx).contains_focused(window, cx));
    });
    assert!(other.debug_bounds("detached-content").unwrap().right() >= dock.right());
    assert!(cx.read(|cx| owner.read(cx).pane_window(id) == Some(host)));

    // A jump from another window may focus a tool after selecting the session.
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.in_pane_window(id, window, cx, move |ws, window, cx| {
            ws.focus_pane(id, window, cx);
            ws.open_session_tool(SessionTool::Commands, window, cx);
        });
    });
    other.run_until_parked();
    other.update(|window, cx| {
        let ws = owner.read(cx);
        assert!(
            ws.window_dock(window).focus.contains_focused(window, cx),
            "the last focus request should win"
        );
    });
    let initial = other.update(|window, cx| window.focused(cx));
    other.simulate_keystrokes("tab");
    assert!(
        other.update(|window, cx| window.focused(cx)) != initial,
        "Tab should move focus out of the command list"
    );
    other.simulate_keystrokes("shift-tab");
    assert_eq!(other.update(|window, cx| window.focused(cx)), initial);
}

#[gpui::test]
fn opening_a_desktop_after_a_gateway_edit_does_not_reuse_an_obsolete_dialog(
    app: &mut gpui::TestAppContext,
) {
    let (_directory, owner, ref mut cx) = workspace(app, 1);
    let mut gateway = Profile::ssh(
        "Gateway",
        rustterm::config::SshConfig {
            host: "first.example.org".into(),
            username: "tester".into(),
            ..Default::default()
        },
    );
    let desktop = Profile::rdp(
        "Desktop",
        rustterm::config::RdpConfig {
            host: "desktop.example.org".into(),
            username: "tester".into(),
            ssh_profile: Some(gateway.id),
            ..Default::default()
        },
    );
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.config.profiles = vec![gateway.clone(), desktop.clone()];
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
    });
    cx.run_until_parked();
    let handle = owner.read_with(cx, |ws, _| {
        ws.detached.values().next().unwrap().state.handle
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
        ws.open_or_focus_profile(desktop.clone(), window, cx);
        assert!(matches!(ws.modal_in(window), Some(Modal::Auth { .. })));
    });
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        if let rustterm::config::Connection::Ssh(route) = &mut gateway.connection {
            route.host = "second.example.org".into();
        }
        ws.config.profiles[0] = gateway.clone();
        ws.open_or_focus_profile(desktop, window, cx);
        assert!(
            matches!(ws.modal_in(window), Some(Modal::Auth { tunnel: Some(login), .. })
            if login.profile.connection == gateway.connection)
        );
    });
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn new_connections_return_to_the_requesting_window_after_authentication(
    app: &mut gpui::TestAppContext,
) {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let desktop = Profile::rdp(
        "Lab",
        rustterm::config::RdpConfig {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            username: "user".into(),
            ..Default::default()
        },
    );
    let (_directory, owner, ref mut cx) = workspace(app, 1);
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
    });
    cx.run_until_parked();
    let handle = owner.read_with(cx, |ws, _| {
        ws.detached.values().next().unwrap().state.handle
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
        window.activate_window();
        ws.open_or_focus_profile(desktop.clone(), window, cx);
    });
    other.run_until_parked();
    assert!(other.debug_bounds("connection-auth-dialog").is_some());
    assert!(cx.debug_bounds("connection-auth-dialog").is_none());
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.open_or_focus_profile(desktop.clone(), window, cx);
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("connection-auth-dialog").is_none(),
        "opening the same desktop must return to the existing authentication form"
    );
    assert!(other.debug_bounds("connection-auth-dialog").is_some());
    other.simulate_input("example");
    // Rendering the main window must not move the detached form's submit event there.
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    other.simulate_keystrokes("enter");
    other.run_until_parked();
    Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
        let pane = ws.window_focus(window);
        assert_eq!(ws.pane_profiles.get(&pane).unwrap().id, desktop.id);
        assert_eq!(ws.detached[&handle.window_id()].tabs.len(), 2);
        assert!(ws.primary.tabs.is_empty());
        // The listener keeps the handshake pending. A running session ignores reconnect.
        ws.panes[&pane].close(cx);
        ws.pane_event(&crate::app::pane::PaneEvent::Reconnect(pane), window, cx);
    });
    other.run_until_parked();
    assert!(other.debug_bounds("connection-auth-dialog").is_some());
    assert!(cx.debug_bounds("connection-auth-dialog").is_none());
    other.simulate_keystrokes("escape");
    other.run_until_parked();
    Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
        assert!(ws.ui_for(window).dialog.modal.is_none());
        ws.open_or_focus_profile(
            Profile::local(
                "Here",
                LocalConfig {
                    shell: "/bin/true".into(),
                    ..Default::default()
                },
            ),
            window,
            cx,
        );
        assert_eq!(ws.detached[&handle.window_id()].tabs.len(), 3);
        assert!(ws.primary.tabs.is_empty());
    });
}

#[gpui::test]
fn clicking_the_active_tab_uncovers_the_session_but_keeps_a_docked_tool(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let handle = cx.update(|window, _| window.window_handle());
    cx.simulate_window_decorations_change(
        handle,
        gpui::Decorations::Client {
            tiling: gpui::Tiling::tiled(),
        },
    );
    // With client-side controls, the narrowest window only has room for the tab menu.
    for (width, overlay, in_menu) in [
        (450., true, true),
        (600., true, false),
        (1480., false, false),
    ] {
        cx.simulate_resize(size(px(width), px(650.)));
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            window.activate_window();
            ws.open_session_tool(SessionTool::Commands, window, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("session-utility").is_some());
        owner.read_with(cx, |ws, _| assert_eq!(ws.primary.dock.overlay, overlay));
        if in_menu {
            assert!(cx.debug_bounds("active-workspace-tab").is_none());
            let menu = cx.debug_bounds("all-workspace-tabs").unwrap();
            cx.simulate_click(menu.center(), Default::default());
            cx.run_until_parked();
            cx.simulate_keystrokes("enter");
        } else {
            let tab = cx.debug_bounds("active-workspace-tab").unwrap();
            cx.simulate_click(tab.center(), Default::default());
        }
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("session-utility").is_none(), overlay);
        if overlay {
            cx.update(|window, cx| {
                assert!(
                    owner
                        .read(cx)
                        .session_focus(window, cx)
                        .contains_focused(window, cx)
                );
            });
        }
    }
}

#[gpui::test]
fn dock_selection_and_input_follow_the_session_but_width_stays_with_the_window(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    cx.simulate_resize(size(px(1480.), px(800.)));
    let first = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        window.activate_window();
        ws.open_session_tool(SessionTool::Commands, window, cx);
        ws.primary.focused()
    });
    cx.run_until_parked();
    let commands = cx.update(|window, cx| window.focused(cx).unwrap());
    let initial = cx.debug_bounds("session-utility").unwrap();
    let second = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.open_profile(
            Profile::local("other", LocalConfig::default()),
            None,
            window,
            cx,
        );
        ws.primary.focused()
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let ws = owner.read(cx);
        assert_ne!(second, first);
        assert_eq!(ws.active_tool(second), None);
        assert!(!ws.primary.ui.root.contains(&ws.primary.dock.focus, window));
    });
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.open_session_tool(SessionTool::Ports, window, cx);
    });
    cx.run_until_parked();
    press_ctrl_tab(cx);
    assert_eq!(
        cx.debug_bounds("session-utility").unwrap().size.width,
        initial.size.width
    );
    assert!(cx.update(|window, _| commands.is_focused(window)));
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        assert_eq!(ws.active_tool(first), Some(SessionTool::Commands));
        assert_eq!(ws.active_tool(second), None);
        ws.move_dragged_tab(
            ws.primary.tabs[ws.primary.active].id,
            None,
            None,
            window,
            cx,
        );
    });
    cx.run_until_parked();
    let detached = owner.read_with(cx, |ws, _| {
        ws.detached.values().next().unwrap().state.handle
    });
    let mut other = gpui::VisualTestContext::from_window(detached, cx);
    other.simulate_resize(size(px(1380.), px(800.)));
    other.run_until_parked();
    other.update(|window, cx| {
        let ws = owner.read(cx);
        assert_eq!(ws.active_tool(first), Some(SessionTool::Commands));
        assert_eq!(ws.active_tool(second), Some(SessionTool::Ports));
        assert!(commands.is_focused(window));
    });
    escape_commands(&owner, &mut other, first);
    other.update(|window, cx| {
        let ws = owner.read(cx);
        assert!(
            !ws.ui_for(window)
                .root
                .contains(&ws.window_dock(window).focus, window)
        );
        assert_eq!(ws.active_tool(first), None);
        assert_eq!(ws.active_tool(second), Some(SessionTool::Ports));
    });
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn moving_an_open_ports_panel_shows_the_same_connection_without_waiting_for_poll(
    app: &mut gpui::TestAppContext,
) {
    let (dir, ws, ref mut cx) = workspace(app, 1);
    let registry = ws.read_with(cx, |ws, _| ws.ports.registry.clone());
    let id = Uuid::new_v4();
    let (_server, config, [session]) =
        crate::app::test_ssh::with_options(dir.path(), "Ready", |options| {
            options.forwarding_registry = Some((registry.clone(), id));
        });
    let mut profile = Profile::ssh("Forwarding", config);
    profile.id = id;
    let tab = Workspace::in_test_window(&ws, cx, |ws, window, cx| {
        ws.config.profiles.push(profile.clone());
        let slot = ws.reserve_pane(None, None);
        ws.add_session(profile, Ok(session), slot, window, cx);
        ws.open_all_ports(window, cx);
        assert!(ws.active_ports(window).is_some());
        ws.primary.tabs[ws.primary.active].id
    });
    cx.run_until_parked();
    Workspace::in_test_window(&ws, cx, |ws, window, cx| {
        ws.move_dragged_tab(tab, None, None, window, cx);
    });
    cx.run_until_parked();
    let handle = ws.read_with(cx, |ws, _| {
        ws.detached.values().next().unwrap().state.handle
    });
    let mut detached = gpui::VisualTestContext::from_window(handle, cx);
    detached.simulate_resize(size(px(1480.), px(780.)));
    detached.run_until_parked();
    detached.update(|window, cx| {
        let ws = ws.read(cx);
        assert_eq!(ws.window_dock(window).tool(), Some(SessionTool::Ports));
        assert!(ws.active_ports(window).is_some());
        assert!(ws.window_dock(window).focus.contains_focused(window, cx));
        assert_eq!(registry.connections().len(), 1);
    });
}

#[gpui::test]
fn resizing_keeps_the_terminal_in_use_and_restores_the_docked_tool(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let wide = size(px(1480.), px(800.));
    cx.simulate_resize(wide);
    let terminal = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.open_session_tool(SessionTool::Commands, window, cx);
        ws.session_focus(window, cx)
    });
    cx.run_until_parked();
    let dock = cx.debug_bounds("session-utility").unwrap();
    cx.simulate_click(point(px(140.), px(220.)), Default::default());
    cx.run_until_parked();
    assert!(cx.update(|window, _| terminal.is_focused(window)));

    cx.simulate_resize(size(px(480.), px(620.)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("session-utility").is_none());
    assert_eq!(
        owner.read_with(cx, |ws, _| ws.primary.visible_ids().count()),
        1
    );
    assert!(cx.update(|window, _| terminal.is_focused(window)));

    cx.simulate_resize(wide);
    cx.run_until_parked();
    assert_eq!(
        cx.debug_bounds("session-utility").unwrap().size.width,
        dock.size.width
    );
    assert!(cx.update(|window, _| terminal.is_focused(window)));
}

#[gpui::test]
fn resizing_keeps_a_tool_in_use_open(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    cx.simulate_resize(size(px(1480.), px(800.)));
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.open_session_tool(SessionTool::Commands, window, cx);
    });
    cx.run_until_parked();
    cx.simulate_resize(size(px(480.), px(620.)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("session-utility").is_some());
    cx.update(|window, cx| {
        assert!(
            owner
                .read(cx)
                .window_dock(window)
                .focus
                .contains_focused(window, cx)
        );
    });
}

#[gpui::test]
fn temporary_tool_overlay_never_hides_a_returning_session(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    cx.simulate_resize(size(px(480.), px(620.)));
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.open_session_tool(SessionTool::Commands, window, cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("session-utility").is_some());
    owner.update_in(cx, |ws, window, cx| {
        ws.open_profile(
            Profile::local("other", LocalConfig::default()),
            None,
            window,
            cx,
        );
    });
    cx.run_until_parked();
    press_ctrl_tab(cx);
    cx.update(|window, cx| {
        let ws = owner.read(cx);
        assert!(!ws.primary.ui.root.contains(&ws.primary.dock.focus, window));
        assert!(!ws.primary.dock.overlay);
        assert!(
            ws.panes[&ws.primary.focused()]
                .focus_handle(cx)
                .is_focused(window)
        );
    });
}

#[gpui::test]
fn switching_a_narrow_detached_tab_reveals_it_without_closing_main_tools(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let (local, first) = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let local = || Profile::local("local", LocalConfig::default());
        let first = ws.primary.focused();
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
        (local, first)
    });
    cx.run_until_parked();
    let (handle, first, second) = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let host = ws.tab_host_for_pane(first).unwrap();
        ws.open_profile(local(), None, window, cx);
        let second = ws.primary.focused();
        ws.move_dragged_tab(ws.primary.tabs[0].id, Some(host), None, window, cx);
        ws.open_profile(local(), None, window, cx);
        ws.open_session_tool(SessionTool::Commands, window, cx);
        (ws.detached[&host].state.handle, first, second)
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    other.update(|window, _| window.activate_window());
    other.simulate_resize(size(px(430.), px(480.)));
    other.run_until_parked();
    let button = other.debug_bounds("dock-ports").unwrap();
    other.simulate_click(button.center(), Default::default());
    other.run_until_parked();
    other.update(|window, cx| {
        let ws = owner.read(cx);
        assert_eq!(ws.active_tool(second), Some(SessionTool::Ports));
        assert!(ws.window_dock(window).overlay);
        assert_eq!(
            ws.active_tool(ws.primary.focused()),
            Some(SessionTool::Commands)
        );
    });
    press_ctrl_tab(&mut other);
    other.update(|window, cx| {
        let ws = owner.read(cx);
        assert_eq!(ws.window_focus(window), first);
        assert!(!ws.window_dock(window).overlay);
        assert_eq!(ws.window_dock(window).tool(), None);
        assert!(
            ws.panes[&first]
                .focus_handle(cx)
                .contains_focused(window, cx)
        );
        assert_eq!(
            ws.active_tool(ws.primary.focused()),
            Some(SessionTool::Commands)
        );
    });
    other.simulate_click(button.center(), Default::default());
    other.run_until_parked();
    assert!(other.update(|window, cx| owner.read(cx).window_dock(window).overlay));
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.focus_pane(second, window, cx)
    });
    other.run_until_parked();
    other.update(|window, cx| {
        let ws = owner.read(cx);
        assert_eq!(ws.window_focus(window), second);
        assert!(ws.panes[&second].focus_handle(cx).is_focused(window));
    });
    other.simulate_keystrokes("ctrl-shift-f");
    other.run_until_parked();
    assert!(
        other.debug_bounds("terminal-search-input").is_some(),
        "a cross-window jump must resume terminal input"
    );
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn rendering_a_detached_terminal_releases_its_previous_monitor_layout(
    app: &mut gpui::TestAppContext,
) {
    use rustterm::rdp::monitors::{Display, PhysicalLayout};
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
    });
    cx.run_until_parked();
    let (handle, visibility) = owner.read_with(cx, |ws, _| {
        let host = ws.detached.values().next().unwrap();
        (host.state.handle, host.state.visibility.clone())
    });
    let layout = PhysicalLayout::resolve(
        &[Display {
            id: "test-secondary".into(),
            name: "Secondary".into(),
            bounds: [1920, 0, 3840, 1080],
            primary: false,
            scale: 100,
            orientation: 0,
        }],
        &[],
    )
    .unwrap();
    visibility.set_fullscreen_layout(Some(&std::sync::Arc::new(layout)));
    assert!(visibility.has_fullscreen_layout());
    handle.update(cx, |_, window, _| window.refresh()).unwrap();
    cx.run_until_parked();
    assert!(
        !visibility.has_fullscreen_layout(),
        "detached terminal retained the RDP monitor bounds"
    );
}

fn workspace(
    app: &mut gpui::TestAppContext,
    panes: usize,
) -> (
    tempfile::TempDir,
    Entity<Workspace>,
    gpui::VisualTestContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let paths = AppPaths::discover(Some(directory.path().join("config"))).unwrap();
    let lock = ConfigLock::acquire(&paths.config).unwrap();
    app.background_executor.allow_parking();
    let (workspace, cx) = crate::app::test_window(app, |window, cx| {
        Workspace::new(
            AppConfig::default(),
            paths,
            lock,
            Startup {
                workspace: Default::default(),
                profile: Profile::local("Local", LocalConfig::default()),
                panes,
                restore: false,
                rdp_file: None,
                exit_update: Default::default(),
            },
            window,
            cx,
        )
    });
    (directory, workspace, cx)
}

#[gpui::test]
fn a_pending_file_result_follows_the_session_when_its_window_is_closed(
    app: &mut gpui::TestAppContext,
) {
    use crate::app::terminal_view::TerminalView;
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    let result = std::rc::Rc::new(std::cell::Cell::new(None));
    let destination = result.clone();
    let (reply, wait) = tokio::sync::oneshot::channel();
    let (tab, pane, main) = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let tab = ws.primary.tabs[0].id;
        let pane = ws.primary.focused();
        let main = window.window_handle().window_id();
        ws.move_dragged_tab(tab, None, None, window, cx);
        (tab, pane, main)
    });
    cx.run_until_parked();
    let (main, _pending) = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let Pane::Terminal(terminal) = &ws.panes[&pane] else {
            panic!("expected terminal")
        };
        let task = cx
            .background_executor()
            .spawn(async move { wait.await.unwrap() });
        let pending =
            TerminalView::complete_in_current_window(terminal, task, cx, move |file, window, _| {
                destination.set(Some((file, window.window_handle().window_id())));
            });
        ws.move_dragged_tab(tab, Some(main), None, window, cx);
        (main, pending)
    });
    reply.send("preview").unwrap();
    cx.run_until_parked();
    assert_eq!(result.get(), Some(("preview", main)));
}

#[gpui::test]
fn holding_a_pane_shortcut_cannot_repeat_zoom_split_or_new_tab(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    cx.simulate_resize(size(px(1760.), px(980.)));
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.split(Axis::Horizontal, window, cx);
    });
    cx.run_until_parked();
    let press = |cx: &mut gpui::VisualTestContext, key: &'static str, is_held: bool| {
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
            is_held,
            prefer_character_input: false,
        });
        cx.run_until_parked();
    };
    let layout = |cx: &mut gpui::VisualTestContext| {
        owner.read_with(cx, |ws, _| {
            (ws.primary.tabs.len(), ws.primary.visible_ids().count())
        })
    };
    assert_eq!(layout(cx), (1, 2));
    press(cx, "ctrl-shift-enter", false);
    assert_eq!(layout(cx), (1, 1));
    press(cx, "ctrl-shift-enter", true);
    assert_eq!(layout(cx), (1, 1));
    cx.simulate_keystrokes("ctrl-shift-enter");
    cx.run_until_parked();
    assert_eq!(layout(cx), (1, 2));
    for key in [
        "ctrl-shift-d",
        "ctrl-shift-e",
        "ctrl-shift-w",
        "ctrl-shift-t",
    ] {
        press(cx, key, true);
        assert_eq!(layout(cx), (1, 2), "{key}");
        assert!(!cx.cx.has_pending_prompt(), "{key}");
    }
    press(cx, "ctrl-shift-t", false);
    assert_eq!(layout(cx), (2, 1));
    press(cx, "ctrl-shift-t", true);
    assert_eq!(layout(cx), (2, 1));
}

fn right_click_active_tab(cx: &mut gpui::VisualTestContext) {
    let tab = cx.debug_bounds("active-workspace-tab").unwrap();
    cx.simulate_mouse_down(tab.center(), MouseButton::Right, Default::default());
    cx.simulate_mouse_up(tab.center(), MouseButton::Right, Default::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("workspace-popup").is_some());
}

#[gpui::test]
fn switching_panes_from_the_tab_menu_leaves_the_new_pane_uncovered(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    cx.simulate_resize(size(px(1580.), px(800.)));
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        let left = ws.primary.focused();
        ws.split(Axis::Horizontal, window, cx);
        assert_ne!(left, ws.primary.focused());
    });
    cx.run_until_parked();
    for (key, tabs) in [("ctrl-shift-j", 1), ("ctrl-shift-t", 2)] {
        let previous = owner.read_with(cx, |ws, _| ws.primary.focused());
        right_click_active_tab(cx);
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        cx.update(|window, cx| {
            let ws = owner.read(cx);
            assert_ne!(ws.primary.focused(), previous);
            assert_eq!(ws.primary.tabs.len(), tabs);
            assert!(ws.session_focus(window, cx).contains_focused(window, cx));
            assert!(ws.menu_in(window).is_none(), "{key}");
        });
        assert!(cx.debug_bounds("workspace-popup").is_none());
    }
}

#[gpui::test]
fn split_zoom_keeps_the_search_input_focused_for_shortcut_and_menu(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 1);
    cx.simulate_resize(size(px(1580.), px(800.)));
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.split(Axis::Horizontal, window, cx);
        ws.panes[&ws.primary.focused()].open_search(window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input("report");
    let search = cx.update(|window, cx| {
        let ws = owner.read(cx);
        assert_eq!(ws.primary.visible_ids().count(), 2);
        let focused = window.focused(cx).unwrap();
        assert_ne!(&focused, ws.panes[&ws.primary.focused()].focus_handle(cx));
        focused
    });
    cx.simulate_keystrokes("ctrl-shift-enter");
    cx.run_until_parked();
    assert_eq!(
        owner.read_with(cx, |ws, _| ws.primary.visible_ids().count()),
        1
    );
    assert!(cx.update(|window, _| search.is_focused(window)));
    owner.update_in(cx, |ws, window, cx| ws.toggle_menu(Menu::View, window, cx));
    cx.run_until_parked();
    let zoom = cx.debug_bounds("menu-zoom").unwrap();
    cx.simulate_click(zoom.center(), Default::default());
    cx.run_until_parked();
    assert_eq!(
        owner.read_with(cx, |ws, _| ws.primary.visible_ids().count()),
        2
    );
    assert!(cx.update(|window, _| search.is_focused(window)));

    right_click_active_tab(cx);
    cx.simulate_keystrokes("ctrl-shift-enter");
    cx.run_until_parked();
    assert_eq!(
        owner.read_with(cx, |ws, _| ws.primary.visible_ids().count()),
        1
    );
    assert!(cx.debug_bounds("workspace-popup").is_none());
    assert!(cx.update(|window, _| search.is_focused(window)));
}

#[gpui::test]
fn a_hidden_split_cannot_take_focus_or_clear_its_command_notice(app: &mut gpui::TestAppContext) {
    use crate::app::pane::{CommandCompletion, PaneEvent};
    let (_dir, owner, ref mut cx) = workspace(app, 4);
    cx.simulate_resize(size(px(1580.), px(900.)));
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let panes = ws.primary.tabs[0].layout.leaves();
        let (active, other) = (panes[2], panes[1]);
        ws.focus_pane(active, window, cx);
        ws.toggle_zoom(window, cx);
        ws.pane_event(
            &PaneEvent::CommandFinished(CommandCompletion {
                pane: other,
                run: Uuid::new_v4(),
                command: 1,
                seconds: 30,
                exit_status: Some(0),
            }),
            window,
            cx,
        );
        assert_eq!(ws.command_notices.len(), 1);
        ws.pane_event(&PaneEvent::Focused(other), window, cx);
        assert_eq!(ws.primary.visible_ids().collect::<Vec<_>>(), [active]);
        assert_eq!(ws.command_notices.len(), 1);
        ws.toggle_zoom(window, cx);
        ws.pane_event(&PaneEvent::Focused(other), window, cx);
        assert_eq!(ws.primary.focused(), other);
        assert!(ws.command_notices.is_empty());
    });
}

#[gpui::test]
fn split_zoom_follows_its_tab_until_the_focused_pane_closes(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, 4);
    cx.simulate_resize(size(px(1580.), px(900.)));
    let (panes, tab, main, other) = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let panes = ws.primary.tabs[0].layout.leaves();
        let tab = ws.primary.tabs[0].id;
        let main = window.window_handle().window_id();
        ws.focus_pane(panes[2], window, cx);
        ws.toggle_zoom(window, cx);
        assert_eq!(ws.primary.visible_ids().collect::<Vec<_>>(), [panes[2]]);
        ws.open_profile(
            Profile::local("Other", LocalConfig::default()),
            None,
            window,
            cx,
        );
        ws.split(Axis::Horizontal, window, cx);
        assert_eq!(ws.primary.visible_ids().count(), 2);
        let other = ws.primary.focused();
        assert_eq!(ws.primary.single_pane(false, true), Some(other));
        assert_eq!(ws.primary.single_pane(true, false), Some(other));
        assert_eq!(ws.primary.single_pane(false, false), None);
        ws.toggle_zoom(window, cx);
        ws.set_active(0, window, cx);
        assert_eq!(ws.primary.visible_ids().collect::<Vec<_>>(), [panes[2]]);
        ws.move_dragged_tab(tab, None, None, window, cx);
        (panes, tab, main, other)
    });
    cx.run_until_parked();
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let detached = ws.tab_host_for_pane(panes[2]).unwrap();
        assert_eq!(
            ws.detached[&detached].visible_ids().collect::<Vec<_>>(),
            [panes[2]]
        );
        assert_eq!(ws.primary.visible_ids().collect::<Vec<_>>(), [other]);
        ws.move_dragged_tab(tab, Some(main), None, window, cx);
        assert_eq!(ws.primary.visible_ids().collect::<Vec<_>>(), [panes[2]]);
        ws.remove_hosted_panes(&[panes[2]], window, cx);
        assert_eq!(
            ws.primary.visible_ids().collect::<Vec<_>>(),
            [panes[0], panes[1], panes[3]]
        );
    });
}

#[gpui::test]
fn split_title_tracks_the_focused_session_and_keeps_the_full_tooltip(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, 4);
    owner.update_in(cx, |ws, window, cx| {
        let profile = Profile::ssh("Build", Default::default());
        let panes = ws.primary.tabs[0].layout.leaves();
        for &id in &panes {
            ws.pane_profiles
                .bind(id, profile.clone(), &ws.config.profiles);
            ws.session_names.assign(id, &profile, None);
        }
        ws.session_names.set_alias(panes[3], "Logs");
        for (id, name) in [(panes[2], "Build:3"), (panes[3], "Logs")] {
            ws.focus_pane(id, window, cx);
            let tab = ws.primary.selected().unwrap();
            let tooltip = ws.tab_tooltip(tab.id, cx).unwrap();
            assert_eq!(
                tooltip.lines().next().unwrap(),
                rustterm::trf!(i18n_key::WORKSPACE_PANE_COUNT, count = 4)
            );
            let focused: Vec<_> = tooltip
                .lines()
                .filter_map(|line| line.strip_prefix("› "))
                .collect();
            assert_eq!(focused.len(), 1, "{tooltip}");
            assert!(focused[0].starts_with(name), "{tooltip}");
            assert_eq!(ws.workspace_tab_title(tab), format!("{name} +3"));
            for expected in ["Build:2", "Build:3", "Logs"] {
                assert!(tooltip.contains(expected), "{tooltip}");
            }
        }
        ws.pane_event(&crate::app::pane::PaneEvent::Focused(panes[1]), window, cx);
    });
    assert_eq!(cx.window_title().as_deref(), Some("Build:2 +3 — RustTerm"));
}

#[gpui::test]
fn moving_a_split_tab_between_windows_preserves_its_live_panes(app: &mut gpui::TestAppContext) {
    let (_directory, workspace, ref mut cx) = workspace(app, 4);
    let (tab, leaves, sessions, main) =
        Workspace::in_test_window(&workspace, cx, |ws, window, cx| {
            let initial = &ws.primary.tabs[0];
            let tab = initial.id;
            let leaves = initial.layout.leaves();
            assert_eq!(leaves.len(), 4);
            let sessions: Vec<_> = leaves
                .iter()
                .map(|id| match &ws.panes[id] {
                    Pane::Terminal(view) => view.clone(),
                    _ => panic!("expected a terminal"),
                })
                .collect();
            let main = window.window_handle().window_id();
            ws.move_dragged_tab(tab, None, None, window, cx);
            (tab, leaves, sessions, main)
        });
    cx.run_until_parked();
    Workspace::in_test_window(&workspace, cx, |ws, window, cx| {
        assert!(ws.primary.tabs.is_empty());
        let secondary = ws.tab_host_for_pane(leaves[0]).unwrap();
        assert_ne!(secondary, main);
        assert_eq!(ws.detached[&secondary].tabs[0].layout.leaves(), leaves);
        ws.move_dragged_tab(tab, Some(main), None, window, cx);
        assert!(ws.detached.is_empty());
        assert_eq!(ws.primary.tabs[0].layout.leaves(), leaves);
        for (id, previous) in leaves.iter().zip(&sessions) {
            assert!(matches!(&ws.panes[id], Pane::Terminal(current) if current == previous));
        }
    });
}

#[gpui::test]
fn detached_windows_can_merge_before_an_existing_tab_and_focus_independently(
    app: &mut gpui::TestAppContext,
) {
    let (_directory, workspace, ref mut cx) = workspace(app, 1);
    let (main, a, b, c) = Workspace::in_test_window(&workspace, cx, |ws, window, cx| {
        let main = window.window_handle().window_id();
        let a = ws.primary.tabs[0].id;
        for name in ["B", "C"] {
            ws.open_profile(
                Profile::local(name, LocalConfig::default()),
                None,
                window,
                cx,
            );
        }
        let b = ws.primary.tabs[1].id;
        let c = ws.primary.tabs[2].id;
        ws.move_dragged_tab(a, None, None, window, cx);
        ws.move_dragged_tab(b, None, None, window, cx);
        (main, a, b, c)
    });
    cx.run_until_parked();
    Workspace::in_test_window(&workspace, cx, |ws, window, cx| {
        let left = ws.host_of_tab(a).unwrap().window_id();
        let right = ws.host_of_tab(b).unwrap().window_id();
        assert_eq!(ws.detached.len(), 2);
        ws.move_dragged_tab(a, Some(right), Some(b), window, cx);
        assert!(!ws.detached.contains_key(&left));
        let host = &ws.detached[&right];
        assert_eq!(
            host.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>(),
            [a, b]
        );
        assert!(ws.tab_is_active(a));
        assert!(ws.tab_is_active(c));
        ws.move_dragged_tab(b, Some(main), Some(c), window, cx);
        assert_eq!(
            ws.primary.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>(),
            [b, c]
        );
        assert!(ws.tab_is_active(a));
        assert!(ws.tab_is_active(b));
    });
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn overflow_selects_only_tabs_in_its_own_window(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut main) =
        super::super::test_support::workspace(app, Default::default());
    let main_pane = owner.read_with(main, |ws, _| ws.primary.focused());
    let mut detached = None;
    let mut first = None;
    for i in 0..5 {
        let tab = Workspace::in_test_window(&owner, main, |ws, window, cx| {
            ws.open_profile(
                Profile::local(
                    format!("server {i}"),
                    LocalConfig {
                        shell: "/bin/true".into(),
                        ..Default::default()
                    },
                ),
                None,
                window,
                cx,
            );
            let tab = ws.primary.tabs[ws.primary.active].id;
            first.get_or_insert(ws.primary.focused());
            ws.move_dragged_tab(tab, detached, None, window, cx);
            tab
        });
        main.run_until_parked();
        detached = Some(owner.read_with(main, |ws, _| ws.host_of_tab(tab).unwrap().window_id()));
    }
    let other = owner.read_with(main, |ws, _| ws.detached[&detached.unwrap()].state.handle);
    let first_pane = first.unwrap();
    let mut other = gpui::VisualTestContext::from_window(other, main);
    other.update(|window, _| window.activate_window());
    other.simulate_resize(size(px(500.), px(460.)));
    other.run_until_parked();
    let active = other.debug_bounds("active-workspace-tab").unwrap();
    let more = other
        .debug_bounds("all-workspace-tabs")
        .expect("list hidden sessions");
    assert!(active.right() <= more.left() && more.right() <= px(500.));
    other.simulate_click(more.center(), Default::default());
    other.run_until_parked();
    let menu = other.debug_bounds("workspace-popup").unwrap();
    assert!((menu.right() - more.right()).abs() <= px(1.));
    assert!(main.debug_bounds("workspace-popup").is_none());
    other.simulate_keystrokes("home enter");
    other.run_until_parked();
    other.update(|window, cx| {
        let ws = owner.read(cx);
        assert_eq!(ws.primary.focused(), main_pane);
        assert_eq!(
            ws.host(window).selected().map(|tab| tab.focused),
            Some(first_pane)
        );
        assert!(ws.ui_for(window).menu.open.is_none());
        assert!(ws.panes[&first_pane].focus_handle(cx).is_focused(window));
    });
}
