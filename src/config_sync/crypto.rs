use crate::i18n::{messages as key, tr};
use anyhow::{Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use zeroize::Zeroizing;

const NONCE_BYTES: usize = 24;
const RECOVERY_PREFIX: &str = "rt1-";

pub(crate) fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    rustls::crypto::ring::default_provider()
        .secure_random
        .fill(&mut bytes)
        .map_err(|_| anyhow!("System random generator unavailable"))?;
    Ok(bytes)
}

/// The caller supplies an object-specific authenticated context, never shared across uses.
pub fn seal(key: &[u8; 32], context: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
    let nonce = random::<NONCE_BYTES>()?;
    let encrypted = XChaCha20Poly1305::new(key.into())
        .encrypt(
            &XNonce::from(nonce),
            Payload {
                msg: plaintext,
                aad: context,
            },
        )
        .map_err(|_| anyhow!("Could not encrypt data"))?;
    let mut result = Vec::with_capacity(NONCE_BYTES + encrypted.len());
    result.extend_from_slice(&nonce);
    result.extend_from_slice(&encrypted);
    Ok(result)
}

pub fn open(key: &[u8; 32], context: &[u8], ciphertext: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let (nonce, data) = ciphertext
        .split_first_chunk::<NONCE_BYTES>()
        .ok_or_else(|| anyhow!("Invalid encrypted data"))?;
    XChaCha20Poly1305::new(key.into())
        .decrypt(
            &XNonce::from(*nonce),
            Payload {
                msg: data,
                aad: context,
            },
        )
        .map(Zeroizing::new)
        .map_err(|_| anyhow!(tr(key::SYNC_ERROR_BACKUP_AUTHENTICATION)))
}

pub(super) fn wrap(key: &[u8; 32], password: &str) -> Result<Vec<u8>> {
    ensure!(!password.is_empty(), "A password is required");
    let mut recipient = age::scrypt::Recipient::new(password.to_owned().into());
    // A fixed cost is portable across faster and slower machines and bounds memory on input.
    recipient.set_work_factor(if cfg!(test) { 10 } else { 17 });
    Ok(age::encrypt(&recipient, key)?)
}

pub(super) fn unwrap_key(wrapped: &[u8], password: &str) -> Result<Zeroizing<[u8; 32]>> {
    ensure!(wrapped.len() <= 4096, "Invalid encrypted key");
    let mut identity = age::scrypt::Identity::new(password.to_owned().into());
    identity.set_max_work_factor(17);
    let bytes = Zeroizing::new(
        age::decrypt(&identity, wrapped)
            .map_err(|_| anyhow!(tr(key::SYNC_ERROR_BACKUP_PASSWORD)))?,
    );
    Ok(Zeroizing::new(
        bytes
            .as_slice()
            .try_into()
            .map_err(|_| anyhow!("Invalid sync key"))?,
    ))
}

pub(super) fn recovery(key: &[u8; 32]) -> Zeroizing<String> {
    let mut text = Zeroizing::new(String::from(RECOVERY_PREFIX));
    URL_SAFE_NO_PAD.encode_string(key, &mut text);
    text
}

pub(super) fn parse_recovery(secret: &str) -> Option<Zeroizing<[u8; 32]>> {
    let value = secret.strip_prefix(RECOVERY_PREFIX)?;
    let mut bytes = Zeroizing::new([0; 32]);
    (URL_SAFE_NO_PAD.decode_slice(value, bytes.as_mut()).ok()? == bytes.len()).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ciphertext_is_randomized_authenticated_and_bound_to_its_purpose() {
        let key = [7; 32];
        let data = b"private configuration";
        let mut encoded = seal(&key, b"snapshot", data).unwrap();
        assert_eq!(&**open(&key, b"snapshot", &encoded).unwrap(), data);
        assert_ne!(encoded, seal(&key, b"snapshot", data).unwrap());
        assert!(!encoded.windows(data.len()).any(|bytes| bytes == data));
        assert!(open(&key, b"managed key", &encoded).is_err());
        assert!(open(&[0; 32], b"snapshot", &encoded).is_err());
        *encoded.last_mut().unwrap() ^= 1;
        assert!(open(&key, b"snapshot", &encoded).is_err());
        assert!(open(&key, b"snapshot", &[]).is_err());
    }
}
