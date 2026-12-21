//! A VPN lives as long as a route or one of its target streams. Concurrent
//! connections with the same saved gateway identity share one authenticated session.
use super::{stream::NetworkStream, wireguard};
use crate::config::{CredentialStore, ProcessCredentialStore, Secret, VpnGateway, WireGuardConfig};
use crate::i18n::{messages as key, tr};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io,
    sync::{Arc, LazyLock, Mutex, OnceLock, Weak},
};

#[derive(Clone)]
pub(crate) enum Session {
    AnyConnect(cstp::Session),
    WireGuard(wireguard::Session),
}
pub(crate) type SessionSlot = tokio::sync::Mutex<Option<Session>>;
type Slot = Arc<SessionSlot>;
#[derive(PartialEq, Eq, Hash)]
enum LoginKey {
    AnyConnect(url::Url, String, [u8; 32]),
    WireGuard([u8; 32], [u8; 32]),
}

#[derive(Clone)]
enum Login {
    Saved,
    Probe(Option<Arc<Secret>>),
}

#[derive(Clone)]
pub struct VpnRoute {
    gateway: VpnGateway,
    login: Login,
    slot: Arc<OnceLock<Slot>>,
}

impl From<VpnGateway> for VpnRoute {
    fn from(gateway: VpnGateway) -> Self {
        Self {
            gateway,
            login: Login::Saved,
            slot: Default::default(),
        }
    }
}

impl VpnRoute {
    pub(super) fn gateway(&self) -> &VpnGateway {
        &self.gateway
    }

    pub(crate) fn for_probe(gateway: VpnGateway, password: Option<Secret>) -> Self {
        Self {
            gateway,
            login: Login::Probe(password.map(Arc::new)),
            slot: Default::default(),
        }
    }

    async fn secret(&self) -> io::Result<Arc<Secret>> {
        if let Login::Probe(Some(password)) = &self.login {
            return Ok(password.clone());
        }
        let reference = self.gateway.credential().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                tr(match self.gateway {
                    VpnGateway::AnyConnect(_) => key::CONNECTIONS_ENTER_CSTP_PASSWORD,
                    VpnGateway::WireGuard(_) => key::CONNECTIONS_WG_IMPORT_REQUIRED,
                }),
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
            .during(Box::pin(self.connect(false)))
            .await
            .map_err(vpn_error)?;
        match session {
            Session::AnyConnect(session) => Ok(NetworkStream::Cstp {
                stream: session.open_tcp(host, port).await.map_err(vpn_error)?,
                _session: slot,
            }),
            Session::WireGuard(session) => {
                let (stream, peer) = session.open_tcp(host, port).await.map_err(vpn_error)?;
                Ok(NetworkStream::WireGuard {
                    stream,
                    session,
                    peer,
                    _session: slot,
                })
            }
        }
    }

    pub(crate) async fn verify_gateway(&self) -> Result<(), String> {
        crate::connection_progress::Step::Vpn
            .during(Box::pin(self.connect(true)))
            .await
            .map(drop)
            .map_err(vpn_error)
    }

    async fn connect(&self, verify: bool) -> io::Result<(Session, Slot)> {
        let secret = self.secret().await?;
        match &self.gateway {
            VpnGateway::AnyConnect(gateway) => {
                let url = gateway.endpoint().map_err(io::Error::other)?;
                let slot = self.slot.get_or_init(|| match self.login {
                    Login::Saved => shared_slot(LoginKey::AnyConnect(
                        url.clone(),
                        gateway.username.clone(),
                        digest(&secret),
                    )),
                    Login::Probe(_) => Slot::default(),
                });
                let mut current = slot.lock().await;
                if let Some(Session::AnyConnect(session)) = current.as_ref()
                    && !session.is_closed()
                {
                    return Ok((Session::AnyConnect(session.clone()), slot.clone()));
                }
                let session = Session::AnyConnect(
                    cstp::Session::connect(&url, &gateway.username, secret.expose()).await?,
                );
                *current = Some(session.clone());
                Ok((session, slot.clone()))
            }
            VpnGateway::WireGuard(gateway) => {
                let config = WireGuardConfig::parse(secret.expose()).map_err(io::Error::other)?;
                if config.endpoint != gateway.endpoint {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        tr(key::CONNECTIONS_WG_IMPORT_REQUIRED),
                    ));
                }
                // A second tunnel with this key pair would move the peer's return
                // traffic to another UDP port, including during a settings probe.
                let slot = self.slot.get_or_init(|| {
                    shared_slot(LoginKey::WireGuard(
                        config.local_public(),
                        config.public_key,
                    ))
                });
                let mut current = slot.lock().await;
                if let Some(Session::WireGuard(session)) = current.as_ref()
                    && !session.is_closed()
                {
                    if !session.matches(&config) {
                        return Err(io::Error::new(
                            io::ErrorKind::AlreadyExists,
                            tr(key::CONNECTIONS_WG_CONFLICT),
                        ));
                    }
                    let session = session.clone();
                    drop(current);
                    if verify {
                        session.verify().await?;
                    }
                    return Ok((Session::WireGuard(session), slot.clone()));
                }
                let session = Session::WireGuard(wireguard::Session::connect(config).await?);
                *current = Some(session.clone());
                Ok((session, slot.clone()))
            }
        }
    }
}

fn vpn_error(error: io::Error) -> String {
    crate::trf!(key::CONNECTIONS_VPN_FAILED, reason = error.to_string())
}

fn digest(password: &Secret) -> [u8; 32] {
    static SALT: LazyLock<uuid::Uuid> = LazyLock::new(uuid::Uuid::new_v4);
    Sha256::new()
        .chain_update(SALT.as_bytes())
        .chain_update(password.expose().as_bytes())
        .finalize()
        .into()
}

fn shared_slot(key: LoginKey) -> Slot {
    static SESSIONS: LazyLock<Mutex<HashMap<LoginKey, Weak<SessionSlot>>>> =
        LazyLock::new(Mutex::default);
    let mut sessions = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    sessions.retain(|_, slot| slot.strong_count() > 0);
    let entry = sessions.entry(key).or_default();
    if let Some(slot) = entry.upgrade() {
        return slot;
    }
    let slot = Slot::default();
    *entry = Arc::downgrade(&slot);
    slot
}
