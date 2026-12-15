//! Optional, encrypted classic and MS-RDPEGFX bitmap cache. No entry is offered before authentication.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rustrdp::{BitmapOrigin, CachedBitmap};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

use crate::{
    config::{
        ConfigLock, CredentialRef, CredentialStore, ProcessCredentialStore, RdpConfig, Secret,
        credentials::CredentialError, storage,
    },
    config_sync::crypto,
};

const TOTAL_BYTES: u64 = 32 * 1024 * 1024;
const DEVICE_KEY: CredentialRef = CredentialRef(uuid::Uuid::from_u128(
    0xdca32664_7c77_4039_ab92_01debe2af060,
));

fn identity(config: &RdpConfig, certificate: &str) -> Option<[u8; 32]> {
    let context = serde_json::to_vec(&(
        "rdp-bitmaps-v1",
        certificate,
        &config.host,
        config.port,
        &config.domain,
        &config.username,
        config.credential,
        config.ssh_profile,
        &config.vpn,
        &config.gateway,
        &config.broker_targets,
        config.color_depth,
    ))
    .ok()?;
    let mut hash = Sha256::new_with_prefix(context);
    if let Some(route) = &config.load_balance_info {
        hash.update(route.as_bytes());
    }
    #[cfg(feature = "rdp-enterprise")]
    if let Some(pdu) = config.session.preconnection().ok()? {
        hash.update(b"\0preconnection\0");
        hash.update(pdu);
    }
    Some(hash.finalize().into())
}

fn device_key(vault: &impl CredentialStore) -> Option<Zeroizing<[u8; 32]>> {
    match vault.get(DEVICE_KEY) {
        Ok(secret) => {
            let mut bytes = Zeroizing::new([0; 32]);
            let count = URL_SAFE_NO_PAD
                .decode_slice(secret.expose(), &mut *bytes)
                .ok()?;
            (count == bytes.len()).then_some(bytes)
        }
        Err(CredentialError::Missing) => {
            let key = Zeroizing::new(crypto::random::<32>().ok()?);
            vault
                .set(
                    DEVICE_KEY,
                    &Secret::new(URL_SAFE_NO_PAD.encode(key.as_slice())),
                )
                .ok()?;
            Some(key)
        }
        Err(_) => None,
    }
}

pub(super) async fn load(
    directory: &Path,
    config: &RdpConfig,
    certificate: &str,
) -> Option<(Store, Vec<CachedBitmap>)> {
    let directory = directory.join("rdp-bitmaps-v1");
    let context = identity(config, certificate)?;
    // A locked vault or a contended directory is just a cache miss.
    let read = tokio::task::spawn_blocking(move || {
        let _lock = ConfigLock::acquire(&directory).ok()?;
        let store = Store::new(
            directory,
            context,
            device_key(&ProcessCredentialStore::for_rdp_bitmaps())?,
        );
        let entries = store.load();
        Some((store, entries))
    });
    tokio::time::timeout(std::time::Duration::from_secs(1), read)
        .await
        .ok()?
        .ok()?
}

pub(super) struct Store {
    directory: PathBuf,
    context: [u8; 32],
    key: Zeroizing<[u8; 32]>,
}

impl Store {
    fn new(directory: PathBuf, context: [u8; 32], key: Zeroizing<[u8; 32]>) -> Self {
        Self {
            directory,
            context,
            key,
        }
    }

    fn path(&self) -> PathBuf {
        self.directory
            .join(format!("{}.cache", URL_SAFE_NO_PAD.encode(self.context)))
    }

    fn load(&self) -> Vec<CachedBitmap> {
        storage::read_optional(&self.path())
            .ok()
            .flatten()
            .and_then(|s| URL_SAFE_NO_PAD.decode(s).ok())
            .and_then(|bytes| crypto::open(&self.key, &self.context, &bytes).ok())
            .and_then(|plain| decode(&plain))
            .unwrap_or_default()
    }

    fn save(&self, entries: Vec<CachedBitmap>) -> anyhow::Result<()> {
        let mut plain = Zeroizing::new(Vec::new());
        for item in entries {
            if plain.len() + 13 + item.pixels.len() > 4 * 1024 * 1024 {
                continue;
            }
            plain.push(match item.origin {
                BitmapOrigin::Graphics => 0,
                BitmapOrigin::Classic(depth) => depth as u8,
            });
            plain.extend(item.key.to_le_bytes());
            plain.extend(item.width.to_le_bytes());
            plain.extend(item.height.to_le_bytes());
            plain.extend(item.pixels);
        }
        let data = URL_SAFE_NO_PAD.encode(crypto::seal(&self.key, &self.context, &plain)?);
        let _lock = ConfigLock::acquire(&self.directory)?;
        let path = self.path();
        storage::write_atomic(&path, data.as_bytes())?;
        prune(
            &self.directory,
            &path,
            TOTAL_BYTES.saturating_sub(data.len() as u64),
        )
    }
}

fn decode(mut bytes: &[u8]) -> Option<Vec<CachedBitmap>> {
    let mut entries = Vec::new();
    while !bytes.is_empty() {
        let (&kind, bytes_after_kind) = bytes.split_first()?;
        let origin = match kind {
            0 => BitmapOrigin::Graphics,
            15 | 16 | 24 | 32 => BitmapOrigin::Classic(u16::from(kind)),
            _ => return None,
        };
        let (header, rest) = bytes_after_kind.split_first_chunk::<12>()?;
        let key = u64::from_le_bytes(header[..8].try_into().ok()?);
        let width = u16::from_le_bytes([header[8], header[9]]);
        let height = u16::from_le_bytes([header[10], header[11]]);
        let size = super::desktop_limits().frame_bytes(width, height).ok()?;
        let (pixels, tail) = rest.split_at_checked(size)?;
        entries.push(CachedBitmap {
            origin,
            key,
            width,
            height,
            pixels: pixels.to_vec(),
        });
        bytes = tail;
    }
    Some(entries)
}

fn prune(directory: &Path, current: &Path, mut remaining: u64) -> anyhow::Result<()> {
    let mut older = Vec::new();
    for item in std::fs::read_dir(directory)? {
        let item = item?;
        let path = item.path();
        if path != current
            && path.extension().is_some_and(|s| s == "cache")
            && item.file_type()?.is_file()
        {
            let metadata = item.metadata()?;
            older.push((metadata.modified()?, metadata.len(), path));
        }
    }
    older.sort_unstable();
    for (_, size, path) in older.into_iter().rev() {
        if size <= remaining {
            remaining -= size;
        } else {
            std::fs::remove_file(path)?;
        }
    }
    Ok(())
}

// A user close can cancel the entire protocol future without returning from run().
pub(super) struct CachedSession {
    session: rustrdp::Session,
    store: Option<Store>,
}
impl CachedSession {
    pub(super) fn new(session: rustrdp::Session, store: Option<Store>) -> Self {
        Self { session, store }
    }
}
impl std::ops::Deref for CachedSession {
    type Target = rustrdp::Session;
    fn deref(&self) -> &Self::Target {
        &self.session
    }
}
impl std::ops::DerefMut for CachedSession {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.session
    }
}
impl Drop for CachedSession {
    fn drop(&mut self) {
        let Some(store) = self.store.take() else {
            return;
        };
        let entries = self.session.take_persistent_bitmaps();
        if !entries.is_empty()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn_blocking(move || {
                let _ = store.save(entries);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypted_bitmap_cache_is_bound_to_the_server_route_and_identity() {
        let dir = tempfile::tempdir().unwrap();
        let config = RdpConfig {
            host: "desktop.example".into(),
            username: "user".into(),
            ..Default::default()
        };
        let store = |cfg: &RdpConfig, fingerprint: &str| {
            Store::new(
                dir.path().join("rdp-bitmaps-v1"),
                identity(cfg, fingerprint).unwrap(),
                Zeroizing::new([21; 32]),
            )
        };
        let original = store(&config, "cert");
        let pixels = b"private desktop!".to_vec();
        original
            .save(vec![CachedBitmap {
                key: 44,
                origin: BitmapOrigin::Classic(32),
                width: 2,
                height: 2,
                pixels: pixels.clone(),
            }])
            .unwrap();
        let data = std::fs::read(original.path()).unwrap();
        let raw = URL_SAFE_NO_PAD.decode(&data).unwrap();
        assert!(!raw.windows(pixels.len()).any(|window| window == pixels));
        let result = original.load();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].pixels, pixels);
        assert_eq!(result[0].key, 44);
        assert_eq!(result[0].origin, BitmapOrigin::Classic(32));
        let user = RdpConfig {
            username: "other".into(),
            ..config.clone()
        };
        let route = RdpConfig {
            ssh_profile: Some(uuid::Uuid::new_v4()),
            ..config.clone()
        };
        let gateway = RdpConfig {
            gateway: Some("gateway.example:443".into()),
            ..config.clone()
        };
        let broker = RdpConfig {
            broker_targets: vec!["pool.example".into()],
            ..config.clone()
        };
        for foreign in [
            store(&gateway, "cert"),
            store(&broker, "cert"),
            store(&config, "other cert"),
            store(&user, "cert"),
            store(&route, "cert"),
        ] {
            assert_ne!(foreign.path(), original.path());
            storage::write_atomic(&foreign.path(), &data).unwrap();
            assert!(foreign.load().is_empty());
        }
        storage::write_atomic(&original.path(), &data[..data.len() - 2]).unwrap();
        assert!(original.load().is_empty());
    }
}
