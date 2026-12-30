use super::{
    ConnectionDraft, ConnectionKind, ProfileForm, ProfileSource, SshAuthentication, preserve_text,
    preserved_path,
};
use crate::app::forms::{field_error, parse_value};
use gpui::{Entity, px, size};
use rustterm::config::{ElasticsearchConfig, Profile, RedisConfig, RedisTopology};
use rustterm::i18n::messages as i18n_key;
use rustterm::{config::Uuid, i18n::tr};
use std::path::PathBuf;

mod profile_picker {
    use super::*;
    use rustterm::config::{Group, SshConfig};

    fn picker(
        app: &mut gpui::TestAppContext,
        routes: bool,
    ) -> (Entity<ProfileForm>, &mut gpui::VisualTestContext, Uuid) {
        picker_for(app, routes, ["North", "South", "West", "East"])
    }

    fn picker_for<'a>(
        app: &'a mut gpui::TestAppContext,
        routes: bool,
        companies: [&str; 4],
    ) -> (Entity<ProfileForm>, &'a mut gpui::VisualTestContext, Uuid) {
        let mut groups = vec![];
        let mut profiles = vec![];
        for company in companies {
            let parent = Group::new(company);
            let mut project = Group::new("Office");
            project.parent = Some(parent.id);
            let mut profile = Profile::ssh(
                "Gateway",
                SshConfig {
                    username: "user".into(),
                    host: "gateway.example".into(),
                    ..Default::default()
                },
            );
            profile.group = Some(project.id);
            profiles.push(profile);
            groups.extend([parent, project]);
        }
        let expected = if routes { profiles[1].id } else { groups[3].id };
        let (view, cx) = app.add_window_view(|_, cx| {
            ProfileForm::new(
                ConnectionKind::Rdp.into(),
                groups,
                profiles,
                None,
                Default::default(),
                cx,
            )
        });
        cx.simulate_resize(size(px(880.), px(530.)));
        view.update_in(cx, |form, window, cx| {
            window.activate_window();
            if routes {
                form.rdp_view.page = super::super::rdp::RdpPage::Advanced;
                form.tunnel_focus.focus(window, cx);
            } else {
                form.scroll_handle().scroll_to_bottom();
                form.group_focus.focus(window, cx);
            }
            cx.notify();
        });
        cx.run_until_parked();
        (view, cx, expected)
    }

    #[gpui::test]
    fn opening_a_group_or_route_waits_for_the_field_paste(app: &mut gpui::TestAppContext) {
        for (routes, label, trigger, value) in [
            (false, i18n_key::COMMON_NAME, "profile-group", "Office"),
            (
                true,
                i18n_key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS,
                "ssh-tunnel",
                "25",
            ),
        ] {
            let (view, cx, _) = picker(app, routes);
            let field = view.read_with(cx, |form, _| form.fields.field(label).clone());
            let copy = cx.update(|window, cx| {
                field.read(cx).focus_handle().focus(window, cx);
                crate::app::clipboard::SelectionBuffer::Clipboard.request(cx)
            });
            cx.simulate_keystrokes("ctrl-a ctrl-v");
            assert!(field.read_with(cx, |input, _| input.is_pasting()));
            let point = cx.debug_bounds(trigger).unwrap().center();
            cx.simulate_click(point, Default::default());
            cx.run_until_parked();
            cx.update(|_, cx| copy.publish(value.into(), cx));
            cx.run_until_parked();
            field.read_with(cx, |input, _| assert_eq!(input.value(), value, "{trigger}"));
            assert!(cx.debug_bounds("profile-picker").is_none());
            cx.simulate_click(point, Default::default());
            cx.run_until_parked();
            assert!(cx.debug_bounds("profile-picker").is_some(), "{trigger}");
        }
    }

    #[gpui::test]
    fn profile_chooser_distinguishes_company_initials_in_groups_and_tunnels(
        app: &mut gpui::TestAppContext,
    ) {
        for routes in [false, true] {
            let (view, cx, expected) =
                picker_for(app, routes, ["Company B", "Company A", "West", "East"]);
            cx.simulate_keystrokes("enter");
            cx.simulate_input("Company A / Office");
            cx.simulate_keystrokes("enter");
            view.read_with(cx, |form, _| {
                assert_eq!(
                    if routes { form.ssh_profile } else { form.group },
                    Some(expected)
                );
            });
        }
    }

    #[gpui::test]
    fn cancelling_a_filter_paste_keeps_the_group_or_ssh_route_search_open(
        app: &mut gpui::TestAppContext,
    ) {
        for routes in [false, true] {
            let (view, cx, expected) = picker(app, routes);
            cx.simulate_keystrokes("enter");
            cx.simulate_input("south office");
            let copy =
                cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
            cx.simulate_keystrokes("ctrl-a ctrl-v escape");
            cx.run_until_parked();
            assert!(cx.debug_bounds("profile-picker").is_some());
            crate::app::repeat_key(cx, "escape");
            assert!(
                cx.debug_bounds("profile-picker").is_some(),
                "holding Escape also dismissed the chooser"
            );
            cx.update(|_, cx| copy.publish("north office".into(), cx));
            cx.run_until_parked();
            cx.simulate_keystrokes("enter");
            view.read_with(cx, |form, _| {
                assert_eq!(
                    if routes { form.ssh_profile } else { form.group },
                    Some(expected)
                );
            });
        }
    }

    #[gpui::test]
    fn profile_chooser_rejected_paste_requires_reselecting_the_group_or_tunnel(
        app: &mut gpui::TestAppContext,
    ) {
        for routes in [false, true] {
            let (view, cx, expected) = picker(app, routes);
            cx.simulate_keystrokes("enter");
            cx.simulate_input("office");
            crate::app::text_input::paste_oversized_text(cx);
            crate::app::repeat_key(cx, "down");
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            assert!(cx.debug_bounds("profile-picker").is_some());
            assert!(cx.debug_bounds("input-validation-error").is_some());
            cx.simulate_keystrokes("down");
            crate::app::repeat_key(cx, "down");
            cx.simulate_keystrokes("enter");
            view.read_with(cx, |form, _| {
                assert_eq!(
                    if routes { form.ssh_profile } else { form.group },
                    Some(expected)
                );
            });
        }
    }

    #[gpui::test]
    fn pasting_the_same_filter_after_a_rejected_paste_restores_its_match(
        app: &mut gpui::TestAppContext,
    ) {
        for routes in [false, true] {
            let (view, cx, expected) = picker(app, routes);
            cx.simulate_keystrokes("enter");
            cx.simulate_input("south office");
            crate::app::text_input::paste_oversized_text(cx);
            cx.update(|_, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string("south office".into()));
            });
            cx.simulate_keystrokes("ctrl-a ctrl-v enter");
            view.read_with(cx, |form, _| {
                assert_eq!(
                    if routes { form.ssh_profile } else { form.group },
                    Some(expected)
                );
            });
        }
    }

    #[gpui::test]
    fn profile_chooser_prefers_the_exact_group_path_for_groups_and_ssh_routes(
        app: &mut gpui::TestAppContext,
    ) {
        for routes in [true, false] {
            for query in [
                "production / office",
                "production office",
                "production/office",
                "production/ office",
                "production /office",
            ] {
                let (view, cx, expected) =
                    picker_for(app, routes, ["Preproduction", "Production", "West", "East"]);
                cx.simulate_keystrokes("enter");
                cx.simulate_input(query);
                cx.simulate_keystrokes("enter");
                view.read_with(cx, |form, _| {
                    assert_eq!(
                        if routes { form.ssh_profile } else { form.group },
                        Some(expected),
                        "{query}, routes={routes}"
                    );
                });
            }
        }
    }

    #[gpui::test]
    fn profile_chooser_keeps_a_manual_choice_when_only_spacing_changes(
        app: &mut gpui::TestAppContext,
    ) {
        for routes in [false, true] {
            let (view, cx, selected) =
                picker_for(app, routes, ["Production", "Preproduction", "West", "East"]);
            cx.simulate_keystrokes("enter");
            cx.simulate_input("production office");
            cx.simulate_keystrokes("down");
            cx.simulate_input(" ");
            cx.simulate_keystrokes("enter");
            view.read_with(cx, |form, _| {
                assert_eq!(
                    if routes { form.ssh_profile } else { form.group },
                    Some(selected),
                    "a space replaced Preproduction with Production, routes={routes}"
                );
            });
        }
    }

    #[gpui::test]
    fn profile_chooser_prefers_the_exact_project_when_searching_without_a_company(
        app: &mut gpui::TestAppContext,
    ) {
        for routes in [false, true] {
            let (view, cx, expected) = picker(app, routes);
            view.update(cx, |form, _| {
                form.groups[1].1 = "North / Office-old".into();
            });
            cx.simulate_keystrokes("enter");
            cx.simulate_input("office");
            cx.simulate_keystrokes("enter");
            view.read_with(cx, |form, _| {
                assert_eq!(
                    if routes { form.ssh_profile } else { form.group },
                    Some(expected),
                    "routes={routes}"
                );
            });
        }
    }

    #[gpui::test]
    fn pasting_a_filter_never_selects_the_previous_group_or_tunnel(app: &mut gpui::TestAppContext) {
        for routes in [false, true] {
            let (view, cx, expected) = picker(app, routes);
            let selection = |form: &ProfileForm, _: &gpui::App| {
                if routes { form.ssh_profile } else { form.group }
            };
            cx.simulate_keystrokes("enter");
            cx.simulate_input("North Office");
            let copy =
                cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
            cx.simulate_keystrokes("ctrl-a ctrl-v enter");
            cx.run_until_parked();
            assert_eq!(view.read_with(cx, selection), None);
            let previous = cx.debug_bounds("profile-option-0").unwrap();
            cx.simulate_click(previous.center(), Default::default());
            cx.run_until_parked();
            assert_eq!(view.read_with(cx, selection), None);
            cx.update(|_, cx| copy.publish("South Office".into(), cx));
            cx.run_until_parked();
            cx.simulate_keystrokes("enter");
            assert_eq!(view.read_with(cx, selection), Some(expected));
        }
    }

    #[gpui::test]
    fn shared_host_route_picker_prefers_the_complete_tunnel_name(app: &mut gpui::TestAppContext) {
        let (view, cx, expected) = picker(app, true);
        view.update(cx, |form, _| {
            form.ssh_profiles[0].name = "relay-backup".into();
            form.ssh_profiles[1].name = "relay".into();
        });
        cx.simulate_keystrokes("enter");
        cx.simulate_input("user@gateway.example relay");
        cx.simulate_keystrokes("enter");
        assert_eq!(
            view.read_with(cx, |form, _| form.ssh_profile),
            Some(expected)
        );
    }

    #[gpui::test]
    fn exact_login_in_the_route_picker_beats_an_earlier_username_suffix(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, expected) = picker(app, true);
        view.update(cx, |form, _| {
            for (profile, user) in form.ssh_profiles.iter_mut().zip(["devops", "ops"]) {
                let rustterm::config::Connection::Ssh(ssh) = &mut profile.connection else {
                    panic!("expected SSH")
                };
                ssh.username = user.into();
            }
        });
        for query in ["ops", "ops gateway.example", "ops@gateway.example"] {
            cx.simulate_keystrokes("enter");
            cx.simulate_input(query);
            cx.simulate_keystrokes("enter");
            assert_eq!(
                view.read_with(cx, |form, _| form.ssh_profile),
                Some(expected),
                "{query}"
            );
        }
    }

    #[gpui::test]
    fn profile_chooser_prefers_the_exact_tunnel_host_and_accepts_ipv6_ports(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _) = picker(app, true);
        view.update(cx, |form, _| {
            for (profile, host) in
                form.ssh_profiles
                    .iter_mut()
                    .zip(["192.0.2.10", "192.0.2.1", "2001:db8::42"])
            {
                let rustterm::config::Connection::Ssh(ssh) = &mut profile.connection else {
                    panic!("expected SSH")
                };
                ssh.host = host.to_owned();
                ssh.port = 22;
            }
            if let rustterm::config::Connection::Ssh(ssh) = &mut form.ssh_profiles[3].connection {
                ssh.username = "User".into();
                ssh.host = "192.0.2.10".into();
            }
        });
        for (query, index) in [
            ("192.0.2.1", 1),
            ("ssh://user@[2001:db8::42]", 2),
            ("ssh://user@192.0.2.10:22", 0),
            ("User@192.0.2.10:22", 3),
            ("user@192.0.2.10", 0),
            ("ssh://User@192.0.2.10", 3),
            ("[2001:db8::42]:22", 2),
        ] {
            cx.simulate_keystrokes("enter");
            cx.simulate_input(query);
            cx.simulate_keystrokes("enter");
            view.read_with(cx, |form, _| {
                assert_eq!(
                    form.ssh_profile,
                    Some(form.ssh_profiles[index].id),
                    "{query}"
                );
            });
        }
    }

    #[gpui::test]
    fn tunnel_search_prefers_the_whole_port_after_a_colon(app: &mut gpui::TestAppContext) {
        let (view, cx, expected) = picker(app, true);
        view.update(cx, |form, _| {
            for (profile, port) in form.ssh_profiles.iter_mut().zip([2222, 22, 2200]) {
                let rustterm::config::Connection::Ssh(ssh) = &mut profile.connection else {
                    panic!("expected SSH");
                };
                ssh.port = port;
            }
        });
        cx.simulate_keystrokes("enter");
        cx.simulate_input("gateway :22");
        cx.simulate_keystrokes("enter");
        assert_eq!(
            view.read_with(cx, |form, _| form.ssh_profile),
            Some(expected)
        );
    }

    #[gpui::test]
    fn profile_chooser_preserves_the_current_tunnel_across_filter_edits(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, id) = picker(app, true);
        cx.simulate_keystrokes("enter");
        cx.simulate_input("south");
        cx.simulate_keystrokes("enter");
        for filter in ["gateway", "no-such-route"] {
            cx.simulate_keystrokes("enter");
            cx.simulate_input(filter);
            if filter == "no-such-route" {
                cx.simulate_keystrokes("ctrl-a backspace");
            }
            cx.simulate_keystrokes("enter");
            view.update_in(cx, |form, window, _| {
                assert_eq!(form.ssh_profile, Some(id), "{filter}");
                assert!(form.tunnel_focus.is_focused(window));
            });
        }
    }

    #[gpui::test]
    fn profile_chooser_restores_the_saved_group_after_a_cleared_search(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, id) = picker(app, false);
        cx.simulate_keystrokes("enter");
        cx.simulate_input("south office");
        cx.simulate_keystrokes("enter enter");
        cx.simulate_input("west");
        cx.simulate_keystrokes("ctrl-a backspace enter");
        assert_eq!(view.read_with(cx, |form, _| form.group), Some(id));
    }

    #[gpui::test]
    fn profile_chooser_edits_search_text_and_keeps_a_matching_keyboard_candidate(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, id) = picker(app, true);
        cx.simulate_keystrokes("enter");
        cx.simulate_input("gateway");
        cx.simulate_keystrokes("down");
        cx.simulate_input(".example");
        cx.simulate_keystrokes("enter");
        assert_eq!(view.read_with(cx, |form, _| form.ssh_profile), Some(id));
        cx.simulate_keystrokes("enter");
        cx.simulate_input("ateway");
        cx.simulate_keystrokes("home");
        cx.simulate_input("g");
        cx.simulate_keystrokes("end enter");
        view.update_in(cx, |form, window, _| {
            assert!(form.tunnel_focus.is_focused(window));
            assert_eq!(form.ssh_profile, Some(id));
        });
    }

    fn assert_last_choice(form: &ProfileForm, routes: bool) {
        if routes {
            assert_eq!(form.ssh_profile, Some(form.ssh_profiles.last().unwrap().id));
        } else {
            assert_eq!(form.group, Some(form.groups.last().unwrap().0));
        }
    }

    #[gpui::test]
    fn group_arrows_scroll_one_row_at_the_edge(app: &mut gpui::TestAppContext) {
        let (view, cx, _) = picker(app, false);
        cx.simulate_keystrokes("enter home");
        let first = cx.debug_bounds("profile-option-0").unwrap();
        cx.simulate_keystrokes("down down down down down down");
        let second = cx
            .debug_bounds("profile-option-1")
            .expect("lost the adjacent group");
        assert!(second.top() >= first.top());
        cx.simulate_keystrokes("enter");
        view.read_with(cx, |form, _| assert_eq!(form.group, Some(form.groups[5].0)));
    }

    #[gpui::test]
    fn shrinking_a_profile_keeps_the_chosen_group_or_tunnel_ready_for_enter(
        app: &mut gpui::TestAppContext,
    ) {
        for routes in [false, true] {
            let (view, cx, _) = picker(app, routes);
            cx.simulate_keystrokes("enter end");
            cx.run_until_parked();
            cx.simulate_resize(size(px(520.), px(230.)));
            cx.run_until_parked();
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            assert!(
                cx.debug_bounds("profile-picker").is_none(),
                "routes={routes}"
            );
            view.read_with(cx, |form, _| assert_last_choice(form, routes));
        }
    }

    #[gpui::test]
    fn profile_chooser_reveals_a_hidden_group_or_tunnel_before_accepting(
        app: &mut gpui::TestAppContext,
    ) {
        for routes in [false, true] {
            let (view, cx, _) = picker(app, routes);
            cx.simulate_keystrokes("enter end");
            cx.run_until_parked();
            let anchor = cx.debug_bounds("profile-picker").unwrap();
            cx.simulate_event(gpui::ScrollEvent {
                position: anchor.center(),
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(600.))),
                ..Default::default()
            });
            cx.run_until_parked();
            assert!(cx.debug_bounds("profile-option-0").is_some());
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            view.read_with(cx, |form, _| {
                assert_eq!(form.group, None);
                assert_eq!(form.ssh_profile, None);
            });
            assert!(cx.debug_bounds("profile-picker").is_some());
            cx.simulate_keystrokes("enter");
            view.read_with(cx, |form, _| assert_last_choice(form, routes));
        }
    }

    #[gpui::test]
    fn profile_chooser_pages_through_groups_and_tunnels_without_wrapping(
        app: &mut gpui::TestAppContext,
    ) {
        for routes in [false, true] {
            let (view, cx, _) = picker(app, routes);
            cx.simulate_keystrokes("enter pagedown pagedown pagedown enter");
            view.read_with(cx, |form, _| assert_last_choice(form, routes));
            cx.simulate_keystrokes("enter pageup pageup pageup enter");
            view.read_with(cx, |form, _| {
                assert_eq!(form.group, None);
                assert_eq!(form.ssh_profile, None);
            });
        }
    }

    #[gpui::test]
    fn profile_chooser_missing_tunnel_requires_an_explicit_replacement(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _) = picker(app, true);
        let unavailable = Uuid::new_v4();
        view.update(cx, |form, cx| {
            form.ssh_profile = Some(unavailable);
            cx.notify();
        });
        cx.simulate_keystrokes("enter enter");
        assert_eq!(
            view.read_with(cx, |form, _| form.ssh_profile),
            Some(unavailable)
        );
        cx.simulate_keystrokes("down enter");
        view.update_in(cx, |form, window, _| {
            assert!(form.tunnel_focus.is_focused(window));
            assert_eq!(form.ssh_profile, None);
            assert_eq!(form.selected_route_index(), Some(0));
        });
    }

    #[gpui::test]
    fn a_group_search_keeps_the_form_still_and_selects_the_matching_path(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, group) = picker(app, false);
        let scroll = view.read_with(cx, |v, _| v.scroll_handle());
        let offset = scroll.offset();
        let origin = cx.debug_bounds("profile-group").unwrap();
        cx.simulate_keystrokes("enter");
        let popup = cx.debug_bounds("profile-picker").unwrap();
        assert!(popup.bottom() <= origin.top());
        cx.simulate_input("south office");
        cx.run_until_parked();
        assert_eq!(scroll.offset(), offset);
        cx.simulate_keystrokes("enter");
        view.update_in(cx, |form, window, _| {
            assert_eq!(form.group, Some(group));
            assert!(form.group_focus.is_focused(window));
        });
    }

    #[gpui::test]
    fn popup_tracks_the_field_and_mouse_selection_uses_the_filtered_route(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, id) = picker(app, true);
        let trigger = cx.debug_bounds("ssh-tunnel").unwrap();
        cx.simulate_click(trigger.center(), Default::default());
        cx.run_until_parked();
        let popup = cx.debug_bounds("profile-picker").unwrap();
        assert!(popup.top() >= trigger.bottom());
        assert_eq!(popup.left(), trigger.left());
        assert_eq!(popup.size.width, trigger.size.width);
        cx.simulate_resize(size(px(520.), px(425.)));
        cx.run_until_parked();
        let trigger = cx.debug_bounds("ssh-tunnel").unwrap();
        let popup = cx.debug_bounds("profile-picker").unwrap();
        assert_eq!(popup.left(), trigger.left());
        assert!(popup.right() <= px(520.) && popup.bottom() <= px(425.));
        cx.simulate_input("south");
        let hit = cx.debug_bounds("profile-option-0").unwrap();
        assert!(popup.contains(&hit.center()));
        cx.simulate_click(hit.center(), Default::default());
        cx.run_until_parked();
        view.update_in(cx, |form, window, _| {
            assert_eq!(form.ssh_profile, Some(id));
            assert!(form.tunnel_focus.is_focused(window));
        });
    }

    #[gpui::test]
    fn proxy_password_is_only_used_for_its_current_account(app: &mut gpui::TestAppContext) {
        let (view, cx, _) = picker(app, true);
        cx.simulate_keystrokes("enter");
        cx.simulate_input("SOCKS5");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("test-vpn-gateway").is_some());
        view.update_in(cx, |form, window, cx| {
            let inputs = form.inputs(cx);
            assert!(!inputs.contains(&form.vpn_password));
            inputs[0].update(cx, |input, cx| input.set_value("proxy.example:1080", cx));
            inputs[1].read(cx).focus_handle().focus(window, cx);
        });
        cx.simulate_input("user");
        view.update(cx, |form, cx| {
            assert!(form.inputs(cx).contains(&form.vpn_password));
            assert!(form.gateway_for_test(&[], cx).is_err());
            form.vpn_password
                .update(cx, |input, cx| input.set_value("x".repeat(256), cx));
            assert!(form.gateway_for_test(&[], cx).is_err());
            assert!(form.route_password_override(&[], cx).is_err());
            form.vpn_password
                .update(cx, |input, cx| input.set_value("private", cx));
            let (_, secret) = form.gateway_for_test(&[], cx).unwrap();
            assert_eq!(secret.unwrap().expose(), "private");
            assert_eq!(
                form.route_password_override(&[], cx)
                    .unwrap()
                    .unwrap()
                    .expose(),
                "private"
            );
        });
        cx.simulate_keystrokes("ctrl-a backspace");
        cx.run_until_parked();
        view.read_with(cx, |form, cx| {
            assert!(!form.inputs(cx).contains(&form.vpn_password));
            assert!(form.vpn_password.read(cx).value().is_empty());
            assert!(form.gateway_for_test(&[], cx).unwrap().1.is_none());
            assert!(form.route_password_override(&[], cx).unwrap().is_none());
        });
    }

    #[gpui::test]
    fn selecting_wireguard_offers_import_and_a_separate_test_without_password_fields(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _) = picker(app, true);
        cx.simulate_keystrokes("enter");
        cx.simulate_input("wireguard");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let import = cx.debug_bounds("import-wireguard").unwrap();
        let probe = cx.debug_bounds("test-vpn-gateway").unwrap();
        assert!(!import.contains(&probe.center()));
        view.read_with(cx, |form, cx| {
            assert!(!form.inputs(cx).contains(&form.vpn_password));
            assert!(form.gateway_for_test(&[], cx).is_err());
        });
    }

    #[gpui::test]
    fn no_match_and_dismissal_do_not_select_a_route(app: &mut gpui::TestAppContext) {
        let (view, cx, _) = picker(app, true);
        cx.simulate_keystrokes("space");
        cx.simulate_input("nowhere");
        cx.simulate_keystrokes("down enter");
        assert!(cx.debug_bounds("profile-picker").is_some());
        cx.simulate_click(gpui::point(px(10.), px(10.)), Default::default());
        cx.run_until_parked();
        view.update_in(cx, |form, window, cx| {
            assert!(!form.is_dirty(cx));
            assert!(form.tunnel_focus.is_focused(window));
        });
        cx.simulate_keystrokes("down end tab");
        view.update_in(cx, |v, window, cx| {
            assert!(!v.is_dirty(cx));
            assert!(v.tunnel_focus.is_focused(window));
        });
    }

    #[gpui::test]
    fn tab_reveals_the_group_and_route_before_opening_the_picker(app: &mut gpui::TestAppContext) {
        use crate::app::ui::fully_visible;

        for (routes, label, trigger) in [
            (false, i18n_key::COMMON_NAME, "profile-group"),
            (
                true,
                i18n_key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS,
                "ssh-tunnel",
            ),
        ] {
            let (view, cx, _) = picker(app, routes);
            cx.simulate_resize(size(px(850.), px(248.)));
            let (scroll, neighbor) = view.read_with(cx, |form, cx| {
                (
                    form.scroll_handle(),
                    form.fields.field(label).read(cx).focus_handle(),
                )
            });
            cx.run_until_parked();
            // A focused picker must not fight a manual scroll away from it.
            cx.update(|window, _| {
                if routes {
                    scroll.scroll_to_bottom();
                } else {
                    scroll.set_offset(Default::default());
                }
                window.refresh();
            });
            cx.run_until_parked();
            assert!(
                !fully_visible(cx.debug_bounds(trigger).unwrap(), scroll.bounds()),
                "{trigger}"
            );
            cx.update(|window, cx| neighbor.focus(window, cx));
            cx.run_until_parked();
            cx.update(|window, cx| {
                if routes {
                    window.focus_prev(cx);
                } else {
                    window.focus_next(cx);
                }
            });
            cx.run_until_parked();
            let button = cx.debug_bounds(trigger).unwrap();
            assert!(fully_visible(button, scroll.bounds()), "{trigger}");
            cx.simulate_keystrokes("enter");
            let popup = cx.debug_bounds("profile-picker").unwrap();
            assert!(popup.bottom() <= button.top() || popup.top() >= button.bottom());
        }
    }

    #[gpui::test]
    fn tab_continues_past_the_group_picker_without_stopping_in_its_closed_search(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _) = picker(app, false);
        let next = view.update_in(cx, |form, window, cx| {
            window.focus_next(cx);
            let next = window.focused(cx).unwrap();
            form.group_focus.focus(window, cx);
            next
        });
        cx.simulate_keystrokes("enter");
        cx.update(|window, cx| {
            // The surrounding modal traverses the tab stops of this same frame.
            window.dispatch_keystroke(gpui::Keystroke::parse("tab").unwrap(), cx);
            window.focus_next(cx);
            assert!(next.is_focused(window));
        });
    }

    #[gpui::test]
    fn route_search_distinguishes_identical_hosts_without_changing_a_draft_on_escape(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, profile) = picker(app, true);
        cx.simulate_keystrokes("enter");
        cx.simulate_input("west");
        cx.simulate_keystrokes("escape");
        view.update_in(cx, |form, window, cx| {
            assert!(form.tunnel_focus.is_focused(window));
            assert!(!form.is_dirty(cx));
        });
        cx.simulate_keystrokes("enter");
        cx.simulate_input("south gateway.example");
        cx.simulate_keystrokes("enter");
        view.update_in(cx, |form, window, _| {
            assert_eq!(form.ssh_profile, Some(profile));
            assert!(form.tunnel_focus.is_focused(window));
        });
    }
}

fn profile_form(
    app: &mut gpui::TestAppContext,
    source: ProfileSource,
) -> (Entity<ProfileForm>, &mut gpui::VisualTestContext) {
    app.add_window_view(|_, cx| {
        ProfileForm::new(source, vec![], vec![], None, Default::default(), cx)
    })
}

#[gpui::test]
fn testing_a_saved_anyconnect_without_a_password_opens_the_visible_gateway_input(
    app: &mut gpui::TestAppContext,
) {
    use rustterm::config::{AppConfig, CstpGateway, VpnGateway, VpnProfile};
    let id = Uuid::new_v4();
    let config = AppConfig {
        vpn_gateways: vec![VpnProfile {
            id,
            name: "Office".into(),
            gateway: VpnGateway::AnyConnect(CstpGateway {
                url: "https://vpn.example.test".into(),
                username: "employee".into(),
                credential: None,
            }),
        }],
        ..Default::default()
    };
    for kind in [ConnectionKind::Ssh, ConnectionKind::Rdp] {
        let (view, cx) = profile_form(app, kind.into());
        view.update_in(cx, |form, window, cx| {
            window.activate_window();
            form.set_vpn_library(&config);
            form.focus_route(window, cx);
            let index = form
                .route_choices()
                .iter()
                .position(|c| c.title == "Office")
                .unwrap();
            form.select_route(index, cx);
            let Err(error) = form.gateway_for_test(&[], cx) else {
                panic!("missing gateway password should be reported");
            };
            assert!(form.reveal_validation_error(&error, window, cx));
        });
        cx.run_until_parked();
        view.update_in(cx, |form, window, cx| {
            assert!(
                form.inputs(cx).contains(&form.vpn_password),
                "{kind:?} focused a hidden gateway password"
            );
            assert!(form.vpn_password.read(cx).focus_handle().is_focused(window));
            assert!(form.vpn_password.read(cx).validation_message().is_some());
            assert_eq!(form.vpn_editor_id(), Some(id));
            assert!(form.return_to_connection());
        });
        cx.simulate_keystrokes("a b c");
        view.update_in(cx, |form, window, cx| {
            assert!(form.vpn_password.read(cx).validation_message().is_none());
            let (gateway, secret) = form.gateway_for_test(&[], cx).unwrap();
            assert_eq!(gateway, config.vpn_gateways[0].gateway);
            assert_eq!(secret.unwrap().expose(), "abc");
            form.close_vpn_editor(None, window, cx);
            assert!(form.tunnel_focus.is_focused(window));
            assert!(form.gateway_for_test(&[], cx).is_err());
        });
    }
}

#[gpui::test]
fn shared_proxy_edit_drops_the_old_credential_when_disabling_authentication(
    app: &mut gpui::TestAppContext,
) {
    use rustterm::config::{
        AppConfig, CredentialRef, ProxyGateway, ProxyProtocol, VpnGateway, VpnProfile,
    };
    let id = Uuid::new_v4();
    let mut config = AppConfig {
        vpn_gateways: vec![VpnProfile {
            id,
            name: "Office".into(),
            gateway: VpnGateway::Proxy(ProxyGateway {
                protocol: ProxyProtocol::Https,
                endpoint: "office.example:443".into(),
                username: "alice".into(),
                credential: Some(CredentialRef::new()),
            }),
        }],
        ..Default::default()
    };
    let (view, cx) = profile_form(app, ConnectionKind::Telnet.into());
    cx.simulate_resize(size(px(520.), px(560.)));
    view.update_in(cx, |form, window, cx| {
        window.activate_window();
        form.fields
            .field(i18n_key::WORKSPACE_HOST)
            .update(cx, |input, cx| input.set_value("target.example", cx));
        form.set_vpn_library(&config);
        let choices = form.route_choices();
        let index = choices.iter().position(|c| c.title == "Office").unwrap();
        assert_eq!(choices[index].detail.as_deref(), Some("HTTPS CONNECT"));
        form.select_route(index, cx);
        let mut missing_password = config.clone();
        missing_password.vpn_gateways[0]
            .gateway
            .set_credential(None);
        form.set_vpn_library(&missing_password);
        let Err(error) = form.gateway_for_test(&[], cx) else {
            panic!("a synchronized proxy without a local password needs authentication");
        };
        assert!(form.reveal_validation_error(&error, window, cx));
        assert!(form.editing_vpn());
        assert!(form.vpn_password.read(cx).focus_handle().is_focused(window));
        form.close_vpn_editor(None, window, cx);
        form.set_vpn_library(&config);
        form.review_vpn(window, cx);
        assert!(!form.vpn_edit_dirty(cx));
        form.review_step(rustterm::connection_progress::Step::Proxy, window, cx);
        assert!(
            form.inputs(cx)[1]
                .read(cx)
                .focus_handle()
                .is_focused(window)
        );
        let (gateway, secret) = form.gateway_for_test(&[], cx).unwrap();
        assert_eq!(gateway, config.vpn_gateways[0].gateway);
        assert!(secret.is_none());
        form.vpn_password.read(cx).focus_handle().focus(window, cx);
    });
    cx.run_until_parked();
    let button = cx.debug_bounds(ProxyProtocol::Http.name()).unwrap();
    assert!(button.right() <= px(520.));
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("ctrl-v");
    assert!(view.read_with(cx, |form, cx| form.vpn_password.read(cx).is_pasting()));
    cx.simulate_click(button.center(), Default::default());
    cx.update(|_, cx| copy.publish("replacement".into(), cx));
    cx.run_until_parked();
    view.update_in(cx, |form, window, cx| {
        let (gateway, secret) = form.gateway_for_test(&[], cx).unwrap();
        assert_eq!(gateway, config.vpn_gateways[0].gateway);
        assert_eq!(secret.unwrap().expose(), "replacement");
        assert!(form.vpn_password.read(cx).focus_handle().is_focused(window));
        assert!(form.vpn_edit_dirty(cx));
    });
    cx.simulate_click(button.center(), Default::default());
    cx.run_until_parked();
    view.update_in(cx, |form, window, cx| {
        assert!(form.vpn_password.read(cx).value().is_empty());
        assert!(form.vpn_edit_dirty(cx));
        assert!(form.gateway_for_test(&[], cx).is_err());
        form.close_vpn_editor(None, window, cx);
        form.review_vpn(window, cx);
        assert_eq!(
            form.gateway_for_test(&[], cx).unwrap().0,
            config.vpn_gateways[0].gateway
        );
        form.vpn_password
            .update(cx, |input, cx| input.set_value("replacement", cx));
        form.clear_sensitive(cx);
        assert!(form.gateway_for_test(&[], cx).is_err());
        form.inputs(cx)[2].update(cx, |input, cx| input.clear(cx));
        assert!(form.vpn_edit_dirty(cx));
        assert!(form.vpn_password_override(&[], cx).unwrap().is_none());
        form.apply_vpn_edit(&mut config, cx).unwrap();
        form.close_vpn_editor(Some(&config), window, cx);
        let (gateway, secret) = form.gateway_for_test(&[], cx).unwrap();
        assert!(!gateway.requires_credential());
        assert!(gateway.credential().is_none());
        assert!(secret.is_none());
        assert_eq!(form.profile(&[], cx).unwrap().vpn_profile, Some(id));
    });
}

#[gpui::test]
fn pasted_endpoint_is_one_undoable_edit_for_saving_and_testing(app: &mut gpui::TestAppContext) {
    use rustterm::config::Connection;
    let (view, cx) = profile_form(app, ConnectionKind::Telnet.into());
    cx.simulate_resize(size(px(540.), px(580.)));
    view.update_in(cx, |form, window, cx| {
        window.activate_window();
        form.fields
            .field(i18n_key::WORKSPACE_HOST)
            .update(cx, |input, cx| {
                input.set_value("old.example", cx);
                input.focus_handle().focus(window, cx);
            });
        form.fields
            .field(i18n_key::WORKSPACE_PORT)
            .update(cx, |input, cx| input.set_value("2323", cx));
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
            " [2001:db8::1]:8023 ".into(),
        ));
    });
    cx.run_until_parked();
    for (keys, host, port, separate) in [
        ("ctrl-a ctrl-v", "2001:db8::1", 8023, false),
        ("ctrl-z", "old.example", 2323, true),
        ("ctrl-shift-z", "2001:db8::1", 8023, false),
    ] {
        cx.simulate_keystrokes(keys);
        view.update(cx, |form, cx| {
            assert_eq!(form.proxy_test_target(cx).unwrap(), (host.into(), port));
            let Connection::Telnet(settings) = form.profile(&[], cx).unwrap().connection else {
                panic!("expected Telnet")
            };
            assert_eq!((settings.host, settings.port), (host.into(), port));
            assert_eq!(
                form.inputs(cx)
                    .contains(form.fields.field(i18n_key::WORKSPACE_PORT)),
                separate
            );
        });
    }
}

#[gpui::test]
fn automatic_names_use_the_same_destination_for_inline_and_separate_ports(
    app: &mut gpui::TestAppContext,
) {
    use ConnectionKind::*;
    for kind in [Rdp, Ssh, Telnet, Redis, Mysql, Postgres, ClickHouse] {
        let (view, cx) = profile_form(app, kind.into());
        view.update(cx, |form, cx| {
            let host = form.fields.field(i18n_key::WORKSPACE_HOST);
            let port = form.fields.field(i18n_key::WORKSPACE_PORT);
            let default = port.read(cx).value().to_owned();
            for (address, expected) in [
                ("desktop.test", "desktop.test:3390"),
                ("2001:db8::1", "[2001:db8::1]:3390"),
            ] {
                host.update(cx, |input, cx| input.set_value(address, cx));
                port.update(cx, |input, cx| input.set_value("3390", cx));
                assert_eq!(form.profile_name(cx), expected, "{kind:?}");
                port.update(cx, |input, cx| input.set_value(&default, cx));
                assert_eq!(form.profile_name(cx), address);
                host.update(cx, |input, cx| input.set_value(expected, cx));
                assert_eq!(form.profile_name(cx), expected);
            }
            host.update(cx, |input, cx| {
                input.set_value(format!("office.test:{default}"), cx)
            });
            assert_eq!(form.profile_name(cx), "office.test");
            host.update(cx, |input, cx| input.set_value("OFFICE.test.", cx));
            assert_eq!(form.profile_name(cx), "office.test");
            form.fields
                .field(i18n_key::COMMON_NAME)
                .update(cx, |input, cx| input.set_value("Lab", cx));
            assert_eq!(form.profile_name(cx), "Lab");
        });
    }
}

#[gpui::test]
fn inline_addresses_reach_every_host_form_without_guessing_ipv6_ports(
    app: &mut gpui::TestAppContext,
) {
    use ConnectionKind::*;
    use rustterm::config::Connection;
    for kind in [Ssh, Rdp, Redis, Mysql, Postgres, ClickHouse] {
        let (view, cx) = profile_form(app, kind.into());
        view.update(cx, |form, cx| {
            if matches!(kind, Ssh | Rdp) {
                form.fields
                    .field(i18n_key::WORKSPACE_USERNAME)
                    .update(cx, |input, cx| input.set_value("alex", cx));
            }
            let host = form.fields.field(i18n_key::WORKSPACE_HOST);
            let port = form.fields.field(i18n_key::WORKSPACE_PORT);
            port.update(cx, |input, cx| input.set_value("2345", cx));
            for (text, expected, number) in [
                ("server.example:1234", "server.example", 1234),
                ("192.0.2.1:4321", "192.0.2.1", 4321),
                ("2001:db8::22", "2001:db8::22", 2345),
                ("  server.example  ", "server.example", 2345),
                ("  2001:db8::22  ", "2001:db8::22", 2345),
            ] {
                host.update(cx, |input, cx| input.set_value(text, cx));
                assert_eq!(form.inputs(cx).contains(port), number == 2345);
                let actual = match form.profile(&[], cx).unwrap().connection {
                    Connection::Ssh(c) => (c.host, c.port),
                    Connection::Rdp(c) => (c.host, c.port),
                    Connection::Redis(c) => (c.host, c.port),
                    Connection::Mysql(c) | Connection::Postgres(c) | Connection::ClickHouse(c) => {
                        (c.host, c.port)
                    }
                    _ => panic!("unexpected connection kind"),
                };
                assert_eq!(actual, (expected.into(), number));
                assert_eq!(form.proxy_test_target(cx).unwrap(), actual);
                assert_eq!(host.read(cx).value(), text, "preserve the raw edit");
            }
            for invalid in [
                "host:65536",
                "host:0",
                "host:+22",
                "user@host:22",
                "https://host:443",
                "server .example",
                "   ",
            ] {
                host.update(cx, |input, cx| input.set_value(invalid, cx));
                assert!(form.profile(&[], cx).is_err(), "{invalid}");
                assert!(form.proxy_test_target(cx).is_err(), "{invalid}");
            }
        });
    }
}

#[gpui::test]
fn inline_port_excludes_a_rejected_separate_port_until_the_user_needs_it_again(
    app: &mut gpui::TestAppContext,
) {
    for kind in [ConnectionKind::Ssh, ConnectionKind::Rdp] {
        let (view, cx) = profile_form(app, kind.into());
        view.update_in(cx, |form, _, cx| {
            let port = form.fields.field(i18n_key::WORKSPACE_PORT).clone();
            port.update(cx, |field, cx| {
                field.show_rejection(i18n_key::REDIS_TEXT_IS_LIMITED_TO_64_KIB, cx)
            });
            let host = form.fields.field(i18n_key::WORKSPACE_HOST).clone();
            host.update(cx, |field, cx| field.set_value("office.example:2222", cx));
            assert!(form.reveal_rejected_edit(cx).is_none());
            assert_eq!(form.proxy_test_target(cx).unwrap().1, 2222);
            host.update(cx, |field, cx| field.set_value("office.example", cx));
            assert!(form.proxy_test_target(cx).is_err());
            assert_eq!(form.reveal_rejected_edit(cx), Some(port));
        });
    }
}

#[gpui::test]
fn malformed_inline_port_points_to_the_edited_address(app: &mut gpui::TestAppContext) {
    let (view, cx) = profile_form(app, ConnectionKind::Rdp.into());
    view.update_in(cx, |form, window, cx| {
        let host = form.fields.field(i18n_key::WORKSPACE_HOST).clone();
        let port = form.fields.field(i18n_key::WORKSPACE_PORT).clone();
        port.update(cx, |input, cx| input.clear(cx));
        for edit in ["office.example:70000", "office.example:", "[2001:db8::1]:"] {
            host.update(cx, |input, cx| input.set_value(edit, cx));
            assert!(
                !form.inputs(cx).contains(&port),
                "editing an inline port must not bring back the other port field"
            );
            let error = form.profile(&[], cx).unwrap_err();
            assert!(form.reveal_validation_error(&error, window, cx));
            assert!(host.read(cx).focus_handle().is_focused(window));
            assert!(error.to_string().contains("65535"));
        }
    });
}

#[gpui::test]
fn ssh_jump_username_errors_follow_the_edited_field(app: &mut gpui::TestAppContext) {
    let (view, cx) = profile_form(app, ConnectionKind::Ssh.into());
    view.update_in(cx, |form, window, cx| {
        form.fields
            .field(i18n_key::WORKSPACE_HOST)
            .update(cx, |input, cx| input.set_value("target.example", cx));
        let username = form.fields.field(i18n_key::WORKSPACE_USERNAME).clone();
        let jumps = form
            .fields
            .field(i18n_key::CONNECTIONS_JUMP_HOSTS_COMMA_SEPARATED)
            .clone();
        form.select_page(true, window, cx);
        jumps.update(cx, |input, cx| input.set_value("jump.example", cx));
        let error = form.profile(&[], cx).unwrap_err();
        assert!(form.reveal_validation_error(&error, window, cx));
        assert!(form.inputs(cx).contains(&username));
        assert!(username.read(cx).focus_handle().is_focused(window));
        assert!(username.read(cx).validation_message().is_some());

        username.update(cx, |input, cx| input.set_value("alice", cx));
        let profile = form.profile(&[], cx).unwrap();
        let rustterm::config::Connection::Ssh(ssh) = profile.connection else {
            unreachable!()
        };
        assert_eq!(ssh.jump_hosts[0].username, "alice");

        jumps.update(cx, |input, cx| input.set_value("@jump.example", cx));
        let error = form.profile(&[], cx).unwrap_err();
        assert!(form.reveal_validation_error(&error, window, cx));
        assert!(form.inputs(cx).contains(&jumps));
        assert!(jumps.read(cx).focus_handle().is_focused(window));
        assert!(jumps.read(cx).validation_message().is_some());
    });
}

#[gpui::test]
fn proxy_probe_uses_the_first_network_hop_without_target_credentials(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx) = profile_form(app, ConnectionKind::Ssh.into());
    view.update(cx, |form, cx| {
        form.fields
            .field(i18n_key::WORKSPACE_HOST)
            .update(cx, |input, cx| input.set_value("target.example", cx));
        assert_eq!(
            form.proxy_test_target(cx).unwrap(),
            ("target.example".into(), 22)
        );
        form.fields
            .field(i18n_key::WORKSPACE_PORT)
            .update(cx, |input, cx| input.set_value("0", cx));
        assert!(form.proxy_test_target(cx).is_err());
        form.fields
            .field(i18n_key::CONNECTIONS_JUMP_HOSTS_COMMA_SEPARATED)
            .update(cx, |input, cx| input.set_value("[::1]:2222,admin@jump", cx));
        assert_eq!(form.proxy_test_target(cx).unwrap(), ("::1".into(), 2222));
    });
    for (kind, field, url, host, port) in [
        (
            ConnectionKind::Pve,
            i18n_key::PVE_ENDPOINT,
            "https://[::1]:8006",
            "::1",
            8006,
        ),
        (
            ConnectionKind::Elasticsearch,
            i18n_key::ES_ENDPOINT,
            "https://es.example/path",
            "es.example",
            443,
        ),
    ] {
        let (view, cx) = profile_form(app, kind.into());
        view.update(cx, |form, cx| {
            form.fields
                .field(field)
                .update(cx, |input, cx| input.set_value(url, cx));
            assert_eq!(form.proxy_test_target(cx).unwrap(), (host.into(), port));
            form.fields
                .field(field)
                .update(cx, |input, cx| input.set_value("https://user@host", cx));
            assert!(form.proxy_test_target(cx).is_err());
        });
    }
}

#[gpui::test]
fn advanced_routes_are_available_only_for_network_destinations(app: &mut gpui::TestAppContext) {
    for kind in [
        ConnectionKind::Local,
        ConnectionKind::Sqlite,
        ConnectionKind::Redis,
    ] {
        let (view, cx) = profile_form(app, kind.into());
        cx.simulate_resize(size(px(880.), px(530.)));
        view.update_in(cx, |form, window, cx| {
            window.activate_window();
            form.select_page(true, window, cx);
        });
        cx.run_until_parked();
        let route = cx.debug_bounds("ssh-tunnel");
        if kind != ConnectionKind::Redis {
            assert!(route.is_none());
            continue;
        }
        cx.simulate_click(route.unwrap().center(), Default::default());
        cx.run_until_parked();
        cx.simulate_input("wireguard");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("import-wireguard").is_some());
        assert!(cx.debug_bounds("test-vpn-gateway").is_some());
        view.update_in(cx, |form, window, cx| {
            form.select_page(false, window, cx);
            let error = form.profile(&[], cx).unwrap_err();
            assert!(form.reveal_validation_error(&error, window, cx));
            assert!(form.advanced);
            assert!(form.tunnel_focus.is_focused(window));
        });
    }
}

#[gpui::test]
fn database_forms_reveal_rejected_edits_in_display_order(app: &mut gpui::TestAppContext) {
    use ConnectionKind::*;
    for kind in [Mysql, Postgres, ClickHouse, Redis] {
        let (view, cx) = profile_form(app, kind.into());
        view.update(cx, |form, cx| {
            let password = form.credentials.input.clone();
            let database = form
                .fields
                .field(if kind == Redis {
                    i18n_key::REDIS_DATABASE_INDEX
                } else {
                    i18n_key::DATABASE_DATABASE_NAME
                })
                .clone();
            for input in [&password, &database] {
                input.update(cx, |field, cx| {
                    field.show_rejection(i18n_key::REDIS_TEXT_IS_LIMITED_TO_64_KIB, cx)
                });
            }
            assert_eq!(
                form.reveal_rejected_edit(cx),
                Some(password.clone()),
                "{kind:?}"
            );
            password.update(cx, |field, cx| field.clear(cx));
            assert_eq!(form.reveal_rejected_edit(cx), Some(database), "{kind:?}");
        });
    }
}

#[gpui::test]
fn returning_to_a_saved_remote_app_keeps_the_connection_unchanged(app: &mut gpui::TestAppContext) {
    use rustterm::config::{Connection, RdpConfig, RdpRemoteApp};
    let settings = RdpConfig {
        host: "desktop.example".into(),
        username: "operator".into(),
        remote_app: Some(RdpRemoteApp {
            program: "||editor".into(),
            arguments: "notes.txt".into(),
            working_directory: r"C:\Docs".into(),
        }),
        ..Default::default()
    };
    let original = Profile::rdp("Editor", settings.clone());
    let (form, cx) = profile_form(app, original.clone().into());
    cx.update(|window, _| window.activate_window());
    cx.simulate_resize(size(px(960.), px(900.)));
    cx.run_until_parked();
    for (button, desktop) in [("rdp-session-mode-0", true), ("rdp-session-mode-1", false)] {
        let position = cx.debug_bounds(button).unwrap().center();
        cx.simulate_click(position, Default::default());
        cx.run_until_parked();
        form.read_with(cx, |form, cx| {
            let draft = form.profile(std::slice::from_ref(&original), cx).unwrap();
            let Connection::Rdp(config) = draft.connection else {
                panic!("expected an RDP profile")
            };
            assert_eq!(config.remote_app.is_none(), desktop);
            if !desktop {
                assert_eq!(*config, settings);
            }
            assert_eq!(form.is_dirty(cx), desktop, "{button}");
            assert_eq!(form.has_desktop_edits(cx), desktop, "{button}");
        });
    }
}

#[gpui::test]
fn collapsing_rdp_startup_options_keeps_the_pending_path_paste(app: &mut gpui::TestAppContext) {
    let (form, cx) = profile_form(app, ConnectionKind::Rdp.into());
    cx.simulate_resize(size(px(960.), px(800.)));
    let field = form.update_in(cx, |form, window, cx| {
        window.activate_window();
        form.reveal_rdp_field(i18n_key::RDP_STARTUP_DIRECTORY);
        cx.notify();
        form.fields.field(i18n_key::RDP_STARTUP_DIRECTORY).clone()
    });
    cx.run_until_parked();
    let copy = cx.update(|window, cx| {
        field.read(cx).focus_handle().focus(window, cx);
        crate::app::clipboard::SelectionBuffer::Clipboard.request(cx)
    });
    cx.simulate_keystrokes("ctrl-v");
    assert!(field.read_with(cx, |input, _| input.is_pasting()));
    let toggle = cx.debug_bounds("rdp-startup-options").unwrap().center();
    cx.simulate_click(toggle, Default::default());
    cx.run_until_parked();
    cx.update(|_, cx| copy.publish(r"C:\Work".into(), cx));
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert_eq!(field.read(cx).value(), r"C:\Work");
        assert!(field.read(cx).focus_handle().is_focused(window));
    });
    cx.simulate_click(toggle, Default::default());
    cx.run_until_parked();
    form.read_with(cx, |form, cx| assert!(!form.inputs(cx).contains(&field)));
}

#[gpui::test]
fn switching_connection_modes_keeps_an_in_progress_paste_in_its_field(
    app: &mut gpui::TestAppContext,
) {
    for (kind, field, choice, value) in [
        (
            ConnectionKind::Pve,
            i18n_key::PVE_USERNAME,
            i18n_key::PVE_AUTH_API_TOKEN,
            "operator",
        ),
        (
            ConnectionKind::Redis,
            i18n_key::REDIS_DATABASE_INDEX,
            i18n_key::REDIS_CLUSTER,
            "5",
        ),
        (
            ConnectionKind::Rdp,
            i18n_key::RDP_REMOTE_APP_PROGRAM,
            "rdp-session-mode-0",
            "editor",
        ),
        (
            ConnectionKind::Ssh,
            i18n_key::CONNECTIONS_PRIVATE_KEY_PATH,
            i18n_key::WORKSPACE_PASSWORD,
            "identity",
        ),
        (
            ConnectionKind::Elasticsearch,
            i18n_key::WORKSPACE_USERNAME,
            i18n_key::ES_AUTH_NONE,
            "operator",
        ),
    ] {
        let (form, cx) = profile_form(app, kind.into());
        cx.simulate_resize(size(px(960.), px(800.)));
        let input = form.read_with(cx, |form, _| form.fields.field(field).clone());
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        if let Some(initial) = match kind {
            ConnectionKind::Rdp => Some("rdp-session-mode-1"),
            ConnectionKind::Ssh => Some(i18n_key::COMMON_PRIVATE_KEY),
            ConnectionKind::Elasticsearch => Some(i18n_key::ES_AUTH_BASIC),
            _ => None,
        } {
            let button = cx.debug_bounds(initial).unwrap().center();
            cx.simulate_click(button, Default::default());
            cx.run_until_parked();
        }
        cx.update(|window, cx| input.read(cx).focus_handle().focus(window, cx));
        cx.run_until_parked();
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        assert!(
            input.read_with(cx, |field, _| field.is_pasting()),
            "{kind:?} expected paste"
        );
        let button = cx.debug_bounds(choice).unwrap().center();
        cx.simulate_click(button, Default::default());
        cx.run_until_parked();
        cx.update(|_, cx| copy.publish(value.into(), cx));
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(
                form.read(cx).inputs(cx).contains(&input),
                "{kind:?} hid a pending edit"
            );
            assert!(input.read(cx).focus_handle().is_focused(window));
            assert_eq!(input.read(cx).value(), value);
        });
        cx.simulate_click(button, Default::default());
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(!form.read(cx).inputs(cx).contains(&input));
            assert!(
                !input.read(cx).focus_handle().is_focused(window),
                "{kind:?} kept focus on a hidden field"
            );
        });
    }
}

fn tab_from_field(
    form: &Entity<ProfileForm>,
    cx: &mut gpui::VisualTestContext,
    field: &'static str,
    steps: usize,
) -> gpui::ScrollHandle {
    let scroll = form.update_in(cx, |form, window, cx| {
        window.activate_window();
        let scroll = form.scroll_handle();
        form.fields.field(field).update(cx, |input, cx| {
            input.set_scroll_container(scroll.clone());
            input.focus_handle().focus(window, cx);
        });
        scroll
    });
    cx.run_until_parked();
    for _ in 0..steps {
        cx.update(|window, cx| window.focus_next(cx));
        cx.run_until_parked();
    }
    scroll
}

fn activate_visible_control(
    cx: &mut gpui::VisualTestContext,
    scroll: &gpui::ScrollHandle,
    selector: &'static str,
) {
    let bounds = cx.debug_bounds(selector).unwrap();
    assert!(
        crate::app::ui::fully_visible(bounds, scroll.bounds()),
        "{selector} at {bounds:?} outside {:?}",
        scroll.bounds()
    );
    cx.simulate_keystrokes("space");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("space").unwrap(),
    });
    cx.run_until_parked();
}

#[gpui::test]
fn tab_reveals_authentication_choices_in_short_windows(app: &mut gpui::TestAppContext) {
    use i18n_key::*;

    for (kind, before, choice, expected) in [
        (
            ConnectionKind::Ssh,
            WORKSPACE_USERNAME,
            COMMON_PRIVATE_KEY,
            CONNECTIONS_PRIVATE_KEY_PATH,
        ),
        (
            ConnectionKind::Pve,
            PVE_ENDPOINT,
            PVE_AUTH_API_TOKEN,
            PVE_TOKEN_ID,
        ),
        (
            ConnectionKind::Elasticsearch,
            ES_ENDPOINT,
            ES_AUTH_BASIC,
            WORKSPACE_USERNAME,
        ),
    ] {
        let (form, cx) = profile_form(app, kind.into());
        cx.simulate_resize(size(px(850.), px(200.)));
        let scroll = tab_from_field(&form, cx, before, 2);
        activate_visible_control(cx, &scroll, choice);
        form.read_with(cx, |form, cx| {
            assert!(
                form.inputs(cx).contains(form.fields.field(expected)),
                "{choice}"
            );
        });
    }
}

fn mysql_with_saved_password() -> Profile {
    use rustterm::config::{CredentialRef, SqlConfig};
    Profile::mysql(
        "example",
        SqlConfig {
            credential: Some(CredentialRef::new()),
            ..SqlConfig::mysql()
        },
    )
}

#[gpui::test]
fn testing_a_password_replacement_requires_the_same_input_as_saving(
    app: &mut gpui::TestAppContext,
) {
    let saved = [mysql_with_saved_password()];
    let (form, cx) = profile_form(app, saved[0].clone().into());
    let scroll = tab_from_field(&form, cx, i18n_key::DATABASE_DATABASE_USERNAME, 1);
    activate_visible_control(cx, &scroll, "replace-profile-credential");
    form.update_in(cx, |form, window, cx| {
        let Err(save) = form.credential_change(cx) else {
            panic!("saved without a replacement");
        };
        let Err(test) = form.secret_for_test(&saved, cx) else {
            panic!("tested without a replacement");
        };
        assert_eq!(test.to_string(), save.to_string());
        assert!(form.reveal_validation_error(&test, window, cx));
        assert!(
            form.credentials
                .input
                .read(cx)
                .focus_handle()
                .is_focused(window)
        );
    });
    cx.simulate_input("replacement");
    form.read_with(cx, |form, cx| {
        let (reference, secret) = form.secret_for_test(&saved, cx).unwrap();
        assert!(reference.is_none());
        assert_eq!(secret.unwrap().expose(), "replacement");
    });
}

#[gpui::test]
fn testing_without_a_saved_database_password_requires_explicit_removal(
    app: &mut gpui::TestAppContext,
) {
    let saved = [mysql_with_saved_password()];
    let (form, cx) = profile_form(app, saved[0].clone().into());
    let scroll = tab_from_field(&form, cx, i18n_key::DATABASE_DATABASE_USERNAME, 2);
    activate_visible_control(cx, &scroll, "remove-profile-credential");
    form.read_with(cx, |form, cx| {
        let (reference, secret) = form.secret_for_test(&saved, cx).unwrap();
        assert!(reference.is_none());
        assert!(secret.unwrap().expose().is_empty());
    });
    activate_visible_control(cx, &scroll, "discard-profile-credential");
    form.read_with(cx, |form, cx| {
        let (reference, secret) = form.secret_for_test(&saved, cx).unwrap();
        assert_eq!(reference, saved[0].connection.credential_ref());
        assert!(secret.is_none());
    });
}

#[gpui::test]
fn tab_reveals_saved_password_actions_in_short_windows(app: &mut gpui::TestAppContext) {
    let (form, cx) = profile_form(app, mysql_with_saved_password().into());
    cx.simulate_resize(size(px(850.), px(225.)));
    let scroll = form.update_in(cx, |form, window, cx| {
        window.activate_window();
        let scroll = form.scroll_handle();
        for input in form.inputs(cx).iter().chain([&form.credentials.input]) {
            input.update(cx, |input, _| input.set_scroll_container(scroll.clone()));
        }
        form.fields
            .field(i18n_key::DATABASE_DATABASE_USERNAME)
            .read(cx)
            .focus_handle()
            .focus(window, cx);
        scroll
    });
    cx.run_until_parked();
    for (action, advance, dirty) in [
        ("replace-profile-credential", true, true),
        ("discard-profile-credential", true, false),
        ("remove-profile-credential", true, true),
        ("discard-profile-credential", false, false),
        ("replace-profile-credential", false, true),
    ] {
        if advance {
            cx.update(|window, cx| window.focus_next(cx));
        }
        cx.run_until_parked();
        activate_visible_control(cx, &scroll, action);
        form.read_with(cx, |form, cx| {
            assert_eq!(form.is_dirty(cx), dirty, "{action}");
        });
    }
}

#[gpui::test]
fn tab_reveals_the_database_tls_switch_in_short_windows(app: &mut gpui::TestAppContext) {
    use ConnectionKind::*;
    for kind in [Mysql, Postgres, ClickHouse, Redis] {
        let (form, cx) = profile_form(app, kind.into());
        cx.simulate_resize(size(px(850.), px(260.)));
        let database = if kind == Redis {
            i18n_key::REDIS_DATABASE_INDEX
        } else {
            i18n_key::DATABASE_DATABASE_NAME
        };
        let scroll = tab_from_field(&form, cx, database, 1);
        activate_visible_control(cx, &scroll, "database-tls");
        assert!(form.read_with(cx, |form, _| form.database_tls), "{kind:?}");
    }
}

#[gpui::test]
fn clickhouse_tls_port_change_keeps_the_port_undo_history(app: &mut gpui::TestAppContext) {
    let (form, cx) = profile_form(app, ConnectionKind::ClickHouse.into());
    cx.simulate_resize(size(px(960.), px(700.)));
    let port = form.read_with(cx, |form, _| {
        form.fields.field(i18n_key::WORKSPACE_PORT).clone()
    });
    cx.update(|window, cx| {
        window.activate_window();
        port.update(cx, |field, cx| {
            field.set_value("9000", cx);
            field.focus_handle().focus(window, cx);
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("8123");
    let toggle = cx.debug_bounds("database-tls").unwrap();
    cx.simulate_click(toggle.center(), Default::default());
    cx.update(|window, cx| {
        assert_eq!(port.read(cx).value(), "8443");
        port.read(cx).focus_handle().focus(window, cx);
    });
    for (keys, expected) in [
        ("ctrl-z", "8123"),
        ("ctrl-z", "9000"),
        ("ctrl-shift-z", "8123"),
        ("ctrl-shift-z", "8443"),
    ] {
        cx.simulate_keystrokes(keys);
        port.read_with(cx, |field, _| assert_eq!(field.value(), expected));
    }
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("9000");
    cx.simulate_click(toggle.center(), Default::default());
    port.read_with(cx, |field, _| assert_eq!(field.value(), "9000"));
}

#[gpui::test]
fn redis_cluster_uses_zero_without_erasing_the_single_node_database(
    app: &mut gpui::TestAppContext,
) {
    let profile = Profile::redis(
        "cache",
        RedisConfig {
            database: 7,
            credential: Some(rustterm::config::CredentialRef::new()),
            ..Default::default()
        },
    );
    let (form, cx) = profile_form(app, profile.into());
    cx.simulate_resize(size(px(960.), px(700.)));
    form.update_in(cx, |form, _, cx| {
        assert!(!form.inputs(cx).contains(&form.credentials.input));
        form.fields
            .field(i18n_key::REDIS_SENTINEL_SERVICE_NAME)
            .update(cx, |input, cx| input.set_value("primary", cx));
    });
    cx.run_until_parked();
    for (choice, topology, database) in [
        (i18n_key::REDIS_CLUSTER, RedisTopology::Cluster, 0),
        (i18n_key::REDIS_SENTINEL, RedisTopology::Sentinel, 7),
        (i18n_key::REDIS_CLUSTER, RedisTopology::Cluster, 0),
        (i18n_key::REDIS_STANDALONE, RedisTopology::Standalone, 7),
    ] {
        let bounds = cx.debug_bounds(choice).expect("topology choice");
        cx.simulate_click(bounds.center(), Default::default());
        form.read_with(cx, |form, cx| {
            let config = form.redis_config(&[], cx).unwrap();
            assert_eq!(config.topology, topology);
            assert_eq!(config.database, database);
            assert_eq!(
                form.inputs(cx)
                    .contains(form.fields.field(i18n_key::REDIS_DATABASE_INDEX)),
                topology != RedisTopology::Cluster
            );
        });
    }
}

#[gpui::test]
fn pasted_elasticsearch_url_keeps_the_raw_edit_and_uses_one_target(app: &mut gpui::TestAppContext) {
    let (form, cx) = profile_form(app, ConnectionKind::Elasticsearch.into());
    let url = "https://search.example:9200/cluster";
    let pasted = format!("\u{3000}{url} ");
    form.update_in(cx, |form, window, cx| {
        window.activate_window();
        form.focus(window, cx);
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(pasted.clone()));
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-a ctrl-v");
    form.update_in(cx, |form, window, cx| {
        form.select_page(true, window, cx);
        assert!(
            form.inputs(cx)
                .contains(form.fields.field(i18n_key::ES_CA_FILE))
        );
        let saved = form.profile(&[], cx).unwrap();
        assert_eq!(saved.name, "search.example:9200");
        let rustterm::config::Connection::Elasticsearch(config) = saved.connection else {
            panic!("expected Elasticsearch")
        };
        assert_eq!(config.endpoint, url);
        assert_eq!(
            form.proxy_test_target(cx).unwrap(),
            ("search.example".into(), 9200)
        );
        assert_eq!(form.fields.get(i18n_key::ES_ENDPOINT, cx), pasted);
    });
}

#[gpui::test]
fn elasticsearch_http_omits_the_ca_and_https_restores_the_draft(app: &mut gpui::TestAppContext) {
    let original = Profile::elasticsearch(
        "search",
        ElasticsearchConfig {
            endpoint: "https://example.invalid:9200".into(),
            ca_file: Some("node-ca.pem".into()),
            ..Default::default()
        },
    );
    let (form, cx) = profile_form(app, original.into());
    for (url, tls) in [
        ("http://example.invalid:9200", false),
        ("HTTPS://example.invalid:9200", true),
    ] {
        form.update_in(cx, |form, window, cx| {
            form.select_page(false, window, cx);
            form.fields
                .field(i18n_key::ES_ENDPOINT)
                .update(cx, |input, cx| input.set_value(url, cx));
            form.select_page(true, window, cx);
            let config = form.elasticsearch_config(&[], cx).unwrap();
            assert_eq!(config.ca_file, tls.then(|| PathBuf::from("node-ca.pem")));
            assert_eq!(
                form.inputs(cx)
                    .contains(form.fields.field(i18n_key::ES_CA_FILE)),
                tls
            );
            form.focus(window, cx);
            let ca_error = field_error(i18n_key::ES_CA_FILE, i18n_key::ES_INVALID_CA);
            assert_eq!(form.reveal_validation_error(&ca_error, window, cx), tls);
            assert!(form.advanced);
            let first = if tls {
                i18n_key::ES_CA_FILE
            } else {
                i18n_key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS
            };
            assert!(
                form.fields
                    .field(first)
                    .read(cx)
                    .focus_handle()
                    .is_focused(window)
            );
        });
    }
}

#[gpui::test]
fn choosing_a_sqlite_file_preserves_the_previous_path_and_undo_history(
    app: &mut gpui::TestAppContext,
) {
    check_path_history(
        app,
        ConnectionKind::Sqlite.into(),
        i18n_key::DATABASE_DATABASE_FILE,
    );
}

#[gpui::test]
fn choosing_an_ssh_key_preserves_the_previous_path_and_undo_history(
    app: &mut gpui::TestAppContext,
) {
    use rustterm::config::{AuthMethod, SshConfig};
    let profile = Profile::ssh(
        "server",
        SshConfig {
            host: "host.example".into(),
            username: "user".into(),
            auth: AuthMethod::UnboundPrivateKey,
            ..Default::default()
        },
    );
    check_path_history(app, profile.into(), i18n_key::CONNECTIONS_PRIVATE_KEY_PATH);
}

fn check_path_history(app: &mut gpui::TestAppContext, source: ProfileSource, key: &'static str) {
    let (form, cx) = profile_form(app, source);
    let directory = std::env::current_dir().unwrap();
    let draft = directory.join("draft.db");
    let picked = directory.join("chosen.db");
    let field = form.read_with(cx, |form, _| form.fields.field(key).clone());
    let path =
        |cx: &gpui::VisualTestContext| field.read_with(cx, |input, _| PathBuf::from(input.value()));
    cx.update(|window, cx| {
        window.activate_window();
        field.read(cx).focus_handle().focus(window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input(&draft.display().to_string());
    assert_eq!(path(cx), draft);
    cx.update(|window, cx| window.focus_next(cx));
    let mut choose = |paths| {
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        assert!(cx.cx.did_prompt_for_paths());
        cx.cx.simulate_path_prompt_response(|_| paths);
        cx.run_until_parked();
    };
    choose(None);
    choose(Some(vec![picked.clone()]));
    assert_eq!(path(cx), picked);
    assert!(cx.update(|window, cx| field.read(cx).focus_handle().is_focused(window)));
    cx.simulate_keystrokes("ctrl-z");
    assert_eq!(path(cx), draft);
    cx.simulate_keystrokes("ctrl-z");
    assert!(!form.read_with(cx, |form, cx| form.is_dirty(cx)));
    cx.simulate_keystrokes("ctrl-shift-z ctrl-shift-z");
    assert_eq!(path(cx), picked);
}

#[gpui::test]
fn sqlite_feedback_applies_only_to_the_selected_file(app: &mut gpui::TestAppContext) {
    let (form, cx) = profile_form(app, ConnectionKind::Sqlite.into());
    for error in [false, true] {
        form.update_in(cx, |form, _, cx| {
            if error {
                form.sqlite_error =
                    Some(i18n_key::DATABASE_CHOOSE_AN_ABSOLUTE_LOCAL_SQLITE_FILE_PATH.into());
            } else {
                form.sqlite_notice = Some(rustterm::msg!(
                    i18n_key::DATABASE_DATABASE_CREATED_CANCELLING_THIS_CONNECTION_DOES_NOT_DELETE_THE_FILE,
                    name = "first.db"
                ));
            }
            form.fields
                .field(i18n_key::COMMON_NAME)
                .update(cx, |input, cx| input.insert_text("name", cx));
        });
        cx.run_until_parked();
        form.update_in(cx, |form, _, cx| {
            assert!(form.sqlite_error.is_some() || form.sqlite_notice.is_some());
            form.fields
                .field(i18n_key::DATABASE_DATABASE_FILE)
                .update(cx, |input, cx| input.insert_text("other.db", cx));
        });
        cx.run_until_parked();
        form.read_with(cx, |form, _| {
            assert!(form.sqlite_error.is_none() && form.sqlite_notice.is_none());
        });
    }
}

#[test]
fn raw_drafts_detect_invalid_text_hidden_fields_and_empty_rows() {
    let initial = ConnectionDraft {
        fields: vec!["22".into(), "/keys/old".into()],
        ..ConnectionDraft::default()
    };
    let mut draft = initial.clone();
    draft.fields[0] = "invalid port".into();
    assert_ne!(draft, initial);
    draft = initial.clone();
    draft.fields[1] = "/keys/new".into();
    assert_ne!(draft, initial); // The key remains part of the draft in password mode.
    draft = initial.clone();
    draft.arguments.push(String::new());
    assert_ne!(draft, initial); // An empty argument is not an absent argument.
    draft.arguments.clear();
    assert_eq!(draft, initial);
    draft.environment.push((String::new(), String::new()));
    assert_ne!(draft, initial); // An incomplete row must still trigger draft protection.
    draft = initial.clone();
    draft.ssh_auth = SshAuthentication::PrivateKey;
    assert_ne!(draft, initial);
    draft = initial.clone();
    draft.shell_integration = !initial.shell_integration;
    assert_ne!(draft, initial);
    draft = initial.clone();
    draft.production_protection = true;
    assert_ne!(draft, initial);
    draft = initial.clone();
    draft.database_tls = true;
    assert_ne!(draft, initial);
    draft = initial.clone();
    draft.sqlite_read_only = true;
    assert_ne!(draft, initial);
    draft = initial.clone();
    draft.ssh_profile = Some(Uuid::from_u128(23));
    assert_ne!(draft, initial);
}

#[test]
fn imported_control_characters_are_not_rewritten_by_an_unrelated_edit() {
    let original = "line one\nline two\tvalue\u{1b}";
    assert_eq!(preserve_text("line one line two value", original), original);
    assert_eq!(preserve_text("replacement", original), "replacement");
    let path = PathBuf::from("directory\r\nname");
    assert_eq!(preserved_path("directory name", Some(&path)), path);
}

fn startup_form(
    app: &mut gpui::TestAppContext,
) -> (Entity<ProfileForm>, &mut gpui::VisualTestContext) {
    let local = rustterm::config::LocalConfig {
        args: vec!["old".into()],
        env: [("MODE".into(), "test".into())].into(),
        ..Default::default()
    };
    let (form, cx) = profile_form(app, Profile::local("Build", local).into());
    cx.simulate_resize(size(px(960.), px(800.)));
    form.update_in(cx, |form, window, cx| {
        window.activate_window();
        form.select_page(true, window, cx);
    });
    cx.run_until_parked();
    (form, cx)
}

#[gpui::test]
fn double_clicking_remove_keeps_the_following_local_startup_row(app: &mut gpui::TestAppContext) {
    for (remove, add) in [
        (
            i18n_key::CONNECTIONS_REMOVE_ARGUMENT,
            i18n_key::CONNECTIONS_ADD_ARGUMENT,
        ),
        (
            i18n_key::CONNECTIONS_REMOVE_ENVIRONMENT_VARIABLE,
            i18n_key::CONNECTIONS_ADD_VARIABLE,
        ),
    ] {
        let (form, cx) = startup_form(app);
        let first = cx.debug_bounds(remove).unwrap().center();
        let plus = cx.debug_bounds(add).unwrap().center();
        cx.simulate_click(plus, Default::default());
        cx.run_until_parked();
        cx.simulate_input("SECOND");
        cx.simulate_click(first, Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds(remove).unwrap().contains(&first));
        crate::app::second_click(cx, first);
        cx.simulate_input("2");
        form.read_with(cx, |form, cx| {
            let config = form.local_config(cx).unwrap();
            assert_eq!(config.args.len(), 1);
            assert_eq!(config.env.len(), 1);
            if remove == i18n_key::CONNECTIONS_REMOVE_ARGUMENT {
                assert_eq!(config.args[0], "SECOND2");
            } else {
                assert!(config.env.contains_key("SECOND2"));
            }
        });
    }
}

#[gpui::test]
fn changing_local_startup_rows_waits_for_a_pending_paste(app: &mut gpui::TestAppContext) {
    for (button, rows) in [
        (i18n_key::CONNECTIONS_ADD_ARGUMENT, (2, 1)),
        (i18n_key::CONNECTIONS_ADD_VARIABLE, (1, 2)),
        (i18n_key::CONNECTIONS_REMOVE_ARGUMENT, (0, 1)),
        (i18n_key::CONNECTIONS_REMOVE_ENVIRONMENT_VARIABLE, (1, 0)),
    ] {
        let (form, cx) = startup_form(app);
        let argument = form.read_with(cx, |form, _| form.arguments[0].value.clone());
        let copy = cx.update(|window, cx| {
            argument.read(cx).focus_handle().focus(window, cx);
            crate::app::clipboard::SelectionBuffer::Clipboard.request(cx)
        });
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        assert!(argument.read_with(cx, |input, _| input.is_pasting()));
        let target = cx.debug_bounds(button).unwrap().center();
        cx.simulate_click(target, Default::default());
        cx.update(|_, cx| copy.publish("--verbose".into(), cx));
        cx.run_until_parked();
        form.read_with(cx, |form, cx| {
            let local = form.local_config(cx).unwrap();
            assert_eq!(local.args, ["--verbose"], "{button}");
            assert_eq!(local.env["MODE"], "test");
        });
        cx.simulate_click(target, Default::default());
        cx.run_until_parked();
        form.read_with(cx, |form, _| {
            assert_eq!(
                (form.arguments.len(), form.environment.len()),
                rows,
                "{button}"
            );
        });
    }
}

#[gpui::test]
fn renaming_a_local_connection_preserves_multiline_arguments_and_environment(
    app: &mut gpui::TestAppContext,
) {
    use rustterm::config::{Connection, LocalConfig};
    let mut local = LocalConfig {
        args: vec!["first\r\nsecond".into(), "one\r\n\r\ntwo".into()],
        env: [("NOTES".into(), "line 1\r\nline 2".into())].into(),
        ..Default::default()
    };
    let profile = Profile::local("Original", local.clone());
    let (form, cx) = profile_form(app, profile.into());
    form.update(cx, |form, cx| {
        form.fields
            .field(i18n_key::COMMON_NAME)
            .update(cx, |input, cx| input.set_value("Renamed", cx));
        let saved = form.profile(&[], cx).unwrap();
        assert_eq!(saved.name, "Renamed");
        assert_eq!(saved.connection, Connection::Local(local.clone()));
        form.arguments[0]
            .value
            .update(cx, |input, cx| input.set_value("replacement", cx));
        local.args[0] = "replacement".into();
        assert_eq!(
            form.profile(&[], cx).unwrap().connection,
            Connection::Local(local)
        );
    });
}

#[test]
fn malformed_numbers_name_the_field() {
    let error = parse_value::<u16>(i18n_key::WORKSPACE_PORT, "not-a-port").unwrap_err();
    assert_eq!(
        error.to_string(),
        rustterm::trf!(
            i18n_key::CONNECTIONS_INVALID_VALUE_FOR_FIELD,
            field = tr(i18n_key::WORKSPACE_PORT)
        )
    );
    assert!(parse_value::<u16>(i18n_key::WORKSPACE_PORT, "65536").is_err());
    assert_eq!(
        parse_value::<u16>(i18n_key::WORKSPACE_PORT, " 2222 ").unwrap(),
        2222
    );
}
