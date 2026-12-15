//! Authorize the requested relying party locally and cancel requests with the DVC.
use sha2::{Digest, Sha256};

fn valid_client(rp: &str, json: &[u8], hash: &[u8; 32], registration: bool) -> bool {
    #[derive(serde::Deserialize)]
    struct ClientData<'a> {
        #[serde(rename = "type")]
        kind: &'a str,
        origin: &'a str,
        challenge: &'a str,
        #[serde(default, rename = "crossOrigin")]
        cross_origin: bool,
    }
    if Sha256::digest(json).as_slice() != hash {
        return false;
    }
    let Ok(data) = serde_json::from_slice::<ClientData<'_>>(json) else {
        return false;
    };
    let expected = if registration {
        "webauthn.create"
    } else {
        "webauthn.get"
    };
    let Ok(origin) = url::Url::parse(data.origin) else {
        return false;
    };
    !data.cross_origin
        && data.kind == expected
        && !data.challenge.is_empty()
        && origin.scheme() == "https"
        && origin.origin().ascii_serialization() == data.origin
        && origin.host_str().is_some_and(|host| matches_rp(host, rp))
}

use super::{Epoch, Reply, mpsc};
use crate::{
    config::Secret,
    rdp::{RdpEvent, SecurityKeyUse},
};
use rustrdp::webauthn::{self as wire, Command};
use std::{sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

#[cfg(target_os = "linux")]
#[path = "webauthn/linux.rs"]
mod native;
#[cfg(windows)]
#[path = "webauthn/windows.rs"]
mod native;

const INVALID: i32 = 0x80070057u32 as i32;
const ABORT: i32 = 0x80004004u32 as i32;
const UNSUPPORTED: i32 = 0x80004001u32 as i32;
const FAILED: i32 = 0x80004005u32 as i32;

fn matches_rp(host: &str, rp: &str) -> bool {
    let site = rp.to_ascii_lowercase();
    if site == "localhost" {
        return host == site;
    }
    psl::domain_str(&site).is_some()
        && (host == site
            || host
                .strip_suffix(&site)
                .is_some_and(|prefix| prefix.ends_with('.')))
}

struct Approval {
    id: u32,
    epoch: Epoch,
    tx: mpsc::Sender<Reply>,
    cancel: CancellationToken,
}

impl Approval {
    async fn ask(&self, rp: &str, action: SecurityKeyUse) -> Result<Secret, i32> {
        let (answer, result) = tokio::sync::oneshot::channel();
        let event = RdpEvent::SecurityKey {
            action,
            rp: rp.into(),
            answer,
        };
        self.tx
            .send(Reply::UserEvent(self.id, self.epoch, Box::new(event)))
            .await
            .map_err(|_| ABORT)?;
        tokio::select! {
            _=self.cancel.cancelled()=>Err(ABORT),
            _=self.tx.closed()=>Err(ABORT),
            result=result=>result.ok().flatten().ok_or(ABORT)
        }
    }
}

struct Pending {
    id: u32,
    remote: Option<[u8; 16]>,
    local: Arc<native::Cancellation>,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Pending {
    fn drop(&mut self) {
        if !self.task.is_finished() {
            self.cancel.cancel();
            self.local.cancel();
        }
    }
}

pub(super) struct Authenticator {
    backend: Arc<native::Backend>,
    pending: Option<Pending>,
}

impl Authenticator {
    pub(super) fn new() -> Option<Self> {
        Some(Self {
            backend: Arc::new(native::Backend::new()?),
            pending: None,
        })
    }

    pub(super) fn close(&mut self, id: u32) {
        if self.pending.as_ref().is_some_and(|p| p.id == id) {
            self.pending = None;
        }
    }

    pub(super) fn message(
        &mut self,
        id: u32,
        epoch: Epoch,
        data: &[u8],
        tx: mpsc::Sender<Reply>,
    ) -> Option<Vec<Vec<u8>>> {
        if self.pending.as_ref().is_some_and(|p| p.task.is_finished()) {
            self.pending = None;
        }
        Some(
            self.process(id, epoch, data, tx)
                .unwrap_or_else(|e| vec![wire::status(e)]),
        )
    }

    fn process(
        &mut self,
        id: u32,
        epoch: Epoch,
        data: &[u8],
        tx: mpsc::Sender<Reply>,
    ) -> Result<Vec<Vec<u8>>, i32> {
        let (action, rp, remote, timeout) = match wire::parse(data).map_err(|_| INVALID)? {
            Command::Version => return Ok(vec![wire::number(self.backend.version())]),
            Command::Available => return Ok(vec![wire::number(self.backend.available()?)]),
            Command::Unsupported | Command::Authenticators => return Err(UNSUPPORTED),
            Command::Cancel(token) => {
                if !self
                    .pending
                    .as_ref()
                    .is_some_and(|p| p.remote == Some(token))
                {
                    return Err(INVALID);
                }
                self.pending = None;
                return Ok(vec![wire::status(0)]);
            }
            Command::Authenticate(op) => {
                if !valid_client(op.rp, op.json, op.hash, op.registration.is_some()) {
                    return Err(INVALID);
                }
                (
                    if op.registration.is_some() {
                        SecurityKeyUse::Register
                    } else {
                        SecurityKeyUse::Sign
                    },
                    op.rp,
                    op.cancellation,
                    op.timeout,
                )
            }
            Command::Credentials(rp) if matches_rp(rp, rp) => (SecurityKeyUse::List, rp, None, 0),
            Command::Credentials(_) => return Err(INVALID),
        };
        if self.pending.is_some() {
            return Err(ABORT);
        }
        let local = Arc::new(self.backend.cancellation()?);
        let cancel = CancellationToken::new();
        let access = Approval {
            id,
            epoch,
            tx: tx.clone(),
            cancel: cancel.clone(),
        };
        let backend = self.backend.clone();
        let rp = rp.to_owned();
        let data = data.to_vec();
        let token = local.clone();
        let stop = cancel.clone();
        let deadline = Duration::from_millis(if timeout == 0 {
            60000
        } else {
            u64::from(timeout.min(300000))
        });
        let task = tokio::spawn(async move {
            let run = async {
                access.ask(&rp, action).await?;
                if access.cancel.is_cancelled() {
                    return Err(ABORT);
                }
                tokio::task::spawn_blocking(move || {
                    let command = wire::parse(&data).map_err(|_| INVALID)?;
                    if access.cancel.is_cancelled() {
                        return Err(ABORT);
                    }
                    backend.run(&access, command, &token)
                })
                .await
                .map_err(|_| FAILED)?
            };
            let result = tokio::time::timeout(deadline, run).await;
            if stop.is_cancelled() {
                return;
            }
            let reply = result
                .unwrap_or_else(|_| {
                    stop.cancel();
                    Err(ABORT)
                })
                .unwrap_or_else(wire::status);
            let _ = tx.send(Reply::Channel(id, epoch, Some(reply))).await;
        });
        self.pending = Some(Pending {
            id,
            remote,
            local,
            cancel,
            task,
        });
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};
    #[test]
    fn verifies_the_origin_hash_ceremony_and_challenge_before_showing_windows_security() {
        let json =
            br#"{"type":"webauthn.get","origin":"https://login.example","challenge":"test"}"#;
        let hash = Sha256::digest(json).into();
        assert!(super::valid_client("login.example", json, &hash, false));
        assert!(!super::valid_client("login.example", json, &hash, true));
        assert!(!super::valid_client("other.example", json, &hash, false));
        assert!(!super::valid_client("example", json, &hash, false));
        assert!(!super::valid_client("login.example", json, &[0; 32], false));
        let child =
            br#"{"type":"webauthn.get","origin":"https://login.example.co.uk","challenge":"test"}"#;
        let hash = Sha256::digest(child).into();
        assert!(super::valid_client("example.co.uk", child, &hash, false));
        assert!(!super::valid_client("ample.co.uk", child, &hash, false));
        assert!(!super::valid_client("co.uk", child, &hash, false));
    }
}
