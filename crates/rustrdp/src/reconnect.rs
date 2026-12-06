//! MS-RDPBCGR 2.2.4 and 5.5 session-bound automatic reconnection.
use crate::{Error, Result, wire::Reader};
use hmac::{Hmac, KeyInit, Mac};
use zeroize::{Zeroize, Zeroizing};

/// Opaque Client Auto-Reconnect Packet for a verified Enhanced RDP Security peer.
/// Keep this credential in memory only and replace it on each server update.
#[derive(Clone, PartialEq, Eq)]
pub struct AutoReconnectCookie(Zeroizing<[u8; 28]>);

impl std::fmt::Debug for AutoReconnectCookie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AutoReconnectCookie([REDACTED])")
    }
}

impl AutoReconnectCookie {
    pub(crate) fn packet(&self) -> &[u8; 28] {
        &self.0
    }

    pub(crate) fn from_logon(bytes: &[u8]) -> Result<Option<Self>> {
        let mut r = Reader::new(bytes);
        let length = usize::from(r.u16_le()?);
        let fields = r.u32_le()?;
        if fields & 1 == 0 {
            return Ok(None);
        }
        if fields & !3 != 0 {
            // A future field layout is not a usable version-1 reconnect credential.
            return Ok(None);
        }
        if r.u32_le()? != 28 {
            return Err(Error::Invalid("auto-reconnect field length"));
        }
        let server = r.take(28)?;
        if fields & 2 != 0 {
            if r.u32_le()? != 8 {
                return Err(Error::Invalid("logon error field length"));
            }
            r.skip(8)?;
        }
        let unpadded_len = bytes.len() - r.remaining_len();
        r.skip(570)?;
        r.finish()?;
        // MS-RDPBCGR 4.3.3 excludes Pad from Length; 2.2.10.1.1.4 describes
        // the full size. FreeRDP includes Pad but omits the cbFieldData prefixes.
        let freerdp_len = bytes.len() - 4 * fields.count_ones() as usize;
        if ![unpadded_len, bytes.len(), freerdp_len].contains(&length) {
            return Err(Error::Invalid("auto-reconnect logon length"));
        }
        if server[..4] != 28u32.to_le_bytes() {
            return Err(Error::Invalid("auto-reconnect cookie length"));
        }
        if server[4..8] != 1u32.to_le_bytes() {
            return Ok(None);
        }

        let mut mac = Hmac::<md5::Md5>::new_from_slice(&server[12..])
            .map_err(|_| Error::Invalid("auto-reconnect random"))?;
        // All supported transports use Enhanced RDP Security. No RDP-layer
        // client random is exchanged and §5.5 requires 32 zero octets here.
        mac.update(&[0; 32]);
        let mut verifier = mac.finalize().into_bytes();
        let mut cookie = Zeroizing::new([0; 28]);
        cookie[..12].copy_from_slice(&server[..12]);
        cookie[12..].copy_from_slice(&verifier);
        verifier.as_mut_slice().zeroize();
        Ok(Some(Self(cookie)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extended_logon_rejects_incomplete_or_inconsistent_cookie_fields() {
        let mut logon = Vec::from(620u16.to_le_bytes());
        for n in [3u32, 28, 28, 1, 123] {
            logon.extend_from_slice(&n.to_le_bytes());
        }
        logon.extend_from_slice(&[1; 16]);
        logon.extend_from_slice(&8u32.to_le_bytes());
        logon.extend_from_slice(&[0; 8]);
        logon.extend_from_slice(&[0xaa; 570]);
        let cookie = AutoReconnectCookie::from_logon(&logon).unwrap().unwrap();
        // Both the reconnect and logon error fields precede the pad.
        logon[..2].copy_from_slice(&50u16.to_le_bytes());
        assert_eq!(
            AutoReconnectCookie::from_logon(&logon).unwrap(),
            Some(cookie)
        );
        for len in [0, 1, 2, 5, 7, 13, 32, 38, 40, 49, 619] {
            assert!(AutoReconnectCookie::from_logon(&logon[..len]).is_err());
        }
        for (offset, value) in [(0, 500), (6, 29), (10, 27), (38, 9)] {
            let mut invalid = logon.clone();
            invalid[offset..offset + 2].copy_from_slice(&u16::to_le_bytes(value));
            assert!(AutoReconnectCookie::from_logon(&invalid).is_err());
        }
        logon[14..18].copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(AutoReconnectCookie::from_logon(&logon).unwrap(), None);
    }
}
