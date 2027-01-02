//! Linux serial and parallel port redirection. MS-RDPESP 2.2.2 reuses the MS-RDPEFS IRP bodies.
//! The peer sees DOS port names only and cannot supply a local path.
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    termios::{
        self, Action, ControlModes as Control, InputModes, OptionalActions, QueueSelector,
        SpecialCodeIndex, Termios,
    },
};
use rustrdp::{DriveCompletion, DriveRequest};
use std::{
    fs::{File, Metadata, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    path::PathBuf,
};

include!("serial/requests.rs");

pub(super) struct Serial {
    path: PathBuf,
    identity: (u64, u64, u64),
    parallel: bool,
    active: Option<Port>,
}

struct Port {
    generation: u64,
    file: File,
    original: Option<Termios>,
    timeouts: [u8; 20],
    chars: [u8; 6],
    handflow: [u8; 16],
}

impl Drop for Port {
    fn drop(&mut self) {
        if let Some(original) = &self.original {
            let _ = termios::tcsetattr(&self.file, OptionalActions::Now, original);
            let _ = termios::ioctl_tiocnxcl(&self.file);
        }
    }
}

fn identity(metadata: &Metadata) -> Option<(u64, u64, u64)> {
    metadata
        .file_type()
        .is_char_device()
        .then(|| (metadata.dev(), metadata.ino(), metadata.rdev()))
}

impl Serial {
    pub(super) fn new(path: &str) -> Option<Self> {
        if !path.starts_with("/dev/tty") && !(cfg!(test) && path.starts_with("/dev/pts/")) {
            return None;
        }
        Self::bind(path, false)
    }

    pub(super) fn parallel(path: &str) -> Option<Self> {
        if !["/dev/lp", "/dev/usb/lp"].iter().any(|prefix| {
            path.strip_prefix(prefix)
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        }) {
            return None;
        }
        Self::bind(path, true)
    }

    fn bind(path: &str, parallel: bool) -> Option<Self> {
        let identity = identity(&std::fs::symlink_metadata(path).ok()?)?;
        Some(Self {
            path: path.into(),
            identity,
            parallel,
            active: None,
        })
    }

    fn open(&mut self, generation: u64) -> Result<()> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&self.path)
            .map_err(|_| DENIED)?;
        if identity(&file.metadata().map_err(|_| DENIED)?) != Some(self.identity) {
            return Err(DENIED);
        }
        let mut port = Port {
            generation,
            file,
            original: None,
            timeouts: [0; 20],
            chars: [0; 6],
            handflow: [0; 16],
        };
        if !self.parallel {
            port.configure_serial()?;
        }
        self.active = Some(port);
        Ok(())
    }
}

impl Port {
    fn configure_serial(&mut self) -> Result<()> {
        let file = &self.file;
        let original = termios::tcgetattr(file).map_err(|_| DENIED)?;
        termios::ioctl_tiocexcl(file).map_err(|_| BUSY)?;
        let mut settings = original.clone();
        settings.make_raw();
        settings
            .control_modes
            .insert(Control::CREAD | Control::CLOCAL);
        settings
            .control_modes
            .remove(Control::CRTSCTS | Control::CSTOPB);
        settings.input_modes.remove(InputModes::IXOFF);
        self.chars = [
            0,
            0,
            0,
            0,
            settings.special_codes[SpecialCodeIndex::VSTART],
            settings.special_codes[SpecialCodeIndex::VSTOP],
        ];
        self.original = Some(original);
        self.apply(&settings)
    }

    fn parallel_control(&self, code: u32, input: &[u8]) -> Result<Vec<u8>> {
        use std::os::fd::AsRawFd;
        if code != 0x00160004 || !input.is_empty() {
            return Err(NOT_SUPPORTED);
        }
        let mut status: libc::c_int = 0;
        // SAFETY: LPGETSTATUS takes one writable int on a pinned printer port.
        if unsafe { libc::ioctl(self.file.as_raw_fd(), 0x060b, &mut status) } < 0 {
            return Err(IO_ERROR);
        }
        let mut result = if status & 0x10 != 0 { 0x80 } else { 0x08 };
        if status & 0x20 != 0 {
            result |= 0x04;
        }
        if status & 0x80 == 0 {
            result |= 0x40;
        }
        Ok(vec![result])
    }

    fn apply(&self, settings: &Termios) -> Result<()> {
        termios::tcsetattr(&self.file, OptionalActions::Now, settings).map_err(|_| IO_ERROR)
    }

    // Bound a single wait so the device thread can handle lock and disconnect.
    fn ready(&self, events: PollFlags, length: usize) -> Result<bool> {
        let index = if events == PollFlags::IN { 4 } else { 12 };
        let mut ms = word(&self.timeouts, index)?
            .saturating_mul(length as u32)
            .saturating_add(word(&self.timeouts, index + 4)?);
        if ms == 0 && !(index == 4 && word(&self.timeouts, 0)? == u32::MAX) {
            ms = 100;
        }
        let timeout = Timespec {
            tv_sec: 0,
            tv_nsec: i64::from(ms.min(250)) * 1_000_000,
        };
        let mut fds = [PollFd::new(&self.file, events)];
        let n = poll(&mut fds, Some(&timeout)).map_err(|_| IO_ERROR)?;
        if n == 0 {
            return Ok(false);
        }
        fds[0]
            .revents()
            .contains(events)
            .then_some(true)
            .ok_or(IO_ERROR)
    }

    fn read(&mut self, length: usize) -> Result<Vec<u8>> {
        if length == 0 || !self.ready(PollFlags::IN, length)? {
            return Ok(vec![0; 4]);
        }
        let mut response = vec![0; length + 4];
        let n = self.file.read(&mut response[4..]).map_err(|_| IO_ERROR)?;
        response[..4].copy_from_slice(&(n as u32).to_le_bytes());
        response.truncate(n + 4);
        Ok(response)
    }

    fn write(&mut self, payload: &[u8]) -> Result<u32> {
        if payload.is_empty() {
            return Ok(0);
        }
        if !self.ready(PollFlags::OUT, payload.len())? {
            return Err(0xc000_00b5);
        }
        let n = self.file.write(payload).map_err(|_| IO_ERROR)?;
        Ok(n as u32)
    }

    fn control(&mut self, code: u32, input: &[u8]) -> Result<Vec<u8>> {
        if self.original.is_none() {
            return self.parallel_control(code, input);
        }
        let mut settings = termios::tcgetattr(&self.file).map_err(|_| IO_ERROR)?;
        match code {
            0x1b0004 if input.len() == 4 => {
                let rate = word(input, 0)?;
                if rate == 0 {
                    return Err(INVALID);
                }
                settings.set_speed(rate).map_err(|_| INVALID)?;
                self.apply(&settings)?;
            }
            0x1b0050 => return Ok(settings.output_speed().to_le_bytes().to_vec()),
            0x1b000c => {
                set_line(&mut settings, input)?;
                self.apply(&settings)?;
            }
            0x1b0054 => return Ok(line(&settings)),
            0x1b001c if input.len() == 20 => self.timeouts.copy_from_slice(input),
            0x1b0020 => return Ok(self.timeouts.to_vec()),
            0x1b0058 if input.len() == 6 => {
                settings.special_codes[SpecialCodeIndex::VSTART] = input[4];
                settings.special_codes[SpecialCodeIndex::VSTOP] = input[5];
                self.apply(&settings)?;
                self.chars.copy_from_slice(input);
            }
            0x1b005c => return Ok(self.chars.to_vec()),
            0x1b0064 if input.len() == 16 => {
                let handshake = word(input, 0)?;
                let flow = word(input, 4)?;
                settings
                    .control_modes
                    .set(Control::CRTSCTS, handshake & 8 != 0 || flow & 0xc0 == 0x80);
                settings.input_modes.set(InputModes::IXON, flow & 1 != 0);
                settings.input_modes.set(InputModes::IXOFF, flow & 2 != 0);
                self.apply(&settings)?;
                self.handflow.copy_from_slice(input);
            }
            0x1b0060 => return Ok(self.handflow.to_vec()),
            0x1b004c if input.len() == 4 => {
                let queues = word(input, 0)?;
                let which = match (queues & 5 != 0, queues & 10 != 0) {
                    (true, true) => QueueSelector::IOFlush,
                    (true, false) => QueueSelector::OFlush,
                    (false, true) => QueueSelector::IFlush,
                    (false, false) => return Err(INVALID),
                };
                termios::tcflush(&self.file, which).map_err(|_| IO_ERROR)?;
            }
            0x1b0038 | 0x1b003c => {
                let flow = if code == 0x1b0038 {
                    Action::OOff
                } else {
                    Action::OOn
                };
                termios::tcflow(&self.file, flow).map_err(|_| IO_ERROR)?;
            }
            0x1b006c => {
                let mut status = vec![0; 20];
                let queued = rustix::io::ioctl_fionread(&self.file).map_err(|_| IO_ERROR)?;
                status[8..12].copy_from_slice(&(queued as u32).to_le_bytes());
                return Ok(status);
            }
            _ => return Err(NOT_SUPPORTED),
        }
        Ok(Vec::new())
    }
}

fn line(settings: &Termios) -> Vec<u8> {
    let c = settings.control_modes;
    let bits = match c & Control::CSIZE {
        Control::CS5 => 5,
        Control::CS6 => 6,
        Control::CS7 => 7,
        _ => 8,
    };
    let parity = if !c.contains(Control::PARENB) {
        0
    } else if c.contains(Control::PARODD) {
        1
    } else {
        2
    };
    let stop = if !c.contains(Control::CSTOPB) {
        0
    } else if bits == 5 {
        1
    } else {
        2
    };
    vec![stop, parity, bits]
}

fn set_line(settings: &mut Termios, input: &[u8]) -> Result<()> {
    let &[stop, parity, bits] = input else {
        return Err(INVALID);
    };
    let width = match bits {
        5 => Control::CS5,
        6 => Control::CS6,
        7 => Control::CS7,
        8 => Control::CS8,
        _ => return Err(INVALID),
    };
    if parity > 2 || stop > 2 || (stop == 1 && bits != 5) || (stop == 2 && bits == 5) {
        return Err(INVALID);
    }
    let c = &mut settings.control_modes;
    c.remove(Control::CSIZE);
    c.insert(width);
    c.set(Control::CSTOPB, stop != 0);
    c.set(Control::PARENB, parity != 0);
    c.set(Control::PARODD, parity == 1);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::pty::{self, OpenptFlags};

    fn request(major: u32, file_id: u32, data: Vec<u8>) -> DriveRequest {
        DriveRequest {
            major,
            file_id,
            data,
            generation: 1,
            device_id: 0x8000_0001,
            completion_id: 42,
            minor: 0,
        }
    }
    fn pair() -> (File, Serial) {
        let fd =
            pty::openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC).unwrap();
        pty::grantpt(&fd).unwrap();
        pty::unlockpt(&fd).unwrap();
        let name = pty::ptsname(&fd, Vec::new()).unwrap();
        (File::from(fd), Serial::new(name.to_str().unwrap()).unwrap())
    }

    #[test]
    fn exclusive_port_reuses_the_closed_id_and_returns_zero_information() {
        let (_master, mut port) = pair();
        let mut first = None;
        for disposition in [3u32, 5, 1] {
            let mut data = vec![0; 32];
            data[20..24].copy_from_slice(&disposition.to_le_bytes());
            let create = request(0, 0, data);
            let opened = port.handle(&create);
            assert_eq!(opened.status, 0);
            assert_eq!(opened.data.len(), 5);
            let id = word(&opened.data, 0).unwrap();
            assert_ne!(id, 0);
            assert_eq!(*first.get_or_insert(id), id);
            assert_eq!(opened.data[4], 0, "CreateDisposition {disposition}");
            let busy = port.handle(&create);
            assert_eq!((busy.status, busy.data), (BUSY, vec![0; 5]));
            let mut stale = request(2, id, vec![0; 32]);
            stale.generation = 0;
            assert_eq!(port.handle(&stale).status, INVALID_HANDLE);
            let closed = port.handle(&request(2, id, vec![0; 32]));
            assert_eq!((closed.status, closed.data), (0, vec![0; 4]));
        }
    }

    #[test]
    fn server_drives_a_real_raw_port_using_only_the_granted_handle() {
        let (mut master, mut port) = pair();
        let mut invalid = vec![0; 32];
        invalid[28] = 2;
        assert_ne!(port.handle(&request(0, 0, invalid)).status, 0);
        let open = port.handle(&request(0, 0, vec![0; 32]));
        assert_eq!(open.status, 0);
        let id = u32::from_le_bytes(open.data[..4].try_into().unwrap());
        assert_ne!(id, 0);
        let mut io = vec![0; 32];
        io[0] = 4;
        // Ports have no file position. Both operations must ignore Offset.
        io[4..12].fill(0xff);
        let data = b"\n\0\x03x";
        let mut write = io.clone();
        write.extend(data);
        assert_ne!(port.handle(&request(4, id + 1, write.clone())).status, 0);
        let result = port.handle(&request(4, id, write));
        assert_eq!((result.status, result.data), (0, vec![4, 0, 0, 0, 0]));
        let mut delivered = [0; 4];
        master.read_exact(&mut delivered).unwrap();
        assert_eq!(&delivered, data);
        master.write_all(data).unwrap();
        let result = port.handle(&request(3, id, io.clone()));
        assert_eq!(result.status, 0);
        assert_eq!(result.data, [&[4, 0, 0, 0][..], data].concat());
        assert_eq!(port.handle(&request(2, id, vec![0; 32])).status, 0);
        assert_ne!(port.handle(&request(3, id, io)).status, 0);
    }

    #[test]
    fn a_bad_port_length_leaves_the_handle_usable_for_empty_transfers() {
        let (_master, mut port) = pair();
        let opened = port.handle(&request(0, 0, vec![0; 32]));
        let id = word(&opened.data, 0).unwrap();
        for major in [2, 3, 4, 14] {
            let bad = port.handle(&request(major, id, vec![0; 33]));
            assert_eq!(bad.status, INVALID);
        }
        for major in [3, 4] {
            let mut data = vec![0; 32];
            data[..4].copy_from_slice(&u32::MAX.to_le_bytes());
            assert_eq!(port.handle(&request(major, id, data)).status, INVALID);
            let empty = port.handle(&request(major, id, vec![0; 32]));
            assert_eq!(empty.status, 0);
            assert_eq!(empty.data, vec![0; if major == 3 { 4 } else { 5 }]);
        }
    }

    #[test]
    fn serial_ioctl_reports_baud_and_checks_the_output_buffer() {
        assert!(Serial::new("/dev/null").is_none());
        assert!(Serial::new("/etc/hosts").is_none());
        let (_master, mut port) = pair();
        let open = port.handle(&request(0, 0, vec![0; 32]));
        let id = u32::from_le_bytes(open.data[..4].try_into().unwrap());
        let control = |code: u32, size: u32, data: &[u8]| {
            let mut body = vec![0; 32];
            body[0..4].copy_from_slice(&size.to_le_bytes());
            body[4..8].copy_from_slice(&(data.len() as u32).to_le_bytes());
            body[8..12].copy_from_slice(&code.to_le_bytes());
            body.extend(data);
            request(14, id, body)
        };
        let baud = 115200u32.to_le_bytes();
        assert_eq!(port.handle(&control(0x1b0004, 0, &baud)).status, 0);
        assert_ne!(port.handle(&control(0x1b0050, 3, &[])).status, 0);
        let result = port.handle(&control(0x1b0050, 4, &[]));
        assert_eq!(result.data, [[4, 0, 0, 0], baud].concat());
        assert_ne!(port.handle(&control(0xdeadbeef, 0, &[])).status, 0);
    }
}
