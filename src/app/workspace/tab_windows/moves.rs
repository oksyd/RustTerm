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
    remainder: Option<PaneNode>,
    pub(super) split: Option<Split>,
}

pub(super) struct Split {
    tab: usize,
    layout: PaneNode,
    ratio: f32,
}

impl Workspace {
    fn movable(&self, window: WindowId, cx: &App) -> bool {
        if window != self.main_window.window_id() && !self.detached.contains_key(&window) {
            return false;
        }
        let ui = self.ui_for_id(window);
        let (tabs, active) = self.window_tabs(window);
        !ui.blocks_session_change()
            && ui.dragging.is_none()
            && !tabs.get(active).is_some_and(|t| {
                t.layout.pane_ids().any(|id| {
                    self.panes.get(&id).is_none_or(|p| p.input_composing(cx))
                        || self
                            .files
                            .get(&id)
                            .is_some_and(|files| files.read(cx).input_composing(cx))
                })
            })
    }

    pub(super) fn plan_move(
        &self,
        drag: Dragged,
        host: Option<WindowId>,
        destination: Destination,
        cx: &App,
    ) -> Option<MovePlan> {
        if self.closing
            || self.confirming_close
            || self.lock_screen.locked
            || self.window_state.prompts.is_busy()
        {
            return None;
        }
        let source = self.host_of_tab(drag.tab())?.window_id();
        if !self.movable(source, cx) || host.is_some_and(|id| !self.movable(id, cx)) {
            return None;
        }
        let (tabs, _) = self.window_tabs(source);
        let tab = tabs.iter().find(|t| t.id == drag.tab())?;
        let (incoming, remainder) = match drag {
            Dragged::Tab(_) => (
                Tab {
                    id: tab.id,
                    title: tab.title.clone(),
                    layout: tab.layout.clone(),
                    focused: tab.focused,
                    pinned: tab.pinned,
                },
                None,
            ),
            Dragged::Pane { pane, .. } => {
                if !tab.layout.is_split() || !tab.layout.contains(pane) {
                    return None;
                }
                let remaining = tab.layout.clone().remove(pane)?;
                (
                    Tab {
                        id: self.next_id,
                        title: self
                            .pane_display_name(pane)
                            .unwrap_or_else(|| tab.title.clone()),
                        layout: PaneNode::Leaf(pane),
                        focused: pane,
                        pinned: false,
                    },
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
                let (targets, active) = self.window_tabs(host);
                let target = targets.get(active)?;
                if !target.layout.contains(pane)
                    || plan.incoming.layout.contains(pane)
                    || self.ui_for_id(host).compact
                    || self
                        .detached
                        .get(&host)
                        .map_or(self.zoomed.is_some() || self.immersive_rdp.is_some(), |h| {
                            h.zoomed.is_some() || h.immersive
                        })
                {
                    return None;
                }
                let base = if target.id == tab.id {
                    plan.remainder.as_ref()?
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
        let mut area = self.ui_for_id(self.pane_window(pane)?.window_id()).area;
        if !target.is_split()
            && matches!(self.panes.get(&pane), Some(Pane::Terminal(_)))
            && self.all_tabs().any(|t| t.id == tab && !t.layout.is_split())
        {
            area.1 += crate::app::ui::PANE_HEADER_HEIGHT;
        }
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
    pub(super) fn remove_source(&self, tabs: &mut Vec<Tab>, active: &mut usize, source: usize) {
        if let Some(layout) = &self.remainder {
            if let Some(tab) = tabs.iter_mut().find(|t| t.id == source) {
                tab.layout = layout.clone();
                if !layout.contains(tab.focused)
                    && let Some(first) = layout.pane_ids().next()
                {
                    tab.focused = first;
                }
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
        let (_dir, ws, cx) = test_support::workspace(app, Default::default());
        cx.simulate_resize(size(px(1900.), px(1000.)));
        ws.update_in(cx, |ws, window, cx| {
            let main = ws.main_window.window_id();
            let a = ws.focused;
            let original = ws.tabs[0].id;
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
            let b = ws.tabs[1].focused;
            let c = ws.tabs[2].focused;
            let middle = ws.tabs[1].id;
            let last = ws.tabs[2].id;
            let target = |pane, edge| Destination::Edge { pane, edge };
            let area = ws.main_ui.area;
            ws.main_ui.area = (120., 80.);
            ws.move_content(
                Dragged::Tab(original),
                Some(main),
                target(c, Edge::Right),
                window,
                cx,
            );
            assert_eq!(ws.tabs.len(), 3);
            ws.main_ui.area = area;
            ws.tabs[0].pinned = true;
            ws.move_content(
                Dragged::Tab(original),
                Some(main),
                target(c, Edge::Right),
                window,
                cx,
            );
            assert_eq!(ws.tabs[0].layout.leaves(), [c, a]);
            assert!(ws.tabs[0].pinned);
            ws.move_dragged_tab(last, None, None, window, cx);
            let other = ws.tab_host_for_pane(a).unwrap();
            assert_eq!(ws.focused, b);
            ws.move_content(
                Dragged::Tab(last),
                Some(main),
                target(b, Edge::Top),
                window,
                cx,
            );
            assert!(ws.detached.is_empty());
            assert_eq!(ws.tabs[0].layout.leaves(), [c, a, b]);
            assert_eq!(ws.focused, a);
            assert_eq!(ws.tabs[0].id, middle);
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
            assert_eq!(ws.tabs[0].layout.leaves(), [c, a, b]);
            ws.move_content(single, Some(main), target(a, Edge::Bottom), window, cx);
            assert_eq!(ws.tabs[0].layout.leaves(), [c, a, b]);
            ws.move_content(single, Some(main), target(b, Edge::Bottom), window, cx);
            assert_eq!(ws.tabs[0].layout.leaves(), [c, b, a]);
            ws.move_content(single, None, Destination::Strip(None), window, cx);
            assert_eq!(ws.tabs[0].layout.leaves(), [c, b]);
            assert!(ws.tabs[0].layout.contains(ws.focused));
            let host = ws.tab_host_for_pane(a).unwrap();
            assert_eq!(ws.detached_active_pane(host), Some(a));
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
            assert_eq!(ws.focused, c);
            assert_eq!(ws.detached_active_pane(host), Some(b));
            assert_eq!(ws.tabs[0].layout.leaves(), [c]);
            assert!(ws.tabs[0].pinned);
            assert_eq!(ws.panes.len(), 3);
            assert_eq!(
                ws.all_tabs().flat_map(|tab| tab.layout.pane_ids()).count(),
                3
            );
        });
    }
}
