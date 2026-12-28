//! The pane owns the query. Each run owns its grid, match anchors and viewport.
use super::{MAX_RETAINED_RUNS, TerminalView};
use crate::app::pane::PaneEvent;
use gpui::{Context, Window};
use rustterm::{
    i18n::{messages as i18n_key, tr},
    session::Command,
    terminal::{MAX_SEARCH_QUERY_BYTES, SearchScope, SearchStatus, SearchSteps},
};

mod bar;

pub(super) struct Origin {
    run: rustterm::config::Uuid,
    final_alternate: bool,
}

// Opening Find consumes one selection. Refocusing it must not replace edits
// with the same, still-highlighted text. Replacing Reading cancels the request.
pub(super) enum Seed {
    Idle,
    Pending,
    Reading { _request: gpui::Task<()> },
}

#[derive(Default)]
pub(super) enum Scope {
    #[default]
    Session,
    Command(u64),
    Retained(History),
}

impl Scope {
    pub(super) fn local(&self) -> SearchScope {
        match self {
            Self::Command(id) => SearchScope::Command(*id),
            Self::Session | Self::Retained(_) => SearchScope::Session,
        }
    }
    pub(super) fn includes_history(&self) -> bool {
        matches!(self, Self::Retained(_))
    }
    pub(super) fn cancel_navigation(&mut self) {
        if let Self::Retained(history) = self {
            history.navigation = SearchSteps::default();
        }
    }
}

#[derive(Default)]
pub(super) struct History {
    navigation: SearchSteps,
    counts: Counts,
}

fn matches_query(
    status: &SearchStatus,
    query: &str,
    case_sensitive: bool,
    scope: SearchScope,
) -> bool {
    status.scope == scope && status.case_sensitive == case_sensitive && status.query == query
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Counts {
    matches: usize,
    current: Option<usize>,
    current_unavailable: bool,
    truncated: bool,
    paused: bool,
    waiting: bool,
    scanned: usize,
    total: usize,
}

enum FindStatus {
    Inactive(&'static str),
    Results(Counts),
}

impl FindStatus {
    fn can_navigate(&self) -> bool {
        // Enter during a scan queues a jump to the first available match.
        matches!(self, Self::Results(counts) if counts.waiting || counts.matches > 0)
    }

    fn label(&self) -> String {
        match self {
            Self::Inactive(message) => (*message).to_owned(),
            Self::Results(counts) => counts.label(),
        }
    }
}

impl Counts {
    fn add(&mut self, status: &SearchStatus, viewed: bool) {
        if status.paused {
            self.paused = true;
            return;
        }
        if viewed {
            self.current = status.current.map(|n| self.matches + n);
            self.current_unavailable = status.current_unavailable;
        }
        self.matches += status.matches;
        self.truncated |= status.truncated;
        // An append can schedule a refresh while the current pass is already usable.
        self.waiting |= !status.complete && status.scanned_rows < status.total_rows;
        self.scanned += status.scanned_rows;
        self.total += status.total_rows;
    }

    fn label(&self) -> String {
        if self.current_unavailable {
            return tr(i18n_key::TERMINAL_SEARCH_MATCH_UNAVAILABLE).into();
        }
        if self.waiting {
            if self.total == 0 {
                return "…".into();
            }
            return rustterm::trf!(
                i18n_key::TERMINAL_SEARCH_PROGRESS,
                scanned = self.scanned,
                total = self.total,
                matches = self.matches
            );
        }
        if self.matches == 0 && !self.truncated {
            if self.paused {
                return tr(i18n_key::TERMINAL_SEARCH_PAUSED_IN_ALTERNATE_SCREEN).into();
            }
            return tr(i18n_key::TERMINAL_SEARCH_NO_MATCHES).into();
        }
        let position = self
            .current
            .map(|n| (n + 1).to_string())
            .unwrap_or_else(|| "—".into());
        let suffix = if self.truncated {
            tr(i18n_key::TERMINAL_STATUS_RESULTS_TRUNCATED)
        } else {
            ""
        };
        format!("{position}/{}{suffix}", self.matches)
    }
}

// Hits are ordered oldest run first. An empty run sits between its neighbours.
fn destination(
    lengths: &[usize],
    viewed: usize,
    visible: std::ops::Range<usize>,
    current: Option<usize>,
    navigation: SearchSteps,
) -> Option<(usize, usize)> {
    let total: usize = lengths.iter().sum();
    let (_, preceding) = lengths.get(..=viewed)?.split_last()?;
    let mut index = navigation.destination(current, total, true, |backwards| {
        let edge = if backwards {
            visible.end
        } else {
            visible.start
        };
        Some(preceding.iter().sum::<usize>() + edge)
    })?;
    for (run, &n) in lengths.iter().enumerate() {
        if index < n {
            return Some((run, index));
        }
        index -= n;
    }
    None
}

impl TerminalView {
    fn begin_search_navigation(&mut self, cx: &mut Context<Self>) -> bool {
        self.flush_motion(cx) && self.send_input(Command::BeginSearchNavigation, false, cx)
    }

    pub(super) fn resume_search(&mut self, cx: &mut Context<Self>) {
        self.search_seed = Seed::Idle;
        if self.search_origin.is_none() || !self.begin_search_navigation(cx) {
            return;
        }
        // Command ids are local to a grid and can recur after reconnect.
        if matches!(self.search_scope, Scope::Command(_)) || self.runs.len() < 2 {
            self.search_scope = Scope::Session;
        }
        self.sync_search(cx);
    }

    pub(super) fn switch_search_run(&mut self, cx: &mut Context<Self>) {
        if let Scope::Retained(history) = &mut self.search_scope {
            // This run already has its index. Switching the viewport must not
            // restart the scan or queue another command on every hidden run.
            history.navigation = SearchSteps::default();
            history.counts.current = None;
            history.counts.current_unavailable = false;
            self.search_seed = Seed::Idle;
            self.begin_search_navigation(cx);
        } else {
            self.resume_search(cx);
        }
    }

    fn change_search_scope(&mut self, scope: Scope, window: &mut Window, cx: &mut Context<Self>) {
        self.search_scope = scope;
        self.search_options_changed(window, cx);
    }

    fn search_options_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_search(cx);
        self.search_input.read(cx).focus_handle().focus(window, cx);
        cx.notify();
    }

    fn search_query(input: &super::TextInput) -> Option<&str> {
        input
            .accepted_value()
            .filter(|query| query.len() <= MAX_SEARCH_QUERY_BYTES)
    }

    pub(super) fn sync_search(&mut self, cx: &mut Context<Self>) {
        if self.window_state.is_locked() {
            return;
        }
        self.flush_motion(cx);
        let query = Self::search_query(self.search_input.read(cx)).unwrap_or_default();
        let scope = self.search_scope.local();
        let history = self.search_scope.includes_history();
        if let Scope::Retained(state) = &mut self.search_scope {
            state.navigation = SearchSteps::default();
            state.counts = Counts {
                waiting: !query.is_empty(),
                ..Default::default()
            };
        }
        for (i, run) in self.runs.iter().enumerate() {
            if !history && i != self.viewed_run {
                // A revisited grid with the same query keeps its cursor and offset.
                if run
                    .search_status()
                    .is_some_and(|s| !matches_query(&s, query, self.search_case, scope))
                {
                    let _ = run.send(Command::CancelSearch);
                }
                continue;
            }
            let command = if query.is_empty() {
                Command::CancelSearch
            } else {
                Command::SearchScoped {
                    query: query.to_owned(),
                    case_sensitive: self.search_case,
                    scope,
                }
            };
            if let Err(error) = run.send(command) {
                self.notices
                    .report(rustterm::i18n::Message::from_error(error));
                cx.emit(PaneEvent::Activity);
                break;
            }
        }
        self.poll_wake.notify_one();
    }

    pub(super) fn next_match(&mut self, backwards: bool, cx: &mut Context<Self>) {
        if self.search_origin.is_none()
            || self.chrome_blocked(cx)
            || !self.find_status(cx).can_navigate()
        {
            return;
        }
        // Deliver earlier touchpad motion before queuing the new jump.
        self.flush_motion(cx);
        if let Scope::Retained(history) = &mut self.search_scope {
            history.navigation.push(backwards);
            self.poll_wake.notify_one();
        } else {
            self.send_input(Command::NextMatch { backwards }, false, cx);
        }
    }

    pub(super) fn poll_history_search(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Scope::Retained(history) = &mut self.search_scope else {
            return;
        };
        let Some(query) =
            Self::search_query(self.search_input.read(cx)).filter(|query| !query.is_empty())
        else {
            return;
        };
        // Read the viewed run's matches and viewport from one frame. Hidden
        // runs publish their search progress without rendering snapshots.
        let Some(viewed) = self.runs.get(self.viewed_run) else {
            return;
        };
        let frame = viewed.snapshot();
        let mut counts = Counts::default();
        let mut lengths = [0; MAX_RETAINED_RUNS];
        let mut queries = [0; MAX_RETAINED_RUNS];
        for (i, run) in self.runs.iter().enumerate() {
            let background;
            let status = if i == self.viewed_run {
                Some(&frame.search)
            } else {
                background = run.search_status();
                background.as_deref()
            };
            let Some(status) =
                status.filter(|s| matches_query(s, query, self.search_case, SearchScope::Session))
            else {
                return;
            };
            counts.add(status, i == self.viewed_run);
            if !status.paused {
                lengths[i] = status.matches;
                queries[i] = status.query_id;
            }
        }
        if history.counts != counts {
            history.counts = counts;
            cx.notify();
        }
        if history.counts.waiting || self.frame_motion.has_pending_scroll() {
            return;
        }
        let navigation = std::mem::take(&mut history.navigation);
        let Some((run, index)) = destination(
            &lengths,
            self.viewed_run,
            frame.search_viewport.clone(),
            history.counts.current,
            navigation,
        ) else {
            return;
        };
        if run != self.viewed_run {
            self.choose_run(run, window, cx);
        }
        self.send(
            Command::SelectSearchMatch {
                query_id: queries[run],
                index,
            },
            cx,
        );
    }

    pub(in crate::app) fn reset_search(&mut self, cx: &mut Context<Self>) {
        self.close_search(cx);
        self.search_input.update(cx, |input, cx| input.clear(cx));
    }

    pub(super) fn close_search(&mut self, cx: &mut Context<Self>) {
        self.finish_search(None, cx);
    }

    // Escape restores each visited grid, then returns to the run where Find
    // opened. Closing the bar explicitly keeps the chosen results in place.
    pub(super) fn finish_search(
        &mut self,
        return_to_origin: Option<&Window>,
        cx: &mut Context<Self>,
    ) {
        self.search_seed = Seed::Idle;
        self.search_enter_pressed = false;
        let Some(origin) = self.search_origin.take() else {
            return;
        };
        self.flush_motion(cx);
        self.search_scope = Default::default();
        let mut restore = None;
        for (index, run) in self.runs.iter().enumerate() {
            if run.id() == origin.run {
                restore = return_to_origin.map(|window| (index, window));
            }
            if let Err(error) = run.send(Command::FinishSearchNavigation {
                restore_position: return_to_origin.is_some(),
            }) {
                self.notices
                    .report(rustterm::i18n::Message::from_error(error));
                cx.emit(PaneEvent::Activity);
            }
        }
        if let Some((index, window)) = restore {
            if index != self.viewed_run {
                self.choose_run(index, window, cx);
            }
            if origin.final_alternate {
                self.toggle_final_alternate(cx);
            }
        }
        self.poll_wake.notify_one();
        cx.notify();
    }

    pub fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search_origin.is_none() {
            let Some(session) = self.runs.get(self.viewed_run) else {
                return;
            };
            let origin = Origin {
                run: session.id(),
                final_alternate: self.show_final_alternate,
            };
            if self.show_final_alternate {
                self.toggle_final_alternate(cx);
            }
            if !self.begin_search_navigation(cx) {
                return;
            }
            self.search_origin = Some(origin);
            self.sync_search(cx);
            self.search_seed = Seed::Pending;
        }
        if matches!(self.search_seed, Seed::Pending) {
            self.seed_search(cx);
        }
        cx.emit(PaneEvent::Focused(self.index));
        self.search_input
            .update(cx, |input, cx| input.select_all(cx));
        self.search_input.read(cx).focus_handle().focus(window, cx);
        cx.notify();
    }

    fn seed_search(&mut self, cx: &mut Context<Self>) {
        if !self.flush_motion(cx) {
            return;
        }
        self.search_seed = Seed::Idle;
        let Some(run) = self.runs.get(self.viewed_run) else {
            return;
        };
        let Ok(receipt) = run.selection_search_query() else {
            return;
        };
        let run_id = run.id();
        let generation = self.generation;
        let lock_epoch = self.window_state.prompts.lock_epoch();
        let previous_query = self.search_input.read(cx).value().to_owned();
        let request = cx.spawn(async move |this, cx| {
            let Ok(Some(query)) = receipt.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let input = this.search_input.read(cx);
                if this.search_origin.is_none()
                    || !this.visible
                    || this.chrome_blocked(cx)
                    || this.generation != generation
                    || this.window_state.prompts.lock_epoch() != lock_epoch
                    || input.value() != previous_query
                    || !this
                        .runs
                        .get(this.viewed_run)
                        .is_some_and(|run| run.id() == run_id && !run.is_evicted())
                {
                    return;
                }
                this.search_input.update(cx, |input, cx| {
                    input.set_value(&query, cx);
                    input.select_all(cx);
                });
                this.sync_search(cx);
                cx.notify();
            });
        });
        self.search_seed = Seed::Reading { _request: request };
    }

    pub(super) fn is_current_search(&self, status: &SearchStatus, cx: &gpui::App) -> bool {
        self.search_origin.is_some()
            && Self::search_query(self.search_input.read(cx)).is_some_and(|query| {
                matches_query(status, query, self.search_case, self.search_scope.local())
            })
    }

    fn find_status(&self, cx: &gpui::App) -> FindStatus {
        let Some(query) = Self::search_query(self.search_input.read(cx)) else {
            return FindStatus::Inactive(tr(i18n_key::TERMINAL_SEARCH_QUERY_TOO_LONG));
        };
        if query.is_empty() {
            return FindStatus::Inactive("");
        }
        if let Scope::Retained(history) = &self.search_scope {
            return FindStatus::Results(history.counts);
        }
        let Some(snapshot) = &self.snapshot else {
            return FindStatus::Inactive(tr(i18n_key::TERMINAL_WAITING_FOR_TERMINAL));
        };
        let status = &snapshot.search;
        let mut counts = Counts::default();
        if !matches_query(status, query, self.search_case, self.search_scope.local()) {
            counts.waiting = true;
        } else if status.scope_unavailable {
            return FindStatus::Inactive(tr(i18n_key::TERMINAL_SEARCH_COMMAND_EXPIRED));
        } else {
            counts.add(status, true);
        }
        FindStatus::Results(counts)
    }

    #[cfg(test)]
    pub(super) fn search_status_label(&self, cx: &Context<Self>) -> String {
        self.find_status(cx).label()
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{connected_pair, terminal};
    use super::*;
    use gpui::px;

    #[gpui::test]
    fn paging_from_find_keeps_the_query_selected_and_enter_navigates(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::test_support::{focused_terminal, wait_for_terminal};
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, mut peer) = focused_terminal(app, &dir);
        peer.write_all(format!("{}hit hit", "line\r\n".repeat(180)).as_bytes())
            .unwrap();
        cx.simulate_keystrokes("ctrl-shift-f");
        cx.simulate_input("hit");
        wait_for_terminal(&pane, cx, "both matches", |view, _| {
            view.snapshot.as_ref().is_some_and(|s| {
                s.search.matches == 2 && s.display_offset == 0 && !view.resize.is_pending()
            })
        });
        cx.simulate_keystrokes("home shift-end pageup");
        wait_for_terminal(&pane, cx, "one page of earlier output", |view, _| {
            view.snapshot.as_ref().unwrap().display_offset > 0
        });
        pane.read_with(cx, |view, _| {
            let s = view.snapshot.as_ref().unwrap();
            assert_eq!(s.display_offset, usize::from(s.rows - 1));
        });
        cx.simulate_keystrokes("pagedown");
        wait_for_terminal(&pane, cx, "return to live output", |view, _| {
            view.snapshot.as_ref().unwrap().display_offset == 0
        });
        cx.update(|window, cx| {
            let input = pane.read(cx).search_input.read(cx);
            assert!(input.focus_handle().is_focused(window));
            assert_eq!(input.selected_text(), Some("hit"));
        });
        cx.simulate_keystrokes("enter");
        wait_for_terminal(&pane, cx, "first match", |view, _| {
            view.snapshot.as_ref().unwrap().search.current == Some(0)
        });
    }

    #[gpui::test]
    fn holding_enter_steps_through_find_results_in_both_directions(app: &mut gpui::TestAppContext) {
        use super::super::test_support::{focused_terminal, wait_for_terminal};
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, mut peer) = focused_terminal(app, &dir);
        peer.write_all(b"hit hit hit hit").unwrap();
        cx.simulate_keystrokes("ctrl-shift-f");
        cx.simulate_input("old");
        cx.cx
            .write_to_clipboard(gpui::ClipboardItem::new_string("hit".into()));
        cx.simulate_keystrokes("ctrl-a shift-f10");
        cx.run_until_parked();
        cx.simulate_keystrokes("end up enter");
        wait_for_terminal(&pane, cx, "four matches", |view, _| {
            view.snapshot
                .as_ref()
                .is_some_and(|s| s.search.matches == 4)
        });
        // The first repeat belongs to the edit menu that pasted the query.
        for (key, presses, expected) in [
            ("enter", &[true][..], None),
            ("enter", &[false, true], Some(1)),
            ("shift-enter", &[false, true], Some(3)),
        ] {
            let keystroke = gpui::Keystroke::parse(key).unwrap();
            for &is_held in presses {
                cx.simulate_event(gpui::KeyDownEvent {
                    keystroke: keystroke.clone(),
                    is_held,
                    prefer_character_input: false,
                });
            }
            cx.simulate_event(gpui::KeyUpEvent { keystroke });
            // Observe a command queued after all key events.
            pane.update_in(cx, |view, _, cx| view.send(Command::SelectAll, cx));
            wait_for_terminal(&pane, cx, "selection", |view, _| {
                view.snapshot.as_ref().is_some_and(|s| s.has_selection)
            });
            pane.read_with(cx, |view, _| {
                let current = view.snapshot.as_ref().unwrap().search.current;
                assert_eq!(current, expected, "{key}");
            });
            pane.update_in(cx, |view, _, cx| view.send(Command::ClearSelection, cx));
            wait_for_terminal(&pane, cx, "cleared selection", |view, _| {
                view.snapshot.as_ref().is_some_and(|s| !s.has_selection)
            });
        }
    }

    #[gpui::test]
    fn unfinished_or_rejected_find_replacement_keeps_the_viewport_until_a_valid_edit(
        app: &mut gpui::TestAppContext,
    ) {
        use gpui::EntityInputHandler;
        use std::{
            io::Write,
            time::{Duration, Instant},
        };
        let dir = tempfile::tempdir().unwrap();
        let (session, mut peer) = connected_pair();
        let (pane, ref mut cx) = terminal(app, session, &dir);
        pane.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.open_search(window, cx);
        });
        peer.write_all(
            format!("error error warning\r\n{}prompt", "line\r\n".repeat(80)).as_bytes(),
        )
        .unwrap();
        cx.run_until_parked();
        let wait = |cx: &mut gpui::VisualTestContext,
                    ready: fn(&rustterm::terminal::Snapshot) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                cx.run_until_parked();
                let frame = pane.read_with(cx, |view, _| view.snapshot.clone().unwrap());
                if ready(&frame) {
                    break frame;
                }
                assert!(Instant::now() < deadline, "{:?}", frame.search);
                std::thread::sleep(Duration::from_millis(5));
                cx.background_executor
                    .advance_clock(Duration::from_millis(30));
            }
        };
        let assert_stays_put = |cx: &mut gpui::VisualTestContext| {
            let next = cx.debug_bounds("terminal-search-next").unwrap();
            cx.simulate_click(next.center(), Default::default());
            // Wait for a visible change queued after both keyboard and pointer input.
            pane.update_in(cx, |view, _, cx| view.send(Command::SelectAll, cx));
            let frame = wait(cx, |s| s.has_selection);
            assert_eq!(frame.display_offset, 0);
            assert_eq!(frame.search.current, None);
            pane.update_in(cx, |view, _, cx| view.send(Command::ClearSelection, cx));
            wait(cx, |s| !s.has_selection);
        };
        cx.simulate_input("error");
        let live = wait(cx, |s| {
            s.history_size > 0 && s.search.complete && s.search.matches == 2
        });
        assert_eq!(live.display_offset, 0);
        cx.simulate_keystrokes("ctrl-a");
        let query = pane.read_with(cx, |view, _| view.search_input.clone());
        query.update_in(cx, |input, window, cx| {
            input.replace_and_mark_text_in_range(None, "cuo", None, window, cx);
            assert!(input.is_composing());
        });
        assert_stays_put(cx);
        assert!(query.read_with(cx, |input, _| input.is_composing()));
        cx.simulate_keystrokes("escape");

        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-a ctrl-v f3 shift-enter");
        assert_stays_put(cx);
        cx.update(|_, cx| copy.publish("ERROR".into(), cx));
        wait(cx, |s| s.search.query == "ERROR" && s.search.complete);

        cx.simulate_keystrokes("ctrl-a");
        crate::app::text_input::paste_oversized_text(cx);
        pane.update_in(cx, |view, _, cx| {
            assert_eq!(
                view.search_status_label(cx),
                tr(i18n_key::TERMINAL_SEARCH_QUERY_TOO_LONG)
            );
        });
        cx.simulate_keystrokes("enter f3");
        assert_stays_put(cx);

        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("warning");
        cx.simulate_keystrokes("enter");
        let found = wait(cx, |s| {
            s.search.query == "warning" && s.search.current == Some(0)
        });
        assert!(found.display_offset > 0);
    }

    #[gpui::test]
    fn find_shortcut_reselects_the_query_from_the_editor_and_its_toolbar(
        app: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (session, _peer) = connected_pair();
        let (pane, ref mut cx) = terminal(app, session, &dir);
        pane.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.open_search(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("error");
        cx.simulate_keystrokes("left ctrl-shift-f");
        cx.simulate_input("timeout");
        cx.update(|window, cx| {
            let input = pane.read(cx).search_input.read(cx);
            assert_eq!(input.value(), "timeout");
            window.focus_next(cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(
                !pane
                    .read(cx)
                    .search_input
                    .read(cx)
                    .focus_handle()
                    .is_focused(window)
            );
        });
        cx.simulate_keystrokes("ctrl-shift-f");
        cx.update(|window, cx| {
            let input = pane.read(cx).search_input.read(cx);
            assert!(input.focus_handle().is_focused(window));
            assert_eq!(input.selected_text(), Some("timeout"));
        });
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-v ctrl-shift-f");
        cx.update(|_, cx| copy.publish("replacement".into(), cx));
        cx.run_until_parked();
        pane.read_with(cx, |view, cx| {
            assert_eq!(view.search_input.read(cx).value(), "replacement");
        });
    }

    #[gpui::test]
    fn command_search_press_cannot_follow_new_output_to_another_command(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::test_support::{focused_terminal, wait_for_terminal};
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, mut peer) = focused_terminal(app, &dir);
        pane.update_in(cx, |view, window, cx| view.open_search(window, cx));
        cx.run_until_parked();
        cx.simulate_input("ready");
        let mut command = |name: &str| {
            write!(
                peer,
                "\x1b]133;A\x07$ \x1b]133;B\x07{name}\r\n\x1b]133;C\x07ready\r\n\x1b]133;D;0\x07"
            )
            .unwrap();
        };
        command("build");
        wait_for_terminal(&pane, cx, "build command", |view, _| {
            view.search_command().is_some()
                && view
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| s.search.matches == 1)
        });
        let first = pane.read_with(cx, |view, _| view.search_command().unwrap());
        let point = cx.debug_bounds("terminal-search-command").unwrap().center();
        cx.simulate_mouse_down(point, gpui::MouseButton::Left, Default::default());
        command("test");
        wait_for_terminal(&pane, cx, "test command", |view, _| {
            view.search_command().is_some_and(|id| id != first)
                && view
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| s.search.matches == 2)
        });
        assert!(
            cx.debug_bounds("terminal-search-command")
                .unwrap()
                .contains(&point)
        );
        cx.simulate_mouse_up(point, gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        pane.read_with(cx, |view, _| {
            assert_eq!(view.search_scope.local(), SearchScope::Session)
        });
        cx.simulate_click(point, Default::default());
        wait_for_terminal(&pane, cx, "one match in the new command", |view, _| {
            view.snapshot.as_ref().is_some_and(|s| {
                s.search.complete
                    && s.search.matches == 1
                    && matches!(s.search.scope, SearchScope::Command(id) if id != first)
            })
        });
    }

    #[gpui::test]
    fn reconnect_keeps_find_scoped_to_the_command_being_read_in_history(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::test_support::{
            focused_terminal, ready_terminal_pair, wait_for_terminal,
        };
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, mut peer) = focused_terminal(app, &dir);
        peer.write_all(
            b"ready\r\n\x1b]133;A\x07$ \x1b]133;B\x07build\r\n\x1b]133;C\x07ready\r\n\x1b]133;D;0\x07",
        )
        .unwrap();
        wait_for_terminal(&pane, cx, "build command", |view, _| {
            view.search_command().is_some()
        });
        let (second, _second_peer) = ready_terminal_pair();
        pane.update_in(cx, |view, window, cx| {
            view.reconnect(second, cx);
            view.choose_run(0, window, cx);
            view.open_search(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("read");
        let button = cx.debug_bounds("terminal-search-command").unwrap().center();
        cx.simulate_click(button, Default::default());
        wait_for_terminal(&pane, cx, "one match inside build", |view, _| {
            view.snapshot.as_ref().is_some_and(|s| {
                s.search.complete
                    && s.search.matches == 1
                    && matches!(s.search.scope, SearchScope::Command(_))
            })
        });
        let (third, _third_peer) = ready_terminal_pair();
        pane.update_in(cx, |view, _, cx| view.reconnect(third, cx));
        cx.simulate_input("y");
        wait_for_terminal(&pane, cx, "updated query in the archive", |view, _| {
            view.snapshot
                .as_ref()
                .is_some_and(|s| s.search.query == "ready" && s.search.complete)
        });
        pane.update_in(cx, |view, _, cx| {
            assert_eq!(view.viewed_run, 0);
            assert_eq!(view.search_status_label(cx), "—/1");
        });
    }

    #[gpui::test]
    fn narrow_find_keeps_the_query_readable_with_both_scopes_and_a_result(
        app: &mut gpui::TestAppContext,
    ) {
        use std::{
            io::Write,
            time::{Duration, Instant},
        };
        let dir = tempfile::tempdir().unwrap();
        let (first, _first_peer) = connected_pair();
        let (second, mut peer) = connected_pair();
        let (pane, ref mut cx) = terminal(app, first, &dir);
        cx.simulate_resize(gpui::size(px(320.), px(420.)));
        pane.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.reconnect(second, cx);
            view.choose_run(1, window, cx);
            view.open_search(window, cx);
        });
        peer.write_all(
            b"\x1b]133;A\x07$ \x1b]133;B\x07build\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;0\x07",
        )
        .unwrap();
        cx.run_until_parked();
        cx.simulate_input("connection timeout");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            if pane.update_in(cx, |view, _, cx| {
                view.search_command().is_some()
                    && view.search_status_label(cx) == tr(i18n_key::TERMINAL_SEARCH_NO_MATCHES)
            }) {
                break;
            }
            assert!(Instant::now() < deadline, "command search did not settle");
            std::thread::sleep(Duration::from_millis(5));
            cx.background_executor
                .advance_clock(Duration::from_millis(30));
        }
        let assert_fit = |cx: &mut gpui::VisualTestContext, width| {
            let input = cx.debug_bounds("terminal-search-input").unwrap();
            assert!(
                input.size.width >= px(120.),
                "query field collapsed to {input:?}"
            );
            for button in [
                "terminal-search-command",
                "search-retained-runs",
                "terminal-search-case",
                "terminal-search-prev",
                "terminal-search-next",
                "terminal-search-close",
            ] {
                let bounds = cx.debug_bounds(button).unwrap();
                assert!(
                    bounds.size.width >= px(24.) && bounds.right() <= px(width),
                    "{button} {bounds:?}"
                );
            }
        };
        assert_fit(cx, 320.);

        // A wider split shows text labels. A long status must still leave room to edit.
        let command = cx.debug_bounds("terminal-search-command").unwrap();
        cx.simulate_click(command.center(), Default::default());
        cx.simulate_resize(gpui::size(px(536.), px(420.)));
        peer.write_all(b"\x1bc").unwrap();
        super::super::test_support::wait_for_terminal(&pane, cx, "expired command", |view, _| {
            view.snapshot
                .as_ref()
                .is_some_and(|s| s.search.scope_unavailable)
        });
        assert_fit(cx, 536.);
    }

    #[gpui::test]
    fn find_tab_skips_unavailable_arrows_and_reaches_matches_when_output_arrives(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::test_support::{focused_terminal, wait_for_terminal};
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, mut peer) = focused_terminal(app, &dir);
        let activate_after_case = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                window.focus_next(cx);
                window.focus_next(cx);
            });
            cx.run_until_parked();
            cx.simulate_keystrokes("enter");
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse("enter").unwrap(),
            });
            cx.run_until_parked();
        };
        for query in ["", "build"] {
            cx.simulate_keystrokes("ctrl-shift-f");
            if !query.is_empty() {
                cx.simulate_input(query);
                wait_for_terminal(&pane, cx, "no matches", |view, _| {
                    view.snapshot.as_ref().is_some_and(|s| {
                        s.search.query == query && s.search.complete && s.search.matches == 0
                    })
                });
            }
            activate_after_case(cx);
            assert!(
                cx.debug_bounds("terminal-search-close").is_none(),
                "{query:?} stopped on an unavailable arrow"
            );
        }
        cx.simulate_keystrokes("ctrl-shift-f");
        peer.write_all(b"build build").unwrap();
        wait_for_terminal(&pane, cx, "live hits", |view, _| {
            view.snapshot
                .as_ref()
                .is_some_and(|s| s.search.matches == 2)
        });
        activate_after_case(cx);
        wait_for_terminal(&pane, cx, "previous match", |view, _| {
            view.snapshot
                .as_ref()
                .is_some_and(|s| s.search.current == Some(1))
        });
    }

    #[gpui::test]
    fn empty_find_bar_leaves_the_prompt_in_the_input_only(app: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (session, _peer) = connected_pair();
        let (pane, ref mut cx) = terminal(app, session, &dir);
        cx.simulate_resize(gpui::size(px(352.), px(320.)));
        pane.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.open_search(window, cx);
        });
        cx.run_until_parked();
        pane.update_in(cx, |view, _, cx| {
            assert!(view.search_status_label(cx).is_empty())
        });
        let field = cx.debug_bounds("terminal-search-input").unwrap();
        assert!(field.size.width >= px(190.), "{field:?}");
        assert!(cx.debug_bounds("terminal-search-close").unwrap().right() <= px(352.));
    }

    #[gpui::test]
    fn find_bar_never_displays_a_previous_query_or_scope_count(app: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (session, _peer) = connected_pair();
        let (pane, ref mut cx) = terminal(app, session, &dir);
        let mut grid = rustterm::terminal::Terminal::new(80, 24, 100);
        grid.feed(b"error Error");
        grid.start_search("error".into(), false);
        assert!(grid.search_step(32).complete);
        assert!(grid.search_next(false));
        pane.update_in(cx, |view, window, cx| {
            view.open_search(window, cx);
            view.snapshot = Some(std::sync::Arc::new(grid.snapshot()));
            view.search_input
                .update(cx, |input, cx| input.set_value("error", cx));
            assert_eq!(view.search_status_label(cx), "1/2");
            // The next snapshot has not arrived yet.
            view.search_input
                .update(cx, |input, cx| input.set_value("warning", cx));
            assert_eq!(view.search_status_label(cx), "…");
            view.search_input
                .update(cx, |input, cx| input.set_value("error", cx));
            view.search_case = true;
            assert_eq!(view.search_status_label(cx), "…");
            view.search_case = false;
            view.search_scope = Scope::Command(42);
            assert_eq!(view.search_status_label(cx), "…");
        });
    }

    #[test]
    fn history_search_reports_an_evicted_match_only_in_the_run_being_read() {
        let mut grid = rustterm::terminal::Terminal::new(24, 3, 2);
        grid.feed(b"old needle\r\nsecond line\r\nthird line\r\nfourth line\r\nfifth line");
        grid.scroll_to(usize::MAX);
        grid.start_search("needle".into(), true);
        assert!(grid.search_step(64).complete);
        assert!(grid.search_next(false));
        let retained = grid.search_status();
        grid.resize(6, 3);
        let expired = grid.search_step(64);
        assert!(expired.complete && expired.current_unavailable);
        let label = |viewing_expired| {
            let mut counts = Counts::default();
            counts.add(&expired, viewing_expired);
            counts.add(&retained, !viewing_expired);
            counts.label()
        };
        assert_eq!(label(true), tr(i18n_key::TERMINAL_SEARCH_MATCH_UNAVAILABLE));
        assert_eq!(label(false), "1/1");
    }

    #[test]
    fn find_bar_distinguishes_no_matches_from_an_incomplete_scan() {
        let complete = SearchStatus {
            complete: true,
            scanned_rows: 9,
            total_rows: 9,
            ..Default::default()
        };
        let mut counts = Counts::default();
        counts.add(&complete, true);
        assert_eq!(counts.label(), tr(i18n_key::TERMINAL_SEARCH_NO_MATCHES));
        counts.add(
            &SearchStatus {
                total_rows: 2,
                ..Default::default()
            },
            false,
        );
        assert_ne!(counts.label(), tr(i18n_key::TERMINAL_SEARCH_NO_MATCHES));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    async fn paste_into_find_takes_priority_over_a_pending_selection(
        app: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (_server, _, [session]) = crate::app::test_ssh::with_output(dir.path(), "alpha beta");
        let (pane, ref mut cx) = terminal(app, session, &dir);
        let (copy, selection) = pane.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.send(
                Command::BeginSelection {
                    column: 7,
                    row: 0,
                    kind: rustterm::terminal::SelectionKind::Word,
                },
                cx,
            );
            view.open_search(window, cx);
            let copy = crate::app::clipboard::SelectionBuffer::Clipboard.request(cx);
            // Context-menu paste has no key event to cancel the automatic query.
            view.search_input
                .update(cx, |input, cx| assert!(input.paste(window, cx)));
            let selection = view.runs[view.viewed_run].selection_search_query().unwrap();
            (copy, selection)
        });
        assert_eq!(selection.await.unwrap().as_deref(), Some("beta"));
        cx.run_until_parked();
        cx.update(|_, cx| copy.publish("alpha".into(), cx));
        cx.run_until_parked();
        pane.read_with(cx, |view, cx| {
            assert_eq!(view.search_input.read(cx).value(), "alpha")
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn reopening_search_picks_up_a_new_terminal_selection_once(app: &mut gpui::TestAppContext) {
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        let (_server, _, [session]) = crate::app::test_ssh::with_output(dir.path(), "alpha beta");
        let (pane, ref mut cx) = super::super::test_support::terminal(app, session, &dir);
        pane.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.open_search(window, cx);
            view.change_search_scope(Scope::Retained(Default::default()), window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("alpha");
        pane.update_in(cx, |view, window, cx| {
            view.focus.focus(window, cx);
            view.send(
                Command::BeginSelection {
                    column: 7,
                    row: 0,
                    kind: rustterm::terminal::SelectionKind::Word,
                },
                cx,
            );
        });
        cx.simulate_keystrokes("ctrl-shift-f");
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            cx.run_until_parked();
            let query =
                pane.read_with(cx, |view, cx| view.search_input.read(cx).value().to_owned());
            if query == "beta" {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "expected selected word beta, got {query}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        cx.simulate_input("custom");
        pane.update_in(cx, |view, window, cx| {
            view.focus.focus(window, cx);
            view.open_search(window, cx);
        });
        cx.run_until_parked();
        pane.read_with(cx, |view, cx| {
            assert_eq!(view.search_input.read(cx).value(), "custom");
            assert!(view.search_scope.includes_history());
        });
        cx.simulate_keystrokes("escape");
        pane.update_in(cx, |view, _, cx| {
            assert!(view.search_origin.is_none());
            view.close(cx);
        });
    }

    #[test]
    fn retained_search_does_not_report_no_matches_for_a_paused_session() {
        let mut counts = Counts::default();
        counts.add(
            &SearchStatus {
                complete: true,
                ..Default::default()
            },
            false,
        );
        counts.add(
            &SearchStatus {
                paused: true,
                ..Default::default()
            },
            true,
        );
        assert_eq!(
            counts.label(),
            tr(i18n_key::TERMINAL_SEARCH_PAUSED_IN_ALTERNATE_SCREEN)
        );
        counts.add(
            &SearchStatus {
                complete: true,
                matches: 3,
                ..Default::default()
            },
            false,
        );
        assert_eq!(counts.label(), "—/3");
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn terminal_actions_supersede_pending_retained_search_navigation(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::test_support::wait_for_terminal;
        let dir = tempfile::tempdir().unwrap();
        let live = "line\r\n".repeat(80);
        let (_server, _, [first, second]) = crate::app::test_ssh::with_session_outputs(
            dir.path(),
            [("/srv/one", "hit"), ("/srv/two", &live)],
            |_| {},
        );
        let (pane, ref mut cx) = terminal(app, first, &dir);
        pane.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.reconnect(second, cx);
            view.choose_run(1, window, cx);
            view.open_search(window, cx);
            view.change_search_scope(Scope::Retained(Default::default()), window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("hit");
        wait_for_terminal(
            &pane,
            cx,
            "one archived hit",
            |view, _| matches!(&view.search_scope, Scope::Retained(h) if h.counts.matches == 1 && !h.counts.waiting),
        );
        pane.update_in(cx, |view, window, cx| {
            // Both actions arrive before the next poll can switch connections.
            for action in [Command::SelectAll, Command::Input(b"x".to_vec())] {
                view.next_match(false, cx);
                assert!(view.send_input(action, false, cx));
                view.poll_history_search(window, cx);
                assert_eq!(view.viewed_run, 1, "search interrupted the live terminal");
            }
            view.next_match(false, cx);
            view.send(Command::Scroll(3), cx);
            view.poll_history_search(window, cx);
            assert_eq!(view.viewed_run, 1);
            assert!(view.search_input.read(cx).focus_handle().is_focused(window));
        });
        wait_for_terminal(&pane, cx, "manual scroll", |view, _| {
            view.snapshot
                .as_ref()
                .is_some_and(|s| s.display_offset == 3)
        });
        // Touchpad motion is delivered on the next frame. A poll in between
        // must not switch sessions, and a later Enter still takes precedence.
        pane.update_in(cx, |view, window, cx| {
            let wheel = gpui::ScrollEvent {
                delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), view.line_height * 0.5)),
                ..Default::default()
            };
            view.next_match(false, cx);
            view.scroll(&wheel, window, cx);
            view.poll_history_search(window, cx);
            assert_eq!(view.viewed_run, 1);
            view.next_match(false, cx);
            // Passive mouse reporting must not suppress the explicit jump.
            view.send(
                Command::Mouse {
                    button: 0,
                    column: 0,
                    row: 0,
                    pressed: false,
                    motion: true,
                    shift: false,
                    alt: false,
                    ctrl: false,
                },
                cx,
            );
            view.poll_history_search(window, cx);
            assert_eq!(view.viewed_run, 0);
        });
        wait_for_terminal(&pane, cx, "explicit jump to the archive", |view, _| {
            view.viewed_run == 0
                && view
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| s.search.current == Some(0))
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn retained_find_starts_at_the_visible_matches_in_both_directions(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::test_support::wait_for_terminal;
        let dir = tempfile::tempdir().unwrap();
        let gap = "line\r\n".repeat(60);
        let output = format!("hit\r\n{gap}hit hit\r\n{gap}hit");
        let (_server, _, [first, second]) =
            crate::app::test_ssh::with_output::<2>(dir.path(), &output);
        let (pane, ref mut cx) = terminal(app, first, &dir);
        pane.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.reconnect(second, cx);
            view.choose_run(1, window, cx);
            view.open_search(window, cx);
            view.change_search_scope(Scope::Retained(Default::default()), window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("hit");
        wait_for_terminal(&pane, cx, "both runs indexed and resized", |view, _| {
            !view.resize.is_pending()
                && matches!(&view.search_scope, Scope::Retained(h) if h.counts.matches == 8 && !h.counts.waiting)
                && view
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| s.history_size > 0 && s.search.matches == 4)
        });
        let offset = pane.update_in(cx, |view, _, cx| {
            let offset = view.snapshot.as_ref().unwrap().history_size / 2;
            view.send(Command::ScrollTo(offset), cx);
            offset
        });
        for (key, expected) in [("enter", 1), ("shift-enter", 2)] {
            if key == "shift-enter" {
                // Start a fresh search with the same hits and no current match.
                let case = cx.debug_bounds("terminal-search-case").unwrap().center();
                cx.simulate_click(case, Default::default());
            }
            wait_for_terminal(&pane, cx, "middle of the viewed run", |view, _| {
                view.snapshot.as_ref().is_some_and(|s| {
                    s.display_offset == offset
                        && s.search.case_sensitive == view.search_case
                        && s.search.matches == 4
                        && s.search.current.is_none()
                })
            });
            cx.simulate_keystrokes(key);
            wait_for_terminal(&pane, cx, "one search jump", |view, _| {
                view.snapshot
                    .as_ref()
                    .is_some_and(|s| s.search.current.is_some())
            });
            pane.read_with(cx, |view, _| {
                let frame = view.snapshot.as_ref().unwrap();
                assert_eq!(view.viewed_run, 1);
                assert_eq!(frame.search.current, Some(expected), "{key}");
                assert_eq!(frame.display_offset, offset);
            });
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn retained_search_preserves_the_first_direction_between_scans(app: &mut gpui::TestAppContext) {
        use super::super::test_support::wait_for_terminal;
        let dir = tempfile::tempdir().unwrap();
        let (_server, _, [first, second]) = crate::app::test_ssh::with_session_outputs(
            dir.path(),
            [("/srv/one", "hit hit"), ("/srv/two", "hit hit hit")],
            |_| {},
        );
        let (pane, ref mut cx) = terminal(app, first, &dir);
        pane.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.reconnect(second, cx);
            view.choose_run(1, window, cx);
            view.open_search(window, cx);
            view.search_input
                .update(cx, |input, cx| input.set_value("hit", cx));
            view.change_search_scope(Scope::Retained(Default::default()), window, cx);
            // Enter followed by Shift+Enter before the next poll should land
            // one result before this run's first match.
            view.next_match(false, cx);
            view.next_match(true, cx);
        });
        wait_for_terminal(
            &pane,
            cx,
            "retained matches",
            |view, _| matches!(&view.search_scope, Scope::Retained(history) if history.counts.matches == 5 && !history.counts.waiting),
        );
        pane.read_with(cx, |view, _| assert_eq!(view.viewed_run, 0));
        wait_for_terminal(&pane, cx, "last match of the previous run", |view, _| {
            view.snapshot
                .as_ref()
                .is_some_and(|s| s.search.current == Some(1))
        });
    }

    #[test]
    fn search_skips_empty_runs_wraps_and_coalesces_multiple_steps() {
        let lengths = [2, 0, 3, 0];
        let navigate = |directions: &str| {
            let mut navigation = SearchSteps::default();
            for direction in directions.chars() {
                navigation.push(direction == '<');
            }
            navigation
        };
        for (viewed, current, steps, expected) in [
            (0, None, ">", (0, 0)),
            (1, None, ">", (2, 0)),
            (1, None, "<", (0, 1)),
            (2, None, "<", (2, 2)),
            (2, Some(2), "<", (0, 1)),
            (2, Some(4), ">", (0, 0)),
            (0, Some(0), "<", (2, 2)),
            (2, Some(4), ">>>", (2, 0)),
            (3, None, "<<<", (2, 0)),
            (2, None, "><", (0, 1)),
            (2, None, "<>", (0, 0)),
            (2, None, "><<", (0, 0)),
            (2, None, "<>>", (0, 1)),
            (2, Some(3), "><", (2, 1)),
        ] {
            assert_eq!(
                destination(
                    &lengths,
                    viewed,
                    0..lengths[viewed],
                    current,
                    navigate(steps)
                ),
                Some(expected)
            );
        }
        assert_eq!(destination(&[0, 0], 1, 0..0, None, navigate(">")), None);
        assert_eq!(destination(&lengths, 4, 0..0, None, navigate(">")), None);
        assert_eq!(destination(&lengths, 0, 0..2, None, navigate("")), None);
        // No visible hits. Continue past the viewport in the chosen direction,
        // crossing the run boundary only if that side has no matches left.
        assert_eq!(
            destination(&lengths, 2, 1..1, None, navigate(">")),
            Some((2, 1))
        );
        assert_eq!(
            destination(&lengths, 2, 3..3, None, navigate(">")),
            Some((0, 0))
        );
        assert_eq!(
            destination(&lengths, 2, 0..0, None, navigate("<")),
            Some((0, 1))
        );
    }

    #[test]
    fn live_appends_cannot_block_a_completed_search_pass_from_navigating() {
        let mut counts = Counts::default();
        counts.add(
            &SearchStatus {
                matches: 2,
                complete: true,
                ..Default::default()
            },
            false,
        );
        counts.add(
            &SearchStatus {
                matches: 3,
                current: Some(0),
                scanned_rows: 100,
                total_rows: 100,
                complete: false,
                ..Default::default()
            },
            true,
        );
        assert!(!counts.waiting);
        assert_eq!(counts.label(), "3/5");
    }
}
