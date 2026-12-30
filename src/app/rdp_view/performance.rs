use super::{RdpView, State, WindowState, cadence, menu};
use gpui::Context;
use rustterm::rdp::{RdpFrame, RdpPerformance};
use std::time::{Duration, Instant};

use rustterm::i18n::messages as i18n_key;

impl RdpView {
    pub(super) fn sample_live_metrics(&mut self, cx: &Context<Self>) -> bool {
        let next = self.cadence.read(
            cx.background_executor().now(),
            self.quality.as_ref().and_then(Quality::network_rtt),
            self.ssh_latency.as_ref().map(|rx| {
                if rx.has_changed().is_ok() {
                    *rx.borrow()
                } else {
                    Default::default()
                }
            }),
        );
        if let Some((event, value)) = self.cadence.ssh_diagnostic(&next) {
            self.record_ssh_latency(event, value);
        }
        // Do not repaint an idle desktop for unseen RTT or FPS fluctuations.
        let latency_visible =
            self.metrics_on_bar || self.live_metrics.tunnel_warning() || next.tunnel_warning();
        let changed = (latency_visible && !self.live_metrics.same_latency(&next))
            || (self.metrics_on_bar && self.live_metrics.fps != next.fps);
        self.live_metrics = next;
        changed
    }

    fn record_ssh_latency(&self, event: &'static str, value: Duration) {
        self.window_state
            .record_values(event, [self.index as u64, micros(value)]);
    }

    pub(super) fn flush_connection_metrics(&mut self) {
        if let Some((event, value)) = self.cadence.finish_ssh_diagnostic() {
            self.record_ssh_latency(event, value);
        }
        self.performance.flush(&self.window_state, self.index);
    }

    pub(super) fn suspend_metrics(&mut self) {
        self.metrics_task = None;
        self.live_metrics = Default::default();
        self.cadence.suspend();
    }

    pub(super) fn sync_live_metrics(&mut self, toolbar_metrics: bool, cx: &mut Context<Self>) {
        let revealed = toolbar_metrics && !self.metrics_on_bar;
        self.metrics_on_bar = toolbar_metrics;
        let reading = toolbar_metrics
            || self.ssh_latency.is_some()
            || (self.menu.is_some() && self.menu_page == menu::Page::ConnectionInfo);
        if !(reading
            && self.state == State::Connected
            && self.config.remote_app.is_none()
            && self.surface_visible())
        {
            self.metrics_task = None;
            self.live_metrics = Default::default();
            return;
        }
        if revealed || self.metrics_task.is_none() {
            self.sample_live_metrics(cx);
        }
        if self.metrics_task.is_none() {
            let executor = cx.background_executor().clone();
            self.metrics_task = Some(cx.spawn(async move |view, cx| {
                loop {
                    executor.timer(Duration::from_secs(1)).await;
                    let keep = view.update(cx, |this, cx| {
                        if !this.surface_visible() || this.state != State::Connected {
                            this.metrics_task = None;
                            return false;
                        }
                        if this.sample_live_metrics(cx)
                            || (this.menu.is_some() && this.menu_page == menu::Page::ConnectionInfo)
                        {
                            cx.notify();
                        }
                        true
                    });
                    if keep.ok() != Some(true) {
                        break;
                    }
                }
            }));
        }
    }
}

pub(super) struct Quality {
    sample: RdpPerformance,
    received: Instant,
    paint: Timing,
    paint_calls: u64,
    age: Timing,
    painted_frames: u64,
}

fn timing_label(count: u64, total: Duration, max: Duration) -> String {
    if count == 0 {
        return "—".into();
    }
    rustterm::trf!(
        i18n_key::RDP_QUALITY_TIMING,
        mean = format!("{:.1}", total.as_secs_f64() * 1000. / count as f64),
        max = format!("{:.1}", max.as_secs_f64() * 1000.)
    )
}

impl Quality {
    pub(super) fn network_rtt(&self) -> Option<(Instant, Duration)> {
        self.sample.network_rtt
    }

    pub(super) fn rows(&self) -> Vec<(&'static str, String)> {
        let sample = &self.sample;
        let rate = if sample.interval.is_zero() {
            "—".into()
        } else {
            format!(
                "{:.1}",
                sample.server_graphics_updates as f64 / sample.interval.as_secs_f64()
            )
        };
        vec![
            (
                i18n_key::RDP_QUALITY_SAMPLE_AGE,
                rustterm::trf!(
                    i18n_key::RDP_QUALITY_SECONDS_AGO,
                    seconds = self.received.elapsed().as_secs()
                ),
            ),
            (i18n_key::RDP_QUALITY_SERVER_UPDATES, rate),
            (
                i18n_key::RDP_QUALITY_INPUT_QUEUE,
                timing_label(
                    sample.command_latency.samples,
                    sample.command_latency.total,
                    sample.command_latency.max,
                ),
            ),
            (
                i18n_key::RDP_QUALITY_WRITE_QUEUE,
                timing_label(
                    sample.writer_latency.samples,
                    sample.writer_latency.total,
                    sample.writer_latency.max,
                ),
            ),
            (
                i18n_key::RDP_QUALITY_PROCESSING,
                timing_label(sample.packets, sample.process_time, sample.max_process_time),
            ),
            (
                i18n_key::RDP_QUALITY_PAINT,
                timing_label(self.paint_calls, self.paint.total, self.paint.maximum),
            ),
            (
                i18n_key::RDP_QUALITY_FRAME_AGE,
                timing_label(self.painted_frames, self.age.total, self.age.maximum),
            ),
        ]
    }
}

#[derive(Clone, Copy, Default)]
struct Timing {
    total: Duration,
    maximum: Duration,
}

impl Timing {
    fn add(&mut self, duration: Duration) {
        self.total += duration;
        self.maximum = self.maximum.max(duration);
    }
}

struct FrameStamp {
    sequence: u64,
    published_at: Instant,
}

#[derive(Default)]
pub(super) struct PreparedTiles {
    tiles: u64,
    bytes: u64,
    elapsed: Duration,
}

impl PreparedTiles {
    pub(super) fn record(&mut self, bytes: usize, elapsed: Duration) {
        self.tiles += 1;
        self.bytes += bytes as u64;
        self.elapsed += elapsed;
    }
}

#[derive(Default)]
pub(super) struct Performance {
    started: Option<Instant>,
    frame: Option<FrameStamp>,
    last_painted: Option<u64>,
    prepare_calls: u64,
    prepared_frames: u64,
    painted_frames: u64,
    skipped_frames: u64,
    paint_calls: u64,
    prepared_tiles: u64,
    prepared_bytes: u64,
    uploaded_tiles: u64,
    uploaded_bytes: u64,
    paint_errors: u64,
    cursor_uploads: u64,
    cursor_bytes: u64,
    cursor_errors: u64,
    prepare: Timing,
    paint: Timing,
    age: Timing,
}

impl Performance {
    pub(super) fn quality(&self, sample: RdpPerformance) -> Quality {
        Quality {
            sample,
            received: Instant::now(),
            paint: self.paint,
            paint_calls: self.paint_calls,
            age: self.age,
            painted_frames: self.painted_frames,
        }
    }

    pub fn cursor_painted(&mut self, stats: super::cursor::PaintStats) {
        self.cursor_uploads += stats.uploads;
        self.cursor_bytes += stats.bytes;
        self.cursor_errors += stats.errors;
    }

    pub fn prepared(&mut self, frame: &RdpFrame, elapsed: Duration) {
        self.started.get_or_insert_with(Instant::now);
        self.prepare_calls += 1;
        self.prepare.add(elapsed);
        if self
            .frame
            .as_ref()
            .is_some_and(|previous| previous.sequence == frame.sequence)
        {
            return;
        }
        self.frame = Some(FrameStamp {
            sequence: frame.sequence,
            published_at: frame.published_at,
        });
        self.prepared_frames += 1;
    }

    pub fn painted(
        &mut self,
        elapsed: Duration,
        prepared: PreparedTiles,
        uploads: u64,
        bytes: u64,
        errors: u64,
    ) {
        self.prepared_tiles += prepared.tiles;
        self.prepared_bytes += prepared.bytes;
        self.prepare.add(prepared.elapsed);
        let elapsed = elapsed.saturating_sub(prepared.elapsed);
        let now = Instant::now();
        self.started.get_or_insert(now);
        self.paint_calls += 1;
        self.uploaded_tiles += uploads;
        self.uploaded_bytes += bytes;
        self.paint_errors += errors;
        self.paint.add(elapsed);
        let Some(frame) = &self.frame else {
            return;
        };
        if self.last_painted == Some(frame.sequence) {
            return;
        }
        if let Some(previous) = self.last_painted {
            self.skipped_frames += frame.sequence.saturating_sub(previous).saturating_sub(1);
        }
        self.last_painted = Some(frame.sequence);
        self.painted_frames += 1;
        self.age
            .add(now.saturating_duration_since(frame.published_at));
    }

    pub fn flush(&mut self, window: &WindowState, pane: usize) {
        let Some(started) = self.started else {
            return;
        };
        let elapsed = started.elapsed();
        let pane = pane as u64;
        window.record_values(
            "rdp-ui-frames",
            [
                pane,
                micros(elapsed),
                self.prepare_calls,
                self.prepared_frames,
                self.paint_calls,
                self.painted_frames,
                self.skipped_frames,
            ],
        );
        window.record_values(
            "rdp-ui-tiles",
            [
                pane,
                self.prepared_tiles,
                self.prepared_bytes,
                self.uploaded_tiles,
                self.uploaded_bytes,
                self.paint_errors,
            ],
        );
        window.record_values(
            "rdp-ui-cursor",
            [
                pane,
                self.cursor_uploads,
                self.cursor_bytes,
                self.cursor_errors,
            ],
        );
        // Sums and maxima, in microseconds; frame age is publication to CPU paint.
        // GPUI submits and waits for GPU work after our canvas paint has returned.
        window.record_values(
            "rdp-ui-timing-us",
            [
                pane,
                micros(self.prepare.total),
                micros(self.prepare.maximum),
                micros(self.paint.total),
                micros(self.paint.maximum),
                micros(self.age.total),
                micros(self.age.maximum),
            ],
        );
        let frame = self.frame.take();
        let last_painted = self.last_painted;
        *self = Self {
            frame,
            last_painted,
            ..Self::default()
        };
    }
}

pub(super) fn record_backend(window: &WindowState, pane: usize, sample: &RdpPerformance) {
    let pane = pane as u64;
    if let Some([rtt, age]) = rtt_diagnostic(Instant::now(), sample.network_rtt) {
        window.record_values("rdp-backend-rtt-us", [pane, rtt, age]);
    }
    // Wire codec identifiers; 0xffff denotes no GFX bitmap received yet.
    let codec = match sample.graphics_codec {
        None => 0xffff,
        Some(rustrdp::GraphicsCodec::Raw) => 0,
        Some(rustrdp::GraphicsCodec::RemoteFx) => 3,
        Some(rustrdp::GraphicsCodec::Clear) => 8,
        Some(rustrdp::GraphicsCodec::Progressive) => 9,
        Some(rustrdp::GraphicsCodec::Planar) => 10,
        Some(rustrdp::GraphicsCodec::Avc420) => 11,
        Some(rustrdp::GraphicsCodec::Alpha) => 12,
        Some(rustrdp::GraphicsCodec::Avc444) => 14,
        Some(rustrdp::GraphicsCodec::Avc444V2) => 15,
    };
    window.record_values(
        "rdp-backend-pipeline",
        [
            pane,
            codec,
            sample.udp_packets,
            sample.udp_connections as u64,
        ],
    );
    // Network updates exclude local software-pointer prediction. Published
    // frames and UI paint counts include it, so they are not server FPS.
    window.record_values(
        "rdp-backend-network",
        [
            pane,
            micros(sample.interval),
            sample.packets,
            sample.fastpath_packets,
            sample.wire_bytes,
            sample.server_graphics_updates,
            sample.completed_frames,
            u64::from(sample.surface_updates),
            u64::from(sample.nscodec),
            u64::from(sample.frame_acknowledgements),
            sample.acknowledged_frames,
        ],
    );
    window.record_values(
        "rdp-backend-processing-us",
        [
            pane,
            micros(sample.process_time),
            micros(sample.max_process_time),
            sample.frames,
            micros(sample.snapshot_time),
            micros(sample.max_snapshot_time),
            sample.replaced_frames,
        ],
    );
    if let Some(timing) = &sample.gfx_frame_timing {
        // START through output composition, and the subset spent applying
        // compressed or raw WIRE_TO_SURFACE bitmaps to their target surfaces.
        window.record_values(
            "rdp-gfx-frame-timing-us",
            [
                pane,
                timing.frames,
                micros(timing.span),
                micros(timing.max_span),
                micros(timing.wire_to_surface),
                micros(timing.max_wire_to_surface),
            ],
        );
        let [progressive, clear, raw, other] = timing.codec_time.map(micros);
        window.record_values(
            "rdp-gfx-codec-timing-us",
            [pane, progressive, clear, raw, other],
        );
        let [empty, single, small, large] = timing.raster_batches;
        if timing.raster_batches != [0; 4] {
            window.record_values(
                "rdp-gfx-progressive-raster",
                [
                    pane,
                    micros(timing.raster_time),
                    timing.raster_tiles,
                    empty,
                    single,
                    small,
                    large,
                ],
            );
        }
    }
    for (name, latency) in [
        ("rdp-command-latency-us", &sample.command_latency),
        ("rdp-writer-latency-us", &sample.writer_latency),
    ] {
        window.record_values(
            name,
            [
                pane,
                latency.samples,
                micros(latency.total),
                micros(latency.max),
            ],
        );
    }
    if let Some((captures, checked, mismatched)) = sample.snapshot_audit {
        window.record_values(
            "rdp-snapshot-damage-audit",
            [pane, captures, checked, mismatched],
        );
    }
    if let Some((decoded, empty)) = sample.avc_decode_audit {
        window.record_values("rdp-avc-decode-audit", [pane, decoded, empty]);
    }
}

fn micros(duration: Duration) -> u64 {
    duration.as_micros().min(u128::from(u64::MAX)) as u64
}

fn rtt_diagnostic(now: Instant, report: Option<(Instant, Duration)>) -> Option<[u64; 2]> {
    cadence::recent_rtt(now, report).map(|(rtt, age)| [micros(rtt), micros(age)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_rtt_diagnostics_preserve_measurement_age_and_omit_missing_or_expired_reports() {
        let measured = Instant::now();
        let report = Some((measured, Duration::from_millis(23)));
        assert_eq!(
            rtt_diagnostic(measured + Duration::from_millis(1250), report),
            Some([23_000, 1_250_000])
        );
        assert_eq!(rtt_diagnostic(measured, None), None);
        assert_eq!(
            rtt_diagnostic(measured + Duration::from_secs(30), report),
            None
        );
        assert_eq!(
            rtt_diagnostic(measured, Some((measured, Duration::ZERO))),
            Some([0, 0])
        );
    }

    #[test]
    fn absent_samples_are_not_reported_as_zero_latency() {
        assert_eq!(timing_label(0, Duration::ZERO, Duration::ZERO), "—");
        let text = timing_label(2, Duration::from_millis(8), Duration::from_millis(6));
        assert!(text.contains("4.0"));
        assert!(text.contains("6.0"));
    }

    #[test]
    fn repainting_a_frame_does_not_inflate_fps_or_count_the_initial_gap() {
        let mut performance = Performance::default();
        let mut frame = RdpFrame {
            remote_windows: Vec::new(),
            sequence: 7,
            published_at: Instant::now(),
            acknowledgement: None,
            width: 1,
            height: 1,
            bits_per_pixel: 32,
            tiles: Vec::new(),
            hide_local_pointer: false,
        };
        performance.prepared(&frame, Duration::from_micros(2));
        let prepared = || PreparedTiles {
            tiles: 1,
            bytes: 36,
            elapsed: Duration::from_micros(1),
        };
        performance.painted(Duration::from_micros(4), prepared(), 1, 36, 0);
        performance.prepared(&frame, Duration::from_micros(1));
        performance.painted(Duration::from_micros(1), PreparedTiles::default(), 0, 0, 0);
        frame.sequence = 8;
        performance.prepared(&frame, Duration::from_micros(2));
        frame.sequence = 10;
        performance.prepared(&frame, Duration::from_micros(2));
        performance.painted(Duration::from_micros(5), prepared(), 1, 36, 0);

        assert_eq!(performance.prepare_calls, 4);
        assert_eq!(performance.prepared_frames, 3);
        assert_eq!(performance.painted_frames, 2);
        assert_eq!(performance.paint_calls, 3);
        assert_eq!(performance.skipped_frames, 2);
        assert_eq!(performance.prepared_bytes, 72);
        assert_eq!(performance.uploaded_bytes, 72);
        assert_eq!(performance.paint.total, Duration::from_micros(8));
        assert_eq!(performance.paint.maximum, Duration::from_micros(4));
    }
}
