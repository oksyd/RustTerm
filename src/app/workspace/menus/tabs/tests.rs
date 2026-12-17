use super::*;
use crate::app::layout::{Axis, PaneNode};

#[cfg(target_os = "linux")]
#[gpui::test]
fn duplicating_or_splitting_a_tab_never_opens_an_edited_destination(
    app: &mut gpui::TestAppContext,
) {
    use rustterm::config::{AppConfig, SshConfig};
    let original = Profile::ssh(
        "node",
        SshConfig {
            host: "original.example.org".into(),
            ..Default::default()
        },
    );
    let config = AppConfig {
        profiles: vec![original.clone()],
        ..Default::default()
    };
    let (_dir, owner, cx) = crate::app::workspace::test_support::workspace(app, config);
    owner.update_in(cx, |ws, window, cx| {
        ws.pane_profiles
            .bind(ws.primary.focused(), original, &ws.config.profiles);
        ws.open_tab_menu(ws.primary.tabs[0].id, Point::default(), window, cx);
        assert!(ws.tab_action_enabled(MenuAction::NewTabSession, window, cx));
        let mut config = ws.config.clone();
        let Connection::Ssh(ssh) = &mut config.profiles[0].connection else {
            panic!("expected SSH")
        };
        ssh.host = "replacement.example.org".into();
        ws.adopt_committed_config(config, true, cx);
        assert!(!ws.tab_action_enabled(MenuAction::NewTabSession, window, cx));
        ws.dismiss_menu(window, cx);
        ws.split(Axis::Horizontal, window, cx);
        assert!(ws.modal_in(window).is_none());
        assert_eq!(ws.panes.len(), 1);
        assert!(ws.notices.latest().is_some());
    });
}

fn tab(id: usize, pane: usize) -> Tab {
    Tab {
        id,
        title: "same name".into(),
        pinned: false,
        layout: PaneNode::Leaf(pane),
        focused: pane,
    }
}

#[test]
fn pinned_tabs_survive_bulk_close_but_can_be_closed_explicitly() {
    let mut tabs = vec![tab(10, 1), tab(20, 2), tab(30, 3)];
    tabs[0].pinned = true;
    tabs[2].pinned = true;
    let profiles = PaneProfiles::default();
    assert!(
        close_targets(
            Target::Tab(20),
            MenuAction::CloseOtherTabs,
            &tabs,
            &profiles
        )
        .is_empty()
    );
    assert!(
        close_targets(
            Target::Tab(20),
            MenuAction::CloseTabsToRight,
            &tabs,
            &profiles
        )
        .is_empty()
    );
    assert_eq!(
        close_targets(
            Target::Tab(10),
            MenuAction::CloseOtherTabs,
            &tabs,
            &profiles
        ),
        [2]
    );
    assert_eq!(
        close_targets(Target::Tab(10), MenuAction::CloseTab, &tabs, &profiles),
        [1]
    );
}

#[test]
fn pin_menu_matches_the_target_and_groups_never_offer_individual_pin_actions() {
    for pinned in [false, true] {
        let menu = TabMenu {
            target: Target::Tab(10),
            new_session: false,
            alias_pane: None,
            pinned,
        };
        assert_eq!(menu.items()[0].action, MenuAction::SetTabPinned(!pinned));
        let menu = TabMenu {
            target: Target::Group(Uuid::new_v4()),
            ..menu
        };
        assert!(
            !menu
                .items()
                .iter()
                .any(|item| matches!(item.action, MenuAction::SetTabPinned(_)))
        );
    }
}

#[test]
fn closing_an_ssh_group_excludes_a_pinned_session_of_the_same_connection() {
    let ssh = Profile::ssh("server", Default::default());
    let mut tabs = vec![tab(10, 1), tab(20, 2), tab(30, 3)];
    tabs[0].pinned = true;
    let profiles =
        PaneProfiles::from_entries([(1, ssh.clone()), (2, ssh.clone()), (3, ssh.clone())]);
    assert_eq!(
        close_targets(
            Target::Group(ssh.id),
            MenuAction::CloseTabGroup,
            &tabs,
            &profiles
        ),
        [2, 3]
    );
}

#[test]
fn background_target_and_its_splits_are_independent_of_active_tab_and_reordering() {
    let mut tabs = vec![tab(10, 1), tab(20, 2), tab(30, 3)];
    assert!(tabs[1].layout.split(2, 4, 100, Axis::Horizontal, 0.5));
    let profiles = PaneProfiles::default();
    let target = Target::Tab(20);
    assert_eq!(
        close_targets(target, MenuAction::CloseTab, &tabs, &profiles),
        [2, 4]
    );
    assert_eq!(
        close_targets(target, MenuAction::CloseOtherTabs, &tabs, &profiles),
        [1, 3]
    );
    assert_eq!(
        close_targets(target, MenuAction::CloseTabsToRight, &tabs, &profiles),
        [3]
    );
    tabs.swap(0, 1);
    assert_eq!(
        close_targets(target, MenuAction::CloseTab, &tabs, &profiles),
        [2, 4]
    );
    assert_eq!(
        close_targets(target, MenuAction::CloseTabsToRight, &tabs, &profiles),
        [1, 3]
    );
}

#[test]
fn stale_or_empty_targets_cannot_close_unrelated_tabs() {
    let tabs = [tab(10, 1)];
    let profiles = PaneProfiles::default();
    for action in [
        MenuAction::CloseTab,
        MenuAction::CloseOtherTabs,
        MenuAction::CloseTabsToRight,
    ] {
        assert!(close_targets(Target::Tab(999), action, &tabs, &profiles).is_empty());
    }
    for action in [MenuAction::CloseOtherTabs, MenuAction::CloseTabsToRight] {
        assert!(close_targets(Target::Tab(10), action, &tabs, &profiles).is_empty());
    }
}

#[test]
fn group_close_includes_split_panes_but_not_same_named_connections_or_mixed_tabs() {
    let ssh = Profile::ssh("same name", Default::default());
    let other = Profile::ssh("same name", Default::default());
    let mut tabs = vec![tab(10, 1), tab(20, 2), tab(30, 3), tab(40, 6)];
    assert!(tabs[1].layout.split(2, 4, 100, Axis::Horizontal, 0.5));
    assert!(tabs[3].layout.split(6, 7, 101, Axis::Vertical, 0.5));
    let profiles = PaneProfiles::from_entries([
        (1, ssh.clone()),
        (2, ssh.clone()),
        (3, other.clone()),
        (4, ssh.clone()),
        (6, ssh.clone()),
        (7, other),
    ]);
    let target = Target::Group(ssh.id);
    let selected = close_targets(target, MenuAction::CloseTabGroup, &tabs, &profiles);
    assert_eq!(selected, [1, 2, 4]);
    tabs.remove(1);
    assert!(close_targets(target, MenuAction::CloseTabGroup, &tabs, &profiles).is_empty());
    assert!(close_targets(Target::Tab(10), MenuAction::CloseTabGroup, &tabs, &profiles).is_empty());
}

#[test]
fn unsupported_sessions_omit_new_session_and_tab_close_has_no_pane_shortcut() {
    for target in [Target::Tab(10), Target::Group(Uuid::new_v4())] {
        let menu = TabMenu {
            target,
            new_session: false,
            alias_pane: None,
            pinned: false,
        };
        assert!(
            !menu
                .items()
                .iter()
                .any(|item| item.action == MenuAction::NewTabSession)
        );
        assert!(menu.items().iter().all(|item| item.shortcut.is_empty()));
        let menu = TabMenu {
            new_session: true,
            ..menu
        };
        assert_eq!(menu.items()[0].action, MenuAction::NewTabSession);
        assert!(menu.items().len() <= 5);
    }
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn a_session_alias_survives_reconnect_and_can_be_cleared_without_editing_the_profile(
    app: &mut gpui::TestAppContext,
) {
    use crate::app::workspace::test_support;
    let (dir, owner, cx) = test_support::workspace(app, Default::default());
    let (_server, config, [first, second]) = crate::app::test_ssh::sessions(dir.path());
    let profile = Profile::ssh("Build", config);
    let open = |ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>| {
        ws.open_tab_menu(
            ws.primary.tabs[ws.primary.active].id,
            Point::default(),
            window,
            cx,
        );
        let menu = ws.menu_in(window).unwrap();
        let action = menu
            .items()
            .iter()
            .find(|item| item.label == "workspace-session-alias")
            .expect("SSH session alias")
            .action;
        ws.menu_action(action, window, cx);
    };
    let pane = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.config.profiles.push(profile.clone());
        let slot = ws.reserve_pane(None, None);
        ws.add_session(profile.clone(), Ok(first), slot, window, cx);
        open(ws, window, cx);
        slot.id
    });
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        let input = ws
            .ui_for(window)
            .dialog
            .initial_input(cx)
            .expect("alias editor");
        assert!(
            input.read(cx).focus_handle().is_focused(window),
            "input focus"
        );
    });
    cx.simulate_input("日志");
    owner.update_in(cx, |ws, window, cx| {
        let input = ws.ui_for(window).dialog.initial_input(cx).unwrap();
        assert_eq!(input.read(cx).value(), "日志");
        assert!(ws.modal_submit_enabled(window, cx));
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        assert_eq!(ws.pane_display_name(pane).as_deref(), Some("日志"));
        let slot = ws.reserve_pane(Some(pane), None);
        ws.add_session(profile.clone(), Ok(second), slot, window, cx);
        assert_eq!(
            ws.workspace_tab_title(&ws.primary.tabs[ws.primary.active]),
            "日志"
        );
        assert_eq!(ws.config.profiles.last().unwrap().name, "Build");
        assert_eq!(ws.pane_profiles.get(&pane).unwrap().name, "Build");
        open(ws, window, cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Discard");
    cx.simulate_keystrokes("escape");
    owner.update_in(cx, |ws, window, cx| {
        assert_eq!(ws.pane_display_name(pane).as_deref(), Some("日志"));
        open(ws, window, cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-a backspace enter");
    cx.run_until_parked();
    owner.update_in(cx, |ws, _, _| {
        assert_eq!(ws.pane_display_name(pane).as_deref(), Some("Build"))
    });
}
