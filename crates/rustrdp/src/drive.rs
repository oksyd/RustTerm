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

/// Keep only the response fields needed if a device disappears during I/O.
#[derive(Clone, Copy)]
pub(crate) struct FailureBody {
    value: [u8; 4],
    padded: bool,
}

impl FailureBody {
    pub(crate) fn new(device: u32, major: u32, minor: u32, data: &[u8]) -> Self {
        // MS-RDPEFS 2.2.3.4.7 and .9 require SET to echo the request length.
        let drive = device < PERIPHERAL_ID;
        let mut value = [0; 4];
        if drive
            && matches!(major, 6 | 11)
            && let Some(length) = data.get(4..8)
        {
            value.copy_from_slice(length);
        }
        // Peripheral::id stores the device type in the low byte. Ports use
        // DR_CREATE_RSP but printers omit Information (MS-RDPEPC 2.2.2.10).
        let padded = match (drive, major, minor) {
            (true, 0 | 2 | 17, _) | (_, 4, _) => true,
            (false, 0, _) => matches!(device & 0xff, 1 | 2),
            // MS-RDPEFS 2.2.3.4.10 permits a trailing pad. FreeRDP expects
            // it on an empty QUERY_DIRECTORY, outside the zero Length.
            (true, 12, 1) => true,
            _ => false,
        };
        Self { value, padded }
    }

    pub(crate) fn append(self, out: &mut Vec<u8>) {
        out.extend(self.value);
        if self.padded {
            out.push(0);
        }
    }
}

impl DriveRequest {
    /// Reject this I/O request after its redirected device became unavailable.
    pub fn device_not_connected(&self) -> DriveCompletion {
        self.complete(Err(0xc000009d))
    }

    /// Complete an IRP with its encoded success body or a failure NTSTATUS.
    /// The error body depends on the original request, including SET lengths.
    pub fn complete(&self, result: Result<Vec<u8>, u32>) -> DriveCompletion {
        let (status, data) = match result {
            Ok(data) => (0, data),
            Err(status) => {
                let mut data = Vec::with_capacity(5);
                FailureBody::new(self.device_id, self.major, self.minor, &self.data)
                    .append(&mut data);
                (status, data)
            }
        };
        DriveCompletion {
            generation: self.generation,
            device_id: self.device_id,
            completion_id: self.completion_id,
            status,
            data,
        }
    }
}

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
