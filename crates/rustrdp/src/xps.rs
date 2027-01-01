//! MS-RDPEXPS. Bind each DVC to one approved RDPDR printer.
use crate::{Error, Result, wire::Reader};

/// Printer ticket interface.
pub const TICKET: &str = "TSVCTKT";
/// Virtual printer driver interface.
pub const DRIVER: &str = "XPSRD";
const MAX_PAYLOAD: usize = 4 * 1024 * 1024;
const INVALID_ARG: u32 = 0x80070057;
const NOT_IMPLEMENTED: u32 = 0x80004001;
const INSUFFICIENT_BUFFER: u32 = 122;

/// A local Print Schema version 1 provider. Payloads are untrusted. Never pass
/// remote DEVMODE driver-private data directly to a system printer driver.
pub trait Driver {
    /// DeviceCapabilities result and, for array queries, its data.
    fn capability(&self, code: u16) -> Option<(u32, Vec<u8>)>;
    /// Convert a DEVMODEW or a print ticket, using defaults for absent inputs.
    fn devmode(&self, input: &[u8], ticket: &[u8]) -> Option<Vec<u8>>;
    /// Return a validated PrintTicket document.
    fn ticket(&self, input: &[u8], ticket: &[u8]) -> Option<Vec<u8>>;
    /// Return the available features for the supplied PrintTicket.
    fn capabilities(&self, ticket: &[u8]) -> Option<Vec<u8>>;
}

#[derive(Clone, Copy)]
enum Interface {
    Ticket,
    Driver,
}
#[derive(Clone, Copy)]
enum State {
    Unbound,
    Bound(u32),
    Released,
}
/// One instance per negotiated DVC. Printer IDs come from MS-RDPEFS.
pub struct Channel {
    interface: Interface,
    state: State,
}

fn word(out: &mut Vec<u8>, value: u32) {
    out.extend(value.to_le_bytes());
}
fn words(out: &mut Vec<u8>, values: &[u32]) {
    out.extend(values.iter().flat_map(|n| n.to_le_bytes()));
}
fn blob<'a>(r: &mut Reader<'a>) -> Result<&'a [u8]> {
    let n = r.u32_le()?;
    r.take(n as usize)
}
fn write_blob(out: &mut Vec<u8>, value: &[u8]) -> Result<()> {
    if value.len() > MAX_PAYLOAD {
        return Err(Error::Limit("XPS data"));
    }
    word(out, value.len() as u32);
    out.extend(value);
    Ok(())
}

impl Channel {
    /// Start a driver or ticket channel. Other DVC names are not accepted.
    pub fn new(name: &str) -> Option<Self> {
        let interface = match name {
            DRIVER => Interface::Driver,
            TICKET => Interface::Ticket,
            _ => return None,
        };
        Some(Self {
            interface,
            state: State::Unbound,
        })
    }
    /// Handle a complete message. The caller resolves only selected XPS queues.
    /// A release is one-way. Close the offending channel on parse failure.
    pub fn receive<'a>(
        &mut self,
        bytes: &[u8],
        resolve: impl Fn(u32) -> Option<&'a dyn Driver>,
    ) -> Result<Option<Vec<u8>>> {
        if bytes.len() > MAX_PAYLOAD {
            return Err(Error::Limit("XPS request"));
        }
        let mut r = Reader::new(bytes);
        if r.u32_le()? != 0 || matches!(self.state, State::Released) {
            return Err(Error::Invalid("XPS interface"));
        }
        let message = r.u32_le()?;
        let f = r.u32_le()?;
        let mut out = Vec::new();
        words(&mut out, &[0, message]);
        match f {
            1 => {
                r.finish()?;
                self.state = State::Released;
                return Ok(None);
            }
            2 => {
                r.skip(16)?;
                r.finish()?;
                return Ok(Some(out));
            }
            _ => {}
        }
        let ticket = matches!(self.interface, Interface::Ticket);
        let bind = if ticket { 0x101 } else { 0x100 };
        let id = if f <= bind {
            r.u32_le()?
        } else if let State::Bound(id) = self.state {
            id
        } else {
            return Err(Error::Invalid("unbound XPS interface"));
        };
        let driver = resolve(id).ok_or(Error::Invalid("XPS printer ID"))?;
        if f == bind {
            if !matches!(self.state, State::Unbound) {
                return Err(Error::Invalid("duplicate printer binding"));
            }
            if ticket {
                let version = r.u32_le()?;
                let flags = driver.capability(1).map_or(0, |v| v.0);
                words(&mut out, &[0, flags, 0]);
                if version != 1 {
                    r.finish()?;
                    word(&mut out, INVALID_ARG);
                    return Ok(Some(out));
                }
            }
            r.finish()?;
            self.state = State::Bound(id);
            word(&mut out, 0);
        } else {
            match self.interface {
                Interface::Ticket => ticket_request(f, r, driver, &mut out)?,
                Interface::Driver => driver_request(f, r, driver, &mut out)?,
            }
        }
        Ok(Some(out))
    }
}

fn ticket_request(f: u32, mut r: Reader<'_>, driver: &dyn Driver, out: &mut Vec<u8>) -> Result<()> {
    let xml = match f {
        0x100 => {
            r.finish()?;
            words(out, &[1, 1, 0]);
            return Ok(());
        }
        0x102 => {
            r.finish()?;
            out.push(1);
            word(out, 0);
            return Ok(());
        }
        0x103 => {
            let ticket = blob(&mut r)?;
            let devmode = blob(&mut r)?;
            r.finish()?;
            let data = driver.devmode(devmode, ticket);
            write_blob(out, data.as_deref().unwrap_or_default())?;
            word(out, if data.is_some() { 0 } else { INVALID_ARG });
            return Ok(());
        }
        0x104 => driver.ticket(blob(&mut r)?, blob(&mut r)?),
        0x105 => driver.capabilities(&[]),
        0x106 => driver.capabilities(blob(&mut r)?),
        0x107 => driver.ticket(&[], blob(&mut r)?),
        _ => return Err(Error::Invalid("XPS ticket function")),
    };
    r.finish()?;
    out.push(u8::from(xml.is_none()));
    if let Some(xml) = xml {
        write_blob(out, &xml)?;
        word(out, 0);
    } else {
        word(out, INVALID_ARG);
    }
    Ok(())
}

fn all_caps(driver: &dyn Driver, out: &mut Vec<u8>) -> Result<()> {
    word(out, 36);
    for code in 0..36 {
        let (value, data) = driver.capability(code).unwrap_or((u32::MAX, Vec::new()));
        let len = u16::try_from(data.len())
            .map_err(|_| Error::Limit("XPS device capability"))?
            .to_le_bytes();
        words(out, &[value, 0]);
        out.extend(len);
        out.extend(data);
        out.extend(len);
    }
    word(out, 0);
    Ok(())
}

fn convert(driver: &dyn Driver, mut r: Reader<'_>, out: &mut Vec<u8>) -> Result<()> {
    let flags = r.u32_le()?;
    let source = blob(&mut r)?;
    let _target = blob(&mut r)?;
    let capacity = r.u32_le()? as usize;
    r.finish()?;
    let Some(data) = driver.devmode(if flags & 4 != 0 { &[] } else { source }, &[]) else {
        words(out, &[0, 0, 0, 87, 0]);
        return Ok(());
    };
    let enough = capacity >= data.len();
    write_blob(out, if enough { &data } else { &[] })?;
    words(
        out,
        &[
            data.len() as u32,
            u32::from(enough),
            if enough { 0 } else { INSUFFICIENT_BUFFER },
            0,
        ],
    );
    Ok(())
}
fn properties(driver: &dyn Driver, mut r: Reader<'_>, out: &mut Vec<u8>) -> Result<()> {
    let flags = r.u32_le()?;
    r.skip(8)?;
    let input = blob(&mut r)?;
    let size = r.u32_le()? as usize;
    r.finish()?;
    let devmode = driver.devmode(if flags & 8 != 0 { input } else { &[] }, &[]);
    match devmode {
        Some(_) if flags & 4 != 0 => words(out, &[2, 0, 0, 0]),
        Some(data) if size >= data.len() && (flags == 0 || flags & 2 != 0) => {
            words(out, &[u32::from(flags != 0), 0]);
            write_blob(out, &data)?;
            word(out, 0);
        }
        Some(data) if flags == 0 => words(out, &[data.len() as u32, INSUFFICIENT_BUFFER, 0, 0]),
        Some(_) => words(out, &[u32::MAX, INSUFFICIENT_BUFFER, 0, 0]),
        None => words(out, &[u32::MAX, 87, 0, 0]),
    }
    Ok(())
}
fn driver_request(f: u32, mut r: Reader<'_>, driver: &dyn Driver, out: &mut Vec<u8>) -> Result<()> {
    match f {
        0x101 => {
            r.finish()?;
            all_caps(driver, out)?;
        }
        0x102 => convert(driver, r, out)?,
        0x104 => {
            blob(&mut r)?;
            let code = r.u16_le()?;
            let capacity = r.u32_le()? as usize;
            r.finish()?;
            let (value, data) = driver.capability(code).unwrap_or((u32::MAX, Vec::new()));
            word(out, value);
            write_blob(out, if data.len() <= capacity { &data } else { &[] })?;
            word(out, 0);
        }
        0x105 => properties(driver, r, out)?,
        // Never open a local properties dialog in response to an unattended request.
        0x106 | 0x107 | 0x109..=0x10b => word(out, NOT_IMPLEMENTED),
        0x10c => {
            blob(&mut r)?;
            blob(&mut r)?;
            let count = r.u32_le()?;
            if count > 1024 {
                return Err(Error::Limit("XPS properties"));
            }
            for _ in 0..count {
                r.skip(4)?;
                blob(&mut r)?;
                blob(&mut r)?;
            }
            r.finish()?;
            words(out, &[0, 0]);
        }
        _ => return Err(Error::Invalid("XPS driver function")),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Example;
    impl Driver for Example {
        fn capability(&self, code: u16) -> Option<(u32, Vec<u8>)> {
            match code {
                1 => Some((0x0380f60f, vec![])),
                2 => Some((1, vec![9, 0])),
                _ => None,
            }
        }
        fn devmode(&self, _: &[u8], _: &[u8]) -> Option<Vec<u8>> {
            Some(vec![0; 220])
        }
        fn ticket(&self, _: &[u8], _: &[u8]) -> Option<Vec<u8>> {
            Some(b"<ticket/>".to_vec())
        }
        fn capabilities(&self, _: &[u8]) -> Option<Vec<u8>> {
            Some(b"<caps/>".to_vec())
        }
    }
    fn packet(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|v| v.to_le_bytes()).collect()
    }
    fn request(chan: &mut Channel, words: &[u32]) -> Result<Option<Vec<u8>>> {
        chan.receive(&packet(words), |id| {
            (id == 13).then_some(&Example as &dyn Driver)
        })
    }
    #[test]
    fn ticket_negotiation_scopes_bind_and_includes_nullable_xml() {
        let mut channel = Channel::new(TICKET).unwrap();
        assert_eq!(
            request(&mut channel, &[0, 0, 0x100, 13]).unwrap(),
            Some(packet(&[0, 0, 1, 1, 0]))
        );
        assert!(request(&mut channel, &[0, 1, 0x101, 14, 1]).is_err());
        assert!(request(&mut channel, &[0, 2, 0x105]).is_err());
        assert_eq!(
            request(&mut channel, &[0, 3, 0x101, 13, 1]).unwrap(),
            Some(packet(&[0, 3, 0, 0x0380f60f, 0, 0]))
        );
        assert_eq!(
            request(&mut channel, &[0, 4, 0x102]).unwrap(),
            Some([&packet(&[0, 4])[..], &[1, 0, 0, 0, 0]].concat())
        );
        assert_eq!(
            request(&mut channel, &[0, 5, 0x105]).unwrap(),
            Some([&packet(&[0, 5])[..], &[0, 7, 0, 0, 0], b"<caps/>", &[0; 4]].concat())
        );
        assert!(request(&mut channel, &[0, 6, 0x107, u32::MAX]).is_err());
        assert!(request(&mut channel, &[0, 7, 1]).unwrap().is_none());
        assert!(request(&mut channel, &[0, 8, 0x105]).is_err());
    }
    #[test]
    fn driver_two_pass_sizes_and_capabilities_are_not_peer_allocations() {
        let mut channel = Channel::new(DRIVER).unwrap();
        assert_eq!(
            request(&mut channel, &[0, 0, 0x100, 13]).unwrap(),
            Some(packet(&[0, 0, 0]))
        );
        let caps = request(&mut channel, &[0, 1, 0x101]).unwrap().unwrap();
        assert_eq!(&caps[..12], packet(&[0, 1, 36]));
        assert_eq!(&caps[36..50], &[1, 0, 0, 0, 0, 0, 0, 0, 2, 0, 9, 0, 2, 0]);
        assert_eq!(
            request(&mut channel, &[0, 2, 0x102, 4, 0, 0, 0]).unwrap(),
            Some(packet(&[0, 2, 0, 220, 0, 122, 0]))
        );
        let full = request(&mut channel, &[0, 3, 0x102, 4, 0, 0, u32::MAX])
            .unwrap()
            .unwrap();
        assert_eq!(full.len(), 28 + 220);
        assert_eq!(&full[232..], packet(&[220, 1, 0, 0]));
        assert_eq!(
            request(&mut channel, &[0, 4, 0x105, 0, 0, 0, 0, 0]).unwrap(),
            Some(packet(&[0, 4, 220, 122, 0, 0]))
        );
        assert_eq!(
            request(&mut channel, &[0, 5, 0x105, 0, 0, 0, 0, 220]).unwrap(),
            Some([packet(&[0, 5, 0, 0, 220]), vec![0; 220], packet(&[0])].concat())
        );
        assert!(request(&mut channel, &[3, 5, 0x101]).is_err());
    }
}
