//! Recovery must survive cache cleanup and a restart with another --config-dir.
use super::*;

#[derive(Clone, Debug)]
pub(in crate::update) struct Store {
    pub(in crate::update) prefix: PathBuf,
    pub(in crate::update) root: PathBuf,
}

impl Store {
    #[cfg(windows)]
    pub(in crate::update) fn discover(prefix: &Path) -> Result<Self> {
        let state = crate::config::AppPaths::discover(None)?.state;
        Self::new(prefix, &state)
    }

    pub(super) fn new(prefix: &Path, state: &Path) -> Result<Self> {
        let prefix = prefix.canonicalize()?;
        regular(&prefix, true)?;
        let key = Sha256::digest(prefix.as_os_str().as_encoded_bytes());
        let root = state.join("updates").join(hex::encode(key));
        Ok(Self { prefix, root })
    }

    #[cfg(windows)]
    pub(super) fn check_destination(&self) -> Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_ADD_FILE, FILE_FLAG_BACKUP_SEMANTICS};

        // Check directory access without creating a probe on the user's desktop.
        fs::OpenOptions::new()
            .access_mode(FILE_ADD_FILE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&self.prefix)
            .context("The portable folder must be writable to install updates")?;
        Ok(())
    }

    pub(in crate::update) fn lock(&self) -> Result<File> {
        fs::create_dir_all(&self.root)?;
        self.validate_root()?;
        let path = self.root.join("update.lock");
        if path.try_exists()? {
            regular(&path, false)?;
        }
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        lock.try_lock()
            .context("Another update is using this portable folder")?;
        Ok(lock)
    }

    fn validate_root(&self) -> Result<()> {
        regular(
            self.root.parent().context("Missing updates directory")?,
            true,
        )?;
        regular(&self.root, true)
    }

    pub(in crate::update) fn check_stage(&self, directory: &Path) -> Result<()> {
        self.validate_root()?;
        regular(directory, true)?;
        let canonical = directory.canonicalize()?;
        ensure!(
            canonical.parent() == Some(self.root.canonicalize()?.as_path())
                && canonical
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s.starts_with(PREFIX)),
            "Update directory does not belong to this installation"
        );
        Ok(())
    }

    pub(in crate::update) fn is_legacy(&self, directory: &Path) -> bool {
        directory.parent() == Some(self.prefix.as_path())
    }

    // Discovery runs before the UI starts. An unavailable location must not
    // prevent startup or hide a recoverable transaction in the other location.
    pub(in crate::update) fn directories(&self) -> Vec<PathBuf> {
        let mut directories = Vec::new();
        for parent in [&self.root, &self.prefix] {
            if parent == &self.root && self.validate_root().is_err() {
                continue;
            }
            let Ok(entries) = fs::read_dir(parent) else {
                continue;
            };
            for entry in entries.flatten() {
                if entry
                    .file_name()
                    .to_str()
                    .is_some_and(|s| s.starts_with(PREFIX))
                    && regular(&entry.path(), true).is_ok()
                {
                    directories.push(entry.path());
                }
            }
        }
        directories
    }
}
