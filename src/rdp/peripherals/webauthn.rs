//! Host ceremonies use Windows Security. Never use an HWND supplied by a peer.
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
        && origin
            .host_str()
            .is_some_and(|host| host.eq_ignore_ascii_case(rp))
}

#[cfg(windows)]
pub(super) use native::Authenticator;
#[cfg(windows)]
mod native {
    use super::super::{Epoch, Reply, mpsc};
    use rustrdp::webauthn::{self as wire, Command, Operation};
    use std::{
        ptr,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };
    use windows_sys::{
        Win32::{
            Foundation::{E_ABORT, E_FAIL, E_INVALIDARG, E_NOTIMPL, HWND},
            Networking::WindowsWebServices::*,
            UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
        },
        core::GUID,
    };
    struct Pending {
        id: u32,
        remote: Option<[u8; 16]>,
        local: GUID,
        done: Arc<AtomicBool>,
    }
    impl Drop for Pending {
        fn drop(&mut self) {
            if !self.done.swap(true, Ordering::AcqRel) {
                // SAFETY: cancellation only uses the ID we obtained locally.
                unsafe {
                    WebAuthNCancelCurrentOperation(&self.local);
                }
            }
        }
    }

    #[derive(Default)]
    pub(in crate::rdp::peripherals) struct Authenticator {
        pending: Option<Pending>,
    }

    impl Authenticator {
        pub(in crate::rdp::peripherals) fn close(&mut self, id: u32) {
            if self.pending.as_ref().is_some_and(|p| p.id == id) {
                self.pending = None;
            }
        }
        pub(in crate::rdp::peripherals) fn message(
            &mut self,
            id: u32,
            epoch: Epoch,
            data: &[u8],
            tx: mpsc::Sender<Reply>,
        ) -> Option<Vec<Vec<u8>>> {
            if self
                .pending
                .as_ref()
                .is_some_and(|p| p.done.load(Ordering::Acquire))
            {
                self.pending = None;
            }
            let response = match wire::parse(data) {
                Err(_) => wire::status(E_INVALIDARG),
                Ok(Command::Unsupported) => wire::status(E_NOTIMPL),
                Ok(Command::Version) => {
                    wire::number(unsafe { WebAuthNGetApiVersionNumber() }.min(2))
                }
                Ok(Command::Available) => {
                    let mut available = 0;
                    let result = unsafe {
                        WebAuthNIsUserVerifyingPlatformAuthenticatorAvailable(&mut available)
                    };
                    if result < 0 {
                        wire::status(result)
                    } else {
                        wire::number(u32::from(available != 0))
                    }
                }
                Ok(Command::Cancel(remote)) => {
                    if self
                        .pending
                        .as_ref()
                        .is_some_and(|p| p.remote == Some(remote))
                    {
                        self.pending = None;
                        wire::status(0)
                    } else {
                        wire::status(E_INVALIDARG)
                    }
                }
                Ok(Command::Authenticate(request)) => {
                    if self.pending.is_some() {
                        return Some(vec![wire::status(E_ABORT)]);
                    }
                    if !super::valid_client(
                        request.rp,
                        request.json,
                        request.hash,
                        request.registration.is_some(),
                    ) {
                        return Some(vec![wire::status(E_INVALIDARG)]);
                    }
                    let mut local = GUID::from_u128(0);
                    if unsafe { WebAuthNGetCancellationId(&mut local) } < 0 {
                        return Some(vec![wire::status(E_FAIL)]);
                    }
                    let remote = request.cancellation;
                    let done = Arc::new(AtomicBool::new(false));
                    let cancelled = done.clone();
                    let bytes = data.to_owned();
                    std::thread::Builder::new()
                        .name("rdp-webauthn".into())
                        .spawn(move || {
                            let Ok(Command::Authenticate(op)) = wire::parse(&bytes) else {
                                return;
                            };
                            if cancelled.load(Ordering::Acquire) {
                                return;
                            }
                            let response = authenticate(&op, local).unwrap_or_else(wire::status);
                            if !cancelled.swap(true, Ordering::AcqRel) {
                                let _ = tx.blocking_send(Reply::Channel(id, epoch, Some(response)));
                            }
                        })
                        .ok()?;
                    self.pending = Some(Pending {
                        id,
                        remote,
                        local,
                        done,
                    });
                    return Some(Vec::new());
                }
            };
            Some(vec![response])
        }
    }
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }
    fn foreground() -> Option<HWND> {
        // SAFETY: query rather than dereference an OS-owned window handle.
        let hwnd = unsafe { GetForegroundWindow() };
        let mut pid = 0;
        if hwnd.is_null() || unsafe { GetWindowThreadProcessId(hwnd, &mut pid) } == 0 {
            return None;
        }
        (pid == std::process::id()).then_some(hwnd)
    }

    fn authenticate(op: &Operation<'_>, mut cancellation: GUID) -> Result<Vec<u8>, i32> {
        let window = foreground().ok_or(E_ABORT)?;
        let client = WEBAUTHN_CLIENT_DATA {
            dwVersion: 1,
            cbClientDataJSON: op.json.len() as u32,
            pbClientDataJSON: op.json.as_ptr().cast_mut(),
            pwszHashAlgId: WEBAUTHN_HASH_ALGORITHM_SHA_256,
        };
        let mut ids: Vec<_> = op
            .credentials
            .iter()
            .map(|id| WEBAUTHN_CREDENTIAL {
                dwVersion: 1,
                cbId: id.len() as u32,
                pbId: id.as_ptr().cast_mut(),
                pwszCredentialType: WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY,
            })
            .collect();
        let credentials = WEBAUTHN_CREDENTIALS {
            cCredentials: ids.len() as u32,
            pCredentials: if ids.is_empty() {
                ptr::null_mut()
            } else {
                ids.as_mut_ptr()
            },
        };
        let rp = wide(op.rp);
        let timeout = if op.timeout == 0 {
            60000
        } else {
            op.timeout.min(300000)
        };
        // SAFETY: all input pointers borrow the validated request and stack-owned
        // UTF-16 buffers for one synchronous call. Output buffers are read before
        // the matching WebAuthNFree* call.
        unsafe {
            if let Some(reg) = &op.registration {
                let name = wide(reg.name);
                let display = wide(reg.display);
                let relying = WEBAUTHN_RP_ENTITY_INFORMATION {
                    dwVersion: 1,
                    pwszId: rp.as_ptr(),
                    pwszName: rp.as_ptr(),
                    ..Default::default()
                };
                let user = WEBAUTHN_USER_ENTITY_INFORMATION {
                    dwVersion: 1,
                    cbId: reg.id.len() as u32,
                    pbId: reg.id.as_ptr().cast_mut(),
                    pwszName: name.as_ptr(),
                    pwszDisplayName: display.as_ptr(),
                    ..Default::default()
                };
                let mut algorithms: Vec<_> = reg
                    .algorithms
                    .iter()
                    .map(|&algorithm| WEBAUTHN_COSE_CREDENTIAL_PARAMETER {
                        dwVersion: 1,
                        pwszCredentialType: WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY,
                        lAlg: algorithm,
                    })
                    .collect();
                let params = WEBAUTHN_COSE_CREDENTIAL_PARAMETERS {
                    cCredentialParameters: algorithms.len() as u32,
                    pCredentialParameters: algorithms.as_mut_ptr(),
                };
                let options = WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS {
                    dwVersion: 2,
                    dwTimeoutMilliseconds: timeout,
                    CredentialList: credentials,
                    dwAuthenticatorAttachment: op.attachment,
                    bRequireResidentKey: i32::from(reg.resident),
                    dwUserVerificationRequirement: op.verification,
                    pCancellationId: &mut cancellation,
                    dwAttestationConveyancePreference: 1,
                    ..Default::default()
                };
                let mut result = ptr::null_mut();
                let hr = WebAuthNAuthenticatorMakeCredential(
                    window,
                    &relying,
                    &user,
                    &params,
                    &client,
                    &options,
                    &mut result,
                );
                if hr < 0 {
                    return Err(hr);
                }
                let item = result.as_ref().ok_or(E_FAIL)?;
                let reply =
                    wire::attestation(slice(item.pbAttestationObject, item.cbAttestationObject))
                        .map_err(|_| E_FAIL);
                WebAuthNFreeCredentialAttestation(result);
                reply
            } else {
                let options = WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS {
                    dwVersion: 3,
                    dwTimeoutMilliseconds: timeout,
                    CredentialList: credentials,
                    dwAuthenticatorAttachment: op.attachment,
                    dwUserVerificationRequirement: op.verification,
                    pCancellationId: &mut cancellation,
                    ..Default::default()
                };
                let mut result = ptr::null_mut();
                let hr = WebAuthNAuthenticatorGetAssertion(
                    window,
                    rp.as_ptr(),
                    &client,
                    &options,
                    &mut result,
                );
                if hr < 0 {
                    return Err(hr);
                }
                let item = result.as_ref().ok_or(E_FAIL)?;
                let reply = wire::assertion(
                    slice(item.Credential.pbId, item.Credential.cbId),
                    slice(item.pbAuthenticatorData, item.cbAuthenticatorData),
                    slice(item.pbSignature, item.cbSignature),
                    slice(item.pbUserId, item.cbUserId),
                );
                WebAuthNFreeAssertion(result);
                Ok(reply)
            }
        }
    }

    unsafe fn slice<'a>(ptr: *const u8, len: u32) -> &'a [u8] {
        if ptr.is_null() || len == 0 {
            return &[];
        }
        // SAFETY: caller retains the authenticator's result during serialization.
        unsafe { std::slice::from_raw_parts(ptr, len as usize) }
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
    }
}
