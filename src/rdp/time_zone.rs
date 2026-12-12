//! Snapshot the local clock rules once per connection. No location or tzfile path
//! is sent to the peer.
use rustrdp::ClientTimeZone;
#[cfg(any(windows, target_os = "linux"))]
use rustrdp::{DaylightSaving, TimeChange};

pub(super) fn local() -> Option<ClientTimeZone> {
    #[cfg(windows)]
    if let Some(zone) = windows_zone() {
        return Some(zone);
    }
    #[cfg(target_os = "linux")]
    if let Ok(zone) = jiff::tz::TimeZone::try_system() {
        return linux::snapshot(&zone, jiff::Timestamp::now());
    }
    fixed(chrono::Local::now().offset().local_minus_utc())
}

fn fixed(seconds_east: i32) -> Option<ClientTimeZone> {
    let offset = chrono::FixedOffset::east_opt(seconds_east)?;
    ClientTimeZone::new(-seconds_east / 60, &format!("UTC{offset}"), None).ok()
}

#[cfg(windows)]
fn windows_zone() -> Option<ClientTimeZone> {
    use windows_sys::Win32::{
        Foundation::SYSTEMTIME,
        System::Time::{GetTimeZoneInformation, TIME_ZONE_ID_INVALID, TIME_ZONE_INFORMATION},
    };
    fn name(units: &[u16]) -> Option<String> {
        String::from_utf16(units.split(|&u| u == 0).next()?).ok()
    }
    fn rule(t: SYSTEMTIME) -> Option<TimeChange> {
        if t.wYear != 0 || t.wMilliseconds != 0 {
            return None;
        }
        TimeChange::new(
            t.wMonth,
            t.wDayOfWeek,
            t.wDay,
            t.wHour,
            t.wMinute,
            t.wSecond,
        )
        .ok()
    }
    let mut zone = TIME_ZONE_INFORMATION::default();
    // SAFETY: the local variable is writable for the full synchronous call.
    let state = unsafe { GetTimeZoneInformation(&mut zone) };
    if state == TIME_ZONE_ID_INVALID {
        return None;
    }
    let mut bias = zone.Bias;
    let daylight = if state == 0 {
        None // TIME_ZONE_ID_UNKNOWN includes users who disabled DST.
    } else {
        bias = bias.checked_add(zone.StandardBias)?;
        Some(DaylightSaving {
            name: name(&zone.DaylightName)?,
            bias: zone.DaylightBias.checked_sub(zone.StandardBias)?,
            standard_start: rule(zone.StandardDate)?,
            daylight_start: rule(zone.DaylightDate)?,
        })
    };
    ClientTimeZone::new(bias, &name(&zone.StandardName)?, daylight).ok()
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use jiff::{
        Timestamp,
        civil::{Date, DateTime},
        tz::{Offset, TimeZone},
    };

    pub(super) fn snapshot(zone: &TimeZone, now: Timestamp) -> Option<ClientTimeZone> {
        let current = zone.to_offset(now).seconds();
        yearly_rules(zone, zone.to_datetime(now).year()).or_else(|| fixed(current))
    }

    fn yearly_rules(zone: &TimeZone, year: i16) -> Option<ClientTimeZone> {
        let january = Date::new(year, 1, 1).ok()?.at(0, 0, 0, 0);
        let start = Offset::UTC.to_timestamp(january).ok()?.as_second() - 86400;
        let mut standard = None;
        let mut daylight = None;
        // A TS_TIME_ZONE_INFORMATION can describe exactly one pair of changes.
        // Use the current offset for irregular years and political offset changes.
        for next in zone.following(Timestamp::new(start, 0).ok()?) {
            let instant = next.timestamp();
            let before = zone.to_offset_info(Timestamp::new(instant.as_second() - 1, 0).ok()?);
            let local = before.offset().to_datetime(instant);
            if local.year() > year {
                break;
            }
            if local.year() < year || before.offset() == next.offset() {
                continue;
            }
            if before.dst() == next.dst() {
                return None;
            }
            let slot = if next.dst().is_dst() {
                &mut daylight
            } else {
                &mut standard
            };
            if slot.is_some() {
                return None;
            }
            *slot = Some((
                rule(local)?,
                next.offset().seconds(),
                next.abbreviation().to_owned(),
            ));
        }
        let (standard_start, winter, name) = standard?;
        let (daylight_start, summer, dst_name) = daylight?;
        ClientTimeZone::new(
            -winter / 60,
            &name,
            Some(DaylightSaving {
                name: dst_name,
                bias: (winter - summer) / 60,
                standard_start,
                daylight_start,
            }),
        )
        .ok()
    }

    fn rule(local: DateTime) -> Option<TimeChange> {
        let occurrence = if local.day() + 7 > local.days_in_month() {
            5
        } else {
            (local.day() - 1) / 7 + 1
        };
        TimeChange::new(
            local.month() as u16,
            local.weekday().to_sunday_zero_offset() as u16,
            occurrence as u16,
            local.hour() as u16,
            local.minute() as u16,
            local.second() as u16,
        )
        .ok()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn client_uses_the_pre_transition_clock_in_both_hemispheres() {
            let now = "2026-06-01T00:00:00Z".parse().unwrap();
            for (rules, bias, delta, start, end) in [
                (
                    "EST5EDT,M3.2.0/2,M11.1.0/2",
                    300i32,
                    -60i32,
                    [3, 2, 2],
                    [11, 1, 2],
                ),
                (
                    "LHST-10:30LHDT-11,M10.1.0/2,M4.1.0/2",
                    -630,
                    -30,
                    [10, 1, 2],
                    [4, 1, 2],
                ),
                (
                    "CET-1CEST,M3.5.0/2,M10.5.0/3",
                    -60,
                    -60,
                    [3, 5, 2],
                    [10, 5, 3],
                ),
            ] {
                let zone = snapshot(&TimeZone::posix(rules).unwrap(), now).unwrap();
                let data = zone.as_bytes();
                assert_eq!(&data[..4], &bias.to_le_bytes());
                assert_eq!(&data[168..], &delta.to_le_bytes());
                assert_eq!([data[154], data[158], data[160]], start);
                assert_eq!([data[70], data[74], data[76]], end);
            }
            let china = snapshot(&TimeZone::posix("CST-8").unwrap(), now).unwrap();
            assert_eq!(&china.as_bytes()[..4], &(-480i32).to_le_bytes());
            assert_eq!(&china.as_bytes()[68..], &[0; 104]);
        }
    }
}
