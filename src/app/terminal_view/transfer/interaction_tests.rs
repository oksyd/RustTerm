use super::super::test_support::{connected_pair, terminal};
use super::*;
use gpui::size;
use std::io::Write;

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

pub(crate) fn upload_request() -> (Session, std::net::TcpStream, ZmodemStatus) {
    let (session, mut peer) = connected_pair();
    let request = invite_upload(&session, &mut peer);
    (session, peer, request)
}

fn invite_upload(session: &Session, peer: &mut std::net::TcpStream) -> ZmodemStatus {
    // A receiving peer requests an upload and waits for the file offer.
    peer.write_all(b"**\x18B0100000063f694\r\x8a\x11").unwrap();
    wait_for_transfer(session, |s| s.phase == ZmodemPhase::Waiting)
}

#[gpui::test]
fn open_details_follow_progress_and_cancellation(app: &mut gpui::TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let files = ["first.txt", "second.txt"].map(|name| directory.path().join(name));
    for file in &files {
        std::fs::write(file, b"test").unwrap();
    }
    let (session, mut peer, request) = upload_request();
    let run = session.id();
    session
        .accept_zmodem(request.id, ZmodemSelection::UploadFiles(files.into()))
        .unwrap();
    wait_for_transfer(&session, |s| s.progress.total_bytes == Some(8));
    let (view, ref mut cx) = terminal(app, session, &directory);
    let details = |cx: &mut gpui::VisualTestContext| {
        cx.run_until_parked();
        cx.update(|window, cx| ui::prompt::open_detail(window, cx).unwrap())
    };
    view.update_in(cx, |v, window, cx| {
        v.transfer_details(run, request.id, window, cx)
    });
    assert!(details(cx).contains("· 0%"));
    // Accept the first file via ZRPOS(0) and pause before the second one.
    peer.write_all(b"**\x18B0900000000a87c\r\x8a\x11").unwrap();
    view.update_in(cx, |v, window, cx| {
        wait_for_transfer(&v.runs[0], |s| s.progress.bytes_transferred == 4);
        v.poll_transfer(window, cx);
    });
    assert!(details(cx).contains("· 50%"));
    view.update_in(cx, |v, window, cx| {
        v.cancel_transfer(run, request.id, cx);
        wait_for_transfer(&v.runs[0], |s| s.phase == ZmodemPhase::Cancelled);
        v.poll_transfer(window, cx);
    });
    let cancelled = details(cx);
    assert!(cancelled.contains(tr(i18n_key::TERMINAL_CANCELLED)));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    view.update_in(cx, |v, window, cx| {
        assert!(!v.window_state.prompts.is_busy());
        v.transfer_details(run, request.id, window, cx);
    });
    assert_eq!(details(cx), cancelled);
    // A new batch must not reuse a stale dialog or leave its file picker blocked.
    view.update_in(cx, |v, window, cx| {
        assert_ne!(invite_upload(&v.runs[0], &mut peer).id, request.id);
        v.poll_transfer(window, cx);
    });
    cx.run_until_parked();
    assert!(cx.update(|w, cx| ui::prompt::open_detail(w, cx)).is_none());
    view.read_with(cx, |v, _| v.runs[0].close());
}

#[gpui::test]
fn browsing_an_archive_keeps_the_live_upload_discoverable_without_opening_the_picker(
    app: &mut gpui::TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let (archived, _old) = connected_pair();
    let previous = archived.id();
    let (session, _peer, status) = upload_request();
    let run = session.id();
    let (view, ref mut cx) = terminal(app, archived, &directory);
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
    let (session, _peer, request) = upload_request();
    let run_id = session.id();
    let (view, ref mut cx) = terminal(app, session, &directory);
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
fn dismiss_press_does_not_carry_over_to_the_next_zmodem_batch(app: &mut gpui::TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let (session, mut peer, first) = upload_request();
    let cancel = |session: &Session, id| {
        session.cancel_zmodem(id).unwrap();
        wait_for_transfer(session, |s| s.id == id && s.phase == ZmodemPhase::Cancelled);
    };
    cancel(&session, first.id);
    let (view, ref mut cx) = terminal(app, session, &directory);
    view.update_in(cx, |view, window, cx| view.poll_transfer(window, cx));
    cx.run_until_parked();
    let point = cx.debug_bounds("zmodem-dismiss").unwrap().center();
    cx.simulate_mouse_down(point, gpui::MouseButton::Left, Default::default());

    // The second result replaces the first between frames while the button is held.
    view.update_in(cx, |view, window, cx| {
        let session = &view.runs[0];
        let next = invite_upload(session, &mut peer);
        assert_ne!(next.id, first.id);
        cancel(session, next.id);
        view.poll_transfer(window, cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("zmodem-dismiss").unwrap().contains(&point));
    cx.simulate_mouse_up(point, gpui::MouseButton::Left, Default::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("zmodem-bar").is_some(),
        "stale click dismissed the next batch"
    );
    cx.simulate_click(point, Default::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("zmodem-bar").is_none());

    // The next invitation puts Cancel where the previous result's Close button was.
    let request = view.update_in(cx, |view, window, cx| {
        let request = invite_upload(&view.runs[0], &mut peer);
        view.poll_transfer(window, cx);
        request
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("zmodem-cancel").unwrap().contains(&point));
    crate::app::second_click(cx, point);
    let file = directory.path().join("report.txt");
    std::fs::write(&file, b"test").unwrap();
    view.read_with(cx, |view, _| {
        let session = &view.runs[0];
        session
            .accept_zmodem(request.id, ZmodemSelection::UploadFiles(vec![file]))
            .expect("double-clicking Close cancelled the next invitation");
        let status = wait_for_transfer(session, |s| s.phase != ZmodemPhase::Waiting);
        assert_eq!(status.phase, ZmodemPhase::Running);
        session.close();
    });
}

#[gpui::test]
fn narrow_terminal_keeps_the_transfer_above_output_and_cancel_clickable(
    app: &mut gpui::TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let file = directory
        .path()
        .join(format!("{}.txt", "document".repeat(12)));
    std::fs::write(&file, b"test").unwrap();
    let (session, mut peer, request) = upload_request();
    session
        .accept_zmodem(request.id, ZmodemSelection::UploadFiles(vec![file]))
        .unwrap();
    wait_for_transfer(&session, |s| s.progress.total_bytes == Some(4));
    let (view, ref mut cx) = terminal(app, session, &directory);
    cx.simulate_resize(size(px(256.), px(320.)));
    cx.update(|window, cx| {
        window.activate_window();
        view.read(cx).focus.clone().focus(window, cx);
    });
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
    let point = gpui::point(cancel.right() - px(8.), cancel.center().y);
    cx.simulate_click(point, Default::default());
    view.update_in(cx, |view, window, cx| {
        wait_for_transfer(&view.runs[0], |s| s.phase == ZmodemPhase::Cancelled);
        view.poll_transfer(window, cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("zmodem-dismiss").unwrap().contains(&point));
    crate::app::second_click(cx, point);
    assert!(
        cx.debug_bounds("zmodem-dismiss").is_some(),
        "double-clicking Cancel also dismissed the result"
    );
    cx.update(|window, cx| {
        assert!(
            view.read(cx).focus.is_focused(window),
            "cancel stole the terminal's keyboard focus"
        );
        let session = &view.read(cx).runs[0];
        // The peer starts another batch before the user dismisses the previous result.
        let next = invite_upload(session, &mut peer);
        assert_ne!(next.id, request.id);
        let run_id = session.id();
        view.update(cx, |view, cx| view.dismiss_transfer(run_id, request.id, cx));
        let session = &view.read(cx).runs[0];
        assert_eq!(session.zmodem_status(), Some(next));
        session.close();
    });
}
