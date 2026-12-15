//! One explicitly selected COM or LPT device. The peer never supplies an NT path.
use rustrdp::{DriveCompletion, DriveRequest};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
};
use windows_sys::Win32::{
    Devices::Communication::{COMMTIMEOUTS, SetCommTimeouts},
    System::IO::DeviceIoControl,
};
include!("serial/requests.rs");

pub(super) struct Serial {
    path: String,
    parallel: bool,
    active: Option<Port>,
    next_handle: u32,
}

struct Port {
    file: File,
    generation: u64,
    handle: u32,
    parallel: bool,
}

impl Serial {
    pub(super) fn new(name: &str) -> Option<Self> {
        Self::bind(name, false)
    }
    pub(super) fn parallel(name: &str) -> Option<Self> {
        Self::bind(name, true)
    }
    fn bind(name: &str, parallel: bool) -> Option<Self> {
        let prefix = if parallel { "LPT" } else { "COM" };
        let number = name.strip_prefix(prefix)?.parse::<u16>().ok()?;
        let max = if parallel { 9 } else { 256 };
        if !(1..=max).contains(&number) || name != format!("{prefix}{number}") {
            return None;
        }
        let name16: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let mut path = [0u16; 1024];
        // SAFETY: name16 is terminated, and the target buffer is valid for its declared capacity.
        if unsafe {
            windows_sys::Win32::Storage::FileSystem::QueryDosDeviceW(
                name16.as_ptr(),
                path.as_mut_ptr(),
                path.len() as u32,
            )
        } == 0
        {
            return None;
        }
        let target = String::from_utf16_lossy(&path[..path.iter().position(|&v| v == 0)?]);
        if !target.starts_with(r"\Device\") || target.to_ascii_uppercase().contains("RDPDR") {
            return None;
        }
        Some(Self {
            path: format!(r"\\.\{name}"),
            parallel,
            active: None,
            next_handle: 0,
        })
    }
    fn open(&mut self, generation: u64, disposition: u32) -> Result<Vec<u8>> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&self.path)
            .map_err(|_| IO_ERROR)?;
        let timeout = COMMTIMEOUTS {
            ReadIntervalTimeout: 10,
            ReadTotalTimeoutConstant: 100,
            WriteTotalTimeoutConstant: 250,
            ..Default::default()
        };
        // SAFETY: the port handle and timeout settings live through this synchronous call.
        if !self.parallel && unsafe { SetCommTimeouts(file.as_raw_handle(), &timeout) } == 0 {
            return Err(IO_ERROR);
        }
        self.next_handle = self.next_handle.checked_add(1).ok_or(IO_ERROR)?;
        self.active = Some(Port {
            file,
            generation,
            handle: self.next_handle,
            parallel: self.parallel,
        });
        Ok(count(
            self.next_handle,
            match disposition {
                3 => 1,
                5 => 3,
                _ => 0,
            },
        ))
    }
}
impl Port {
    fn read(&mut self, length: usize) -> Result<Vec<u8>> {
        let mut data = vec![0; length + 4];
        let n = self.file.read(&mut data[4..]).map_err(|_| IO_ERROR)?;
        data[..4].copy_from_slice(&(n as u32).to_le_bytes());
        data.truncate(4 + n);
        Ok(data)
    }
    fn write(&mut self, payload: &[u8]) -> Result<Vec<u8>> {
        self.file
            .write(payload)
            .map(|n| count(n as u32, 0))
            .map_err(|_| IO_ERROR)
    }
    fn control(&mut self, code: u32, input: &[u8]) -> Result<Vec<u8>> {
        // MS-RDPESP 2.2.2.6. Keep each IOCTL on its device class.
        if self.parallel != (code >> 16 == 0x16) {
            return Err(NOT_SUPPORTED);
        }
        let length = match code {
            0x160004 | 0x16000c | 0x160010 | 0x160024 | 0x160028 | 0x160030 | 0x160054 => 0,
            0x160008 if input.first().is_some_and(|flags| flags & !3 == 0) => 1,
            0x1b0004 | 0x1b0044 | 0x1b004c => 4,
            0x1b0008 => 8,
            0x1b000c => 3,
            0x1b0058 => 6,
            0x1b0064 => 16,
            0x1b001c if input.len() == 20 => {
                let timeout = COMMTIMEOUTS {
                    ReadIntervalTimeout: word(input, 0)?.min(250),
                    ReadTotalTimeoutConstant: word(input, 8)?.clamp(1, 250),
                    WriteTotalTimeoutConstant: word(input, 16)?.clamp(1, 250),
                    ..Default::default()
                };
                // SAFETY: a bounded timeout for a live COM device.
                return if unsafe { SetCommTimeouts(self.file.as_raw_handle(), &timeout) } != 0 {
                    Ok(vec![])
                } else {
                    Err(IO_ERROR)
                };
            }
            0x1b0010 | 0x1b0014 | 0x1b0020 | 0x1b0024 | 0x1b0028 | 0x1b0030 | 0x1b0034
            | 0x1b0038 | 0x1b003c | 0x1b0040 | 0x1b0050 | 0x1b0054 | 0x1b005c | 0x1b0060
            | 0x1b0068 | 0x1b006c | 0x1b0074 => 0,
            _ => return Err(NOT_SUPPORTED),
        };
        if input.len() != length {
            return Err(INVALID);
        }
        let mut out = vec![0; 1024];
        let mut n = 0;
        // SAFETY: only synchronous port controls with checked input and bounded output are accepted.
        if unsafe {
            DeviceIoControl(
                self.file.as_raw_handle(),
                code,
                input.as_ptr().cast(),
                input.len() as u32,
                out.as_mut_ptr().cast(),
                out.len() as u32,
                &mut n,
                std::ptr::null_mut(),
            )
        } == 0
        {
            return Err(IO_ERROR);
        }
        out.truncate(n as usize);
        Ok(out)
    }
}
