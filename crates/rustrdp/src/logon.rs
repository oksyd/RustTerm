//! MS-RDPBCGR 2.2.10.1.1. A Winlogon notification is not a disconnect.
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

// Validate the two names without copying or retaining any identity data.
fn name(field: &[u8], length: usize) -> Result<()> {
    let bytes = field.get(..length).ok_or(Error::Truncated)?;
    if !length.is_multiple_of(2) || !bytes.ends_with(&[0, 0]) {
        return Err(Error::Invalid("logon name length or terminator"));
    }
    Ok(())
}

pub(crate) fn notification(kind: u32, mut data: Reader<'_>) -> Result<()> {
    match kind {
        0 => {
            for width in [52, 512] {
                let length = data.u32_le()? as usize;
                name(data.take(width)?, length)?;
            }
            if !data.is_empty() {
                data.skip(4)?; // Optional SessionId.
            }
        }
        1 => {
            // Section 4.3.1 excludes Pad from Size, section 2.2.10.1.1.2 includes it.
            if data.u16_le()? != 1 || !matches!(data.u32_le()?, 18 | 576) {
                return Err(Error::Invalid("long logon header"));
            }
            data.skip(4)?;
            let lengths = [data.u32_le()?, data.u32_le()?];
            data.skip(558)?;
            for length in lengths {
                name(data.take(length as usize)?, length as usize)?;
            }
        }
        2 => data.skip(576)?, // Plain Notify contains only padding.
        _ => return Err(Error::Invalid("logon information type")),
    }
    data.finish()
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
