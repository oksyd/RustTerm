use anyhow::{Context as _, Result, bail};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType, socket_with},
};
use std::{
    io,
    net::{IpAddr, SocketAddr, TcpStream},
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use x11rb::{
    reexports::x11rb_protocol::{
        parse_display::{ConnectAddress, parse_display},
        xauth::{Family, get_auth},
    },
    rust_connection::{DefaultStream, PollMode, RustConnection, Stream},
    utils::RawFdContainer,
};

pub const IO_TIMEOUT: Duration = Duration::from_secs(2);
pub const CANCEL_INTERVAL: Duration = Duration::from_millis(100);
type ConnectedStream = (DefaultStream, (Family, Vec<u8>));

pub fn check_stopped(state: &AtomicBool) -> io::Result<()> {
    if state.load(Ordering::Acquire) {
        Err(io::Error::new(
            io::ErrorKind::ConnectionAborted,
            "X11 observer stopped",
        ))
    } else {
        Ok(())
    }
}

/// Every socket wait observes cancellation. Readiness wakes immediately; idle windows
/// generate no X requests and only a small cancellation check every 100 ms.
fn wait(
    fd: &impl AsFd,
    flags: PollFlags,
    state: &AtomicBool,
    timeout: Duration,
) -> io::Result<bool> {
    let deadline = Instant::now() + timeout;
    loop {
        check_stopped(state)?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(false);
        }
        let slice = remaining.min(CANCEL_INTERVAL);
        let timeout = Timespec {
            tv_sec: slice.as_secs() as _,
            tv_nsec: slice.subsec_nanos() as _,
        };
        let mut descriptors = [PollFd::new(fd, flags)];
        match poll(&mut descriptors, Some(&timeout)) {
            Ok(0) => {}
            Ok(_) => return Ok(true),
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
    }
}

pub struct CancellableStream {
    stream: DefaultStream,
    state: Arc<AtomicBool>,
}

impl CancellableStream {
    pub fn wait_readable(&self, timeout: Duration) -> io::Result<bool> {
        wait(&self.stream, PollFlags::IN, &self.state, timeout)
    }
}

impl Stream for CancellableStream {
    fn poll(&self, mode: PollMode) -> io::Result<()> {
        let mut flags = PollFlags::empty();
        if mode.readable() {
            flags |= PollFlags::IN;
        }
        if mode.writable() {
            flags |= PollFlags::OUT;
        }
        if wait(&self.stream, flags, &self.state, IO_TIMEOUT)? {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "X11 request timed out",
            ))
        }
    }
    fn read(&self, buffer: &mut [u8], fds: &mut Vec<RawFdContainer>) -> io::Result<usize> {
        check_stopped(&self.state)?;
        self.stream.read(buffer, fds)
    }
    fn write(&self, buffer: &[u8], fds: &mut Vec<RawFdContainer>) -> io::Result<usize> {
        check_stopped(&self.state)?;
        self.stream.write(buffer, fds)
    }
}

fn finish_connect(fd: &OwnedFd, result: rustix::io::Result<()>, state: &AtomicBool) -> Result<()> {
    match result {
        Ok(()) => {}
        Err(rustix::io::Errno::INPROGRESS) | Err(rustix::io::Errno::INTR) => {
            if !wait(fd, PollFlags::OUT, state, IO_TIMEOUT)? {
                bail!("X11 connection timed out");
            }
            rustix::net::sockopt::socket_error(fd)??;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn unix_connection(path: &str, abstract_name: bool, state: &AtomicBool) -> Result<ConnectedStream> {
    check_stopped(state)?;
    let address = if abstract_name {
        SocketAddrUnix::new_abstract_name(path.as_bytes())?
    } else {
        SocketAddrUnix::new(path)?
    };
    let fd = socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )?;
    finish_connect(&fd, rustix::net::connect(&fd, &address), state)?;
    Ok(DefaultStream::from_unix_stream(UnixStream::from(fd))?)
}

fn tcp_connection(address: SocketAddr, state: &AtomicBool) -> Result<ConnectedStream> {
    check_stopped(state)?;
    let family = if address.is_ipv4() {
        AddressFamily::INET
    } else {
        AddressFamily::INET6
    };
    let fd = socket_with(
        family,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )?;
    finish_connect(&fd, rustix::net::connect(&fd, &address), state)?;
    Ok(DefaultStream::from_tcp_stream(TcpStream::from(fd))?)
}

pub fn connect(state: &Arc<AtomicBool>) -> Result<RustConnection<CancellableStream>> {
    connect_to_screen(state).map(|(conn, _)| conn)
}

pub(crate) fn connect_to_screen(
    state: &Arc<AtomicBool>,
) -> Result<(RustConnection<CancellableStream>, usize)> {
    let display = parse_display(None)?;
    let mut connected = None;
    for address in display.connect_instruction() {
        let candidate = match address {
            ConnectAddress::Socket(path) => unix_connection(&path, true, state)
                .or_else(|_| unix_connection(&path, false, state)),
            ConnectAddress::Hostname(host, port) => {
                // Do not introduce an uncancellable DNS resolver into a lifetime-bound
                // observer. Local and numeric remote DISPLAYs work; named remote
                // displays skip observation.
                let ip = if host == "localhost" {
                    Some(IpAddr::from([127, 0, 0, 1]))
                } else {
                    host.parse().ok()
                };
                let Some(ip) = ip else {
                    continue;
                };
                tcp_connection(SocketAddr::new(ip, port), state)
            }
            _ => continue,
        };
        if let Ok(stream) = candidate {
            connected = Some(stream);
            break;
        }
        check_stopped(state)?;
    }
    let (stream, (family, address)) = connected.context("X11 connection unavailable")?;
    // Reject FIFOs/devices and oversized auth files before the upstream blocking reader.
    let authority = std::env::var_os("XAUTHORITY")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".Xauthority")));
    if let Some(path) = authority
        && let Ok(metadata) = std::fs::metadata(path)
        && (!metadata.is_file() || metadata.len() > 1024 * 1024)
    {
        bail!("X11 authority file is not a bounded regular file");
    }
    let (auth_name, auth_data) = get_auth(family, &address, display.display)
        .unwrap_or(None)
        .unwrap_or_default();
    let connection = RustConnection::connect_to_stream_with_auth_info(
        CancellableStream {
            stream,
            state: state.clone(),
        },
        display.screen.into(),
        auth_name,
        auth_data,
    )?;
    Ok((connection, display.screen.into()))
}
