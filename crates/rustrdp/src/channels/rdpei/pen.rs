//! Single active pen as negotiated by MS-RDPEI version 2.0.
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
    pub(in crate::channels) fn pen_ready(&self) -> bool {
        self.ready() && self.pen_negotiated
    }

    pub(in crate::channels) fn pen_at(
        &mut self,
        sample: &PenFrame,
        now: Instant,
    ) -> Result<Option<Vec<u8>>> {
        if !self.pen_ready() {
            return Ok(None);
        }
        let mut pen = *sample;
        let last = self.last_pen;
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
        let mut packet = frame_header(8, 1, pen.captured_at, now, &mut self.previous_pen_frame);
        let fields = 1
            | (u8::from(pen.attributes.pressure.is_some()) << 1)
            | (u8::from(pen.attributes.rotation.is_some()) << 2)
            | (u8::from(pen.attributes.tilt_x.is_some()) << 3)
            | (u8::from(pen.attributes.tilt_y.is_some()) << 4);
        packet.extend([0, fields]); // deviceId is zero for single-pen injection.
        put_integer(&mut packet, i64::from(pen.x), 2, true);
        put_integer(&mut packet, i64::from(pen.y), 2, true);
        packet.extend([
            flags,
            u8::from(pen.attributes.barrel)
                | (u8::from(pen.attributes.eraser) << 1)
                | (u8::from(pen.attributes.inverted) << 2),
        ]);
        if let Some(p) = pen.attributes.pressure {
            put_integer(&mut packet, i64::from(p), 2, false);
        }
        if let Some(r) = pen.attributes.rotation {
            put_integer(&mut packet, i64::from(r), 1, false);
        }
        for tilt in [pen.attributes.tilt_x, pen.attributes.tilt_y]
            .into_iter()
            .flatten()
        {
            put_integer(&mut packet, i64::from(tilt), 1, true);
        }
        self.last_pen = (!matches!(pen.phase, Leave | Up | Cancel)).then_some(pen);
        Ok(Some(finish_packet(packet)))
    }

    pub(in crate::channels) fn cancel_pen(&mut self) -> Option<Vec<u8>> {
        let previous = self.last_pen?;
        let now = Instant::now();
        self.pen_at(
            &PenFrame {
                captured_at: now,
                phase: PenPhase::Cancel,
                ..previous
            },
            now,
        )
        .ok()
        .flatten()
    }
}
