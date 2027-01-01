//! Touch and pen frames carried by the MS-RDPEI input dynamic virtual channel.
mod pen;
pub use pen::{PenAttributes, PenFrame, PenPhase};

use crate::{Error, Result, wire::Reader};
use std::time::Instant;

/// Transition of a finger touching the digitizer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchPhase {
    /// The finger made contact.
    Down,
    /// The finger remains in contact.
    Update,
    /// The finger lifted.
    Up,
    /// The finger stopped being tracked without a normal release.
    Cancel,
}

/// Optional digitizer measurements for a single touch sample (MS-RDPEI 2.2.3.3.1.1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TouchAttributes {
    /// Exclusive `[left, top, right, bottom]` bounds, relative to the remote contact point
    /// before rotation. Every offset must fit the signed magnitude range -16383..=16383.
    pub rect: Option<[i16; 4]>,
    /// Counterclockwise rotation in degrees, 0..=359.
    pub orientation: Option<u16>,
    /// Digitizer pressure normalized to 0..=1024.
    pub pressure: Option<u16>,
}

impl TouchAttributes {
    fn validate(self) -> Result<()> {
        if let Some(rect @ [left, top, right, bottom]) = self.rect
            && (left >= right || top >= bottom || rect.iter().any(|v| v.unsigned_abs() > 0x3fff))
        {
            return Err(Error::Invalid("touch contact rectangle"));
        }
        if self.orientation.is_some_and(|angle| angle >= 360) {
            return Err(Error::Invalid("touch contact orientation"));
        }
        if self.pressure.is_some_and(|pressure| pressure > 1024) {
            return Err(Error::Invalid("touch contact pressure"));
        }
        Ok(())
    }
}

/// A contact in remote desktop pixels, relative to the virtual desktop origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TouchContact {
    /// Stable ID for the lifetime of this finger.
    pub id: u8,
    /// Horizontal remote desktop coordinate.
    pub x: u16,
    /// Vertical remote desktop coordinate.
    pub y: u16,
    /// The contact transition represented by this frame.
    pub phase: TouchPhase,
    /// Measurements supplied by the digitizer for this sample.
    pub attributes: TouchAttributes,
}

impl TouchContact {
    fn encode(self, packet: &mut Vec<u8>) {
        let TouchAttributes {
            rect,
            orientation,
            pressure,
        } = self.attributes;
        let fields = u8::from(rect.is_some())
            | (u8::from(orientation.is_some()) << 1)
            | (u8::from(pressure.is_some()) << 2);
        packet.extend_from_slice(&[self.id, fields]);
        put_integer(packet, i64::from(self.x), 2, true);
        put_integer(packet, i64::from(self.y), 2, true);
        packet.push(match self.phase {
            TouchPhase::Down => 0x19,   // DOWN | INRANGE | INCONTACT
            TouchPhase::Update => 0x1a, // UPDATE | INRANGE | INCONTACT
            TouchPhase::Up => 0x04,
            TouchPhase::Cancel => 0x24, // UP | CANCELED
        });
        if let Some(bounds) = rect {
            for offset in bounds {
                put_integer(packet, i64::from(offset), 1, true);
            }
        }
        if let Some(angle) = orientation {
            put_integer(packet, i64::from(angle), 2, false);
        }
        if let Some(pressure) = pressure {
            put_integer(packet, i64::from(pressure), 2, false);
        }
    }
}

/// One sample from a touch digitizer. All changes in this frame are simultaneous.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TouchFrame {
    /// Local monotonic time when the sample was captured.
    pub captured_at: Instant,
    /// Contact transitions since the previous digitizer sample.
    pub contacts: Vec<TouchContact>,
}

pub(crate) enum DigitizerInput<'a> {
    Touch(&'a TouchFrame),
    Pen(&'a PenFrame),
    CancelTouch,
    CancelAll,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    AwaitingServer,
    Running,
    Suspended,
}

pub(super) struct TouchInput {
    capacity: u8,
    pub(super) pen_enabled: bool,
    pen_devices: u8,
    pens: [Option<PenFrame>; 4],
    previous_pen_frame: Option<Instant>,
    state: State,
    active: Vec<TouchContact>,
    previous_frame: Option<Instant>,
}

impl TouchInput {
    pub(super) fn new(capacity: u8) -> Self {
        Self {
            capacity,
            pen_enabled: false,
            pen_devices: 0,
            pens: [None; 4],
            previous_pen_frame: None,
            state: State::AwaitingServer,
            active: Vec::new(),
            previous_frame: None,
        }
    }

    pub(super) fn reset(&mut self) {
        *self = Self {
            pen_enabled: self.pen_enabled,
            ..Self::new(self.capacity)
        };
    }

    pub(super) fn ready(&self) -> bool {
        self.state == State::Running
    }

    pub(super) fn receive(&mut self, bytes: &[u8]) -> Result<Option<Vec<u8>>> {
        // MS-RDPEI 3.1.5.1: ignore unexpected messages and inconsistent lengths.
        let mut input = Reader::new(bytes);
        let (Ok(event), Ok(length)) = (input.u16_le(), input.u32_le()) else {
            return Ok(None);
        };
        if bytes.len() != length as usize {
            return Ok(None);
        }
        match (event, self.state) {
            (1, State::AwaitingServer) if self.capacity != 0 || self.pen_enabled => {
                let Ok(version) = input.u32_le() else {
                    return Ok(None);
                };
                // MS-RDPEI 2.2.3.1: supportedFeatures is optional. Only V3
                // negotiates multipen, even when an older offer includes it.
                if !matches!(version, 0x10000 | 0x10001 | 0x20000 | 0x30000)
                    || !matches!(input.remaining_len(), 0 | 4)
                {
                    return Ok(None);
                }
                let features = if input.is_empty() { 0 } else { input.u32_le()? };
                self.pen_devices = match (self.pen_enabled, version, features & 1) {
                    (true, 0x30000, 1) => 4,
                    (true, 0x20000 | 0x30000, _) => 1,
                    _ => 0,
                };
                let supported = if self.pen_devices > 0 {
                    0x30000
                } else {
                    0x10001
                };
                let flags = if self.pen_devices == 4 { 5 } else { 1 };
                let mut reply = vec![2, 0, 16, 0, 0, 0, flags, 0, 0, 0];
                reply.extend_from_slice(&version.min(supported).to_le_bytes());
                reply.extend_from_slice(&u16::from(self.capacity).to_le_bytes());
                self.state = State::Running;
                Ok(Some(reply))
            }
            (4, State::Running) if input.is_empty() => {
                self.state = State::Suspended;
                Ok(None)
            }
            (5, State::Suspended) if input.is_empty() => {
                self.state = State::Running;
                // Local capture may have ended while transmission was suspended.
                // Release every finger the server last saw before accepting new ones.
                self.cancel()
            }
            _ => Ok(None),
        }
    }

    pub(super) fn frame(&mut self, frame: &TouchFrame) -> Result<Option<Vec<u8>>> {
        self.encode_at(frame, Instant::now())
    }

    fn encode_at(&mut self, frame: &TouchFrame, now: Instant) -> Result<Option<Vec<u8>>> {
        if !self.ready() || frame.contacts.is_empty() {
            return Ok(None);
        }
        if frame.contacts.len() > usize::from(self.capacity) {
            return Err(Error::Limit("touch contact count"));
        }
        let mut contacts = self.active.clone();
        let mut seen = [false; 256];
        for &sample in &frame.contacts {
            sample.attributes.validate()?;
            if std::mem::replace(&mut seen[usize::from(sample.id)], true) {
                return Err(Error::Invalid("duplicate touch contact"));
            }
            let existing = contacts.iter_mut().find(|held| held.id == sample.id);
            match (existing, sample.phase) {
                (None, TouchPhase::Down) => contacts.push(sample),
                (Some(held), TouchPhase::Update) => *held = sample,
                (Some(held), TouchPhase::Up | TouchPhase::Cancel) => {
                    // MS-RDPEI 3.1.1.1 forbids changing the position while lifting.
                    held.phase = sample.phase;
                    held.attributes = sample.attributes;
                }
                // A queued OS update can cross focus loss or a server suspend.
                // Only a new DOWN may start a remote contact.
                (None, _) => continue,
                (Some(_), TouchPhase::Down) => {
                    return Err(Error::Invalid("touch contact already down"));
                }
            }
        }
        if !contacts.iter().any(|contact| seen[usize::from(contact.id)]) {
            return Ok(None);
        }
        if contacts.len() > usize::from(self.capacity) {
            return Err(Error::Limit("touch contact count"));
        }
        let packet = self.packet(&contacts, frame.captured_at, now);
        contacts.retain_mut(|contact| {
            let engaged = matches!(contact.phase, TouchPhase::Down | TouchPhase::Update);
            contact.phase = TouchPhase::Update;
            engaged
        });
        self.active = contacts;
        Ok(Some(packet))
    }

    pub(super) fn cancel(&mut self) -> Result<Option<Vec<u8>>> {
        if !self.ready() || self.active.is_empty() {
            return Ok(None);
        }
        let mut contacts = std::mem::take(&mut self.active);
        for contact in &mut contacts {
            contact.phase = TouchPhase::Cancel;
            contact.attributes = TouchAttributes::default();
        }
        let now = Instant::now();
        Ok(Some(self.packet(&contacts, now, now)))
    }

    fn packet(&mut self, contacts: &[TouchContact], captured_at: Instant, now: Instant) -> Vec<u8> {
        let mut packet = frame_header(
            3,
            contacts.len(),
            captured_at,
            now,
            &mut self.previous_frame,
        );
        for contact in contacts {
            contact.encode(&mut packet);
        }
        finish_packet(packet)
    }
}

fn frame_header(
    event: u8,
    count: usize,
    captured_at: Instant,
    now: Instant,
    previous_frame: &mut Option<Instant>,
) -> Vec<u8> {
    let mut packet = vec![event, 0, 0, 0, 0, 0];
    let age = now.saturating_duration_since(captured_at).as_millis();
    put_integer(&mut packet, age.min(0x3fff_ffff) as i64, 2, false);
    packet.push(1); // One digitizer frame per event PDU.
    put_integer(&mut packet, count as i64, 1, false);
    let previous = previous_frame.unwrap_or(captured_at);
    *previous_frame = Some(previous.max(captured_at));
    let offset = captured_at.saturating_duration_since(previous).as_micros();
    put_integer(
        &mut packet,
        offset.min(0x1fff_ffff_ffff_ffff) as i64,
        3,
        false,
    );
    packet
}

fn finish_packet(mut packet: Vec<u8>) -> Vec<u8> {
    let length = packet.len() as u32;
    packet[2..6].copy_from_slice(&length.to_le_bytes());
    packet
}

// MS-RDPEI 2.2.2. Length occupies the high 1, 2 or 3 bits of the
// first byte, followed by the sign bit for signed remote coordinates.
// The remaining bytes carry the magnitude in big-endian order.
fn put_integer(output: &mut Vec<u8>, value: i64, length_bits: u32, signed: bool) {
    let length_shift = 8 - length_bits;
    let first_bits = length_shift - u32::from(signed);
    let magnitude = value.unsigned_abs();
    let extra = (u64::BITS - magnitude.leading_zeros())
        .saturating_sub(first_bits)
        .div_ceil(8);
    let bytes = magnitude.to_be_bytes();
    let first = 7 - extra as usize;
    let sign = u8::from(value < 0) << first_bits;
    output.push(((extra as u8) << length_shift) | sign | bytes[first]);
    output.extend_from_slice(&bytes[first + 1..]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const SC_READY: &[u8] = &[1, 0, 14, 0, 0, 0, 0, 0, 3, 0, 1, 0, 0, 0];
    const SUSPEND: &[u8] = &[4, 0, 6, 0, 0, 0];
    const RESUME: &[u8] = &[5, 0, 6, 0, 0, 0];

    fn contact(id: u8, x: u16, y: u16, phase: TouchPhase) -> TouchContact {
        TouchContact {
            id,
            x,
            y,
            phase,
            attributes: TouchAttributes::default(),
        }
    }

    #[test]
    fn touch_ready_requires_a_valid_offer_and_advertises_only_touch_and_digitizer_capacity() {
        for (sc, version) in [
            (&[1, 0, 10, 0, 0, 0, 0, 0, 1, 0][..], 0),
            (&[1, 0, 10, 0, 0, 0, 1, 0, 1, 0][..], 1),
            (&[1, 0, 10, 0, 0, 0, 0, 0, 2, 0][..], 1),
            (&[1, 0, 10, 0, 0, 0, 0, 0, 3, 0][..], 1),
            (SC_READY, 1),
        ] {
            let mut input = TouchInput::new(10);
            assert_eq!(input.receive(SUSPEND).unwrap(), None);
            assert_eq!(input.receive(&sc[..sc.len() - 1]).unwrap(), None);
            assert!(!input.ready());
            assert_eq!(
                input.receive(sc).unwrap(),
                Some(vec![2, 0, 16, 0, 0, 0, 1, 0, 0, 0, version, 0, 1, 0, 10, 0])
            );
            assert!(input.ready());
            assert_eq!(input.receive(sc).unwrap(), None);
        }
        assert_eq!(TouchInput::new(0).receive(SC_READY).unwrap(), None);
    }

    #[test]
    fn optional_ready_features_cannot_upgrade_a_legacy_digitizer() {
        let mut input = TouchInput::new(2);
        input.pen_enabled = true;
        for (version, pens) in [(0x10000u32, 0), (0x10001, 0), (0x20000, 1), (0x30000, 4)] {
            input.reset();
            let mut offer = SC_READY.to_vec();
            offer[6..10].copy_from_slice(&version.to_le_bytes());
            offer[2] = 13;
            assert!(input.receive(&offer[..13]).unwrap().is_none());
            offer[2] = 14;
            let reply = input.receive(&offer).unwrap().unwrap();
            assert_eq!(&reply[10..14], &version.to_le_bytes());
            assert_eq!(reply[6], if pens == 4 { 5 } else { 1 });
            assert_eq!(input.pen_capacity(), pens);
        }
    }

    #[test]
    fn multipen_requires_the_server_feature_and_releases_all_devices_together() {
        let mut input = TouchInput::new(10);
        input.pen_enabled = true;
        let ready = input.receive(SC_READY).unwrap().unwrap();
        assert_eq!(&ready[6..], &[5, 0, 0, 0, 0, 0, 3, 0, 10, 0]);
        let now = Instant::now();
        let sample = |device_id, phase| PenFrame {
            device_id,
            captured_at: now,
            x: device_id as u16 + 2,
            y: 5,
            phase,
            attributes: PenAttributes::default(),
        };
        for id in 0..4 {
            let frame = input
                .pen_at(&sample(id, PenPhase::Down), now)
                .unwrap()
                .unwrap();
            assert_eq!(frame[8], id + 1);
            assert!(frame.ends_with(&[id, 1, id + 2, 5, 0x19, 0]));
        }
        assert!(
            input
                .pen_at(&sample(4, PenPhase::Down), now)
                .unwrap()
                .is_none()
        );
        let packet = input
            .pen_at(&sample(1, PenPhase::Up), now)
            .unwrap()
            .unwrap();
        assert_eq!(
            &packet[10..],
            &[
                0, 1, 2, 5, 26, 0, 1, 1, 3, 5, 4, 0, 2, 1, 4, 5, 26, 0, 3, 1, 5, 5, 26, 0
            ]
        );
        let cancelled = input.cancel_pen().unwrap();
        assert_eq!(cancelled[8], 3);
        assert!(cancelled.ends_with(&[0, 1, 2, 5, 36, 0, 2, 1, 4, 5, 36, 0, 3, 1, 5, 5, 36, 0]));
        assert!(input.cancel_pen().is_none());
        input.reset();
        let ready = input
            .receive(&[1, 0, 10, 0, 0, 0, 0, 0, 3, 0])
            .unwrap()
            .unwrap();
        assert_eq!(&ready[6..], &[1, 0, 0, 0, 0, 0, 3, 0, 10, 0]);
        assert!(
            input
                .pen_at(&sample(1, PenPhase::Down), now)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn pen_requires_at_least_version_two_and_uses_a_single_device() {
        use pen::{PenFrame, PenPhase};
        let mut input = TouchInput::new(0);
        input.pen_enabled = true;
        let ready = input
            .receive(&[1, 0, 10, 0, 0, 0, 0, 0, 2, 0])
            .unwrap()
            .unwrap();
        assert_eq!(&ready[6..], &[1, 0, 0, 0, 0, 0, 2, 0, 0, 0]);
        let now = Instant::now();
        let mut pen = PenFrame {
            device_id: 0,
            captured_at: now,
            x: 3,
            y: 4,
            phase: PenPhase::Down,
            attributes: PenAttributes {
                barrel: true,
                pressure: Some(512),
                tilt_x: Some(-20),
                ..Default::default()
            },
        };
        let packet = input.pen_at(&pen, now).unwrap().unwrap();
        assert_eq!(
            packet,
            [
                8, 0, 19, 0, 0, 0, 0, 1, 1, 0, 0, 11, 3, 4, 25, 1, 0x42, 0, 0x54
            ]
        );
        pen.phase = PenPhase::UpInRange;
        pen.x += 7;
        assert_eq!(
            &input.pen_at(&pen, now).unwrap().unwrap()[12..15],
            &[3, 4, 12]
        );
        // The preceding frame offset is variable-length and depends on elapsed time.
        assert!(
            input
                .cancel_pen()
                .unwrap()
                .ends_with(&[0, 11, 3, 4, 0x22, 1, 0x42, 0, 0x54])
        );
        assert!(input.cancel_pen().is_none());
        input.reset();
        input.receive(&[1, 0, 10, 0, 0, 0, 1, 0, 1, 0]).unwrap();
        assert!(input.pen_capacity() == 0);
        assert!(input.pen_at(&pen, now).unwrap().is_none());
    }

    #[test]
    fn simultaneous_fingers_use_digitizer_timing_and_lift_at_the_last_engaged_position() {
        let mut input = TouchInput::new(2);
        let start = Instant::now();
        let mut frame = TouchFrame {
            captured_at: start,
            contacts: vec![
                contact(4, 1920, 1080, TouchPhase::Down),
                contact(7, 32, 31, TouchPhase::Down),
            ],
        };
        assert_eq!(input.frame(&frame).unwrap(), None);
        input.receive(SC_READY).unwrap();
        assert_eq!(
            input
                .encode_at(&frame, start + Duration::from_millis(70))
                .unwrap(),
            Some(vec![
                3, 0, 24, 0, 0, 0, 0x40, 70, 1, 2, 0, 4, 0, 0x47, 0x80, 0x44, 0x38, 0x19, 7, 0,
                0x40, 32, 31, 0x19
            ])
        );
        frame.captured_at += Duration::from_micros(10_000);
        frame.contacts = vec![contact(7, 64, 16, TouchPhase::Update)];
        assert_eq!(
            input.encode_at(&frame, frame.captured_at).unwrap(),
            Some(vec![
                3, 0, 25, 0, 0, 0, 0, 1, 2, 0x40, 0x27, 0x10, 4, 0, 0x47, 0x80, 0x44, 0x38, 0x1a,
                7, 0, 0x40, 64, 16, 0x1a
            ])
        );
        frame.captured_at += Duration::from_micros(1);
        frame.contacts = vec![
            contact(4, 2000, 1000, TouchPhase::Up),
            contact(7, 90, 32, TouchPhase::Cancel),
        ];
        assert_eq!(
            input.encode_at(&frame, frame.captured_at).unwrap(),
            Some(vec![
                3, 0, 23, 0, 0, 0, 0, 1, 2, 1, 4, 0, 0x47, 0x80, 0x44, 0x38, 4, 7, 0, 0x40, 64, 16,
                0x24
            ])
        );
        assert_eq!(input.cancel().unwrap(), None);
    }

    #[test]
    fn touch_attributes_preserve_measured_zero_values_and_signed_contact_rectangle_offsets() {
        let mut input = TouchInput::new(1);
        input.receive(SC_READY).unwrap();
        let sample = TouchContact {
            attributes: TouchAttributes {
                rect: Some([-0x1a1b, -2, 63, 64]),
                orientation: Some(359),
                pressure: Some(1024),
            },
            ..contact(5, 3, 4, TouchPhase::Down)
        };
        let mut frame = TouchFrame {
            captured_at: Instant::now(),
            contacts: vec![sample],
        };
        let encoded = input.encode_at(&frame, frame.captured_at).unwrap().unwrap();
        // MS-RDPEI 2.2.2.2 examples: -0x1a1b -> DA 1B and -2 -> 42.
        assert_eq!(
            &encoded[10..],
            &[
                5, 7, 3, 4, 0x19, 0xda, 0x1b, 0x42, 0x3f, 0x80, 0x40, 0x41, 0x67, 0x44, 0
            ]
        );
        for (attributes, expected) in [
            (
                TouchAttributes {
                    pressure: Some(0),
                    ..Default::default()
                },
                &[5, 4, 3, 4, 0x1a, 0][..],
            ),
            (
                TouchAttributes {
                    orientation: Some(0),
                    ..Default::default()
                },
                &[5, 2, 3, 4, 0x1a, 0][..],
            ),
            (TouchAttributes::default(), &[5, 0, 3, 4, 0x1a][..]),
        ] {
            frame.contacts[0].phase = TouchPhase::Update;
            frame.contacts[0].attributes = attributes;
            assert_eq!(
                &input.encode_at(&frame, frame.captured_at).unwrap().unwrap()[10..],
                expected
            );
        }
        frame.contacts[0].phase = TouchPhase::Up;
        frame.contacts[0].attributes.pressure = Some(0);
        assert_eq!(
            &input.encode_at(&frame, frame.captured_at).unwrap().unwrap()[10..],
            &[5, 4, 3, 4, 4, 0]
        );
    }

    #[test]
    fn out_of_range_measurements_cannot_start_a_remote_contact() {
        let mut input = TouchInput::new(1);
        input.receive(SC_READY).unwrap();
        for attributes in [
            TouchAttributes {
                rect: Some([i16::MIN, -1, 1, 1]),
                ..Default::default()
            },
            TouchAttributes {
                rect: Some([-1, -1, 0x4000, 1]),
                ..Default::default()
            },
            TouchAttributes {
                rect: Some([2, 0, 2, 2]),
                ..Default::default()
            },
            TouchAttributes {
                orientation: Some(360),
                ..Default::default()
            },
            TouchAttributes {
                pressure: Some(1025),
                ..Default::default()
            },
        ] {
            let sample = TouchContact {
                attributes,
                ..contact(4, 10, 15, TouchPhase::Down)
            };
            assert!(
                input
                    .frame(&TouchFrame {
                        captured_at: Instant::now(),
                        contacts: vec![sample]
                    })
                    .is_err()
            );
            assert_eq!(input.cancel().unwrap(), None);
        }
    }

    #[test]
    fn a_reopened_channel_renegotiates_and_starts_its_digitizer_clock_at_zero() {
        let mut input = TouchInput::new(1);
        input.receive(SC_READY).unwrap();
        let mut frame = TouchFrame {
            captured_at: Instant::now(),
            contacts: vec![contact(255, u16::MAX, 8192, TouchPhase::Down)],
        };
        input.encode_at(&frame, frame.captured_at).unwrap();
        input.reset();
        assert_eq!(input.frame(&frame).unwrap(), None);
        input.receive(SC_READY).unwrap();
        frame.captured_at += Duration::from_secs(120);
        // MS-RDPEI 2.2.2.3 example: 0x001A1B1C is encoded as 9A 1B 1C.
        let encoded_at = frame.captured_at + Duration::from_millis(0x001a1b1c);
        assert_eq!(
            input.encode_at(&frame, encoded_at).unwrap().unwrap(),
            [
                3, 0, 21, 0, 0, 0, 0x9a, 0x1b, 0x1c, 1, 1, 0, 255, 0, 0x80, 0xff, 0xff, 0x80, 0x20,
                0, 0x19
            ]
        );
    }

    #[test]
    fn stale_and_invalid_samples_do_not_send_or_partially_modify_a_live_gesture() {
        let mut input = TouchInput::new(2);
        input.receive(SC_READY).unwrap();
        let now = Instant::now();
        let send = |input: &mut TouchInput, contacts| {
            input.encode_at(
                &TouchFrame {
                    captured_at: now,
                    contacts,
                },
                now,
            )
        };
        let first = contact(1, 10, 20, TouchPhase::Down);
        send(&mut input, vec![first]).unwrap();
        assert_eq!(
            send(&mut input, vec![contact(2, 15, 10, TouchPhase::Up)]).unwrap(),
            None
        );
        let second = contact(2, 10, 9, TouchPhase::Down);
        assert!(send(&mut input, vec![second, second]).is_err());
        assert!(send(&mut input, vec![second, first]).is_err());
        assert!(
            send(
                &mut input,
                vec![second, contact(3, 15, 10, TouchPhase::Down)]
            )
            .is_err()
        );
        let packet = input.cancel().unwrap().unwrap();
        assert!(packet.ends_with(&[1, 0, 10, 20, 0x24]));
        assert_eq!(
            packet[8], 1,
            "only the originally engaged finger was canceled"
        );
        assert!(send(&mut input, vec![first, second]).unwrap().is_some());
    }

    #[test]
    fn suspended_gestures_cannot_leave_pressed_fingers_or_resume_mid_gesture() {
        let mut input = TouchInput::new(1);
        input.receive(SC_READY).unwrap();
        let mut frame = TouchFrame {
            captured_at: Instant::now(),
            contacts: vec![contact(0, 1, 2, TouchPhase::Down)],
        };
        assert!(input.frame(&frame).unwrap().is_some());
        assert_eq!(input.receive(SUSPEND).unwrap(), None);
        assert!(!input.ready());
        frame.contacts[0].phase = TouchPhase::Up;
        assert_eq!(input.frame(&frame).unwrap(), None);
        assert_eq!(input.cancel().unwrap(), None);
        assert!(
            input
                .receive(RESUME)
                .unwrap()
                .unwrap()
                .ends_with(&[0, 0, 1, 2, 0x24])
        );
        assert!(input.ready());
        assert_eq!(input.receive(RESUME).unwrap(), None);
        frame.contacts[0].phase = TouchPhase::Down;
        assert!(input.frame(&frame).unwrap().is_some());
    }
}
