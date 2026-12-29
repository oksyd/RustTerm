use std::{
    sync::{Arc, Weak},
    time::Duration,
};

use rustrdp::graphics::Damage;
use tokio::time::Instant;

mod pixels;
use pixels::Regions;
pub use pixels::{TileBase, TilePixels};

use super::{RDP_TILE_SIZE, RdpError, RdpFrame, RdpTile, Result};

#[cfg(test)]
thread_local! {
    static COMPARED_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static COPIED_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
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

    pub fn set_interval(&mut self, interval: Duration) {
        if self.interval == interval {
            return;
        }
        // Preserve the last scheduled slots. Changing refresh must neither
        // restart the wait from now nor wake an idle or suspended desktop.
        let old = std::mem::replace(&mut self.interval, interval);
        let retime = |next: Instant| next - old + interval;
        self.next_allowed = self.next_allowed.map(retime);
        self.next_graphics = self.next_graphics.map(retime);
        if self.deadline.is_some() {
            let next = if self.graphics_pending {
                self.next_graphics
            } else {
                self.next_allowed
            };
            self.deadline = next.or(self.deadline);
        }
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
            // A late frame is due immediately but still occupies its scheduled
            // slot. After an idle gap, published() starts a fresh interval.
            self.deadline = Some(self.next_graphics.unwrap_or(now));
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
    published: Weak<RdpFrame>,
    copied: Vec<Option<CopyExtent>>,
    audit: Option<SnapshotAudit>,
}

/// The working snapshot already owns the pixels at END. The protocol decoder
/// writes to a separate framebuffer until the next capture or publication.
pub(super) struct CompletedFrame {
    pub acknowledgement: Option<rustrdp::FrameToken>,
}

#[derive(Clone, Copy)]
enum CopyExtent {
    Region,
    Tile,
    Pending(Regions),
}

fn enclosing(left: Damage, right: Damage) -> Damage {
    let x = left.x.min(right.x);
    let y = left.y.min(right.y);
    Damage {
        x,
        y,
        width: (left.x + left.width).max(right.x + right.width) - x,
        height: (left.y + left.height).max(right.y + right.height) - y,
    }
}

#[derive(Default)]
pub(super) struct SnapshotAudit {
    pub captures: u64,
    pub checked_tiles: u64,
    pub mismatched_tiles: u64,
}

impl RdpFrame {
    pub(super) fn attach_windows(&mut self, session: &rustrdp::Session) {
        self.remote_windows = session.remote_windows();
        if self.remote_windows.iter().any(|w| w.image.is_some()) {
            self.hide_local_pointer = matches!(
                session.graphics().pointer().image,
                rustrdp::graphics::Pointer::Hidden
            );
        }
    }
}

impl FrameSnapshot {
    pub fn separate_pointer(&self) -> bool {
        self.separate_pointer
    }

    pub fn matches_format(&self, frame: &RdpFrame) -> bool {
        self.size == (frame.width, frame.height) && self.bits_per_pixel == frame.bits_per_pixel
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

    pub fn record_publication(&mut self, frame: &Arc<RdpFrame>) {
        if self.separate_pointer {
            self.published = Arc::downgrade(frame);
        }
    }

    /// Only coalesced updates can restore a previously published set of tiles.
    pub fn restored_output(&self, receipt: Option<&rustrdp::FrameToken>) -> bool {
        receipt.is_none_or(|token| !token.requires_presentation())
            && self.published.upgrade().is_some_and(|frame| {
                self.matches_format(&frame)
                    && self.hide_local_pointer == frame.hide_local_pointer
                    && self.tiles.len() == frame.tiles.len()
                    && self
                        .tiles
                        .iter()
                        .zip(&frame.tiles)
                        .all(|(a, b)| Arc::ptr_eq(a, b))
            })
    }

    pub fn invalidate(&mut self) {
        self.size = (0, 0);
        self.tiles.clear();
        self.copied.clear();
        self.published = Weak::new();
    }

    pub fn capture(
        &mut self,
        session: &mut rustrdp::Session,
        completed: Option<CompletedFrame>,
        skip_unchanged_output: bool,
    ) -> Result<Option<RdpFrame>> {
        let graphics = session.graphics();
        let bits_per_pixel = session.info().color_depth();
        let metadata_changed = self.update_metadata(graphics, bits_per_pixel);
        let has_damage = !graphics.damage_regions().is_empty();
        let acknowledgement = match completed {
            // END already captured these pixels. Later pointer visibility and
            // RemoteApp window orders can change without desktop damage.
            Some(frame) if !has_damage => frame.acknowledgement,
            completed => {
                let changed = self.update_graphics(graphics)?;
                if skip_unchanged_output
                    && match completed {
                        Some(frame) => self.restored_output(frame.acknowledgement.as_ref()),
                        None if has_damage => !metadata_changed && !changed,
                        // A display tick can outlive an order that produced no damage.
                        // Only skip it if this snapshot is already on the display channel.
                        None => self.restored_output(None),
                    }
                {
                    session.take_graphics_damage();
                    return Ok(None);
                }
                None
            }
        };
        session.take_graphics_damage();
        let mut frame = self.frame(acknowledgement);
        frame.attach_windows(session);
        Ok(Some(frame))
    }

    pub fn capture_completed(
        &mut self,
        completed: rustrdp::GraphicsFrame<'_>,
    ) -> Result<Option<CompletedFrame>> {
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
                .is_none_or(|token| self.separate_pointer && !token.requires_presentation())
        {
            return Ok(None);
        }
        Ok(Some(CompletedFrame {
            acknowledgement: completed.acknowledgement,
        }))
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

    pub fn frame(&self, acknowledgement: Option<rustrdp::FrameToken>) -> RdpFrame {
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
                        pixels: TilePixels::default(),
                    };
                    tile.pixels = tile.read_pixels(width, pixels).into();
                    self.tiles.push(Arc::new(tile));
                }
            }
            self.size = (width, height);
            self.copied.resize(self.tiles.len(), None);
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
                if tile
                    .first_changed_row(width, pixels, tile.bounds())
                    .is_some()
                {
                    audit.mismatched_tiles = audit.mismatched_tiles.saturating_add(1);
                }
            }
        }
        if damage.is_empty() {
            return Ok(false);
        }
        self.copied.fill(None);
        let published = self
            .published
            .upgrade()
            .filter(|frame| (frame.width, frame.height) == self.size);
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
                    let copied = &mut self.copied[index];
                    if matches!(copied, Some(CopyExtent::Tile)) {
                        continue;
                    }
                    if let Some(CopyExtent::Pending(area)) = copied {
                        let tile = &self.tiles[index];
                        if let Some(clip) = tile.intersection(region)
                            && let Some(change) = tile.changed_region(width, pixels, clip)
                        {
                            area.add(change);
                            if area.as_slice() == [tile.bounds()] {
                                self.tiles[index].replace_pixels(width, pixels, *area);
                                *copied = Some(CopyExtent::Tile);
                            }
                        }
                        continue;
                    }
                    // The first changed region checks the whole tile for a return
                    // to its published pixels. Later regions only need a patch.
                    let displayed = published.as_ref().filter(|_| copied.is_none());
                    if let Some(extent) = self.tiles[index].capture_change(
                        width,
                        pixels,
                        region,
                        displayed.map(|frame| &frame.tiles[index]),
                    ) {
                        *copied = Some(extent);
                        updated = true;
                    }
                }
            }
        }
        // Shared tiles are immutable. Capture each affected tile once, even
        // when the frame carried many adjacent rectangles.
        for (tile, extent) in self.tiles.iter_mut().zip(&self.copied) {
            if let Some(CopyExtent::Pending(area)) = *extent {
                tile.replace_pixels(width, pixels, area);
            }
        }
        Ok(updated)
    }
}

impl RdpTile {
    fn replace_pixels(self: &mut Arc<Self>, width: u16, pixels: &[u8], change: Regions) {
        let data = self
            .pixels
            .updated(self.bounds(), change, width, pixels)
            .unwrap_or_else(|| self.read_pixels(width, pixels).into());
        *self = Arc::new(Self {
            pixels: data,
            ..**self
        });
    }

    fn changed_region(&self, width: u16, pixels: &[u8], clip: Damage) -> Option<Damage> {
        let changed = self.first_changed_row(width, pixels, clip)?;
        Some(Damage {
            height: clip.height - (changed.y - clip.y),
            ..changed
        })
    }

    fn capture_change(
        self: &mut Arc<Self>,
        width: u16,
        pixels: &[u8],
        region: Damage,
        published: Option<&Arc<Self>>,
    ) -> Option<CopyExtent> {
        let clip = self.intersection(region)?;
        let change = self.changed_region(width, pixels, clip)?;
        // Several completed frames can share one local publication interval. If
        // they restore a tile, retain its displayed texture and pixel buffer.
        if let Some(published) = published
            && !Arc::ptr_eq(self, published)
            // This row differs from the working snapshot. Check it first so a
            // new local change can rule out restoring the tile without scanning it.
            && published.first_changed_row(width, pixels, Damage { height: 1, ..change }).is_none()
            && published.first_changed_row(width, pixels, self.bounds()).is_none()
        {
            *self = Arc::clone(published);
        } else {
            let bounds = self.bounds();
            if let Some(target) = Arc::get_mut(self).and_then(|tile| tile.pixels.writable()) {
                Self::write_region(target, bounds, width, pixels, change);
                if clip != bounds {
                    return Some(CopyExtent::Region);
                }
            } else if change != bounds {
                return Some(CopyExtent::Pending(Regions::new(change)));
            } else {
                self.replace_pixels(width, pixels, Regions::new(change));
            }
        }
        Some(CopyExtent::Tile)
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

    fn first_changed_row(
        &self,
        desktop_width: u16,
        pixels: &[u8],
        region: Damage,
    ) -> Option<Damage> {
        let stride = usize::from(self.width) * 4;
        let start = usize::from(region.y - self.y) * stride + usize::from(region.x - self.x) * 4;
        region_rows(pixels, desktop_width, region)
            .enumerate()
            .position(|(i, source)| !self.pixels.matches_row(start + i * stride, source))
            .map(|row| Damage {
                y: region.y + row as u16,
                height: 1,
                ..region
            })
    }

    fn read_pixels(&self, desktop_width: u16, pixels: &[u8]) -> Vec<u8> {
        let mut copied = Vec::with_capacity(usize::from(self.width) * usize::from(self.height) * 4);
        for row in region_rows(pixels, desktop_width, self.bounds()) {
            copied.extend_from_slice(row);
        }
        #[cfg(test)]
        COPIED_BYTES.update(|n| n + copied.len());
        copied
    }

    fn write_region(
        target: &mut [u8],
        bounds: Damage,
        desktop_width: u16,
        pixels: &[u8],
        region: Damage,
    ) {
        let stride = usize::from(bounds.width) * 4;
        let start =
            usize::from(region.y - bounds.y) * stride + usize::from(region.x - bounds.x) * 4;
        let dest = target[start..].chunks_mut(stride);
        for (source, target) in region_rows(pixels, desktop_width, region).zip(dest) {
            target[..source.len()].copy_from_slice(source);
            #[cfg(test)]
            COPIED_BYTES.update(|n| n + source.len());
        }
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
    fn refresh_changes_retime_pending_graphics_without_consuming_idle_slots() {
        let start = Instant::now();
        let mut clock = FrameClock::new(INTERVAL, start);
        clock.graphics_dirty(start);
        clock.published(start);
        clock.set_interval(INTERVAL * 2);
        assert_eq!(clock.deadline(), None);
        clock.graphics_dirty(start);
        assert_eq!(clock.deadline(), Some(start + INTERVAL * 2));
        clock.set_interval(INTERVAL / 2);
        assert_eq!(clock.deadline(), Some(start + INTERVAL / 2));
        clock.set_interval(INTERVAL);
        assert_eq!(clock.deadline(), Some(start + INTERVAL));

        clock.suspend();
        clock.set_interval(INTERVAL * 4);
        assert_eq!(clock.deadline(), None);
        let resumed = start + INTERVAL * 20;
        clock.graphics_dirty(resumed);
        assert!(clock.is_due(resumed));
        clock.published(resumed);
        clock.graphics_dirty(resumed);
        assert_eq!(clock.deadline(), Some(resumed + INTERVAL * 4));
    }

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
    fn one_late_server_frame_does_not_delay_the_next_on_time_frame() {
        let start = Instant::now();
        let mut clock = FrameClock::new(INTERVAL, start);
        clock.graphics_dirty(start);
        clock.published(start);

        let late = start + INTERVAL + Duration::from_millis(8);
        clock.graphics_dirty(late);
        assert!(clock.is_due(late));
        clock.published(late);

        for tick in 2..5 {
            let on_time = start + INTERVAL * tick;
            clock.graphics_dirty(on_time);
            assert!(
                clock.is_due(on_time),
                "an on-time frame inherited an earlier delay"
            );
            clock.published(on_time);
        }

        clock.suspend();
        let after_idle = start + INTERVAL * 20;
        clock.graphics_dirty(after_idle);
        assert!(clock.is_due(after_idle));
        clock.published(after_idle);
        clock.graphics_dirty(after_idle);
        assert_eq!(clock.deadline(), Some(after_idle + INTERVAL));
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
            first.pixels[..],
            [&pixels[..stride - 4], &pixels[stride..stride * 2 - 4]].concat()
        );
        assert_eq!(
            edge.pixels[..],
            [&pixels[stride - 4..stride], &pixels[stride * 2 - 4..]].concat()
        );
    }

    #[test]
    fn shared_tile_combines_adjacent_updates_before_copying() {
        let side = RDP_TILE_SIZE;
        let mut snapshot = FrameSnapshot::default();
        let stride = usize::from(side) * 4;
        let mut pixels = vec![0; stride * usize::from(side)];
        snapshot.update(side, side, &pixels, &[]).unwrap();
        let first = snapshot.frame(None);
        let mut damage = Vec::new();
        for x in 10..30u16 {
            pixels[stride + usize::from(x) * 4] = x as u8;
            damage.push(Damage {
                x,
                y: 1,
                width: 1,
                height: 1,
            });
        }
        COPIED_BYTES.set(0);
        snapshot.update(side, side, &pixels, &damage).unwrap();
        assert_eq!(COPIED_BYTES.get(), 20 * 4);
        let next = &snapshot.tiles[0].pixels;
        assert_eq!(&*next.row(stride..2 * stride), &pixels[stride..2 * stride]);
        assert!(next.matches_row(stride, &pixels[stride..2 * stride]));
        assert_ne!(*next, first.tiles[0].pixels);
        assert!(next.packed().is_none());
        assert_eq!(first.tiles[0].pixels[stride + 40], 0);
    }

    #[test]
    fn neighboring_strokes_leave_room_for_distant_updates_in_a_shared_tile() {
        let side = RDP_TILE_SIZE;
        let mut pixels = vec![0; usize::from(side).pow(2) * 4];
        let mut snapshot = FrameSnapshot::default();
        snapshot.update(side, side, &pixels, &[]).unwrap();
        let original = snapshot.frame(None);
        let stroke = Damage {
            x: 0,
            y: 0,
            width: 2,
            height: 20,
        };
        let distant = Damage {
            x: side - 2,
            y: side - 20,
            ..stroke
        };
        let strokes = [0, 3, 6, 9].map(|x| Damage { x, ..stroke });
        let draw = |pixels: &mut [u8], rect: Damage| {
            for y in rect.y..rect.y + rect.height {
                let start = (usize::from(y) * usize::from(side) + usize::from(rect.x)) * 4;
                pixels[start..start + 8].fill(42);
            }
        };
        for rect in strokes {
            draw(&mut pixels, rect);
        }
        snapshot.update(side, side, &pixels, &strokes).unwrap();
        let before = snapshot.frame(None);
        let base = original.tiles[0].pixels.texture_base();
        let near = Damage {
            width: 11,
            ..stroke
        };
        draw(&mut pixels, distant);
        COPIED_BYTES.set(0);
        snapshot.update(side, side, &pixels, &[distant]).unwrap();
        let current = &snapshot.tiles[0];
        assert_eq!(COPIED_BYTES.get(), (11 + 2) * 20 * 4);
        assert_eq!(
            base.comparison_areas(&before.tiles[0]).collect::<Vec<_>>(),
            [near]
        );
        assert_eq!(
            base.comparison_areas(current).collect::<Vec<_>>(),
            [near, distant]
        );
        assert_eq!(current.pixels[..], pixels);
        assert_eq!(before.tiles[0].pixels.last(), Some(&0));
    }

    #[test]
    fn clipped_rows_stream_across_patch_edges_without_intermediate_copies() {
        let width = 32;
        let stride = usize::from(width) * 4;
        let mut source = [1, 2, 3, 255].repeat(32 * 16);
        let mut snapshot = FrameSnapshot::default();
        snapshot.update(width, 16, &source, &[]).unwrap();
        let original = snapshot.frame(None);
        let patch = Damage {
            x: 10,
            y: 5,
            width: 2,
            height: 4,
        };
        for y in 5..9 {
            source[y * stride + 40..y * stride + 48].fill(99);
        }
        snapshot.update(width, 16, &source, &[patch]).unwrap();
        let tile = &snapshot.tiles[0].pixels;
        COPIED_BYTES.set(0);
        let mut actual = Vec::with_capacity(stride);
        for y in 0..16 {
            for columns in [0..32, 0..10, 0..11, 10..12, 11..20, 12..32] {
                let row = y * stride;
                let span = row + columns.start * 4..row + columns.end * 4;
                actual.clear();
                tile.for_each_row_part(span.clone(), |part| actual.extend_from_slice(part));
                assert_eq!(actual, &source[span]);
            }
        }
        assert_eq!(COPIED_BYTES.get(), 0);
        assert!(tile.packed().is_none());
        assert_eq!(original.tiles[0].pixels[5 * stride + 40], 1);
    }

    #[test]
    fn skipped_tiles_compare_only_overlaid_pixels_even_when_the_base_is_restored() {
        let side = 64;
        let pixels = vec![0; usize::from(side).pow(2) * 4];
        let mut snapshot = FrameSnapshot::default();
        snapshot.update(side, side, &pixels, &[]).unwrap();
        let tile = &snapshot.tiles[0];
        let overlay = |x, width, data: &[u8]| {
            let rect = Damage {
                x,
                y: 55,
                width,
                height: 2,
            };
            tile.pixels
                .updated(tile.bounds(), Regions::new(rect), side, data)
                .unwrap()
        };
        let restored = overlay(1, 2, &pixels);
        COMPARED_BYTES.set(0);
        assert_eq!(tile.pixels, restored);
        assert_eq!(COMPARED_BYTES.get(), 2 * 2 * 4);

        let mut data = pixels.clone();
        data[(55 * usize::from(side) + 1) * 4] = 42;
        let small = overlay(1, 2, &data);
        let large = overlay(0, 4, &data);
        COMPARED_BYTES.set(0);
        assert_eq!(small, large);
        assert_eq!(COMPARED_BYTES.get(), 4 * 2 * 4);
        data[(56 * usize::from(side) + 3) * 4] = 87;
        assert_ne!(overlay(0, 4, &data), small);
        let other_side = overlay(60, 2, &pixels);
        assert_ne!(other_side, small);
        assert_ne!(small, other_side);
        assert!(
            [restored, small, large, other_side]
                .iter()
                .all(|p| p.packed().is_none())
        );
    }

    #[test]
    fn distant_edits_in_one_shared_tile_stay_sparse_across_skipped_frames() {
        let side = RDP_TILE_SIZE;
        let stride = usize::from(side) * 4;
        let mut pixels = vec![0; stride * usize::from(side)];
        let mut snapshot = FrameSnapshot::default();
        snapshot.update(side, side, &pixels, &[]).unwrap();
        let first = snapshot.frame(None);
        let a = Damage {
            x: 0,
            y: 0,
            width: 2,
            height: 20,
        };
        let b = Damage {
            x: side - 2,
            y: side - 20,
            ..a
        };
        for row in 0..20 {
            pixels[row * stride..row * stride + 8].fill(3);
            let offset = (usize::from(b.y) + row + 1) * stride;
            pixels[offset - 8..offset].fill(5);
        }
        COPIED_BYTES.set(0);
        snapshot.update(side, side, &pixels, &[b, a]).unwrap();
        assert_eq!(COPIED_BYTES.get(), 2 * 2 * 20 * 4);
        let skipped = snapshot.frame(None);
        let base = first.tiles[0].pixels.texture_base();
        assert_eq!(
            base.comparison_areas(&skipped.tiles[0]).collect::<Vec<_>>(),
            [a, b]
        );
        let intermediate = pixels.clone();
        pixels[stride - 8..stride].fill(7);
        COPIED_BYTES.set(0);
        snapshot
            .update(
                side,
                side,
                &pixels,
                &[Damage {
                    x: b.x,
                    height: 1,
                    ..a
                }],
            )
            .unwrap();
        assert_eq!(COPIED_BYTES.get(), 2 * 2 * 20 * 4 + 8);
        let current = &snapshot.tiles[0].pixels;
        let mut joined = Vec::new();
        current.for_each_row_part(4..stride - 4, |bytes| joined.extend_from_slice(bytes));
        assert_eq!(joined, pixels[4..stride - 4]);
        assert!(current.matches_row(0, &pixels[..stride]));
        assert_eq!(current.row(0..stride), &pixels[..stride]);
        assert!(current.packed().is_none());
        assert_eq!(current[..], pixels);
        assert_eq!(skipped.tiles[0].pixels[..], intermediate);
        assert!(first.tiles[0].pixels.iter().all(|&byte| byte == 0));
    }

    #[test]
    fn repeated_disjoint_edits_never_chain_or_lose_earlier_changes() {
        let side = 128u16;
        let stride = usize::from(side) * 4;
        let mut pixels = vec![0; stride * usize::from(side)];
        let mut snapshot = FrameSnapshot::default();
        snapshot.update(side, side, &pixels, &[]).unwrap();
        let first = snapshot.frame(None);
        let base = first.tiles[0].pixels.texture_base();
        for i in 0..12u16 {
            let x = i * 11;
            let y = (i % 3) * 59;
            let offset = usize::from(y) * stride + usize::from(x) * 4;
            pixels[offset] = i as u8 + 1;
            let previous = snapshot.frame(None);
            let area = Damage {
                x,
                y,
                width: 1,
                height: 1,
            };
            snapshot.update(side, side, &pixels, &[area]).unwrap();
            let next = &snapshot.tiles[0];
            assert!(base.comparison_areas(next).count() <= 4);
            assert_eq!(previous.tiles[0].pixels[offset], 0);
            assert_eq!(next.pixels[..], pixels);
        }
    }

    #[test]
    fn shared_tile_copies_only_the_changed_caret_and_survives_skipped_frames() {
        let side = RDP_TILE_SIZE;
        let mut pixels = vec![0; usize::from(side).pow(2) * 4];
        let mut snapshot = FrameSnapshot::default();
        snapshot.update(side, side, &pixels, &[]).unwrap();
        let first = snapshot.frame(None);
        let base = first.tiles[0].pixels.texture_base();
        let caret = Damage {
            x: 17,
            y: 55,
            width: 2,
            height: 20,
        };
        for row in 55..75 {
            let start = (row * usize::from(side) + 17) * 4;
            pixels[start..start + 8].fill(33);
        }
        COPIED_BYTES.set(0);
        snapshot.update(side, side, &pixels, &[caret]).unwrap();
        let copied = COPIED_BYTES.get();
        let skipped = snapshot.frame(None);
        assert_eq!(base.comparison_area(&skipped.tiles[0]), Some(caret));
        let with_caret = skipped.tiles[0].pixels.texture_base();
        assert_eq!(with_caret.comparison_area(&first.tiles[0]), Some(caret));
        let intermediate = pixels.clone();
        pixels[0] = 25;
        snapshot
            .update(
                side,
                side,
                &pixels,
                &[Damage {
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1,
                }],
            )
            .unwrap();
        let current = &snapshot.tiles[0];
        let combined = Damage {
            x: 0,
            y: 0,
            width: 19,
            height: 75,
        };
        assert_eq!(base.comparison_area(current), Some(combined));
        assert_eq!(with_caret.comparison_area(current), Some(combined));
        assert_eq!(
            TileBase::default().comparison_area(current),
            Some(current.bounds())
        );
        assert_eq!(current.pixels[..], pixels);
        assert_eq!(skipped.tiles[0].pixels[..], intermediate);
        assert!(first.tiles[0].pixels.iter().all(|&byte| byte == 0));
        assert_eq!(copied, 2 * 20 * 4);
    }

    #[test]
    fn pending_tile_copies_only_later_damage_and_leaves_the_displayed_frame_intact() {
        let width = RDP_TILE_SIZE + 3;
        let mut pixels = vec![0; usize::from(width) * 3 * 4];
        let mut snapshot = FrameSnapshot::default();
        snapshot.update(width, 3, &pixels, &[]).unwrap();
        let displayed = snapshot.frame(None);
        let first = Damage {
            x: RDP_TILE_SIZE,
            y: 0,
            width: 1,
            height: 1,
        };
        let last = Damage {
            x: width - 1,
            y: 2,
            ..first
        };
        pixels[usize::from(first.x) * 4] = 42;
        snapshot.update(width, 3, &pixels, &[first]).unwrap();

        pixels[usize::from(first.x) * 4] = 70;
        pixels[usize::from(2 * width + last.x) * 4] = 90;
        COPIED_BYTES.set(0);
        assert!(snapshot.update(width, 3, &pixels, &[first, last]).unwrap());
        let latest = snapshot.frame(None);
        assert!(Arc::ptr_eq(&displayed.tiles[0], &latest.tiles[0]));
        assert_eq!(&displayed.tiles[1].pixels[..], &[0; 36]);
        assert_eq!(latest.tiles[1].pixels[0], 70);
        assert_eq!(latest.tiles[1].pixels[32], 90);
        assert_eq!(COPIED_BYTES.get(), 8);
    }

    #[test]
    fn coalesced_sparse_changes_rule_out_the_displayed_tile_at_the_changed_row() {
        let side = RDP_TILE_SIZE;
        let mut pixels = vec![0; usize::from(side).pow(2) * 4];
        let mut snapshot = FrameSnapshot::default().with_separate_pointer(true);
        snapshot.update(side, side, &pixels, &[]).unwrap();
        let displayed = Arc::new(snapshot.frame(None));
        snapshot.record_publication(&displayed);
        let right = Damage {
            x: side - 1,
            y: side - 1,
            width: 1,
            height: 1,
        };
        let left = Damage {
            x: right.x - 1,
            ..right
        };
        let end = pixels.len();
        pixels[end - 8] = 1;
        snapshot.update(side, side, &pixels, &[left]).unwrap();
        pixels[end - 4] = 2;
        COMPARED_BYTES.set(0);
        snapshot.update(side, side, &pixels, &[right]).unwrap();
        assert_eq!(
            &snapshot.tiles[0].pixels[end - 8..],
            &[1, 0, 0, 0, 2, 0, 0, 0]
        );
        assert_eq!(COMPARED_BYTES.get(), 8);
        // A damage rectangle may start on a row that was repainted identically.
        pixels[end - 4] = 3;
        COMPARED_BYTES.set(0);
        let strip = Damage {
            y: right.y - 1,
            height: 2,
            ..right
        };
        snapshot.update(side, side, &pixels, &[strip]).unwrap();
        assert_eq!(COMPARED_BYTES.get(), 12);

        // Restoring one pixel still leaves the previous change on screen.
        pixels[end - 4] = 0;
        snapshot.update(side, side, &pixels, &[right]).unwrap();
        assert_eq!(snapshot.tiles[0].pixels[end - 8], 1);
        pixels[end - 8] = 0;
        snapshot.update(side, side, &pixels, &[left]).unwrap();
        assert!(Arc::ptr_eq(&snapshot.tiles[0], &displayed.tiles[0]));
    }

    #[test]
    fn pending_desktop_tile_skips_unchanged_rows_before_the_first_difference() {
        let side = RDP_TILE_SIZE;
        let tile = Damage {
            x: 0,
            y: 0,
            width: side,
            height: side,
        };
        let mut pixels = vec![0; usize::from(side).pow(2) * 4];
        let mut snapshot = FrameSnapshot::default().with_separate_pointer(true);
        snapshot.update(side, side, &pixels, &[]).unwrap();
        let displayed = Arc::new(snapshot.frame(None));
        snapshot.record_publication(&displayed);

        pixels[0] = 11;
        snapshot.update(side, side, &pixels, &[tile]).unwrap();
        let last = pixels.len() - 4;
        pixels[last] = 99;
        COPIED_BYTES.set(0);
        assert!(snapshot.update(side, side, &pixels, &[tile]).unwrap());
        assert_eq!(snapshot.tiles[0].pixels[..], pixels);
        assert_eq!(displayed.tiles[0].pixels[0], 0);
        assert_eq!(displayed.tiles[0].pixels[last], 0);
        assert_eq!(COPIED_BYTES.get(), usize::from(side) * 4);

        // With a partial-width rectangle the following rows and a disjoint
        // update in the same tile must both reach the snapshot.
        let corner = Damage {
            x: side - 3,
            y: side - 5,
            width: 3,
            height: 5,
        };
        pixels[last - usize::from(side) * 4] = 100;
        pixels[last] = 101;
        pixels[4] = 12;
        let other = Damage {
            x: 1,
            y: 0,
            width: 1,
            height: 1,
        };
        COPIED_BYTES.set(0);
        assert!(
            snapshot
                .update(side, side, &pixels, &[corner, other])
                .unwrap()
        );
        assert_eq!(snapshot.tiles[0].pixels[..], pixels);
        assert_eq!(COPIED_BYTES.get(), 2 * 3 * 4 + 4);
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
                .map(|completed| snapshot.frame(completed.acknowledgement))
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
        assert_eq!(snapshot.tiles[0].pixels[..], [2; 8]);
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
        assert_eq!(snapshot.tiles[3].pixels[..], [1, 2, 3, 255]);
        assert_eq!(initial[3].pixels[..], [0; 4]);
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
        assert_eq!(snapshot.tiles[0].pixels[..], [0; 8]);
    }
}
