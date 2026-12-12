//! Each job goes to a private anonymous spool file. Only a valid close commits
//! it. Revocation, connection loss and incomplete writes discard the job.
use rustrdp::{DriveCompletion, DriveRequest, Peripheral, PrintRequest};
use std::{
    fs::File,
    io::{Seek, Write},
};

const MAX_BYTES: u64 = 128 * 1024 * 1024;

pub(super) struct Printer {
    pub(super) device: Peripheral,
    output: Output,
    job: Option<(u32, File, u64)>,
    counter: u32,
}
enum Output {
    #[cfg(target_os = "linux")]
    Cups,
    #[cfg(windows)]
    Windows(native::Queue),
    #[cfg(test)]
    Test(std::path::PathBuf),
}

impl Printer {
    #[cfg(target_os = "linux")]
    pub(super) fn local() -> Option<Self> {
        if !std::path::Path::new("/usr/bin/lp").is_file() {
            return None;
        }
        Some(Self {
            device: Peripheral::printer("MS Publisher Imagesetter", "RustTerm").ok()?,
            output: Output::Cups,
            job: None,
            counter: 0,
        })
    }
    #[cfg(windows)]
    pub(super) fn local() -> Option<Self> {
        let output = native::Queue::open()?;
        let device = Peripheral::printer(&output.driver, "RustTerm").ok()?;
        Some(Self {
            device,
            output: Output::Windows(output),
            job: None,
            counter: 0,
        })
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    pub(super) fn local() -> Option<Self> {
        None
    }
    #[cfg(test)]
    pub(super) fn to_directory(path: &std::path::Path) -> Self {
        Self {
            device: Peripheral::printer("Test", "Test").unwrap(),
            output: Output::Test(path.to_owned()),
            job: None,
            counter: 0,
        }
    }

    pub(super) fn handle(&mut self, req: &DriveRequest) -> DriveCompletion {
        let value = match self.process(req) {
            Some(value) => value,
            None => {
                if self.job.as_ref().is_some_and(|(id, ..)| *id == req.file_id) {
                    self.job = None;
                }
                return req.print_reply(0xc000000d, 0);
            }
        };
        req.print_reply(0, value)
    }

    fn process(&mut self, req: &DriveRequest) -> Option<u32> {
        match req.print_request().ok()? {
            PrintRequest::Create if self.job.is_none() => {
                self.counter = self.counter.checked_add(1)?;
                self.job = Some((self.counter, tempfile::tempfile().ok()?, 0));
                Some(self.counter)
            }
            PrintRequest::Create => None,
            PrintRequest::Control => Some(0),
            PrintRequest::Write(data) => {
                let (_, file, size) = self.job.as_mut().filter(|(id, ..)| *id == req.file_id)?;
                *size = size
                    .checked_add(data.len() as u64)
                    .filter(|n| *n <= MAX_BYTES)?;
                file.write_all(data).ok()?;
                Some(data.len() as u32)
            }
            PrintRequest::Close => {
                if self.job.as_ref()?.0 != req.file_id {
                    return None;
                }
                let (_, mut file, size) = self.job.take()?;
                if size != 0 {
                    file.rewind().ok()?;
                    self.output.submit(file)?;
                }
                Some(0)
            }
        }
    }
}

impl Output {
    fn submit(&self, mut file: File) -> Option<()> {
        match self {
            #[cfg(target_os = "linux")]
            Self::Cups => {
                use std::process::{Command, Stdio};
                // This driver produces PostScript. Never send unrecognized jobs
                // or arbitrary device control languages to a local queue.
                use std::io::Read;
                let mut prefix = [0; 2];
                file.read_exact(&mut prefix).ok()?;
                if prefix != *b"%!" {
                    return None;
                }
                file.rewind().ok()?;
                let mut child = Command::new("/usr/bin/lp")
                    .args(["-t", "Remote desktop"])
                    .stdin(file)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .ok()?;
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                loop {
                    if let Some(status) = child.try_wait().ok()? {
                        return status.success().then_some(());
                    }
                    if std::time::Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return None;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
            #[cfg(windows)]
            Self::Windows(queue) => queue.submit(&mut file),
            #[cfg(test)]
            Self::Test(path) => {
                std::io::copy(
                    &mut file,
                    &mut File::create_new(path.join("print.ps")).ok()?,
                )
                .ok()?;
                Some(())
            }
            #[cfg(not(any(windows, target_os = "linux")))]
            _ => None,
        }
    }
}

#[cfg(windows)]
mod native {
    use std::{io::Read, ptr};
    use windows_sys::Win32::Graphics::Printing::*;
    pub(super) struct Queue {
        handle: PRINTER_HANDLE,
        pub(super) driver: String,
    }
    impl Drop for Queue {
        fn drop(&mut self) {
            unsafe {
                ClosePrinter(self.handle);
            }
        }
    }
    impl Queue {
        pub(super) fn open() -> Option<Self> {
            // SAFETY: owned buffers remain live and aligned through the Winspool calls.
            // Query the driver's name from the same queue we retain for the session.
            unsafe {
                let mut name = vec![0u16; 1024];
                let mut len = name.len() as u32;
                if GetDefaultPrinterW(name.as_mut_ptr(), &mut len) == 0 {
                    return None;
                }
                let mut handle = PRINTER_HANDLE::default();
                if OpenPrinterW(name.as_ptr(), &mut handle, ptr::null()) == 0 {
                    return None;
                }
                let mut queue = Self {
                    handle,
                    driver: String::new(),
                };
                let mut buffer = vec![0usize; 1024];
                let mut needed = 0;
                let len = std::mem::size_of_val(buffer.as_slice());
                if GetPrinterDriverW(
                    handle,
                    ptr::null(),
                    1,
                    buffer.as_mut_ptr().cast(),
                    len as u32,
                    &mut needed,
                ) == 0
                {
                    return None;
                }
                let driver = (*buffer.as_ptr().cast::<DRIVER_INFO_1W>()).pName;
                let delta = (driver as usize).checked_sub(buffer.as_ptr() as usize)?;
                if delta >= len || delta % 2 != 0 {
                    return None;
                }
                let units = std::slice::from_raw_parts(driver, (len - delta) / 2);
                queue.driver =
                    String::from_utf16(&units[..units.iter().position(|&c| c == 0)?]).ok()?;
                Some(queue)
            }
        }
        pub(super) fn submit(&self, file: &mut std::fs::File) -> Option<()> {
            let mut title: Vec<_> = "Remote desktop\0".encode_utf16().collect();
            let mut datatype: Vec<_> = "RAW\0".encode_utf16().collect();
            let info = DOC_INFO_1W {
                pDocName: title.as_mut_ptr(),
                pOutputFile: ptr::null_mut(),
                pDatatype: datatype.as_mut_ptr(),
            };
            // SAFETY: the worker owns the queue, document strings and write buffer.
            unsafe {
                if StartDocPrinterW(self.handle, 1, &info) == 0 {
                    return None;
                }
                let mut buf = vec![0; 65536];
                while let Ok(size) = file.read(&mut buf) {
                    if size == 0 && EndDocPrinter(self.handle) != 0 {
                        return Some(());
                    }
                    let mut count = 0;
                    if size == 0
                        || WritePrinter(self.handle, buf.as_ptr().cast(), size as u32, &mut count)
                            == 0
                        || count != size as u32
                    {
                        break;
                    }
                }
                AbortPrinter(self.handle);
            }
            None
        }
    }
}
