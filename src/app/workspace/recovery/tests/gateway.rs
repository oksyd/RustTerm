use super::*;
use rustterm::{config::VpnGateway, connection_progress::Step};

fn failed_pair(
    owner: &Entity<Workspace>,
    cx: &mut gpui::VisualTestContext,
    auth: AuthMethod,
) -> (tokio::net::TcpSocket, [usize; 2]) {
    use rustterm::config::TelnetConfig;

    let reserved = tokio::net::TcpSocket::new_v4().unwrap();
    reserved.bind(([127, 0, 0, 1], 0).into()).unwrap();
    let gateway = Profile::ssh(
        "Gateway",
        SshConfig {
            host: "127.0.0.1".into(),
            port: reserved.local_addr().unwrap().port(),
            username: "test".into(),
            auth,
            ..Default::default()
        },
    );
    let ids = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.config.settings.auto_reconnect = false;
        ws.config.profiles.push(gateway.clone());
        ["First", "Second"].map(|name| {
            let profile = Profile::telnet(
                name,
                TelnetConfig {
                    host: "destination.invalid".into(),
                    ssh_profile: Some(gateway.id),
                    ..Default::default()
                },
            );
            ws.config.profiles.push(profile.clone());
            ws.open_profile(profile, None, window, cx);
            if ws.modal_in(window).is_some() {
                sign_in(ws, window, cx);
            }
            ws.primary.focused()
        })
    });
    wait_for_failures(owner, cx, &ids);
    (reserved, ids)
}

pub(super) fn wait_for_failures(
    owner: &Entity<Workspace>,
    cx: &mut gpui::VisualTestContext,
    ids: &[usize],
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        if owner.read_with(cx, |ws, cx| {
            ids.iter().all(|id| ws.panes[id].connection_failed(cx))
        }) {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
        cx.background_executor
            .advance_clock(Duration::from_millis(30));
    }
}

fn failed_targets<const N: usize>(
    owner: &Entity<Workspace>,
    cx: &mut gpui::VisualTestContext,
) -> ([tokio::net::TcpSocket; N], [usize; N]) {
    use rustterm::config::TelnetConfig;

    let sockets = std::array::from_fn(|_| {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind(([127, 0, 0, 1], 0).into()).unwrap();
        socket
    });
    let ids = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.config.settings.auto_reconnect = false;
        sockets.each_ref().map(|socket| {
            let port = socket.local_addr().unwrap().port();
            let profile = Profile::telnet(
                format!("Target {port}"),
                TelnetConfig {
                    host: "127.0.0.1".into(),
                    port,
                    ..Default::default()
                },
            );
            ws.config.profiles.push(profile.clone());
            ws.open_profile(profile, None, window, cx);
            ws.primary.focused()
        })
    });
    wait_for_failures(owner, cx, &ids);
    (sockets, ids)
}

#[gpui::test]
fn detached_diagnosis_defers_automatic_retry_until_the_editor_closes(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app);
    let (_sockets, [id]) = failed_targets(&owner, cx);
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let tab = ws.primary.selected().unwrap().id;
        ws.move_dragged_tab(tab, None, None, window, cx);
    });
    cx.run_until_parked();
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.review_connection(id, window, cx);
        assert!(ws.retry_on_save(cx).is_some());
        ws.config.settings.auto_reconnect = true;
        ws.recovery.retry_ready(
            id,
            false,
            false,
            true,
            Instant::now() - Duration::from_secs(3),
        );
        ws.reconnect_tick(window, cx);
        assert!(!ws.recovery.retry_in_flight(id));
        ws.dismiss_modal(cx);
        ws.reconnect_tick(window, cx);
        assert!(ws.recovery.retry_in_flight(id));
    });
}

#[gpui::test]
fn independent_retries_prioritize_the_active_pane_within_a_bounded_batch(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app);
    let (_sockets, ids) = failed_targets::<5>(&owner, cx);
    owner.update_in(cx, |ws, window, cx| {
        ws.config.settings.auto_reconnect = true;
        let now = Instant::now();
        for id in ids {
            assert!(ws.may_auto_reconnect(id, cx));
            ws.recovery
                .retry_ready(id, false, false, true, now - Duration::from_secs(3));
        }
        let active = ws.primary.focused();
        ws.reconnect_tick(window, cx);
        let started = |ws: &Workspace| {
            ids.into_iter()
                .filter(|id| {
                    ws.recovery.progress(*id, now) == Some(RetryProgress::LoadingCredentials)
                })
                .collect::<Vec<_>>()
        };
        let first = started(ws);
        assert_eq!(first.len(), 3);
        assert!(first.contains(&active));
        let profile = ws.profile_for_pane(active, cx).unwrap();
        assert_eq!(
            ws.profile_open_action(&profile, window, cx),
            crate::app::workspace::panes::ProfileOpen::Focus(active),
            "opening a session during credential lookup must not launch a second login"
        );
        ws.reconnect_tick(window, cx);
        assert_eq!(started(ws), first);
        ws.stop_pane_retry(active, cx);
        ws.reconnect_tick(window, cx);
        assert_eq!(started(ws).len(), 3);
        assert!(!started(ws).contains(&active));
    });
}

fn vpn_with_ssh_hop() -> [Profile; 2] {
    use rustterm::config::{TelnetConfig, WireGuardGateway};
    let mut hop = Profile::ssh(
        "Jump",
        SshConfig {
            host: "127.0.0.1".into(),
            vpn: Some(VpnGateway::WireGuard(WireGuardGateway {
                endpoint: "127.0.0.1:51820".into(),
                credential: None,
            })),
            ..Default::default()
        },
    );
    hop.vpn_profile = Some(Uuid::new_v4());
    let destination = Profile::telnet(
        "Target",
        TelnetConfig {
            ssh_profile: Some(hop.id),
            ..Default::default()
        },
    );
    [hop, destination]
}

#[gpui::test]
fn pending_login_cannot_follow_a_vpn_rebind(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app);
    owner.update_in(cx, |ws, window, cx| {
        for index in [0, 1] {
            let profiles = vpn_with_ssh_hop();
            ws.config.profiles = profiles.to_vec();
            ws.open_profile(profiles[index].clone(), None, window, cx);
            let modal = ws.modal_in(window).expect("pending login");
            assert!(ws.stale_login(modal, cx).is_none());
            ws.config.profiles[0].vpn_profile = Some(Uuid::new_v4());
            let modal = ws.modal_in(window).expect("pending login");
            assert!(ws.stale_login(modal, cx).is_some());
            ws.dismiss_modal(cx);
        }
    });
}

#[test]
fn saved_positions_do_not_follow_an_ssh_or_direct_vpn_rebind() {
    let mut profiles = vpn_with_ssh_hop();
    let mut open = crate::app::workspace::targets::PaneProfiles::default();
    for (id, profile) in profiles.iter().enumerate() {
        open.bind(id, profile.clone(), &profiles);
    }
    let positions = profiles.each_ref().map(|profile| PanePosition {
        profile: profile.id,
        revision: profile_revision(profile, &profiles),
        ..Default::default()
    });
    assert!(
        positions
            .iter()
            .all(|pos| profile_at_position(pos, &profiles).is_some())
    );
    profiles[0].vpn_profile = Some(Uuid::new_v4());
    for (id, pos) in positions.into_iter().enumerate() {
        assert!(profile_at_position(&pos, &profiles).is_none());
        assert!(!open.route_matches(id, &profiles));
    }
}

#[gpui::test]
fn shared_vpn_groups_direct_and_ssh_routes_but_keeps_other_profiles_separate(
    app: &mut gpui::TestAppContext,
) {
    // No imported configuration. All attempts stop at the VPN before opening a socket.
    check_shared_gateway(
        app,
        VpnGateway::WireGuard(rustterm::config::WireGuardGateway {
            endpoint: "127.0.0.1:51820".into(),
            credential: None,
        }),
        Step::Vpn,
    );
}

#[gpui::test]
fn shared_proxy_failure_reviews_the_proxy_for_direct_and_ssh_routes(
    app: &mut gpui::TestAppContext,
) {
    use rustterm::config::{ProxyGateway, ProxyProtocol};
    let reserved = tokio::net::TcpSocket::new_v4().unwrap();
    reserved.bind(([127, 0, 0, 1], 0).into()).unwrap();
    check_shared_gateway(
        app,
        VpnGateway::Proxy(ProxyGateway {
            protocol: ProxyProtocol::Socks5,
            endpoint: reserved.local_addr().unwrap().to_string(),
            username: String::new(),
            credential: None,
        }),
        Step::Proxy,
    );
}

fn check_shared_gateway(app: &mut gpui::TestAppContext, route: VpnGateway, expected: Step) {
    use rustterm::config::{TelnetConfig, VpnProfile};
    let (_dir, owner, ref mut cx) = workspace(app);
    let [direct, other, via_ssh] = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.config.settings.auto_reconnect = false;
        let [shared, separate] = ["Shared", "Separate"].map(|name| {
            let id = Uuid::new_v4();
            ws.config.vpn_gateways.push(VpnProfile {
                id,
                name: name.into(),
                gateway: route.clone(),
            });
            id
        });
        let mut ssh = Profile::ssh(
            "Jump",
            SshConfig {
                host: "127.0.0.1".into(),
                username: "test".into(),
                auth: AuthMethod::Agent { socket: None },
                ..Default::default()
            },
        );
        ssh.vpn_profile = Some(shared);
        let gateway = ssh.id;
        ws.config.profiles.push(ssh);
        let profiles = [
            ("Direct", Some(shared)),
            ("Other", Some(separate)),
            ("Via SSH", None),
        ]
        .map(|(name, vpn)| {
            let mut profile = Profile::telnet(
                name,
                TelnetConfig {
                    host: "destination.invalid".into(),
                    ssh_profile: vpn.is_none().then_some(gateway),
                    ..Default::default()
                },
            );
            profile.vpn_profile = vpn;
            ws.config.profiles.push(profile);
            ws.config.profiles.len() - 1
        });
        ws.config.resolve_vpn_profiles().unwrap();
        profiles.map(|index| {
            ws.open_profile(ws.config.profiles[index].clone(), None, window, cx);
            ws.primary.focused()
        })
    });
    wait_for_failures(&owner, cx, &[direct, other, via_ssh]);
    owner.read_with(cx, |ws, cx| {
        for id in [direct, other, via_ssh] {
            assert_eq!(ws.connection_note(id, cx).unwrap().current, expected);
            assert_eq!(ws.gateway_issue_step(id, cx), Some(expected));
        }
        assert!(ws.grouped_gateway(direct, cx));
        assert!(ws.grouped_gateway(via_ssh, cx));
        assert!(!ws.grouped_gateway(other, cx));
    });
    let review = cx.debug_bounds("gateway-review").unwrap();
    cx.simulate_click(review.center(), Default::default());
    cx.run_until_parked();
    owner.update_in(cx, |ws, _, cx| {
        let Some(Modal::Profile { form, .. }) = &ws.primary.ui.dialog.modal else {
            panic!("expected gateway editor");
        };
        let source = ws
            .pane_profiles
            .current(&via_ssh)
            .unwrap()
            .connection
            .ssh_profile();
        assert_eq!(Some(form.read(cx).id()), source);
        assert_eq!(
            form.read(cx).vpn_editor_id(),
            ws.pane_profiles.vpn_route(via_ssh)
        );
        ws.dismiss_modal(cx);
        cx.notify();
    });
    click_retry(cx);
    wait_for_failures(&owner, cx, &[via_ssh]);
    owner.update_in(cx, |ws, window, cx| {
        ws.reconnect_tick(window, cx);
        assert!(ws.recovery.gateway_retries.is_empty());
        assert!(ws.recovery.stopped.contains_key(&direct));
        assert!(!ws.recovery.stopped.contains_key(&other));

        // Rebinding a route to a different saved gateway at the same address
        // cannot make a previous failure evidence against the new gateway.
        let replacement = ws.pane_profiles.current(&other).unwrap().vpn_profile;
        let target = ws.pane_profiles.current(&direct).unwrap().id;
        let hop = ws
            .pane_profiles
            .current(&via_ssh)
            .unwrap()
            .connection
            .ssh_profile()
            .unwrap();
        for profile in &mut ws.config.profiles {
            if profile.id == target || profile.id == hop {
                profile.vpn_profile = replacement;
            }
        }
        ws.pane_profiles.refresh(&ws.config.profiles);
        assert!(!ws.grouped_gateway(other, cx));
        assert!(!ws.grouped_gateway(direct, cx));
        assert!(!ws.grouped_gateway(via_ssh, cx));
    });
}

fn sign_in(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(Modal::Auth {
        tunnel: Some(route),
        ..
    }) = ws.modal_in(window)
    else {
        panic!("expected SSH login")
    };
    route
        .secret
        .update(cx, |input, cx| input.set_value("test", cx));
    ws.authenticate(window, cx);
    assert!(ws.modal_in(window).is_none());
}

#[gpui::test]
fn an_unreachable_gateway_uses_one_retry_budget_across_its_sessions(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app);
    let (_socket, ids) = failed_pair(&owner, cx, AuthMethod::Agent { socket: None });
    owner.update_in(cx, |ws, window, cx| {
        ws.config.settings.auto_reconnect = true;
        assert!(ws.grouped_gateway(ids[0], cx));
        ws.reconnect_tick(window, cx);
        assert_eq!(
            ws.recovery.retries.len(),
            1,
            "one countdown for one gateway"
        );
        let active = ws.primary.focused();
        assert_eq!(active, ids[1]);
        assert!(
            ws.recovery.retries.contains_key(&active),
            "probe the foreground session first"
        );
        ws.focus_pane(ids[0], window, cx);
        ws.reconnect_tick(window, cx);
        assert_eq!(ws.recovery.retries.len(), 1);
        let retry = ws
            .recovery
            .retries
            .get_mut(&active)
            .expect("changing tabs keeps the existing countdown");
        retry.attempts = 5;
        retry.phase = RetryPhase::Connecting;
        ws.reconnect_tick(window, cx);
        ws.reconnect_tick(window, cx);
        assert!(ws.recovery.retries.is_empty());
        for id in ids {
            assert_eq!(
                ws.recovery.progress(id, Instant::now()),
                Some(RetryProgress::Stopped)
            );
        }
    });
}

fn click_retry(cx: &mut gpui::VisualTestContext) {
    cx.run_until_parked();
    let retry = cx.debug_bounds("gateway-retry").unwrap();
    cx.simulate_click(retry.center(), Default::default());
    cx.run_until_parked();
}

#[gpui::test]
fn cancelling_the_gateway_login_ends_the_batch_immediately(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app);
    let (_socket, _) = failed_pair(&owner, cx, AuthMethod::default());
    click_retry(cx);
    assert!(owner.read_with(cx, |ws, _| matches!(
        ws.primary.ui.dialog.modal,
        Some(Modal::Auth { .. })
    )));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("gateway-retry").is_some());
    owner.update_in(cx, |ws, window, cx| {
        assert!(ws.modal_in(window).is_none());
        assert!(ws.recovery.gateway_retries.is_empty());
        ws.reconnect_tick(window, cx);
        assert!(ws.modal_in(window).is_none());
    });
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn a_recovered_gateway_continues_the_batch_even_if_the_target_refuses_the_channel(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app);
    let (socket, [first, second]) = failed_pair(&owner, cx, AuthMethod::default());
    let path = owner.read_with(cx, |ws, _| ws.path.join("known_hosts.toml"));
    let _server = crate::app::test_ssh::recover_gateway(socket, &path);
    click_retry(cx);
    owner.update_in(cx, |ws, window, cx| {
        assert!(matches!(ws.modal_in(window), Some(Modal::Auth {reconnect: Some(target), ..}) if target.pane() == second));
        ws.reconnect_tick(window, cx);
        sign_in(ws, window, cx);
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        if owner.read_with(cx, |ws, cx| ws.panes[&second].connection_failed(cx)) {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
        cx.background_executor
            .advance_clock(Duration::from_millis(30));
    }
    owner.update_in(cx, |ws, window, cx| {
        assert_eq!(ws.connection_note(second, cx).unwrap().current, Step::Destination);
        assert!(!ws.grouped_gateway(first, cx));
        ws.reconnect_tick(window, cx);
        assert!(matches!(ws.modal_in(window), Some(Modal::Auth {reconnect: Some(target), ..}) if target.pane() == first));
        assert_eq!(ws.panes.len(), 3);
        ws.primary.state.set_locked(true);
        ws.primary.state.set_locked(false);
        ws.reconnect_tick(window, cx);
        assert!(ws.recovery.gateway_retries.is_empty());
    });
}
