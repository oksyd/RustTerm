use super::*;
use rustterm::config::Group;

fn split_first_pair(state: &mut rustterm::config::WorkspaceState) {
    state.snapshot.windows[0].tabs.truncate(1);
    state.snapshot.windows[0].tabs[0].layout = SavedLayout::Split {
        vertical: false,
        ratio: 0.5,
        first: Box::new(SavedLayout::Pane { index: 0 }),
        second: Box::new(SavedLayout::Pane { index: 1 }),
    };
}

#[gpui::test]
fn background_tab_close_keeps_typing_in_the_connection_filter(app: &mut gpui::TestAppContext) {
    let (mut config, state) = startup_layout(
        &[
            Profile::local("Local", LocalConfig::default()),
            Profile::ssh("build", Default::default()),
        ],
        0,
    );
    config.settings.sidebar_visible = true;
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    cx.simulate_resize(gpui::size(gpui::px(1480.), gpui::px(780.)));
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        window.activate_window();
        ws.cancel_workspace_recovery(window, cx);
    });
    cx.run_until_parked();
    let close = cx.debug_bounds("active-tab-close").unwrap().center();
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.set_active(1, window, cx);
        ws.session_filter.read(cx).focus_handle().focus(window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input("bu");
    cx.simulate_mouse_move(close, None, Default::default());
    cx.simulate_click(close, Default::default());
    cx.run_until_parked();
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        assert_eq!(ws.primary.tabs.len(), 1);
        assert_eq!(ws.primary.selected().unwrap().title, "build");
        assert!(ws.session_filter.read(cx).focus_handle().is_focused(window));
    });
    cx.simulate_input("ild");
    owner.read_with(cx, |ws, cx| {
        assert_eq!(ws.session_filter.read(cx).value(), "build");
    });
}

#[gpui::test]
fn recently_closed_preserves_ssh_numbers_and_aliases_only_for_display(
    app: &mut gpui::TestAppContext,
) {
    let profile = Profile::ssh("build", Default::default());
    let (mut config, state) = startup_layout(&[(); 4].map(|_| profile.clone()), 0);
    config.profiles.dedup_by_key(|p| p.id);
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.cancel_workspace_recovery(window, cx);
        let [second, third, fourth] = [1, 2, 3].map(|i| ws.primary.tabs[i].focused);
        ws.session_names.set_alias(fourth, "Logs");
        for id in [second, third, fourth] {
            ws.remove_hosted_panes(&[id], window, cx);
        }
        let titles = ws
            .recent_tabs(false)
            .map(|(_, title, _)| title)
            .collect::<Vec<_>>();
        assert_eq!(titles, ["Logs · SSH", "build:3 · SSH", "build:2 · SSH"]);
        let (closed, title) = ws.last_closed_tab().unwrap();
        assert_eq!(title, "Logs");
        ws.reopen_closed_tab(closed, window, cx);
        let restored = ws.primary.selected().unwrap();
        assert_eq!(restored.title, "build");
        assert_eq!(ws.workspace_tab_title(restored), "build:4");
    });
}

fn reopen_matching_tab(
    owner: &Entity<Workspace>,
    cx: &mut gpui::VisualTestContext,
    from_menu: bool,
    query: &str,
) {
    use crate::app::workspace::palette::PaletteScope;
    Workspace::in_test_window(owner, cx, |ws, window, cx| {
        if from_menu {
            ws.open_tab_menu(
                ws.primary.tabs[0].id,
                gpui::point(gpui::px(30.), gpui::px(50.)),
                window,
                cx,
            );
        } else {
            ws.toggle_palette(PaletteScope::Commands, window, cx);
        }
    });
    cx.run_until_parked();
    if from_menu {
        cx.simulate_keystrokes("end right");
        cx.run_until_parked();
    }
    cx.simulate_input(query);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
}

#[gpui::test]
fn reopening_by_exact_title_prefers_the_named_tab_over_a_newer_prefix(
    app: &mut gpui::TestAppContext,
) {
    let profiles =
        ["Build", "Build-backup"].map(|name| Profile::local(name, LocalConfig::default()));
    check_reopen_exact(app, profiles, &[], None, "build");
}

#[gpui::test]
fn recently_closed_finds_the_session_number_even_when_the_port_starts_with_it(
    app: &mut gpui::TestAppContext,
) {
    let profile = Profile::ssh(
        "Build",
        SshConfig {
            username: "deploy".into(),
            ..Default::default()
        },
    );
    for from_menu in [true, false] {
        let (mut config, state) = startup_layout(
            &[
                Profile::local("Current", Default::default()),
                profile.clone(),
                profile.clone(),
                profile.clone(),
            ],
            0,
        );
        config.profiles.dedup_by_key(|p| p.id);
        let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            ws.cancel_workspace_recovery(window, cx);
            let [second, third] = [2, 3].map(|i| ws.primary.tabs[i].focused);
            ws.session_names.set_alias(second, "Logs");
            ws.remove_hosted_panes(&[second, third], window, cx);
            assert_eq!(ws.last_closed_tab().unwrap().1, "Build:3");
        });
        reopen_matching_tab(&owner, cx, from_menu, "deploy :2");
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.tabs.len(), 3, "menu={from_menu}");
            assert_eq!(
                ws.workspace_tab_title(ws.primary.selected().unwrap()),
                "Build:2",
                "menu={from_menu}"
            );
            assert_eq!(ws.last_closed_tab().unwrap().1, "Build:3");
        });
    }
}

#[gpui::test]
fn recently_closed_prefers_the_exact_ssh_host_to_a_newer_prefix(app: &mut gpui::TestAppContext) {
    let profiles = ["192.0.2.1", "192.0.2.10"].map(|host| {
        Profile::ssh(
            "Build",
            SshConfig {
                host: host.into(),
                username: "dev".into(),
                ..Default::default()
            },
        )
    });
    check_reopen_exact(app, profiles, &[], None, "192.0.2.1");
}

#[gpui::test]
fn recently_closed_prefers_the_exact_project_when_tab_names_match(app: &mut gpui::TestAppContext) {
    let company = Group::new("Company");
    let projects = ["Production", "Preproduction"].map(|name| {
        let mut group = Group::new(name);
        group.parent = Some(company.id);
        group
    });
    let profiles = projects.each_ref().map(|project| {
        let mut profile = Profile::ssh("Gateway", Default::default());
        profile.group = Some(project.id);
        profile
    });
    let [prod, pre] = projects;
    check_reopen_exact(
        app,
        profiles,
        &[company, prod, pre],
        None,
        "production gateway",
    );
}

#[gpui::test]
fn recently_closed_accepts_a_copied_ssh_uri_and_preserves_login_case(
    app: &mut gpui::TestAppContext,
) {
    let profiles = ["Build", "build"].map(|username| {
        Profile::ssh(
            "Gateway",
            SshConfig {
                username: username.into(),
                host: "server.example".into(),
                ..Default::default()
            },
        )
    });
    check_reopen_exact(app, profiles, &[], None, "ssh://Build@SERVER.example/");
}

#[gpui::test]
fn restored_tabs_label_the_selected_databases_without_changing_the_saved_targets(
    app: &mut gpui::TestAppContext,
) {
    let profiles = [
        Profile::postgres("Reports", rustterm::config::SqlConfig::postgres()),
        Profile::redis("Cache", Default::default()),
        Profile::local("Shell", Default::default()),
    ];
    let (config, mut state) = startup_layout(&profiles, 2);
    state.snapshot.panes[0].sql_database = Some("Sales".into());
    state.snapshot.panes[1].database = Some(8);
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.cancel_workspace_recovery(window, cx);
        let sql = &ws.primary.tabs[0];
        let redis = &ws.primary.tabs[1];
        let sql_label = ws.tab_tooltip(sql.id, cx).unwrap();
        let redis_label = ws.tab_tooltip(redis.id, cx).unwrap();
        assert!(sql_label.contains(" / Sales"), "{sql_label}");
        assert!(redis_label.contains(" 8"), "{redis_label}");
        for original in &profiles[..2] {
            let saved = ws
                .config
                .profiles
                .iter()
                .find(|p| p.id == original.id)
                .unwrap();
            assert!(saved.connection.same_session_target(&original.connection));
        }
        ws.remove_hosted_panes(&[sql.focused, redis.focused], window, cx);
        let labels = ws
            .recent_tabs(true)
            .flat_map(|(_, _, lines)| lines)
            .collect::<Vec<_>>();
        assert!(labels.iter().any(|line| line.contains(" / Sales")));
        assert!(labels.iter().any(|line| line.contains(" 8")));
    });
}

#[gpui::test]
fn copied_sql_address_finds_the_selected_database_before_and_after_close(
    app: &mut gpui::TestAppContext,
) {
    check_selected_database(
        app,
        Profile::postgres("Reports", rustterm::config::SqlConfig::postgres()),
        |pane| pane.sql_database = Some("Sales".into()),
        "postgresql://postgres@127.0.0.1:5432/postgres",
        "postgresql://postgres@127.0.0.1:5432/Sales",
    );
}

#[gpui::test]
fn copied_redis_address_finds_the_selected_database_before_and_after_close(
    app: &mut gpui::TestAppContext,
) {
    check_selected_database(
        app,
        Profile::redis("Cache", Default::default()),
        |pane| pane.database = Some(11),
        "redis://127.0.0.1:6379/0",
        "redis://127.0.0.1:6379/11",
    );
}

fn check_selected_database(
    app: &mut gpui::TestAppContext,
    profile: Profile,
    select: impl FnOnce(&mut PanePosition),
    saved_address: &str,
    address: &str,
) {
    use crate::app::workspace::palette::PaletteScope;
    let name = profile.name.clone();
    let profiles = [profile, Profile::local("Shell", Default::default())];
    let (config, mut state) = startup_layout(&profiles, 1);
    select(&mut state.snapshot.panes[0]);
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    cx.simulate_resize(gpui::size(gpui::px(420.), gpui::px(460.)));
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        window.activate_window();
        ws.toggle_palette(PaletteScope::Connections, window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input(saved_address);
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("palette-empty").is_some(),
        "the saved database must not redirect to an open tab using another database"
    );
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input(address);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        assert_eq!(ws.primary.selected().unwrap().title, name);
        ws.cancel_workspace_recovery(window, cx);
        ws.set_active(1, window, cx);
    });
    cx.run_until_parked();
    let trigger = cx.debug_bounds("all-workspace-tabs").unwrap();
    cx.simulate_click(trigger.center(), Default::default());
    cx.run_until_parked();
    cx.simulate_input(address);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        assert_eq!(ws.primary.selected().unwrap().title, name);
        ws.remove_hosted_panes(&[ws.primary.tabs[0].focused], window, cx);
    });
    reopen_matching_tab(&owner, cx, false, address);
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.primary.selected().unwrap().title, name);
    });
}

#[gpui::test]
fn recently_closed_finds_the_copied_database_even_when_names_only_differ_in_case(
    app: &mut gpui::TestAppContext,
) {
    use rustterm::config::SqlConfig;
    let profiles = ["Sales", "sales"].map(|database| {
        Profile::postgres(
            "Reports",
            SqlConfig {
                host: "db.test".into(),
                database: database.into(),
                ..SqlConfig::postgres()
            },
        )
    });
    check_reopen_exact(
        app,
        profiles,
        &[],
        None,
        "postgresql://postgres@db.test:5432/Sales",
    );
}

#[gpui::test]
fn recently_closed_prefers_the_pasted_web_path_over_a_newer_tenant(app: &mut gpui::TestAppContext) {
    let profiles = ["Prod", "prod"].map(|path| {
        Profile::elasticsearch(
            "Search",
            rustterm::config::ElasticsearchConfig {
                endpoint: format!("https://search.example/{path}"),
                ..Default::default()
            },
        )
    });
    check_reopen_exact(app, profiles, &[], None, "https://SEARCH.example/Prod");
}

#[gpui::test]
fn recently_closed_respects_the_desktop_port_and_redis_tls(app: &mut gpui::TestAppContext) {
    use rustterm::config::{RdpConfig, RedisConfig};
    let desktops = [3389, 3390].map(|port| {
        Profile::rdp(
            "Desktop",
            RdpConfig {
                host: "desktop.invalid".into(),
                username: "user".into(),
                port,
                ..Default::default()
            },
        )
    });
    check_reopen_exact(app, desktops, &[], None, "rdp://user@desktop.invalid");
    let caches = [true, false].map(|tls| {
        Profile::redis(
            "Cache",
            RedisConfig {
                host: "cache.invalid".into(),
                port: 6380,
                tls,
                ..Default::default()
            },
        )
    });
    check_reopen_exact(app, caches, &[], None, "rediss://cache.invalid:6380");
}

#[gpui::test]
fn recently_closed_prefers_the_exact_directory_to_a_newer_subdirectory(
    app: &mut gpui::TestAppContext,
) {
    for other in ["/work/build/logs", "/work/Build"] {
        let profiles = ["Shell", "Shell"].map(|name| Profile::local(name, LocalConfig::default()));
        check_reopen_exact(
            app,
            profiles,
            &[],
            Some(["/work/build", other]),
            "/work/build/",
        );
    }
}

fn check_reopen_exact(
    app: &mut gpui::TestAppContext,
    [first, second]: [Profile; 2],
    groups: &[Group],
    directories: Option<[&str; 2]>,
    query: &str,
) {
    let expected = first.id;
    let profiles = [
        first,
        second,
        Profile::local("Current", LocalConfig::default()),
    ];
    for from_menu in [false, true] {
        let (mut config, mut state) = startup_layout(&profiles, 2);
        config.groups.extend_from_slice(groups);
        if let Some(paths) = directories {
            for (pane, path) in state.snapshot.panes.iter_mut().zip(paths) {
                pane.directory = Some(path.into());
            }
        }
        let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            ws.cancel_workspace_recovery(window, cx);
            let closing = [ws.primary.tabs[0].focused, ws.primary.tabs[1].focused];
            ws.remove_hosted_panes(&closing, window, cx);
            assert_eq!(ws.last_closed_tab().unwrap().1, profiles[1].name);
        });
        reopen_matching_tab(&owner, cx, from_menu, query);
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.tabs.len(), 2, "menu={from_menu}");
            assert_eq!(ws.primary.selected().unwrap().title, profiles[0].name);
            assert_eq!(ws.last_closed_tab().unwrap().1, profiles[1].name);
            assert_eq!(
                ws.pane_profiles.get(&ws.primary.focused()).unwrap().id,
                expected,
                "menu={from_menu}"
            );
        });
    }
}

#[gpui::test]
fn recently_closed_search_reopens_the_matching_host_among_equal_names(
    app: &mut gpui::TestAppContext,
) {
    use rustterm::config::SshConfig;
    let profiles = ["east.example", "west.example"].map(|host| {
        Profile::ssh(
            "Build",
            SshConfig {
                host: host.into(),
                ..Default::default()
            },
        )
    });
    let (config, state) = startup_layout(&profiles, 1);
    check_reopen_by_detail(app, config, state, "east.example", "west.example");
}

#[gpui::test]
fn recently_closed_finds_same_named_local_shells_by_directory(app: &mut gpui::TestAppContext) {
    let profiles = ["Shell", "Shell"].map(|s| Profile::local(s, LocalConfig::default()));
    let (config, mut state) = startup_layout(&profiles, 1);
    state.snapshot.panes[0].directory = Some("/work/east".into());
    state.snapshot.panes[1].directory = Some("/work/west".into());
    check_reopen_by_detail(app, config, state, "/work/east", "/work/west");
}

fn check_reopen_by_detail(
    app: &mut gpui::TestAppContext,
    config: AppConfig,
    state: rustterm::config::WorkspaceState,
    query: &str,
    other: &str,
) {
    use crate::app::workspace::palette::PaletteScope;
    let expected = state.snapshot.panes[0].profile;
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        window.activate_window();
        ws.cancel_workspace_recovery(window, cx);
        assert!(
            ws.tab_tooltip(ws.primary.tabs[0].id, cx)
                .unwrap()
                .contains(query)
        );
        let panes: Vec<_> = ws.primary.tabs.iter().map(|tab| tab.focused).collect();
        ws.remove_hosted_panes(&panes, window, cx);
        let (_, _, details) = ws.recent_tabs(false).next().unwrap();
        assert!(
            details.iter().any(|detail| detail.contains(other)),
            "{details:?}"
        );
        ws.toggle_palette(PaletteScope::Commands, window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input(query);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.primary.tabs.len(), 1);
        assert_eq!(
            ws.pane_profiles.get(&ws.primary.focused()).unwrap().id,
            expected
        );
        assert_eq!(ws.recent_tabs(false).len(), 1);
    });
}

#[gpui::test]
fn recently_closed_uses_the_split_name_shown_at_close(app: &mut gpui::TestAppContext) {
    let profiles = ["Build", "Logs"].map(|name| Profile::local(name, LocalConfig::default()));
    let (config, mut state) = startup_layout(&profiles, 0);
    split_first_pair(&mut state);
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        window.activate_window();
        ws.cancel_workspace_recovery(window, cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-shift-j");
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert_eq!(
            ws.workspace_tab_title(ws.primary.selected().unwrap()),
            "Logs +1"
        );
    });
    let close = cx.debug_bounds("active-tab-close").unwrap().center();
    cx.simulate_click(close, Default::default());
    cx.run_until_parked();
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let (id, name, details) = ws.recent_tabs(true).next().unwrap();
        assert_eq!(name, "Logs");
        assert_eq!(details.join(" ").matches("Build").count(), 1);
        ws.reopen_closed_tab(id, window, cx);
        assert_eq!(
            ws.workspace_tab_title(ws.primary.selected().unwrap()),
            "Logs +1"
        );
    });
}

#[gpui::test]
fn recently_closed_search_finds_a_split_by_its_unfocused_ssh_alias(app: &mut gpui::TestAppContext) {
    let profiles = [
        Profile::local("Local", LocalConfig::default()),
        Profile::ssh("Build", Default::default()),
        Profile::local("BuildLogs-backup", LocalConfig::default()),
        Profile::local("Current", LocalConfig::default()),
    ];
    for (from_menu, query) in [
        (true, "buildlogs"),
        (false, "buildlogs"),
        (true, "build"),
        (false, "build"),
    ] {
        let (config, mut state) = startup_layout(&profiles, 0);
        let tail = state.snapshot.windows[0].tabs.split_off(2);
        split_first_pair(&mut state);
        state.snapshot.windows[0].tabs.extend(tail);
        let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            ws.cancel_workspace_recovery(window, cx);
            let ids = ws.primary.tabs[0].layout.leaves();
            assert_eq!(ws.primary.focused(), ids[0]);
            ws.session_names.set_alias(ids[1], "BuildLogs");
            ws.remove_hosted_panes(&ids, window, cx);
            ws.remove_hosted_panes(&[ws.primary.tabs[0].focused], window, cx);
        });
        reopen_matching_tab(&owner, cx, from_menu, query);
        owner.read_with(cx, |ws, _| {
            assert_eq!(
                ws.primary.tabs.len(),
                2,
                "the alias should locate its split"
            );
            let tab = ws.primary.selected().unwrap();
            assert_eq!(tab.layout.leaves().len(), 2);
            assert_eq!(
                ws.pane_profiles.get(&tab.focused).unwrap().id,
                profiles[0].id
            );
            assert_eq!(ws.last_closed_tab().unwrap().1, profiles[2].name);
        });
    }
}

#[gpui::test]
fn reopening_a_closed_split_creates_fresh_sessions_in_the_original_layout(
    app: &mut gpui::TestAppContext,
) {
    use crate::app::workspace::palette::PaletteScope;
    let (config, mut state) = startup_layout(
        &[
            Profile::local("Left", LocalConfig::default()),
            Profile::local("Right", LocalConfig::default()),
        ],
        0,
    );
    let saved = SavedTab {
        title: "Pair".into(),
        pinned: true,
        zoomed: false,
        focused: 1,
        layout: SavedLayout::Split {
            vertical: true,
            ratio: 0.37,
            first: Box::new(SavedLayout::Pane { index: 0 }),
            second: Box::new(SavedLayout::Pane { index: 1 }),
        },
    };
    state.snapshot.windows[0].tabs = vec![saved.clone()];
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    let closed = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.cancel_workspace_recovery(window, cx);
        let ids: Vec<_> = ws.primary.tabs[0].layout.pane_ids().collect();
        ws.confirm_hosted_close(ids.clone(), window, cx);
        assert!(ws.primary.tabs.is_empty());
        assert!(ws.panes.is_empty());
        assert_eq!(ws.last_closed_tab().map(|(_, title)| title), Some("Right"));
        assert!(
            ws.recent_tabs(true)
                .next()
                .unwrap()
                .2
                .join(" ")
                .contains("Pair")
        );
        window.activate_window();
        ws.toggle_palette(PaletteScope::Commands, window, cx);
        assert!(ws.primary.ui.palette.is_open());
        ids
    });
    cx.run_until_parked();
    cx.simulate_input("pair");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        assert!(!ws.primary.ui.palette.is_open());
        assert_eq!(ws.primary.tabs.len(), 1);
        assert_eq!(ws.panes.len(), 2);
        assert!(closed.iter().all(|id| !ws.panes.contains_key(id)));
        let snapshot = ws.workspace_for_profiles(&ws.config.profiles, cx);
        assert_eq!(snapshot.windows[0].tabs, [saved]);
        assert!(ws.recovery.restoring.is_some());
    });
}

#[gpui::test]
fn reopening_uses_the_invoking_window_and_keeps_other_queued_sessions(
    app: &mut gpui::TestAppContext,
) {
    use crate::app::workspace::menus::MenuAction;
    let (config, mut state) = startup_layout(
        &[
            Profile::local("First", LocalConfig::default()),
            Profile::local("Second", LocalConfig::default()),
        ],
        0,
    );
    let tabs = state.snapshot.windows[0].tabs.split_off(1);
    state.snapshot.windows.push(rustterm::config::SavedWindow {
        tabs,
        ..Default::default()
    });
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    let (handle, closed) = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let closed = ws.primary.tabs[0].id;
        ws.remove_hosted_panes(&[ws.primary.focused()], window, cx);
        (ws.detached.values().next().unwrap().state.handle, closed)
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
        let original = ws.window_focus(window);
        ws.menu_action(MenuAction::ReopenClosedTab(closed), window, cx);
        ws.menu_action(MenuAction::ReopenClosedTab(closed), window, cx);
        assert!(ws.primary.tabs.is_empty());
        assert_eq!(ws.host(window).tabs.len(), 2);
        assert_eq!(ws.host(window).selected().unwrap().title, "First");
        assert!(ws.last_closed_tab().is_none());
        assert!(ws.advance_restore(window, cx));
        // A local shell can already be connected when advance_restore returns.
        // Only a live session counts here, never a queued placeholder.
        assert!(ws.panes[&ws.window_focus(window)].is_running(cx));
        assert!(matches!(&ws.panes[&original], Pane::Pending(view) if view.read(cx).scheduled()));
        assert!(!ws.advance_restore(window, cx));
        assert!(ws.panes[&original].is_running(cx));
    });
}

fn file_menu_at_settings(
    app: &mut gpui::TestAppContext,
) -> (
    tempfile::TempDir,
    Entity<Workspace>,
    gpui::VisualTestContext,
) {
    use crate::app::workspace::Menu;
    let profiles = ["One", "Two"].map(|name| Profile::local(name, LocalConfig::default()));
    let (config, state) = startup_layout(&profiles, 1);
    let (dir, owner, mut cx) = workspace_from(app, config, Some(state));
    cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(800.)));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    Workspace::in_test_window(&owner, &mut cx, |ws, window, cx| {
        assert!(window.is_window_active());
        ws.cancel_workspace_recovery(window, cx);
        ws.toggle_menu(Menu::File, window, cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("workspace-popup").is_some());
    cx.simulate_keystrokes("down down down down down");
    (dir, owner, cx)
}

#[gpui::test]
fn file_menu_press_does_not_follow_a_replacement_row(app: &mut gpui::TestAppContext) {
    use crate::app::workspace::{Menu, Modal, menus::MenuAction};
    let (_dir, owner, ref mut cx) = file_menu_at_settings(app);
    cx.simulate_keystrokes("down");
    let point = owner.read_with(cx, |ws, _| {
        let menu = &ws.primary.ui.menu;
        assert_eq!(menu.tracked, Some(MenuAction::Palette));
        menu.scroll.bounds_for_item(menu.index).unwrap().center() + menu.scroll.offset()
    });
    cx.simulate_mouse_down(point, gpui::MouseButton::Left, Default::default());
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.remove_hosted_panes(&[ws.primary.tabs[0].focused], window, cx);
    });
    cx.run_until_parked();
    cx.simulate_mouse_up(point, gpui::MouseButton::Left, Default::default());
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert!(
            ws.primary.ui.dialog.modal.is_none(),
            "opened Settings instead of Palette"
        );
        assert_eq!(ws.primary.ui.menu.open, Some(Menu::File));
    });
    cx.simulate_click(point, Default::default());
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert!(matches!(
            ws.primary.ui.dialog.modal,
            Some(Modal::Settings(_))
        ));
    });
}

#[gpui::test]
fn file_menu_keeps_settings_selected_when_a_background_tab_closes(app: &mut gpui::TestAppContext) {
    use crate::app::workspace::{Modal, menus::MenuAction};
    let (_dir, owner, ref mut cx) = file_menu_at_settings(app);
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        assert_eq!(ws.primary.ui.menu.tracked, Some(MenuAction::Settings));
        assert!(ws.primary.ui.menu.focus.contains_focused(window, cx));
        ws.remove_hosted_panes(&[ws.primary.tabs[0].focused], window, cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert!(matches!(
            ws.primary.ui.dialog.modal,
            Some(Modal::Settings(_))
        ));
    });
}

#[gpui::test]
fn reopen_in_the_tab_menu_cannot_switch_to_a_more_recently_closed_tab(
    app: &mut gpui::TestAppContext,
) {
    let profiles = ["One", "Two", "Three"].map(|name| Profile::local(name, LocalConfig::default()));
    let (config, state) = startup_layout(&profiles, 1);
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.cancel_workspace_recovery(window, cx);
        ws.remove_hosted_panes(&[ws.primary.tabs[0].focused], window, cx);
        ws.open_tab_menu(
            ws.primary.tabs[0].id,
            gpui::point(gpui::px(30.), gpui::px(50.)),
            window,
            cx,
        );
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("end");
    cx.run_until_parked();
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        assert!(ws.primary.ui.menu.tracked.is_some());
        assert_eq!(ws.last_closed_tab().unwrap().1, "One");
        ws.remove_hosted_panes(&[ws.primary.tabs[1].focused], window, cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.last_closed_tab().unwrap().1, "Three");
        assert_eq!(ws.primary.tabs.len(), 1);
        assert!(
            ws.primary.ui.menu.open.is_some(),
            "a stale selection must not send Enter to the terminal"
        );
    });
    cx.simulate_keystrokes("end up enter");
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.last_closed_tab().unwrap().1, "One");
        assert_eq!(ws.primary.tabs.len(), 2);
    });
}

#[gpui::test]
fn tab_menu_restores_only_the_selected_older_tab(app: &mut gpui::TestAppContext) {
    let profiles =
        ["One", "Two", "Three", "Four"].map(|name| Profile::local(name, LocalConfig::default()));
    let (config, state) = startup_layout(&profiles, 1);
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        assert!(window.is_window_active());
        ws.cancel_workspace_recovery(window, cx);
        let ids: Vec<_> = ws
            .primary
            .tabs
            .iter()
            .take(3)
            .map(|tab| tab.focused)
            .collect();
        ws.remove_hosted_panes(&ids, window, cx);
        ws.open_tab_menu(
            ws.primary.tabs[0].id,
            gpui::point(gpui::px(30.), gpui::px(50.)),
            window,
            cx,
        );
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("end right");
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert!(
            matches!(
                ws.primary.ui.menu.open,
                Some(crate::app::workspace::Menu::Child(_))
            ),
            "{:?}",
            ws.primary.ui.menu.open
        );
    });
    cx.simulate_keystrokes("left right end enter");
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert_eq!(
            ws.primary
                .tabs
                .iter()
                .map(|tab| tab.title.as_str())
                .collect::<Vec<_>>(),
            ["One", "Four"]
        );
        assert_eq!(ws.panes.len(), 2);
        assert_eq!(ws.last_closed_tab().unwrap().1, "Two");
        assert!(ws.primary.ui.menu.open.is_none());
    });
}

#[gpui::test]
fn reopening_a_batch_restores_the_active_tab_first_and_preserves_tab_order(
    app: &mut gpui::TestAppContext,
) {
    let profiles =
        ["One", "Two", "Three", "Four"].map(|name| Profile::local(name, LocalConfig::default()));
    let (config, state) = startup_layout(&profiles, 1);
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.cancel_workspace_recovery(window, cx);
        let ids: Vec<_> = ws
            .primary
            .tabs
            .iter()
            .take(3)
            .map(|tab| tab.focused)
            .collect();
        ws.remove_hosted_panes(&ids, window, cx);
        assert_eq!(ws.last_closed_tab().unwrap().1, "Two");
        for _ in 0..3 {
            let (id, _) = ws.last_closed_tab().unwrap();
            ws.reopen_closed_tab(id, window, cx);
        }
        assert_eq!(
            ws.primary
                .tabs
                .iter()
                .map(|tab| tab.title.as_str())
                .collect::<Vec<_>>(),
            ["One", "Two", "Three", "Four"]
        );
    });
}

#[gpui::test]
fn closing_one_pane_or_a_launch_command_is_not_a_reopenable_tab(app: &mut gpui::TestAppContext) {
    let (config, mut state) = startup_layout(
        &[
            Profile::local("Terminal", LocalConfig::default()),
            Profile::local(
                "Command",
                LocalConfig {
                    args: vec!["-c".into(), "exit".into()],
                    ..Default::default()
                },
            ),
        ],
        0,
    );
    split_first_pair(&mut state);
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.cancel_workspace_recovery(window, cx);
        ws.remove_hosted_panes(&[ws.primary.focused()], window, cx);
        assert!(ws.last_closed_tab().is_none());
        assert_eq!(ws.panes.len(), 1);
        ws.remove_hosted_panes(&[ws.primary.focused()], window, cx);
        assert!(ws.last_closed_tab().is_none());
        assert!(ws.panes.is_empty());
    });
}

#[gpui::test]
fn recently_closed_names_the_remaining_session_after_a_split_closes(
    app: &mut gpui::TestAppContext,
) {
    let (config, mut state) =
        startup_layout(&[Profile::ssh("Build", Default::default()), desktop()], 0);
    split_first_pair(&mut state);
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.cancel_workspace_recovery(window, cx);
        ws.remove_hosted_panes(&[ws.primary.focused()], window, cx);
        assert_eq!(
            ws.workspace_tab_title(ws.primary.selected().unwrap()),
            "Desktop"
        );
        ws.remove_hosted_panes(&[ws.primary.focused()], window, cx);
        assert_eq!(ws.recent_tabs(false).next().unwrap().1, "Desktop · RDP");
    });
}

#[gpui::test]
fn recently_closed_split_drops_the_name_of_its_removed_pane(app: &mut gpui::TestAppContext) {
    let profiles = ["Removed", "Editor", "Logs"].map(|s| Profile::local(s, LocalConfig::default()));
    let (config, mut state) = startup_layout(&profiles, 0);
    split_first_pair(&mut state);
    let tab = &mut state.snapshot.windows[0].tabs[0];
    tab.layout = SavedLayout::Split {
        vertical: true,
        ratio: 0.5,
        first: Box::new(tab.layout.clone()),
        second: Box::new(SavedLayout::Pane { index: 2 }),
    };
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.cancel_workspace_recovery(window, cx);
        ws.remove_hosted_panes(&[ws.primary.focused()], window, cx);
        let remaining = ws.primary.selected().unwrap().layout.leaves();
        assert_eq!(remaining.len(), 2);
        ws.remove_hosted_panes(&remaining, window, cx);
        let (id, caption, details) = ws.recent_tabs(true).next().unwrap();
        assert!(caption.starts_with("Editor"), "{caption}");
        assert!(details.join(" ").contains("Logs"));
        ws.reopen_closed_tab(id, window, cx);
        assert_eq!(ws.primary.selected().unwrap().title, "Editor");
    });
}

#[gpui::test]
fn deleting_one_profile_before_closing_still_allows_a_partial_reopen(
    app: &mut gpui::TestAppContext,
) {
    let (config, mut state) = startup_layout(
        &[
            Profile::local("Removed", LocalConfig::default()),
            Profile::local("Kept", LocalConfig::default()),
        ],
        0,
    );
    split_first_pair(&mut state);
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.cancel_workspace_recovery(window, cx);
        ws.config.profiles.retain(|p| p.name != "Removed");
        ws.pane_profiles.refresh(&ws.config.profiles);
        let ids: Vec<_> = ws.primary.tabs[0].layout.pane_ids().collect();
        ws.remove_hosted_panes(&ids, window, cx);
        let (closed, title) = ws.last_closed_tab().expect("partial history");
        assert_eq!(title, "Kept", "only the remaining session can be reopened");
        let (_, caption, details) = ws.recent_tabs(true).next().unwrap();
        assert!(!caption.contains("Removed") && details.iter().all(|s| !s.contains("Removed")));
        ws.reopen_closed_tab(closed, window, cx);
    });
    cx.cx
        .simulate_prompt_answer(tr(i18n_key::WORKSPACE_RESTORE_UNCHANGED));
    cx.run_until_parked();
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        assert_eq!(ws.panes.len(), 1);
        ws.remove_hosted_panes(&[ws.primary.focused()], window, cx);
        assert_eq!(ws.last_closed_tab().unwrap().1, "Kept");
    });
}

#[gpui::test]
fn a_partial_reopen_requires_consent_and_only_restores_unchanged_panes(
    app: &mut gpui::TestAppContext,
) {
    let ssh = Profile::ssh(
        "Remote",
        SshConfig {
            host: "old.example.org".into(),
            ..Default::default()
        },
    );
    let (config, mut state) = startup_layout(
        &[ssh.clone(), Profile::local("Local", LocalConfig::default())],
        0,
    );
    split_first_pair(&mut state);
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.cancel_workspace_recovery(window, cx);
        let ids: Vec<_> = ws.primary.tabs[0].layout.pane_ids().collect();
        ws.remove_hosted_panes(&ids, window, cx);
        let (closed, _) = ws.last_closed_tab().unwrap();
        let profile = ws
            .config
            .profiles
            .iter_mut()
            .find(|p| p.id == ssh.id)
            .unwrap();
        let Connection::Ssh(server) = &mut profile.connection else {
            panic!("expected SSH")
        };
        server.host = "new.example.org".into();
        ws.reopen_closed_tab(closed, window, cx);
        assert!(ws.primary.tabs.is_empty());
        assert!(ws.panes.is_empty());
        assert!(ws.recovery.restoring.is_none());
        assert_eq!(ws.last_closed_tab().unwrap().0, closed);
    });
    let (_, detail) = cx.cx.pending_prompt().expect("explicit partial restore");
    assert!(
        detail.contains("Local"),
        "identify the remaining connection"
    );
    assert!(!detail.contains("new.example.org"));
    cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_CANCEL));
    cx.run_until_parked();
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        assert!(ws.panes.is_empty());
        ws.reopen_closed_tab(ws.last_closed_tab().unwrap().0, window, cx);
    });
    // A profile can come back while another window owns the confirmation.
    // Its index was never shown, so even accepting must not launch it.
    Workspace::in_test_window(&owner, cx, |ws, _, _| {
        let saved = ws
            .config
            .profiles
            .iter_mut()
            .find(|p| p.id == ssh.id)
            .unwrap();
        saved.connection = ssh.connection.clone();
    });
    cx.cx
        .simulate_prompt_answer(tr(i18n_key::WORKSPACE_RESTORE_UNCHANGED));
    cx.run_until_parked();
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        assert!(ws.panes.is_empty());
        ws.config.profiles.retain(|p| p.id != ssh.id);
        ws.reopen_closed_tab(ws.last_closed_tab().unwrap().0, window, cx);
    });
    cx.cx
        .simulate_prompt_answer(tr(i18n_key::WORKSPACE_RESTORE_UNCHANGED));
    cx.run_until_parked();
    Workspace::in_test_window(&owner, cx, |ws, _, _| {
        assert!(ws.last_closed_tab().is_none());
        assert_eq!(ws.panes.len(), 1);
        assert!(!ws.primary.tabs[0].layout.is_split());
        assert_eq!(
            ws.pane_profiles.get(&ws.primary.focused()).unwrap().name,
            "Local"
        );
    });
}

#[gpui::test]
fn reopening_a_tab_at_the_active_index_reveals_its_ssh_group(app: &mut gpui::TestAppContext) {
    let profile = Profile::ssh("Build", Default::default());
    let (mut config, state) = startup_layout(&[(); 3].map(|_| profile.clone()), 0);
    config.profiles.dedup_by_key(|p| p.id);
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.cancel_workspace_recovery(window, cx);
        let closed = ws.primary.selected().unwrap().id;
        ws.remove_hosted_panes(&[ws.primary.focused()], window, cx);
        ws.set_active(0, window, cx);
        ws.toggle_tab_group(profile.id, window, cx);
        assert!(ws.primary.collapsed_tab_groups.contains(&profile.id));
        ws.reopen_closed_tab(closed, window, cx);
        assert_eq!(ws.primary.tabs.len(), 3);
        assert_eq!(ws.primary.active, 0);
        assert!(!ws.primary.collapsed_tab_groups.contains(&profile.id));
    });
}

#[gpui::test]
fn reopened_tail_tabs_stay_next_to_their_neighbours_after_new_tabs_open(
    app: &mut gpui::TestAppContext,
) {
    let profiles = ["One", "Two", "Three"].map(|name| Profile::ssh(name, Default::default()));
    let (config, state) = startup_layout(&profiles, 0);
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.cancel_workspace_recovery(window, cx);
        let [second, third] = [1, 2].map(|i| ws.primary.tabs[i].id);
        let closed = [1, 2].map(|i| ws.primary.tabs[i].focused);
        ws.remove_hosted_panes(&closed, window, cx);
        let slot = ws.reserve_pane(None, None);
        ws.add_session(
            Profile::ssh("New", Default::default()),
            Err(anyhow::anyhow!("offline")),
            slot,
            window,
            cx,
        );
        ws.reopen_closed_tab(second, window, cx);
        ws.reopen_closed_tab(third, window, cx);
        assert_eq!(
            ws.primary
                .tabs
                .iter()
                .map(|t| t.title.as_str())
                .collect::<Vec<_>>(),
            ["One", "Two", "Three", "New"]
        );
        assert_eq!(ws.primary.selected().unwrap().title, "Three");
    });
}

#[gpui::test]
fn reopening_an_older_tab_first_preserves_order_across_separate_closes(
    app: &mut gpui::TestAppContext,
) {
    let profiles =
        ["One", "Two", "Three", "Four"].map(|name| Profile::local(name, LocalConfig::default()));
    let (config, state) = startup_layout(&profiles, 0);
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.cancel_workspace_recovery(window, cx);
        let second = ws.primary.tabs[1].id;
        let third = ws.primary.tabs[2].id;
        for index in [2, 1] {
            ws.remove_hosted_panes(&[ws.primary.tabs[index].focused], window, cx);
        }
        ws.reopen_closed_tab(third, window, cx);
        ws.reopen_closed_tab(second, window, cx);
        assert_eq!(
            ws.primary
                .tabs
                .iter()
                .map(|tab| tab.title.as_str())
                .collect::<Vec<_>>(),
            ["One", "Two", "Three", "Four"]
        );
    });
}

fn desktop() -> Profile {
    Profile::rdp(
        "Desktop",
        rustterm::config::RdpConfig {
            host: "desktop.invalid".into(),
            username: "user".into(),
            ..Default::default()
        },
    )
}

#[gpui::test]
fn disconnected_desktop_tooltip_offers_reconnect_instead_of_switching(
    app: &mut gpui::TestAppContext,
) {
    let (mut config, state) = startup_layout(&[desktop()], 0);
    config
        .profiles
        .retain(|p| matches!(p.connection, Connection::Rdp(_)));
    config.settings.sidebar_visible = true;
    config.settings.sidebar_connection_details = true;
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    cx.simulate_resize(gpui::size(gpui::px(1450.), gpui::px(800.)));
    let hint = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
    let observed = hint.clone();
    let _observer = cx.update(|_, cx| {
        cx.observe_new::<ui::Tooltip>(move |tip, _, _| observed.borrow_mut().clone_from(&tip.0))
    });
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        window.activate_window();
        ws.cancel_workspace_recovery(window, cx);
    });
    cx.run_until_parked();
    let row = cx.debug_bounds("profile-address-0").unwrap();
    cx.simulate_mouse_move(row.center(), None, Default::default());
    cx.run_until_parked();
    cx.background_executor.advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(
        hint.borrow().lines().last(),
        Some(tr(
            i18n_key::WORKSPACE_DOUBLE_CLICK_OR_PRESS_ENTER_TO_RECONNECT
        ))
    );
    assert!(cx.debug_bounds("open-sessions-0").is_some());
}

#[gpui::test]
fn reopening_a_mixed_split_only_queues_missing_panes(app: &mut gpui::TestAppContext) {
    let desktop = desktop();
    let terminal = Profile::ssh("Shell", Default::default());
    let (mut config, mut state) =
        startup_layout(&[desktop.clone(), terminal.clone(), desktop.clone()], 0);
    config.profiles.pop();
    let existing = state.snapshot.windows[0].tabs.pop().unwrap();
    split_first_pair(&mut state);
    state.snapshot.windows[0].tabs.push(existing);
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let existing = ws.primary.tabs[1].focused;
        let ids = ws.primary.tabs[0].layout.leaves();
        ws.remove_hosted_panes(&ids, window, cx);
        ws.reopen_closed_tab(ws.last_closed_tab().unwrap().0, window, cx);
        assert!(ws.last_closed_tab().is_none());
        assert_eq!(ws.panes.len(), 2);
        assert!(ws.panes[&existing].is_connecting(cx));
        assert_eq!(ws.pane_profiles.get(&existing).unwrap().id, desktop.id);
        let reopened = ws.primary.selected().unwrap();
        assert_eq!(reopened.title, terminal.name);
        assert_eq!(
            ws.pane_profiles.get(&reopened.focused).unwrap().id,
            terminal.id
        );
        assert!(ws.panes[&reopened.focused].is_connecting(cx));
    });
}

#[gpui::test]
fn reopening_a_mixed_split_reuses_sign_in_in_another_window(app: &mut gpui::TestAppContext) {
    let desktop = desktop();
    let (config, mut state) = startup_layout(
        &[
            desktop.clone(),
            Profile::local("Shell", Default::default()),
            Profile::local("Other window", Default::default()),
        ],
        0,
    );
    let tabs = state.snapshot.windows[0].tabs.split_off(2);
    split_first_pair(&mut state);
    state.snapshot.windows.push(rustterm::config::SavedWindow {
        tabs,
        ..Default::default()
    });
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    let handle = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.cancel_workspace_recovery(window, cx);
        let ids = ws.primary.tabs[0].layout.leaves();
        ws.remove_hosted_panes(&ids, window, cx);
        ws.detached.values().next().unwrap().state.handle
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
        ws.open_or_focus_profile(desktop, window, cx);
        assert!(ws.modal_in(window).is_some());
    });
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.reopen_closed_tab(ws.last_closed_tab().unwrap().0, window, cx);
        assert_eq!(ws.panes.len(), 2);
        assert_eq!(ws.primary.selected().unwrap().title, "Shell");
        assert!(ws.modal_in(window).is_none());
        assert!(ws.last_closed_tab().is_none());
    });
    Workspace::in_test_window(&owner, &mut other, |ws, window, _| {
        assert!(ws.modal_in(window).is_some());
    });
}

#[gpui::test]
fn reopening_a_disconnected_desktop_retries_the_existing_pane(app: &mut gpui::TestAppContext) {
    let desktop = desktop();
    let (mut config, state) = startup_layout(&[desktop.clone(), desktop], 0);
    config.profiles.pop();
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.cancel_workspace_recovery(window, cx);
        let existing = ws.primary.tabs[1].focused;
        ws.remove_hosted_panes(&[ws.primary.focused()], window, cx);
        ws.reopen_closed_tab(ws.last_closed_tab().unwrap().0, window, cx);
        assert_eq!(ws.panes.len(), 1);
        assert_eq!(ws.primary.focused(), existing);
        assert!(ws.modal_in(window).is_some());
        assert!(ws.last_closed_tab().is_none());
    });
}

#[gpui::test]
fn reopening_a_split_with_duplicate_desktops_queues_one_login(app: &mut gpui::TestAppContext) {
    let desktop = desktop();
    let (mut config, mut state) = startup_layout(&[desktop.clone(), desktop], 0);
    config.profiles.pop();
    split_first_pair(&mut state);
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.cancel_workspace_recovery(window, cx);
        let ids = ws.primary.tabs[0].layout.leaves();
        ws.remove_hosted_panes(&ids, window, cx);
        ws.reopen_closed_tab(ws.last_closed_tab().unwrap().0, window, cx);
        assert_eq!(ws.panes.len(), 1);
        assert!(ws.panes[&ws.primary.focused()].is_connecting(cx));
    });
}

#[gpui::test]
fn reopening_a_redis_tab_after_switching_databases_reuses_the_existing_session(
    app: &mut gpui::TestAppContext,
) {
    let redis = Profile::redis("Cache", Default::default());
    let (mut config, mut state) = startup_layout(&[redis.clone(), redis], 0);
    config.profiles.pop();
    state.snapshot.panes[0].database = Some(8);
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let existing = ws.primary.tabs[1].focused;
        ws.remove_hosted_panes(&[ws.primary.focused()], window, cx);
        ws.reopen_closed_tab(ws.last_closed_tab().unwrap().0, window, cx);
        assert_eq!(ws.panes.len(), 1);
        assert_eq!(ws.primary.focused(), existing);
        assert!(ws.last_closed_tab().is_none());
    });
}

#[gpui::test]
fn blocked_reopen_preserves_history_and_the_existing_login_focus(app: &mut gpui::TestAppContext) {
    let desktop = desktop();
    let (config, mut state) = startup_layout(
        &[
            desktop.clone(),
            Profile::local("Terminal", Default::default()),
        ],
        0,
    );
    let tabs = state.snapshot.windows[0].tabs.split_off(1);
    state.snapshot.windows.push(rustterm::config::SavedWindow {
        tabs,
        ..Default::default()
    });
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    let (handle, closed) = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.cancel_workspace_recovery(window, cx);
        let closed = ws.primary.tabs[0].id;
        ws.remove_hosted_panes(&[ws.primary.focused()], window, cx);
        (ws.detached.values().next().unwrap().state.handle, closed)
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    let gate = Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
        ws.open_or_focus_profile(desktop, window, cx);
        ws.host_state(window).prompts.clone()
    });
    other.run_until_parked();
    let permit = gate.acquire().unwrap();
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.reopen_closed_tab(closed, window, cx);
        assert_eq!(ws.last_closed_tab(), Some((closed, "Desktop")));
        assert!(ws.primary.tabs.is_empty());
        assert!(ws.primary.ui.dialog.modal.is_none());
    });
    drop(permit);
    Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
        ws.ui_for(window).dialog.cancel.focus(window, cx);
    });
    other.run_until_parked();
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.reopen_closed_tab(closed, window, cx);
        assert!(ws.last_closed_tab().is_none());
        assert_eq!(ws.panes.len(), 1);
    });
    Workspace::in_test_window(&owner, &mut other, |ws, window, _| {
        assert!(ws.ui_for(window).dialog.cancel.is_focused(window));
    });
}
