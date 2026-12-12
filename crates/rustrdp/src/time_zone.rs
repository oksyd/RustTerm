//! Client-supplied zone rules (MS-RDPBCGR §2.2.1.11.1.1.1.1).
use crate::{Error, Result};

/// A recurring transition expressed in the local clock just before the change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeChange([u16; 8]);

impl TimeChange {
    /// Month is 1–12, Sunday is 0, and occurrence 5 is the last such weekday.
    pub fn new(
        month: u16,
        weekday: u16,
        occurrence: u16,
        hour: u16,
        minute: u16,
        second: u16,
    ) -> Result<Self> {
        if !(1..=12).contains(&month)
            || weekday > 6
            || !(1..=5).contains(&occurrence)
            || hour > 23
            || minute > 59
            || second > 59
        {
            return Err(Error::Invalid("time zone transition"));
        }
        Ok(Self([
            0, month, weekday, occurrence, hour, minute, second, 0,
        ]))
    }
}

/// A pair of yearly clock changes. Omit both for zones without daylight saving.
#[derive(Clone, Debug)]
pub struct DaylightSaving {
    /// Display name during daylight saving time.
    pub name: String,
    /// Minutes added to the standard UTC bias during daylight saving time.
    pub bias: i32,
    /// When standard time resumes.
    pub standard_start: TimeChange,
    /// When daylight saving time starts.
    pub daylight_start: TimeChange,
}

/// Validated TS_TIME_ZONE_INFORMATION. No host settings are read by the library.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientTimeZone(Box<[u8; 172]>);

impl ClientTimeZone {
    /// The bias is UTC minus standard local time in minutes, e.g. -480 for UTC+8.
    pub fn new(bias: i32, name: &str, daylight: Option<DaylightSaving>) -> Result<Self> {
        let mut bytes = Box::new([0; 172]);
        if bias.unsigned_abs() >= 1440 {
            return Err(Error::Invalid("time zone bias"));
        }
        bytes[..4].copy_from_slice(&bias.to_le_bytes());
        write_name(&mut bytes[4..68], name)?;
        if let Some(daylight) = daylight {
            if bias.saturating_add(daylight.bias).unsigned_abs() >= 1440
                || daylight.standard_start == daylight.daylight_start
            {
                return Err(Error::Invalid("daylight saving rule"));
            }
            write_units(&mut bytes[68..84], daylight.standard_start.0);
            write_name(&mut bytes[88..152], &daylight.name)?;
            write_units(&mut bytes[152..168], daylight.daylight_start.0);
            bytes[168..].copy_from_slice(&daylight.bias.to_le_bytes());
        }
        Ok(Self(bytes))
    }

    /// The complete 172-byte little-endian wire representation.
    pub fn as_bytes(&self) -> &[u8; 172] {
        &self.0
    }
}

fn write_name(dst: &mut [u8], name: &str) -> Result<()> {
    if name.encode_utf16().count() >= 32 || name.chars().any(char::is_control) {
        return Err(Error::Invalid("time zone name"));
    }
    write_units(dst, name.encode_utf16());
    Ok(())
}

fn write_units(dst: &mut [u8], units: impl IntoIterator<Item = u16>) {
    for (pair, unit) in dst.as_chunks_mut::<2>().0.iter_mut().zip(units) {
        *pair = unit.to_le_bytes();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_zone_has_no_dst_and_rejects_invalid_utc_offsets_names_and_transitions() {
        let zone = ClientTimeZone::new(-345, "UTC+05:45", None).unwrap();
        assert_eq!(&zone.as_bytes()[..4], &(-345i32).to_le_bytes());
        assert_eq!(&zone.as_bytes()[68..], &[0; 104]);
        assert!(ClientTimeZone::new(i32::MIN, "", None).is_err());
        assert!(ClientTimeZone::new(0, &"日".repeat(32), None).is_err());
        assert!(ClientTimeZone::new(0, "a\0b", None).is_err());
        assert!(TimeChange::new(3, 7, 1, 2, 0, 0).is_err());
        assert!(TimeChange::new(3, 0, 0, 2, 0, 0).is_err());
    }
}
