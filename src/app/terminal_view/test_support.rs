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

pub(super) fn terminal(
    app: &mut gpui::TestAppContext,
    session: Session,
    directory: &tempfile::TempDir,
) -> (gpui::Entity<TerminalView>, gpui::VisualTestContext) {
    app.background_executor.allow_parking();
    let paths = AppPaths::discover(Some(directory.path().into())).unwrap();
    crate::app::test_window(app, |window, cx| {
        TerminalView::new(
            0,
            "test".into(),
            Ok(session),
            &Settings::default(),
            WindowState::new(window, &paths),
            window,
            cx,
        )
    })
}

/// Mark the input interval to exclude the local transport's initial negotiation.
pub(super) fn captured_input(
    app: &mut gpui::TestAppContext,
    drive: impl FnOnce(&mut gpui::VisualTestContext),
) -> Vec<u8> {
    use std::{
        io::{BufRead, BufReader},
        time::{Duration, Instant},
    };
    let dir = tempfile::tempdir().unwrap();
    let (session, peer) = connected_pair();
    let deadline = Instant::now() + Duration::from_secs(5);
    while session.state() != SessionState::Connected {
        assert!(Instant::now() < deadline, "terminal failed to connect");
        std::thread::sleep(Duration::from_millis(5));
    }
    let (view, ref mut cx) = terminal(app, session, &dir);
    cx.update(|window, cx| {
        window.activate_window();
        view.read(cx).focus.clone().focus(window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input("start:");
    drive(cx);
    cx.simulate_input("!");
    peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut bytes = Vec::new();
    BufReader::new(peer).read_until(b'!', &mut bytes).unwrap();
    assert_eq!(bytes.pop(), Some(b'!'));
    let marker = b"start:";
    let start = bytes
        .windows(marker.len())
        .position(|slice| slice == marker)
        .unwrap();
    bytes.split_off(start + marker.len())
}
