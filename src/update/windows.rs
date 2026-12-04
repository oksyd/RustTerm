use super::{portable, *};
use std::{
    ffi::OsString,
    fs,
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
};
use windows_sys::Win32::{
    Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{CREATE_NO_WINDOW, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
    UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW},
};

const HELPER: &str = "--apply-portable-update";
const NO_RESTART: &str = "--no-restart";

// Keep authorization outside the portable folder. On a Desktop, similarly named
// folders and their plans may belong to someone else.
fn receipt_path(directory: &Path) -> Result<PathBuf> {
    let digest = Sha256::digest(directory.canonicalize()?.as_os_str().as_encoded_bytes());
    Ok(crate::config::cache_dir()?
        .join("portable-updates")
        .join(format!("{digest:x}")))
}

pub(super) fn record_handoff(prepared: &portable::Prepared) -> Result<PathBuf> {
    let receipt = receipt_path(prepared.directory.path())?;
    let parent = receipt.parent().context("No update cache directory")?;
    fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(&prepared.plan_sha256)?;
    temporary.as_file().sync_all()?;
    temporary.persist(&receipt)?;
    Ok(receipt)
}

fn authorized_plan(directory: &Path, receipt: &Path) -> Result<portable::Plan> {
    let receipt = read_bounded(File::open(receipt)?, 32)?;
    let plan = portable::plan(directory)?;
    let digest = Sha256::digest(serde_json::to_vec(&plan)?);
    ensure!(
        receipt[..] == digest[..],
        "Update authorization does not match the staged plan"
    );
    Ok(plan)
}

pub(super) fn launch(
    prepared: &portable::Prepared,
    restart_args: Option<&[OsString]>,
) -> Result<()> {
    let receipt = record_handoff(prepared)?;
    let directory = prepared.directory.path();
    let result = authorized_plan(directory, &receipt)
        .and_then(|plan| launch_directory(directory, &plan, restart_args));
    if result.is_err() {
        let _ = fs::remove_file(receipt);
    }
    result
}

fn launch_directory(
    directory: &Path,
    plan: &portable::Plan,
    restart_args: Option<&[OsString]>,
) -> Result<()> {
    let directory = directory.canonicalize()?;
    let helper = directory.join("helper.exe");
    ensure!(
        portable::hash(&helper)? == plan.before[portable::BINARY],
        "Update helper checksum failed"
    );
    let log = fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(directory.join("helper.log"))?;
    let mut command = Command::new(&helper);
    command
        .arg(HELPER)
        .arg(&directory)
        .arg(std::process::id().to_string());
    if let Some(args) = restart_args {
        command.arg("--").args(args);
    } else {
        command.arg(NO_RESTART);
    }
    let mut child = command
        .current_dir(directory.parent().context("No installation directory")?)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(log)
        .spawn()
        .context("Could not start the update helper")?;
    let mut stdout = child
        .stdout
        .take()
        .context("Missing update helper handshake")?;
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let mut ready = [0u8; 6];
        let result = stdout.read_exact(&mut ready).map(|()| ready == *b"ready\n");
        let _ = send.send(result);
    });
    if !matches!(receive.recv_timeout(Duration::from_secs(15)), Ok(Ok(true))) {
        let _ = child.kill();
        let _ = child.wait();
        bail!("The update helper could not prepare to restart RustTerm");
    }
    Ok(())
}

fn process_handle(pid: u32) -> Result<OwnedHandle> {
    // SAFETY: request only synchronization access; the returned handle is owned
    // until waiting completes, so PID reuse cannot redirect the wait.
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        return Err(std::io::Error::last_os_error())
            .context("Could not wait for the running RustTerm process");
    }
    // SAFETY: OpenProcess returned a valid handle owned by this function.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn wait_for_exit(handle: &OwnedHandle, timeout: u32) -> Result<()> {
    // SAFETY: the owned process handle remains alive for the entire wait.
    match unsafe { WaitForSingleObject(handle.as_raw_handle(), timeout) } {
        WAIT_OBJECT_0 => Ok(()),
        WAIT_TIMEOUT => bail!("RustTerm did not exit in time; the update was not installed"),
        _ => Err(std::io::Error::last_os_error()).context("Could not wait for RustTerm to exit"),
    }
}

/// Handle the private updater entry before creating a GUI or acquiring profile locks.
pub fn run_update_helper() -> Result<bool> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new(HELPER)) {
        return Ok(false);
    }
    let directory =
        PathBuf::from(args.next().context("Missing update directory")?).canonicalize()?;
    let pid: u32 = args
        .next()
        .context("Missing parent process")?
        .to_str()
        .context("Invalid parent process")?
        .parse()?;
    let restart_args = match args
        .next()
        .and_then(|arg| arg.into_string().ok())
        .as_deref()
    {
        Some("--") => Some(args.collect::<Vec<_>>()),
        Some(NO_RESTART) if args.next().is_none() => None,
        _ => bail!("Invalid update helper arguments"),
    };
    ensure!(
        std::env::current_exe()?.canonicalize()? == directory.join("helper.exe"),
        "Update helper must run from its staging directory"
    );
    let plan = authorized_plan(&directory, &receipt_path(&directory)?)?;
    ensure!(
        portable::hash(&directory.join("helper.exe"))? == plan.before[portable::BINARY],
        "Update helper checksum failed"
    );
    let parent = process_handle(pid)?;
    fs::write(directory.join("helper.pid"), std::process::id().to_string())?;
    std::io::stdout().write_all(b"ready\n")?;
    std::io::stdout().flush()?;
    if let Err(error) = wait_for_exit(&parent, 60_000) {
        show_error(&error);
        return Err(error);
    }
    let prefix = directory.parent().context("No installation directory")?;
    let result = (|| -> Result<()> {
        let _lock = portable::lock(prefix)?;
        portable::apply_with(&directory, &plan, |_| Ok(()))?;
        if let Some(args) = &restart_args
            && let Err(error) = restart(prefix, args)
        {
            portable::rollback(&directory, &plan).context(
                "The new version could not start and rollback failed; backups were preserved",
            )?;
            return Err(error);
        }
        Ok(())
    })();
    if let Err(error) = result {
        eprintln!("{error:#}");
        show_error(&error);
        if let Some(args) = &restart_args
            && plan.verify_files(prefix, &plan.before).is_ok()
        {
            let _ = restart(prefix, args);
        }
        return Err(error);
    }
    Ok(true)
}

fn restart(prefix: &Path, args: &[OsString]) -> Result<()> {
    Command::new(prefix.join(portable::BINARY))
        .args(args)
        .current_dir(prefix)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("Could not start the updated RustTerm")?;
    Ok(())
}

fn show_error(error: &anyhow::Error) {
    let text: Vec<u16> = format!("RustTerm update failed:\n\n{error:#}")
        .replace('\0', "")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let title: Vec<u16> = "RustTerm\0".encode_utf16().collect();
    // SAFETY: both strings are terminated UTF-16 buffers valid through the call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn update_directories() -> Result<Vec<PathBuf>> {
    let executable = std::env::current_exe()?.canonicalize()?;
    if executable
        .file_name()
        .is_none_or(|name| !name.eq_ignore_ascii_case(portable::BINARY))
    {
        return Ok(Vec::new());
    }
    let prefix = executable.parent().context("No executable directory")?;
    Ok(fs::read_dir(prefix)?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let path = entry.path();
            (entry.file_name().to_str()?.starts_with(portable::PREFIX)
                && portable::regular(&path, true).is_ok())
            .then_some(path)
        })
        .collect())
}

fn cleanup_plan(directory: &Path, receipt: &Path) -> Result<portable::Plan> {
    if receipt.try_exists()? {
        return authorized_plan(directory, receipt);
    }
    let prefix = directory.parent().context("No installation directory")?;
    let plan = portable::plan(directory)?;
    let marker = plan
        .after
        .get(portable::MANIFEST)
        .context("Unregistered update")?;
    ensure!(
        plan.version == CURRENT_VERSION
            && portable::validate_installation(prefix, CURRENT_VERSION)? == *marker
            && portable::validate_installation(&directory.join("new"), CURRENT_VERSION)? == *marker,
        "Unknown legacy update"
    );
    // A legacy folder is recognized by its contents. Leave it alone if it
    // contains anything beyond the old helper's transaction files.
    for (folder, allowed) in [
        (
            directory.to_owned(),
            &[
                "backup",
                "new",
                "helper.exe",
                "helper.log",
                "helper.pid",
                "plan.json",
                "applying",
                "complete",
                "replacement",
                "restore",
            ][..],
        ),
        (directory.join("backup"), portable::FILES),
        (directory.join("new"), portable::FILES),
    ] {
        portable::regular(&folder, true)?;
        for entry in fs::read_dir(&folder)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().context("Unknown update path")?;
            ensure!(
                allowed.contains(&name),
                "Unrelated files in update directory"
            );
            portable::regular(
                &entry.path(),
                folder == directory && matches!(name, "new" | "backup"),
            )?;
        }
    }
    Ok(plan)
}

/// Resume an interrupted bundle before loading profile data. A standalone EXE
/// is replaced in one rename, so the running image is already usable.
pub fn recover_interrupted_update() -> Result<bool> {
    for directory in update_directories()? {
        if !directory.join("applying").is_file() || directory.join("complete").exists() {
            continue;
        }
        let prefix = directory.parent().context("No installation directory")?;
        let Ok(receipt) = receipt_path(&directory) else {
            continue;
        };
        if let Ok(plan) = authorized_plan(&directory, &receipt) {
            if plan.before.contains_key(portable::MANIFEST) {
                let _lock = portable::lock(prefix)?;
                let args: Vec<_> = std::env::args_os().skip(1).collect();
                launch_directory(&directory, &plan, Some(&args))?;
                return Ok(true);
            }
        } else if receipt.try_exists().is_ok_and(|exists| !exists)
            && prefix.join(portable::MANIFEST).is_file()
            && let Ok(_lock) = portable::lock(prefix)
        {
            let _ = portable::finish_legacy_bundle(&directory, CURRENT_VERSION);
        }
    }
    Ok(false)
}

/// The helper's executable is locked until it exits. Clean completed staging
/// folders asynchronously, after validating that their transaction was committed.
pub fn cleanup_completed_updates() {
    let Ok(directories) = update_directories() else {
        return;
    };
    if directories.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        for directory in directories {
            let complete = directory.join("complete").is_file();
            if !complete && !directory.join("applying").is_file() {
                continue;
            }
            let Ok(receipt) = receipt_path(&directory) else {
                continue;
            };
            let Ok(plan) = cleanup_plan(&directory, &receipt) else {
                continue;
            };
            let clean = || -> Result<()> {
                let prefix = directory.parent().context("No installation directory")?;
                let _lock = portable::lock(prefix)?;
                let pid: u32 = fs::read_to_string(directory.join("helper.pid"))?.parse()?;
                match process_handle(pid) {
                    Ok(helper) => wait_for_exit(&helper, 0)?,
                    Err(error)
                        if error
                            .downcast_ref::<std::io::Error>()
                            .and_then(|e| e.raw_os_error())
                            == Some(87) => {}
                    Err(error) => return Err(error),
                }
                if plan.verify_files(prefix, &plan.after).is_err() {
                    ensure!(
                        !complete && !plan.before.contains_key(portable::MANIFEST),
                        "Update is not committed"
                    );
                    plan.verify_files(prefix, &plan.before)?;
                }
                fs::remove_dir_all(&directory)?;
                let _ = fs::remove_file(&receipt);
                Ok(())
            };
            for _ in 0..10 {
                std::thread::sleep(Duration::from_millis(500));
                if clean().is_ok() {
                    break;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighboring_standalone_plans_require_the_recorded_handoff_for_recovery_and_cleanup()
    -> Result<()> {
        let desktop = tempfile::tempdir()?;
        let stage = desktop.path().join(format!("{}example", portable::PREFIX));
        let receipt = desktop.path().join("receipt");
        fs::create_dir(&stage)?;
        let mut plan = portable::Plan {
            version: CURRENT_VERSION.to_owned(),
            before: [(portable::BINARY.to_owned(), [1; 32])].into(),
            after: [(portable::BINARY.to_owned(), [2; 32])].into(),
        };
        let encoded = serde_json::to_vec(&plan)?;
        fs::write(stage.join("plan.json"), &encoded)?;
        assert!(authorized_plan(&stage, &receipt).is_err());
        assert!(cleanup_plan(&stage, &receipt).is_err());
        fs::write(&receipt, Sha256::digest(encoded))?;
        assert!(cleanup_plan(&stage, &receipt).is_ok());
        plan.after.insert(portable::BINARY.to_owned(), [3; 32]);
        fs::write(stage.join("plan.json"), serde_json::to_vec(&plan)?)?;
        assert!(authorized_plan(&stage, &receipt).is_err());
        assert!(cleanup_plan(&stage, &receipt).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "child process fixture invoked by parent_wait_observes_exit"]
    fn process_fixture() {
        std::io::stdin().read_exact(&mut [0u8]).unwrap();
    }

    #[test]
    fn parent_wait_observes_exit() {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "update::windows::tests::process_fixture",
                "--ignored",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let handle = process_handle(child.id()).unwrap();
        assert!(wait_for_exit(&handle, 0).is_err());
        child.stdin.take().unwrap().write_all(b"x").unwrap();
        wait_for_exit(&handle, 10_000).unwrap();
        assert!(child.wait().unwrap().success());
    }
}
