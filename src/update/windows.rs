use super::{
    portable,
    portable::recovery::{authorized_plan, receipt_path, record_handoff},
    *,
};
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

pub(super) fn launch(
    prepared: &portable::Prepared,
    restart_args: Option<&[OsString]>,
) -> Result<()> {
    let receipt = record_handoff(prepared)?;
    let directory = prepared.directory.path();
    let result = authorized_plan(directory, &receipt)
        .and_then(|plan| launch_directory(&prepared.store, directory, &plan, restart_args));
    if result.is_err() {
        let _ = fs::remove_file(receipt);
    }
    result
}

fn launch_directory(
    store: &portable::Store,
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
    // A legacy transaction includes the previous version's helper and CLI.
    if !store.is_legacy(&directory) {
        store.check_stage(&directory)?;
        command.arg("--target").arg(&store.prefix);
    }
    if let Some(args) = restart_args {
        command.arg("--").args(args);
    } else {
        command.arg(NO_RESTART);
    }
    let mut child = command
        .current_dir(&store.prefix)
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
    ensure!(
        args.next().as_deref() == Some(std::ffi::OsStr::new("--target")),
        "Missing portable installation target"
    );
    let target = PathBuf::from(args.next().context("Missing installation directory")?);
    ensure!(
        target.is_absolute(),
        "Expected an absolute installation directory"
    );
    let store = portable::Store::discover(&target)?;
    store.check_stage(&directory)?;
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
    let plan = authorized_plan(&directory, &receipt_path(&store, &directory)?)?;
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
    let prefix = &store.prefix;
    let result = (|| -> Result<()> {
        let _lock = store.lock()?;
        portable::apply_with(&store, &directory, &plan, |_| Ok(()))?;
        if let Some(args) = &restart_args
            && let Err(error) = restart(prefix, args)
        {
            portable::rollback(&store, &directory, &plan).context(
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

fn current_store() -> Option<portable::Store> {
    let executable = std::env::current_exe().ok()?.canonicalize().ok()?;
    if !executable
        .file_name()?
        .eq_ignore_ascii_case(portable::BINARY)
    {
        return None;
    }
    portable::Store::discover(executable.parent()?).ok()
}

/// Resume an interrupted bundle before loading profile data. A standalone EXE
/// is replaced in one rename, so the running image is already usable.
pub fn recover_interrupted_update() -> Result<bool> {
    let Some(store) = current_store() else {
        return Ok(false);
    };
    for directory in store.directories() {
        if !directory.join("applying").is_file() || directory.join("complete").exists() {
            continue;
        }
        let Ok(receipt) = receipt_path(&store, &directory) else {
            continue;
        };
        if let Ok(plan) = authorized_plan(&directory, &receipt) {
            if plan.before.contains_key(portable::MANIFEST) {
                let _lock = store.lock()?;
                let args: Vec<_> = std::env::args_os().skip(1).collect();
                launch_directory(&store, &directory, &plan, Some(&args))?;
                return Ok(true);
            }
        } else if store.is_legacy(&directory)
            && receipt.try_exists().is_ok_and(|exists| !exists)
            && store.prefix.join(portable::MANIFEST).is_file()
            && let Ok(_lock) = store.lock()
        {
            let _ = portable::finish_legacy_bundle(&directory, CURRENT_VERSION);
        }
    }
    Ok(false)
}

pub(super) fn ensure_helper_exited(pid: u32) -> Result<()> {
    match process_handle(pid) {
        Ok(helper) => wait_for_exit(&helper, 0),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .and_then(|e| e.raw_os_error())
                == Some(87) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// The helper's executable is locked until it exits.
pub fn cleanup_completed_updates() {
    let Some(store) = current_store() else {
        return;
    };
    let directories = store.directories();
    if directories.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        for directory in directories {
            for _ in 0..10 {
                std::thread::sleep(Duration::from_millis(500));
                if !directory.exists()
                    || portable::recovery::cleanup_stage(&store, &directory, ensure_helper_exited)
                        .is_ok()
                {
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
