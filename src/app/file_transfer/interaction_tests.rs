use super::navigation::finish_listing;
use super::*;
use crate::app::workspace::test_support;

fn select_report(files: &Entity<FileTransferView>, cx: &mut gpui::VisualTestContext) {
    finish_listing(files, cx);
    files.update_in(cx, |view, window, cx| {
        view.focus_handle(cx).focus(window, cx);
        view.reveal_path("/data/report.txt".into(), cx);
    });
    finish_listing(files, cx);
    files.read_with(cx, |view, _| {
        assert_eq!(view.selected_entries()[0].path, "/data/report.txt")
    });
}

#[gpui::test]
fn file_menu_will_not_upload_into_a_different_directory_on_release(app: &mut gpui::TestAppContext) {
    let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
    let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
    select_report(&files, cx);
    files.update_in(cx, |view, window, cx| view.open_panel_menu(window, cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("end up up enter");
    files.update_in(cx, |view, _, cx| view.reveal_path("/".into(), cx));
    finish_listing(&files, cx);
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    cx.run_until_parked();
    files.read_with(cx, |view, _| {
        assert_eq!(view.directory, "/");
        assert!(
            !view.prompt_pending,
            "an old Upload press must not open a picker for /"
        );
        assert!(view.menu.is_none());
    });
}

#[gpui::test]
fn file_menu_keyboard_copies_the_remote_path_and_returns_to_the_selected_row(
    app: &mut gpui::TestAppContext,
) {
    let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
    let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
    select_report(&files, cx);
    cx.simulate_keystrokes("shift-f10 home down enter");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    cx.run_until_parked();
    files.update_in(cx, |view, window, cx| {
        assert_eq!(
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some("/data/report.txt")
        );
        assert!(view.menu.is_none());
        assert!(!view.prompt_pending);
        assert_eq!(view.selected_entries()[0].path, "/data/report.txt");
        assert!(view.search.query.read(cx).focus_handle().is_focused(window));
    });
}

#[gpui::test]
fn file_menu_ignores_stray_releases_and_keeps_navigation_inside_the_menu(
    app: &mut gpui::TestAppContext,
) {
    let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
    let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
    select_report(&files, cx);
    cx.simulate_keystrokes("shift-f10 down");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    cx.run_until_parked();
    files.read_with(cx, |view, _| {
        assert!(
            view.menu.is_some(),
            "an unrelated release must not activate a file action"
        );
        assert!(!view.prompt_pending);
    });
    cx.simulate_keystrokes("home enter down");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    files.read_with(cx, |view, _| {
        assert!(
            view.menu.is_some(),
            "navigation must cancel pending activation"
        );
    });
    cx.simulate_keystrokes("end up enter");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    cx.run_until_parked();
    files.read_with(cx, |view, cx| {
        let editor = view
            .editor
            .as_ref()
            .expect("the row above Delete is Rename");
        assert_eq!(editor.input.read(cx).selected_text(), Some("report"));
    });
    cx.simulate_keystrokes("escape");
    files.read_with(cx, |view, _| {
        assert!(view.editor.is_none());
        assert_eq!(view.selected_entries()[0].path, "/data/report.txt");
    });
}

#[gpui::test]
fn file_list_keeps_selection_until_enter_opens_the_download_picker(app: &mut gpui::TestAppContext) {
    let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
    let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
    select_report(&files, cx);
    for key in ["f4", "f2", "delete", "backspace"] {
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        files.update_in(cx, |view, window, cx| {
            assert!(view.search.query.read(cx).focus_handle().is_focused(window));
            assert_eq!(view.selected_entries()[0].path, "/data/report.txt");
            assert_eq!(view.unavailable_reason(true), None, "{key}");
            assert!(view.menu.is_none());
            assert!(view.visible_error().is_none());
        });
    }
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("picker-filename").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    files.read_with(cx, |view, _| {
        assert!(!view.prompt_pending);
        assert!(view.queue.rows.is_empty());
    });
}

#[gpui::test]
fn enter_downloads_the_whole_selection_only_after_choosing_a_directory(
    app: &mut gpui::TestAppContext,
) {
    let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
    let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
    select_report(&files, cx);
    files.update_in(cx, |view, window, cx| view.begin_name(false, window, cx));
    cx.simulate_input("archive");
    cx.simulate_keystrokes("enter");
    finish_listing(&files, cx);

    for keys in ["ctrl-a", "end shift-home"] {
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        files.read_with(cx, |view, _| assert_eq!(view.selected.len(), 2));
        cx.simulate_event(KeyDownEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
            is_held: true,
            prefer_character_input: false,
        });
        cx.run_until_parked();
        files.read_with(cx, |view, _| {
            assert!(!view.prompt_pending, "repeated Enter after {keys}");
            assert!(view.queue.rows.is_empty());
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("picker-accept").is_some());
        assert!(cx.debug_bounds("picker-filename").is_none());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        files.read_with(cx, |view, _| {
            assert_eq!(view.directory, "/data");
            assert_eq!(view.selected.len(), 2);
            assert!(!view.prompt_pending);
            assert!(view.queue.rows.is_empty());
        });
    }
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.update(|_, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
            dir.path().to_str().unwrap().to_owned(),
        ));
    });
    cx.simulate_keystrokes("ctrl-v enter");
    cx.run_until_parked();
    let accept = cx.debug_bounds("picker-accept").unwrap();
    cx.simulate_click(accept.center(), Default::default());
    cx.run_until_parked();
    files.read_with(cx, |view, _| {
        assert_eq!(view.queue.rows.len(), 2);
        assert_eq!(view.queue.rows[0].batch, view.queue.rows[1].batch);
        for row in &view.queue.rows {
            assert_eq!(row.local, LocalTarget::Ready(dir.path().join(&row.name)));
            assert_eq!(row.remote, format!("/data/{}", row.name));
        }
    });
}

#[gpui::test]
fn status_bar_reveals_the_requested_transfer_without_losing_file_selection(
    app: &mut gpui::TestAppContext,
) {
    let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
    let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
    select_report(&files, cx);
    files.update_in(cx, |view, _, cx| {
        let jobs = (0..8)
            .map(|n| TransferJob {
                name: format!("job-{n}"),
                local: LocalTarget::Ready(dir.path().join(format!("job-{n}"))),
                remote: format!("/other/job-{n}"),
                direction: Direction::Upload,
            })
            .collect();
        assert!(view.queue.enqueue(jobs, SftpConflictPolicy::Skip));
        cx.emit(FileTransferEvent::Updated);
        cx.notify();
    });
    cx.simulate_resize(gpui::size(px(960.), px(460.)));
    cx.run_until_parked();
    for _ in 0..2 {
        let badge = cx.debug_bounds("background-transfers").unwrap();
        cx.simulate_click(badge.center(), Default::default());
        cx.run_until_parked();
        cx.simulate_keystrokes("end enter");
        cx.run_until_parked();
        let target = cx
            .debug_bounds("revealed-file-transfer-7")
            .expect("show the requested transfer");
        assert!(target.bottom() <= badge.top());
        let toggle = cx.debug_bounds("toggle-file-transfers").unwrap();
        cx.simulate_click(toggle.center(), Default::default());
        cx.run_until_parked();
    }
    let toggle = cx.debug_bounds("toggle-file-transfers").unwrap();
    cx.simulate_click(toggle.center(), Default::default());
    cx.run_until_parked();
    let cancel = cx.debug_bounds("cancel-transfer-7").unwrap();
    cx.simulate_click(cancel.center(), Default::default());
    cx.run_until_parked();
    files.read_with(cx, |view, _| {
        assert!(matches!(
            view.queue.rows[7].progress.state,
            SftpTransferState::Cancelled
        ));
        assert!(
            view.queue.rows[..7]
                .iter()
                .all(|r| matches!(r.progress.state, SftpTransferState::Queued))
        );
        assert_eq!(view.selected_entries()[0].path, "/data/report.txt");
    });
}

#[gpui::test]
fn batch_cancel_requires_consent_and_never_cancels_new_downloads(app: &mut gpui::TestAppContext) {
    let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
    let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
    finish_listing(&files, cx);
    cx.update(|_, cx| ui::prompt::install(cx));
    let download = |name: &str| TransferJob {
        name: name.into(),
        local: LocalTarget::NeedsName {
            directory: dir.path().into(),
            is_dir: false,
        },
        remote: format!("/data/{name}"),
        direction: Direction::Download,
    };
    files.update_in(cx, |view, _, cx| {
        assert!(
            view.queue
                .enqueue(vec![download("first")], SftpConflictPolicy::Skip)
        );
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("name-download-0").is_some());
    assert!(cx.debug_bounds("cancel-all-transfers").is_none());
    files.update_in(cx, |view, window, cx| {
        assert!(
            view.queue
                .enqueue(vec![download("second")], SftpConflictPolicy::Skip)
        );
        view.edit_download_name(view.queue.rows[0].id, window, cx);
        cx.notify();
    });
    cx.run_until_parked();
    let open = |cx: &mut gpui::VisualTestContext| {
        let button = cx.debug_bounds("cancel-all-transfers").unwrap();
        cx.simulate_click(button.center(), Default::default());
        cx.run_until_parked();
        cx.update(|window, cx| {
            let detail =
                ui::prompt::open_detail(window, cx).expect("batch cancellation must ask first");
            let expected = rustterm::trf!(i18n_key::SFTP_CANCEL_BATCH_CONFIRMATION, count = 2);
            assert!(
                detail.contains("Files") && detail.contains(&expected),
                "{detail}"
            );
        });
    };
    for keys in ["enter", "escape", "end enter"] {
        open(cx);
        if keys == "end enter" {
            files.update_in(cx, |view, _, _| {
                view.prompts.set_locked(true);
                view.prompts.set_locked(false);
            });
        }
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        files.read_with(cx, |view, _| {
            assert!(view.editor.is_some());
            assert_eq!(view.queue.active_transfers().count(), 2);
        });
    }
    open(cx);
    files.update_in(cx, |view, _, _| {
        assert!(
            view.queue
                .enqueue(vec![download("new")], SftpConflictPolicy::Skip)
        );
    });
    cx.simulate_keystrokes("end enter");
    cx.run_until_parked();
    files.read_with(cx, |view, _| {
        assert!(view.editor.is_none());
        let active = view
            .queue
            .active_transfers()
            .map(|row| row.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(active, ["new"]);
    });
    assert!(cx.debug_bounds("name-download-2").is_some());
}

#[gpui::test]
fn completed_upload_appears_while_another_waits_for_a_decision(app: &mut gpui::TestAppContext) {
    let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
    let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
    select_report(&files, cx);
    let done = dir.path().join("done");
    let report = dir.path().join("report.txt");
    std::fs::create_dir(&done).unwrap();
    std::fs::write(&report, b"report").unwrap();
    files.update_in(cx, |view, _, cx| {
        view.enqueue_upload("/data".into(), &[done, report], cx)
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while files.update_in(cx, |view, _, cx| {
        view.poll_transfers(cx);
        assert!(
            view.unavailable_reason(true).is_none(),
            "uploads must not block the list"
        );
        view.pending_conflict().is_none()
            || !view
                .queue
                .rows
                .iter()
                .any(|row| row.uploaded_name() == Some("done"))
    }) {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    finish_listing(&files, cx);
    files.read_with(cx, |view, _| {
        assert!(view.entries.iter().any(|entry| entry.name == "done"));
        assert_eq!(view.selected_entries()[0].path, "/data/report.txt");
        assert!(view.pending_conflict().is_some());
    });
    assert!(cx.debug_bounds("sftp-conflict-skip").is_some());
    // While the conflict remains open, queue two more completions in one burst.
    let generation = files.read_with(cx, |view, _| view.generation);
    let burst = ["second", "third"].map(|name| dir.path().join(name));
    for path in &burst {
        std::fs::create_dir(path).unwrap();
    }
    files.update_in(cx, |view, _, cx| {
        view.enqueue_upload("/data".into(), &burst, cx)
    });
    while files.update_in(cx, |view, _, cx| {
        view.poll_transfers(cx);
        view.queue
            .rows
            .iter()
            .filter_map(TransferRow::uploaded_name)
            .count()
            < 3
    }) {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    finish_listing(&files, cx);
    files.read_with(cx, |view, _| assert_eq!(view.generation, generation));
    cx.background_executor
        .advance_clock(UPLOAD_REFRESH_INTERVAL);
    files.update_in(cx, |view, _, cx| assert!(view.poll_transfers(cx)));
    finish_listing(&files, cx);
    files.read_with(cx, |view, _| {
        for name in ["second", "third"] {
            assert!(view.entries.iter().any(|e| e.name == name));
        }
        assert_eq!(view.generation, generation + 1);
        assert_eq!(view.selected_entries()[0].path, "/data/report.txt");
    });
}

#[gpui::test]
fn transfer_menu_targets_the_selected_conflict_until_its_decision(app: &mut gpui::TestAppContext) {
    let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
    let (server, files) = test_support::open_files(&ws, dir.path(), cx);
    finish_listing(&files, cx);
    let client = files.read_with(cx, |view, _| view.client.clone());
    server.block_on(client.mkdir("/data/logs")).unwrap();
    let report = dir.path().join("report.txt");
    let logs = dir.path().join("logs");
    std::fs::write(&report, b"new report").unwrap();
    std::fs::create_dir(&logs).unwrap();
    files.update_in(cx, |view, _, cx| {
        view.enqueue_upload("/data".into(), &[report], cx);
        view.enqueue_upload("/data".into(), &[logs], cx);
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while files.update_in(cx, |view, _, cx| {
        view.poll_transfers(cx);
        view.queue
            .rows
            .iter()
            .filter(|row| matches!(row.progress.state, SftpTransferState::Conflict(_)))
            .count()
            != 2
    }) {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    cx.run_until_parked();
    let badge = cx.debug_bounds("background-transfers").unwrap();
    cx.simulate_click(badge.center(), Default::default());
    cx.simulate_keystrokes("end enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("revealed-file-transfer-1").is_some());
    cx.background_executor.advance_clock(Duration::from_secs(3));
    cx.run_until_parked();
    let folder_question = files.read_with(cx, |view, _| {
        let (row, question) = view.pending_conflict().unwrap();
        assert_eq!(row.remote, "/data/logs");
        question.clone()
    });
    assert!(cx.debug_bounds("sftp-conflict-merge").is_some());
    for (selector, target, expected) in [
        ("review-conflict-0", 0, "/data/report.txt"),
        ("review-conflict-1", 1, "/data/logs"),
    ] {
        let review = cx.debug_bounds(selector).unwrap();
        cx.simulate_click(review.center(), Default::default());
        cx.run_until_parked();
        files.read_with(cx, |view, _| {
            assert_eq!(view.pending_conflict().unwrap().0.remote, expected);
            assert_eq!(
                view.transfer_activity().unwrap().source,
                Source::Sftp(target)
            );
        });
    }
    let skip = cx.debug_bounds("sftp-conflict-skip").unwrap();
    cx.simulate_click(skip.center(), Default::default());
    cx.run_until_parked();
    assert!(!folder_question.is_pending());
    files.read_with(cx, |view, _| {
        assert_eq!(
            view.pending_conflict().unwrap().0.remote,
            "/data/report.txt"
        );
    });
    assert!(cx.debug_bounds("sftp-conflict-overwrite").is_some());
}

#[gpui::test]
fn failed_upload_without_a_checkpoint_offers_only_a_fresh_attempt(app: &mut gpui::TestAppContext) {
    let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
    let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
    finish_listing(&files, cx);
    files.update_in(cx, |view, _, cx| {
        view.enqueue_upload("/data".into(), &[dir.path().join("missing.txt")], cx);
    });
    poll_until(&files, cx, |view| !view.queue.has_work());
    assert!(cx.debug_bounds("restart-transfer-0").is_some());
    assert!(
        cx.debug_bounds("retry-transfer-0").is_none(),
        "failure before planning has no progress to resume"
    );
}

fn poll_until(
    files: &Entity<FileTransferView>,
    cx: &mut gpui::VisualTestContext,
    ready: impl Fn(&FileTransferView) -> bool,
) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !files.update_in(cx, |view, _, cx| {
        view.poll_transfers(cx);
        ready(view)
    }) {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    cx.run_until_parked();
}

#[gpui::test]
fn retry_failed_uploads_applies_one_conflict_choice_per_original_batch(
    app: &mut gpui::TestAppContext,
) {
    let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
    let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
    finish_listing(&files, cx);
    let source = dir.path().join("report.txt");
    files.update_in(cx, |view, _, cx| {
        view.enqueue_upload("/data".into(), &[source.clone(), source.clone()], cx);
        view.enqueue_upload("/data".into(), std::slice::from_ref(&source), cx);
    });
    poll_until(&files, cx, |view| !view.queue.has_work());
    assert_eq!(
        files.read_with(cx, |view, _| view.queue.failed_jobs().count()),
        3
    );
    std::fs::write(source, b"new report").unwrap();
    let click = |cx: &mut gpui::VisualTestContext, selector: &'static str| {
        let button = cx.debug_bounds(selector).unwrap();
        cx.simulate_click(button.center(), Default::default());
        cx.run_until_parked();
    };
    click(cx, "retry-failed-transfers");
    poll_until(&files, cx, |view| view.pending_conflict().is_some());
    click(cx, "sftp-conflict-apply");
    click(cx, "sftp-conflict-skip");
    poll_until(&files, cx, |view| {
        let rows = &view.queue.rows;
        let repeated = rows[..2].iter().any(|row| {
            matches!(&row.progress.state, SftpTransferState::Conflict(question) if question.is_pending())
        });
        repeated
            || (rows[..2].iter().all(|row| finished(&row.progress.state))
                && (view.pending_conflict().is_some() || !view.queue.has_work()))
    });
    files.read_with(cx, |view, _| {
        for row in &view.queue.rows[..2] {
            assert_eq!(
                row.progress.state,
                SftpTransferState::Completed(SftpTransferOutcome::Skipped)
            );
        }
        assert_eq!(
            view.pending_conflict().unwrap().0.id,
            2,
            "another batch needs its own decision"
        );
    });
}

#[gpui::test]
fn collision_decisions_remain_visible_in_a_short_window(app: &mut gpui::TestAppContext) {
    let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
    let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
    finish_listing(&files, cx);
    let source = dir.path().join("report.txt");
    std::fs::write(&source, b"report").unwrap();
    files.update_in(cx, |view, _, cx| {
        view.enqueue_upload("/data".into(), &vec![source; 6], cx)
    });
    cx.simulate_resize(gpui::size(px(960.), px(460.)));
    cx.run_until_parked();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while files.update_in(cx, |view, _, cx| {
        view.poll_transfers(cx);
        view.pending_conflict().is_none()
    }) {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    cx.run_until_parked();
    let skip = cx
        .debug_bounds("sftp-conflict-skip")
        .expect("the conflict action must stay visible");
    let badge = cx.debug_bounds("background-transfers").unwrap();
    cx.simulate_click(badge.center(), Default::default());
    cx.run_until_parked();
    cx.simulate_keystrokes("end enter");
    cx.run_until_parked();
    let target = cx.debug_bounds("revealed-file-transfer-5").unwrap();
    assert!(
        target.top() >= skip.bottom() && target.bottom() <= badge.top(),
        "{target:?} vs {skip:?} {badge:?}"
    );
    let toggle = cx.debug_bounds("toggle-file-transfers").unwrap();
    cx.simulate_click(toggle.center(), Default::default());
    cx.run_until_parked();
    let apply = cx.debug_bounds("sftp-conflict-apply").unwrap();
    cx.simulate_click(apply.center(), Default::default());
    cx.run_until_parked();
    let skip = cx.debug_bounds("sftp-conflict-skip").unwrap();
    cx.simulate_click(skip.center(), Default::default());
    while files.update_in(cx, |view, _, cx| view.poll_transfers(cx)) {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    files.read_with(cx, |view, _| {
        assert!(
            view.queue.rows.iter().all(|row| row.progress.state
                == SftpTransferState::Completed(SftpTransferOutcome::Skipped))
        );
    });
}

#[gpui::test]
fn cancelling_download_naming_returns_to_the_file_list(app: &mut gpui::TestAppContext) {
    let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
    let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
    finish_listing(&files, cx);
    files.update_in(cx, |view, _, cx| {
        let job = TransferJob {
            name: "notes".into(),
            local: LocalTarget::NeedsName {
                directory: dir.path().into(),
                is_dir: false,
            },
            remote: "/data/notes".into(),
            direction: Direction::Download,
        };
        assert!(view.queue.enqueue(vec![job], SftpConflictPolicy::Skip));
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("skip-download-0").is_some());
    let name = cx
        .debug_bounds("name-download-0")
        .expect("name this download");
    cx.simulate_click(name.center(), Default::default());
    cx.run_until_parked();
    files.update_in(cx, |view, window, cx| {
        assert!(matches!(
            view.editor.as_ref().unwrap().action,
            NameAction::Download { id: 0, .. }
        ));
        assert!(
            view.editor
                .as_ref()
                .unwrap()
                .input
                .read(cx)
                .focus_handle()
                .is_focused(window)
        );
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    files.update_in(cx, |view, window, cx| {
        assert!(view.editor.is_none());
        assert!(view.search.query.read(cx).focus_handle().is_focused(window));
    });
}

fn occupy_slots(view: &mut FileTransferView, directory: &std::path::Path, count: usize) {
    let jobs = (0..count)
        .map(|n| TransferJob {
            name: format!("pending-{n}"),
            local: LocalTarget::NeedsName {
                directory: directory.into(),
                is_dir: false,
            },
            remote: format!("/data/pending-{n}"),
            direction: Direction::Download,
        })
        .collect();
    assert!(view.queue.enqueue(jobs, SftpConflictPolicy::Skip));
}

#[gpui::test]
fn download_batch_checks_space_before_picking_and_keeps_the_destination_if_space_changes(
    app: &mut gpui::TestAppContext,
) {
    let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
    let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
    select_report(&files, cx);
    files.update_in(cx, |view, window, cx| view.begin_name(false, window, cx));
    cx.simulate_input("archive");
    cx.simulate_keystrokes("enter");
    finish_listing(&files, cx);
    files.update_in(cx, |view, _, cx| {
        occupy_slots(view, dir.path(), MAX_TRANSFER_ROWS - 1);
        cx.notify();
    });
    cx.simulate_keystrokes("ctrl-a enter");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("picker-accept").is_none(),
        "one slot for two downloads"
    );
    assert!(cx.debug_bounds("sftp-error").is_some());
    files.update_in(cx, |view, _, cx| {
        assert_eq!(view.selected.len(), 2);
        assert_eq!(
            view.visible_error().unwrap().render(),
            rustterm::trf!(i18n_key::PICKER_OVER_CAPACITY, selected = 2, available = 1)
        );
        view.queue.cancel(view.queue.rows[0].id);
        cx.notify();
    });
    cx.run_until_parked();
    files.read_with(cx, |view, _| assert!(view.visible_error().is_none()));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("picker-accept").is_some());
    cx.update(|_, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
            dir.path().to_str().unwrap().to_owned(),
        ));
    });
    cx.simulate_keystrokes("ctrl-v enter");
    cx.run_until_parked();
    files.update_in(cx, |view, _, cx| {
        occupy_slots(view, dir.path(), 1);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("picker-over-capacity").is_some());
    assert!(cx.debug_bounds("picker-destination").is_some());
    let button = cx.debug_bounds("picker-accept").unwrap();
    cx.simulate_click(button.center(), Default::default());
    cx.run_until_parked();
    files.update_in(cx, |view, _, cx| {
        assert!(view.prompt_pending);
        view.queue.cancel(view.queue.rows[1].id);
        cx.notify();
    });
    cx.run_until_parked();
    let button = cx.debug_bounds("picker-accept").unwrap();
    cx.simulate_click(button.center(), Default::default());
    cx.run_until_parked();
    files.read_with(cx, |view, _| {
        assert!(!view.prompt_pending);
        let ready = view
            .queue
            .rows
            .iter()
            .filter(|row| matches!(row.local, LocalTarget::Ready(_)));
        assert_eq!(ready.clone().count(), 2);
        for row in ready {
            assert_eq!(row.local, LocalTarget::Ready(dir.path().join(&row.name)));
        }
    });
}

#[gpui::test]
fn upload_picker_keeps_the_selection_until_queue_space_is_available(
    app: &mut gpui::TestAppContext,
) {
    let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
    let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
    finish_listing(&files, cx);
    let source = dir.path().join("batch");
    std::fs::create_dir(&source).unwrap();
    for file in ["a", "b"] {
        std::fs::write(source.join(file), "").unwrap();
    }
    files.update_in(cx, |view, window, cx| {
        occupy_slots(view, dir.path(), MAX_TRANSFER_ROWS - 1);
        view.choose_upload(window, cx);
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
            source.to_str().unwrap().to_owned(),
        ));
    });
    cx.simulate_keystrokes("ctrl-l");
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-v enter");
    cx.run_until_parked();
    for row in ["picker-row-0", "picker-row-1"] {
        let point = cx.debug_bounds(row).unwrap().center();
        cx.simulate_click(point, Default::default());
    }
    cx.run_until_parked();
    let button = cx.debug_bounds("picker-accept").unwrap();
    cx.simulate_click(button.center(), Default::default());
    cx.run_until_parked();
    files.read_with(cx, |view, _| {
        assert!(
            view.prompt_pending,
            "over capacity must keep the picker open"
        )
    });
    assert!(cx.debug_bounds("picker-over-capacity").is_some());
    files.update_in(cx, |view, _, cx| {
        assert_eq!(view.queue.rows.len(), MAX_TRANSFER_ROWS - 1);
        view.queue.cancel(view.queue.rows[0].id);
        cx.notify();
    });
    cx.run_until_parked();
    let button = cx.debug_bounds("picker-accept").unwrap();
    cx.simulate_click(button.center(), Default::default());
    cx.run_until_parked();
    files.read_with(cx, |view, _| {
        assert!(!view.prompt_pending);
        let uploads = view
            .queue
            .rows
            .iter()
            .filter(|row| row.direction == Direction::Upload)
            .map(|row| row.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(uploads, ["a", "b"]);
    });
}
