use super::*;
use rustterm::database::processlist::{MysqlMonitor, Process, Snapshot};
use std::time::{Duration, Instant};
mod render;

pub(super) struct MonitorState {
    client: Option<MysqlMonitor>,
    task: Option<Task<()>>,
    poll: Option<Task<()>>,
    request: u64,
    snapshot: Option<Snapshot>,
    rows: Vec<usize>,
    search: Entity<TextInput>,
    database: Entity<TextInput>,
    hide_sleep: bool,
    refresh_secs: u64,
    sort: (usize, bool),
    selected: Option<u64>,
    preview: Option<SqlPreview>,
    scroll: gpui::UniformListScrollHandle,
    horizontal: gpui::ScrollHandle,
    last_attempt: Option<Instant>,
    updated: Option<String>,
    error: Option<Message>,
    busy: bool,
    _subscriptions: Vec<Subscription>,
}
struct SqlPreview {
    sql: String,
    chunks: Vec<std::ops::Range<usize>>,
    scroll: gpui::ListState,
}
#[derive(Clone)]
pub(in crate::app::database_view) struct MonitorDraft {
    search: String,
    database: String,
    hide_sleep: bool,
    refresh_secs: u64,
    sort: (usize, bool),
}
impl MonitorState {
    pub(super) fn composing(&self, cx: &App) -> bool {
        self.search.read(cx).is_composing() || self.database.read(cx).is_composing()
    }
    pub(super) fn new(cx: &mut Context<DatabaseView>) -> Self {
        let search = cx.new(|cx| TextInput::new(i18n_key::DATABASE_SESSIONS_SEARCH, false, cx));
        let database =
            cx.new(|cx| TextInput::new(i18n_key::DATABASE_SESSIONS_DATABASE_FILTER, false, cx));
        let subscriptions = [&search, &database]
            .into_iter()
            .map(|input| {
                cx.subscribe(input, |this, _, event, cx| {
                    if matches!(event, InputEvent::Changed)
                        && let Some(monitor) = &mut this.monitor
                    {
                        monitor.filter_changed(cx);
                        cx.notify();
                    }
                })
            })
            .collect();
        Self {
            client: None,
            task: None,
            poll: None,
            request: 0,
            snapshot: None,
            rows: Vec::new(),
            search,
            database,
            hide_sleep: true,
            refresh_secs: 0,
            sort: (5, true),
            selected: None,
            preview: None,
            scroll: Default::default(),
            horizontal: gpui::ScrollHandle::new(),
            last_attempt: None,
            updated: None,
            error: None,
            busy: false,
            _subscriptions: subscriptions,
        }
    }
    pub(in crate::app::database_view) fn draft(&self, cx: &App) -> MonitorDraft {
        MonitorDraft {
            search: self.search.read(cx).value().into(),
            database: self.database.read(cx).value().into(),
            hide_sleep: self.hide_sleep,
            refresh_secs: self.refresh_secs,
            sort: self.sort,
        }
    }
    pub(in crate::app::database_view) fn restore(
        &mut self,
        draft: MonitorDraft,
        cx: &mut Context<DatabaseView>,
    ) {
        self.search
            .update(cx, |input, cx| input.set_value(draft.search, cx));
        self.database
            .update(cx, |input, cx| input.set_value(draft.database, cx));
        self.hide_sleep = draft.hide_sleep;
        self.refresh_secs = draft.refresh_secs;
        self.sort = draft.sort;
    }
    fn filtered(&self, cx: &App) -> bool {
        !self.search.read(cx).value().is_empty() || !self.database.read(cx).value().is_empty()
    }
    fn filter_changed(&mut self, cx: &App) {
        self.filter(cx);
        if let Some(index) = self.selected_index() {
            self.scroll
                .scroll_to_item(index, gpui::ScrollStrategy::Center);
        } else if !self.rows.is_empty() {
            self.scroll
                .scroll_to_item_strict(0, gpui::ScrollStrategy::Top);
        }
    }
    fn selected_index(&self) -> Option<usize> {
        let id = self.selected?;
        let processes = &self.snapshot.as_ref()?.processes;
        self.rows
            .iter()
            .position(|&i| processes.get(i).is_some_and(|p| p.id == id))
    }
    fn filter(&mut self, cx: &App) {
        self.rows = self
            .snapshot
            .as_ref()
            .map(|snapshot| {
                filtered_rows(
                    &snapshot.processes,
                    self.search.read(cx).value(),
                    self.database.read(cx).value(),
                    self.hide_sleep,
                    self.sort,
                )
            })
            .unwrap_or_default();
        if self.selected_index().is_none() {
            self.selected = None;
            self.preview = None;
        }
    }
    fn select_visible(&mut self, index: usize) {
        let Some(process) = visible_process(self.snapshot.as_ref(), &self.rows, index) else {
            return;
        };
        self.select(process.id);
        self.scroll
            .scroll_to_item(index, gpui::ScrollStrategy::Center);
    }
    fn select(&mut self, id: u64) {
        let same_session = self.selected.replace(id) == Some(id);
        let sql = self
            .snapshot
            .as_ref()
            .and_then(|s| s.processes.iter().find(|p| p.id == id))
            .and_then(|p| p.sql.as_deref());
        if same_session && sql == self.preview.as_ref().map(|v| v.sql.as_str()) {
            return;
        }
        self.preview = sql.map(|sql| {
            let chunks = values::value_chunks(sql);
            SqlPreview {
                scroll: gpui::ListState::new(
                    chunks.len(),
                    gpui::ListAlignment::Top,
                    gpui::px(100.),
                ),
                sql: sql.into(),
                chunks,
            }
        });
    }
}

impl DatabaseView {
    fn monitor_visible(&self) -> bool {
        self.page == WorkspacePage::Sessions
            && self.visible
            && !self.closed
            && self.window_state.visibility.is_visible()
            && !self.window_state.is_locked()
    }
    fn monitor_connected(&self) -> bool {
        self.connection_blocker().is_none()
    }
    pub(super) fn open_sessions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.interactive() || self.monitor.is_none() {
            return;
        }
        self.page = WorkspacePage::Sessions;
        self.object_menu = None;
        self.resize_drag = None;
        self.focus.focus(window, cx);
        self.start_monitor_poll(cx);
        self.refresh_sessions(cx);
        cx.notify();
    }
    pub(super) fn pause_monitor(&mut self) {
        if let Some(monitor) = &mut self.monitor {
            monitor.request = monitor.request.wrapping_add(1);
            monitor.task = None;
            monitor.poll = None;
            monitor.busy = false;
        }
    }
    pub(super) fn close_monitor(&mut self) {
        self.pause_monitor();
        if let Some(monitor) = &mut self.monitor
            && let Some(client) = monitor.client.take()
        {
            client.close();
        }
    }
    pub(super) fn start_monitor_poll(&mut self, cx: &mut Context<Self>) {
        let Some(monitor) = &mut self.monitor else {
            return;
        };
        let poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                if this
                    .update(cx, |this, cx| {
                        if this.closed || this.page != WorkspacePage::Sessions {
                            return false;
                        }
                        let visible = this.monitor_visible();
                        let connected = this.monitor_connected();
                        let Some(monitor) = &mut this.monitor else {
                            return false;
                        };
                        if !visible && monitor.busy {
                            monitor.request = monitor.request.wrapping_add(1);
                            monitor.task = None;
                            monitor.busy = false;
                            cx.notify();
                        }
                        if refresh_due(
                            monitor.last_attempt,
                            monitor.refresh_secs,
                            monitor.busy,
                            visible && connected,
                        ) {
                            this.refresh_sessions(cx);
                        }
                        true
                    })
                    .ok()
                    != Some(true)
                {
                    break;
                }
            }
        });
        monitor.poll = Some(poll);
    }
    pub(super) fn refresh_sessions(&mut self, cx: &mut Context<Self>) {
        if !self.monitor_visible() || !self.monitor_connected() {
            return;
        }
        let Some(monitor) = &mut self.monitor else {
            return;
        };
        if monitor.busy {
            return;
        }
        let Some(connection) = self.client.as_ref() else {
            return;
        };
        if monitor.client.is_none() {
            match connection.mysql_monitor() {
                Ok(client) => monitor.client = Some(client),
                Err(error) => {
                    monitor.error = Some(Message::from_error(error));
                    cx.notify();
                    return;
                }
            }
        }
        let Some(client) = monitor.client.clone() else {
            return;
        };
        monitor.busy = true;
        monitor.error = None;
        monitor.last_attempt = Some(Instant::now());
        monitor.request = monitor.request.wrapping_add(1);
        let request = monitor.request;
        let generation = self.generation;
        let task = cx
            .background_executor()
            .spawn(async move { client.snapshot().await });
        monitor.task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.closed || this.generation != generation {
                    return;
                }
                let Some(monitor) = &mut this.monitor else {
                    return;
                };
                if monitor.request != request {
                    return;
                }
                monitor.busy = false;
                match result {
                    Ok(snapshot) => {
                        monitor.snapshot = Some(snapshot);
                        monitor.updated = Some(chrono::Local::now().format("%H:%M:%S").to_string());
                        monitor.filter(cx);
                        if let Some(id) = monitor.selected {
                            monitor.select(id);
                        }
                    }
                    Err(error) => {
                        monitor.error = Some(Message::from_error(error));
                        monitor.refresh_secs = 0;
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
    fn clear_session_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.interactive() || self.input_composing(cx) {
            return;
        }
        let Some(monitor) = &mut self.monitor else {
            return;
        };
        for input in [&monitor.search, &monitor.database] {
            input.update(cx, |input, cx| input.set_value("", cx));
        }
        monitor.filter_changed(cx);
        monitor.search.read(cx).focus_handle().focus(window, cx);
        cx.notify();
    }
    pub(super) fn monitor_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.page != WorkspacePage::Sessions {
            return false;
        }
        let Some(monitor) = &mut self.monitor else {
            return false;
        };
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        if key == "f5" {
            self.refresh_sessions(cx);
            return true;
        }
        if modifiers.control && !modifiers.alt && !modifiers.platform && key == "f" {
            monitor.search.update(cx, |input, cx| {
                input.focus_handle().focus(window, cx);
                input.select_all(cx);
            });
            return true;
        }
        if key == "escape"
            && [&monitor.search, &monitor.database]
                .iter()
                .any(|input| input.read(cx).focus_handle().is_focused(window))
        {
            if monitor.filtered(cx) {
                self.clear_session_filters(window, cx);
            } else {
                self.focus.focus(window, cx);
            }
            return true;
        }
        if !self.focus.is_focused(window) {
            return false;
        }
        if key == "escape" && monitor.selected.is_some() {
            monitor.selected = None;
            monitor.preview = None;
            cx.notify();
            return true;
        }
        if modifiers.control && key == "c" {
            if let Some(preview) = &monitor.preview {
                crate::app::clipboard::write(cx, ClipboardItem::new_string(preview.sql.clone()));
            }
            return true;
        }
        if !modifiers.control
            && !modifiers.alt
            && !modifiers.platform
            && matches!(key, "up" | "down")
            && !monitor.rows.is_empty()
        {
            let next = match (monitor.selected_index(), key) {
                (Some(i), "up") => i.saturating_sub(1),
                (Some(i), _) => (i + 1).min(monitor.rows.len() - 1),
                _ => 0,
            };
            monitor.select_visible(next);
            cx.notify();
            return true;
        }
        false
    }
}
fn refresh_due(last: Option<Instant>, seconds: u64, busy: bool, visible: bool) -> bool {
    visible
        && !busy
        && seconds > 0
        && last.is_none_or(|last| last.elapsed() >= Duration::from_secs(seconds))
}

fn visible_process<'a>(
    snapshot: Option<&'a Snapshot>,
    rows: &[usize],
    index: usize,
) -> Option<&'a Process> {
    snapshot?.processes.get(*rows.get(index)?)
}

fn filtered_rows(
    processes: &[Process],
    search: &str,
    database: &str,
    hide_sleep: bool,
    sort: (usize, bool),
) -> Vec<usize> {
    let search = search.trim().to_lowercase();
    let database = database.trim().to_lowercase();
    let mut rows: Vec<_> = processes
        .iter()
        .enumerate()
        .filter(|(_, p)| {
            (!hide_sleep || !p.command.eq_ignore_ascii_case("sleep"))
                && (database.is_empty()
                    || p.database
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&database))
                && (search.is_empty()
                    || [
                        p.user.as_str(),
                        p.host.as_str(),
                        p.command.as_str(),
                        p.state.as_deref().unwrap_or(""),
                        p.sql.as_deref().unwrap_or(""),
                    ]
                    .iter()
                    .any(|s| s.to_lowercase().contains(&search))
                    || p.id.to_string().contains(&search))
        })
        .map(|(i, _)| i)
        .collect();
    rows.sort_by(|&a, &b| {
        let (a, b) = (&processes[a], &processes[b]);
        let order = match sort.0 {
            0 => a.id.cmp(&b.id),
            1 => a.user.cmp(&b.user),
            2 => a.host.cmp(&b.host),
            3 => a.database.cmp(&b.database),
            4 => a.command.cmp(&b.command),
            5 => a.seconds.cmp(&b.seconds),
            6 => a.state.cmp(&b.state),
            _ => a.sql.cmp(&b.sql),
        };
        (if sort.1 { order.reverse() } else { order }).then_with(|| a.id.cmp(&b.id))
    });
    rows
}
#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{px, size};

    fn session_pane(
        app: &mut gpui::TestAppContext,
    ) -> (Entity<DatabaseView>, &mut gpui::VisualTestContext) {
        let (view, cx) = super::super::tests::database_pane(app);
        view.update_in(cx, |view, window, cx| {
            view.config = DatabaseConfig::Mysql(rustterm::config::SqlConfig::mysql());
            let mut monitor = MonitorState::new(cx);
            monitor.snapshot = Some(Snapshot {
                processes: vec![
                    process(55, 91, "Query", Some("orders")),
                    process(78, 15, "Query", Some("billing")),
                    process(89, 6, "Sleep", None),
                ],
                visibility: rustterm::database::processlist::Visibility::Own,
                truncated: false,
                elapsed: Duration::ZERO,
            });
            monitor.updated = Some("12:34:56".into());
            monitor.filter(cx);
            monitor.select(55);
            view.monitor = Some(monitor);
            view.page = WorkspacePage::Sessions;
            view.focus.focus(window, cx);
            cx.notify();
        });
        cx.run_until_parked();
        (view, cx)
    }

    #[gpui::test]
    fn narrow_sessions_keep_refresh_filters_selection_and_sql_controls_in_view(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = session_pane(app);
        for (width, height) in [(360., 350.), (480., 360.), (600., 390.), (960., 540.)] {
            cx.simulate_resize(size(px(width), px(height)));
            view.update_in(cx, |view, _, cx| view.set_layout_size((width, height), cx));
            cx.run_until_parked();
            let mut bounds = |id| cx.debug_bounds(id).expect(id);
            let refresh = bounds("sessions-refresh");
            for id in [
                "session-interval-0",
                "session-interval-2",
                "session-interval-5",
                "session-interval-10",
            ] {
                assert!(
                    (bounds(id).center().y - refresh.center().y).abs() < px(2.),
                    "{id} wrapped at {width}"
                );
            }
            for id in [
                "sessions-search",
                "sessions-database",
                "sessions-hide-sleep",
                "session-column-7",
                "copy-session-sql",
                "close-session-sql",
            ] {
                let rect = bounds(id);
                assert!(
                    rect.left() >= px(0.)
                        && rect.right() <= px(width)
                        && rect.bottom() <= px(height),
                    "{id} at {width}: {rect:?}"
                );
            }
            let row = bounds("session-row-0");
            let copy = bounds("copy-session-sql");
            assert!(
                row.bottom() <= copy.top(),
                "selected process covered at {width}: row={row:?}, copy={copy:?}"
            );
        }
    }

    #[gpui::test]
    fn escape_in_the_filter_clears_it_without_dismissing_the_selected_query(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = session_pane(app);
        cx.simulate_keystrokes("ctrl-f");
        cx.simulate_input("55");
        view.read_with(cx, |view, _| {
            assert_eq!(view.monitor.as_ref().unwrap().rows, [0]);
        });
        cx.simulate_keystrokes("escape");
        view.read_with(cx, |view, cx| {
            let monitor = view.monitor.as_ref().unwrap();
            assert!(!monitor.filtered(cx));
            assert_eq!(monitor.rows, [0, 1]);
            assert_eq!(monitor.selected, Some(55));
            assert!(monitor.preview.is_some());
        });
    }

    #[gpui::test]
    fn clearing_session_filters_restores_the_snapshot_and_preserves_sleep_visibility(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = session_pane(app);
        cx.simulate_resize(size(px(360.), px(350.)));
        view.update_in(cx, |view, _, cx| {
            view.set_layout_size((360., 350.), cx);
            let monitor = view.monitor.as_mut().unwrap();
            monitor
                .search
                .update(cx, |input, cx| input.set_value("absent", cx));
            monitor
                .database
                .update(cx, |input, cx| input.set_value("unknown", cx));
            monitor.filter(cx);
            assert!(monitor.rows.is_empty());
            cx.notify();
        });
        cx.run_until_parked();
        let clear = cx.debug_bounds("sessions-clear").expect("clear filters");
        cx.simulate_click(clear.center(), Default::default());
        view.read_with(cx, |view, cx| {
            let monitor = view.monitor.as_ref().unwrap();
            assert!(monitor.search.read(cx).value().is_empty());
            assert!(monitor.database.read(cx).value().is_empty());
            assert_eq!(monitor.rows, [0, 1]);
            assert!(monitor.hide_sleep && !monitor.busy);
            assert!(monitor.selected.is_none() && monitor.preview.is_none());
        });
    }

    #[test]
    fn expired_process_rows_do_not_access_a_replaced_snapshot() {
        let snapshot = Snapshot {
            processes: vec![process(1, 0, "Query", None)],
            visibility: rustterm::database::processlist::Visibility::Own,
            truncated: false,
            elapsed: Duration::ZERO,
        };
        assert_eq!(visible_process(Some(&snapshot), &[0], 0).unwrap().id, 1);
        assert!(visible_process(None, &[0], 0).is_none());
        assert!(visible_process(Some(&snapshot), &[], 0).is_none());
        assert!(visible_process(Some(&snapshot), &[1], 0).is_none());
    }
    fn process(id: u64, seconds: u64, command: &str, database: Option<&str>) -> Process {
        Process {
            id,
            user: "app".into(),
            host: "host:123".into(),
            database: database.map(str::to_owned),
            command: command.into(),
            seconds: Some(seconds),
            state: None,
            sql: Some("SELECT 中文".into()),
        }
    }
    #[test]
    fn filtering_and_numeric_sort_preserve_ids_and_null_databases() {
        let p = vec![
            process(3, 2, "Query", Some("analytics")),
            process(2, 100, "Query", None),
            process(1, 10, "Sleep", Some("analytics")),
        ];
        assert_eq!(filtered_rows(&p, "", "", true, (5, true)), [1, 0]);
        assert_eq!(
            filtered_rows(&p, "中文", "ANALYTICS", false, (5, false)),
            [0, 2]
        );
        assert_eq!(
            filtered_rows(&p, "host:123", "", false, (0, false)),
            [2, 1, 0]
        );
    }
    #[test]
    fn refresh_policy_never_polls_manual_hidden_or_busy_views() {
        let old = Some(Instant::now() - Duration::from_secs(10));
        assert!(refresh_due(old, 5, false, true));
        assert!(!refresh_due(old, 0, false, true));
        assert!(!refresh_due(old, 5, true, true));
        assert!(!refresh_due(old, 5, false, false));
        assert!(!refresh_due(Some(Instant::now()), 5, false, true));
    }
}
