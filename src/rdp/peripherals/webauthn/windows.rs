//! Windows Hello and roaming security keys via the foreground Windows Security dialog.
use super::{ABORT as E_ABORT, Approval, Command, FAILED as E_FAIL, UNSUPPORTED, wire};
use rustrdp::webauthn::{CredentialInfo, Operation};
use std::ptr;
use windows_sys::{
    Win32::{
        Foundation::HWND,
        Networking::WindowsWebServices::*,
        UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
    },
    core::GUID,
};

pub(super) struct Cancellation {
    id: GUID,
    backend: std::sync::Arc<Backend>,
}
impl Cancellation {
    pub(super) fn cancel(&self) {
        // SAFETY: the token owns the backend that allocated this identifier.
        unsafe {
            (self.backend.cancel)(&self.id);
        }
    }
}

pub(super) struct Backend {
    library: libloading::os::windows::Library,
    version: u32,
    cancellation_id: unsafe extern "system" fn(*mut GUID) -> i32,
    cancel: unsafe extern "system" fn(*const GUID) -> i32,
    available: unsafe extern "system" fn(*mut i32) -> i32,
    make: unsafe extern "system" fn(
        HWND,
        *const WEBAUTHN_RP_ENTITY_INFORMATION,
        *const WEBAUTHN_USER_ENTITY_INFORMATION,
        *const WEBAUTHN_COSE_CREDENTIAL_PARAMETERS,
        *const WEBAUTHN_CLIENT_DATA,
        *const WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS,
        *mut *mut WEBAUTHN_CREDENTIAL_ATTESTATION,
    ) -> i32,
    free_attestation: unsafe extern "system" fn(*const WEBAUTHN_CREDENTIAL_ATTESTATION),
    get: unsafe extern "system" fn(
        HWND,
        *const u16,
        *const WEBAUTHN_CLIENT_DATA,
        *const WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS,
        *mut *mut WEBAUTHN_ASSERTION,
    ) -> i32,
    free_assertion: unsafe extern "system" fn(*const WEBAUTHN_ASSERTION),
}

impl Backend {
    pub(super) fn new() -> Option<Self> {
        use libloading::os::windows::Library;
        use windows_sys::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32;

        // SAFETY: load only the optional system provider. All entry points use
        // the webauthn.h ABI and stay bound to this library through cancellation.
        unsafe {
            let library =
                Library::load_with_flags("webauthn.dll", LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let version = library
                .get::<unsafe extern "system" fn() -> u32>(b"WebAuthNGetApiVersionNumber\0")
                .ok()?();
            if version < 2 {
                return None;
            }
            Some(Self {
                version,
                cancellation_id: *library.get(b"WebAuthNGetCancellationId\0").ok()?,
                cancel: *library.get(b"WebAuthNCancelCurrentOperation\0").ok()?,
                available: *library
                    .get(b"WebAuthNIsUserVerifyingPlatformAuthenticatorAvailable\0")
                    .ok()?,
                make: *library.get(b"WebAuthNAuthenticatorMakeCredential\0").ok()?,
                free_attestation: *library.get(b"WebAuthNFreeCredentialAttestation\0").ok()?,
                get: *library.get(b"WebAuthNAuthenticatorGetAssertion\0").ok()?,
                free_assertion: *library.get(b"WebAuthNFreeAssertion\0").ok()?,
                library,
            })
        }
    }
    pub(super) fn cancellation(self: &std::sync::Arc<Self>) -> Result<Cancellation, i32> {
        let mut id = GUID::from_u128(0);
        // SAFETY: Windows initializes an owned identifier for this one operation.
        let hr = unsafe { (self.cancellation_id)(&mut id) };
        if hr < 0 {
            return Err(hr);
        }
        Ok(Cancellation {
            id,
            backend: self.clone(),
        })
    }
    pub(super) fn version(&self) -> u32 {
        self.version
    }
    pub(super) fn available(&self) -> Result<u32, i32> {
        let mut value = 0;
        // SAFETY: value outlives this synchronous availability check.
        let hr = unsafe { (self.available)(&mut value) };
        if hr < 0 {
            Err(hr)
        } else {
            Ok(u32::from(value != 0))
        }
    }
    pub(super) fn run(
        &self,
        _access: &Approval,
        command: Command<'_>,
        token: &Cancellation,
    ) -> Result<Vec<u8>, i32> {
        match command {
            Command::Credentials(rp) if self.version >= 4 => lookup(&self.library, rp),
            Command::Authenticate(op) if !op.require_pin => authenticate(self, &op, token.id),
            _ => Err(UNSUPPORTED),
        }
    }
}

fn lookup(library: &libloading::os::windows::Library, rp: &str) -> Result<Vec<u8>, i32> {
    foreground().ok_or(E_ABORT)?;
    type List = WEBAUTHN_CREDENTIAL_DETAILS_LIST;
    type Query =
        unsafe extern "system" fn(*const WEBAUTHN_GET_CREDENTIALS_OPTIONS, *mut *mut List) -> i32;
    type Free = unsafe extern "system" fn(*const List);
    let filter = wide(rp);
    let options = WEBAUTHN_GET_CREDENTIALS_OPTIONS {
        dwVersion: 1,
        pwszRpId: filter.as_ptr(),
        bBrowserInPrivateMode: 1,
    };
    let mut result = ptr::null_mut();
    // SAFETY: resolve the paired API dynamically for older systems. Options, DLL and
    // result stay alive until serialization, including every conversion failure.
    unsafe {
        let query = library
            .get::<Query>(b"WebAuthNGetPlatformCredentialList\0")
            .map_err(|_| UNSUPPORTED)?;
        let free = library
            .get::<Free>(b"WebAuthNFreePlatformCredentialList\0")
            .map_err(|_| UNSUPPORTED)?;
        let hr = query(&options, &mut result);
        if hr < 0 {
            return Err(hr);
        }
        let list = result.as_ref().ok_or(E_FAIL)?;
        let reply = encode_records(rp, list);
        free(result);
        reply
    }
}

unsafe fn text(value: *const u16) -> Result<String, i32> {
    if value.is_null() {
        return Ok(String::new());
    }
    for n in 0..=1024 {
        // SAFETY: each field of the live API output is an optional NUL-terminated string.
        if unsafe { *value.add(n) } == 0 {
            return String::from_utf16(unsafe { std::slice::from_raw_parts(value, n) })
                .map_err(|_| E_FAIL);
        }
    }
    Err(E_FAIL)
}
unsafe fn encode_records(
    rp: &str,
    list: &WEBAUTHN_CREDENTIAL_DETAILS_LIST,
) -> Result<Vec<u8>, i32> {
    if list.cCredentialDetails > 128
        || (list.cCredentialDetails > 0 && list.ppCredentialDetails.is_null())
    {
        return Err(E_FAIL);
    }
    let mut fields = Vec::with_capacity(list.cCredentialDetails as usize);
    // SAFETY: the provider owns the counted array and nested data until its paired free.
    unsafe {
        for i in 0..list.cCredentialDetails as usize {
            let item = (*list.ppCredentialDetails.add(i)).as_ref().ok_or(E_FAIL)?;
            let site = item.pRpInformation.as_ref().ok_or(E_FAIL)?;
            let user = item.pUserInformation.as_ref().ok_or(E_FAIL)?;
            fields.push((
                text(site.pwszId)?,
                text(site.pwszName)?,
                text(user.pwszName)?,
                text(user.pwszDisplayName)?,
                slice(item.pbCredentialID, item.cbCredentialID),
                slice(user.pbId, user.cbId),
                item.bRemovable != 0,
                item.dwVersion >= 2 && item.bBackedUp != 0,
            ));
        }
    }
    let keys = fields
        .iter()
        .map(
            |(rp, rp_name, user, display, id, user_id, removable, backed_up)| CredentialInfo {
                rp,
                rp_name,
                user,
                display,
                id,
                user_id,
                removable: *removable,
                backed_up: *backed_up,
            },
        )
        .collect::<Vec<_>>();
    wire::credentials(rp, &keys).map_err(|_| E_FAIL)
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

fn authenticate(
    backend: &Backend,
    op: &Operation<'_>,
    mut cancellation: GUID,
) -> Result<Vec<u8>, i32> {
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
            let hr = (backend.make)(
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
            (backend.free_attestation)(result);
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
            let hr = (backend.get)(window, rp.as_ptr(), &client, &options, &mut result);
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
            (backend.free_assertion)(result);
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
