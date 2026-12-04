use super::{Purpose, pick};
use crate::app::ui::prompt::dismiss;
use futures_util::FutureExt;
use gpui::{ClipboardItem, TestAppContext, VisualTestContext};
use std::path::Path;

fn enter_path(cx: &mut VisualTestContext, path: &Path) {
    cx.update(|window, cx| {
        window.activate_window();
        cx.write_to_clipboard(ClipboardItem::new_string(path.to_str().unwrap().to_owned()));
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
    let mut b = std::pin::pin!(second.update(|w, cx| pick(Purpose::UploadItems, "second", w, cx)));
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
