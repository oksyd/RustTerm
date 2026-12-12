//! Local USB ownership and bounded I/O on the RDP peripheral worker.

use rusb::{Context, DeviceHandle, Speed, TransferType, UsbContext};
use rustrdp::usb::{
    Client, Descriptor, Device, Endpoint, Fault, Interface, IsoPacket, Operation, PipeType,
};
use std::time::Duration;

mod isochronous;

const IO_TIMEOUT: Duration = Duration::from_millis(500);

pub(super) struct Usb(Client<Adapter>);

impl Usb {
    pub(super) fn new(ids: (u16, u16)) -> Option<Self> {
        let context = Context::new().ok()?;
        let list = context.devices().ok()?;
        let physical = single(list.iter().filter(|d| {
            d.device_descriptor()
                .is_ok_and(|desc| (desc.vendor_id(), desc.product_id()) == ids)
        }))?;
        let adapter = Adapter {
            physical,
            claim: None,
        };
        let config = adapter.physical.active_config_descriptor().ok()?;
        // Probe access and suitability without claiming a device on a server
        // that might never negotiate USB redirection.
        adapter.describe(&config)?;
        adapter.access(&config)?;
        Some(Self(Client::new(adapter)))
    }

    pub(super) fn open(&mut self, id: u32) -> Option<Vec<Vec<u8>>> {
        self.0.open(id).ok()?;
        Some(Vec::new())
    }

    pub(super) fn data(&mut self, id: u32, bytes: &[u8]) -> Option<Vec<Vec<u8>>> {
        self.0.receive(id, bytes).ok()
    }

    pub(super) fn close(&mut self, id: u32) {
        self.0.close(id);
    }
}

fn single<T>(values: impl IntoIterator<Item = T>) -> Option<T> {
    let mut items = values.into_iter();
    let selected = items.next()?;
    items.next().is_none().then_some(selected)
}

fn allowed(class: u8, interfaces: impl IntoIterator<Item = u8>) -> bool {
    let mut classes = interfaces.into_iter().peekable();
    matches!(class, 0 | 0xef | 0xff) && classes.peek().is_some() && classes.all(|c| c == 0xff)
}

fn bcd(v: rusb::Version) -> u16 {
    let major = u16::from(v.major());
    (major / 10) << 12 | (major % 10) << 8 | u16::from(v.minor()) << 4 | u16::from(v.sub_minor())
}

struct Adapter {
    physical: rusb::Device<Context>,
    claim: Option<DeviceHandle<Context>>,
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
    }

    #[test]
    fn version_preserves_all_the_bcd_digits() {
        assert_eq!(bcd(rusb::Version::from_bcd(0x1234)), 0x1234);
    }
}
