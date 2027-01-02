//! Operations rooted at an open directory descriptor. Never follow symlinks.
use super::*;
#[path = "linux_notify.rs"]
mod notify;
pub(super) use notify::Watch;
use rustix::fs::{self, AtFlags, Mode, OFlags, RenameFlags, ResolveFlags};
use std::{
    fs::{Metadata, ReadDir},
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    },
    path::Path,
};

pub(super) const VOLUME_FLAGS: u32 = 3;

pub(super) fn read_at(file: &File, data: &mut [u8], offset: u64) -> io::Result<usize> {
    file.read_at(data, offset)
}

pub(super) fn write_at(file: &File, data: &[u8], offset: u64) -> io::Result<()> {
    file.write_all_at(data, offset)
}

pub(super) fn open_root(path: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NONBLOCK)
        .open(path)
}

pub(super) fn remove(root: &Root, handle: &Handle) -> IoResult<()> {
    let (parent, name) = parent(&root.file, &handle.path)?;
    let metadata = handle.file.metadata().map_err(status)?;
    let current = fs::statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW).map_err(os_status)?;
    if current.st_ino == metadata.ino() && current.st_dev == metadata.dev() {
        fs::unlinkat(
            parent,
            name,
            if metadata.is_dir() {
                AtFlags::REMOVEDIR
            } else {
                AtFlags::empty()
            },
        )
        .map_err(os_status)?;
    } else {
        return Err(DENIED);
    }

    Ok(())
}
pub(super) fn set_basic(file: &File, times: [u64; 4], attrs: u32) -> IoResult<()> {
    let [_, accessed, modified, _] = times;
    let times = fs::Timestamps {
        last_access: unix_time(accessed)?,
        last_modification: unix_time(modified)?,
    };
    fs::futimens(file, &times).map_err(os_status)?;
    if attrs != 0 {
        let meta = file.metadata().map_err(status)?;
        let mut mode = meta.mode() & 0o777;
        if attrs & 1 != 0 {
            mode &= !0o222;
        } else {
            mode |= 0o200;
        }
        fs::fchmod(file, Mode::from_bits_truncate(mode)).map_err(os_status)?;
    }

    Ok(())
}
pub(super) fn rename(root: &Root, handle: &Handle, path: &str, replace: bool) -> IoResult<()> {
    let (source_parent, source_name) = parent(&root.file, &handle.path)?;
    let (target_parent, target_name) = parent(&root.file, path)?;
    let existing =
        fs::statat(&source_parent, source_name, AtFlags::SYMLINK_NOFOLLOW).map_err(os_status)?;
    let metadata = handle.file.metadata().map_err(status)?;
    if existing.st_ino != metadata.ino() || existing.st_dev != metadata.dev() {
        return Err(DENIED);
    }
    fs::renameat_with(
        source_parent,
        source_name,
        target_parent,
        target_name,
        if replace {
            RenameFlags::empty()
        } else {
            RenameFlags::NOREPLACE
        },
    )
    .map_err(os_status)?;

    Ok(())
}

pub(super) struct Enumeration(ReadDir);
impl Enumeration {
    pub(super) fn new(file: &File) -> IoResult<Self> {
        std::fs::read_dir(format!("/proc/self/fd/{}", file.as_raw_fd()))
            .map(Self)
            .map_err(status)
    }
    pub(super) fn next(
        &mut self,
        _file: &File,
        pattern: &str,
    ) -> IoResult<Option<(String, FileInfo)>> {
        for entry in &mut self.0 {
            let entry = entry.map_err(status)?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !matches_name(pattern, &name) {
                continue;
            }
            let meta = std::fs::symlink_metadata(entry.path()).map_err(status)?;
            if !meta.is_file() && !meta.is_dir() {
                continue;
            }

            return Ok(Some((name, info(&meta))));
        }
        Ok(None)
    }
}

pub(super) fn volume(root: &File) -> IoResult<Volume> {
    let stat = fs::fstatvfs(root).map_err(os_status)?;
    Ok(Volume {
        total: stat.f_blocks,
        available: stat.f_bavail,
        free: stat.f_bfree,
        sectors: 1,
        bytes: stat.f_frsize as u32,
    })
}

impl Access {
    fn file_flags(self) -> OFlags {
        let mut flags = match (self.any(Self::READ_DATA), self.any(Self::WRITE)) {
            (true, true) => OFlags::RDWR,
            (false, true) => OFlags::WRONLY,
            (_, false) => OFlags::RDONLY,
        };
        flags.set(OFlags::APPEND, self.append_only());
        flags
    }

    // MS-FSA 2.1.5.1.2 only compares sharing modes for opens that
    // request data, execute, append or delete access on the same file.
    fn share_mask(self) -> u32 {
        u32::from(self.any(Self::READ_DATA | Self::EXECUTE))
            | (u32::from(self.any(Self::WRITE)) << 1)
            | (u32::from(self.any(Self::DELETE)) << 2)
    }
}

impl Worker {
    pub(super) fn open_entry(
        &self,
        root: &Root,
        request: &DriveRequest,
        params: &OpenEntry<'_>,
    ) -> IoResult<File> {
        let flags = params.open_flags(&root.file)?;
        let file = open(&root.file, params.path, flags | OFlags::NONBLOCK)?;
        let meta = entry_metadata(&file)?;
        if params.options & 0x40 != 0 && meta.is_dir() {
            return Err(0xc00000ba);
        }
        self.check_sharing(request.device_id, &meta, params)?;
        if matches!(params.disposition, 0 | 4 | 5) {
            file.set_len(0).map_err(status)?;
        }
        Ok(file)
    }

    fn check_sharing(&self, device: u32, meta: &Metadata, params: &OpenEntry<'_>) -> IoResult<()> {
        let requested = params.access.share_mask();
        if requested == 0 {
            return Ok(());
        }
        for handle in self.handles.values().filter(|h| h.device == device) {
            let existing = handle.access.share_mask();
            if existing == 0
                || (requested & !handle.sharing == 0 && existing & !params.sharing == 0)
            {
                continue;
            }
            let other = handle.file.metadata().map_err(status)?;
            if other.ino() == meta.ino() && other.dev() == meta.dev() {
                return Err(0xc0000043);
            }
        }
        Ok(())
    }
}

fn entry_metadata(file: &File) -> IoResult<Metadata> {
    let meta = file.metadata().map_err(status)?;
    if !meta.is_file() && !meta.is_dir() {
        return Err(DENIED);
    }
    Ok(meta)
}

impl OpenEntry<'_> {
    fn open_flags(&self, root: &File) -> IoResult<OFlags> {
        // Inspect an existing entry without opening it for I/O. Verify the
        // actual open handle again before checking sharing or truncating.
        let exists = match open(root, self.path, OFlags::PATH) {
            Ok(file) => {
                entry_metadata(&file)?;
                true
            }
            Err(NOT_FOUND | 0xc0000034 | 0xc000003a) => false,
            Err(error) => return Err(error),
        };
        if self.options & 1 != 0 {
            match (self.disposition, exists) {
                (2 | 3, false) => {
                    let (parent, name) = parent(root, self.path)?;
                    fs::mkdirat(parent, name, Mode::from_bits_truncate(0o700))
                        .map_err(os_status)?;
                }
                (2, true) => return Err(0xc0000035),
                _ => {}
            }
            return Ok(OFlags::RDONLY | OFlags::DIRECTORY);
        }
        let create = match self.disposition {
            0 | 3 | 5 => OFlags::CREATE,
            2 => OFlags::CREATE | OFlags::EXCL,
            _ => OFlags::empty(),
        };
        Ok(self.access.file_flags() | create)
    }
}
fn open(root: &File, path: &str, flags: OFlags) -> IoResult<File> {
    fs::openat2(
        root,
        path,
        flags | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        if flags.contains(OFlags::CREATE) {
            Mode::from_bits_truncate(0o600)
        } else {
            Mode::empty()
        },
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
    )
    .map(File::from)
    .map_err(os_status)
}
fn parent<'a>(root: &File, path: &'a str) -> IoResult<(File, &'a str)> {
    if path == "." {
        return Err(DENIED);
    }
    let (directory, name) = path.rsplit_once('/').unwrap_or((".", path));
    Ok((
        open(root, directory, OFlags::RDONLY | OFlags::DIRECTORY)?,
        name,
    ))
}
fn filetime(seconds: i64, nanos: i64) -> u64 {
    (i128::from(seconds) + 11_644_473_600)
        .saturating_mul(10_000_000)
        .saturating_add(i128::from(nanos) / 100)
        .clamp(0, i128::from(u64::MAX)) as u64
}
fn unix_time(value: u64) -> IoResult<rustix::fs::Timespec> {
    if value == 0 || value == u64::MAX {
        return Ok(rustix::fs::Timespec {
            tv_sec: 0,
            tv_nsec: fs::UTIME_OMIT,
        });
    }
    let seconds = (value / 10_000_000) as i64 - 11_644_473_600;
    Ok(rustix::fs::Timespec {
        tv_sec: seconds,
        tv_nsec: ((value % 10_000_000) * 100) as _,
    })
}

pub(super) fn metadata(file: &File) -> IoResult<FileInfo> {
    Ok(info(&file.metadata().map_err(status)?))
}
fn info(meta: &Metadata) -> FileInfo {
    FileInfo {
        attributes: (if meta.is_dir() { 0x10 } else { 0x20 }) | u32::from(meta.mode() & 0o200 == 0),
        times: [
            filetime(meta.ctime(), meta.ctime_nsec()),
            filetime(meta.atime(), meta.atime_nsec()),
            filetime(meta.mtime(), meta.mtime_nsec()),
            filetime(meta.ctime(), meta.ctime_nsec()),
        ],
        size: meta.len(),
        allocated: meta.blocks() * 512,
        links: meta.nlink() as u32,
    }
}
fn os_status(error: rustix::io::Errno) -> u32 {
    status(io::Error::from_raw_os_error(error.raw_os_error()))
}
pub(super) fn status(error: io::Error) -> u32 {
    match error.raw_os_error() {
        Some(libc::ENOENT) => NOT_FOUND,
        Some(libc::EEXIST) => 0xc0000035,
        Some(libc::ENOTEMPTY) => 0xc0000101,
        Some(libc::ENOSPC) => 0xc000007f,
        Some(libc::ENOTDIR) => 0xc0000103,
        Some(libc::EISDIR) => 0xc00000ba,
        Some(libc::EBADF) => 0xc0000008,
        _ => DENIED,
    }
}

fn ofd(file: &File, range: DriveRange, kind: i32, cmd: i32) -> IoResult<i16> {
    // SAFETY: flock is a plain integer record. Zero all ABI-specific padding.
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = kind as i16;
    lock.l_whence = libc::SEEK_SET as i16;
    lock.l_start = range.offset as libc::off_t;
    lock.l_len = range.length as libc::off_t;
    // SAFETY: cmd is F_OFD_GETLK or F_OFD_SETLK, both take a live flock pointer.
    if unsafe { libc::fcntl(file.as_raw_fd(), cmd, &mut lock) } == -1 {
        let error = io::Error::last_os_error();
        return Err(match error.raw_os_error() {
            Some(libc::EACCES | libc::EAGAIN) => locks::BUSY,
            Some(libc::EINVAL | libc::EOPNOTSUPP) => NOT_SUPPORTED,
            _ => status(error),
        });
    }
    Ok(lock.l_type)
}

// Linux coalesces locks on the same open file description. Only change the
// parts of a request that are not already covered by another lock on this open.
fn uncovered(range: DriveRange, others: impl Iterator<Item = DriveRange>) -> Vec<DriveRange> {
    let end = range.offset + range.length;
    let mut cursor = range.offset;
    let mut covered: Vec<_> = others
        .filter(|r| r.length != 0 && r.offset < end && range.offset < r.offset + r.length)
        .map(|r| (r.offset, r.offset + r.length))
        .collect();
    covered.sort_unstable();
    let mut gaps = Vec::new();
    for (start, stop) in covered.into_iter().chain([(end, end)]) {
        if cursor < start {
            gaps.push(DriveRange {
                offset: cursor,
                length: start - cursor,
            });
        }
        cursor = cursor.max(stop);
    }
    gaps
}

pub(super) fn acquire_lock(h: &Handle, range: DriveRange, exclusive: bool) -> IoResult<()> {
    if range.length == 0 {
        return Ok(());
    }
    // F_OFD_SETLK requires the corresponding open mode even when the
    // actual shared lock will only be installed on a later downgrade.
    if exclusive {
        h.require(Access::WRITE)?;
        return lock(&h.file, range, Some(true));
    }
    h.require(Access::READ_DATA)?;
    let gaps = uncovered(range, h.locks.iter().map(|&(r, _)| r));
    for (i, &gap) in gaps.iter().enumerate() {
        if let Err(error) = lock(&h.file, gap, Some(false)) {
            for &prior in &gaps[..i] {
                lock(&h.file, prior, None)?;
            }
            return Err(error);
        }
    }
    Ok(())
}

pub(super) fn release_lock(h: &Handle, index: usize) -> IoResult<()> {
    let (range, exclusive) = h.locks[index];
    let remaining = h.locks[..index].iter().chain(&h.locks[index + 1..]);
    let gaps = uncovered(range, remaining.map(|&(r, _)| r));
    if exclusive && gaps.as_slice() != [range] {
        // Downgrade before unlocking gaps so another writer cannot acquire
        // the bytes that still have a shared lock.
        lock(&h.file, range, Some(false))?;
    }
    for gap in gaps {
        lock(&h.file, gap, None)?;
    }
    Ok(())
}

fn lock(file: &File, range: DriveRange, exclusive: Option<bool>) -> IoResult<()> {
    // A zero lock has no I/O effect. POSIX length zero would lock the rest of the file.
    if range.length == 0 {
        return Ok(());
    }
    let kind = match exclusive {
        Some(true) => libc::F_WRLCK,
        Some(false) => libc::F_RDLCK,
        None => libc::F_UNLCK,
    };
    ofd(file, range, kind, libc::F_OFD_SETLK).map(drop)
}

pub(super) fn check_lock(file: &File, range: DriveRange, write: bool) -> IoResult<()> {
    let kind = if write { libc::F_WRLCK } else { libc::F_RDLCK };
    match ofd(file, range, kind, libc::F_OFD_GETLK)? as i32 {
        libc::F_UNLCK => Ok(()),
        _ => Err(locks::CONFLICT),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn symlinks_cannot_escape_an_explicit_share() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret"), b"not shared").unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("link")).unwrap();
        let fd = File::open(root.path()).unwrap();
        assert!(open(&fd, "link/secret", OFlags::RDONLY).is_err());
        assert!(open(&fd, "../secret", OFlags::RDONLY).is_err());
    }
}
