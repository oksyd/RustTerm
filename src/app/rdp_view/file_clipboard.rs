//! Reads native clipboard representations and explicitly offered local file URIs.

use rustterm::i18n::messages as i18n_key;
mod content;
pub(super) mod export;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use rustterm::rdp::clipboard_content_from_image;

pub(super) enum SelectionData {
    #[cfg(any(target_os = "linux", windows))]
    Files(rustterm::rdp::RdpClipboardFiles),
    Content(rustrdp::ClipboardContent),
}

#[cfg(target_os = "linux")]
const IMAGE_MIME_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "image/bmp"];
#[cfg(any(not(windows), test))]
const RTF_MIME_TYPES: [&str; 2] = ["text/rtf", "application/rtf"];
#[cfg(any(not(windows), test))]
const TEXT_MIME_TYPES: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
const MAX_CONTENT_BYTES: usize = rustterm::rdp::MAX_CLIPBOARD_CONTENT_BYTES;

#[cfg(any(target_os = "linux", test))]
use std::collections::HashSet;
#[cfg(any(target_os = "linux", test))]
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[cfg(any(target_os = "linux", test))]
pub(super) const MIME_TYPES: [&str; 2] = ["x-special/gnome-copied-files", "text/uri-list"];
const MAX_LIST_BYTES: usize = 4 * 1024 * 1024;
const MAX_FILES: usize = rustrdp::MAX_CLIPBOARD_FILES;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReadError {
    #[cfg(not(windows))]
    Unavailable,
    Failed,
    TimedOut,
    Cancelled,
    Changed,
    TooLarge,
    #[cfg(windows)]
    TextTooLarge,
    Invalid,
    #[cfg(any(target_os = "linux", windows, test))]
    Nonlocal,
    #[cfg(any(target_os = "linux", windows, test))]
    Cut,
}

impl ReadError {
    pub(super) fn message(self) -> &'static str {
        match self {
            #[cfg(not(windows))]
            Self::Unavailable => i18n_key::RDP_FILE_CLIPBOARD_IS_UNAVAILABLE_USE_SEND_FILES_INSTEAD,
            Self::Failed => i18n_key::RDP_COULD_NOT_READ_FILES_FROM_THE_LOCAL_CLIPBOARD,
            Self::TimedOut => i18n_key::RDP_READING_THE_LOCAL_FILE_CLIPBOARD_TIMED_OUT,
            Self::Cancelled => i18n_key::RDP_FILE_PASTE_WAS_CANCELLED,
            Self::Changed => {
                i18n_key::RDP_THE_CLIPBOARD_CHANGED_WHILE_READING_FILES_COPY_AND_PASTE_AGAIN
            }
            #[cfg(windows)]
            Self::TextTooLarge => i18n_key::RDP_CLIPBOARD_TEXT_IS_LIMITED_TO_1_MIB,
            Self::TooLarge => i18n_key::RDP_THE_CLIPBOARD_FILE_LIST_IS_TOO_LARGE_SELECT_FEWER_FILES,
            Self::Invalid => i18n_key::RDP_THE_CLIPBOARD_CONTAINS_AN_INVALID_FILE_LIST,
            #[cfg(any(target_os = "linux", windows, test))]
            Self::Nonlocal => i18n_key::RDP_ONLY_LOCAL_FILES_CAN_BE_PASTED_INTO_THE_REMOTE_DESKTOP,
            #[cfg(any(target_os = "linux", windows, test))]
            Self::Cut => i18n_key::RDP_USE_COPY_INSTEAD_OF_CUT_TO_SEND_FILES_TO_THE,
        }
    }
}

/// Query formats only. Reading a file selection or decoding an image belongs on the worker.
pub(super) fn native_available(_files: bool) -> bool {
    #[cfg(windows)]
    {
        windows::native_available(_files)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub(super) fn native_text_available(_files: bool) -> bool {
    #[cfg(windows)]
    {
        windows::native_text_available(_files)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub(super) fn sequence() -> Option<u32> {
    #[cfg(windows)]
    {
        Some(windows::clipboard_sequence())
    }
    #[cfg(not(windows))]
    {
        None
    }
}

pub(super) type SelectionRead = Result<(Option<SelectionData>, Option<u32>), ReadError>;

/// Call on a background executor. No selection data is cached between paste gestures.
/// Xwayland can provide the same X11 clipboard bridge in a Wayland session.
pub(super) fn read(cancel: Arc<AtomicBool>, files: bool, _sequence: Option<u32>) -> SelectionRead {
    if cancel.load(Ordering::Relaxed) {
        return Err(ReadError::Cancelled);
    }
    #[cfg(target_os = "linux")]
    {
        x11::read(cancel, |fetch| match fetch {
            Some(fetch) => x11::read_selection(files, fetch),
            None => Ok(None),
        })
        .map(|data| (data, None))
    }
    #[cfg(windows)]
    {
        windows::read(cancel, files, _sequence.ok_or(ReadError::Changed)?)
            .map(|(data, sequence)| (data, Some(sequence)))
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = files;
        Err(ReadError::Unavailable)
    }
}

/// Check clipboard references on the cleanup worker without requesting file contents.
#[cfg(target_os = "linux")]
pub(super) fn current_file_paths() -> Result<Vec<PathBuf>, ReadError> {
    x11::read(Arc::new(AtomicBool::new(false)), |fetch| {
        x11::read_file_paths(fetch.ok_or(ReadError::Unavailable)?)
    })
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn parse(mime: &str, bytes: &[u8]) -> Result<Vec<PathBuf>, ReadError> {
    parse_list(mime, bytes, true)
}

#[cfg(any(target_os = "linux", test))]
fn parse_list(mime: &str, bytes: &[u8], for_paste: bool) -> Result<Vec<PathBuf>, ReadError> {
    if bytes.len() > MAX_LIST_BYTES {
        return Err(ReadError::TooLarge);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| ReadError::Invalid)?;
    let mut lines = text.lines();
    match mime {
        "x-special/gnome-copied-files" => match lines.next() {
            Some("copy") => {}
            Some("cut") if !for_paste => {}
            Some("cut") => return Err(ReadError::Cut),
            _ => return Err(ReadError::Invalid),
        },
        "text/uri-list" => {}
        _ => return Err(ReadError::Invalid),
    }
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    for line in lines {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let path = match local_uri(line) {
            Err(ReadError::Nonlocal) if !for_paste => continue,
            path => path?,
        };
        if seen.insert(path.clone()) {
            if paths.len() == MAX_FILES {
                return Err(ReadError::TooLarge);
            }
            paths.push(path);
        }
    }
    if for_paste && paths.is_empty() {
        return Err(ReadError::Invalid);
    }
    Ok(paths)
}

#[cfg(any(target_os = "linux", test))]
fn local_uri(uri: &str) -> Result<PathBuf, ReadError> {
    let (scheme, tail) = uri.split_once(':').ok_or(ReadError::Invalid)?;
    if !scheme.eq_ignore_ascii_case("file") {
        return Err(ReadError::Nonlocal);
    }
    let path = if let Some(authority) = tail.strip_prefix("//") {
        let slash = authority.find('/').ok_or(ReadError::Invalid)?;
        let (host, path) = authority.split_at(slash);
        if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
            return Err(ReadError::Nonlocal);
        }
        path
    } else {
        tail
    };
    if !path.starts_with('/') || path.contains(['?', '#', '\0']) {
        return Err(ReadError::Invalid);
    }
    let mut decoded = Vec::with_capacity(path.len());
    let mut bytes = path.as_bytes().iter().copied();
    while let Some(byte) = bytes.next() {
        let byte = if byte == b'%' {
            let high = bytes.next().and_then(hex).ok_or(ReadError::Invalid)?;
            let low = bytes.next().and_then(hex).ok_or(ReadError::Invalid)?;
            high * 16 + low
        } else {
            byte
        };
        if byte == 0 {
            return Err(ReadError::Invalid);
        }
        decoded.push(byte);
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(std::ffi::OsString::from_vec(decoded).into())
    }
    #[cfg(not(unix))]
    {
        String::from_utf8(decoded)
            .map(PathBuf::from)
            .map_err(|_| ReadError::Invalid)
    }
}

#[cfg(any(target_os = "linux", test))]
fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
mod x11 {
    use super::*;
    use anyhow::{Context as _, Result, bail};
    use rustix::{
        event::{PollFd, PollFlags, Timespec, poll},
        net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType, socket_with},
    };
    use std::{
        io,
        os::{fd::AsFd, unix::net::UnixStream},
        time::{Duration, Instant},
    };
    use x11rb::{
        COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME, NONE,
        connection::Connection,
        protocol::{
            Event,
            xfixes::{ConnectionExt as _, SelectionEventMask},
            xproto::{
                AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, GetPropertyReply,
                Property, WindowClass,
            },
        },
        reexports::x11rb_protocol::{
            parse_display::{ConnectAddress, parse_display},
            xauth::get_auth,
        },
        rust_connection::{DefaultStream, PollMode, RustConnection, Stream},
        utils::RawFdContainer,
    };

    const TIMEOUT: Duration = Duration::from_secs(3);
    type Fetch<'a> = dyn FnMut(&str) -> Result<Option<Vec<u8>>> + 'a;

    struct Deadline {
        end: Instant,
        cancelled: Arc<AtomicBool>,
    }

    impl Deadline {
        fn check(&self) -> io::Result<()> {
            if self.cancelled.load(Ordering::Relaxed) {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "clipboard cancelled",
                ));
            }
            if Instant::now() >= self.end {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "clipboard timed out",
                ));
            }
            Ok(())
        }

        fn wait(&self, fd: &impl AsFd, events: PollFlags) -> io::Result<()> {
            loop {
                self.check()?;
                let wait = self
                    .end
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(50));
                let timeout = Timespec {
                    tv_sec: 0,
                    tv_nsec: wait.as_nanos() as _,
                };
                let mut descriptors = [PollFd::new(fd, events)];
                match poll(&mut descriptors, Some(&timeout)) {
                    Ok(0) | Err(rustix::io::Errno::INTR) => {}
                    Ok(_) => return Ok(()),
                    Err(error) => return Err(error.into()),
                }
            }
        }

        fn error(&self) -> ReadError {
            if self.cancelled.load(Ordering::Relaxed) {
                ReadError::Cancelled
            } else if Instant::now() >= self.end {
                ReadError::TimedOut
            } else {
                ReadError::Failed
            }
        }
    }

    struct TimedStream {
        stream: DefaultStream,
        deadline: Arc<Deadline>,
    }

    impl Stream for TimedStream {
        fn poll(&self, mode: PollMode) -> io::Result<()> {
            let mut flags = PollFlags::empty();
            if mode.readable() {
                flags |= PollFlags::IN;
            }
            if mode.writable() {
                flags |= PollFlags::OUT;
            }
            self.deadline.wait(&self.stream, flags)
        }
        fn read(&self, bytes: &mut [u8], fds: &mut Vec<RawFdContainer>) -> io::Result<usize> {
            self.deadline.check()?;
            self.stream.read(bytes, fds)
        }
        fn write(&self, bytes: &[u8], fds: &mut Vec<RawFdContainer>) -> io::Result<usize> {
            self.deadline.check()?;
            self.stream.write(bytes, fds)
        }
    }

    fn connect(deadline: Arc<Deadline>) -> Result<RustConnection<TimedStream>> {
        let display = parse_display(None)?;
        for address in display.connect_instruction() {
            // File-manager clipboard integration is local to this desktop.
            let ConnectAddress::Socket(path) = address else {
                continue;
            };
            for abstract_name in [true, false] {
                deadline.check()?;
                let address = if abstract_name {
                    SocketAddrUnix::new_abstract_name(path.as_bytes())?
                } else {
                    SocketAddrUnix::new(path.as_str())?
                };
                let fd = socket_with(
                    AddressFamily::UNIX,
                    SocketType::STREAM,
                    SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
                    None,
                )?;
                match rustix::net::connect(&fd, &address) {
                    Ok(()) => {}
                    Err(rustix::io::Errno::INPROGRESS) | Err(rustix::io::Errno::INTR) => {
                        deadline.wait(&fd, PollFlags::OUT)?;
                        rustix::net::sockopt::socket_error(&fd)??;
                    }
                    Err(_) => continue,
                }
                let (stream, (family, address)) =
                    DefaultStream::from_unix_stream(UnixStream::from(fd))?;
                let authority = std::env::var_os("XAUTHORITY")
                    .map(PathBuf::from)
                    .or_else(|| {
                        std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".Xauthority"))
                    });
                if let Some(path) = authority
                    && let Ok(metadata) = std::fs::metadata(path)
                    && (!metadata.is_file() || metadata.len() > MAX_CONTENT_BYTES as u64)
                {
                    bail!("invalid X11 authority file");
                }
                let (auth_name, auth_data) = match get_auth(family, &address, display.display) {
                    Ok(auth) => auth.unwrap_or_default(),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Default::default(),
                    Err(error) => return Err(error.into()),
                };
                return Ok(RustConnection::connect_to_stream_with_auth_info(
                    TimedStream { stream, deadline },
                    display.screen.into(),
                    auth_name,
                    auth_data,
                )?);
            }
        }
        bail!("local X11 display is unavailable")
    }

    struct Selection {
        connection: RustConnection<TimedStream>,
        window: u32,
        clipboard: u32,
        property: u32,
        incr: u32,
    }

    impl Selection {
        fn new(connection: RustConnection<TimedStream>) -> Result<Self> {
            connection.xfixes_query_version(2, 0)?.reply()?;
            let window = connection.generate_id()?;
            connection
                .create_window(
                    COPY_DEPTH_FROM_PARENT,
                    window,
                    connection.setup().roots[0].root,
                    0,
                    0,
                    1,
                    1,
                    0,
                    WindowClass::INPUT_ONLY,
                    COPY_FROM_PARENT,
                    &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
                )?
                .check()?;
            let clipboard = connection.intern_atom(false, b"CLIPBOARD")?.reply()?.atom;
            let property = connection
                .intern_atom(false, b"RUSTTERM_FILE_CLIPBOARD")?
                .reply()?
                .atom;
            let incr = connection.intern_atom(false, b"INCR")?.reply()?.atom;
            connection
                .xfixes_select_selection_input(
                    window,
                    clipboard,
                    SelectionEventMask::SET_SELECTION_OWNER
                        | SelectionEventMask::SELECTION_WINDOW_DESTROY
                        | SelectionEventMask::SELECTION_CLIENT_CLOSE,
                )?
                .check()?;
            Ok(Self {
                connection,
                window,
                clipboard,
                property,
                incr,
            })
        }

        fn next(&self) -> Result<Event> {
            loop {
                self.connection.stream().deadline.check()?;
                if let Some(event) = self.connection.poll_for_event()? {
                    if matches!(&event, Event::XfixesSelectionNotify(event) if event.selection == self.clipboard)
                    {
                        return Err(ReadError::Changed.into());
                    }
                    return Ok(event);
                }
                self.connection.stream().poll(PollMode::Readable)?;
            }
        }

        fn property(&self) -> Result<GetPropertyReply> {
            let reply = self
                .connection
                .get_property(
                    true,
                    self.window,
                    self.property,
                    AtomEnum::ANY,
                    0,
                    (MAX_CONTENT_BYTES / 4) as u32,
                )?
                .reply()?;
            if reply.bytes_after != 0 || reply.value.len() > MAX_CONTENT_BYTES {
                return Err(ReadError::TooLarge.into());
            }
            Ok(reply)
        }

        fn request(
            &self,
            target: u32,
            expected_type: u32,
            format: u8,
        ) -> Result<Option<GetPropertyReply>> {
            self.connection
                .delete_property(self.window, self.property)?
                .check()?;
            self.connection.convert_selection(
                self.window,
                self.clipboard,
                target,
                self.property,
                CURRENT_TIME,
            )?;
            self.connection.flush()?;
            loop {
                if let Event::SelectionNotify(event) = self.next()?
                    && event.requestor == self.window
                    && event.selection == self.clipboard
                    && event.target == target
                {
                    if event.property == NONE {
                        return Ok(None);
                    }
                    if event.property != self.property {
                        bail!("unexpected clipboard property");
                    }
                    break;
                }
            }
            let mut reply = self.property()?;
            if reply.type_ != self.incr {
                return Ok(Some(reply));
            }
            if reply.format != 32 || reply.value.len() != 4 {
                return Err(ReadError::Invalid.into());
            }
            if reply
                .value32()
                .and_then(|mut lengths| lengths.next())
                .context("missing INCR length")? as usize
                > MAX_CONTENT_BYTES
            {
                return Err(ReadError::TooLarge.into());
            }
            let mut value = Vec::new();
            // Deleting the INCR property acknowledges readiness for the first chunk.
            self.connection.flush()?;
            loop {
                if !matches!(self.next()?, Event::PropertyNotify(event)
                    if event.window == self.window && event.atom == self.property && event.state == Property::NEW_VALUE)
                {
                    continue;
                }
                reply = self.property()?;
                if reply.type_ != expected_type || reply.format != format {
                    return Err(ReadError::Invalid.into());
                }
                if reply.value.is_empty() {
                    reply.value = value;
                    reply.value_len = (reply.value.len() / (format as usize / 8)) as u32;
                    return Ok(Some(reply));
                }
                if reply.value.len() > MAX_CONTENT_BYTES - value.len() {
                    return Err(ReadError::TooLarge.into());
                }
                value.extend_from_slice(&reply.value);
                self.connection.flush()?;
            }
        }

        fn read<T: Default>(
            &self,
            inspect: impl FnOnce(Option<&mut Fetch<'_>>) -> Result<T>,
        ) -> Result<T> {
            let owner = self
                .connection
                .get_selection_owner(self.clipboard)?
                .reply()?
                .owner;
            if owner == NONE {
                return Ok(T::default());
            }
            let targets = self
                .connection
                .intern_atom(false, b"TARGETS")?
                .reply()?
                .atom;
            let Some(reply) = self.request(targets, AtomEnum::ATOM.into(), 32)? else {
                self.verify_owner(owner)?;
                // An owner that won't enumerate formats must block cleanup.
                return inspect(None);
            };
            if reply.type_ != u32::from(AtomEnum::ATOM) || reply.format != 32 {
                return Err(ReadError::Invalid.into());
            }
            if reply.value_len > 256 {
                return Err(ReadError::TooLarge.into());
            }
            let targets = reply
                .value32()
                .context("invalid target list")?
                .collect::<HashSet<_>>();
            self.verify_owner(owner)?;
            let mut total = 0usize;
            let mut fetch = |mime: &str| -> Result<Option<Vec<u8>>> {
                let target = self
                    .connection
                    .intern_atom(false, mime.as_bytes())?
                    .reply()?
                    .atom;
                if !targets.contains(&target) {
                    return Ok(None);
                }
                let reply = self.request(target, target, 8);
                // Validate each native snapshot before any CPU-bound image processing.
                self.verify_owner(owner)?;
                let Some(reply) = reply? else {
                    if IMAGE_MIME_TYPES.contains(&mime) {
                        return Ok(None);
                    }
                    return Err(ReadError::Changed.into());
                };
                if reply.type_ != target || reply.format != 8 {
                    return Err(ReadError::Invalid.into());
                }
                total = total.saturating_add(reply.value.len());
                if total > MAX_CONTENT_BYTES {
                    return Err(ReadError::TooLarge.into());
                }
                Ok(Some(reply.value))
            };
            inspect(Some(&mut fetch))
        }

        fn verify_owner(&self, owner: u32) -> Result<()> {
            // A round trip queues all preceding notifications, including a new
            // selection published by the same application window.
            if self
                .connection
                .get_selection_owner(self.clipboard)?
                .reply()?
                .owner
                != owner
            {
                return Err(ReadError::Changed.into());
            }
            while let Some(event) = self.connection.poll_for_event()? {
                if matches!(event, Event::XfixesSelectionNotify(event) if event.selection == self.clipboard)
                {
                    return Err(ReadError::Changed.into());
                }
            }
            Ok(())
        }
    }

    fn read_image(
        fetch: &mut impl FnMut(&str) -> Result<Option<Vec<u8>>>,
    ) -> Result<Option<rustrdp::ClipboardContent>> {
        let mut error = None;
        for mime in IMAGE_MIME_TYPES {
            if let Some(bytes) = fetch(mime)? {
                if let Some(image) = clipboard_content_from_image(bytes) {
                    return Ok(Some(image));
                }
                error = Some(ReadError::Invalid);
            }
        }
        match error {
            Some(error) => Err(error.into()),
            None => Ok(None),
        }
    }

    pub(super) fn read_selection(
        files: bool,
        mut fetch: impl FnMut(&str) -> Result<Option<Vec<u8>>>,
    ) -> Result<Option<SelectionData>> {
        for mime in MIME_TYPES.into_iter().filter(|_| files) {
            let Some(bytes) = fetch(mime)? else { continue };
            match parse(mime, &bytes) {
                Ok(paths) => {
                    let mut selection = rustterm::rdp::RdpClipboardFiles::from(paths);
                    if selection.paths.len() == 1 {
                        selection.image = match read_image(&mut fetch) {
                            Ok(image) => image.map(Box::new),
                            // A broken optional representation must not discard a file.
                            Err(e)
                                if matches!(
                                    e.downcast_ref::<ReadError>(),
                                    Some(ReadError::Invalid | ReadError::TooLarge)
                                ) =>
                            {
                                None
                            }
                            Err(e) => return Err(e),
                        };
                    }
                    return Ok(Some(SelectionData::Files(selection)));
                }
                Err(ReadError::Nonlocal) if mime == "text/uri-list" => {
                    // Browsers attach source URLs to images and copied links.
                    // Use the supplied pixels or text, never the URL as a file.
                    if let Some(image) = read_image(&mut fetch)? {
                        return Ok(Some(SelectionData::Content(image)));
                    }
                    if !web_links_only(&bytes) {
                        return Err(ReadError::Nonlocal.into());
                    }
                    let content = content::read_text(&mut fetch)?;
                    if content.text.is_none() {
                        return Err(ReadError::Nonlocal.into());
                    }
                    return Ok(Some(SelectionData::Content(content)));
                }
                Err(error) => return Err(error.into()),
            }
        }
        let mut content = content::read_text(&mut fetch)?;
        if let Some(image) = read_image(&mut fetch)? {
            content.png = image.png;
            content.dib = image.dib;
        }
        if content.len() > MAX_CONTENT_BYTES {
            return Err(ReadError::TooLarge.into());
        }
        Ok((!content.is_empty()).then_some(SelectionData::Content(content)))
    }

    fn web_links_only(bytes: &[u8]) -> bool {
        std::str::from_utf8(bytes).is_ok_and(|list| {
            list.lines()
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                .all(|line| {
                    line.split_once("://").is_some_and(|(scheme, _)| {
                        scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http")
                    })
                })
        })
    }

    pub(super) fn read_file_paths(
        mut fetch: impl FnMut(&str) -> Result<Option<Vec<u8>>>,
    ) -> Result<Vec<PathBuf>> {
        // A clipboard manager can republish different lists for the same selection.
        let mut paths = Vec::new();
        for mime in MIME_TYPES {
            if let Some(bytes) = fetch(mime)? {
                paths.extend(parse_list(mime, &bytes, false)?);
            }
        }
        paths.sort_unstable();
        paths.dedup();
        Ok(paths)
    }

    pub(super) fn read<T: Default>(
        cancelled: Arc<AtomicBool>,
        inspect: impl FnOnce(Option<&mut Fetch<'_>>) -> Result<T>,
    ) -> Result<T, ReadError> {
        if std::env::var_os("DISPLAY").is_none() {
            return Err(ReadError::Unavailable);
        }
        let deadline = Arc::new(Deadline {
            end: Instant::now() + TIMEOUT,
            cancelled,
        });
        let result = connect(deadline.clone())
            .and_then(Selection::new)
            .and_then(|selection| selection.read(inspect));
        result.map_err(|error| {
            error
                .downcast_ref::<ReadError>()
                .copied()
                .unwrap_or_else(|| deadline.error())
        })
    }
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(rustterm::i18n::tr(self.message()))
    }
}
impl std::error::Error for ReadError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn web_links_keep_the_explicit_text_when_file_transfer_is_enabled() {
        let text = r#"curl "http://localhost:8080/test""#;
        let read = |uris: &str, plain: Option<&str>| {
            x11::read_selection(true, |mime| {
                Ok(match mime {
                    "text/uri-list" => Some(uris.as_bytes().to_vec()),
                    "UTF8_STRING" => plain.map(|s| s.as_bytes().to_vec()),
                    _ => None,
                })
            })
        };
        let urls = "# source\r\nhttp://127.0.0.1:8080/test\r\nhttps://example.org/\r\n";
        let Some(SelectionData::Content(content)) = read(urls, Some(text)).unwrap() else {
            panic!("lost the text accompanying a web link")
        };
        assert_eq!(content.text.as_deref(), Some(text));
        for selection in [
            read(urls, None),
            read("file://server/share/a", Some(text)),
            read("https://example.org/\nfile:///a", Some(text)),
        ] {
            assert_eq!(
                selection.err().unwrap().downcast_ref::<ReadError>(),
                Some(&ReadError::Nonlocal)
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn redundant_clipboard_aliases_cannot_break_a_complete_selection() {
        let Some(SelectionData::Content(content)) = x11::read_selection(true, |mime| {
            Ok(match mime {
                "text/plain;charset=utf-8" => Some("示例".as_bytes().to_vec()),
                "text/html" => Some(b"<b>example</b>".to_vec()),
                "text/rtf" => Some(br"{\rtf1 example}".to_vec()),
                "UTF8_STRING" | "text/plain" | "application/rtf" => {
                    return Err(ReadError::TooLarge.into());
                }
                _ => None,
            })
        })
        .unwrap() else {
            panic!("lost the copied text")
        };
        assert_eq!(content.text.as_deref(), Some("示例"));
        assert_eq!(content.html.as_deref(), Some("<b>example</b>"));
        assert_eq!(content.rtf.as_deref(), Some(br"{\rtf1 example}".as_slice()));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn staging_lookup_only_requests_file_lists_and_preserves_restored_uris() {
        let empty = x11::read_file_paths(|mime| {
            assert!(
                MIME_TYPES.contains(&mime),
                "unexpected clipboard read: {mime}"
            );
            Ok(None)
        })
        .unwrap();
        assert!(empty.is_empty());
        let paths = x11::read_file_paths(|mime| {
            Ok(Some(match mime {
                "x-special/gnome-copied-files" => b"cut\nfile:///a%20b".to_vec(),
                "text/uri-list" => b"https://example.org/\r\nfile:///c\r\nfile:///a%20b".to_vec(),
                _ => panic!("unexpected clipboard read: {mime}"),
            }))
        })
        .unwrap();
        assert_eq!(paths, [PathBuf::from("/a b"), PathBuf::from("/c")]);
        let invalid = x11::read_file_paths(|_| Ok(Some(b"copy\nfile:///%ZZ".to_vec())));
        assert_eq!(
            invalid.unwrap_err().downcast_ref::<ReadError>(),
            Some(&ReadError::Invalid)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn file_lists_keep_their_copy_semantics_when_an_image_is_also_offered() {
        for names in ["cut\nfile:///a", "copy\nfile:///a\nfile:///b"] {
            let selection = x11::read_selection(true, |mime| {
                assert_eq!(
                    mime, MIME_TYPES[0],
                    "do not request pixels for a cut or multiple files"
                );
                Ok(Some(names.as_bytes().into()))
            });
            if names.starts_with("cut") {
                assert_eq!(
                    selection.err().unwrap().downcast_ref::<ReadError>(),
                    Some(&ReadError::Cut)
                );
            } else {
                let Some(SelectionData::Files(files)) = selection.unwrap() else {
                    panic!("lost multiple files");
                };
                assert_eq!(files.paths, [PathBuf::from("/a"), PathBuf::from("/b")]);
                assert!(files.image.is_none());
            }
        }
        let Some(SelectionData::Files(files)) = x11::read_selection(true, |mime| {
            Ok(match mime {
                "text/uri-list" => Some(b"file:///a".to_vec()),
                "image/png" => Some(b"invalid image".to_vec()),
                _ => None,
            })
        })
        .unwrap() else {
            panic!("lost file when optional image is invalid")
        };
        assert_eq!(files.paths, [PathBuf::from("/a")]);
        assert!(files.image.is_none());
    }

    #[test]
    fn parses_escaped_local_files_and_preserves_order() {
        assert_eq!(parse("x-special/gnome-copied-files", b"copy\nfile:///tmp/a%20b.txt\nfile://localhost/tmp/%E4%B8%AD%E6%96%87.txt\nfile:///tmp/a%20b.txt\n"),
            Ok(vec![PathBuf::from("/tmp/a b.txt"), PathBuf::from("/tmp/中文.txt")]));
        assert_eq!(
            parse("text/uri-list", b"# comment\r\nfile:///tmp/a%23b%3Fc\r\n"),
            Ok(vec![PathBuf::from("/tmp/a#b?c")])
        );
    }

    #[test]
    fn rejects_cut_remote_and_malformed_uris() {
        assert_eq!(
            parse(MIME_TYPES[0], b"cut\nfile:///tmp/a"),
            Err(ReadError::Cut)
        );
        for value in [
            "https://example.org/a",
            "file://server/share/a",
            "file://user@localhost/a",
        ] {
            assert_eq!(
                parse(MIME_TYPES[1], value.as_bytes()),
                Err(ReadError::Nonlocal)
            );
        }
        for value in [
            "/tmp/a",
            "file:relative",
            "file:///tmp/a?b",
            "file:///tmp/a#b",
            "file:///tmp/%",
            "file:///tmp/%ZZ",
            "file:///tmp/%00",
        ] {
            assert_eq!(
                parse(MIME_TYPES[1], value.as_bytes()),
                Err(ReadError::Invalid),
                "{value}"
            );
        }
        assert_eq!(
            parse("text/plain", b"file:///tmp/a"),
            Err(ReadError::Invalid)
        );
    }

    #[test]
    fn bounds_file_count_and_payload_size() {
        let list = (0..=MAX_FILES)
            .map(|index| format!("file:///tmp/{index}\n"))
            .collect::<String>();
        assert_eq!(
            parse(MIME_TYPES[1], list.as_bytes()),
            Err(ReadError::TooLarge)
        );
        assert_eq!(
            parse(MIME_TYPES[1], &vec![b'a'; MAX_CONTENT_BYTES + 1]),
            Err(ReadError::TooLarge)
        );
        assert_eq!(
            parse(MIME_TYPES[1], b"# nothing\n"),
            Err(ReadError::Invalid)
        );
    }
}
