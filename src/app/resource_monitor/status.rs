use super::{ResourceMonitor, ResourceState};
use crate::app::{
    resource_view::{bytes, percent, rate},
    ui,
};
use gpui::{
    Context, Entity, EventEmitter, IntoElement, Render, Subscription, Window, div, prelude::*, px,
    rgb,
};
use rustterm::i18n::{messages as key, tr};

pub enum MetricsEvent {
    Open,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Detail {
    Icon,
    Cpu,
    Memory,
    Network,
}

impl Detail {
    fn width(self) -> f32 {
        match self {
            Self::Icon => 32.,
            Self::Cpu => 96.,
            Self::Memory => 204.,
            Self::Network => 408.,
        }
    }

    fn fit(available: f32) -> Self {
        [Self::Network, Self::Memory, Self::Cpu]
            .into_iter()
            .find(|level| level.width() <= available)
            .unwrap_or(Self::Icon)
    }
}

pub struct MetricsView {
    detail: Detail,
    monitor: Entity<ResourceMonitor>,
    _subscription: Subscription,
}
impl EventEmitter<MetricsEvent> for MetricsView {}
impl MetricsView {
    pub fn new(monitor: Entity<ResourceMonitor>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&monitor, |_, _, cx| cx.notify());
        Self {
            detail: Detail::Icon,
            monitor,
            _subscription: subscription,
        }
    }

    pub fn fit(&mut self, available: f32, cx: &mut Context<Self>) -> f32 {
        let detail = Detail::fit(available);
        if self.detail != detail {
            self.detail = detail;
            cx.notify();
        }
        detail.width()
    }
}
impl ResourceMonitor {
    pub fn state_label(&self) -> &'static str {
        tr(match self.state() {
            ResourceState::Loading => key::RESOURCES_COLLECTING,
            ResourceState::Live => key::RESOURCES_UPDATED_JUST_NOW,
            ResourceState::Stale => key::RESOURCES_STALE,
            ResourceState::Paused => key::RESOURCES_SAMPLING_PAUSED,
            ResourceState::Failed | ResourceState::Unsupported => key::RESOURCES_STATUS_UNAVAILABLE,
            ResourceState::Disconnected => key::RESOURCES_CONNECTION_DISCONNECTED,
        })
    }
    fn tooltip(&self) -> String {
        let scope = tr(if self.is_container() {
            key::RESOURCES_CONTAINER
        } else {
            key::RESOURCES_HOST
        });
        let mut text = format!("{scope} · {}", self.state_label());
        if let Some(summary) = self.summary() {
            let memory = summary.memory_used.zip(summary.memory_total).map_or_else(
                || "—".into(),
                |(used, total)| format!("{} / {}", bytes(used as f64), bytes(total as f64)),
            );
            text.push_str(&format!(
                "\nCPU {} · {} {} ({})\n{} · ↓ {}  ↑ {}",
                percent(summary.cpu),
                tr(key::RESOURCES_MEMORY),
                memory,
                percent(summary.memory_percent()),
                summary
                    .network
                    .as_deref()
                    .unwrap_or(tr(key::TERMINAL_NETWORK)),
                rate(summary.rx),
                rate(summary.tx)
            ));
        }
        if let Some(age) = self.age() {
            text.push_str(&format!(
                "\n{}",
                rustterm::trf!(key::RESOURCES_SAMPLE_AGE, seconds = age.as_secs())
            ));
        }
        if self.state() == ResourceState::Unsupported {
            text.push('\n');
            text.push_str(tr(key::RESOURCES_RESOURCE_MONITORING_REQUIRES_LINUX_PROCFS));
        } else if self.state() == ResourceState::Failed
            && let Some(error) = &self.error
        {
            text.push('\n');
            text.push_str(error);
        }
        text.push_str(&format!("\n{}", tr(key::RESOURCES_OPEN_DETAILS)));
        text
    }
}
impl Render for MetricsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let detail = self.detail;
        let monitor = self.monitor.read(cx);
        let summary = monitor.summary();
        let tooltip = self.monitor.clone();
        let state_color = if matches!(
            monitor.state(),
            ResourceState::Failed | ResourceState::Stale
        ) {
            ui::colors().warning
        } else {
            ui::colors().muted
        };
        div()
            .id("status-resource-summary")
            .w(px(detail.width()))
            .overflow_hidden()
            .h_full()
            .px_2()
            .flex()
            .items_center()
            .gap_2()
            .flex_shrink_0()
            .border_l_1()
            .border_color(rgb(ui::colors().border))
            .text_size(px(11.))
            .cursor_pointer()
            .tab_index(0)
            .hover(|s| s.bg(rgb(ui::colors().hover)))
            .tooltip(move |_, cx| {
                let text = tooltip.read(cx).tooltip();
                cx.new(|_| ui::Tooltip(text)).into()
            })
            .focus(|style| {
                style
                    .bg(rgb(ui::colors().selected))
                    .border_color(rgb(ui::colors().accent))
            })
            .when(detail == Detail::Icon, |bar| {
                bar.child(ui::icon(ui::Icon::Pulse).text_color(rgb(state_color)))
            })
            .when_some(summary.filter(|_| detail >= Detail::Cpu), |bar, summary| {
                bar.child(
                    div()
                        .w(px(78.))
                        .truncate()
                        .child(format!("CPU {}", percent(summary.cpu))),
                )
                .when(detail >= Detail::Memory, |bar| {
                    bar.child(div().w(px(100.)).truncate().child(format!(
                        "{} {}",
                        tr(key::RESOURCES_MEMORY),
                        percent(summary.memory_percent())
                    )))
                })
                .when(detail == Detail::Network, |bar| {
                    bar.child(div().min_w_0().truncate().child(format!(
                        "↓ {}  ↑ {}",
                        rate(summary.rx),
                        rate(summary.tx)
                    )))
                })
            })
            .when(detail != Detail::Icon && summary.is_none(), |bar| {
                bar.child(
                    div()
                        .truncate()
                        .text_color(rgb(state_color))
                        .child(monitor.state_label()),
                )
            })
            .on_click(cx.listener(|_, _, _, cx| cx.emit(MetricsEvent::Open)))
    }
}

#[test]
fn resource_details_fit_their_remaining_space_one_metric_at_a_time() {
    for (width, level) in [
        (48., Detail::Icon),
        (108., Detail::Cpu),
        (235., Detail::Memory),
        (420., Detail::Network),
    ] {
        assert_eq!(Detail::fit(width), level);
    }
}
