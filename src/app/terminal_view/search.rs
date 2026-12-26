//! The pane owns the query. Each run owns its grid, match anchors and viewport.
use super::{MAX_RETAINED_RUNS, TerminalView};
use crate::app::{
    pane::PaneEvent,
    ui::{self, Icon},
};
use gpui::{Context, Window, div, prelude::*, px, rgb};
use rustterm::{
    i18n::{messages as i18n_key, tr},
    session::Command,
    terminal::{MAX_SEARCH_QUERY_BYTES, SearchScope, SearchStatus},
};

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
}

#[derive(Default)]
pub(super) struct History {
    steps: i32,
    counts: Counts,
}

#[derive(Default, PartialEq)]
struct Counts {
    matches: usize,
    current: Option<usize>,
    truncated: bool,
    waiting: bool,
    scanned: usize,
    total: usize,
}

impl Counts {
    fn add(&mut self, status: &SearchStatus, viewed: bool) {
        if status.paused {
            return;
        }
        if viewed {
            self.current = status.current.map(|n| self.matches + n);
        }
        self.matches += status.matches;
        self.truncated |= status.truncated;
        // An append can schedule a refresh while the current pass is already usable.
        self.waiting |= !status.complete && status.scanned_rows < status.total_rows;
        self.scanned += status.scanned_rows;
        self.total += status.total_rows;
    }

    fn label(&self) -> String {
        if self.waiting {
            return rustterm::trf!(
                i18n_key::TERMINAL_SEARCH_PROGRESS,
                scanned = self.scanned,
                total = self.total,
                matches = self.matches
            );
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
    current: Option<usize>,
    steps: i32,
) -> Option<(usize, usize)> {
    let total: usize = lengths.iter().sum();
    let count = *lengths.get(viewed)?;
    if total == 0 || steps == 0 {
        return None;
    }
    let before: usize = lengths[..viewed].iter().sum();
    let start = match current {
        Some(n) => n as i64,
        None if steps > 0 => before as i64 - 1,
        None => (before + count) as i64,
    };
    let mut index = (start + i64::from(steps)).rem_euclid(total as i64) as usize;
    for (run, &n) in lengths.iter().enumerate() {
        if index < n {
            return Some((run, index));
        }
        index -= n;
    }
    None
}

impl TerminalView {
    pub(super) fn resume_search(&mut self, cx: &mut Context<Self>) {
        self.search_seed = Seed::Idle;
        if self.search_origin.is_none() {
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
            history.steps = 0;
            history.counts.current = None;
            self.search_seed = Seed::Idle;
        } else {
            self.resume_search(cx);
        }
    }

    /// A pointer click keeps the edit and IME composition. Tab can still focus
    /// any control independently for keyboard activation.
    pub(super) fn search_button(
        &self,
        button: gpui::Stateful<gpui::Div>,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let query = self.search_input.read(cx).focus_handle();
        button
            .tab_index(0)
            .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                window.prevent_default();
                query.focus(window, cx);
            })
    }

    pub(super) fn render_search_scope(&self, compact: bool, cx: &Context<Self>) -> gpui::Div {
        let selected = match self.search_scope {
            Scope::Command(id) => Some(id),
            _ => None,
        };
        let retained = self.search_scope.includes_history();
        let choice = |id, icon, label, hint, active| {
            let button = if compact {
                ui::icon_button((id, self.index), icon, hint)
                    .size(px(24.))
                    .when(active, |d| {
                        d.bg(rgb(ui::colors().selected))
                            .border_color(rgb(ui::colors().accent))
                    })
            } else {
                ui::choice_button((id, self.index), label, active, true)
                    .tooltip(ui::hint(tr(hint)))
                    .h(px(24.))
                    .px(px(6.))
                    .text_size(px(11.))
            };
            self.search_button(button, cx)
        };
        div()
            .flex()
            .gap(px(4.))
            .when_some(selected.or_else(|| self.search_command()), |row, id| {
                let active = selected.is_some();
                row.child(
                    choice(
                        "search-scope",
                        Icon::Terminal,
                        i18n_key::TERMINAL_SEARCH_COMMAND,
                        i18n_key::TERMINAL_SEARCH_SCOPE_HELP,
                        active,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let scope = if active {
                            Scope::Session
                        } else {
                            Scope::Command(id)
                        };
                        this.change_search_scope(scope, window, cx);
                    })),
                )
            })
            .when(self.runs.len() > 1, |row| {
                row.child(
                    choice(
                        "search-history",
                        Icon::History,
                        i18n_key::TERMINAL_SEARCH_RETAINED,
                        i18n_key::TERMINAL_SEARCH_RETAINED_HELP,
                        retained,
                    )
                    .debug_selector(|| "search-retained-runs".into())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let scope = if retained {
                            Scope::Session
                        } else {
                            Scope::Retained(Default::default())
                        };
                        this.change_search_scope(scope, window, cx);
                    })),
                )
            })
    }

    fn change_search_scope(&mut self, scope: Scope, window: &mut Window, cx: &mut Context<Self>) {
        self.search_scope = scope;
        self.sync_search(cx);
        self.search_input.read(cx).focus_handle().focus(window, cx);
        cx.notify();
    }

    pub(super) fn sync_search(&mut self, cx: &mut Context<Self>) {
        if self.window_state.is_locked() {
            return;
        }
        self.flush_motion(cx);
        let query = self.search_input.read(cx).value();
        let query = if query.len() > MAX_SEARCH_QUERY_BYTES {
            ""
        } else {
            query
        };
        let scope = self.search_scope.local();
        let history = self.search_scope.includes_history();
        if let Scope::Retained(state) = &mut self.search_scope {
            state.steps = 0;
            state.counts = Counts {
                waiting: !query.is_empty(),
                ..Default::default()
            };
        }
        for (i, run) in self.runs.iter().enumerate() {
            if !history && i != self.viewed_run {
                // A revisited grid with the same query keeps its cursor and offset.
                if run.search_status().is_some_and(|s| {
                    s.query != query || s.case_sensitive != self.search_case || s.scope != scope
                }) {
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
        if self.search_origin.is_none() || self.window_state.is_locked() {
            return;
        }
        match &mut self.search_scope {
            Scope::Retained(history) => {
                history.steps = history.steps.saturating_add(if backwards { -1 } else { 1 });
                self.poll_wake.notify_one();
            }
            _ => self.send(Command::NextMatch { backwards }, cx),
        }
    }

    pub(super) fn poll_history_search(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Scope::Retained(history) = &mut self.search_scope else {
            return;
        };
        let query = self.search_input.read(cx).value();
        if query.is_empty() || query.len() > MAX_SEARCH_QUERY_BYTES {
            return;
        }
        let mut counts = Counts::default();
        let mut lengths = [0; MAX_RETAINED_RUNS];
        let mut queries = [0; MAX_RETAINED_RUNS];
        for (i, run) in self.runs.iter().enumerate() {
            let Some(status) = run.search_status().filter(|s| {
                s.query == query
                    && s.case_sensitive == self.search_case
                    && s.scope == SearchScope::Session
            }) else {
                return;
            };
            counts.add(&status, i == self.viewed_run);
            if !status.paused {
                lengths[i] = status.matches;
                queries[i] = status.query_id;
            }
        }
        if history.counts != counts {
            history.counts = counts;
            cx.notify();
        }
        if history.steps == 0 || history.counts.waiting {
            return;
        }
        let steps = std::mem::take(&mut history.steps);
        let Some((run, index)) =
            destination(&lengths, self.viewed_run, history.counts.current, steps)
        else {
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

    // Closing the bar keeps the result. Escape returns to the original run,
    // even after reconnect or eviction has shifted its index in the list.
    pub(super) fn finish_search(
        &mut self,
        return_to_origin: Option<&Window>,
        cx: &mut Context<Self>,
    ) {
        self.search_seed = Seed::Idle;
        let Some(origin) = self.search_origin.take() else {
            return;
        };
        self.flush_motion(cx);
        self.search_scope = Default::default();
        let mut restore = None;
        for (index, run) in self.runs.iter().enumerate() {
            let command = if run.id() == origin.run {
                restore = return_to_origin.map(|window| (index, window));
                Command::FinishSearchNavigation {
                    restore_position: restore.is_some(),
                }
            } else {
                Command::CancelSearch
            };
            if let Err(error) = run.send(command) {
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
            if !self.flush_motion(cx) || !self.send_input(Command::BeginSearchNavigation, false, cx)
            {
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
                if this.search_origin.is_none()
                    || !this.visible
                    || this.chrome_blocked(cx)
                    || this.generation != generation
                    || this.window_state.prompts.lock_epoch() != lock_epoch
                    || this.search_input.read(cx).value() != previous_query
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

    pub(super) fn search_status_label(&self, cx: &Context<Self>) -> String {
        let query = self.search_input.read(cx).value();
        if query.len() > MAX_SEARCH_QUERY_BYTES {
            return tr(i18n_key::TERMINAL_SEARCH_QUERY_TOO_LONG).into();
        }
        if query.is_empty() {
            return tr(i18n_key::TERMINAL_ENTER_A_QUERY).into();
        }
        if let Scope::Retained(history) = &self.search_scope {
            return history.counts.label();
        }
        let Some(snapshot) = &self.snapshot else {
            return tr(i18n_key::TERMINAL_WAITING_FOR_TERMINAL).into();
        };
        let status = &snapshot.search;
        if status.scope_unavailable {
            return tr(i18n_key::TERMINAL_SEARCH_COMMAND_EXPIRED).into();
        }
        if status.paused {
            return tr(i18n_key::TERMINAL_SEARCH_PAUSED_IN_ALTERNATE_SCREEN).into();
        }
        if status.current_unavailable {
            return tr(i18n_key::TERMINAL_SEARCH_MATCH_UNAVAILABLE).into();
        }
        let mut counts = Counts::default();
        counts.add(status, true);
        counts.label()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn search_skips_empty_runs_wraps_and_coalesces_multiple_steps() {
        let lengths = [2, 0, 3, 0];
        for (viewed, current, steps, expected) in [
            (0, None, 1, (0, 0)),
            (1, None, 1, (2, 0)),
            (1, None, -1, (0, 1)),
            (2, None, -1, (2, 2)),
            (2, Some(2), -1, (0, 1)),
            (2, Some(4), 1, (0, 0)),
            (0, Some(0), -1, (2, 2)),
            (2, Some(4), 3, (2, 0)),
            (3, None, -3, (2, 0)),
        ] {
            assert_eq!(
                destination(&lengths, viewed, current, steps),
                Some(expected)
            );
        }
        assert_eq!(destination(&[0, 0], 1, None, 1), None);
        assert_eq!(destination(&lengths, 4, None, 1), None);
        assert_eq!(destination(&lengths, 0, None, 0), None);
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
