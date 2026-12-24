use super::*;
use crate::config::{Secret, known_hosts::lock_trust_writer};
use zeroize::Zeroizing;

struct NewSecrets<'a> {
    store: &'a dyn CredentialStore,
    created: Vec<CredentialRef>,
}
impl Drop for NewSecrets<'_> {
    fn drop(&mut self) {
        for reference in &self.created {
            let _ = self.store.delete(*reference);
        }
    }
}

impl NewSecrets<'_> {
    fn reference(&mut self, previous: Option<CredentialRef>, value: &str) -> Result<CredentialRef> {
        if let Some(reference) = previous {
            match self.store.get(reference) {
                Ok(old) if old.expose() == value => return Ok(reference),
                Ok(_) | Err(CredentialError::Missing) => {}
                Err(err) => return Err(err.into()),
            }
        }
        let reference = CredentialRef::new();
        // A timed-out backend may already have persisted its write.
        self.created.push(reference);
        self.store.set(reference, &Secret::new(value.to_owned()))?;
        Ok(reference)
    }
}

impl Snapshot {
    pub fn restore(
        &self,
        current: &AppConfig,
        paths: &AppPaths,
        store: &dyn CredentialStore,
        include_credentials: bool,
        include_keys: bool,
    ) -> Result<AppConfig> {
        self.validate_for(current)?;
        let old = portable::document(current)?;
        let pins = old.certificate_pins();
        if let Some(reviewed) = &self.reviewed_pins {
            ensure!(
                reviewed == &pins,
                "Server certificate trust changed during sync"
            );
        } else {
            let replacing = self.data.certificate_pins();
            ensure!(
                pins.iter()
                    .all(|(id, pin)| !self.data.profiles.contains_key(id)
                        || replacing.get(id) == Some(pin)),
                "Server certificate fingerprint change requires review"
            );
        }
        let mut config = portable::materialize(&self.data, current)?;
        let updated_hosts = portable::read_hosts(&self.data.hosts)?;
        let mut writes = NewSecrets {
            store,
            created: Vec::new(),
        };

        let existing = credential_index(current);
        let mut restore_secret = |id, role: Role| -> Result<Option<CredentialRef>> {
            let binding = self.data.binding(id, role);
            let prior = existing
                .get(&(id, role))
                .copied()
                .filter(|_| binding.is_some() && binding == old.binding(id, role));
            let Some(entries) = self
                .data
                .credentials
                .as_ref()
                .filter(|_| include_credentials)
            else {
                return Ok(prior);
            };
            let Some(secret) = entries.get(&role.key(id)) else {
                return Ok(None);
            };
            ensure!(
                Some(&secret.binding) == binding.as_ref(),
                "Saved credential no longer matches its account or route"
            );
            Ok(Some(writes.reference(prior, &secret.value.0)?))
        };
        for vpn in &mut config.vpn_gateways {
            vpn.gateway
                .set_credential(restore_secret(vpn.id, Role::Gateway)?);
        }
        for profile in &mut config.profiles {
            if !self.data.profiles.contains_key(&profile.id) {
                continue;
            }
            for role in Role::ALL {
                // An unbound SSH key may have been rebound to a local external
                // file. Its passphrase belongs to that local file alone.
                if matches!(role, Role::Login)
                    && matches!(&profile.connection,Connection::Ssh(ssh) if matches!(ssh.auth,AuthMethod::PrivateKey{..}))
                {
                    continue;
                }
                role.assign(profile, restore_secret(profile.id, role)?);
            }
        }
        config.resolve_vpn_profiles()?;
        config.validate()?;
        if include_keys && let Some(keys) = &self.data.keys {
            let referenced = managed_ids(&config.profiles);
            let vault = super::super::ManagedKeys::new(&paths.config);
            for (id, key) in keys {
                ensure!(
                    referenced.contains(id),
                    "Unreferenced synchronized SSH identity"
                );
                ensure!(
                    key.0.len() <= 1_398_104,
                    "Synchronized SSH key exceeds its size limit"
                );
                vault.restore(*id, &Zeroizing::new(STANDARD.decode(&key.0)?))?;
            }
        }

        let _trust = lock_trust_writer()?;
        let trust_path = paths.config.join("known_hosts.toml");
        let before = KnownHosts::load(&trust_path)?;
        let observed = portable::hosts_map(&before)?;
        if let Some(reviewed) = &self.reviewed_hosts {
            ensure!(
                reviewed == &observed,
                "SSH trust changed during sync; review the current fingerprints"
            );
        } else {
            ensure!(
                observed
                    .iter()
                    .all(|(k, v)| self.data.hosts.get(k) == Some(v)),
                "SSH fingerprint change requires review"
            );
        }

        let config_path = paths.config.join("config.toml");
        if config_path.try_exists()? {
            let disk = AppConfig::load(&config_path)?;
            ensure!(
                same_portable_config(current, &disk),
                "Saved configuration changed during sync"
            );
        }

        let trust_changed = observed != self.data.hosts;
        if trust_changed && let Err(err) = updated_hosts.save(&trust_path) {
            if err.was_committed() {
                before.save(&trust_path)?;
            }
            return Err(err.into());
        }
        if let Err(err) = paths.save_config(&config) {
            if err.was_committed() {
                writes.created.clear();
            } else if trust_changed {
                before.save(&trust_path)?;
            }
            return Err(err.into());
        }
        writes.created.clear();
        if include_credentials {
            let kept: BTreeSet<_> = config.credential_references().map(|r| r.0).collect();
            for retired in current
                .credential_references()
                .map(|r| r.0)
                .collect::<BTreeSet<_>>()
                .difference(&kept)
            {
                let _ = store.delete(CredentialRef(*retired));
            }
        }
        Ok(config)
    }
}
