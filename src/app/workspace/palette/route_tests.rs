use super::super::test_support::{routed_desktops, workspace};
use super::*;

#[test]
fn refining_a_command_or_tunnel_search_visits_only_the_matching_connections() {
    let config = routed_desktops();
    for (scope, expected) in [
        (PaletteScope::Commands, vec![1, 3]),
        (PaletteScope::TunnelUsers(config.profiles[2].id), vec![3]),
    ] {
        let mut picker = QuickOpenResults::default();
        let mut labels = Default::default();
        let mut lookup =
            |query: &str| picker.items(&config, &mut labels, &[], query, scope, Default::default());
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
        &["production/office", "production/office ssh"],
    );
    assert_saved_beats_active(app, config, "production/office gateway");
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

#[gpui::test]
fn copied_ssh_address_preserves_the_login_across_saved_and_open_sessions(
    app: &mut gpui::TestAppContext,
) {
    let config = shared_server_with_users(["Ops", "ops"]);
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
        let items = ws.quick_open_items("east bastion rdp", window, cx);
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
            ws.session_items(None, &connection_query("West VPN"), window, cx)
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
