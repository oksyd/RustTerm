use super::*;

#[test]
fn shift_movement_updates_only_the_changed_rows_and_their_sizes() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("folder")).unwrap();
    for i in 1..=12 {
        fs::write(temp.path().join(i.to_string()), vec![0; i]).unwrap();
    }
    let mut dir = Directory::open(temp.path(), PickerMode::Files).unwrap();
    dir.select_range(3, 11, false);
    assert_eq!(dir.selected_size(), Some(63));
    SIZE_READS.set(0);
    dir.select_range(11, 12, false);
    assert_eq!(dir.selected_size(), Some(75));
    dir.select_range(12, 11, false);
    assert_eq!(dir.selected_size(), Some(63));
    assert_eq!(SIZE_READS.get(), 2);
    dir.select_range(11, 0, false);
    assert_eq!(dir.selected_count(), 3);
    assert_eq!(dir.selected_size(), Some(6));
    dir.select_range(0, 4, true);
    assert_eq!(dir.selected_size(), Some(10));
    dir.toggle(2);
    dir.select_range(4, 3, false);
    assert_eq!(dir.selected_size(), Some(5));
    let mut sort = FileSort::default();
    sort.select(crate::app::ui::file_sort::Column::Size);
    assert_eq!(dir.sort(sort, Some(3)), Some(10));
    dir.select_range(10, 12, false);
    assert_eq!(dir.selected_size(), Some(3));
    assert_eq!(
        dir.selection(),
        [temp.path().join("2"), temp.path().join("1")]
    );
}

#[test]
fn local_picker_orders_numbered_files_by_value_and_keeps_the_selected_path() {
    let temp = tempfile::tempdir().unwrap();
    for name in ["log-10.txt", "Log-2.txt", "log-1.txt"] {
        fs::write(temp.path().join(name), b"log").unwrap();
    }
    let selected = temp.path().join("Log-2.txt");
    let mut dir = Directory::open(&selected, PickerMode::Files).unwrap();
    let names = |dir: &Directory| {
        (0..dir.len())
            .map(|i| dir.row(i).unwrap().name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&dir), ["log-1.txt", "Log-2.txt", "log-10.txt"]);
    let mut sort = FileSort::default();
    sort.select(crate::app::ui::file_sort::Column::Name);
    dir.sort(sort, None);
    assert_eq!(names(&dir), ["log-10.txt", "Log-2.txt", "log-1.txt"]);
    assert_eq!(dir.selection(), [selected]);
}

#[test]
fn browse_and_select_respects_each_transfer_mode() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    fs::create_dir(base.join("sub")).unwrap();
    fs::write(base.join("a"), b"012").unwrap();
    fs::write(base.join("b"), b"34").unwrap();
    let mut upload = Directory::open(base, PickerMode::Files).unwrap();
    assert!(upload.entries[0].is_dir);
    upload.toggle(0);
    assert!(upload.selection().is_empty());
    upload.toggle(1);
    upload.toggle(2);
    assert_eq!(upload.selection(), [base.join("a"), base.join("b")]);
    assert_eq!(upload.selected_size(), Some(5));
    upload.toggle(1);
    assert_eq!(upload.selection(), [base.join("b")]);

    let mut upload = Directory::open(base, PickerMode::FilesAndDirectories).unwrap();
    upload.toggle(0);
    upload.toggle(2);
    assert_eq!(upload.selection(), [base.join("sub"), base.join("b")]);
    assert_eq!(upload.selected_size(), None);

    let mut download = Directory::open(base, PickerMode::Directory).unwrap();
    assert_eq!(download.selection(), [base]);
    download.toggle(0);
    assert_eq!(download.selection(), [base.join("sub")]);
}

#[test]
fn typed_file_opens_its_parent_and_selects_the_exact_file() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("two words.txt");
    fs::write(&file, b"data").unwrap();
    let dir = Directory::open(&file, PickerMode::Files).unwrap();
    assert_eq!(dir.path, temp.path());
    assert_eq!(dir.selection(), std::slice::from_ref(&file));
    assert!(Directory::open(&file, PickerMode::Directory).is_err());
    let missing = temp.path().join("new.txt");
    assert!(Directory::open(&missing, PickerMode::Files).is_err());
    let save = Directory::open(&missing, PickerMode::SaveFile).unwrap();
    assert_eq!(save.path, temp.path());
    assert_eq!(save.selection(), [missing]);
}

#[test]
fn save_path_with_a_trailing_separator_requires_an_existing_directory() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("reports");
    let typed = folder.join("");
    assert!(Directory::open(&typed, PickerMode::SaveFile).is_err());
    fs::create_dir(&folder).unwrap();
    let opened = Directory::open(&typed, PickerMode::SaveFile).unwrap();
    assert_eq!(opened.path, folder);
    assert!(opened.selection().is_empty());
}

#[test]
fn location_uses_full_ancestor_paths_and_preserves_filename_spaces() {
    let temp = tempfile::tempdir().unwrap();
    let current = temp.path();
    assert_eq!(
        resolve_path(current, " a b ").unwrap(),
        current.join(" a b ")
    );
    assert_eq!(
        resolve_path(current, current.to_str().unwrap()).unwrap(),
        current
    );
    assert!(resolve_path(current, "").is_err());
    if let Some(home) = dirs::home_dir() {
        for suffix in ["a", "reports/", "reports/."] {
            let resolved = resolve_path(current, &format!("~/{suffix}")).unwrap();
            assert_eq!(resolved.as_os_str(), home.join(suffix).as_os_str());
        }
        assert_eq!(
            breadcrumbs(&home.join("projects").join("build")),
            [
                ("~".into(), home.clone()),
                ("projects".into(), home.join("projects")),
                ("build".into(), home.join("projects").join("build"))
            ]
        );
    }
    assert_eq!(
        save_target(current, "new name.txt").unwrap(),
        current.join("new name.txt")
    );
    for invalid in ["", ".", "..", "new/child", "name/"] {
        assert!(save_target(current, invalid).is_err());
    }
}

#[test]
#[cfg(unix)]
fn a_linked_downloads_folder_refreshes_the_directory_the_user_opened() {
    let temp = tempfile::tempdir().unwrap();
    let downloads = temp.path().join("Downloads");
    let storage = temp.path().join("storage");
    fs::create_dir(&storage).unwrap();
    std::os::unix::fs::symlink(&storage, &downloads).unwrap();
    let opened = Directory::initial(Some(&downloads), PickerMode::SaveFile).unwrap();
    fs::write(storage.join("new.txt"), "").unwrap();
    let refreshed = Directory::reopen(&opened.path, PickerMode::SaveFile).unwrap();
    assert_eq!(refreshed.path, opened.path);
    assert_eq!(refreshed.row(0).unwrap().name, "new.txt");
}

#[test]
#[cfg(unix)]
fn upload_does_not_offer_symlinks_or_special_files() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("file");
    fs::write(&file, b"data").unwrap();
    let link = temp.path().join("link");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(temp.path().join("socket")).unwrap();
    let upload = Directory::open(temp.path(), PickerMode::Files).unwrap();
    assert_eq!(
        upload
            .entries
            .iter()
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>(),
        ["file"]
    );
    assert!(Directory::open(&link, PickerMode::Files).is_err());
}

#[cfg(unix)]
#[test]
fn inaccessible_child_metadata_does_not_fail_a_directory_listing() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("listable");
    fs::create_dir(&dir).unwrap();
    let child = dir.join("private");
    fs::write(&child, b"a").unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o400)).unwrap();
    let metadata_error = child.symlink_metadata().err();
    let listing = Directory::open(&dir, PickerMode::Files);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    if metadata_error.is_some_and(|e| e.kind() == io::ErrorKind::PermissionDenied) {
        assert!(listing.unwrap().entries.is_empty());
    }
}

#[cfg(windows)]
#[test]
fn drive_switch_unc_and_full_paths_stay_native() {
    let current = Path::new(r"C:\users");
    assert_eq!(resolve_path(current, "D:").unwrap(), Path::new(r"D:\"));
    assert_eq!(
        resolve_path(current, r"D:\data").unwrap(),
        Path::new(r"D:\data")
    );
    assert_eq!(
        resolve_path(current, r"\\host\share\docs").unwrap(),
        Path::new(r"\\host\share\docs")
    );
    assert!(resolve_path(current, "D:relative").is_err());
}

#[cfg(windows)]
#[test]
fn explorer_quotes_wrap_exactly_one_path_and_preserve_drive_and_unc_rules() {
    let current = Path::new(r"C:\users");
    for path in [
        r"D:\Team Files\release.zip",
        r"\\server\Team Files\release.zip",
    ] {
        assert_eq!(
            resolve_path(current, &format!(r#""{path}""#)).unwrap(),
            Path::new(path)
        );
    }
    for invalid in [
        r#""""#,
        r#""D:relative""#,
        "\"C:\\bad\0name\"",
        r#""D:\unterminated"#,
        r#""D:\first" "D:\second""#,
    ] {
        assert_eq!(
            resolve_path(current, invalid).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
}

#[cfg(unix)]
#[test]
fn a_filename_can_contain_literal_outer_quotes() {
    let temp = tempfile::tempdir().unwrap();
    let name = r#""release notes""#;
    let file = temp.path().join(name);
    fs::write(&file, b"notes").unwrap();
    let path = resolve_path(temp.path(), name).unwrap();
    assert_eq!(
        Directory::open(&path, PickerMode::Files)
            .unwrap()
            .selection(),
        [file]
    );
}

#[test]
fn local_file_uris_do_not_change_the_target_or_bypass_path_validation() {
    let current = Path::new(".");
    for input in [
        "file://remote.example/share/file",
        "file:///data/report.txt#fragment",
        "file:///data/report.txt?query",
        "file:///data/one%0Atwo",
        "file:///data/a%00b",
    ] {
        assert!(resolve_path(current, input).is_err(), "{input}");
    }
}

#[test]
fn typed_directory_with_parent_returns_its_actual_ancestor() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("sub")).unwrap();
    let listing =
        Directory::open(&temp.path().join("sub").join(".."), PickerMode::Directory).unwrap();
    assert_eq!(listing.path, temp.path());
}

#[test]
#[cfg(windows)]
fn windows_save_names_are_single_regular_filenames() {
    let directory = Path::new(r"C:\data");
    for invalid in [
        "NUL.txt",
        "COM1",
        "file:stream",
        "file.",
        "file ",
        "a*b",
        "a\tb",
        r"other\a",
    ] {
        assert!(save_target(directory, invalid).is_err(), "{invalid}");
    }
    assert_eq!(
        save_target(directory, "a.txt").unwrap(),
        directory.join("a.txt")
    );
}

#[test]
fn disappeared_remembered_save_directory_never_becomes_a_suggested_file() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("removed");
    let listing = Directory::initial(Some(&folder), PickerMode::SaveFile).unwrap();
    assert!(listing.selection().is_empty());
    fs::create_dir(&folder).unwrap();
    assert_eq!(
        Directory::initial(Some(&folder), PickerMode::SaveFile)
            .unwrap()
            .path,
        folder
    );
}

#[test]
fn typed_case_selects_the_entry_that_the_filesystem_resolves() {
    let temp = tempfile::tempdir().unwrap();
    let original = temp.path().join("Release.TXT");
    let other_case = temp.path().join("release.txt");
    fs::write(&original, b"first").unwrap();
    // Temp directories can be on case-sensitive NTFS, or on a filesystem
    // that preserves spelling but resolves both paths to the same entry.
    if other_case.try_exists().unwrap() {
        for mode in [PickerMode::Files, PickerMode::SaveFile] {
            let selected = Directory::open(&other_case, mode).unwrap().selection();
            assert_eq!(selected, std::slice::from_ref(&original));
        }
    } else {
        assert!(Directory::open(&other_case, PickerMode::Files).is_err());
        assert_eq!(
            Directory::open(&other_case, PickerMode::SaveFile)
                .unwrap()
                .selection(),
            std::slice::from_ref(&other_case)
        );
        fs::write(&other_case, b"second").unwrap();
        for path in [&original, &other_case] {
            assert_eq!(
                Directory::open(path, PickerMode::Files)
                    .unwrap()
                    .selection(),
                std::slice::from_ref(path)
            );
        }
    }
}

#[test]
fn rdp_picker_shows_directories_and_selects_only_one_rdp_file() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::create_dir(dir.join("folder")).unwrap();
    for name in ["a.RDP", "b.rdp", "secret.key"] {
        fs::write(dir.join(name), b"").unwrap();
    }
    let mut listing = Directory::open(&dir.join("a.RDP"), PickerMode::RdpFile).unwrap();
    assert_eq!(listing.entries.len(), 3);
    assert_eq!(listing.selection(), [dir.join("a.RDP")]);
    listing.select_range(1, 2, true);
    assert_eq!(listing.selection(), [dir.join("b.rdp")]);
    listing.toggle(1);
    assert_eq!(listing.selection(), [dir.join("a.RDP")]);
    assert!(Directory::open(&dir.join("secret.key"), PickerMode::RdpFile).is_err());
}
