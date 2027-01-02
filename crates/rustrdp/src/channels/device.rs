//! MS-RDPEFS negotiation and bounded caller-owned drive I/O.

use crate::{Error, Result, wire::Reader};

use super::{Action, ChannelEvent};
use crate::{DriveCompletion, DriveRequest, drive::FailureBody};
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};

const CORE: u16 = 0x4472;
const SERVER_ANNOUNCE: u16 = 0x496e;
const CLIENT_CONFIRM: u16 = 0x4343;
const CLIENT_NAME: u16 = 0x434e;
const SERVER_CAPABILITY: u16 = 0x5350;
const CLIENT_CAPABILITY: u16 = 0x4350;
const DEVICES: u16 = 0x4441;
const REMOVE: u16 = 0x444d;
const LOGGED_ON: u16 = 0x554c;
const MAX_CAPABILITIES: usize = 64;

struct ServerCapabilities {
    version: u32,
    extended: u32,
    drives: bool,
    enabled: BTreeSet<u16>,
}

impl ServerCapabilities {
    fn read(mut reader: Reader<'_>) -> Result<Self> {
        let count = usize::from(reader.u16_le()?);
        reader.skip(2)?;
        if count > MAX_CAPABILITIES {
            return Err(Error::Limit("device capabilities"));
        }
        let mut general = None;
        let mut enabled = BTreeSet::new();
        let mut drives = false;
        for _ in 0..count {
            let kind = reader.u16_le()?;
            let length = usize::from(reader.u16_le()?);
            let version = reader.u32_le()?;
            let body = reader.take(
                length
                    .checked_sub(8)
                    .ok_or(Error::Invalid("device capability length"))?,
            )?;
            match (kind, version, length) {
                (1, 1, 40) | (1, 2, 44) if general.is_none() => {
                    let mut fields = Reader::new(body);
                    fields.skip(8)?;
                    protocol_version(&mut fields)?;
                    fields.skip(8)?;
                    general = Some((version, fields.u32_le()?));
                }
                (1, _, _) => return Err(Error::Invalid("general device capability")),
                (4, 1 | 2, 8) => drives = true,
                (2 | 3 | 5, 1, 8) if cfg!(feature = "enterprise") => {
                    enabled.insert(kind);
                }
                _ => {}
            }
        }
        reader.finish()?;
        let (version, extended) =
            general.ok_or(Error::Invalid("missing general device capability"))?;
        Ok(Self {
            version,
            extended,
            drives,
            enabled,
        })
    }
}

pub(super) struct Device {
    name: String,
    identity: Option<(u16, u32)>,
    capabilities: bool,
    confirmed: bool,
    announced: bool,
    await_logon: bool,
    #[cfg(feature = "enterprise")]
    printer_accepted: BTreeSet<u32>,
    hotplug: bool,
    can_remove: bool,
    drives: BTreeMap<u32, String>,
    #[cfg(feature = "enterprise")]
    peripherals: Vec<crate::Peripheral>,
    enabled: BTreeSet<u32>,
    last_id: u32,
    pending: BTreeMap<u32, (u32, FailureBody)>,
    generation: u64,
}

impl Device {
    pub(super) fn new(client_name: &str, drives: Vec<String>, hotplug: bool) -> Self {
        Self {
            name: client_name.into(),
            identity: None,
            capabilities: false,
            confirmed: false,
            announced: false,
            await_logon: false,
            #[cfg(feature = "enterprise")]
            printer_accepted: BTreeSet::new(),
            hotplug,
            can_remove: false,
            #[cfg(feature = "enterprise")]
            peripherals: Vec::new(),
            enabled: Default::default(),
            last_id: drives.len() as u32,
            drives: (1..).zip(drives).collect(),
            pending: BTreeMap::new(),
            generation: 0,
        }
    }

    #[cfg(feature = "enterprise")]
    pub(super) fn with_peripherals(mut self, peripherals: Vec<crate::Peripheral>) -> Self {
        self.peripherals = peripherals;
        self
    }

    pub(super) fn receive(&mut self, data: &[u8]) -> Result<Vec<Action>> {
        let mut reader = Reader::new(data);
        let component = reader.u16_le()?;
        #[cfg(feature = "enterprise")]
        if component == 0x5052 && self.peripherals.iter().any(|p| p.is_printer()) {
            return self.printer_message(reader);
        }
        if component != CORE {
            return Err(Error::Unsupported("device channel component"));
        }
        self.core_message(reader)
    }

    fn core_message(&mut self, mut reader: Reader<'_>) -> Result<Vec<Action>> {
        match reader.u16_le()? {
            SERVER_ANNOUNCE => self.server_announce(reader),
            SERVER_CAPABILITY => self.server_capabilities(reader),
            CLIENT_CONFIRM => self.client_confirm(reader),
            LOGGED_ON => self.logged_on(reader),
            0x6472 => self.device_reply(reader),
            0x4952 => self.io_request(reader),
            _ => Err(Error::Unsupported("device redirection request")),
        }
    }

    #[cfg(feature = "enterprise")]
    fn printer_message(&self, mut reader: Reader<'_>) -> Result<Vec<Action>> {
        if reader.u16_le()? == 0x5543 {
            let device_id = reader.u32_le()?;
            reader.skip(4)?;
            reader.finish()?;
            if !self.announced
                || self.await_logon
                || !self.enabled.contains(&device_id)
                || !self
                    .peripherals
                    .iter()
                    .any(|p| p.id() == device_id && p.printer_flags() & 0x10 != 0)
            {
                return Err(Error::Invalid("unnegotiated printer XPS mode"));
            }
            return Ok(vec![Action::Event(ChannelEvent::PrinterXps {
                device_id,
                generation: self.generation,
            })]);
        }
        // Redirect only user-selected queues. Server-managed printer cache
        // persistence and local queue renames (MS-RDPEPC 3.2.5.1.3–6) are unsupported.
        Ok(Vec::new())
    }

    fn server_announce(&mut self, mut reader: Reader<'_>) -> Result<Vec<Action>> {
        let identity = identity(&mut reader)?;
        reader.finish()?;
        self.identity = Some(identity);
        self.capabilities = false;
        self.can_remove = false;
        self.confirmed = false;
        self.announced = false;
        self.await_logon = false;
        #[cfg(feature = "enterprise")]
        self.printer_accepted.clear();
        self.pending.clear();
        self.enabled.clear();
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or(Error::Limit("device negotiation epoch"))?;
        let mut reply = 1u16.to_le_bytes().to_vec();
        reply.extend_from_slice(&identity.0.to_le_bytes());
        reply.extend_from_slice(&identity.1.to_le_bytes());
        let mut name = 1u32.to_le_bytes().to_vec();
        name.extend_from_slice(&0u32.to_le_bytes());
        append_unicode_name(&mut name, &self.name);
        let mut actions = vec![
            Action::Send(pdu(CLIENT_CONFIRM, &reply)),
            Action::Send(pdu(CLIENT_NAME, &name)),
        ];
        if self.generation > 1 {
            actions.push(self.drive_state());
        }
        Ok(actions)
    }

    fn server_capabilities(&mut self, reader: Reader<'_>) -> Result<Vec<Action>> {
        let (minor, _) = self
            .identity
            .ok_or(Error::Invalid("device capabilities before announce"))?;
        let caps = ServerCapabilities::read(reader)?;
        self.can_remove = self.hotplug && caps.drives && caps.extended & 1 != 0;
        // MS-RDPEFS 3.2.5.1.5: only special devices are listed
        // before logon, even when no peripheral classes are enabled.
        self.await_logon = caps.extended & 4 != 0;
        #[cfg(not(feature = "enterprise"))]
        let enabled = caps.enabled;
        #[cfg(feature = "enterprise")]
        let enabled = {
            self.enabled.clear();
            let mut classes = BTreeSet::new();
            for device in &self.peripherals {
                if caps.enabled.contains(&device.capability()) {
                    self.enabled.insert(device.id());
                    classes.insert(device.capability());
                }
            }
            classes
        };
        let response = self.capability_response(minor, caps.version, enabled);
        self.capabilities = true;
        let mut actions = vec![Action::Send(pdu(CLIENT_CAPABILITY, &response))];
        self.announce_devices(&mut actions);
        Ok(actions)
    }

    fn capability_response(&self, minor: u16, version: u32, enabled: BTreeSet<u16>) -> Vec<u8> {
        let redirect = self.can_remove || !self.drives.is_empty();
        let mut response = Vec::new();
        response
            .extend_from_slice(&(1u16 + u16::from(redirect) + enabled.len() as u16).to_le_bytes());
        response.extend_from_slice(&0u16.to_le_bytes());
        response.extend_from_slice(&1u16.to_le_bytes());
        response.extend_from_slice(&(if version == 2 { 44u16 } else { 40 }).to_le_bytes());
        response.extend_from_slice(&version.to_le_bytes());
        response.extend_from_slice(&[0; 8]); // OS type/version ignored by server.
        response.extend_from_slice(&1u16.to_le_bytes());
        response.extend_from_slice(&minor.to_le_bytes());
        response.extend_from_slice(&0x3fffu32.to_le_bytes()); // Reserved mandatory I/O flags.
        response.extend_from_slice(&0u32.to_le_bytes());
        response.extend_from_slice(&(6 | u32::from(self.can_remove)).to_le_bytes()); // DISPLAY_NAME | USER_LOGGEDON.
        response.extend_from_slice(&[0; 8]); // No asynchronous device I/O.
        if version == 2 {
            #[cfg(feature = "enterprise")]
            let special = self.peripherals_for(Phase::BeforeLogon).count() as u32;
            #[cfg(not(feature = "enterprise"))]
            let special = 0u32;
            response.extend_from_slice(&special.to_le_bytes());
        }
        for kind in enabled {
            response.extend_from_slice(&kind.to_le_bytes());
            response.extend_from_slice(&[8, 0, 1, 0, 0, 0]);
        }
        if redirect {
            response.extend_from_slice(&[4, 0, 8, 0, 2, 0, 0, 0]);
        }
        response
    }

    fn client_confirm(&mut self, mut reader: Reader<'_>) -> Result<Vec<Action>> {
        let actual = identity(&mut reader)?;
        reader.finish()?;
        if Some(actual) != self.identity {
            return Err(Error::Invalid("device client identity confirmation"));
        }
        self.confirmed = true;
        let mut actions = Vec::new();
        self.announce_devices(&mut actions);
        Ok(actions)
    }

    fn logged_on(&mut self, reader: Reader<'_>) -> Result<Vec<Action>> {
        reader.finish()?;
        if self.identity.is_none() || !self.capabilities {
            return Err(Error::Invalid("device logon before capabilities"));
        }
        let mut actions = Vec::new();
        if !self.announced {
            self.await_logon = false;
            self.announced = true;
            self.send_devices(&mut actions, Phase::All);
        } else if self.await_logon {
            self.await_logon = false;
            self.send_devices(&mut actions, Phase::AfterLogon);
        }
        Ok(actions)
    }

    fn device_reply(&mut self, mut reader: Reader<'_>) -> Result<Vec<Action>> {
        let id = reader.u32_le()?;
        let status = reader.u32_le()?;
        reader.finish()?;
        #[cfg(feature = "enterprise")]
        if self.enabled.contains(&id) {
            return self.peripheral_reply(id, status);
        }
        if id == 0 || id > self.last_id {
            return Err(Error::Invalid("device announcement response"));
        }
        if status != 0 && self.drives.contains_key(&id) {
            let mut actions = self.retire(id);
            actions.push(Action::Event(ChannelEvent::RequestRejected(Error::Server(
                status,
            ))));
            return Ok(actions);
        }
        Ok(Vec::new())
    }

    #[cfg(feature = "enterprise")]
    fn peripheral_reply(&mut self, id: u32, status: u32) -> Result<Vec<Action>> {
        if self.is_printer(id) {
            if !self.announced || self.await_logon {
                return Err(Error::Invalid("premature printer confirmation"));
            }
            if status == 0 {
                self.printer_accepted.insert(id);
            } else {
                self.printer_accepted.remove(&id);
            }
        }
        if status != 0 {
            self.enabled.remove(&id);
            return Ok(vec![Action::Event(ChannelEvent::RequestRejected(
                Error::Server(status),
            ))]);
        }
        Ok(Vec::new())
    }

    fn io_request(&mut self, mut reader: Reader<'_>) -> Result<Vec<Action>> {
        let device_id = reader.u32_le()?;
        let file_id = reader.u32_le()?;
        let completion_id = reader.u32_le()?;
        let major = reader.u32_le()?;
        let minor = reader.u32_le()?;
        if !self.announced
            || device_id == 0
            || (device_id > self.last_id && !self.enabled.contains(&device_id))
        {
            return Err(Error::Invalid("unannounced drive request"));
        }
        let failure = FailureBody::new(device_id, major, minor, reader.remaining());
        if !self.device_ready(device_id) {
            return Ok(vec![unavailable(device_id, completion_id, failure)]);
        }
        if reader.remaining().len() > 1024 * 1024 {
            return Err(Error::Limit("drive request body"));
        }
        if self.pending.len() >= 256 {
            return Err(Error::Limit("pending drive requests"));
        }
        let Entry::Vacant(slot) = self.pending.entry(completion_id) else {
            return Err(Error::Invalid("duplicate drive request"));
        };
        slot.insert((device_id, failure));
        Ok(vec![Action::Event(ChannelEvent::DriveRequest(
            DriveRequest {
                generation: self.generation,
                device_id,
                file_id,
                completion_id,
                major,
                minor,
                data: reader.remaining().to_vec(),
            },
        ))])
    }

    fn device_ready(&self, id: u32) -> bool {
        if id < crate::drive::PERIPHERAL_ID {
            return !self.await_logon && self.drives.contains_key(&id);
        }
        #[cfg(feature = "enterprise")]
        if self.is_printer(id) {
            return self.printer_accepted.contains(&id) && self.enabled.contains(&id);
        }
        self.enabled.contains(&id)
    }

    pub fn complete(&mut self, completion: DriveCompletion) -> Result<Vec<Action>> {
        if completion.generation != self.generation {
            return Ok(Vec::new());
        }
        if completion.device_id > 0
            && completion.device_id <= self.last_id
            && !self.drives.contains_key(&completion.device_id)
        {
            return Ok(Vec::new());
        }
        if self
            .pending
            .get(&completion.completion_id)
            .map(|&(id, _)| id)
            != Some(completion.device_id)
        {
            return Err(Error::Invalid("drive completion identity"));
        }
        if completion.data.len() > 1024 * 1024 {
            return Err(Error::Limit("drive completion"));
        }
        self.pending.remove(&completion.completion_id);
        let mut body = completion.device_id.to_le_bytes().to_vec();
        body.extend_from_slice(&completion.completion_id.to_le_bytes());
        body.extend_from_slice(&completion.status.to_le_bytes());
        body.extend(completion.data);
        Ok(vec![Action::Send(pdu(0x4943, &body))])
    }
    fn drive_state(&self) -> Action {
        Action::Event(ChannelEvent::Drives(crate::DriveList {
            generation: self.generation,
            hotplug: self.announced && !self.await_logon && self.can_remove,
            devices: self.drives.keys().copied().collect(),
        }))
    }

    pub(super) fn attach(&mut self, name: String) -> Result<Vec<Action>> {
        if !self.announced || self.await_logon || !self.can_remove {
            return Err(Error::Unsupported("live drive redirection"));
        }
        if self.drives.len() >= crate::drive::MAX_DRIVES
            || !crate::drive::valid_name(&name)
            || self.drives.values().any(|n| n.eq_ignore_ascii_case(&name))
        {
            return Err(Error::Invalid("shared drive names"));
        }
        // Never recycle a device ID. A delayed IRP must not resolve to another root.
        let id = self
            .last_id
            .checked_add(1)
            .filter(|&id| id < crate::drive::PERIPHERAL_ID)
            .ok_or(Error::Limit("drive device IDs"))?;
        let announcement = device_list(std::iter::once((id, &name)));
        self.drives.insert(id, name);
        self.last_id = id;
        Ok(vec![Action::Send(announcement), self.drive_state()])
    }

    pub(super) fn detach(&mut self, id: u32) -> Result<Vec<Action>> {
        if !self.announced || self.await_logon || !self.can_remove {
            return Err(Error::Unsupported("live drive redirection"));
        }
        if id == 0 || id > self.last_id {
            return Err(Error::Invalid("shared drive ID"));
        }
        if !self.drives.contains_key(&id) {
            return Ok(Vec::new());
        }
        let mut actions = self.retire(id);
        let mut body = 1u32.to_le_bytes().to_vec();
        body.extend_from_slice(&id.to_le_bytes());
        actions.push(Action::Send(pdu(REMOVE, &body)));
        Ok(actions)
    }

    fn retire(&mut self, id: u32) -> Vec<Action> {
        self.drives.remove(&id);
        // Revoke local access before waiting for any outstanding writes to the peer.
        let mut actions = vec![self.drive_state()];
        self.pending.retain(|&completion, &mut (device, failure)| {
            if device == id {
                actions.push(unavailable(device, completion, failure));
            }
            device != id
        });
        actions
    }

    fn announce_devices(&mut self, actions: &mut Vec<Action>) {
        if self.confirmed && self.capabilities && !self.announced {
            self.announced = true;
            self.send_devices(
                actions,
                if self.await_logon {
                    Phase::BeforeLogon
                } else {
                    Phase::All
                },
            );
        }
    }

    #[cfg(feature = "enterprise")]
    fn is_printer(&self, id: u32) -> bool {
        self.peripherals
            .iter()
            .any(|p| p.id() == id && p.is_printer())
    }

    #[cfg(feature = "enterprise")]
    fn peripherals_for(&self, phase: Phase) -> impl Iterator<Item = &crate::Peripheral> {
        self.peripherals.iter().filter(move |device| {
            self.enabled.contains(&device.id())
                && match phase {
                    Phase::BeforeLogon => !device.is_printer(),
                    Phase::AfterLogon => device.is_printer(),
                    Phase::All => true,
                }
        })
    }

    fn send_devices(&self, actions: &mut Vec<Action>, phase: Phase) {
        let drives = if phase == Phase::BeforeLogon {
            0
        } else {
            self.drives.len()
        };
        let mut packet = device_list(
            self.drives
                .iter()
                .take(drives)
                .map(|(&id, name)| (id, name)),
        );
        #[cfg(not(feature = "enterprise"))]
        let count = drives as u32;
        #[cfg(feature = "enterprise")]
        let count = {
            let mut count = drives as u32;
            for device in self.peripherals_for(phase) {
                count += 1;
                packet.extend(device.kind().to_le_bytes());
                packet.extend(device.id().to_le_bytes());
                let mut name = [0; 8];
                name[..device.name().len()].copy_from_slice(device.name().as_bytes());
                packet.extend(name);
                packet.extend((device.data().len() as u32).to_le_bytes());
                packet.extend(device.data());
            }
            count
        };
        if count > 0 || phase != Phase::AfterLogon {
            packet[4..8].copy_from_slice(&count.to_le_bytes());
            actions.push(Action::Send(packet));
        }
        if self.hotplug && phase != Phase::BeforeLogon {
            actions.push(self.drive_state());
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    BeforeLogon,
    AfterLogon,
    All,
}

fn unavailable(device: u32, completion: u32, failure: FailureBody) -> Action {
    let mut body = device.to_le_bytes().to_vec();
    body.extend_from_slice(&completion.to_le_bytes());
    body.extend_from_slice(&0xc000009du32.to_le_bytes()); // STATUS_DEVICE_NOT_CONNECTED
    failure.append(&mut body);
    Action::Send(pdu(0x4943, &body))
}

fn append_unicode_name(body: &mut Vec<u8>, name: &str) {
    let bytes = (name.encode_utf16().count() as u32 + 1) * 2;
    body.extend_from_slice(&bytes.to_le_bytes());
    body.extend(name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
}

fn device_list<'a>(drives: impl ExactSizeIterator<Item = (u32, &'a String)>) -> Vec<u8> {
    let mut body = (drives.len() as u32).to_le_bytes().to_vec();
    for (id, name) in drives {
        body.extend_from_slice(&8u32.to_le_bytes());
        body.extend_from_slice(&id.to_le_bytes());
        let mut dos_name = [0; 8];
        dos_name[..name.len()].copy_from_slice(name.as_bytes());
        body.extend_from_slice(&dos_name);
        // MS-RDPEFS 2.2.3.1: drive v2 keeps the DOS alias but adds the full Unicode name.
        append_unicode_name(&mut body, name);
    }
    pdu(DEVICES, &body)
}

// MS-RDPEFS 2.2.2.6 and 2.2.2.7.1 use the same protocol version values.
fn protocol_version(reader: &mut Reader<'_>) -> Result<u16> {
    if reader.u16_le()? != 1 {
        return Err(Error::Invalid("device protocol major version"));
    }
    match reader.u16_le()? {
        minor @ (2 | 5 | 10 | 12 | 13) => Ok(minor),
        _ => Err(Error::Invalid("device protocol minor version")),
    }
}

fn identity(reader: &mut Reader<'_>) -> Result<(u16, u32)> {
    let minor = protocol_version(reader)?;
    if minor < 12 {
        // Pre-v12 requires caller-supplied randomness for the client ID. Modern
        // Windows supplies an identity that this transport-free engine echoes.
        return Err(Error::Unsupported("legacy device protocol version"));
    }
    Ok((minor, reader.u32_le()?))
}

fn pdu(kind: u16, body: &[u8]) -> Vec<u8> {
    let mut data = CORE.to_le_bytes().to_vec();
    data.extend_from_slice(&kind.to_le_bytes());
    data.extend_from_slice(body);
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity_pdu(kind: u16, id: u32) -> Vec<u8> {
        let mut body = vec![1, 0, 12, 0];
        body.extend_from_slice(&id.to_le_bytes());
        pdu(kind, &body)
    }

    fn capabilities() -> Vec<u8> {
        let mut body = vec![1, 0, 0, 0, 1, 0, 44, 0, 2, 0, 0, 0];
        body.extend_from_slice(&[0; 8]);
        body.extend_from_slice(&[1, 0, 12, 0]);
        body.extend_from_slice(&[0; 24]);
        pdu(SERVER_CAPABILITY, &body)
    }

    #[test]
    fn drive_only_sessions_wait_for_negotiated_logon_before_announcing_or_opening() {
        let mut device = Device::new("PC", vec!["SHARE".into()], true);
        let mut caps = capabilities();
        caps[4] = 2;
        caps[36] = 7; // MS-RDPEFS 4.8: removal, display name and logon.
        caps.extend([4, 0, 8, 0, 2, 0, 0, 0]);
        device.receive(&identity_pdu(SERVER_ANNOUNCE, 42)).unwrap();
        let reply = device.receive(&caps).unwrap();
        assert!(matches!(&reply[0], Action::Send(b) if b[48..52] == [0; 4]));
        let before = device.receive(&identity_pdu(CLIENT_CONFIRM, 42)).unwrap();
        assert!(matches!(before.as_slice(), [Action::Send(b)] if *b == pdu(DEVICES, &[0; 4])));
        assert!(device.attach("OTHER".into()).is_err());
        let mut request = vec![0; 52];
        request[0] = 1;
        let create = pdu(0x4952, &request);
        assert!(matches!(device.receive(&create).unwrap().as_slice(),
            [Action::Send(b)] if b[12..16] == 0xc000009du32.to_le_bytes()));

        let logon = pdu(LOGGED_ON, &[]);
        let after = device.receive(&logon).unwrap();
        assert!(matches!(after.as_slice(),
            [Action::Send(b), Action::Event(ChannelEvent::Drives(state))]
                if b[4..12] == [1,0,0,0,8,0,0,0] && state.hotplug));
        assert!(device.receive(&logon).unwrap().is_empty());
        assert!(matches!(device.receive(&create).unwrap().as_slice(),
            [Action::Event(ChannelEvent::DriveRequest(request))] if request.device_id == 1));
    }

    #[test]
    #[cfg(feature = "enterprise")]
    fn special_device_count_matches_the_pre_logon_list() {
        use crate::Peripheral;
        let mut device = Device::new("PC", vec![], false).with_peripherals(vec![
            Peripheral::Serial("COM1".into()),
            Peripheral::Serial("COM2".into()),
            Peripheral::SmartCard,
            Peripheral::Printer(vec![0; 24]),
        ]);
        device.receive(&identity_pdu(SERVER_ANNOUNCE, 42)).unwrap();
        let mut caps = capabilities();
        caps[4] = 4;
        caps[36] = 4;
        for kind in [2, 3, 5] {
            caps.extend([kind, 0, 8, 0, 1, 0, 0, 0]);
        }
        let reply = device.receive(&caps).unwrap();
        let Action::Send(reply) = &reply[0] else {
            panic!()
        };
        let before = device.receive(&identity_pdu(CLIENT_CONFIRM, 42)).unwrap();
        let Action::Send(list) = &before[0] else {
            panic!()
        };
        assert_eq!(&list[4..8], &3u32.to_le_bytes());
        assert_eq!(&reply[48..52], &list[4..8]);
    }

    #[test]
    #[cfg(feature = "enterprise")]
    fn print_jobs_require_logon_and_queue_acceptance() {
        let printer = crate::Peripheral::Printer(vec![0; 24]);
        let id = printer.id();
        let mut device = Device::new("PC", vec![], false)
            .with_peripherals(vec![printer, crate::Peripheral::SmartCard]);
        device.receive(&identity_pdu(SERVER_ANNOUNCE, 42)).unwrap();
        let mut caps = capabilities();
        caps[4] = 3;
        caps[36] = 4;
        caps.extend([2, 0, 8, 0, 1, 0, 0, 0, 5, 0, 8, 0, 1, 0, 0, 0]);
        device.receive(&caps).unwrap();
        let before = device.receive(&identity_pdu(CLIENT_CONFIRM, 42)).unwrap();
        assert!(matches!(&before[..], [Action::Send(data)] if data[4..12]==[1,0,0,0,32,0,0,0]));
        let confirmation = pdu(0x6472, &[id.to_le_bytes(), [0; 4]].concat());
        assert!(device.receive(&confirmation).is_err());
        let after = device.receive(&pdu(LOGGED_ON, &[])).unwrap();
        assert!(matches!(&after[..], [Action::Send(data)] if data[4..12]==[1,0,0,0,4,0,0,0]));
        let body: Vec<_> = [id, 0, 34, 0, 0]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        for (major, size) in [(0u8, 20), (2, 20), (4, 21)] {
            let mut request = body.clone();
            request[12] = major;
            let reply = device.receive(&pdu(0x4952, &request)).unwrap();
            let [Action::Send(data)] = reply.as_slice() else {
                panic!("expected printer rejection");
            };
            assert_eq!(data.len(), size);
            assert_eq!(&data[4..8], &id.to_le_bytes());
            assert_eq!(&data[8..12], &34u32.to_le_bytes());
            assert_eq!(&data[12..16], &0xc000009du32.to_le_bytes());
        }
        device.receive(&confirmation).unwrap();
        assert!(matches!(
            device.receive(&pdu(0x4952, &body)).unwrap().as_slice(),
            [Action::Event(ChannelEvent::DriveRequest(_))]
        ));
    }

    #[test]
    #[cfg(feature = "enterprise")]
    fn multiple_ports_and_printers_share_one_capability_per_class_but_not_confirmations() {
        use crate::Peripheral;
        let first = Peripheral::printer_queue(1, "A", "First", true, true).unwrap();
        let second = Peripheral::printer_queue(2, "B", "Second", false, false).unwrap();
        let (a, b) = (first.id(), second.id());
        let all = vec![
            first,
            second,
            Peripheral::Serial("COM1".into()),
            Peripheral::Parallel("LPT1".into()),
            Peripheral::Serial("COM12".into()),
        ];
        let mut config = crate::ClientConfig {
            peripherals: all.clone(),
            ..Default::default()
        };
        config.validate().unwrap();
        config.peripherals.push(Peripheral::Serial("COM12".into()));
        assert!(config.validate().is_err());
        let mut device = Device::new("PC", vec![], false).with_peripherals(all);
        device.receive(&identity_pdu(SERVER_ANNOUNCE, 42)).unwrap();
        let mut caps = capabilities();
        caps[4] = 3;
        caps.extend([2, 0, 8, 0, 1, 0, 0, 0, 3, 0, 8, 0, 1, 0, 0, 0]);
        let responses = device.receive(&caps).unwrap();
        let Action::Send(response) = &responses[0] else {
            panic!()
        };
        assert_eq!(response[4], 3);
        let announced = device.receive(&identity_pdu(CLIENT_CONFIRM, 42)).unwrap();
        let Action::Send(list) = &announced[0] else {
            panic!()
        };
        assert_eq!(list[4], 5);
        for name in ["PRN1", "PRN2", "COM1", "LPT1", "COM12"] {
            assert!(list.windows(name.len()).any(|p| p == name.as_bytes()));
        }
        let msg = |id: u32| {
            [id, 0, 34, 0, 0]
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>()
        };
        device.receive(&pdu(0x6472, &msg(a)[..8])).unwrap();
        assert!(matches!(
            &device.receive(&pdu(0x4952, &msg(b))).unwrap()[..],
            [Action::Send(_)]
        ));
        let xps = |id: u32| {
            [0x55435052, id, 0]
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>()
        };
        assert!(device.receive(&xps(b)).is_err());
        let rejected = pdu(
            0x6472,
            &[b.to_le_bytes(), 0xc0000022u32.to_le_bytes()].concat(),
        );
        assert!(matches!(
            device.receive(&rejected).unwrap().as_slice(),
            [Action::Event(ChannelEvent::RequestRejected(Error::Server(
                0xc0000022
            )))]
        ));
        assert!(device.receive(&pdu(0x4952, &msg(b))).is_err());
        // Printer cache metadata must not affect the accepted queue.
        assert!(
            device
                .receive(&[0x52, 0x50, 0x43, 0x50, 3, 0, 0, 0, 0, 0, 0, 0])
                .unwrap()
                .is_empty()
        );
        assert!(
            matches!(&device.receive(&xps(a)).unwrap()[..],[Action::Event(ChannelEvent::PrinterXps{device_id,..})] if *device_id==a)
        );
    }

    #[test]
    #[cfg(feature = "enterprise")]
    fn peripherals_require_server_capabilities_and_stay_out_of_the_drive_list() {
        let mut device = Device::new("PC", vec![], true).with_peripherals(vec![
            crate::Peripheral::SmartCard,
            crate::Peripheral::Serial("COM1".into()),
        ]);
        device.receive(&identity_pdu(SERVER_ANNOUNCE, 42)).unwrap();
        let mut caps = capabilities();
        caps[4] = 2;
        caps.extend([5, 0, 8, 0, 1, 0, 0, 0]);
        let reply = device.receive(&caps).unwrap();
        let Action::Send(cap) = &reply[0] else {
            panic!()
        };
        assert_eq!(&cap[48..], &[1, 0, 0, 0, 5, 0, 8, 0, 1, 0, 0, 0]);
        let sent = device.receive(&identity_pdu(CLIENT_CONFIRM, 42)).unwrap();
        let Action::Send(list) = &sent[0] else {
            panic!()
        };
        assert_eq!(&list[4..12], &[1, 0, 0, 0, 32, 0, 0, 0]);
        assert_eq!(&list[16..], b"SCARD\0\0\0\0\0\0\0");
        assert!(
            matches!(&sent[1], Action::Event(ChannelEvent::Drives(state)) if state.devices.is_empty())
        );
        let mut body = list[12..16].to_vec();
        body.extend([0; 16]);
        let io = device.receive(&pdu(0x4952, &body)).unwrap();
        assert!(
            matches!(&io[0], Action::Event(ChannelEvent::DriveRequest(request)) if request.device_id == crate::Peripheral::SmartCard.id())
        );
    }

    #[test]
    fn hotplug_is_negotiated_and_retires_the_removed_device_and_pending_io() {
        let mut device = Device::new("Linux", Vec::new(), true);
        device.receive(&identity_pdu(SERVER_ANNOUNCE, 42)).unwrap();
        assert!(device.attach("Local1".into()).is_err());
        let mut caps = capabilities();
        caps[4] = 2;
        caps[36] = 1; // RDPDR_DEVICE_REMOVE_PDUS
        caps.extend([4, 0, 8, 0, 2, 0, 0, 0]);
        let response = device.receive(&caps).unwrap();
        let Action::Send(reply) = &response[0] else {
            panic!("expected capabilities")
        };
        assert_eq!(reply[36] & 1, 1);
        assert_eq!(&reply[52..], &[4, 0, 8, 0, 2, 0, 0, 0]);
        device.receive(&identity_pdu(CLIENT_CONFIRM, 42)).unwrap();
        let first = device.attach("Local1".into()).unwrap();
        let Action::Send(devices) = &first[0] else {
            panic!("device announcement")
        };
        assert_eq!(&devices[12..24], b"\x01\0\0\0Local1\0\0");
        assert_eq!(&devices[24..], b"\x0e\0\0\0L\0o\0c\0a\0l\0\x31\0\0\0");
        assert!(device.attach("LOCAL1".into()).is_err());
        assert!(device.attach("too-long".into()).is_err());
        let body: Vec<_> = [1u32, 2, 23, 12, 2]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        device.receive(&pdu(0x4952, &body)).unwrap();
        let removed = device.detach(1).unwrap();
        let Action::Send(failed) = &removed[1] else {
            panic!("completion")
        };
        assert_eq!(&failed[8..12], &23u32.to_le_bytes());
        assert_ne!(&failed[12..16], &[0; 4]);
        let Action::Send(remove) = &removed[2] else {
            panic!("remove")
        };
        assert_eq!(remove, &pdu(0x444d, &[1, 0, 0, 0, 1, 0, 0, 0]));
        let actions = device.receive(&pdu(0x4952, &body)).unwrap();
        assert!(matches!(&actions[0], Action::Send(reply) if reply == failed));
        assert!(device.detach(1).unwrap().is_empty());
        let second = device.attach("Local1".into()).unwrap();
        let Action::Send(devices) = &second[0] else {
            panic!("device announcement")
        };
        assert_eq!(&devices[12..16], &2u32.to_le_bytes());
        assert!(
            device
                .complete(DriveCompletion {
                    generation: 1,
                    device_id: 1,
                    completion_id: 23,
                    status: 0,
                    data: vec![1]
                })
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn failed_directory_query_includes_padding_even_before_logon() {
        let mut device = Device::new("PC", vec!["DATA".into()], false);
        device.receive(&identity_pdu(SERVER_ANNOUNCE, 42)).unwrap();
        let mut caps = capabilities();
        caps[36] = 4;
        device.receive(&caps).unwrap();
        device.receive(&identity_pdu(CLIENT_CONFIRM, 42)).unwrap();
        let mut body: Vec<_> = [1u32, 2, 23, 12, 1, 1]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        body.resize(52, 0);
        let actions = device.receive(&pdu(0x4952, &body)).unwrap();
        let [Action::Send(reply)] = actions.as_slice() else {
            panic!("expected a failed directory completion")
        };
        assert_eq!(&reply[12..16], &0xc000009du32.to_le_bytes());
        assert_eq!(&reply[16..], &[0; 5]);
    }

    #[test]
    fn withdrawn_drive_echoes_set_lengths_for_pending_and_late_requests() {
        let mut device = Device::new("PC", vec!["DATA".into()], true);
        device.receive(&identity_pdu(SERVER_ANNOUNCE, 42)).unwrap();
        let mut caps = capabilities();
        caps[4] = 2;
        caps[36] = 1;
        caps.extend([4, 0, 8, 0, 2, 0, 0, 0]);
        device.receive(&caps).unwrap();
        device.receive(&identity_pdu(CLIENT_CONFIRM, 42)).unwrap();
        let request = |major, length| {
            let mut body: Vec<_> = [1u32, 2, 23, major, 0, 4, length]
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect();
            body.resize(52 + length as usize, 0);
            pdu(0x4952, &body)
        };
        device.receive(&request(6, 40)).unwrap();
        let detached = device.detach(1).unwrap();
        let late = device.receive(&request(11, 8)).unwrap();
        for (action, length) in [(&detached[1], 40u32), (&late[0], 8)] {
            let Action::Send(reply) = action else {
                panic!("expected failed SET completion");
            };
            assert_eq!(&reply[12..16], &0xc000009du32.to_le_bytes());
            assert_eq!(&reply[16..], &length.to_le_bytes());
        }
    }

    #[test]
    fn hotplug_requires_drive_and_remove_support_and_honors_server_rejection() {
        for (drive, remove) in [(false, true), (true, false), (true, true)] {
            let mut device = Device::new("Linux", Vec::new(), true);
            device.receive(&identity_pdu(SERVER_ANNOUNCE, 42)).unwrap();
            let mut caps = capabilities();
            caps[36] = u8::from(remove);
            if drive {
                caps[4] = 2;
                caps.extend([4, 0, 8, 0, 2, 0, 0, 0]);
            }
            device.receive(&caps).unwrap();
            device.receive(&identity_pdu(CLIENT_CONFIRM, 42)).unwrap();
            let added = device.attach("Local1".into());
            if !drive || !remove {
                assert!(matches!(added, Err(Error::Unsupported(_))));
                continue;
            }
            assert!(added.is_ok());
            let reply = device
                .receive(&pdu(0x6472, &[1, 0, 0, 0, 0x22, 0, 0, 0xc0]))
                .unwrap();
            assert!(
                matches!(&reply[0], Action::Event(ChannelEvent::Drives(state)) if state.devices.is_empty())
            );
            assert!(matches!(
                &reply[1],
                Action::Event(ChannelEvent::RequestRejected(Error::Server(0xc0000022)))
            ));
        }
    }

    #[test]
    fn shared_drives_negotiate_only_the_requested_class_even_when_all_are_offered() {
        let mut device = Device::new("PC", vec!["SHARE".into()], false);
        device.receive(&identity_pdu(SERVER_ANNOUNCE, 42)).unwrap();
        let mut offer = capabilities();
        offer[4] = 5;
        for class in [2, 3, 4, 5] {
            offer.extend([class, 0, 8, 0, 1, 0, 0, 0]);
        }
        let reply = device.receive(&offer).unwrap();
        let Action::Send(caps) = &reply[0] else {
            panic!("expected device capabilities")
        };
        assert_eq!(&caps[4..6], &2u16.to_le_bytes());
        assert_eq!(&caps[48..], &[0, 0, 0, 0, 4, 0, 8, 0, 2, 0, 0, 0]);
        let listed = device.receive(&identity_pdu(CLIENT_CONFIRM, 42)).unwrap();
        let Action::Send(devices) = &listed[0] else {
            panic!("expected drive announcement")
        };
        assert_eq!(&devices[4..12], &[1, 0, 0, 0, 8, 0, 0, 0]);
        assert_eq!(&devices[16..24], b"SHARE\0\0\0");
        assert_eq!(&devices[24..], b"\x0c\0\0\0S\0H\0A\0R\0E\0\0\0");
    }

    #[test]
    fn negotiates_control_without_advertising_any_devices() {
        let mut device = Device::new("Linux", Vec::new(), false);
        let reply = device.receive(&identity_pdu(SERVER_ANNOUNCE, 42)).unwrap();
        assert_eq!(reply.len(), 2);
        let Action::Send(announce) = &reply[0] else {
            panic!("expected announce")
        };
        assert_eq!(announce, &identity_pdu(CLIENT_CONFIRM, 42));
        let Action::Send(name) = &reply[1] else {
            panic!("expected name")
        };
        assert_eq!(&name[4..16], &[1, 0, 0, 0, 0, 0, 0, 0, 12, 0, 0, 0]);
        assert_eq!(&name[16..], b"L\0i\0n\0u\0x\0\0\0");
        let response = device.receive(&capabilities()).unwrap();
        assert_eq!(response.len(), 1);
        let Action::Send(caps) = &response[0] else {
            panic!("expected capabilities")
        };
        assert_eq!(caps.len(), 52);
        assert_eq!(&caps[4..8], &[1, 0, 0, 0]);
        let response = device.receive(&identity_pdu(CLIENT_CONFIRM, 42)).unwrap();
        let Action::Send(devices) = &response[0] else {
            panic!("expected empty device list")
        };
        assert_eq!(devices, &pdu(DEVICES, &[0; 4]));
    }

    #[test]
    fn invalid_general_capabilities_do_not_advance_negotiation() {
        let mut device = Device::new("PC", vec!["C".into()], false);
        device.receive(&identity_pdu(SERVER_ANNOUNCE, 42)).unwrap();
        for (offset, value) in [(26, 99), (24, 2), (12, 3), (4, 65)] {
            let mut invalid = capabilities();
            invalid[offset] = value;
            assert!(device.receive(&invalid).is_err(), "offset {offset}");
            assert!(device.receive(&pdu(LOGGED_ON, &[])).is_err());
        }
        let mut duplicate = capabilities();
        duplicate[4] = 2;
        duplicate.extend_from_within(8..);
        assert!(device.receive(&duplicate).is_err());
        let mut v1 = capabilities();
        v1[10] = 40;
        v1[12] = 1;
        v1.truncate(48);
        let out = device.receive(&v1).unwrap();
        assert!(matches!(out.as_slice(), [Action::Send(caps)]
            if caps[8..16] == [1, 0, 40, 0, 1, 0, 0, 0] && caps[48..] == [4, 0, 8, 0, 2, 0, 0, 0]));
        assert!(
            matches!(device.receive(&pdu(LOGGED_ON, &[])).unwrap().as_slice(),
            [Action::Send(list)] if list[4..8] == 1u32.to_le_bytes())
        );
        assert!(
            device
                .receive(&identity_pdu(CLIENT_CONFIRM, 42))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn rejects_mismatched_confirmation_and_truncated_capabilities() {
        let mut device = Device::new("Linux", Vec::new(), false);
        device.receive(&identity_pdu(SERVER_ANNOUNCE, 42)).unwrap();
        assert!(device.receive(&identity_pdu(CLIENT_CONFIRM, 43)).is_err());
        let mut caps = capabilities();
        caps.pop();
        assert!(device.receive(&caps).is_err());
    }

    #[test]
    fn server_reannounce_resets_the_device_handshake() {
        let mut device = Device::new("Linux", Vec::new(), false);
        device.receive(&identity_pdu(SERVER_ANNOUNCE, 42)).unwrap();
        device.receive(&capabilities()).unwrap();
        device.receive(&identity_pdu(CLIENT_CONFIRM, 42)).unwrap();
        device.receive(&identity_pdu(SERVER_ANNOUNCE, 43)).unwrap();
        assert!(
            device
                .receive(&identity_pdu(CLIENT_CONFIRM, 43))
                .unwrap()
                .is_empty()
        );
        assert_eq!(device.receive(&capabilities()).unwrap().len(), 2);
    }
    #[test]
    fn saturated_drive_queue_accepts_a_retry_after_completion() {
        let mut device = Device::new("PC", vec!["C".into()], false);
        device.receive(&identity_pdu(SERVER_ANNOUNCE, 42)).unwrap();
        device.receive(&capabilities()).unwrap();
        device.receive(&identity_pdu(CLIENT_CONFIRM, 42)).unwrap();
        assert!(device.receive(&pdu(0x6472, &[0; 8])).is_err());
        let accepted = pdu(0x6472, &[1, 0, 0, 0, 0, 0, 0, 0]);
        assert!(device.receive(&accepted).unwrap().is_empty());
        let read = |id: u32| {
            let mut body = [0; 52];
            body[0] = 1;
            body[8..12].copy_from_slice(&id.to_le_bytes());
            body[12] = 3;
            pdu(0x4952, &body)
        };
        let mut oversized = read(0);
        oversized.resize(24 + 1024 * 1024 + 1, 0);
        assert!(matches!(device.receive(&oversized), Err(Error::Limit(_))));
        let first = device.receive(&read(0)).unwrap();
        let [Action::Event(ChannelEvent::DriveRequest(request))] = &first[..] else {
            panic!("read request");
        };
        for id in 1..256 {
            device.receive(&read(id)).unwrap();
        }
        assert!(matches!(device.receive(&read(256)), Err(Error::Limit(_))));
        device.complete(request.device_not_connected()).unwrap();
        assert!(matches!(device.receive(&read(256)).unwrap().as_slice(),
            [Action::Event(ChannelEvent::DriveRequest(req))] if req.completion_id == 256));
    }

    #[test]
    fn a_duplicate_completion_id_does_not_replace_the_outstanding_request() {
        let mut device = Device::new("PC", vec!["C".into(), "D".into()], false);
        device.receive(&identity_pdu(SERVER_ANNOUNCE, 42)).unwrap();
        device.receive(&capabilities()).unwrap();
        device.receive(&identity_pdu(CLIENT_CONFIRM, 42)).unwrap();
        let mut body = [0; 20];
        body[0] = 1;
        body[8] = 7;
        let out = device.receive(&pdu(0x4952, &body)).unwrap();
        let [Action::Event(ChannelEvent::DriveRequest(first))] = &out[..] else {
            panic!("first request");
        };
        body[0] = 2;
        assert!(device.receive(&pdu(0x4952, &body)).is_err());
        let replies = device.complete(first.device_not_connected()).unwrap();
        assert!(matches!(&replies[..], [Action::Send(b)]
            if b[4..12] == [1, 0, 0, 0, 7, 0, 0, 0]));
        assert!(
            matches!(device.receive(&pdu(0x4952, &body)).unwrap().as_slice(),
            [Action::Event(ChannelEvent::DriveRequest(req))] if req.device_id == 2)
        );
    }

    #[test]
    fn shared_drive_requests_require_announcement_and_matching_completion_epoch() {
        let mut device = Device::new("Linux", vec!["Local1".into()], false);
        device.receive(&identity_pdu(SERVER_ANNOUNCE, 42)).unwrap();
        device.receive(&capabilities()).unwrap();
        let actions = device.receive(&identity_pdu(CLIENT_CONFIRM, 42)).unwrap();
        let Action::Send(devices) = &actions[0] else {
            panic!("device announcement")
        };
        assert_eq!(&devices[4..8], &1u32.to_le_bytes());
        assert_eq!(&devices[16..24], b"Local1\0\0");
        let mut body = Vec::new();
        for value in [1u32, 0, 23, 0, 0] {
            body.extend_from_slice(&value.to_le_bytes());
        }
        let actions = device.receive(&pdu(0x4952, &body)).unwrap();
        let Action::Event(ChannelEvent::DriveRequest(request)) = &actions[0] else {
            panic!("drive request")
        };
        let completion = request.device_not_connected();
        assert_eq!(completion.status, 0xc000009d);
        assert_eq!(completion.data, [0; 5]);
        let responses = device.complete(completion).unwrap();
        assert!(matches!(responses.as_slice(), [Action::Send(bytes)]
            if bytes[4..16] == [1, 0, 0, 0, 23, 0, 0, 0, 0x9d, 0, 0, 0xc0]));
        // A completed ID can be reused within the same device epoch.
        device.receive(&pdu(0x4952, &body)).unwrap();
        let created = request.complete(Ok(vec![3, 0, 0, 0, 1]));
        let responses = device.complete(created).unwrap();
        assert!(matches!(responses.as_slice(), [Action::Send(bytes)]
            if bytes[12..] == [0, 0, 0, 0, 3, 0, 0, 0, 1]));
        device.receive(&identity_pdu(SERVER_ANNOUNCE, 43)).unwrap();
        assert!(
            device
                .complete(request.device_not_connected())
                .unwrap()
                .is_empty()
        );
    }
}
