//! Linux pcsc-lite ABI. Under Linux DWORD and the native handles use C long
//! widths. The wire types in MS-RDPESC remain fixed width on all hosts.
use super::*;
use std::{
    ffi::{CString, c_char, c_long, c_ulong, c_void},
    ptr,
};

#[repr(C)]
struct Pci {
    protocol: c_ulong,
    size: c_ulong,
}

#[repr(C)]
struct State {
    name: *const c_char,
    user: *mut c_void,
    current: c_ulong,
    event: c_ulong,
    length: c_ulong,
    atr: [u8; 33],
}

macro_rules! pcsc {
    ($($field:ident : $symbol:ident($($ty:ty),*)),* $(,)?) => {
        pub(in crate::rdp::peripherals) struct Api {
            $($field:unsafe extern "C" fn($($ty),*)->c_long,)*
            _library:libloading::Library,
        }
        impl Api {
            pub(super) fn load()->Option<Self> {
                // SAFETY: the declarations match pcsc-lite winscard.h. The
                // library outlives all functions and the worker's handles.
                unsafe {
                    let library=libloading::Library::new("libpcsclite.so.1").ok()?;
                    Some(Self{
                        $($field:*library.get::<unsafe extern "C" fn($($ty),*)->c_long>(
                            concat!(stringify!($symbol),"\0").as_bytes()
                        ).ok()?,)*
                        _library:library,
                    })
                }
            }
        }
    };
}

pcsc! {
    establish: SCardEstablishContext(c_ulong,*const c_void,*const c_void,*mut Native),
    release: SCardReleaseContext(Native),
    valid: SCardIsValidContext(Native),
    readers: SCardListReaders(Native,*const c_char,*mut c_char,*mut c_ulong),
    groups: SCardListReaderGroups(Native,*mut c_char,*mut c_ulong),
    changes: SCardGetStatusChange(Native,c_ulong,*mut State,c_ulong),
    connect: SCardConnect(Native,*const c_char,c_ulong,c_ulong,*mut Native,*mut c_ulong),
    reconnect: SCardReconnect(Native,c_ulong,c_ulong,c_ulong,*mut c_ulong),
    disconnect: SCardDisconnect(Native,c_ulong),
    begin: SCardBeginTransaction(Native),
    end: SCardEndTransaction(Native,c_ulong),
    status: SCardStatus(Native,*mut c_char,*mut c_ulong,*mut c_ulong,*mut c_ulong,*mut u8,*mut c_ulong),
    transmit: SCardTransmit(Native,*const Pci,*const u8,c_ulong,*mut Pci,*mut u8,*mut c_ulong),
    attribute:SCardGetAttrib(Native,c_ulong,*mut u8,*mut c_ulong),
    set_attribute:SCardSetAttrib(Native,c_ulong,*const u8,c_ulong),
    control:SCardControl(Native,c_ulong,*const c_void,c_ulong,*mut c_void,c_ulong,*mut c_ulong),
}

fn check(status: c_long) -> CardResult<()> {
    match status as u32 {
        0 => Ok(()),
        0x8010001f => Err(UNSUPPORTED),
        code => Err(code),
    }
}

fn names(bytes: &[u8], count: c_ulong) -> CardResult<Vec<String>> {
    bytes
        .get(..count as usize)
        .ok_or(TOO_SMALL)?
        .split(|b| *b == 0)
        .take_while(|s| !s.is_empty())
        .map(|name| {
            std::str::from_utf8(name)
                .map(str::to_owned)
                .map_err(|_| INVALID_VALUE)
        })
        .collect()
}

impl Backend for Api {
    fn establish(&self, scope: u32) -> CardResult<Native> {
        let mut context = 0;
        // SAFETY: reserved arguments are null. The output is a native PC/SC handle.
        check(unsafe { (self.establish)(scope.into(), ptr::null(), ptr::null(), &mut context) })?;
        Ok(context)
    }
    fn release(&self, context: Native) -> CardResult<()> {
        // SAFETY: the worker owns the context until this call succeeds.
        check(unsafe { (self.release)(context) })
    }
    fn validate(&self, context: Native) -> CardResult<()> {
        // SAFETY: context comes from the current session's context table.
        check(unsafe { (self.valid)(context) })
    }
    fn list(&self, context: Native, groups: bool, _filter: &[String]) -> CardResult<Vec<String>> {
        let mut bytes = vec![0u8; 65536];
        let mut len = bytes.len() as c_ulong;
        let buffer = bytes.as_mut_ptr().cast();
        // SAFETY: pcsc-lite ignores the group filter. The output buffer has len bytes.
        check(unsafe {
            if groups {
                (self.groups)(context, buffer, &mut len)
            } else {
                (self.readers)(context, ptr::null(), buffer, &mut len)
            }
        })?;
        names(&bytes, len)
    }
    fn changes(&self, context: Native, readers: &[ReaderState]) -> CardResult<Vec<ReaderEvent>> {
        if readers.is_empty() {
            return Err(TIMEOUT);
        }
        let names = readers
            .iter()
            .map(|r| CString::new(r.name.as_str()).map_err(|_| INVALID_PARAMETER))
            .collect::<CardResult<Vec<_>>>()?;
        let mut states: Vec<_> = readers
            .iter()
            .zip(&names)
            .map(|(r, name)| State {
                name: name.as_ptr(),
                user: ptr::null_mut(),
                current: r.current.into(),
                event: 0,
                length: 0,
                atr: [0; 33],
            })
            .collect();
        // SAFETY: strings and reader state records live through the synchronous poll.
        check(unsafe { (self.changes)(context, 0, states.as_mut_ptr(), states.len() as c_ulong) })?;
        states
            .into_iter()
            .map(|s| {
                Ok(ReaderEvent {
                    current: s.current as u32,
                    event: s.event as u32,
                    atr: s.atr.get(..s.length as usize).ok_or(INVALID_ATR)?.to_vec(),
                })
            })
            .collect()
    }
    fn connect(
        &self,
        context: Native,
        reader: &str,
        share: u32,
        protocols: u32,
    ) -> CardResult<(Native, u32)> {
        let name = CString::new(reader).map_err(|_| INVALID_PARAMETER)?;
        let mut handle = 0;
        let mut protocol = 0;
        // SAFETY: reader is NUL-terminated. Both native output values are valid.
        check(unsafe {
            (self.connect)(
                context,
                name.as_ptr(),
                share.into(),
                protocols.into(),
                &mut handle,
                &mut protocol,
            )
        })?;
        Ok((handle, protocol as u32))
    }
    fn reconnect(
        &self,
        card: Native,
        share: u32,
        protocols: u32,
        initialization: u32,
    ) -> CardResult<u32> {
        let mut protocol = 0;
        // SAFETY: this card belongs to the worker and protocol is writable.
        check(unsafe {
            (self.reconnect)(
                card,
                share.into(),
                protocols.into(),
                initialization.into(),
                &mut protocol,
            )
        })?;
        Ok(protocol as u32)
    }
    fn disposition(&self, card: Native, action: Action, disposition: u32) -> CardResult<()> {
        // SAFETY: only card handles owned by this worker are used.
        check(unsafe {
            match action {
                Action::Disconnect => (self.disconnect)(card, disposition.into()),
                Action::Begin => (self.begin)(card),
                Action::End => (self.end)(card, disposition.into()),
            }
        })
    }
    fn status(&self, card: Native) -> CardResult<Status> {
        let mut bytes = [0; 1024];
        let mut len = bytes.len() as c_ulong;
        let mut atr = [0; 33];
        let mut count = atr.len() as c_ulong;
        let (mut state, mut protocol) = (0, 0);
        // SAFETY: counts describe the entire allocated buffers and outputs are disjoint.
        check(unsafe {
            (self.status)(
                card,
                bytes.as_mut_ptr().cast(),
                &mut len,
                &mut state,
                &mut protocol,
                atr.as_mut_ptr(),
                &mut count,
            )
        })?;
        // pcsc-lite reports a bitmask. Windows reports the corresponding state index.
        let state = (0..=6).rev().find(|&i| state & (1 << i) != 0).unwrap_or(0);
        Ok(Status {
            names: names(&bytes, len)?,
            state,
            protocol: protocol as u32,
            atr: atr.get(..count as usize).ok_or(INVALID_ATR)?.to_vec(),
        })
    }
    fn transmit(
        &self,
        card: Native,
        protocol: u32,
        data: &[u8],
        capacity: usize,
    ) -> CardResult<Vec<u8>> {
        let pci = Pci {
            protocol: protocol.into(),
            size: size_of::<Pci>() as c_ulong,
        };
        let mut bytes = vec![0; capacity];
        let mut len = capacity as c_ulong;
        // SAFETY: input and output are live slices. Receive PCI is optional for T=0/1.
        check(unsafe {
            (self.transmit)(
                card,
                &pci,
                data.as_ptr(),
                data.len() as c_ulong,
                ptr::null_mut(),
                bytes.as_mut_ptr(),
                &mut len,
            )
        })?;
        output(bytes, len)
    }
    fn attribute(&self, card: Native, id: u32) -> CardResult<Vec<u8>> {
        let mut bytes = vec![0; 65536];
        let mut len = bytes.len() as c_ulong;
        // SAFETY: len denotes the allocated byte capacity.
        check(unsafe { (self.attribute)(card, id.into(), bytes.as_mut_ptr(), &mut len) })?;
        output(bytes, len)
    }
    fn set_attribute(&self, card: Native, id: u32, data: &[u8]) -> CardResult<()> {
        // SAFETY: the input slice remains readable throughout the native call.
        check(unsafe {
            (self.set_attribute)(card, id.into(), data.as_ptr(), data.len() as c_ulong)
        })
    }
    fn control(
        &self,
        card: Native,
        code: u32,
        data: &[u8],
        capacity: usize,
    ) -> CardResult<Vec<u8>> {
        // Windows CTL_CODE to pcsc-lite SCARD_CTL_CODE.
        let code = 0x42000000 | ((code >> 2) & 0xfff);
        let mut bytes = vec![0; capacity];
        let mut len = 0;
        // SAFETY: slice lengths are supplied verbatim and len is an output parameter.
        check(unsafe {
            (self.control)(
                card,
                code.into(),
                data.as_ptr().cast(),
                data.len() as c_ulong,
                bytes.as_mut_ptr().cast(),
                capacity as c_ulong,
                &mut len,
            )
        })?;
        output(bytes, len)
    }
}

fn output(mut bytes: Vec<u8>, len: c_ulong) -> CardResult<Vec<u8>> {
    if len as usize > bytes.len() {
        return Err(TOO_SMALL);
    }
    bytes.truncate(len as usize);
    Ok(bytes)
}
