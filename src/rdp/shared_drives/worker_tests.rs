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
    let mut data = (if write { 0xc0010000u32 } else { 0x80000000 })
        .to_le_bytes()
        .to_vec();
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
        let reply = self.process(create(path, disposition, write)).unwrap();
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
    assert!(ro.process(create("\\hello.txt", 1, false)).is_ok());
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
}
fn set_info(id: u32, class: u32, payload: Vec<u8>) -> DriveRequest {
    let mut data = class.to_le_bytes().to_vec();
    data.extend((payload.len() as u32).to_le_bytes());
    data.extend([0; 24]);
    data.extend(payload);
    request(6, id, data)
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
    let mut attrs_only = create("", 1, false);
    attrs_only.data[..4].copy_from_slice(&0x80u32.to_le_bytes());
    let data = client.process(attrs_only).unwrap();
    let id = u32::from_le_bytes(data[..4].try_into().unwrap());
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
fn byte_locks_protect_overlapping_io_and_unlock_exact_ranges() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file"), b"abcdefgh").unwrap();
    let mut w = worker(dir.path(), false);
    let a = w.open("file", 1, true);
    let b = w.open("file", 1, true);
    let read = |id, start: u64| {
        let mut data = 1u32.to_le_bytes().to_vec();
        data.extend(start.to_le_bytes());
        data.extend([0; 20]);
        request(3, id, data)
    };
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
    let mut write = read(a, 1);
    write.major = 4;
    write.data.push(b'x');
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
