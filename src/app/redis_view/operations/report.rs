use super::*;
use gpui::SharedString;

pub(super) struct Metric {
    pub name: &'static str,
    pub label: &'static str,
    pub value: SharedString,
}

const SUMMARY: [(&str, &str); 3] = [
    ("used_memory_human", i18n_key::REDIS_USED_MEMORY),
    ("connected_clients", i18n_key::REDIS_CONNECTED_CLIENTS),
    ("instantaneous_ops_per_sec", i18n_key::REDIS_OPS_PER_SECOND),
];

#[derive(Default)]
pub(super) struct Report {
    pub rows: Vec<Row>,
    pub visible: Vec<usize>,
    pub scroll: UniformListScrollHandle,
    pub pending: Option<Task<()>>,
    pub error: Option<RedisError>,
    pub filter: Option<Entity<TextInput>>,
    query: String,
    pub sampled: Option<SharedString>,
    pub summary: Vec<Metric>,
    changes: Option<Subscription>,
}

impl Report {
    pub fn loaded(&self) -> bool {
        self.sampled.is_some() || self.pending.is_some()
    }

    pub fn ensure_filter(&mut self, section: Section, cx: &mut Context<RedisView>) {
        if self.filter.is_some() {
            return;
        }
        let placeholder = if section == Section::Server {
            i18n_key::REDIS_FIND_METRIC
        } else {
            i18n_key::REDIS_FIND_QUERY
        };
        let filter = input(placeholder, "", cx);
        self.changes = Some(cx.subscribe(&filter, move |this, source, event, cx| {
            if matches!(event, InputEvent::Changed) {
                let report = this.ops.report_mut(section);
                report.query = source.read(cx).value().trim().to_lowercase();
                report.reindex();
                report.scroll.scroll_to_item_strict(0, ScrollStrategy::Top);
                cx.notify();
            }
        }));
        self.filter = Some(filter);
    }

    pub fn clear(&mut self, cx: &mut Context<RedisView>) {
        if let Some(input) = &self.filter {
            input.update(cx, |input, cx| input.set_value("", cx));
        }
        self.query.clear();
        self.reindex();
        self.scroll.scroll_to_item_strict(0, ScrollStrategy::Top);
        cx.notify();
    }

    pub fn install(&mut self, rows: Vec<Row>) {
        self.rows = rows;
        self.error = None;
        self.sampled = Some(chrono::Local::now().format("%H:%M:%S").to_string().into());
        self.summary = SUMMARY
            .into_iter()
            .filter_map(|(name, label)| {
                self.rows.iter().find_map(|row| match row {
                    Row::Metric(key, value)
                        if key == name && !value.is_empty() && value.len() <= 32 =>
                    {
                        Some(Metric {
                            name,
                            label,
                            value: value.clone(),
                        })
                    }
                    _ => None,
                })
            })
            .collect();
        self.reindex();
    }

    pub fn row(&self, visible_index: usize) -> Option<&Row> {
        self.rows.get(*self.visible.get(visible_index)?)
    }

    fn reindex(&mut self) {
        self.visible.clear();
        if self.query.is_empty() {
            self.visible.extend(0..self.rows.len());
            return;
        }
        // Show a section heading only when it contains a match. Searching
        // for the section itself reveals all its metrics.
        let mut header = None;
        let mut group_matches = false;
        let matches = |s: &str| s.to_lowercase().contains(&self.query);
        for (index, row) in self.rows.iter().enumerate() {
            let hit = match row {
                Row::Group(name) => {
                    header = Some(index);
                    group_matches = matches(name);
                    continue;
                }
                Row::Metric(name, value) => group_matches || matches(name) || matches(value),
                Row::Query {
                    id,
                    timestamp,
                    duration,
                    command,
                    ..
                } => [id, timestamp, duration, command]
                    .iter()
                    .any(|s| matches(s)),
                Row::Invalid => false,
            };
            if hit {
                self.visible.extend(header.take());
                self.visible.push(index);
            }
        }
    }
}

impl RedisView {
    pub(super) fn report_blocker(&self) -> Option<&'static str> {
        self.connection_blocker()
            .or(self
                .window_state
                .is_locked()
                .then_some(i18n_key::SETTINGS_UNLOCK))
            .or_else(|| {
                self.report()
                    .pending
                    .is_some()
                    .then_some(i18n_key::COMMON_WAIT_FOR_THE_CURRENT_REDIS_REQUEST_TO_FINISH)
            })
    }
}
