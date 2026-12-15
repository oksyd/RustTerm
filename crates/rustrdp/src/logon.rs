//! MS-RDPBCGR 2.2.10.1.1.4. A Winlogon notification is not a disconnect.
use crate::{Error, Result, wire::Reader};

/// Action or dialog reported by the remote Winlogon process. The IDs on
/// session messages are not NTSTATUS codes or failed credential attempts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogonNotification {
    /// The named session is busy.
    Busy(u32),
    /// Disconnecting the user of this session was refused.
    DisconnectRefused(u32),
    /// The user has no permission to join this session.
    NoPermission(u32),
    /// Another user is competing for the session.
    Contention(u32),
    /// Winlogon is offering session reconnection options.
    Reconnect(u32),
    /// A session is terminating.
    Terminating(u32),
    /// The server refused access and cannot continue.
    AccessDenied,
    /// Winlogon is prompting again for valid credentials.
    InvalidCredentials(u32),
    /// Winlogon requires a password change.
    ChangePassword(u32),
    /// Other logon failure with its NTSTATUS.
    Failure(u32),
    /// A warning is displayed at the remote sign-in screen.
    Warning(u32),
}

impl LogonNotification {
    fn decode(kind: u32, data: u32) -> Option<Self> {
        Some(match kind {
            0xffff_fff8 => Self::Busy(data),
            0xffff_fff9 => Self::DisconnectRefused(data),
            0xffff_fffa => Self::NoPermission(data),
            0xffff_fffb => Self::Contention(data),
            0xffff_fffc => Self::Reconnect(data),
            0xffff_fffd => Self::Terminating(data),
            0xffff_fffe => return None,
            0xffff_ffff => Self::AccessDenied,
            status => match data {
                0 => Self::InvalidCredentials(status),
                1 => Self::ChangePassword(status),
                3 => Self::Warning(status),
                _ => Self::Failure(status),
            },
        })
    }
}

#[derive(Default)]
pub(crate) struct ExtendedLogon<'a> {
    pub(crate) cookie: Option<&'a [u8]>,
    pub(crate) notification: Option<Option<LogonNotification>>,
}

pub(crate) fn extended(bytes: &[u8]) -> Result<ExtendedLogon<'_>> {
    let mut r = Reader::new(bytes);
    let length = usize::from(r.u16_le()?);
    let fields = r.u32_le()?;
    let mut logon = ExtendedLogon::default();
    if fields == 0 || fields & !3 != 0 {
        // Future layouts cannot safely supply a v1 cookie.
        return Ok(logon);
    }
    if fields & 1 != 0 {
        if r.u32_le()? != 28 {
            return Err(Error::Invalid("auto-reconnect field length"));
        }
        logon.cookie = Some(r.take(28)?);
    }
    if fields & 2 != 0 {
        if r.u32_le()? != 8 {
            return Err(Error::Invalid("logon error field length"));
        }
        logon.notification = Some(LogonNotification::decode(r.u32_le()?, r.u32_le()?));
    }
    let unpadded_len = bytes.len() - r.remaining_len();
    r.skip(570)?;
    r.finish()?;
    // §4.3.3 excludes Pad from Length. §2.2.10.1.1.4 includes it. FreeRDP
    // includes Pad but omits cbFieldData prefixes.
    let freerdp_len = bytes.len() - 4 * fields.count_ones() as usize;
    if ![unpadded_len, bytes.len(), freerdp_len].contains(&length) {
        return Err(Error::Invalid("extended logon length"));
    }
    Ok(logon)
}
