use super::*;
use std::{
    fs,
    time::{Duration, UNIX_EPOCH},
};
const MODIFIED: u32 = 1_600_000_002;

#[test]
fn uploads_can_reread_advertised_data_and_detect_changed_sources() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("内容.bin");
    fs::write(&path, b"abcdef").unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(u64::from(MODIFIED)))
        .unwrap();
    let uploads = Uploads::new(vec![path.clone()]).unwrap();
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads.total(), 6);
    assert_eq!(
        uploads.info(0).unwrap(),
        ("内容.bin".as_bytes(), 6, Some(MODIFIED))
    );
    assert_eq!(uploads.path(0).unwrap(), path);
    let mut buffer = [0; 4];
    assert_eq!(uploads.read(0, 2, &mut buffer).unwrap(), 4);
    assert_eq!(&buffer, b"cdef");
    assert_eq!(uploads.read(0, 0, &mut buffer).unwrap(), 4);
    assert_eq!(&buffer, b"abcd");
    assert_eq!(uploads.read(0, 6, &mut buffer).unwrap(), 0);
    assert!(uploads.read(0, 7, &mut buffer).is_err());
    #[cfg(unix)]
    {
        fs::write(&path, b"changed").unwrap();
        assert!(uploads.read(0, 0, &mut buffer).is_err());
    }
}

#[test]
fn batch_becomes_visible_only_on_publish_and_never_overwrites() {
    let destination = tempfile::tempdir().unwrap();
    let start = || Downloads::new(destination.path().to_owned()).unwrap();
    let file = destination.path().join("文件");
    let cancel = CancellationToken::new();
    {
        let mut batch = start();
        batch
            .begin("文件".as_bytes(), Some(4), Some(MODIFIED))
            .unwrap();
        batch.write(b"ab").unwrap();
        batch.write(b"cd").unwrap();
        assert_eq!(batch.finish().unwrap(), file);
        assert!(!file.exists());
        batch.begin(b"empty", None, None).unwrap();
        batch.finish().unwrap();
        batch.publish(&cancel).unwrap();
        assert_eq!(
            batch.published(),
            &[file.clone(), destination.path().join("empty")]
        );
    }
    assert_eq!(fs::read(&file).unwrap(), b"abcd");
    assert_eq!(
        fs::metadata(&file).unwrap().modified().unwrap(),
        UNIX_EPOCH + Duration::from_secs(u64::from(MODIFIED))
    );
    assert!(
        fs::metadata(destination.path().join("empty"))
            .unwrap()
            .modified()
            .unwrap()
            > UNIX_EPOCH + Duration::from_secs(u64::from(MODIFIED))
    );
    assert_eq!(fs::read_dir(destination.path()).unwrap().count(), 2);
    {
        let mut batch = start();
        batch.begin(b"collision", Some(1), None).unwrap();
        batch.write(b"x").unwrap();
        batch.finish().unwrap();
        fs::write(destination.path().join("collision"), b"keep").unwrap();
        assert!(batch.publish(&cancel).is_err());
        assert!(batch.published().is_empty());
    }
    assert_eq!(
        fs::read(destination.path().join("collision")).unwrap(),
        b"keep"
    );
}

#[test]
fn cancelled_or_invalid_downloads_leave_no_files() {
    let destination = tempfile::tempdir().unwrap();
    for cancel in [false, true] {
        let mut batch = Downloads::new(destination.path().to_owned()).unwrap();
        for name in [
            b"../escape".as_slice(),
            b".hidden",
            b"-",
            b"sub/file",
            b"back\\slash",
            b"bad\x00name",
        ] {
            assert!(batch.begin(name, None, None).is_err(), "{name:?}");
        }
        batch.begin(b"partial", Some(2), None).unwrap();
        batch.write(b"a").unwrap();
        assert!(batch.write(b"too much").is_err());
        if cancel {
            batch.write(b"b").unwrap();
            batch.finish().unwrap();
            let cancellation = CancellationToken::new();
            cancellation.cancel();
            assert!(batch.publish(&cancellation).is_err());
        } else {
            assert!(batch.finish().is_err());
        }
    }
    assert_eq!(fs::read_dir(destination.path()).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn symlinks_hard_links_and_duplicate_names_are_rejected() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let directory = tempfile::tempdir().unwrap();
    let real = directory.path().join("real");
    let link = directory.path().join("link");
    fs::create_dir(&real).unwrap();
    symlink(&real, &link).unwrap();
    let path = real.join("data");
    fs::write(&path, b"data").unwrap();
    assert!(Downloads::new(link.clone()).is_err());
    assert!(Uploads::new(vec![link.join("data")]).is_err());
    assert!(Uploads::new(vec![path.clone(), path.clone()]).is_err());
    symlink(&path, real.join("sym")).unwrap();
    assert!(Uploads::new(vec![real.join("sym")]).is_err());
    fs::hard_link(&path, real.join("hard")).unwrap();
    assert!(Uploads::new(vec![path]).is_err());
    let mut batch = Downloads::new(real.clone()).unwrap();
    batch.begin(b"private", Some(1), None).unwrap();
    batch.write(b"x").unwrap();
    batch.finish().unwrap();
    batch.publish(&CancellationToken::new()).unwrap();
    assert_eq!(
        fs::metadata(real.join("private"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[test]
fn existing_files_are_skipped_before_writing_and_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("keep"), b"keep this").unwrap();
    let mut batch = Downloads::new(dir.path().to_owned()).unwrap();
    assert!(!batch.begin(b"keep", Some(1), None).unwrap());
    assert!(batch.begin(b"fresh", Some(0), None).unwrap());
    batch.finish().unwrap();
    batch.publish(&CancellationToken::new()).unwrap();
    assert_eq!(fs::read(dir.path().join("keep")).unwrap(), b"keep this");
    assert_eq!(batch.published(), &[dir.path().join("fresh")]);
}

#[test]
fn batch_limits_apply_before_more_files_are_opened() {
    let destination = tempfile::tempdir().unwrap();
    let mut batch = Downloads::new(destination.path().to_owned()).unwrap();
    for index in 0..64 {
        assert!(
            batch
                .begin(format!("{index}").as_bytes(), Some(0), None)
                .unwrap()
        );
        batch.finish().unwrap();
    }
    assert!(batch.begin(b"overflow", Some(0), None).is_err());
    drop(batch);
    assert_eq!(fs::read_dir(destination.path()).unwrap().count(), 0);
}

#[test]
fn skipped_offers_count_toward_the_batch_file_limit() {
    let destination = tempfile::tempdir().unwrap();
    fs::write(destination.path().join("keep"), b"original").unwrap();
    let mut batch = Downloads::new(destination.path().to_owned()).unwrap();
    for _ in 0..MAX_FILES {
        assert!(!batch.begin(b"keep", None, None).unwrap());
    }
    assert!(batch.begin(b"keep", None, None).is_err());
}

#[cfg(unix)]
#[test]
fn source_size_limits_apply_before_reading_and_destinations_remain_pinned() {
    let root = tempfile::tempdir().unwrap();
    let first = root.path().join("large");
    let sparse = fs::File::create(&first).unwrap();
    sparse.set_len(u64::from(u32::MAX) + 1).unwrap();
    assert!(Uploads::new(vec![first.clone()]).is_err());
    sparse.set_len(u64::from(u32::MAX)).unwrap();
    let second = root.path().join("second");
    fs::write(&second, b"ab").unwrap();
    assert!(Uploads::new(vec![first, second]).is_err());

    let directory = root.path().join("destination");
    let moved = root.path().join("moved");
    fs::create_dir(&directory).unwrap();
    let mut batch = Downloads::new(directory.clone()).unwrap();
    fs::rename(&directory, &moved).unwrap();
    fs::create_dir(&directory).unwrap();
    std::os::unix::fs::symlink(root.path().join("absent"), moved.join("dangling")).unwrap();
    assert!(!batch.begin(b"dangling", Some(0), None).unwrap());
    assert!(batch.begin(b"content", Some(1), None).unwrap());
    batch.write(b"x").unwrap();
    batch.finish().unwrap();
    batch.publish(&CancellationToken::new()).unwrap();
    drop(batch);
    assert_eq!(fs::read(moved.join("content")).unwrap(), b"x");
    assert_eq!(fs::read_dir(moved).unwrap().count(), 2);
    assert_eq!(fs::read_dir(directory).unwrap().count(), 0);
}

#[cfg(windows)]
#[test]
fn windows_reserved_names_and_alternate_streams_are_rejected() {
    for name in [
        "NUL",
        "nUl.txt",
        "LPT9",
        "COM¹.log",
        "conin$",
        "alt:stream",
        "file.",
        "file ",
        "name?",
    ] {
        assert!(platform::local_name(name.as_bytes()).is_err(), "{name}");
    }
    assert!(platform::local_name("控制台.log".as_bytes()).is_ok());
}

#[cfg(windows)]
#[test]
fn windows_download_stays_in_selected_directory_during_ancestor_rename() {
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};

    let root = tempfile::tempdir().unwrap();
    let parent = root.path().join("parent");
    let moved = root.path().join("moved");
    let directory = parent.join("selected");
    fs::create_dir_all(&directory).unwrap();
    let mut batch = Downloads::new(directory.clone()).unwrap();
    let rename = fs::rename(&parent, &moved);
    match &rename {
        Ok(()) => fs::create_dir_all(&directory).unwrap(),
        Err(error) => assert!(
            matches!(
                error.raw_os_error().map(|code| code as u32),
                Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)
            ),
            "unexpected ancestor rename error: {error}"
        ),
    }
    assert!(batch.begin(b"file", Some(1), None).unwrap());
    batch.write(b"x").unwrap();
    batch.finish().unwrap();
    batch.publish(&CancellationToken::new()).unwrap();
    drop(batch);
    if rename.is_err() {
        // NTFS can deny the rename while a descendant is open. Dropping the batch releases it.
        fs::rename(&parent, &moved).unwrap();
    } else {
        assert_eq!(fs::read_dir(directory).unwrap().count(), 0);
    }
    let selected = moved.join("selected");
    assert_eq!(fs::read(selected.join("file")).unwrap(), b"x");
    assert_eq!(fs::read_dir(selected).unwrap().count(), 1);
}

#[test]
fn unknown_source_time_is_omitted_on_the_wire() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("epoch");
    let f = fs::File::create(&path).unwrap();
    f.set_modified(UNIX_EPOCH).unwrap();
    drop(f);
    let uploads = Uploads::new(vec![path]).unwrap();
    assert_eq!(uploads.info(0).unwrap().2, None);
}
