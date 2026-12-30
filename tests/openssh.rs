//! Run with `bash tests/openssh/run.sh` to start an ephemeral OpenSSH server.
#![cfg(target_os = "linux")]

use rustterm::{
    config::{KnownHosts, Secret, SshConfig},
    session::{Command, SendError, Session, SessionState, SshOptions},
};
use std::{env, os::unix::fs::PermissionsExt, thread, time::Duration};

fn wait_for(session: &Session, ready: impl Fn() -> bool) {
    for _ in 0..500 {
        if ready() {
            return;
        }
        if let SessionState::Failed { message, .. } = session.state() {
            panic!("OpenSSH failed: {message}");
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("OpenSSH timeout, state {:?}", session.state());
}

fn expect_output(session: &Session, expected: &str) {
    wait_for(session, || {
        session.request_snapshot();
        session.snapshot().lines.iter().any(|line| {
            line.cells
                .iter()
                .map(|cell| cell.text.as_str())
                .collect::<String>()
                .contains(expected)
        })
    });
}

#[test]
#[ignore = "requires the isolated OpenSSH fixture in tests/openssh/run.sh"]
fn protected_shells_isolate_input_across_tabs_and_reconnects() {
    let mut config = SshConfig {
        host: "127.0.0.1".into(),
        port: env::var("RUSTTERM_OPENSSH_PORT").unwrap().parse().unwrap(),
        username: "alice".into(),
        production_protection: true,
        shell_integration: true,
        ..SshConfig::default()
    };
    config.auto_forward.enabled = true;
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("known_hosts.toml");
    let mut hosts = KnownHosts::default();
    hosts
        .trust(
            &config.host,
            config.port,
            "ssh-ed25519",
            &env::var("RUSTTERM_OPENSSH_HOST_KEY").unwrap(),
        )
        .unwrap();
    hosts.save(&path).unwrap();
    let password = Secret::new(env::var("RUSTTERM_OPENSSH_PASSWORD").unwrap());
    let connect = || {
        let options = SshOptions::from_config(&config, &password, path.clone());
        let session = Session::spawn_ssh(options, 80, 24, 100).unwrap();
        expect_output(&session, "READY");
        session
    };
    let first = connect();
    let second = connect();
    assert_eq!(
        first.send(Command::Paste("blocked\ninput".into())),
        Err(SendError::PasteReviewRequired)
    );
    first.send(Command::Text("alpha".into())).unwrap();
    first
        .send(Command::Key {
            key: "enter".into(),
            ctrl: false,
            alt: false,
            shift: false,
        })
        .unwrap();
    // Wait for bytes after Enter before disconnecting this session.
    first.send(Command::Text("done".into())).unwrap();
    second.send(Command::Paste("beta".into())).unwrap();
    expect_output(&first, "done");
    expect_output(&second, "beta");
    first.disconnect();
    wait_for(&first, || !first.state().is_running());
    assert!(matches!(first.state(), SessionState::Disconnected { .. }));
    assert!(first.send(Command::Text("stale".into())).is_err());

    let replacement = connect();
    assert_eq!(
        replacement.send(Command::ReviewedPaste {
            run: first.id(),
            text: "stale\n".into(),
        }),
        Err(SendError::PasteReviewRequired)
    );
    replacement.send(Command::Text("gamma".into())).unwrap();
    second.send(Command::Text("-live".into())).unwrap();
    expect_output(&second, "beta-live");
    expect_output(&replacement, "gamma");
    for session in [second, replacement] {
        session.disconnect();
        wait_for(&session, || !session.state().is_running());
    }
}
