use super::*;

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
    (reserved, ids)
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
    let (_dir, owner, cx) = workspace(app);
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
        let retry = ws.recovery.retries.get_mut(&ids[0]).unwrap();
        retry.attempts = 5;
        retry.connecting = true;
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
    let (_dir, owner, cx) = workspace(app);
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
    use rustterm::connection_progress::Step;

    let (_dir, owner, cx) = workspace(app);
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
