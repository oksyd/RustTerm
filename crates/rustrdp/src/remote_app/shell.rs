//! MS-RDPERP 2.2.2.10 and 2.2.2.14.
use crate::{Error, Result, wire::Reader};

pub(crate) const SHELL: u32 = 0x04;
pub(crate) const IME: u32 = 0x08;
pub(crate) const SERVER_IME: u32 = 0x10;
pub(crate) const HANDSHAKE_EX: u32 = 0x80;

/// Current input processor state. Only used with a text service, never for a plain layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImeStatus {
    /// Whether the IME is open.
    pub open: bool,
    /// IME_CMODE flags.
    pub conversion: u32,
    /// IME_SMODE flags.
    pub sentence: u32,
    /// Japanese input mode (zero for non-Japanese processors).
    pub kana: u32,
}
impl ImeStatus {
    pub(crate) fn parse(r: &mut Reader<'_>) -> Result<Self> {
        let open = match r.u32_le()? {
            0 => false,
            1 => true,
            _ => return Err(Error::Invalid("RemoteApp IME state")),
        };
        Ok(Self {
            open,
            conversion: r.u32_le()?,
            sentence: r.u32_le()?,
            kana: r.u32_le()?,
        })
    }
}

/// The active keyboard layout or text service, sent only after mutual negotiation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputProfile {
    /// Keyboard layout (KLID) and language ID.
    Keyboard {
        /// Nonzero input locale identifier.
        layout: u32,
        /// Active language, or zero to use the language in the KLID.
        language: u16,
    },
    /// An active input method with its native text service identifiers.
    Processor {
        /// Language ID.
        language: u16,
        /// Text service class ID in GUID wire order.
        clsid: [u8; 16],
        /// Text service profile ID in GUID wire order.
        profile: [u8; 16],
        /// Current IME parameters.
        status: ImeStatus,
    },
}
impl InputProfile {
    pub(crate) fn encode(self) -> Result<([u8; 42], Option<[u8; 16]>)> {
        let mut profile = [0; 42];
        let mut mode = None;
        match self {
            Self::Keyboard { layout, language } => {
                if layout == 0 {
                    return Err(Error::Invalid("RemoteApp keyboard layout"));
                }
                profile[0] = 2;
                let language = if language == 0 {
                    layout as u16
                } else {
                    language
                };
                profile[4..6].copy_from_slice(&language.to_le_bytes());
                profile[38..].copy_from_slice(&layout.to_le_bytes());
            }
            Self::Processor {
                language,
                clsid,
                profile: id,
                status,
            } => {
                if language == 0 || clsid == [0; 16] || id == [0; 16] {
                    return Err(Error::Invalid("RemoteApp input profile"));
                }
                profile[0] = 1;
                profile[4..6].copy_from_slice(&language.to_le_bytes());
                profile[6..22].copy_from_slice(&clsid);
                profile[22..38].copy_from_slice(&id);
                let mut bytes = [0; 16];
                for (chunk, value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip([
                    u32::from(status.open),
                    status.conversion,
                    status.sentence,
                    status.kana,
                ]) {
                    *chunk = value.to_le_bytes();
                }
                mode = Some(bytes);
            }
        }
        Ok((profile, mode))
    }
}

/// Remote taskbar grouping actions. The receiver owns the local representation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskbarTab {
    /// Associate a tab with its owner.
    Register {
        /// Group owner window.
        owner: u32,
        /// Tab window.
        tab: u32,
    },
    /// Remove a tab from its group.
    Unregister(u32),
    /// Move a tab within a group.
    Order {
        /// Moved tab.
        tab: u32,
        /// Next tab, or None to append.
        before: Option<u32>,
    },
    /// Change the selected tab.
    Active {
        /// Group owner.
        owner: u32,
        /// Active tab.
        tab: u32,
    },
    /// Update the STPFLAG property mask.
    Properties {
        /// Affected tab.
        tab: u32,
        /// Thumbnail and preview preferences.
        flags: u32,
    },
}
impl TaskbarTab {
    pub(crate) fn parse(r: &mut Reader<'_>) -> Result<Self> {
        let action = r.u32_le()?;
        let id = r.u32_le()?;
        let value = r.u32_le()?;
        Ok(match action {
            1 => Self::Register {
                owner: id,
                tab: value,
            },
            2 => Self::Unregister(id),
            3 => Self::Order {
                tab: id,
                before: (value != 0).then_some(value),
            },
            4 => Self::Active {
                owner: id,
                tab: value,
            },
            5 => Self::Properties {
                tab: id,
                flags: value,
            },
            _ => return Err(Error::Invalid("RemoteApp taskbar action")),
        })
    }
}
