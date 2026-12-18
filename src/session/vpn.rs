//! A VPN lives as long as a route or one of its target streams. Concurrent
//! connections with the same saved gateway identity share one TLS login.
use super::stream::NetworkStream;
use crate::config::{CredentialStore, CstpGateway, ProcessCredentialStore, Secret};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io,
    sync::{Arc, LazyLock, Mutex, OnceLock, Weak},
};

pub(crate) type SessionSlot = tokio::sync::Mutex<Option<cstp::Session>>;
type Slot = Arc<SessionSlot>;
type LoginKey = (url::Url, String, [u8; 32]);

#[derive(Clone)]
enum Login {
    Saved,
    Probe(Option<Arc<Secret>>),
}

#[derive(Clone)]
pub struct CstpRoute {
    gateway: CstpGateway,
    login: Login,
    slot: Arc<OnceLock<Slot>>,
}

impl From<CstpGateway> for CstpRoute {
    fn from(gateway: CstpGateway) -> Self {
        Self {
            gateway,
            login: Login::Saved,
            slot: Default::default(),
        }
    }
}

impl CstpRoute {
    pub(super) fn gateway(&self) -> &CstpGateway {
        &self.gateway
    }

    pub(crate) fn for_probe(gateway: CstpGateway, password: Option<Secret>) -> Self {
        Self {
            gateway,
            login: Login::Probe(password.map(Arc::new)),
            slot: Default::default(),
        }
    }

    async fn password(&self) -> io::Result<Arc<Secret>> {
        if let Login::Probe(Some(password)) = &self.login {
            return Ok(password.clone());
        }
        let reference = self.gateway.credential.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                crate::i18n::tr(crate::i18n::messages::CONNECTIONS_ENTER_CSTP_PASSWORD),
            )
        })?;
        tokio::task::spawn_blocking(move || ProcessCredentialStore::new().get(reference))
            .await
            .map_err(io::Error::other)?
            .map(Arc::new)
            .map_err(io::Error::other)
    }

    pub(crate) async fn open(&self, host: &str, port: u16) -> Result<NetworkStream, String> {
        let (session, slot) = crate::connection_progress::Step::Vpn
            .during(self.connect())
            .await
            .map_err(vpn_error)?;
        let stream = session.open_tcp(host, port).await.map_err(vpn_error)?;
        Ok(NetworkStream::Cstp {
            stream,
            _session: slot,
        })
    }

    pub(crate) async fn verify_gateway(&self) -> Result<(), String> {
        crate::connection_progress::Step::Vpn
            .during(self.connect())
            .await
            .map(drop)
            .map_err(vpn_error)
    }

    async fn connect(&self) -> io::Result<(cstp::Session, Slot)> {
        let endpoint = self.gateway.endpoint().map_err(io::Error::other)?;
        let password = self.password().await?;
        let slot = self.slot.get_or_init(|| match self.login {
            Login::Saved => shared_slot(&endpoint, &self.gateway.username, &password),
            Login::Probe(_) => Slot::default(),
        });
        let session = {
            let mut current = slot.lock().await;
            if let Some(session) = current.as_ref().filter(|session| !session.is_closed()) {
                session.clone()
            } else {
                let session =
                    cstp::Session::connect(&endpoint, &self.gateway.username, password.expose())
                        .await?;
                *current = Some(session.clone());
                session
            }
        };
        Ok((session, slot.clone()))
    }
}

fn vpn_error(error: io::Error) -> String {
    crate::trf!(
        crate::i18n::messages::CONNECTIONS_CSTP_FAILED,
        reason = error.to_string()
    )
}

fn shared_slot(endpoint: &url::Url, username: &str, password: &Secret) -> Slot {
    static SALT: LazyLock<uuid::Uuid> = LazyLock::new(uuid::Uuid::new_v4);
    static SESSIONS: LazyLock<Mutex<HashMap<LoginKey, Weak<SessionSlot>>>> =
        LazyLock::new(Mutex::default);
    let digest = Sha256::new()
        .chain_update(SALT.as_bytes())
        .chain_update(password.expose().as_bytes())
        .finalize()
        .into();
    let mut sessions = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    sessions.retain(|_, slot| slot.strong_count() > 0);
    let entry = sessions
        .entry((endpoint.clone(), username.to_owned(), digest))
        .or_default();
    if let Some(slot) = entry.upgrade() {
        return slot;
    }
    let slot = Slot::default();
    *entry = Arc::downgrade(&slot);
    slot
}
