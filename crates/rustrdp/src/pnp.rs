//! MS-RDPEPNP device information and PNP device I/O.
#[cfg(test)]
mod tests;

use crate::{Error, Result, wire::Reader};
use std::collections::{BTreeMap, BTreeSet};

/// Device information listener (MS-RDPEPNP 2.1).
pub const INFO: &str = "PNPDR";
/// A separate DVC instance per remote file handle.
pub const IO: &str = "FileRedirectorChannel";
const INVALID: Error = Error::Invalid("PNP request");
const LIMIT: usize = 4 * 1024 * 1024 - 32;

#[derive(Default)]
enum Phase {
    #[default]
    Version,
    Logon,
    Ready,
}

/// Instance identifiers already made visible to the authenticated session.
#[derive(Default)]
pub struct Directory {
    phase: Phase,
    announced: BTreeSet<u32>,
}

/// Exposed driver identifiers. Caller-owned file paths must never be included.
#[derive(Clone)]
pub struct Device {
    /// Unique within the connection. Do not reuse an ID for a different device.
    pub id: u32,
    /// Interface class GUIDs in Microsoft mixed-endian layout.
    pub interfaces: Vec<[u8; 16]>,
    /// Driver hardware identifiers.
    pub hardware: Vec<String>,
    /// Driver compatibility identifiers.
    pub compatible: Vec<String>,
    /// Human-readable device description.
    pub description: String,
}

fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}
fn multisz(values: &[String]) -> Result<Vec<u8>> {
    if values.is_empty() {
        return Ok(Vec::new());
    }
    if values.len() > 64
        || values
            .iter()
            .any(|v| v.is_empty() || v.len() > 512 || v.contains('\0'))
    {
        return Err(INVALID);
    }
    let mut text = values.join("\0");
    text.push_str("\0\0");
    Ok(text.encode_utf16().flat_map(u16::to_le_bytes).collect())
}

impl Device {
    fn append(&self, out: &mut Vec<u8>) -> Result<()> {
        if self.interfaces.len() > 16
            || self.description.len() > 1024
            || self.description.contains('\0')
        {
            return Err(INVALID);
        }
        out.extend(self.id.to_le_bytes());
        let size = out.len();
        out.extend([0; 4]);
        for block in [
            self.interfaces.concat(),
            multisz(&self.hardware)?,
            multisz(&self.compatible)?,
            self.description
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect(),
        ] {
            out.extend((block.len() as u32).to_le_bytes());
            out.extend(block);
        }
        out.extend(words(&[4, 2]));
        let count = (out.len() - size - 4) as u32;
        out[size..size + 4].copy_from_slice(&count.to_le_bytes());
        Ok(())
    }
}

impl Directory {
    /// Negotiate the device info subprotocol and consume the server logon signal.
    pub fn receive(&mut self, bytes: &[u8]) -> Result<Option<Vec<u8>>> {
        let mut r = Reader::new(bytes);
        if r.u32_le()? as usize != bytes.len() {
            return Err(INVALID);
        }
        match (&self.phase, r.u32_le()?) {
            (Phase::Version, 101) if r.u32_le()? == 1 => {
                let minor = r.u32_le()?;
                let _capabilities = r.u32_le()?;
                r.finish()?;
                self.phase = Phase::Logon;
                Ok(Some(words(&[20, 101, 1, minor.min(6), 1])))
            }
            (Phase::Logon, 103) => {
                r.finish()?;
                self.phase = Phase::Ready;
                Ok(None)
            }
            _ => Err(INVALID),
        }
    }
    /// The server has authenticated the session.
    pub fn ready(&self) -> bool {
        matches!(self.phase, Phase::Ready)
    }
    /// Whether a remote create request may address this ID.
    pub fn contains(&self, id: u32) -> bool {
        self.announced.contains(&id)
    }
    /// Atomically validate a local snapshot and emit only removals and additions.
    pub fn synchronize(&mut self, devices: &[Device]) -> Result<Vec<Vec<u8>>> {
        if !self.ready() || devices.len() > 32 {
            return Err(INVALID);
        }
        let ids: BTreeSet<_> = devices.iter().map(|d| d.id).collect();
        if ids.len() != devices.len() {
            return Err(INVALID);
        }
        let mut replies = self
            .announced
            .difference(&ids)
            .map(|id| words(&[12, 104, *id]))
            .collect::<Vec<_>>();
        let additions = ids.difference(&self.announced).count();
        if additions != 0 {
            let mut msg = words(&[0, 102, additions as u32]);
            for device in devices.iter().filter(|d| !self.contains(d.id)) {
                device.append(&mut msg)?;
            }
            if msg.len() > LIMIT {
                return Err(Error::Limit("PNP device list"));
            }
            let size = msg.len() as u32;
            msg[..4].copy_from_slice(&size.to_le_bytes());
            replies.push(msg);
        }
        self.announced = ids;
        Ok(replies)
    }
}

/// Parameters provided for an open of a previously announced device. The host
/// must independently restrict access, disposition, driver flags and IOCTLs.
#[derive(Debug, PartialEq, Eq)]
pub struct Open {
    /// Connection-specific client device ID.
    pub device_id: u32,
    /// dwDesiredAccess.
    pub access: u32,
    /// dwShareMode.
    pub share: u32,
    /// dwCreationDisposition.
    pub disposition: u32,
    /// dwFlagsAndAttributes.
    pub flags: u32,
}

/// A bounded request for the device bound to this particular channel.
#[derive(Debug, PartialEq, Eq)]
pub enum Operation {
    /// Create a single handle for this DVC.
    Open(Open),
    /// Positioned read.
    Read {
        /// Requested buffer size.
        length: usize,
        /// Combined high and low offsets.
        offset: u64,
    },
    /// Positioned write.
    Write {
        /// Payload, omitting the trailing unused byte.
        data: Vec<u8>,
        /// Combined high and low offsets.
        offset: u64,
    },
    /// Device-specific operation. Accept only codes for the selected device class.
    Control {
        /// Driver control code.
        code: u32,
        /// Input bytes.
        input: Vec<u8>,
        /// Output buffer including any initial contents provided by the server.
        output: Vec<u8>,
    },
}

/// Action after validating an entire FileRedirectorChannel message.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    /// Send a protocol-level response on the same channel.
    Reply(Vec<u8>),
    /// Perform this operation locally, then complete it by ID.
    Request(u32, Operation),
    /// Cancel the identified pending I/O, which still requires a completion.
    Cancel(u32),
}

/// Result of the I/O performed by the host.
pub enum Output {
    /// The device handle has been opened.
    Opened,
    /// Number of bytes written.
    Written(u32),
    /// Data returned by a read or a control operation.
    Data(Vec<u8>),
}
enum Expected {
    Open,
    Write(usize),
    Data(usize),
}
#[derive(Default)]
enum State {
    #[default]
    Capabilities,
    Create,
    Opening,
    Active,
    Failed,
}

/// FileRedirectorChannel state. Use a fresh instance for each server CREATE.
#[derive(Default)]
pub struct Channel {
    state: State,
    pending: BTreeMap<u32, Expected>,
}

fn length(r: &mut Reader<'_>) -> Result<usize> {
    let n = r.u32_le()? as usize;
    if n > LIMIT {
        return Err(Error::Limit("PNP transfer"));
    }
    Ok(n)
}

impl Channel {
    /// Process a server message. Protocol errors require closing this DVC.
    pub fn receive(&mut self, bytes: &[u8]) -> Result<Action> {
        let mut r = Reader::new(bytes);
        let id = r.u32_le()? & 0x00ff_ffff;
        let function = r.u32_le()?;
        if function == 5 && matches!(self.state, State::Capabilities) {
            if r.u16_le()? < 4 {
                return Err(INVALID);
            }
            r.finish()?;
            self.state = State::Create;
            let mut reply = id.to_le_bytes().to_vec();
            // Version 4 does not promise asynchronous driver events.
            reply.extend(4u16.to_le_bytes());
            return Ok(Action::Reply(reply));
        }
        if function == 6 && matches!(self.state, State::Active) {
            let target = r.u32_le()? >> 8;
            r.finish()?;
            return Ok(Action::Cancel(target));
        }
        if self.pending.len() >= 16 || self.pending.contains_key(&id) {
            return Err(INVALID);
        }
        let (op, expected) = match (&self.state, function) {
            (State::Create, 4) => {
                let open = Open {
                    device_id: r.u32_le()?,
                    access: r.u32_le()?,
                    share: r.u32_le()?,
                    disposition: r.u32_le()?,
                    flags: r.u32_le()?,
                };
                r.finish()?;
                self.state = State::Opening;
                (Operation::Open(open), Expected::Open)
            }
            (State::Active, 0 | 1) => {
                let length = length(&mut r)?;
                let offset = (u64::from(r.u32_le()?) << 32) | u64::from(r.u32_le()?);
                if function == 0 {
                    r.finish()?;
                    (Operation::Read { length, offset }, Expected::Data(length))
                } else {
                    let data = r.take(length)?.to_vec();
                    r.skip(1)?;
                    r.finish()?;
                    (Operation::Write { data, offset }, Expected::Write(length))
                }
            }
            (State::Active, 2) => {
                let code = r.u32_le()?;
                let n = length(&mut r)?;
                let size = length(&mut r)?;
                let input = r.take(n)?.to_vec();
                let provided = r.remaining_len().checked_sub(1).ok_or(INVALID)?;
                if provided != 0 && provided != size {
                    return Ok(Action::Reply(
                        [words(&[id, 0x8007007a, 0]), vec![0]].concat(),
                    ));
                }
                let output = if provided == 0 {
                    vec![0; size]
                } else {
                    r.take(provided)?.to_vec()
                };
                (
                    Operation::Control {
                        code,
                        input,
                        output,
                    },
                    Expected::Data(size),
                )
            }
            _ => return Err(INVALID),
        };
        self.pending.insert(id, expected);
        Ok(Action::Request(id, op))
    }

    /// Encode a matching completion, using HRESULT on failure.
    pub fn complete(
        &mut self,
        id: u32,
        result: std::result::Result<Output, u32>,
    ) -> Result<Vec<u8>> {
        let expected = self.pending.remove(&id).ok_or(INVALID)?;
        let mut reply = words(&[id, result.as_ref().err().copied().unwrap_or(0)]);
        match (expected, result) {
            (Expected::Open, Ok(Output::Opened)) => self.state = State::Active,
            (Expected::Open, Err(_)) => self.state = State::Failed,
            (Expected::Write(max), Ok(Output::Written(n))) if n as usize <= max => {
                reply.extend(n.to_le_bytes())
            }
            (Expected::Data(max), Ok(Output::Data(data))) if data.len() <= max => {
                reply.extend((data.len() as u32).to_le_bytes());
                reply.extend(data);
                reply.push(0);
            }
            (Expected::Write(_), Err(_)) => reply.extend([0; 4]),
            (Expected::Data(_), Err(_)) => reply.extend([0; 5]),
            _ => return Err(INVALID),
        }
        Ok(reply)
    }
}
