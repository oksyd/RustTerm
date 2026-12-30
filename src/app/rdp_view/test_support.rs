use super::*;
use rustterm::config::Secret;
use std::net::{Ipv4Addr, TcpListener};
use std::time::Instant;

pub(super) fn check_altgr_dispatch(cx: &mut gpui::VisualTestContext) {
    let altgr = Modifiers::control() | Modifiers::alt();
    let plain = Modifiers::none();
    for (modifiers, key, text, prefer_character_input, propagate) in [
        (altgr, "7", "`", true, true),
        (plain, "e", "è", false, true),
        (plain, "'", "'", true, true),
        (plain, "e", "é", false, true),
        (plain, "e", "e", false, false),
        (altgr, "q", "@", false, false),
    ] {
        cx.simulate_modifiers_change(modifiers);
        let keystroke = gpui::Keystroke {
            modifiers,
            key: key.into(),
            key_char: Some(text.into()),
        };
        let event = gpui::PlatformInput::KeyDown(gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input,
        });
        let result = cx.update(|window, cx| window.dispatch_event(event, cx));
        assert_eq!(result.propagate, propagate, "{modifiers:?} + {key}");
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
    }
}

#[cfg(not(windows))]
pub(super) fn file_offer(revision: u64, offer_id: u64) -> RdpEvent {
    let size = (7 << 30) + 123;
    RdpEvent::RemoteFilesAvailable {
        revision,
        offer_id,
        files: Arc::from([rustrdp::ClipboardFile {
            name: "image.iso".into(),
            size,
            directory: false,
        }]),
        total_bytes: size,
        reader: rustterm::rdp::RdpRemoteFileReader::unavailable(),
    }
}

pub(super) struct TestConnection {
    handle: rustterm::rdp::RdpHandle,
    pub(super) frames: watch::Sender<Option<Arc<RdpFrame>>>,
    _server: TcpListener,
    _directory: tempfile::TempDir,
}

impl TestConnection {
    /// Stop the real command receiver before delivering the final event to the view.
    #[cfg(not(windows))]
    pub(super) fn stop_worker(&mut self) -> RdpEvent {
        self.handle.close();
        loop {
            let event = self
                .handle
                .events
                .blocking_recv()
                .expect("RDP worker outcome");
            if matches!(event, RdpEvent::Disconnected | RdpEvent::Failed(_)) {
                return event;
            }
        }
    }

    pub(super) fn paint_frame(
        &self,
        view: &gpui::Entity<RdpView>,
        cx: &mut gpui::VisualTestContext,
        sequence: u64,
        shade: u8,
    ) {
        self.frames.send_replace(Some(desktop_frame(
            sequence,
            shade,
            cx.background_executor.now(),
        )));
        view.update(&mut cx.cx, |_, cx| cx.notify());
        cx.run_until_parked();
    }
}

fn desktop_frame(sequence: u64, shade: u8, published_at: Instant) -> Arc<RdpFrame> {
    // Keep it textured so native-scale painting exercises the atlas and texture reuse.
    let mut pixels = [shade, 0, 0, 255].repeat(128 * 96);
    pixels[1] = 99;
    Arc::new(RdpFrame {
        sequence,
        published_at,
        width: 128,
        height: 96,
        bits_per_pixel: 32,
        tiles: vec![Arc::new(rustterm::rdp::RdpTile {
            x: 0,
            y: 0,
            width: 128,
            height: 96,
            pixels: pixels.into(),
        })],
        remote_windows: vec![],
        acknowledgement: None,
        hide_local_pointer: false,
    })
}

impl RdpView {
    #[cfg(not(windows))]
    pub(in crate::app) fn simulate_redirection(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        assert!(self.sender.is_some());
        self.handle_event(RdpEvent::Connecting, window, cx);
        self.handle_event(RdpEvent::Connected, window, cx);
    }

    #[cfg(target_os = "linux")]
    pub(in crate::app) fn simulate_desktop(&mut self) -> impl Fn(u64, u8) + use<> {
        let (published, frames) = watch::channel(None);
        self.pending_launch = None;
        self.state = State::Connected;
        self.frames = Some(frames);
        move |sequence, shade| {
            published.send_replace(Some(desktop_frame(sequence, shade, Instant::now())));
        }
    }

    #[cfg(target_os = "linux")]
    pub(in crate::app) fn painted_recently(&self, now: Instant) -> bool {
        self.cadence
            .read(now, None, None)
            .fps
            .is_some_and(|fps| fps > 0)
    }
}

impl Drop for TestConnection {
    fn drop(&mut self) {
        self.handle.close();
    }
}

pub(super) fn connected_desktop(
    app: &mut gpui::TestAppContext,
) -> (
    gpui::Entity<RdpView>,
    &mut gpui::VisualTestContext,
    TestConnection,
) {
    app.background_executor.allow_parking();
    // Keep the worker in its handshake so the real input mailbox stays open.
    let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let config = RdpConfig {
        host: Ipv4Addr::LOCALHOST.to_string(),
        port: server.local_addr().unwrap().port(),
        username: "test".into(),
        ..Default::default()
    };
    let handle =
        RdpClient::connect_with_cache_directory(config.clone(), Secret::new(String::new()), None)
            .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let paths = rustterm::config::AppPaths::discover(Some(directory.path().into())).unwrap();
    let (published, frames) = watch::channel(None);
    published.send_replace(Some(desktop_frame(1, 255, app.background_executor.now())));
    let (view, cx) = app.add_window_view(|window, cx| {
        let launch = RdpLaunch {
            reconnect: None,
            config,
            secret: Secret::new(String::new()).into(),
            ssh: None,
            view: None,
        };
        let mut view = RdpView::new(
            0,
            "Test desktop".into(),
            launch,
            SessionAudio {
                muted: true,
                ..Default::default()
            },
            WindowState::new(window, &paths),
            window,
            cx,
        );
        view.state = State::Connected;
        view.sender = Some(handle.sender());
        view.frames = Some(frames);
        view.visible = true;
        view.focus.focus(window, cx);
        view
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    (
        view,
        cx,
        TestConnection {
            handle,
            frames: published,
            _server: server,
            _directory: directory,
        },
    )
}

#[gpui::test]
fn focused_remote_app_keeps_audio_when_the_host_is_hidden(app: &mut gpui::TestAppContext) {
    let (view, cx, _connection) = connected_desktop(app);
    view.update_in(cx, |view, window, cx| {
        view.config.remote_app = Some(rustterm::config::RdpRemoteApp {
            program: "||notepad".into(),
            ..Default::default()
        });
        view.config.audio_output = true.into();
        view.config.mute_audio_in_background = true;
        view.toggle_audio_mute(cx);
        view.set_visible(false, cx);
        assert!(view.effective_audio_mute());
        view.set_application_active(42, true, cx);
        assert!(
            !view.effective_audio_mute(),
            "the RemoteApp is in the foreground"
        );
        view.set_application_active(43, true, cx);
        view.set_application_active(42, false, cx);
        assert!(
            !view.effective_audio_mute(),
            "late blur of the previous application"
        );
        view.window_state.set_locked(true);
        assert!(view.effective_audio_mute());
        view.window_state.set_locked(false);
        view.toggle_audio_mute(cx);
        assert!(view.effective_audio_mute());
        view.toggle_audio_mute(cx);
        view.remote_app_event(rustrdp::remote_app::RemoteAppEvent::Deleted(43), window, cx);
        assert!(view.effective_audio_mute());
    });
}

#[gpui::test]
fn minimized_desktop_respects_background_audio_and_manual_mute(app: &mut gpui::TestAppContext) {
    let (view, cx, _connection) = connected_desktop(app);
    let visibility = view.update_in(cx, |view, _, cx| {
        view.config.audio_output = true.into();
        view.config.mute_audio_in_background = true;
        view.toggle_audio_mute(cx);
        assert!(!view.effective_audio_mute());
        view.window_state.visibility.clone()
    });
    let check = |visible, muted, cx: &mut gpui::VisualTestContext| {
        visibility.simulate_visibility(visible);
        cx.run_until_parked();
        view.read_with(cx, |view, _| assert_eq!(view.effective_audio_mute(), muted));
    };
    check(false, true, cx);
    check(true, false, cx);
    view.update_in(cx, |view, _, cx| view.toggle_audio_mute(cx));
    check(false, true, cx);
    check(true, true, cx);
    view.update_in(cx, |view, _, cx| {
        view.toggle_audio_mute(cx);
        view.config.mute_audio_in_background = false;
    });
    check(false, false, cx);
}

#[gpui::test]
async fn moving_the_desktop_repaints_the_current_frame_with_the_same_connection(
    app: &mut gpui::TestAppContext,
) {
    let (view, source, connection) = connected_desktop(app);
    let handle = source.update(|window, cx| {
        view.update(cx, |view, cx| {
            assert_eq!(view.image_size, (128, 96));
            view.leave_window(window, cx);
        });
        window.window_handle()
    });
    let paths = rustterm::config::AppPaths::discover(Some(connection._directory.path().to_owned()))
        .unwrap();
    let app = &mut source.cx;
    let target = app
        .update(|cx| {
            cx.open_window(Default::default(), move |window, cx| {
                view.update(cx, |view, cx| {
                    view.rehost(&WindowState::new(window, &paths), window, cx)
                });
                view.clone()
            })
        })
        .await
        .unwrap();
    // Both windows remain open on different displays. An event delivered to
    // the previous host must not override the destination's DPI or resize.
    target
        .update(app, |view, _, cx| {
            view.set_layout_size((960., 640. + ui::PANE_HEADER_HEIGHT), cx)
        })
        .unwrap();
    app.simulate_window_scale_factor_change(target.into(), 1.5);
    app.simulate_window_scale_factor_change(handle, 1.25);
    app.run_until_parked();
    app.background_executor
        .advance_clock(std::time::Duration::from_millis(200));
    app.run_until_parked();
    target
        .update(app, |view, _, _| {
            assert_eq!(view.device_scale, 1.5);
            assert_eq!(view.desktop_scale, 150);
        })
        .unwrap();
    handle
        .update(app, |_, window, _| window.remove_window())
        .unwrap();
    app.run_until_parked();
    target
        .update(app, |view, _, _| {
            assert_eq!(view.image_size, (128, 96));
            assert!(view.is_running());
            assert!(view.sender.is_some());
        })
        .unwrap();
}

#[gpui::test]
fn changed_certificate_offers_both_fingerprints_without_approving_the_connection(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _connection) = connected_desktop(app);
    let (reply, mut decision) = tokio::sync::oneshot::channel();
    view.update_in(cx, |view, window, cx| {
        window.activate_window();
        ui::prompt::install(cx);
        view.handle_event(
            RdpEvent::CertificateChallenge {
                host: "desktop.test".into(),
                port: 3390,
                fingerprint: "ab".repeat(32),
                previous_fingerprint: Some("12".repeat(32)),
                reply,
            },
            window,
            cx,
        );
    });
    cx.run_until_parked();
    for (selector, pair) in [("prompt-copy-0", "12"), ("prompt-copy-1", "AB")] {
        let button = cx.debug_bounds(selector).expect("copy fingerprint");
        cx.simulate_click(button.center(), Default::default());
        cx.run_until_parked();
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some([pair; 32].join(":"))
        );
        assert_eq!(
            decision.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        );
    }
    cx.simulate_keystrokes("tab enter");
    cx.run_until_parked();
    assert_eq!(
        decision.try_recv(),
        Ok(rustterm::rdp::CertificateDecision::Reject)
    );
}

#[gpui::test]
fn a_cancelled_ssh_tunnel_challenge_releases_its_dialog(app: &mut gpui::TestAppContext) {
    let (view, cx, _connection) = connected_desktop(app);
    let (reply, decision) = tokio::sync::oneshot::channel();
    view.update_in(cx, |view, window, cx| {
        window.activate_window();
        ui::prompt::install(cx);
        view.handle_event(
            RdpEvent::SshHostKey(rustterm::session::HostKeyChallenge {
                host: "jump.test".into(),
                port: 22,
                is_jump: false,
                algorithm: "ssh-ed25519".into(),
                fingerprint: "SHA256:test".into(),
                previous: vec![],
                reply,
            }),
            window,
            cx,
        );
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("prompt-answer-1").is_some());
    drop(decision);
    cx.run_until_parked();
    assert!(cx.debug_bounds("prompt-answer-1").is_none());
    assert!(!view.read_with(cx, |pane, _| pane.window_state.prompts.is_busy()));
}

#[gpui::test]
async fn a_pending_certificate_is_reviewed_in_the_window_that_received_the_desktop(
    app: &mut gpui::TestAppContext,
) {
    let (view, source, _connection) = connected_desktop(app);
    let original_gate = view.read_with(source, |view, _| view.window_state.prompts.clone());
    let (reply, mut decision) = tokio::sync::oneshot::channel();
    let target = source
        .update(|window, cx| {
            let original = window.window_handle();
            cx.open_window(Default::default(), move |target, cx| {
                // Workspace transfers a pane only once both windows are available.
                original
                    .update(cx, |_, window, cx| {
                        view.update(cx, |view, cx| {
                            view.handle_event(
                                RdpEvent::CertificateChallenge {
                                    host: "test.local".into(),
                                    port: 3389,
                                    fingerprint: "11".repeat(32),
                                    previous_fingerprint: None,
                                    reply,
                                },
                                window,
                                cx,
                            );
                            view.leave_window(window, cx);
                            view.rehost(&view.window_state.for_window(target), target, cx);
                        });
                        window.remove_window();
                    })
                    .unwrap();
                view
            })
        })
        .await
        .unwrap();
    let mut moved = gpui::VisualTestContext::from_window(target.into(), &source.cx);
    moved.run_until_parked();
    assert!(
        moved.debug_bounds("prompt-copy-0").is_some(),
        "the trust challenge must follow its pane"
    );
    assert!(
        !original_gate.is_busy(),
        "the old window must be free for other prompts"
    );
    target
        .update(&mut source.cx, |pane, _, _| {
            assert!(
                pane.window_state.prompts.is_busy(),
                "the certificate must own the new window's prompt"
            );
        })
        .unwrap();
    moved.simulate_keystrokes("right enter");
    moved.run_until_parked();
    assert_eq!(
        decision.try_recv(),
        Ok(rustterm::rdp::CertificateDecision::Once)
    );
    target
        .update(&mut source.cx, |pane, _, _| {
            assert!(pane.state == State::Connecting)
        })
        .unwrap();
}
