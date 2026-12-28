use super::*;
use image::ImageEncoder;
use std::{ptr, sync::Mutex};
use windows_sys::Win32::{
    Foundation::{GlobalFree, HWND},
    System::{
        DataExchange::*,
        Memory::*,
        Ole::{CF_DIB, CF_DIBV5},
    },
    UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE},
};

static CLIPBOARD_TEST: Mutex<()> = Mutex::new(());

fn publish(
    export: &super::super::export::Export,
    content: super::super::export::Content,
) -> Result<(), super::super::export::ExportError> {
    pump_until(|| export.publish_content(content, tokio_util::sync::CancellationToken::new()))
}

fn pump_until<T: Send>(task: impl FnOnce() -> T + Send) -> T {
    // A real application pumps its window messages while the clipboard worker
    // publishes. In particular, EmptyClipboard notifies this fixture's old HWND.
    std::thread::scope(|scope| {
        let worker = scope.spawn(task);
        while !worker.is_finished() {
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
            };
            let mut message = MSG::default();
            // SAFETY: dispatch only messages belonging to this fixture's thread.
            unsafe {
                while PeekMessageW(&mut message, ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    DispatchMessageW(&message);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        worker.join().unwrap()
    })
}

#[test]
fn windows_pastes_received_files_and_folders_as_a_native_copy() {
    use super::super::export::{Export, ExportError, Snapshot};
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf};
    use windows_sys::Win32::{
        System::Ole::{CF_HDROP, CF_UNICODETEXT, DROPEFFECT_COPY},
        UI::Shell::{CFSTR_PREFERREDDROPEFFECT, DragQueryFileW},
    };

    let _serial = CLIPBOARD_TEST.lock().unwrap();
    let clipboard = Clipboard::new();
    let directory = Arc::new(tempfile::tempdir().unwrap());
    let file = directory.path().join("中文 🦀.txt");
    let folder = directory.path().join("folder #1");
    std::fs::write(&file, b"remote file").unwrap();
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("child"), b"remote child").unwrap();
    let paths = vec![file, folder];

    let stale = Export::begin(Snapshot::capture().unwrap()).unwrap();
    clipboard.put(u32::from(CF_UNICODETEXT), &[b'x', 0, 0, 0]);
    assert_eq!(
        pump_until(|| stale.publish(directory.clone(), paths.clone())),
        Err(ExportError::Changed)
    );
    assert!(!available(u32::from(CF_HDROP)));

    let export = Export::begin(Snapshot::capture().unwrap()).unwrap();
    pump_until(|| export.publish(directory.clone(), paths.clone())).unwrap();
    drop(export);
    let clipboard_lock = open_clipboard(clipboard.0, || false).unwrap();
    // SAFETY: the test keeps the clipboard open while the Shell reads its HDROP.
    let selections = unsafe {
        let drop = GetClipboardData(u32::from(CF_HDROP));
        assert!(!drop.is_null());
        let count = DragQueryFileW(drop, u32::MAX, ptr::null_mut(), 0);
        (0..count)
            .map(|index| {
                let length = DragQueryFileW(drop, index, ptr::null_mut(), 0);
                let mut path = vec![0; length as usize + 1];
                assert_eq!(
                    DragQueryFileW(drop, index, path.as_mut_ptr(), length + 1),
                    length
                );
                PathBuf::from(OsString::from_wide(&path[..length as usize]))
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(selections, paths);
    assert_eq!(std::fs::read(&selections[0]).unwrap(), b"remote file");
    assert_eq!(
        std::fs::read(selections[1].join("child")).unwrap(),
        b"remote child"
    );
    // SAFETY: the system format name is a nul-terminated constant.
    let effect = unsafe { RegisterClipboardFormatW(CFSTR_PREFERREDDROPEFFECT) };
    assert_eq!(
        copy_data(&clipboard_lock, effect, 64).unwrap()[..4],
        DROPEFFECT_COPY.to_le_bytes()
    );
}

fn read_content(cancelled: bool) -> Result<Option<SelectionData>, ReadError> {
    read(
        Arc::new(AtomicBool::new(cancelled)),
        false,
        clipboard_sequence(),
    )
    .map(|(data, _)| data)
}

#[test]
fn explorer_files_are_offered_only_when_local_file_sharing_is_enabled() {
    use std::path::PathBuf;
    use windows_sys::Win32::System::Ole::{
        CF_HDROP, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE,
    };
    let _serial = CLIPBOARD_TEST.lock().unwrap();
    let clipboard = Clipboard::new();
    let mut selection = vec![0; size_of::<windows_sys::Win32::UI::Shell::DROPFILES>()];
    selection[..4].copy_from_slice(&20u32.to_le_bytes());
    selection[16] = 1;
    let names = "C:\\Team Files\\报告.txt\0C:\\Team Files\\images\0\0";
    selection.extend(names.encode_utf16().flat_map(u16::to_le_bytes));
    let file_list = u32::from(CF_HDROP);
    clipboard.put_formats(&[
        (
            preferred_effect_format(),
            &(DROPEFFECT_COPY | DROPEFFECT_LINK).to_le_bytes(),
        ),
        (file_list, &selection),
    ]);
    let cancel = Arc::new(AtomicBool::new(false));
    let before = super::super::sequence();
    assert!(matches!(
        super::super::read(cancel.clone(), false, before),
        Ok((None, _))
    ));
    let (Some(SelectionData::Files(files)), sequence) =
        super::super::read(cancel.clone(), true, before).unwrap()
    else {
        panic!("Explorer selection was lost");
    };
    assert_eq!(
        files.paths,
        [
            PathBuf::from(r"C:\Team Files\报告.txt"),
            PathBuf::from(r"C:\Team Files\images")
        ]
    );
    assert_eq!(sequence, super::super::sequence());
    clipboard.put_formats(&[
        (preferred_effect_format(), &DROPEFFECT_MOVE.to_le_bytes()),
        (file_list, &selection),
    ]);
    assert!(matches!(
        super::super::read(cancel.clone(), true, before),
        Err(ReadError::Changed)
    ));
    assert!(matches!(
        super::super::read(cancel, true, super::super::sequence()),
        Err(ReadError::Cut)
    ));
}

struct Clipboard(HWND);

#[test]
fn file_lists_accept_ansi_and_reject_truncated_or_nonlocal_selections() {
    let cancel = AtomicBool::new(false);
    let mut bytes = vec![0; size_of::<windows_sys::Win32::UI::Shell::DROPFILES>()];
    bytes[..4].copy_from_slice(&20u32.to_le_bytes());
    bytes.extend_from_slice(b"C:\\one.txt\0C:\\folder\0\0");
    assert_eq!(
        files::paths(&bytes, &cancel).unwrap(),
        [
            std::path::PathBuf::from(r"C:\one.txt"),
            std::path::PathBuf::from(r"C:\folder")
        ]
    );
    bytes.pop();
    assert!(matches!(
        files::paths(&bytes, &cancel),
        Err(ReadError::Invalid)
    ));
    for paths in [
        b"\\\\server\\share\\one\0\0".as_slice(),
        b"\\\\.\\pipe\\user\0\0",
    ] {
        bytes.truncate(20);
        bytes.extend_from_slice(paths);
        assert!(matches!(
            files::paths(&bytes, &cancel),
            Err(ReadError::Nonlocal)
        ));
    }
    bytes[..4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(matches!(
        files::paths(&bytes, &cancel),
        Err(ReadError::Invalid)
    ));
}

impl Clipboard {
    fn new() -> Self {
        // SAFETY: a private message-only STATIC window owns these test payloads.
        let window = unsafe {
            CreateWindowExW(
                0,
                windows_sys::w!("STATIC"),
                ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        assert!(!window.is_null());
        Self(window)
    }
    fn put(&self, format: u32, bytes: &[u8]) {
        self.put_formats(&[(format, bytes)]);
    }
    fn put_formats(&self, formats: &[(u32, &[u8])]) {
        // SAFETY: movable memory is copied while locked, then ownership passes
        // to the OS only when SetClipboardData succeeds. The test owns its HWND.
        unsafe {
            assert_ne!(OpenClipboard(self.0), 0);
            assert_ne!(EmptyClipboard(), 0);
            for &(format, bytes) in formats {
                let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
                assert!(!memory.is_null());
                let data = GlobalLock(memory);
                assert!(!data.is_null());
                ptr::copy_nonoverlapping(bytes.as_ptr(), data.cast(), bytes.len());
                GlobalUnlock(memory);
                if SetClipboardData(format, memory).is_null() {
                    GlobalFree(memory);
                    CloseClipboard();
                    panic!("could not set native clipboard fixture");
                }
            }
            assert_ne!(CloseClipboard(), 0);
        }
    }
}
impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: this fixture owns the window and removes its clipboard payload.
        unsafe {
            if OpenClipboard(self.0) != 0 {
                EmptyClipboard();
                CloseClipboard();
            }
            DestroyWindow(self.0);
        }
    }
}

#[test]
fn windows_bitmaps_and_png_become_browser_paste_images() {
    let _serial = CLIPBOARD_TEST.lock().unwrap();
    let clipboard = Clipboard::new();
    let rgba = [255, 0, 0, 255, 0, 0, 255, 255]; // red top row, blue bottom row
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(&rgba, 1, 2, image::ExtendedColorType::Rgba8)
        .unwrap();
    let mut dib = vec![0; 40];
    for (offset, value) in [(0, 40u32), (4, 1), (8, 2), (20, 8)] {
        dib[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    dib[12..14].copy_from_slice(&1u16.to_le_bytes());
    dib[14..16].copy_from_slice(&24u16.to_le_bytes());
    dib.extend_from_slice(&[255, 0, 0, 0, 0, 0, 255, 0]); // BGR, bottom-up, padded rows
    let dib_v5 = super::super::content::from_png(png.clone())
        .unwrap()
        .dib
        .unwrap();
    // SAFETY: the format name is a static, terminated UTF-16 string.
    let png_id = unsafe { RegisterClipboardFormatW(windows_sys::w!("PNG")) };
    for (format, data) in [
        (u32::from(CF_DIB), dib),
        (u32::from(CF_DIBV5), dib_v5),
        (png_id, png),
    ] {
        clipboard.put(format, &data);
        assert!(native_available(false));
        let Some(SelectionData::Content(content)) = read_content(false).unwrap() else {
            panic!("native image was lost");
        };
        let image = image::load_from_memory(content.png.as_ref().expect("PNG representation"))
            .unwrap()
            .into_rgba8();
        assert_eq!(image.as_raw(), &rgba);
        assert_eq!((image.width(), image.height()), (1, 2));
        assert!(content.dib.is_some());
        assert!(content.text.is_none());
    }

    // Cancellation never consumes the clipboard; malformed image data is not
    // forwarded, and a failed read releases the OS lock for the next copy.
    assert!(matches!(read_content(true), Err(ReadError::Cancelled)));
    clipboard.put(png_id, b"not a PNG");
    assert!(matches!(read_content(false), Err(ReadError::Invalid)));
    clipboard.put(
        u32::from(windows_sys::Win32::System::Ole::CF_UNICODETEXT),
        &[b'x', 0, 0, 0],
    );
    let Some(SelectionData::Content(text)) = read_content(false).unwrap() else {
        panic!("the new plain text should replace the previous image");
    };
    assert_eq!(text.text.as_deref(), Some("x"));
}

#[test]
fn windows_picker_reads_only_an_unambiguous_file_or_normalized_text() {
    use crate::app::clipboard::{LocalPaste, windows::read_local_paste};
    use windows_sys::Win32::{
        System::Ole::{CF_HDROP, CF_UNICODETEXT},
        UI::{
            Shell::{DefSubclassProc, SetWindowSubclass},
            WindowsAndMessaging::WM_RENDERFORMAT,
        },
    };
    static RENDERED: AtomicBool = AtomicBool::new(false);
    unsafe extern "system" fn observe(
        window: HWND,
        message: u32,
        wparam: usize,
        lparam: isize,
        _: usize,
        _: usize,
    ) -> isize {
        if message == WM_RENDERFORMAT {
            RENDERED.store(true, Ordering::Relaxed);
        }
        // SAFETY: the fixture owns this subclass and its window on this thread.
        unsafe { DefSubclassProc(window, message, wparam, lparam) }
    }

    let _serial = CLIPBOARD_TEST.lock().unwrap();
    let clipboard = Clipboard::new();
    // SAFETY: the observer has no borrowed state and lives until window destruction.
    assert_ne!(
        unsafe { SetWindowSubclass(clipboard.0, Some(observe), 1, 0) },
        0
    );
    let bytes = |text: &str| {
        text.encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>()
    };
    let text = bytes("a\r\nb\0");
    let unicode = u32::from(CF_UNICODETEXT);
    let file = r"C:\Team Files\报告.txt";
    let mut files = vec![0; size_of::<windows_sys::Win32::UI::Shell::DROPFILES>()];
    files[..4].copy_from_slice(&20u32.to_le_bytes());
    files[16] = 1;
    files.extend(bytes(&format!("{file}\0\0")));
    let drop = u32::from(CF_HDROP);
    clipboard.put_formats(&[(unicode, &text), (drop, &files)]);
    assert!(matches!(read_local_paste(), Some(LocalPaste::File(Some(path))) if path == file));
    files.truncate(files.len() - 2);
    files.extend(bytes("C:\\other.txt\0\0"));
    clipboard.put_formats(&[(unicode, &text), (drop, &files)]);
    assert!(matches!(read_local_paste(), Some(LocalPaste::File(None))));

    clipboard.put(unicode, &text);
    {
        let _lock = ClipboardLock::try_open(clipboard.0).unwrap();
        // SAFETY: advertise a delayed PNG owned by this fixture.
        unsafe { SetClipboardData(png_format(), ptr::null_mut()) };
    }
    assert!(available(png_format()));
    assert!(matches!(read_local_paste(), Some(LocalPaste::Text(text)) if text == "a\nb"));
    assert!(!RENDERED.load(Ordering::Relaxed));
    let _lock = ClipboardLock::try_open(clipboard.0).unwrap();
    // SAFETY: confirm the delayed format really dispatches WM_RENDERFORMAT.
    unsafe { GetClipboardData(png_format()) };
    assert!(RENDERED.load(Ordering::Relaxed));
}

#[test]
fn windows_terminal_paste_keeps_unicode_text_when_the_selection_also_offers_an_image() {
    let _serial = CLIPBOARD_TEST.lock().unwrap();
    let clipboard = Clipboard::new();
    let selection = "第一行\r\n🦀";
    let mut encoded: Vec<u8> = selection
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    // Win32 allocations can contain padding after the first UTF-16 terminator.
    encoded.extend([0xab, 0xcd]);
    let unicode = u32::from(windows_sys::Win32::System::Ole::CF_UNICODETEXT);
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(&[10, 20, 30, 255], 1, 1, image::ExtendedColorType::Rgba8)
        .unwrap();
    for (formats, image_expected) in [
        (
            vec![
                (png_format(), png.as_slice()),
                (unicode, encoded.as_slice()),
            ],
            true,
        ),
        (vec![(unicode, encoded.as_slice())], false),
    ] {
        clipboard.put_formats(&formats);
        assert_eq!(
            crate::app::clipboard::windows::read_text().as_deref(),
            Some("第一行\n🦀")
        );
        let Some(SelectionData::Content(content)) = read_content(false).unwrap() else {
            panic!("missing clipboard text");
        };
        assert_eq!(content.text.as_deref(), Some(selection));
        assert_eq!(content.png.is_some(), image_expected);
    }
}

#[test]
fn unicode_text_stops_at_its_terminator_and_respects_the_utf8_byte_limit() {
    assert_eq!(decode_unicode_text(&[0, 0, 0xff]), Ok(String::new()));
    assert_eq!(decode_unicode_text(&[0x2d, 0x4e]), Err(ReadError::Invalid));
    assert_eq!(
        decode_unicode_text(&[0x00, 0xd8, 0, 0]),
        Err(ReadError::Invalid)
    );
    let limit = rustterm::rdp::MAX_CLIPBOARD_BYTES;
    let mut bytes = [0x2d, 0x4e].repeat(limit / 3);
    bytes.extend([b'x', 0, 0, 0]);
    assert_eq!(decode_unicode_text(&bytes).unwrap().len(), limit);
    bytes.splice(0..0, [b'x', 0]);
    assert_eq!(decode_unicode_text(&bytes), Err(ReadError::TextTooLarge));
}

#[test]
fn remote_images_are_pasteable_locally_and_never_replace_a_newer_copy() {
    use super::super::{
        content,
        export::{Export, ExportError, Snapshot},
    };

    let _serial = CLIPBOARD_TEST.lock().unwrap();
    let clipboard = Clipboard::new();
    let rgba = [255, 0, 0, 255, 0, 0, 255, 64];
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(&rgba, 1, 2, image::ExtendedColorType::Rgba8)
        .unwrap();
    let image = content::from_png(png.clone()).unwrap();
    clipboard.put(png_format(), &png);
    let stale = Snapshot::capture().unwrap();
    clipboard.put(png_format(), &png); // Even identical bytes are a newer user copy.
    assert!(matches!(Export::begin(stale), Err(ExportError::Changed)));

    let stale = Export::begin(Snapshot::capture().unwrap()).unwrap();
    clipboard.put(png_format(), &png);
    assert_eq!(
        publish(
            &stale,
            super::super::export::prepare_content(&image).unwrap()
        ),
        Err(ExportError::Changed)
    );

    let cancelled = Export::begin(Snapshot::capture().unwrap()).unwrap();
    cancelled.cancel();
    assert_eq!(
        publish(
            &cancelled,
            super::super::export::prepare_content(&image).unwrap()
        ),
        Err(ExportError::Changed)
    );

    let sequence = clipboard_sequence();
    assert!(matches!(
        super::super::export::prepare_content(&rustrdp::ClipboardContent {
            png: Some(b"invalid image".to_vec()),
            ..Default::default()
        }),
        Err(ExportError::Invalid)
    ));
    assert_eq!(clipboard_sequence(), sequence);

    for content in [
        rustrdp::ClipboardContent {
            png: image.png.clone(),
            ..Default::default()
        },
        rustrdp::ClipboardContent {
            dib: image.dib.clone(),
            ..Default::default()
        },
    ] {
        let export = Export::begin(Snapshot::capture().unwrap()).unwrap();
        publish(
            &export,
            super::super::export::prepare_content(&content).unwrap(),
        )
        .unwrap();
        assert!(export.is_current());
        assert!(available(png_format()));
        assert!(available(u32::from(CF_DIBV5)));
        let Some(SelectionData::Content(local)) = read_content(false).unwrap() else {
            panic!("remote image did not reach the Windows clipboard");
        };
        assert_eq!(
            image::load_from_memory(local.png.as_ref().unwrap())
                .unwrap()
                .into_rgba8()
                .as_raw(),
            &rgba
        );
        let ownership = export.cancellation();
        clipboard.put(png_format(), &png);
        assert!(!export.is_current());
        assert!(ownership.is_cancelled());
        assert_eq!(
            publish(
                &export,
                super::super::export::prepare_content(&content).unwrap()
            ),
            Err(ExportError::Changed)
        );
    }

    // Fully rendered data belongs to Windows and remains pasteable after the
    // session's export handle goes away.
    let export = Export::begin(Snapshot::capture().unwrap()).unwrap();
    publish(
        &export,
        super::super::export::prepare_content(&image).unwrap(),
    )
    .unwrap();
    drop(export);
    assert!(matches!(
        read_content(false),
        Ok(Some(SelectionData::Content(_)))
    ));
}

#[test]
fn windows_publishes_remote_terminal_text_only_for_the_original_host_selection() {
    use super::super::export::{Export, ExportError, Snapshot, prepare_content};
    use windows_sys::Win32::System::Ole::CF_UNICODETEXT;

    let _serial = CLIPBOARD_TEST.lock().unwrap();
    let clipboard = Clipboard::new();
    let format = u32::from(CF_UNICODETEXT);
    let newer = "newer host copy";
    let encoded: Vec<_> = newer
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    clipboard.put(format, &encoded);
    let original_sequence = clipboard_sequence();
    let stale = Export::begin(Snapshot::capture_at(Some(original_sequence)).unwrap()).unwrap();
    clipboard.put(format, &encoded);
    let selection = rustrdp::ClipboardContent {
        text: Some("Ubuntu 终端 🌍\r\nline two".into()),
        ..Default::default()
    };
    assert_eq!(
        publish(&stale, prepare_content(&selection).unwrap()),
        Err(ExportError::Changed)
    );
    let Some(SelectionData::Content(retained)) = read_content(false).unwrap() else {
        panic!("expected native Unicode text");
    };
    assert_eq!(retained.text.as_deref(), Some(newer));

    let export = Export::begin(Snapshot::capture().unwrap()).unwrap();
    publish(&export, prepare_content(&selection).unwrap()).unwrap();
    let Some(SelectionData::Content(received)) = read_content(false).unwrap() else {
        panic!("expected native Unicode text from the remote terminal");
    };
    assert_eq!(received, selection);
}
