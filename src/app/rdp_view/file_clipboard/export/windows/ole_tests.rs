use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use windows::Win32::System::{
    Com::{STATFLAG_NONAME, STREAM_SEEK_END},
    Ole::ReleaseStgMedium,
};

#[test]
fn shell_can_enumerate_files_and_query_size_without_requesting_contents() {
    let reads = Arc::new(AtomicUsize::new(0));
    let observed = reads.clone();
    let size = (7_u64 << 30) + 5;
    let files = VirtualFiles::new(
        Arc::from([rustrdp::ClipboardFile {
            name: "archive.iso".into(),
            directory: false,
            size,
        }]),
        move |index, offset, length| {
            assert_eq!((index, offset, length), (0, size - 2, 2));
            observed.fetch_add(1, Ordering::Relaxed);
            Ok(vec![4, 5])
        },
    );
    let data = FileDataObject::new(files).unwrap();
    let descriptor = format(data.descriptor, TYMED_HGLOBAL, -1);
    let contents = format(data.contents, TYMED_ISTREAM, 0);
    let object: IDataObject = data.into();
    unsafe {
        let mut group = object.GetData(&descriptor).unwrap();
        assert_eq!(group.tymed, TYMED_HGLOBAL.0 as u32);
        ReleaseStgMedium(&mut group);
        let formats = object.EnumFormatEtc(DATADIR_GET.0 as u32).unwrap();
        let mut enumerated = [FORMATETC::default(); 3];
        let mut count = 0;
        formats
            .Next(&mut enumerated, Some(&mut count))
            .ok()
            .unwrap();
        assert_eq!(count, 3);
        assert_eq!(object.QueryGetData(&contents), S_OK);
        let mut medium = object.GetData(&contents).unwrap();
        let stream = medium.u.pstm.as_ref().unwrap().clone();
        ReleaseStgMedium(&mut medium);
        let mut stat = Default::default();
        stream.Stat(&mut stat, STATFLAG_NONAME).unwrap();
        assert_eq!(stat.cbSize, size);
        assert!(stat.pwcsName.is_null());
        use windows::Win32::System::Com::{CoTaskMemFree, STATFLAG_DEFAULT, STREAM_SEEK_SET};
        stream.Stat(&mut stat, STATFLAG_DEFAULT).unwrap();
        assert!(!stat.pwcsName.is_null());
        assert_eq!(stat.pwcsName.to_string().unwrap(), "archive.iso");
        CoTaskMemFree(Some(stat.pwcsName.0.cast()));
        let mut position = 0;
        stream
            .Seek(-1, STREAM_SEEK_SET, Some(&mut position))
            .unwrap();
        assert_eq!(position, u64::MAX);
        stream.Seek(-2, STREAM_SEEK_END, None).unwrap();
        assert_eq!(reads.load(Ordering::Relaxed), 0);
        let mut bytes = [0_u8; 3];
        let mut count = 0;
        assert_eq!(
            stream.Read(bytes.as_mut_ptr().cast(), 3, Some(&mut count)),
            S_FALSE
        );
        assert_eq!(
            (count, bytes, reads.load(Ordering::Relaxed)),
            (2, [4, 5, 0], 1)
        );
        // CopyTo(UINT64_MAX) copies to EOF, including a source positioned above 4 GiB.
        let target = windows::Win32::UI::Shell::SHCreateMemStream(None).unwrap();
        stream.Seek(-2, STREAM_SEEK_END, None).unwrap();
        let mut consumed = 0;
        let mut written = 0;
        stream
            .CopyTo(&target, u64::MAX, Some(&mut consumed), Some(&mut written))
            .unwrap();
        assert_eq!((consumed, written), (2, 2));
        target.Seek(0, STREAM_SEEK_SET, None).unwrap();
        target
            .Read(bytes.as_mut_ptr().cast(), 2, None)
            .ok()
            .unwrap();
        assert_eq!(bytes[..2], [4, 5]);
    }
}

#[test]
#[ignore = "changes the OS clipboard, run in an isolated desktop session"]
fn virtual_files_are_pasted_across_apartments_and_stale_offers_cannot_replace_them() {
    use super::super::{Publication, clipboard_sequence, worker::Publisher};
    use tokio_util::sync::CancellationToken;
    use windows::Win32::System::Ole::{
        OleGetClipboard, OleInitialize, OleSetClipboard, OleUninitialize,
    };

    // This client STA uses the actual system clipboard, hosted on the publisher's STA.
    unsafe { OleInitialize(None).unwrap() };
    let _cleanup = std::mem::DropGuard::new((), |()| unsafe {
        let _ = OleSetClipboard(None::<&IDataObject>);
        OleUninitialize();
    });
    let publisher = Publisher::get().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let make_files = move || {
        let count = observed.clone();
        VirtualFiles::new(
            Arc::from([
                rustrdp::ClipboardFile {
                    name: "dir".into(),
                    size: 0,
                    directory: true,
                },
                rustrdp::ClipboardFile {
                    name: "dir\\file.bin".into(),
                    size: 1,
                    directory: false,
                },
            ]),
            move |i, offset, n| {
                assert_eq!((i, offset, n), (1, 0, 1));
                count.fetch_add(1, Ordering::Relaxed);
                Ok(vec![77])
            },
        )
    };
    let initial = clipboard_sequence();
    let owner = CancellationToken::new();
    publisher
        .publish(initial, Publication::Files(make_files()), owner.clone())
        .unwrap();
    assert!(publisher.owns_clipboard());
    let stale = publisher.publish(
        initial,
        Publication::Files(make_files()),
        CancellationToken::new(),
    );
    assert_eq!(stale, Err(ExportError::Changed));
    unsafe {
        let shell = OleGetClipboard().unwrap();
        let group = format(
            RegisterClipboardFormatW(CFSTR_FILEDESCRIPTORW) as u16,
            TYMED_HGLOBAL,
            -1,
        );
        let mut descriptor = shell.GetData(&group).unwrap();
        ReleaseStgMedium(&mut descriptor);
        let contents = format(
            RegisterClipboardFormatW(CFSTR_FILECONTENTS) as u16,
            TYMED_ISTREAM,
            1,
        );
        let mut medium = shell.GetData(&contents).unwrap();
        let stream = medium.u.pstm.as_ref().unwrap().clone();
        ReleaseStgMedium(&mut medium);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        let mut bytes = [0_u8; 1];
        let mut count = 0;
        stream
            .Read(bytes.as_mut_ptr().cast(), 1, Some(&mut count))
            .ok()
            .unwrap();
        assert_eq!((count, bytes, calls.load(Ordering::Relaxed)), (1, [77], 1));
        let replacement: IDataObject = FileDataObject::new(make_files()).unwrap().into();
        OleSetClipboard(&replacement).unwrap();
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !owner.is_cancelled() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(owner.is_cancelled());
}

#[test]
#[ignore = "changes the OS clipboard, run in an isolated desktop session"]
fn expired_virtual_files_are_withdrawn_without_invalidating_the_next_remote_copy() {
    use super::super::{Publication, clipboard_sequence, worker::Publisher};
    use tokio_util::sync::CancellationToken;
    use windows_sys::Win32::System::DataExchange::IsClipboardFormatAvailable;

    let publisher = Publisher::get().unwrap();
    let offer = || {
        Publication::Files(VirtualFiles::new(
            Arc::from([rustrdp::ClipboardFile {
                name: "pending.txt".into(),
                size: 3,
                directory: false,
            }]),
            |_, _, _| panic!("the shell only queried metadata"),
        ))
    };
    let token = CancellationToken::new();
    publisher
        .publish(clipboard_sequence(), offer(), token.clone())
        .unwrap();
    let next_copy_snapshot = clipboard_sequence();
    let descriptor = unsafe { RegisterClipboardFormatW(CFSTR_FILEDESCRIPTORW) };
    assert_ne!(unsafe { IsClipboardFormatAvailable(descriptor) }, 0);
    token.cancel();
    publisher.revoke();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while unsafe { IsClipboardFormatAvailable(descriptor) } != 0
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(unsafe { IsClipboardFormatAvailable(descriptor) }, 0);
    publisher
        .publish(next_copy_snapshot, offer(), CancellationToken::new())
        .unwrap();
    // A late cancellation notification from the old offer cannot erase the new object.
    publisher.revoke();
    assert_ne!(unsafe { IsClipboardFormatAvailable(descriptor) }, 0);
}
