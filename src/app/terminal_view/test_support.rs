use super::TerminalView;
use crate::app::interaction::WindowState;
use rustterm::{
    config::{AppPaths, Settings},
    session::{Session, SessionState, TelnetOptions},
};
use std::net::TcpListener;

pub(super) fn connected_pair() -> (Session, std::net::TcpStream) {
    let server = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let session = Session::spawn_telnet(
        TelnetOptions {
            host: std::net::Ipv4Addr::LOCALHOST.to_string(),
            port: server.local_addr().unwrap().port(),
            timeout_secs: 5,
        },
        80,
        24,
        100,
    )
    .unwrap();
    let (peer, _) = server.accept().unwrap();
    (session, peer)
}

pub(in crate::app) fn ready_terminal_pair() -> (Session, std::net::TcpStream) {
    use std::time::{Duration, Instant};
    let (session, peer) = connected_pair();
    let deadline = Instant::now() + Duration::from_secs(5);
    while session.state() != SessionState::Connected {
        assert!(Instant::now() < deadline, "terminal failed to connect");
        std::thread::sleep(Duration::from_millis(5));
    }
    peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    (session, peer)
}

pub(super) fn wait_for_terminal(
    view: &gpui::Entity<TerminalView>,
    cx: &mut gpui::VisualTestContext,
    state: &str,
    ready: impl Fn(&TerminalView, &gpui::App) -> bool,
) {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        if view.read_with(cx, &ready) {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {state}");
        std::thread::sleep(Duration::from_millis(5));
        cx.background_executor
            .advance_clock(Duration::from_millis(30));
    }
}

pub(super) fn focused_terminal(
    app: &mut gpui::TestAppContext,
    dir: &tempfile::TempDir,
) -> (
    gpui::Entity<TerminalView>,
    gpui::VisualTestContext,
    std::net::TcpStream,
) {
    let (session, peer) = ready_terminal_pair();
    let (pane, mut cx) = terminal(app, session, dir);
    cx.update(|window, cx| {
        window.activate_window();
        pane.read(cx).focus.clone().focus(window, cx);
    });
    wait_for_terminal(&pane, &mut cx, "initial terminal size", |view, _| {
        !view.resize.is_pending()
            && view
                .snapshot
                .as_ref()
                .is_some_and(|s| (s.columns, s.rows) == view.resize.requested_size())
    });
    (pane, cx, peer)
}

pub(super) fn terminal(
    app: &mut gpui::TestAppContext,
    session: Session,
    directory: &tempfile::TempDir,
) -> (gpui::Entity<TerminalView>, gpui::VisualTestContext) {
    terminal_pane(app, session, directory, 0, None)
}

pub(super) fn terminal_pane(
    app: &mut gpui::TestAppContext,
    session: Session,
    directory: &tempfile::TempDir,
    index: usize,
    profile: Option<rustterm::config::Profile>,
) -> (gpui::Entity<TerminalView>, gpui::VisualTestContext) {
    // A real session worker can wake the view from outside GPUI's test thread.
    app.background_executor.allow_parking();
    let paths = AppPaths::discover(Some(directory.path().into())).unwrap();
    let settings = Settings::default();
    super::configure_history(&settings);
    crate::app::test_window(app, |window, cx| {
        let mut view = TerminalView::new(
            index,
            profile.as_ref().map_or("test", |p| p.name.as_str()).into(),
            Ok(session),
            &settings,
            WindowState::new(window, &paths),
            window,
            cx,
        );
        if let Some(profile) = &profile {
            view.set_profile(profile, cx);
        }
        view
    })
}

/// Mark the input interval to exclude the local transport's initial negotiation.
pub(super) fn captured_input(
    app: &mut gpui::TestAppContext,
    drive: impl FnOnce(&mut gpui::VisualTestContext),
) -> Vec<u8> {
    capture_terminal_input(app, |_, cx, _| drive(cx))
}

pub(super) fn capture_terminal_input(
    app: &mut gpui::TestAppContext,
    drive: impl FnOnce(&gpui::Entity<TerminalView>, &mut gpui::VisualTestContext, &std::net::TcpStream),
) -> Vec<u8> {
    use std::io::{BufRead, BufReader};
    let dir = tempfile::tempdir().unwrap();
    let (session, peer) = ready_terminal_pair();
    let (view, ref mut cx) = terminal(app, session, &dir);
    cx.update(|window, cx| {
        window.activate_window();
        view.read(cx).focus.clone().focus(window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input("start!");
    let mut bytes = Vec::new();
    BufReader::new(&peer).read_until(b'!', &mut bytes).unwrap();
    assert!(bytes.ends_with(b"start!"));
    bytes.clear();
    drive(&view, cx, &peer);
    cx.simulate_input("!");
    BufReader::new(peer).read_until(b'!', &mut bytes).unwrap();
    assert_eq!(bytes.pop(), Some(b'!'));
    bytes
}
