//! MS-RDPEUSB client for a single explicitly selected physical device.
//!
//! The server creates separate control and device instances of [CHANNEL_NAME].
//! Feed complete DVC messages to [Client::receive]. The caller owns the USB
//! adapter and must isolate potentially blocking USB calls from the RDP reader.

use crate::{Error, Result, wire::Reader};

mod selection;
#[cfg(test)]
mod tests;
mod transfer;

/// Dynamic virtual channel name, without the CREATE terminator.
pub const CHANNEL_NAME: &str = "URBDRC";
/// Upper bound on an individual USB transfer.
pub const MAX_TRANSFER: usize = 1024 * 1024;

const PROXY: u32 = 1 << 30;
const STUB: u32 = 2 << 30;
const NOTIFY_CLIENT: u32 = PROXY | 2;
const NOTIFY_SERVER: u32 = PROXY | 3;
const SINK: u32 = PROXY | 1;
const DEVICE: u32 = 4;
const DEVICE_REQUEST: u32 = PROXY | DEVICE;
const NOT_SUPPORTED: u32 = 0x80070032;

/// Local facts required for ADD_DEVICE. All interfaces must belong to the
/// same active configuration and be exclusively owned by the adapter.
pub struct Descriptor {
    /// Vendor ID.
    pub vendor: u16,
    /// Product ID.
    pub product: u16,
    /// BCD device revision.
    pub revision: u16,
    /// Stable nonzero container GUID in canonical byte order.
    pub container: [u8; 16],
    /// Active USB configuration value.
    pub configuration: u8,
    /// Actual connection is at least high speed.
    pub high_speed: bool,
    /// All settings of claimed interfaces, including the default setting zero.
    pub interfaces: Vec<Interface>,
}

/// One USB interface in the active configuration.
pub struct Interface {
    /// USB interface number.
    pub number: u8,
    /// Alternate setting from this interface descriptor.
    pub alternate: u8,
    /// Class, subclass and protocol codes.
    pub class: [u8; 3],
    /// Endpoints in descriptor order.
    pub endpoints: Vec<Endpoint>,
}

/// USB endpoint transfer type as encoded in USBD_PIPE_INFORMATION.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum PipeType {
    /// Scheduled USB packets.
    Isochronous = 1,
    /// Reliable bulk data.
    Bulk = 2,
    /// Interrupt transactions.
    Interrupt = 3,
}

/// One data endpoint in a specific interface setting.
#[derive(Clone, Copy, Debug)]
pub struct Endpoint {
    /// USB address with the IN direction in bit 7.
    pub address: u8,
    /// Maximum packet length.
    pub packet: u16,
    /// Polling interval in USB units.
    pub interval: u8,
    /// Transfer semantics declared by the physical device.
    pub kind: PipeType,
}

/// USB control setup. The data stage length is the slice length.
#[derive(Clone, Copy, Debug)]
pub struct Setup {
    /// bmRequestType, including direction and recipient.
    pub kind: u8,
    /// bRequest.
    pub request: u8,
    /// wValue.
    pub value: u16,
    /// wIndex.
    pub index: u16,
}

/// Validated operation on the selected device.
#[derive(Debug)]
pub enum Operation {
    /// One default control pipe operation.
    Control(Setup),
    /// A bulk or interrupt transfer on a negotiated endpoint.
    Pipe(Endpoint),
    /// Clear the endpoint halt condition.
    ClearHalt(Endpoint),
}

/// Local transfer outcome mapped to USBD_STATUS in TS_URB_RESULT_HEADER.
#[derive(Clone, Copy, Debug)]
pub enum Fault {
    /// Endpoint stalled.
    Stall,
    /// Local I/O deadline expired.
    Timeout,
    /// No device remains at the selected address.
    Disconnected,
    /// The operation is outside the adapter's capabilities.
    Unsupported,
    /// A field or handle was invalid.
    Invalid,
    /// All packets of a valid isochronous request failed.
    Isochronous,
    /// The operating system cancelled the operation.
    Cancelled,
    /// Other device error.
    Failure,
}

/// A single USB packet within a contiguous transfer buffer. Its requested
/// capacity and its device-reported length are distinct for short reads.
#[derive(Debug)]
pub struct IsoPacket {
    capacity: u32,
    result: std::result::Result<u32, Fault>,
}

impl IsoPacket {
    /// Reserved bytes at the next offset in the transfer buffer.
    pub fn capacity(&self) -> u32 {
        self.capacity
    }

    /// Record the actual length or failure reported by the host controller.
    pub fn complete(&mut self, result: std::result::Result<u32, Fault>) {
        self.result = result;
    }
}

/// Session-scoped adapter. Transfers run on the caller's isolated device worker.
pub trait Device {
    /// Claim the selected device only when the device DVC is ready.
    fn attach(&mut self) -> Option<Descriptor>;
    /// Release any claims, including on DVC shutdown.
    fn detach(&mut self);
    /// Select an alternate setting on an interface already claimed by this adapter.
    fn set_alternate(&mut self, _interface: u8, _setting: u8) -> std::result::Result<(), Fault> {
        Err(Fault::Unsupported)
    }
    /// Execute a USBD_START_ISO_TRANSFER_ASAP request. Complete each packet,
    /// returning the start frame (zero if the host API does not report it).
    /// Only expose isochronous endpoints when this operation is available.
    fn isochronous(
        &mut self,
        _endpoint: Endpoint,
        _packets: &mut [IsoPacket],
        _data: &mut [u8],
    ) -> std::result::Result<u32, Fault> {
        Err(Fault::Unsupported)
    }
    /// Fill an IN buffer or consume an OUT buffer and return the actual size.
    fn transfer(
        &mut self,
        operation: Operation,
        data: &mut [u8],
    ) -> std::result::Result<usize, Fault>;
}

#[derive(Default)]
struct Link {
    id: u32,
    ready: bool,
}

/// One control DVC, one device DVC and the server's request completion interface.
pub struct Client<D: Device> {
    device: D,
    control: Option<Link>,
    channel: Option<Link>,
    active: Option<Descriptor>,
    callback: Option<u32>,
    selection: selection::Selection,
}

impl<D: Device> Client<D> {
    /// Create an idle client. No host resources are claimed at this point.
    pub fn new(device: D) -> Self {
        Self {
            device,
            control: None,
            channel: None,
            active: None,
            callback: None,
            selection: selection::Selection::default(),
        }
    }

    /// Accept the initial control instance, then the requested device instance.
    pub fn open(&mut self, id: u32) -> Result<()> {
        let link = Link { id, ready: false };
        match &self.control {
            None => self.control = Some(link),
            Some(control) if control.id != id && control.ready && self.channel.is_none() => {
                self.channel = Some(link)
            }
            _ => return Err(Error::Invalid("unexpected USB channel")),
        }
        Ok(())
    }

    /// Process one complete URBDRC PDU. Return complete replies on the same DVC.
    /// On an error close this DVC, leaving unrelated desktop traffic intact.
    pub fn receive(&mut self, id: u32, bytes: &[u8]) -> Result<Vec<Vec<u8>>> {
        let control = self.control.as_ref().is_some_and(|link| link.id == id);
        let link = if control {
            &mut self.control
        } else {
            &mut self.channel
        };
        let link = link
            .as_mut()
            .filter(|l| l.id == id)
            .ok_or(Error::Invalid("unknown USB channel"))?;
        // MS-RDPEUSB 3.1.5: ignore malformed and out-of-sequence messages.
        if bytes.len() < 12 || bytes.len() > MAX_TRANSFER + 65560 {
            return Ok(Vec::new());
        }
        let mut reader = Reader::new(bytes);
        let interface = reader.u32_le()?;
        let msg = reader.u32_le()?;
        let function = reader.u32_le()?;
        let body = reader.remaining();
        match (interface, function) {
            (0, 0x100) if !link.ready && body == 1u32.to_le_bytes() => {
                Ok(vec![words(&[0, msg, 1, 0])])
            }
            (NOTIFY_CLIENT, 0x100) if !link.ready && body.len() == 12 => {
                if body != words(&[1, 0, 0]) {
                    return Err(Error::Unsupported("USB channel version"));
                }
                let mut replies = vec![
                    words(&[NOTIFY_SERVER, msg, 0x100, 1, 0, 0]),
                    words(&[NOTIFY_SERVER, 0, 1]),
                ];
                if control {
                    replies.push(words(&[SINK, 0, 0x100]));
                } else {
                    let descriptor = self
                        .device
                        .attach()
                        .ok_or(Error::Unsupported("USB device unavailable"))?;
                    let Some(announcement) = descriptor.announce() else {
                        self.device.detach();
                        return Err(Error::Invalid("local USB descriptor"));
                    };
                    self.active = Some(descriptor);
                    replies.push(announcement);
                }
                link.ready = true;
                Ok(replies)
            }
            // An unsupported QI_RSP consists solely of the response header
            // (MS-RDPEXPS 2.2.2.1.2).
            (iface, 2) if iface >> 30 == 1 && body.len() == 16 => {
                Ok(vec![words(&[(iface & 0x3fff_ffff) | STUB, msg])])
            }
            (DEVICE_REQUEST, _) if !control && link.ready => {
                if (function == 1 && body.is_empty()) || (function == 0x107 && body.len() == 4) {
                    self.close(id);
                    return Err(Error::Unsupported("USB device retracted"));
                }
                let Some(active) = &self.active else {
                    return Ok(Vec::new());
                };
                let reply = match function {
                    0x101 => {
                        if body == [0; 4] {
                            self.callback = None;
                        } else if body.len() == 8
                            && self.callback.is_none()
                            && reader.u32_le()? != 0
                        {
                            self.callback = Some(PROXY | (reader.u32_le()? & 0x3fff_ffff));
                        }
                        None
                    }
                    0x104 if body.len() == 8 => Some(active.text(msg, reader.u32_le()?)),
                    // No in-flight transfer remains on this synchronous worker
                    // when a CANCEL_REQUEST for an earlier message arrives.
                    0x102 | 0x103 if self.callback.is_some() => {
                        self.callback.and_then(|cb| io_control(cb, msg, body))
                    }
                    0x105 | 0x106 if self.callback.is_some() => {
                        let Some(cb) = self.callback else {
                            return Ok(Vec::new());
                        };
                        transfer::receive(
                            &mut self.device,
                            active,
                            &mut self.selection,
                            [cb, msg, function],
                            body,
                        )?
                    }
                    _ => None,
                };
                Ok(reply.into_iter().collect())
            }
            _ => Ok(Vec::new()),
        }
    }

    /// Forget closed instance IDs and release the physical device once.
    pub fn close(&mut self, id: u32) {
        let root = self.control.as_ref().is_some_and(|c| c.id == id);
        if root {
            self.control = None
        }
        if root || self.channel.as_ref().is_some_and(|c| c.id == id) {
            self.channel = None;
            self.callback = None;
            self.selection = selection::Selection::default();
            if self.active.take().is_some() {
                self.device.detach()
            }
        }
    }
}

impl<D: Device> Drop for Client<D> {
    fn drop(&mut self) {
        if self.active.is_some() {
            self.device.detach()
        }
    }
}

fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|n| n.to_le_bytes()).collect()
}

fn utf16(output: &mut Vec<u8>, text: &str) {
    let chars = text.encode_utf16().chain([0]);
    output.extend(((chars.clone().count()) as u32).to_le_bytes());
    output.extend(chars.flat_map(u16::to_le_bytes));
}

impl Descriptor {
    // MS-RDPEUSB 2.2.11. The minimum nonzero buffering request is 10 ms.
    fn jitter_ms(&self) -> u32 {
        if self
            .interfaces
            .iter()
            .flat_map(|i| &i.endpoints)
            .any(|ep| ep.kind == PipeType::Isochronous && ep.packet != 0)
        {
            10
        } else {
            0
        }
    }
    /// Validate the adapter's table once. Selection can then identify every
    /// alternate by its interface number and restore the default on rollback.
    fn valid_interfaces(&self) -> bool {
        let mut settings = std::collections::BTreeSet::new();
        for iface in &self.interfaces {
            if !settings.insert((iface.number, iface.alternate)) || iface.endpoints.len() > 30 {
                return false;
            }
            let mut addresses = [false; 256];
            for ep in &iface.endpoints {
                if !(1..=15).contains(&(ep.address & 0x7f))
                    || std::mem::replace(&mut addresses[usize::from(ep.address)], true)
                {
                    return false;
                }
            }
        }
        settings
            .iter()
            .all(|&(number, _)| settings.contains(&(number, 0)))
    }

    fn announce(&self) -> Option<Vec<u8>> {
        let mut defaults = self.interfaces.iter().filter(|i| i.alternate == 0);
        let first = defaults.next()?;
        if self.container == [0; 16]
            || self.configuration == 0
            || self.interfaces.len() > 255
            || !self.valid_interfaces()
        {
            return None;
        }
        let mut packet = words(&[SINK, 0, 0x101, 1, DEVICE]);
        let id = u128::from_be_bytes(self.container);
        utf16(&mut packet, &format!("{id:032X}"));
        let base = format!("USB\\VID_{:04X}&PID_{:04X}", self.vendor, self.product);
        utf16(
            &mut packet,
            &format!("{base}&REV_{:04X}\0{base}\0", self.revision),
        );
        let [class, subclass, protocol] = first.class;
        let class = format!("USB\\Class_{class:02X}");
        let sub = format!("{class}&SubClass_{subclass:02X}");
        let composite = if defaults.next().is_some() {
            "USB\\COMPOSITE\0"
        } else {
            ""
        };
        utf16(
            &mut packet,
            &format!("{sub}&Prot_{protocol:02X}\0{sub}\0{class}\0{composite}"),
        );
        let hex = format!("{id:032X}");
        utf16(
            &mut packet,
            &format!(
                "{{{}-{}-{}-{}-{}}}",
                &hex[..8],
                &hex[8..12],
                &hex[12..16],
                &hex[16..20],
                &hex[20..]
            ),
        );
        // USB_DEVICE_CAPABILITIES, MS-RDPEUSB 2.2.11.
        packet.extend(words(&[
            28,
            2,
            0x600,
            if self.high_speed { 0x200 } else { 0x110 },
            0,
            self.high_speed.into(),
            self.jitter_ms(),
        ]));
        Some(packet)
    }

    fn text(&self, msg: u32, kind: u32) -> Vec<u8> {
        let mut packet = words(&[STUB | DEVICE, msg]);
        if kind == 0 {
            utf16(
                &mut packet,
                &format!("USB {:04X}:{:04X}", self.vendor, self.product),
            );
            packet.extend([0; 4]);
        } else {
            packet.extend(words(&[0, NOT_SUPPORTED]));
        }
        packet
    }
}

fn io_control(callback: u32, msg: u32, body: &[u8]) -> Option<Vec<u8>> {
    let mut r = Reader::new(body);
    let code = r.u32_le().ok()?;
    let input = r.u32_le().ok()?;
    r.skip(input as usize).ok()?;
    let output = r.u32_le().ok()?;
    let request = r.u32_le().ok()?;
    r.finish().ok()?;
    let mut reply = words(&[callback, msg, 0x100, request]);
    if code == 0x220013 && input == 0 && output == 4 {
        // The device is claimed and the port is enabled and connected.
        reply.extend(words(&[0, 4, 4, 3]));
    } else {
        reply.extend(words(&[NOT_SUPPORTED, 0, 0]));
    }
    Some(reply)
}
