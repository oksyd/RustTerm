use crate::app::forms::CredentialChange;
use rustterm::config::{
    AppConfig, AppPaths, ConfigError, CredentialRef, CredentialStore, ProcessCredentialStore,
    Secret, Uuid, credentials::CredentialError,
};
use rustterm::i18n::messages as i18n_key;

#[derive(Debug, thiserror::Error)]
pub(super) enum SaveError {
    #[error("{0}")]
    Configuration(#[from] ConfigError),
    #[error("{}", rustterm::trf!(i18n_key::CONNECTIONS_COULD_NOT_SAVE_THE_CONNECTION_PASSWORD_ERROR, error = .0.to_string()))]
    Credential(#[from] CredentialError),
    #[error(
        "{}",
        rustterm::i18n::tr(
            i18n_key::CONNECTIONS_THIS_CONNECTION_NO_LONGER_SUPPORTS_THE_REQUESTED_PASSWORD_CHANGE
        )
    )]
    InvalidTarget,
}

impl SaveError {
    pub fn was_committed(&self) -> bool {
        matches!(self, Self::Configuration(error) if error.was_committed())
    }
}

pub(super) struct ProfileCredentials {
    pub id: Uuid,
    pub destination: CredentialChange,
    pub route_password: Option<Secret>,
}

impl ProfileCredentials {
    fn apply(
        self,
        config: &mut AppConfig,
        mut save_secret: impl FnMut(Secret) -> Result<CredentialRef, SaveError>,
    ) -> Result<(), SaveError> {
        let profile = config
            .profiles
            .iter_mut()
            .find(|profile| profile.id == self.id)
            .ok_or(SaveError::InvalidTarget)?;
        if profile.vpn_profile.is_some() && self.route_password.is_some() {
            return Err(SaveError::InvalidTarget);
        }
        match self.destination {
            CredentialChange::Keep => {}
            CredentialChange::Remove => {
                if !profile.connection.set_credential(None) {
                    return Err(SaveError::InvalidTarget);
                }
            }
            CredentialChange::Store(secret) => {
                let reference = save_secret(secret)?;
                if !profile.connection.set_credential(Some(reference)) {
                    return Err(SaveError::InvalidTarget);
                }
            }
        }
        if let Some(password) = self.route_password {
            if let Some(account) = profile.connection.rdp_gateway_account_mut() {
                account.credential = Some(save_secret(password)?);
            } else {
                profile
                    .connection
                    .vpn_gateway_mut()
                    .filter(|gateway| gateway.requires_credential())
                    .ok_or(SaveError::InvalidTarget)?
                    .set_credential(Some(save_secret(password)?));
            }
        }
        Ok(())
    }
}

pub(super) enum CredentialEdit {
    Profile(ProfileCredentials),
    Gateway { id: Uuid, secret: Secret },
}

pub(super) struct SaveOutcome {
    pub config: AppConfig,
    pub result: Result<(), SaveError>,
    pub unused_credentials: Vec<CredentialRef>,
}

pub(super) fn save(
    config: AppConfig,
    credential: Option<CredentialEdit>,
    paths: &AppPaths,
) -> SaveOutcome {
    commit(
        config,
        credential,
        &ProcessCredentialStore::new(),
        |config| paths.save_config(config),
    )
}

fn commit(
    mut config: AppConfig,
    credential: Option<CredentialEdit>,
    store: &impl CredentialStore,
    save_config: impl FnOnce(&AppConfig) -> Result<(), ConfigError>,
) -> SaveOutcome {
    let mut created = Vec::new();
    let mut save_secret = |secret: Secret| -> Result<CredentialRef, SaveError> {
        let reference = CredentialRef::new();
        // Even an uncertain write may have created a vault entry.
        created.push(reference);
        store.set(reference, &secret)?;
        Ok(reference)
    };
    let result = (|| {
        match credential {
            None => {}
            Some(CredentialEdit::Gateway { id, secret }) => {
                let mut vpn = config
                    .vpn_gateways
                    .iter()
                    .find(|vpn| vpn.id == id && vpn.gateway.requires_credential())
                    .cloned()
                    .ok_or(SaveError::InvalidTarget)?;
                vpn.gateway.set_credential(Some(save_secret(secret)?));
                // A WireGuard reference is part of the route identity. Recheck
                // it and resolve all users before committing the new reference.
                config.upsert_vpn_profile(vpn)?;
            }
            Some(CredentialEdit::Profile(changes)) => changes.apply(&mut config, save_secret)?,
        }
        save_config(&config).map_err(SaveError::from)
    })();
    let committed = result
        .as_ref()
        .map_or_else(|error| error.was_committed(), |_| true);
    SaveOutcome {
        config,
        result,
        unused_credentials: if committed { Vec::new() } else { created },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustterm::config::{
        AuthMethod, Profile, ProxyGateway, ProxyProtocol, Secret, SshConfig, VpnGateway,
    };
    use std::{cell::RefCell, collections::HashMap};

    #[derive(Default)]
    struct Vault {
        entries: RefCell<HashMap<CredentialRef, String>>,
        fail_write: bool,
    }

    impl CredentialStore for Vault {
        fn get(&self, reference: CredentialRef) -> Result<Secret, CredentialError> {
            self.entries
                .borrow()
                .get(&reference)
                .cloned()
                .map(Secret::new)
                .ok_or(CredentialError::Missing)
        }

        fn set(&self, reference: CredentialRef, secret: &Secret) -> Result<(), CredentialError> {
            self.entries
                .borrow_mut()
                .insert(reference, secret.expose().to_owned());
            if self.fail_write {
                Err(CredentialError::OutcomeUnknown)
            } else {
                Ok(())
            }
        }

        fn delete(&self, reference: CredentialRef) -> Result<(), CredentialError> {
            self.entries.borrow_mut().remove(&reference);
            Ok(())
        }
    }

    fn fixture() -> (AppConfig, Uuid, CredentialRef, Vault) {
        let previous = CredentialRef::new();
        let profile = Profile::ssh(
            "Server",
            SshConfig {
                auth: AuthMethod::Password {
                    credential: Some(previous),
                },
                ..Default::default()
            },
        );
        let id = profile.id;
        let vault = Vault::default();
        vault
            .entries
            .borrow_mut()
            .insert(previous, "previous password".into());
        (
            AppConfig {
                profiles: vec![profile],
                ..Default::default()
            },
            id,
            previous,
            vault,
        )
    }

    #[test]
    fn named_gateway_rotation_commits_one_reference_to_all_users_or_rolls_back() {
        use rustterm::config::{CstpGateway, VpnProfile};
        let (mut config, _, destination, vault) = fixture();
        let id = Uuid::new_v4();
        let previous = CredentialRef::new();
        vault.set(previous, &Secret::new("old".into())).unwrap();
        config.vpn_gateways.push(VpnProfile {
            id,
            name: "Office".into(),
            gateway: VpnGateway::AnyConnect(CstpGateway {
                url: "https://vpn.example".into(),
                username: "user".into(),
                credential: Some(previous),
            }),
        });
        config
            .profiles
            .push(Profile::ssh("Second", SshConfig::default()));
        for profile in &mut config.profiles {
            profile.vpn_profile = Some(id);
        }
        config.resolve_vpn_profiles().unwrap();
        let stale = CredentialEdit::Profile(ProfileCredentials {
            id: config.profiles[0].id,
            destination: CredentialChange::Keep,
            route_password: Some(Secret::new("wrong target".into())),
        });
        let rejected = commit(config.clone(), Some(stale), &vault, |_| {
            panic!("unexpected save")
        });
        assert!(matches!(rejected.result, Err(SaveError::InvalidTarget)));
        assert_eq!(vault.entries.borrow().len(), 2);
        for fail in [false, true] {
            let result = commit(
                config.clone(),
                Some(CredentialEdit::Gateway {
                    id,
                    secret: Secret::new("rotated".into()),
                }),
                &vault,
                |candidate| {
                    let route = &candidate.vpn_gateways[0].gateway;
                    let reference = route.credential().unwrap();
                    assert_ne!(reference, previous);
                    assert_eq!(vault.get(reference).unwrap().expose(), "rotated");
                    assert!(
                        candidate
                            .profiles
                            .iter()
                            .all(|p| p.connection.vpn_gateway() == Some(route))
                    );
                    assert_eq!(
                        candidate.profiles[0].connection.credential_ref(),
                        Some(destination)
                    );
                    if fail {
                        Err(ConfigError::Io(std::io::Error::other("rollback")))
                    } else {
                        Ok(())
                    }
                },
            );
            assert_eq!(result.result.is_err(), fail);
            assert_eq!(result.unused_credentials.len(), usize::from(fail));
            assert_eq!(vault.get(previous).unwrap().expose(), "old");
        }
    }

    #[test]
    fn rdp_gateway_has_its_own_vault_reference_and_never_aliases_the_desktop() {
        use rustterm::config::{Connection, Profile, RdpConfig, RdpGatewayAccount};
        let mut profile = Profile::rdp(
            "office",
            RdpConfig {
                host: "desktop.example.org".into(),
                username: "desktop".into(),
                gateway: Some("gateway.example.org".into()),
                gateway_account: Some(Box::new(RdpGatewayAccount {
                    username: "gateway".into(),
                    credential: None,
                })),
                ..Default::default()
            },
        );
        let vault = Vault::default();
        let id = profile.id;
        let app = AppConfig {
            profiles: vec![profile.clone()],
            ..Default::default()
        };
        let result = commit(
            app,
            Some(CredentialEdit::Profile(ProfileCredentials {
                id,
                destination: CredentialChange::Store(Secret::new("desk-value".into())),
                route_password: Some(Secret::new("gate-value".into())),
            })),
            &vault,
            |_| Ok(()),
        );
        result.result.unwrap();
        profile = result.config.profiles[0].clone();
        let Connection::Rdp(c) = &profile.connection else {
            panic!()
        };
        let desktop = c.credential.unwrap();
        let gate = c.gateway_account.as_ref().unwrap().credential.unwrap();
        assert_ne!(gate, desktop);
        assert_eq!(
            profile.credential_references().collect::<Vec<_>>(),
            [desktop, gate]
        );
        assert_eq!(vault.get(gate).unwrap().expose(), "gate-value");
        assert_eq!(vault.get(desktop).unwrap().expose(), "desk-value");
        let stored = toml::to_string(&profile).unwrap();
        assert!(!stored.contains("gate-value") && !stored.contains("desk-value"));
    }

    #[test]
    fn anonymous_proxies_reject_stale_passwords_before_writing_to_the_vault() {
        for shared in [false, true] {
            let (mut config, id, _, vault) = fixture();
            let route = VpnGateway::Proxy(ProxyGateway {
                protocol: ProxyProtocol::Socks5,
                endpoint: "proxy.example:1080".into(),
                username: String::new(),
                credential: None,
            });
            let secret = Secret::new("stale".into());
            let edit = if shared {
                let id = Uuid::new_v4();
                config.profiles[0].vpn_profile = Some(id);
                config
                    .upsert_vpn_profile(rustterm::config::VpnProfile {
                        id,
                        name: "Proxy".into(),
                        gateway: route,
                    })
                    .unwrap();
                CredentialEdit::Gateway { id, secret }
            } else {
                let rustterm::config::Connection::Ssh(ssh) = &mut config.profiles[0].connection
                else {
                    panic!("fixture is SSH");
                };
                ssh.vpn = Some(route);
                CredentialEdit::Profile(ProfileCredentials {
                    id,
                    destination: CredentialChange::Keep,
                    route_password: Some(secret),
                })
            };
            let result = commit(config, Some(edit), &vault, |_| panic!("unexpected save"));
            assert!(matches!(result.result, Err(SaveError::InvalidTarget)));
            assert_eq!(vault.entries.borrow().len(), 1);
            assert!(result.unused_credentials.is_empty());
        }
    }

    #[test]
    fn destination_and_gateway_passwords_commit_together_under_distinct_references() {
        use rustterm::config::{CstpGateway, WireGuardGateway};
        for route in [
            VpnGateway::AnyConnect(CstpGateway {
                url: "https://vpn.example".into(),
                username: "vpn-user".into(),
                credential: None,
            }),
            VpnGateway::WireGuard(WireGuardGateway {
                endpoint: "vpn.example:51820".into(),
                credential: None,
            }),
            VpnGateway::Proxy(ProxyGateway {
                protocol: ProxyProtocol::Https,
                endpoint: "proxy.example:443".into(),
                username: "proxy-user".into(),
                credential: None,
            }),
        ] {
            let (mut config, id, _, vault) = fixture();
            let rustterm::config::Connection::Ssh(ssh) = &mut config.profiles[0].connection else {
                panic!("fixture is SSH");
            };
            ssh.vpn = Some(route);
            let outcome = commit(
                config,
                Some(CredentialEdit::Profile(ProfileCredentials {
                    id,
                    destination: CredentialChange::Store(Secret::new("destination".into())),
                    route_password: Some(Secret::new("gateway".into())),
                })),
                &vault,
                |candidate| {
                    let connection = &candidate.profiles[0].connection;
                    let target = connection.credential_ref().unwrap();
                    let gateway = connection.vpn_gateway().unwrap().credential().unwrap();
                    assert_ne!(target, gateway);
                    assert_eq!(vault.get(target).unwrap().expose(), "destination");
                    assert_eq!(vault.get(gateway).unwrap().expose(), "gateway");
                    Err(ConfigError::Io(std::io::Error::other("rollback")))
                },
            );
            assert!(outcome.result.is_err());
            assert_eq!(outcome.unused_credentials.len(), 2);
        }
    }

    #[test]
    fn new_password_exists_before_config_commit_without_overwriting_previous_entry() {
        let (config, id, previous, vault) = fixture();
        let outcome = commit(
            config,
            Some(CredentialEdit::Profile(ProfileCredentials {
                id,
                destination: CredentialChange::Store(Secret::new("new password".into())),
                route_password: None,
            })),
            &vault,
            |candidate| {
                let reference = candidate.profiles[0].connection.credential_ref().unwrap();
                assert_ne!(reference, previous);
                assert_eq!(vault.get(reference).unwrap().expose(), "new password");
                assert_eq!(vault.get(previous).unwrap().expose(), "previous password");
                Ok(())
            },
        );
        assert!(outcome.result.is_ok());
        assert!(outcome.unused_credentials.is_empty());
        assert_eq!(vault.entries.borrow().len(), 2);
    }

    #[test]
    fn failed_or_uncertain_writes_keep_old_secret_and_classify_new_reference_for_cleanup() {
        for stage in 0..3 {
            let (config, id, previous, mut vault) = fixture();
            vault.fail_write = stage == 0;
            let outcome = commit(
                config,
                Some(CredentialEdit::Profile(ProfileCredentials {
                    id,
                    destination: CredentialChange::Store(Secret::new("new password".into())),
                    route_password: None,
                })),
                &vault,
                |_| {
                    assert_ne!(
                        stage, 0,
                        "unconfirmed vault writes must not commit a reference"
                    );
                    let error = std::io::Error::other("injected failure");
                    Err(if stage == 1 {
                        ConfigError::Io(error)
                    } else {
                        ConfigError::CommitUncertain(error)
                    })
                },
            );
            assert!(outcome.result.is_err());
            assert_eq!(vault.get(previous).unwrap().expose(), "previous password");
            if stage == 2 {
                assert!(outcome.result.unwrap_err().was_committed());
                assert!(outcome.unused_credentials.is_empty());
                let reference = outcome.config.profiles[0]
                    .connection
                    .credential_ref()
                    .unwrap();
                assert_eq!(vault.get(reference).unwrap().expose(), "new password");
            } else {
                let reference = outcome.unused_credentials[0];
                assert_ne!(reference, previous);
                vault.delete(reference).unwrap();
                assert_eq!(vault.entries.borrow().len(), 1);
            }
        }
    }

    #[test]
    fn keep_and_remove_change_only_configuration_references() {
        for remove in [false, true] {
            let (config, id, previous, vault) = fixture();
            let change = if remove {
                CredentialChange::Remove
            } else {
                CredentialChange::Keep
            };
            let outcome = commit(
                config,
                Some(CredentialEdit::Profile(ProfileCredentials {
                    id,
                    destination: change,
                    route_password: None,
                })),
                &vault,
                |candidate| {
                    assert_eq!(
                        candidate.profiles[0].connection.credential_ref(),
                        (!remove).then_some(previous)
                    );
                    Ok(())
                },
            );
            assert!(outcome.result.is_ok());
            assert!(outcome.unused_credentials.is_empty());
            assert_eq!(vault.entries.borrow().len(), 1);
        }
    }
}
