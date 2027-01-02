use super::*;
fn request(major: u32, file_id: u32, data: Vec<u8>) -> DriveRequest {
    DriveRequest {
        generation: 1,
        device_id: 1,
        completion_id: 1,
        major,
        minor: 0,
        file_id,
        data,
    }
}
fn create(path: &str, disposition: u32, write: bool) -> DriveRequest {
    create_with_access(
        path,
        disposition,
        if write { 0xc0010000 } else { 0x80000000 },
    )
}
fn create_with_access(path: &str, disposition: u32, desired: u32) -> DriveRequest {
    let mut data = desired.to_le_bytes().to_vec();
    data.extend_from_slice(&0u64.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&7u32.to_le_bytes());
    data.extend_from_slice(&disposition.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    let path = utf16(path);
    data.extend_from_slice(&(path.len() as u32).to_le_bytes());
    data.extend(path);
    request(0, 0, data)
}
struct Client {
    drives: SharedDrives,
    locked: Arc<AtomicBool>,
}

impl Client {
    fn process(&mut self, request: DriveRequest) -> IoResult<Vec<u8>> {
        self.drives.request(request).unwrap();
        let completion = self.drives.completions.blocking_recv().unwrap();
        match completion.status {
            0 => Ok(completion.data),
            code => Err(code),
        }
    }

    fn open(&mut self, path: &str, disposition: u32, write: bool) -> u32 {
        self.open_request(create(path, disposition, write))
    }
    fn open_request(&mut self, request: DriveRequest) -> u32 {
        let reply = self.process(request).unwrap();
        u32::from_le_bytes(reply[..4].try_into().unwrap())
    }
}
fn worker(path: &std::path::Path, read_only: bool) -> Client {
    let locked = Arc::new(AtomicBool::new(false));
    let folder = RdpSharedFolder {
        path: path.to_owned(),
        name: "Local1".into(),
        read_only,
    };
    Client {
        drives: SharedDrives::new(&[folder], locked.clone()).unwrap(),
        locked,
    }
}
#[test]
fn writable_share_supports_create_write_read_and_read_only_rejects_mutation() {
    let directory = tempfile::tempdir().unwrap();
    let mut w = worker(directory.path(), false);
    let opened = w.process(create("\\hello.txt", 2, true)).unwrap();
    let id = u32::from_le_bytes(opened[..4].try_into().unwrap());
    let mut data = 3u32.to_le_bytes().to_vec();
    data.extend_from_slice(&0u64.to_le_bytes());
    data.extend_from_slice(&[0; 20]);
    data.extend_from_slice(b"abc");
    assert_eq!(w.process(request(4, id, data)).unwrap(), [3, 0, 0, 0, 0]);
    let mut read = 3u32.to_le_bytes().to_vec();
    read.extend_from_slice(&0u64.to_le_bytes());
    read.extend_from_slice(&[0; 20]);
    assert_eq!(
        w.process(request(3, id, read)).unwrap(),
        [3, 0, 0, 0, b'a', b'b', b'c']
    );
    let mut ro = worker(directory.path(), true);
    assert_eq!(ro.process(create("\\new.txt", 2, true)), Err(DENIED));
    let read_only = ro.open("\\hello.txt", 1, false);
    assert_eq!(
        ro.process(transfer_byte(read_only, 0, Some(0))),
        Err(DENIED)
    );
    assert_eq!(
        std::fs::read(directory.path().join("hello.txt")).unwrap(),
        b"abc"
    );
}
#[test]
fn volume_replies_report_the_same_access_policy_for_the_device_and_filesystem() {
    let dir = tempfile::tempdir().unwrap();
    for read_only in [false, true] {
        let mut client = worker(dir.path(), read_only);
        let id = client.open("", 1, false);
        let mut volume = |class: u32| {
            let mut data = class.to_le_bytes().to_vec();
            data.resize(32, 0);
            let reply = client.process(request(10, id, data)).unwrap();
            assert_eq!(reply[..4], ((reply.len() - 4) as u32).to_le_bytes());
            reply[4..].to_vec()
        };
        let label = volume(1);
        assert_eq!(label[12..16], 12u32.to_le_bytes());
        assert_eq!(label[16], 0);
        assert_eq!(label[17..], utf16("Local1"));
        let full = volume(7);
        assert_eq!(full.len(), 32);
        assert_ne!(full[24..28], [0; 4]);
        assert_ne!(full[28..32], [0; 4]);
        let attributes = volume(5);
        assert_eq!(attributes[2] & 8 != 0, read_only); // FILE_READ_ONLY_VOLUME
        assert_eq!(attributes[8..12], 16u32.to_le_bytes());
        assert_eq!(attributes[12..], utf16("RustTerm"));
        let device = volume(4);
        assert_eq!(device.len(), 8);
        assert_eq!(device[..4], 7u32.to_le_bytes());
        assert_eq!(device[4] & 2 != 0, read_only); // FILE_READ_ONLY_DEVICE
    }
}

#[test]
fn query_volume_and_file_metadata_use_correct_irp_codes() {
    let directory = tempfile::tempdir().unwrap();
    let mut w = worker(directory.path(), false);
    let opened = w.process(create("", 1, false)).unwrap();
    let id = u32::from_le_bytes(opened[..4].try_into().unwrap());
    let reply = w
        .process(request(10, id, 3u32.to_le_bytes().to_vec()))
        .unwrap();
    assert_eq!(reply.len(), 28);
    let reply = w
        .process(request(5, id, 5u32.to_le_bytes().to_vec()))
        .unwrap();
    assert_eq!(reply.len(), 26);
    assert_eq!(reply[25], 1);
    let tag = w
        .process(request(5, id, 35u32.to_le_bytes().to_vec()))
        .unwrap();
    assert_eq!(tag[..4], 8u32.to_le_bytes());
    assert_ne!(tag[4] & 0x10, 0); // FILE_ATTRIBUTE_DIRECTORY
    assert_eq!(tag[8..], [0; 4]); // No reparse tag.
}
fn set_info(id: u32, class: u32, payload: Vec<u8>) -> DriveRequest {
    let mut data = class.to_le_bytes().to_vec();
    data.extend((payload.len() as u32).to_le_bytes());
    data.extend([0; 24]);
    data.extend(payload);
    request(6, id, data)
}
fn transfer_byte(id: u32, offset: u64, write: Option<u8>) -> DriveRequest {
    let mut data = 1u32.to_le_bytes().to_vec();
    data.extend(offset.to_le_bytes());
    data.extend([0; 20]);
    data.extend(write);
    request(if write.is_some() { 4 } else { 3 }, id, data)
}

#[test]
fn drive_read_distinguishes_short_data_from_end_of_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file"), b"abc").unwrap();
    let mut client = worker(dir.path(), true);
    let id = client.open("file", 1, false);
    let mut oversized = transfer_byte(id, 2, None);
    oversized.data[..4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(client.process(oversized), Err(INVALID));
    let mut short = transfer_byte(id, 2, None);
    short.data[..4].copy_from_slice(&8u32.to_le_bytes());
    assert_eq!(client.process(short).unwrap(), [1, 0, 0, 0, b'c']);
    for offset in [3, 99] {
        client
            .drives
            .request(transfer_byte(id, offset, None))
            .unwrap();
        let reply = next_reply(&mut client);
        assert_eq!(reply.status, 0xc0000011); // STATUS_END_OF_FILE
        assert_eq!(reply.data, [0; 4]);
    }
    assert_eq!(client.process(request(3, id, vec![0; 32])).unwrap(), [0; 4]);
    assert_eq!(client.process(transfer_byte(id, 0, None)).unwrap()[4], b'a');
}

#[test]
fn drive_write_checks_the_offset_even_for_an_empty_request() {
    let dir = tempfile::tempdir().unwrap();
    let mut client = worker(dir.path(), false);
    let id = client.open("file", 2, true);
    let mut data = vec![0; 32];
    data[4..12].copy_from_slice(&(1u64 << 63).to_le_bytes());
    assert_eq!(client.process(request(4, id, data)), Err(INVALID));
    assert_eq!(client.process(request(4, id, vec![0; 32])).unwrap(), [0; 5]);
}

#[test]
fn drive_access_separates_data_from_attribute_rights() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file");
    std::fs::write(&file, b"abc").unwrap();
    let mut client = worker(dir.path(), false);
    for desired in [0x80, 0x100, 0x10] {
        // READ_ATTRIBUTES, WRITE_ATTRIBUTES, WRITE_EA
        let id = client.open_request(create_with_access("file", 1, desired));
        assert_eq!(client.process(transfer_byte(id, 0, None)), Err(DENIED));
        assert_eq!(
            client.process(transfer_byte(id, 0, Some(b'x'))),
            Err(DENIED)
        );
        assert_eq!(client.process(set_info(id, 20, vec![0; 8])), Err(DENIED));
        assert_eq!(
            client.process(lock_ranges(id, 3, false, &[(0, 1)])),
            Err(DENIED)
        );
        assert_eq!(
            client.process(create_with_access("file", 4, desired)),
            Err(DENIED)
        );
    }
    let id = client.open_request(create_with_access("file", 1, 2)); // FILE_WRITE_DATA
    assert_eq!(client.process(transfer_byte(id, 0, None)), Err(DENIED));
    assert_eq!(client.process(set_info(id, 4, vec![0; 36])), Err(DENIED));
    client.process(transfer_byte(id, 1, Some(b'z'))).unwrap();
    assert_eq!(std::fs::read(file).unwrap(), b"azc");
}

#[test]
fn drive_write_attributes_updates_last_write_time_without_data_access() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file");
    std::fs::write(&file, b"abc").unwrap();
    let mut client = worker(dir.path(), false);
    let id = client.open_request(create_with_access("file", 1, 0x100));
    let modified = 132_537_600_000_000_000u64.to_le_bytes();
    let mut basic = vec![0; 40];
    basic[16..24].copy_from_slice(&modified);
    assert_eq!(
        client.process(set_info(id, 4, basic)).unwrap(),
        40u32.to_le_bytes()
    );
    let info = client
        .process(request(5, id, 4u32.to_le_bytes().to_vec()))
        .unwrap();
    assert_eq!(info.len(), 40);
    assert_eq!(info[..4], 36u32.to_le_bytes());
    assert_eq!(info[20..28], modified);
    assert_eq!(
        client.process(transfer_byte(id, 0, Some(b'x'))),
        Err(DENIED)
    );
    assert_eq!(std::fs::read(file).unwrap(), b"abc");
}

#[test]
#[cfg(target_os = "linux")]
fn drive_write_only_access_works_on_a_write_only_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file");
    std::fs::write(&file, b"abc").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o200)).unwrap();
    let mut client = worker(dir.path(), false);
    for (access, byte) in [(2, b'x'), (4, b'y')] {
        let id = client.open_request(create_with_access("file", 1, access));
        assert_eq!(client.process(transfer_byte(id, 0, None)), Err(DENIED));
        client.process(transfer_byte(id, 0, Some(byte))).unwrap();
        client.process(request(2, id, vec![])).unwrap();
    }
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(std::fs::read(file).unwrap(), b"xbcy");
}

#[test]
fn drive_access_metadata_opens_do_not_deny_data_sharing() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file"), b"abc").unwrap();
    let mut client = worker(dir.path(), false);
    let mut exclusive = |access| {
        let mut request = create_with_access("file", 1, access);
        request.data[16..20].copy_from_slice(&0u32.to_le_bytes());
        client.process(request)
    };
    exclusive(0x80).unwrap(); // FILE_READ_ATTRIBUTES
    exclusive(1).unwrap(); // FILE_READ_DATA
    exclusive(0x100).unwrap(); // FILE_WRITE_ATTRIBUTES
    assert_eq!(exclusive(2), Err(0xc0000043)); // STATUS_SHARING_VIOLATION
}

#[test]
fn drive_access_appends_at_eof_and_checks_the_actual_locked_range() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file");
    std::fs::write(&file, b"abc").unwrap();
    let mut client = worker(dir.path(), false);
    let id = client.open_request(create_with_access("file", 1, 4)); // FILE_APPEND_DATA
    client.process(transfer_byte(id, 0, Some(b'd'))).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"abcd");
    assert_eq!(client.process(set_info(id, 20, vec![0; 8])), Err(DENIED));
    let other = client.open("file", 1, true);
    client
        .process(lock_ranges(other, 3, false, &[(4, 1)]))
        .unwrap();
    assert_eq!(
        client.process(transfer_byte(id, 0, Some(b'e'))),
        Err(locks::CONFLICT)
    );
    client
        .process(lock_ranges(other, 4, false, &[(4, 1)]))
        .unwrap();
    client
        .process(transfer_byte(id, u64::MAX, Some(b'e')))
        .unwrap();
    assert_eq!(std::fs::read(file).unwrap(), b"abcde");
}

fn rename(id: u32, path: &str) -> DriveRequest {
    let mut payload = vec![0, 0];
    let name = utf16(path);
    payload.extend((name.len() as u32).to_le_bytes());
    payload.extend(name);
    set_info(id, 10, payload)
}
fn list(id: u32, pattern: &str) -> DriveRequest {
    let mut data = 12u32.to_le_bytes().to_vec();
    let name = utf16(pattern);
    data.push(u8::from(!pattern.is_empty()));
    data.extend((name.len() as u32).to_le_bytes());
    data.extend([0; 23]);
    data.extend(name);
    let mut req = request(12, id, data);
    req.minor = 1;
    req
}

#[test]
fn windows_directory_filters_match_dos_wildcards_and_utf16_names() {
    let directory = tempfile::tempdir().unwrap();
    let names = ["报告.v1.TXT", "log1.csv", "readme", "📄.bin"];
    for name in names {
        std::fs::write(directory.path().join(name), b"").unwrap();
    }
    let mut client = worker(directory.path(), true);
    let root = client.open("", 1, false);
    for (filter, name) in [
        (r"<.txt", names[0]),
        (r#"LOG>>"csv"#, names[1]),
        (r#"readme""#, names[2]),
        ("??.bin", names[3]),
        ("<", names[2]),
    ] {
        let reply = client.process(list(root, filter)).unwrap();
        assert_eq!(reply[16..], utf16(name), "{filter}");
        assert_eq!(client.process(list(root, "")), Err(NO_MORE), "{filter}");
    }
    for filter in ["log>.txt", "?.bin", "readme.", "<.v1"] {
        assert_eq!(
            client.process(list(root, filter)),
            Err(NOT_FOUND),
            "{filter}"
        );
    }
}

#[test]
fn directory_search_ends_with_zero_length_and_a_separate_padding_byte() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("entry"), b"").unwrap();
    let mut client = worker(directory.path(), true);
    let id = client.open("", 1, false);
    let entry = client.process(list(id, "*")).unwrap();
    assert_eq!(entry[16..], utf16("entry"));
    for (pattern, status) in [("", NO_MORE), ("missing*", NOT_FOUND)] {
        client.drives.request(list(id, pattern)).unwrap();
        let reply = next_reply(&mut client);
        assert_eq!(reply.status, status);
        assert_eq!(reply.data, [0; 5]);
    }
}

#[test]
fn directory_filter_limit_counts_utf16_code_units() {
    let directory = tempfile::tempdir().unwrap();
    let name = "文".repeat(80);
    std::fs::write(directory.path().join(&name), b"").unwrap();
    let mut client = worker(directory.path(), true);
    let root = client.open("", 1, false);
    let filter = format!("{name}{}", "*".repeat(175));
    assert_eq!(
        client.process(list(root, &filter)).unwrap()[16..],
        utf16(&name)
    );
    assert_eq!(
        client.process(list(root, &format!("{filter}*"))),
        Err(INVALID)
    );
}

#[test]
fn reopening_the_share_root_keeps_the_pinned_directory_and_independent_cursors() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("shared");
    std::fs::create_dir(&path).unwrap();
    for name in ["a.txt", "b.txt"] {
        std::fs::write(path.join(name), b"").unwrap();
    }
    let mut client = worker(&path, true);
    let first = client.open("", 1, false);
    std::fs::rename(&path, directory.path().join("moved")).unwrap();
    std::fs::create_dir(&path).unwrap();
    std::fs::write(path.join("unshared.txt"), b"").unwrap();
    let second = client.open("\\", 1, false);

    let starts = [first, second].map(|id| client.process(list(id, "*")).unwrap());
    for (id, start) in [first, second].into_iter().zip(starts) {
        let next = client.process(list(id, "")).unwrap();
        let mut names = [start, next].map(|reply| reply[16..].to_vec());
        names.sort();
        assert_eq!(names, [utf16("a.txt"), utf16("b.txt")]);
        assert_eq!(client.process(list(id, "")), Err(NO_MORE));
    }
}

#[test]
fn directory_enumeration_rename_resize_delete_and_lock_use_pinned_handles() {
    let directory = tempfile::tempdir().unwrap();
    let mut w = worker(directory.path(), false);
    let mut mkdir = create("folder", 2, true);
    mkdir.data[24..28].copy_from_slice(&1u32.to_le_bytes());
    let opened = w.process(mkdir).unwrap();
    let folder = u32::from_le_bytes(opened[..4].try_into().unwrap());
    let id = w.open(r"folder\source.txt", 2, true);
    w.process(set_info(id, 20, 7u64.to_le_bytes().to_vec()))
        .unwrap();
    w.process(rename(id, r"folder\报告.TXT")).unwrap();
    assert_eq!(
        std::fs::metadata(directory.path().join("folder").join("报告.TXT"))
            .unwrap()
            .len(),
        7
    );
    let reply = w.process(list(folder, r"folder\*.txt")).unwrap();
    assert_eq!(reply[16..], utf16("报告.TXT"));
    assert_eq!(w.process(list(folder, "")), Err(NO_MORE));
    w.locked.store(true, Ordering::Release);
    assert_eq!(w.process(set_info(id, 13, vec![1])), Err(DENIED));
    w.process(request(2, folder, vec![])).unwrap();
    w.locked.store(false, Ordering::Release);
    w.process(set_info(id, 13, vec![1])).unwrap();
    w.process(request(2, id, vec![])).unwrap();
    assert!(!directory.path().join("folder").join("报告.TXT").exists());
}

#[test]
fn allocation_and_eof_requests_validate_the_object_and_size_before_writing() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sized");
    std::fs::write(&path, b"abcde").unwrap();
    let mut client = worker(directory.path(), false);
    let root = client.open("", 1, false);
    let id = client.open("sized", 1, true);
    for class in [19, 20] {
        assert_eq!(
            client.process(set_info(root, class, vec![0; 8])),
            Err(INVALID)
        );
        assert_eq!(
            client.process(set_info(id, class, vec![0; 7])),
            Err(0xc0000004)
        );
        assert_eq!(
            client.process(set_info(id, class, vec![0xff; 8])),
            Err(INVALID)
        );
    }
    let resize = |class, n: u64| set_info(id, class, n.to_le_bytes().to_vec());
    client.process(resize(19, 10)).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"abcde");
    client.process(resize(19, 3)).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"abc");
    client.process(resize(20, 5)).unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"abc\0\0");
}

#[test]
fn failed_set_requests_echo_the_wire_buffer_length() {
    let directory = tempfile::tempdir().unwrap();
    let mut client = worker(directory.path(), true);
    let id = client.open("", 1, false);
    for (major, class) in [(6, 20), (11, 2)] {
        let mut set = set_info(id, class, vec![0; 8]);
        set.major = major;
        client.drives.request(set).unwrap();
        let reply = client.drives.completions.blocking_recv().unwrap();
        assert_ne!(reply.status, 0);
        assert_eq!(reply.data, 8u32.to_le_bytes());
    }
}

#[test]
fn empty_disposition_marks_an_authorized_file_for_deletion_on_close() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("disposition.txt");
    std::fs::write(&path, b"keep until close").unwrap();
    let mut client = worker(directory.path(), false);
    let read = client.open("disposition.txt", 1, false);
    assert_eq!(client.process(set_info(read, 13, vec![])), Err(DENIED));
    client.process(request(2, read, vec![])).unwrap();
    let id = client.open("disposition.txt", 1, true);
    assert_eq!(client.process(set_info(id, 13, vec![])), Ok(vec![0; 4]));
    assert!(path.exists());
    client.process(request(2, id, vec![])).unwrap();
    assert!(!path.exists());
}

#[test]
fn rejected_root_delete_keeps_the_handle_usable_and_closable() {
    let directory = tempfile::tempdir().unwrap();
    let mut w = worker(directory.path(), false);
    let mut open = create("", 1, true);
    open.data[24..28].copy_from_slice(&1u32.to_le_bytes());
    let reply = w.process(open).unwrap();
    let id = u32::from_le_bytes(reply[..4].try_into().unwrap());
    assert_eq!(w.process(set_info(id, 13, vec![])), Err(DENIED));
    assert_eq!(w.process(set_info(id, 13, vec![1])), Err(DENIED));
    let response = w
        .process(request(5, id, 5u32.to_le_bytes().to_vec()))
        .unwrap();
    assert_eq!(response[24], 0);
    w.process(request(2, id, vec![])).unwrap();
    assert!(directory.path().is_dir());
}

#[cfg(windows)]
#[test]
fn windows_share_does_not_follow_junctions_or_aliases() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("root");
    let outside = directory.path().join("outside");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(&outside).unwrap();
    let secret = outside.join("secret.txt");
    std::fs::write(&secret, b"private").unwrap();
    let junction = std::process::Command::new("cmd.exe")
        .current_dir(&root)
        .args(["/D", "/C", "mklink", "/J", "link", r"..\outside"])
        .output()
        .unwrap();
    assert!(junction.status.success(), "{junction:?}");
    assert_eq!(
        std::fs::read(root.join("link/secret.txt")).unwrap(),
        b"private"
    );
    let mut w = worker(&root, false);
    assert!(w.process(create(r"link\secret.txt", 1, false)).is_err());
    assert!(w.process(create(r"link\secret.txt", 5, true)).is_err());
    let id = w.open("created.txt", 2, true);
    assert!(w.process(rename(id, r"link\created.txt")).is_err());
    assert!(!outside.join("created.txt").exists());
    assert_eq!(std::fs::read(secret).unwrap(), b"private");
    w.process(request(2, id, vec![])).unwrap();
}

#[cfg(windows)]
#[test]
fn windows_share_rejects_device_names_streams_and_hardlinks_before_overwrite() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let secret = directory.path().join("secret");
    std::fs::write(&secret, b"private").unwrap();
    std::fs::hard_link(&secret, root.join("linked.txt")).unwrap();
    let mut w = worker(&root, false);
    for path in [
        "NUL.txt",
        r"..\secret",
        "CON",
        "file:stream",
        "name.",
        "name ",
        "linked.txt",
    ] {
        assert!(w.process(create(path, 5, true)).is_err(), "{path}");
    }
    assert_eq!(std::fs::read(secret).unwrap(), b"private");
}

#[test]
fn rdpefs_dos_device_names_are_denied_on_every_host() {
    let directory = tempfile::tempdir().unwrap();
    let mut w = worker(directory.path(), false);
    for name in ["coN", "Prn", "AUX", "nul", "Clock$", "COM1", "lpt9"] {
        let path = format!("\\{name}");
        assert_eq!(w.process(create(&path, 2, true)), Err(DENIED), "{path}");
    }
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    w.open("COM10", 2, true);
    w.open("LPT0", 2, true);
    let id = w.open("clock", 2, true);
    assert_eq!(w.process(rename(id, "cLoCk$")), Err(DENIED));
    assert!(directory.path().join("clock").exists());
}

#[test]
fn rejected_directory_operations_leave_enumeration_available() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("report"), b"abc").unwrap();
    let mut w = worker(dir.path(), false);
    let root = w.open("", 1, false);
    assert_eq!(w.process(list(root, "")), Err(INVALID));
    let mut unknown = list(root, "*");
    unknown.minor = 9;
    assert_eq!(w.process(unknown), Err(NOT_SUPPORTED));
    for major in [5, 10] {
        assert_eq!(
            w.process(request(major, root, vec![0xff; 32])),
            Err(NOT_SUPPORTED)
        );
    }
    assert_eq!(w.process(set_info(root, 99, vec![])), Err(NOT_SUPPORTED));
    assert_eq!(w.process(list(root, "*")).unwrap()[16..], utf16("report"));
}

#[test]
fn delete_on_close_and_rename_require_a_valid_target_and_access() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = worker(dir.path(), false);
    let id = w.open("report", 2, true);
    let mut delete = create("report", 1, false);
    delete.data[24..28].copy_from_slice(&0x1000u32.to_le_bytes());
    assert_eq!(w.process(delete), Err(DENIED));
    let mut other_root = rename(id, "renamed");
    other_root.data[33] = 1;
    assert_eq!(w.process(other_root), Err(DENIED));
    assert_eq!(w.process(rename(id, "\\")), Err(DENIED));
    w.process(transfer_byte(id, 0, Some(b'a'))).unwrap();
    w.process(request(2, id, vec![])).unwrap();
    assert_eq!(std::fs::read(dir.path().join("report")).unwrap(), b"a");
}

#[test]
#[cfg(target_os = "linux")]
fn a_share_reports_directory_creation_conflicts_and_excludes_special_files() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("folder")).unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(dir.path().join("socket")).unwrap();
    let mut w = worker(dir.path(), false);
    assert_eq!(w.process(create("socket", 1, false)), Err(DENIED));
    let mut regular = create("folder", 1, false);
    regular.data[24..28].copy_from_slice(&0x40u32.to_le_bytes());
    assert_eq!(w.process(regular), Err(0xc00000ba));
    let mut mkdir = create("folder", 2, true);
    mkdir.data[24..28].copy_from_slice(&1u32.to_le_bytes());
    assert_eq!(w.process(mkdir), Err(0xc0000035));
}

#[test]
fn invalid_directory_create_cannot_leave_a_file_or_directory_behind() {
    let directory = tempfile::tempdir().unwrap();
    let mut w = worker(directory.path(), false);
    for (options, disposition) in [(1u32, 5), (0x41, 2)] {
        let mut req = create("invalid", disposition, true);
        req.data[24..28].copy_from_slice(&options.to_le_bytes());
        assert_eq!(w.process(req), Err(INVALID));
        assert!(!directory.path().join("invalid").exists());
    }
}

#[test]
fn create_responses_use_rdpefs_information_and_reuse_closed_ids() {
    let directory = tempfile::tempdir().unwrap();
    let mut w = worker(directory.path(), false);
    let mut first = None;
    for (disposition, information) in [(2, 0), (1, 0), (3, 1), (4, 0), (5, 3), (0, 0)] {
        let reply = w.process(create("item", disposition, true)).unwrap();
        assert_eq!(reply.len(), 5);
        assert_eq!(reply[4], information);
        let id = u32::from_le_bytes(reply[..4].try_into().unwrap());
        assert_eq!(*first.get_or_insert(id), id);
        w.process(request(2, id, vec![])).unwrap();
    }
}

fn watch(client: &mut Client, id: u32, subtree: bool, filter: u32) {
    let mut data = vec![u8::from(subtree)];
    data.extend(filter.to_le_bytes());
    data.extend([0; 27]);
    let mut notify = request(12, id, data);
    notify.minor = 2;
    notify.completion_id = 10;
    client.drives.request(notify).unwrap();
    // QUERY_INFORMATION is a barrier. An outstanding watch must not block it.
    let response = client
        .process(request(5, id, 4u32.to_le_bytes().to_vec()))
        .unwrap();
    assert_eq!(response.len(), 40);
}
fn next_reply(client: &mut Client) -> DriveCompletion {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if let Ok(reply) = client.drives.completions.try_recv() {
            return reply;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn watching_the_root_keeps_its_enumeration_cursor() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("first.txt"), b"").unwrap();
    std::fs::write(directory.path().join("second.txt"), b"").unwrap();
    let mut client = worker(directory.path(), true);
    let id = client.open("", 1, false);
    let first = client.process(list(id, "*")).unwrap();
    watch(&mut client, id, false, 1);
    let second = client.process(list(id, "")).unwrap();
    assert_ne!(&first[16..], &second[16..]);
    std::fs::write(directory.path().join("new.txt"), b"").unwrap();
    let change = next_reply(&mut client);
    assert_eq!((change.completion_id, change.status), (10, 0));
    let name = utf16("new.txt");
    assert_eq!(&change.data[16..16 + name.len()], &name);
}

#[test]
fn directory_notifications_are_async_relative_and_cancelled_on_close() {
    let directory = tempfile::tempdir().unwrap();
    let sub = directory.path().join("nested");
    std::fs::create_dir(&sub).unwrap();
    let mut client = worker(directory.path(), true);
    let id = client.open("", 1, false);
    watch(&mut client, id, true, 1);
    std::fs::write(sub.join("new.txt"), b"test").unwrap();
    let reply = next_reply(&mut client);
    assert_eq!(reply.completion_id, 10);
    assert_eq!(reply.status, 0);
    let name = utf16(r"nested\new.txt");
    assert_eq!(&reply.data[8..12], &1u32.to_le_bytes());
    assert_eq!(&reply.data[12..16], &(name.len() as u32).to_le_bytes());
    assert_eq!(&reply.data[16..16 + name.len()], &name);
    watch(&mut client, id, false, 1);
    std::fs::write(sub.join("skip.txt"), b"test").unwrap();
    std::fs::create_dir(directory.path().join("skip-dir")).unwrap();
    client.drives.request(request(2, id, Vec::new())).unwrap();
    let cancel = next_reply(&mut client);
    assert_eq!(cancel.completion_id, 10);
    assert_eq!(cancel.status, 0xc0000120);
    assert_eq!(next_reply(&mut client).status, 0);
}

#[test]
fn live_share_uses_pinned_read_only_root_and_withdraws_open_handles() {
    let config = rustrdp::ClientConfig {
        username: "offline-example".into(),
        width: 320,
        height: 200,
        clipboard: false,
        // The replay grants two channels, rdpdr followed by rdpsnd.
        dynamic_resolution: false,
        live_drives: true,
        shared_drives: vec!["Local1".into()],
        ..Default::default()
    };
    let (mut session, _) = crate::rdp::input_worker::fixture_with_config(
        include_bytes!("../../../crates/rustrdp/examples/fixtures/server.rdp"),
        config,
    );
    let mut receive = |data: &[u8]| {
        let mut packet = vec![
            3,
            0,
            0,
            0,
            2,
            0xf0,
            0x80,
            0x68,
            0,
            1,
            3,
            236,
            0x70,
            (8 + data.len()) as u8,
        ];
        packet.extend((data.len() as u32).to_le_bytes());
        packet.extend(3u32.to_le_bytes());
        packet.extend(data);
        packet[3] = packet.len() as u8;
        session.process(&packet).unwrap()
    };
    receive(&[0x72, 0x44, 0x6e, 0x49, 1, 0, 12, 0, 1, 0, 0, 0]);
    let mut caps = vec![0x72, 0x44, 0x50, 0x53, 2, 0, 0, 0, 1, 0, 44, 0, 2, 0, 0, 0];
    caps.extend([0; 36]);
    caps[24] = 1;
    caps[26] = 12;
    caps[36] = 1;
    caps.extend([4, 0, 8, 0, 2, 0, 0, 0]);
    receive(&caps);
    receive(&[0x72, 0x44, 0x43, 0x43, 1, 0, 12, 0, 1, 0, 0, 0]);

    let dir = tempfile::tempdir().unwrap();
    let saved = tempfile::tempdir().unwrap();
    let mut client = worker(saved.path(), false);
    let root = Root::open(dir.path().to_owned()).unwrap();
    let added = client.drives.attach(&mut session, root).unwrap();
    let state = added
        .iter()
        .find_map(|event| match event {
            rustrdp::Event::Drives(state) => Some(state),
            _ => None,
        })
        .unwrap();
    let folders = client.drives.synchronize(state);
    assert_eq!(folders.len(), 2);
    assert_eq!(folders[1].1.name, "Local2");
    assert!(folders[1].1.read_only);
    let mut add_file = create("blocked.txt", 2, true);
    add_file.device_id = folders[1].0;
    assert_eq!(client.process(add_file), Err(DENIED));
    let mut open_root = create("", 1, false);
    open_root.device_id = folders[1].0;
    let data = client.process(open_root).unwrap();
    let id = u32::from_le_bytes(data[..4].try_into().unwrap());
    let removed = session.detach_drive(folders[1].0).unwrap();
    let removed = removed
        .iter()
        .find_map(|event| match event {
            rustrdp::Event::Drives(state) => Some(state),
            _ => None,
        })
        .unwrap();
    assert_eq!(client.drives.synchronize(removed), folders[..1]);
    let mut query = request(5, id, 4u32.to_le_bytes().to_vec());
    query.device_id = folders[1].0;
    assert!(client.process(query).is_err());
    assert!(client.process(create("retained.txt", 2, true)).is_ok());
}

#[test]
fn locked_drive_cancels_watches_without_exposing_new_names() {
    let directory = tempfile::tempdir().unwrap();
    let mut client = worker(directory.path(), true);
    let id = client.open("", 1, false);
    watch(&mut client, id, false, 1);
    client.locked.store(true, Ordering::Release);
    std::fs::write(directory.path().join("private.txt"), b"test").unwrap();
    let reply = next_reply(&mut client);
    assert_eq!(reply.status, DENIED);
    assert_eq!(reply.data, [0; 4]);
    assert!(client.process(request(2, id, Vec::new())).is_ok());
}

#[test]
fn notifications_require_list_directory_access_and_a_valid_filter() {
    let directory = tempfile::tempdir().unwrap();
    let mut client = worker(directory.path(), true);
    let id = client.open_request(create_with_access("", 1, 0x80));
    let mut notify = request(12, id, vec![0; 32]);
    notify.minor = 2;
    notify.data[1] = 1;
    client.drives.request(notify).unwrap();
    client.drives.request(request(2, id, Vec::new())).unwrap();
    assert_eq!(next_reply(&mut client).status, DENIED);
    assert_eq!(next_reply(&mut client).status, 0);
    let id = client.open("", 1, false);
    for data in [vec![0; 31], vec![0; 32], vec![0xff; 32]] {
        let mut notify = request(12, id, data);
        notify.minor = 2;
        assert_eq!(client.process(notify), Err(INVALID));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn rename_notifications_preserve_utf16_and_record_alignment() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("旧");
    std::fs::write(&source, b"test").unwrap();
    let file = File::open(directory.path()).unwrap();
    let mut notify = platform::Watch::new(&file, false, 1).unwrap();
    std::fs::rename(source, directory.path().join("new")).unwrap();
    let data = notify.poll().unwrap().unwrap();
    assert_eq!(&data[..4], &16u32.to_le_bytes());
    assert_eq!(&data[4..8], &4u32.to_le_bytes());
    assert_eq!(&data[12..14], &utf16("旧"));
    assert_eq!(&data[16..20], &[0; 4]);
    assert_eq!(&data[20..24], &5u32.to_le_bytes());
    assert_eq!(&data[28..], &utf16("new"));
}

fn lock_ranges(id: u32, operation: u32, wait: bool, ranges: &[(u64, u64)]) -> DriveRequest {
    let mut data = operation.to_le_bytes().to_vec();
    data.extend(u32::from(wait).to_le_bytes());
    data.extend((ranges.len() as u32).to_le_bytes());
    data.extend([0; 20]);
    for &(offset, length) in ranges {
        data.extend(length.to_le_bytes());
        data.extend(offset.to_le_bytes());
    }
    request(17, id, data)
}

#[test]
fn directories_reject_byte_range_locks_and_unlocks_as_invalid_parameters() {
    let dir = tempfile::tempdir().unwrap();
    let mut client = worker(dir.path(), true);
    let id = client.open("", 1, false);
    for operation in [2, 3, 4] {
        client
            .drives
            .request(lock_ranges(id, operation, false, &[(0, 1)]))
            .unwrap();
        let reply = next_reply(&mut client);
        assert_eq!(reply.status, INVALID);
        assert_eq!(reply.data, [0; 5]);
    }
}

#[test]
#[cfg(target_os = "linux")]
fn native_lock_modes_require_the_corresponding_file_access_even_on_full_overlap() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file"), b"abc").unwrap();
    let mut w = worker(dir.path(), false);
    let writer = w.open_request(create_with_access("file", 1, 2));
    let reader = w.open("file", 1, false);
    let range = &[(0, 2)];
    w.process(lock_ranges(writer, 3, false, range)).unwrap();
    assert_eq!(w.process(lock_ranges(writer, 2, false, range)), Err(DENIED));
    w.process(lock_ranges(writer, 4, false, range)).unwrap();
    assert_eq!(w.process(lock_ranges(reader, 3, false, range)), Err(DENIED));
    w.process(lock_ranges(reader, 2, false, range)).unwrap();
    assert_eq!(
        w.process(transfer_byte(writer, 0, Some(0))),
        Err(locks::CONFLICT)
    );
    w.process(lock_ranges(reader, 4, false, range)).unwrap();
    w.process(transfer_byte(writer, 0, Some(0))).unwrap();
}

#[test]
fn lock_batches_are_validated_before_changes_and_count_each_acquisition() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = worker(dir.path(), false);
    let id = w.open("file", 2, true);
    assert_eq!(
        w.process(lock_ranges(id, 3, false, &[(1, 4), (4, 1)])),
        Err(INVALID)
    );
    let batch = [(0, 1); 256];
    for _ in 0..4 {
        w.process(lock_ranges(id, 2, false, &batch)).unwrap();
    }
    assert_eq!(
        w.process(lock_ranges(id, 2, false, &[(1, 2)])),
        Err(0xc000009a)
    );
    assert_eq!(
        w.process(lock_ranges(id, 5, false, &[(0, 1), (1, 2)])),
        Err(0xc000007e)
    );
    for _ in 0..4 {
        w.process(lock_ranges(id, 5, false, &batch)).unwrap();
    }
    w.process(lock_ranges(id, 3, false, &[(0, 4)])).unwrap();
}

#[test]
fn overlapping_shared_locks_survive_partial_and_repeated_unlocks() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file"), b"abcdefgh").unwrap();
    let mut w = worker(dir.path(), false);
    let a = w.open("file", 1, true);
    let b = w.open("file", 1, true);
    w.process(lock_ranges(a, 2, false, &[(0, 4)])).unwrap();
    w.process(lock_ranges(a, 2, false, &[(2, 4), (2, 4)]))
        .unwrap();
    w.process(lock_ranges(a, 4, false, &[(0, 4)])).unwrap();
    w.process(transfer_byte(b, 1, Some(b'x'))).unwrap();
    for _ in 0..2 {
        assert_eq!(
            w.process(transfer_byte(b, 2, Some(b'y'))),
            Err(locks::CONFLICT)
        );
        assert_eq!(
            w.process(transfer_byte(a, 5, Some(b'z'))),
            Err(locks::CONFLICT)
        );
        w.process(lock_ranges(a, 4, false, &[(2, 4)])).unwrap();
    }
    w.process(transfer_byte(b, 2, Some(b'y'))).unwrap();
    assert_eq!(std::fs::read(dir.path().join("file")).unwrap(), b"axydefgh");
}

#[test]
fn a_shared_lock_can_overlay_the_owners_exclusive_lock_until_separate_unlocks() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file"), b"abcdefgh").unwrap();
    let mut w = worker(dir.path(), false);
    let a = w.open("file", 1, true);
    let b = w.open("file", 1, true);
    w.process(lock_ranges(a, 3, false, &[(2, 2)])).unwrap();
    w.process(lock_ranges(a, 2, false, &[(2, 2)])).unwrap();
    assert_eq!(w.process(transfer_byte(a, 2, None)).unwrap()[4], b'c');
    assert_eq!(w.process(transfer_byte(b, 2, None)), Err(locks::CONFLICT));
    assert_eq!(
        w.process(transfer_byte(a, 2, Some(0))),
        Err(locks::CONFLICT)
    );
    w.process(lock_ranges(a, 4, false, &[(2, 2)])).unwrap();
    assert_eq!(w.process(transfer_byte(b, 2, None)).unwrap()[4], b'c');
    assert_eq!(
        w.process(transfer_byte(b, 2, Some(0))),
        Err(locks::CONFLICT)
    );
    assert_eq!(
        w.process(lock_ranges(a, 3, false, &[(3, 1)])),
        Err(locks::BUSY)
    );
    w.process(lock_ranges(a, 4, false, &[(2, 2)])).unwrap();
    w.process(transfer_byte(b, 2, Some(0))).unwrap();
}

#[test]
fn a_failed_shared_lock_batch_preserves_previous_locks_without_leaving_new_ones() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file"), b"abcdefgh").unwrap();
    let mut w = worker(dir.path(), false);
    let a = w.open("file", 1, true);
    let b = w.open("file", 1, true);
    w.process(lock_ranges(a, 2, false, &[(2, 2)])).unwrap();
    w.process(lock_ranges(b, 3, false, &[(6, 2)])).unwrap();
    assert_eq!(
        w.process(lock_ranges(a, 2, false, &[(0, 1), (1, 7)])),
        Err(locks::BUSY)
    );
    w.process(transfer_byte(b, 0, Some(0))).unwrap();
    w.process(transfer_byte(b, 1, Some(0))).unwrap();
    assert_eq!(
        w.process(transfer_byte(b, 2, Some(0))),
        Err(locks::CONFLICT)
    );
    w.process(transfer_byte(b, 5, Some(0))).unwrap();
}

#[test]
fn byte_locks_protect_overlapping_io_and_unlock_exact_ranges() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file"), b"abcdefgh").unwrap();
    let mut w = worker(dir.path(), false);
    let a = w.open("file", 1, true);
    let b = w.open("file", 1, true);
    let read = |id, start| transfer_byte(id, start, None);
    assert_eq!(
        w.process(lock_ranges(a, 3, false, &[(1, 3)])),
        Ok(vec![0; 5])
    );
    assert_eq!(
        w.process(lock_ranges(b, 2, false, &[(3, 2)])),
        Err(0xc0000055)
    );
    assert_eq!(w.process(read(b, 2)), Err(0xc0000054));
    assert_eq!(w.process(read(a, 2)).unwrap()[4], b'c');
    assert_eq!(w.process(read(b, 4)).unwrap()[4], b'e');
    assert_eq!(
        w.process(lock_ranges(a, 4, false, &[(1, 2)])),
        Err(0xc000007e)
    );
    w.process(lock_ranges(a, 4, false, &[(1, 3)])).unwrap();
    for id in [a, b] {
        w.process(lock_ranges(id, 2, false, &[(0, 4)])).unwrap();
    }
    let write = transfer_byte(a, 1, Some(b'x'));
    assert_eq!(w.process(write), Err(0xc0000054));
    assert!(w.process(lock_ranges(a, 3, false, &[(4, 0)])).is_ok());
    assert_eq!(w.process(read(b, 6)).unwrap()[4], b'g');
    w.process(lock_ranges(a, 5, false, &[(0, 4), (4, 0)]))
        .unwrap();
    w.process(request(2, b, vec![])).unwrap();
    assert!(w.process(lock_ranges(a, 3, false, &[(0, 4)])).is_ok());
    for bad in [
        lock_ranges(a, 1, false, &[(0, 3)]),
        lock_ranges(a, 3, false, &[(u64::MAX, 1)]),
        lock_ranges(a, 2, false, &[]),
    ] {
        assert_eq!(w.process(bad), Err(INVALID));
    }
}

#[test]
fn byte_locks_follow_the_open_file_when_a_name_is_reused() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("original");
    std::fs::write(&original, b"abc").unwrap();
    let mut w = worker(dir.path(), false);
    let owner = w.open("original", 1, true);
    w.process(lock_ranges(owner, 3, false, &[(0, 1)])).unwrap();
    std::fs::rename(&original, dir.path().join("moved")).unwrap();
    std::fs::write(&original, b"xyz").unwrap();
    let replaced = w.open("original", 1, true);
    let moved = w.open("moved", 1, true);
    let write = |id| {
        let mut data = 1u32.to_le_bytes().to_vec();
        data.extend([0; 28]);
        data.push(b'!');
        request(4, id, data)
    };
    w.process(write(replaced)).unwrap();
    assert_eq!(w.process(write(moved)), Err(0xc0000054));
    w.process(request(2, owner, vec![])).unwrap();
    w.process(write(moved)).unwrap();
    assert_eq!(std::fs::read(original).unwrap(), b"!yz");
    assert_eq!(std::fs::read(dir.path().join("moved")).unwrap(), b"!bc");
}

#[test]
fn waiting_locks_do_not_block_unlock_close_or_session_lock() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = worker(dir.path(), false);
    let a = w.open("file", 2, true);
    let b = w.open("file", 1, true);
    let c = w.open("file", 1, true);
    w.process(lock_ranges(a, 3, false, &[(0, 20)])).unwrap();
    for (id, completion_id) in [(b, 21), (c, 22)] {
        let mut req = lock_ranges(id, 3, true, &[(1, 1)]);
        req.completion_id = completion_id;
        w.drives.request(req).unwrap();
    }
    w.drives.request(request(2, c, vec![])).unwrap();
    let cancelled = next_reply(&mut w);
    assert_eq!(
        (cancelled.completion_id, cancelled.status),
        (22, 0xc0000120)
    );
    assert_eq!(next_reply(&mut w).status, 0);
    w.process(lock_ranges(a, 4, false, &[(0, 20)])).unwrap();
    let grant = next_reply(&mut w);
    assert_eq!((grant.completion_id, grant.status), (21, 0));
    let mut req = lock_ranges(a, 3, true, &[(1, 1)]);
    req.completion_id = 23;
    w.drives.request(req).unwrap();
    w.locked.store(true, Ordering::Release);
    let denied = next_reply(&mut w);
    assert_eq!((denied.completion_id, denied.status), (23, DENIED));
}
