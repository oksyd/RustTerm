use super::super::test_support::workspace;
use super::*;
use rustterm::config::{RdpConfig, TelnetConfig};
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
    let (_dir, owner, cx) = workspace(app, Default::default());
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
    let (_dir, owner, cx) = workspace(app, Default::default());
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
        owner.read_with(cx, |ws, cx| ws.panes[&id].connection_failed(cx))
    });
    let review = cx
        .debug_bounds("review-connection-settings")
        .expect("link to failed SSH hop");
    cx.simulate_click(review.center(), Default::default());
    cx.run_until_parked();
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
    let (_dir, owner, cx) = workspace(app, Default::default());
    cx.simulate_resize(gpui::size(gpui::px(1080.), gpui::px(720.)));
    let ids = owner.update_in(cx, |ws, window, cx| {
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
    let (handle, permit) = owner.update_in(cx, |ws, window, cx| {
        let tab = ws.primary.selected().unwrap().id;
        ws.move_dragged_tab(tab, None, None, window, cx);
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
fn failed_profile_test_returns_to_the_same_draft_and_endpoint(app: &mut gpui::TestAppContext) {
    use crate::app::forms::{ProbeScope, ProfileKind};
    let (_socket, port) = unavailable_port();
    let profile = Profile::telnet(
        "Test",
        TelnetConfig {
            host: "before.invalid".into(),
            port,
            ..Default::default()
        },
    );
    let (_dir, owner, cx) = workspace(app, Default::default());
    cx.simulate_resize(gpui::size(gpui::px(1080.), gpui::px(720.)));
    let editor = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.edit_profile(Some(profile), ProfileKind::Telnet, window, cx);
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
    &mut gpui::VisualTestContext,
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
    let (_dir, owner, cx) = workspace(app, Default::default());
    let id = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.config.profiles.push(profile.clone());
        ws.open_profile(profile.clone(), None, window, cx);
        ws.primary.focused()
    });
    await_result(cx, |cx| {
        owner.read_with(cx, |ws, cx| ws.panes[&id].connection_failed(cx))
    });
    (_dir, owner, cx, id, socket)
}

#[gpui::test]
fn leaving_diagnosis_or_locking_the_workspace_revokes_the_retry(app: &mut gpui::TestAppContext) {
    use crate::app::forms::ProfileKind;
    let (_dir, owner, cx, id, _socket) = failed_telnet(app);
    owner.update_in(cx, |ws, window, cx| {
        ws.review_connection(id, window, cx);
        assert!(ws.retry_on_save(cx).is_some());
        ws.primary.state.set_locked(true);
        ws.primary.state.set_locked(false);
        assert!(ws.retry_on_save(cx).is_none());
        ws.dismiss_modal(cx);
        let profile = ws.profile_for_pane(id, cx).unwrap();
        ws.edit_profile(Some(profile), ProfileKind::Telnet, window, cx);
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
    let (_dir, owner, cx, id, _socket) = failed_telnet(app);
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
    let (_dir, owner, cx, id, _socket) = failed_telnet(app);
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
}

#[gpui::test]
fn saving_a_diagnosis_retries_only_the_original_failed_pane(app: &mut gpui::TestAppContext) {
    let (_dir, owner, cx, id, socket) = failed_telnet(app);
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
