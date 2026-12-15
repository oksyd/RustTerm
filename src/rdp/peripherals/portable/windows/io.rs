//! Overlapped WPD operations on the one selected, already enumerated interface.
use super::super::allowed_open;
use rustrdp::pnp::{Open, Operation, Output};
use std::{
    cell::UnsafeCell,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
    rc::Rc,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Devices::PortableDevices::{IOCTL_WPD_MESSAGE_READ_ACCESS, IOCTL_WPD_MESSAGE_READWRITE_ACCESS},
    Foundation::{ERROR_IO_INCOMPLETE, ERROR_IO_PENDING, GetLastError, INVALID_HANDLE_VALUE},
    Storage::FileSystem::{CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, ReadFile, WriteFile},
    System::{
        IO::{CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED, OVERLAPPED_0_0},
        Threading::CreateEventW,
    },
};
pub(super) const DENIED: u32 = 0x80070005;
fn hresult(error: u32) -> u32 {
    0x80070000 | (error & 0xffff)
}

pub(super) fn open(path: &[u16], request: &Open) -> Result<Rc<OwnedHandle>, u32> {
    if !allowed_open(request) || path.last() != Some(&0) {
        return Err(DENIED);
    }
    // SAFETY: path is the live NUL-terminated WPD interface returned by SetupAPI.
    // Never use a name, creation mode or deletion flag supplied by the remote peer.
    unsafe {
        let file = CreateFileW(
            path.as_ptr(),
            request.access,
            request.share,
            ptr::null(),
            OPEN_EXISTING,
            request.flags | FILE_FLAG_OVERLAPPED,
            ptr::null_mut(),
        );
        if file == INVALID_HANDLE_VALUE {
            return Err(hresult(GetLastError()));
        }
        Ok(Rc::new(OwnedHandle::from_raw_handle(file)))
    }
}

pub(super) struct Pending {
    file: Rc<OwnedHandle>,
    _event: OwnedHandle,
    io: Box<UnsafeCell<OVERLAPPED>>,
    input: Vec<u8>,
    output: Vec<u8>,
    write: bool,
    started: Instant,
    running: bool,
}
impl Pending {
    pub(super) fn begin(file: Rc<OwnedHandle>, op: Operation) -> Result<Self, u32> {
        let (offset, input, output, write, control) = match op {
            Operation::Read { length, offset } => (offset, vec![], vec![0; length], false, None),
            Operation::Write { data, offset } => (offset, data, vec![], true, None),
            Operation::Control {
                code,
                input,
                output,
            } if matches!(
                code,
                IOCTL_WPD_MESSAGE_READ_ACCESS | IOCTL_WPD_MESSAGE_READWRITE_ACCESS
            ) =>
            {
                (0, input, output, false, Some(code))
            }
            _ => return Err(DENIED),
        };
        // SAFETY: all data referenced by the driver lives in stable heap buffers
        // until GetOverlappedResult reports completion, including cancellation.
        unsafe {
            let event = CreateEventW(ptr::null(), 1, 0, ptr::null());
            if event.is_null() {
                return Err(hresult(GetLastError()));
            }
            let mut io = OVERLAPPED {
                hEvent: event,
                ..Default::default()
            };
            io.Anonymous.Anonymous = OVERLAPPED_0_0 {
                Offset: offset as u32,
                OffsetHigh: (offset >> 32) as u32,
            };
            let mut job = Self {
                file,
                _event: OwnedHandle::from_raw_handle(event),
                io: Box::new(UnsafeCell::new(io)),
                input,
                output,
                write,
                started: Instant::now(),
                running: false,
            };
            let h = job.file.as_raw_handle();
            let p = job.io.get();
            let input = job.input.as_ptr();
            let n = job.input.len() as u32;
            let out = job.output.as_mut_ptr();
            let size = job.output.len() as u32;
            let ok = if let Some(code) = control {
                DeviceIoControl(
                    h,
                    code,
                    if n == 0 { ptr::null() } else { input.cast() },
                    n,
                    if size == 0 {
                        ptr::null_mut()
                    } else {
                        out.cast()
                    },
                    size,
                    ptr::null_mut(),
                    p,
                )
            } else if write {
                WriteFile(h, input, n, ptr::null_mut(), p)
            } else {
                ReadFile(h, out, size, ptr::null_mut(), p)
            };
            if ok == 0 {
                let err = GetLastError();
                if err != ERROR_IO_PENDING {
                    return Err(hresult(err));
                }
            }
            job.running = true;
            Ok(job)
        }
    }
    pub(super) fn bytes(&self) -> usize {
        self.input.len() + self.output.len()
    }
    pub(super) fn cancel(&self) {
        // SAFETY: cancel only the OVERLAPPED for this request on its owning handle.
        unsafe {
            CancelIoEx(self.file.as_raw_handle(), self.io.get());
        }
    }
    pub(super) fn poll(&mut self) -> Option<Result<Output, u32>> {
        let mut got = 0;
        // SAFETY: the call does not wait. No buffer is read before completion.
        unsafe {
            if GetOverlappedResult(self.file.as_raw_handle(), self.io.get(), &mut got, 0) == 0 {
                let error = GetLastError();
                if error == ERROR_IO_INCOMPLETE {
                    if self.started.elapsed() >= Duration::from_secs(60) {
                        self.cancel();
                    }
                    return None;
                }
                self.running = false;
                return Some(Err(hresult(error)));
            }
        }
        self.running = false;
        if self.write {
            return Some(Ok(Output::Written(got)));
        }
        if got as usize > self.output.len() {
            return Some(Err(0x8007007a));
        }
        self.output.truncate(got as usize);
        Some(Ok(Output::Data(std::mem::take(&mut self.output))))
    }
}
impl Drop for Pending {
    fn drop(&mut self) {
        if self.running {
            self.cancel();
            let mut got = 0;
            // SAFETY: cancellation is asynchronous. Wait for the driver before
            // releasing this job's OVERLAPPED and buffers on the device worker.
            unsafe {
                GetOverlappedResult(self.file.as_raw_handle(), self.io.get(), &mut got, 1);
            }
        }
    }
}
