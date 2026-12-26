//! A VPN lives as long as a route or one of its target streams. Concurrent
//! connections with the same saved VPN identity share one authenticated session.
//! TCP proxies negotiate a new tunnel for every destination socket.
mod device;

use super::{stream::NetworkStream, wireguard};
use crate::config::{CredentialStore, ProcessCredentialStore, Secret, VpnGateway, WireGuardConfig};
use crate::connection_progress::Step;
use crate::i18n::{messages as key, tr};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex, OnceLock, Weak},
};

static DEVICE_STATE: OnceLock<PathBuf> = OnceLock::new();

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
    /// Enable persistent, gateway-scoped AnyConnect identities for this application instance.
    pub fn configure_device_storage(paths: &crate::config::AppPaths) -> io::Result<()> {
        if DEVICE_STATE.get_or_init(|| paths.state.clone()) != &paths.state {
            return Err(io::Error::other("VPN device storage is already configured"));
        }
        Ok(())
    }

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
                    VpnGateway::Proxy(_) => key::CONNECTIONS_PROXY_ENTER_PASSWORD,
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
        if let VpnGateway::Proxy(proxy) = &self.gateway {
            let open = async {
                let password = if proxy.requires_credential() {
                    Some(self.secret().await.map_err(|error| error.to_string())?)
                } else if matches!(self.login, Login::Probe(Some(_))) {
                    return Err(tr(key::PROXY_UNEXPECTED_CREDENTIAL).into());
                } else {
                    None
                };
                super::proxy::connect(proxy, password.as_deref(), host, port).await
            };
            return tokio::time::timeout(
                std::time::Duration::from_secs(30),
                Step::Proxy.during(Box::pin(open)),
            )
            .await
            .map_err(|_| tr(key::PROXY_TIMEOUT).to_owned())?;
        }
        let (session, slot) = Step::Vpn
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
        Step::Vpn
            .during(Box::pin(self.connect(true)))
            .await
            .map(drop)
            .map_err(vpn_error)
    }

    async fn connect(&self, verify: bool) -> io::Result<(Session, Slot)> {
        match &self.gateway {
            VpnGateway::Proxy(_) => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                tr(key::CONNECTIONS_PROXY_TEST_TARGET),
            )),
            VpnGateway::AnyConnect(gateway) => {
                let secret = self.secret().await?;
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
                let mut login = cstp::Login::new(&gateway.username, secret.expose());
                if let Some(state) = DEVICE_STATE.get() {
                    let endpoint = url.clone();
                    let id =
                        tokio::task::spawn_blocking(move || device::gateway_id(state, &endpoint))
                            .await
                            .map_err(io::Error::other)??;
                    login = login.with_device_id(id.into_bytes());
                }
                let session = Session::AnyConnect(login.connect(&url).await?);
                *current = Some(session.clone());
                Ok((session, slot.clone()))
            }
            VpnGateway::WireGuard(gateway) => {
                let secret = self.secret().await?;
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
    let reason = match error
        .get_ref()
        .and_then(|e| e.downcast_ref::<cstp::TunnelRejected>())
    {
        Some(rejection) => crate::trf!(
            key::CONNECTIONS_CSTP_REJECTED,
            status = rejection.status.to_string()
        ),
        None => error.to_string(),
    };
    crate::trf!(key::CONNECTIONS_VPN_FAILED, reason = reason)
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

#[cfg(test)]
#[test]
fn rejected_tunnel_reports_the_stage_and_status_in_the_ui_language() {
    let message = vpn_error(io::Error::new(
        io::ErrorKind::InvalidData,
        cstp::TunnelRejected { status: 400 },
    ));
    let reason = if crate::i18n::current_language() == crate::i18n::Language::SimplifiedChinese {
        "网关拒绝建立 CSTP 隧道（HTTP 400）"
    } else {
        "The gateway rejected the CSTP tunnel (HTTP 400)"
    };
    assert!(message.contains(reason), "{message}");
}
