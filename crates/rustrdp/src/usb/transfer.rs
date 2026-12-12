//! TS_URB request decoding and completions (MS-RDPEUSB 2.2.6 through 2.2.10).
use super::*;

use super::selection::Selection;

const NO_ACK: u32 = 1 << 31;
const ISOCH: u16 = 10;

struct Request<'a> {
    input: bool,
    id: u32,
    function: u16,
    fields: &'a [u8],
    length: usize,
    output: &'a [u8],
}

impl<'a> Request<'a> {
    fn parse(input: bool, bytes: &'a [u8]) -> Option<Self> {
        let mut r = Reader::new(bytes);
        let size = r.u32_le().ok()? as usize;
        let mut urb = Reader::new(r.take(size).ok()?);
        if usize::from(urb.u16_le().ok()?) != size {
            return None;
        }
        let function = urb.u16_le().ok()?;
        let id = urb.u32_le().ok()?;
        let length = r.u32_le().ok()? as usize;
        // NoAck is restricted to negotiated isochronous OUT transfers.
        if (id & NO_ACK != 0 && (input || function != ISOCH))
            || r.remaining_len() != if input { 0 } else { length }
        {
            return None;
        }
        Some(Self {
            input,
            id,
            function,
            fields: urb.remaining(),
            length,
            output: r.remaining(),
        })
    }

    fn operation(&self, selection: &Selection) -> Option<std::result::Result<Operation, Fault>> {
        let mut r = Reader::new(self.fields);
        let kind = if self.input { 128 } else { 0 };
        let op = match self.function {
            9 | 30 | 49 => {
                let handle = r.u32_le().ok()?;
                let Some(endpoint) = selection.get(handle) else {
                    return Some(Err(Fault::Invalid));
                };
                if endpoint.kind == PipeType::Isochronous {
                    return Some(Err(Fault::Invalid));
                }
                if self.function == 9 {
                    let flags = r.u32_le().ok()?;
                    if (flags & 1 != 0) != self.input || endpoint.address & 128 != kind {
                        return None;
                    }
                    Operation::Pipe(endpoint)
                } else if self.input && self.length == 0 {
                    Operation::ClearHalt(endpoint)
                } else {
                    return None;
                }
            }
            8 | 50 => {
                if r.u32_le().ok()? != 0 {
                    return Some(Err(Fault::Invalid));
                }
                r.skip(if self.function == 8 { 4 } else { 8 }).ok()?;
                let setup = Setup {
                    kind: r.u8().ok()?,
                    request: r.u8().ok()?,
                    value: r.u16_le().ok()?,
                    index: r.u16_le().ok()?,
                };
                if usize::from(r.u16_le().ok()?) != self.length {
                    return None;
                }
                Operation::Control(setup)
            }
            11 | 36 | 40 if self.input => {
                let kind = match self.function {
                    11 => 128,
                    36 => 130,
                    _ => 129,
                };
                Operation::Control(Setup {
                    kind,
                    request: 6,
                    value: r.u16_le().ok()?,
                    index: r.u16_le().ok()?,
                })
            }
            23..=28 => {
                let flags = r.u32_le().ok()?;
                let recipient = (self.function - 23) % 3;
                let kind = if flags & 1 != 0 { 128 } else { 0 }
                    | if self.function < 26 { 0x40 } else { 0x20 }
                    | recipient as u8;
                r.skip(1).ok()?;
                let setup = Setup {
                    kind,
                    request: r.u8().ok()?,
                    value: r.u16_le().ok()?,
                    index: r.u16_le().ok()?,
                };
                r.skip(2).ok()?;
                Operation::Control(setup)
            }
            38 if self.input => Operation::Control(Setup {
                kind: 128,
                request: 8,
                value: 0,
                index: 0,
            }),
            19..=21 | 39 if self.input => {
                let index = r.u16_le().ok()?;
                r.skip(2).ok()?;
                let (kind, request) = if self.function == 39 {
                    (129, 10)
                } else {
                    (128 + (self.function - 19) as u8, 0)
                };
                Operation::Control(Setup {
                    kind,
                    request,
                    value: 0,
                    index,
                })
            }
            _ => return Some(Err(Fault::Unsupported)),
        };
        r.finish().ok()?;
        if let Operation::Control(s) = op {
            let allowed = match s.kind & 0x60 {
                0 => s.kind & 128 != 0 && matches!(s.request, 0 | 6 | 8 | 10),
                0x20 | 0x40 => true,
                _ => false,
            };
            if !allowed
                || self.length > usize::from(u16::MAX)
                || (s.kind & 128 != kind && !(self.input && self.length == 0))
            {
                return Some(Err(Fault::Unsupported));
            }
        }
        Some(Ok(op))
    }
}

impl Fault {
    fn status(self) -> u32 {
        match self {
            Self::Stall => 0xc0000004,
            Self::Timeout => 0xc0006000,
            Self::Disconnected => 0xc0007000,
            Self::Unsupported => 0xc0000e00,
            Self::Invalid => 0x80000300,
            Self::Failure => 0x80000800,
            Self::Isochronous => 0xc0000b00,
            Self::Cancelled => 0xc0010000,
        }
    }
}

struct Isochronous {
    endpoint: Endpoint,
    packets: Vec<IsoPacket>,
}

impl Isochronous {
    fn parse(
        req: &Request<'_>,
        selection: &Selection,
        high_speed: bool,
    ) -> std::result::Result<Self, Fault> {
        let mut r = Reader::new(req.fields);
        let mut word = || r.u32_le().map_err(|_| Fault::Invalid);
        let endpoint = selection.get(word()?).ok_or(Fault::Invalid)?;
        let flags = word()?;
        let _start = word()?;
        let count = word()? as usize;
        let _errors = word()?;
        if endpoint.kind != PipeType::Isochronous
            || (flags & 1 != 0) != req.input
            || (endpoint.address & 128 != 0) != req.input
            || count == 0
            || count > if high_speed { 1024 } else { 255 }
            || req.fields.len() != 20 + count * 12
            || req.length == 0
        {
            return Err(Fault::Invalid);
        }
        // libusb schedules ASAP only. Never silently shift an explicitly timed request.
        if flags & 4 == 0 {
            return Err(Fault::Unsupported);
        }
        // Offset, rather than the completion-only Length, defines each buffer slot.
        let mut previous = word()?;
        if previous != 0 {
            return Err(Fault::Invalid);
        }
        let mut packets = Vec::with_capacity(count);
        for index in 0..count {
            let _length = word()?;
            let _status = word()?;
            let end = if index + 1 < count {
                word()?
            } else {
                req.length as u32
            };
            let capacity = end.checked_sub(previous).ok_or(Fault::Invalid)?;
            if capacity > u32::from(endpoint.packet) || end as usize > req.length {
                return Err(Fault::Invalid);
            }
            packets.push(IsoPacket {
                capacity,
                result: Err(Fault::Failure),
            });
            previous = end;
        }
        Ok(Self { endpoint, packets })
    }

    fn execute(
        mut self,
        req: &Request<'_>,
        device: &mut impl Device,
        data: &mut Vec<u8>,
        extra: &mut Vec<u8>,
    ) -> Result<std::result::Result<usize, Fault>> {
        req.buffer(data);
        let frame = device.isochronous(self.endpoint, &mut self.packets, data);
        let mut offset = 0;
        let mut size = 0;
        let mut errors = 0u32;
        let count = self.packets.len() as u32;
        extra.reserve_exact(12 + 12 * self.packets.len());
        extra.extend(
            [frame.unwrap_or_default(), count, 0]
                .into_iter()
                .flat_map(u32::to_le_bytes),
        );
        for slot in self.packets {
            let (actual, status) = match frame.and(slot.result) {
                Ok(n) if n <= slot.capacity => (n, 0),
                Ok(_) => return Err(Error::Limit("USB isochronous packet length")),
                Err(fault) => {
                    errors += 1;
                    (0, fault.status())
                }
            };
            extra.extend(
                [offset as u32, if req.input { actual } else { 0 }, status]
                    .into_iter()
                    .flat_map(u32::to_le_bytes),
            );
            // MS-RDPEUSB 2.2.10.5: omit gaps, failed packets and unused capacity
            // from the wire data while retaining the original descriptor offsets.
            if req.input && actual != 0 && offset != size {
                data.copy_within(offset..offset + actual as usize, size);
            }
            size += actual as usize;
            offset += slot.capacity as usize;
        }
        extra[8..12].copy_from_slice(&errors.to_le_bytes());
        Ok(frame.and(if errors == count {
            Err(Fault::Isochronous)
        } else {
            Ok(size)
        }))
    }
}

impl Request<'_> {
    fn buffer(&self, data: &mut Vec<u8>) {
        if self.input {
            data.resize(self.length, 0);
        } else {
            data.extend(self.output);
        }
    }
}

pub(super) fn receive(
    device: &mut impl Device,
    desc: &Descriptor,
    selection: &mut Selection,
    header: [u32; 3],
    body: &[u8],
) -> Result<Option<Vec<u8>>> {
    let [callback, msg, function] = header;
    let Some(req) = Request::parse(function == 0x105, body) else {
        return Ok(None);
    };
    let mut data = Vec::new();
    let mut extra = Vec::new();
    let result = if req.length > MAX_TRANSFER {
        Err(Fault::Invalid)
    } else if req.input && matches!(req.function, 0 | 1) {
        selection
            .apply(device, desc, req.function == 1, req.fields)?
            .map(|bytes| {
                extra = bytes;
                0
            })
    } else if req.function == ISOCH {
        match Isochronous::parse(&req, selection, desc.high_speed) {
            Ok(transfer) => transfer.execute(&req, device, &mut data, &mut extra)?,
            Err(fault) => Err(fault),
        }
    } else if req.input && req.function == 2 && req.fields.len() == 4 {
        // ABORT_PIPE: this worker has no pending transfers at this point.
        let handle = Reader::new(req.fields).u32_le()?;
        if selection.get(handle).is_some() {
            Ok(0)
        } else {
            Err(Fault::Invalid)
        }
    } else {
        let Some(op) = req.operation(selection) else {
            return Ok(None);
        };
        op.and_then(|op| {
            req.buffer(&mut data);
            device.transfer(op, &mut data)
        })
    };
    let (size, status) = match result {
        Ok(n) if n <= req.length => (n, 0),
        Ok(_) => return Err(Error::Limit("USB device transfer length")),
        Err(fault) => (0, fault.status()),
    };
    if req.id & NO_ACK != 0 {
        return Ok(None);
    }
    let with_data = req.input && size != 0;
    let length = (8 + extra.len()) as u32;
    let mut reply = words(&[
        callback,
        msg,
        if with_data { 0x101 } else { 0x102 },
        req.id,
        length,
        length,
        status,
    ]);
    reply.extend(extra);
    reply.extend(words(&[
        if status == 0 { 0 } else { 0x8007001f },
        size as u32,
    ]));
    if with_data {
        reply.extend(&data[..size])
    }
    Ok(Some(reply))
}
