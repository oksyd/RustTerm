//! Plan the whole drop before moving any live view. A failed fit or a vanished
//! target never removes the source tab, and the preview uses the same plan.
use super::*;
use crate::app::workspace::layout::split_ratio;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app::workspace) enum Dragged {
    Tab(usize),
    Pane { tab: usize, pane: usize },
}

impl Dragged {
    pub(in crate::app::workspace) fn tab(self) -> usize {
        match self {
            Self::Tab(tab) | Self::Pane { tab, .. } => tab,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app::workspace) enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

impl Edge {
    pub(in crate::app::workspace) fn axis(self) -> Axis {
        match self {
            Self::Left | Self::Right => Axis::Horizontal,
            Self::Top | Self::Bottom => Axis::Vertical,
        }
    }
    pub(in crate::app::workspace) fn before(self) -> bool {
        matches!(self, Self::Left | Self::Top)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::app::workspace) enum Destination {
    Strip(Option<usize>),
    Edge { pane: usize, edge: Edge },
}

pub(super) struct MovePlan {
    pub(super) incoming: Tab,
    remainder: Option<Tab>,
    pub(super) split: Option<Split>,
}

pub(super) struct Split {
    tab: usize,
    layout: PaneNode,
    ratio: f32,
}

impl Workspace {
    fn can_move_pane(&self, id: usize, cx: &App) -> bool {
        self.panes.mounted(id).is_some_and(|entry| {
            !entry.pane.input_composing(cx)
                && entry
                    .authentication
                    .as_ref()
                    .is_none_or(|auth| !auth.prompt.read(cx).has_pending_input(cx))
                && entry
                    .files()
                    .is_none_or(|files| !files.read(cx).has_pending_input(cx))
        })
    }

    fn movable(&self, window: WindowId, cx: &App) -> bool {
        let Some(host) = self.host_by_id(window) else {
            return false;
        };
        !host.state.prompts.is_busy()
            && !host.ui.blocks_session_change()
            && !host.ui.menu.has_pending_input(cx)
            && host.ui.dragging.is_none()
            && (window != self.primary.state.handle.window_id() || !self.library_input_pending(cx))
            && !host
                .dock
                .active_ports()
                .is_some_and(|ports| ports.read(cx).has_pending_input(cx))
            && host
                .selected()
                .is_none_or(|tab| tab.layout.pane_ids().all(|id| self.can_move_pane(id, cx)))
    }

    pub(super) fn plan_move(
        &self,
        drag: Dragged,
        host: Option<WindowId>,
        destination: Destination,
        cx: &App,
    ) -> Option<MovePlan> {
        if self.closing || self.confirming_close || self.lock_screen.locked {
            return None;
        }
        let source = self.host_of_tab(drag.tab())?.window_id();
        if !self.movable(source, cx) || host.is_some_and(|id| !self.movable(id, cx)) {
            return None;
        }
        let (tabs, _) = self.window_tabs(source);
        let tab = tabs.iter().find(|t| t.id == drag.tab())?;
        let (incoming, remainder) = match drag {
            Dragged::Tab(_) => (tab.clone(), None),
            Dragged::Pane { pane, .. } => {
                if !tab.layout.is_split() || !tab.layout.contains(pane) {
                    return None;
                }
                let remaining = tab.clone().remove_pane(pane, &self.pane_profiles)?;
                (
                    Tab::single(
                        self.next_id,
                        pane,
                        self.pane_display_name(pane)
                            .unwrap_or_else(|| tab.title.clone()),
                    ),
                    Some(remaining),
                )
            }
        };
        let mut plan = MovePlan {
            incoming,
            remainder,
            split: None,
        };
        match destination {
            Destination::Strip(before) => {
                if Some(source) == host && before == Some(tab.id) && plan.remainder.is_none() {
                    return None;
                }
            }
            Destination::Edge { pane, edge } => {
                let host = host?;
                let target_host = self.host_by_id(host)?;
                let target = target_host.selected()?;
                if !target.layout.contains(pane)
                    || plan.incoming.layout.contains(pane)
                    || target_host.ui.compact
                    || target.zoomed
                    || target_host.immersive
                {
                    return None;
                }
                let base = if target.id == tab.id {
                    &plan.remainder.as_ref()?.layout
                } else {
                    &target.layout
                };
                plan.split = Some(self.plan_split(
                    target.id,
                    base,
                    &plan.incoming.layout,
                    pane,
                    edge,
                    cx,
                )?);
            }
        }
        Some(plan)
    }

    fn plan_split(
        &self,
        tab: usize,
        target: &PaneNode,
        incoming: &PaneNode,
        pane: usize,
        edge: Edge,
        cx: &App,
    ) -> Option<Split> {
        if target.pane_ids().count() + incoming.pane_ids().count() > PaneNode::MAX_PANES {
            return None;
        }
        let host = self.host_by_id(self.pane_window(pane)?.window_id())?;
        let area = self.split_area(host, host.ui.area);
        let minimum = |id| self.panes[&id].minimum_size(cx);
        let mut fitted = target.clone();
        fitted.fit(area, &minimum);
        let extent = fitted.pane_size(pane, area)?;
        let current = minimum(pane);
        let moved = incoming.minimum_size(&minimum);
        let (a, b) = if edge.before() {
            (moved, current)
        } else {
            (current, moved)
        };
        let ratio = split_ratio(edge.axis(), extent, a, b)?;
        let mut layout = target.clone();
        layout
            .split_with(
                pane,
                incoming.clone(),
                self.next_id,
                edge.axis(),
                ratio,
                edge.before(),
            )
            .then_some(Split { tab, layout, ratio })
    }

    pub(in crate::app::workspace) fn preview_split(
        &self,
        drag: Dragged,
        host: WindowId,
        pane: usize,
        edge: Edge,
        cx: &App,
    ) -> Option<f32> {
        Some(
            self.plan_move(drag, Some(host), Destination::Edge { pane, edge }, cx)?
                .split?
                .ratio,
        )
    }
}

impl MovePlan {
    pub(super) fn remove_source(&mut self, tabs: &mut Vec<Tab>, active: &mut usize, source: usize) {
        // For an in-place rearrangement install() already has the entire new tree.
        if self.split.as_ref().is_some_and(|split| split.tab == source) {
            return;
        }
        if let Some(remaining) = self.remainder.take() {
            if let Some(tab) = tabs.iter_mut().find(|t| t.id == source) {
                *tab = remaining;
            }
        } else {
            take_tab(tabs, active, source);
        }
    }

    pub(super) fn install(
        self,
        tabs: &mut Vec<Tab>,
        active: &mut usize,
        before: Option<usize>,
    ) -> usize {
        if let Some(split) = self.split
            && let Some(index) = tabs.iter().position(|t| t.id == split.tab)
        {
            let tab = &mut tabs[index];
            tab.layout = split.layout;
            tab.focused = self.incoming.focused;
            *active = index;
            if self.incoming.pinned && !tab.pinned {
                let mut tab = tabs.remove(index);
                tab.pinned = true;
                *active = insert_tab(tabs, tab, None);
            }
            split.tab
        } else {
            let id = self.incoming.id;
            *active = insert_tab(tabs, self.incoming, before);
            id
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::workspace::test_support;
    use rustterm::config::LocalConfig;

    #[gpui::test]
    fn moving_subtrees_and_one_leaf_between_hosts_keeps_tab_focus_pins_and_live_views(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        cx.simulate_resize(size(px(1900.), px(1000.)));
        let (main, a, b, c, middle, last, target) =
            Workspace::in_test_window(&ws, cx, |ws, window, cx| {
                let main = ws.primary.state.handle.window_id();
                let a = ws.primary.focused();
                let original = ws.primary.tabs[0].id;
                let config = LocalConfig {
                    #[cfg(unix)]
                    shell: "/bin/true".into(),
                    ..Default::default()
                };
                for name in ["B", "C"] {
                    let slot = ws.reserve_pane(None, None);
                    ws.add_session(
                        Profile::local(name, config.clone()),
                        ws.local_session(&config),
                        slot,
                        window,
                        cx,
                    );
                }
                let b = ws.primary.tabs[1].focused;
                let c = ws.primary.tabs[2].focused;
                let middle = ws.primary.tabs[1].id;
                let last = ws.primary.tabs[2].id;
                let target = |pane, edge| Destination::Edge { pane, edge };
                let area = ws.primary.ui.area;
                ws.primary.ui.area = (120., 80.);
                ws.move_content(
                    Dragged::Tab(original),
                    Some(main),
                    target(c, Edge::Right),
                    window,
                    cx,
                );
                assert_eq!(ws.primary.tabs.len(), 3);
                ws.primary.ui.area = area;
                ws.primary.tabs[0].pinned = true;
                ws.move_content(
                    Dragged::Tab(original),
                    Some(main),
                    target(c, Edge::Right),
                    window,
                    cx,
                );
                assert_eq!(ws.primary.tabs[0].layout.leaves(), [c, a]);
                assert!(ws.primary.tabs[0].pinned);
                ws.move_dragged_tab(last, None, None, window, cx);
                (main, a, b, c, middle, last, target)
            });
        cx.run_until_parked();
        Workspace::in_test_window(&ws, cx, |ws, window, cx| {
            let other = ws.tab_host_for_pane(a).unwrap();
            assert_eq!(ws.primary.focused(), b);
            ws.move_content(
                Dragged::Tab(last),
                Some(main),
                target(b, Edge::Top),
                window,
                cx,
            );
            assert!(ws.detached.is_empty());
            assert_eq!(ws.primary.tabs[0].layout.leaves(), [c, a, b]);
            assert_eq!(ws.primary.focused(), a);
            assert_eq!(ws.primary.tabs[0].id, middle);
            assert!(!ws.detached.contains_key(&other));
            let single = Dragged::Pane {
                tab: middle,
                pane: a,
            };
            assert!(
                ws.plan_move(single, Some(other), Destination::Strip(None), cx)
                    .is_none()
            );
            ws.move_content(single, Some(other), Destination::Strip(None), window, cx);
            assert_eq!(ws.primary.tabs[0].layout.leaves(), [c, a, b]);
            ws.move_content(single, Some(main), target(a, Edge::Bottom), window, cx);
            assert_eq!(ws.primary.tabs[0].layout.leaves(), [c, a, b]);
            ws.move_content(single, Some(main), target(b, Edge::Bottom), window, cx);
            assert_eq!(ws.primary.tabs[0].layout.leaves(), [c, b, a]);
            ws.move_content(
                Dragged::Pane {
                    tab: middle,
                    pane: b,
                },
                Some(main),
                target(a, Edge::Left),
                window,
                cx,
            );
            assert_eq!(ws.primary.focused(), b);
            assert_eq!(
                ws.primary.tabs[0].title, "B",
                "rearranging a split keeps its title"
            );
            ws.move_content(single, None, Destination::Strip(None), window, cx);
        });
        cx.run_until_parked();
        Workspace::in_test_window(&ws, cx, |ws, window, cx| {
            assert_eq!(ws.primary.tabs[0].layout.leaves(), [c, b]);
            assert_eq!(
                ws.primary.focused(),
                b,
                "the sibling takes over the vacated pane"
            );
            let host = ws.tab_host_for_pane(a).unwrap();
            assert_eq!(
                ws.detached[&host].selected().map(|tab| tab.focused),
                Some(a)
            );
            ws.move_content(
                Dragged::Pane {
                    tab: middle,
                    pane: b,
                },
                Some(host),
                Destination::Strip(None),
                window,
                cx,
            );
            assert_eq!(ws.primary.focused(), c);
            assert_eq!(
                ws.detached[&host].selected().map(|tab| tab.focused),
                Some(b)
            );
            assert_eq!(ws.primary.tabs[0].layout.leaves(), [c]);
            assert_eq!(ws.primary.tabs[0].title, "C");
            assert!(ws.primary.tabs[0].pinned);
            assert_eq!(ws.panes.len(), 3);
            assert_eq!(
                ws.all_tabs().flat_map(|tab| tab.layout.pane_ids()).count(),
                3
            );
        });
    }
}
