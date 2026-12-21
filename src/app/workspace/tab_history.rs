use super::Workspace;
use gpui::{Context, Window};
use rustterm::config::TabSwitchOrder;
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct TabHistory {
    recent: Vec<usize>,
    // While Ctrl is held, keep the list stable and remember only the final choice.
    pending: Option<usize>,
}

impl TabHistory {
    pub(super) fn visit(&mut self, id: usize) {
        self.cancel();
        if let Some(index) = self.recent.iter().position(|&tab| tab == id) {
            self.recent[..=index].rotate_right(1);
        } else {
            self.recent.insert(0, id);
        }
    }

    pub(super) fn preview(&self) -> Option<usize> {
        self.pending
    }

    pub(super) fn cancel(&mut self) -> bool {
        self.pending.take().is_some()
    }

    pub(super) fn sync_open(&mut self, ids: impl Iterator<Item = usize> + Clone) {
        self.cancel();
        let mut remaining: HashSet<_> = ids.clone().collect();
        self.recent.retain(|id| remaining.remove(id));
        self.recent.extend(ids.filter(|id| remaining.contains(id)));
    }

    pub(super) fn after_close(
        &mut self,
        order: TabSwitchOrder,
        previous: &[usize],
        active: usize,
        remaining: impl Iterator<Item = usize> + Clone,
    ) -> Option<usize> {
        self.sync_open(remaining.clone());
        let (&current, right) = previous.get(active..)?.split_first()?;
        if remaining.clone().any(|id| id == current) {
            return Some(current);
        }
        match order {
            TabSwitchOrder::RecentlyUsed => self.recent.first().copied(),
            TabSwitchOrder::TabBar => right
                .iter()
                .chain(previous[..active].iter().rev())
                .copied()
                .find(|candidate| remaining.clone().any(|id| id == *candidate)),
        }
    }

    fn step(&self, current: usize, reverse: bool) -> Option<usize> {
        let index = self.recent.iter().position(|&id| id == current)?;
        let next = adjacent(index, self.recent.len(), reverse)?;
        Some(self.recent[next])
    }
}

pub(super) fn adjacent(index: usize, count: usize, reverse: bool) -> Option<usize> {
    if count < 2 || index >= count {
        return None;
    }
    Some(if reverse {
        (index + count - 1) % count
    } else {
        (index + 1) % count
    })
}

impl Workspace {
    pub(super) fn preview_tab_switch(
        &mut self,
        reverse: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let order = self.config.settings.tab_switch_order;
        let host = self.host_mut(window);
        let Some(tab) = host.selected() else { return };
        let current = host.history.preview().unwrap_or(tab.id);
        host.history.pending = match order {
            TabSwitchOrder::TabBar => host
                .tabs
                .iter()
                .position(|tab| tab.id == current)
                .and_then(|index| adjacent(index, host.tabs.len(), reverse))
                .map(|index| host.tabs[index].id),
            TabSwitchOrder::RecentlyUsed => host.history.step(current, reverse),
        };
        cx.notify();
    }

    pub(super) fn cancel_tab_switch(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        let cancelled = self.host_mut(window).history.cancel();
        if cancelled {
            cx.notify();
        }
        cancelled
    }

    pub(super) fn commit_tab_switch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.host_mut(window).history.pending.take() else {
            return;
        };
        let host = self.host(window);
        if window.is_window_active()
            && !self.lock_screen.locked
            && !self.closing
            && !host.ui.blocks_session_change()
            && !host.state.prompts.is_busy()
            && host.selected().is_none_or(|tab| tab.id != id)
        {
            self.select_hosted_tab(id, window, cx);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn tab_preview_blocks_paste_until_control_is_released(app: &mut gpui::TestAppContext) {
        let (dir, owner, cx) = super::super::test_support::workspace(app, Default::default());
        let (_server, config, sessions) = crate::app::test_ssh::sessions(dir.path());
        let [destination, origin] = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            crate::app::clipboard::write(cx, gpui::ClipboardItem::new_string("one\ntwo".into()));
            sessions.map(|session| {
                let profile = rustterm::config::Profile::ssh("Build", config.clone());
                let slot = ws.reserve_pane(None, None);
                ws.add_session(profile, Ok(session), slot, window, cx);
                slot.id
            })
        });
        cx.run_until_parked();
        cx.simulate_modifiers_change(gpui::Modifiers::control());
        cx.simulate_keystrokes("ctrl-shift-tab ctrl-shift-v");
        assert!(cx.debug_bounds("paste-confirm").is_none());
        owner.read_with(cx, |ws, _| assert_eq!(ws.primary.focused(), origin));
        cx.simulate_modifiers_change(Default::default());
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| assert_eq!(ws.primary.focused(), destination));
        assert!(cx.debug_bounds("paste-confirm").is_none());
        cx.simulate_keystrokes("ctrl-shift-v");
        assert!(cx.debug_bounds("paste-confirm").is_some());
    }

    #[gpui::test]
    fn only_releasing_control_acknowledges_the_destination(app: &mut gpui::TestAppContext) {
        use super::super::test_support::workspace;
        use crate::app::pane::{CommandCompletion, PaneEvent};
        use rustterm::config::{Profile, Uuid};

        for order in [TabSwitchOrder::RecentlyUsed, TabSwitchOrder::TabBar] {
            let (_dir, owner, cx) = workspace(app, Default::default());
            let (first, second, origin) = owner.update_in(cx, |ws, window, cx| {
                window.activate_window();
                ws.config.settings.tab_switch_order = order;
                let first = ws.primary.focused();
                ws.open_profile(
                    Profile::local("Second", Default::default()),
                    None,
                    window,
                    cx,
                );
                let second = ws.primary.focused();
                ws.open_profile(
                    Profile::local("Third", Default::default()),
                    None,
                    window,
                    cx,
                );
                for pane in [first, second] {
                    ws.pane_event(
                        &PaneEvent::CommandFinished(CommandCompletion {
                            pane,
                            run: Uuid::new_v4(),
                            command: 1,
                            seconds: 30,
                            exit_status: Some(0),
                        }),
                        window,
                        cx,
                    );
                }
                (first, second, ws.primary.focused())
            });
            cx.run_until_parked();
            let initial = cx.update(|window, cx| window.focused(cx).unwrap());
            let strip = cx.debug_bounds("active-workspace-tab").unwrap();
            let control = gpui::Modifiers {
                control: true,
                ..Default::default()
            };
            cx.simulate_modifiers_change(control);
            cx.simulate_keystrokes("ctrl-tab");
            owner.read_with(cx, |ws, _| {
                assert_eq!(ws.command_notices.len(), 2);
                assert_eq!(ws.primary.focused(), origin);
            });
            assert!(cx.update(|window, _| initial.is_focused(window)));
            assert_eq!(cx.debug_bounds("active-workspace-tab").unwrap(), strip);
            assert_ne!(cx.debug_bounds("preview-workspace-tab").unwrap(), strip);
            cx.simulate_keystrokes("ctrl-tab");
            assert_eq!(owner.read_with(cx, |ws, _| ws.command_notices.len()), 2);
            cx.simulate_modifiers_change(Default::default());
            cx.run_until_parked();
            let (skipped, landed) = match order {
                TabSwitchOrder::RecentlyUsed => (second, first),
                TabSwitchOrder::TabBar => (first, second),
            };
            owner.read_with(cx, |ws, _| {
                assert_eq!(ws.primary.focused(), landed);
                assert_eq!(ws.command_notices.len(), 1);
                assert_eq!(ws.command_notices[0].pane, skipped);
            });
            // A focus notification queued by an old frame cannot read a hidden tab.
            owner.update_in(cx, |ws, window, cx| {
                ws.pane_event(&PaneEvent::Focused(skipped), window, cx);
                assert_eq!(ws.command_notices.len(), 1);
            });
            cx.simulate_modifiers_change(control);
            cx.simulate_keystrokes("ctrl-shift-tab escape");
            owner.read_with(cx, |ws, _| assert!(ws.primary.history.preview().is_none()));
            cx.simulate_modifiers_change(Default::default());
            cx.run_until_parked();
            owner.read_with(cx, |ws, _| {
                assert_eq!(ws.primary.focused(), landed);
                assert_eq!(ws.command_notices.len(), 1);
            });
        }
    }

    #[test]
    fn closing_tabs_respects_the_selected_order_and_keeps_surviving_focus() {
        let tabs = [10, 20, 30, 40, 50];
        let mut history = TabHistory::default();
        for id in [20, 40, 50, 10, 30] {
            history.visit(id);
        }
        let mut after = |order, active, remaining: &[usize]| {
            history.after_close(order, &tabs, active, remaining.iter().copied())
        };
        // From A to C, close C. B was also closed in this batch.
        assert_eq!(
            after(TabSwitchOrder::RecentlyUsed, 2, &[10, 40, 50]),
            Some(10)
        );
        assert_eq!(after(TabSwitchOrder::TabBar, 2, &[10, 40, 50]), Some(40));
        for order in [TabSwitchOrder::RecentlyUsed, TabSwitchOrder::TabBar] {
            assert_eq!(after(order, 2, &[20, 30]), Some(30));
            assert_eq!(after(order, 4, &[20]), Some(20));
            assert_eq!(after(order, 1, &[]), None);
        }
    }

    #[test]
    fn holding_control_cycles_both_ways_and_only_commits_the_final_tab() {
        let mut history = TabHistory::default();
        for id in [4, 1, 7, 2] {
            history.visit(id);
        }
        assert_eq!(history.step(2, false), Some(7));
        assert_eq!(history.step(7, false), Some(1));
        assert_eq!(history.step(1, true), Some(7));
        assert_eq!(history.step(7, false), Some(1));
        history.visit(1);
        assert_eq!(history.step(1, false), Some(2));
        history.visit(2);
        assert_eq!(history.step(2, false), Some(1));
    }

    #[test]
    fn restored_tabs_follow_visited_tabs_and_closed_ids_are_forgotten() {
        let mut history = TabHistory::default();
        history.visit(90);
        history.visit(80);
        history.sync_open([80, 10, 90, 30].into_iter());
        assert_eq!(history.step(80, true), Some(30));
        history.visit(30);
        assert_eq!(history.step(30, false), Some(80));
        history.sync_open([30, 10].into_iter());
        history.visit(30);
        assert_eq!(history.step(30, false), Some(10));
        assert_eq!(history.step(10, false), Some(30));
        history.sync_open([10].into_iter());
        assert_eq!(history.step(10, false), None);
        history.sync_open([].into_iter());
        assert_eq!(history.step(10, true), None);
    }
}
