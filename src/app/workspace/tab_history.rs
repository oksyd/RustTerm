use super::Workspace;
use crate::app::route_labels::RouteLabels;
use gpui::{Context, MouseButton, SharedString, Window};
use rustterm::config::TabSwitchOrder;
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct TabHistory {
    recent: Vec<usize>,
    // While Ctrl is held, keep the list stable and remember only the final choice.
    pending: Option<TabPreview>,
}

struct TabPreview {
    tab: usize,
    pane: usize,
    detail: SharedString,
    pointer: Option<MouseButton>,
}

// The previous session is still painted while Ctrl+Tab previews another tab.
// Leave the tab strip and sidebars scrollable, and let an existing pinch finish.
pub(super) fn capture_preview_gestures(bounds: gpui::Bounds<gpui::Pixels>, window: &mut Window) {
    let capture = move |position, phase, cx: &mut gpui::App| {
        if phase == gpui::DispatchPhase::Capture && bounds.contains(&position) {
            cx.stop_propagation();
        }
    };
    window.on_mouse_event(move |event: &gpui::ScrollEvent, phase, _, cx| {
        capture(event.position, phase, cx);
    });
    window.on_mouse_event(move |event: &gpui::PinchEvent, phase, _, cx| {
        if event.phase == gpui::TouchPhase::Started {
            capture(event.position, phase, cx);
        }
    });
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
        self.pending.as_ref().map(|target| target.tab)
    }

    pub(super) fn cancel(&mut self) -> bool {
        self.pending.take().is_some()
    }

    fn preview_button(&self) -> Option<MouseButton> {
        self.pending.as_ref()?.pointer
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
    // Resolve the group, actual route and directory once per key press. A
    // repaint while Ctrl is down must not rebuild the connection tree.
    fn tab_preview(&self, tab: &super::Tab, cx: &gpui::App) -> TabPreview {
        let groups = self.tab_group_paths();
        let routes = RouteLabels::new(&self.config);
        let detail = self.tab_details(tab.focused, Some(&groups), &routes, cx);
        TabPreview {
            tab: tab.id,
            pane: tab.focused,
            detail: detail.lines.join("  ·  ").into(),
            pointer: None,
        }
    }

    pub(super) fn preview_target(&self, window: &Window) -> Option<(&super::Tab, &SharedString)> {
        let host = self.host(window);
        let preview = host.history.pending.as_ref()?;
        let tab = host
            .tabs
            .iter()
            .find(|tab| tab.id == preview.tab && tab.focused == preview.pane)?;
        Some((tab, &preview.detail))
    }

    pub(super) fn preview_tab_switch(
        &mut self,
        reverse: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let order = self.config.settings.tab_switch_order;
        let host = self.host(window);
        if host.history.preview_button().is_some() {
            return;
        }
        let Some(tab) = host.selected() else { return };
        let current = host.history.preview().unwrap_or(tab.id);
        let target = match order {
            TabSwitchOrder::TabBar => host
                .tabs
                .iter()
                .position(|tab| tab.id == current)
                .and_then(|index| adjacent(index, host.tabs.len(), reverse))
                .map(|index| &host.tabs[index]),
            TabSwitchOrder::RecentlyUsed => host
                .history
                .step(current, reverse)
                .and_then(|id| host.tabs.iter().find(|tab| tab.id == id)),
        };
        self.host_mut(window).history.pending = target.map(|tab| self.tab_preview(tab, cx));
        window.refresh();
    }

    pub(super) fn cancel_tab_switch(&mut self, window: &mut Window) {
        if self.host_mut(window).history.cancel() {
            window.refresh();
        }
    }

    // Freeze the temporarily expanded strip until mouse-up. Once the pointer
    // takes over, neither Tab repeats nor releasing Ctrl can visit a session.
    pub(super) fn hold_tab_preview(
        &mut self,
        event: &gpui::MouseDownEvent,
        window: &mut Window,
        _: &mut Context<Self>,
    ) {
        if matches!(event.button, MouseButton::Left | MouseButton::Middle)
            && let Some(preview) = &mut self.host_mut(window).history.pending
        {
            preview.pointer = Some(event.button);
        }
    }

    pub(super) fn release_tab_preview(
        &mut self,
        event: &gpui::MouseUpEvent,
        window: &mut Window,
        _: &mut Context<Self>,
    ) {
        if self.host(window).history.preview_button() == Some(event.button) {
            self.cancel_tab_switch(window);
        }
    }

    pub(super) fn commit_tab_switch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.host(window).history.preview_button().is_some() {
            return;
        }
        let destination = self.preview_target(window).map(|(tab, _)| tab.id);
        if !self.host_mut(window).history.cancel() {
            return;
        }
        let host = self.host(window);
        if let Some(id) = destination
            && window.is_window_active()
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

    fn open_second_terminal(
        owner: &gpui::Entity<Workspace>,
        cx: &mut gpui::VisualTestContext,
    ) -> usize {
        let id = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.open_profile(
                rustterm::config::Profile::local("Second", Default::default()),
                None,
                window,
                cx,
            );
            ws.primary.focused()
        });
        cx.run_until_parked();
        id
    }

    #[gpui::test]
    fn tab_preview_escape_keeps_a_held_tab_from_switching_on_ctrl_release(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        let origin = open_second_terminal(&owner, cx);
        cx.simulate_modifiers_change(gpui::Modifiers::control());
        cx.simulate_keystrokes("ctrl-tab escape");
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("ctrl-tab").unwrap(),
            is_held: true,
            prefer_character_input: false,
        });
        cx.simulate_modifiers_change(Default::default());
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), origin);
        cx.simulate_modifiers_change(gpui::Modifiers::control());
        cx.simulate_keystrokes("ctrl-tab");
        cx.simulate_modifiers_change(Default::default());
        cx.run_until_parked();
        assert_ne!(owner.read_with(cx, |ws, _| ws.primary.focused()), origin);
    }

    #[gpui::test]
    fn tab_preview_keeps_gestures_from_zooming_the_previous_terminal(
        app: &mut gpui::TestAppContext,
    ) {
        use gpui::TouchPhase::{Ended, Moved, Started};

        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        let origin = open_second_terminal(&owner, cx);
        let position = cx.update(|window, _| window.viewport_size().center());
        let height = |cx: &mut gpui::VisualTestContext| {
            owner.read_with(cx, |ws, cx| ws.panes[&origin].minimum_size(cx).1)
        };
        let wheel = |cx: &mut gpui::VisualTestContext| {
            cx.simulate_event(gpui::ScrollEvent {
                position,
                delta: gpui::ScrollDelta::Lines(gpui::point(0., 1.)),
                modifiers: gpui::Modifiers::control(),
                ..Default::default()
            });
            cx.run_until_parked();
        };
        let pinch = |cx: &mut gpui::VisualTestContext| {
            for (phase, delta) in [(Started, 0.), (Moved, 0.25), (Ended, 0.)] {
                cx.simulate_event(gpui::PinchEvent {
                    position,
                    phase,
                    delta,
                    ..Default::default()
                });
            }
            cx.run_until_parked();
        };
        let initial = height(cx);
        cx.simulate_modifiers_change(gpui::Modifiers::control());
        cx.simulate_keystrokes("ctrl-tab");
        pinch(cx);
        assert_eq!(height(cx), initial, "pinch reached the old session");
        wheel(cx);
        assert_eq!(height(cx), initial, "Ctrl+wheel reached the old session");
        cx.simulate_keystrokes("escape");
        wheel(cx);
        let zoomed = height(cx);
        assert!(zoomed > initial);
        pinch(cx);
        assert!(height(cx) > zoomed);
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn tab_preview_reveals_same_name_ssh_context_in_the_existing_footer(
        app: &mut gpui::TestAppContext,
    ) {
        use gpui::{px, size};
        use rustterm::config::{Group, Profile};
        let (dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        let (_server, ssh, sessions) = crate::app::test_ssh::with_session_outputs(
            dir.path(),
            [("/srv/one", "Ready"), ("/srv/two", "Ready")],
            |_| {},
        );
        let [destination, origin] = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.config.settings.tab_switch_order = TabSwitchOrder::RecentlyUsed;
            let mut sessions = sessions.into_iter();
            ["One", "Two"].map(|group| {
                let group = Group::new(group);
                let mut profile = Profile::ssh("Build", ssh.clone());
                profile.group = Some(group.id);
                ws.config.groups.push(group);
                ws.config.profiles.push(profile.clone());
                let slot = ws.reserve_pane(None, None);
                ws.add_session(profile, Ok(sessions.next().unwrap()), slot, window, cx);
                slot.id
            })
        });
        cx.simulate_resize(size(px(1250.), px(720.)));
        cx.run_until_parked();
        let footer = cx.debug_bounds("focused-pane-status").unwrap();
        cx.simulate_modifiers_change(gpui::Modifiers::control());
        cx.simulate_keystrokes("ctrl-tab");
        cx.run_until_parked();
        let title = cx
            .debug_bounds("tab-switch-title")
            .expect("target name in footer");
        let detail = cx
            .debug_bounds("tab-switch-detail")
            .expect("target group, host and directory");
        cx.update(|window, cx| {
            let (tab, detail) = owner.read(cx).preview_target(window).unwrap();
            assert_eq!(tab.focused, destination);
            assert!(detail.contains("One") && detail.contains("/srv/one"));
            assert!(!detail.contains("/srv/two"));
        });
        assert!(title.size.width > px(0.) && detail.size.width > px(0.));
        assert!(title.right() <= detail.left());
        assert!(footer.top() <= title.center().y && footer.bottom() >= detail.center().y);
        cx.simulate_resize(size(px(475.), px(430.)));
        cx.run_until_parked();
        let title = cx.debug_bounds("tab-switch-title").unwrap();
        assert!(title.left() >= px(0.) && title.right() <= px(475.) && title.size.width > px(0.));
        owner.read_with(cx, |ws, _| assert_eq!(ws.primary.focused(), origin));
        cx.simulate_modifiers_change(Default::default());
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| assert_eq!(ws.primary.focused(), destination));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn tab_preview_blocks_paste_until_control_is_released(app: &mut gpui::TestAppContext) {
        let (dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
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
            let (_dir, owner, ref mut cx) = workspace(app, Default::default());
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
