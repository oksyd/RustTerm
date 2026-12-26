//! Keep only the newest viewport size while one terminal reflow is outstanding.
//! Input stays in the session FIFO; this coalesces geometry before admission.
use std::time::{Duration, Instant};

// Match GPUI's frame tolerance so slightly early callbacks don't halve the cadence.
const FRAME_TOLERANCE: Duration = Duration::from_millis(1);
type GridSize = (u16, u16);

pub struct ResizeScheduler {
    desired: GridSize,
    sent: GridSize,
    in_flight: bool,
    last_sent: Option<Instant>,
}
impl ResizeScheduler {
    pub fn new(size: GridSize) -> Self {
        Self {
            desired: size,
            sent: size,
            in_flight: false,
            last_sent: None,
        }
    }
    pub fn request(&mut self, size: GridSize) -> bool {
        std::mem::replace(&mut self.desired, size) != size
    }
    pub fn next(&self, now: Instant, interval: Duration) -> Option<GridSize> {
        (self.desired != self.sent
            && !self.in_flight
            && self.last_sent.is_none_or(|sent| {
                now.saturating_duration_since(sent) >= interval.saturating_sub(FRAME_TOLERANCE)
            }))
        .then_some(self.desired)
    }
    pub fn sent(&mut self, size: GridSize, now: Instant) {
        self.sent = size;
        self.in_flight = true;
        self.last_sent = Some(now);
    }
    pub fn complete(&mut self) {
        self.in_flight = false;
    }
    pub fn requested_size(&self) -> GridSize {
        self.sent
    }
    pub fn is_pending(&self) -> bool {
        self.desired != self.sent || self.in_flight
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const FRAME: Duration = Duration::from_nanos(1_000_000_000 / 60);

    #[gpui::test]
    fn pending_resize_follows_the_current_display_interval(app: &mut gpui::TestAppContext) {
        let cx = app.add_empty_window();
        let display = cx.update(|window, cx| {
            window.activate_window();
            window.display(cx).unwrap().id()
        });
        cx.run_until_parked();
        let mut resize = ResizeScheduler::new((80, 24));
        let mut now = Instant::now();
        resize.request((81, 25));
        resize.sent(resize.next(now, FRAME).unwrap(), now);
        for (hz, columns) in [(144, 100), (30, 110), (120, 120)] {
            resize.request((columns, 30));
            resize.complete();
            cx.simulate_display_refresh_interval_change(display, Some(Duration::from_secs(1) / hz));
            let interval = cx.update(|window, cx| crate::app::ui::frame_interval(window, cx));
            assert_eq!(interval, Duration::from_secs(1) / hz);
            assert_eq!(resize.next(now + interval / 2, interval), None);
            now += interval;
            let target = resize.next(now, interval);
            assert_eq!(target, Some((columns, 30)), "{hz} Hz");
            resize.sent(target.unwrap(), now);
        }
    }

    #[test]
    fn repeated_layout_during_a_stalled_resize_does_not_wake_the_view_again() {
        let mut resize = ResizeScheduler::new((80, 24));
        assert!(resize.request((100, 30)));
        resize.sent((100, 30), Instant::now());
        assert!(resize.is_pending());
        assert!(!resize.request((100, 30)));
        assert!(resize.request((120, 40)));
        assert!(!resize.request((120, 40)));
    }

    #[test]
    fn pending_resize_covers_cooldown_and_in_flight_receipts() {
        let now = Instant::now();
        let mut resize = ResizeScheduler::new((80, 24));
        assert!(!resize.is_pending());
        resize.request((100, 30));
        assert!(resize.is_pending());
        resize.sent((100, 30), now);
        assert!(resize.is_pending());
        resize.complete();
        assert!(!resize.is_pending());
        resize.request((120, 40));
        assert_eq!(resize.next(now, FRAME), None);
        assert!(resize.is_pending());
        resize.request((100, 30));
        assert!(!resize.is_pending());
    }

    #[test]
    fn resize_burst_keeps_only_latest_size_and_waits_for_reflow() {
        let now = Instant::now();
        let mut resize = ResizeScheduler::new((80, 24));
        resize.request((81, 25));
        let first = resize.next(now, FRAME).unwrap();
        resize.sent(first, now);
        for cols in 82..100 {
            resize.request((cols, 30));
        }
        assert_eq!(resize.next(now + Duration::from_millis(100), FRAME), None);
        // Only the actor's receipt can complete this operation; a cached grid
        // with equal dimensions does not acknowledge a new request.
        resize.complete();
        assert_eq!(resize.next(now + Duration::from_millis(15), FRAME), None);
        assert_eq!(
            resize.next(now + Duration::from_millis(16), FRAME),
            Some((99, 30))
        );
    }

    #[test]
    fn final_resize_survives_a_busy_queue_without_another_layout_event() {
        let now = Instant::now();
        let mut resize = ResizeScheduler::new((80, 24));
        resize.request((120, 40));
        assert_eq!(resize.next(now, FRAME), Some((120, 40)));
        // A failed admission never calls sent; the existing poll retries the target.
        let retry = now + Duration::from_millis(20);
        assert_eq!(resize.next(retry, FRAME), Some((120, 40)));
        resize.sent((120, 40), retry);
        resize.complete();
        assert_eq!(resize.next(retry + Duration::from_millis(20), FRAME), None);
        // Returning to the already applied size cancels an unsent intermediate size.
        resize.request((121, 40));
        resize.request((120, 40));
        assert_eq!(resize.next(retry + Duration::from_millis(40), FRAME), None);
    }
}
