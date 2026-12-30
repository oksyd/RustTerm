use super::*;
use rustterm::terminal::ShellCommand;

#[derive(Clone, Copy)]
pub(super) struct HistoryRecord {
    run: Uuid,
    id: u64,
    can_insert: bool,
    pub(super) has_output: bool,
}

impl HistoryRecord {
    fn resolve(self, current_run: Option<Uuid>, records: &[ShellCommand]) -> Option<&ShellCommand> {
        if current_run != Some(self.run) {
            return None;
        }
        records.iter().find(|command| command.id == self.id)
    }

    pub(super) fn same_execution(self, other: Self) -> bool {
        (self.run, self.id) == (other.run, other.id)
    }

    pub(super) fn hint(self) -> &'static str {
        if self.can_insert {
            i18n_key::WORKSPACE_HISTORY_INSERT_KEYS
        } else {
            i18n_key::TERMINAL_INSERT_REQUIRES_A_SINGLE_LINE_COMMAND_AND_AN_IDLE_SHELL
        }
    }

    fn new(run: Uuid, command: &ShellCommand, can_insert: bool) -> Self {
        Self {
            run,
            id: command.id,
            can_insert: can_insert
                && !command.command.is_empty()
                && !command.command.chars().any(char::is_control),
            has_output: command
                .output
                .as_deref()
                .is_some_and(|output| !output.is_empty()),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum HistoryAction {
    Insert,
    CopyOutput,
    Save,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum HistoryMatch {
    Exact,
    Prefix,
    Phrase,
    Words,
    Directory,
}

fn history_match(record: &ShellCommand, query: &str) -> Option<HistoryMatch> {
    let text = record.command.trim().to_lowercase();
    if let Some(start) = text.find(query) {
        return Some(match start {
            0 if text.len() == query.len() => HistoryMatch::Exact,
            0 => HistoryMatch::Prefix,
            _ => HistoryMatch::Phrase,
        });
    }
    let mut missing = query
        .split_whitespace()
        .filter(|word| !text.contains(word))
        .peekable();
    if missing.peek().is_none() {
        return Some(HistoryMatch::Words);
    }
    let cwd = record.cwd.as_ref()?.to_lowercase();
    missing
        .all(|word| cwd.contains(word))
        .then_some(HistoryMatch::Directory)
}

pub(super) fn history_items(
    run: Uuid,
    records: &[ShellCommand],
    query: &str,
    can_insert: bool,
) -> Vec<Item> {
    let query = query.trim();
    if query.is_empty() {
        return Vec::new();
    }
    // Stable sorting keeps repeated executions newest first within each match.
    let mut matches: Vec<_> = records
        .iter()
        .rev()
        .filter_map(|command| Some((history_match(command, query)?, command)))
        .collect();
    matches.sort_by_key(|&(rank, _)| rank);
    matches
        .into_iter()
        .map(|(_, command)| {
            let status = command
                .exit_status
                .map_or_else(|| "—".into(), |code| code.to_string());
            let mut detail = format!(
                "#{} · {} {status}",
                command.id,
                tr(i18n_key::WORKSPACE_EXIT_STATUS)
            );
            if let Some(cwd) = &command.cwd {
                detail.push_str(" · ");
                detail.push_str(cwd);
            }
            Item {
                label: command.command.replace(['\r', '\n'], " ↵ ").into(),
                detail: detail.into(),
                action: Action::History(HistoryRecord::new(run, command, can_insert)),
            }
        })
        .collect()
}

impl Workspace {
    pub(super) fn run_history_action(
        &mut self,
        row: HistoryRecord,
        action: HistoryAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ui_for(window).palette.is_open()
            || self.ui_for(window).palette.editing.is_some()
            || self.lock_screen.locked
            || self.ui_for(window).palette.has_pending_input(cx)
        {
            return;
        }
        let Some(Pane::Terminal(view)) = self.panes.get(&self.window_focus(window)) else {
            return;
        };
        let view = view.clone();
        let terminal = view.read(cx);
        if !terminal.history_actions_allowed(cx) {
            return;
        }
        let records = terminal.command_records();
        let Some(command) = row.resolve(terminal.history_run(), &records) else {
            return;
        };
        let current = HistoryRecord::new(
            row.run,
            command,
            !self.window_dock(window).overlay && terminal.can_insert_history_command(row.run),
        );
        match action {
            HistoryAction::Insert if current.can_insert => {
                self.close_palette(window, cx);
                self.focus_pane(self.window_focus(window), window, cx);
                view.update(cx, |terminal, cx| {
                    terminal.insert_history_command(row.run, row.id, window, cx)
                });
            }
            HistoryAction::CopyOutput if current.has_output => {
                self.close_palette(window, cx);
                view.update(cx, |terminal, cx| terminal.copy_command_output(row.id, cx));
            }
            HistoryAction::Save => {
                self.edit_quick_command(None, command.command.clone(), window, cx)
            }
            _ => {}
        }
    }

    pub(super) fn history_buttons(
        &self,
        record: HistoryRecord,
        selected: Option<&Palette>,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        // A reconnect can reuse the same command number in the same result row.
        let mut buttons = div()
            .id(record.run)
            .flex()
            .items_center()
            .gap_1()
            .flex_shrink_0();
        for (action, icon, label, focus) in [
            (
                HistoryAction::CopyOutput,
                ui::Icon::Copy,
                i18n_key::TERMINAL_COPY_COMMAND_OUTPUT,
                selected.map(|panel| &panel.history_copy),
            ),
            (
                HistoryAction::Save,
                ui::Icon::Plus,
                i18n_key::WORKSPACE_SAVE_HISTORY_COMMAND,
                selected.map(|panel| &panel.history_save),
            ),
        ] {
            if matches!(action, HistoryAction::CopyOutput) && !record.has_output {
                continue;
            }
            buttons = buttons.child(
                ui::icon_button((label, record.id), icon, label)
                    .tab_stop(focus.is_some())
                    .when_some(focus, |button, focus| button.track_focus(focus))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.run_history_action(record, action, window, cx);
                    })),
            );
        }
        buttons
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustterm::terminal::Terminal;

    #[test]
    fn history_search_reaches_the_oldest_retained_execution() {
        let mut terminal = Terminal::new(80, 24, 100);
        for _ in 0..40 {
            terminal.feed(
                b"\x1b]133;A\x07$ \x1b]133;B\x07make check\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;0\x07",
            );
        }
        let run = Uuid::new_v4();
        let records = terminal.command_history();
        assert_eq!(records.len(), 40);
        let rows = history_items(run, &records, "make check", true);
        assert_eq!(rows.len(), records.len());
        for (row, command) in rows.iter().zip(records.iter().rev()) {
            let execution = row.history_record().unwrap();
            assert_eq!(
                execution.resolve(Some(run), &records).unwrap().id,
                command.id
            );
        }
    }

    #[test]
    fn history_prefers_the_complete_command_over_newer_variants_and_incidental_matches() {
        let mut terminal = Terminal::new(80, 24, 100);
        for command in [
            "git status",
            "git status --short",
            "git status",
            "git status --porcelain",
            "echo git status",
            "git -C repo status",
        ] {
            terminal.feed(format!(
                "\x1b]133;A\x07$ \x1b]133;B\x07{command}\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;0\x07"
            ).as_bytes());
        }
        let records = terminal.command_history();
        let rows = history_items(Uuid::new_v4(), &records, "git status", true);
        assert_eq!(
            rows.iter()
                .map(|row| row.history_record().unwrap().id)
                .collect::<Vec<_>>(),
            [2, 0, 3, 1, 4, 5].map(|index| records[index].id)
        );
    }

    #[test]
    fn history_matches_command_words_before_directory_hits_even_without_a_reported_path() {
        let mut terminal = Terminal::new(80, 24, 100);
        terminal.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07git -C repo status\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;0\x07");
        terminal.feed(b"\x1b]7;file://host/srv/git\x07\x1b]133;A\x07$ \x1b]133;B\x07status\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;0\x07");
        let records = terminal.command_history();
        for query in ["git status", "status git"] {
            let rows = history_items(Uuid::new_v4(), &records, query, true);
            assert_eq!(
                rows.iter().map(|r| r.label.as_ref()).collect::<Vec<&str>>(),
                ["git -C repo status", "status"]
            );
        }
    }

    #[test]
    fn completed_history_without_an_exit_code_shows_an_unknown_status() {
        let mut terminal = Terminal::new(80, 24, 100);
        terminal.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07pwd\r\n\x1b]133;C\x07/srv\r\n\x1b]133;D\x07");
        let rows = history_items(Uuid::new_v4(), &terminal.command_history(), "pwd", true);
        assert!(
            rows[0]
                .detail
                .ends_with(&format!("{} —", tr(i18n_key::WORKSPACE_EXIT_STATUS))),
            "{}",
            rows[0].detail
        );
    }

    #[test]
    fn history_search_tells_identical_commands_apart_by_directory() {
        let mut terminal = Terminal::new(80, 24, 100);
        for (path, command) in [("Web", "git status"), ("Api", "git status"), ("Git", "pwd")] {
            terminal.feed(format!(
                "\x1b]7;file://host/srv/{path}\x07\x1b]133;A\x07$ \x1b]133;B\x07{command}\r\n\x1b]133;C\x07output-only\r\n\x1b]133;D;0\x07"
            ).as_bytes());
        }
        let run = Uuid::new_v4();
        let records = terminal.command_history();
        let find = |query| history_items(run, &records, query, true);
        for query in ["web git status", "git /srv/web", "/srv/web"] {
            let rows = find(query);
            assert_eq!(rows.len(), 1, "{query}");
            assert_eq!(rows[0].label, "git status");
            assert!(rows[0].detail.contains("/srv/Web"));
            assert_eq!(rows[0].history_record().unwrap().id, records[0].id);
        }
        let rows = find("git");
        assert_eq!(rows.len(), 3);
        assert!(rows[0].detail.contains("/srv/Api"));
        assert!(rows[1].detail.contains("/srv/Web"));
        assert_eq!(rows[2].label, "pwd", "directory hits follow command hits");
        assert!(find("output-only").is_empty());
    }

    #[test]
    fn search_shows_each_execution_once_and_leaves_empty_search_to_the_history_entry() {
        let mut terminal = Terminal::new(80, 24, 100);
        terminal.feed(
            b"\x1b]133;A\x07$ \x1b]133;B\x07git status\r\n\x1b]133;C\x07first\r\n\x1b]133;D;1\x07",
        );
        terminal.feed(
            b"\x1b]133;A\x07$ \x1b]133;B\x07git status\r\n\x1b]133;C\x07second\r\n\x1b]133;D;0\x07",
        );
        let records = terminal.command_history();
        assert_eq!(records.len(), 2);
        let run = Uuid::new_v4();
        let rows = history_items(run, &records, "git status", true);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].label, "git status");
        assert_ne!(rows[0].detail, rows[1].detail);
        let latest = rows[0].history_record().unwrap();
        let previous = rows[1].history_record().unwrap();
        assert!(!previous.same_execution(latest));
        for (row, status, output) in [(latest, 0, "second"), (previous, 1, "first")] {
            let command = row.resolve(Some(run), &records).unwrap();
            assert_eq!(command.exit_status, Some(status));
            assert!(row.has_output && command.output.as_deref().unwrap().contains(output));
        }
        assert!(previous.resolve(Some(run), &records[1..]).is_none());
        assert!(latest.resolve(Some(Uuid::new_v4()), &records).is_none());
        terminal.feed(b"\x1b[?2004h\x1b]133;A\x07$ \x1b]133;B\x07");
        assert_eq!(
            terminal.command_draft(latest.id),
            b"\x1b[200~git status\x1b[201~"
        );
        assert!(history_items(run, &records, "", true).is_empty());
    }

    #[test]
    fn history_remains_searchable_with_an_unavailable_draft_or_output() {
        let mut terminal = Terminal::new(80, 24, 100);
        terminal.set_command_output_cache(false);
        terminal
            .feed(b"\x1b]133;A\x07$ \x1b]133;B\x07pwd\r\n\x1b]133;C\x07/home\r\n\x1b]133;D;0\x07");
        let run = Uuid::new_v4();
        let records = terminal.command_history();
        let rows = history_items(run, &records, "pwd", false);
        let record = rows[0].history_record().unwrap();
        assert!(!record.can_insert && !record.has_output);
        assert_eq!(record.resolve(Some(run), &records).unwrap().command, "pwd");
    }
}
