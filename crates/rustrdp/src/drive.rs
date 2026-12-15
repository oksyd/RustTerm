//! Device I/O envelopes. File-system access and permissions belong to the caller.

/// An MS-RDPEFS request for one explicitly announced device. Payload is bounded
/// by the configured virtual-channel limit and includes only the IRP body.
#[derive(Debug, PartialEq, Eq)]
pub struct DriveRequest {
    /// Device-negotiation epoch; return unchanged in the completion.
    pub generation: u64,
    /// Stable device ID. Initial drives are numbered from one in configuration order.
    pub device_id: u32,
    /// Caller-issued handle returned by a successful create request.
    pub file_id: u32,
    /// Server-issued identity, unique while the request is pending.
    pub completion_id: u32,
    /// Windows IRP major function code.
    pub major: u32,
    /// Windows IRP minor function code.
    pub minor: u32,
    /// Bounded request or response body without the device I/O envelope.
    pub data: Vec<u8>,
}

/// An MS-RDPEFS completion. `status` is an NTSTATUS; `data` is the response body
/// prescribed for the original major/minor function, including error padding.
#[derive(Debug, PartialEq, Eq)]
pub struct DriveCompletion {
    /// Device-negotiation epoch; return unchanged in the completion.
    pub generation: u64,
    /// Stable device ID. Initial drives are numbered from one in configuration order.
    pub device_id: u32,
    /// Server-issued identity, unique while the request is pending.
    pub completion_id: u32,
    /// Windows NTSTATUS describing the operation result.
    pub status: u32,
    /// Bounded request or response body without the device I/O envelope.
    pub data: Vec<u8>,
}

/// Maximum number of simultaneously redirected drives in a session.
pub const MAX_DRIVES: usize = 16;

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 7
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

/// Current client drive set. A new generation invalidates prior open file handles.
#[derive(Debug, PartialEq, Eq)]
pub struct DriveList {
    /// Device negotiation epoch.
    pub generation: u64,
    /// Both peers negotiated adding and removing drives during this session.
    pub hotplug: bool,
    /// Active IDs, in their original announcement order.
    pub devices: Vec<u32>,
}

/// The upper half of the device ID space is reserved for non-filesystem devices.
pub(crate) const PERIPHERAL_ID: u32 = 0x8000_0000;

/// A byte range in an MS-RDPEFS lock request. Zero length never means to EOF.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DriveRange {
    /// Starting byte position.
    pub offset: u64,
    /// Number of bytes affected.
    pub length: u64,
}

/// Validated MS-RDPEFS 2.2.3.3.12 request.
#[derive(Debug, PartialEq, Eq)]
pub enum DriveLock {
    /// Acquire shared or exclusive locks on one file handle.
    Acquire {
        /// Deny reads in addition to writes by other handles.
        exclusive: bool,
        /// Queue the request if the ranges are busy.
        wait: bool,
        /// One or more ranges in wire order.
        ranges: Vec<DriveRange>,
    },
    /// Release the specified previously acquired ranges.
    Release(Vec<DriveRange>),
}

impl DriveRequest {
    /// Decode a lock IRP without interpreting padding as flags or file offsets.
    pub fn lock_request(&self) -> crate::Result<DriveLock> {
        let invalid = || crate::Error::Invalid("drive lock IRP");
        let mut r = crate::wire::Reader::new(&self.data);
        let op = r.u32_le()?;
        let wait = r.u32_le()? & 1 != 0;
        let count = r.u32_le()? as usize;
        r.skip(20)?;
        if self.major != 17
            || !(2..=5).contains(&op)
            || !(1..=256).contains(&count)
            || r.remaining_len() != count * 16
        {
            return Err(invalid());
        }
        let mut ranges = Vec::with_capacity(count);
        let mut number = || -> crate::Result<u64> {
            Ok(u64::from_le_bytes(
                r.take(8)?.try_into().map_err(|_| invalid())?,
            ))
        };
        for _ in 0..count {
            let length = number()?;
            let offset = number()?;
            if offset
                .checked_add(length)
                .is_none_or(|end| end > i64::MAX as u64)
            {
                return Err(invalid());
            }
            ranges.push(DriveRange { offset, length });
        }
        if op <= 3 {
            Ok(DriveLock::Acquire {
                exclusive: op == 3,
                wait,
                ranges,
            })
        } else {
            Ok(DriveLock::Release(ranges))
        }
    }
}
