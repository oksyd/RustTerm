//! Per-user storage. Configuration stays at its original location; disposable data
//! and session state have independent lifetimes. Passwords remain in the OS vault.
use super::{AppConfig, ConfigError, RecentConnections, Result, WorkspaceSnapshot, storage};
#[cfg(any(not(windows), test))]
use std::path::Path;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct AppPaths {
    pub config: PathBuf,
    pub state: PathBuf,
    pub cache: PathBuf,
}

/// Device-local state never participates in a profile or credential commit.
#[derive(Clone, Debug, Default)]
pub struct WorkspaceState {
    pub snapshot: WorkspaceSnapshot,
    pub recent: RecentConnections,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WorkspaceStatus {
    #[default]
    Ready,
    Recovered,
    Unavailable,
}

impl AppPaths {
    pub fn discover(custom_config: Option<PathBuf>) -> Result<Self> {
        if let Some(directory) = custom_config {
            // Keep relative CLI paths stable across restarts and isolate every profile.
            let config = std::path::absolute(directory)?;
            return Ok(Self {
                state: config.join("state"),
                cache: config.join("cache"),
                config,
            });
        }
        let config = config_dir()?;
        #[cfg(windows)]
        let state = config.join("state");
        #[cfg(not(windows))]
        let state = xdg_directory("XDG_STATE_HOME", ".local/state")?;
        Ok(Self {
            config,
            state,
            cache: cache_dir()?,
        })
    }

    pub fn logs(&self) -> PathBuf {
        self.state.join("logs")
    }

    /// Call while holding the configuration directory's ConfigLock.
    pub fn load_config(&self) -> Result<AppConfig> {
        let path = self.config.join("config.toml");
        AppConfig::load(&path).map_err(|error| error.in_file(&path))
    }

    pub fn save_config(&self, config: &AppConfig) -> Result<()> {
        config.save(self.config.join("config.toml"))
    }

    /// The lock also protects recovery. Never replace an unreadable layout or
    /// discard the original bytes if a private backup could not be written.
    pub fn load_workspace(&self) -> (WorkspaceState, WorkspaceStatus) {
        let mut state = WorkspaceState {
            recent: RecentConnections::load(&self.state),
            ..Default::default()
        };
        let path = self.state.join("workspace.toml");
        let bytes = match storage::read_optional_bytes(&path) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return (state, WorkspaceStatus::Ready),
            Err(_) => return (state, WorkspaceStatus::Unavailable),
        };
        if let Ok(source) = std::str::from_utf8(&bytes)
            && let Ok(snapshot) = toml::from_str::<WorkspaceSnapshot>(source)
            && snapshot.validate().is_ok()
        {
            state.snapshot = snapshot;
            return (state, WorkspaceStatus::Ready);
        }
        let id = super::Uuid::new_v5(&super::Uuid::NAMESPACE_OID, &bytes);
        let backup = self.state.join(format!("workspace-{id}.invalid.toml"));
        let preserved = match storage::read_optional_bytes(&backup) {
            Ok(Some(saved)) => saved == bytes,
            Ok(None) => storage::write_atomic(&backup, &bytes).is_ok(),
            Err(_) => false,
        };
        let status = if preserved {
            WorkspaceStatus::Recovered
        } else {
            WorkspaceStatus::Unavailable
        };
        (state, status)
    }

    pub fn save_workspace(&self, state: &WorkspaceState) -> Result<()> {
        let path = self.state.join("workspace.toml");
        state.snapshot.validate()?;
        let contents = toml::to_string_pretty(&state.snapshot)?;
        storage::write_atomic(&path, contents.as_bytes()).map_err(|e| e.in_file(&path))?;
        state.recent.save(&self.state);
        Ok(())
    }

    /// Logs are optional: callers may continue if the log directory is unavailable.
    pub fn prepare_logs(&self) -> Result<()> {
        let logs = self.logs();
        storage::ensure_directory(&self.state)?;
        storage::ensure_directory(&logs)?;
        for name in ["diagnostics.log", "diagnostics.1.log", "diagnostics.2.log"] {
            storage::migrate_file(&self.config.join(name), &logs.join(name))?;
        }
        Ok(())
    }
}

pub fn config_dir() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        // Known Folder lookup supports redirected user profiles and does not depend
        // on LOCALAPPDATA being present in the process environment. These settings
        // reference local SSH keys and machine-bound vault entries, so keep them local.
        dirs::config_local_dir()
            .filter(|path| path.is_absolute())
            .map(|path| path.join("RustTerm"))
            .ok_or(ConfigError::MissingConfigDirectory)
    }
    #[cfg(not(windows))]
    xdg_directory("XDG_CONFIG_HOME", ".config")
}

pub fn cache_dir() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        Ok(config_dir()?.join("cache"))
    }
    #[cfg(not(windows))]
    xdg_directory("XDG_CACHE_HOME", ".cache")
}

#[cfg(not(windows))]
fn xdg_directory(variable: &str, fallback: &str) -> Result<PathBuf> {
    let value = std::env::var_os(variable).map(PathBuf::from);
    xdg_base(value.as_deref(), dirs::home_dir().as_deref(), fallback)
        .map(|path| path.join("rustterm"))
}

#[cfg(any(not(windows), test))]
fn xdg_base(value: Option<&Path>, home: Option<&Path>, fallback: &str) -> Result<PathBuf> {
    value
        .filter(|path| path.is_absolute())
        .map(Path::to_owned)
        .or_else(|| {
            home.filter(|path| path.is_absolute())
                .map(|path| path.join(fallback))
        })
        .ok_or(ConfigError::MissingConfigDirectory)
}

#[cfg(test)]
mod tests;
