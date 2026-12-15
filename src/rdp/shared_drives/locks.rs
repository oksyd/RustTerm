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
    if h.desired & 3 == 0 || !h.file.metadata().map_err(status)?.is_file() {
        return Err(DENIED);
    }
    match lock {
        DriveLock::Acquire {
            exclusive, ranges, ..
        } => {
            if h.locks.len() + ranges.len() > 1024 {
                return Err(0xc000009a);
            }
            for (i, &range) in ranges.iter().enumerate() {
                if ranges[..i]
                    .iter()
                    .any(|&r| r == range || overlaps(r, range))
                {
                    return Err(INVALID);
                }
                if h.locks
                    .iter()
                    .any(|&(r, _)| r == range || overlaps(r, range))
                {
                    return Err(BUSY);
                }
            }
            for (i, &range) in ranges.iter().enumerate() {
                if let Err(error) = platform::lock(&h.file, range, Some(*exclusive)) {
                    for &r in &ranges[..i] {
                        platform::lock(&h.file, r, None)?;
                    }
                    return Err(error);
                }
            }
            h.locks.extend(ranges.iter().map(|&r| (r, *exclusive)));
        }
        DriveLock::Release(ranges) => {
            for (i, &r) in ranges.iter().enumerate() {
                if ranges[..i].contains(&r) || !h.locks.iter().any(|&(held, _)| held == r) {
                    return Err(NOT_LOCKED);
                }
            }
            for &r in ranges {
                platform::lock(&h.file, r, None)?;
                h.locks.retain(|&(held, _)| held != r);
            }
        }
    }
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
        if length == 0 {
            return Ok(());
        }
        let range = DriveRange {
            offset,
            length: length as u64,
        };
        if offset > i64::MAX as u64 - range.length {
            return Err(INVALID);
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
