use super::super::test_support::workspace;
use super::*;
use rustterm::config::{
    KnownHosts, ProxyGateway, ProxyProtocol, RdpConfig, TelnetConfig, VpnGateway,
};
use rustterm::connection_progress::Step;

fn unavailable_port() -> (tokio::net::TcpSocket, u16) {
    // Reserve the port without listening, so a concurrent test cannot claim it.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind(([127, 0, 0, 1], 0).into()).unwrap();
    let port = socket.local_addr().unwrap().port();
    (socket, port)
}

#[track_caller]
fn await_result(
    cx: &mut gpui::VisualTestContext,
    done: impl FnMut(&mut gpui::VisualTestContext) -> bool,
) {
    await_with_step(cx, Duration::from_millis(30), done);
}

#[track_caller]
fn await_with_step(
    cx: &mut gpui::VisualTestContext,
    step: Duration,
    mut done: impl FnMut(&mut gpui::VisualTestContext) -> bool,
) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "connection failed to settle"
        );
        std::thread::sleep(Duration::from_millis(5));
        cx.background_executor.advance_clock(step);
    }
}

#[track_caller]
fn await_quick_feedback(cx: &mut gpui::VisualTestContext) {
    // Pump terminal frames without charging real worker scheduling time to
    // the virtual deadline. The test controls when the animation advances.
    await_with_step(cx, Duration::ZERO, |cx| {
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.debug_bounds("connection-ready").is_some()
    });
}

fn review_failed_connection(
    owner: &Entity<Workspace>,
    id: usize,
    cx: &mut gpui::VisualTestContext,
) {
    const REVIEW: &str = "review-connection-settings";
    // The session can fail on its worker before the window paints the review button.
    await_result(cx, |cx| {
        owner.read_with(cx, |ws, cx| ws.panes[&id].connection_failed(cx))
            && cx.debug_bounds(REVIEW).is_some()
    });
    let review = cx.debug_bounds(REVIEW).expect("review connection settings");
    cx.simulate_click(review.center(), Default::default());
    cx.run_until_parked();
}

fn ssh_password_profile(port: u16, credential: Option<CredentialRef>) -> Profile {
    Profile::ssh(
        "SSH",
        SshConfig {
            host: "127.0.0.1".into(),
            port,
            username: "test".into(),
            auth: AuthMethod::Password { credential },
            ..Default::default()
        },
    )
}

#[gpui::test]
fn login_password_rejection_requests_fresh_input_only_for_the_rejected_reference(
    app: &mut gpui::TestAppContext,
) {
    use russh::{
        keys::{Algorithm, PrivateKey},
        server,
    };
    struct Reject(tokio::sync::oneshot::Receiver<()>);
    impl server::Handler for Reject {
        type Error = russh::Error;

        async fn auth_password(&mut self, _: &str, _: &str) -> Result<server::Auth, Self::Error> {
            let _ = (&mut self.0).await;
            Ok(server::Auth::reject())
        }
    }

    let (_dir, owner, ref mut cx) = workspace(app, Default::default());
    let (socket, port) = unavailable_port();
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    let path = owner.read_with(cx, |ws, _| ws.path.join("known_hosts.toml"));
    KnownHosts::trust_and_save(
        path,
        "127.0.0.1",
        port,
        key.public_key().algorithm().as_ref(),
        &key.public_key().to_openssh().unwrap(),
    )
    .unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let listener = runtime.block_on(async { socket.listen(1).unwrap() });
    let (reject, pending) = tokio::sync::oneshot::channel();
    runtime.spawn(async move {
        let mut config = server::Config::default();
        config.keys.push(key);
        config.auth_rejection_time = Duration::ZERO;
        config.auth_rejection_time_initial = Some(Duration::ZERO);
        let (stream, _) = listener.accept().await.unwrap();
        let session = server::run_stream(config.into(), stream, Reject(pending))
            .await
            .unwrap();
        let _ = session.await;
    });
    let profile = ssh_password_profile(port, Some(CredentialRef::new()));
    let id = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.config.profiles.push(profile.clone());
        let slot = ws.reserve_pane(None, None);
        let id = slot.id;
        ws.launch_connection(
            profile.clone(),
            slot,
            Login {
                secret: Secret::new("test".into()),
                secondary: None,
                tunnel: None,
            },
            LaunchMode::Interactive(None),
            window,
            cx,
        );
        id
    });
    await_result(cx, |cx| {
        owner.read_with(cx, |ws, cx| {
            ws.panes[&id].diagnostic_state(cx) == "waiting_authentication"
        })
    });
    cx.background_executor
        .advance_clock(Duration::from_millis(350));
    cx.run_until_parked();
    let authentication = cx
        .debug_bounds("connection-flow-auth")
        .expect("SSH authentication");
    assert!(authentication.contains(&cx.debug_bounds("connection-step-active").unwrap().center()));
    assert!(cx.debug_bounds("connection-flow-target").unwrap().right() <= authentication.left());
    assert!(authentication.right() <= cx.debug_bounds("connection-flow-shell").unwrap().left());
    owner.read_with(cx, |ws, cx| {
        assert_eq!(
            ws.connection_note(id, cx).unwrap().current,
            Step::SshAuthentication
        );
    });
    reject.send(()).unwrap();
    await_result(cx, |cx| cx.debug_bounds("connection-flow-review").is_some());
    let failed = cx.debug_bounds("connection-step-failed").unwrap();
    assert!(
        cx.debug_bounds("connection-flow-auth")
            .unwrap()
            .contains(&failed.center())
    );
    let review = cx.debug_bounds("connection-flow-review").unwrap();
    cx.simulate_click(review.center(), Default::default());
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        let Some(Modal::Profile { form, .. }) = ws.modal_in(window) else {
            panic!("expected SSH settings");
        };
        let inputs = form.read(cx).inputs(cx);
        let focused = inputs
            .iter()
            .find(|input| input.read(cx).focus_handle().is_focused(window))
            .expect("focused SSH input");
        assert_eq!(focused.read(cx).value(), "test", "review the SSH username");
    });
    cx.simulate_keystrokes("escape");
    owner.update_in(cx, |ws, window, cx| {
        assert_eq!(
            ws.connection_note(id, cx).unwrap().current,
            Step::SshAuthentication
        );
        // An unavailable vault makes unintended reads visible without accessing system credentials.
        ws.pending_credentials = 4;
        for same in [true, false] {
            let mut target = profile.clone();
            if !same {
                target = ssh_password_profile(port, Some(CredentialRef::new()));
                target.id = profile.id;
                *ws.config
                    .profiles
                    .iter_mut()
                    .find(|p| p.id == profile.id)
                    .unwrap() = target.clone();
            }
            ws.open_profile(target, Some(id), window, cx);
            let Some(Modal::Auth {
                secret,
                auto_connect,
                ..
            }) = ws.modal_in(window)
            else {
                panic!("expected password prompt")
            };
            assert!(!auto_connect);
            assert!(secret.read(cx).value().is_empty());
            let message = secret.read(cx).validation_message().unwrap().render();
            let expected = if same {
                i18n_key::CONNECTIONS_SSH_PASSWORD_REJECTED
            } else {
                i18n_key::REDIS_THE_CREDENTIAL_SERVICE_IS_BUSY_ENTER_THE_CREDENTIALS_MANUALLY_OR
            };
            assert_eq!(message, tr(expected));
            ws.dismiss_window_modal(window, cx);
        }
    });
}

fn login_write_requested(ws: &Workspace) -> bool {
    ws.notices.latest().is_some_and(|message| {
        message.render()
            == tr(i18n_key::WORKSPACE_THE_CREDENTIAL_SERVICE_IS_BUSY_CREDENTIALS_WILL_BE_USED_FOR)
    })
}

#[test]
fn login_password_redis_service_change_cannot_receive_an_earlier_login() {
    use rustterm::config::{RedisConfig, RedisTopology};
    let original = Profile::redis(
        "Cache",
        RedisConfig {
            topology: RedisTopology::Sentinel,
            sentinel_service: Some("first".into()),
            ..Default::default()
        },
    );
    let mut current = original.clone();
    let Connection::Redis(redis) = &mut current.connection else {
        panic!()
    };
    redis.sentinel_service = Some("second".into());
    assert!(!attach_credential(
        &mut current,
        &original.connection,
        CredentialRef::new()
    ));
    assert!(profile_reference(&current).is_none());
}

#[gpui::test]
fn login_password_desktop_cancel_ignores_a_late_ready_event(app: &mut gpui::TestAppContext) {
    use crate::app::pane::Pane;
    use rustterm::connection_progress::Progress;
    let (_dir, owner, ref mut cx) = workspace(app, Default::default());
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let target = Profile::rdp(
        "Desktop",
        RdpConfig {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            username: "user".into(),
            ..Default::default()
        },
    );
    let ready = owner.update_in(cx, |ws, window, cx| {
        let slot = ws.reserve_pane(None, None);
        ws.config.profiles.push(target.clone());
        ws.pending_credentials = 4;
        ws.launch_connection(
            target.clone(),
            slot,
            Login {
                secret: Secret::new("test".into()),
                ..Login::empty()
            },
            LaunchMode::Interactive(None),
            window,
            cx,
        );
        let (progress, attempt) = Attempt::start(Route::to(&target, None), cx);
        ws.panes.mounted_mut(slot.id).unwrap().ui.attempt = Some(attempt);
        ws.remember_after_login(slot.id, target, Secret::new("test".into()), cx);
        let Pane::Rdp(desktop) = &ws.panes[&slot.id] else {
            panic!()
        };
        desktop.update(cx, |view, cx| view.disconnect_if_running(cx));
        assert!(!desktop.read(cx).is_running());
        progress.enter(|| Progress::connecting(async { Ok::<_, ()>(()) }))
    });
    cx.background_executor.spawn(ready).detach();
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| assert!(!login_write_requested(ws)));
    assert!(cx.debug_bounds("connection-ready").is_none());
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn quick_connection_waits_for_the_first_live_desktop_frame(app: &mut gpui::TestAppContext) {
    use crate::app::pane::PaneEvent;
    use rustterm::connection_progress::Progress;
    let (_dir, owner, ref mut cx) = workspace(app, Default::default());
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let desktop = |cx: &mut gpui::VisualTestContext| {
        owner.update_in(cx, |ws, window, cx| {
            let slot = ws.reserve_pane(None, None);
            let profile = Profile::rdp("Desktop", RdpConfig::default());
            let (progress, attempt) = Attempt::start(Route::to(&profile, None), cx);
            ws.launch_connection(
                profile,
                slot,
                Login::empty(),
                LaunchMode::Interactive(None),
                window,
                cx,
            );
            ws.panes.mounted_mut(slot.id).unwrap().ui.attempt = Some(attempt);
            let crate::app::pane::Pane::Rdp(view) = &ws.panes[&slot.id] else {
                panic!("expected desktop");
            };
            (
                view.clone(),
                view.update(cx, |view, _| view.simulate_desktop()),
                progress.enter(|| Progress::connecting(async { Ok::<_, ()>(()) })),
            )
        })
    };
    let (view, publish, login) = desktop(cx);
    // A delayed notification from a previous run cannot confirm a new attempt.
    view.update(cx, |_, cx| cx.emit(PaneEvent::ConnectionReady));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("connection-ready").is_none(),
        "stale ready event"
    );
    cx.background_executor.spawn(login).detach();
    cx.run_until_parked();
    assert!(cx.debug_bounds("connection-ready").is_none());
    cx.background_executor
        .advance_clock(Duration::from_millis(260));
    publish(1, 255);
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert!(cx.debug_bounds("connection-ready").is_some());
    cx.background_executor
        .advance_clock(Duration::from_millis(250));
    publish(2, 80);
    view.update(cx, |_, cx| cx.notify());
    owner.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert!(cx.debug_bounds("connection-ready").is_none());

    let (slow, publish, login) = desktop(cx);
    cx.background_executor.spawn(login).detach();
    cx.run_until_parked();
    cx.background_executor
        .advance_clock(Duration::from_millis(350));
    publish(1, 255);
    slow.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert!(cx.debug_bounds("connection-ready").is_none());
}

#[gpui::test]
fn login_password_server_confirmation_respects_cancel_and_concurrent_profile_updates(
    app: &mut gpui::TestAppContext,
) {
    use rustterm::connection_progress::Progress;
    let (_dir, owner, ref mut cx) = workspace(app, Default::default());
    let original = CredentialRef::new();
    let target = Profile::rdp(
        "Desktop",
        RdpConfig {
            host: "desktop.invalid".into(),
            username: "user".into(),
            credential: Some(original),
            ..Default::default()
        },
    );
    owner.update_in(cx, |ws, _, _| {
        ws.config.profiles.push(target.clone());
        ws.pending_credentials = 4;
    });
    for action in ["cancel", "replace", "remove", "rename"] {
        let ready = owner.update_in(cx, |ws, _, cx| {
            let pane = ws.primary.focused();
            let (progress, attempt) = Attempt::start(Route::to(&target, None), cx);
            *ws.config
                .profiles
                .iter_mut()
                .find(|p| p.id == target.id)
                .unwrap() = target.clone();
            ws.pane_profiles
                .bind(pane, target.clone(), &ws.config.profiles);
            ws.panes.mounted_mut(pane).unwrap().ui.attempt = Some(attempt);
            ws.remember_after_login(pane, target.clone(), Secret::new("test".into()), cx);
            ws.modal_saving = true;
            progress.enter(|| Progress::connecting(async { Ok::<_, ()>(()) }))
        });
        cx.background_executor.spawn(ready).detach();
        cx.run_until_parked();
        owner.update_in(cx, |ws, _, cx| {
            assert!(
                !login_write_requested(ws),
                "a form commit owns the config snapshot"
            );
            let current = ws
                .config
                .profiles
                .iter_mut()
                .find(|p| p.id == target.id)
                .unwrap();
            let Connection::Rdp(config) = &mut current.connection else {
                panic!()
            };
            match action {
                "cancel" => {
                    ws.panes.mounted_mut(ws.primary.focused()).unwrap().ui = Default::default();
                }
                "replace" => config.credential = Some(CredentialRef::new()),
                "remove" => config.credential = None,
                _ => current.name = "Renamed".into(),
            }
            ws.modal_saving = false;
            cx.notify();
        });
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(login_write_requested(ws), action == "rename", "{action}");
        });
    }
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn login_password_remember_waits_for_each_successful_authentication(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, Default::default());
    let (socket, port) = unavailable_port();
    let path = owner.read_with(cx, |ws, _| ws.path.join("known_hosts.toml"));
    let _server = crate::app::test_ssh::recover_gateway(socket, &path);
    let gateway = ssh_password_profile(port, None);
    let target = Profile::rdp(
        "Desktop",
        RdpConfig {
            host: "desktop.invalid".into(),
            username: "user".into(),
            ssh_profile: Some(gateway.id),
            ..Default::default()
        },
    );
    owner.update_in(cx, |ws, _, _| {
        ws.config.profiles.extend([gateway, target.clone()]);
        ws.config.rdp_views.insert(
            target.id,
            rustterm::config::RdpViewState {
                mode: rustterm::config::RdpViewMode::Fit,
                ..Default::default()
            },
        );
        // Observe each write via the visible busy warning. Never use the real vault.
        ws.pending_credentials = 4;
    });
    for remember_gateway in [false, true] {
        let id = owner.update_in(cx, |ws, window, cx| {
            ws.open_profile(target.clone(), None, window, cx);
            let Some(Modal::Auth {
                secret,
                remember,
                tunnel: Some(tunnel),
                ..
            }) = &mut ws.primary.ui.dialog.modal
            else {
                panic!("expected gateway login")
            };
            secret.update(cx, |input, cx| input.set_value("test", cx));
            tunnel
                .secret
                .update(cx, |input, cx| input.set_value("test", cx));
            *remember = !remember_gateway;
            tunnel.remember = remember_gateway;
            ws.authenticate(window, cx);
            assert!(
                !login_write_requested(ws),
                "saving a credential before authentication"
            );
            ws.primary.focused()
        });
        await_result(cx, |cx| {
            owner.read_with(cx, |ws, cx| ws.panes[&id].connection_failed(cx))
        });
        owner.read_with(cx, |ws, cx| {
            assert_eq!(
                ws.connection_note(id, cx).unwrap().current,
                Step::Destination
            );
            assert_eq!(
                login_write_requested(ws),
                remember_gateway,
                "only the SSH tunnel authenticated before direct-tcpip was refused"
            );
        });
    }
}

fn launch_slow_connection(
    profile: Profile,
    owner: &Entity<Workspace>,
    cx: &mut gpui::VisualTestContext,
) -> usize {
    let id = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        if matches!(profile.connection, Connection::Rdp(_)) {
            ws.config.rdp_views.insert(
                profile.id,
                rustterm::config::RdpViewState {
                    mode: rustterm::config::RdpViewMode::Fit,
                    ..Default::default()
                },
            );
        }
        ws.config.profiles.push(profile.clone());
        let slot = ws.reserve_pane(None, None);
        let id = slot.id;
        ws.launch_connection(
            profile,
            slot,
            Login {
                secret: Secret::new("test".into()),
                secondary: None,
                tunnel: None,
            },
            LaunchMode::Interactive(None),
            window,
            cx,
        );
        assert!(ws.connection_note(id, cx).is_none());
        id
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("connection-flow").is_none());
    cx.background_executor
        .advance_clock(Duration::from_millis(350));
    await_result(cx, |cx| {
        owner.read_with(cx, |ws, cx| ws.connection_note(id, cx).is_some())
    });
    id
}

#[gpui::test]
fn direct_desktop_only_shows_port_and_rdp_and_keeps_cancel(app: &mut gpui::TestAppContext) {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let profile = Profile::rdp(
        "Direct",
        RdpConfig {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            username: "user".into(),
            ..Default::default()
        },
    );
    let (_dir, owner, ref mut cx) = workspace(app, Default::default());
    launch_slow_connection(profile, &owner, cx);
    await_result(cx, |cx| {
        cx.debug_bounds("connection-step-complete").is_some()
    });
    assert!(cx.debug_bounds("connection-flow-gateway").is_none());
    assert!(cx.debug_bounds("connection-flow-ssh-tunnel").is_none());
    let port = cx.debug_bounds("connection-flow-port").unwrap();
    let desktop = cx.debug_bounds("connection-flow-target").unwrap();
    assert!(
        port.right() <= desktop.left(),
        "port {port:?}, desktop {desktop:?}"
    );
    assert!(desktop.contains(&cx.debug_bounds("connection-step-active").unwrap().center()));
    let cancel = cx.debug_bounds("rdp-cancel-connection").unwrap();
    cx.simulate_click(cancel.center(), Default::default());
    await_result(cx, |cx| cx.debug_bounds("rdp-reconnect").is_some());
    assert!(cx.debug_bounds("connection-flow").is_none());
    assert!(cx.debug_bounds("connection-ready").is_none());
}

fn http_proxy(endpoint: std::net::SocketAddr) -> VpnGateway {
    VpnGateway::Proxy(ProxyGateway {
        protocol: ProxyProtocol::Http,
        endpoint: endpoint.to_string(),
        username: String::new(),
        credential: None,
    })
}

fn accept_http_connect(
    listener: std::net::TcpListener,
    cx: &mut gpui::VisualTestContext,
) -> std::net::TcpStream {
    use std::io::{BufRead, BufReader};
    listener.set_nonblocking(true).unwrap();
    let mut accepted = None;
    await_result(cx, |_| {
        accepted = listener.accept().ok();
        accepted.is_some()
    });
    // An unsolicited reply before CONNECT can be rejected by the HTTP client.
    let (stream, _) = accepted.unwrap();
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut request = String::new();
    while !request.ends_with("\r\n\r\n") {
        assert_ne!(reader.read_line(&mut request).unwrap(), 0);
    }
    assert!(request.starts_with("CONNECT "));
    reader.into_inner()
}

#[gpui::test]
fn an_unreachable_jump_host_does_not_mark_the_final_ssh_server_as_failed(
    app: &mut gpui::TestAppContext,
) {
    use std::io::Write;
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let profile = Profile::ssh(
        "Remote",
        SshConfig {
            host: "destination.invalid".into(),
            username: "user".into(),
            jump_hosts: rustterm::config::ssh::parse_jump_hosts("jump.invalid", "tester").unwrap(),
            vpn: Some(http_proxy(listener.local_addr().unwrap())),
            ..Default::default()
        },
    );
    let (_dir, owner, ref mut cx) = workspace(app, Default::default());
    let id = launch_slow_connection(profile, &owner, cx);
    accept_http_connect(listener, cx)
        .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
        .unwrap();
    await_result(cx, |cx| cx.debug_bounds("connection-step-failed").is_some());
    owner.read_with(cx, |ws, cx| {
        let note = ws.connection_note(id, cx).unwrap();
        assert_eq!(note.current, Step::Jump(1));
        assert!(note.detail().contains("HTTP CONNECT"));
        assert!(!note.detail().contains("jump.invalid"));
    });
    let jump = cx.debug_bounds("connection-flow-jump").expect("jump host");
    assert!(jump.contains(&cx.debug_bounds("connection-step-failed").unwrap().center()));
    assert!(jump.right() <= cx.debug_bounds("connection-flow-target").unwrap().left());
}

#[gpui::test]
fn proxy_handshake_advances_to_ssh_and_respects_render_policy(app: &mut gpui::TestAppContext) {
    use std::io::Write;
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let profile = Profile::ssh(
        "Slow",
        SshConfig {
            host: "destination.invalid".into(),
            username: "user".into(),
            vpn: Some(http_proxy(listener.local_addr().unwrap())),
            ..Default::default()
        },
    );
    let (_dir, owner, ref mut cx) = workspace(app, Default::default());
    let id = launch_slow_connection(profile, &owner, cx);
    owner.read_with(cx, |ws, cx| {
        let note = ws.connection_note(id, cx).unwrap();
        assert_eq!(note.current, Step::Proxy);
        assert!(note.label().contains("HTTP CONNECT"));
    });
    assert!(cx.debug_bounds("connection-step-complete").is_none());
    let mut stream = accept_http_connect(listener, cx);
    stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
    await_result(cx, |cx| {
        cx.debug_bounds("connection-step-complete").is_some()
    });
    owner.read_with(cx, |ws, cx| {
        let note = ws.connection_note(id, cx).unwrap();
        assert_eq!(note.current, Step::Ssh);
        assert!(!note.failed && !note.can_review);
        assert!(note.detail().contains(tr(i18n_key::CONNECTIONS_STEP_SSH)));
        assert!(note.detail().starts_with("HTTP CONNECT → "));
        assert!(!note.detail().contains("destination.invalid"));
    });
    assert!(cx.debug_bounds("connection-flow-ssh-tunnel").is_none());
    assert!(cx.debug_bounds("connection-step-pulse").is_some());
    assert!(cx.debug_bounds("review-connection-settings").is_none());
    owner.update(cx, |_, cx| {
        cx.set_reduce_motion(true);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("connection-step-active").is_some());
    assert!(cx.debug_bounds("connection-step-pulse").is_none());
    owner.update_in(cx, |_, window, cx| {
        cx.set_reduce_motion(false);
        crate::app::ui::RenderPolicy::mark_software(window, cx);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("connection-step-active").is_some());
    assert!(cx.debug_bounds("connection-step-pulse").is_none());
    drop(stream);
    await_result(cx, |cx| {
        cx.debug_bounds("review-connection-settings").is_some()
    });
    assert!(cx.debug_bounds("connection-step-active").is_none());
    assert!(cx.debug_bounds("connection-step-complete").is_some());
    let failed = cx
        .debug_bounds("connection-step-failed")
        .expect("failed SSH handshake");
    assert!(
        cx.debug_bounds("connection-flow-target")
            .unwrap()
            .contains(&failed.center())
    );
    assert!(cx.debug_bounds("connection-flow-retry").is_some());
    assert!(cx.debug_bounds("ssh-retry").is_none());
    let dismiss = cx.debug_bounds("connection-flow-dismiss").unwrap();
    cx.simulate_click(dismiss.center(), Default::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("connection-flow").is_none());
    assert!(cx.debug_bounds("review-connection-settings").is_some());
    assert!(cx.debug_bounds("ssh-retry").is_some());
}

#[gpui::test]
fn failed_tunneled_desktop_opens_the_gateway_that_failed(app: &mut gpui::TestAppContext) {
    let (_socket, port) = unavailable_port();
    let route = Profile::ssh(
        "Gateway",
        SshConfig {
            host: "127.0.0.1".into(),
            port,
            username: "gateway-user".into(),
            ..Default::default()
        },
    );
    let profile = Profile::rdp(
        "Desktop",
        RdpConfig {
            host: "desktop.invalid".into(),
            username: "user".into(),
            ssh_profile: Some(route.id),
            ..Default::default()
        },
    );
    let (_dir, owner, ref mut cx) = workspace(app, Default::default());
    cx.simulate_resize(gpui::size(gpui::px(1080.), gpui::px(720.)));
    let id = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.config.profiles.extend([profile.clone(), route.clone()]);
        // GPUI's test window doesn't dispatch native frame callbacks.
        ws.config.rdp_views.insert(
            profile.id,
            rustterm::config::RdpViewState {
                mode: rustterm::config::RdpViewMode::Fit,
                ..Default::default()
            },
        );
        let slot = ws.reserve_pane(None, None);
        let id = slot.id;
        ws.launch_connection(
            profile,
            slot,
            Login {
                secret: Secret::new("test".into()),
                secondary: None,
                tunnel: Some((route.clone(), Secret::new("test".into()))),
            },
            LaunchMode::Interactive(None),
            window,
            cx,
        );
        id
    });
    await_result(cx, |cx| {
        cx.debug_bounds("review-connection-settings").is_some()
    });
    let tunnel = cx
        .debug_bounds("connection-flow-ssh-tunnel")
        .expect("SSH tunnel");
    assert!(tunnel.contains(&cx.debug_bounds("connection-step-failed").unwrap().center()));
    assert!(cx.debug_bounds("connection-step-active").is_none());
    assert!(cx.debug_bounds("connection-step-pulse").is_none());
    owner.read_with(cx, |ws, cx| {
        let path = ws.connection_note(id, cx).unwrap().detail();
        assert!(path.contains(tr(i18n_key::RDP_STAGE_SSH_TUNNEL)));
        assert!(!path.contains("gateway-user"));
    });
    review_failed_connection(&owner, id, cx);
    owner.read_with(cx, |ws, cx| {
        let Some(Modal::Profile { form, .. }) = &ws.primary.ui.dialog.modal else {
            panic!("expected gateway editor")
        };
        assert_eq!(form.read(cx).original.as_ref().unwrap().id, route.id);
    });
    cx.simulate_keystrokes("escape");
    owner.update_in(cx, |ws, window, cx| {
        assert!(ws.primary.ui.dialog.modal.is_none());
        let profile = ws
            .config
            .profiles
            .iter_mut()
            .find(|p| p.id == route.id)
            .unwrap();
        let Connection::Ssh(ssh) = &mut profile.connection else {
            panic!()
        };
        ssh.host = "new-gateway.invalid".into();
        let note = ws.connection_note(id, cx).unwrap();
        assert_eq!(note.current, Step::Ssh);
        assert!(!note.can_review);
        ws.review_connection(id, window, cx);
        assert!(ws.primary.ui.dialog.modal.is_none());
    });
}

#[gpui::test]
fn same_ssh_gateway_failure_is_actionable_once_across_a_desktop_and_database(
    app: &mut gpui::TestAppContext,
) {
    use rustterm::config::{RdpViewMode, RdpViewState, SqlConfig};
    let (_socket, port) = unavailable_port();
    let route = Profile::ssh(
        "Gateway",
        SshConfig {
            host: "127.0.0.1".into(),
            port,
            username: "gateway-user".into(),
            ..Default::default()
        },
    );
    let desktop = Profile::rdp(
        "Desktop",
        RdpConfig {
            host: "desktop.invalid".into(),
            username: "user".into(),
            ssh_profile: Some(route.id),
            ..Default::default()
        },
    );
    let database = Profile::mysql(
        "Reports",
        SqlConfig {
            host: "database.invalid".into(),
            ssh_profile: Some(route.id),
            ..SqlConfig::mysql()
        },
    );
    let (_dir, owner, ref mut cx) = workspace(app, Default::default());
    cx.simulate_resize(gpui::size(gpui::px(1080.), gpui::px(720.)));
    let ids = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        window.activate_window();
        ws.config.settings.auto_reconnect = true;
        ws.config
            .profiles
            .extend([route.clone(), desktop.clone(), database.clone()]);
        ws.config.rdp_views.insert(
            desktop.id,
            RdpViewState {
                mode: RdpViewMode::Fit,
                ..Default::default()
            },
        );
        [desktop, database].map(|profile| {
            let slot = ws.reserve_pane(None, None);
            ws.launch_connection(
                profile,
                slot,
                Login {
                    secret: Secret::new("test".into()),
                    secondary: None,
                    tunnel: Some((route.clone(), Secret::new("test".into()))),
                },
                LaunchMode::Interactive(None),
                window,
                cx,
            );
            slot.id
        })
    });
    await_result(cx, |cx| {
        owner.read_with(cx, |ws, cx| {
            ids.iter().all(|id| ws.panes[id].connection_failed(cx))
        })
    });
    owner.read_with(cx, |ws, cx| {
        for id in ids {
            assert_eq!(ws.connection_note(id, cx).unwrap().current, Step::Ssh);
        }
        assert!(
            ws.may_auto_reconnect(ids[0], cx),
            "retry the failed desktop route"
        );
        assert!(
            !ws.may_auto_reconnect(ids[1], cx),
            "leave the SQL editor disconnected"
        );
    });
    let pause = cx
        .debug_bounds("gateway-pause")
        .expect("one outage for both connections");
    assert!(cx.debug_bounds("connection-flow-retry").is_none());
    cx.simulate_click(pause.center(), Default::default());
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        for id in ids {
            assert_eq!(
                ws.recovery.progress(id, std::time::Instant::now()),
                Some(crate::app::pane::RetryProgress::Stopped)
            );
        }
    });
    let tab = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        let tab = ws.primary.selected().unwrap().id;
        ws.move_dragged_tab(tab, None, None, window, cx);
        tab
    });
    cx.run_until_parked();
    let (handle, permit) = owner.read_with(cx, |ws, _| {
        (
            ws.host_of_tab(tab).unwrap(),
            ws.primary.state.prompts.acquire().unwrap(),
        )
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    other.update(|window, _| window.activate_window());
    other.run_until_parked();
    let review = other.debug_bounds("gateway-review").unwrap();
    other.simulate_click(review.center(), Default::default());
    other.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        assert!(
            ws.primary.ui.dialog.modal.is_none(),
            "do not cover an active confirmation"
        );
        assert!(cx.active_window() == Some(ws.primary.state.handle));
    });
    drop(permit);
    let review = cx.debug_bounds("gateway-review").unwrap();
    cx.simulate_click(review.center(), Default::default());
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        let Some(Modal::Profile { form, .. }) = &ws.primary.ui.dialog.modal else {
            panic!("gateway editor")
        };
        assert_eq!(form.read(cx).original.as_ref().unwrap().id, route.id);
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let retry = cx.debug_bounds("gateway-retry").unwrap();
    cx.simulate_click(retry.center(), Default::default());
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert!(matches!(
            ws.primary.ui.dialog.modal,
            Some(Modal::Auth { .. })
        ));
        assert_eq!(ws.panes.len(), 3, "a retry must reuse the original panes");
    });
}

#[gpui::test]
fn proxy_probe_uses_the_draft_destination_without_logging_in(app: &mut gpui::TestAppContext) {
    use crate::app::forms::ProbeScope;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let profile = Profile::ssh(
        "Server",
        SshConfig {
            host: "saved.invalid".into(),
            port: 2323,
            vpn: Some(http_proxy(listener.local_addr().unwrap())),
            ..Default::default()
        },
    );
    let (resume, paused) = tokio::sync::oneshot::channel();
    let server = runtime.spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut request = String::new();
        while !request.ends_with("\r\n\r\n") {
            assert_ne!(stream.read_line(&mut request).await.unwrap(), 0);
        }
        paused.await.unwrap();
        stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
        request
    });
    let (_dir, owner, ref mut cx) = workspace(app, Default::default());
    let editor = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.config.profiles.push(profile.clone());
        ws.edit_profile(profile.into(), window, cx);
        let Some(Modal::Profile { form, .. }) = &ws.primary.ui.dialog.modal else {
            panic!("expected editor");
        };
        form.clone()
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("draft.invalid");
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        ws.test_profile(ProbeScope::Gateway, window, cx)
    });
    cx.background_executor
        .advance_clock(Duration::from_millis(350));
    await_result(cx, |cx| {
        cx.debug_bounds("connection-flow-gateway").is_some()
    });
    assert!(cx.debug_bounds("connection-flow-target").is_none());
    editor.read_with(cx, |form, cx| {
        let note = form.test.as_ref().unwrap().note(cx).unwrap();
        assert!(note.label().contains("HTTP CONNECT"));
    });
    resume.send(()).unwrap();
    await_result(cx, |cx| {
        editor.read_with(cx, |form, _| {
            form.test.as_ref().is_some_and(|test| !test.is_running())
        })
    });
    editor.read_with(cx, |form, _| {
        let result = form.test.as_ref().unwrap();
        assert!(!result.failed(), "{}", result.message());
        assert!(
            result
                .message()
                .contains(tr(i18n_key::CONNECTIONS_PROXY_TEST_SUCCEEDED))
        );
    });
    assert!(cx.debug_bounds("connection-step-active").is_none());
    let request = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap()
    });
    assert!(request.starts_with("CONNECT draft.invalid:2323 HTTP/1.1\r\n"));
    assert!(!request.to_ascii_lowercase().contains("proxy-authorization"));
}

#[gpui::test]
fn failed_profile_test_returns_to_the_same_draft_and_endpoint(app: &mut gpui::TestAppContext) {
    use crate::app::forms::ProbeScope;
    let (_socket, port) = unavailable_port();
    let profile = Profile::telnet(
        "Test",
        TelnetConfig {
            host: "before.invalid".into(),
            port,
            ..Default::default()
        },
    );
    let (_dir, owner, ref mut cx) = workspace(app, Default::default());
    cx.simulate_resize(gpui::size(gpui::px(1080.), gpui::px(720.)));
    let editor = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.edit_profile(profile.into(), window, cx);
        let Some(Modal::Profile { form, .. }) = &ws.primary.ui.dialog.modal else {
            panic!()
        };
        form.clone()
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("127.0.0.1");
    owner.update_in(cx, |ws, window, cx| {
        assert_eq!(editor.read(cx).inputs(cx)[0].read(cx).value(), "127.0.0.1");
        ws.test_profile(ProbeScope::Destination, window, cx);
    });
    await_result(cx, |cx| {
        editor.read_with(cx, |form, _| {
            form.test.as_ref().is_some_and(|test| test.failed())
        })
    });
    assert!(cx.debug_bounds("connection-step-failed").is_some());
    assert!(cx.debug_bounds("connection-step-pulse").is_none());
    let expected = editor.read_with(cx, |form, cx| {
        let test = form.test.as_ref().unwrap();
        format!("{}\n{}", test.note(cx).unwrap().detail(), test.message())
    });
    let copy = cx
        .debug_bounds(i18n_key::COMMON_COPY_ERROR)
        .expect("copy probe error");
    let feedback = cx.debug_bounds("profile-test-result").unwrap();
    assert!(
        crate::app::ui::fully_visible(copy, feedback),
        "{copy:?} in {feedback:?}"
    );
    cx.simulate_click(copy.center(), Default::default());
    cx.run_until_parked();
    let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(copied, Some(expected));
    let review = cx
        .debug_bounds("review-probe-settings")
        .expect("review failed probe");
    cx.simulate_click(review.center(), Default::default());
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        let Some(Modal::Profile { form, .. }) = &ws.primary.ui.dialog.modal else {
            panic!()
        };
        assert_eq!(form, &editor);
        let inputs = form.read(cx).inputs(cx);
        assert!(inputs[0].read(cx).focus_handle().is_focused(window));
        assert_eq!(inputs[0].read(cx).value(), "127.0.0.1");
        assert_eq!(inputs[1].read(cx).value(), port.to_string());
    });
}

#[gpui::test]
fn a_pve_tunnel_shows_progress_before_the_server_sends_its_host_key(
    app: &mut gpui::TestAppContext,
) {
    use rustterm::config::{PveAuth, PveConfig};
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let gateway = ssh_password_profile(listener.local_addr().unwrap().port(), None);
    let profile = Profile::pve(
        "Cluster",
        PveConfig {
            auth: PveAuth::Password("tester@pam".into()),
            ssh_profile: Some(gateway.id),
            ..Default::default()
        },
    );
    let (_dir, owner, ref mut cx) = workspace(app, Default::default());
    let id = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.config
            .profiles
            .extend([gateway.clone(), profile.clone()]);
        let slot = ws.reserve_pane(None, None);
        ws.launch_connection(
            profile,
            slot,
            Login {
                secret: Secret::new("test".into()),
                secondary: None,
                tunnel: Some((gateway, Secret::new("test".into()))),
            },
            LaunchMode::Interactive(None),
            window,
            cx,
        );
        slot.id
    });
    await_result(cx, |cx| {
        owner.read_with(cx, |ws, _| {
            ws.panes
                .mounted(id)
                .unwrap()
                .ui
                .attempt
                .as_ref()
                .unwrap()
                .current()
                == Some(Step::Ssh)
        })
    });
    cx.background_executor
        .advance_clock(Duration::from_millis(350));
    cx.run_until_parked();
    let tunnel = cx
        .debug_bounds("connection-flow-ssh-tunnel")
        .expect("show the pending Proxmox tunnel");
    assert!(tunnel.contains(&cx.debug_bounds("connection-step-active").unwrap().center()));
    assert!(cx.debug_bounds("connection-flow-target").is_some());
}

#[gpui::test]
fn service_failures_keep_the_failed_step_and_recovery_actions(app: &mut gpui::TestAppContext) {
    use rustterm::config::{
        ElasticsearchConfig, PveAuth, PveConfig, RedisConfig, SqlConfig, SqliteConfig,
    };
    let (_socket, port) = unavailable_port();
    let (dir, owner, ref mut cx) = workspace(app, Default::default());
    for profile in [
        Profile::sqlite(
            "SQLite",
            SqliteConfig {
                path: dir.path().join("absent.sqlite"),
                read_only: true,
                ..Default::default()
            },
        ),
        Profile::mysql(
            "MySQL",
            SqlConfig {
                port,
                ..SqlConfig::mysql()
            },
        ),
        Profile::postgres(
            "Postgres",
            SqlConfig {
                port,
                ..SqlConfig::postgres()
            },
        ),
        Profile::clickhouse(
            "ClickHouse",
            SqlConfig {
                port,
                ..SqlConfig::clickhouse()
            },
        ),
        Profile::elasticsearch(
            "Search",
            ElasticsearchConfig {
                endpoint: format!("http://127.0.0.1:{port}"),
                ..Default::default()
            },
        ),
        Profile::pve(
            "Proxmox VE",
            PveConfig {
                endpoint: format!("https://127.0.0.1:{port}"),
                auth: PveAuth::Password("tester@pam".into()),
                ..Default::default()
            },
        ),
        Profile::redis(
            "Redis",
            RedisConfig {
                host: "127.0.0.1".into(),
                port,
                ..Default::default()
            },
        ),
    ] {
        let name = profile.name.clone();
        let stage = if matches!(profile.connection, Connection::Sqlite(_)) {
            Step::DatabaseFile
        } else {
            Step::Service
        };
        let id = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.config.settings.auto_reconnect = false;
            ws.config.profiles.push(profile.clone());
            let slot = ws.reserve_pane(None, None);
            let secret = if matches!(&profile.connection, Connection::Pve(_)) {
                "test"
            } else {
                ""
            };
            ws.launch_connection(
                profile,
                slot,
                Login {
                    secret: Secret::new(secret.into()),
                    secondary: None,
                    tunnel: None,
                },
                LaunchMode::Interactive(None),
                window,
                cx,
            );
            slot.id
        });
        await_result(cx, |cx| {
            owner.read_with(cx, |ws, cx| ws.panes[&id].connection_failed(cx))
        });
        cx.run_until_parked();
        owner.read_with(cx, |ws, cx| {
            let note = ws
                .connection_note(id, cx)
                .unwrap_or_else(|| panic!("no progress for {name}"));
            assert_eq!(note.current, stage, "{name}");
            assert!(note.failed && note.can_review, "{name}");
        });
        for selector in [
            "connection-step-failed",
            "connection-flow-review",
            "connection-flow-retry",
            "connection-flow-error",
        ] {
            assert!(cx.debug_bounds(selector).is_some(), "{name}: {selector}");
        }
        assert!(
            cx.debug_bounds("service-error").is_none(),
            "{name} duplicate alert"
        );
        if stage == Step::DatabaseFile {
            std::fs::File::create(dir.path().join("absent.sqlite")).unwrap();
            let retry = cx.debug_bounds("connection-flow-retry").unwrap();
            cx.simulate_click(retry.center(), Default::default());
            await_quick_feedback(cx);
            owner.read_with(cx, |ws, cx| {
                assert_eq!(ws.panes[&id].diagnostic_state(cx), "connected")
            });
        } else {
            let dismiss = cx.debug_bounds("connection-flow-dismiss").unwrap();
            cx.simulate_click(dismiss.center(), Default::default());
            cx.run_until_parked();
            assert!(
                cx.debug_bounds("service-error").is_some(),
                "{name} original alert"
            );
        }
        assert!(cx.debug_bounds("connection-flow").is_none(), "{name}");
    }
}

#[gpui::test]
fn a_compact_failure_keeps_the_countdown_visible_and_copies_the_full_error(
    app: &mut gpui::TestAppContext,
) {
    use gpui::{px, size};
    let (_dir, owner, ref mut cx, id, _socket) = failed_telnet(app);
    cx.simulate_resize(size(px(576.), px(270.)));
    cx.background_executor.advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    let status = cx
        .debug_bounds("connection-flow-progress")
        .expect("retry countdown");
    let actions = cx.debug_bounds("retry-now").unwrap();
    let error = cx.debug_bounds("connection-flow-error").unwrap();
    let copy = cx.debug_bounds(i18n_key::COMMON_COPY_ERROR).unwrap();
    assert!(status.bottom() <= actions.top(), "{status:?} {actions:?}");
    assert!(error.bottom() <= actions.top(), "{error:?} {actions:?}");
    assert!(error.contains(&copy.center()));
    cx.simulate_click(copy.center(), Default::default());
    cx.run_until_parked();
    let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
    owner.read_with(cx, |ws, cx| {
        let crate::app::pane::Pane::Terminal(view) = &ws.panes[&id] else {
            panic!("expected a terminal");
        };
        let step = ws.connection_note(id, cx).unwrap().detail();
        let message = view.read(cx).connection_error().unwrap();
        assert_eq!(copied, Some(format!("{step}\n{message}")));
    });
}

#[gpui::test]
fn a_scheduled_retry_keeps_the_failed_route_and_can_be_stopped(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx, id, _socket) = failed_telnet(app);
    cx.background_executor.advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert!(owner.read_with(cx, |ws, _| {
        ws.recovery
            .progress(id, std::time::Instant::now())
            .is_some()
    }));
    assert!(cx.debug_bounds("connection-step-failed").is_some());
    let stop = cx.debug_bounds("retry-stop").expect("stop countdown");
    cx.simulate_click(stop.center(), Default::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("retry-stop").is_none());
    assert!(cx.debug_bounds("connection-step-failed").is_some());
    assert!(cx.debug_bounds("connection-flow-retry").is_some());
}

#[gpui::test]
fn dismissing_the_ssh_card_keeps_stop_and_retry_available_in_the_header(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx, id, _socket) = failed_terminal(app, |port| {
        Profile::ssh(
            "SSH",
            SshConfig {
                host: "127.0.0.1".into(),
                port,
                username: "demo".into(),
                auth: AuthMethod::Agent { socket: None },
                ..Default::default()
            },
        )
    });
    cx.background_executor.advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert!(cx.debug_bounds("retry-stop").is_some());
    assert!(cx.debug_bounds("ssh-stop-retry").is_none());
    let dismiss = cx.debug_bounds("connection-flow-dismiss").unwrap();
    cx.simulate_click(dismiss.center(), Default::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("connection-flow").is_none());
    let stop = cx
        .debug_bounds("ssh-stop-retry")
        .expect("stop in SSH header");
    cx.simulate_click(stop.center(), Default::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("ssh-stop-retry").is_none());
    let retry = cx.debug_bounds("ssh-retry").expect("retry in SSH header");
    cx.simulate_click(retry.center(), Default::default());
    await_result(cx, |cx| cx.debug_bounds("connection-step-failed").is_some());
    assert!(cx.debug_bounds("ssh-retry").is_none());
    owner.read_with(cx, |ws, _| assert_eq!(ws.primary.focused(), id));
}

type FailedTerminal = (
    tempfile::TempDir,
    Entity<Workspace>,
    gpui::VisualTestContext,
    usize,
    tokio::net::TcpSocket,
);

fn failed_telnet(app: &mut gpui::TestAppContext) -> FailedTerminal {
    failed_terminal(app, |port| {
        Profile::telnet(
            "Server",
            TelnetConfig {
                host: "127.0.0.1".into(),
                port,
                ..Default::default()
            },
        )
    })
}

fn failed_terminal(
    app: &mut gpui::TestAppContext,
    profile: impl FnOnce(u16) -> Profile,
) -> FailedTerminal {
    let (socket, port) = unavailable_port();
    let profile = profile(port);
    let (_dir, owner, mut cx) = workspace(app, Default::default());
    let id = owner.update_in(&mut cx, |ws, window, cx| {
        window.activate_window();
        ws.config.profiles.push(profile.clone());
        ws.open_profile(profile.clone(), None, window, cx);
        ws.primary.focused()
    });
    await_result(&mut cx, |cx| {
        owner.read_with(cx, |ws, cx| ws.panes[&id].connection_failed(cx))
    });
    (_dir, owner, cx, id, socket)
}

#[gpui::test]
fn quick_connection_never_replays_when_switching_tabs_or_enabling_motion(
    app: &mut gpui::TestAppContext,
) {
    let (dir, owner, ref mut cx) = workspace(app, Default::default());
    for background in [true, false] {
        let path = dir.path().join(format!("notes-{background}.sqlite"));
        std::fs::File::create(&path).unwrap();
        let profile = Profile::sqlite(
            "Notes",
            rustterm::config::SqliteConfig {
                path,
                ..Default::default()
            },
        );
        let id = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            cx.set_reduce_motion(!background);
            ws.open_profile(profile, None, window, cx);
            let id = ws.primary.focused();
            if background {
                ws.set_active(0, window, cx);
            }
            id
        });
        await_with_step(cx, Duration::ZERO, |cx| {
            owner.read_with(cx, |ws, cx| {
                ws.panes[&id].diagnostic_state(cx) == "connected"
            })
        });
        assert!(cx.debug_bounds("connection-ready").is_none());
        owner.update_in(cx, |ws, window, cx| {
            cx.set_reduce_motion(false);
            ws.switch_session(id, window, cx).unwrap();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("connection-ready").is_none());
    }
}

#[gpui::test]
fn quick_connection_lights_the_active_tab_once_without_delaying_input(
    app: &mut gpui::TestAppContext,
) {
    use std::io::{BufRead, BufReader};

    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let profile = Profile::telnet(
        "Console",
        TelnetConfig {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            ..Default::default()
        },
    );
    let (_dir, owner, ref mut cx) = workspace(app, Default::default());
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        ws.open_profile(profile, None, window, cx);
    });
    await_quick_feedback(cx);
    let tab = cx.debug_bounds("active-workspace-tab").unwrap();
    let ready = cx.debug_bounds("connection-ready").expect("quick feedback");
    let glint = cx.debug_bounds("connection-ready-glint").unwrap();
    assert!(tab.contains(&ready.center()));
    assert_eq!(glint.bottom(), tab.bottom());
    assert!(cx.debug_bounds("connection-flow").is_none());
    cx.simulate_input("quick");
    let (peer, _) = listener.accept().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut received = Vec::new();
    BufReader::new(&peer)
        .read_until(b'k', &mut received)
        .unwrap();
    assert!(received.ends_with(b"quick"));

    cx.background_executor
        .advance_clock(Duration::from_millis(90));
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    let later = cx.debug_bounds("connection-ready-glint").unwrap();
    assert!(later.left() > glint.left() && later.right() < tab.right());
    cx.background_executor
        .advance_clock(Duration::from_millis(160));
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    assert_eq!(cx.debug_bounds("active-workspace-tab"), Some(tab));
    assert!(cx.debug_bounds("connection-ready").is_none());
    assert!(cx.debug_bounds("connection-ready-glint").is_none());
}

#[gpui::test]
fn failed_route_retries_in_place_and_a_new_attempt_can_show_its_own_failure(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx, id, socket) = failed_telnet(app);
    await_result(cx, |cx| {
        cx.debug_bounds("review-connection-settings").is_some()
    });
    let first = owner.read_with(cx, |ws, _| {
        ws.panes
            .mounted(id)
            .unwrap()
            .ui
            .attempt
            .as_ref()
            .unwrap()
            .id
    });
    let retry = cx
        .debug_bounds("connection-flow-retry")
        .expect("retry the failed Telnet route");
    assert!(cx.debug_bounds("connection-ready").is_none());
    assert!(cx.debug_bounds("terminal-header-reconnect").is_none());
    cx.simulate_click(retry.center(), Default::default());
    await_result(cx, |cx| {
        owner.read_with(cx, |ws, cx| {
            ws.panes
                .mounted(id)
                .unwrap()
                .ui
                .attempt
                .as_ref()
                .unwrap()
                .id
                != first
                && ws.panes[&id].connection_failed(cx)
        }) && cx.debug_bounds("connection-flow-retry").is_some()
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build()
        .unwrap();
    let _listener = {
        let _entered = runtime.enter();
        socket.listen(1).unwrap()
    };
    let retry = cx.debug_bounds("connection-flow-retry").unwrap();
    cx.simulate_click(retry.center(), Default::default());
    await_quick_feedback(cx);
    assert!(cx.debug_bounds("connection-flow").is_none());
    owner.read_with(cx, |ws, cx| {
        assert_eq!(ws.panes[&id].diagnostic_state(cx), "connected");
        assert_eq!(ws.primary.focused(), id);
        assert_eq!(ws.primary.tabs.len(), 2);
    });
    // Leave and return inside the pulse interval. An old confirmation must
    // not reappear while looking at another session or returning to this one.
    for tab in [0, 1] {
        owner.update_in(cx, |ws, window, cx| ws.set_active(tab, window, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("connection-ready").is_none(), "tab {tab}");
    }
}

fn evict_failed_history(owner: &Entity<Workspace>, id: usize, cx: &mut gpui::VisualTestContext) {
    let view = owner.update_in(cx, |ws, _, cx| {
        let crate::app::pane::Pane::Terminal(view) = &ws.panes[&id] else {
            panic!("expected the original terminal");
        };
        // Reclaim this frozen grid without changing the process-wide history budget.
        let mut settings = ws.config.settings.clone();
        settings.history_bytes = 1024;
        ws.panes[&id].apply_settings(&settings, cx);
        view.clone()
    });
    await_result(cx, |cx| {
        view.read_with(cx, |view, _| view.history_run().is_none())
    });
    view.read_with(cx, |view, _| {
        assert_eq!(view.diagnostic_state(), "failed_network");
        assert!(view.may_auto_reconnect());
    });
}

fn review_detached(
    owner: &Entity<Workspace>,
    cx: &mut gpui::VisualTestContext,
    id: usize,
) -> (gpui::AnyWindowHandle, gpui::VisualTestContext) {
    Workspace::in_test_window(owner, cx, |ws, window, cx| {
        let tab = ws.primary.selected().unwrap().id;
        ws.move_dragged_tab(tab, None, None, window, cx);
    });
    cx.run_until_parked();
    let other = owner.read_with(cx, |ws, _| ws.pane_window(id).unwrap());
    let mut detached = gpui::VisualTestContext::from_window(other, cx);
    Workspace::in_test_window(owner, &mut detached, |ws, window, cx| {
        assert!(window.window_handle() != ws.primary.state.handle);
        window.activate_window();
        ws.review_connection(id, window, cx);
    });
    cx.run_until_parked();
    (other, detached)
}

#[gpui::test]
fn cancelling_a_detached_diagnosis_returns_only_to_the_original_session(
    app: &mut gpui::TestAppContext,
) {
    for switched in [false, true] {
        let (_dir, owner, ref mut cx, id, _socket) = failed_telnet(app);
        let (other, mut detached) = review_detached(&owner, cx, id);
        owner.read_with(cx, |ws, cx| {
            assert!(cx.active_window() == Some(ws.primary.state.handle));
            assert!(ws.retry_on_save(cx).is_some());
        });
        if switched {
            Workspace::in_test_window(&owner, &mut detached, |ws, window, cx| {
                ws.open_profile(
                    Profile::local("Another", Default::default()),
                    None,
                    window,
                    cx,
                );
                assert_ne!(ws.window_focus(window), id);
            });
            cx.update(|window, _| window.activate_window());
            evict_failed_history(&owner, id, cx);
            owner.read_with(cx, |ws, cx| assert!(ws.retry_on_save(cx).is_some()));
        }
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        owner.read_with(cx, |ws, cx| {
            assert!(ws.primary.ui.dialog.modal.is_none());
            assert!(ws.panes[&id].connection_failed(cx));
            if switched {
                assert!(cx.active_window() == Some(ws.primary.state.handle));
                assert_ne!(ws.detached[&other.window_id()].focused(), id);
            } else {
                assert!(
                    cx.active_window() == Some(other),
                    "lost the originating window"
                );
            }
        });
    }
}

#[gpui::test]
fn a_busy_detached_window_keeps_its_draft_and_only_offers_save_during_diagnosis(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, ref mut cx, id, _socket) = failed_telnet(app);
    let (other, mut detached) = review_detached(&owner, cx, id);
    let retry = owner.read_with(cx, |ws, cx| ws.retry_on_save(cx).unwrap());
    Workspace::in_test_window(&owner, &mut detached, |ws, window, cx| {
        window.activate_window();
        ws.edit_session_alias(id, window, cx);
    });
    detached.run_until_parked();
    detached.simulate_input("build");
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        assert!(ws.reviewing_connection(id, cx));
        assert!(
            ws.retry_on_save(cx).is_none(),
            "Save and retry cannot run behind a dialog"
        );
        ws.save_modal(window, cx);
    });
    await_result(cx, |cx| owner.read_with(cx, |ws, _| !ws.modal_saving));
    // A retry scheduled before the other dialog opened must also leave it alone.
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.retry_after_save(retry, window, cx)
    });
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        assert!(cx.active_window() == Some(ws.primary.state.handle));
        assert!(ws.primary.ui.dialog.modal.is_none());
        assert!(ws.panes[&id].connection_failed(cx));
        let Some(Modal::SessionAlias { input, .. }) =
            &ws.detached[&other.window_id()].ui.dialog.modal
        else {
            panic!("lost the alias editor")
        };
        assert_eq!(input.read(cx).value(), "build");
    });
}

#[gpui::test]
fn leaving_diagnosis_or_locking_the_workspace_revokes_the_retry(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx, id, _socket) = failed_telnet(app);
    owner.update_in(cx, |ws, window, cx| {
        ws.review_connection(id, window, cx);
        assert!(ws.retry_on_save(cx).is_some());
        ws.primary.state.set_locked(true);
        ws.primary.state.set_locked(false);
        assert!(ws.retry_on_save(cx).is_none());
        ws.dismiss_modal(cx);
        let profile = ws.profile_for_pane(id, cx).unwrap();
        ws.edit_profile(profile.into(), window, cx);
        assert!(ws.retry_on_save(cx).is_none());
        ws.save_modal(window, cx);
    });
    await_result(cx, |cx| owner.read_with(cx, |ws, _| !ws.modal_saving));
    owner.read_with(cx, |ws, cx| {
        assert!(ws.primary.ui.dialog.modal.is_none());
        assert!(ws.panes[&id].connection_failed(cx));
        assert_eq!(ws.primary.tabs.len(), 2);
    });
}

#[gpui::test]
fn an_old_diagnosis_cannot_retry_a_later_failure_in_the_same_pane(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx, id, _socket) = failed_telnet(app);
    let old = owner.update_in(cx, |ws, window, cx| {
        ws.review_connection(id, window, cx);
        let marker = ws.retry_on_save(cx).unwrap();
        ws.dismiss_modal(cx);
        let profile = ws.profile_for_pane(id, cx).unwrap();
        ws.open_profile(profile, Some(id), window, cx);
        marker
    });
    await_result(cx, |cx| {
        owner.read_with(cx, |ws, cx| ws.panes[&id].connection_failed(cx))
    });
    owner.update_in(cx, |ws, window, cx| {
        ws.retry_after_save(old, window, cx);
        assert!(ws.panes[&id].connection_failed(cx));
        assert!(ws.primary.ui.dialog.modal.is_none());
        assert_eq!(ws.primary.tabs.len(), 2);
    });
}

#[gpui::test]
fn saving_a_changed_destination_requires_review_before_retry(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx, id, _socket) = failed_telnet(app);
    let (_other, port) = unavailable_port();
    owner.update_in(cx, |ws, window, cx| {
        ws.review_connection(id, window, cx);
        let Some(Modal::Profile { form, .. }) = ws.modal_in(window) else {
            panic!("profile editor")
        };
        form.read(cx).inputs(cx)[1].update(cx, |field, cx| field.set_value(port.to_string(), cx));
        ws.save_modal(window, cx);
    });
    await_result(cx, |cx| owner.read_with(cx, |ws, _| !ws.modal_saving));
    let (_, detail) = cx.cx.pending_prompt().expect("review changed destination");
    assert!(detail.contains(&port.to_string()));
    cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_CANCEL));
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        assert_eq!(ws.primary.focused(), id);
        assert!(ws.panes[&id].connection_failed(cx));
        assert_eq!(ws.primary.tabs.len(), 2);
    });
    assert!(
        cx.debug_bounds("retry-stop").is_none(),
        "no retry is running"
    );
    assert!(cx.debug_bounds("retry-now").is_none());
    let review = cx.debug_bounds("open-updated-profile").unwrap();
    cx.simulate_click(review.center(), Default::default());
    cx.run_until_parked();
    let (_, detail) = cx
        .cx
        .pending_prompt()
        .expect("review the replacement again");
    assert!(detail.contains(&port.to_string()));
    cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_CANCEL));
}

#[gpui::test]
fn saving_a_diagnosis_retries_only_the_original_failed_pane(app: &mut gpui::TestAppContext) {
    let (_dir, owner, ref mut cx, id, socket) = failed_telnet(app);
    evict_failed_history(&owner, id, cx);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build()
        .unwrap();
    let _listener = {
        let _entered = runtime.enter();
        socket.listen(1).unwrap()
    };
    owner.update_in(cx, |ws, window, cx| {
        let note = ws.connection_note(id, cx).unwrap();
        assert_eq!(note.current, Step::Destination);
        assert!(note.can_review);
        ws.review_connection(id, window, cx);
        ws.save_modal(window, cx);
    });
    await_result(cx, |cx| owner.read_with(cx, |ws, _| !ws.modal_saving));
    owner.read_with(cx, |ws, cx| {
        assert!(ws.primary.ui.dialog.modal.is_none());
        assert!(ws.connection_note(id, cx).is_none());
        assert_eq!(ws.primary.tabs.len(), 2);
        assert_eq!(ws.primary.focused(), id);
    });
    await_result(cx, |cx| {
        owner.read_with(cx, |ws, cx| {
            ws.panes[&id].diagnostic_state(cx) == "connected"
        })
    });
    cx.background_executor.advance_clock(Duration::from_secs(1));
    owner.update_in(cx, |ws, window, cx| {
        assert!(ws.connection_note(id, cx).is_none());
        ws.review_connection(id, window, cx);
        assert!(ws.primary.ui.dialog.modal.is_none());
    });
}
