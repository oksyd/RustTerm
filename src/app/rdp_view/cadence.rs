use rustterm::i18n::{messages as key, tr};
use rustterm::session::SshLatency;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const HISTORY: Duration = Duration::from_secs(10);
const RTT_MAX_AGE: Duration = Duration::from_secs(30);
const SSH_MAX_AGE: Duration = Duration::from_secs(4);
const SSH_WAIT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LatencyLevel {
    Normal,
    High,
    Severe,
}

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

    fn detail(&self) -> String {
        let value = format!("{} ms", self.value.as_millis());
        if self.age.as_secs() == 0 {
            value
        } else {
            rustterm::trf!(
                key::RDP_QUALITY_RTT_LAST_REPORT,
                rtt = value,
                seconds = self.age.as_secs()
            )
        }
    }
}

#[derive(PartialEq, Eq)]
enum TunnelReading {
    Reply(Option<RttSample>),
    Waiting(u64),
}

impl TunnelReading {
    fn at(now: Instant, ssh: SshLatency) -> Self {
        if let Some(start) = ssh.pending_since {
            let elapsed = now.saturating_duration_since(start);
            if elapsed >= SSH_WAIT {
                return Self::Waiting(elapsed.as_secs());
            }
        }
        Self::Reply(RttSample::at(now, ssh.last_reply))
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
    ssh: Option<TunnelReading>,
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

    pub fn read(
        &self,
        now: Instant,
        report: Option<(Instant, Duration)>,
        ssh: Option<SshLatency>,
    ) -> Readout {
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
            ssh: ssh.map(|sample| TunnelReading::at(now, sample)),
        }
    }
}

impl Readout {
    fn current_rtt(&self) -> Option<Duration> {
        match &self.ssh {
            Some(TunnelReading::Reply(Some(sample))) if sample.age < SSH_MAX_AGE => {
                Some(sample.value)
            }
            Some(_) => None,
            None => self.rtt.as_ref()?.current(),
        }
    }

    pub fn waiting_seconds(&self) -> Option<u64> {
        match self.ssh {
            Some(TunnelReading::Waiting(seconds)) => Some(seconds),
            _ => None,
        }
    }

    pub fn latency_level(&self) -> LatencyLevel {
        // Presentation thresholds only. Transport timeouts are independent.
        if self.waiting_seconds().is_some() {
            return LatencyLevel::Severe;
        }
        match self.current_rtt().unwrap_or_default().as_millis() {
            400.. => LatencyLevel::Severe,
            150.. => LatencyLevel::High,
            _ => LatencyLevel::Normal,
        }
    }

    pub fn tunnel_warning(&self) -> bool {
        self.ssh.is_some() && self.latency_level() == LatencyLevel::Severe
    }

    pub fn same_latency(&self, other: &Self) -> bool {
        self.current_rtt() == other.current_rtt()
            && self.waiting_seconds() == other.waiting_seconds()
            && self.ssh.is_some() == other.ssh.is_some()
    }

    pub fn rtt_detail(&self) -> String {
        self.rtt.as_ref().map_or_else(
            || tr(key::RDP_QUALITY_RTT_NOT_REPORTED).into(),
            RttSample::detail,
        )
    }

    pub fn ssh_detail(&self) -> Option<String> {
        Some(match self.ssh.as_ref()? {
            TunnelReading::Reply(Some(sample)) => sample.detail(),
            TunnelReading::Reply(None) => "—".into(),
            TunnelReading::Waiting(_) => self.rtt_label(),
        })
    }

    pub fn rtt_label(&self) -> String {
        if let Some(seconds) = self.waiting_seconds() {
            return rustterm::trf!(key::RDP_QUALITY_SSH_WAITING, seconds = seconds);
        }
        let prefix = if self.ssh.is_some() { "SSH " } else { "" };
        self.current_rtt().map_or_else(
            || format!("{prefix}— ms"),
            |d| format!("{prefix}{} ms", d.as_millis()),
        )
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
    fn tunnel_rtt_has_independent_thresholds_and_never_falls_back_to_a_stale_rdp_value() {
        let now = Instant::now();
        let cadence = Cadence::default();
        let rdp = Some((now, Duration::from_millis(18)));
        for (ms, level) in [
            (149, LatencyLevel::Normal),
            (150, LatencyLevel::High),
            (399, LatencyLevel::High),
            (400, LatencyLevel::Severe),
        ] {
            let ssh = Some(SshLatency {
                last_reply: Some((now, Duration::from_millis(ms))),
                pending_since: Some(now),
            });
            let fresh = cadence.read(now, rdp, ssh);
            assert!(fresh.latency_level() == level);
            assert_eq!(fresh.rtt_label(), format!("SSH {ms} ms"));
            assert_eq!(fresh.rtt_detail(), "18 ms");
            let waiting = cadence.read(now + SSH_WAIT, rdp, ssh);
            assert!(waiting.latency_level() == LatencyLevel::Severe);
            assert_eq!(waiting.waiting_seconds(), Some(2));
            assert!(!fresh.same_latency(&waiting));
        }
        let starting = cadence.read(now, rdp, Some(SshLatency::default()));
        assert_eq!(starting.rtt_label(), "SSH — ms");
        assert_eq!(starting.waiting_seconds(), None);
    }

    #[test]
    fn first_frame_idle_and_server_rtt_have_distinct_user_visible_values() {
        let received = Instant::now();
        let now = received + Duration::from_secs(35);
        let mut cadence = Cadence::default();
        let initial = cadence.read(now, None, None);
        assert_eq!(
            initial.fps_label(),
            tr(key::RDP_QUALITY_WAITING_FOR_FRAME_SHORT)
        );
        assert_eq!(initial.fps_detail(), tr(key::RDP_QUALITY_WAITING_FOR_FRAME));
        assert_eq!(initial.rtt_detail(), tr(key::RDP_QUALITY_RTT_NOT_REPORTED));

        let report = Some((received, Duration::from_millis(18)));
        cadence.painted(1, received);
        let fresh = cadence.read(received, report, None);
        assert_eq!(fresh.fps_label(), "1 FPS");
        assert_eq!(fresh.rtt_label(), "18 ms");
        assert_eq!(fresh.rtt_detail(), "18 ms");

        let stale = cadence.read(now, report, None);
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
        assert_eq!(cadence.read(start, None, None).fps, None);
        for frame in 0..100 {
            assert!(cadence.painted(frame, at(frame * 16)));
            assert!(!cadence.painted(frame, at(frame * 16 + 1)));
        }
        assert_eq!(cadence.read(at(1599), None, None).fps, Some(62));
        assert_eq!(cadence.read(at(3000), None, None).fps, Some(0));
        cadence.painted(110, at(3100));
        let sample = cadence.read(at(3100), None, None);
        assert_eq!(sample.fps, Some(1));
        assert_eq!(sample.p95, Some(Duration::from_millis(16)));
        assert_eq!(sample.longest, Some(Duration::from_millis(1516)));
        cadence.painted(111, at(25_000));
        assert_eq!(
            cadence.read(at(25_000), None, None).longest,
            Some(Duration::from_millis(21_900))
        );
        assert_eq!(cadence.read(at(36_000), None, None).longest, None);
    }

    #[test]
    fn hiding_the_pane_breaks_frame_timing_and_old_rtt_reports_expire() {
        let start = Instant::now();
        let later = start + Duration::from_secs(60);
        let rtt = Some((start, Duration::from_millis(21)));
        let mut cadence = Cadence::default();
        cadence.painted(1, start);
        assert_eq!(
            cadence.read(start, rtt, None).current_rtt(),
            Some(Duration::from_millis(21))
        );
        cadence.suspend();
        cadence.painted(1, later);
        assert_eq!(cadence.read(later, rtt, None).fps, Some(0));
        cadence.painted(2, later);
        let sample = cadence.read(later, rtt, None);
        assert_eq!(sample.fps, Some(1));
        assert_eq!(sample.longest, None);
        assert_eq!(sample.current_rtt(), None);
    }
}
