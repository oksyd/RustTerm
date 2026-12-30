//! Build each window and its final tab tree before any login starts.
use super::*;
use crate::app::workspace::NoticeSource;
use crate::app::workspace::tab_windows::WindowRequest;
use rustterm::config::SavedWindow;

pub(super) struct PendingWindow {
    pub(super) tabs: Vec<Tab>,
    saved: SavedWindow,
    preferred: bool,
}

impl Tab {
    pub(super) fn saved(&self, positions: &HashMap<usize, usize>) -> Option<SavedTab> {
        let layout = save_layout(&self.layout, positions)?;
        let focused = positions.get(&self.focused).copied();
        Some(SavedTab {
            title: self.title.clone(),
            pinned: self.pinned,
            zoomed: self.zoomed && focused.is_some() && matches!(layout, SavedLayout::Split { .. }),
            focused: focused.unwrap_or_else(|| layout.first_pane()),
            layout,
        })
    }
}

impl Workspace {
    pub(super) fn snapshot_layout(
        &self,
        positions: &HashMap<usize, usize>,
        panes: Vec<PanePosition>,
        cx: &gpui::App,
    ) -> WorkspaceSnapshot {
        // A native quit prompt can temporarily own focus during the final save.
        let front = cx
            .active_window()
            .filter(|handle| self.host_by_id(handle.window_id()).is_some())
            .or_else(|| self.last_visited_pane.and_then(|id| self.pane_window(id)));
        let mounted = self.hosts().map(|host| {
            let window = SavedWindow {
                active: host.active,
                placement: host.ui.placement.clone(),
                panels: Some(host.ui.panels),
                rdp_toolbar_position: host.state.rdp_toolbar_position.get(),
                collapsed_ssh_tab_groups: host.collapsed_tab_groups.iter().copied().collect(),
                ..Default::default()
            };
            (&host.tabs, window, front == Some(host.state.handle))
        });
        // A save can run while the platform is still creating a window.
        // Both kinds of tabs must use the same pane indices and profile filters.
        let opening = self
            .recovery
            .opening
            .iter()
            .map(|pending| (&pending.tabs, pending.saved.clone(), pending.preferred));
        let mut foreground = None;
        let mut windows = Vec::new();
        for (index, (tabs, mut window, preferred)) in mounted.chain(opening).enumerate() {
            let active = std::mem::take(&mut window.active);
            for (i, tab) in tabs.iter().enumerate() {
                let Some(tab) = tab.saved(positions) else {
                    continue;
                };
                window.active += usize::from(i < active);
                window.tabs.push(tab);
            }
            if index == 0 || !window.tabs.is_empty() {
                if index != 0 && preferred {
                    foreground = Some(windows.len());
                }
                window.active = window.active.min(window.tabs.len().saturating_sub(1));
                window.collapsed_ssh_tab_groups =
                    std::mem::take(&mut window.collapsed_ssh_tab_groups)
                        .into_iter()
                        .filter(|profile| window.contains_profile(*profile, &panes))
                        .collect();
                window.collapsed_ssh_tab_groups.sort_unstable();
                windows.push(window);
            }
        }
        WorkspaceSnapshot {
            windows,
            foreground,
            panes,
        }
    }

    pub(super) fn restore_layout(
        &mut self,
        snapshot: WorkspaceSnapshot,
        mapping: &HashMap<usize, usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Some window managers give the last mapped window focus. Map the
        // preferred one last without relying on a delayed activation.
        let mut windows = snapshot.windows;
        let preferred = snapshot
            .foreground
            .filter(|i| (1..windows.len()).contains(i));
        if let Some(index) = preferred {
            windows[index..].rotate_left(1);
        }
        let last = windows.len().saturating_sub(1);
        for (index, mut saved) in windows.into_iter().enumerate() {
            let (tabs, selected) =
                self.rebuild_tabs(std::mem::take(&mut saved.tabs), saved.active, mapping);
            if index == 0 {
                self.primary.tabs = tabs;
                self.primary.active = selected;
                self.primary.collapsed_tab_groups =
                    saved.collapsed_ssh_tab_groups.into_iter().collect();
                self.primary.regroup(&self.pane_profiles, false);
            } else if !tabs.is_empty() {
                saved.active = selected;
                self.recovery.opening.push_back(PendingWindow {
                    tabs,
                    saved,
                    preferred: preferred.is_some() && index == last,
                });
            }
        }
        self.primary
            .history
            .sync_open(self.primary.tabs.iter().map(|tab| tab.id));
        self.set_active(self.primary.active, window, cx);
        self.restore_next_window(window, cx);
    }

    fn restore_next_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.recovery.opening.front() else {
            let panes = self
                .all_tabs()
                .flat_map(|tab| tab.layout.pane_ids())
                .collect();
            self.enqueue_restore(panes, cx);
            self.schedule_workspace_persistence(cx);
            cx.notify();
            return;
        };
        let source = window.window_handle();
        let placement = pending.saved.placement.clone();
        let mut options =
            crate::app::window_placement::options(window.bounds(), placement.as_ref(), cx);
        let focus = pending.preferred && cx.active_window() == Some(source);
        options.focus = focus;
        self.open_tab_window(
            WindowRequest::Restore(placement),
            options,
            cx,
            move |ws, opened, window, cx| {
                let Some(PendingWindow {
                    mut tabs, saved, ..
                }) = ws.recovery.opening.pop_front()
                else {
                    return;
                };
                let active = saved.active;
                let result = opened.and_then(|mut host| {
                    let selected = &tabs[active];
                    host.state.handle.update(cx, |_, destination, cx| {
                        #[cfg(windows)]
                        if let Some(placement) = saved.placement {
                            crate::app::window_placement::restore(placement, destination, cx);
                        }
                        if let Some(pane) = ws.panes.get(&selected.focused) {
                            pane.focus_handle(cx).clone().focus(destination, cx);
                        }
                        if focus && cx.active_window() == Some(source) {
                            destination.activate_window();
                        }
                    })?;
                    if let Some(panels) = saved.panels {
                        host.ui.panels = panels;
                    }
                    host.state
                        .rdp_toolbar_position
                        .set(saved.rdp_toolbar_position);
                    host.collapsed_tab_groups =
                        saved.collapsed_ssh_tab_groups.into_iter().collect();
                    host.history.sync_open(tabs.iter().map(|tab| tab.id));
                    host.history.visit(selected.id);
                    host.active = active;
                    host.tabs = std::mem::take(&mut tabs);
                    host.regroup(&ws.pane_profiles, false);
                    ws.detached.insert(host.state.handle.window_id(), host);
                    Ok(())
                });
                if let Err(error) = result {
                    ws.primary.tabs.append(&mut tabs);
                    ws.primary.regroup(&ws.pane_profiles, false);
                    ws.primary
                        .history
                        .sync_open(ws.primary.tabs.iter().map(|tab| tab.id));
                    ws.notices
                        .report(NoticeSource::Workspace, Message::from_error(error));
                }
                ws.restore_next_window(window, cx);
            },
        );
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
        let focused = mapping.get(&tab.focused).copied();
        let zoomed = tab.zoomed && focused.is_some() && layout.is_split();
        Some(Tab {
            id: self.id(),
            title: tab.title,
            pinned: tab.pinned,
            focused: focused.or_else(|| layout.pane_ids().next())?,
            zoomed,
            layout,
        })
    }
}
