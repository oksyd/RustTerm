use rustterm::i18n::{messages as key, tr};
use rustterm::session::SshLatency;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const HISTORY: Duration = Duration::from_secs(10);
const RTT_MAX_AGE: Duration = Duration::from_secs(30);
const SSH_MAX_AGE: Duration = Duration::from_secs(4);
const SEVERE_RTT: Duration = Duration::from_millis(400);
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
    Waiting(Duration),
}

impl TunnelReading {
    fn at(now: Instant, ssh: SshLatency) -> Self {
        if let Some(start) = ssh.pending_since {
            let elapsed = now.saturating_duration_since(start);
            if elapsed >= SEVERE_RTT {
                return Self::Waiting(elapsed);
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum SshAlert {
    High,
    Severe,
    Waiting,
}

#[derive(Default)]
pub(super) struct Cadence {
    revision: Option<u64>,
    ssh_alert: Option<(SshAlert, Duration)>,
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

    pub fn ssh_diagnostic(&mut self, next: &Readout) -> Option<(&'static str, Duration)> {
        let (alert, value) = match next.ssh.as_ref()? {
            TunnelReading::Waiting(elapsed) if *elapsed < SSH_WAIT => return None,
            TunnelReading::Waiting(elapsed) => (Some(SshAlert::Waiting), *elapsed),
            TunnelReading::Reply(_) => {
                // A stale sample or closed probe is not evidence of recovery.
                let rtt = next.current_rtt()?;
                let level = match next.latency_level() {
                    LatencyLevel::Normal => None,
                    LatencyLevel::High => Some(SshAlert::High),
                    LatencyLevel::Severe => Some(SshAlert::Severe),
                };
                (level, rtt)
            }
        };
        let previous = self.ssh_alert.map(|(level, _)| level);
        self.ssh_alert = alert.map(|level| (level, value));
        if alert == previous {
            return None;
        }
        let event = match alert {
            Some(SshAlert::Waiting) => "rdp-ssh-wait-us",
            Some(SshAlert::High) => "rdp-ssh-rtt-high-us",
            Some(SshAlert::Severe) => "rdp-ssh-rtt-severe-us",
            None => "rdp-ssh-rtt-recovered-us",
        };
        Some((event, value))
    }

    pub fn finish_ssh_diagnostic(&mut self) -> Option<(&'static str, Duration)> {
        let (alert, value) = self.ssh_alert.take()?;
        let event = match alert {
            SshAlert::Waiting => "rdp-ssh-last-wait-us",
            SshAlert::High | SshAlert::Severe => "rdp-ssh-last-rtt-us",
        };
        Some((event, value))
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

    fn wait_time(&self) -> Option<Duration> {
        let Some(TunnelReading::Waiting(elapsed)) = self.ssh else {
            return None;
        };
        // Truncate to the displayed precision so the bound never overstates the wait.
        Some(if elapsed < SSH_WAIT {
            Duration::from_millis(elapsed.as_millis() as u64 / 100 * 100)
        } else {
            Duration::from_secs(elapsed.as_secs())
        })
    }

    pub fn latency_level(&self) -> LatencyLevel {
        // Presentation thresholds only. Transport timeouts are independent.
        if matches!(self.ssh, Some(TunnelReading::Waiting(_))) {
            return LatencyLevel::Severe;
        }
        match self.current_rtt() {
            Some(rtt) if rtt >= SEVERE_RTT => LatencyLevel::Severe,
            Some(rtt) if rtt >= Duration::from_millis(150) => LatencyLevel::High,
            _ => LatencyLevel::Normal,
        }
    }

    pub fn tunnel_warning(&self) -> bool {
        match self.ssh {
            Some(TunnelReading::Waiting(elapsed)) => elapsed >= SSH_WAIT,
            Some(TunnelReading::Reply(_)) => self.latency_level() == LatencyLevel::Severe,
            None => false,
        }
    }

    pub fn same_latency(&self, other: &Self) -> bool {
        self.current_rtt().map(|rtt| rtt.as_millis())
            == other.current_rtt().map(|rtt| rtt.as_millis())
            && self.wait_time() == other.wait_time()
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
            TunnelReading::Waiting(_) => self.warning_label(),
        })
    }

    pub fn warning_label(&self) -> String {
        if let Some(elapsed) = self.wait_time() {
            return rustterm::trf!(
                key::RDP_QUALITY_SSH_WAITING,
                seconds = elapsed.as_secs_f64().to_string()
            );
        }
        self.rtt_label()
    }

    pub fn rtt_label(&self) -> String {
        if let Some(elapsed) = self.wait_time() {
            return format!("SSH ≥{} s", elapsed.as_secs_f64());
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
    fn pending_tunnel_probe_replaces_a_fast_reply_before_warning_over_the_desktop() {
        let start = Instant::now();
        let mut cadence = Cadence::default();
        let pending = Some(SshLatency {
            last_reply: Some((start, Duration::from_millis(24))),
            pending_since: Some(start),
        });
        let read = |ms| cadence.read(start + Duration::from_millis(ms), None, pending);
        assert_eq!(read(399).rtt_label(), "SSH 24 ms");
        assert_eq!(read(400).rtt_label(), "SSH ≥0.4 s");
        let slow = read(1499);
        assert_eq!(slow.rtt_label(), "SSH ≥1.4 s");
        assert!(slow.ssh_detail().unwrap().contains("1.4"));
        assert!(!slow.tunnel_warning());
        let stalled = read(2000);
        assert!(stalled.tunnel_warning());
        assert_eq!(stalled.rtt_label(), "SSH ≥2 s");
        assert_eq!(cadence.ssh_diagnostic(&slow), None);
        assert_eq!(
            cadence.ssh_diagnostic(&stalled),
            Some(("rdp-ssh-wait-us", SSH_WAIT))
        );
    }

    #[test]
    fn submillisecond_jitter_does_not_change_the_displayed_latency() {
        let now = Instant::now();
        let reading =
            |us| Cadence::default().read(now, Some((now, Duration::from_micros(us))), None);
        assert!(reading(24100).same_latency(&reading(24999)));
        assert!(!reading(24999).same_latency(&reading(25000)));
    }

    #[test]
    fn ssh_diagnostics_only_report_changes_and_never_use_the_desktop_rtt() {
        let now = Instant::now();
        let mut cadence = Cadence::default();
        let sample = |ms| SshLatency {
            last_reply: Some((now, Duration::from_millis(ms))),
            pending_since: None,
        };
        let mut step = |at, ssh| {
            let reading = cadence.read(at, Some((now, Duration::from_secs(1))), ssh);
            cadence.ssh_diagnostic(&reading)
        };
        assert_eq!(step(now, None), None);
        assert_eq!(step(now, Some(sample(18))), None);
        assert_eq!(
            step(now, Some(sample(150))),
            Some(("rdp-ssh-rtt-high-us", Duration::from_millis(150)))
        );
        assert_eq!(step(now, Some(sample(395))), None);
        assert_eq!(
            step(now, Some(sample(400))),
            Some(("rdp-ssh-rtt-severe-us", Duration::from_millis(400)))
        );
        let pending = Some(SshLatency {
            pending_since: Some(now),
            ..sample(400)
        });
        let elapsed = Duration::from_millis(2150);
        assert_eq!(
            step(now + elapsed, pending),
            Some(("rdp-ssh-wait-us", elapsed))
        );
        assert_eq!(step(now + Duration::from_secs(5), pending), None);
        let later = now + Duration::from_secs(6);
        assert_eq!(step(later, Some(sample(18))), None);
        assert_eq!(step(later, Some(SshLatency::default())), None);
        let recovered = Some(SshLatency {
            last_reply: Some((later, Duration::from_millis(23))),
            pending_since: None,
        });
        assert_eq!(
            step(later, recovered),
            Some(("rdp-ssh-rtt-recovered-us", Duration::from_millis(23)))
        );
        assert_eq!(step(later, recovered), None);
    }

    #[test]
    fn ssh_diagnostics_keep_the_last_stalled_sample_once_at_disconnect() {
        let mut cadence = Cadence::default();
        assert_eq!(cadence.finish_ssh_diagnostic(), None);
        let start = Instant::now();
        let waiting = Some(SshLatency {
            pending_since: Some(start),
            last_reply: None,
        });
        for seconds in 2..=10 {
            let reading = cadence.read(start + Duration::from_secs(seconds), None, waiting);
            assert_eq!(cadence.ssh_diagnostic(&reading).is_some(), seconds == 2);
        }
        assert_eq!(
            cadence.finish_ssh_diagnostic(),
            Some(("rdp-ssh-last-wait-us", Duration::from_secs(10)))
        );
        assert_eq!(cadence.finish_ssh_diagnostic(), None);
    }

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
            assert_eq!(waiting.wait_time(), Some(SSH_WAIT));
            assert!(!fresh.same_latency(&waiting));
        }
        let starting = cadence.read(now, rdp, Some(SshLatency::default()));
        assert_eq!(starting.rtt_label(), "SSH — ms");
        assert_eq!(starting.wait_time(), None);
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
