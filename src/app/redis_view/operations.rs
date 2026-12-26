use super::*;
use rows::{Messages, Row, operation_rows};

mod report;
use report::Report;
mod rows;
mod view;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Section {
    Keys,
    Console,
    Server,
    SlowLog,
    PubSub,
}

impl Section {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Console => i18n_key::REDIS_REDIS_CONSOLE,
            Self::Keys => i18n_key::REDIS_KEYS,
            Self::Server => i18n_key::REDIS_SERVER_STATUS,
            Self::SlowLog => i18n_key::REDIS_SLOW_QUERIES,
            Self::PubSub => i18n_key::REDIS_PUB_SUB,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SubscriptionStatus {
    Idle,
    Connecting,
    Listening,
}

pub(super) struct Operations {
    server: Report,
    slow: Report,
    pub server_version: Option<gpui::SharedString>,
    messages: Messages,
    pub pattern: Entity<TextInput>,
    pub channel: Entity<TextInput>,
    pub payload: Entity<TextInput>,
    publishing: Option<Task<()>>,
    subscription: Option<Task<()>>,
    status: SubscriptionStatus,
}
impl Operations {
    pub fn new(cx: &mut Context<RedisView>) -> Self {
        Self {
            server: Report::default(),
            slow: Report::default(),
            server_version: None,
            messages: Messages::default(),
            pattern: input(i18n_key::REDIS_CHANNEL_PATTERN, "*", cx),
            channel: input(i18n_key::REDIS_PUBLISH_CHANNEL, "", cx),
            payload: input(i18n_key::REDIS_MESSAGE, "", cx),
            publishing: None,
            subscription: None,
            status: SubscriptionStatus::Idle,
        }
    }
    pub(super) fn subscribed(&self) -> bool {
        self.status != SubscriptionStatus::Idle
    }

    fn report_mut(&mut self, section: Section) -> &mut Report {
        if section == Section::SlowLog {
            &mut self.slow
        } else {
            &mut self.server
        }
    }

    fn set_report(&mut self, section: Section, value: RedisValue) {
        self.report_mut(section)
            .install(operation_rows(section, value));
        // Reuse an explicitly requested INFO report. Browsing keys needs no
        // additional permission or startup round trip.
        if section == Section::Server {
            self.server_version = self.server.rows.iter().find_map(|row| match row {
                Row::Metric(name, version)
                    if name == "redis_version"
                        && !version.is_empty()
                        && version.len() <= 32
                        && version
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b".+-_".contains(&b)) =>
                {
                    Some(version.clone())
                }
                _ => None,
            });
        }
    }

    pub fn disconnect(&mut self) {
        self.server_version = None;
        self.server = Report::default();
        self.slow = Report::default();
        self.publishing = None;
        self.subscription = None;
        self.status = SubscriptionStatus::Idle;
    }
}
impl RedisView {
    fn report(&self) -> &Report {
        if self.workspace.selected() == Section::SlowLog {
            &self.ops.slow
        } else {
            &self.ops.server
        }
    }
    pub(super) fn active_report_filter(&self) -> Option<&Entity<TextInput>> {
        match self.workspace.selected() {
            Section::Server | Section::SlowLog => self.report().filter.as_ref(),
            _ => None,
        }
    }
    pub(super) fn clear_report_filter(&mut self, cx: &mut Context<Self>) {
        self.ops.report_mut(self.workspace.selected()).clear(cx);
    }

    pub(super) fn can_select_section(&self) -> bool {
        self.section_blocker().is_none()
    }

    pub(super) fn section_blocker(&self) -> Option<&'static str> {
        self.request_blocker()
            .or(self
                .ops
                .publishing
                .is_some()
                .then_some(i18n_key::COMMON_WAIT_FOR_THE_CURRENT_REDIS_REQUEST_TO_FINISH))
            .or(self
                .window_state
                .is_locked()
                .then_some(i18n_key::SETTINGS_UNLOCK))
    }

    pub(super) fn select_section(
        &mut self,
        section: Section,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_switch_tab() {
            return;
        }
        self.workspace.select(section);
        self.error = None;
        self.clear_success();
        match section {
            Section::Console => self.console.input.read(cx).focus_handle().focus(window, cx),
            Section::PubSub if self.ops.status == SubscriptionStatus::Idle => {
                self.ops.pattern.read(cx).focus_handle().focus(window, cx)
            }
            Section::Keys => self.focus.focus(window, cx),
            _ => self.tool_focus.focus(window, cx),
        }
        if matches!(section, Section::Server | Section::SlowLog) {
            let report = self.ops.report_mut(section);
            report.ensure_filter(section, cx);
            if !report.loaded() {
                self.refresh_operations(cx);
            } else if let Some(error) = report.error.clone() {
                self.error = Some(ViewError::Backend(error));
            }
        }
        if section == Section::Keys {
            self.load_document(false, cx);
        }
        self.reveal_tab();
        cx.notify();
    }

    pub(super) fn refresh_operations(&mut self, cx: &mut Context<Self>) {
        if !matches!(
            self.workspace.selected(),
            Section::Server | Section::SlowLog
        ) || self.report_blocker().is_some()
        {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let section = self.workspace.selected();
        let generation = self.generation;
        let task = cx.background_executor().spawn(async move {
            if section == Section::SlowLog {
                client.slow_log().await
            } else {
                client
                    .command(0, vec![b"INFO".to_vec(), b"all".to_vec()])
                    .await
            }
        });
        self.ops.report_mut(section).pending = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation || this.closed {
                    return;
                }
                let report = this.ops.report_mut(section);
                report.pending = None;
                let active = this.workspace.selected() == section;
                match result {
                    Ok(value) => {
                        this.ops.set_report(section, value);
                        if active {
                            this.error = None;
                        }
                    }
                    Err(error) => {
                        this.ops.report_mut(section).error = Some(error.clone());
                        if active || this.client.as_ref().is_some_and(RedisClient::is_closed) {
                            this.fail(error, cx);
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn toggle_subscription(&mut self, cx: &mut Context<Self>) {
        if self.window_state.is_locked() || self.ops.status == SubscriptionStatus::Connecting {
            return;
        }
        if self.ops.status == SubscriptionStatus::Listening {
            self.ops.subscription = None;
            self.ops.status = SubscriptionStatus::Idle;
            cx.notify();
            return;
        }
        if self.request_blocker().is_some() || self.ops.pattern.read(cx).is_composing() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let pattern = self.ops.pattern.read(cx).value().to_owned();
        let generation = self.generation;
        self.ops.status = SubscriptionStatus::Connecting;
        self.ops.subscription = Some(cx.spawn(async move |this, cx| {
            let mut subscription = match client.subscribe(pattern).await {
                Ok(subscription) => subscription,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        if this.generation == generation {
                            this.ops.status = SubscriptionStatus::Idle;
                            this.fail(error, cx);
                        }
                    });
                    return;
                }
            };
            let ready = this
                .update(cx, |this, cx| {
                    if this.generation != generation || this.closed {
                        return false;
                    }
                    this.ops.status = SubscriptionStatus::Listening;
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !ready {
                return;
            }
            while let Some(message) = subscription.receive().await {
                let failed = message.is_err();
                let keep = this
                    .update(cx, |this, cx| {
                        if this.generation != generation || this.closed {
                            return false;
                        }
                        match message {
                            Ok(message) => {
                                this.ops.messages.push(message);
                                if this.workspace.selected() == Section::PubSub
                                    && this.visible
                                    && !this.window_state.is_locked()
                                {
                                    cx.notify();
                                }
                            }
                            Err(error) => {
                                this.ops.status = SubscriptionStatus::Idle;
                                this.error = Some(ViewError::Backend(error));
                                cx.notify();
                            }
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep || failed {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.ops.status = SubscriptionStatus::Idle;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    pub(super) fn publish_message(&mut self, cx: &mut Context<Self>) {
        if self.section_blocker().is_some() || self.input_composing(cx) {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let channel = self.ops.channel.read(cx).value().as_bytes().to_vec();
        let payload = self.ops.payload.read(cx).value().as_bytes().to_vec();
        let generation = self.generation;
        self.ops.publishing = Some(cx.spawn(async move |this, cx| {
            let result = client.publish(channel, payload).await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation || this.closed {
                    return;
                }
                this.ops.publishing = None;
                match result {
                    Ok(RedisValue::Integer(count)) if count >= 0 => this.show_success(
                        Message::with_arg(
                            i18n_key::REDIS_MESSAGE_PUBLISHED_SUBSCRIBER_COUNT,
                            "count",
                            count,
                        ),
                        cx,
                    ),
                    Ok(_) => this.fail(RedisError::Protocol, cx),
                    Err(error) => this.fail(error, cx),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::redis_pane;
    use super::*;

    #[gpui::test]
    fn status_uses_the_last_server_report_only_for_its_connection(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        view.update_in(cx, |view, _, cx| {
            view.state = ConnectionState::Connected;
            view.ops.set_report(
                Section::Server,
                RedisValue::Bytes(b"# Server\r\nredis_version:8.0.5\r\n".to_vec()),
            );
            view.ops
                .set_report(Section::SlowLog, RedisValue::Array(vec![]));
            assert!(view.status_text().contains("8.0.5"));
            view.disconnect(cx);
            view.state = ConnectionState::Connected;
            assert!(!view.status_text().contains("8.0.5"));
        });
    }

    #[gpui::test]
    fn server_metrics_can_be_found_and_copied_without_changing_the_key_search(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(gpui::size(gpui::px(430.), gpui::px(410.)));
        let report = |memory| {
            let text = format!(
                "# Server\r\nredis_version:8.0.5\r\n# Memory\r\nused_memory_human:{memory}K\r\n"
            );
            RedisValue::Bytes(text.into_bytes())
        };
        view.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.state = ConnectionState::Connected;
            view.set_layout_size((430., 410.), cx);
            view.restore_filter("shop:*", cx);
            view.ops.set_report(Section::Server, report(10));
            view.select_section(Section::Server, window, cx);
        });
        cx.run_until_parked();
        let click = |cx: &mut gpui::VisualTestContext, selector: &'static str| {
            let bounds = cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("missing {selector}"));
            assert!(bounds.left() >= gpui::px(0.) && bounds.right() <= gpui::px(430.));
            cx.simulate_click(bounds.center(), Default::default());
            cx.run_until_parked();
        };
        let verify_copy = |cx: &mut gpui::VisualTestContext, expected: &str| {
            click(cx, "redis-copy-report-1");
            view.update(cx, |_, cx| {
                assert_eq!(
                    cx.read_from_clipboard()
                        .and_then(|item| item.text())
                        .as_deref(),
                    Some(expected)
                );
            });
        };
        click(cx, "redis-report-filter");
        cx.simulate_input("HUMAN");
        cx.run_until_parked();
        verify_copy(cx, "10K");
        view.update_in(cx, |view, window, cx| {
            view.select_section(Section::SlowLog, window, cx);
            view.select_section(Section::Server, window, cx);
            view.ops.set_report(Section::Server, report(20));
            cx.notify();
        });
        cx.run_until_parked();
        verify_copy(cx, "20K");
        click(cx, "redis-report-clear");
        verify_copy(cx, "8.0.5");
        view.update_in(cx, |view, window, cx| view.open_search(window, cx));
        cx.run_until_parked();
        cx.simulate_input("HUMAN");
        cx.run_until_parked();
        verify_copy(cx, "20K");
        view.read_with(cx, |view, cx| {
            assert_eq!(view.lookup.input.read(cx).value(), "shop:*")
        });
    }

    #[gpui::test]
    fn selecting_server_while_inspecting_a_key_starts_its_own_read(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        let (client, _server) = super::super::tests::delayed_redis();
        view.update_in(cx, |view, window, cx| {
            view.state = ConnectionState::Connected;
            view.client = Some(client);
            view.open_key(b"user".to_vec(), true, window, cx);
            assert!(view.reading.is_some());
            view.select_section(Section::Server, window, cx);
            assert!(
                view.ops.server.pending.is_some(),
                "server tab stayed empty during key inspection"
            );
            view.select_section(Section::SlowLog, window, cx);
            assert!(view.ops.slow.pending.is_some());
            view.disconnect(cx);
            assert!(view.ops.slow.pending.is_none() && view.ops.server.pending.is_none());
        });
    }
}
