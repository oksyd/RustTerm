use super::*;
use crate::app::interaction::WindowState;
use gpui::size;
use rustterm::{
    config::{AppPaths, Settings},
    session::TelnetOptions,
};
use std::{io::Write, net::TcpListener};

fn wait_for_transfer(session: &Session, ready: impl Fn(&ZmodemStatus) -> bool) -> ZmodemStatus {
    let mut changes = session.subscribe_changes();
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let Some(status) = session.zmodem_status()
                        && ready(&status)
                    {
                        return status;
                    }
                    changes.changed().await.unwrap();
                }
            })
            .await
            .expect("timed out waiting for transfer status")
        })
}

fn connected_pair() -> (Session, std::net::TcpStream) {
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

pub(crate) fn upload_request() -> (Session, std::net::TcpStream, ZmodemStatus) {
    let (session, mut peer) = connected_pair();
    // A receiving peer requests an upload and waits for the file offer.
    peer.write_all(b"**\x18B0100000063f694\r\x8a\x11").unwrap();
    let request = wait_for_transfer(&session, |s| s.phase == ZmodemPhase::Waiting);
    (session, peer, request)
}

#[gpui::test]
fn browsing_an_archive_keeps_the_live_upload_discoverable_without_opening_the_picker(
    app: &mut gpui::TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let paths = AppPaths::discover(Some(directory.path().into())).unwrap();
    let (archived, _old) = connected_pair();
    let previous = archived.id();
    let (session, _peer, status) = upload_request();
    let run = session.id();
    let (view, cx) = app.add_window_view(|window, cx| {
        TerminalView::new(
            0,
            "test".into(),
            Ok(archived),
            &Settings::default(),
            WindowState::new(window, &paths),
            window,
            cx,
        )
    });
    view.update_in(cx, |view, window, cx| {
        view.reconnect(session, cx);
        view.choose_run(0, window, cx);
        view.poll_transfer(window, cx);
        assert_eq!(view.history_run(), Some(previous));
        assert!(view.zmodem.is_none());
        let activity = view
            .transfer_activity()
            .expect("the current connection is waiting for an upload");
        assert_eq!(activity.source, Source::Zmodem { run, id: status.id });
        assert!(!view.window_state.prompts.is_busy());
        view.reveal_transfer(run, status.id + 1, window, cx);
        assert_eq!(view.history_run(), Some(previous));
        view.reveal_transfer(run, status.id, window, cx);
        assert_eq!(view.history_run(), Some(run));
        assert_eq!(view.zmodem.as_ref().unwrap().1.id, status.id);
        let (idle, _peer) = connected_pair();
        view.reconnect(idle, cx);
        assert!(
            view.transfer_activity().is_none(),
            "a reconnect must retire the old picker target immediately"
        );
    });
}

#[gpui::test]
fn cancelling_the_rz_file_picker_cancels_the_transfer(app: &mut gpui::TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let paths = AppPaths::discover(Some(directory.path().into())).unwrap();
    let (session, _peer, request) = upload_request();
    let run_id = session.id();
    let (view, cx) = app.add_window_view(|window, cx| {
        TerminalView::new(
            0,
            "test".into(),
            Ok(session),
            &Settings::default(),
            WindowState::new(window, &paths),
            window,
            cx,
        )
    });
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.choose_transfer_files(run_id, request.id, window, cx)
        });
    });
    cx.run_until_parked();
    let cancel = cx
        .debug_bounds("picker-cancel")
        .expect("in-app file picker");
    cx.simulate_click(cancel.center(), Default::default());
    cx.run_until_parked();
    cx.update(|_, cx| {
        let view = view.read(cx);
        wait_for_transfer(&view.runs[0], |s| s.phase == ZmodemPhase::Cancelled);
        assert!(!view.window_state.prompts.is_busy());
        view.runs[0].close();
    });
}

#[gpui::test]
fn narrow_terminal_keeps_the_transfer_above_output_and_cancel_clickable(
    app: &mut gpui::TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let paths = AppPaths::discover(Some(directory.path().into())).unwrap();
    let file = directory
        .path()
        .join(format!("{}.txt", "document".repeat(12)));
    std::fs::write(&file, b"test").unwrap();
    let (session, mut peer, request) = upload_request();
    session
        .accept_zmodem(request.id, ZmodemSelection::UploadFiles(vec![file]))
        .unwrap();
    wait_for_transfer(&session, |s| s.progress.total_bytes == Some(4));
    let (view, cx) = app.add_window_view(|window, cx| {
        TerminalView::new(
            0,
            "test".into(),
            Ok(session),
            &Settings::default(),
            WindowState::new(window, &paths),
            window,
            cx,
        )
    });
    cx.simulate_resize(size(px(256.), px(320.)));
    cx.run_until_parked();
    let row = cx.debug_bounds("zmodem-bar").unwrap();
    let cancel = cx.debug_bounds("zmodem-cancel").unwrap();
    let fill = cx.debug_bounds("zmodem-progress").unwrap();
    let terminal = cx.update(|_, cx| view.read(cx).bounds.unwrap());
    assert!(row.bottom() <= terminal.top());
    assert_eq!(
        fill.size.width,
        px(0.),
        "the peer has not accepted the file"
    );
    assert!(cancel.size.width > px(0.) && row.contains(&cancel.center()));
    assert!(cancel.right() <= px(256.));
    cx.simulate_click(cancel.center(), Default::default());
    cx.update(|_, cx| {
        let session = &view.read(cx).runs[0];
        wait_for_transfer(session, |s| s.phase == ZmodemPhase::Cancelled);
        // The peer starts another batch before the user dismisses the previous result.
        peer.write_all(b"**\x18B0100000063f694\r\x8a\x11").unwrap();
        let next = wait_for_transfer(session, |s| s.phase == ZmodemPhase::Waiting);
        assert_ne!(next.id, request.id);
        let run_id = session.id();
        view.update(cx, |view, cx| view.dismiss_transfer(run_id, request.id, cx));
        let session = &view.read(cx).runs[0];
        assert_eq!(session.zmodem_status(), Some(next));
        session.close();
    });
}
