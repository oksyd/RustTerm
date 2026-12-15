//! MS-RDPEI 2.0 single pen and 3.0 simultaneous pen injection.
use super::{Error, Result, TouchInput, finish_packet, frame_header, put_integer};
use std::time::Instant;

/// Pen transitions from MS-RDPEI 3.1.1.1, including proximity without contact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PenPhase {
    /// In range without touching.
    Hover,
    /// The tip touched the digitizer.
    Down,
    /// The tip moved while engaged.
    Update,
    /// The tip lifted while the pen remained in range.
    UpInRange,
    /// The tip lifted and left range.
    Up,
    /// The hovering pen left range.
    Leave,
    /// The OS lost tracking or the pane released input.
    Cancel,
}

/// A sample from a single digitizer pen, in remote virtual desktop pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PenFrame {
    /// Stable slot in 0..4. Must be zero without negotiated multipen support.
    pub device_id: u8,
    /// Monotonic time of the OS sample.
    pub captured_at: Instant,
    /// Position relative to the remote virtual desktop origin.
    pub x: u16,
    /// Position relative to the remote virtual desktop origin.
    pub y: u16,
    /// Tip or hover transition.
    pub phase: PenPhase,
    /// Button state and optional digitizer measurements.
    pub attributes: PenAttributes,
}

/// Tip, button, and angle data from the digitizer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PenAttributes {
    /// Barrel button is pressed.
    pub barrel: bool,
    /// Eraser is pressed.
    pub eraser: bool,
    /// Pen is inverted.
    pub inverted: bool,
    /// Tip pressure, 0 through 1024.
    pub pressure: Option<u16>,
    /// Clockwise twist in degrees, 0 through 359.
    pub rotation: Option<u16>,
    /// Horizontal tilt in degrees, -90 through 90.
    pub tilt_x: Option<i16>,
    /// Vertical tilt in degrees, -90 through 90.
    pub tilt_y: Option<i16>,
}

impl TouchInput {
    pub(in crate::channels) fn pen_capacity(&self) -> u8 {
        if self.ready() { self.pen_devices } else { 0 }
    }

    pub(in crate::channels) fn pen_at(
        &mut self,
        sample: &PenFrame,
        now: Instant,
    ) -> Result<Option<Vec<u8>>> {
        if sample.device_id >= self.pen_capacity() {
            return Ok(None);
        }
        let mut pen = *sample;
        let index = usize::from(sample.device_id);
        let last = self.pens[index];
        let engaged = last.is_some_and(|p| matches!(p.phase, PenPhase::Down | PenPhase::Update));
        use PenPhase::*;
        let flags = match (engaged, pen.phase) {
            (false, Down) => 0x19,
            (false, Hover) => 0x0a,
            (true, Update) => 0x1a,
            (true, UpInRange) => 0x0c,
            (true, Up) => 0x04,
            (true, Cancel) => 0x24,
            (false, Leave) if last.is_some() => 0x02,
            (false, Cancel) if last.is_some() => 0x22,
            _ => return Ok(None),
        };
        if pen.attributes.pressure.is_some_and(|p| p > 1024)
            || pen.attributes.rotation.is_some_and(|p| p >= 360)
            || [pen.attributes.tilt_x, pen.attributes.tilt_y]
                .into_iter()
                .flatten()
                .any(|a| !(-90..=90).contains(&a))
        {
            return Err(Error::Invalid("pen measurement"));
        }
        if engaged
            && matches!(pen.phase, UpInRange | Up | Cancel)
            && let Some(previous) = last
        {
            (pen.x, pen.y) = (previous.x, previous.y);
        }
        self.pens[index] = Some(pen);
        let packet = self.pen_packet(pen.captured_at, now, Some((pen.device_id, flags)));
        if matches!(pen.phase, Leave | Up | Cancel) {
            self.pens[index] = None;
        }
        Ok(Some(packet))
    }

    fn pen_packet(
        &mut self,
        captured: Instant,
        now: Instant,
        changed: Option<(u8, u8)>,
    ) -> Vec<u8> {
        let mut packet = frame_header(
            8,
            self.pens.iter().flatten().count(),
            captured,
            now,
            &mut self.previous_pen_frame,
        );
        for pen in self.pens.iter().flatten() {
            let contact = matches!(pen.phase, PenPhase::Down | PenPhase::Update);
            let flags = match changed {
                Some((id, flags)) if pen.device_id == id => flags,
                Some(_) if contact => 0x1a,
                Some(_) => 0x0a,
                None if contact => 0x24,
                None => 0x22,
            };
            encode(&mut packet, pen, flags);
        }
        finish_packet(packet)
    }

    pub(in crate::channels) fn cancel_pen(&mut self) -> Option<Vec<u8>> {
        if self.pen_capacity() == 0 || self.pens.iter().all(Option::is_none) {
            return None;
        }
        let now = Instant::now();
        let packet = self.pen_packet(now, now, None);
        self.pens.fill(None);
        Some(packet)
    }
}

fn encode(packet: &mut Vec<u8>, pen: &PenFrame, flags: u8) {
    let fields = 1
        | (u8::from(pen.attributes.pressure.is_some()) << 1)
        | (u8::from(pen.attributes.rotation.is_some()) << 2)
        | (u8::from(pen.attributes.tilt_x.is_some()) << 3)
        | (u8::from(pen.attributes.tilt_y.is_some()) << 4);
    packet.extend([pen.device_id, fields]);
    put_integer(packet, i64::from(pen.x), 2, true);
    put_integer(packet, i64::from(pen.y), 2, true);
    packet.extend([
        flags,
        u8::from(pen.attributes.barrel)
            | (u8::from(pen.attributes.eraser) << 1)
            | (u8::from(pen.attributes.inverted) << 2),
    ]);
    if let Some(p) = pen.attributes.pressure {
        put_integer(packet, i64::from(p), 2, false);
    }
    if let Some(r) = pen.attributes.rotation {
        put_integer(packet, i64::from(r), 1, false);
    }
    for tilt in [pen.attributes.tilt_x, pen.attributes.tilt_y]
        .into_iter()
        .flatten()
    {
        put_integer(packet, i64::from(tilt), 1, true);
    }
}
