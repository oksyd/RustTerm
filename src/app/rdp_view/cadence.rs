use rustterm::i18n::{messages as key, tr};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const HISTORY: Duration = Duration::from_secs(10);
const RTT_MAX_AGE: Duration = Duration::from_secs(30);

#[derive(PartialEq, Eq)]
struct RttSample {
    value: Duration,
    age: Duration,
}

impl RttSample {
    fn at(now: Instant, report: Option<(Instant, Duration)>) -> Option<Self> {
        let (received, value) = report?;
        Some(Self {
            value,
            age: now.saturating_duration_since(received),
        })
    }

    fn current(&self) -> Option<Duration> {
        (self.age < RTT_MAX_AGE).then_some(self.value)
    }
}

pub(super) fn recent_rtt(
    now: Instant,
    report: Option<(Instant, Duration)>,
) -> Option<(Duration, Duration)> {
    let sample = RttSample::at(now, report)?;
    Some((sample.current()?, sample.age))
}

#[derive(Default)]
pub(super) struct Cadence {
    revision: Option<u64>,
    // End time and interval since the previous distinct desktop paint.
    frames: VecDeque<(Instant, Option<Duration>)>,
}

#[derive(Default, PartialEq, Eq)]
pub(super) struct Readout {
    rtt: Option<RttSample>,
    pub fps: Option<usize>,
    pub p95: Option<Duration>,
    pub longest: Option<Duration>,
}

impl Cadence {
    pub fn painted(&mut self, revision: u64, now: Instant) -> bool {
        if self.revision.is_some_and(|previous| revision <= previous) {
            return false;
        }
        self.revision = Some(revision);
        let gap = self
            .frames
            .back()
            .map(|(last, _)| now.duration_since(*last));
        while self
            .frames
            .front()
            .is_some_and(|(end, _)| now.duration_since(*end) >= HISTORY)
        {
            self.frames.pop_front();
        }
        self.frames.push_back((now, gap));
        true
    }

    pub fn suspend(&mut self) {
        self.frames.clear();
    }

    pub fn read(&self, now: Instant, report: Option<(Instant, Duration)>) -> Readout {
        let mut gaps = Vec::new();
        let mut fps = 0;
        for &(end, gap) in self.frames.iter().rev() {
            let age = now.saturating_duration_since(end);
            if age >= HISTORY {
                break;
            }
            fps += usize::from(age < Duration::from_secs(1));
            gaps.extend(gap);
        }
        gaps.sort_unstable();
        let p95 = (gaps.len() * 95)
            .div_ceil(100)
            .checked_sub(1)
            .map(|i| gaps[i]);
        Readout {
            fps: self.revision.map(|_| fps),
            p95,
            longest: gaps.last().copied(),
            rtt: RttSample::at(now, report),
        }
    }
}

impl Readout {
    fn current_rtt(&self) -> Option<Duration> {
        self.rtt.as_ref()?.current()
    }

    pub fn same_toolbar_values(&self, other: &Self) -> bool {
        self.fps == other.fps && self.current_rtt() == other.current_rtt()
    }

    pub fn rtt_detail(&self) -> String {
        let Some(sample) = &self.rtt else {
            return tr(key::RDP_QUALITY_RTT_NOT_REPORTED).into();
        };
        let value = format!("{} ms", sample.value.as_millis());
        if sample.current().is_some() {
            value
        } else {
            rustterm::trf!(
                key::RDP_QUALITY_RTT_LAST_REPORT,
                rtt = value,
                seconds = sample.age.as_secs()
            )
        }
    }

    pub fn rtt_label(&self) -> String {
        self.current_rtt()
            .map_or_else(|| "— ms".into(), |d| format!("{} ms", d.as_millis()))
    }

    pub fn fps_label(&self) -> String {
        self.fps_text(key::RDP_QUALITY_WAITING_FOR_FRAME_SHORT)
    }

    pub fn fps_detail(&self) -> String {
        self.fps_text(key::RDP_QUALITY_WAITING_FOR_FRAME)
    }

    fn fps_text(&self, waiting: &'static str) -> String {
        self.fps
            .map_or_else(|| tr(waiting).into(), |fps| format!("{fps} FPS"))
    }

    pub fn gap_label(gap: Option<Duration>) -> String {
        gap.map_or_else(
            || "—".into(),
            |d| format!("{:.1} ms", d.as_secs_f64() * 1000.),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_frame_idle_and_server_rtt_have_distinct_user_visible_values() {
        let received = Instant::now();
        let now = received + Duration::from_secs(35);
        let mut cadence = Cadence::default();
        let initial = cadence.read(now, None);
        assert_eq!(
            initial.fps_label(),
            tr(key::RDP_QUALITY_WAITING_FOR_FRAME_SHORT)
        );
        assert_eq!(initial.fps_detail(), tr(key::RDP_QUALITY_WAITING_FOR_FRAME));
        assert_eq!(initial.rtt_detail(), tr(key::RDP_QUALITY_RTT_NOT_REPORTED));

        let report = Some((received, Duration::from_millis(18)));
        cadence.painted(1, received);
        let fresh = cadence.read(received, report);
        assert_eq!(fresh.fps_label(), "1 FPS");
        assert_eq!(fresh.rtt_label(), "18 ms");
        assert_eq!(fresh.rtt_detail(), "18 ms");

        let stale = cadence.read(now, report);
        assert_eq!(stale.fps_label(), "0 FPS");
        assert_eq!(stale.fps_detail(), "0 FPS");
        assert_eq!(stale.rtt_label(), "— ms");
        let detail = stale.rtt_detail();
        assert!(
            detail.contains("18 ms") && detail.contains("35"),
            "{detail}"
        );
    }

    #[test]
    fn distinct_visible_images_count_once_and_a_single_long_gap_remains_visible() {
        let mut cadence = Cadence::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert_eq!(cadence.read(start, None).fps, None);
        for frame in 0..100 {
            assert!(cadence.painted(frame, at(frame * 16)));
            assert!(!cadence.painted(frame, at(frame * 16 + 1)));
        }
        assert_eq!(cadence.read(at(1599), None).fps, Some(62));
        assert_eq!(cadence.read(at(3000), None).fps, Some(0));
        cadence.painted(110, at(3100));
        let sample = cadence.read(at(3100), None);
        assert_eq!(sample.fps, Some(1));
        assert_eq!(sample.p95, Some(Duration::from_millis(16)));
        assert_eq!(sample.longest, Some(Duration::from_millis(1516)));
        cadence.painted(111, at(25_000));
        assert_eq!(
            cadence.read(at(25_000), None).longest,
            Some(Duration::from_millis(21_900))
        );
        assert_eq!(cadence.read(at(36_000), None).longest, None);
    }

    #[test]
    fn hiding_the_pane_breaks_frame_timing_and_old_rtt_reports_expire() {
        let start = Instant::now();
        let later = start + Duration::from_secs(60);
        let rtt = Some((start, Duration::from_millis(21)));
        let mut cadence = Cadence::default();
        cadence.painted(1, start);
        assert_eq!(
            cadence.read(start, rtt).current_rtt(),
            Some(Duration::from_millis(21))
        );
        cadence.suspend();
        cadence.painted(1, later);
        assert_eq!(cadence.read(later, rtt).fps, Some(0));
        cadence.painted(2, later);
        let sample = cadence.read(later, rtt);
        assert_eq!(sample.fps, Some(1));
        assert_eq!(sample.longest, None);
        assert_eq!(sample.current_rtt(), None);
    }
}
