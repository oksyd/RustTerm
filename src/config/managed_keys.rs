//! Device-encrypted SSH identities. Connection settings contain only their IDs.
use super::{
    ConfigLock, CredentialRef, CredentialStore, ProcessCredentialStore, Secret, Uuid, storage,
};
use crate::{
    config_sync::crypto,
    i18n::{messages as key, tr},
};
use anyhow::{Context as _, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};
use zeroize::Zeroizing;

pub(crate) const MAX_KEY_BYTES: u64 = 1024 * 1024;
static WRITER: Mutex<()> = Mutex::new(());

pub enum KeyExport<'a> {
    Original,
    Unencrypted { passphrase: Option<&'a str> },
}

#[derive(Clone)]
pub struct ManagedKeys {
    directory: PathBuf,
}

impl ManagedKeys {
    pub fn new(config: &Path) -> Self {
        Self {
            directory: config.join("keys"),
        }
    }

    pub fn import(&self, path: &Path) -> Result<Uuid> {
        let bytes = read_key_file(path)?;
        let id = content_id(&bytes);
        self.restore(id, &bytes)?;
        Ok(id)
    }

    pub fn read(&self, id: Uuid) -> Result<Zeroizing<Vec<u8>>> {
        self.read_with(id, &ProcessCredentialStore::for_managed_keys())
    }

    pub fn contains(&self, id: Uuid) -> Result<bool> {
        match fs::symlink_metadata(self.file(id)) {
            Ok(metadata) => {
                ensure!(metadata.is_file(), tr(key::CONNECTIONS_MANAGED_KEY_INVALID));
                Ok(true)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    pub fn restore(&self, id: Uuid, original: &[u8]) -> Result<()> {
        self.restore_with(id, original, &ProcessCredentialStore::for_managed_keys())
    }

    pub fn export(
        &self,
        id: Uuid,
        mode: KeyExport<'_>,
        destination: &Path,
        authorized: impl Fn() -> bool,
    ) -> Result<()> {
        let original = self.read(id)?;
        write_export(&original, mode, destination, authorized)
    }

    fn checked_directory(&self) -> Result<()> {
        storage::ensure_directory(&self.directory)?;
        ensure!(
            fs::symlink_metadata(&self.directory)?.is_dir(),
            tr(key::CONNECTIONS_MANAGED_KEY_DEVICE_ERROR)
        );
        Ok(())
    }

    fn file(&self, id: Uuid) -> PathBuf {
        self.directory.join(format!("{id}.enc"))
    }

    fn restore_with(&self, id: Uuid, original: &[u8], store: &impl CredentialStore) -> Result<()> {
        validate_original(id, original)?;
        self.checked_directory()?;
        let _writer = WRITER.lock().unwrap_or_else(|e| e.into_inner());
        let _lock = ConfigLock::acquire(&self.directory)?;
        if self.file(id).try_exists()? {
            ensure!(
                self.read_with(id, store)?.as_slice() == original,
                tr(key::CONNECTIONS_MANAGED_KEY_INVALID)
            );
            return Ok(());
        }
        let secret = self.device_key(store, true)?;
        let encrypted = crypto::seal(&secret, &context(id), original)?;
        storage::write_atomic(&self.file(id), STANDARD.encode(encrypted).as_bytes())?;
        Ok(())
    }

    fn read_with(&self, id: Uuid, store: &impl CredentialStore) -> Result<Zeroizing<Vec<u8>>> {
        self.checked_directory()?;
        let encoded = storage::read_optional(&self.file(id))?
            .context(tr(key::CONNECTIONS_MANAGED_KEY_MISSING))?;
        let secret = self.device_key(store, false)?;
        let plain = crypto::open(&secret, &context(id), &STANDARD.decode(encoded)?)?;
        ensure!(
            id == content_id(&plain),
            tr(key::CONNECTIONS_MANAGED_KEY_INVALID)
        );
        Ok(plain)
    }

    fn device_key(
        &self,
        store: &impl CredentialStore,
        create: bool,
    ) -> Result<Zeroizing<[u8; 32]>> {
        let path = self.directory.join("device-key-id");
        let mut key = Zeroizing::new([0; 32]);
        if let Some(id) = storage::read_optional(&path)? {
            let reference = CredentialRef(
                Uuid::parse_str(&id).context(tr(key::CONNECTIONS_MANAGED_KEY_DEVICE_ERROR))?,
            );
            let stored = store
                .get(reference)
                .context(tr(key::CONNECTIONS_MANAGED_KEY_DEVICE_ERROR))?;
            ensure!(
                STANDARD
                    .decode_slice(stored.expose(), key.as_mut())
                    .context(tr(key::CONNECTIONS_MANAGED_KEY_DEVICE_ERROR))?
                    == 32,
                tr(key::CONNECTIONS_MANAGED_KEY_DEVICE_ERROR)
            );
        } else {
            ensure!(create, tr(key::CONNECTIONS_MANAGED_KEY_DEVICE_ERROR));
            rustls::crypto::ring::default_provider()
                .secure_random
                .fill(key.as_mut())
                .map_err(|_| anyhow::anyhow!(tr(key::CONNECTIONS_MANAGED_KEY_DEVICE_ERROR)))?;
            let reference = CredentialRef::new();
            store.set(reference, &Secret::new(STANDARD.encode(key.as_slice())))?;
            if let Err(error) = storage::write_atomic(&path, reference.0.to_string().as_bytes()) {
                if !matches!(error, super::ConfigError::CommitUncertain(_)) {
                    let _ = store.delete(reference);
                }
                return Err(error.into());
            }
        }
        Ok(key)
    }
}

pub(crate) fn validate_original(id: Uuid, original: &[u8]) -> Result<()> {
    ensure!(
        original.len() as u64 <= MAX_KEY_BYTES,
        tr(key::CONNECTIONS_THE_PRIVATE_KEY_FILE_EXCEEDS_THE_1_MIB_LIMIT)
    );
    ensure!(
        id == content_id(original),
        tr(key::CONNECTIONS_MANAGED_KEY_INVALID)
    );
    // Parse the key without changing its native encryption, comment or original encoding.
    if let Err(error) = decode_key(original, None)
        && !matches!(
            error.downcast_ref::<russh::keys::Error>(),
            Some(russh::keys::Error::KeyIsEncrypted)
        )
    {
        return Err(error);
    }
    Ok(())
}

fn context(id: Uuid) -> Vec<u8> {
    [b"rustterm/managed-ssh-key/v1/".as_slice(), id.as_bytes()].concat()
}

pub(crate) fn content_id(bytes: &[u8]) -> Uuid {
    let hash = Sha256::digest(bytes);
    let mut id = [0; 16];
    id.copy_from_slice(&hash[..16]);
    uuid::Builder::from_custom_bytes(id).into_uuid()
}

pub(crate) fn read_key_file(path: &Path) -> Result<Zeroizing<Vec<u8>>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    let file = options
        .open(path)
        .context(tr(key::CONNECTIONS_CANNOT_OPEN_THE_PRIVATE_KEY_FILE))?;
    let metadata = file
        .metadata()
        .context(tr(key::CONNECTIONS_CANNOT_INSPECT_THE_PRIVATE_KEY_FILE))?;
    ensure!(
        metadata.is_file(),
        tr(key::CONNECTIONS_THE_PRIVATE_KEY_MUST_BE_A_REGULAR_FILE)
    );
    ensure!(
        metadata.len() <= MAX_KEY_BYTES,
        tr(key::CONNECTIONS_THE_PRIVATE_KEY_FILE_EXCEEDS_THE_1_MIB_LIMIT)
    );
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(MAX_KEY_BYTES + 1)
        .read_to_end(&mut bytes)
        .context(tr(key::CONNECTIONS_CANNOT_READ_THE_PRIVATE_KEY_FILE))?;
    ensure!(
        bytes.len() as u64 <= MAX_KEY_BYTES,
        tr(key::CONNECTIONS_THE_PRIVATE_KEY_FILE_EXCEEDS_THE_1_MIB_LIMIT)
    );
    Ok(bytes)
}

pub(crate) fn decode_key(
    bytes: &[u8],
    passphrase: Option<&str>,
) -> Result<russh::keys::PrivateKey> {
    let text = std::str::from_utf8(bytes)
        .context(tr(key::CONNECTIONS_INVALID_PRIVATE_KEY_FILE_ENCODING))?;
    if passphrase.is_none()
        && text
            .trim_start()
            .starts_with("-----BEGIN ENCRYPTED PRIVATE KEY-----")
    {
        let (label, der) = pkcs8::SecretDocument::from_pem(text.trim())?;
        ensure!(
            label == "ENCRYPTED PRIVATE KEY",
            tr(key::CONNECTIONS_INVALID_PRIVATE_KEY_FORMAT_OR_PASSPHRASE)
        );
        der.decode_msg::<pkcs8::EncryptedPrivateKeyInfoRef<'_>>()?;
        return Err(russh::keys::Error::KeyIsEncrypted.into());
    }
    russh::keys::decode_secret_key(text, passphrase).context(tr(
        key::CONNECTIONS_INVALID_PRIVATE_KEY_FORMAT_OR_PASSPHRASE,
    ))
}

fn write_export(
    original: &[u8],
    mode: KeyExport<'_>,
    destination: &Path,
    authorized: impl Fn() -> bool,
) -> Result<()> {
    let parent = destination.parent().context("Missing export directory")?;
    let unencrypted;
    let bytes = match mode {
        KeyExport::Original => original,
        KeyExport::Unencrypted { passphrase } => {
            let private = decode_key(original, passphrase)?;
            unencrypted = private.to_openssh(ssh_key::LineEnding::LF)?;
            unencrypted.as_bytes()
        }
    };
    ensure!(authorized(), tr(key::CONNECTIONS_CONNECTION_CANCELLED));
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    ensure!(authorized(), tr(key::CONNECTIONS_CONNECTION_CANCELLED));
    temporary.persist_noclobber(destination)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::credentials::CredentialError;
    use std::{cell::RefCell, collections::HashMap};
    #[derive(Default)]
    struct MemoryStore(RefCell<HashMap<CredentialRef, String>>);
    impl CredentialStore for MemoryStore {
        fn get(&self, id: CredentialRef) -> Result<Secret, CredentialError> {
            self.0
                .borrow()
                .get(&id)
                .cloned()
                .map(Secret::new)
                .ok_or(CredentialError::Missing)
        }
        fn set(&self, id: CredentialRef, secret: &Secret) -> Result<(), CredentialError> {
            self.0.borrow_mut().insert(id, secret.expose().into());
            Ok(())
        }
        fn delete(&self, id: CredentialRef) -> Result<(), CredentialError> {
            self.0.borrow_mut().remove(&id);
            Ok(())
        }
    }
    #[test]
    fn a_lost_device_key_preserves_existing_data_and_allows_restore_into_a_fresh_directory() {
        let key =
            ssh_key::PrivateKey::random(&mut rand::rng(), ssh_key::Algorithm::Ed25519).unwrap();
        let original = key.to_openssh(ssh_key::LineEnding::LF).unwrap();
        let id = content_id(original.as_bytes());
        let home = tempfile::tempdir().unwrap();
        let old = ManagedKeys::new(&home.path().join("original"));
        let ring = MemoryStore::default();
        old.restore_with(id, original.as_bytes(), &ring).unwrap();
        let encrypted = fs::read(old.file(id)).unwrap();
        let marker = fs::read(old.directory.join("device-key-id")).unwrap();
        ring.0.borrow_mut().clear();
        let error = old
            .restore_with(id, original.as_bytes(), &ring)
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            tr(key::CONNECTIONS_MANAGED_KEY_DEVICE_ERROR)
        );
        assert_eq!(fs::read(old.file(id)).unwrap(), encrypted);
        assert_eq!(
            fs::read(old.directory.join("device-key-id")).unwrap(),
            marker
        );
        assert!(ring.0.borrow().is_empty());
        let fresh = ManagedKeys::new(&home.path().join("restored"));
        fresh.restore_with(id, original.as_bytes(), &ring).unwrap();
        assert_eq!(
            fresh.read_with(id, &ring).unwrap().as_slice(),
            original.as_bytes()
        );
    }

    #[test]
    fn invalid_encrypted_pkcs8_does_not_create_any_key_material() {
        let bytes =
            b"-----BEGIN ENCRYPTED PRIVATE KEY-----\nMAMCAQE=\n-----END ENCRYPTED PRIVATE KEY-----";
        let home = tempfile::tempdir().unwrap();
        let keys = ManagedKeys::new(home.path());
        let ring = MemoryStore::default();
        assert!(keys.restore_with(content_id(bytes), bytes, &ring).is_err());
        assert!(!keys.directory.exists());
        assert!(ring.0.borrow().is_empty());
    }

    #[test]
    fn restoring_a_managed_identity_encrypts_for_each_device_and_keeps_native_passphrase() {
        let key =
            ssh_key::PrivateKey::random(&mut rand::rng(), ssh_key::Algorithm::Ed25519).unwrap();
        let protected = key
            .encrypt(&mut rand::rng(), b"example passphrase")
            .unwrap();
        let original = protected.to_openssh(ssh_key::LineEnding::LF).unwrap();
        let id = content_id(original.as_bytes());
        let home = tempfile::tempdir().unwrap();
        let old = ManagedKeys::new(&home.path().join("old"));
        let new = ManagedKeys::new(&home.path().join("new"));
        let ring = MemoryStore::default();
        old.restore_with(id, original.as_bytes(), &ring).unwrap();
        let encrypted = fs::read_to_string(old.file(id)).unwrap();
        old.restore_with(id, original.as_bytes(), &ring).unwrap();
        assert_eq!(fs::read_to_string(old.file(id)).unwrap(), encrypted);
        assert!(
            !STANDARD
                .decode(&encrypted)
                .unwrap()
                .windows(16)
                .any(|s| s == b"OPENSSH PRIVATE ")
        );
        let bytes = old.read_with(id, &ring).unwrap();
        new.restore_with(id, &bytes, &ring).unwrap();
        assert_ne!(encrypted, fs::read_to_string(new.file(id)).unwrap());
        assert_eq!(&*new.read_with(id, &ring).unwrap(), original.as_bytes());
        assert!(decode_key(&bytes, None).is_err());
        assert_eq!(
            decode_key(&bytes, Some("example passphrase"))
                .unwrap()
                .public_key(),
            key.public_key()
        );
        let exported = home.path().join("export");
        write_export(&bytes, KeyExport::Original, &exported, || true).unwrap();
        assert_eq!(fs::read(&exported).unwrap(), original.as_bytes());
        assert!(
            write_export(
                &bytes,
                KeyExport::Unencrypted {
                    passphrase: Some("example passphrase")
                },
                &exported,
                || true
            )
            .is_err()
        );
        fs::remove_file(&exported).unwrap();
        assert!(
            write_export(
                &bytes,
                KeyExport::Unencrypted {
                    passphrase: Some("incorrect")
                },
                &exported,
                || true
            )
            .is_err()
        );
        assert!(!exported.exists());
        assert!(write_export(&bytes, KeyExport::Original, &exported, || false).is_err());
        assert!(!exported.exists());
        write_export(
            &bytes,
            KeyExport::Unencrypted {
                passphrase: Some("example passphrase"),
            },
            &exported,
            || true,
        )
        .unwrap();
        assert_eq!(
            decode_key(&fs::read(&exported).unwrap(), None)
                .unwrap()
                .public_key(),
            key.public_key()
        );
        fs::write(new.file(id), encrypted).unwrap();
        assert!(new.read_with(id, &ring).is_err());
    }
}
