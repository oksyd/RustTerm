use super::TerminalView;
use crate::app::pane::PaneEvent;
use gpui::Context;
use rustterm::terminal::Snapshot;
use std::sync::Arc;

impl TerminalView {
    pub(super) fn watch_snapshot(&mut self, cx: &mut Context<Self>) {
        self.notices.update_warnings(self.snapshot.as_deref(), None);
        self.snapshot_task = None;
        let Some(session) = self.runs.get(self.viewed_run) else {
            return;
        };
        let id = session.id();
        let generation = self.generation;
        let mut snapshots = session.subscribe_snapshots();
        self.snapshot_task = Some(cx.spawn(async move |this, cx| {
            while snapshots.changed().await.is_ok() {
                let snapshot = snapshots.borrow_and_update().clone();
                let current = this.update(cx, |this, cx| {
                    if this.generation != generation
                        || this
                            .runs
                            .get(this.viewed_run)
                            .is_none_or(|run| run.id() != id)
                    {
                        return false;
                    }
                    if this.content_visible()
                        && !this.show_final_alternate
                        && this.apply_snapshot(snapshot, cx)
                    {
                        cx.notify();
                    }
                    true
                });
                if !matches!(current, Ok(true)) {
                    break;
                }
            }
        }));
    }

    pub(super) fn apply_snapshot(
        &mut self,
        snapshot: Arc<Snapshot>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self
            .snapshot
            .as_ref()
            .is_some_and(|old| Arc::ptr_eq(old, &snapshot))
        {
            return false;
        }
        let previous_status = self.status_text();
        if !snapshot.mouse_reporting {
            self.mouse_buttons.fill(false);
        }
        self.notices
            .update_warnings(self.snapshot.as_deref(), Some(&snapshot));
        self.snapshot = Some(snapshot);
        // The host footer reads this view directly. Grid dimensions and shell
        // capabilities only affect its details, not other windows' session lists.
        if previous_status != self.status_text() {
            cx.emit(PaneEvent::Activity);
        }
        true
    }
}

#[cfg(test)]
#[gpui::test]
fn resizing_the_grid_updates_terminal_details_without_broadcasting_activity(
    app: &mut gpui::TestAppContext,
) {
    use super::test_support::{focused_terminal, wait_for_terminal};
    use gpui::{px, size};
    use std::{cell::Cell, rc::Rc};

    let dir = tempfile::tempdir().unwrap();
    let (view, ref mut cx, _peer) = focused_terminal(app, &dir);
    let before = view.read_with(cx, |term, _| term.status_details());
    let activity = Rc::new(Cell::new(0));
    let observed = activity.clone();
    let _events = app.update(|cx| {
        cx.subscribe(&view, move |_, event: &PaneEvent, _| {
            if matches!(event, PaneEvent::Activity) {
                observed.set(observed.get() + 1);
            }
        })
    });
    cx.simulate_resize(size(px(813.), px(511.)));
    wait_for_terminal(&view, cx, "updated terminal dimensions", |term, _| {
        !term.resize.is_pending() && term.status_details() != before
    });
    assert_eq!(activity.get(), 0);
}
