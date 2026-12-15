//! MS-RDPEL. The caller controls user consent, acquisition and cancellation.
use crate::{Error, Result, wire::Reader};

/// Location dynamic virtual channel.
pub const CHANNEL: &str = "Microsoft::Windows::RDS::Location";

/// Source reported by the OS. Unknown sources are not guessed.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Source {
    /// GeoIP.
    Ip = 0,
    /// Wireless access points.
    Wifi = 1,
    /// Cellular network.
    Cellular = 2,
    /// Global navigation satellite system.
    Satellite = 3,
}

/// Optional attributes for a version 2 fix. All four fields travel together.
#[derive(Clone, Copy, PartialEq)]
pub struct Details {
    /// Speed in metres per second.
    pub speed: f64,
    /// Bearing, clockwise from north, in degrees.
    pub heading: f64,
    /// Horizontal uncertainty in metres.
    pub accuracy: f64,
    /// Actual source of this fix.
    pub source: Source,
}

/// A single approved fix. Coordinates are not included in debug output.
#[derive(Clone, Copy, PartialEq)]
pub struct Position {
    /// Latitude in degrees (-90 through 90).
    pub latitude: f64,
    /// Longitude in degrees (-180 through 180).
    pub longitude: f64,
    /// Altitude in metres.
    pub altitude: i32,
    /// Optional information for servers supporting version 2.
    pub details: Option<Details>,
}

/// Per-channel negotiated version and the previous *encoded* fix.
#[derive(Default)]
pub struct Location {
    version: u32,
    previous: Option<Position>,
}
const V1: u32 = 0x10000;
const V2: u32 = 0x20000;
const MAX_INT: u32 = 0x1fff_ffff;
const MAX_FLOAT: u32 = 0x03ff_ffff;

fn encode(out: &mut Vec<u8>, magnitude: u32, negative: bool, exponent: Option<u8>) {
    let high = if exponent.is_some() { 2 } else { 5 };
    let n = (32 - magnitude.leading_zeros())
        .saturating_sub(high)
        .div_ceil(8);
    let start = out.len();
    out.extend_from_slice(&magnitude.to_be_bytes()[3 - n as usize..]);
    out[start] |=
        ((n as u8) << 6) | (u8::from(negative) << 5) | (exponent.unwrap_or_default() << 2);
}
fn decimal(out: &mut Vec<u8>, v: f64) -> Result<f64> {
    for exponent in (0u8..=7).rev() {
        let scale = 10f64.powi(i32::from(exponent));
        let num = (v * scale).round();
        if num.abs() <= f64::from(MAX_FLOAT) {
            let mut magnitude = num.abs() as u32;
            let mut exp = exponent;
            while exp > 0 && magnitude.is_multiple_of(10) {
                magnitude /= 10;
                exp -= 1;
            }
            encode(out, magnitude, num < 0., Some(exp));
            return Ok(num / scale);
        }
    }
    Err(Error::Invalid("location number"))
}
fn packet(kind: u16, payload: &[u8]) -> Vec<u8> {
    let mut result = kind.to_le_bytes().to_vec();
    result.extend(((6 + payload.len()) as u32).to_le_bytes());
    result.extend(payload);
    result
}
impl Position {
    fn validate(&self) -> Result<()> {
        if !(-90.0..=90.).contains(&self.latitude)
            || !(-180.0..=180.).contains(&self.longitude)
            || self.altitude.unsigned_abs() > MAX_INT
            || self.details.is_some_and(|d| {
                !(0.0..360.).contains(&d.heading)
                    || !(0.0..=f64::from(MAX_FLOAT)).contains(&d.speed)
                    || !(0.0..=f64::from(MAX_FLOAT)).contains(&d.accuracy)
            })
        {
            return Err(Error::Invalid("location fix"));
        }
        Ok(())
    }
    fn relative_to(self, old: &Self) -> bool {
        let same = match (self.details, old.details) {
            (Some(d), Some(prev)) => d.accuracy == prev.accuracy && d.source == prev.source,
            (None, None) => true,
            _ => false,
        };
        same && self.altitude.abs_diff(old.altitude) <= MAX_INT
    }
}
impl Location {
    /// Ignore out-of-sequence or malformed messages as specified in MS-RDPEL 3.1.5.1.
    /// Send the response only once host permission has been granted.
    pub fn ready(&mut self, bytes: &[u8]) -> Option<Vec<u8>> {
        let mut r = Reader::new(bytes);
        if self.version != 0 || r.u16_le().ok()? != 1 || r.u32_le().ok()? as usize != bytes.len() {
            return None;
        }
        let version = r.u32_le().ok()?;
        if !matches!(version, V1 | V2) || !matches!(r.remaining_len(), 0 | 4) {
            return None;
        }
        self.version = version;
        Some(packet(2, &version.to_le_bytes()))
    }

    /// Encode a base or a two/three-dimensional delta. Ignore unchanged fixes.
    pub fn update(&mut self, mut fix: Position) -> Result<Option<Vec<u8>>> {
        if self.version == 0 {
            return Err(Error::Invalid("location before server ready"));
        }
        if self.version == V1 {
            fix.details = None;
        }
        fix.validate()?;
        let old = self.previous.filter(|p| fix.relative_to(p));
        let mut data = Vec::with_capacity(25);
        let mut value = |current: f64, previous: Option<f64>| -> Result<f64> {
            // MS-RDPEL 3.3.5.4: delta = previous - current.
            if let Some(prev) = previous {
                Ok(prev - decimal(&mut data, prev - current)?)
            } else {
                decimal(&mut data, current)
            }
        };
        fix.latitude = value(fix.latitude, old.map(|p| p.latitude))?;
        fix.longitude = value(fix.longitude, old.map(|p| p.longitude))?;
        let kind = match old {
            None => 3,
            Some(p) if p.altitude == fix.altitude => 4,
            Some(_) => 5,
        };
        if kind != 4 {
            let n = old.map_or(fix.altitude, |p| p.altitude - fix.altitude);
            encode(&mut data, n.unsigned_abs(), n < 0, None);
        }
        if let Some(d) = &mut fix.details {
            if let Some(prev) = old.and_then(|p| p.details) {
                d.speed = prev.speed - decimal(&mut data, prev.speed - d.speed)?;
                d.heading = prev.heading - decimal(&mut data, prev.heading - d.heading)?;
            } else {
                d.speed = decimal(&mut data, d.speed)?;
                d.heading = decimal(&mut data, d.heading)?;
                decimal(&mut data, d.accuracy)?;
                data.push(d.source as u8);
            }
        }
        if old == Some(fix) {
            return Ok(None);
        }
        self.previous = Some(fix);
        Ok(Some(packet(kind, &data)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const V2: &[u8] = &[1, 0, 10, 0, 0, 0, 0, 0, 2, 0];
    fn fix() -> Position {
        Position {
            latitude: 1.5,
            longitude: -12.,
            altitude: 48,
            details: None,
        }
    }
    #[test]
    fn only_valid_server_ready_enables_updates_and_a_new_channel_needs_a_base() {
        let mut state = Location::default();
        assert!(state.update(fix()).is_err());
        for bad in [
            &V2[..9],
            &[2, 0, 10, 0, 0, 0, 0, 0, 2, 0],
            &[1, 0, 10, 0, 0, 0, 0, 0, 9, 0],
        ] {
            assert_eq!(state.ready(bad), None);
        }
        assert_eq!(state.ready(V2).unwrap(), [2, 0, 10, 0, 0, 0, 0, 0, 2, 0]);
        assert!(state.ready(V2).is_none());
        let mut value = fix();
        assert_eq!(
            state.update(value).unwrap().unwrap(),
            [3, 0, 12, 0, 0, 0, 0x44, 15, 0x60, 12, 0x40, 48]
        );
        assert!(state.update(value).unwrap().is_none());
        value.latitude = 2.;
        value.longitude = -13.;
        assert_eq!(
            state.update(value).unwrap().unwrap(),
            [4, 0, 9, 0, 0, 0, 0x64, 5, 1]
        );
        value.altitude = 40;
        assert_eq!(
            state.update(value).unwrap().unwrap(),
            [5, 0, 9, 0, 0, 0, 0, 0, 8]
        );
        assert!(
            state
                .update(Position {
                    latitude: f64::NAN,
                    ..value
                })
                .is_err()
        );
        assert!(state.update(value).unwrap().is_none());
    }
    #[test]
    fn speed_and_bearing_deltas_use_previous_minus_current_and_accuracy_changes_restart_the_base() {
        let mut state = Location::default();
        let mut details = Details {
            speed: 1.,
            heading: 2.,
            accuracy: 3.,
            source: Source::Satellite,
        };
        let value = |details| Position {
            details: Some(details),
            ..fix()
        };
        state.ready(V2).unwrap();
        assert!(
            state
                .update(value(details))
                .unwrap()
                .unwrap()
                .ends_with(&[1, 2, 3, 3])
        );
        details.heading = 1.;
        assert_eq!(
            state.update(value(details)).unwrap().unwrap(),
            [4, 0, 10, 0, 0, 0, 0, 0, 0, 1]
        );
        details.accuracy = 2.;
        assert_eq!(state.update(value(details)).unwrap().unwrap()[0], 3);
        let mut legacy = Location::default();
        legacy
            .ready(&[1, 0, 14, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0])
            .unwrap();
        assert_eq!(legacy.update(value(details)).unwrap().unwrap().len(), 12);
        details.speed = 2.;
        assert!(legacy.update(value(details)).unwrap().is_none());
    }
}
