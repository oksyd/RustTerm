//! End-to-end encrypted personal configuration on a dedicated Git branch.
use crate::i18n::{messages as key, tr};
pub mod crypto;
mod git;

pub use crate::config::sync::Side;
use crate::{
    app_lock,
    config::{
        AppConfig, AppPaths, ConfigLock, ProcessCredentialStore, Uuid, storage, sync::Snapshot,
    },
};
use anyhow::{Context, Result, bail, ensure};
pub use git::validate_remote;
use git::{Files, Repository};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use zeroize::Zeroizing;

const DOMAIN: &[u8] = b"io.rustterm.git-sync/snapshot/v1";

#[derive(Debug, thiserror::Error)]
pub enum PasswordError {
    #[error("{}", tr(key::SYNC_ERROR_PASSWORD_INCORRECT))]
    Device,
    #[error("{}", tr(key::SYNC_ERROR_BACKUP_PASSWORD))]
    Backup,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Preferences {
    pub repository: String,
    pub include_credentials: bool,
    pub include_keys: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Device {
    preferences: Preferences,
    binding: Uuid,
    base: Option<String>,
    #[serde(default)]
    base_credentials: bool,
    #[serde(default)]
    base_keys: bool,
    local_wrap: Vec<u8>,
    previous_wrap: Option<Vec<u8>>,
    publish_wrap: Option<Vec<u8>>,
}

fn directory(paths: &AppPaths) -> PathBuf {
    paths.state.join("git-sync")
}

impl Device {
    fn load(paths: &AppPaths) -> Result<Option<Self>> {
        storage::read_optional(&directory(paths).join("device.json"))?
            .map(|source| {
                serde_json::from_str(&source).context("Cannot read this device's Git sync settings")
            })
            .transpose()
    }
    fn save(&self, paths: &AppPaths) -> Result<()> {
        Ok(storage::write_atomic(
            &directory(paths).join("device.json"),
            &serde_json::to_vec(self)?,
        )?)
    }
}

impl Preferences {
    pub fn load(paths: &AppPaths) -> Result<Option<Self>> {
        Ok(Device::load(paths)?.map(|state| state.preferences))
    }

    pub fn disconnect(paths: &AppPaths) -> Result<()> {
        let _guard = ConfigLock::acquire(directory(paths))?;
        match fs::remove_file(directory(paths).join("device.json")) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    fn repo(&self, paths: &AppPaths) -> Result<Repository> {
        let name = hex::encode(Sha256::digest(self.repository.as_bytes()));
        Repository::open(&directory(paths).join(name), &self.repository)
    }
}

#[derive(Clone)]
pub struct Session {
    preferences: Preferences,
    binding: Uuid,
    key: Arc<Zeroizing<[u8; 32]>>,
    reviewed: Arc<Mutex<Option<Review>>>,
}
// Authorize only the exact local and remote versions shown in the conflict dialog.
#[derive(PartialEq, Eq)]
struct Review {
    head: String,
    local_digest: [u8; 32],
}
pub enum Preparation {
    Ready(Box<Plan>),
    Conflict(Vec<String>),
}
pub struct Plan {
    binding: Uuid,
    base: Option<String>,
    head: Option<String>,
    publish: bool,
    merged: Snapshot,
    local: Snapshot,
    wrapped: Vec<u8>,
}

impl Session {
    pub fn preferences(&self) -> &Preferences {
        &self.preferences
    }
    pub fn recovery_key(&self) -> Zeroizing<String> {
        crypto::recovery(&self.key)
    }

    fn device(&self, paths: &AppPaths) -> Result<Device> {
        let state = Device::load(paths)?.context("Git sync is disconnected")?;
        ensure!(
            state.binding == self.binding && state.preferences == self.preferences,
            "Git sync settings changed; reopen synchronization"
        );
        Ok(state)
    }

    /// Bind this device only after the local password and the remote snapshot authenticate.
    pub fn connect(
        paths: &AppPaths,
        preferences: Preferences,
        local_password: &str,
        remote_secret: &str,
    ) -> Result<Self> {
        git::validate_remote(&preferences.repository)?;
        verify_local_password(paths, local_password)?;
        let _guard = ConfigLock::acquire(directory(paths))?;
        let previous =
            Device::load(paths)?.filter(|s| s.preferences.repository == preferences.repository);
        let repo = preferences.repo(paths)?;
        let head = repo.fetch()?;
        let device_key = previous
            .as_ref()
            .and_then(|s| crypto::unwrap_key(&s.local_wrap, local_password).ok());
        let (key, initial) = if let Some(head) = head.as_deref() {
            let files = repo.read(head)?;
            let (candidate, password) = if remote_secret.is_empty() {
                (device_key.clone(), local_password)
            } else {
                (crypto::parse_recovery(remote_secret), remote_secret)
            };
            let key = match candidate {
                Some(key) if decode(&key, &files.snapshot).is_ok() => key,
                _ => {
                    let key = crypto::unwrap_key(&files.wrapped, password)?;
                    decode(&key, &files.snapshot)?;
                    key
                }
            };
            (key, false)
        } else {
            ensure!(
                previous.as_ref().is_none_or(|s| s.base.is_none()),
                tr(key::SYNC_ERROR_MISSING_BRANCH)
            );
            ensure!(remote_secret.is_empty(), tr(key::SYNC_ERROR_MISSING_BACKUP));
            (
                match &device_key {
                    Some(existing) => existing.clone(),
                    None => Zeroizing::new(crypto::random()?),
                },
                true,
            )
        };
        // Two devices can both bind an initially empty branch before either pushes.
        // A losing device must discard its unpublished key and all state derived from it.
        let previous = previous.filter(|_| device_key.as_ref() == Some(&key));
        let wrapped = crypto::wrap(&key, local_password)?;
        let device = Device {
            binding: Uuid::new_v4(),
            preferences: preferences.clone(),
            base: previous.as_ref().and_then(|s| s.base.clone()),
            base_credentials: previous.as_ref().is_some_and(|s| s.base_credentials),
            base_keys: previous.as_ref().is_some_and(|s| s.base_keys),
            publish_wrap: if initial {
                Some(wrapped.clone())
            } else {
                previous.and_then(|s| s.publish_wrap)
            },
            previous_wrap: None,
            local_wrap: wrapped,
        };
        device.save(paths)?;
        Ok(Self {
            binding: device.binding,
            preferences,
            key: Arc::new(key),
            reviewed: Arc::default(),
        })
    }

    /// Only local state is read; unlocking an existing workspace always works offline.
    pub fn unlock(paths: &AppPaths, password: &str) -> Result<Option<Self>> {
        if Preferences::load(paths)?.is_none() {
            return Ok(None);
        }
        verify_local_password(paths, password)?;
        let _guard = ConfigLock::acquire(directory(paths))?;
        let Some(mut device) = Device::load(paths)? else {
            return Ok(None);
        };
        let key = match crypto::unwrap_key(&device.local_wrap, password) {
            Ok(key) => {
                if device.previous_wrap.take().is_some() {
                    device.save(paths)?;
                }
                key
            }
            Err(error) => {
                let Some(previous) = device.previous_wrap.take() else {
                    return Err(error);
                };
                let key = crypto::unwrap_key(&previous, password)?;
                device.local_wrap = previous;
                device.publish_wrap = None;
                device.save(paths)?;
                key
            }
        };
        Ok(Some(Self {
            key: Arc::new(key),
            reviewed: Arc::default(),
            preferences: device.preferences,
            binding: device.binding,
        }))
    }

    pub fn rewrap(&self, paths: &AppPaths, new_password: &str) -> Result<()> {
        ensure!(
            new_password.chars().count() >= app_lock::MIN_PASSWORD_CHARACTERS
                && new_password.len() <= app_lock::MAX_PASSWORD_BYTES,
            "Invalid lock password"
        );
        let replacement = crypto::wrap(&self.key, new_password)?;
        let _guard = ConfigLock::acquire(directory(paths))?;
        let mut device = self.device(paths)?;
        device.previous_wrap = Some(std::mem::replace(
            &mut device.local_wrap,
            replacement.clone(),
        ));
        device.publish_wrap = Some(replacement);
        device.save(paths)
    }

    fn capture(&self, paths: &AppPaths, current: &AppConfig) -> Result<Snapshot> {
        Snapshot::capture(
            current,
            paths,
            &ProcessCredentialStore::new(),
            self.preferences.include_credentials,
            self.preferences.include_keys,
        )
    }

    pub fn prepare(
        &self,
        paths: &AppPaths,
        current: &AppConfig,
        choice: Option<Side>,
    ) -> Result<Preparation> {
        let _guard = ConfigLock::acquire(directory(paths))?;
        let state = self.device(paths)?;
        let repo = self.preferences.repo(paths)?;
        let head = repo.fetch()?;
        let local = self.capture(paths, current)?;
        let (merged, publish, wrapped) = if let Some(head) = &head {
            let files = repo.read(head)?;
            let remote = decode(&self.key, &files.snapshot)?;
            let mut base = if let Some(base) = &state.base {
                if base == head {
                    Some(remote.clone())
                } else {
                    repo.check_history(base, head)?;
                    Some(decode(&self.key, &repo.read(base)?.snapshot)?)
                }
            } else {
                None
            };
            if let Some(base) = &mut base {
                base.limit_secret_categories(state.base_credentials, state.base_keys);
            }
            let merged = match Snapshot::merge(base.as_ref(), &local, &remote, None) {
                Ok(merged) => merged,
                Err(conflict) => {
                    let local_bytes = Zeroizing::new(serde_json::to_vec(&local)?);
                    let shown = Review {
                        head: head.clone(),
                        local_digest: Sha256::digest(&local_bytes).into(),
                    };
                    let mut reviewed = self.reviewed.lock().unwrap_or_else(|e| e.into_inner());
                    if choice.is_none() || reviewed.as_ref() != Some(&shown) {
                        *reviewed = Some(shown);
                        return Ok(Preparation::Conflict(conflict.paths));
                    }
                    Snapshot::merge(base.as_ref(), &local, &remote, choice)?
                }
            };
            let publish = merged != remote || state.publish_wrap.is_some();
            (merged, publish, state.publish_wrap.unwrap_or(files.wrapped))
        } else {
            ensure!(state.base.is_none(), tr(key::SYNC_ERROR_MISSING_BRANCH));
            (
                local.clone(),
                true,
                state
                    .publish_wrap
                    .context("Missing the initial repository key")?,
            )
        };
        merged.validate_for(current)?;
        Ok(Preparation::Ready(Box::new(Plan {
            binding: self.binding,
            base: state.base,
            head,
            merged,
            publish,
            local,
            wrapped,
        })))
    }

    pub fn apply(&self, paths: &AppPaths, plan: Plan, current: &AppConfig) -> Result<AppConfig> {
        let _guard = ConfigLock::acquire(directory(paths))?;
        let mut state = self.device(paths)?;
        ensure!(
            plan.binding == self.binding && plan.base == state.base,
            "The sync plan is stale; retry"
        );
        let repo = self.preferences.repo(paths)?;
        ensure!(
            self.capture(paths, current)? == plan.local,
            tr(key::SYNC_ERROR_LOCAL_CHANGED)
        );
        let head = if plan.publish {
            let plain = Zeroizing::new(serde_json::to_vec(&plan.merged)?);
            let files = Files {
                snapshot: crypto::seal(&self.key, DOMAIN, &plain)?,
                wrapped: plan.wrapped,
            };
            repo.publish(plan.head.as_deref(), &files)?
        } else {
            ensure!(
                repo.fetch()? == plan.head,
                tr(key::SYNC_ERROR_REMOTE_CHANGED)
            );
            plan.head.context("Missing synchronized commit")?
        };
        let restored = if plan.merged.same_for_restore(
            &plan.local,
            self.preferences.include_credentials,
            self.preferences.include_keys,
        ) {
            current.clone()
        } else {
            plan.merged.restore(
                current,
                paths,
                &ProcessCredentialStore::new(),
                self.preferences.include_credentials,
                self.preferences.include_keys,
            )?
        };
        if state.base.as_ref() != Some(&head)
            || state.publish_wrap.is_some()
            || state.base_credentials != self.preferences.include_credentials
            || state.base_keys != self.preferences.include_keys
        {
            state.base = Some(head);
            state.base_credentials = self.preferences.include_credentials;
            state.base_keys = self.preferences.include_keys;
            state.publish_wrap = None;
            state.save(paths)?;
        }
        Ok(restored)
    }
}

fn verify_local_password(paths: &AppPaths, password: &str) -> Result<()> {
    let config = AppConfig::load(paths.config.join("config.toml"))?;
    let Some(hash) = &config.app_lock.password_hash else {
        bail!(tr(key::SYNC_ERROR_SET_LOCK))
    };
    ensure!(app_lock::verify(password, hash)?, PasswordError::Device);
    Ok(())
}
fn decode(key: &[u8; 32], ciphertext: &[u8]) -> Result<Snapshot> {
    let bytes = crypto::open(key, DOMAIN, ciphertext)?;
    serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!(tr(key::SYNC_ERROR_UNSUPPORTED_BACKUP)))
}

#[cfg(test)]
mod tests;
