use super::*;
use crate::config::{Profile, SshConfig};

fn device(root: &std::path::Path, password: &str) -> (AppPaths, AppConfig) {
    let paths = AppPaths::discover(Some(root.into())).unwrap();
    let mut config = AppConfig::default();
    config.app_lock.password_hash = Some(app_lock::create(password).unwrap());
    paths.save_config(&config).unwrap();
    (paths, config)
}

fn repository(path: &std::path::Path) -> Preferences {
    assert!(
        std::process::Command::new("git")
            .args(["init", "--quiet", "--bare"])
            .arg(path)
            .status()
            .unwrap()
            .success()
    );
    Preferences {
        repository: path.to_str().unwrap().to_owned(),
        ..Default::default()
    }
}

fn run(session: &Session, paths: &AppPaths, config: &AppConfig, side: Option<Side>) -> AppConfig {
    let Preparation::Ready(plan) = session.prepare(paths, config, side).unwrap() else {
        panic!("unexpected conflict")
    };
    session.apply(paths, *plan, config).unwrap()
}
#[test]
fn new_device_restores_and_conflicting_edits_require_a_choice() {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("repository");
    let prefs = repository(&repo);
    let backup_password = crypto::recovery(&[7; 32]);
    let a_password = backup_password.as_str();
    let b_password = "second device password";
    let (a, mut first) = device(&root.path().join("one"), a_password);
    let (b, second) = device(&root.path().join("two"), b_password);
    let profile = Profile::ssh(
        "Private server",
        SshConfig {
            host: "private.example".into(),
            username: "operator".into(),
            ..Default::default()
        },
    );
    let id = profile.id;
    first.profiles.push(profile);
    a.save_config(&first).unwrap();
    let source = Session::connect(&a, prefs.clone(), a_password, "").unwrap();
    run(&source, &a, &first, None);
    let tip = prefs.repo(&a).unwrap().fetch().unwrap().unwrap();
    run(&source, &a, &first, None);
    assert_eq!(
        prefs.repo(&a).unwrap().fetch().unwrap().as_deref(),
        Some(tip.as_str())
    );
    let files = prefs.repo(&a).unwrap().read(&tip).unwrap();
    assert!(files.wrapped.starts_with(b"age-encryption.org/v1"));
    assert!(!files.snapshot.windows(15).any(|w| w == b"private.example"));
    let rejected = Session::connect(&b, prefs.clone(), b_password, "wrong sync password");
    assert!(
        matches!(rejected, Err(err) if matches!(err.downcast_ref(), Some(PasswordError::Backup)))
    );
    assert!(Preferences::load(&b).unwrap().is_none());
    Session::connect(&b, prefs.clone(), b_password, a_password).unwrap();
    Preferences::disconnect(&b).unwrap();
    let replica = Session::connect(&b, prefs.clone(), b_password, &source.recovery_key()).unwrap();
    let mut second = run(&replica, &b, &second, None);
    assert!(
        second
            .profiles
            .iter()
            .any(|p| p.id == id && p.name == "Private server")
    );
    assert!(
        app_lock::verify(
            b_password,
            second.app_lock.password_hash.as_deref().unwrap()
        )
        .unwrap()
    );
    first.profiles.iter_mut().find(|p| p.id == id).unwrap().name = "From A".into();
    a.save_config(&first).unwrap();
    run(&source, &a, &first, None);
    second
        .profiles
        .iter_mut()
        .find(|p| p.id == id)
        .unwrap()
        .name = "From B".into();
    b.save_config(&second).unwrap();
    let Preparation::Conflict(fields) = replica.prepare(&b, &second, None).unwrap() else {
        panic!("expected conflict")
    };
    assert!(
        fields
            .iter()
            .any(|field| field.contains("From A") && field.contains("From B"))
    );
    first.profiles.iter_mut().find(|p| p.id == id).unwrap().name = "A newer edit".into();
    a.save_config(&first).unwrap();
    run(&source, &a, &first, None);
    let Preparation::Conflict(revised) = replica.prepare(&b, &second, Some(Side::Local)).unwrap()
    else {
        panic!("the choice applied to an obsolete remote revision")
    };
    assert!(revised.iter().any(|field| field.contains("A newer edit")));
    let resolved = run(&replica, &b, &second, Some(Side::Local));
    assert_eq!(
        resolved.profiles.iter().find(|p| p.id == id).unwrap().name,
        "From B"
    );
    assert_eq!(
        run(&source, &a, &first, None)
            .profiles
            .iter()
            .find(|p| p.id == id)
            .unwrap()
            .name,
        "From B"
    );
    std::fs::rename(&repo, root.path().join("offline")).unwrap();
    assert!(Session::unlock(&b, b_password).unwrap().is_some());
    assert!(Session::unlock(&b, a_password).is_err());
    assert!(replica.prepare(&b, &resolved, None).is_err());
    Preferences::disconnect(&b).unwrap();
    assert!(Preferences::load(&b).unwrap().is_none());
    assert!(b.load_config().unwrap().profiles.iter().any(|p| p.id == id));
}

#[test]
fn concurrent_first_setup_cannot_replace_the_successful_devices_backup_password() {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("remote.git");
    let prefs = repository(&repo);
    let (a, first) = device(&root.path().join("a"), "old device password");
    let (b, second) = device(&root.path().join("b"), "new device password");
    let winner = Session::connect(&a, prefs.clone(), "old device password", "").unwrap();
    let pending = Session::connect(&b, prefs.clone(), "new device password", "").unwrap();
    run(&winner, &a, &first, None);
    assert!(pending.prepare(&b, &second, None).is_err());
    let rebound = Session::connect(
        &b,
        prefs.clone(),
        "new device password",
        "old device password",
    )
    .unwrap();
    run(&rebound, &b, &second, None);
    let remote = prefs.repo(&b).unwrap();
    let files = remote.read(&remote.fetch().unwrap().unwrap()).unwrap();
    let key = crypto::unwrap_key(&files.wrapped, "old device password").unwrap();
    decode(&key, &files.snapshot).unwrap();
}

#[test]
fn password_rewrap_survives_failed_config_save_and_publishes_after_offline_rotation() {
    let root = tempfile::tempdir().unwrap();
    let remote = root.path().join("remote.git");
    let offline = root.path().join("offline.git");
    let prefs = repository(&remote);
    let old = "original lock password";
    let new = "replacement lock password";
    let (paths, mut config) = device(&root.path().join("source"), old);
    let profile = Profile::ssh(
        "Saved server",
        SshConfig {
            host: "server.example".into(),
            username: "operator".into(),
            ..Default::default()
        },
    );
    let profile_id = profile.id;
    config.profiles.push(profile);
    paths.save_config(&config).unwrap();
    let source = Session::connect(&paths, prefs.clone(), old, "").unwrap();
    let recovery = source.recovery_key();
    run(&source, &paths, &config, None);
    let initial_tip = prefs.repo(&paths).unwrap().fetch().unwrap().unwrap();
    std::fs::rename(&remote, &offline).unwrap();

    source.rewrap(&paths, new).unwrap();
    let mut changed = config.clone();
    changed.app_lock.password_hash = Some(app_lock::create(new).unwrap());
    let state_file = paths.config.join("config.toml");
    let original = std::fs::read(&state_file).unwrap();
    std::fs::remove_file(&state_file).unwrap();
    std::fs::create_dir(&state_file).unwrap();
    assert!(!paths.save_config(&changed).unwrap_err().was_committed());
    std::fs::remove_dir(&state_file).unwrap();
    crate::config::storage::write_atomic(&state_file, &original).unwrap();
    drop(source);

    assert!(Session::unlock(&paths, new).is_err());
    let restored = Session::unlock(&paths, old).unwrap().unwrap();
    assert!(restored.recovery_key().as_str() == recovery.as_str());
    std::fs::rename(&offline, &remote).unwrap();
    run(&restored, &paths, &config, None);
    assert_eq!(
        prefs.repo(&paths).unwrap().fetch().unwrap().unwrap(),
        initial_tip
    );

    std::fs::rename(&remote, &offline).unwrap();
    paths.save_config(&changed).unwrap();
    restored.rewrap(&paths, new).unwrap();
    drop(restored);
    assert!(Session::unlock(&paths, old).is_err());
    let rotated = Session::unlock(&paths, new).unwrap().unwrap();
    assert!(rotated.recovery_key().as_str() == recovery.as_str());
    assert!(rotated.prepare(&paths, &changed, None).is_err());
    std::fs::rename(&offline, &remote).unwrap();
    run(&rotated, &paths, &changed, None);

    let local = "fresh machine password";
    for (name, remote_secret) in [("by-password", new), ("by-recovery", recovery.as_str())] {
        let (device, initial) = device(&root.path().join(name), local);
        assert!(Session::connect(&device, prefs.clone(), local, old).is_err());
        let replica = Session::connect(&device, prefs.clone(), local, remote_secret).unwrap();
        assert!(replica.recovery_key().as_str() == recovery.as_str());
        let synced = run(&replica, &device, &initial, None);
        assert!(
            synced
                .profiles
                .iter()
                .any(|p| p.id == profile_id && p.name == "Saved server")
        );
    }
}
