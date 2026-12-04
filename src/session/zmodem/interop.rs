use super::*;

fn open(selection: Selection, initial: Vec<u8>) -> (Engine, mpsc::Receiver<Event>) {
    let request = Detector::default().feed(&initial).request.unwrap();
    let (events, receive) = mpsc::channel(32);
    let engine = Engine::start(request, selection, events, CancellationToken::new()).unwrap();
    (engine, receive)
}

const NAMES: [&str; 3] = ["binary.bin", "空 file.txt", "empty"];

fn source_files(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut binary: Vec<u8> = (0..=255).cycle().take(128 * 1024).collect();
    binary.extend_from_slice(b"**\x18B0800000000022d\r\nOO");
    let paths: Vec<_> = NAMES.iter().map(|name| dir.join(name)).collect();
    for (path, bytes) in paths.iter().zip([binary.as_slice(), b"text\r\n", b""]) {
        std::fs::write(path, bytes).unwrap();
    }
    let timestamp = std::time::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    std::fs::File::options()
        .write(true)
        .open(&paths[0])
        .unwrap()
        .set_modified(timestamp)
        .unwrap();
    paths
}

fn assert_contents(source: &std::path::Path, destination: &std::path::Path) {
    for name in NAMES {
        assert_eq!(
            std::fs::read(source.join(name)).unwrap(),
            std::fs::read(destination.join(name)).unwrap(),
            "{name}"
        );
    }
    let mtime = |dir: &std::path::Path| {
        std::fs::metadata(dir.join(NAMES[0]))
            .unwrap()
            .modified()
            .unwrap()
    };
    assert_eq!(
        mtime(source),
        mtime(destination),
        "binary file modification time"
    );
}

#[tokio::test]
async fn zmodem_builtin_engines_transfer_binary_unicode_and_empty_files_without_helpers() {
    native_batch(false).await;
}

#[tokio::test]
async fn zmodem_partial_batch_reports_skipped_names_and_transferred_payload_on_both_ends() {
    native_batch(true).await;
}

#[tokio::test]
async fn zmodem_failed_batch_flushes_confirmed_files_even_when_the_same_round_fails() {
    use super::{
        protocol::{ZRINIT, ZRPOS},
        wire::{Encoding, encode_header},
    };
    let dir = tempfile::tempdir().unwrap();
    let paths = ["one", "two"].map(|name| dir.path().join(name));
    for path in &paths {
        std::fs::write(path, []).unwrap();
    }
    let control = |kind, position| encode_header(kind, position, Encoding::Hex, false);
    let (engine, mut events) = open(Selection::UploadFiles(paths.to_vec()), control(ZRINIT, 0));
    tokio::time::timeout(Duration::from_secs(5), async {
        while !matches!(events.recv().await.unwrap(), Event::Progress(_)) {}
        engine.feed(control(ZRPOS, 0)).await.unwrap();
        while !matches!(events.recv().await.unwrap(), Event::Write(_)) {}
        // Confirm the first empty file, then request an invalid offset in the second.
        engine
            .feed([control(ZRINIT, 0), control(ZRPOS, 1)].concat())
            .await
            .unwrap();
        let mut progress = None;
        loop {
            match events.recv().await.unwrap() {
                Event::Progress(updated) => progress = Some(updated),
                Event::Finished(outcome) => {
                    assert_eq!(outcome.kind, OutcomeKind::Failed);
                    assert_eq!(outcome.files, [paths[0].clone()]);
                    break;
                }
                _ => {}
            }
        }
        let progress = progress.unwrap();
        assert_eq!(progress.files_completed, 1);
        assert_eq!(progress.current_file.as_deref(), Some("two"));
    })
    .await
    .unwrap();
}

async fn native_batch(skip_existing: bool) {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let files = source_files(src.path());
    let total: u64 = files
        .iter()
        .map(|path| path.metadata().unwrap().len())
        .sum();
    let skipped_size = if skip_existing {
        std::fs::write(dest.path().join(NAMES[1]), b"original").unwrap();
        files[1].metadata().unwrap().len()
    } else {
        0
    };
    let (download, mut rx) = open(
        Selection::DownloadDirectory(dest.path().to_owned()),
        b"**\x18B00000000000000\r\n\x11".to_vec(),
    );
    let first = loop {
        if let Event::Write(bytes) = rx.recv().await.unwrap() {
            break bytes;
        }
    };
    let (upload, mut tx) = open(Selection::UploadFiles(files), first);
    let (mut sent, mut saved) = (None, None);
    let mut uploads = Vec::new();
    let mut downloads = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        while sent.is_none() || saved.is_none() {
            tokio::select! {
                Some(event) = tx.recv(), if sent.is_none() => match event {
                    Event::Write(bytes) => download.feed(bytes).await.unwrap(),
                    Event::Progress(progress) => uploads.push(progress),
                    Event::Finished(outcome) => sent = Some(outcome),
                    _ => {}
                },
                Some(event) = rx.recv(), if saved.is_none() => match event {
                    Event::Write(bytes) => upload.feed(bytes).await.unwrap(),
                    Event::Progress(progress) => downloads.push(progress),
                    Event::Finished(outcome) => saved = Some(outcome),
                    _ => {}
                }
            }
        }
    })
    .await
    .unwrap();
    let skipped = usize::from(skip_existing);
    for outcome in [sent.unwrap(), saved.unwrap()] {
        assert_eq!(outcome.files.len(), NAMES.len() - skipped);
        if skip_existing {
            assert_eq!(
                outcome.kind,
                OutcomeKind::CompletedWithSkips,
                "{}",
                outcome.message
            );
            assert_eq!(outcome.skipped_files, [NAMES[1]]);
        } else {
            assert_eq!(outcome.kind, OutcomeKind::Completed, "{}", outcome.message);
            assert!(outcome.skipped_files.is_empty());
        }
    }
    assert_eq!(
        uploads.first().unwrap().current_file.as_deref(),
        Some(NAMES[0])
    );
    assert!(uploads.iter().all(|p| p.total_files == Some(NAMES.len())));
    assert!(
        downloads
            .iter()
            .all(|p| p.total_bytes.is_none() && p.total_files.is_none())
    );
    assert_eq!(
        uploads.last().unwrap().total_bytes,
        Some(total - skipped_size)
    );
    for progress in [uploads.last().unwrap(), downloads.last().unwrap()] {
        assert_eq!(progress.current_file.as_deref(), Some(NAMES[2]));
        assert_eq!(progress.files_completed, NAMES.len() - skipped);
        assert_eq!(progress.files_skipped, skipped);
        assert_eq!(progress.bytes_transferred, total - skipped_size);
    }
    if skip_existing {
        assert_eq!(
            std::fs::read(dest.path().join(NAMES[1])).unwrap(),
            b"original"
        );
    } else {
        assert_contents(src.path(), dest.path());
    }
}

#[cfg(target_os = "linux")]
mod lrzsz {
    use super::*;
    use std::process::Stdio;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Scenario {
        Transfer,
        Retransmit,
        ExistingFile,
        Cancel,
    }

    // These bytes occur in the binary fixture and pass through ZDLE escaping unchanged.
    fn corrupt_one_payload(bytes: &mut [u8], damaged: &mut bool) {
        if !*damaged && let Some(at) = bytes.windows(4).position(|part| part == b"WXYZ") {
            bytes[at] ^= 1;
            *damaged = true;
        }
    }

    async fn interoperability(direction: Direction, escape: bool, scenario: Scenario) {
        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let paths = source_files(source.path());
        if scenario == Scenario::ExistingFile {
            std::fs::write(destination.path().join(NAMES[1]), b"original").unwrap();
        }
        let (program, directory, selection) = match direction {
            Direction::Download => (
                "sz",
                source.path(),
                Selection::DownloadDirectory(destination.path().to_owned()),
            ),
            Direction::Upload => ("rz", destination.path(), Selection::UploadFiles(paths)),
        };
        let bin = std::env::var_os("RUSTTERM_TEST_LRZSZ_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/usr/bin"));
        let mut remote = tokio::process::Command::new(bin.join(program));
        remote.args(["--binary", "--protect"]);
        if escape {
            remote.arg("--escape");
        }
        if direction == Direction::Download {
            remote.arg("--").args(NAMES);
        }
        let mut remote = remote
            .current_dir(directory)
            .env_clear()
            .env("LC_ALL", "C")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (mut input, mut output) = (remote.stdin.take().unwrap(), remote.stdout.take().unwrap());
        let mut detector = Detector::default();
        let mut buf = [0; 8192];
        let request = loop {
            let count = tokio::time::timeout(Duration::from_secs(3), output.read(&mut buf))
                .await
                .unwrap()
                .unwrap();
            assert_ne!(count, 0);
            if let Some(request) = detector.feed(&buf[..count]).request {
                break request;
            }
        };
        assert_eq!(request.direction, direction);
        let (events, mut receive) = mpsc::channel(32);
        let engine = Engine::start(request, selection, events, CancellationToken::new()).unwrap();
        let mut at_eof = false;
        let mut cancelled = false;
        let mut damaged = false;
        let mut terminal = Vec::new();
        let outcome = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                tokio::select! {
                    Some(event) = receive.recv() => match event {
                        Event::Write(mut bytes) => {
                            if scenario == Scenario::Retransmit && direction == Direction::Upload {
                                corrupt_one_payload(&mut bytes, &mut damaged);
                            }
                            input.write_all(&bytes).await.unwrap();
                            if scenario == Scenario::Cancel && !cancelled {
                                cancelled = true;
                                engine.cancel();
                            }
                        }
                        Event::Terminal(tail) => terminal.extend(tail),
                        Event::Progress(_) => {}
                        Event::Finished(outcome) => break outcome,
                    },
                    read = output.read(&mut buf), if !at_eof => {
                        let count = read.unwrap();
                        if count == 0 { at_eof = true; continue; }
                        if cancelled { continue; }
                        let mut bytes = buf[..count].to_vec();
                        if scenario == Scenario::Retransmit && direction == Direction::Download {
                            corrupt_one_payload(&mut bytes, &mut damaged);
                        }
                        if let Err(error) = engine.feed(bytes).await {
                            assert!(error.terminal, "{}",error.message);
                            terminal.extend(error.bytes);
                        }
                    }
                }
            }
        })
        .await
        .unwrap();
        if scenario == Scenario::Cancel {
            assert_eq!(outcome.kind, OutcomeKind::Cancelled);
            assert!(outcome.files.is_empty());
            // Keep stdin open: the CAN sequence alone must stop the peer.
            let status = tokio::time::timeout(Duration::from_secs(8), remote.wait())
                .await
                .unwrap()
                .unwrap();
            assert!(!status.success());
            assert_eq!(std::fs::read_dir(destination.path()).unwrap().count(), 0);
            return;
        }
        assert!(
            terminal.is_empty(),
            "protocol bytes escaped to the terminal"
        );
        drop(input);
        let status = tokio::time::timeout(Duration::from_secs(3), remote.wait())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(damaged, scenario == Scenario::Retransmit);
        if scenario == Scenario::ExistingFile {
            assert_eq!(outcome.kind, OutcomeKind::CompletedWithSkips);
            assert_eq!(outcome.files.len(), NAMES.len() - 1, "{}", outcome.message);
            assert_eq!(
                std::fs::read(destination.path().join(NAMES[1])).unwrap(),
                b"original"
            );
            for name in [NAMES[0], NAMES[2]] {
                assert_eq!(
                    std::fs::read(source.path().join(name)).unwrap(),
                    std::fs::read(destination.path().join(name)).unwrap()
                );
            }
        } else {
            assert_eq!(outcome.kind, OutcomeKind::Completed, "{}", outcome.message);
            assert!(status.success());
            assert_eq!(outcome.files.len(), NAMES.len());
            assert_contents(source.path(), destination.path());
        }
    }

    #[tokio::test]
    #[ignore = "requires real lrzsz as the remote peer"]
    async fn zmodem_lrzsz_download_interoperability() {
        for escape in [false, true] {
            interoperability(Direction::Download, escape, Scenario::Transfer).await;
        }
    }

    #[tokio::test]
    #[ignore = "requires real lrzsz as the remote peer"]
    async fn zmodem_lrzsz_upload_interoperability() {
        for escape in [false, true] {
            interoperability(Direction::Upload, escape, Scenario::Transfer).await;
        }
    }
    #[tokio::test]
    #[ignore = "requires real lrzsz as the remote peer"]
    async fn zmodem_lrzsz_recovers_the_original_file_after_a_checksum_error() {
        for direction in [Direction::Download, Direction::Upload] {
            interoperability(direction, true, Scenario::Retransmit).await;
        }
    }

    #[tokio::test]
    #[ignore = "requires real lrzsz as the remote peer"]
    async fn zmodem_lrzsz_skips_existing_files_and_finishes_remaining_batch() {
        for direction in [Direction::Download, Direction::Upload] {
            interoperability(direction, true, Scenario::ExistingFile).await;
        }
    }

    #[tokio::test]
    #[ignore = "requires real lrzsz as the remote peer"]
    async fn zmodem_lrzsz_local_cancel_releases_receiver_and_sender() {
        for direction in [Direction::Download, Direction::Upload] {
            interoperability(direction, true, Scenario::Cancel).await;
        }
    }
}
