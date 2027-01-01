//! MS-RDPEMC participant.

use crate::{Error, Result, wire::Reader};
use std::collections::BTreeMap;

/// Shared application or window. A window also records its owner's application ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// Server-supplied name. Treat as plain text.
    pub name: String,
    /// True if this application or window is currently shared.
    pub shared: bool,
    /// Parent application ID for a window.
    pub application: Option<u32>,
}

/// A participant identified by the sharing manager.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Participant {
    /// Server-supplied display name.
    pub name: String,
    /// Group membership, or zero for an ungrouped participant.
    pub group: u32,
    /// View permission assigned by the server.
    pub view: bool,
    /// Interact permission assigned by the server.
    pub interact: bool,
}

/// Small summary for clients that don't need to expose the individual names.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// Number of known participants, including the client.
    pub participants: usize,
    /// The sharing manager has identified this participant.
    pub joined: bool,
    /// Application/window filtering is active.
    pub filtered: bool,
    /// The sharing manager suspended graphics.
    pub paused: bool,
    /// This participant may see the shared desktop.
    pub view: bool,
    /// The server granted interaction. Pausing temporarily disables input.
    pub interactive: bool,
    /// Result of the most recent control change, if any.
    pub response: Option<u32>,
}

/// Participant state for one `encomsp` static virtual channel.
#[derive(Default)]
pub struct Sharing {
    filter: bool,
    paused: bool,
    own: Option<u32>,
    response: Option<u32>,
    applications: BTreeMap<u32, Item>,
    windows: BTreeMap<u32, Item>,
    participants: BTreeMap<u32, Participant>,
    region: Option<[u32; 4]>,
}

impl Sharing {
    /// Registered applications keyed by AppId.
    pub fn applications(&self) -> &BTreeMap<u32, Item> {
        &self.applications
    }
    /// Windows keyed by WndId.
    pub fn windows(&self) -> &BTreeMap<u32, Item> {
        &self.windows
    }
    /// Current participants keyed by ParticipantId.
    pub fn participants(&self) -> &BTreeMap<u32, Participant> {
        &self.participants
    }
    /// Last shared window area, as inclusive left, top, right and bottom.
    pub fn region(&self) -> Option<[u32; 4]> {
        self.region
    }
    /// Current permission and streaming state.
    pub fn status(&self) -> Status {
        let own = self.own.and_then(|id| self.participants.get(&id));
        Status {
            participants: self.participants.len(),
            joined: own.is_some(),
            filtered: self.filter,
            paused: self.paused,
            view: own.is_some_and(|p| p.view),
            interactive: !self.paused && own.is_some_and(|p| p.view && p.interact),
            response: self.response,
        }
    }

    /// Request view-only or interactive access for this participant only.
    /// Sending a request never grants local input permission.
    pub fn request_control(&self, interactive: bool) -> Result<Vec<u8>> {
        let id = self.own.ok_or(Error::Invalid("missing participant ID"))?;
        let mut body = vec![9, 0, 10, 0, if interactive { 3 } else { 1 }, 0];
        body.extend(id.to_le_bytes());
        Ok(body)
    }

    /// Ask the sharing manager to display a known shared window.
    pub fn show_window(&self, id: u32) -> Result<Vec<u8>> {
        if !self.windows.get(&id).is_some_and(|w| w.shared) {
            return Err(Error::Invalid("window is not shared"));
        }
        let mut body = vec![6, 0, 8, 0];
        body.extend(id.to_le_bytes());
        Ok(body)
    }

    /// Consume a complete reassembled message. Unknown orders are skipped by
    /// length as required for future extensions. Drop the state on failure.
    pub fn receive(&mut self, data: &[u8]) -> Result<()> {
        let mut payload = Reader::new(data);
        let mut count = 0;
        while !payload.is_empty() {
            count += 1;
            if count > 4096 {
                return Err(Error::Limit("multiparty message count"));
            }
            let kind = payload.u16_le()?;
            let size = payload
                .u16_le()?
                .checked_sub(4)
                .ok_or(Error::Invalid("multiparty order length"))?;
            let mut r = Reader::new(payload.take(usize::from(size))?);
            match kind {
                1 => {
                    self.filter = r.u8()? & 1 != 0;
                    // MS-RDPEMC 3.2.5.1.3 starts a fresh list even for the same filter.
                    self.windows.clear();
                    self.applications.clear();
                }
                2 => {
                    let id = r.u32_le()?;
                    self.applications.remove(&id);
                    self.windows.retain(|_, item| item.application != Some(id));
                }
                3 | 5 => self.item(&mut r, kind == 5)?,
                4 => {
                    self.windows.remove(&r.u32_le()?);
                }
                7 => {
                    let id = r.u32_le()?;
                    r.skip(8)?;
                    self.participants.remove(&id);
                    if self.own == Some(id) {
                        self.own = None;
                        self.response = None;
                    }
                }
                8 => self.participant(&mut r)?,
                10 | 11 => self.paused = kind == 10,
                12 => {
                    let rect = [r.u32_le()?, r.u32_le()?, r.u32_le()?, r.u32_le()?];
                    if rect[0] > rect[2] || rect[1] > rect[3] {
                        return Err(Error::Invalid("multiparty window region"));
                    }
                    self.region = Some(rect);
                }
                13 => self.control(&mut r)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn item(&mut self, r: &mut Reader<'_>, window: bool) -> Result<()> {
        let shared = r.u16_le()? & 1 != 0;
        let application = if window { Some(r.u32_le()?) } else { None };
        let id = r.u32_le()?;
        let name = string(r)?;
        if application.is_some_and(|a| !self.applications.contains_key(&a)) {
            return Ok(());
        }
        let entries = if window {
            &mut self.windows
        } else {
            &mut self.applications
        };
        insert(
            entries,
            id,
            Item {
                name,
                application,
                shared,
            },
        )
    }

    fn participant(&mut self, r: &mut Reader<'_>) -> Result<()> {
        let id = r.u32_le()?;
        let group = r.u32_le()?;
        let flags = r.u16_le()?;
        let name = string(r)?;
        insert(
            &mut self.participants,
            id,
            Participant {
                group,
                name,
                view: flags & 1 != 0,
                interact: flags & 2 != 0,
            },
        )?;
        // MS-RDPEMC 3.1.5.3 and 3.2.5.2.1: a replacement without
        // IS_PARTICIPANT identifies someone other than this client.
        let own = flags & 4 != 0;
        if own || self.own == Some(id) {
            self.own = own.then_some(id);
            self.response = None;
        }
        Ok(())
    }
    fn control(&mut self, r: &mut Reader<'_>) -> Result<()> {
        let flags = r.u16_le()?;
        let id = r.u32_le()?;
        let reason = r.u32_le()?;
        if let Some(participant) = self.participants.get_mut(&id) {
            if reason == 0 {
                participant.view = flags & 1 != 0;
                participant.interact = flags & 2 != 0;
            }
            if self.own == Some(id) {
                self.response = Some(reason);
            }
        }
        Ok(())
    }
}

fn insert<T>(map: &mut BTreeMap<u32, T>, id: u32, value: T) -> Result<()> {
    if map.len() >= 1024 && !map.contains_key(&id) {
        return Err(Error::Limit("multiparty list size"));
    }
    map.insert(id, value);
    Ok(())
}

fn string(reader: &mut Reader<'_>) -> Result<String> {
    let length = usize::from(reader.u16_le()?);
    if length > 1024 {
        return Err(Error::Limit("multiparty string"));
    }
    let units = reader
        .take(length * 2)?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| u16::from_le_bytes(*p))
        .take_while(|&u| u != 0);
    char::decode_utf16(units)
        .collect::<std::result::Result<String, _>>()
        .map_err(|_| Error::Invalid("multiparty string"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn control_requires_self_membership_and_an_explicit_server_grant() {
        let mut sharing = Sharing::default();
        assert!(sharing.request_control(true).is_err());
        let participant = [8, 0, 20, 0, 7, 0, 0, 0, 1, 0, 0, 0, 5, 0, 2, 0, 65, 0, 0, 0];
        sharing.receive(&participant).unwrap();
        assert_eq!(sharing.participants()[&7].name, "A");
        assert_eq!(
            sharing.request_control(true).unwrap(),
            [9, 0, 10, 0, 3, 0, 7, 0, 0, 0]
        );
        assert!(!sharing.status().interactive);
        sharing
            .receive(&[13, 0, 14, 0, 3, 0, 7, 0, 0, 0, 5, 0, 0, 0])
            .unwrap();
        assert!(!sharing.status().interactive);
        sharing
            .receive(&[13, 0, 14, 0, 3, 0, 7, 0, 0, 0, 0, 0, 0, 0])
            .unwrap();
        assert!(sharing.status().interactive);
        sharing.receive(&[10, 0, 4, 0]).unwrap();
        assert!(sharing.status().paused);
        sharing
            .receive(&[11, 0, 4, 0, 7, 0, 16, 0, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
            .unwrap();
        assert_eq!(sharing.status(), Status::default());
    }

    #[test]
    fn replacement_participant_does_not_inherit_local_identity_or_permissions() {
        let mut sharing = Sharing::default();
        let mut participant = [8, 0, 16, 0, 7, 0, 0, 0, 1, 0, 0, 0, 5, 0, 0, 0];
        sharing.receive(&participant).unwrap();
        sharing
            .receive(&[13, 0, 14, 0, 3, 0, 7, 0, 0, 0, 0, 0, 0, 0])
            .unwrap();
        assert!(sharing.status().interactive);

        participant[12] = 3; // MAY_VIEW | MAY_INTERACT, without IS_PARTICIPANT.
        sharing.receive(&participant).unwrap();
        assert!(sharing.participants()[&7].interact);
        assert!(!sharing.status().joined);
        assert!(!sharing.status().interactive);
        assert_eq!(sharing.status().response, None);
        assert!(sharing.request_control(true).is_err());
    }

    #[test]
    fn filter_refresh_replaces_windows_and_applications_even_if_unchanged() {
        let mut sharing = Sharing::default();
        let filter = [1, 0, 5, 0, 1];
        sharing.receive(&filter).unwrap();
        sharing
            .receive(&[
                3, 0, 12, 0, 1, 0, 7, 0, 0, 0, 0, 0, 5, 0, 16, 0, 1, 0, 7, 0, 0, 0, 9, 0, 0, 0, 0,
                0,
            ])
            .unwrap();
        assert!(sharing.show_window(9).is_ok());

        sharing.receive(&filter).unwrap();
        assert!(sharing.show_window(9).is_err());
        assert!(sharing.windows().is_empty());
        assert!(sharing.applications().is_empty());
        assert!(sharing.status().filtered);
    }

    #[test]
    fn concatenated_filter_and_app_orders_use_utf16_counts_and_boundaries() {
        let mut sharing = Sharing::default();
        sharing
            .receive(&[
                1, 0, 5, 0, 1, 55, 0, 4, 0, 3, 0, 20, 0, 1, 0, 236, 10, 0, 0, 4, 0, 99, 0, 97, 0,
                108, 0, 99, 0,
            ])
            .unwrap();
        assert_eq!(sharing.applications()[&2796].name, "calc");
        assert!(sharing.status().filtered);
        let mut window = vec![5, 0, 36, 0, 0, 0, 236, 10, 0, 0, 150, 3, 28, 0, 10, 0];
        window.extend("Calculator".encode_utf16().flat_map(u16::to_le_bytes));
        sharing.receive(&window).unwrap();
        assert_eq!(sharing.windows()[&0x1c0396].name, "Calculator");
        assert!(sharing.receive(&window[..35]).is_err());
        sharing.receive(&[2, 0, 8, 0, 236, 10, 0, 0]).unwrap();
        assert!(sharing.windows().is_empty());
        for bad in [
            &[0, 0, 0, 0][..],
            &[1, 0, 4, 0],
            &[3, 0, 12, 0, 1, 0, 1, 0, 0, 0, 1, 4],
        ] {
            assert!(sharing.receive(bad).is_err());
        }
    }
}
