//! Each job goes to a private anonymous spool file. Only a valid close commits
//! it. Revocation, connection loss and incomplete writes discard the job.
use super::devices::exclusive_file_id;
use rustrdp::{DriveCompletion, DriveRequest, Peripheral, PrintRequest};
use std::{
    fs::File,
    io::{Seek, Write},
};

mod xps;
const MAX_BYTES: u64 = 128 * 1024 * 1024;

pub(super) struct Printer {
    pub(super) device: Peripheral,
    output: Output,
    job: Option<(File, u64)>,
    xps: Option<u64>,
    driver: Option<xps::Document>,
}
enum Output {
    #[cfg(target_os = "linux")]
    Cups(Option<String>),
    #[cfg(windows)]
    Windows(native::Queue),
    #[cfg(test)]
    Test(std::path::PathBuf),
}

/// Enumerate installed queues without querying network print servers.
pub fn printers() -> Vec<String> {
    #[cfg(windows)]
    let mut names = native::enumerate().unwrap_or_default();
    #[cfg(target_os = "linux")]
    let mut names: Vec<String> = std::process::Command::new("/usr/bin/lpstat")
        .env("LC_ALL", "C")
        .args(["-h", "localhost", "-p"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|text| {
            text.lines()
                .filter_map(|line| {
                    line.strip_prefix("printer ")?
                        .split_whitespace()
                        .next()
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default();
    #[cfg(not(any(target_os = "linux", windows)))]
    let mut names: Vec<String> = vec![];
    names.retain(|name| crate::config::rdp::valid_printer(name));
    names.sort_unstable();
    names.dedup();
    names
}

impl Printer {
    pub(super) fn selected(config: &super::RdpConfig) -> Vec<Self> {
        if !config.printer {
            return vec![];
        }
        if config.printer_queues.is_empty() {
            return Self::local(1, None).into_iter().collect();
        }
        let available = printers();
        config
            .printer_queues
            .iter()
            .enumerate()
            .filter_map(|(i, name)| {
                available.contains(name).then_some(())?;
                Self::local(i as u16 + 1, Some(name))
            })
            .collect()
    }

    #[cfg(any(target_os = "linux", windows))]
    fn local(index: u16, name: Option<&str>) -> Option<Self> {
        #[cfg(windows)]
        let (driver, output) = {
            let queue = native::Queue::open(name)?;
            (queue.driver.clone(), Output::Windows(queue))
        };
        #[cfg(target_os = "linux")]
        let (driver, output) = {
            if !std::path::Path::new("/usr/bin/lp").is_file() {
                return None;
            }
            (
                "MS Publisher Imagesetter".to_owned(),
                Output::Cups(name.map(str::to_owned)),
            )
        };
        let xps = output.supports_xps();
        Some(Self {
            driver: xps.then_some(xps::Document),
            device: Peripheral::printer_queue(
                index,
                &driver,
                name.unwrap_or("RustTerm"),
                index == 1,
                xps,
            )
            .ok()?,
            output,
            job: None,
            xps: None,
        })
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    fn local(_: u16, _: Option<&str>) -> Option<Self> {
        None
    }

    pub(super) fn supports_xps(&self) -> bool {
        self.driver.is_some()
    }
    pub(super) fn driver(&self) -> Option<&dyn rustrdp::xps::Driver> {
        Some(self.driver.as_ref()?)
    }
    pub(super) fn enable_xps(&mut self, generation: u64) {
        if self.supports_xps() && self.xps != Some(generation) {
            self.job = None;
            self.xps = Some(generation);
        }
    }

    #[cfg(test)]
    pub(super) fn to_directory(path: &std::path::Path) -> Self {
        Self {
            device: Peripheral::printer("Test", "Test").unwrap(),
            output: Output::Test(path.to_owned()),
            driver: None,
            xps: None,
            job: None,
        }
    }

    pub(super) fn handle(&mut self, req: &DriveRequest) -> DriveCompletion {
        if self
            .xps
            .is_some_and(|generation| generation != req.generation)
        {
            return req.print_reply(0xc0000008, 0);
        }
        let value = match self.process(req) {
            Some(value) => value,
            None => {
                if req.file_id == exclusive_file_id(req) {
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
                self.job = Some((tempfile::tempfile().ok()?, 0));
                Some(exclusive_file_id(req))
            }
            PrintRequest::Control => Some(0),
            PrintRequest::Write(data) if req.file_id == exclusive_file_id(req) => {
                let (file, size) = self.job.as_mut()?;
                *size = size
                    .checked_add(data.len() as u64)
                    .filter(|n| *n <= MAX_BYTES)?;
                file.write_all(data).ok()?;
                Some(data.len() as u32)
            }
            PrintRequest::Close if req.file_id == exclusive_file_id(req) => {
                let (mut file, size) = self.job.take()?;
                if size != 0 {
                    file.rewind().ok()?;
                    self.output.submit(file, self.xps.is_some())?;
                }
                Some(0)
            }
            _ => None,
        }
    }
}

impl Output {
    fn supports_xps(&self) -> bool {
        match self {
            #[cfg(target_os = "linux")]
            Self::Cups(_) => std::path::Path::new(xps::CONVERTER).is_file(),
            #[cfg(windows)]
            Self::Windows(_) => true,
            #[cfg(test)]
            Self::Test(_) => true,
        }
    }
    fn submit(&self, mut file: File, xps: bool) -> Option<()> {
        if xps {
            xps::validate(&mut file)?;
        }
        match self {
            #[cfg(target_os = "linux")]
            Self::Cups(name) => {
                use std::process::{Command, Stdio};
                if xps {
                    file = xps::to_pdf(file)?;
                }
                // This driver produces PostScript. Never send unrecognized jobs
                // or arbitrary device control languages to a local queue.
                use std::io::Read;
                let mut prefix = [0; 2];
                file.read_exact(&mut prefix).ok()?;
                if prefix != if xps { *b"%P" } else { *b"%!" } {
                    return None;
                }
                file.rewind().ok()?;
                let mut command = Command::new("/usr/bin/lp");
                if let Some(name) = name {
                    command.args(["-h", "localhost", "-d", name]);
                }
                command
                    .args(["-t", "Remote desktop"])
                    .stdin(file)
                    .stdout(Stdio::null());
                run(&mut command)
            }
            #[cfg(windows)]
            Self::Windows(queue) if xps => xps::print(&queue.name, &mut file),
            #[cfg(windows)]
            Self::Windows(queue) => queue.submit(&mut file),
            #[cfg(test)]
            Self::Test(path) => {
                std::io::copy(
                    &mut file,
                    &mut File::create_new(path.join(if xps { "print.xps" } else { "print.ps" }))
                        .ok()?,
                )
                .ok()?;
                Some(())
            }
            #[cfg(not(any(windows, target_os = "linux")))]
            _ => None,
        }
    }
}

#[cfg(target_os = "linux")]
fn run(command: &mut std::process::Command) -> Option<()> {
    let mut child = command.stderr(std::process::Stdio::null()).spawn().ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success().then_some(()),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(windows)]
mod native {
    use std::{io::Read, ptr};
    use windows_sys::Win32::Graphics::Printing::*;
    pub(super) fn enumerate() -> Option<Vec<String>> {
        let (mut bytes, mut count) = (0, 0);
        // SAFETY: the second call owns the aligned storage for the returned array and names.
        unsafe {
            EnumPrintersW(
                PRINTER_ENUM_LOCAL,
                ptr::null(),
                4,
                ptr::null_mut(),
                0,
                &mut bytes,
                &mut count,
            );
            if !(1..=4 * 1024 * 1024).contains(&bytes) {
                return None;
            }
            let mut buffer = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
            let ptr = buffer.as_mut_ptr().cast();
            if EnumPrintersW(
                PRINTER_ENUM_LOCAL,
                ptr::null(),
                4,
                ptr,
                bytes,
                &mut bytes,
                &mut count,
            ) == 0
                || count as usize
                    > std::mem::size_of_val(&buffer[..]) / size_of::<PRINTER_INFO_4W>()
            {
                return None;
            }
            let list = std::slice::from_raw_parts(ptr.cast::<PRINTER_INFO_4W>(), count as usize);
            Some(
                list.iter()
                    .filter_map(|p| wide_string(&buffer, p.pPrinterName))
                    .collect(),
            )
        }
    }
    fn wide_string(buffer: &[usize], ptr: *const u16) -> Option<String> {
        let offset = (ptr as usize).checked_sub(buffer.as_ptr() as usize)?;
        let bytes = std::mem::size_of_val(buffer).checked_sub(offset)?;
        if bytes < 2 || !offset.is_multiple_of(2) {
            return None;
        }
        // SAFETY: offset is aligned and within the backing Winspool buffer.
        let text = unsafe {
            std::slice::from_raw_parts(buffer.as_ptr().cast::<u16>().add(offset / 2), bytes / 2)
        };
        String::from_utf16(&text[..text.iter().position(|&v| v == 0)?]).ok()
    }
    pub(super) struct Queue {
        handle: PRINTER_HANDLE,
        pub(super) name: Vec<u16>,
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
        pub(super) fn open(selected: Option<&str>) -> Option<Self> {
            // SAFETY: owned buffers remain live and aligned through the Winspool calls.
            // Query the driver's name from the same queue we retain for the session.
            unsafe {
                let mut name = selected.map_or_else(
                    || vec![0u16; 1024],
                    |s| s.encode_utf16().chain([0]).collect(),
                );
                let mut len = name.len() as u32;
                if selected.is_none() && GetDefaultPrinterW(name.as_mut_ptr(), &mut len) == 0 {
                    return None;
                }
                let mut handle = PRINTER_HANDLE::default();
                if OpenPrinterW(name.as_ptr(), &mut handle, ptr::null()) == 0 {
                    return None;
                }
                let mut queue = Self {
                    handle,
                    name,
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
                queue.driver = wide_string(&buffer, driver)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn xps_mode_is_bound_to_the_connection_and_rejects_raw_or_cancelled_jobs() {
        let path = tempfile::tempdir().unwrap();
        let mut printer = Printer::to_directory(path.path());
        printer.driver = Some(xps::Document);
        printer.enable_xps(2);
        let id = printer.device.id();
        let mut send = |generation, major, file_id| {
            let mut data = vec![0; 32];
            if major == 4 {
                data[0] = 2;
                data.extend(b"%!");
            }
            printer.handle(&DriveRequest {
                generation,
                device_id: id,
                file_id,
                completion_id: 3,
                major,
                minor: 0,
                data,
            })
        };
        assert_ne!(send(1, 0, 0).status, 0);
        let opened = send(2, 0, 0);
        assert_eq!(opened.status, 0);
        let file = u32::from_le_bytes(opened.data.try_into().unwrap());
        assert_eq!(send(2, 4, file).status, 0);
        assert_ne!(send(1, 2, file).status, 0);
        assert_ne!(send(2, 2, file).status, 0);
        let next = send(2, 0, 0);
        assert_eq!(next.status, 0);
        assert_eq!(next.data, file.to_le_bytes());
        assert_ne!(send(2, 4, file + 1).status, 0);
        assert_eq!(send(2, 4, file).status, 0);
        drop(printer);
        assert_eq!(path.path().read_dir().unwrap().count(), 0);
    }
}
