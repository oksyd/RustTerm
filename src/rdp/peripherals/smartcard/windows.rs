//! Native WinSCard backend. All strings stay in UTF-16 at the Win32 boundary.
use super::*;
use std::ptr;
use windows_sys::Win32::Security::Credentials as sc;

pub(in crate::rdp::peripherals) struct Api;
impl Api {
    pub(super) fn load() -> Option<Self> {
        Some(Self)
    }
}

fn check(result: i32) -> CardResult<()> {
    if result == 0 {
        Ok(())
    } else {
        Err(result as u32)
    }
}

fn wide(name: &str) -> Vec<u16> {
    name.encode_utf16().chain([0]).collect()
}

fn names(data: &[u16], length: u32) -> CardResult<Vec<String>> {
    data.get(..length as usize)
        .ok_or(TOO_SMALL)?
        .split(|&u| u == 0)
        .take_while(|s| !s.is_empty())
        .map(|s| String::from_utf16(s).map_err(|_| INVALID_VALUE))
        .collect()
}

fn output(mut data: Vec<u8>, length: u32) -> CardResult<Vec<u8>> {
    if length as usize > data.len() {
        return Err(TOO_SMALL);
    }
    data.truncate(length as usize);
    Ok(data)
}

impl Backend for Api {
    fn establish(&self, scope: u32) -> CardResult<Native> {
        let mut ctx = 0;
        // SAFETY: both reserved parameters are null and ctx is a native handle.
        check(unsafe { sc::SCardEstablishContext(scope, ptr::null(), ptr::null(), &mut ctx) })?;
        Ok(ctx)
    }
    fn release(&self, ctx: Native) -> CardResult<()> {
        // SAFETY: the worker owns and retires this context.
        check(unsafe { sc::SCardReleaseContext(ctx) })
    }
    fn validate(&self, ctx: Native) -> CardResult<()> {
        // SAFETY: the context was established by this worker.
        check(unsafe { sc::SCardIsValidContext(ctx) })
    }
    fn list(&self, ctx: Native, groups: bool, filter: &[String]) -> CardResult<Vec<String>> {
        let mut data = vec![0u16; 65536];
        let mut length = data.len() as u32;
        let group_names = filter
            .iter()
            .flat_map(|name| wide(name))
            .chain([0])
            .collect::<Vec<_>>();
        let selected = if filter.is_empty() {
            ptr::null()
        } else {
            group_names.as_ptr()
        };
        // SAFETY: output capacity is in UTF-16 units. The optional filter is
        // double-NUL-terminated and lives until WinSCard returns.
        check(unsafe {
            if groups {
                sc::SCardListReaderGroupsW(ctx, data.as_mut_ptr(), &mut length)
            } else {
                sc::SCardListReadersW(ctx, selected, data.as_mut_ptr(), &mut length)
            }
        })?;
        names(&data, length)
    }
    fn changes(&self, ctx: Native, readers: &[ReaderState]) -> CardResult<Vec<ReaderEvent>> {
        if readers.is_empty() {
            return Err(TIMEOUT);
        }
        let names = readers.iter().map(|r| wide(&r.name)).collect::<Vec<_>>();
        let mut states = readers
            .iter()
            .zip(&names)
            .map(|(r, name)| sc::SCARD_READERSTATEW {
                szReader: name.as_ptr(),
                pvUserData: ptr::null_mut(),
                dwCurrentState: r.current,
                dwEventState: 0,
                cbAtr: 0,
                rgbAtr: [0; 36],
            })
            .collect::<Vec<_>>();
        // SAFETY: names outlive the state array. A zero timeout means no
        // native wait outlives the worker's current polling operation.
        check(unsafe {
            sc::SCardGetStatusChangeW(ctx, 0, states.as_mut_ptr(), states.len() as u32)
        })?;
        states
            .into_iter()
            .map(|s| {
                Ok(ReaderEvent {
                    current: s.dwCurrentState,
                    event: s.dwEventState,
                    atr: s
                        .rgbAtr
                        .get(..s.cbAtr as usize)
                        .ok_or(INVALID_ATR)?
                        .to_vec(),
                })
            })
            .collect()
    }
    fn connect(
        &self,
        ctx: Native,
        reader: &str,
        share: u32,
        protocols: u32,
    ) -> CardResult<(Native, u32)> {
        let name = wide(reader);
        let (mut card, mut protocol) = (0, 0);
        // SAFETY: name includes its terminator and both output pointers are valid.
        check(unsafe {
            sc::SCardConnectW(
                ctx,
                name.as_ptr(),
                share,
                protocols,
                &mut card,
                &mut protocol,
            )
        })?;
        Ok((card, protocol))
    }
    fn reconnect(&self, card: Native, share: u32, protocols: u32, init: u32) -> CardResult<u32> {
        let mut protocol = 0;
        // SAFETY: card is session-owned and protocol is writable.
        check(unsafe { sc::SCardReconnect(card, share, protocols, init, &mut protocol) })?;
        Ok(protocol)
    }
    fn disposition(&self, card: Native, action: Action, disposition: u32) -> CardResult<()> {
        // SAFETY: the worker only passes handles obtained from SCardConnectW.
        check(unsafe {
            match action {
                Action::Begin => sc::SCardBeginTransaction(card),
                Action::End => sc::SCardEndTransaction(card, disposition),
                Action::Disconnect => sc::SCardDisconnect(card, disposition),
            }
        })
    }
    fn status(&self, card: Native) -> CardResult<Status> {
        let mut data = [0u16; 1024];
        let mut len = data.len() as u32;
        let mut atr = vec![0u8; 36];
        let mut n = atr.len() as u32;
        let (mut state, mut protocol) = (0, 0);
        // SAFETY: the two mutable buffers are sized in UTF-16 units and bytes respectively.
        check(unsafe {
            sc::SCardStatusW(
                card,
                data.as_mut_ptr(),
                &mut len,
                &mut state,
                &mut protocol,
                atr.as_mut_ptr(),
                &mut n,
            )
        })?;
        Ok(Status {
            names: names(&data, len)?,
            state,
            protocol,
            atr: output(atr, n)?,
        })
    }
    fn transmit(
        &self,
        card: Native,
        protocol: u32,
        data: &[u8],
        capacity: usize,
    ) -> CardResult<Vec<u8>> {
        let pci = sc::SCARD_IO_REQUEST {
            dwProtocol: protocol,
            cbPciLength: size_of::<sc::SCARD_IO_REQUEST>() as u32,
        };
        let mut out = vec![0; capacity];
        let mut len = capacity as u32;
        // SAFETY: both buffers have the lengths passed to the synchronous API.
        // Receive PCI is optional for the supported T=0 and T=1 protocols.
        check(unsafe {
            sc::SCardTransmit(
                card,
                &pci,
                data.as_ptr(),
                data.len() as u32,
                ptr::null_mut(),
                out.as_mut_ptr(),
                &mut len,
            )
        })?;
        output(out, len)
    }
    fn attribute(&self, card: Native, id: u32) -> CardResult<Vec<u8>> {
        let mut data = vec![0; 65536];
        let mut len = data.len() as u32;
        // SAFETY: the output buffer contains len writable bytes.
        check(unsafe { sc::SCardGetAttrib(card, id, data.as_mut_ptr(), &mut len) })?;
        output(data, len)
    }
    fn set_attribute(&self, card: Native, id: u32, data: &[u8]) -> CardResult<()> {
        // SAFETY: the attribute value is valid for the call.
        check(unsafe { sc::SCardSetAttrib(card, id, data.as_ptr(), data.len() as u32) })
    }
    fn control(
        &self,
        card: Native,
        code: u32,
        data: &[u8],
        capacity: usize,
    ) -> CardResult<Vec<u8>> {
        let mut out = vec![0; capacity];
        let mut len = 0;
        // SAFETY: input and output are disjoint and their actual sizes are supplied.
        check(unsafe {
            sc::SCardControl(
                card,
                code,
                data.as_ptr().cast(),
                data.len() as u32,
                out.as_mut_ptr().cast(),
                capacity as u32,
                &mut len,
            )
        })?;
        output(out, len)
    }
}
