use super::*;
use crate::app::ui::{
    ButtonStyle, Icon, icon_button_with_reason, metrics, text_button_with_reason,
};
use gpui::{AnyElement, Div, SharedString, div, prelude::*, px, relative, rgb, uniform_list};

impl RedisView {
    pub(in crate::app::redis_view) fn render_operations(
        &self,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pubsub = self.workspace.selected() == Section::PubSub;
        let count = if pubsub {
            self.ops.messages.rows.len()
        } else {
            self.report().visible.len()
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .when(pubsub, |d| d.child(self.subscription_bar(cx)))
            .when(
                self.workspace.selected() == Section::Server
                    && !self.ops.server.summary.is_empty()
                    && self.tool_height() >= 200.,
                |d| d.child(self.server_summary()),
            )
            .when(!pubsub, |d| d.child(self.report_filter_bar(cx)))
            .child(self.report_header())
            .child(if count == 0 {
                self.empty_report()
            } else {
                self.report_table(count, cx)
            })
            .when(pubsub, |d| d.child(self.publish_bar(cx)))
            .into_any_element()
    }

    fn subscription_bar(&self, cx: &mut Context<Self>) -> Div {
        use SubscriptionStatus::*;
        let (label, reason) = match self.ops.status {
            Idle => (i18n_key::REDIS_SUBSCRIBE, self.section_blocker()),
            Connecting => (
                i18n_key::COMMON_CONNECTING_PROGRESS,
                Some(i18n_key::COMMON_CONNECTING_PROGRESS),
            ),
            Listening => (i18n_key::REDIS_STOP_SUBSCRIPTION, None),
        };
        ui::dock_toolbar()
            .gap_2()
            .child(div().flex_1().min_w_0().map(|d| {
                if self.ops.status == Idle {
                    d.child(self.ops.pattern.clone())
                } else {
                    let pattern = self.ops.pattern.read(cx).value().to_owned();
                    d.child(
                        div()
                            .id("redis-active-pattern")
                            .tooltip(ui::hint(pattern.clone()))
                            .truncate()
                            .font_family(ui::MONOSPACE_FONT)
                            .text_size(px(metrics::BODY))
                            .child(pattern),
                    )
                }
            }))
            .child(
                text_button_with_reason("redis-subscribe", label, ButtonStyle::Neutral, reason)
                    .flex_shrink_0()
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_subscription(cx))),
            )
            .when(!self.ops.messages.rows.is_empty(), |d| {
                d.child(
                    ui::text_button(
                        "clear-messages",
                        i18n_key::REDIS_CLEAR,
                        ButtonStyle::Neutral,
                    )
                    .flex_shrink_0()
                    .on_click(cx.listener(|this, _, _, cx| {
                        if !this.window_state.is_locked() {
                            this.ops.messages = Messages::default();
                            cx.notify();
                        }
                    })),
                )
            })
    }

    fn publish_bar(&self, cx: &mut Context<Self>) -> Div {
        ui::dock_toolbar()
            .gap_2()
            .border_t_1()
            .border_color(rgb(ui::colors().border))
            .child(
                div()
                    .w(relative(0.32))
                    .max_w(px(250.))
                    .child(self.ops.channel.clone()),
            )
            .child(div().flex_1().min_w_0().child(self.ops.payload.clone()))
            .child(
                text_button_with_reason(
                    "publish-message",
                    i18n_key::REDIS_PUBLISH,
                    ButtonStyle::Primary,
                    self.section_blocker(),
                )
                .flex_shrink_0()
                .on_click(cx.listener(|this, _, _, cx| this.publish_message(cx))),
            )
    }

    fn server_summary(&self) -> Div {
        let theme = ui::colors();
        div()
            .flex()
            .flex_shrink_0()
            .p_2()
            .gap_2()
            .children(self.ops.server.summary.iter().map(|metric| {
                let name = metric.name;
                div()
                    .id(name)
                    .debug_selector(move || name.into())
                    .tooltip(ui::hint(format!("{name} · {}", metric.value)))
                    .flex_1()
                    .min_w_0()
                    .px_1()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(metrics::CAPTION))
                            .text_color(rgb(theme.muted))
                            .child(tr(metric.label)),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(15.))
                            .text_color(rgb(theme.text))
                            .font_family(ui::MONOSPACE_FONT)
                            .child(metric.value.clone()),
                    )
            }))
    }

    fn report_filter_bar(&self, cx: &Context<Self>) -> Div {
        let report = self.report();
        ui::dock_toolbar()
            .px_2()
            .gap_2()
            .when_some(report.filter.as_ref(), |d, filter| {
                d.child(
                    div()
                        .id("redis-report-filter")
                        .debug_selector(|| "redis-report-filter".into())
                        .min_w_0()
                        .flex_1()
                        .child(filter.clone()),
                )
                .when(!filter.read(cx).value().is_empty(), |d| {
                    let filter = filter.clone();
                    d.child(
                        ui::icon_button(
                            "redis-report-clear",
                            Icon::Close,
                            i18n_key::REDIS_CLEAR_FILTER,
                        )
                        .debug_selector(|| "redis-report-clear".into())
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.clear_report_filter(cx);
                                filter.read(cx).focus_handle().focus(window, cx);
                            },
                        )),
                    )
                })
            })
            .when_some(
                report
                    .sampled
                    .as_ref()
                    .filter(|_| self.detail_width() >= 372.),
                |d, time| {
                    d.child(
                        div()
                            .id("redis-sampled")
                            .flex_shrink_0()
                            .text_color(rgb(ui::colors().muted))
                            .text_size(px(metrics::CAPTION))
                            .tooltip(ui::hint(tr(i18n_key::REDIS_LAST_SNAPSHOT)))
                            .child(time.clone()),
                    )
                },
            )
            .child(
                icon_button_with_reason(
                    "refresh-redis-status",
                    Icon::Refresh,
                    i18n_key::COMMON_REFRESH,
                    self.report_blocker(),
                )
                .on_click(cx.listener(|this, _, _, cx| this.refresh_operations(cx))),
            )
    }

    fn report_header(&self) -> Div {
        let table = self.workspace.selected();
        let header = report_line()
            .h(px(34.))
            .pr(px(metrics::INSET + ui::SCROLLBAR_WIDTH))
            .flex_shrink_0()
            .bg(rgb(ui::colors().surface))
            .border_color(rgb(ui::colors().border))
            .text_color(rgb(ui::colors().muted))
            .text_size(px(metrics::CAPTION));
        match table {
            Section::Server => pair(
                header,
                tr(i18n_key::REDIS_METRIC),
                tr(i18n_key::CONNECTIONS_VALUE),
            ),
            Section::PubSub => pair(
                header,
                tr(i18n_key::REDIS_CHANNEL),
                tr(i18n_key::REDIS_MESSAGE),
            ),
            Section::SlowLog => query(
                header,
                self.detail_width() < 600.,
                "ID",
                tr(i18n_key::REDIS_TIME),
                tr(i18n_key::REDIS_DURATION),
                tr(i18n_key::REDIS_COMMAND),
            ),
            Section::Keys | Section::Console => header,
        }
    }

    fn empty_report(&self) -> AnyElement {
        let message = match self.workspace.selected() {
            Section::PubSub => i18n_key::REDIS_NO_MESSAGES,
            _ if self.report().pending.is_some() => i18n_key::COMMON_LOADING,
            _ => i18n_key::REDIS_NO_RESULTS,
        };
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(metrics::BODY))
            .text_color(rgb(ui::colors().muted))
            .child(tr(message))
            .into_any_element()
    }

    fn report_table(&self, count: usize, cx: &mut Context<Self>) -> AnyElement {
        let scroll = if self.workspace.selected() == Section::PubSub {
            &self.ops.messages.scroll
        } else {
            &self.report().scroll
        };
        let list = uniform_list(
            "redis-operations-list",
            count,
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                range.map(|index| this.report_row(index, cx)).collect()
            }),
        )
        .map(ui::preserve_scroll_axes)
        .track_scroll(scroll)
        .flex_1()
        .min_h_0();
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .pr(px(ui::SCROLLBAR_WIDTH))
            .child(list)
            .child(ui::scrollbars(
                "redis-operations-bars",
                None,
                Some(scroll.0.borrow().base_handle.clone()),
            ))
            .into_any_element()
    }

    fn report_row(&self, index: usize, cx: &Context<Self>) -> AnyElement {
        let data = report_line()
            .group("report-row")
            .font_family(ui::MONOSPACE_FONT);
        let (line, hint) = if self.workspace.selected() == Section::PubSub {
            let Some((channel, payload)) = self.ops.messages.rows.get(index) else {
                return div().into_any_element();
            };
            (
                pair(data, channel, payload),
                format!("{channel}\n{payload}"),
            )
        } else {
            match self.report().row(index) {
                Some(Row::Group(group)) => {
                    return report_line()
                        .bg(rgb(ui::colors().surface))
                        .text_color(rgb(ui::colors().accent))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(group.clone())
                        .into_any_element();
                }
                Some(Row::Metric(name, value)) => {
                    (pair(data, name, value), format!("{name}\n{value}"))
                }
                Some(Row::Query {
                    id,
                    timestamp,
                    time,
                    duration,
                    command,
                }) => {
                    let compact = self.detail_width() < 600.;
                    let time = if compact { time } else { timestamp };
                    (
                        query(data, compact, id, time, duration, command),
                        format!("{id} · {timestamp} · {duration}\n{command}"),
                    )
                }
                Some(Row::Invalid) | None => {
                    return report_line()
                        .text_color(rgb(ui::colors().warning))
                        .child(tr(i18n_key::REDIS_INVALID_RESPONSE))
                        .into_any_element();
                }
            }
        };
        line.when(self.workspace.selected() != Section::PubSub, |line| {
            line.child(
                ui::icon_button(
                    ("redis-copy-report", index),
                    Icon::Copy,
                    i18n_key::COMMON_COPY,
                )
                .debug_selector(move || format!("redis-copy-report-{index}"))
                .when(!self.compact(), |d| {
                    d.invisible().group_hover("report-row", |s| s.visible())
                })
                .size(px(22.))
                .flex_shrink_0()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.window_state.is_locked() {
                        return;
                    }
                    let Some(Row::Metric(_, text) | Row::Query { command: text, .. }) =
                        this.report().row(index)
                    else {
                        return;
                    };
                    crate::app::clipboard::write(cx, ClipboardItem::new_string(text.to_string()));
                    this.show_success(i18n_key::REDIS_VALUE_COPIED, cx);
                })),
            )
        })
        .id(("redis-report-row", index))
        .hover(|style| style.bg(rgb(ui::colors().hover)))
        .tooltip(ui::hint(hint))
        .into_any_element()
    }
}

fn report_line() -> Div {
    div()
        .w_full()
        .min_w_0()
        .h(px(metrics::ROW))
        .px(px(metrics::INSET))
        .flex()
        .items_center()
        .gap(px(metrics::INSET))
        .overflow_hidden()
        .border_b_1()
        .border_color(rgb(ui::colors().surface))
        .text_size(px(metrics::BODY))
}

fn cell(text: impl Into<SharedString>) -> Div {
    div().min_w_0().truncate().child(text.into())
}

fn pair(line: Div, key: impl Into<SharedString>, value: impl Into<SharedString>) -> Div {
    line.child(cell(key).w(relative(0.42)).max_w(px(360.)).flex_shrink_0())
        .child(cell(value).flex_1())
}

fn query(
    line: Div,
    compact: bool,
    id: impl Into<SharedString>,
    time: impl Into<SharedString>,
    duration: impl Into<SharedString>,
    command: impl Into<SharedString>,
) -> Div {
    line.when(!compact, |line| {
        line.child(cell(id).w(px(66.)).flex_shrink_0())
    })
    .child(
        cell(time)
            .w(px(if compact { 68. } else { 150. }))
            .flex_shrink_0(),
    )
    .child(
        cell(duration)
            .w(px(if compact { 76. } else { 110. }))
            .flex_shrink_0(),
    )
    .child(cell(command).flex_1())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::redis_view::tests::redis_pane;
    use gpui::{point, size};
    use rustterm::redis::PubSubMessage;

    #[gpui::test]
    fn narrow_subscription_keeps_new_messages_visible_until_scrolled_up(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(size(px(360.), px(320.)));
        let mut append = |count| {
            let scroll = view.update_in(cx, |view, _, cx| {
                view.set_layout_size((360., 320.), cx);
                view.workspace.select(Section::PubSub);
                for _ in 0..count {
                    view.ops.messages.push(PubSubMessage {
                        channel: b"events".to_vec(),
                        payload: b"ping".to_vec(),
                    });
                }
                cx.notify();
                view.ops.messages.scroll.0.borrow().base_handle.clone()
            });
            cx.run_until_parked();
            scroll
        };
        let scroll = append(500);
        assert!(scroll.max_offset().y > px(100.));
        assert!((scroll.max_offset().y + scroll.offset().y).abs() <= px(1.));
        scroll.set_offset(point(px(0.), px(-120.)));
        append(2);
        assert_eq!(scroll.offset().y, px(-120. + 2. * metrics::ROW));
    }

    #[gpui::test]
    fn small_overview_keeps_room_for_the_metric_rows(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(size(px(850.), px(550.)));
        view.update_in(cx, |view, window, cx| {
            view.state = ConnectionState::Connected;
            view.set_layout_size((850., 550.), cx);
            view.update_detail(
                b"demo".to_vec(),
                KeyInfo {
                    kind: KeyType::String,
                    data: KeyData::String(b"abc".to_vec()),
                    ttl_ms: -1,
                    length: 3,
                    next: None,
                },
                PageRequest::default(),
                vec![],
            );
            view.ops.set_report(
                Section::Server,
                RedisValue::Bytes(b"# Memory\r\nused_memory_human:123M\r\n".to_vec()),
            );
            view.select_section(Section::Server, window, cx);
        });
        cx.run_until_parked();
        let report = cx.debug_bounds("redis-report-panel").unwrap();
        let filter = cx.debug_bounds("redis-report-filter").unwrap();
        assert!(
            report.bottom() - filter.bottom() >= px(metrics::ROW * 3.),
            "{report:?} {filter:?}"
        );
    }

    #[gpui::test]
    fn overview_summarizes_only_metrics_in_the_current_snapshot(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(size(px(390.), px(440.)));
        view.update_in(cx, |view, window, cx| {
            view.state = ConnectionState::Connected;
            view.set_layout_size((390., 440.), cx);
            let info = concat!(
                "# Clients\r\nconnected_clients:12\r\n",
                "# Memory\r\nused_memory_human:127.29M\r\n",
                "# Stats\r\ninstantaneous_ops_per_sec:339\r\n"
            );
            view.ops
                .set_report(Section::Server, RedisValue::Bytes(info.into()));
            view.select_section(Section::Server, window, cx);
        });
        cx.run_until_parked();
        let filter = cx.debug_bounds("redis-report-filter").unwrap();
        let mut last = px(0.);
        for metric in [
            "used_memory_human",
            "connected_clients",
            "instantaneous_ops_per_sec",
        ] {
            let bounds = cx
                .debug_bounds(metric)
                .unwrap_or_else(|| panic!("{metric} absent from overview"));
            assert!(
                bounds.left() >= last
                    && bounds.right() <= px(390.)
                    && bounds.bottom() <= filter.top()
            );
            last = bounds.right();
        }
        view.update_in(cx, |view, _, cx| {
            view.ops.set_report(
                Section::Server,
                RedisValue::Bytes(b"# Server\r\nredis_version:8.0.4\r\n".to_vec()),
            );
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("redis-report-filter").unwrap().top() < filter.top());
    }
}
