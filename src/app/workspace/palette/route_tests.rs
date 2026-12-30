use super::super::test_support::{routed_desktops, workspace};
use super::*;

#[gpui::test]
fn quick_open_navigation_reuses_live_results_and_tracks_changed_sessions(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    let profile = rustterm::config::Profile::ssh("Builder", Default::default());
    let pane = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.remove_hosted_panes(&[ws.primary.focused()], window, cx);
        for _ in 0..3 {
            let slot = ws.reserve_pane(None, None);
            ws.add_session(
                profile.clone(),
                Err(anyhow::anyhow!("offline")),
                slot,
                window,
                cx,
            );
        }
        ws.toggle_palette(PaletteScope::Connections, window, cx);
        ws.primary.focused()
    });
    cx.run_until_parked();
    cx.simulate_input("builder");
    cx.run_until_parked();
    quick_open::SESSION_RANKINGS.set(0);
    cx.simulate_keystrokes("down down up");
    cx.run_until_parked();
    owner.update_in(cx, |ws, _, cx| {
        let panel = &ws.primary.ui.palette;
        assert_eq!(panel.selected, Some(1));
        assert_eq!(panel.displayed_items.as_ref().unwrap().items.len(), 3);
        assert_eq!(quick_open::SESSION_RANKINGS.get(), 0);
        ws.session_names.set_alias(pane, "Runner");
        cx.notify();
    });
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        let visible = &ws
            .primary
            .ui
            .palette
            .displayed_items
            .as_ref()
            .unwrap()
            .items;
        assert!(visible.iter().any(|item| item.label == "Runner"));
    });
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("runner");
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        let visible = &ws
            .primary
            .ui
            .palette
            .displayed_items
            .as_ref()
            .unwrap()
            .items;
        assert_eq!(visible.len(), 1);
        assert!(matches!(visible[0].action, Action::Switch { pane: id, .. } if id == pane));
        ws.remove_hosted_panes(&[pane], window, cx);
    });
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        let panel = &ws.primary.ui.palette;
        assert!(panel.displayed_items.as_ref().unwrap().items.is_empty());
        assert!(panel.selected.is_none());
    });
}

#[test]
fn refining_a_command_or_tunnel_search_visits_only_the_matching_connections() {
    let config = routed_desktops();
    for (scope, expected) in [
        (PaletteScope::Commands, vec![1, 3]),
        (PaletteScope::TunnelUsers(config.profiles[2].id), vec![3]),
    ] {
        let mut picker = QuickOpenResults::default();
        let mut labels = Default::default();
        let mut lookup = |query: &str| {
            picker
                .items(
                    &config,
                    &mut labels,
                    &[],
                    &ConnectionQuery::new(query),
                    scope,
                    Default::default(),
                )
                .items
        };
        assert_eq!(lookup("desk").len(), expected.len());
        quick_open::PROFILES_VISITED.set(0);
        let matches = lookup("desktop");
        let indices: Vec<_> = matches
            .iter()
            .map(|item| match item.action {
                Action::Connect { index, .. } | Action::EditRoute { index, .. } => index,
                _ => panic!("expected a saved connection"),
            })
            .collect();
        assert_eq!(indices, expected);
        assert_eq!(quick_open::PROFILES_VISITED.get(), expected.len());
        assert!(lookup("desktop-x").is_empty());
        assert_eq!(lookup("desk").len(), expected.len());
    }
}

fn servers(hosts: [&str; 2]) -> AppConfig {
    use rustterm::config::{Profile, SshConfig};
    let mut config = AppConfig::default();
    config.settings.sidebar_visible = true;
    config.profiles = ["api-backup", "api"]
        .into_iter()
        .zip(hosts)
        .map(|(name, host)| {
            Profile::ssh(
                name,
                SshConfig {
                    host: host.into(),
                    username: "deploy".into(),
                    port: 22,
                    ..Default::default()
                },
            )
        })
        .collect();
    config
}

fn shared_server() -> AppConfig {
    shared_server_with_users(["devops", "ops"])
}

fn shared_server_with_users(users: [&str; 2]) -> AppConfig {
    let mut config = servers(["db.example"; 2]);
    for (profile, user) in config.profiles.iter_mut().zip(users) {
        if let Connection::Ssh(ssh) = &mut profile.connection {
            ssh.username = user.into();
        }
    }
    config
}

#[gpui::test]
fn switching_pickers_keeps_the_chosen_login_for_the_same_search(app: &mut gpui::TestAppContext) {
    for (from, to) in [
        ("ctrl-shift-p", "ctrl-shift-space"),
        ("ctrl-shift-space", "ctrl-shift-p"),
    ] {
        let mut config = servers(["backup.example", "prod.example"]);
        // Push the same login to a different row in the command palette.
        config.quick_commands.push(QuickCommand {
            id: Uuid::new_v4(),
            name: "Check API".into(),
            command: "pwd".into(),
        });
        let backup = config.profiles[0].id;
        let (_dir, owner, ref mut cx) = workspace(app, config);
        cx.update(|window, _| window.activate_window());
        cx.simulate_keystrokes(from);
        cx.simulate_input("api");
        cx.simulate_keystrokes("up");
        owner.update_in(cx, |ws, window, cx| {
            assert!(matches!(
                ws.palette_selection(window, cx),
                Some(Action::Connect { id, .. }) if id == backup
            ));
        });
        cx.simulate_keystrokes(to);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.update(|window, cx| {
            let Some(super::super::Modal::Auth { profile, .. }) = owner.read(cx).modal_in(window)
            else {
                panic!("expected the chosen SSH login")
            };
            assert_eq!(profile.id, backup, "switching to {to} changed the login");
        });
    }
}

#[gpui::test]
fn switching_pickers_does_not_replace_a_removed_login(app: &mut gpui::TestAppContext) {
    let config = servers(["backup.example", "prod.example"]);
    let backup = config.profiles[0].id;
    let (_dir, owner, ref mut cx) = workspace(app, config);
    cx.update(|window, _| window.activate_window());
    cx.simulate_keystrokes("ctrl-shift-space");
    cx.simulate_input("api");
    cx.run_until_parked();
    owner.update_in(cx, |ws, _, cx| {
        let mut config = ws.config.clone();
        config.profiles.pop();
        ws.adopt_committed_config(config, true, cx);
        cx.notify();
    });
    cx.run_until_parked();
    for (key, scope) in [
        ("ctrl-shift-p", PaletteScope::Commands),
        ("ctrl-shift-space", PaletteScope::Connections),
    ] {
        cx.simulate_keystrokes(key);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert!(
                ws.primary.ui.dialog.modal.is_none(),
                "{key} chose another login"
            );
            assert!(ws.primary.ui.palette.is_open());
            assert_eq!(ws.primary.ui.palette.scope, scope);
        });
    }
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    cx.update(|window, cx| {
        let Some(super::super::Modal::Auth { profile, .. }) = owner.read(cx).modal_in(window)
        else {
            panic!("expected a fresh choice to open the remaining login")
        };
        assert_eq!(profile.id, backup);
    });
}

#[gpui::test]
fn quick_open_keeps_manual_selection_after_equivalent_edits(app: &mut gpui::TestAppContext) {
    for (config, query, edit) in [
        (servers(["backup.example", "prod.example"]), "api", "api "),
        (
            shared_server_with_users(["Ops", "ops"]),
            "ops@db.example",
            "ops@DB.EXAMPLE",
        ),
    ] {
        let backup = config.profiles[0].id;
        let (_dir, owner, ref mut cx) = workspace(app, config);
        cx.update(|window, _| window.activate_window());
        cx.simulate_keystrokes("ctrl-shift-space");
        cx.simulate_input(query);
        cx.simulate_keystrokes("down");
        owner.update_in(cx, |ws, window, cx| {
            assert!(matches!(
                ws.palette_selection(window, cx),
                Some(Action::Connect { id, .. }) if id == backup
            ));
        });
        cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(edit.into())));
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.update(|window, cx| {
            let Some(super::super::Modal::Auth { profile, .. }) = owner.read(cx).modal_in(window)
            else {
                panic!("expected the chosen SSH login")
            };
            assert_eq!(profile.id, backup, "{edit:?} changed the login target");
        });
    }
}

#[gpui::test]
fn quick_open_cannot_connect_to_the_old_result_during_a_paste(app: &mut gpui::TestAppContext) {
    let config = servers(["prod.example", "test.example"]);
    let target = config.profiles[1].id;
    let (_dir, owner, ref mut cx) = workspace(app, config);
    cx.update(|window, _| window.activate_window());
    cx.simulate_keystrokes("ctrl-shift-space");
    cx.run_until_parked();
    cx.simulate_input("prod.example");
    cx.run_until_parked();
    let old = cx.debug_bounds("palette-name-0").unwrap().center();
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("ctrl-a ctrl-v enter");
    cx.simulate_click(old, Default::default());
    cx.simulate_keystrokes("ctrl-,");
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert!(ws.primary.ui.palette.is_open());
        assert!(ws.primary.ui.dialog.modal.is_none());
    });
    cx.update(|_, cx| copy.publish("test.example".into(), cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.update(|window, cx| {
        let Some(super::super::Modal::Auth { profile, .. }) = owner.read(cx).modal_in(window)
        else {
            panic!("the new result should open its login dialog")
        };
        assert_eq!(profile.id, target);
    });
}

#[gpui::test]
fn quick_open_retry_never_switches_from_the_chosen_host_to_the_first_result(
    app: &mut gpui::TestAppContext,
) {
    for changed in [false, true] {
        let config = servers(["backup.example", "prod.example"]);
        let backup = config.profiles[0].id;
        let (_dir, owner, ref mut cx) = workspace(app, config);
        cx.update(|window, _| window.activate_window());
        cx.simulate_keystrokes("ctrl-shift-space");
        cx.simulate_input("api");
        cx.simulate_keystrokes("down");
        owner.update_in(cx, |ws, window, cx| {
            assert!(matches!(ws.palette_selection(window, cx),
                Some(Action::Connect { id, .. }) if id == backup));
        });
        crate::app::text_input::paste_oversized_text(cx);
        owner.update_in(cx, |ws, window, cx| {
            assert!(ws.palette_selection(window, cx).is_none());
            if changed {
                let mut next = ws.config.clone();
                let Connection::Ssh(ssh) = &mut next.profiles[0].connection else {
                    panic!("expected SSH");
                };
                ssh.host = "new-backup.example".into();
                ws.adopt_committed_config(next, true, cx);
                cx.notify();
            }
        });
        cx.run_until_parked();
        cx.cx
            .write_to_clipboard(gpui::ClipboardItem::new_string("api".into()));
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            let selected = ws.palette_selection(window, cx);
            if changed {
                assert!(selected.is_none(), "the edited host needs a fresh choice");
            } else {
                assert!(
                    matches!(selected, Some(Action::Connect { id, .. }) if id == backup),
                    "retrying the same search switched hosts"
                );
            }
        });
    }
}

#[gpui::test]
fn quick_open_accepts_a_valid_retry_of_the_same_address_after_rejection(
    app: &mut gpui::TestAppContext,
) {
    let config = servers(["prod.example", "test.example"]);
    let target = config.profiles[1].id;
    let (_dir, owner, ref mut cx) = workspace(app, config);
    cx.update(|window, _| window.activate_window());
    cx.simulate_keystrokes("ctrl-shift-space");
    cx.simulate_input("test.example");
    cx.run_until_parked();
    crate::app::text_input::paste_oversized_text(cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("input-validation-error").is_some());
    assert!(owner.read_with(cx, |ws, _| ws.primary.ui.dialog.modal.is_none()));
    cx.cx
        .write_to_clipboard(gpui::ClipboardItem::new_string("test.example".into()));
    cx.simulate_keystrokes("ctrl-a ctrl-v");
    cx.run_until_parked();
    assert!(cx.debug_bounds("input-validation-error").is_none());
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.update(|window, cx| {
        let Some(super::super::Modal::Auth { profile, .. }) = owner.read(cx).modal_in(window)
        else {
            panic!("valid retry did not open the matching login")
        };
        assert_eq!(profile.id, target);
    });
}

#[gpui::test]
fn switching_to_quick_open_after_a_rejected_paste_requires_a_new_choice(
    app: &mut gpui::TestAppContext,
) {
    let config = AppConfig {
        profiles: vec![rustterm::config::Profile::rdp(
            "Reports",
            rustterm::config::RdpConfig {
                host: "reports.test".into(),
                ..Default::default()
            },
        )],
        ..Default::default()
    };
    let (_dir, owner, ref mut cx) = workspace(app, config);
    cx.update(|window, _| window.activate_window());
    cx.simulate_keystrokes("ctrl-shift-p");
    cx.run_until_parked();
    cx.simulate_input("reports");
    crate::app::text_input::paste_oversized_text(cx);
    assert!(cx.debug_bounds("input-validation-error").is_some());
    cx.simulate_keystrokes("ctrl-shift-space");
    cx.run_until_parked();
    crate::app::repeat_key(cx, "down");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("connection-auth-dialog").is_none());
    owner.read_with(cx, |ws, cx| {
        let panel = &ws.primary.ui.palette;
        assert!(panel.is_open() && panel.scope == PaletteScope::Connections);
        assert_eq!(panel.query.read(cx).value(), "reports");
        assert!(panel.query.read(cx).edit_rejected());
        assert_eq!(panel.selected, None);
    });
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("connection-auth-dialog").is_some());
}

fn search_endpoints(paths: [&str; 2]) -> AppConfig {
    use rustterm::config::{ElasticsearchAuth, ElasticsearchConfig, Profile};
    let mut config = AppConfig::default();
    config.settings.sidebar_visible = true;
    config.profiles = paths
        .map(|path| {
            Profile::elasticsearch(
                "Search",
                ElasticsearchConfig {
                    endpoint: format!("https://search.example/{path}"),
                    auth: ElasticsearchAuth::Basic,
                    username: "operator".into(),
                    ..Default::default()
                },
            )
        })
        .into();
    config
}

#[gpui::test]
fn exact_web_endpoint_beats_a_nested_path_in_quick_open_and_the_sidebar(
    app: &mut gpui::TestAppContext,
) {
    let config = search_endpoints(["prod/archive", "prod"]);
    let queries = [
        "https://search.example/prod/",
        "https://search.example/prod",
    ];
    assert_exact_destination(app, config, &queries);
}

#[gpui::test]
fn pasted_web_paths_prefer_the_correct_tenant_in_quick_open_and_the_sidebar(
    app: &mut gpui::TestAppContext,
) {
    assert_exact_destination(
        app,
        search_endpoints(["prod", "Prod"]),
        &[
            "https://SEARCH.example/Prod",
            "https://search.example:443/Prod/",
        ],
    );
}

#[gpui::test]
fn editing_only_web_path_case_updates_the_destination_even_with_a_url_as_name(
    app: &mut gpui::TestAppContext,
) {
    let mut config = search_endpoints(["prod", "Prod"]);
    config.profiles[0].name = "https://search.example/prod".into();
    let (_dir, owner, ref mut cx) = workspace(app, config);
    cx.update(|window, _| window.activate_window());
    cx.simulate_keystrokes("ctrl-shift-space");
    for (path, expected) in [("prod", 0), ("Prod", 1), ("prod", 0)] {
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input(&format!("https://search.example/{path}"));
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert!(
                matches!(
                    ws.palette_selection(window, cx),
                    Some(Action::Connect { index, .. }) if index == expected
                ),
                "{path}"
            );
        });
    }
}

#[gpui::test]
fn exact_pve_url_beats_a_longer_host_in_quick_open_and_the_sidebar(app: &mut gpui::TestAppContext) {
    use rustterm::config::{Profile, PveAuth, PveConfig};
    let mut config = AppConfig::default();
    config.settings.sidebar_visible = true;
    config.profiles = ["node.example.lab", "node.example"]
        .map(|host| {
            Profile::pve(
                "VMs",
                PveConfig {
                    endpoint: format!("https://{host}"),
                    auth: PveAuth::Password("operator@pam".into()),
                    ..Default::default()
                },
            )
        })
        .into();
    assert_exact_destination(app, config, &["https://node.example"]);
}

#[gpui::test]
fn a_desktop_account_with_spaces_beats_a_longer_login_on_the_same_host(
    app: &mut gpui::TestAppContext,
) {
    use rustterm::config::{Profile, RdpConfig};
    let mut config = AppConfig::default();
    config.settings.sidebar_visible = true;
    config.profiles = ["DevOps Admin", "Ops Admin"]
        .map(|username| {
            Profile::rdp(
                "Desk",
                RdpConfig {
                    host: "desktop.test".into(),
                    username: username.into(),
                    domain: Some("Office".into()),
                    ..Default::default()
                },
            )
        })
        .into();
    assert_exact_destination(
        app,
        config,
        &[
            "Ops Admin@desktop.test:3389",
            "Desk Ops Admin@desktop.test",
            "desktop.test:3389 Ops Admin",
            "Ops Admin",
        ],
    );
}

fn assert_exact_destination(app: &mut gpui::TestAppContext, config: AppConfig, queries: &[&str]) {
    let exact = config.profiles[1].id;
    let (_dir, owner, ref mut cx) = workspace(app, config.clone());
    cx.update(|window, _| window.activate_window());
    for &query in queries {
        cx.simulate_keystrokes("ctrl-shift-space");
        cx.simulate_input(query);
        cx.run_until_parked();
        assert!(cx.debug_bounds("palette-name-1").is_some());
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.update(|window, cx| {
            let Some(super::super::Modal::Auth { profile, .. }) = owner.read(cx).modal_in(window)
            else {
                panic!("expected a login for {query}");
            };
            assert_eq!(profile.id, exact, "{query}");
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
    }
    assert_filter_prefers_second(app, config, queries);
}

#[gpui::test]
fn exact_name_with_a_protocol_filter_beats_a_longer_name(app: &mut gpui::TestAppContext) {
    let config = servers(["prod.example", "test.example"]);
    assert_filter_prefers_second(app, config.clone(), &["SSH api", "api ssh"]);
    assert_saved_beats_active(app, config, "SSH api");
}

#[gpui::test]
fn same_name_connections_prefer_the_requested_group_over_a_suffix(app: &mut gpui::TestAppContext) {
    let mut config = servers(["prod.example", "test.example"]);
    for (profile, name) in config
        .profiles
        .iter_mut()
        .zip(["Preproduction", "Production"])
    {
        let group = rustterm::config::Group::new(name);
        profile.group = Some(group.id);
        profile.name = "Gateway".into();
        config.groups.push(group);
    }
    assert_filter_prefers_second(app, config.clone(), &["production", "production gateway"]);
    assert_saved_beats_active(app, config.clone(), "production gateway");

    let company = Group::new("Company");
    for group in &mut config.groups {
        group.parent = Some(company.id);
    }
    config.groups.push(company);
    assert_filter_prefers_second(
        app,
        config.clone(),
        &["company production", "production", "production gateway"],
    );
    assert_saved_beats_active(app, config, "production gateway");
}

#[gpui::test]
fn a_port_search_without_the_host_prefers_the_exact_port_over_an_open_session(
    app: &mut gpui::TestAppContext,
) {
    let mut config = servers(["db.example"; 2]);
    for profile in &mut config.profiles {
        profile.name = "Gateway".into();
    }
    if let Connection::Ssh(backup) = &mut config.profiles[0].connection {
        backup.port = 2222;
    }
    assert_filter_prefers_second(
        app,
        config.clone(),
        &["Gateway 22", "deploy 22", "ssh 22", ":22", "Gateway :22"],
    );
    assert_saved_beats_active(app, config.clone(), "Gateway 22");
    assert_saved_beats_active(app, config, "Gateway :22");
}

#[gpui::test]
fn a_compact_group_path_finds_the_same_destination_in_the_tree_and_quick_open(
    app: &mut gpui::TestAppContext,
) {
    let mut config = servers(["backup.example", "primary.example"]);
    for (profile, company) in config
        .profiles
        .iter_mut()
        .zip(["Preproduction", "Production"])
    {
        let company = Group::new(company);
        let mut project = Group::new("Office");
        project.parent = Some(company.id);
        profile.group = Some(project.id);
        profile.name = "Gateway".into();
        config.groups.extend([company, project]);
    }
    assert_filter_prefers_second(
        app,
        config.clone(),
        &[
            "production/office",
            "production/office ssh",
            "production/ office",
            "production /office",
        ],
    );
    for query in [
        "production/office gateway",
        "production/ office gateway",
        "production /office gateway",
    ] {
        assert_saved_beats_active(app, config.clone(), query);
    }

    let root = Group::new("Region");
    for group in &mut config.groups {
        if group.parent.is_none() {
            group.parent = Some(root.id);
        }
    }
    config.groups.push(root);
    assert_filter_prefers_second(app, config, &["region / production/office"]);
}

#[gpui::test]
fn separate_port_terms_distinguish_an_exact_target_from_an_open_backup(
    app: &mut gpui::TestAppContext,
) {
    let mut config = servers(["db.example"; 2]);
    if let Connection::Ssh(backup) = &mut config.profiles[0].connection {
        backup.port = 2222;
    }
    assert_filter_prefers_second(
        app,
        config.clone(),
        &["db.example 22", "SSH 22 db.example", "deploy@db.example 22"],
    );
    assert_saved_beats_active(app, config, "db.example 22");
}

#[test]
fn explicit_desktop_port_beats_a_matching_profile_name() {
    use rustterm::config::{Profile, RdpConfig};
    let mut config = AppConfig::default();
    for (name, port) in [("desktop.test", 33890), ("Desktop", 3389)] {
        config.profiles.push(Profile::rdp(
            name,
            RdpConfig {
                host: "desktop.test".into(),
                port,
                ..Default::default()
            },
        ));
    }
    let rows = connection_items(&config, &[], "desktop.test 3389", PaletteScope::Connections);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].label, "Desktop");
}

#[gpui::test]
fn shared_host_filter_keeps_the_complete_connection_name(app: &mut gpui::TestAppContext) {
    assert_filter_prefers_second(
        app,
        shared_server(),
        &["api db.example", "db.example:22 API"],
    );
}

#[gpui::test]
fn shared_host_quick_open_prefers_the_named_connection_to_an_open_backup(
    app: &mut gpui::TestAppContext,
) {
    assert_saved_beats_active(app, shared_server(), "api db.example");
    assert_saved_beats_active(app, servers(["db.example"; 2]), "deploy@db.example api");
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn quick_open_keeps_a_live_alias_ahead_of_a_new_login_when_adding_the_host(
    app: &mut gpui::TestAppContext,
) {
    use rustterm::config::{Profile, SshConfig};
    let (dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    let (_server, ssh, [session]) = crate::app::test_ssh::with_output(dir.path(), "Ready");
    let host = ssh.host.clone();
    let pane = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        let opened = Profile::ssh("Builder", ssh.clone());
        let other = Profile::ssh(
            "Deploy",
            SshConfig {
                username: "backup".into(),
                ..ssh
            },
        );
        ws.config.profiles = vec![opened.clone(), other];
        let slot = ws.reserve_pane(None, None);
        ws.add_session(opened, Ok(session), slot, window, cx);
        ws.session_names.set_alias(slot.id, "Deploy");
        slot.id
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-shift-space");
    for text in ["deploy", &format!(" {host}")] {
        cx.simulate_input(text);
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert_eq!(ws.palette_items(window, cx).len(), 2);
            assert!(
                matches!(
                    ws.palette_selection(window, cx),
                    Some(Action::Switch { pane: id, .. }) if id == pane
                ),
                "appending {text:?} selected a new login"
            );
        });
    }
}

#[gpui::test]
fn same_name_connections_prefer_the_whole_account_over_a_suffix(app: &mut gpui::TestAppContext) {
    let mut config = shared_server();
    for profile in &mut config.profiles {
        profile.name = "Gateway".into();
    }
    assert_filter_prefers_second(app, config.clone(), &["Gateway ops", "ops Gateway"]);
    assert_saved_beats_active(app, config, "Gateway ops");
}

#[gpui::test]
fn a_shared_database_does_not_mask_an_exact_profile_name(app: &mut gpui::TestAppContext) {
    use rustterm::config::{Profile, SqlConfig};
    let mut config = AppConfig::default();
    config.settings.sidebar_visible = true;
    config.profiles = ["api-backup", "api"]
        .map(|name| {
            Profile::mysql(
                name,
                SqlConfig {
                    database: "orders".into(),
                    ..SqlConfig::mysql()
                },
            )
        })
        .into();
    assert_filter_prefers_second(app, config, &["api orders", "api 127.0.0.1 orders"]);
}

#[gpui::test]
fn exact_database_wins_over_a_longer_name_in_the_tree_and_quick_open(
    app: &mut gpui::TestAppContext,
) {
    use rustterm::config::{Profile, RedisConfig, SqlConfig};
    for (profiles, queries) in [
        (
            ["orders_backup", "orders"].map(|database| {
                Profile::mysql(
                    "Business",
                    SqlConfig {
                        database: database.into(),
                        ..SqlConfig::mysql()
                    },
                )
            }),
            [
                "orders",
                "Business orders",
                "MySQL orders",
                "127.0.0.1 orders",
                "root orders",
                "Business 127.0.0.1 orders",
                "Business root orders",
            ],
        ),
        (
            [10, 1].map(|database| {
                Profile::redis(
                    "Cache",
                    RedisConfig {
                        database,
                        ..Default::default()
                    },
                )
            }),
            [
                "DB 1",
                "Cache 1",
                "Redis 1",
                "127.0.0.1 DB 1",
                "6379 DB 1",
                "Cache 6379 DB 1",
                "Cache 127.0.0.1 DB 1",
            ],
        ),
    ] {
        let mut config = AppConfig::default();
        config.settings.sidebar_visible = true;
        config.profiles = profiles.into();
        assert_filter_prefers_second(app, config.clone(), &queries);
        for query in queries {
            let items = connection_items(&config, &[], query, PaletteScope::Connections);
            assert_eq!(items.len(), 2, "{query}");
            assert!(
                matches!(items[0].action, Action::Connect { index: 1, .. }),
                "{query}"
            );
        }
    }
}

#[gpui::test]
fn exact_login_in_the_sidebar_beats_a_username_suffix(app: &mut gpui::TestAppContext) {
    assert_filter_prefers_second(
        app,
        shared_server(),
        &[
            "ops",
            "SSH ops",
            "ops@db.example",
            "OPS@db.example:22",
            "ops db.example",
            "db.example:22 ops",
        ],
    );
}

#[gpui::test]
fn exact_login_in_quick_open_beats_a_live_session_with_a_username_suffix(
    app: &mut gpui::TestAppContext,
) {
    assert_saved_beats_active(app, shared_server(), "SSH ops");
    assert_saved_beats_active(app, shared_server(), "SSH ops@db.example:22");
    assert_saved_beats_active(app, shared_server(), "SSH ops db.example:22");
}

#[test]
fn same_name_web_connections_show_and_match_their_path_and_account() {
    use rustterm::config::{ElasticsearchAuth, ElasticsearchConfig, Profile, PveAuth, PveConfig};
    let mut config = AppConfig::default();
    for user in ["devops", "ops"] {
        config.profiles.push(Profile::elasticsearch(
            "Search",
            ElasticsearchConfig {
                endpoint: format!("https://search.example/tenant-{user}"),
                auth: ElasticsearchAuth::Basic,
                username: user.into(),
                ..Default::default()
            },
        ));
        config.profiles.push(Profile::pve(
            "VMs",
            PveConfig {
                auth: PveAuth::Password(format!("{user}@pam")),
                ..Default::default()
            },
        ));
    }
    for (query, expected, count) in [
        ("tenant-ops", "ops · https://search.example/tenant-ops/", 1),
        ("VMs ops@pam", "ops@pam · https://127.0.0.1:8006", 2),
    ] {
        let rows = connection_items(&config, &[], query, PaletteScope::Connections);
        assert_eq!(rows.len(), count, "{query}");
        assert!(rows[0].detail.contains(expected), "{}", rows[0].detail);
    }
}

#[test]
fn exact_login_in_saved_results_accepts_a_domain_and_bracketed_ipv6() {
    use rustterm::config::{Profile, RdpConfig, SqlConfig};
    let mut config = AppConfig::default();
    for username in ["devops", "ops"] {
        config.profiles.push(Profile::rdp(
            username,
            RdpConfig {
                host: "desktop.test".into(),
                username: username.into(),
                domain: Some("Office".into()),
                ..Default::default()
            },
        ));
        config.profiles.push(Profile::mysql(
            username,
            SqlConfig {
                host: "2001:db8::42".into(),
                username: username.into(),
                ..SqlConfig::mysql()
            },
        ));
    }
    for (query, count) in [
        ("ops@desktop.test", 2),
        ("ops desktop.test", 2),
        (r"Office\ops@desktop.test", 1),
        ("ops@[2001:db8::42]:3306", 2),
        ("ops [2001:db8::42]:3306", 2),
    ] {
        let rows = connection_items(&config, &[], query, PaletteScope::Connections);
        assert_eq!(rows.len(), count, "{query}");
        assert_eq!(rows[0].label, "ops", "{query}");
    }
}

#[test]
fn copied_sql_addresses_select_the_exact_account_and_database() {
    use rustterm::config::{Profile, SqlConfig};
    let mut config = AppConfig::default();
    let mysql = SqlConfig {
        host: "db.test".into(),
        username: "Ops".into(),
        database: "Sales".into(),
        ..SqlConfig::mysql()
    };
    config.profiles = vec![
        Profile::mysql("sales", mysql.clone()),
        Profile::mysql(
            "lowercase",
            SqlConfig {
                database: "sales".into(),
                ..mysql.clone()
            },
        ),
        Profile::mysql(
            "other account",
            SqlConfig {
                username: "ops".into(),
                ..mysql.clone()
            },
        ),
        Profile::postgres(
            "report",
            SqlConfig {
                host: "2001:db8::1".into(),
                ..SqlConfig::postgres()
            },
        ),
        Profile::mysql("no database", SqlConfig::mysql()),
        Profile::clickhouse(
            "secure",
            SqlConfig {
                tls: true,
                ..SqlConfig::clickhouse()
            },
        ),
        Profile::clickhouse("plain", SqlConfig::clickhouse()),
    ];
    for (query, expected) in [
        ("mysql://Ops@DB.TEST:3306/Sales", "sales"),
        ("mysql://Ops@db.test:3306/sales", "lowercase"),
        ("mysql://ops@db.test:3306/Sales", "other account"),
        (
            "postgresql://postgres@[2001:db8::1]:5432/postgres",
            "report",
        ),
        ("mysql://root@127.0.0.1:3306/", "no database"),
        ("https://default@127.0.0.1:8123/default", "secure"),
        ("http://default@127.0.0.1:8123/default", "plain"),
    ] {
        let rows = connection_items(&config, &[], query, PaletteScope::Connections);
        assert_eq!(rows.len(), 1, "{query}");
        assert_eq!(rows[0].label, expected);
    }
    for query in [
        "mysql://Ops@db.test:33060/Sales",
        "postgresql://Ops@db.test:3306/Sales",
        "mysql://Ops@db.test:3306/Sale",
    ] {
        assert!(connection_items(&config, &[], query, PaletteScope::Connections).is_empty());
    }
}

#[test]
fn redis_addresses_with_a_database_select_only_that_database() {
    use rustterm::config::{Profile, RedisConfig};
    let mut config = AppConfig::default();
    for database in [10, 1, 0] {
        config.profiles.push(Profile::redis(
            format!("cache-{database}"),
            RedisConfig {
                host: "cache.test".into(),
                database,
                ..Default::default()
            },
        ));
    }
    let find = |query: &str| connection_items(&config, &[], query, PaletteScope::Connections);
    assert_eq!(find("redis://cache.test:6379").len(), 3);
    for database in [0, 1, 10] {
        let rows = find(&format!("redis://CACHE.test:6379/{database}"));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label.as_ref(), format!("cache-{database}"));
    }
    for other in [
        "redis://cache.test:637/1",
        "redis://cache.test:6379/11",
        "rediss://cache.test:6379/1",
    ] {
        assert!(find(other).is_empty(), "{other}");
    }
}

#[test]
fn copied_session_address_distinguishes_redis_tls_on_a_shared_endpoint() {
    use rustterm::config::{Profile, RedisConfig};
    let mut config = AppConfig::default();
    for (name, tls) in [("plain", false), ("encrypted", true)] {
        config.profiles.push(Profile::redis(
            name,
            RedisConfig {
                host: "cache.test".into(),
                port: 6380,
                tls,
                ..Default::default()
            },
        ));
    }
    for (query, expected) in [
        ("redis://cache.test:6380", "plain"),
        ("rediss://cache.test:6380", "encrypted"),
    ] {
        let rows = connection_items(&config, &[], query, PaletteScope::Connections);
        assert_eq!(rows.len(), 1, "{query}");
        assert_eq!(rows[0].label, expected);
    }
}

#[test]
fn copied_session_addresses_find_only_the_same_protocol_login_and_port() {
    use rustterm::config::{Profile, RdpConfig, TelnetConfig};
    let mut config = servers(["2001:db8::1"; 2]);
    let Connection::Ssh(backup) = &mut config.profiles[0].connection else {
        panic!("expected SSH");
    };
    backup.port = 2222;
    config.profiles.push(Profile::rdp(
        "Desktop",
        RdpConfig {
            host: "desktop.test".into(),
            domain: Some("Office".into()),
            username: "Ops Admin".into(),
            ..Default::default()
        },
    ));
    config.profiles.push(Profile::telnet(
        "Console",
        TelnetConfig {
            host: "2001:db8::1".into(),
            port: 2222,
            ..Default::default()
        },
    ));
    config.profiles.push(Profile::telnet(
        "Console 2",
        TelnetConfig {
            host: "desktop.test".into(),
            ..Default::default()
        },
    ));
    for (query, expected) in [
        ("ssh://deploy@[2001:db8::1]", "api"),
        ("ssh://deploy@[2001:db8::1]:22", "api"),
        ("ssh://deploy@[2001:db8::1]:2222", "api-backup"),
        ("ssh://[2001:db8::1]", "api"),
        ("ssh://[2001:db8::1]:2222/", "api-backup"),
        ("telnet://[2001:db8::1]:2222", "Console"),
        ("telnet://desktop.test", "Console 2"),
        (r"rdp://Office\Ops Admin@desktop.test:3389", "Desktop"),
        ("rdp://desktop.test", "Desktop"),
        ("rdp://desktop.test:3389/", "Desktop"),
    ] {
        let rows = connection_items(&config, &[], query, PaletteScope::Connections);
        assert_eq!(rows.len(), 1, "{query}");
        assert_eq!(rows[0].label, expected);
    }
    for query in [
        "ssh://unknown@[2001:db8::1]",
        "ssh://[2001:db8::1]:222",
        "telnet://[2001:db8::1]",
        "rdp://desktop.test:3390",
        "rdp://other@desktop.test",
        "rdp://desktop.test/folder",
    ] {
        assert!(
            connection_items(&config, &[], query, PaletteScope::Connections).is_empty(),
            "{query}"
        );
    }
}

#[gpui::test]
fn copied_session_address_in_the_sidebar_selects_the_same_login(app: &mut gpui::TestAppContext) {
    let config = shared_server_with_users(["Ops", "ops"]);
    let exact = config.profiles[1].id;
    let (_dir, owner, ref mut cx) = workspace(app, config);
    cx.simulate_resize(gpui::size(px(1260.), px(780.)));
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.session_filter.read(cx).focus_handle().focus(window, cx);
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
            "ssh://ops@db.example".into(),
        ));
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-v");
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        assert_eq!(ws.session_filter.read(cx).value(), "ssh://ops@db.example");
        assert_eq!(ws.selected_library_profile(), Some(exact));
    });
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn changing_only_login_case_reselects_the_exact_saved_or_open_session(
    app: &mut gpui::TestAppContext,
) {
    use rustterm::config::{Profile, SshConfig};
    let (dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    let (_server, ssh, [session]) = crate::app::test_ssh::with_output(dir.path(), "Ready");
    let login = ssh.username.clone();
    let other = login.to_uppercase();
    let address = format!("{}:{}", ssh.host, ssh.port);
    let saved = Profile::ssh(
        "Server",
        SshConfig {
            username: other.clone(),
            ..ssh.clone()
        },
    );
    let exact = saved.id;
    let active = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        let opened = Profile::ssh("Server", ssh);
        ws.config.profiles = vec![opened.clone(), saved];
        let slot = ws.reserve_pane(None, None);
        ws.add_session(opened, Ok(session), slot, window, cx);
        ws.toggle_palette(PaletteScope::Connections, window, cx);
        slot.id
    });
    for user in [&login, &other, &login] {
        cx.update(|_, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(format!("{user}@{address}")))
        });
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert_eq!(ws.palette_items(window, cx).len(), 3);
            let selected = ws.palette_selection(window, cx);
            if user == &other {
                assert!(matches!(selected, Some(Action::Connect { id, .. }) if id == exact));
            } else {
                assert!(matches!(selected, Some(Action::Switch { pane, .. }) if pane == active));
            }
        });
    }
}

#[gpui::test]
fn copied_ssh_address_preserves_the_login_across_saved_and_open_sessions(
    app: &mut gpui::TestAppContext,
) {
    let config = shared_server_with_users(["Ops", "ops"]);
    assert_filter_prefers_second(
        app,
        config.clone(),
        &["ops@DB.EXAMPLE", "ops@db.example:22"],
    );
    let exact = config.profiles[1].id;
    let (_dir, owner, ref mut cx) = workspace(app, config);
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.pane_profiles.bind(
            ws.primary.focused(),
            ws.config.profiles[0].clone(),
            &ws.config.profiles,
        );
        ws.toggle_palette(PaletteScope::Connections, window, cx);
    });
    for (query, count) in [
        ("ops", 3),
        ("ssh://db.example/", 3),
        ("SSH://Ops@DB.EXAMPLE", 2),
        ("ssh://OPS@db.example", 0),
        ("ssh://ops@db.example:22", 1),
    ] {
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input(query);
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert_eq!(ws.palette_items(window, cx).len(), count, "{query}");
        });
    }
    owner.update_in(cx, |ws, window, cx| {
        assert!(matches!(ws.palette_selection(window, cx), Some(Action::Connect { id, .. }) if id == exact));
    });
}

#[test]
fn exact_destination_wins_over_a_longer_host_or_port_in_saved_results() {
    for (hosts, query) in [
        (["192.0.2.80", "192.0.2.8"], "192.0.2.8"),
        (["192.0.2.80", "192.0.2.8"], "SSH 192.0.2.8"),
        (["db.example.net", "db.example"], "DB.example"),
        (["db.example.net", "db.example"], "deploy@db.example"),
        (["2001:db8::10", "2001:db8::1"], "2001:db8::1"),
        (["db.example", "db.example"], "db.example:22"),
        (["db.example", "db.example"], "db.example :22"),
    ] {
        let mut config = servers(hosts);
        if let Connection::Ssh(backup) = &mut config.profiles[0].connection {
            backup.port = 2222;
        }
        let rows = connection_items(&config, &[], query, PaletteScope::Connections);
        assert_eq!(rows.len(), 2, "{query}");
        assert_eq!(rows[0].label, "api", "{query}");
    }
}

#[gpui::test]
fn exact_destination_beats_a_partial_session_match_when_opening_a_connection(
    app: &mut gpui::TestAppContext,
) {
    let config = servers(["192.0.2.80", "192.0.2.8"]);
    assert_saved_beats_active(app, config, "192.0.2.8");
}

fn assert_saved_beats_active(app: &mut gpui::TestAppContext, config: AppConfig, query: &str) {
    let exact = config.profiles[1].id;
    let (_dir, owner, ref mut cx) = workspace(app, config);
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.pane_profiles.bind(
            ws.primary.focused(),
            ws.config.profiles[0].clone(),
            &ws.config.profiles,
        );
        ws.toggle_palette(PaletteScope::Connections, window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input(query);
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        let items = ws.palette_items(window, cx);
        assert_eq!(items.len(), 3);
        assert!(matches!(ws.palette_selection(window, cx), Some(Action::Connect { id, .. }) if id == exact));
    });
}

#[gpui::test]
fn exact_destination_is_preselected_in_the_filter_without_reordering_the_tree(
    app: &mut gpui::TestAppContext,
) {
    let config = servers(["192.0.2.80", "192.0.2.8"]);
    assert_filter_prefers_second(app, config, &["192.0.2.8", "api"]);
}

fn assert_filter_prefers_second(
    app: &mut gpui::TestAppContext,
    config: AppConfig,
    queries: &[&str],
) {
    let backup = config.profiles[0].id;
    let exact = config.profiles[1].id;
    let (_dir, owner, ref mut cx) = workspace(app, config);
    cx.simulate_resize(gpui::size(px(1260.), px(780.)));
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.session_filter.read(cx).focus_handle().focus(window, cx);
    });
    cx.run_until_parked();
    for &query in queries {
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input(query);
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.selected_library_profile(), Some(exact), "{query}")
        });
        cx.simulate_keystrokes("up");
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.selected_library_profile(), Some(backup))
        });
        cx.simulate_keystrokes("down");
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.selected_library_profile(), Some(exact))
        });
    }
}

#[gpui::test]
fn sidebar_and_quick_open_find_the_same_route_without_exposing_gateway_credentials(
    app: &mut gpui::TestAppContext,
) {
    let mut config = routed_desktops();
    config.settings.sidebar_visible = true;
    let target = config.profiles[3].id;
    let query = "east bastion rdp";
    let items = connection_items(&config, &[], query, PaletteScope::Connections);
    assert_eq!(items.len(), 1);
    assert!(matches!(items[0].action, Action::Connect { id, .. } if id == target));
    assert!(items[0].detail.contains("East VPN → Bastion"));
    assert!(!items[0].detail.contains("jump-user"));
    assert!(!items[0].detail.contains("relay.example"));
    let (_dir, owner, ref mut cx) = workspace(app, config);
    cx.simulate_resize(gpui::size(px(1260.), px(780.)));
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.session_filter.read(cx).focus_handle().focus(window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input(query);
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.selected_library_profile(), Some(target))
    });
}

#[gpui::test]
fn matching_sidebar_names_show_the_route_without_renaming_the_profile(
    app: &mut gpui::TestAppContext,
) {
    let mut config = routed_desktops();
    config.settings.sidebar_visible = true;
    for (other, show_details, expected) in [
        ("Desktop", true, true),
        ("Test", true, false),
        ("Desktop", false, false),
    ] {
        config.profiles[1].name = other.into();
        config.settings.sidebar_connection_details = show_details;
        let (_dir, owner, ref mut cx) = workspace(app, config.clone());
        cx.simulate_resize(gpui::size(px(1260.), px(780.)));
        cx.run_until_parked();
        let suffix = cx.debug_bounds("profile-route-3");
        assert_eq!(
            suffix.is_some_and(|bounds| bounds.size.width > px(0.)),
            expected
        );
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.config.profiles[3].name, "Desktop")
        });
    }
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn live_desktop_search_and_tooltip_never_claim_a_reassigned_route(app: &mut gpui::TestAppContext) {
    let config = routed_desktops();
    let profile = config.profiles[3].clone();
    let (_dir, owner, ref mut cx) = workspace(app, config);
    owner.update_in(cx, |ws, window, cx| {
        let desktop = ws.open_test_desktop(&profile, None, window, cx);
        let _frames = desktop.update(cx, |v, _| v.simulate_desktop());
        let tab = ws.primary.selected().unwrap().id;
        let items = ws.quick_open_items(&ConnectionQuery::new("east bastion rdp"), window, cx);
        assert_eq!(items.len(), 1);
        assert!(matches!(
            items.get(0).unwrap().action,
            Action::Switch { .. }
        ));
        assert!(
            ws.tab_tooltip(tab, cx)
                .unwrap()
                .contains("East VPN → Bastion")
        );
        let replacement = ws.config.profiles[0].id;
        if let Connection::Rdp(rdp) = &mut ws.config.profiles[3].connection {
            rdp.ssh_profile = Some(replacement);
        }
        ws.pane_profiles.refresh(&ws.config.profiles);
        assert!(!ws.tab_tooltip(tab, cx).unwrap().contains("West VPN"));
        assert!(
            ws.session_items(None, &ConnectionQuery::new("West VPN"), window, cx)
                .items
                .is_empty()
        );
    });
}

#[gpui::test]
fn a_stale_tunnel_reference_cannot_launch_or_edit_the_reassigned_connection(
    app: &mut gpui::TestAppContext,
) {
    let config = routed_desktops();
    let old = config.profiles[2].id;
    let new = config.profiles[0].id;
    let (_dir, owner, ref mut cx) = workspace(app, config);
    owner.update_in(cx, |ws, window, cx| {
        ws.delete_profile(old, window, cx);
        let stale = ws.palette_items(window, cx).get(0).unwrap().action.clone();
        let Connection::Rdp(rdp) = &mut ws.config.profiles[3].connection else {
            panic!("expected an RDP destination");
        };
        rdp.ssh_profile = Some(new);
        ws.run_palette_action(stale, window, cx);
        assert!(ws.modal_in(window).is_none());
        assert_eq!(ws.panes.len(), 1);
        assert!(
            ws.ui_for(window)
                .palette
                .query
                .read(cx)
                .validation_message()
                .is_some()
        );
    });
}

#[gpui::test]
fn quick_open_keeps_renames_but_cancels_a_click_when_the_ssh_hop_changes(
    app: &mut gpui::TestAppContext,
) {
    let config = routed_desktops();
    let hop = config.profiles[2].id;
    let target = config.profiles[3].id;
    let (_dir, owner, ref mut cx) = workspace(app, config);
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.delete_profile(hop, window, cx);
    });
    cx.run_until_parked();
    owner.update_in(cx, |ws, _, cx| {
        let mut renamed = ws.config.clone();
        renamed.profiles[3].name = "East desktop".into();
        ws.adopt_committed_config(renamed, true, cx);
        cx.notify();
    });
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        assert!(matches!(ws.palette_selection(window, cx), Some(Action::EditRoute { id, .. }) if id == target));
    });
    let point = cx.debug_bounds("palette-name-0").unwrap().center();
    cx.simulate_mouse_down(point, MouseButton::Left, Default::default());
    owner.update_in(cx, |ws, window, cx| {
        let mut edited = ws.config.clone();
        let Connection::Ssh(ssh) = &mut edited.profiles[2].connection else {
            panic!("expected the SSH hop");
        };
        ssh.host = "new-hop.example.test".into();
        ws.adopt_committed_config(edited, true, cx);
        assert!(ws.palette_selection(window, cx).is_none());
        cx.notify();
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("palette-name-0").unwrap().contains(&point),
        "the retry hint must not move the result away from the pointer"
    );
    cx.simulate_mouse_up(point, MouseButton::Left, Default::default());
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, _| {
        assert!(ws.ui_for(window).palette.is_open());
        assert!(ws.modal_in(window).is_none());
    });
    cx.simulate_click(point, Default::default());
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, _| {
        assert!(ws.modal_in(window).is_some());
    });
}

#[gpui::test]
fn in_use_ssh_tunnel_leads_to_the_exact_dependent_editor_without_connecting(
    app: &mut gpui::TestAppContext,
) {
    let config = routed_desktops();
    let hop = config.profiles[2].id;
    let target = config.profiles[3].id;
    let (_dir, owner, ref mut cx) = workspace(app, config);
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.delete_profile(hop, window, cx);
        assert!(ws.ui_for(window).palette.is_open());
        let items = ws.palette_items(window, cx);
        assert_eq!(items.len(), 1);
        assert!(items.get(0).unwrap().detail.contains("East VPN"));
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        assert_eq!(ws.config.profiles.len(), 4);
        assert_eq!(ws.panes.len(), 1);
        let Some(super::super::Modal::Profile { form, .. }) = ws.modal_in(window) else {
            panic!("expected the affected connection editor");
        };
        assert_eq!(form.read(cx).id(), target);
        assert!(!form.read(cx).is_dirty(cx));
    });
    assert!(cx.debug_bounds("ssh-tunnel").is_some());
}
