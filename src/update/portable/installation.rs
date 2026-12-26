//! Installation identity and the update pending until the last window closes.
use super::*;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
pub struct Installation {
    store: Store,
    installed: Installed,
    pending: Arc<Mutex<Option<Prepared>>>,
}

impl Installation {
    pub fn executable(&self) -> PathBuf {
        self.store.prefix.join(BINARY)
    }

    pub fn is_portable(&self) -> bool {
        true
    }

    pub(super) fn at_portable_executable(
        executable: &Path,
        packaged_exe: Option<&Path>,
        state: &Path,
    ) -> Result<Self> {
        ensure!(
            executable.is_absolute()
                && executable
                    .file_name()
                    .is_some_and(|name| name.eq_ignore_ascii_case(BINARY)),
            "Not a portable RustTerm executable"
        );
        let store = Store::new(
            executable.parent().context("No executable directory")?,
            state,
        )?;
        let prefix = &store.prefix;
        let installation = match packaged_exe {
            Some(running) if prefix.join(BINARY).canonicalize()? == running.canonicalize()? => {
                installed(prefix, CURRENT_VERSION)?
            }
            _ => Installed::Bundled(validate_installation(prefix, CURRENT_VERSION)?),
        };
        Ok(Self {
            store,
            installed: installation,
            pending: Arc::default(),
        })
    }

    pub(in crate::update) fn validate(&self) -> Result<()> {
        ensure!(
            installed(&self.store.prefix, CURRENT_VERSION)? == self.installed,
            "The installed version changed. Restart RustTerm before updating again."
        );
        Ok(())
    }

    pub(in crate::update) fn prepare_portable(&self, package: &Path, version: &str) -> Result<()> {
        let prepared = prepare(&self.store, package, version, self.installed)?;
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(prepared);
        Ok(())
    }
}

#[cfg(windows)]
impl Installation {
    pub fn at_executable(executable: &Path) -> Result<Self> {
        ensure!(cfg!(target_arch = "x86_64"), "Unsupported update platform");
        let packaged_exe = matches!(option_env!("RUSTTERM_WINDOWS_PORTABLE_RELEASE"), Some("1"))
            .then(std::env::current_exe)
            .transpose()?;
        let state = crate::config::AppPaths::discover(None)?.state;
        Self::at_portable_executable(executable, packaged_exe.as_deref(), &state)
    }

    pub fn is_debian(&self) -> bool {
        false
    }

    pub fn restart_portable(&self, config_dir: Option<&Path>) -> Result<()> {
        let args = config_dir.map_or_else(Vec::new, |path| {
            vec![
                std::ffi::OsString::from("--config-dir"),
                path.as_os_str().to_owned(),
            ]
        });
        self.handoff_portable(Some(&args))
    }

    /// Apply a prepared update after normal shutdown. The next launch opens the new version.
    pub fn apply_portable_on_exit(&self) -> Result<()> {
        self.handoff_portable(None)
    }

    fn handoff_portable(&self, restart_args: Option<&[std::ffi::OsString]>) -> Result<()> {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let Some(prepared) = pending.take() else {
            ensure!(
                restart_args.is_none(),
                "No verified update is ready to install"
            );
            return Ok(());
        };
        if let Err(error) = crate::update::windows::launch(&prepared, restart_args) {
            *pending = Some(prepared);
            return Err(error);
        }
        // The helper has opened a handle to this process and now owns cleanup.
        prepared.handoff();
        Ok(())
    }
}
