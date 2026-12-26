//! The status bar and resource panel share one sampler per SSH session.
mod sampling;
mod status;
#[cfg(test)]
mod tests;
use crate::app::interaction::WindowState;
use gpui::{Context, Task};
use rustterm::session::{ResourceClient, ResourceSnapshot};
pub use status::MetricsView;
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::Notify;

pub(super) const TREND_POINTS: usize = 20;
const SAMPLE_INTERVAL: Duration = Duration::from_secs(5);
const STALE_AFTER: Duration = Duration::from_secs(15);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceState {
    Loading,
    Live,
    Stale,
    Paused,
    Failed,
    Unsupported,
    Disconnected,
}
#[derive(Clone, Copy)]
pub(super) struct TrendPoint {
    pub cpu: Option<f64>,
    pub memory: Option<f64>,
    pub received: Option<f64>,
    pub sent: Option<f64>,
}
/// A view owns its interest. Dropping the view cannot leave an active subscriber.
pub struct MonitorInterest {
    value: Arc<AtomicU8>,
    wake: Arc<Notify>,
}
impl MonitorInterest {
    pub fn set(&self, active: bool, disks: bool) {
        let value = if active { 1 + u8::from(disks) } else { 0 };
        if self.value.swap(value, Ordering::AcqRel) != value {
            self.wake.notify_one();
        }
    }
}
impl Drop for MonitorInterest {
    fn drop(&mut self) {
        self.value.store(0, Ordering::Release);
        self.wake.notify_one();
    }
}
#[derive(Clone, Default)]
struct Interests {
    values: Arc<Mutex<Vec<Weak<AtomicU8>>>>,
    wake: Arc<Notify>,
}
impl Interests {
    async fn changed(&self, visibility: &mut tokio::sync::watch::Receiver<bool>) {
        tokio::select! {
            _ = self.wake.notified() => {},
            _ = visibility.changed() => {},
        }
    }

    fn subscribe(&self) -> MonitorInterest {
        let value = Arc::new(AtomicU8::new(0));
        self.values
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Arc::downgrade(&value));
        MonitorInterest {
            value,
            wake: self.wake.clone(),
        }
    }
    fn demand(&self) -> u8 {
        let mut values = self.values.lock().unwrap_or_else(|e| e.into_inner());
        values.retain(|value| value.strong_count() > 0);
        values
            .iter()
            .filter_map(Weak::upgrade)
            .map(|value| value.load(Ordering::Acquire))
            .max()
            .unwrap_or(0)
    }
}
#[derive(Clone, Default)]
pub struct ResourceSummary {
    pub cpu: Option<f64>,
    pub memory_used: Option<u64>,
    pub memory_total: Option<u64>,
    pub rx: Option<f64>,
    pub tx: Option<f64>,
    pub network: Option<String>,
}
impl ResourceSummary {
    pub fn memory_percent(&self) -> Option<f64> {
        memory_usage_percent(self.memory_used?, self.memory_total?)
    }
}

pub struct ResourceMonitor {
    client: ResourceClient,
    window_state: WindowState,
    interests: Interests,
    pub(super) error: Option<String>,
    state: ResourceState,
    pub(super) snapshot: Option<ResourceSnapshot>,
    summary: ResourceSummary,
    sampled_at: Option<Instant>,
    pub(super) network: Option<String>,
    pub(super) trend: VecDeque<TrendPoint>,
    task: Option<Task<()>>,
}
impl ResourceMonitor {
    pub(super) fn new(
        client: ResourceClient,
        window_state: WindowState,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut monitor = Self {
            client,
            window_state,
            interests: Interests::default(),
            error: None,
            state: ResourceState::Paused,
            snapshot: None,
            summary: ResourceSummary::default(),
            sampled_at: None,
            network: None,
            trend: VecDeque::with_capacity(TREND_POINTS),
            task: None,
        };
        monitor.start_sampling(cx);
        monitor
    }
    pub fn rehost(&mut self, state: &WindowState, cx: &mut Context<Self>) {
        if self.window_state.handle != state.handle {
            self.window_state = state.clone();
            self.start_sampling(cx);
        }
    }

    pub fn subscribe(&self) -> MonitorInterest {
        self.interests.subscribe()
    }
    pub fn state(&self) -> ResourceState {
        if !self.client.is_connected() {
            return ResourceState::Disconnected;
        }
        if self.interests.demand() == 0 || !self.window_state.content_visible() {
            return ResourceState::Paused;
        }
        freshness(self.state, self.sampled_at, Instant::now())
    }
    pub fn summary(&self) -> Option<&ResourceSummary> {
        (self.state() == ResourceState::Live).then_some(&self.summary)
    }
    pub fn age(&self) -> Option<Duration> {
        self.sampled_at.map(|at| at.elapsed())
    }
    pub(super) fn current_snapshot(&self) -> Option<&ResourceSnapshot> {
        (self.state() == ResourceState::Live)
            .then_some(self.snapshot.as_ref())
            .flatten()
    }
    pub fn retry(&mut self, cx: &mut Context<Self>) {
        if self.window_state.is_locked() {
            return;
        }
        self.task = None;
        self.reset_rates();
        self.sampled_at = None;
        self.error = None;
        self.state = ResourceState::Loading;
        self.start_sampling(cx);
        cx.notify();
    }
    fn reset_rates(&mut self) {
        self.client.reset_rates();
        self.summary.cpu = None;
        self.summary.rx = None;
        self.summary.tx = None;
        if self.trend.back().is_some_and(|p| {
            p.cpu.is_some() || p.memory.is_some() || p.received.is_some() || p.sent.is_some()
        }) {
            self.push_trend(TrendPoint {
                cpu: None,
                memory: None,
                received: None,
                sent: None,
            });
        }
    }
    fn push_trend(&mut self, point: TrendPoint) {
        if self.trend.len() == TREND_POINTS {
            self.trend.pop_front();
        }
        self.trend.push_back(point);
    }
    fn set_state(&mut self, state: ResourceState, cx: &mut Context<Self>) {
        if self.state != state {
            self.state = state;
            cx.notify();
        }
    }
    fn accept(&mut self, snapshot: ResourceSnapshot, cx: &mut Context<Self>) {
        if self.network.as_ref().is_none_or(|name| {
            !snapshot
                .networks
                .iter()
                .any(|network| &network.name == name)
        }) {
            self.network = snapshot
                .networks
                .iter()
                .filter(|n| {
                    (n.name != "lo" || snapshot.networks.len() == 1)
                        && (n.rx_bytes_per_sec.is_some() || n.tx_bytes_per_sec.is_some())
                })
                .max_by(|a, b| {
                    let rate = |n: &rustterm::session::NetworkUsage| {
                        n.rx_bytes_per_sec.unwrap_or(0.) + n.tx_bytes_per_sec.unwrap_or(0.)
                    };
                    rate(a).total_cmp(&rate(b))
                })
                .map(|n| n.name.clone());
            for point in &mut self.trend {
                point.received = None;
                point.sent = None;
            }
        }
        let network = snapshot
            .networks
            .iter()
            .find(|n| Some(&n.name) == self.network.as_ref());
        self.summary = ResourceSummary {
            cpu: snapshot.cpu_percent,
            memory_used: Some(snapshot.memory.used_bytes),
            memory_total: Some(snapshot.memory.total_bytes),
            rx: network.and_then(|n| n.rx_bytes_per_sec),
            tx: network.and_then(|n| n.tx_bytes_per_sec),
            network: self.network.clone(),
        };
        self.sampled_at = Some(snapshot.sampled_at);
        self.snapshot = Some(snapshot);
        self.push_trend(TrendPoint {
            cpu: self.summary.cpu,
            memory: self.summary.memory_percent(),
            received: self.summary.rx,
            sent: self.summary.tx,
        });
        self.error = None;
        self.state = ResourceState::Live;
        cx.notify();
    }
    pub(super) fn select_network(&mut self, name: String, cx: &mut Context<Self>) {
        if self.window_state.is_locked() || self.network.as_ref() == Some(&name) {
            return;
        }
        let Some(network) = self
            .current_snapshot()
            .and_then(|s| s.networks.iter().find(|n| n.name == name))
        else {
            return;
        };
        (self.summary.rx, self.summary.tx) = (network.rx_bytes_per_sec, network.tx_bytes_per_sec);
        self.summary.network = Some(name.clone());
        self.network = Some(name);
        for point in &mut self.trend {
            point.received = None;
            point.sent = None;
        }
        if let Some(point) = self.trend.back_mut() {
            (point.received, point.sent) = (self.summary.rx, self.summary.tx);
        }
        cx.notify();
    }
}
fn freshness(state: ResourceState, sampled_at: Option<Instant>, now: Instant) -> ResourceState {
    if state == ResourceState::Live
        && sampled_at.is_none_or(|at| now.saturating_duration_since(at) >= STALE_AFTER)
    {
        ResourceState::Stale
    } else {
        state
    }
}
pub(super) fn memory_percent(snapshot: &ResourceSnapshot) -> Option<f64> {
    memory_usage_percent(snapshot.memory.used_bytes, snapshot.memory.total_bytes)
}

fn memory_usage_percent(used: u64, total: u64) -> Option<f64> {
    let total = std::num::NonZeroU64::new(total)?;
    Some(used as f64 * 100. / total.get() as f64)
}
