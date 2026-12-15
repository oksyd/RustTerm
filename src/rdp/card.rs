//! Certificate selection uses public PKCS#11 objects. SSPI performs PKINIT
//! on the physical card and encodes TSSmartCardCreds (MS-CSSP 2.2.1.2.2).
use super::{RdpConfig, RdpError, Result, Secret, tls};
use cryptoki::{
    context::{CInitializeArgs, CInitializeFlags, Pkcs11},
    object::{Attribute, AttributeType, CertificateType, ObjectClass},
};
use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};
use x509_cert::der::Decode;

// OpenSC's initialize/finalize applies to the process, including SSPI's
// signing operation. An inventory refresh must not finalize an active login.
static MODULE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn provider() -> Option<PathBuf> {
    #[cfg(windows)]
    let mut paths = std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .map(|p| p.join(r"OpenSC Project\OpenSC\pkcs11\opensc-pkcs11.dll"))
        .into_iter();
    #[cfg(not(windows))]
    let mut paths = [
        "/usr/lib/x86_64-linux-gnu/opensc-pkcs11.so",
        "/usr/lib/aarch64-linux-gnu/opensc-pkcs11.so",
        "/usr/lib/opensc-pkcs11.so",
        "/usr/lib64/opensc-pkcs11.so",
        "/usr/lib/pkcs11/opensc-pkcs11.so",
        "/usr/lib64/pkcs11/opensc-pkcs11.so",
    ]
    .into_iter()
    .map(PathBuf::from);
    paths.find(|p| p.is_absolute() && p.is_file())
}

#[derive(Clone)]
struct Card {
    reader: String,
    der: Vec<u8>,
}
impl Card {
    fn certificate(&self) -> Option<x509_cert::Certificate> {
        let cert = x509_cert::Certificate::from_der(&self.der).ok()?;
        let validity = cert.tbs_certificate().validity();
        (validity.not_before.to_system_time()..=validity.not_after.to_system_time())
            .contains(&SystemTime::now())
            .then_some(cert)
    }
    fn identity(&self, username: String, pin: &Secret, path: PathBuf) -> Result<sspi::Credentials> {
        if pin.expose().is_empty()
            || pin.expose().len() > 255
            || pin.expose().contains('\0')
            || !pin.expose().is_ascii()
        {
            return Err(RdpError::Authentication);
        }
        let cert = self.certificate().ok_or(RdpError::CardUnavailable)?;
        let algorithm = cert
            .tbs_certificate()
            .subject_public_key_info()
            .algorithm
            .oid;
        let csp_name = match algorithm.to_string().as_str() {
            "1.2.840.113549.1.1.1" => "Microsoft Base Smart Card Crypto Provider",
            "1.2.840.10045.2.1" => "Microsoft Smart Card Key Storage Provider",
            _ => return Err(RdpError::CardUnavailable),
        };
        let certificate = sspi::CertificateRaw::try_from(self.der.clone())
            .map_err(|_| RdpError::CardUnavailable)?;
        Ok(sspi::SmartCardIdentity {
            username,
            certificate: certificate.into(),
            ca_cert: None,
            reader_name: self.reader.clone(),
            card_name: None,
            container_name: None,
            csp_name: csp_name.to_owned(),
            pin: pin.expose().as_bytes().to_vec().into(),
            private_key: None,
            scard_type: sspi::SmartCardType::SystemProvided {
                pkcs11_module_path: path,
            },
        }
        .into())
    }
}
fn inventory(path: &Path) -> cryptoki::error::Result<Vec<Card>> {
    let module = Pkcs11::new(path)?;
    module.initialize(CInitializeArgs::new(CInitializeFlags::OS_LOCKING_OK))?;
    let mut cards = Vec::new();
    let result = module.get_slots_with_token();
    if let Ok(slots) = &result {
        for slot in slots.iter().take(32) {
            let Ok(info) = module.get_slot_info(*slot) else {
                continue;
            };
            let Ok(session) = module.open_ro_session(*slot) else {
                continue;
            };
            let Ok(objects) = session.find_objects(&[
                Attribute::Class(ObjectClass::CERTIFICATE),
                Attribute::CertificateType(CertificateType::X_509),
            ]) else {
                continue;
            };
            for object in objects.into_iter().take(64) {
                let Ok(mut attrs) = session.get_attributes(object, &[AttributeType::Value]) else {
                    continue;
                };
                if let Some(Attribute::Value(der)) = attrs.pop()
                    && der.len() <= 65536
                {
                    cards.push(Card {
                        reader: info.slot_description().to_owned(),
                        der,
                    });
                }
            }
        }
    }
    module.finalize()?;
    result.map(|_| cards)
}

fn select<'a>(cards: &'a [Card], fingerprint: &str) -> Result<&'a Card> {
    let mut matches = cards
        .iter()
        .filter(|v| tls::fingerprint(&v.der).eq_ignore_ascii_case(fingerprint));
    let first = matches.next().ok_or(RdpError::CardUnavailable)?;
    if matches.next().is_some() {
        return Err(RdpError::CardUnavailable);
    }
    Ok(first)
}

/// List valid public certificates without requesting a PIN. Call off the UI thread.
pub fn smart_card_certificates() -> Vec<(String, String)> {
    let Ok(_access) = MODULE.try_lock() else {
        return vec![];
    };
    let Some(cards) = provider().and_then(|p| inventory(&p).ok()) else {
        return vec![];
    };
    cards
        .iter()
        .filter_map(|card| {
            let cert = card.certificate()?;
            let id = tls::fingerprint(&card.der);
            let label = format!(
                "{} · {} · {}",
                card.reader,
                cert.tbs_certificate().subject(),
                &id[..12]
            );
            Some((id, label))
        })
        .collect()
}

pub(super) async fn credential(
    config: &RdpConfig,
    pin: &Secret,
) -> Result<(sspi::Credentials, tokio::sync::MutexGuard<'static, ()>)> {
    if !config.smart_card {
        return Err(RdpError::CardUnavailable);
    }
    let id = config
        .security
        .card_certificate
        .as_deref()
        .ok_or(RdpError::InvalidConfig)?;
    let guard = MODULE.lock().await;
    let (path, cards, guard) = tokio::task::spawn_blocking(move || {
        let path = provider().ok_or(RdpError::CardUnavailable)?;
        let cards = inventory(&path).map_err(|_| RdpError::CardUnavailable)?;
        Ok::<_, RdpError>((path, cards, guard))
    })
    .await
    .map_err(|_| RdpError::Runtime)??;
    let username = if config.username.contains('@') {
        config.username.clone()
    } else if let Some((domain, user)) = config.username.split_once('\\') {
        format!("{user}@{domain}")
    } else {
        format!(
            "{}@{}",
            config.username,
            config.domain.as_ref().ok_or(RdpError::InvalidConfig)?
        )
    };
    Ok((select(&cards, id)?.identity(username, pin, path)?, guard))
}
#[cfg(test)]
mod tests {
    use super::*;
    use rustls::pki_types::{CertificateDer, pem::PemObject};
    #[test]
    fn selected_smart_card_is_rechecked_before_signing_and_not_replaced_by_another_card() {
        let der = CertificateDer::from_pem_slice(include_bytes!(
            "../../tests/fixtures/elasticsearch/server.pem"
        ))
        .unwrap()
        .to_vec();
        let hash = tls::fingerprint(&der);
        let card = Card {
            reader: "Reader A".into(),
            der,
        };
        let matching = [card.clone()];
        let pin = Secret::new("123456".into());
        let selected = select(&matching, &hash).unwrap();
        let creds = selected
            .identity("user@example.org".into(), &pin, PathBuf::from("fixture"))
            .unwrap();
        let sspi::Credentials::SmartCard(card_credential) = creds else {
            panic!()
        };
        assert_eq!(card_credential.reader_name, "Reader A");
        assert!(card_credential.private_key.is_none());
        assert!(!format!("{card_credential:?}").contains("123456"));
        assert!(select(&matching, &"ff".repeat(32)).is_err());
        assert!(select(&[card.clone(), card], &hash).is_err());
        assert!(
            selected
                .identity(
                    "user@example.org".into(),
                    &Secret::new(String::new()),
                    PathBuf::new()
                )
                .is_err()
        );
    }
}
