//! Validated virtual desktop topology, shared by initial and dynamic negotiation.
use crate::{Error, Limits, Result};

/// Maximum number of entries in MS-RDPBCGR TS_UD_CS_MONITOR.
pub const MAX_MONITORS: u8 = 16;
/// Per-monitor dimension limit in MS-RDPEDISP 2.2.2.2.1.
pub const MAX_MONITOR_AXIS: u16 = 8192;
/// Maximum width or height of the union in MS-RDPBCGR TS_UD_CS_MONITOR.
pub const MAX_VIRTUAL_AXIS: u16 = 32766;

/// MS-RDPBCGR TS_MONITOR_DEF and MS-RDPEGFX RESETGRAPHICS use the same
/// signed, inclusive rectangles. Ignore unusable optional geometry without
/// losing a valid desktop, but always require the full array on the wire.
pub(crate) fn server_layout(
    reader: &mut crate::wire::Reader<'_>,
    count: u32,
    width: u16,
    height: u16,
) -> Result<Option<Vec<[i32; 4]>>> {
    if count > u32::from(MAX_MONITORS) {
        return Err(Error::Limit("monitor count"));
    }
    let mut primary = None;
    let mut rectangles = Vec::with_capacity(count as usize);
    let mut defs = crate::wire::Reader::new(reader.take(count as usize * 20)?);
    for index in 0..count {
        let mut rect = [0; 4];
        for coordinate in &mut rect {
            *coordinate = defs.u32_le()? as i32;
        }
        let flags = defs.u32_le()?;
        if flags & 1 != 0 && (rect[..2] != [0, 0] || primary.replace(index as usize).is_some()) {
            return Ok(None);
        }
        rectangles.push(rect);
    }
    let Some(primary) = primary else {
        return Ok(None);
    };
    let x = rectangles.iter().map(|r| r[0]).min().unwrap_or(0);
    let y = rectangles.iter().map(|r| r[1]).min().unwrap_or(0);
    for [l, t, r, b] in &mut rectangles {
        // Saturation keeps hostile coordinates outside the permitted desktop.
        *l = l.saturating_sub(x);
        *t = t.saturating_sub(y);
        *r = r.saturating_sub(x).saturating_add(1);
        *b = b.saturating_sub(y).saturating_add(1);
        if *r <= *l || *b <= *t || *r > i32::from(width) || *b > i32::from(height) {
            return Ok(None);
        }
    }
    rectangles[..=primary].rotate_right(1);
    Ok(Some(rectangles))
}

/// A monitor in remote desktop coordinates. Exactly one monitor starts at (0, 0).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Monitor {
    /// Signed horizontal position relative to the primary monitor.
    pub left: i32,
    /// Signed vertical position relative to the primary monitor.
    pub top: i32,
    /// Even pixel width, between 200 and 8192.
    pub width: u16,
    /// Pixel height, between 200 and 8192.
    pub height: u16,
    /// Identifies the unique monitor whose origin is (0, 0).
    pub primary: bool,
    /// Desktop scaling percentage, between 100 and 500.
    pub scale: u32,
    /// Clockwise rotation in degrees (0, 90, 180 or 270).
    pub orientation: u16,
}
impl Monitor {
    /// Create an unscaled primary monitor at the desktop origin.
    pub fn primary(width: u16, height: u16) -> Self {
        Self {
            left: 0,
            top: 0,
            width,
            height,
            primary: true,
            scale: 100,
            orientation: 0,
        }
    }
}

/// Return the bounding desktop dimensions after checking the monitor origins,
/// adjacency, per-monitor attributes and the caller's allocation limits.
pub fn validate(monitors: &[Monitor], limits: Limits) -> Result<(u16, u16)> {
    if monitors.is_empty()
        || monitors.len() > usize::from(MAX_MONITORS)
        || monitors.iter().filter(|m| m.primary).count() != 1
    {
        return Err(Error::Invalid("monitor count or primary monitor"));
    }
    let mut left = i64::MAX;
    let mut top = i64::MAX;
    let mut right = i64::MIN;
    let mut bottom = i64::MIN;
    for (index, monitor) in monitors.iter().enumerate() {
        if !(200..=MAX_MONITOR_AXIS).contains(&monitor.width)
            || !(200..=MAX_MONITOR_AXIS).contains(&monitor.height)
            || !monitor.width.is_multiple_of(2)
            || !matches!(monitor.orientation, 0 | 90 | 180 | 270)
            || !(100..=500).contains(&monitor.scale)
            || (monitor.primary && (monitor.left != 0 || monitor.top != 0))
        {
            return Err(Error::Invalid("monitor dimensions or origin"));
        }
        let x = i64::from(monitor.left);
        let y = i64::from(monitor.top);
        let r = x + i64::from(monitor.width);
        let b = y + i64::from(monitor.height);
        for previous in &monitors[..index] {
            if x < i64::from(previous.left) + i64::from(previous.width)
                && r > i64::from(previous.left)
                && y < i64::from(previous.top) + i64::from(previous.height)
                && b > i64::from(previous.top)
            {
                return Err(Error::Invalid("overlapping monitors"));
            }
        }
        left = left.min(x);
        top = top.min(y);
        right = right.max(r);
        bottom = bottom.max(b);
    }
    let width = u16::try_from(right - left).map_err(|_| Error::Limit("monitor desktop width"))?;
    let height = u16::try_from(bottom - top).map_err(|_| Error::Limit("monitor desktop height"))?;
    if width > MAX_VIRTUAL_AXIS || height > MAX_VIRTUAL_AXIS {
        return Err(Error::Limit("virtual desktop dimensions"));
    }
    limits.frame_bytes(width, height)?;
    // All monitors must touch the connected desktop, including corner adjacency.
    let mut reached = vec![false; monitors.len()];
    reached[0] = true;
    for _ in 0..monitors.len() {
        for i in 0..monitors.len() {
            if !reached[i] {
                reached[i] = monitors
                    .iter()
                    .enumerate()
                    .any(|(j, b)| reached[j] && adjacent(&monitors[i], b));
            }
        }
    }
    if reached.contains(&false) {
        return Err(Error::Invalid("disconnected monitor layout"));
    }
    Ok((width, height))
}
fn adjacent(a: &Monitor, b: &Monitor) -> bool {
    let (ax, ay, bx, by) = (
        i64::from(a.left),
        i64::from(a.top),
        i64::from(b.left),
        i64::from(b.top),
    );
    ax <= bx + i64::from(b.width)
        && ax + i64::from(a.width) >= bx
        && ay <= by + i64::from(b.height)
        && ay + i64::from(a.height) >= by
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounds_allow_negative_origins_but_reject_overlap_and_detached_monitors() {
        let mut monitors = vec![
            Monitor::primary(1280, 720),
            Monitor {
                left: -1280,
                top: 0,
                width: 1280,
                height: 720,
                primary: false,
                scale: 100,
                orientation: 0,
            },
        ];
        assert_eq!(validate(&monitors, Limits::default()).unwrap(), (2560, 720));
        monitors[1].left = -1278;
        assert!(validate(&monitors, Limits::default()).is_err());
        monitors[1].left = -1300;
        assert!(validate(&monitors, Limits::default()).is_err());
    }
}
