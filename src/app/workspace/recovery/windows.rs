//! Build each window and its final tab tree before any login starts.
use super::*;
use crate::app::workspace::NoticeSource;
use rustterm::config::SavedWindow;

impl Tab {
    pub(super) fn saved(&self, positions: &HashMap<usize, usize>) -> Option<SavedTab> {
        let layout = save_layout(&self.layout, positions)?;
        Some(SavedTab {
            title: self.title.clone(),
            pinned: self.pinned,
            focused: positions
                .get(&self.focused)
                .copied()
                .unwrap_or_else(|| layout.first_pane()),
            layout,
        })
    }
}

impl Workspace {
    pub(super) fn snapshot_layout(
        &self,
        positions: &HashMap<usize, usize>,
        panes: Vec<PanePosition>,
    ) -> WorkspaceSnapshot {
        let mut windows = Vec::new();
        for (index, host) in self.hosts().enumerate() {
            let (tabs, active, ui) = (&host.tabs, host.active, &host.ui);
            let mut window = SavedWindow {
                placement: ui.placement.clone(),
                panels: Some(ui.panels),
                ..Default::default()
            };
            for (i, tab) in tabs.iter().enumerate() {
                let Some(tab) = tab.saved(positions) else {
                    continue;
                };
                window.active += usize::from(i < active);
                window.tabs.push(tab);
            }
            if index == 0 || !window.tabs.is_empty() {
                window.active = window.active.min(window.tabs.len().saturating_sub(1));
                window.collapsed_ssh_tab_groups = host
                    .collapsed_tab_groups
                    .iter()
                    .copied()
                    .filter(|profile| window.contains_profile(*profile, &panes))
                    .collect();
                window.collapsed_ssh_tab_groups.sort_unstable();
                windows.push(window);
            }
        }
        WorkspaceSnapshot { windows, panes }
    }

    pub(super) fn restore_layout(
        &mut self,
        snapshot: WorkspaceSnapshot,
        mapping: &HashMap<usize, usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut main = Vec::new();
        let mut active = 0;
        for (index, mut saved) in snapshot.windows.into_iter().enumerate() {
            let (mut tabs, selected) =
                self.rebuild_tabs(std::mem::take(&mut saved.tabs), saved.active, mapping);
            if index == 0 {
                main = tabs;
                active = selected;
                self.primary.collapsed_tab_groups =
                    saved.collapsed_ssh_tab_groups.into_iter().collect();
            } else if let Err(error) =
                self.restore_tab_window(&mut tabs, selected, saved, window, cx)
            {
                main.append(&mut tabs);
                self.notices
                    .report(NoticeSource::Workspace, Message::from_error(error));
            }
        }
        self.primary.tabs = main;
        self.primary
            .history
            .sync_open(self.primary.tabs.iter().map(|tab| tab.id));
        self.primary.active = active;
        self.set_active(active, window, cx);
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
            let Some(tab) = self.rebuild_tab(tab, mapping) else {
                continue;
            };
            active += usize::from(index < selected);
            tabs.push(tab);
        }
        active = active.min(tabs.len().saturating_sub(1));
        (tabs, active)
    }

    pub(super) fn rebuild_tab(
        &mut self,
        tab: SavedTab,
        mapping: &HashMap<usize, usize>,
    ) -> Option<Tab> {
        let layout = rebuild_layout(&tab.layout, mapping, &mut self.next_id)?;
        let focused = mapping
            .get(&tab.focused)
            .copied()
            .or_else(|| layout.pane_ids().next())?;
        Some(Tab {
            id: self.id(),
            title: tab.title,
            pinned: tab.pinned,
            focused,
            zoomed: false,
            layout,
        })
    }
}
