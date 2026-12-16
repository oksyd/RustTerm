//! Window boundaries and per-tab focus are restored after the last login is resolved.
use super::*;
use crate::app::workspace::NoticeSource;
use rustterm::config::SavedWindow;

impl Workspace {
    pub(super) fn snapshot_layout(
        &self,
        positions: &HashMap<usize, usize>,
        panes: Vec<PanePosition>,
    ) -> WorkspaceSnapshot {
        let main = (&self.tabs, self.active, &self.main_ui);
        let others = self
            .detached
            .values()
            .map(|host| (&host.tabs, host.active, &host.ui));
        let mut windows = Vec::new();
        for (index, (tabs, active, ui)) in std::iter::once(main).chain(others).enumerate() {
            let mut window = SavedWindow {
                placement: ui.placement.clone(),
                ..Default::default()
            };
            for (i, tab) in tabs.iter().enumerate() {
                let Some(layout) = save_layout(&tab.layout, positions) else {
                    continue;
                };
                window.active += usize::from(i < active);
                window.tabs.push(SavedTab {
                    title: tab.title.clone(),
                    pinned: tab.pinned,
                    focused: positions
                        .get(&tab.focused)
                        .copied()
                        .unwrap_or_else(|| layout.first_pane()),
                    layout,
                });
            }
            if index == 0 || !window.tabs.is_empty() {
                window.active = window.active.min(window.tabs.len().saturating_sub(1));
                windows.push(window);
            }
        }
        let mut collapsed_ssh_tab_groups: Vec<_> = self
            .collapsed_tab_groups
            .iter()
            .copied()
            .filter(|profile| panes.iter().any(|pane| pane.profile == *profile))
            .collect();
        collapsed_ssh_tab_groups.sort_unstable();
        WorkspaceSnapshot {
            windows,
            panes,
            collapsed_ssh_tab_groups,
        }
    }

    pub(super) fn finish_restore(
        &mut self,
        restore: Restore,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A user may have closed or moved a temporary tab while another login was pending.
        let mut mapping = restore.restored;
        let temporary: HashSet<_> = self
            .tabs
            .iter()
            .filter_map(|tab| match tab.layout {
                PaneNode::Leaf(id) => Some(id),
                _ => None,
            })
            .collect();
        mapping.retain(|_, id| temporary.contains(id));
        self.tabs.retain(|tab| !matches!(tab.layout, PaneNode::Leaf(id) if mapping.values().any(|&pane| pane == id)));

        let mut main = Vec::new();
        let mut active = 0;
        for (index, group) in restore.snapshot.windows.into_iter().enumerate() {
            let (mut tabs, selected) = self.rebuild_tabs(group.tabs, group.active, &mapping);
            if index == 0 {
                main = tabs;
                active = selected;
            } else if let Err(error) =
                self.restore_tab_window(&mut tabs, selected, group.placement, window, cx)
            {
                main.append(&mut tabs);
                self.notices
                    .report(NoticeSource::Workspace, Message::from_error(error));
            }
        }
        main.append(&mut self.tabs);
        self.tabs = main;
        self.tab_history
            .sync_open(self.tabs.iter().map(|tab| tab.id));
        self.active = active;
        self.focused = self.tabs.get(active).map_or(0, |tab| tab.focused);
        self.collapsed_tab_groups = restore
            .snapshot
            .collapsed_ssh_tab_groups
            .into_iter()
            .collect();
        self.set_active(active, window, cx);
        if self.tabs.is_empty() {
            self.sync_visibility(cx);
        }
        self.schedule_workspace_persistence(cx);
        cx.notify();
    }

    fn rebuild_tabs(
        &mut self,
        saved: Vec<SavedTab>,
        selected: usize,
        mapping: &HashMap<usize, usize>,
    ) -> (Vec<Tab>, usize) {
        let mut tabs = Vec::new();
        let mut active = 0;
        for (index, tab) in saved.into_iter().enumerate() {
            let Some(layout) = rebuild_layout(&tab.layout, mapping, &mut self.next_id) else {
                continue;
            };
            let Some(focused) = mapping
                .get(&tab.focused)
                .copied()
                .or_else(|| layout.pane_ids().next())
            else {
                continue;
            };
            active += usize::from(index < selected);
            tabs.push(Tab {
                id: self.id(),
                title: tab.title,
                pinned: tab.pinned,
                focused,
                layout,
            });
        }
        active = active.min(tabs.len().saturating_sub(1));
        (tabs, active)
    }
}
