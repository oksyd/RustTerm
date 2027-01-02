//! Keep exact ranges per open handle. Native locks also cover aliases and other
//! sessions. Backing filesystems may enforce locks only against other locks.
use super::*;

pub(super) const BUSY: u32 = 0xc0000055;
pub(super) const CONFLICT: u32 = 0xc0000054;
const NOT_LOCKED: u32 = 0xc000007e;

fn overlaps(a: DriveRange, b: DriveRange) -> bool {
    a.length != 0
        && b.length != 0
        && a.offset < b.offset + b.length
        && b.offset < a.offset + a.length
}

pub(super) fn apply(
    handles: &mut HashMap<u32, Handle>,
    request: &DriveRequest,
    lock: &DriveLock,
) -> IoResult<()> {
    let h = handles
        .get_mut(&request.file_id)
        .filter(|h| h.device == request.device_id)
        .ok_or(0xc0000008u32)?;
    // MS-FSA 2.1.5.8 and 2.1.5.9 reject both operations on directories.
    if h.file.metadata().map_err(status)?.is_dir() {
        return Err(INVALID);
    }
    h.require(Access::READ_DATA | Access::WRITE_DATA)?;
    match lock {
        DriveLock::Acquire {
            exclusive, ranges, ..
        } => acquire(h, ranges, *exclusive),
        DriveLock::Release(ranges) => release(h, ranges),
    }
}

fn validate_ranges(h: &Handle, ranges: &[DriveRange], exclusive: bool) -> IoResult<()> {
    if h.locks.len() + ranges.len() > 1024 {
        return Err(0xc000009a);
    }
    // MS-FSA 2.1.4.10 allows shared locks over locks held by this open.
    if exclusive {
        for (i, &range) in ranges.iter().enumerate() {
            if ranges[..i].iter().any(|&r| overlaps(r, range)) {
                return Err(INVALID);
            }
            if h.locks.iter().any(|&(r, _)| overlaps(r, range)) {
                return Err(BUSY);
            }
        }
    }
    Ok(())
}

fn acquire(h: &mut Handle, ranges: &[DriveRange], exclusive: bool) -> IoResult<()> {
    validate_ranges(h, ranges, exclusive)?;
    let start = h.locks.len();
    for &range in ranges {
        if let Err(error) = platform::acquire_lock(h, range, exclusive) {
            for index in (start..h.locks.len()).rev() {
                release_one(h, index)?;
            }
            return Err(error);
        }
        h.locks.push((range, exclusive));
    }
    Ok(())
}

fn release(h: &mut Handle, ranges: &[DriveRange]) -> IoResult<()> {
    // Validate the entire batch before unlocking. An exclusive lock must
    // precede any shared lock covering the same bytes (MS-FSA 2.1.5.9).
    let mut remaining = h.locks.clone();
    let mut indices = Vec::with_capacity(ranges.len());
    for range in ranges {
        let index = remaining
            .iter()
            .position(|(r, _)| r == range)
            .ok_or(NOT_LOCKED)?;
        remaining.remove(index);
        indices.push(index);
    }
    for index in indices {
        release_one(h, index)?;
    }
    Ok(())
}

fn release_one(h: &mut Handle, index: usize) -> IoResult<()> {
    platform::release_lock(h, index)?;
    h.locks.remove(index);
    Ok(())
}

impl Worker {
    pub(super) fn check_io(
        &self,
        h: &Handle,
        offset: u64,
        length: usize,
        write: bool,
    ) -> IoResult<()> {
        let range = DriveRange {
            offset,
            length: length as u64,
        };
        if offset > i64::MAX as u64 - range.length {
            return Err(INVALID);
        }
        if length == 0 {
            return Ok(());
        }
        if write
            && h.locks
                .iter()
                .any(|&(r, exclusive)| !exclusive && overlaps(r, range))
        {
            return Err(CONFLICT);
        }
        #[cfg(target_os = "linux")]
        platform::check_lock(&h.file, range, write)?;
        #[cfg(windows)]
        self.check_other_handles(h, range, write)?;
        Ok(())
    }

    #[cfg(windows)]
    fn check_other_handles(
        &self,
        current: &Handle,
        range: DriveRange,
        write: bool,
    ) -> IoResult<()> {
        // Resolve identities only for potentially conflicting locks. Names can
        // change or be reused while the original handles are still open.
        let mut id = None;
        for other in self.handles.values() {
            if std::ptr::eq(current, other)
                || !other
                    .locks
                    .iter()
                    .any(|&(r, exclusive)| (exclusive || write) && overlaps(r, range))
            {
                continue;
            }
            let current_id = match id {
                Some(value) => value,
                None => *id.insert(platform::file_id(&current.file)?),
            };
            if platform::file_id(&other.file)? == current_id {
                return Err(CONFLICT);
            }
        }
        Ok(())
    }
}
