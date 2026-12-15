use super::*;
use std::io::Cursor;
use zip::write::SimpleFileOptions;

fn manifest(version: &str, binary: &[u8]) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "version": version, "platform": "windows-x86_64", "variant": "release",
        "binary_sha256": hex::encode(Sha256::digest(binary)),
    }))
    .unwrap()
}

fn payload(version: &str) -> BTreeMap<String, Vec<u8>> {
    let mut files: BTreeMap<String, Vec<u8>> = FILES
        .iter()
        .map(|name| {
            (
                (*name).to_string(),
                format!("{name} {version}").into_bytes(),
            )
        })
        .collect();
    let mut binary = vec![0; 128];
    binary[..2].copy_from_slice(b"MZ");
    binary[60..64].copy_from_slice(&64u32.to_le_bytes());
    binary[64..70].copy_from_slice(b"PE\0\0\x64\x86");
    binary.extend_from_slice(version.as_bytes());
    files.insert(BINARY.into(), binary);
    files.insert(MANIFEST.into(), manifest(version, &files[BINARY]));
    files
}

fn write_payload(directory: &Path, version: &str) {
    fs::create_dir_all(directory).unwrap();
    for (name, bytes) in payload(version) {
        fs::write(directory.join(name), bytes).unwrap();
    }
}

fn release() -> Release {
    let name = "rustterm-99.0.0-windows-x86_64.zip";
    Release {
        version: "99.0.0".into(),
        archive: Asset {
            name: name.into(),
            size: 1,
            browser_download_url: String::new(),
            digest: None,
        },
        checksum: Asset {
            name: format!("{name}.sha256"),
            size: 1,
            browser_download_url: String::new(),
            digest: None,
        },
    }
}

fn zip_bytes(files: Vec<(String, Vec<u8>)>) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in files {
        writer
            .start_file(
                name,
                SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated)
                    .large_file(true),
            )
            .unwrap();
        writer.write_all(&bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn entries() -> Vec<(String, Vec<u8>)> {
    payload("99.0.0")
        .into_iter()
        .map(|(name, bytes)| (format!("rustterm-99.0.0-windows-x86_64/{name}"), bytes))
        .collect()
}

fn unpack_bytes(bytes: Vec<u8>) -> Result<tempfile::TempDir> {
    let temporary = tempfile::tempdir()?;
    let archive = temporary.path().join("download.zip");
    fs::write(&archive, bytes)?;
    unpack(&archive, temporary.path(), &release())?;
    Ok(temporary)
}

#[test]
fn zip_validates_payload_and_rejects_paths_aliases_links_and_corruption() {
    unpack_bytes(zip_bytes(entries())).unwrap();
    for bad in [
        "../escape",
        "rustterm.exe:stream",
        "rustterm.exe.",
        "RUSTTERM.EXE",
        "folder/rustterm.exe",
        "folder\\rustterm.exe",
        "C:rustterm.exe",
    ] {
        let mut files = entries();
        files.push((
            format!("rustterm-99.0.0-windows-x86_64/{bad}"),
            b"bad".to_vec(),
        ));
        assert!(unpack_bytes(zip_bytes(files)).is_err(), "accepted {bad}");
    }
    let mut missing = entries();
    missing.pop();
    assert!(unpack_bytes(zip_bytes(missing)).is_err());
    let mut corrupt = entries();
    corrupt
        .iter_mut()
        .find(|(name, _)| name.ends_with(BINARY))
        .unwrap()
        .1
        .push(0);
    assert!(unpack_bytes(zip_bytes(corrupt)).is_err());
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .add_symlink(
            "rustterm-99.0.0-windows-x86_64/rustterm.exe",
            "outside",
            SimpleFileOptions::default(),
        )
        .unwrap();
    assert!(unpack_bytes(writer.finish().unwrap().into_inner()).is_err());
    // Central directory names must not create aliases for an already seen file.
    let mut duplicate = entries();
    duplicate.push((
        "rustterm-99.0.0-windows-x86_64/XXXXXXXX.exe".into(),
        b"bad".to_vec(),
    ));
    let mut bytes = zip_bytes(duplicate);
    for offset in 0..bytes.len().saturating_sub(12) {
        if &bytes[offset..offset + 12] == b"XXXXXXXX.exe" {
            bytes[offset..offset + 12].copy_from_slice(BINARY.as_bytes());
        }
    }
    assert!(unpack_bytes(bytes).is_err());
}

#[test]
fn portable_installation_rejects_dev_versions_and_modified_executables() {
    let directory = tempfile::tempdir().unwrap();
    write_payload(directory.path(), CURRENT_VERSION);
    validate_installation(directory.path(), CURRENT_VERSION).unwrap();
    assert!(validate_installation(directory.path(), "0.0.0").is_err());
    fs::write(directory.path().join(BINARY), b"modified").unwrap();
    assert!(validate_installation(directory.path(), CURRENT_VERSION).is_err());
    write_payload(directory.path(), CURRENT_VERSION);
    let path = directory.path().join(MANIFEST);
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    value["variant"] = "dev".into();
    fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(validate_installation(directory.path(), CURRENT_VERSION).is_err());
}

#[test]
fn desktop_release_updates_only_when_it_is_the_running_packaged_executable() {
    let desktop = tempfile::tempdir().unwrap();
    let executable = desktop.path().join(BINARY);
    fs::write(&executable, &payload(CURRENT_VERSION)[BINARY]).unwrap();
    let detect =
        |running: Option<&Path>| Installation::at_portable_executable(&executable, running);
    let installation = detect(Some(&executable)).unwrap();
    assert!(installation.is_portable());
    assert_eq!(
        installation.executable(),
        executable.canonicalize().unwrap()
    );
    assert!(detect(None).is_err());
    let other = desktop.path().join("other.exe");
    fs::copy(&executable, &other).unwrap();
    assert!(detect(Some(&other)).is_err());
    let mut changed = payload(CURRENT_VERSION)[BINARY].clone();
    changed.push(0);
    fs::write(&executable, changed).unwrap();
    assert!(installation.validate().is_err());
    assert!(validate_installation(desktop.path(), CURRENT_VERSION).is_err());
}

#[test]
fn desktop_build_info_from_another_application_is_preserved() {
    let desktop = tempfile::tempdir().unwrap();
    let executable = desktop.path().join(BINARY);
    let marker = desktop.path().join(MANIFEST);
    fs::write(&executable, &payload(CURRENT_VERSION)[BINARY]).unwrap();
    let personal = br#"{"project":"other","version":"1"}"#;
    fs::write(&marker, personal).unwrap();
    let installation =
        Installation::at_portable_executable(&executable, Some(&executable)).unwrap();
    assert!(installation.is_portable());
    assert_eq!(fs::read(&marker).unwrap(), personal);

    fs::write(&marker, manifest(CURRENT_VERSION, b"different executable")).unwrap();
    assert!(Installation::at_portable_executable(&executable, Some(&executable)).is_err());
    write_payload(desktop.path(), CURRENT_VERSION);
    fs::write(marker, br#"{}"#).unwrap();
    assert!(Installation::at_portable_executable(&executable, Some(&executable)).is_err());
}

fn prepared() -> (tempfile::TempDir, Prepared) {
    let root = tempfile::tempdir().unwrap();
    let installed = root.path().join("portable folder 中文");
    let package = root.path().join("new");
    write_payload(&installed, CURRENT_VERSION);
    write_payload(&package, "99.0.0");
    let marker = super::installed(&installed, CURRENT_VERSION).unwrap();
    let prepared = prepare(&installed, &package, "99.0.0", marker).unwrap();
    (root, prepared)
}

#[test]
fn standalone_update_replaces_only_the_executable_and_can_be_rolled_back() {
    let root = tempfile::tempdir().unwrap();
    let desktop = root.path().join("Desktop 中文");
    fs::create_dir(&desktop).unwrap();
    let before = &payload(CURRENT_VERSION)[BINARY];
    fs::write(desktop.join(BINARY), before).unwrap();
    fs::write(desktop.join("README.md"), b"personal notes").unwrap();
    fs::create_dir(desktop.join("LICENSE")).unwrap();
    fs::write(desktop.join(MANIFEST), br#"{"project":"unrelated"}"#).unwrap();
    let package = root.path().join("package");
    write_payload(&package, "99.0.0");

    let identity = installed(&desktop, CURRENT_VERSION).unwrap();
    let prepared = prepare(&desktop, &package, "99.0.0", identity).unwrap();
    let stage = prepared.directory.path();
    apply(stage).unwrap();
    assert_eq!(
        fs::read(desktop.join(BINARY)).unwrap(),
        payload("99.0.0")[BINARY]
    );
    rollback(stage, &plan(stage).unwrap()).unwrap();
    assert_eq!(fs::read(desktop.join(BINARY)).unwrap(), *before);
    assert_eq!(
        fs::read(desktop.join("README.md")).unwrap(),
        b"personal notes"
    );
    assert!(desktop.join("LICENSE").is_dir());
    assert_eq!(
        fs::read(desktop.join(MANIFEST)).unwrap(),
        br#"{"project":"unrelated"}"#
    );
}

#[test]
fn transaction_preserves_user_files_and_restores_every_file_after_failure() {
    for failed_at in 0..FILES.len() {
        let (_root, prepared) = prepared();
        let directory = prepared.directory.path();
        let prefix = directory.parent().unwrap();
        fs::write(prefix.join("user-data.txt"), b"keep me").unwrap();
        assert!(
            apply_with(directory, &plan(directory).unwrap(), |index| {
                ensure!(index != failed_at, "simulated locked file");
                Ok(())
            })
            .is_err()
        );
        for (name, bytes) in payload(CURRENT_VERSION) {
            assert_eq!(fs::read(prefix.join(name)).unwrap(), bytes);
        }
        assert_eq!(fs::read(prefix.join("user-data.txt")).unwrap(), b"keep me");
        assert!(!directory.join("applying").exists());
        apply(directory).unwrap();
        for (name, bytes) in payload("99.0.0") {
            assert_eq!(fs::read(prefix.join(name)).unwrap(), bytes);
        }
    }
}

#[test]
fn interrupted_replacement_recovers_and_tampered_staging_never_changes_installation() {
    let (_root, prepared) = prepared();
    let directory = prepared.directory.path();
    let prefix = directory.parent().unwrap();
    fs::write(directory.join("applying"), b"").unwrap();
    fs::copy(directory.join("new/README.md"), prefix.join("README.md")).unwrap();
    apply(directory).unwrap();
    validate_installation(prefix, "99.0.0").unwrap();

    let (_root, prepared) = self::prepared();
    let directory = prepared.directory.path();
    fs::write(directory.join("new/README.md"), b"tampered").unwrap();
    assert!(apply(directory).is_err());
    validate_installation(directory.parent().unwrap(), CURRENT_VERSION).unwrap();
    assert!(!directory.join("applying").exists());
}

#[test]
fn legacy_update_can_finish_only_the_last_manifest_on_a_matching_bundle() {
    let (_root, prepared) = prepared();
    let directory = prepared.directory.path();
    let prefix = directory.parent().unwrap();
    let old = fs::read(prefix.join(MANIFEST)).unwrap();
    assert!(finish_legacy_bundle(directory, "99.0.0").is_err());
    for name in FILES.iter().copied().filter(|name| *name != MANIFEST) {
        fs::copy(directory.join("new").join(name), prefix.join(name)).unwrap();
    }
    fs::write(prefix.join(MANIFEST), b"my desktop file").unwrap();
    assert!(finish_legacy_bundle(directory, "99.0.0").is_err());
    assert_eq!(fs::read(prefix.join(MANIFEST)).unwrap(), b"my desktop file");
    fs::write(prefix.join(MANIFEST), old).unwrap();
    assert!(finish_legacy_bundle(directory, "100.0.0").is_err());
    finish_legacy_bundle(directory, "99.0.0").unwrap();
    validate_installation(prefix, "99.0.0").unwrap();
}

#[test]
fn prepared_update_survives_until_the_last_installation_handle_is_dropped() {
    let root = tempfile::tempdir().unwrap();
    let prefix = root.path().join("installed");
    let package = root.path().join("new");
    write_payload(&prefix, CURRENT_VERSION);
    write_payload(&package, "99.0.0");
    let installation = Installation::at_portable_executable(&prefix.join(BINARY), None).unwrap();
    let other_window = installation.clone();
    installation.prepare_portable(&package, "99.0.0").unwrap();
    drop(installation);
    assert!(lock(&prefix).is_err());
    drop(other_window);
    lock(&prefix).unwrap();
}

#[test]
fn abandoning_preparation_removes_staging_and_releases_the_lock() {
    let (_root, prepared) = prepared();
    let path = prepared.directory.path().to_path_buf();
    let prefix = path.parent().unwrap().to_path_buf();
    assert!(lock(&prefix).is_err());
    drop(prepared);
    assert!(!path.exists());
    lock(&prefix).unwrap();
}

#[cfg(windows)]
#[test]
fn desktop_lock_is_hidden_only_when_created_by_the_updater() {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;

    let desktop = tempfile::tempdir().unwrap();
    let path = desktop.path().join(".rustterm-update.lock");
    let first = lock(desktop.path()).unwrap();
    assert_ne!(
        first.metadata().unwrap().file_attributes() & FILE_ATTRIBUTE_HIDDEN,
        0
    );
    assert!(lock(desktop.path()).is_err());
    drop(first);
    drop(lock(desktop.path()).unwrap());

    fs::remove_file(&path).unwrap();
    fs::write(&path, b"personal file").unwrap();
    let attributes = fs::metadata(&path).unwrap().file_attributes();
    drop(lock(desktop.path()).unwrap());
    assert_eq!(fs::metadata(&path).unwrap().file_attributes(), attributes);
    assert_eq!(fs::read(&path).unwrap(), b"personal file");
}

#[test]
fn archive_crc_errors_are_detected() {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in entries() {
        writer
            .start_file(
                name,
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
        writer.write_all(&bytes).unwrap();
    }
    let mut bytes = writer.finish().unwrap().into_inner();
    let mut archive = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap();
    let body = archive
        .by_name("rustterm-99.0.0-windows-x86_64/LICENSE")
        .unwrap()
        .data_start()
        .unwrap() as usize;
    drop(archive);
    // Change stored data, leaving both the manifest and CRC unchanged.
    bytes[body] ^= 1;
    assert!(unpack_bytes(bytes).is_err());
}

#[cfg(windows)]
#[test]
fn locked_executable_rolls_back_then_allows_retry() {
    use std::os::windows::fs::OpenOptionsExt;
    let (_root, prepared) = prepared();
    let directory = prepared.directory.path();
    let prefix = directory.parent().unwrap();
    // An open executable in another process prevents replacement on Windows.
    let locked = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(prefix.join(BINARY))
        .unwrap();
    assert!(apply(directory).is_err());
    for (name, bytes) in payload(CURRENT_VERSION) {
        assert_eq!(fs::read(prefix.join(name)).unwrap(), bytes);
    }
    drop(locked);
    apply(directory).unwrap();
    validate_installation(prefix, "99.0.0").unwrap();
}

#[cfg(windows)]
#[test]
fn failed_post_install_rollback_remains_recoverable() {
    use std::os::windows::fs::OpenOptionsExt;
    let (_root, prepared) = prepared();
    let directory = prepared.directory.path();
    let prefix = directory.parent().unwrap();
    apply(directory).unwrap();
    let locked = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(prefix.join(BINARY))
        .unwrap();
    assert!(rollback(directory, &plan(directory).unwrap()).is_err());
    assert!(directory.join("applying").exists());
    assert!(!directory.join("complete").exists());
    drop(locked);
    apply(directory).unwrap();
    validate_installation(prefix, "99.0.0").unwrap();
}

#[cfg(windows)]
#[test]
#[ignore = "uses the release ZIP produced by the Windows packaging job"]
fn packaged_helper_updates_on_exit_without_relaunching() -> Result<()> {
    let archive =
        PathBuf::from(std::env::var_os("RUSTTERM_TEST_WINDOWS_ZIP").context("Missing test ZIP")?);
    let mut current = release();
    current.version = CURRENT_VERSION.to_owned();
    current.archive.name = format!("rustterm-{CURRENT_VERSION}-windows-x86_64.zip");
    let root = tempfile::tempdir()?;
    let prefix = unpack(&archive, root.path(), &current)?;
    let desktop = root.path().join("Desktop 中文");
    fs::create_dir(&desktop)?;
    fs::copy(prefix.join(BINARY), desktop.join(BINARY))?;
    fs::write(desktop.join("README.md"), b"my desktop notes")?;
    let next = root.path().join("next");
    // This PE fixture can be installed but cannot be launched. A spurious restart
    // would fail, roll back the transaction and fail the checks below.
    write_payload(&next, "99.0.0");
    for installation in [&desktop, &prefix] {
        run_packaged_helper(installation, &next)?;
    }
    ensure!(fs::read(desktop.join("README.md"))? == b"my desktop notes");
    ensure!(!desktop.join(MANIFEST).exists());
    validate_installation(&prefix, "99.0.0")?;
    Ok(())
}

#[cfg(windows)]
fn run_packaged_helper(prefix: &Path, next: &Path) -> Result<()> {
    use std::{
        process::{Command, Stdio},
        sync::mpsc,
        thread,
    };

    let user_file = prefix.join("my connections.txt");
    fs::write(&user_file, b"keep")?;
    let prepared = prepare(prefix, next, "99.0.0", installed(prefix, CURRENT_VERSION)?)?;
    let stage = prepared.directory.path().to_owned();
    let receipt = super::super::windows::record_handoff(&prepared)?;
    prepared.handoff();

    // Keep the installed image running and locked with an idle credential worker.
    // Its stdin stays open and no credentials or requests are sent to it.
    let mut parent = Command::new(prefix.join(BINARY))
        .arg("--credential-worker")
        .stdin(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut helper = Command::new(stage.join("helper.exe"))
        .arg("--apply-portable-update")
        .arg(&stage)
        .arg(parent.id().to_string())
        .arg("--no-restart")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let (ready, handshake) = mpsc::channel();
    let mut stdout = helper.stdout.take().context("Missing helper stdout")?;
    thread::spawn(move || {
        let mut bytes = [0; 6];
        let _ = ready.send(stdout.read_exact(&mut bytes).map(|()| bytes));
    });
    let result = (|| -> Result<()> {
        ensure!(
            handshake.recv_timeout(Duration::from_secs(30))?? == *b"ready\n",
            "Invalid helper handshake"
        );
        ensure!(parent.try_wait()?.is_none() && !stage.join("applying").exists());
        drop(parent.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(status) = helper.try_wait()? {
                ensure!(status.success(), "Update helper exited with {status}");
                break;
            }
            ensure!(Instant::now() < deadline, "Update helper did not exit");
            thread::sleep(Duration::from_millis(50));
        }
        ensure!(stage.join("complete").is_file());
        ensure!(hash(&prefix.join(BINARY))? == hash(&next.join(BINARY))?);
        ensure!(fs::read(&user_file)? == b"keep");
        Ok(())
    })();
    let _ = helper.kill();
    let _ = helper.wait();
    let _ = parent.kill();
    let _ = parent.wait();
    fs::remove_file(receipt)?;
    result
}
