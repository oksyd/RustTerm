use std::{sync::Arc, time::Duration};

use rustrdp::graphics::Damage;
use tokio::time::Instant;

use super::{RDP_TILE_SIZE, RdpError, RdpFrame, RdpTile, Result};

#[cfg(test)]
thread_local! {
    static COMPARED_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static TILE_INTERSECTIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Limit publication rate without delaying an update after an idle period.
pub(super) struct FrameClock {
    interval: Duration,
    next_allowed: Option<Instant>,
    next_graphics: Option<Instant>,
    graphics_pending: bool,
    deadline: Option<Instant>,
}

impl FrameClock {
    pub fn new(interval: Duration, now: Instant) -> Self {
        Self {
            interval,
            next_allowed: None,
            next_graphics: None,
            graphics_pending: false,
            deadline: Some(now),
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    pub fn is_due(&self, now: Instant) -> bool {
        self.deadline.is_some_and(|deadline| deadline <= now)
    }

    pub fn dirty(&mut self, now: Instant) {
        self.deadline
            .get_or_insert_with(|| self.next_allowed.map_or(now, |next| now.max(next)));
    }

    pub fn graphics_dirty(&mut self, now: Instant) {
        // A local software-pointer redraw must not consume the server frame's
        // rate allowance. GPUI still coalesces publications at display refresh.
        if !self.graphics_pending {
            self.deadline = Some(self.next_graphics.map_or(now, |next| now.max(next)));
            self.graphics_pending = true;
        }
    }

    pub fn published(&mut self, started: Instant) {
        // Timers can wake a little late. Keep their intended cadence instead
        // of adding that lateness to every subsequent frame. After a long
        // stall, start a new interval rather than publishing catch-up bursts.
        let next = self.deadline.take().unwrap_or(started) + self.interval;
        let next = if next > started {
            next
        } else {
            started + self.interval
        };
        self.next_allowed = Some(next);
        if std::mem::take(&mut self.graphics_pending) {
            self.next_graphics = Some(next);
        }
    }

    pub fn suspend(&mut self) {
        self.deadline = None;
        self.graphics_pending = false;
    }

    pub fn deactivate(&mut self) {
        self.suspend();
        self.next_allowed = None;
        self.next_graphics = None;
    }
}

/// Complete snapshots share unchanged regions, including across skipped frames.
#[derive(Default)]
pub(super) struct FrameSnapshot {
    size: (u16, u16),
    bits_per_pixel: u16,
    hide_local_pointer: bool,
    separate_pointer: bool,
    tiles: Vec<Arc<RdpTile>>,
    copied: Vec<bool>,
    audit: Option<SnapshotAudit>,
}

#[derive(Default)]
pub(super) struct SnapshotAudit {
    pub captures: u64,
    pub checked_tiles: u64,
    pub mismatched_tiles: u64,
}

impl FrameSnapshot {
    pub fn separate_pointer(&self) -> bool {
        self.separate_pointer
    }

    pub fn with_separate_pointer(mut self, enabled: bool) -> Self {
        self.separate_pointer = enabled;
        self
    }

    pub fn with_audit(enabled: bool) -> Self {
        Self {
            audit: enabled.then(SnapshotAudit::default),
            ..Self::default()
        }
    }

    pub fn take_audit(&mut self) -> Option<SnapshotAudit> {
        self.audit.as_mut().map(std::mem::take)
    }

    pub fn invalidate(&mut self) {
        self.size = (0, 0);
        self.tiles.clear();
        self.copied.clear();
    }

    pub fn capture(
        &mut self,
        session: &mut rustrdp::Session,
        completed: Option<RdpFrame>,
        skip_identical_damage: bool,
    ) -> Result<Option<RdpFrame>> {
        let graphics = session.graphics();
        let bits_per_pixel = session.info().color_depth();
        let metadata_changed = self.update_metadata(graphics, bits_per_pixel);
        let has_damage = !graphics.damage_regions().is_empty();
        let mut frame = match completed {
            // END already captured these pixels. Later pointer visibility and
            // RemoteApp window orders can change without desktop damage.
            Some(mut frame) if !has_damage => {
                frame.hide_local_pointer = self.hide_local_pointer;
                frame.bits_per_pixel = self.bits_per_pixel;
                frame
            }
            completed => {
                let changed = self.update_graphics(graphics)?;
                if skip_identical_damage
                    && has_damage
                    && completed.is_none()
                    && !metadata_changed
                    && !changed
                {
                    session.take_graphics_damage();
                    return Ok(None);
                }
                self.frame(None)
            }
        };
        session.take_graphics_damage();
        frame.remote_windows = session.remote_windows();
        Ok(Some(frame))
    }

    pub fn capture_completed(
        &mut self,
        completed: rustrdp::GraphicsFrame<'_>,
    ) -> Result<Option<RdpFrame>> {
        let graphics = completed.graphics;
        let metadata_changed = self.update_metadata(graphics, completed.bits_per_pixel);
        let pixels_changed = (completed.damage.is_some()
            || self.size != (graphics.width(), graphics.height()))
            && self.update_graphics(graphics)?;
        if !metadata_changed
            && !pixels_changed
            && completed
                .acknowledgement
                .as_ref()
                .is_none_or(|token| !token.requires_presentation())
        {
            return Ok(None);
        }
        Ok(Some(self.frame(completed.acknowledgement)))
    }

    fn update_metadata(&mut self, graphics: &rustrdp::graphics::Graphics, depth: u16) -> bool {
        let hide = graphics.hide_local_pointer();
        // Desktop pointer updates reach the UI independently. Keep the latest
        // value in published frames for consumers attaching before that update.
        let changed = self.bits_per_pixel != depth
            || (!self.separate_pointer && self.hide_local_pointer != hide);
        self.bits_per_pixel = depth;
        self.hide_local_pointer = hide;
        changed
    }

    fn update_graphics(&mut self, graphics: &rustrdp::graphics::Graphics) -> Result<bool> {
        self.update(
            graphics.width(),
            graphics.height(),
            graphics.pixels(),
            graphics.damage_regions(),
        )
    }

    fn frame(&self, acknowledgement: Option<rustrdp::FrameToken>) -> RdpFrame {
        RdpFrame {
            remote_windows: Vec::new(),
            sequence: 0,
            published_at: std::time::Instant::now(),
            acknowledgement,
            width: self.size.0,
            height: self.size.1,
            bits_per_pixel: self.bits_per_pixel,
            tiles: self.tiles.clone(),
            hide_local_pointer: self.hide_local_pointer,
        }
    }

    fn update(
        &mut self,
        width: u16,
        height: u16,
        pixels: &[u8],
        damage: &[Damage],
    ) -> Result<bool> {
        if width == 0
            || height == 0
            || usize::from(width)
                .checked_mul(usize::from(height))
                .and_then(|size| size.checked_mul(4))
                != Some(pixels.len())
        {
            return Err(RdpError::Protocol("desktop snapshot pixel buffer"));
        }
        if self.size != (width, height) {
            self.tiles.clear();
            for y in (0..height).step_by(usize::from(RDP_TILE_SIZE)) {
                for x in (0..width).step_by(usize::from(RDP_TILE_SIZE)) {
                    let mut tile = RdpTile {
                        x,
                        y,
                        width: RDP_TILE_SIZE.min(width - x),
                        height: RDP_TILE_SIZE.min(height - y),
                        pixels: Vec::new(),
                    };
                    tile.pixels = tile.read_pixels(width, pixels);
                    self.tiles.push(Arc::new(tile));
                }
            }
            self.size = (width, height);
            self.copied.resize(self.tiles.len(), false);
            return Ok(true);
        }
        if let Some(audit) = &mut self.audit {
            audit.captures = audit.captures.saturating_add(1);
            for tile in &self.tiles {
                if damage
                    .iter()
                    .any(|&region| tile.intersection(region).is_some())
                {
                    continue;
                }
                audit.checked_tiles = audit.checked_tiles.saturating_add(1);
                if !tile.matches_pixels(width, pixels, tile.bounds()) {
                    audit.mismatched_tiles = audit.mismatched_tiles.saturating_add(1);
                }
            }
        }
        if damage.is_empty() {
            return Ok(false);
        }
        self.copied.fill(false);
        let columns = usize::from(width.div_ceil(RDP_TILE_SIZE));
        let mut updated = false;
        for &region in damage {
            let right = region.x.saturating_add(region.width).min(width);
            let bottom = region.y.saturating_add(region.height).min(height);
            if region.x >= right || region.y >= bottom {
                continue;
            }
            let tile_columns = region.x / RDP_TILE_SIZE..right.div_ceil(RDP_TILE_SIZE);
            for y in region.y / RDP_TILE_SIZE..bottom.div_ceil(RDP_TILE_SIZE) {
                for x in tile_columns.clone() {
                    let index = usize::from(y) * columns + usize::from(x);
                    let tile = &mut self.tiles[index];
                    if !self.copied[index]
                        && let Some(replacement) = tile.capture_change(width, pixels, region)
                    {
                        // A replacement includes every change to this tile in this snapshot.
                        *tile = Arc::new(replacement);
                        self.copied[index] = true;
                        updated = true;
                    }
                }
            }
        }
        Ok(updated)
    }
}

impl RdpTile {
    fn capture_change(&self, width: u16, pixels: &[u8], region: Damage) -> Option<Self> {
        let clip = self.intersection(region)?;
        (!self.matches_pixels(width, pixels, clip)).then(|| Self {
            pixels: self.read_pixels(width, pixels),
            ..*self
        })
    }

    fn bounds(&self) -> Damage {
        Damage {
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
        }
    }

    fn intersection(&self, region: Damage) -> Option<Damage> {
        #[cfg(test)]
        TILE_INTERSECTIONS.update(|count| count + 1);
        let x = self.x.max(region.x);
        let y = self.y.max(region.y);
        let right = (self.x + self.width).min(region.x.saturating_add(region.width));
        let bottom = (self.y + self.height).min(region.y.saturating_add(region.height));
        (x < right && y < bottom).then(|| Damage {
            x,
            y,
            width: right - x,
            height: bottom - y,
        })
    }

    fn matches_pixels(&self, desktop_width: u16, pixels: &[u8], region: Damage) -> bool {
        let local = Damage {
            x: region.x - self.x,
            y: region.y - self.y,
            ..region
        };
        region_rows(pixels, desktop_width, region)
            .zip(region_rows(&self.pixels, self.width, local))
            .all(|(source, previous)| {
                #[cfg(test)]
                COMPARED_BYTES.set(COMPARED_BYTES.get() + source.len());
                source == previous
            })
    }

    fn read_pixels(&self, desktop_width: u16, pixels: &[u8]) -> Vec<u8> {
        let mut copied = Vec::with_capacity(usize::from(self.width) * usize::from(self.height) * 4);
        for row in region_rows(pixels, desktop_width, self.bounds()) {
            copied.extend_from_slice(row);
        }
        copied
    }
}

fn region_rows(pixels: &[u8], width: u16, region: Damage) -> impl Iterator<Item = &[u8]> {
    let stride = usize::from(width) * 4;
    let row_bytes = usize::from(region.width) * 4;
    let start = usize::from(region.y) * stride + usize::from(region.x) * 4;
    (0..usize::from(region.height)).map(move |row| {
        let offset = start + row * stride;
        &pixels[offset..offset + row_bytes]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_snapshot_buffers_fail_before_mutating_cached_tiles() {
        let mut snapshot = FrameSnapshot::default();
        snapshot.update(1, 1, &[1, 2, 3, 255], &[]).unwrap();
        let original = snapshot.tiles[0].clone();
        for (width, height, pixels) in [(2, 2, &[0; 4][..]), (0, 1, &[][..]), (1, 0, &[][..])] {
            assert!(snapshot.update(width, height, pixels, &[]).is_err());
            assert_eq!(snapshot.size, (1, 1));
            assert!(Arc::ptr_eq(&snapshot.tiles[0], &original));
        }
    }

    #[test]
    fn separate_cursor_keeps_desktop_tiles_shared_through_repeated_motion() {
        for composed in [true, false] {
            let mut session = super::super::input_worker::test_session();
            session.set_pointer_composition(composed);
            // Synthetic 1x1 white color pointer, using a real fast-path update.
            let mut shape = Vec::new();
            for value in [0u16, 0, 0, 1, 1, 2, 4] {
                shape.extend(value.to_le_bytes());
            }
            shape.extend([255, 255, 255, 0, 0, 0]);
            let mut packet = vec![0, (shape.len() + 5) as u8, 9];
            packet.extend((shape.len() as u16).to_le_bytes());
            packet.extend(shape);
            session.process(&packet).unwrap();
            let mut snapshot = FrameSnapshot::default();
            let mut previous = snapshot
                .capture(&mut session, None, false)
                .unwrap()
                .unwrap();
            let mut copied_bytes = 0;
            for x in 1..=300 {
                session.input(rustrdp::Input::Pointer { x, y: 20 }).unwrap();
                let next = snapshot
                    .capture(&mut session, None, false)
                    .unwrap()
                    .unwrap();
                for (old, new) in previous.tiles.iter().zip(&next.tiles) {
                    if !Arc::ptr_eq(old, new) {
                        copied_bytes += new.pixels.len();
                    }
                }
                previous = next;
            }
            if composed {
                assert_eq!(copied_bytes, 300 * 320 * 200 * 4);
            } else {
                assert_eq!(copied_bytes, 0);
            }
        }
    }

    const INTERVAL: Duration = Duration::from_nanos(16_666_667);

    #[test]
    fn steady_updates_do_not_wait_an_extra_frame() {
        let start = Instant::now();
        let mut clock = FrameClock::new(INTERVAL, start);
        assert!(clock.is_due(start));
        for frame in 0..120 {
            let now = start + INTERVAL * frame;
            clock.dirty(now);
            assert_eq!(clock.deadline(), Some(now));
            assert!(clock.is_due(now));
            clock.published(now);
            assert_eq!(clock.deadline(), None);
        }
    }

    #[test]
    fn burst_updates_coalesce_without_postponing_the_deadline() {
        let now = Instant::now();
        let mut clock = FrameClock::new(INTERVAL, now);
        clock.published(now);
        clock.dirty(now + Duration::from_millis(1));
        clock.dirty(now + Duration::from_millis(12));
        assert_eq!(clock.deadline(), Some(now + INTERVAL));
        assert!(!clock.is_due(now + Duration::from_millis(12)));
        assert!(clock.is_due(now + INTERVAL));
    }

    #[test]
    fn pointer_redraw_does_not_delay_a_completed_server_frame() {
        let now = Instant::now();
        let mut clock = FrameClock::new(INTERVAL, now);
        clock.published(now); // Local pointer only.
        let received = now + Duration::from_millis(1);
        clock.graphics_dirty(received);
        assert!(clock.is_due(received));
        clock.published(received);
        clock.dirty(received + Duration::from_millis(1));
        assert_eq!(clock.deadline(), Some(received + INTERVAL));
        clock.published(received + INTERVAL); // Another local pointer only.
        clock.graphics_dirty(received + INTERVAL + Duration::from_millis(1));
        assert!(clock.is_due(received + INTERVAL + Duration::from_millis(1)));
    }

    #[test]
    fn server_frames_keep_the_configured_rate_despite_pointer_updates() {
        let now = Instant::now();
        let mut clock = FrameClock::new(INTERVAL, now);
        clock.graphics_dirty(now);
        clock.published(now);
        for millis in 1..16 {
            clock.dirty(now + Duration::from_millis(millis));
            clock.graphics_dirty(now + Duration::from_millis(millis));
            assert_eq!(clock.deadline(), Some(now + INTERVAL));
            assert!(!clock.is_due(now + Duration::from_millis(millis)));
        }
        clock.published(now + INTERVAL);
        clock.suspend();
        clock.graphics_dirty(now + INTERVAL + Duration::from_millis(1));
        assert_eq!(clock.deadline(), Some(now + INTERVAL * 2));
    }

    #[test]
    fn timer_rounding_does_not_accumulate_into_a_lower_refresh_rate() {
        let start = Instant::now();
        let mut clock = FrameClock::new(INTERVAL, start);
        clock.published(start);
        for frame in 1..=120 {
            let expected = start + INTERVAL * frame;
            clock.dirty(expected - Duration::from_millis(10));
            assert_eq!(clock.deadline(), Some(expected));
            clock.published(expected + Duration::from_millis(1));
        }
    }

    #[test]
    fn late_processing_drops_missed_ticks_without_a_publication_burst() {
        let start = Instant::now();
        let mut clock = FrameClock::new(INTERVAL, start);
        let resumed = start + INTERVAL * 10;
        clock.published(resumed);
        clock.dirty(resumed);
        assert_eq!(clock.deadline(), Some(resumed + INTERVAL));
        assert!(!clock.is_due(resumed));
    }

    #[test]
    fn idle_or_slow_frames_publish_immediately_without_catch_up() {
        let now = Instant::now();
        let mut clock = FrameClock::new(INTERVAL, now);
        clock.published(now);
        let later = now + Duration::from_secs(1);
        clock.dirty(later);
        assert_eq!(clock.deadline(), Some(later));
        clock.published(later);
        assert!(!clock.is_due(later + INTERVAL * 10));
        clock.dirty(later + Duration::from_millis(40));
        assert!(clock.is_due(later + Duration::from_millis(40)));
    }

    #[test]
    fn suspension_discards_pending_publication() {
        let now = Instant::now();
        let mut clock = FrameClock::new(INTERVAL, now);
        clock.suspend();
        assert!(!clock.is_due(now));
        clock.dirty(now + INTERVAL);
        assert!(clock.is_due(now + INTERVAL));
    }

    #[test]
    fn tiles_copy_packed_rows_and_clip_desktop_edges() {
        let width = RDP_TILE_SIZE + 1;
        let pixels: Vec<u8> = (0..usize::from(width) * 2 * 4)
            .map(|value| (value % 251) as u8)
            .collect();
        let mut snapshot = FrameSnapshot::default();
        snapshot.update(width, 2, &pixels, &[]).unwrap();
        assert_eq!(snapshot.tiles.len(), 2);
        let first = &snapshot.tiles[0];
        let edge = &snapshot.tiles[1];
        assert_eq!(
            (first.x, first.y, first.width, first.height),
            (0, 0, RDP_TILE_SIZE, 2)
        );
        assert_eq!(
            (edge.x, edge.y, edge.width, edge.height),
            (RDP_TILE_SIZE, 0, 1, 2)
        );
        let stride = usize::from(width) * 4;
        assert_eq!(
            first.pixels,
            [&pixels[..stride - 4], &pixels[stride..stride * 2 - 4]].concat()
        );
        assert_eq!(
            edge.pixels,
            [&pixels[stride - 4..stride], &pixels[stride * 2 - 4..]].concat()
        );
    }

    #[test]
    fn snapshots_share_unchanged_tiles_and_survive_skipped_frames() {
        let width = RDP_TILE_SIZE * 3;
        let mut pixels = vec![0; usize::from(width) * 4];
        let mut snapshot = FrameSnapshot::default();
        snapshot.update(width, 1, &pixels, &[]).unwrap();
        let initial = snapshot.tiles.clone();
        pixels[0] = 1;
        snapshot
            .update(
                width,
                1,
                &pixels,
                &[Damage {
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1,
                }],
            )
            .unwrap();
        let skipped = snapshot.tiles.clone();
        assert!(!Arc::ptr_eq(&initial[0], &skipped[0]));
        assert!(Arc::ptr_eq(&initial[1], &skipped[1]));
        assert!(Arc::ptr_eq(&initial[2], &skipped[2]));
        pixels[usize::from(RDP_TILE_SIZE * 2) * 4] = 2;
        snapshot
            .update(
                width,
                1,
                &pixels,
                &[Damage {
                    x: RDP_TILE_SIZE * 2,
                    y: 0,
                    width: 1,
                    height: 1,
                }],
            )
            .unwrap();
        assert!(Arc::ptr_eq(&skipped[0], &snapshot.tiles[0]));
        assert!(Arc::ptr_eq(&initial[1], &snapshot.tiles[1]));
        assert_eq!(snapshot.tiles[0].pixels[0], 1);
        assert_eq!(snapshot.tiles[2].pixels[0], 2);
        assert_eq!(initial[0].pixels[0], 0);
        assert_eq!(skipped[2].pixels[0], 0);
    }

    #[test]
    fn damage_audit_detects_only_mismatches_outside_damage_without_changing_snapshot() {
        let width = RDP_TILE_SIZE * 3;
        let mut pixels = vec![0; usize::from(width) * 4];
        let mut snapshot = FrameSnapshot::with_audit(true);
        snapshot.update(width, 1, &pixels, &[]).unwrap();
        pixels[0] = 1;
        pixels[usize::from(RDP_TILE_SIZE * 2) * 4] = 2;
        snapshot
            .update(
                width,
                1,
                &pixels,
                &[Damage {
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1,
                }],
            )
            .unwrap();
        let audit = snapshot.take_audit().unwrap();
        assert_eq!(
            (audit.captures, audit.checked_tiles, audit.mismatched_tiles),
            (1, 2, 1)
        );
        assert_eq!(snapshot.tiles[0].pixels[0], 1);
        assert_eq!(snapshot.tiles[2].pixels[0], 0);
        snapshot.update(width, 1, &pixels, &[]).unwrap();
        let audit = snapshot.take_audit().unwrap();
        assert_eq!(
            (audit.captures, audit.checked_tiles, audit.mismatched_tiles),
            (1, 3, 1)
        );
        let audit = snapshot.take_audit().unwrap();
        assert_eq!(
            (audit.captures, audit.checked_tiles, audit.mismatched_tiles),
            (0, 0, 0)
        );
        assert!(FrameSnapshot::with_audit(false).take_audit().is_none());
    }

    #[test]
    fn unchanged_pixels_inside_damage_keep_their_tiles() {
        let width = RDP_TILE_SIZE * 3;
        let mut pixels = vec![0; usize::from(width) * 4];
        let mut snapshot = FrameSnapshot::default();
        snapshot.update(width, 1, &pixels, &[]).unwrap();
        let initial = snapshot.tiles.clone();
        pixels[0] = 1;
        pixels[usize::from(width) * 4 - 1] = 2;
        let full = &[Damage {
            x: 0,
            y: 0,
            width,
            height: 1,
        }];
        snapshot.update(width, 1, &pixels, full).unwrap();
        assert!(Arc::ptr_eq(&initial[1], &snapshot.tiles[1]));
        let changed = snapshot.tiles.clone();
        snapshot.update(width, 1, &pixels, full).unwrap();
        snapshot.update(width, 1, &pixels, &[]).unwrap();
        for (before, after) in changed.iter().zip(&snapshot.tiles) {
            assert!(Arc::ptr_eq(before, after));
        }
    }

    #[test]
    fn repeated_sparse_updates_compare_only_the_damaged_pixels() {
        let width = RDP_TILE_SIZE + 7;
        let height = RDP_TILE_SIZE + 3;
        let pixels = vec![23; usize::from(width) * usize::from(height) * 4];
        let mut snapshot = FrameSnapshot::default();
        snapshot.update(width, height, &pixels, &[]).unwrap();
        let previous = snapshot.tiles.clone();
        // The first two regions share a tile but leave hundreds of rows between
        // them. The last crosses both tile boundaries into clipped edge tiles.
        let damage = [
            Damage {
                x: 3,
                y: 1,
                width: 1,
                height: 1,
            },
            Damage {
                x: 498,
                y: 493,
                width: 1,
                height: 1,
            },
            Damage {
                x: RDP_TILE_SIZE - 1,
                y: RDP_TILE_SIZE - 1,
                width: 3,
                height: 2,
            },
        ];
        COMPARED_BYTES.set(0);
        TILE_INTERSECTIONS.set(0);
        snapshot.update(width, height, &pixels, &damage).unwrap();
        assert!(
            previous
                .iter()
                .zip(&snapshot.tiles)
                .all(|(a, b)| Arc::ptr_eq(a, b))
        );
        assert_eq!(COMPARED_BYTES.get(), (1 + 1 + 3 * 2) * 4);
        assert_eq!(TILE_INTERSECTIONS.get(), 1 + 1 + 4);
    }

    #[test]
    fn completed_frames_publish_color_depth_and_pointer_changes_with_identical_pixels() {
        let mut session = crate::rdp::input_worker::test_session();
        let mut snapshot = FrameSnapshot::default();
        let initial = snapshot
            .capture(&mut session, None, false)
            .unwrap()
            .unwrap();
        let changed_depth = if initial.bits_per_pixel == 16 { 32 } else { 16 };
        let mut capture = |session: &rustrdp::Session| {
            snapshot
                .capture_completed(rustrdp::GraphicsFrame {
                    id: 1,
                    bits_per_pixel: changed_depth,
                    graphics: session.graphics(),
                    damage: None,
                    acknowledgement: None,
                })
                .unwrap()
        };
        let frame = capture(&session).expect("updated desktop color depth");
        assert_eq!(frame.bits_per_pixel, changed_depth);
        let hidden = frame.hide_local_pointer;
        let pointer_order = if hidden { 6 } else { 5 };
        session.process(&[0, 5, pointer_order, 0, 0]).unwrap();
        let frame = capture(&session).expect("updated pointer visibility");
        assert_eq!(frame.hide_local_pointer, !hidden);
        assert!(capture(&session).is_none());
        assert!(
            initial
                .tiles
                .iter()
                .zip(&frame.tiles)
                .all(|(a, b)| Arc::ptr_eq(a, b))
        );
    }

    #[test]
    fn resizing_rebuilds_tiles_even_with_the_same_pixel_count() {
        let mut snapshot = FrameSnapshot::default();
        snapshot.update(2, 1, &[1; 8], &[]).unwrap();
        let old = snapshot.tiles[0].clone();
        snapshot.update(1, 2, &[2; 8], &[]).unwrap();
        assert_eq!(snapshot.tiles.len(), 1);
        assert_eq!((snapshot.tiles[0].width, snapshot.tiles[0].height), (1, 2));
        assert!(!Arc::ptr_eq(&old, &snapshot.tiles[0]));
        assert_eq!(snapshot.tiles[0].pixels, [2; 8]);
    }

    #[test]
    fn bottom_right_damage_changes_only_the_clipped_corner_tile() {
        let side = RDP_TILE_SIZE + 1;
        let mut pixels = vec![0; usize::from(side) * usize::from(side) * 4];
        let mut snapshot = FrameSnapshot::default();
        snapshot.update(side, side, &pixels, &[]).unwrap();
        let initial = snapshot.tiles.clone();
        let corner = pixels.len() - 4;
        pixels[corner..].copy_from_slice(&[1, 2, 3, 255]);
        let damage = Damage {
            x: side - 1,
            y: side - 1,
            width: u16::MAX,
            height: u16::MAX,
        };
        TILE_INTERSECTIONS.set(0);
        snapshot
            .update(
                side,
                side,
                &pixels,
                &[
                    damage,
                    damage,
                    Damage { x: side, ..damage },
                    Damage { width: 0, ..damage },
                ],
            )
            .unwrap();
        assert_eq!(snapshot.tiles.len(), 4);
        assert_eq!(TILE_INTERSECTIONS.get(), 1);
        for (before, after) in initial.iter().zip(&snapshot.tiles).take(3) {
            assert!(Arc::ptr_eq(before, after));
        }
        assert_eq!(snapshot.tiles[3].pixels, [1, 2, 3, 255]);
        assert_eq!(initial[3].pixels, [0; 4]);
    }

    #[test]
    fn full_damage_replaces_pixels_after_a_same_size_reset() {
        let mut snapshot = FrameSnapshot::default();
        snapshot.update(2, 1, &[1; 8], &[]).unwrap();
        let old = snapshot.tiles[0].clone();
        snapshot
            .update(
                2,
                1,
                &[0; 8],
                &[Damage {
                    x: 0,
                    y: 0,
                    width: 2,
                    height: 1,
                }],
            )
            .unwrap();
        assert!(!Arc::ptr_eq(&old, &snapshot.tiles[0]));
        assert_eq!(snapshot.tiles[0].pixels, [0; 8]);
    }
}
