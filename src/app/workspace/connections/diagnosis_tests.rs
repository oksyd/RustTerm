use super::super::test_support::workspace;
use super::*;
use rustterm::config::{KnownHosts, RdpConfig, TelnetConfig};
use rustterm::connection_progress::Step;

fn unavailable_port() -> (tokio::net::TcpSocket, u16) {
    // Reserve the port without listening, so a concurrent test cannot claim it.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind(([127, 0, 0, 1], 0).into()).unwrap();
    let port = socket.local_addr().unwrap().port();
    (socket, port)
}

fn await_result(
    cx: &mut gpui::VisualTestContext,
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
        cx.background_executor
            .advance_clock(Duration::from_millis(30));
    }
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
    struct Reject;
    impl server::Handler for Reject {
        type Error = russh::Error;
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
    runtime.spawn(async move {
        let mut config = server::Config::default();
        config.keys.push(key);
        config.auth_rejection_time = Duration::ZERO;
        config.auth_rejection_time_initial = Some(Duration::ZERO);
        let (stream, _) = listener.accept().await.unwrap();
        let session = server::run_stream(config.into(), stream, Reject)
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
    review_failed_connection(&owner, id, cx);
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
    use crate::app::connection_progress::Attempt;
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
        let (progress, attempt) = Attempt::start(cx);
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
}

#[gpui::test]
fn login_password_server_confirmation_respects_cancel_and_concurrent_profile_updates(
    app: &mut gpui::TestAppContext,
) {
    use crate::app::connection_progress::Attempt;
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
            let (progress, attempt) = Attempt::start(cx);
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

#[gpui::test]
fn slow_handshakes_show_the_active_step_without_a_failure_action(app: &mut gpui::TestAppContext) {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let profile = Profile::ssh(
        "Slow",
        SshConfig {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            username: "user".into(),
            ..Default::default()
        },
    );
    let (_dir, owner, ref mut cx) = workspace(app, Default::default());
    let id = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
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
    cx.background_executor
        .advance_clock(Duration::from_millis(750));
    await_result(cx, |cx| {
        owner.read_with(cx, |ws, cx| ws.connection_note(id, cx).is_some())
    });
    owner.read_with(cx, |ws, cx| {
        let note = ws.connection_note(id, cx).unwrap();
        assert_eq!(note.current, Step::Ssh);
        assert!(!note.failed && !note.can_review);
        assert!(note.detail().contains(tr(i18n_key::CONNECTIONS_STEP_SSH)));
    });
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
    use rustterm::config::{ProxyGateway, ProxyProtocol, VpnGateway};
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
            vpn: Some(VpnGateway::Proxy(ProxyGateway {
                protocol: ProxyProtocol::Http,
                endpoint: listener.local_addr().unwrap().to_string(),
                username: String::new(),
                credential: None,
            })),
            ..Default::default()
        },
    );
    let server = runtime.spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut request = String::new();
        while !request.ends_with("\r\n\r\n") {
            assert_ne!(stream.read_line(&mut request).await.unwrap(), 0);
        }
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

fn failed_telnet(
    app: &mut gpui::TestAppContext,
) -> (
    tempfile::TempDir,
    Entity<Workspace>,
    gpui::VisualTestContext,
    usize,
    tokio::net::TcpSocket,
) {
    let (socket, port) = unavailable_port();
    let profile = Profile::telnet(
        "Server",
        TelnetConfig {
            host: "127.0.0.1".into(),
            port,
            ..Default::default()
        },
    );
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
