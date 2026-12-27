//! Persistent, validated application settings. Authentication secrets never enter this model.

use crate::i18n::{Message, messages as i18n_key};

mod certificate_sha256;
mod credential_process;
pub mod credentials;
mod cstp;
mod elasticsearch;
mod groups;
pub mod known_hosts;
mod local;
pub(crate) mod managed_keys;
mod paths;
mod profiles;
mod proxy;
mod pve;
pub(crate) mod rdp;
mod recents;
mod redis;
mod settings;
mod sql;
pub mod ssh;
pub(crate) mod storage;
pub mod sync;
mod telnet;
mod vpn;
mod window_placement;
mod wireguard;
mod workspace;

pub use credential_process::{ProcessCredentialStore, run_credential_worker};
pub use credentials::{CredentialRef, CredentialStore, Secret, SystemCredentialStore};
pub use cstp::CstpGateway;
pub use elasticsearch::{ElasticsearchAuth, ElasticsearchConfig};
pub use groups::GroupNode;
pub use known_hosts::{HostKey, HostKeyStatus, KnownHosts};
pub use local::{LocalConfig, LocalProfile};
pub use managed_keys::{KeyExport, ManagedKeys};
pub use paths::{AppPaths, WorkspaceState, WorkspaceStatus, cache_dir, config_dir};
pub use profiles::{Connection, Group, Profile};
pub use proxy::{ProxyGateway, ProxyProtocol};
pub use pve::{PveAuth, PveConfig, PveVmConnection};
pub use rdp::{
    RdpAuthentication, RdpConfig, RdpGatewayAccount, RdpGatewayIdentity, RdpGatewayMode,
    RdpKeyboard, RdpQuality, RdpRemoteApp, RdpSecurity, RdpSession, RdpSharedFolder, RdpShortcuts,
};
pub use recents::RecentConnections;
pub use redis::{RedisConfig, RedisEndpoint, RedisTopology};
pub use settings::{
    AppLockConfig, AppTheme, QuickOpenOrder, Settings, SftpIconTheme, ShortcutAction,
    ShortcutChord, ShortcutModifiers, Shortcuts, TabSwitchOrder, Theme,
};
pub use sql::{DatabaseConfig, SqlConfig, SqlEngine, SqliteConfig};
pub use ssh::{AuthMethod, ForwardKind, PortForward, SshConfig, SshJumpHost, SshProfile};
pub use storage::ConfigLock;
#[cfg(any(target_os = "linux", windows))]
pub(crate) use storage::ensure_directory;
pub use telnet::TelnetConfig;
pub use uuid::Uuid;
pub use vpn::{VpnGateway, VpnProfile, parse_host_port};
pub use window_placement::WindowPlacement;
pub(crate) use wireguard::WireGuardConfig;
pub use wireguard::{WIREGUARD_CONFIG_LIMIT, WireGuardGateway};
pub use workspace::{
    PanePosition, QuickCommand, RdpViewMode, RdpViewState, SavedLayout, SavedTab, SavedWindow,
    SshSessionPosition, WindowPanels, WorkspaceSnapshot,
};

use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

// Version 5 adds managed and unbound SSH identities, including jump-host identities.
pub const SCHEMA_VERSION: u32 = 5;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("{}", crate::trf!(i18n_key::CONNECTIONS_CONFIGURATION_READ_WRITE_FAILED_ERROR, error = .0.to_string()))]
    Io(#[from] std::io::Error),
    // TOML errors retain the source document and can include it in both Display and Debug.
    // Keep only a byte location: malformed files may contain accidentally pasted passwords.
    #[error("{}", crate::trf!(i18n_key::CONNECTIONS_INVALID_CONFIGURATION_FORMAT_AT_BYTE_OFFSET_OFFSET, offset = .offset))]
    Decode { offset: usize },
    #[error("{}", crate::trf!(i18n_key::CONNECTIONS_UNRECOGNIZED_CONFIGURATION_DATA, offset = .offset))]
    UnsupportedData { offset: usize },
    #[error("{}: {source}", path.display())]
    File {
        path: PathBuf,
        #[source]
        source: Box<ConfigError>,
    },
    #[error("{}", crate::trf!(i18n_key::CONNECTIONS_CONFIGURATION_ENCODING_FAILED_ERROR, error = .0.to_string()))]
    Encode(#[from] toml::ser::Error),
    #[error("{}", crate::trf!(i18n_key::CONNECTIONS_UNSUPPORTED_CONFIGURATION_VERSION_FOUND_LATEST_SUPPORTED_SUPPORTED_THE, found = .found, supported = .supported))]
    FutureVersion { found: u32, supported: u32 },
    #[error("{}", crate::trf!(i18n_key::CONNECTIONS_CONFIGURATION_VALIDATION_FAILED_ERROR, error = .0))]
    Validation(Message),
    #[error("{}", crate::trf!(i18n_key::CONNECTIONS_CONFIGURATION_VALIDATION_FAILED_ERROR, error = .message))]
    FieldValidation {
        field: &'static str,
        message: Message,
    },
    #[error(
        "{}",
        crate::i18n::tr(
            i18n_key::CONNECTIONS_CANNOT_DETERMINE_THE_CONFIGURATION_DIRECTORY_SET_HOME_OR_XDG_CONFIG
        )
    )]
    MissingConfigDirectory,
    #[error("{}", crate::trf!(i18n_key::CONNECTIONS_UNSAFE_FILE_OR_DIRECTORY_PERMISSIONS_PATH, path = .0.display().to_string()))]
    Permissions(PathBuf),
    #[error(
        "{}",
        crate::i18n::tr(
            i18n_key::CONNECTIONS_THE_HOST_ALREADY_HAS_A_DIFFERENT_TRUST_RECORD_REPLACE_IT
        )
    )]
    HostKeyChanged,
    #[error(
        "{}",
        crate::i18n::tr(
            i18n_key::CONNECTIONS_ANOTHER_RUSTTERM_INSTANCE_IS_USING_THIS_CONFIGURATION_DIRECTORY
        )
    )]
    AlreadyRunning,
    #[error("{}", crate::trf!(i18n_key::CONNECTIONS_THE_CONFIGURATION_FILE_WAS_REPLACED_BUT_DIRECTORY_SYNCHRONIZATION_FAILED, error = .0.to_string()))]
    CommitUncertain(std::io::Error),
}

impl ConfigError {
    /// The stable field message ID is independent of the translated error.
    pub fn field(&self) -> Option<&'static str> {
        match self {
            Self::FieldValidation { field, .. } => Some(field),
            Self::File { source, .. } => source.field(),
            _ => None,
        }
    }

    fn at_field(self, field: &'static str) -> Self {
        match self {
            Self::Validation(message) | Self::FieldValidation { message, .. } => {
                Self::FieldValidation { field, message }
            }
            error => error,
        }
    }

    /// The destination was replaced, but crash durability could not be confirmed.
    /// Callers must retain the new state and its credential references in this case.
    pub fn was_committed(&self) -> bool {
        match self {
            Self::File { source, .. } => source.was_committed(),
            Self::CommitUncertain(_) => true,
            _ => false,
        }
    }

    fn in_file(self, path: impl Into<PathBuf>) -> Self {
        Self::File {
            path: path.into(),
            source: Box::new(self),
        }
    }
}

impl From<toml::de::Error> for ConfigError {
    fn from(error: toml::de::Error) -> Self {
        let offset = error.span().map_or(0, |span| span.start);
        // Keep a category, never serde's field/variant text or source document:
        // an unknown key or enum value can itself contain a pasted secret.
        if error.message().starts_with("unknown field")
            || error.message().starts_with("unknown variant")
        {
            Self::UnsupportedData { offset }
        } else {
            Self::Decode { offset }
        }
    }
}

pub type Result<T> = std::result::Result<T, ConfigError>;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppConfig {
    pub schema_version: u32,
    #[serde(serialize_with = "vpn::store_profiles")]
    pub profiles: Vec<Profile>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub vpn_gateways: Vec<VpnProfile>,
    pub groups: Vec<Group>,
    #[serde(default = "Settings::persisted_defaults")]
    pub settings: Settings,
    pub app_lock: AppLockConfig,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub rdp_views: std::collections::BTreeMap<Uuid, RdpViewState>,
    pub quick_commands: Vec<QuickCommand>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            profiles: vec![Profile::local(
                crate::i18n::tr(i18n_key::COMMON_LOCAL_TERMINAL),
                LocalConfig::default(),
            )],
            groups: Vec::new(),
            vpn_gateways: Vec::new(),
            settings: Settings::default(),
            app_lock: AppLockConfig::default(),
            rdp_views: Default::default(),
            quick_commands: Vec::new(),
        }
    }
}

impl AppConfig {
    /// Missing files produce defaults; malformed/future files are never overwritten.
    /// Legacy version 0 used the same field layout, without an explicit schema version.
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let Some(source) = storage::read_optional(path)? else {
            return Ok(Self::default());
        };
        let value: toml::Value = toml::from_str(&source)?;
        let version = match value.get("schema_version") {
            None => 0,
            Some(value) => value
                .as_integer()
                .and_then(|v| u32::try_from(v).ok())
                .ok_or_else(|| {
                    invalid(i18n_key::CONNECTIONS_SCHEMA_VERSION_MUST_BE_A_NONNEGATIVE_INTEGER)
                })?,
        };
        if version > SCHEMA_VERSION {
            return Err(ConfigError::FutureVersion {
                found: version,
                supported: SCHEMA_VERSION,
            });
        }
        let mut config: Self = toml::from_str(&source)?;
        config.schema_version = SCHEMA_VERSION;
        if config.profiles.iter().any(|profile| {
            profile.vpn_profile.is_some() && profile.connection.vpn_gateway().is_some()
        }) {
            return Err(invalid(i18n_key::CONNECTIONS_INVALID_VPN_REFERENCE));
        }
        config.resolve_vpn_profiles()?;
        config.validate()?;
        if version == 0 {
            let mut backup = path.as_os_str().to_owned();
            backup.push(".v0.bak");
            // Only validated, secret-free configuration fields can reach a migration backup.
            storage::write_atomic(Path::new(&backup), source.as_bytes())?;
            config.save(path)?;
        }
        Ok(config)
    }

    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        self.validate()?;
        storage::write_atomic(path.as_ref(), toml::to_string_pretty(self)?.as_bytes())
    }

    /// A credential can be shared by imported profiles. Delete it from the OS vault only
    /// after committing a configuration in which no connection references it anymore.
    pub fn uses_credential(&self, reference: CredentialRef) -> bool {
        self.credential_references().any(|saved| saved == reference)
    }

    pub fn credential_references(&self) -> impl Iterator<Item = CredentialRef> {
        self.profiles
            .iter()
            .flat_map(Profile::credential_references)
            .chain(
                self.vpn_gateways
                    .iter()
                    .filter_map(|v| v.gateway.credential()),
            )
    }

    /// Referenced SSH profiles must remain available until their connection routes are changed.
    pub fn uses_ssh_profile(&self, id: Uuid) -> bool {
        self.profiles
            .iter()
            .any(|profile| profile.connection.ssh_profile() == Some(id))
    }

    /// Forget the profile and any optional VM links. Required SSH routes block removal.
    pub fn remove_profile(&mut self, id: Uuid) -> Result<Option<Profile>> {
        if self.uses_ssh_profile(id) {
            return Err(invalid(i18n_key::CONNECTIONS_SSH_ROUTE_IN_USE));
        }
        let Some(index) = self.profiles.iter().position(|profile| profile.id == id) else {
            return Ok(None);
        };
        let removed = self.profiles.remove(index);
        for profile in &mut self.profiles {
            if let Connection::Pve(config) = &mut profile.connection {
                config.remove_vm_connection(id);
            }
        }
        self.rdp_views.remove(&id);
        Ok(Some(removed))
    }

    pub fn validate(&self) -> Result<()> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(ConfigError::FutureVersion {
                found: self.schema_version,
                supported: SCHEMA_VERSION,
            });
        }
        if self.profiles.len() > 10_000
            || self.groups.len() > 1_000
            || self.rdp_views.len() > 10_000
        {
            return Err(invalid(
                i18n_key::CONNECTIONS_THE_PROFILE_OR_GROUP_COUNT_EXCEEDS_THE_LIMIT,
            ));
        }
        let mut group_ids = HashSet::new();
        for group in &self.groups {
            validate_name(&group.name)?;
            if group.id.is_nil() || !group_ids.insert(group.id) {
                return Err(invalid(
                    i18n_key::CONNECTIONS_GROUP_IDS_MUST_BE_UNIQUE_AND_NONEMPTY,
                ));
            }
        }
        self.validate_group_tree()?;
        self.validate_vpn_profiles()?;
        let mut ids = HashSet::new();
        let ssh_ids: HashSet<_> = self
            .profiles
            .iter()
            .filter(|profile| matches!(profile.connection, Connection::Ssh(_)))
            .map(|profile| profile.id)
            .collect();
        let guest_ids: HashSet<_> = self
            .profiles
            .iter()
            .filter(|p| matches!(p.connection, Connection::Ssh(_) | Connection::Rdp(_)))
            .map(|p| p.id)
            .collect();
        for profile in &self.profiles {
            validate_name(&profile.name)?;
            if profile.id.is_nil() || !ids.insert(profile.id) {
                return Err(invalid(
                    i18n_key::CONNECTIONS_PROFILE_IDS_MUST_BE_UNIQUE_AND_NONEMPTY,
                ));
            }
            if profile.group.is_some_and(|id| !group_ids.contains(&id)) {
                return Err(invalid(
                    i18n_key::CONNECTIONS_A_PROFILE_REFERENCES_A_GROUP_THAT_DOES_NOT_EXIST,
                ));
            }
            if profile
                .connection
                .ssh_profile()
                .is_some_and(|id| id == profile.id || !ssh_ids.contains(&id))
            {
                return Err(invalid(i18n_key::CONNECTIONS_INVALID_SSH_ROUTE));
            }
            match &profile.connection {
                Connection::Pve(config) => {
                    config.validate()?;
                    if config
                        .vm_connections
                        .iter()
                        .any(|link| !guest_ids.contains(&link.profile))
                    {
                        return Err(invalid(i18n_key::PVE_INVALID_VM_LINK));
                    }
                }
                Connection::Local(config) => config.validate()?,
                Connection::Ssh(config) => config.validate()?,
                Connection::Telnet(config) => config.validate()?,
                Connection::Rdp(config) => config.validate()?,
                Connection::Sqlite(config) => config.validate()?,
                Connection::Elasticsearch(config) => config.validate()?,
                Connection::Mysql(config)
                | Connection::Postgres(config)
                | Connection::ClickHouse(config) => config.validate()?,
                Connection::Redis(config) => config.validate()?,
            }
        }
        if self.quick_commands.len() > 256 {
            return Err(invalid(i18n_key::WORKSPACE_TOO_MANY_SAVED_COMMANDS));
        }
        if self
            .quick_commands
            .iter()
            .map(|command| command.name.len() + command.command.len())
            .sum::<usize>()
            > 1024 * 1024
        {
            return Err(invalid(
                i18n_key::WORKSPACE_SAVED_COMMANDS_EXCEED_THE_1_MIB_LIMIT,
            ));
        }
        let mut command_ids = std::collections::HashSet::new();
        for command in &self.quick_commands {
            validate_text(&command.name, 256, i18n_key::WORKSPACE_COMMAND_NAME)?;
            if command.id.is_nil()
                || !command_ids.insert(command.id)
                || command.command.len() > 65536
                || command.command.contains('\0')
            {
                return Err(invalid(i18n_key::WORKSPACE_INVALID_SAVED_COMMAND));
            }
        }
        self.settings.validate()?;
        self.app_lock.validate()
    }
}

fn invalid(message: impl Into<Message>) -> ConfigError {
    ConfigError::Validation(message.into())
}
fn validate_name(value: &str) -> Result<()> {
    validate_text(value, 128, i18n_key::CONNECTIONS_DISPLAY_NAME)
        .map_err(|error| error.at_field(i18n_key::COMMON_NAME))
}
fn validate_text(value: &str, max: usize, label: &'static str) -> Result<()> {
    if value.trim().is_empty() || value.len() > max || value.chars().any(char::is_control) {
        return Err(invalid(crate::msg!(
            i18n_key::CONNECTIONS_LABEL_IS_EMPTY_TOO_LONG_OR_CONTAINS_CONTROL_CHARACTERS,
            label = Message::new(label)
        )));
    }
    Ok(())
}
fn validate_path(value: &Path, label: &'static str) -> Result<()> {
    validate_text(&value.to_string_lossy(), 4096, label)
}

#[cfg(test)]
mod tests;
