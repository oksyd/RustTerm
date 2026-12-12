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

/// Opt-in non-filesystem devices. One of each type can share RDPDR with drives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Peripheral {
    /// The device data is an encoded RDPDR_PRINTER_ANNOUNCE packet.
    Printer(Vec<u8>),
    /// Remote DOS name. The local port path stays with the host.
    Serial(String),
    /// Expose the host smart-card resource manager.
    SmartCard,
}

impl Peripheral {
    /// Preserve the low range for dynamically added drives.
    pub const fn id(&self) -> u32 {
        0x8000_0000 | self.kind()
    }

    /// True for I/O directed at an announced peripheral instead of a drive.
    pub const fn owns(id: u32) -> bool {
        id >= 0x8000_0000
    }

    pub(crate) const fn kind(&self) -> u32 {
        match self {
            Self::Printer(_) => 4,
            Self::Serial(_) => 1,
            Self::SmartCard => 32,
        }
    }

    pub(crate) const fn capability(&self) -> u16 {
        match self {
            Self::Printer(_) => 2,
            Self::Serial(_) => 3,
            Self::SmartCard => 5,
        }
    }

    pub(crate) fn name(&self) -> &str {
        match self {
            Self::Printer(_) => "PRN1",
            Self::Serial(name) => name,
            Self::SmartCard => "SCARD",
        }
    }

    pub(crate) fn data(&self) -> &[u8] {
        match self {
            Self::Printer(bytes) => bytes,
            _ => &[],
        }
    }

    pub(crate) fn valid(&self) -> bool {
        match self {
            Self::Printer(bytes) => (24..=65536).contains(&bytes.len()),
            Self::Serial(name) => name.strip_prefix("COM").is_some_and(|n| {
                !n.is_empty()
                    && n.len() <= 4
                    && n.bytes().all(|b| b.is_ascii_digit())
                    && !n.starts_with('0')
            }),
            Self::SmartCard => true,
        }
    }
}

#[cfg(test)]
mod printer_tests {
    use super::*;
    #[test]
    fn default_printer_has_terminated_unicode_fields_and_no_cached_settings() {
        let Peripheral::Printer(packet) = Peripheral::printer("Test", "Local").unwrap() else {
            panic!()
        };
        assert_eq!(
            &packet[..24],
            &[
                2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 10, 0, 0, 0, 12, 0, 0, 0, 0, 0, 0, 0
            ]
        );
        assert_eq!(&packet[24..], b"T\0e\0s\0t\0\0\0L\0o\0c\0a\0l\0\0\0");
        assert!(Peripheral::printer("Test\0", "Local").is_err());
    }
}

impl Peripheral {
    /// MS-RDPEPC default printer using a server-side driver and Unicode names.
    pub fn printer(driver: &str, name: &str) -> crate::Result<Self> {
        fn field(text: &str) -> crate::Result<Vec<u8>> {
            if text.is_empty() || text.len() > 1024 || text.contains('\0') {
                return Err(crate::Error::Invalid("printer name"));
            }
            Ok(text
                .encode_utf16()
                .chain([0])
                .flat_map(u16::to_le_bytes)
                .collect())
        }
        let driver = field(driver)?;
        let name = field(name)?;
        let mut bytes: Vec<u8> = [2, 0, 0, driver.len() as u32, name.len() as u32, 0]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        bytes.extend(driver);
        bytes.extend(name);
        Ok(Self::Printer(bytes))
    }
}

/// MS-RDPEPC operations. A printer cannot open an arbitrary file.
#[derive(Debug, PartialEq, Eq)]
pub enum PrintRequest<'a> {
    /// Create a job for the default printer.
    Create,
    /// Write a chunk to the current spool file.
    Write(&'a [u8]),
    /// Commit a job.
    Close,
    /// Printer control has no output buffer.
    Control,
}

impl DriveRequest {
    /// Validate the IRP body before allocating a local job or performing I/O.
    pub fn print_request(&self) -> crate::Result<PrintRequest<'_>> {
        let invalid = crate::Error::Invalid("printer IRP");
        let mut reader = crate::wire::Reader::new(&self.data);
        let op = match self.major {
            0 if self.file_id == 0 => {
                reader.skip(28)?;
                if reader.u32_le()? != 0 {
                    return Err(invalid);
                }
                PrintRequest::Create
            }
            4 => {
                let length = reader.u32_le()? as usize;
                reader.skip(28)?;
                PrintRequest::Write(reader.take(length)?)
            }
            2 => {
                reader.skip(32)?;
                PrintRequest::Close
            }
            14 => {
                reader.skip(4)?;
                let n = reader.u32_le()? as usize;
                reader.skip(24 + n)?;
                PrintRequest::Control
            }
            _ => return Err(invalid),
        };
        reader.finish()?;
        Ok(op)
    }

    /// Complete a printer IRP, including the required create/write/close padding.
    pub fn print_reply(&self, status: u32, value: u32) -> DriveCompletion {
        let mut data = value.to_le_bytes().to_vec();
        if matches!(self.major, 0 | 2 | 4) {
            data.push(0);
        }
        DriveCompletion {
            generation: self.generation,
            device_id: self.device_id,
            completion_id: self.completion_id,
            status,
            data,
        }
    }
}
