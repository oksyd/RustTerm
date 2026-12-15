//! Local USB ownership and bounded I/O on the RDP peripheral worker.

use rusb::{Context, DeviceHandle, Speed, TransferType, UsbContext};
use rustrdp::usb::{
    Client, Descriptor, Device, Endpoint, Fault, Interface, IsoPacket, Operation, PipeType,
};
use std::time::Duration;

mod isochronous;

const IO_TIMEOUT: Duration = Duration::from_millis(500);

use super::{Epoch, Reply, mpsc};
use std::collections::BTreeMap;
type Physical = rusb::Device<Context>;

enum Choice {
    Raw((u16, u16)),
    #[cfg(target_os = "linux")]
    Media(String),
}

pub(super) struct Usb {
    client: Client<Adapter>,
    context: Context,
    choices: Vec<Choice>,
    connected: BTreeMap<usize, Physical>,
    epochs: BTreeMap<u32, Epoch>,
}

#[cfg(target_os = "linux")]
fn media_interfaces(interfaces: impl IntoIterator<Item = [u8; 3]>) -> bool {
    let mut items = interfaces.into_iter().peekable();
    // Redirecting a composite USB device transfers all interfaces, including
    // e.g. an unrelated debugging interface. Never do that for a media grant.
    items.peek().is_some() && items.all(|class| class == [6, 1, 1])
}

#[cfg(target_os = "linux")]
fn media_id(ids: (u16, u16), serial: Option<&str>, address: (u8, u8)) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(ids.0.to_be_bytes());
    hash.update(ids.1.to_be_bytes());
    if let Some(s) = serial.filter(|s| !s.is_empty()) {
        hash.update([1]);
        hash.update(s.as_bytes());
    } else {
        // Scope serial-less devices to this attachment.
        hash.update([0, address.0, address.1]);
    }
    hex::encode(hash.finalize())
}

#[cfg(target_os = "linux")]
fn media(d: &Physical) -> Option<(String, String)> {
    let cfg = d.active_config_descriptor().ok()?;
    if !media_interfaces(cfg.interfaces().flat_map(|i| {
        i.descriptors()
            .map(|s| [s.class_code(), s.sub_class_code(), s.protocol_code()])
    })) {
        return None;
    }
    let descriptor = d.device_descriptor().ok()?;
    let ids = (descriptor.vendor_id(), descriptor.product_id());
    let adapter = Adapter {
        physical: d.clone(),
        claim: None,
        media: true,
    };
    let h = adapter.access(&cfg)?;
    let serial = h.read_serial_number_string_ascii(&descriptor).ok();
    let token = media_id(ids, serial.as_deref(), (d.bus_number(), d.address()));
    let label = h
        .read_product_string_ascii(&descriptor)
        .ok()
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .unwrap_or_else(|| format!("MTP/PTP {:04x}:{:04x}", ids.0, ids.1));
    Some((token, label))
}

/// Accessible portable devices identified without persisting local names.
#[cfg(target_os = "linux")]
pub fn portable_devices() -> Vec<(String, String)> {
    let Some(list) = Context::new().and_then(|cx| cx.devices()).ok() else {
        return vec![];
    };
    super::camera::choices(list.iter().filter_map(|d| media(&d)).collect())
}

impl Usb {
    pub(super) fn new(config: &super::RdpConfig) -> Option<Self> {
        let choices = config
            .usb_devices
            .iter()
            .filter_map(|v| crate::config::rdp::usb_ids(v).map(Choice::Raw));
        #[cfg(target_os = "linux")]
        let choices = choices.chain(
            config
                .portable_devices
                .iter()
                .filter(|_| config.portable)
                .cloned()
                .map(Choice::Media),
        );
        let choices = choices.collect::<Vec<_>>();
        if choices.is_empty() {
            return None;
        }
        let mut usb = Self {
            client: Client::empty(),
            context: Context::new().ok()?,
            choices,
            connected: BTreeMap::new(),
            epochs: BTreeMap::new(),
        };
        usb.refresh(None);
        Some(usb)
    }

    pub(super) fn available(&self, media: bool) -> usize {
        self.connected
            .keys()
            .filter(|&&i| matches!(self.choices[i], Choice::Raw(_)) != media)
            .count()
    }

    pub(super) fn channel_count(&self) -> usize {
        self.choices.len() + 1
    }
    pub(super) fn active(&self) -> bool {
        !self.epochs.is_empty()
    }

    pub(super) fn refresh(&mut self, replies: Option<&mpsc::Sender<Reply>>) {
        let Ok(list) = self.context.devices() else {
            return;
        };
        for (index, choice) in self.choices.iter().enumerate() {
            if let Some(current) = self.connected.get(&index) {
                if list.iter().any(|d| d.as_raw() == current.as_raw()) {
                    continue;
                }
                self.connected.remove(&index);
                if let Some(id) = self.client.remove(index)
                    && let Some(epoch) = self.epochs.remove(&id)
                    && let Some(tx) = replies
                {
                    let _ = tx.blocking_send(Reply::Channel(id, epoch, None));
                }
            }
            let Some(physical) = single(list.iter().filter(|d| {
                match choice {
                    Choice::Raw(ids) => d
                        .device_descriptor()
                        .is_ok_and(|desc| (desc.vendor_id(), desc.product_id()) == *ids),
                    #[cfg(target_os = "linux")]
                    Choice::Media(token) => media(d).is_some_and(|(id, _)| id == *token),
                }
            })) else {
                continue;
            };
            if self
                .connected
                .values()
                .any(|d| d.as_raw() == physical.as_raw())
            {
                continue;
            }
            let adapter = Adapter {
                physical: physical.clone(),
                claim: None,
                media: !matches!(choice, Choice::Raw(_)),
            };
            let Ok(cfg) = physical.active_config_descriptor() else {
                continue;
            };
            if adapter.describe(&cfg).is_none() || adapter.access(&cfg).is_none() {
                continue;
            }
            let Ok(request) = self.client.insert(index, adapter) else {
                continue;
            };
            self.connected.insert(index, physical);
            if let Some((id, msg)) = request
                && let Some(&epoch) = self.epochs.get(&id)
                && let Some(tx) = replies
            {
                let _ = tx.blocking_send(Reply::Channel(id, epoch, Some(msg)));
            }
        }
    }
    pub(super) fn open(&mut self, id: u32, epoch: Epoch) -> Option<Vec<Vec<u8>>> {
        self.client.open(id).ok()?;
        self.epochs.insert(id, epoch);
        Some(Vec::new())
    }
    pub(super) fn data(&mut self, id: u32, bytes: &[u8]) -> Option<Vec<Vec<u8>>> {
        self.client.receive(id, bytes).ok()
    }
    pub(super) fn close(&mut self, id: u32) {
        self.epochs.remove(&id);
        self.client.close(id);
    }
}

fn single<T>(values: impl IntoIterator<Item = T>) -> Option<T> {
    let mut items = values.into_iter();
    let selected = items.next()?;
    items.next().is_none().then_some(selected)
}

fn allowed(class: u8, interfaces: impl IntoIterator<Item = u8>) -> bool {
    let mut classes = interfaces.into_iter().peekable();
    // Still image, printer and vendor interfaces only. Never detach a
    // kernel driver or expose composite keyboards, disks or security keys.
    matches!(class, 0 | 6 | 7 | 0xef | 0xff)
        && classes.peek().is_some()
        && classes.all(|c| matches!(c, 6 | 7 | 0xff))
}

fn bcd(v: rusb::Version) -> u16 {
    let major = u16::from(v.major());
    (major / 10) << 12 | (major % 10) << 8 | u16::from(v.minor()) << 4 | u16::from(v.sub_minor())
}

struct Adapter {
    physical: rusb::Device<Context>,
    claim: Option<DeviceHandle<Context>>,
    media: bool,
}

impl Adapter {
    fn access(&self, config: &rusb::ConfigDescriptor) -> Option<DeviceHandle<Context>> {
        let handle = self.physical.open().ok()?;
        for iface in config.interfaces() {
            match handle.kernel_driver_active(iface.number()) {
                Ok(false) | Err(rusb::Error::NotSupported) => {}
                _ => return None,
            }
        }
        Some(handle)
    }

    fn describe(&self, config: &rusb::ConfigDescriptor) -> Option<Descriptor> {
        let d = self.physical.device_descriptor().ok()?;
        let classes = config
            .interfaces()
            .flat_map(|i| i.descriptors().map(|desc| desc.class_code()));
        if !allowed(d.class_code(), classes) {
            return None;
        }
        let mut interfaces = Vec::new();
        for iface in config.interfaces() {
            if !iface.descriptors().any(|d| d.setting_number() == 0) {
                return None;
            }
            for desc in iface.descriptors() {
                let mut endpoints = Vec::new();
                for ep in desc.endpoint_descriptors() {
                    let mut packet = ep.max_packet_size();
                    let kind = match ep.transfer_type() {
                        TransferType::Interrupt => PipeType::Interrupt,
                        TransferType::Bulk => PipeType::Bulk,
                        // A zero-bandwidth default setting can have a zero-size
                        // endpoint. No data can flow until a usable setting is selected.
                        TransferType::Isochronous if packet == 0 && desc.setting_number() == 0 => {
                            PipeType::Isochronous
                        }
                        TransferType::Isochronous if (1..=16).contains(&ep.interval()) => {
                            packet = isochronous::capacity(
                                packet,
                                self.physical.speed(),
                                ep.extra().unwrap_or_default(),
                            )?;
                            PipeType::Isochronous
                        }
                        _ => return None,
                    };
                    endpoints.push(Endpoint {
                        address: ep.address(),
                        packet,
                        interval: ep.interval(),
                        kind,
                    });
                }
                interfaces.push(Interface {
                    number: iface.number(),
                    alternate: desc.setting_number(),
                    class: [
                        desc.class_code(),
                        desc.sub_class_code(),
                        desc.protocol_code(),
                    ],
                    endpoints,
                });
            }
        }
        if self.media && !interfaces.iter().all(|s| s.class == [6, 1, 1]) {
            return None;
        }
        let mut location = Vec::from(d.vendor_id().to_be_bytes());
        location.extend(d.product_id().to_be_bytes());
        location.push(self.physical.bus_number());
        location.extend(
            self.physical
                .port_numbers()
                .unwrap_or_else(|_| vec![self.physical.address()]),
        );
        let container = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, &location);
        Some(Descriptor {
            vendor: d.vendor_id(),
            product: d.product_id(),
            revision: bcd(d.device_version()),
            container: *container.as_bytes(),
            configuration: config.number(),
            interfaces,
            high_speed: matches!(
                self.physical.speed(),
                Speed::High | Speed::Super | Speed::SuperPlus
            ),
        })
    }
}

impl Device for Adapter {
    fn attach(&mut self) -> Option<Descriptor> {
        let config = self.physical.active_config_descriptor().ok()?;
        let descriptor = self.describe(&config)?;
        let handle = self.access(&config)?;
        // Never detach kernel drivers or change the active configuration.
        // A partial claim unwinds on DeviceHandle::drop.
        for interface in descriptor.interfaces.iter().filter(|i| i.alternate == 0) {
            handle.claim_interface(interface.number).ok()?;
        }
        if handle.active_configuration().ok()? != descriptor.configuration {
            return None;
        }
        self.claim = Some(handle);
        Some(descriptor)
    }
    fn detach(&mut self) {
        self.claim = None
    }
    fn set_alternate(&mut self, number: u8, setting: u8) -> Result<(), Fault> {
        self.claim
            .as_ref()
            .ok_or(Fault::Disconnected)?
            .set_alternate_setting(number, setting)
            .map_err(fault)
    }
    fn isochronous(
        &mut self,
        endpoint: Endpoint,
        packets: &mut [IsoPacket],
        data: &mut [u8],
    ) -> Result<u32, Fault> {
        let handle = self.claim.as_ref().ok_or(Fault::Disconnected)?;
        #[cfg(windows)]
        if endpoint.address & 128 != 0
            && !isochronous::windows_input_layout(
                endpoint,
                matches!(
                    self.physical.speed(),
                    Speed::High | Speed::Super | Speed::SuperPlus
                ),
                packets.iter().map(IsoPacket::capacity),
            )
        {
            return Err(Fault::Unsupported);
        }
        isochronous::transfer(handle, endpoint.address, packets, data)
    }
    fn transfer(&mut self, operation: Operation, bytes: &mut [u8]) -> Result<usize, Fault> {
        let handle = self.claim.as_ref().ok_or(Fault::Disconnected)?;
        match operation {
            Operation::Control(s) if s.kind & 128 != 0 => {
                handle.read_control(s.kind, s.request, s.value, s.index, bytes, IO_TIMEOUT)
            }
            Operation::Control(s) => {
                handle.write_control(s.kind, s.request, s.value, s.index, bytes, IO_TIMEOUT)
            }
            Operation::Pipe(ep) => match (ep.kind, ep.address & 128 != 0) {
                (PipeType::Interrupt, true) => handle.read_interrupt(ep.address, bytes, IO_TIMEOUT),
                (PipeType::Interrupt, false) => {
                    handle.write_interrupt(ep.address, bytes, IO_TIMEOUT)
                }
                (PipeType::Bulk, true) => handle.read_bulk(ep.address, bytes, IO_TIMEOUT),
                (PipeType::Bulk, false) => handle.write_bulk(ep.address, bytes, IO_TIMEOUT),
                (PipeType::Isochronous, _) => return Err(Fault::Invalid),
            },
            Operation::ClearHalt(ep) => handle.clear_halt(ep.address).map(|_| 0),
        }
        .map_err(fault)
    }
}
fn fault(error: rusb::Error) -> Fault {
    match error {
        rusb::Error::NoDevice => Fault::Disconnected,
        rusb::Error::Timeout => Fault::Timeout,
        rusb::Error::Pipe => Fault::Stall,
        rusb::Error::NotSupported => Fault::Unsupported,
        rusb::Error::InvalidParam | rusb::Error::Overflow => Fault::Invalid,
        _ => Fault::Failure,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_must_be_unambiguous_and_exclude_host_managed_interfaces() {
        assert_eq!(single([2, 3]), None);
        assert_eq!(single([5]), Some(5));
        assert_eq!(single(std::iter::empty::<usize>()), None);
        for class in [3, 8, 9, 11, 14, 0xe0] {
            assert!(!allowed(0, [255, class]));
            assert!(!allowed(class, [255]));
        }
        assert!(!allowed(0, []));
        assert!(allowed(0xff, [255]));
        assert!(allowed(0, [255, 255]));
        for class in [6, 7] {
            assert!(allowed(0, [class]));
            assert!(allowed(class, [class]));
            assert!(!allowed(class, [class, 3]));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn portable_selection_excludes_unrelated_interfaces_and_does_not_store_a_serial() {
        assert!(media_interfaces([[6, 1, 1]]));
        for other in [[3, 1, 1], [255, 66, 1], [8, 6, 80], [0, 0, 0]] {
            assert!(!media_interfaces([[6, 1, 1], other]));
        }
        assert!(!media_interfaces([]));
        let a = media_id((0x1234, 0x1111), Some("camera-A"), (2, 4));
        assert_eq!(a, media_id((0x1234, 0x1111), Some("camera-A"), (1, 5)));
        assert_ne!(a, media_id((0x1234, 0x1111), Some("camera-B"), (2, 4)));
        assert!(!a.contains("camera"));
        assert_ne!(
            media_id((0x1234, 0x1111), None, (2, 4)),
            media_id((0x1234, 0x1111), None, (2, 5))
        );
    }

    #[test]
    fn version_preserves_all_the_bcd_digits() {
        assert_eq!(bcd(rusb::Version::from_bcd(0x1234)), 0x1234);
    }
}
