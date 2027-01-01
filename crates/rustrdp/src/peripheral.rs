//! Non-filesystem devices sharing the RDPDR channel with drive redirection.
use crate::{DriveCompletion, DriveRequest};

/// Opt-in non-filesystem devices. Each queue or port has its own ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Peripheral {
    /// The device data is an encoded RDPDR_PRINTER_ANNOUNCE packet.
    Printer(Vec<u8>),
    /// Additional printer queue announced on a distinct DOS port.
    PrinterQueue {
        /// Remote name, from PRN2 to PRN9999.
        port: String,
        /// Encoded RDPDR_PRINTER_ANNOUNCE packet.
        data: Vec<u8>,
    },
    /// Server-visible parallel port name. The local binding is kept by the host.
    Parallel(String),
    /// Remote DOS name. The local port path stays with the host.
    Serial(String),
    /// Expose the host smart-card resource manager.
    SmartCard,
}

impl Peripheral {
    /// Preserve the low range for dynamically added drives.
    pub fn id(&self) -> u32 {
        let number = self
            .name()
            .get(3..)
            .and_then(|n| n.parse::<u16>().ok())
            .unwrap_or(1);
        crate::drive::PERIPHERAL_ID | (u32::from(number.saturating_sub(1)) << 8) | self.kind()
    }

    /// Whether this endpoint is a print queue, including the first printer.
    pub fn is_printer(&self) -> bool {
        matches!(self, Self::Printer(_) | Self::PrinterQueue { .. })
    }
    pub(crate) fn printer_flags(&self) -> u32 {
        self.data()
            .first_chunk()
            .copied()
            .map(u32::from_le_bytes)
            .unwrap_or(0)
    }

    /// True for I/O directed at an announced peripheral instead of a drive.
    pub const fn owns(id: u32) -> bool {
        id >= crate::drive::PERIPHERAL_ID
    }

    pub(crate) const fn kind(&self) -> u32 {
        match self {
            Self::Printer(_) | Self::PrinterQueue { .. } => 4,
            Self::Parallel(_) => 2,
            Self::Serial(_) => 1,
            Self::SmartCard => 32,
        }
    }

    pub(crate) const fn capability(&self) -> u16 {
        match self {
            Self::Printer(_) | Self::PrinterQueue { .. } => 2,
            Self::Serial(_) | Self::Parallel(_) => 3,
            Self::SmartCard => 5,
        }
    }

    pub(crate) fn name(&self) -> &str {
        match self {
            Self::Printer(_) => "PRN1",
            Self::Serial(name) | Self::Parallel(name) | Self::PrinterQueue { port: name, .. } => {
                name
            }
            Self::SmartCard => "SCARD",
        }
    }

    pub(crate) fn data(&self) -> &[u8] {
        match self {
            Self::Printer(bytes) | Self::PrinterQueue { data: bytes, .. } => bytes,
            _ => &[],
        }
    }

    pub(crate) fn valid(&self) -> bool {
        fn number(name: &str, prefix: &str, first: u16) -> bool {
            name.strip_prefix(prefix).is_some_and(|n| {
                n.len() <= 4
                    && n.bytes().all(|b| b.is_ascii_digit())
                    && !n.starts_with('0')
                    && n.parse::<u16>().is_ok_and(|value| value >= first)
            })
        }
        match self {
            Self::Printer(bytes) => (24..=65536).contains(&bytes.len()),
            Self::Serial(name) => number(name, "COM", 1),
            Self::Parallel(name) => number(name, "LPT", 1),
            Self::PrinterQueue { data, port } => {
                number(port, "PRN", 2) && (24..=65536).contains(&data.len())
            }
            Self::SmartCard => true,
        }
    }
}

impl Peripheral {
    /// MS-RDPEPC default printer using a server-side driver and Unicode names.
    pub fn printer(driver: &str, name: &str) -> crate::Result<Self> {
        Self::printer_queue(1, driver, name, true, false)
    }

    /// Announce a queue. XPS must only be requested when the host can handle
    /// XPS jobs and the MS-RDPEXPS print ticket channel.
    pub fn printer_queue(
        number: u16,
        driver: &str,
        name: &str,
        default: bool,
        xps: bool,
    ) -> crate::Result<Self> {
        if !(1..=9999).contains(&number) {
            return Err(crate::Error::Invalid("printer port"));
        }
        let flags = (2 * u32::from(default)) | (0x10 * u32::from(xps));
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
        let mut bytes: Vec<u8> = [flags, 0, 0, driver.len() as u32, name.len() as u32, 0]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        bytes.extend(driver);
        bytes.extend(name);
        Ok(if number == 1 {
            Self::Printer(bytes)
        } else {
            Self::PrinterQueue {
                port: format!("PRN{number}"),
                data: bytes,
            }
        })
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

    /// MS-RDPEPC 2.2.2.10–12. Close carries four reserved bytes.
    pub fn print_reply(&self, status: u32, value: u32) -> DriveCompletion {
        let mut data = if self.major == 2 { 0 } else { value }
            .to_le_bytes()
            .to_vec();
        if self.major == 4 {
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

#[cfg(test)]
mod printer_tests {
    use super::*;
    #[test]
    fn only_a_printer_write_response_has_trailing_padding() {
        for (major, value, expected) in [
            (0, 7, &[7, 0, 0, 0][..]),
            (2, 7, &[0, 0, 0, 0]),
            (4, 9, &[9, 0, 0, 0, 0]),
        ] {
            let request = DriveRequest {
                generation: 1,
                device_id: 2,
                file_id: 0,
                completion_id: 3,
                major,
                minor: 0,
                data: Vec::new(),
            };
            assert_eq!(request.print_reply(0, value).data, expected);
        }
    }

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
