use super::{Purpose, pick};
use crate::app::ui::prompt::dismiss;
use futures_util::FutureExt;
use gpui::{AppContext, ClipboardItem, Modifiers, TestAppContext, VisualTestContext};
use std::path::Path;

fn enter_path(cx: &mut VisualTestContext, path: &Path) {
    paste_path(cx, path.to_str().unwrap());
}

fn paste_path(cx: &mut VisualTestContext, text: &str) {
    cx.update(|window, cx| {
        window.activate_window();
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-l");
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-v");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
}

fn accept(cx: &mut VisualTestContext) {
    let button = cx.debug_bounds("picker-accept").unwrap();
    cx.simulate_click(button.center(), Default::default());
    cx.run_until_parked();
}

fn click_row(cx: &mut VisualTestContext, selector: &'static str, modifiers: Modifiers) {
    let row = cx.debug_bounds(selector).unwrap();
    cx.simulate_click(row.center(), modifiers);
}

fn second_click(cx: &mut VisualTestContext, position: gpui::Point<gpui::Pixels>) {
    cx.simulate_event(gpui::MouseDownEvent {
        position,
        button: gpui::MouseButton::Left,
        click_count: 2,
        ..Default::default()
    });
    cx.simulate_event(gpui::MouseUpEvent {
        position,
        button: gpui::MouseButton::Left,
        click_count: 2,
        ..Default::default()
    });
    cx.run_until_parked();
}

#[gpui::test]
fn picking_a_file_ends_both_pending_and_erased_searches(app: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let [a, b] = ["a.rdp", "b.rdp"].map(|name| root.path().join(name));
    std::fs::write(&a, "").unwrap();
    std::fs::write(b, "").unwrap();
    let cx = app.add_empty_window();
    for pending in [false, true] {
        let answer = cx.update(|w, cx| pick(Purpose::OpenRdp, "test", w, cx));
        enter_path(cx, root.path());
        if pending {
            let copy =
                cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
            cx.simulate_keystrokes("shift-insert");
            click_row(cx, "picker-row-0", Modifiers::none());
            cx.update(|_, cx| copy.publish("b.rdp".into(), cx));
        } else {
            cx.simulate_input("b.rdp");
            cx.simulate_keystrokes("ctrl-a backspace");
            click_row(cx, "picker-row-0", Modifiers::none());
            cx.simulate_keystrokes("ctrl-z");
        }
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            answer.now_or_never(),
            Some(Some(vec![a.clone()])),
            "pending={pending}"
        );
    }
}

#[gpui::test]
fn rdp_import_enter_opens_the_cursor_even_when_another_file_is_checked(app: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let [a, b] = ["a.rdp", "b.RDP"].map(|name| root.path().join(name));
    std::fs::write(a, "").unwrap();
    std::fs::write(&b, "").unwrap();
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::OpenRdp, "test", w, cx));
    enter_path(cx, root.path());
    click_row(cx, "picker-row-0", Modifiers::none());
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert_eq!(answer.now_or_never(), Some(Some(vec![b])));
}

#[gpui::test]
fn rdp_export_keeps_the_picker_open_for_a_wrong_extension(app: &mut TestAppContext) {
    check_rdp_export_name(app, "office.txt", "other.RDP", "other.RDP");
}

#[gpui::test]
fn rdp_export_keeps_the_picker_open_when_the_filename_matches_a_folder(app: &mut TestAppContext) {
    check_rdp_export_name(app, "office.rdp", "other.RDP", "other.RDP");
}

#[gpui::test]
fn rdp_export_keeps_the_picker_open_for_existing_files_even_with_implicit_extension(
    app: &mut TestAppContext,
) {
    for invalid in ["desktop.rdp", "desktop"] {
        check_rdp_export_name(app, invalid, "other", "other.rdp");
    }
}

fn check_rdp_export_name(app: &mut TestAppContext, invalid: &str, corrected: &str, expected: &str) {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("office.rdp")).unwrap();
    std::fs::write(root.path().join("desktop.rdp"), "").unwrap();
    let cx = app.add_empty_window();
    let mut answer = std::pin::pin!(cx.update(|w, cx| pick(
        Purpose::SaveRdp("draft.rdp".into()),
        "test",
        w,
        cx
    )));
    enter_path(cx, root.path());
    cx.simulate_keystrokes("tab ctrl-a");
    cx.simulate_input(invalid);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(answer.as_mut().now_or_never().is_none());
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input(corrected);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        answer.now_or_never(),
        Some(Some(vec![root.path().join(expected)]))
    );
}

#[gpui::test]
fn save_as_cannot_submit_a_folder_as_the_download_filename(app: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("report")).unwrap();
    let file = root.path().join("report.txt");
    std::fs::write(&file, "").unwrap();
    let cx = app.add_empty_window();
    let mut answer =
        std::pin::pin!(cx.update(|w, cx| pick(Purpose::SaveFile("report".into()), "test", w, cx)));
    enter_path(cx, root.path());
    click_row(cx, "sort-name", Modifiers::none());
    accept(cx);
    assert!(
        answer.as_mut().now_or_never().is_none(),
        "submitted a folder"
    );
    cx.simulate_keystrokes("tab enter");
    cx.run_until_parked();
    assert!(answer.as_mut().now_or_never().is_none());
    cx.simulate_keystrokes("end");
    cx.simulate_input(".txt");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(answer.now_or_never(), Some(Some(vec![file])));
}

#[gpui::test]
fn double_click_in_save_as_edits_only_the_stem_without_submitting(app: &mut TestAppContext) {
    let cx = app.add_empty_window();
    for (purpose, suffix) in [
        (Purpose::SaveFile("draft".into()), ".tar.gz"),
        (Purpose::SaveRdp("draft.rdp".into()), ".rdp"),
    ] {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join(format!("old{suffix}")), "").unwrap();
        let mut answer = std::pin::pin!(cx.update(|w, cx| pick(purpose, "test", w, cx)));
        enter_path(cx, root.path());
        let row = cx.debug_bounds("picker-row-0").unwrap().center();
        cx.simulate_click(row, Modifiers::none());
        second_click(cx, row);
        assert!(answer.as_mut().now_or_never().is_none());
        cx.simulate_input("new");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            answer.now_or_never(),
            Some(Some(vec![root.path().join(format!("new{suffix}"))]))
        );
    }
}

#[gpui::test]
fn double_click_opens_an_rdp_file_but_does_not_submit_an_upload(app: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("office.rdp");
    std::fs::write(&path, "").unwrap();
    let cx = app.add_empty_window();
    for purpose in [Purpose::UploadFiles, Purpose::OpenRdp] {
        let upload = matches!(purpose, Purpose::UploadFiles);
        let mut answer = std::pin::pin!(cx.update(|w, cx| pick(purpose, "test", w, cx)));
        enter_path(cx, root.path());
        let row = cx.debug_bounds("picker-row-0").unwrap().center();
        cx.simulate_click(row, Modifiers::none());
        second_click(cx, row);
        if upload {
            assert!(answer.as_mut().now_or_never().is_none());
            accept(cx);
        }
        assert_eq!(answer.now_or_never(), Some(Some(vec![path.clone()])));
    }
}

#[gpui::test]
fn picker_select_all_obeys_the_transfer_mode_and_leaves_confirmation_to_the_user(
    app: &mut TestAppContext,
) {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("folder");
    std::fs::create_dir(&folder).unwrap();
    let [a, b] = ["a.txt", "b.txt"].map(|name| root.path().join(name));
    for file in [&a, &b] {
        std::fs::write(file, "").unwrap();
    }
    let cx = app.add_empty_window();
    for purpose in [
        Purpose::UploadFiles,
        Purpose::UploadItems("/srv".into()),
        Purpose::CopyToRemoteClipboard,
    ] {
        let mut expected = vec![a.clone(), b.clone()];
        if !matches!(purpose, Purpose::UploadFiles) {
            expected.insert(0, folder.clone());
        }
        let mut answer = std::pin::pin!(cx.update(|w, cx| pick(purpose, "test", w, cx)));
        enter_path(cx, root.path());
        cx.simulate_keystrokes("end space ctrl-a ctrl-a enter");
        assert!(answer.as_mut().now_or_never().is_none());
        accept(cx);
        assert_eq!(answer.now_or_never(), Some(Some(expected)));
    }
}

#[gpui::test]
fn picker_copy_shortcut_copies_checked_paths_in_view_order_and_respects_edits(
    app: &mut TestAppContext,
) {
    let root = tempfile::tempdir().unwrap();
    let [a, b] = ["a file.txt", "b 报告.txt"].map(|name| root.path().join(name));
    for file in [&a, &b] {
        std::fs::write(file, "").unwrap();
    }
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
    enter_path(cx, root.path());
    click_row(cx, "sort-name", Modifiers::none());
    let batch = format!("{}\n{}", b.display(), a.display());
    for (keys, expected) in [
        ("end ctrl-c", root.path().to_str().unwrap()),
        ("end space home ctrl-insert", a.to_str().unwrap()),
        ("ctrl-a ctrl-c", batch.as_str()),
        ("f i l e ctrl-a ctrl-c", "file"),
        ("escape ctrl-insert", batch.as_str()),
        ("ctrl-l ctrl-c", root.path().to_str().unwrap()),
    ] {
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.as_deref(), Some(expected), "{keys}");
    }
    cx.simulate_keystrokes(". enter");
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-l ctrl-c escape");
    let address = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(address.as_deref(), root.path().to_str());
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![b, a])));
}

#[cfg(unix)]
#[gpui::test]
fn picker_copy_shortcut_never_splits_a_file_name_into_multiple_paths(app: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    for name in ["a", "b\nc", "z"] {
        std::fs::write(root.path().join(name), "").unwrap();
    }
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
    enter_path(cx, root.path());
    cx.simulate_keystrokes("end space ctrl-c ctrl-a ctrl-c escape");
    let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(copied.as_deref(), root.path().join("z").to_str());
    assert_eq!(answer.now_or_never(), Some(None));
}

#[gpui::test]
fn picker_header_can_clear_a_batch_and_search_select_all_only_edits_text(app: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let [a, b] = ["a.txt", "b.txt"].map(|name| root.path().join(name));
    for file in [&a, &b] {
        std::fs::write(file, "").unwrap();
    }
    let cx = app.add_empty_window();
    let mut answer = std::pin::pin!(cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx)));
    enter_path(cx, root.path());
    cx.simulate_keystrokes("home space");
    click_row(cx, "picker-select-all", Modifiers::none());
    click_row(cx, "picker-select-all", Modifiers::none());
    accept(cx);
    assert!(answer.as_mut().now_or_never().is_none());
    cx.simulate_keystrokes("a ctrl-a b enter");
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![b])));
}

#[gpui::test]
fn picker_typing_finds_names_without_losing_uploads_and_escape_only_exits_search(
    app: &mut TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let [a, b, c, d] =
        ["a", "b", "weekly.txt", "日报告.txt"].map(|name| directory.path().join(name));
    for file in [&a, &b, &c, &d] {
        std::fs::write(file, "").unwrap();
    }
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
    enter_path(cx, directory.path());
    cx.simulate_keystrokes("home space");
    cx.simulate_input("报告");
    cx.simulate_keystrokes("escape space");
    cx.simulate_keystrokes("w e e k");
    cx.simulate_keystrokes("escape space");
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![a, c, d])));
}

#[gpui::test]
fn picker_search_cycles_matches_and_unmatched_enter_never_confirms_the_previous_file(
    app: &mut TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let [a, b, c] = ["log-a", "other", "test-LOG"].map(|name| directory.path().join(name));
    for file in [&a, &b, &c] {
        std::fs::write(file, "").unwrap();
    }
    let cx = app.add_empty_window();
    let mut answer = std::pin::pin!(cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx)));
    enter_path(cx, directory.path());
    cx.simulate_keystrokes("home l o g up enter");
    cx.simulate_input("absent");
    cx.simulate_keystrokes("enter");
    assert!(answer.as_mut().now_or_never().is_none());
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![c])));
}

#[gpui::test]
fn file_search_pages_across_sparse_results_without_selecting_intermediate_files(
    app: &mut TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let [first, last] = ["a-log", "z-log"].map(|name| directory.path().join(name));
    for file in [&first, &last] {
        std::fs::write(file, "").unwrap();
    }
    for i in 0..40 {
        std::fs::write(directory.path().join(format!("other-{i:02}")), "").unwrap();
    }
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
    enter_path(cx, directory.path());
    cx.simulate_keystrokes("home l o g pagedown pagedown enter");
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![last])));
}

#[gpui::test]
fn picker_search_keeps_path_paste_and_tab_to_filename_separate(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("old.txt"), "").unwrap();
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| {
        w.activate_window();
        cx.write_to_clipboard(ClipboardItem::new_string(
            directory.path().to_str().unwrap().to_owned(),
        ));
        pick(Purpose::SaveFile("suggested.txt".into()), "test", w, cx)
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-v enter");
    cx.run_until_parked();
    cx.simulate_keystrokes("o l d tab ctrl-a");
    cx.simulate_input("new.txt");
    cx.simulate_keystrokes("enter");
    assert_eq!(
        answer.now_or_never(),
        Some(Some(vec![directory.path().join("new.txt")]))
    );
}

#[gpui::test]
fn disabled_upload_explains_why_and_cannot_submit_an_empty_selection(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
    enter_path(cx, directory.path());
    assert!(cx.debug_bounds("picker-destination").is_none());
    let button = cx.debug_bounds("picker-accept").unwrap();
    cx.simulate_mouse_move(button.center(), None, Default::default());
    cx.run_until_parked();
    cx.background_executor
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    assert!(cx.debug_bounds("ui-tooltip").is_some());
    accept(cx);
    cx.simulate_keystrokes("escape");
    assert_eq!(answer.now_or_never(), Some(None));
}

#[gpui::test]
fn open_picker_follows_the_file_icon_preference(app: &mut TestAppContext) {
    use crate::app::ui::{self, Icon};
    use rustterm::config::SftpIconTheme;

    let directory = tempfile::tempdir().unwrap();
    for name in ["main.go", "Dockerfile"] {
        std::fs::write(directory.path().join(name), "").unwrap();
    }
    let cx = app.add_empty_window();
    cx.update(|_, cx| ui::set_file_icon_theme(SftpIconTheme::JetBrains, cx));
    let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
    cx.run_until_parked();
    enter_path(cx, directory.path());

    let light = ui::is_light_theme();
    let jetbrains = ["main.go", "dockerfile"].map(|name| ui::jetbrains::file(name, light).unwrap());
    let themes = [
        (SftpIconTheme::JetBrains, jetbrains),
        (
            SftpIconTheme::VsCodeSeti,
            [Icon::SetiGo.path(), Icon::SetiDocker.path()],
        ),
        (
            SftpIconTheme::RustTerm,
            [Icon::FileGo.path(), Icon::Container.path()],
        ),
    ];
    for (theme, expected) in themes {
        cx.update(|_, cx| ui::set_file_icon_theme(theme, cx));
        cx.run_until_parked();
        for path in expected {
            assert!(cx.debug_bounds(path).is_some(), "{theme:?} {path}");
        }
    }
    cx.simulate_keystrokes("escape");
    assert_eq!(answer.now_or_never(), Some(None));
}

#[gpui::test]
fn picker_waits_for_a_copied_path_before_leaving_the_address_or_uploading(
    app: &mut TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let [old, new] = ["old.txt", "new.txt"].map(|name| directory.path().join(name));
    for path in [&old, &new] {
        std::fs::write(path, "").unwrap();
    }
    let cx = app.add_empty_window();
    for keys in ["ctrl-v enter", "ctrl-l ctrl-v enter"] {
        let mut answer =
            std::pin::pin!(cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx)));
        enter_path(cx, &old);
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        accept(cx);
        assert!(
            answer.as_mut().now_or_never().is_none(),
            "{keys} accepted the old path"
        );
        cx.update(|_, cx| copy.publish(new.to_str().unwrap().to_owned(), cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(
            answer.as_mut().now_or_never().is_none(),
            "{keys} skipped review"
        );
        accept(cx);
        assert_eq!(answer.now_or_never(), Some(Some(vec![new.clone()])));
    }
}

#[gpui::test]
fn save_waits_for_the_new_filename_instead_of_confirming_the_suggestion(app: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let cx = app.add_empty_window();
    let mut answer =
        std::pin::pin!(cx.update(|w, cx| pick(Purpose::SaveFile("old.csv".into()), "test", w, cx)));
    enter_path(cx, root.path());
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("tab ctrl-a ctrl-v enter");
    cx.run_until_parked();
    assert!(
        answer.as_mut().now_or_never().is_none(),
        "Enter saved the previous filename"
    );
    accept(cx);
    assert!(answer.as_mut().now_or_never().is_none());
    cx.update(|_, cx| copy.publish("new.csv".into(), cx));
    cx.run_until_parked();
    assert!(answer.as_mut().now_or_never().is_none());
    cx.simulate_keystrokes("enter");
    assert_eq!(
        answer.now_or_never(),
        Some(Some(vec![root.path().join("new.csv")]))
    );
}

fn copied_files(paths: &[std::path::PathBuf]) -> ClipboardItem {
    gpui::ClipboardEntry::ExternalPaths(gpui::ExternalPaths(paths.iter().cloned().collect())).into()
}

#[gpui::test]
fn picker_pastes_one_copied_file_in_the_list_or_address_without_submitting(
    app: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("发布 01 #1.pdf");
    let old = dir.path().join("old.pdf");
    std::fs::write(&file, b"document").unwrap();
    std::fs::write(&old, b"previous selection").unwrap();
    let cx = app.add_empty_window();
    for keys in [
        "ctrl-v",
        "ctrl-shift-v",
        "shift-insert",
        "ctrl-l ctrl-v",
        "ctrl-l shift-insert",
    ] {
        let mut answer =
            std::pin::pin!(cx.update(|window, cx| pick(Purpose::UploadFiles, "test", window, cx)));
        enter_path(cx, &old);
        cx.update(|_, cx| {
            let mut item = copied_files(std::slice::from_ref(&file));
            item.entries
                .insert(0, old.to_str().unwrap().to_owned().into());
            cx.write_to_clipboard(item);
        });
        cx.simulate_keystrokes(keys);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(answer.as_mut().now_or_never().is_none(), "{keys}");
        accept(cx);
        assert_eq!(
            answer.now_or_never(),
            Some(Some(vec![file.clone()])),
            "{keys}"
        );
    }
}

#[gpui::test]
fn picker_secondary_pastes_search_text_and_check_files_without_reusing_a_selection(
    app: &mut TestAppContext,
) {
    let root = tempfile::tempdir().unwrap();
    let [a, b] = ["alpha.txt", "beta.txt"].map(|name| root.path().join(name));
    for path in [&a, &b] {
        std::fs::write(path, "").unwrap();
    }
    let cx = app.add_empty_window();
    for keys in ["ctrl-shift-v", "shift-insert"] {
        let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
        enter_path(cx, &a);
        cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("bet".into())));
        cx.simulate_keystrokes(keys);
        cx.simulate_keystrokes("enter");
        accept(cx);
        assert_eq!(
            answer.now_or_never(),
            Some(Some(vec![a.clone(), b.clone()])),
            "{keys}"
        );
    }
}

#[gpui::test]
fn picker_rejects_a_copied_batch_without_reusing_an_earlier_upload(app: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let paths = ["old.txt", "new.txt"].map(|name| dir.path().join(name));
    for path in &paths {
        std::fs::write(path, b"file").unwrap();
    }
    let cx = app.add_empty_window();
    let mut answer = std::pin::pin!(cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx)));
    enter_path(cx, &paths[0]);
    // A file offer can also advertise text. Never turn a failed file read
    // into a different upload by accepting its text representation.
    let mut unreadable = copied_files(&[]);
    unreadable
        .entries
        .push(paths[1].to_str().unwrap().to_owned().into());
    for item in [
        copied_files(&paths),
        unreadable,
        ClipboardItem::new_string(String::new()),
    ] {
        cx.update(|_, cx| cx.write_to_clipboard(item));
        cx.simulate_keystrokes("ctrl-v enter");
        cx.run_until_parked();
        accept(cx);
        assert!(answer.as_mut().now_or_never().is_none());
        assert!(cx.debug_bounds("input-validation-error").is_some());
        cx.simulate_keystrokes("escape");
    }
    enter_path(cx, &paths[1]);
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![paths[1].clone()])));
}

#[gpui::test]
fn picker_decodes_a_local_file_uri_once_before_review(app: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("发布 01 #1 %20.pdf");
    std::fs::write(&file, b"document").unwrap();
    let cx = app.add_empty_window();
    let mut answer =
        std::pin::pin!(cx.update(|w, cx| pick(Purpose::UploadItems("/srv".into()), "test", w, cx)));
    cx.run_until_parked();
    paste_path(cx, url::Url::from_file_path(&file).unwrap().as_str());
    assert!(answer.as_mut().now_or_never().is_none());
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![file])));
}

#[gpui::test]
fn entering_a_file_path_selects_it_without_uploading(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("release notes.txt");
    std::fs::write(&path, "notes").unwrap();
    let cx = app.add_empty_window();
    let mut answer = std::pin::pin!(cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx)));
    cx.run_until_parked();
    enter_path(cx, &path);
    assert!(answer.as_mut().now_or_never().is_none());
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![path])));
}

#[cfg(windows)]
#[gpui::test]
fn pasting_an_explorer_copy_as_path_selects_the_file_for_either_upload(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("release notes.txt");
    std::fs::write(&path, "notes").unwrap();
    let quoted = format!(r#""{}""#, path.display());
    let cx = app.add_empty_window();
    for purpose in [Purpose::UploadFiles, Purpose::UploadItems("/srv".into())] {
        let mut answer = std::pin::pin!(cx.update(|w, cx| pick(purpose, "test", w, cx)));
        cx.run_until_parked();
        paste_path(cx, &quoted);
        assert!(answer.as_mut().now_or_never().is_none());
        accept(cx);
        assert_eq!(answer.now_or_never(), Some(Some(vec![path.clone()])));
    }
}

#[gpui::test]
fn sorting_keeps_a_pending_file_search_from_submitting_the_previous_upload(
    app: &mut TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let [checked, target] = ["alpha", "beta"].map(|name| directory.path().join(name));
    for file in [&checked, &target] {
        std::fs::write(file, "").unwrap();
    }
    let cx = app.add_empty_window();
    let mut answer = std::pin::pin!(cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx)));
    enter_path(cx, &checked);
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("shift-insert");
    click_row(cx, "sort-name", Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("sort-descending").is_some());
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(
        answer.as_mut().now_or_never().is_none(),
        "submitted an unrelated file"
    );

    cx.update(|_, cx| copy.publish("bet".into(), cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![target, checked])));
}

#[gpui::test]
fn picker_listing_changes_keep_search_guards_and_refresh_the_matches(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let old = directory.path().join("a");
    let new = directory.path().join("zzz");
    std::fs::write(&old, "").unwrap();
    let cx = app.add_empty_window();
    let mut answer = std::pin::pin!(cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx)));
    enter_path(cx, &old);
    cx.simulate_input("zzz");
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    assert!(
        answer.as_mut().now_or_never().is_none(),
        "refresh submitted an unmatched upload"
    );
    std::fs::write(&new, "").unwrap();
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![old, new])));
}

#[gpui::test]
fn picker_refresh_does_not_submit_another_match_when_the_current_file_disappears(
    app: &mut TestAppContext,
) {
    for searching in [true, false] {
        let directory = tempfile::tempdir().unwrap();
        let [checked, current] = ["build-a", "build-b"].map(|name| directory.path().join(name));
        std::fs::write(&checked, "").unwrap();
        std::fs::write(&current, "").unwrap();
        let cx = app.add_empty_window();
        let mut answer =
            std::pin::pin!(cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx)));
        enter_path(cx, &checked);
        if searching {
            cx.simulate_input("build-");
        }
        cx.simulate_keystrokes("down");
        std::fs::remove_file(current).unwrap();
        for _ in 0..2 {
            cx.simulate_keystrokes("f5");
            cx.run_until_parked();
        }
        assert!(cx.debug_bounds("picker-row-1").is_none());
        crate::app::repeat_key(cx, "down");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(
            answer.as_mut().now_or_never().is_none(),
            "Enter submitted a different file after refresh"
        );
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert_eq!(answer.now_or_never(), Some(Some(vec![checked])));
    }
}

#[gpui::test]
fn picker_rejected_search_paste_cannot_submit_the_previous_file(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("report.txt");
    std::fs::write(&file, "").unwrap();
    let cx = app.add_empty_window();
    let mut answer = std::pin::pin!(cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx)));
    enter_path(cx, &file);
    cx.simulate_input("report");
    crate::app::text_input::paste_oversized_text(cx);
    cx.simulate_keystrokes("ctrl-down enter");
    cx.run_until_parked();
    assert!(answer.as_mut().now_or_never().is_none());
    assert!(cx.debug_bounds("input-validation-error").is_some());
    click_row(cx, "picker-locations", Modifiers::none());
    cx.simulate_keystrokes("down escape enter");
    cx.run_until_parked();
    assert!(
        answer.as_mut().now_or_never().is_none(),
        "moving in Locations confirmed the previous search result"
    );
    assert!(cx.debug_bounds("input-validation-error").is_some());
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert_eq!(answer.now_or_never(), Some(Some(vec![file])));
}

#[gpui::test]
fn picker_typing_while_opening_a_folder_finds_the_new_folders_match(app: &mut TestAppContext) {
    use super::{Control, Directory, Picker, PickerMode, Visit};
    let root = tempfile::tempdir().unwrap();
    let child = root.path().join("child");
    let target = child.join("new-log");
    std::fs::create_dir(&child).unwrap();
    std::fs::write(root.path().join("old-log"), "").unwrap();
    std::fs::write(&target, "").unwrap();
    let (view, cx) = app.add_window_view(|w, cx| {
        Picker::new(
            Purpose::UploadFiles,
            "Upload".into(),
            Default::default(),
            Some(root.path().to_owned()),
            w,
            cx,
        )
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let (release, gate) = tokio::sync::oneshot::channel();
    view.update_in(cx, |view, window, cx| {
        view.focus_control(Control::List, window, cx);
        view.load(
            async move {
                gate.await.unwrap();
                Directory::browse(&child, PickerMode::Files)
            },
            Visit::Browse,
            window,
            cx,
        );
    });
    cx.run_until_parked();
    cx.simulate_input("log");
    release.send(()).unwrap();
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    accept(cx);
    view.read_with(cx, |view, _| {
        assert_eq!(*view.output.borrow(), Some(vec![target]))
    });
}

#[gpui::test]
fn reentering_a_missing_save_folder_never_turns_its_name_into_a_file(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path().join("volume 1");
    std::fs::create_dir(&folder).unwrap();
    let uri = url::Url::from_file_path(&folder).unwrap();
    let cx = app.add_empty_window();
    for address in [None, Some("."), Some(uri.as_str())] {
        let mut answer = std::pin::pin!(cx.update(|w, cx| pick(
            Purpose::SaveFile("report.csv".into()),
            "test",
            w,
            cx
        )));
        enter_path(cx, &folder);
        std::fs::remove_dir(&folder).unwrap();
        if let Some(address) = address {
            paste_path(cx, address);
        } else {
            cx.simulate_keystrokes("ctrl-l enter");
        }
        cx.run_until_parked();
        accept(cx);
        assert_eq!(
            answer.as_mut().now_or_never(),
            None,
            "{address:?} saved as the missing folder"
        );
        cx.simulate_keystrokes("escape");
        accept(cx);
        assert!(answer.as_mut().now_or_never().is_none());
        std::fs::create_dir(&folder).unwrap();
        cx.simulate_keystrokes("f5");
        cx.run_until_parked();
        accept(cx);
        assert_eq!(
            answer.now_or_never(),
            Some(Some(vec![folder.join("report.csv")]))
        );
    }
}

#[gpui::test]
fn picker_failed_refresh_blocks_stale_uploads_until_the_folder_recovers(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let parent = directory.path().join("volume");
    let offline = directory.path().join("offline");
    std::fs::create_dir(&parent).unwrap();
    let file = parent.join("item");
    std::fs::write(&file, "").unwrap();
    let cx = app.add_empty_window();
    for keys in [
        "f5",
        "ctrl-l enter",
        "ctrl-l . enter",
        "ctrl-l . / enter",
        "ctrl-l . tab",
    ] {
        let mut answer =
            std::pin::pin!(cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx)));
        enter_path(cx, &file);
        std::fs::rename(&parent, &offline).unwrap();
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        accept(cx);
        assert!(
            answer.as_mut().now_or_never().is_none(),
            "{keys} accepted the previous selection"
        );
        if keys != "f5" {
            cx.simulate_keystrokes("escape");
        }
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            answer.as_mut().now_or_never(),
            None,
            "{keys} let Enter submit a missing file"
        );
        accept(cx);
        assert!(
            answer.as_mut().now_or_never().is_none(),
            "submitted a file from a missing directory"
        );
        std::fs::rename(&offline, &parent).unwrap();
        cx.simulate_keystrokes("f5");
        cx.run_until_parked();
        accept(cx);
        assert_eq!(answer.now_or_never(), Some(Some(vec![file.clone()])));
    }
}

#[gpui::test]
fn failed_folder_open_requires_a_new_destination_even_after_refresh(app: &mut TestAppContext) {
    for keys in ["home", "end space home"] {
        check_missing_destination(app, |cx| cx.simulate_keystrokes(keys), "enter");
    }
}

#[gpui::test]
fn failed_save_folder_open_keeps_the_name_until_a_new_folder_is_chosen(app: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let [missing, other] = ["missing", "other"].map(|name| root.path().join(name));
    std::fs::create_dir(&other).unwrap();
    let cx = app.add_empty_window();
    for (purpose, name) in [
        (Purpose::SaveFile("draft.csv".into()), "report.csv"),
        (Purpose::SaveRdp("draft.rdp".into()), "office.rdp"),
    ] {
        std::fs::create_dir(&missing).unwrap();
        let mut answer = std::pin::pin!(cx.update(|w, cx| pick(purpose, "test", w, cx)));
        enter_path(cx, root.path());
        cx.simulate_keystrokes("tab ctrl-a");
        cx.simulate_input(name);
        cx.simulate_keystrokes("shift-tab home");
        std::fs::remove_dir(&missing).unwrap();
        for key in ["enter", "f5"] {
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
            accept(cx);
            assert_eq!(
                answer.as_mut().now_or_never(),
                None,
                "{key} saved in the parent"
            );
        }
        let row = cx.debug_bounds("picker-row-0").unwrap().center();
        cx.simulate_click(row, Modifiers::none());
        second_click(cx, row);
        accept(cx);
        assert_eq!(answer.now_or_never(), Some(Some(vec![other.join(name)])));
    }
}

#[gpui::test]
fn choosing_an_existing_save_name_after_a_failed_visit_confirms_its_directory(
    app: &mut TestAppContext,
) {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("missing");
    std::fs::create_dir(&missing).unwrap();
    std::fs::write(root.path().join("example.csv"), "").unwrap();
    let cx = app.add_empty_window();
    let mut answer = std::pin::pin!(cx.update(|w, cx| pick(
        Purpose::SaveFile("draft.csv".into()),
        "test",
        w,
        cx
    )));
    enter_path(cx, root.path());
    std::fs::remove_dir(&missing).unwrap();
    cx.simulate_keystrokes("home enter");
    cx.run_until_parked();
    accept(cx);
    assert!(answer.as_mut().now_or_never().is_none());
    let row = cx.debug_bounds("picker-row-1").unwrap().center();
    cx.simulate_click(row, Modifiers::none());
    assert!(
        cx.debug_bounds("picker-row-1").unwrap().contains(&row),
        "dismissing the error moved the row before the second click"
    );
    second_click(cx, row);
    cx.simulate_input("new");
    accept(cx);
    assert_eq!(
        answer.now_or_never(),
        Some(Some(vec![root.path().join("new.csv")]))
    );
}

#[gpui::test]
fn picker_refresh_never_substitutes_the_parent_of_a_missing_destination(app: &mut TestAppContext) {
    check_missing_destination(
        app,
        |cx| click_row(cx, "picker-row-0", Modifiers::none()),
        "f5",
    );
}

fn check_missing_destination(
    app: &mut TestAppContext,
    select: impl Fn(&mut VisualTestContext),
    action: &str,
) {
    let directory = tempfile::tempdir().unwrap();
    let [chosen, other] = ["chosen", "other"].map(|name| directory.path().join(name));
    std::fs::create_dir(&other).unwrap();
    let cx = app.add_empty_window();
    for purpose in [
        Purpose::ShareReadOnlyFolder,
        Purpose::DownloadDirectory,
        Purpose::DownloadItems(2),
    ] {
        std::fs::create_dir(&chosen).unwrap();
        let mut answer = std::pin::pin!(cx.update(|w, cx| pick(purpose, "test", w, cx)));
        enter_path(cx, directory.path());
        select(cx);
        std::fs::remove_dir(&chosen).unwrap();
        for key in [action, "f5"] {
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
            accept(cx);
            assert_eq!(
                answer.as_mut().now_or_never(),
                None,
                "{key} must not submit the parent or a previous selection"
            );
        }
        click_row(cx, "picker-row-0", Modifiers::none());
        accept(cx);
        assert_eq!(answer.now_or_never(), Some(Some(vec![other.clone()])));
    }
}

#[gpui::test]
fn picker_refresh_requires_a_fresh_choice_even_if_the_folder_returns(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let chosen = directory.path().join("reports");
    std::fs::create_dir(&chosen).unwrap();
    let cx = app.add_empty_window();
    let mut answer =
        std::pin::pin!(cx.update(|w, cx| pick(Purpose::ShareReadOnlyFolder, "test", w, cx)));
    enter_path(cx, directory.path());
    cx.simulate_keystrokes("home space");
    std::fs::remove_dir(&chosen).unwrap();
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
    std::fs::create_dir(&chosen).unwrap();
    click_row(cx, "picker-refresh", Modifiers::none());
    cx.run_until_parked();
    accept(cx);
    assert_eq!(answer.as_mut().now_or_never(), None);
    enter_path(cx, directory.path());
    accept(cx);
    assert_eq!(
        answer.now_or_never(),
        Some(Some(vec![directory.path().into()]))
    );
}

#[gpui::test]
fn picker_listing_changes_cannot_select_a_replacement_file_on_mouse_release(
    app: &mut TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let [a, b, c] = ["a", "b", "c"].map(|n| directory.path().join(n));
    std::fs::write(&b, "").unwrap();
    std::fs::write(&c, "").unwrap();
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
    enter_path(cx, &c);
    let point = cx.debug_bounds("picker-row-0").unwrap().center();
    cx.simulate_mouse_down(point, gpui::MouseButton::Left, Modifiers::none());
    std::fs::write(&a, "").unwrap();
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
    cx.simulate_mouse_up(point, gpui::MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![c])));
}

#[gpui::test]
fn picker_listing_changes_return_to_the_folder_row_without_checking_it(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let [first, nested, last] = ["a", "b", "c"].map(|name| directory.path().join(name));
    for folder in [&first, &nested, &last] {
        std::fs::create_dir(folder).unwrap();
    }
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::DownloadDirectory, "test", w, cx));
    enter_path(cx, &nested);
    click_row(cx, "picker-parent-crumb", Modifiers::none());
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![nested])));
}

#[gpui::test]
fn picker_listing_changes_alt_up_returns_to_the_parent_from_the_list(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let nested = directory.path().join("nested");
    std::fs::create_dir(&nested).unwrap();
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::DownloadDirectory, "test", w, cx));
    enter_path(cx, &nested);
    cx.simulate_input("missing");
    cx.simulate_keystrokes("alt-up");
    cx.run_until_parked();
    accept(cx);
    assert_eq!(
        answer.now_or_never(),
        Some(Some(vec![directory.path().into()]))
    );
}

#[gpui::test]
fn refresh_reloads_the_sorted_listing_and_keeps_only_surviving_uploads(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let [a, b, c, d, f, g] = ["a", "b", "c", "d", "f", "g"].map(|n| directory.path().join(n));
    for file in [&a, &b, &c, &d] {
        std::fs::write(file, "").unwrap();
    }
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::UploadItems("/srv".into()), "test", w, cx));
    enter_path(cx, directory.path());
    click_row(cx, "sort-name", Modifiers::none());
    cx.simulate_keystrokes("home down down space up space");
    std::fs::remove_file(&b).unwrap();
    std::fs::write(f, "").unwrap();
    std::fs::write(g, "").unwrap();
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("picker-row-4").is_some(),
        "the new files should appear"
    );
    assert!(cx.debug_bounds("sort-descending").is_some());
    cx.simulate_keystrokes("up space");
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![d, c])));
}

#[gpui::test]
fn refresh_and_history_show_new_files_at_the_top_without_retargeting_uploads(
    app: &mut TestAppContext,
) {
    for revisit in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        for i in 0..40 {
            std::fs::write(directory.path().join(format!("b-{i:02}")), "").unwrap();
        }
        let cx = app.add_empty_window();
        cx.simulate_resize(gpui::size(gpui::px(408.), gpui::px(520.)));
        let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
        enter_path(cx, directory.path());
        cx.simulate_keystrokes("home space");
        let top = cx.debug_bounds("picker-row-0").unwrap().top();
        if revisit {
            enter_path(cx, other.path());
        }
        for i in 0..10 {
            std::fs::write(directory.path().join(format!("a-{i:02}")), "").unwrap();
        }
        cx.simulate_keystrokes(if revisit { "alt-left" } else { "f5" });
        cx.run_until_parked();
        assert_eq!(
            cx.debug_bounds("picker-row-0").map(|row| row.top()),
            Some(top)
        );
        if revisit {
            cx.simulate_keystrokes("home space");
        }
        accept(cx);
        let name = if revisit { "a-00" } else { "b-00" };
        assert_eq!(
            answer.now_or_never(),
            Some(Some(vec![directory.path().join(name)]))
        );
    }
}

fn numbered_directory() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    for i in 0..40 {
        std::fs::write(directory.path().join(format!("{i:02}")), "").unwrap();
    }
    directory
}

#[gpui::test]
fn refreshing_after_a_deletion_keeps_the_next_visible_file_in_place(app: &mut TestAppContext) {
    let directory = numbered_directory();
    let cx = app.add_empty_window();
    cx.simulate_resize(gpui::size(gpui::px(408.), gpui::px(520.)));
    let _answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
    enter_path(cx, directory.path());
    let start = cx.debug_bounds("picker-row-0").unwrap().top();
    let position = cx.debug_bounds("picker-row-1").unwrap().center();
    cx.simulate_event(gpui::ScrollEvent {
        position,
        delta: gpui::ScrollDelta::Pixels(gpui::point(
            gpui::px(0.),
            gpui::px(-8. * super::ROW_HEIGHT - 5.),
        )),
        ..Default::default()
    });
    cx.run_until_parked();
    let top = cx.debug_bounds("picker-row-10").unwrap().top();
    for file in ["08", "09"] {
        std::fs::remove_file(directory.path().join(file)).unwrap();
    }
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
    assert_eq!(cx.debug_bounds("picker-row-8").unwrap().top(), top);

    // An empty listing has no scrollable rows. New files must start at the top.
    for i in (0..8).chain(10..40) {
        std::fs::remove_file(directory.path().join(format!("{i:02}"))).unwrap();
    }
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
    assert!(cx.debug_bounds("picker-row-8").is_none());
    for i in 0..20 {
        std::fs::write(directory.path().join(format!("new-{i}")), "").unwrap();
    }
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
    assert_eq!(
        cx.debug_bounds("picker-row-0").map(|row| row.top()),
        Some(start)
    );
}

#[gpui::test]
fn reopening_the_same_folder_and_refreshing_keeps_the_viewport_and_range_anchor(
    app: &mut TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let files: Vec<_> = (0..40)
        .map(|i| directory.path().join(format!("{i:02}")))
        .collect();
    for file in &files {
        std::fs::write(file, "").unwrap();
    }
    let cx = app.add_empty_window();
    cx.simulate_resize(gpui::size(gpui::px(408.), gpui::px(520.)));
    let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
    enter_path(cx, directory.path());
    cx.simulate_keystrokes("end space up ctrl-l");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("picker-row-39").is_some());
    std::fs::write(directory.path().join("00b"), "").unwrap();
    click_row(cx, "picker-refresh", Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("picker-row-40").is_some());
    cx.simulate_keystrokes("shift-up");
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(files[37..].to_vec())));
}

#[gpui::test]
fn single_download_waits_for_a_slot_without_losing_the_filename(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let cx = app.add_empty_window();
    let slots = cx.update(|_, cx| cx.new(|_| 1));
    let mut answer = std::pin::pin!(cx.update(|w, cx| {
        super::pick_with_capacity(
            Purpose::SaveFile("file".into()),
            "test",
            Some(slots.clone()),
            w,
            cx,
        )
    }));
    let path = directory.path().join("renamed.txt");
    enter_path(cx, &path);
    cx.update(|_, cx| slots.write(cx, 0));
    cx.run_until_parked();
    accept(cx);
    assert!(answer.as_mut().now_or_never().is_none());
    assert!(cx.debug_bounds("picker-over-capacity").is_some());
    cx.update(|_, cx| slots.write(cx, 1));
    cx.run_until_parked();
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![path])));
}

#[gpui::test]
fn filename_click_keeps_a_path_paste_in_its_original_field(app: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("reports");
    std::fs::create_dir(&target).unwrap();
    let cx = app.add_empty_window();
    for button in [gpui::MouseButton::Right, gpui::MouseButton::Left] {
        let answer = cx.update(|w, cx| pick(Purpose::SaveFile("old.txt".into()), "test", w, cx));
        enter_path(cx, root.path());
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-l ctrl-v");
        let point = cx.debug_bounds("picker-filename").unwrap().center();
        cx.simulate_mouse_down(point, button, Modifiers::none());
        cx.simulate_mouse_up(point, button, Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("input-edit-cut").is_none());
        cx.update(|_, cx| copy.publish("reports".into(), cx));
        cx.run_until_parked();
        click_row(cx, "picker-filename", Modifiers::none());
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("new.txt");
        cx.simulate_keystrokes("enter");
        assert_eq!(
            answer.now_or_never(),
            Some(Some(vec![target.join("new.txt")])),
            "{button:?}"
        );
    }
}

#[gpui::test]
fn leaving_a_typed_path_by_tab_or_filename_click_uses_the_new_folder(app: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("reports");
    std::fs::create_dir(&target).unwrap();
    let cx = app.add_empty_window();
    for by_click in [false, true] {
        let answer = cx.update(|w, cx| pick(Purpose::SaveFile("old.txt".into()), "test", w, cx));
        enter_path(cx, root.path());
        cx.simulate_keystrokes("ctrl-l");
        cx.simulate_input("reports");
        if by_click {
            click_row(cx, "picker-filename", Modifiers::none());
        } else {
            cx.simulate_keystrokes("tab");
            cx.run_until_parked();
            cx.simulate_keystrokes("tab");
        }
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("new.txt");
        cx.simulate_keystrokes("enter");
        assert_eq!(
            answer.now_or_never(),
            Some(Some(vec![target.join("new.txt")]))
        );
    }
}

#[gpui::test]
fn picker_pending_path_click_cannot_upload_an_old_file_with_the_same_name(
    app: &mut TestAppContext,
) {
    let root = tempfile::tempdir().unwrap();
    let destination = root.path().join("next");
    std::fs::create_dir(&destination).unwrap();
    let report = destination.join("report.pdf");
    std::fs::write(root.path().join("report.pdf"), "old").unwrap();
    std::fs::write(&report, "new").unwrap();
    let cx = app.add_empty_window();
    let mut answer = std::pin::pin!(cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx)));
    enter_path(cx, root.path());
    cx.simulate_keystrokes("ctrl-l");
    cx.simulate_input("next");
    click_row(cx, "picker-row-1", Modifiers::none());
    cx.run_until_parked();
    accept(cx);
    assert!(
        answer.as_mut().now_or_never().is_none(),
        "picked the old file"
    );
    click_row(cx, "picker-row-0", Modifiers::none());
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![report])));
}

#[gpui::test]
fn picker_pending_path_click_cannot_double_click_into_a_replacement_folder(
    app: &mut TestAppContext,
) {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("next");
    std::fs::create_dir(root.path().join("archive")).unwrap();
    std::fs::create_dir_all(target.join("archive")).unwrap();
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::DownloadDirectory, "test", w, cx));
    enter_path(cx, root.path());
    cx.simulate_keystrokes("ctrl-l");
    cx.simulate_input("next");
    let position = cx.debug_bounds("picker-row-0").unwrap().center();
    cx.simulate_click(position, Modifiers::none());
    cx.run_until_parked();
    second_click(cx, position);
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![target])));
}

#[gpui::test]
fn picker_pending_path_click_allows_a_double_click_when_the_address_is_unchanged(
    app: &mut TestAppContext,
) {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("reports");
    std::fs::create_dir(&target).unwrap();
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::DownloadDirectory, "test", w, cx));
    enter_path(cx, root.path());
    cx.simulate_keystrokes("ctrl-l");
    let position = cx.debug_bounds("picker-row-0").unwrap().center();
    cx.simulate_click(position, Modifiers::none());
    second_click(cx, position);
    assert!(cx.debug_bounds("picker-row-0").is_none());
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![target])));
}

#[gpui::test]
fn picker_pending_path_click_keeps_an_invalid_path_editable(app: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("reports");
    std::fs::create_dir(root.path().join("archive")).unwrap();
    std::fs::create_dir(&target).unwrap();
    let cx = app.add_empty_window();
    let mut answer =
        std::pin::pin!(cx.update(|w, cx| pick(Purpose::DownloadDirectory, "test", w, cx)));
    enter_path(cx, root.path());
    cx.simulate_keystrokes("ctrl-l");
    cx.simulate_input("report");
    click_row(cx, "picker-row-0", Modifiers::none());
    cx.run_until_parked();
    accept(cx);
    assert!(
        answer.as_mut().now_or_never().is_none(),
        "accepted an old folder"
    );
    cx.simulate_input("s");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![target])));
}

#[gpui::test]
fn picker_rejected_path_cannot_confirm_the_previous_folder(app: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("reports");
    std::fs::create_dir(&target).unwrap();
    let cx = app.add_empty_window();
    let mut answer =
        std::pin::pin!(cx.update(|w, cx| pick(Purpose::DownloadDirectory, "test", w, cx)));
    cx.simulate_resize(gpui::size(gpui::px(340.), gpui::px(390.)));
    enter_path(cx, root.path());
    paste_path(cx, "reports\narchive");
    let error = cx.debug_bounds("input-validation-error").unwrap();
    assert!(error.bottom() <= cx.debug_bounds("picker-row-0").unwrap().top());
    cx.simulate_keystrokes("tab");
    accept(cx);
    assert!(
        answer.as_mut().now_or_never().is_none(),
        "submitted the old folder"
    );
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("reports");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("input-validation-error").is_none());
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![target])));
}

#[gpui::test]
fn picker_dismissing_edit_menu_does_not_click_save_behind_it(app: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let cx = app.add_empty_window();
    let mut answer =
        std::pin::pin!(cx.update(|w, cx| pick(Purpose::SaveFile("old.csv".into()), "test", w, cx)));
    enter_path(cx, root.path());
    cx.simulate_keystrokes("tab home shift-f10");
    cx.run_until_parked();
    let menu = cx.debug_bounds("input-edit-paste").unwrap();
    assert!(menu.right() < cx.debug_bounds("picker-accept").unwrap().left());
    accept(cx);
    assert!(
        answer.as_mut().now_or_never().is_none(),
        "menu click saved the file"
    );
    assert!(cx.debug_bounds("input-edit-paste").is_none());
    accept(cx);
    assert_eq!(
        answer.now_or_never(),
        Some(Some(vec![root.path().join("old.csv")]))
    );
}

#[gpui::test]
fn picker_edit_menu_enter_and_escape_never_submit_or_cancel_the_save(app: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let cx = app.add_empty_window();
    let mut answer =
        std::pin::pin!(cx.update(|w, cx| pick(Purpose::SaveFile("old.csv".into()), "test", w, cx)));
    cx.simulate_resize(gpui::size(gpui::px(340.), gpui::px(390.)));
    enter_path(cx, root.path());
    cx.simulate_keystrokes("tab ctrl-a shift-f10");
    cx.run_until_parked();
    let last = cx.debug_bounds("input-edit-select-all").unwrap();
    assert!(last.bottom() <= gpui::px(390.) && last.right() <= gpui::px(340.));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("input-edit-paste").is_none());
    assert!(answer.as_mut().now_or_never().is_none());
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    click_row(cx, "input-edit-copy", Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
            .as_deref(),
        Some("old.csv")
    );
    cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("new.csv".into())));
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    cx.simulate_keystrokes("end up enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("input-edit-paste").is_none());
    assert!(answer.as_mut().now_or_never().is_none());
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        answer.now_or_never(),
        Some(Some(vec![root.path().join("new.csv")]))
    );
}

#[gpui::test]
fn an_explicit_save_path_replaces_a_previously_rejected_filename(app: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let cx = app.add_empty_window();
    let mut answer =
        std::pin::pin!(cx.update(|w, cx| pick(Purpose::SaveFile("old.csv".into()), "test", w, cx)));
    enter_path(cx, root.path());
    cx.simulate_keystrokes("tab");
    cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("one.csv\ntwo.csv".into())));
    cx.simulate_keystrokes("ctrl-a ctrl-v");
    let target = root.path().join("new.csv");
    enter_path(cx, &target);
    assert_eq!(answer.as_mut().now_or_never(), None);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(answer.now_or_never(), Some(Some(vec![target])));
}

#[gpui::test]
fn picker_rejected_filename_cannot_save_under_the_previous_name(app: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let cx = app.add_empty_window();
    let mut answer =
        std::pin::pin!(cx.update(|w, cx| pick(Purpose::SaveFile("old.csv".into()), "test", w, cx)));
    enter_path(cx, root.path());
    cx.simulate_keystrokes("tab");
    cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("one.csv\ntwo.csv".into())));
    cx.simulate_keystrokes("ctrl-a ctrl-v enter");
    cx.run_until_parked();
    assert!(
        answer.as_mut().now_or_never().is_none(),
        "submitted the old filename"
    );
    accept(cx);
    assert!(answer.as_mut().now_or_never().is_none());
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("new.csv");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        answer.now_or_never(),
        Some(Some(vec![root.path().join("new.csv")]))
    );
}

#[cfg(unix)]
#[gpui::test]
fn picker_rejected_row_name_never_reuses_the_save_suggestion(app: &mut TestAppContext) {
    use std::os::unix::ffi::OsStrExt;
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("two\nlines.txt"), "").unwrap();
    std::fs::write(
        root.path()
            .join(std::ffi::OsStr::from_bytes(b"bad-\xff.txt")),
        "",
    )
    .unwrap();
    let cx = app.add_empty_window();
    let mut answer = std::pin::pin!(cx.update(|w, cx| pick(
        Purpose::SaveFile("original.txt".into()),
        "test",
        w,
        cx
    )));
    enter_path(cx, root.path());
    for row in ["picker-row-0", "picker-row-1"] {
        click_row(cx, row, Modifiers::none());
        accept(cx);
        assert!(
            answer.as_mut().now_or_never().is_none(),
            "submitted a different filename"
        );
        assert!(cx.debug_bounds("input-validation-error").is_some());
    }
    click_row(cx, "picker-filename", Modifiers::none());
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("corrected.txt");
    cx.simulate_keystrokes("enter");
    assert_eq!(
        answer.now_or_never(),
        Some(Some(vec![root.path().join("corrected.txt")]))
    );
}

#[gpui::test]
fn leaving_an_invalid_path_keeps_the_edit_and_never_confirms_the_old_folder(
    app: &mut TestAppContext,
) {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("reports");
    std::fs::create_dir(&target).unwrap();
    let cx = app.add_empty_window();
    let mut answer =
        std::pin::pin!(cx.update(|w, cx| pick(Purpose::DownloadDirectory, "test", w, cx)));
    enter_path(cx, root.path());
    cx.simulate_keystrokes("ctrl-l");
    cx.simulate_input("report");
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    accept(cx);
    assert!(answer.as_mut().now_or_never().is_none());
    cx.simulate_input("s");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![target])));
}

#[gpui::test]
fn picker_locations_cancel_never_submits_the_old_directory_over_a_typed_path(
    app: &mut TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let nested = directory.path().join("destination");
    std::fs::create_dir(&nested).unwrap();
    let cx = app.add_empty_window();
    let mut answer =
        std::pin::pin!(cx.update(|w, cx| pick(Purpose::DownloadDirectory, "test", w, cx)));
    enter_path(cx, directory.path());
    cx.simulate_keystrokes("ctrl-l");
    cx.simulate_input("destination");
    click_row(cx, "picker-locations", Modifiers::none());
    cx.simulate_keystrokes("escape");
    accept(cx);
    assert!(
        answer.as_mut().now_or_never().is_none(),
        "submitted the old directory"
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![nested])));
}

#[gpui::test]
fn picker_locations_outside_click_resumes_the_filename_selection(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::SaveFile("report1".into()), "test", w, cx));
    enter_path(cx, directory.path());
    click_row(cx, "picker-filename", Modifiers::none());
    cx.simulate_keystrokes("end shift-left");
    click_row(cx, "picker-locations", Modifiers::none());
    cx.run_until_parked();
    click_row(cx, "picker-filename", Modifiers::none());
    cx.simulate_input("2");
    accept(cx);
    assert_eq!(
        answer.now_or_never(),
        Some(Some(vec![directory.path().join("report2")]))
    );
}

#[gpui::test]
fn picker_locations_cancel_resumes_the_list_search(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    for name in ["a-log", "b", "c-log"] {
        std::fs::write(directory.path().join(name), "").unwrap();
    }
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
    enter_path(cx, directory.path());
    cx.simulate_keystrokes("home l o g");
    click_row(cx, "picker-locations", Modifiers::none());
    cx.simulate_keystrokes("escape down enter");
    accept(cx);
    assert_eq!(
        answer.now_or_never(),
        Some(Some(vec![directory.path().join("c-log")]))
    );
}

#[gpui::test]
fn picker_toggle_and_cancel_need_a_fresh_unmodified_press(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("a");
    std::fs::write(&file, "").unwrap();
    let cx = app.add_empty_window();
    for (key, is_held) in [
        ("space", true),
        ("escape", true),
        ("shift-space", false),
        ("shift-escape", false),
    ] {
        let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
        enter_path(cx, directory.path());
        cx.simulate_keystrokes("home space");
        if key == "escape" {
            cx.simulate_keystrokes("ctrl-l escape");
        }
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
            is_held,
            prefer_character_input: false,
        });
        accept(cx);
        assert_eq!(
            answer.now_or_never(),
            Some(Some(vec![file.clone()])),
            "{key}"
        );
    }
}

#[gpui::test]
fn closing_locations_preserves_a_multiple_file_selection(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let files = ["a.txt", "b.txt"].map(|name| directory.path().join(name));
    for file in &files {
        std::fs::write(file, "test").unwrap();
    }
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
    cx.run_until_parked();
    enter_path(cx, directory.path());
    cx.simulate_keystrokes("home space down space");
    let places = cx.debug_bounds("picker-locations").unwrap();
    cx.simulate_click(places.center(), Default::default());
    cx.simulate_keystrokes("escape");
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(files.to_vec())));
}

#[gpui::test]
fn file_headers_sort_the_picker_without_redirecting_uploads_or_shift_selection(
    app: &mut TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let [a, b, c, d] = ["a", "b", "c", "d"].map(|name| directory.path().join(name));
    for (file, size, modified) in [(&a, 1, 40), (&b, 2, 10), (&c, 3, 30), (&d, 4, 20)] {
        let file = std::fs::File::create(file).unwrap();
        file.set_len(size).unwrap();
        file.set_modified(
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000 + modified),
        )
        .unwrap();
    }
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
    enter_path(cx, directory.path());
    click_row(cx, "picker-row-0", Modifiers::none());
    click_row(cx, "sort-size", Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("sort-descending").is_some());
    click_row(cx, "picker-row-2", Modifiers::shift());
    click_row(cx, "sort-name", Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("sort-ascending").is_some());
    cx.simulate_resize(gpui::size(gpui::px(408.), gpui::px(520.)));
    cx.run_until_parked();
    click_row(cx, "sort-modified", Modifiers::none());
    cx.simulate_resize(gpui::size(gpui::px(256.), gpui::px(520.)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("picker-name-1").unwrap().size.width >= gpui::px(80.));
    cx.simulate_resize(gpui::size(gpui::px(408.), gpui::px(520.)));
    cx.run_until_parked();
    click_row(cx, "picker-row-1", Modifiers::control());
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![a, c, b])));
}

#[gpui::test]
fn sorting_while_renaming_keeps_the_filename_selection(app: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::SaveFile("draft.txt".into()), "test", w, cx));
    enter_path(cx, dir.path());
    click_row(cx, "picker-filename", Modifiers::none());
    cx.simulate_keystrokes("home shift-right shift-right shift-right shift-right shift-right");
    click_row(cx, "sort-name", Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("sort-descending").is_some());
    cx.simulate_input("report");
    cx.run_until_parked();
    accept(cx);
    assert_eq!(
        answer.now_or_never(),
        Some(Some(vec![dir.path().join("report.txt")]))
    );
}

#[gpui::test]
fn picker_keyboard_sort_returns_from_the_submit_button_to_the_same_file(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let [a, b] = ["a", "b"].map(|name| directory.path().join(name));
    for file in [&a, &b] {
        std::fs::write(file, "").unwrap();
    }
    let cx = app.add_empty_window();
    let mut answer = std::pin::pin!(cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx)));
    enter_path(cx, directory.path());
    cx.simulate_keystrokes("end space tab tab");
    click_row(cx, "sort-name", Modifiers::none());
    cx.simulate_keystrokes("down space");
    assert!(
        answer.as_mut().now_or_never().is_none(),
        "Space should toggle the row"
    );
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![b, a])));
}

#[gpui::test]
fn picker_shift_home_skips_folders_without_losing_files_in_the_range(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir(directory.path().join("folder")).unwrap();
    let [a, b, c] = ["a", "b", "c"].map(|name| directory.path().join(name));
    for file in [&a, &b, &c] {
        std::fs::write(file, "").unwrap();
    }
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
    enter_path(cx, directory.path());
    cx.simulate_keystrokes("end up space shift-home");
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![a, b])));
}

#[gpui::test]
fn picker_shift_end_starts_at_the_first_row_in_a_fresh_listing(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let files = ["a", "b", "c"].map(|name| directory.path().join(name));
    for file in &files {
        std::fs::write(file, "").unwrap();
    }
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::UploadItems("/srv".into()), "test", w, cx));
    enter_path(cx, directory.path());
    cx.simulate_keystrokes("shift-end");
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(files.to_vec())));
}

#[gpui::test]
fn picker_shift_after_select_all_starts_from_the_cursor(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let [a, b, c] = ["a", "b", "c"].map(|name| directory.path().join(name));
    for file in [&a, &b, &c] {
        std::fs::write(file, "").unwrap();
    }
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
    enter_path(cx, directory.path());
    cx.simulate_keystrokes("home ctrl-a shift-down");
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![a, b])));
}

#[gpui::test]
fn picker_shift_selection_survives_refresh_in_display_order(app: &mut TestAppContext) {
    let cx = app.add_empty_window();
    let forward = "home down down shift-down shift-down";
    for (start, removed, keys, expected) in [
        (forward, &["b"][..], "shift-down", &["d", "c", "a"][..]),
        (forward, &["d"], "shift-down", &["c", "b", "a"]),
        (forward, &["b", "d"], "shift-down", &["c", "a"]),
        (forward, &["b"], "down space", &["d", "c", "a"]),
        (
            "end up shift-up shift-up shift-up",
            &["e", "b"],
            "shift-up",
            &["f", "d", "c"],
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let path = |name: &str| directory.path().join(name);
        for name in ["a", "b", "c", "d", "e", "f"] {
            std::fs::write(path(name), "").unwrap();
        }
        let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
        enter_path(cx, directory.path());
        click_row(cx, "sort-name", Modifiers::none());
        cx.simulate_keystrokes(start);
        for name in removed {
            std::fs::remove_file(path(name)).unwrap();
        }
        cx.simulate_keystrokes("f5");
        cx.run_until_parked();
        cx.simulate_keystrokes(keys);
        accept(cx);
        assert_eq!(
            answer.now_or_never(),
            Some(Some(expected.iter().copied().map(path).collect())),
            "{keys} after removing {removed:?}"
        );
    }
}

#[gpui::test]
fn picker_keyboard_shift_range_tracks_the_anchor_after_sorting(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let [a, b, c, d] = ["a", "b", "c", "d"].map(|name| directory.path().join(name));
    for file in [&a, &b, &c, &d] {
        std::fs::write(file, "").unwrap();
    }
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
    enter_path(cx, directory.path());
    click_row(cx, "picker-row-1", Modifiers::none());
    click_row(cx, "sort-name", Modifiers::none());
    cx.simulate_keystrokes("shift-up shift-up shift-down");
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![c, b])));
}

#[gpui::test]
fn picker_keyboard_paging_extends_from_the_cursor_in_a_narrow_window(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let files: Vec<_> = (0..30)
        .map(|i| directory.path().join(format!("{i:02}")))
        .collect();
    for file in &files {
        std::fs::write(file, "").unwrap();
    }
    let cx = app.add_empty_window();
    cx.simulate_resize(gpui::size(gpui::px(320.), gpui::px(444.)));
    let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
    enter_path(cx, directory.path());
    cx.simulate_keystrokes("home shift-pagedown");
    accept(cx);
    let selected = answer.now_or_never().flatten().expect("a page of files");
    assert!(selected.len() > 2 && selected.len() < files.len());
    assert_eq!(selected, files[..selected.len()]);
}

#[gpui::test]
fn picker_keyboard_sort_keeps_a_typed_path_until_enter(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("chosen");
    std::fs::write(&file, "").unwrap();
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
    enter_path(cx, directory.path());
    cx.update(|_, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(file.to_str().unwrap().to_owned()))
    });
    cx.simulate_keystrokes("ctrl-l ctrl-v");
    click_row(cx, "sort-size", Modifiers::none());
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![file])));
}

#[gpui::test]
fn shift_click_extends_the_upload_range_from_the_keyboard_cursor(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let [a, b, c, d] = ["a", "b", "c", "d"].map(|name| directory.path().join(name));
    for file in [&a, &b, &c, &d] {
        std::fs::write(file, "").unwrap();
    }
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
    enter_path(cx, directory.path());
    cx.simulate_keystrokes("home down");
    click_row(cx, "picker-row-3", Modifiers::shift());
    cx.simulate_keystrokes("shift-up");
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![b, c])));
}

#[gpui::test]
fn shift_click_resizes_the_upload_range_from_the_same_row(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path().join("folder");
    std::fs::create_dir(&folder).unwrap();
    let [a, b, c] = ["a.txt", "b.txt", "c.txt"].map(|name| directory.path().join(name));
    for file in [&c, &a, &b] {
        std::fs::write(file, "").unwrap();
    }
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::UploadItems("/srv".into()), "test", w, cx));
    cx.run_until_parked();
    enter_path(cx, directory.path());
    click_row(cx, "picker-row-0", Modifiers::none());
    click_row(cx, "picker-row-3", Modifiers::shift());
    click_row(cx, "picker-row-2", Modifiers::shift());
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![folder, a, b])));
}

#[gpui::test]
fn new_folder_resets_the_range_anchor_and_ctrl_shift_adds_to_checked_files(
    app: &mut TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source");
    let prior = directory.path().join("last.txt");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(&prior, "").unwrap();
    let [a, b, c, d] = ["a", "b", "c", "d"].map(|name| source.join(name));
    for file in [&a, &b, &c, &d] {
        std::fs::write(file, "").unwrap();
    }
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
    cx.run_until_parked();
    enter_path(cx, &prior);
    enter_path(cx, &source);
    click_row(cx, "picker-row-3", Modifiers::shift());
    click_row(cx, "picker-row-0", Modifiers::none());
    click_row(
        cx,
        "picker-row-1",
        Modifiers::control() | Modifiers::shift(),
    );
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![a, b, d])));
}

#[gpui::test]
fn clicking_the_parent_breadcrumb_changes_the_download_destination(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let nested = directory.path().join("builds");
    std::fs::create_dir(&nested).unwrap();
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::DownloadDirectory, "test", w, cx));
    cx.run_until_parked();
    enter_path(cx, &nested);
    let parent = cx.debug_bounds("picker-parent-crumb").unwrap();
    cx.simulate_click(parent.center(), Default::default());
    cx.run_until_parked();
    accept(cx);
    assert_eq!(
        answer.now_or_never(),
        Some(Some(vec![directory.path().into()]))
    );
}

#[gpui::test]
fn selecting_a_location_with_the_mouse_navigates_the_picker(app: &mut TestAppContext) {
    let home = dirs::home_dir().unwrap();
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::DownloadDirectory, "test", w, cx));
    cx.run_until_parked();
    let button = cx.debug_bounds("picker-locations").unwrap();
    cx.simulate_click(button.center(), Default::default());
    for width in [860., 620.] {
        cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(540.)));
        cx.run_until_parked();
        let trigger = cx.debug_bounds("picker-locations").unwrap();
        let menu = cx.debug_bounds("picker-places-menu").unwrap();
        assert_eq!(menu.left(), trigger.left());
        assert_eq!(
            menu.top(),
            trigger.bottom() + gpui::px(super::ui::popup::GAP)
        );
    }
    let place = cx.debug_bounds("picker-place-home").unwrap();
    cx.simulate_click(place.center(), Default::default());
    cx.run_until_parked();
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![home])));
}

#[gpui::test]
fn choosing_a_save_directory_retains_the_suggested_remote_filename(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::SaveFile("report.csv".into()), "test", w, cx));
    cx.run_until_parked();
    enter_path(cx, directory.path());
    accept(cx);
    assert_eq!(
        answer.now_or_never(),
        Some(Some(vec![directory.path().join("report.csv")]))
    );
}

#[gpui::test]
fn locking_dismisses_only_the_picker_in_that_window(app: &mut TestAppContext) {
    let mut other_window = app.clone();
    let first = app.add_empty_window();
    let a = first.update(|w, cx| pick(Purpose::DownloadDirectory, "first", w, cx));
    let second = other_window.add_empty_window();
    let mut b = std::pin::pin!(second.update(|w, cx| pick(
        Purpose::UploadItems("/srv".into()),
        "second",
        w,
        cx
    )));
    first.run_until_parked();
    assert!(first.update(|w, cx| dismiss(w, cx)));
    first.run_until_parked();
    assert_eq!(a.now_or_never(), Some(None));
    assert!(b.as_mut().now_or_never().is_none());
    let cancel = second.debug_bounds("picker-cancel").unwrap();
    second.simulate_click(cancel.center(), Default::default());
    second.run_until_parked();
    assert_eq!(b.now_or_never(), Some(None));
}

#[gpui::test]
fn a_typed_file_path_requires_a_fresh_unmodified_enter_to_confirm(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("desktop.rdp");
    std::fs::write(&path, "").unwrap();
    let cx = app.add_empty_window();
    for purpose in [
        Purpose::UploadFiles,
        Purpose::UploadItems("/srv".into()),
        Purpose::OpenRdp,
        Purpose::CopyToRemoteClipboard,
    ] {
        let mut answer = std::pin::pin!(cx.update(|w, cx| pick(purpose, "test", w, cx)));
        enter_path(cx, &path);
        cx.simulate_keystrokes("shift-enter");
        assert!(answer.as_mut().now_or_never().is_none());
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
            is_held: true,
            prefer_character_input: false,
        });
        cx.run_until_parked();
        assert!(answer.as_mut().now_or_never().is_none());
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(answer.now_or_never(), Some(Some(vec![path.clone()])));
    }
}

#[gpui::test]
fn save_path_keyboard_confirms_a_new_filename_only_on_a_fresh_enter(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("report.csv");
    let cx = app.add_empty_window();
    let mut answer = std::pin::pin!(
        cx.update(|w, cx| { pick(Purpose::SaveFile("original.csv".into()), "test", w, cx) })
    );
    enter_path(cx, &path);
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
        is_held: true,
        prefer_character_input: false,
    });
    cx.run_until_parked();
    assert!(answer.as_mut().now_or_never().is_none());
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(answer.now_or_never(), Some(Some(vec![path])));
}

#[gpui::test]
fn save_suggestion_preserves_the_extension_and_keeps_later_edits(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::SaveFile("日志.tar.gz".into()), "test", w, cx));
    enter_path(cx, directory.path());
    cx.simulate_keystrokes("tab");
    cx.simulate_input("archive");
    cx.simulate_keystrokes("shift-tab tab");
    cx.simulate_input("-2");
    cx.simulate_keystrokes("enter");
    assert_eq!(
        answer.now_or_never(),
        Some(Some(vec![directory.path().join("archive-2.tar.gz")]))
    );
}

#[gpui::test]
fn save_highlight_follows_the_filename_after_a_pasted_path(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let [a, b] = ["a.csv", "b.csv"].map(|name| directory.path().join(name));
    std::fs::write(&a, "").unwrap();
    std::fs::write(&b, "").unwrap();
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::SaveFile("original.csv".into()), "test", w, cx));
    enter_path(cx, &a);
    let highlighted = |cx: &mut VisualTestContext| {
        cx.simulate_event(gpui::MouseMoveEvent::default());
        cx.run_until_parked();
        ["picker-row-0", "picker-row-1"].map(|id| {
            let row = cx.debug_bounds(id).unwrap();
            cx.update(|window, _| {
                let row = row.scale(window.scale_factor());
                window.painted_quads().iter().any(|q| {
                    q.bounds.contains(&row.center())
                        && q.background == gpui::rgb(crate::app::ui::colors().selected).into()
                })
            })
        })
    };
    assert_eq!(highlighted(cx), [true, false]);
    click_row(cx, "picker-row-1", Modifiers::none());
    assert_eq!(highlighted(cx), [false, true]);
    cx.simulate_keystrokes("f5");
    assert_eq!(highlighted(cx), [false, true]);
    click_row(cx, "picker-filename", Modifiers::none());
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("new.csv");
    assert_eq!(highlighted(cx), [false, false]);
    accept(cx);
    assert_eq!(
        answer.now_or_never(),
        Some(Some(vec![directory.path().join("new.csv")]))
    );
}

#[gpui::test]
fn save_path_keyboard_can_edit_an_existing_filename_before_confirming(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("desktop.rdp");
    std::fs::write(&path, "").unwrap();
    let cx = app.add_empty_window();
    let mut answer = std::pin::pin!(
        cx.update(|w, cx| { pick(Purpose::SaveRdp("original.rdp".into()), "test", w, cx) })
    );
    enter_path(cx, &path);
    assert!(answer.as_mut().now_or_never().is_none());
    cx.simulate_input("another");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        answer.now_or_never(),
        Some(Some(vec![directory.path().join("another.rdp")]))
    );
}

#[gpui::test]
fn save_list_and_search_enter_focus_the_filename_for_editing(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    for name in ["desktop.rdp", "report.csv"] {
        std::fs::write(directory.path().join(name), "").unwrap();
    }
    let cx = app.add_empty_window();
    for (purpose, keys, selected) in [
        (
            Purpose::SaveFile("original.csv".into()),
            "r e p enter",
            "report.csv",
        ),
        (
            Purpose::SaveRdp("original.rdp".into()),
            "home enter",
            "desktop.rdp",
        ),
    ] {
        let mut answer = std::pin::pin!(cx.update(|w, cx| pick(purpose, "test", w, cx)));
        enter_path(cx, directory.path());
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        assert!(answer.as_mut().now_or_never().is_none());
        cx.simulate_keystrokes("ctrl-c");
        assert_eq!(
            cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
                .as_deref(),
            Some(selected.split_once('.').unwrap().0)
        );
        cx.simulate_keystrokes("ctrl-a ctrl-c");
        assert_eq!(
            cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
                .as_deref(),
            Some(selected)
        );
        let edited = format!("new-{selected}");
        cx.simulate_input(&edited);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            answer.now_or_never(),
            Some(Some(vec![directory.path().join(edited)]))
        );
    }
}

#[gpui::test]
fn enter_does_not_toggle_or_submit_an_upload_batch(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let files = ["a", "b"].map(|name| directory.path().join(name));
    for path in &files {
        std::fs::write(path, "").unwrap();
    }
    let cx = app.add_empty_window();
    for purpose in [Purpose::UploadFiles, Purpose::CopyToRemoteClipboard] {
        let mut answer = std::pin::pin!(cx.update(|w, cx| pick(purpose, "test", w, cx)));
        enter_path(cx, directory.path());
        cx.simulate_keystrokes("home space down space enter");
        cx.run_until_parked();
        assert!(answer.as_mut().now_or_never().is_none());
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(answer.now_or_never(), Some(Some(files.to_vec())));
    }
}

#[gpui::test]
fn folder_history_reveals_the_cursor_after_sorting_another_directory(app: &mut TestAppContext) {
    let directory = numbered_directory();
    let other = tempfile::tempdir().unwrap();
    let cx = app.add_empty_window();
    cx.simulate_resize(gpui::size(gpui::px(408.), gpui::px(520.)));
    let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
    enter_path(cx, directory.path());
    cx.simulate_keystrokes("home");
    enter_path(cx, other.path());
    click_row(cx, "sort-name", Modifiers::none());
    cx.simulate_keystrokes("alt-left");
    cx.run_until_parked();
    assert!(cx.debug_bounds("picker-row-39").is_some());
    cx.simulate_keystrokes("space");
    accept(cx);
    assert_eq!(
        answer.now_or_never(),
        Some(Some(vec![directory.path().join("00")]))
    );
}

#[gpui::test]
fn folder_history_restores_the_viewport_and_cursor_by_name_without_checking_uploads(
    app: &mut TestAppContext,
) {
    let directory = numbered_directory();
    let other = tempfile::tempdir().unwrap();
    let cx = app.add_empty_window();
    cx.simulate_resize(gpui::size(gpui::px(408.), gpui::px(520.)));
    let mut answer = std::pin::pin!(cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx)));
    enter_path(cx, directory.path());
    cx.simulate_keystrokes("end space up up");
    cx.run_until_parked();
    let position = cx.debug_bounds("picker-row-37").unwrap().center();
    cx.simulate_event(gpui::ScrollEvent {
        position,
        delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(9.))),
        ..Default::default()
    });
    cx.run_until_parked();
    let top = cx.debug_bounds("picker-row-37").unwrap().top();
    enter_path(cx, other.path());
    std::fs::write(directory.path().join("00b"), "").unwrap();
    cx.simulate_keystrokes("alt-left");
    cx.run_until_parked();
    assert_eq!(
        cx.debug_bounds("picker-row-38").map(|row| row.top()),
        Some(top)
    );
    accept(cx);
    assert!(answer.as_mut().now_or_never().is_none());
    cx.simulate_keystrokes("space");
    accept(cx);
    assert_eq!(
        answer.now_or_never(),
        Some(Some(vec![directory.path().join("37")]))
    );
}

#[gpui::test]
fn folder_history_restores_forward_focus_only_for_a_surviving_entry(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let target = directory.path().join("report");
    std::fs::write(&target, "").unwrap();
    let cx = app.add_empty_window();
    let mut answer =
        std::pin::pin!(cx.update(|w, cx| pick(Purpose::UploadItems("/srv".into()), "test", w, cx)));
    enter_path(cx, other.path());
    enter_path(cx, directory.path());
    cx.simulate_keystrokes("home alt-left");
    cx.run_until_parked();
    std::fs::remove_file(&target).unwrap();
    std::fs::create_dir(&target).unwrap();
    cx.simulate_keystrokes("alt-right");
    cx.run_until_parked();
    cx.simulate_keystrokes("space");
    accept(cx);
    assert!(answer.as_mut().now_or_never().is_none());
    cx.simulate_keystrokes("home alt-left");
    cx.run_until_parked();
    click_row(cx, "picker-forward", Modifiers::none());
    cx.run_until_parked();
    cx.simulate_keystrokes("space");
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![target])));
}

#[gpui::test]
fn back_and_forward_leave_picker_search_and_restore_the_directory(app: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let child = root.path().join("reports");
    std::fs::create_dir(&child).unwrap();
    for (keys, expected) in [
        (&["alt-left"][..], root.path()),
        (&["alt-left", "alt-right"][..], child.as_path()),
    ] {
        let cx = app.add_empty_window();
        let answer = cx.update(|w, cx| pick(Purpose::DownloadDirectory, "test", w, cx));
        enter_path(cx, root.path());
        enter_path(cx, &child);
        for key in keys {
            cx.simulate_input("missing");
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
        }
        accept(cx);
        assert_eq!(answer.now_or_never(), Some(Some(vec![expected.to_owned()])));
    }
}

#[gpui::test]
fn folder_history_returning_to_parent_keeps_the_folder_just_visited(app: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let child = root.path().join("reports");
    std::fs::create_dir(root.path().join("other")).unwrap();
    std::fs::create_dir(&child).unwrap();
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::DownloadDirectory, "test", w, cx));
    enter_path(cx, root.path());
    cx.simulate_keystrokes("home");
    enter_path(cx, &child);
    cx.simulate_keystrokes("alt-left");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![child])));
}

#[gpui::test]
fn picker_navigation_waits_for_the_save_name_to_finish_pasting(app: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let child = dir.path().join("child");
    std::fs::create_dir(&child).unwrap();
    std::fs::write(child.join("existing.txt"), []).unwrap();
    for button in [
        "picker-back",
        "sort-name",
        "picker-parent-crumb",
        "picker-row-0",
    ] {
        let cx = app.add_empty_window();
        let answer = cx.update(|w, cx| pick(Purpose::SaveFile("suggested".into()), "test", w, cx));
        enter_path(cx, dir.path());
        enter_path(cx, &child);
        click_row(cx, "picker-filename", Modifiers::none());
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        click_row(cx, button, Modifiers::none());
        cx.update(|_, cx| copy.publish("report.txt".into(), cx));
        cx.run_until_parked();
        if button == "sort-name" {
            assert!(cx.debug_bounds("sort-descending").is_some());
        }
        accept(cx);
        assert_eq!(
            answer.now_or_never(),
            Some(Some(vec![child.join("report.txt")])),
            "{button}"
        );
    }
}

#[gpui::test]
fn folder_history_skips_refresh_and_preserves_the_save_name(app: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let [one, two] = ["one", "two"].map(|name| dir.path().join(name));
    for path in [&one, &two] {
        std::fs::create_dir(path).unwrap();
    }
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::SaveFile("report.pdf".into()), "test", w, cx));
    enter_path(cx, &one);
    click_row(cx, "picker-filename", Modifiers::none());
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("custom.pdf");
    enter_path(cx, &two);
    for key in ["f5", "alt-left", "alt-right", "alt-left"] {
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
    }
    accept(cx);
    assert_eq!(
        answer.now_or_never(),
        Some(Some(vec![one.join("custom.pdf")]))
    );
}

#[gpui::test]
fn folder_history_discards_forward_only_after_opening_another_folder(app: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let [one, two, other] = ["one", "two", "other"].map(|name| dir.path().join(name));
    for path in [&one, &two, &other] {
        std::fs::create_dir(path).unwrap();
    }
    std::fs::create_dir(one.join("marker")).unwrap();
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::DownloadDirectory, "test", w, cx));
    enter_path(cx, &one);
    enter_path(cx, &two);
    click_row(cx, "picker-back", Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("picker-row-0").is_some());
    enter_path(cx, &dir.path().join("missing"));
    cx.simulate_keystrokes("escape");
    click_row(cx, "picker-forward", Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("picker-row-0").is_none());
    std::fs::remove_dir(&two).unwrap();
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
    cx.simulate_keystrokes("alt-left");
    cx.run_until_parked();
    assert!(cx.debug_bounds("picker-row-0").is_some());
    enter_path(cx, &other);
    std::fs::create_dir(&two).unwrap();
    cx.simulate_keystrokes("alt-right");
    cx.run_until_parked();
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![other])));
}

#[gpui::test]
fn folder_history_forgets_an_exhausted_direction_without_losing_the_other(
    app: &mut TestAppContext,
) {
    let root = tempfile::tempdir().unwrap();
    let [first, current, removed] =
        ["first", "current", "removed"].map(|name| root.path().join(name));
    for path in [&first, &current, &removed] {
        std::fs::create_dir(path).unwrap();
    }
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::DownloadDirectory, "test", w, cx));
    for path in [&first, &current, &removed] {
        enter_path(cx, path);
    }
    cx.simulate_keystrokes("alt-left");
    cx.run_until_parked();
    std::fs::remove_dir(&removed).unwrap();
    cx.simulate_keystrokes("alt-right");
    cx.run_until_parked();
    // An unrelated folder later reusing that name is not a new visit.
    std::fs::create_dir(&removed).unwrap();
    for key in ["alt-right", "alt-left"] {
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
    }
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![first])));
}

#[gpui::test]
fn folder_history_skips_a_removed_folder_without_using_it_as_a_filename(app: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let [one, two, three] = ["one", "two", "three"].map(|name| dir.path().join(name));
    for path in [&one, &two, &three] {
        std::fs::create_dir(path).unwrap();
    }
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::SaveFile("keep".into()), "test", w, cx));
    for path in [&one, &two, &three] {
        enter_path(cx, path);
    }
    std::fs::remove_dir(&two).unwrap();
    cx.simulate_keystrokes("alt-left");
    cx.run_until_parked();
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![one.join("keep")])));
}

#[gpui::test]
fn picker_resize_keeps_the_selected_file_visible(app: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    for n in 0..32 {
        std::fs::write(dir.path().join(format!("{n:02}.txt")), "").unwrap();
    }
    let file = dir.path().join("31.txt");
    let cx = app.add_empty_window();
    cx.simulate_resize(gpui::size(gpui::px(640.), gpui::px(560.)));
    let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
    enter_path(cx, &file);
    assert!(cx.debug_bounds("picker-row-31").is_some());
    cx.simulate_resize(gpui::size(gpui::px(640.), gpui::px(360.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    assert_eq!(answer.now_or_never(), Some(Some(vec![file])));
}

#[gpui::test]
fn hidden_upload_needs_a_visible_confirmation(app: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    for n in 0..32 {
        std::fs::write(dir.path().join(format!("{n:02}.txt")), "").unwrap();
    }
    let file = dir.path().join("00.txt");
    let cx = app.add_empty_window();
    let mut answer = std::pin::pin!(cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx)));
    enter_path(cx, &file);
    let position = cx.debug_bounds("picker-row-0").unwrap().center();
    cx.simulate_event(gpui::ScrollEvent {
        position,
        delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-900.))),
        ..Default::default()
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("picker-row-0").is_none());
    cx.simulate_resize(gpui::size(gpui::px(640.), gpui::px(360.)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("picker-row-0").is_none());
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(answer.as_mut().now_or_never().is_none());
    assert!(cx.debug_bounds("picker-row-0").is_some());
    cx.simulate_keystrokes("enter");
    assert_eq!(answer.now_or_never(), Some(Some(vec![file])));
}

#[gpui::test]
fn folder_history_mouse_back_skips_a_removed_detour(app: &mut TestAppContext) {
    use gpui::{MouseButton, NavigationDirection};
    let dir = tempfile::tempdir().unwrap();
    let [first, current, detour] = ["first", "current", "detour"].map(|name| dir.path().join(name));
    for path in [&first, &current, &detour] {
        std::fs::create_dir(path).unwrap();
    }
    let cx = app.add_empty_window();
    let answer = cx.update(|w, cx| pick(Purpose::DownloadDirectory, "test", w, cx));
    for path in [&first, &current, &detour, &current] {
        enter_path(cx, path);
    }
    std::fs::remove_dir(&detour).unwrap();
    let point = cx.debug_bounds("local-picker").unwrap().center();
    let back = MouseButton::Navigate(NavigationDirection::Back);
    cx.simulate_mouse_down(point, back, Modifiers::none());
    cx.simulate_mouse_up(point, back, Modifiers::none());
    cx.run_until_parked();
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![first])));
}
