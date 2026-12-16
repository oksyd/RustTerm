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
        let config_path = self.config.join("config.toml");
        let mut config =
            AppConfig::load(&config_path).map_err(|error| error.in_file(&config_path))?;
        let workspace_path = self.state.join("workspace.toml");
        if let Some(source) = storage::read_optional(&workspace_path)
            .map_err(|error| error.in_file(&workspace_path))?
        {
            // Unrecognized session state is disposable. Keep malformed files
            // and storage errors visible, and never rewrite files during load.
            config.workspace = match toml::from_str(&source).map_err(ConfigError::from) {
                Ok(snapshot) => snapshot,
                Err(ConfigError::UnsupportedData { .. }) => WorkspaceSnapshot::default(),
                Err(error) => return Err(error.in_file(&workspace_path)),
            };
            config
                .workspace
                .validate()
                .map_err(|error| error.in_file(&workspace_path))?;
        }
        config.recent_connections = RecentConnections::load(&self.state);
        Ok(config)
    }

    pub fn save_config(&self, config: &AppConfig) -> Result<()> {
        config.validate()?;
        // Serialize both before touching either file. The config is the credential
        // commit point; a state write must never report that credentials committed.
        let preferences = toml::to_string_pretty(config)?;
        let workspace = toml::to_string_pretty(&config.workspace)?;
        storage::write_atomic(&self.state.join("workspace.toml"), workspace.as_bytes()).map_err(
            |error| match error {
                ConfigError::CommitUncertain(error) => ConfigError::Io(error),
                error => error,
            },
        )?;
        storage::write_atomic(&self.config.join("config.toml"), preferences.as_bytes())?;
        config.recent_connections.save(&self.state);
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
