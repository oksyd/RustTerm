use super::super::test_support::{routed_desktops, workspace};
use super::*;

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
    let mut config = servers(["db.example"; 2]);
    for (profile, user) in config.profiles.iter_mut().zip(["devops", "ops"]) {
        let Connection::Ssh(ssh) = &mut profile.connection else {
            panic!("expected SSH");
        };
        ssh.username = user.into();
    }
    config
}

#[gpui::test]
fn exact_login_in_the_sidebar_beats_a_username_suffix(app: &mut gpui::TestAppContext) {
    assert_filter_prefers_second(
        app,
        shared_server(),
        &[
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
    assert_saved_beats_active(app, shared_server(), "SSH ops@db.example:22");
    assert_saved_beats_active(app, shared_server(), "SSH ops db.example:22");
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
fn exact_destination_wins_over_a_longer_host_or_port_in_saved_results() {
    for (hosts, query) in [
        (["192.0.2.80", "192.0.2.8"], "192.0.2.8"),
        (["192.0.2.80", "192.0.2.8"], "SSH 192.0.2.8"),
        (["db.example.net", "db.example"], "DB.example"),
        (["db.example.net", "db.example"], "deploy@db.example"),
        (["2001:db8::10", "2001:db8::1"], "2001:db8::1"),
        (["db.example", "db.example"], "db.example:22"),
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
        assert!(ws.session_items(None, "West VPN", window, cx).is_empty());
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
