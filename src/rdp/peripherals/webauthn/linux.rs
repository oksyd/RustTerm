//! External security keys on Linux. No PIN, credential ID or account list is persisted.
#[path = "native/api.rs"]
mod api;
use super::{ABORT, Approval, Command, FAILED, INVALID, SecurityKeyUse, UNSUPPORTED, wire};
use api::{Api, Handle};
use sha2::{Digest, Sha256};
use std::{
    ffi::{CStr, CString, c_char},
    ptr,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use wire::{CredentialInfo, Operation, Registration};
use zeroize::Zeroizing;

const TRUE: i32 = 2;

pub(super) struct Cancellation(AtomicBool);
impl Cancellation {
    pub(super) fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    fn check(&self) -> Result<(), i32> {
        if self.0.load(Ordering::Acquire) {
            Err(ABORT)
        } else {
            Ok(())
        }
    }
}

struct Resource {
    handle: Handle,
    free: unsafe extern "C" fn(*mut Handle),
    close: Option<unsafe extern "C" fn(Handle) -> i32>,
}
impl Resource {
    // SAFETY: creator and release must be the matching pair from one live Api.
    unsafe fn new(
        create: unsafe extern "C" fn() -> Handle,
        free: unsafe extern "C" fn(*mut Handle),
    ) -> Result<Self, i32> {
        let handle = unsafe { create() };
        if handle.is_null() {
            return Err(FAILED);
        }
        Ok(Self {
            handle,
            free,
            close: None,
        })
    }
}
impl Drop for Resource {
    fn drop(&mut self) {
        // SAFETY: this guard owns the only handle, close is set after successful open.
        unsafe {
            if let Some(close) = self.close {
                close(self.handle);
            }
            (self.free)(&mut self.handle);
        }
    }
}

fn ok(code: i32) -> Result<(), i32> {
    match code {
        0 => Ok(()),
        0x27 | 0x2d | 0x2e | 0x31..=0x38 => Err(ABORT),
        0x26 | 0x2b => Err(UNSUPPORTED),
        _ => Err(FAILED),
    }
}

pub(super) struct Backend {
    api: Api,
    busy: Mutex<()>,
}

impl Backend {
    pub(super) fn cancellation(&self) -> Result<Cancellation, i32> {
        Ok(Cancellation(AtomicBool::new(false)))
    }
    pub(super) fn new() -> Option<Self> {
        Some(Self {
            api: Api::load()?,
            busy: Mutex::new(()),
        })
    }
    // A USB roaming key is not a platform authenticator.
    pub(super) fn available(&self) -> Result<u32, i32> {
        Ok(0)
    }
    pub(super) fn version(&self) -> u32 {
        4
    }

    fn open(&self) -> Result<Resource, i32> {
        let api = &self.api;
        // SAFETY: no handle is accessed by another thread. Never silently choose
        // between security keys belonging to different users.
        unsafe {
            (api.fido_init)(0);
            let mut info = (api.fido_dev_info_new)(2);
            if info.is_null() {
                return Err(FAILED);
            }
            let mut found = 0;
            let status = (api.fido_dev_info_manifest)(info, 2, &mut found);
            let path = if status == 0 && found == 1 {
                let item = (api.fido_dev_info_ptr)(info, 0);
                if item.is_null() {
                    None
                } else {
                    let p = (api.fido_dev_info_path)(item);
                    (!p.is_null()).then(|| CStr::from_ptr(p).to_owned())
                }
            } else {
                None
            };
            (api.fido_dev_info_free)(&mut info, 2);
            let path = path.ok_or(ABORT)?;
            let mut dev = Resource::new(api.fido_dev_new, api.fido_dev_free)?;
            ok((api.fido_dev_set_timeout)(dev.handle, 30000))?;
            ok((api.fido_dev_open)(dev.handle, path.as_ptr()))?;
            dev.close = Some(api.fido_dev_close);
            Ok(dev)
        }
    }
    pub(super) fn run(
        &self,
        access: &Approval,
        command: Command<'_>,
        cancel: &Cancellation,
    ) -> Result<Vec<u8>, i32> {
        let _guard = self.busy.try_lock().map_err(|_| ABORT)?;
        let (site, verify, pin_required) = match &command {
            Command::Authenticate(op) if op.attachment != 1 => (
                op.rp,
                op.verification != 3 || op.registration.is_some(),
                op.require_pin,
            ),
            Command::Credentials(site) => (*site, true, true),
            _ => return Err(UNSUPPORTED),
        };
        let api = &self.api;
        let dev = self.open()?;
        let device = dev.handle;
        // SAFETY: the device is open and exclusively owned by the enclosing guard.
        let (uv, has_pin) = unsafe {
            (
                (api.fido_dev_has_uv)(device),
                (api.fido_dev_has_pin)(device),
            )
        };
        if pin_required && !has_pin {
            return Err(UNSUPPORTED);
        }
        cancel.check()?;
        let pin = if pin_required || (verify && !uv && has_pin) {
            let provided = tokio::runtime::Handle::current()
                .block_on(access.ask(site, SecurityKeyUse::Pin))?;
            let text = provided.expose();
            if !(4..=63).contains(&text.len()) || text.contains('\0') {
                return Err(INVALID);
            }
            let mut bytes = Zeroizing::new(Vec::with_capacity(text.len() + 1));
            bytes.extend(text.as_bytes());
            bytes.push(0);
            Some(bytes)
        } else {
            None
        };
        cancel.check()?;
        let key = Key {
            api,
            device,
            pin: pin.as_ref().map_or(ptr::null(), |s| s.as_ptr().cast()),
            uv: verify && uv && pin.is_none(),
        };
        let rp = CString::new(site).map_err(|_| INVALID)?;
        let result = match command {
            Command::Credentials(_) => key.list(site, &rp),
            Command::Authenticate(op) => {
                if op.verification == 1 && pin.is_none() && !uv {
                    return Err(UNSUPPORTED);
                }
                if let Some(reg) = &op.registration {
                    key.register(&rp, &op, reg)
                } else {
                    key.assert(&rp, &op)
                }
            }
            _ => Err(UNSUPPORTED),
        };
        cancel.check()?;
        result
    }
}

struct Key<'a> {
    api: &'a Api,
    device: Handle,
    pin: *const c_char,
    uv: bool,
}

unsafe fn bytes<'a>(ptr: *const u8, len: usize) -> Result<&'a [u8], i32> {
    if len == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() || len > 65535 {
        return Err(FAILED);
    }
    // SAFETY: only used while the libfido2 object supplying both fields is live.
    Ok(unsafe { std::slice::from_raw_parts(ptr, len) })
}

unsafe fn label<'a>(ptr: *const c_char) -> Result<&'a str, i32> {
    if ptr.is_null() {
        return Ok("");
    }
    // SAFETY: credential display names are NUL terminated and owned by the RK list.
    unsafe { CStr::from_ptr(ptr) }.to_str().map_err(|_| FAILED)
}

fn checked_data(data: &[u8], site: &str, required: bool) -> Result<(), i32> {
    if data.len() < 37
        || data[..32] != Sha256::digest(site.as_bytes())[..]
        || data[32] & 1 == 0
        || (required && data[32] & 4 == 0)
    {
        return Err(FAILED);
    }
    Ok(())
}

impl Key<'_> {
    fn list(&self, site: &str, rp: &CStr) -> Result<Vec<u8>, i32> {
        let a = self.api;
        // SAFETY: only the approved RP is passed. The RK list owns all borrowed fields.
        unsafe {
            if !(a.fido_dev_supports_credman)(self.device) {
                return Err(UNSUPPORTED);
            }
            let guard = Resource::new(a.fido_credman_rk_new, a.fido_credman_rk_free)?;
            let list = guard.handle;
            let status = (a.fido_credman_get_dev_rk)(self.device, rp.as_ptr(), list, self.pin);
            if status == 0x2e {
                return wire::credentials(site, &[]).map_err(|_| FAILED);
            }
            ok(status)?;
            let n = (a.fido_credman_rk_count)(list);
            if n > 128 {
                return Err(FAILED);
            }
            let mut records = Vec::with_capacity(n);
            for i in 0..n {
                let item = (a.fido_credman_rk)(list, i);
                if item.is_null() {
                    return Err(FAILED);
                }
                records.push(CredentialInfo {
                    rp: site,
                    rp_name: site,
                    id: bytes((a.fido_cred_id_ptr)(item), (a.fido_cred_id_len)(item))?,
                    user_id: bytes(
                        (a.fido_cred_user_id_ptr)(item),
                        (a.fido_cred_user_id_len)(item),
                    )?,
                    user: label((a.fido_cred_user_name)(item))?,
                    display: label((a.fido_cred_display_name)(item))?,
                    removable: true,
                    backed_up: (a.fido_cred_flags)(item) & 0x10 != 0,
                });
            }
            wire::credentials(site, &records).map_err(|_| FAILED)
        }
    }

    fn assert(&self, rp: &CStr, op: &Operation<'_>) -> Result<Vec<u8>, i32> {
        let a = self.api;
        // SAFETY: stack-owned strings and request slices live until completion.
        unsafe {
            let guard = Resource::new(a.fido_assert_new, a.fido_assert_free)?;
            let t = guard.handle;
            ok((a.fido_assert_set_rp)(t, rp.as_ptr()))?;
            ok((a.fido_assert_set_clientdata_hash)(
                t,
                op.hash.as_ptr(),
                op.hash.len(),
            ))?;
            ok((a.fido_assert_set_up)(t, TRUE))?;
            if self.uv {
                ok((a.fido_assert_set_uv)(t, TRUE))?;
            }
            for id in &op.credentials {
                ok((a.fido_assert_allow_cred)(t, id.as_ptr(), id.len()))?;
            }
            ok((a.fido_dev_get_assert)(self.device, t, self.pin))?;
            if (a.fido_assert_count)(t) != 1 {
                return Err(ABORT);
            }
            let data = bytes(
                (a.fido_assert_authdata_raw_ptr)(t, 0),
                (a.fido_assert_authdata_raw_len)(t, 0),
            )?;
            checked_data(data, op.rp, op.verification == 1)?;
            let mut id = bytes((a.fido_assert_id_ptr)(t, 0), (a.fido_assert_id_len)(t, 0))?;
            if id.is_empty()
                && let [single] = op.credentials.as_slice()
            {
                id = single;
            }
            let signature = bytes((a.fido_assert_sig_ptr)(t, 0), (a.fido_assert_sig_len)(t, 0))?;
            let user = bytes(
                (a.fido_assert_user_id_ptr)(t, 0),
                (a.fido_assert_user_id_len)(t, 0),
            )?;
            if id.is_empty()
                || signature.is_empty()
                || (!op.credentials.is_empty() && !op.credentials.contains(&id))
            {
                return Err(FAILED);
            }
            Ok(wire::assertion(id, data, signature, user))
        }
    }

    fn register(
        &self,
        rp: &CStr,
        op: &Operation<'_>,
        reg: &Registration<'_>,
    ) -> Result<Vec<u8>, i32> {
        let a = self.api;
        let name = CString::new(reg.name).map_err(|_| INVALID)?;
        let display = CString::new(reg.display).map_err(|_| INVALID)?;
        // SAFETY: libfido copies the inputs and supplies a counted auth data buffer.
        unsafe {
            let guard = Resource::new(a.fido_cred_new, a.fido_cred_free)?;
            let t = guard.handle;
            if !reg
                .algorithms
                .iter()
                .any(|&kind| (a.fido_cred_set_type)(t, kind) == 0)
            {
                return Err(UNSUPPORTED);
            }
            ok((a.fido_cred_set_clientdata_hash)(
                t,
                op.hash.as_ptr(),
                op.hash.len(),
            ))?;
            ok((a.fido_cred_set_rp)(t, rp.as_ptr(), rp.as_ptr()))?;
            ok((a.fido_cred_set_user)(
                t,
                reg.id.as_ptr(),
                reg.id.len(),
                name.as_ptr(),
                display.as_ptr(),
                ptr::null(),
            ))?;
            if reg.resident {
                ok((a.fido_cred_set_rk)(t, TRUE))?;
            }
            if self.uv {
                ok((a.fido_cred_set_uv)(t, TRUE))?;
            }
            for id in &op.credentials {
                ok((a.fido_cred_exclude)(t, id.as_ptr(), id.len()))?;
            }
            ok((a.fido_dev_make_cred)(self.device, t, self.pin))?;
            let mut data = bytes(
                (a.fido_cred_authdata_raw_ptr)(t),
                (a.fido_cred_authdata_raw_len)(t),
            )?
            .to_vec();
            checked_data(&data, op.rp, op.verification == 1)?;
            if data[32] & 0x40 == 0 || data.len() < 55 {
                return Err(FAILED);
            }
            // WebAuthn "none" attestation does not identify the authenticator.
            data[37..53].fill(0);
            wire::attestation_parts("none", &data, &[0xa0]).map_err(|_| FAILED)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_user_present_assertions_for_the_approved_site_are_returned() {
        let mut data = Sha256::digest(b"example.org").to_vec();
        data.extend([1, 0, 0, 0, 1]);
        assert!(checked_data(&data, "example.org", false).is_ok());
        assert!(checked_data(&data, "other.org", false).is_err());
        assert!(checked_data(&data, "example.org", true).is_err());
        data[32] = 4;
        assert!(checked_data(&data, "example.org", true).is_err());
        data[32] = 5;
        assert!(checked_data(&data, "example.org", true).is_ok());
        assert!(checked_data(&data[..36], "example.org", true).is_err());
    }
}
