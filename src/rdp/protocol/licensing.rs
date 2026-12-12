//! MS-RDPELE client storage. Only authenticated peers that actually request
//! a CAL trigger vault access. A locked vault must never mint a new device ID.
use super::{RdpConfig, RdpError};
use crate::{
    config::{
        ConfigError, ConfigLock, CredentialRef, CredentialStore, ProcessCredentialStore, Secret,
        storage,
    },
    config_sync::crypto,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rustrdp::connection::licensing::{IssuedLicense, LicenseEntropy, LicenseIdentity};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

// MS-RDPELE 2.2.2.2. Zero for an unspecified platform/vendor. Do not
// advertise Microsoft's client image ID or change the ID on application updates.
const PLATFORM_ID: u32 = 0;

pub(super) struct Store {
    directory: PathBuf,
    identity: LicenseIdentity,
    key: Zeroizing<[u8; 32]>,
    context: [u8; 32],
}

// ConfigLock normally fails fast. Two sessions started together may briefly
// need the same writer while the OS vault provisions the installation.
fn writer(directory: &Path) -> Result<ConfigLock, ConfigError> {
    use std::time::{Duration, Instant};
    let start = Instant::now();
    loop {
        match ConfigLock::acquire(directory) {
            Err(ConfigError::AlreadyRunning) if start.elapsed() < Duration::from_secs(5) => {
                std::thread::sleep(Duration::from_millis(25));
            }
            result => return result,
        }
    }
}

fn installation(
    directory: &Path,
    vault: &impl CredentialStore,
) -> anyhow::Result<Zeroizing<[u8; 48]>> {
    let reference_path = directory.join("client");
    let read = |id: &str| -> anyhow::Result<_> {
        let secret = vault.get(CredentialRef(uuid::Uuid::parse_str(id)?))?;
        let mut bytes = Zeroizing::new([0; 48]);
        let n = URL_SAFE_NO_PAD.decode_slice(secret.expose(), bytes.as_mut_slice())?;
        anyhow::ensure!(n == bytes.len(), "invalid licensing identity");
        Ok(bytes)
    };
    if let Some(id) = storage::read_optional(&reference_path)? {
        return read(&id);
    }
    let _guard = writer(directory)?;
    if let Some(id) = storage::read_optional(&reference_path)? {
        return read(&id);
    }
    // Only the random vault reference goes to disk. The first 16 bytes of
    // independent random material are the client ID; the last 32 are the AEAD key.
    let bytes = Zeroizing::new(crypto::random::<48>()?);
    let reference = CredentialRef::new();
    vault.set(
        reference,
        &Secret::new(URL_SAFE_NO_PAD.encode(bytes.as_slice())),
    )?;
    if let Err(error) = storage::write_atomic(&reference_path, reference.0.to_string().as_bytes()) {
        if !matches!(error, ConfigError::CommitUncertain(_)) {
            let _ = vault.delete(reference);
        }
        return Err(error.into());
    }
    Ok(bytes)
}

impl Store {
    fn open(
        state: &Path,
        vault: &impl CredentialStore,
        config: &RdpConfig,
        cert: &str,
    ) -> anyhow::Result<Self> {
        let directory = state.join("rdp-licenses-v1");
        let bytes = installation(&directory, vault)?;
        let (hardware, key) = bytes.split_at(16);
        let identity = LicenseIdentity {
            platform_id: PLATFORM_ID,
            hardware_id: hardware.try_into()?,
        };
        let context = Sha256::digest(serde_json::to_vec(&(
            "rustterm-rds-license-v1",
            identity.platform_id,
            identity.hardware_id,
            cert,
            &config.host,
            config.port,
            &config.domain,
            &config.username,
            config.ssh_profile,
            &config.vpn,
            &config.gateway,
            &config.broker_targets,
        ))?)
        .into();
        Ok(Self {
            directory,
            identity,
            key: Zeroizing::new(key.try_into()?),
            context,
        })
    }

    fn path(&self) -> PathBuf {
        self.directory
            .join(format!("{}.cal", URL_SAFE_NO_PAD.encode(self.context)))
    }

    fn load(&self) -> anyhow::Result<Option<IssuedLicense>> {
        let Some(encoded) = storage::read_optional(&self.path())? else {
            return Ok(None);
        };
        anyhow::ensure!(encoded.len() <= 90_000, "oversized license record");
        let encrypted = URL_SAFE_NO_PAD.decode(encoded)?;
        let plain = crypto::open(&self.key, &self.context, &encrypted)?;
        Ok(Some(IssuedLicense::from_bytes(&plain)?))
    }

    fn save(&self, cal: &IssuedLicense) -> anyhow::Result<()> {
        let encoded =
            URL_SAFE_NO_PAD.encode(crypto::seal(&self.key, &self.context, &cal.to_bytes()?)?);
        let _lock = writer(&self.directory)?;
        storage::write_atomic(&self.path(), encoded.as_bytes())?;
        Ok(())
    }

    pub(super) async fn prepare(
        state: Option<&Path>,
        config: &RdpConfig,
        certificate: &str,
        connector: &mut rustrdp::Connector,
    ) -> super::Result<Self> {
        let directory = state.ok_or(RdpError::LicenseStore)?.to_owned();
        let config = config.clone();
        let cert = certificate.to_owned();
        let (store, cached, entropy) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let store = Self::open(
                &directory,
                &ProcessCredentialStore::for_rdp_licenses(),
                &config,
                &cert,
            )?;
            let cached = store.load()?;
            let entropy = LicenseEntropy::new(crypto::random()?, crypto::random()?);
            Ok((store, cached, entropy))
        })
        .await
        .map_err(|_| RdpError::LicenseStore)?
        .map_err(|_| RdpError::LicenseStore)?;
        connector.configure_licensing(store.identity.clone(), entropy, cached)?;
        Ok(store)
    }

    pub(super) async fn persist(self, license: IssuedLicense) -> super::Result<()> {
        tokio::task::spawn_blocking(move || self.save(&license))
            .await
            .map_err(|_| RdpError::LicenseWrite)?
            .map_err(|_| RdpError::LicenseWrite)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CredentialRef, CredentialStore, Secret, credentials::CredentialError};
    use std::cell::RefCell;

    #[derive(Default)]
    struct Vault(RefCell<Option<(CredentialRef, String)>>);

    impl CredentialStore for Vault {
        fn get(&self, reference: CredentialRef) -> Result<Secret, CredentialError> {
            self.0
                .borrow()
                .as_ref()
                .filter(|(id, _)| *id == reference)
                .map(|(_, s)| Secret::new(s.clone()))
                .ok_or(CredentialError::Missing)
        }
        fn set(&self, reference: CredentialRef, secret: &Secret) -> Result<(), CredentialError> {
            self.0
                .replace(Some((reference, secret.expose().to_owned())));
            Ok(())
        }
        fn delete(&self, _: CredentialRef) -> Result<(), CredentialError> {
            self.0.replace(None);
            Ok(())
        }
    }

    fn cal() -> IssuedLicense {
        IssuedLicense {
            version: 42,
            company_name: "Issuer".into(),
            product_id: "RDS".into(),
            scope: vec![0xff],
            data: b"opaque client license material".to_vec(),
        }
    }

    #[test]
    fn reconnect_can_read_a_cal_while_another_session_holds_the_writer_lock() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::default();
        let config = RdpConfig::default();
        let first = Store::open(dir.path(), &vault, &config, "cert").unwrap();
        first.save(&cal()).unwrap();
        let _writer = ConfigLock::acquire(&first.directory).unwrap();
        let second = Store::open(dir.path(), &vault, &config, "cert").unwrap();
        assert_eq!(second.load().unwrap(), Some(cal()));
        assert!(first.identity == second.identity);
    }

    #[test]
    fn device_identity_survives_reconnect_and_cal_is_encrypted_and_bound_to_the_peer() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::default();
        let config = RdpConfig {
            username: "operator".into(),
            host: "server.example".into(),
            ..Default::default()
        };
        let open =
            |config: &RdpConfig, cert: &str| Store::open(dir.path(), &vault, config, cert).unwrap();
        let first = open(&config, "cert");
        assert!(first.load().unwrap().is_none());
        first.save(&cal()).unwrap();
        let encoded = std::fs::read_to_string(first.path()).unwrap();
        let bytes = URL_SAFE_NO_PAD.decode(&encoded).unwrap();
        assert!(!bytes.windows(cal().data.len()).any(|w| w == cal().data));
        let second = open(&config, "cert");
        assert!(first.identity == second.identity);
        assert_eq!(second.load().unwrap(), Some(cal()));
        let other = RdpConfig {
            username: "other".into(),
            ..config.clone()
        };
        let tunnel = RdpConfig {
            ssh_profile: Some(uuid::Uuid::new_v4()),
            ..config.clone()
        };
        for foreign in [
            open(&other, "cert"),
            open(&config, "newcert"),
            open(&tunnel, "cert"),
        ] {
            assert_ne!(foreign.path(), first.path());
            assert!(foreign.load().unwrap().is_none());
            storage::write_atomic(&foreign.path(), encoded.as_bytes()).unwrap();
            assert!(foreign.load().is_err());
        }
        let mut upgrade = cal();
        upgrade.version += 1;
        second.save(&upgrade).unwrap();
        assert_eq!(first.load().unwrap(), Some(upgrade));
        assert!(Store::open(dir.path(), &Vault::default(), &config, "cert").is_err());
        assert_eq!(first.load().unwrap().unwrap().version, 43);
    }
}
