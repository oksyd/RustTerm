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
fn picker_failed_refresh_blocks_stale_uploads_until_the_folder_recovers(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let parent = directory.path().join("volume");
    let offline = directory.path().join("offline");
    std::fs::create_dir(&parent).unwrap();
    let file = parent.join("item");
    std::fs::write(&file, "").unwrap();
    let cx = app.add_empty_window();
    let mut answer = std::pin::pin!(cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx)));
    enter_path(cx, &file);
    std::fs::rename(&parent, &offline).unwrap();
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    accept(cx);
    assert!(
        answer.as_mut().now_or_never().is_none(),
        "submitted a file from a missing directory"
    );
    std::fs::rename(&offline, &parent).unwrap();
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
    accept(cx);
    assert_eq!(answer.now_or_never(), Some(Some(vec![file])));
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
fn picker_held_keys_never_repeat_a_toggle_or_cancel_a_second_layer(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("a");
    std::fs::write(&file, "").unwrap();
    let cx = app.add_empty_window();
    for key in ["space", "escape"] {
        let answer = cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx));
        enter_path(cx, directory.path());
        cx.simulate_keystrokes("home space");
        if key == "escape" {
            cx.simulate_keystrokes("ctrl-l escape");
        }
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
            is_held: true,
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
fn a_second_enter_confirms_a_typed_file_path_but_a_held_key_never_submits(
    app: &mut TestAppContext,
) {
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
