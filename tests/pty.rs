//! These tests execute real PTYs rather than mocking a byte stream.
#![cfg(unix)]

#[path = "pty/shell_interaction.rs"]
mod shell_interaction;

use rustterm::session::{Command, LocalOptions, SendError, Session, SessionState};
use std::{
    thread,
    time::{Duration, Instant},
};

fn spawn(script: &str) -> Session {
    Session::spawn_local(
        LocalOptions {
            shell: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            ..Default::default()
        },
        80,
        24,
        100,
    )
    .expect("create session")
}

#[track_caller]
fn wait_until(mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for PTY");
        thread::sleep(Duration::from_millis(10));
    }
}

fn snapshot_text(session: &Session) -> String {
    session
        .snapshot()
        .lines
        .iter()
        .map(|line| {
            line.cells
                .iter()
                .map(|cell| cell.text.as_str())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn fresh_text(session: &Session) -> String {
    let count = session.snapshot_count();
    wait_until(|| session.request_snapshot());
    wait_until(|| session.snapshot_count() > count);
    snapshot_text(session)
}

#[test]
fn real_shell_round_trip_and_exit_preserves_tail() {
    let session = spawn(
        "printf 'READY\\n'; IFS= read -r line; printf 'reply:%s\\ntail-marker\\n' \"$line\"; exit 7",
    );
    wait_until(|| session.state() == SessionState::Connected);
    session.send(Command::Input(b"hello\r".to_vec())).unwrap();
    wait_until(|| {
        matches!(
            session.state(),
            SessionState::Disconnected { exit_code: Some(7) }
        )
    });
    let text = fresh_text(&session);
    assert!(text.contains("reply:hello"), "{text}");
    assert!(text.contains("tail-marker"), "{text}");
}

#[test]
fn resize_reaches_child() {
    let session = spawn("IFS= read -r line; stty size; exit 0");
    wait_until(|| session.state() == SessionState::Connected);
    session
        .send(Command::Resize {
            columns: 111,
            rows: 31,
        })
        .unwrap();
    session.send(Command::Input(b"\r".to_vec())).unwrap();
    wait_until(|| matches!(session.state(), SessionState::Disconnected { .. }));
    let text = fresh_text(&session);
    assert!(text.contains("31 111"), "{text}");
    assert_eq!(session.snapshot().columns, 111);
    assert_eq!(session.snapshot().rows, 31);
}

#[test]
fn protocol_response_round_trip() {
    let session = spawn(
        "stty -echo -icanon min 1 time 0; printf '\\033[6n'; reply=$(dd bs=1 count=6 2>/dev/null | od -An -tx1); printf 'response:%s\\n' \"$reply\"",
    );
    wait_until(|| matches!(session.state(), SessionState::Disconnected { .. }));
    let text = fresh_text(&session);
    assert!(
        text.contains("1b 5b 31 3b 31 52"),
        "DSR response missing: {text}"
    );
}

#[test]
fn close_is_nonblocking_and_reaps_child() {
    let session = spawn("trap '' HUP; printf 'PID=%s\\n' \"$$\"; while :; do sleep 1; done");
    wait_until(|| session.state() == SessionState::Connected);
    let mut pid = None;
    wait_until(|| {
        let text = fresh_text(&session);
        pid = text.lines().find_map(|line| {
            line.trim()
                .strip_prefix("PID=")
                .and_then(|value| value.trim().parse::<i32>().ok())
        });
        pid.is_some()
    });
    let start = Instant::now();
    session.close();
    assert!(start.elapsed() < Duration::from_millis(100));
    wait_until(|| matches!(session.state(), SessionState::Disconnected { .. }));
    // SAFETY: signal 0 only tests existence; it sends no signal. The direct
    // child must be reaped before the actor publishes Disconnected.
    assert_eq!(unsafe { libc::kill(pid.unwrap(), 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
    assert_eq!(
        session.send(Command::Input(vec![1])),
        Err(SendError::Closed)
    );
}

#[test]
fn hidden_session_does_not_generate_snapshots() {
    let session =
        spawn("i=0; while [ \"$i\" -lt 300 ]; do printf 'line %s\\n' \"$i\"; i=$((i+1)); done");
    let initial = session.snapshot_count();
    wait_until(|| matches!(session.state(), SessionState::Disconnected { .. }));
    assert!(session.revision() > 2);
    assert_eq!(
        session.snapshot_count(),
        initial,
        "hidden output generated views"
    );
    let text = fresh_text(&session);
    assert!(text.contains("line 299"), "{text}");
    assert!(session.snapshot().history_size <= 100);
}

#[test]
fn invalid_executable_is_reported_without_blocking_caller() {
    let session = Session::spawn_local(
        LocalOptions {
            shell: "/does-not-exist/rustterm-shell".into(),
            ..Default::default()
        },
        80,
        24,
        100,
    )
    .unwrap();
    wait_until(|| matches!(session.state(), SessionState::Failed { .. }));
}

#[test]
fn admission_rejects_oversized_input_and_invalid_dimensions() {
    let session = spawn("IFS= read -r line");
    wait_until(|| session.state() == SessionState::Connected);
    assert_eq!(
        session.send(Command::Input(vec![0; 65537])),
        Err(SendError::TooLarge)
    );
    assert_eq!(
        session.send(Command::Resize {
            columns: 0,
            rows: 24
        }),
        Err(SendError::InvalidSize)
    );
    session.close();
    wait_until(|| matches!(session.state(), SessionState::Disconnected { .. }));
}

#[test]
fn cancellation_interrupts_backpressured_input() {
    let session = spawn("stty -echo -icanon; printf 'READY\\n'; exec sleep 60");
    wait_until(|| session.state() == SessionState::Connected);
    wait_until(|| fresh_text(&session).contains("READY"));
    let mut accepted = 0;
    for _ in 0..100 {
        match session.send(Command::Input(vec![b'x'; 65536])) {
            Ok(()) => accepted += 1,
            Err(SendError::Busy) => break,
            result => panic!("unexpected admission result: {result:?}"),
        }
    }
    assert!(accepted > 0);
    thread::sleep(Duration::from_millis(50));
    let start = Instant::now();
    session.close();
    assert!(start.elapsed() < Duration::from_millis(100));
    wait_until(|| match session.state() {
        SessionState::Disconnected { .. } => true,
        SessionState::Failed { kind, message } => {
            panic!("cancellation failed: {kind:?}: {message}")
        }
        _ => false,
    });
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "cancellation waited for I/O timeout"
    );
}

#[test]
fn four_sessions_keep_independent_grids_and_exit_statuses() {
    let sessions: Vec<_> = (0..4).map(|index| spawn(&format!(
        "i=0; while [ \"$i\" -lt 1000 ]; do printf 'pane{index}:%s\\n' \"$i\"; i=$((i+1)); done; exit {index}"
    ))).collect();
    for (index, session) in sessions.iter().enumerate() {
        wait_until(|| {
            session.state()
                == SessionState::Disconnected {
                    exit_code: Some(index as u32),
                }
        });
        assert_eq!(session.snapshot_count(), 1);
        let text = fresh_text(session);
        assert!(text.contains(&format!("pane{index}:999")), "{text}");
        for other in 0..4 {
            if other != index {
                assert!(!text.contains(&format!("pane{other}:")));
            }
        }
    }
}

#[test]
fn close_during_startup_still_reaps_created_process() {
    let session = spawn("exec sleep 60");
    session.close();
    wait_until(|| matches!(session.state(), SessionState::Disconnected { .. }));
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires real lrzsz as the remote peer"]
fn zmodem_lrzsz_returns_the_pty_to_the_shell_after_a_transfer_and_cancel() {
    use rustterm::session::{ZmodemDirection, ZmodemPhase, ZmodemSelection};
    let bin = std::env::var_os("RUSTTERM_TEST_LRZSZ_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "/usr/bin".into());
    let remote = tempfile::tempdir().unwrap();
    let local = tempfile::tempdir().unwrap();
    let payload: Vec<u8> = (0..=255).cycle().take(32 * 1024).collect();
    std::fs::write(remote.path().join("example.bin"), &payload).unwrap();
    std::fs::write(remote.path().join("second.txt"), b"second").unwrap();
    // Run the same interactive shell on both sides of each protocol boundary.
    let script = r#"cd "$1" || exit 1
export LC_ALL=C
"$2/sz" -- example.bin || exit 2
printf 'ready-one\n'
IFS= read -r first
printf 'one=<%s>\n' "$first"
"$2/sz" -- example.bin second.txt
printf 'ready-mixed\n'
IFS= read -r _
"$2/rz" || exit 3
printf 'uploaded> '
IFS= read -r uploaded
printf 'upload-input=<%s>\n' "$uploaded"
"$2/rz"
printf 'cancelled> '
IFS= read -r second
printf 'two=<%s>\n' "$second"
printf 'quiet upload: '
"$2/rz" -q -y || exit 4
printf 'done\n'
"#;
    let session = Session::spawn_local(
        LocalOptions {
            shell: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                script.into(),
                "sh".into(),
                remote.path().to_string_lossy().into_owned(),
                bin.to_string_lossy().into_owned(),
            ],
            ..Default::default()
        },
        80,
        24,
        100,
    )
    .unwrap();
    let wait_phase = |phase, previous| {
        // The protocol retries a missed handshake after ten seconds.
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let status = session.zmodem_status();
            if let Some(s) = &status
                && s.phase == phase
                && previous != Some(s.id)
            {
                break s.id;
            }
            assert!(
                Instant::now() < deadline,
                "expected {phase:?} after {previous:?}, got {status:?}, session {:?}\n{}",
                session.state(),
                fresh_text(&session)
            );
            thread::sleep(Duration::from_millis(10));
        }
    };
    let id = wait_phase(ZmodemPhase::Waiting, None);
    session
        .accept_zmodem(
            id,
            ZmodemSelection::DownloadDirectory(local.path().to_owned()),
        )
        .unwrap();
    wait_phase(ZmodemPhase::Completed, None);
    let completed = session.zmodem_status().unwrap().progress;
    assert_eq!(completed.direction, ZmodemDirection::Download);
    assert_eq!(completed.files_completed, 1);
    assert_eq!(completed.bytes_transferred, payload.len() as u64);
    wait_until(|| fresh_text(&session).contains("ready-one"));
    assert_eq!(
        std::fs::read(local.path().join("example.bin")).unwrap(),
        payload
    );
    session
        .send(Command::Input(b"first command\r".to_vec()))
        .unwrap();
    let mixed = wait_phase(ZmodemPhase::Waiting, Some(id));
    session
        .accept_zmodem(
            mixed,
            ZmodemSelection::DownloadDirectory(local.path().to_owned()),
        )
        .unwrap();
    wait_phase(ZmodemPhase::CompletedWithSkips, Some(id));
    let partial = session.zmodem_status().unwrap();
    assert_eq!(partial.progress.files_completed, 1);
    assert_eq!(partial.progress.files_skipped, 1);
    assert_eq!(partial.progress.bytes_transferred, 6);
    assert_eq!(partial.files, [local.path().join("second.txt")]);
    assert_eq!(partial.skipped_files, ["example.bin"]);
    session.dismiss_zmodem(mixed);
    assert!(session.zmodem_status().is_none());
    wait_until(|| fresh_text(&session).contains("ready-mixed"));
    session.send(Command::Input(b"\r".to_vec())).unwrap();
    let upload = wait_phase(ZmodemPhase::Waiting, Some(mixed));
    let source = local.path().join("upload.bin");
    std::fs::write(&source, &payload).unwrap();
    session
        .accept_zmodem(upload, ZmodemSelection::UploadFiles(vec![source.clone()]))
        .unwrap();
    wait_phase(ZmodemPhase::Completed, Some(mixed));
    wait_until(|| fresh_text(&session).contains("uploaded>"));
    assert_eq!(
        std::fs::read(remote.path().join("upload.bin")).unwrap(),
        payload
    );
    session
        .send(Command::Input(b"after upload\r".to_vec()))
        .unwrap();
    let next = wait_phase(ZmodemPhase::Waiting, Some(upload));
    session.cancel_zmodem(next).unwrap();
    wait_phase(ZmodemPhase::Cancelled, Some(upload));
    wait_until(|| fresh_text(&session).contains("cancelled>"));
    session
        .send(Command::Input(b"second command\r".to_vec()))
        .unwrap();
    let quiet = wait_phase(ZmodemPhase::Waiting, Some(next));
    session
        .accept_zmodem(quiet, ZmodemSelection::UploadFiles(vec![source]))
        .unwrap();
    assert_eq!(wait_phase(ZmodemPhase::Completed, Some(next)), quiet);
    wait_until(|| {
        matches!(
            session.state(),
            SessionState::Disconnected { exit_code: Some(0) }
        )
    });
    let screen = fresh_text(&session);
    assert!(screen.contains("one=<first command>"), "{screen}");
    assert!(screen.contains("two=<second command>"), "{screen}");
    assert!(screen.contains("upload-input=<after upload>"), "{screen}");
    assert!(screen.contains("quiet upload: done"), "{screen}");
    let rows: Vec<_> = screen.lines().map(str::trim_end).collect();
    for prompt in ["uploaded> after upload", "cancelled> second command"] {
        assert!(
            rows.windows(2)
                .any(|pair| pair == ["rz waiting to receive.", prompt]),
            "{screen}"
        );
    }
}
