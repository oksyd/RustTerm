use super::*;
use gpui::MouseButton;
use rustterm::config::{AppPaths, LocalConfig};
use rustterm::session::{AuthenticationChallenge, AuthenticationPrompt, AuthenticationService};

fn request_code(
    sender: &crate::app::auth_prompt::ChallengeSender,
    service: AuthenticationService,
) -> tokio::sync::oneshot::Receiver<Vec<rustterm::config::Secret>> {
    let (reply, result) = tokio::sync::oneshot::channel();
    sender
        .try_send(AuthenticationChallenge {
            service,
            host: "example.invalid".into(),
            username: "tester".into(),
            name: "Login".into(),
            prompts: vec![AuthenticationPrompt {
                label: "Code".into(),
                echo: false,
            }],
            instructions: String::new(),
            reply,
            cancelled: Default::default(),
        })
        .unwrap();
    result
}

#[gpui::test]
fn a_challenge_in_one_split_keeps_the_neighboring_session_accessible(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, cx) = workspace(app, 1);
    cx.simulate_resize(size(px(1580.), px(800.)));
    let (left, right, mut reply) = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        let left = ws.focused;
        ws.split(Axis::Horizontal, window, cx);
        let right = ws.focused;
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
        assert_eq!(ws.focused, left);
        assert!(ws.active_authentication(window, cx).is_none());
        assert!(ws.awaiting_verification(right, cx));
    });
    cx.simulate_click(point(px(950.), px(220.)), Default::default());
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        assert_eq!(ws.focused, right);
        assert!(
            ws.session_auth[&right]
                .prompt
                .read(cx)
                .owns_focus(window, cx)
        );
    });
    cx.simulate_keystrokes("ctrl-shift-j");
    cx.run_until_parked();
    assert_eq!(owner.read_with(cx, |ws, _| ws.focused), left);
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
    let (_dir, owner, cx) = workspace(app, 1);
    let pane = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.open_profile(
            Profile::local("other", LocalConfig::default()),
            None,
            window,
            cx,
        );
        ws.panes[&ws.focused].open_search(window, cx);
        ws.focused
    });
    cx.run_until_parked();
    cx.simulate_input("query");
    let search = cx.update(|window, cx| window.focused(cx).unwrap());
    let round_trip = |cx: &mut gpui::VisualTestContext| {
        cx.simulate_keystrokes("ctrl-tab");
        cx.run_until_parked();
        assert_ne!(owner.read_with(cx, |ws, _| ws.focused), pane);
        cx.simulate_keystrokes("ctrl-tab");
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.focused), pane);
    };
    round_trip(cx);
    assert!(cx.update(|window, _| search.is_focused(window)));
    owner.update_in(cx, |ws, window, cx| ws.toggle_menu(Menu::View, window, cx));
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        ws.menu_action(menus::MenuAction::NextTab, window, cx);
    });
    cx.run_until_parked();
    assert_ne!(owner.read_with(cx, |ws, _| ws.focused), pane);
    cx.simulate_keystrokes("ctrl-tab");
    cx.run_until_parked();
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
fn returning_by_keyboard_to_a_split_recalls_the_input_left_by_mouse(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, cx) = workspace(app, 1);
    cx.simulate_resize(size(px(1580.), px(760.)));
    let right = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.split(Axis::Horizontal, window, cx);
        ws.panes[&ws.focused].open_search(window, cx);
        ws.focused
    });
    cx.run_until_parked();
    let input = cx.update(|window, cx| window.focused(cx).unwrap());
    cx.simulate_click(point(px(140.), px(220.)), Default::default());
    cx.run_until_parked();
    assert_ne!(owner.read_with(cx, |ws, _| ws.focused), right);
    cx.simulate_keystrokes("ctrl-shift-j");
    cx.run_until_parked();
    assert_eq!(owner.read_with(cx, |ws, _| ws.focused), right);
    assert!(cx.update(|window, _| input.is_focused(window)));
}

#[gpui::test]
fn a_hidden_search_field_cannot_hold_keyboard_focus_after_return(app: &mut gpui::TestAppContext) {
    let (_dir, owner, cx) = workspace(app, 1);
    let first = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.panes[&ws.focused].open_search(window, cx);
        ws.focused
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
    cx.simulate_keystrokes("ctrl-tab");
    cx.run_until_parked();
    cx.update(|window, cx| {
        let ws = owner.read(cx);
        assert_eq!(ws.focused, first);
        assert!(ws.panes[&first].focus_handle(cx).is_focused(window));
    });
}

#[gpui::test]
fn search_focus_survives_detaching_switching_and_merging_a_tab(app: &mut gpui::TestAppContext) {
    let (_dir, owner, cx) = workspace(app, 1);
    let tab = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.panes[&ws.focused].open_search(window, cx);
        ws.tabs[ws.active].id
    });
    cx.run_until_parked();
    cx.simulate_input("ready");
    let search = cx.update(|window, cx| window.focused(cx).unwrap());
    let (main, other) = owner.update_in(cx, |ws, window, cx| {
        ws.move_dragged_tab(tab, None, None, window, cx);
        (ws.main_window, ws.detached.values().next().unwrap().handle)
    });
    let mut detached = gpui::VisualTestContext::from_window(other.into(), cx);
    detached.run_until_parked();
    assert!(detached.update(|window, _| search.is_focused(window)));
    owner.update_in(&mut detached, |ws, window, cx| {
        ws.open_profile(
            Profile::local("other", LocalConfig::default()),
            None,
            window,
            cx,
        );
    });
    detached.run_until_parked();
    detached.simulate_keystrokes("ctrl-tab");
    detached.run_until_parked();
    assert!(detached.update(|window, _| search.is_focused(window)));
    owner.update_in(&mut detached, |ws, window, cx| {
        ws.move_dragged_tab(tab, Some(main.window_id()), None, window, cx);
    });
    cx.run_until_parked();
    assert!(cx.update(|window, _| search.is_focused(window)));
}

#[gpui::test]
fn switching_between_two_pending_logins_keeps_each_response_in_its_tab(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, cx) = workspace(app, 1);
    let (mut first, mut second) = owner.update_in(cx, |ws, window, cx| {
        let a = ws.focused;
        ws.open_profile(
            Profile::local("other", LocalConfig::default()),
            None,
            window,
            cx,
        );
        let b = ws.focused;
        (
            request_code(&ws.start_authentication(a, cx), AuthenticationService::Ssh),
            request_code(&ws.start_authentication(b, cx), AuthenticationService::Pve),
        )
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let verify_focus = |window: &mut Window, cx: &mut gpui::App| {
        let ws = owner.read(cx);
        assert_eq!(ws.focused, ws.tabs[ws.active].focused);
        let prompt = ws.active_authentication(window, cx).expect("current login");
        assert!(
            prompt.read(cx).owns_focus(window, cx),
            "login owns keyboard focus"
        );
    };
    cx.update(verify_focus);
    cx.simulate_input("second");
    cx.simulate_keystrokes("ctrl-tab");
    cx.run_until_parked();
    assert_eq!(owner.read_with(cx, |ws, _| ws.active), 0);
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
    cx.simulate_keystrokes("ctrl-tab");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(second.try_recv().unwrap()[0].expose(), "second");
}

#[gpui::test]
fn replacing_a_transport_invalidates_the_previous_login_conversation(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, cx) = workspace(app, 1);
    let (sender, mut result) = owner.update_in(cx, |ws, _, cx| {
        let sender = ws.start_authentication(ws.focused, cx);
        let result = request_code(&sender, AuthenticationService::Ssh);
        (sender, result)
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("auth-continue").is_some());
    owner.update_in(cx, |ws, window, cx| {
        let id = ws.focused;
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
            ws.panes[&ws.focused]
                .focus_handle(cx)
                .contains_focused(window, cx)
        );
    });
}

#[gpui::test]
fn a_background_retry_does_not_refocus_its_previous_challenge(app: &mut gpui::TestAppContext) {
    let (_dir, owner, cx) = workspace(app, 1);
    let (background, foreground, sender) = owner.update_in(cx, |ws, window, cx| {
        let id = ws.focused;
        let sender = ws.start_authentication(id, cx);
        ws.open_profile(
            Profile::local("Foreground", LocalConfig::default()),
            None,
            window,
            cx,
        );
        (id, ws.focused, sender)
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
        assert_eq!(ws.focused, foreground);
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
    let (_dir, owner, cx) = workspace(app, 1);
    let (tab, pane, sender) = owner.update_in(cx, |ws, _, cx| {
        (
            ws.tabs[0].id,
            ws.focused,
            ws.start_authentication(ws.focused, cx),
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
    let handle = owner.update_in(cx, |ws, window, cx| {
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
    assert!(owner.read_with(cx, |ws, _| ws.main_ui.palette.is_open()));
    cx.simulate_keystrokes("escape");
    assert!(matches!(
        result.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    other.update(|window, _| window.activate_window());
    other.run_until_parked();
    owner.update_in(&mut other, |ws, window, cx| {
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
    owner.update_in(&mut other, |ws, window, cx| {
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
fn closing_an_empty_original_window_keeps_the_other_window_and_its_sessions(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, cx) = workspace(app, 4);
    let (host, active, panes, terminal) = owner.update_in(cx, |ws, window, cx| {
        let active = ws.focused;
        let panes = ws.tabs[0].layout.leaves();
        let Pane::Terminal(view) = &ws.panes[&active] else {
            panic!("terminal")
        };
        let terminal = view.entity_id();
        ws.move_dragged_tab(ws.tabs[0].id, None, None, window, cx);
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
    owner.update_in(&mut other, |ws, window, cx| {
        assert!(!ws.closing);
        assert_eq!(ws.window_focus(window), active);
        assert!(ws.window_state.handle == host);
        assert_eq!(
            ws.window_selection(window).0.unwrap().layout.leaves(),
            panes
        );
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
    let (_dir, owner, cx) = workspace(app, 1);
    let handle = owner.update_in(cx, |ws, window, cx| {
        let first = ws.focused;
        ws.move_dragged_tab(ws.tabs[0].id, None, None, window, cx);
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
    owner.update_in(&mut other, |ws, window, cx| {
        ws.menu_action(crate::app::workspace::menus::MenuAction::Quit, window, cx);
    });
    other.run_until_parked();
    let (title, detail) = other
        .cx
        .pending_prompt()
        .expect("both sessions are running");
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
    owner.update_in(&mut other, |ws, window, cx| {
        assert!(!ws.confirming_close);
        assert!(ws.try_finish_exit(false, window, cx));
    });
    other.run_until_parked();
    assert!(other.cx.windows().is_empty());
}

#[gpui::test]
fn closing_one_live_window_confirms_only_its_sessions_and_can_be_cancelled(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, cx) = workspace(app, 1);
    let (remaining, closing) = owner.update_in(cx, |ws, window, cx| {
        let first = ws.focused;
        ws.move_dragged_tab(ws.tabs[0].id, None, None, window, cx);
        ws.open_profile(
            Profile::local("Only here", LocalConfig::default()),
            None,
            window,
            cx,
        );
        (first, ws.focused)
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
        assert_eq!(ws.focused, remaining);
    });
}

#[gpui::test]
fn session_actions_use_the_invoking_windows_overlay_and_split(app: &mut gpui::TestAppContext) {
    use crate::app::workspace::menus::MenuAction;
    let (_dir, owner, cx) = workspace(app, 1);
    let handle = owner.update_in(cx, |ws, window, cx| {
        let first = ws.focused;
        ws.move_dragged_tab(ws.tabs[0].id, None, None, window, cx);
        ws.pane_window(first).unwrap()
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    owner.update_in(&mut other, |ws, window, cx| {
        let id = handle.window_id();
        ws.dock.overlay = true;
        ws.menu_action(MenuAction::SplitHorizontal, window, cx);
        assert!(ws.detached[&id].tabs[0].layout.is_split());
        ws.menu_action(MenuAction::Zoom, window, cx);
        assert_eq!(ws.detached[&id].zoomed, Some(ws.window_focus(window)));
        assert!(ws.zoomed.is_none());
        assert!(ws.tabs.is_empty());
        ws.dock.overlay = false;
        ws.detached.get_mut(&id).unwrap().dock.overlay = true;
        ws.menu_action(MenuAction::Zoom, window, cx);
        assert!(ws.detached[&id].zoomed.is_some());
    });
}

#[gpui::test]
fn quick_open_prefers_a_matching_tab_in_the_invoking_window(app: &mut gpui::TestAppContext) {
    let (_dir, owner, cx) = workspace(app, 1);
    let (handle, profile, matching) = owner.update_in(cx, |ws, window, cx| {
        let profile = Profile::local("repeated", LocalConfig::default());
        ws.open_profile(profile.clone(), None, window, cx);
        let matching = ws.focused;
        ws.move_dragged_tab(ws.tabs[ws.active].id, None, None, window, cx);
        ws.open_profile(profile.clone(), None, window, cx);
        (ws.pane_window(matching).unwrap(), profile, matching)
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    owner.update_in(&mut other, |ws, window, cx| {
        ws.open_profile(
            Profile::local("unrelated", LocalConfig::default()),
            None,
            window,
            cx,
        );
        assert_ne!(ws.window_focus(window), matching);
        let main = ws.focused;
        ws.open_or_focus_profile(profile, window, cx);
        assert_eq!(ws.window_focus(window), matching);
        assert_eq!(ws.focused, main);
        assert_eq!(ws.panes.len(), 4);
    });
}

#[gpui::test]
fn detached_lock_shortcut_also_locks_a_main_window_editing_settings(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, cx) = workspace(app, 1);
    let handle = owner.update_in(cx, |ws, window, cx| {
        ws.config.app_lock.password_hash = Some(rustterm::app_lock::create("test lock").unwrap());
        let first = ws.focused;
        ws.move_dragged_tab(ws.tabs[0].id, None, None, window, cx);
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
    let (_dir, owner, cx) = workspace(app, 1);
    let (handle, first, second) = owner.update_in(cx, |ws, window, cx| {
        let first = ws.focused;
        ws.move_dragged_tab(ws.tabs[0].id, None, None, window, cx);
        let host = ws.tab_host_for_pane(first).unwrap();
        ws.open_profile(
            Profile::local("two", LocalConfig::default()),
            None,
            window,
            cx,
        );
        let second = ws.focused;
        ws.move_dragged_tab(ws.tabs[0].id, Some(host), None, window, cx);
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
    owner.update_in(cx, |ws, window, cx| ws.focus_pane(first, window, cx));
    other.run_until_parked();
    other.update(|window, cx| {
        let ws = owner.read(cx);
        assert!(ws.ui_for(window).palette.is_open());
        assert_eq!(ws.window_focus(window), second);
        assert!(query.is_focused(window));
    });
    other.simulate_keystrokes("escape");
    other.run_until_parked();
    owner.update_in(cx, |ws, window, cx| ws.focus_pane(first, window, cx));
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
    let (_dir, owner, cx) = workspace(app, 1);
    let (handle, tab) = owner.update_in(cx, |ws, window, cx| {
        let first = ws.focused;
        ws.move_dragged_tab(ws.tabs[0].id, None, None, window, cx);
        let host = ws.tab_host_for_pane(first).unwrap();
        ws.open_profile(
            Profile::local("two", LocalConfig::default()),
            None,
            window,
            cx,
        );
        let tab = ws.tabs[0].id;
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
        assert!(!ws.tabs[0].pinned);
        assert!(ws.modal_in(window).is_some());
        assert!(ws.menu_in(window).is_none());
    });
}

#[gpui::test]
fn moving_tabs_between_two_detached_windows_ignores_an_unrelated_main_dialog(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, cx) = workspace(app, 1);
    owner.update_in(cx, |ws, window, cx| {
        let first = ws.tabs[0].id;
        ws.move_dragged_tab(first, None, None, window, cx);
        ws.open_profile(
            Profile::local("two", LocalConfig::default()),
            None,
            window,
            cx,
        );
        let second = ws.tabs[0].id;
        ws.move_dragged_tab(second, None, None, window, cx);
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
        ws.move_dragged_tab(first, Some(ws.main_window.window_id()), None, window, cx);
        assert_eq!(ws.detached[&destination].tabs.len(), 2);
        assert!(ws.modal_in(window).is_some());
    });
}

#[gpui::test]
fn main_settings_do_not_block_switching_detached_tabs(app: &mut gpui::TestAppContext) {
    let (_dir, owner, cx) = workspace(app, 1);
    let (handle, first) = owner.update_in(cx, |ws, window, cx| {
        let first = ws.focused;
        ws.move_dragged_tab(ws.tabs[0].id, None, None, window, cx);
        let host = ws.tab_host_for_pane(first).unwrap();
        ws.open_profile(
            Profile::local("two", LocalConfig::default()),
            None,
            window,
            cx,
        );
        ws.move_dragged_tab(ws.tabs[0].id, Some(host), None, window, cx);
        ws.open_profile(
            Profile::local("main", LocalConfig::default()),
            None,
            window,
            cx,
        );
        ws.open_settings(crate::app::forms::SettingsSection::General, window, cx);
        assert!(ws.modal_in(window).is_some());
        (ws.detached[&host].handle.into(), first)
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    other.update(|window, _| window.activate_window());
    other.run_until_parked();
    other.update(|window, cx| assert_ne!(owner.read(cx).window_focus(window), first));
    other.simulate_keystrokes("ctrl-tab");
    other.run_until_parked();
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
    let (_dir, owner, cx) = workspace(app, 1);
    let handle = owner.update_in(cx, |ws, window, cx| {
        let first = ws.focused;
        ws.move_dragged_tab(ws.tabs[0].id, None, None, window, cx);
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
    owner.update_in(&mut other, |ws, window, cx| {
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
    owner.update_in(cx, |ws, _, _| ws.modal_saving = true);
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
    let (_dir, owner, cx) = workspace(app, 1);
    let (handle, first) = owner.update_in(cx, |ws, window, cx| {
        let first = ws.focused;
        ws.move_dragged_tab(ws.tabs[0].id, None, None, window, cx);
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
    owner.update_in(cx, |ws, window, cx| {
        assert!(window.is_window_active());
        ws.toggle_menu(Menu::View, window, cx);
    });
    cx.run_until_parked();
    cx.update(|window, cx| assert_eq!(owner.read(cx).menu_in(window), Some(Menu::View)));
    owner.update_in(&mut other, |ws, window, cx| {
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
fn shrinking_a_detached_split_shows_a_pane_switcher_and_preserves_the_tree(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, main) = workspace(app, 4);
    let (handle, panes) = owner.update_in(main, |ws, window, cx| {
        let panes = ws.tabs[0].layout.leaves();
        ws.move_dragged_tab(ws.tabs[0].id, None, None, window, cx);
        (ws.pane_window(panes[0]).unwrap(), panes)
    });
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
    let (_dir, owner, cx) = workspace(app, 1);
    let (id, host) = owner.update_in(cx, |ws, window, cx| {
        let id = ws.focused;
        ws.move_dragged_tab(ws.tabs[0].id, None, None, window, cx);
        (id, ws.pane_window(id).unwrap())
    });
    let mut other = gpui::VisualTestContext::from_window(host, cx);
    other.simulate_resize(size(px(1110.), px(760.)));
    owner.update_in(&mut other, |ws, window, cx| {
        window.activate_window();
        ws.open_session_tool(SessionTool::Commands, window, cx);
    });
    other.run_until_parked();
    let dock = other.debug_bounds("session-utility").unwrap();
    let start = point(dock.left() - px(2.), dock.center().y);
    let end = point(px(364.), start.y);
    other.simulate_mouse_down(start, MouseButton::Left, Default::default());
    other.simulate_mouse_move(end, MouseButton::Left, Default::default());
    other.simulate_mouse_up(end, MouseButton::Left, Default::default());
    other.run_until_parked();
    owner.update_in(&mut other, |ws, window, cx| {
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
        assert_eq!(saved.windows[0].panels, Some(ws.main_ui.panels));
        assert!(saved.windows[1].panels.unwrap().files_width > 650.);
        assert!(ws.main_ui.panels.files_width < 650.);
    });
}

#[gpui::test]
fn detached_tools_open_in_place_without_disturbing_the_main_window(app: &mut gpui::TestAppContext) {
    use crate::app::pane::PaneEvent;
    let (_directory, owner, cx) = workspace(app, 1);
    let (id, terminal, host) = owner.update_in(cx, |ws, window, cx| {
        let tab = ws.tabs[0].id;
        let id = ws.tabs[0].focused;
        let Pane::Terminal(terminal) = &ws.panes[&id] else {
            panic!("expected a local terminal");
        };
        let terminal = terminal.clone();
        ws.move_dragged_tab(tab, None, None, window, cx);
        (id, terminal, ws.pane_window(id).unwrap())
    });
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
        cx.read(|cx| owner.read(cx).detached[&host.window_id()].handle.into()),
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
    other.simulate_keystrokes("escape");
    other.run_until_parked();
    other.update(|window, cx| {
        let ws = owner.read(cx);
        assert_eq!(ws.active_tool(id), None);
        assert!(ws.panes[&id].focus_handle(cx).contains_focused(window, cx));
    });
    assert!(other.debug_bounds("detached-content").unwrap().right() >= dock.right());
    assert!(cx.read(|cx| owner.read(cx).pane_window(id) == Some(host)));

    // A jump from another window may focus a tool after selecting the session.
    owner.update_in(cx, |ws, window, cx| {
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
    let (_directory, owner, cx) = workspace(app, 1);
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
    let handle = owner.update_in(cx, |ws, window, cx| {
        ws.config.profiles = vec![gateway.clone(), desktop.clone()];
        ws.move_dragged_tab(ws.tabs[0].id, None, None, window, cx);
        ws.detached.values().next().unwrap().handle
    });
    let mut other = gpui::VisualTestContext::from_window(handle.into(), cx);
    owner.update_in(&mut other, |ws, window, cx| {
        ws.open_or_focus_profile(desktop.clone(), window, cx);
        assert!(matches!(ws.modal_in(window), Some(Modal::Auth { .. })));
    });
    owner.update_in(cx, |ws, window, cx| {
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
    let (_directory, owner, cx) = workspace(app, 1);
    let handle = owner.update_in(cx, |ws, window, cx| {
        ws.move_dragged_tab(ws.tabs[0].id, None, None, window, cx);
        ws.detached.values().next().unwrap().handle
    });
    let mut other = gpui::VisualTestContext::from_window(handle.into(), cx);
    owner.update_in(&mut other, |ws, window, cx| {
        window.activate_window();
        ws.open_or_focus_profile(desktop.clone(), window, cx);
    });
    other.run_until_parked();
    assert!(other.debug_bounds("connection-auth-dialog").is_some());
    assert!(cx.debug_bounds("connection-auth-dialog").is_none());
    owner.update_in(cx, |ws, window, cx| {
        ws.open_or_focus_profile(desktop.clone(), window, cx);
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("connection-auth-dialog").is_none(),
        "opening the same desktop must return to the existing authentication form"
    );
    assert!(other.debug_bounds("connection-auth-dialog").is_some());
    other.simulate_input("example");
    other.simulate_keystrokes("enter");
    other.run_until_parked();
    owner.update_in(&mut other, |ws, window, cx| {
        let pane = ws.window_focus(window);
        assert_eq!(ws.pane_profiles.get(&pane).unwrap().id, desktop.id);
        assert_eq!(ws.detached[&handle.window_id()].tabs.len(), 2);
        assert!(ws.tabs.is_empty());
        ws.pane_event(&crate::app::pane::PaneEvent::Reconnect(pane), window, cx);
    });
    other.run_until_parked();
    assert!(other.debug_bounds("connection-auth-dialog").is_some());
    assert!(cx.debug_bounds("connection-auth-dialog").is_none());
    other.simulate_keystrokes("escape");
    other.run_until_parked();
    owner.update_in(&mut other, |ws, window, cx| {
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
        assert!(ws.tabs.is_empty());
    });
}

#[gpui::test]
fn dock_selection_and_input_follow_the_session_but_width_stays_with_the_window(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, cx) = workspace(app, 1);
    cx.simulate_resize(size(px(1480.), px(800.)));
    let first = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.open_session_tool(SessionTool::Commands, window, cx);
        ws.focused
    });
    cx.run_until_parked();
    let commands = cx.update(|window, cx| window.focused(cx).unwrap());
    let initial = cx.debug_bounds("session-utility").unwrap();
    let second = owner.update_in(cx, |ws, window, cx| {
        ws.open_profile(
            Profile::local("other", LocalConfig::default()),
            None,
            window,
            cx,
        );
        ws.focused
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let ws = owner.read(cx);
        assert_ne!(second, first);
        assert_eq!(ws.active_tool(second), None);
        assert!(!ws.main_ui.root.contains(&ws.dock.focus, window));
    });
    owner.update_in(cx, |ws, window, cx| {
        ws.open_session_tool(SessionTool::Ports, window, cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-tab");
    cx.run_until_parked();
    assert_eq!(
        cx.debug_bounds("session-utility").unwrap().size.width,
        initial.size.width
    );
    assert!(cx.update(|window, _| commands.is_focused(window)));
    let detached = owner.update_in(cx, |ws, window, cx| {
        assert_eq!(ws.active_tool(first), Some(SessionTool::Commands));
        assert_eq!(ws.active_tool(second), None);
        ws.move_dragged_tab(ws.tabs[ws.active].id, None, None, window, cx);
        ws.detached.values().next().unwrap().handle
    });
    let mut other = gpui::VisualTestContext::from_window(detached.into(), cx);
    other.simulate_resize(size(px(1380.), px(800.)));
    other.run_until_parked();
    other.update(|window, cx| {
        let ws = owner.read(cx);
        assert_eq!(ws.active_tool(first), Some(SessionTool::Commands));
        assert_eq!(ws.active_tool(second), Some(SessionTool::Ports));
        assert!(commands.is_focused(window));
    });
    other.simulate_keystrokes("escape");
    other.run_until_parked();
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
    let (dir, ws, cx) = workspace(app, 1);
    let registry = ws.read_with(cx, |ws, _| ws.ports.registry.clone());
    let id = Uuid::new_v4();
    let (_server, config, [session]) =
        crate::app::test_ssh::with_options(dir.path(), "Ready", |options| {
            options.forwarding_registry = Some((registry.clone(), id));
        });
    let mut profile = Profile::ssh("Forwarding", config);
    profile.id = id;
    let tab = ws.update_in(cx, |ws, window, cx| {
        ws.config.profiles.push(profile.clone());
        let slot = ws.reserve_pane(None, None);
        ws.add_session(profile, Ok(session), slot, window, cx);
        ws.open_all_ports(window, cx);
        assert!(ws.active_ports(window).is_some());
        ws.tabs[ws.active].id
    });
    cx.run_until_parked();
    let handle = ws.update_in(cx, |ws, window, cx| {
        ws.move_dragged_tab(tab, None, None, window, cx);
        ws.detached.values().next().unwrap().handle
    });
    let mut detached = gpui::VisualTestContext::from_window(handle.into(), cx);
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
fn temporary_tool_overlay_never_hides_a_returning_session(app: &mut gpui::TestAppContext) {
    let (_dir, owner, cx) = workspace(app, 1);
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
    cx.simulate_keystrokes("ctrl-tab");
    cx.run_until_parked();
    cx.update(|window, cx| {
        let ws = owner.read(cx);
        assert!(!ws.main_ui.root.contains(&ws.dock.focus, window));
        assert!(!ws.dock.overlay);
        assert!(ws.panes[&ws.focused].focus_handle(cx).is_focused(window));
    });
}

#[gpui::test]
fn switching_a_narrow_detached_tab_reveals_it_without_closing_main_tools(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, cx) = workspace(app, 1);
    let (handle, first, second) = owner.update_in(cx, |ws, window, cx| {
        let local = || Profile::local("local", LocalConfig::default());
        let first = ws.focused;
        ws.move_dragged_tab(ws.tabs[0].id, None, None, window, cx);
        let host = ws.tab_host_for_pane(first).unwrap();
        ws.open_profile(local(), None, window, cx);
        let second = ws.focused;
        ws.move_dragged_tab(ws.tabs[0].id, Some(host), None, window, cx);
        ws.open_profile(local(), None, window, cx);
        ws.open_session_tool(SessionTool::Commands, window, cx);
        (ws.detached[&host].handle.into(), first, second)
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
        assert_eq!(ws.active_tool(ws.focused), Some(SessionTool::Commands));
    });
    other.simulate_keystrokes("ctrl-tab");
    other.run_until_parked();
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
        assert_eq!(ws.active_tool(ws.focused), Some(SessionTool::Commands));
    });
    other.simulate_click(button.center(), Default::default());
    other.run_until_parked();
    assert!(other.update(|window, cx| owner.read(cx).window_dock(window).overlay));
    owner.update_in(cx, |ws, window, cx| ws.focus_pane(second, window, cx));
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
    let (_dir, owner, cx) = workspace(app, 1);
    let (handle, visibility) = owner.update_in(cx, |ws, window, cx| {
        ws.move_dragged_tab(ws.tabs[0].id, None, None, window, cx);
        let host = ws.detached.values().next().unwrap();
        (host.handle, host.state.visibility.clone())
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
    &mut gpui::VisualTestContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let paths = AppPaths::discover(Some(directory.path().join("config"))).unwrap();
    let lock = ConfigLock::acquire(&paths.config).unwrap();
    let (workspace, cx) = app.add_window_view(|window, cx| {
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
    let (_dir, owner, cx) = workspace(app, 1);
    let result = std::rc::Rc::new(std::cell::Cell::new(None));
    let destination = result.clone();
    let (reply, wait) = tokio::sync::oneshot::channel();
    let (main, _pending) = owner.update_in(cx, |ws, window, cx| {
        let tab = ws.tabs[0].id;
        let pane = ws.focused;
        let main = window.window_handle().window_id();
        ws.move_dragged_tab(tab, None, None, window, cx);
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
fn moving_a_split_tab_between_windows_preserves_its_live_panes(app: &mut gpui::TestAppContext) {
    let (_directory, workspace, cx) = workspace(app, 4);
    workspace.update_in(cx, |ws, window, cx| {
        let initial = &ws.tabs[0];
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
        assert!(ws.tabs.is_empty());
        let secondary = ws.tab_host_for_pane(leaves[0]).unwrap();
        assert_ne!(secondary, main);
        assert_eq!(ws.detached[&secondary].tabs[0].layout.leaves(), leaves);
        ws.move_dragged_tab(tab, Some(main), None, window, cx);
        assert!(ws.detached.is_empty());
        assert_eq!(ws.tabs[0].layout.leaves(), leaves);
        for (id, previous) in leaves.iter().zip(&sessions) {
            assert!(matches!(&ws.panes[id], Pane::Terminal(current) if current == previous));
        }
    });
}

#[gpui::test]
fn detached_windows_can_merge_before_an_existing_tab_and_focus_independently(
    app: &mut gpui::TestAppContext,
) {
    let (_directory, workspace, cx) = workspace(app, 1);
    workspace.update_in(cx, |ws, window, cx| {
        let main = window.window_handle().window_id();
        let a = ws.tabs[0].id;
        for name in ["B", "C"] {
            ws.open_profile(
                Profile::local(name, LocalConfig::default()),
                None,
                window,
                cx,
            );
        }
        let b = ws.tabs[1].id;
        let c = ws.tabs[2].id;
        ws.move_dragged_tab(a, None, None, window, cx);
        ws.move_dragged_tab(b, None, None, window, cx);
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
        assert_eq!(ws.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>(), [b, c]);
        assert!(ws.tab_is_active(a));
        assert!(ws.tab_is_active(b));
    });
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn overflow_selects_only_tabs_in_its_own_window(app: &mut gpui::TestAppContext) {
    let (_dir, owner, main) = super::super::test_support::workspace(app, Default::default());
    let (other, first_pane, main_pane) = owner.update_in(main, |ws, window, cx| {
        let main_pane = ws.focused;
        let mut detached = None;
        let mut first = None;
        for i in 0..5 {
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
            let tab = ws.tabs[ws.active].id;
            first.get_or_insert(ws.focused);
            ws.move_dragged_tab(tab, detached, None, window, cx);
            detached = Some(ws.host_of_tab(tab).unwrap().window_id());
        }
        (
            ws.detached[&detached.unwrap()].handle.into(),
            first.unwrap(),
            main_pane,
        )
    });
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
        assert_eq!(ws.focused, main_pane);
        assert_eq!(
            ws.detached_active_pane(window.window_handle().window_id()),
            Some(first_pane)
        );
        assert!(ws.ui_for(window).menu.open.is_none());
        assert!(ws.panes[&first_pane].focus_handle(cx).is_focused(window));
    });
}
