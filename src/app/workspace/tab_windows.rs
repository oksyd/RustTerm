//! The workspace owns every live session. A window owns only its tab order and selection.
use super::*;
use crate::app::window_frame::WindowFrame;
use gpui::{AnyWindowHandle, App, WindowId, point, px, size};

pub(super) mod moves;
use moves::{Destination, Dragged};
mod view;
use view::DetachedWindow;
#[cfg(test)]
mod tests;

impl Tab {
    pub(super) fn single(id: usize, pane: usize, title: String) -> Self {
        Self {
            id,
            title,
            pinned: false,
            layout: PaneNode::Leaf(pane),
            focused: pane,
            zoomed: false,
        }
    }

    fn remove_pane(mut self, pane: usize) -> Option<Self> {
        let was_focused = self.focused == pane;
        self.layout = self.layout.remove(pane, &mut self.focused)?;
        self.zoomed &= !was_focused && self.layout.is_split();
        Some(self)
    }
}

pub(super) struct SessionWindow {
    pub(super) tabs: Vec<Tab>,
    pub(super) active: usize,
    pub(super) immersive: bool,
    pub(super) history: tab_history::TabHistory,
    pub(super) collapsed_tab_groups: HashSet<Uuid>,
    pub(super) tab_group_colors: tab_groups::TabGroupColors,
    pub(super) state: WindowState,
    pub(super) dock: utilities::SessionDock,
    pub(super) ui: window_ui::WindowUi,
}

impl SessionWindow {
    pub(super) fn new(
        state: WindowState,
        panels: rustterm::config::WindowPanels,
        cx: &mut Context<Workspace>,
    ) -> Self {
        #[cfg(target_os = "linux")]
        state.keyboard_source.register(state.handle.window_id(), cx);
        Self {
            ui: window_ui::WindowUi::new(state.handle, panels, cx),
            dock: utilities::SessionDock::new(cx),
            state,
            tabs: Vec::new(),
            active: 0,
            immersive: false,
            history: tab_history::TabHistory::default(),
            collapsed_tab_groups: HashSet::new(),
            tab_group_colors: tab_groups::TabGroupColors::default(),
        }
    }

    pub(super) fn selected(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    pub(super) fn contains(&self, pane: usize) -> bool {
        self.tabs.iter().any(|tab| tab.layout.contains(pane))
    }

    pub(super) fn focused(&self) -> usize {
        self.selected().map_or(0, |tab| tab.focused)
    }

    pub(super) fn single_pane(&self, immersive: bool, compact: bool) -> Option<usize> {
        let tab = self.selected()?;
        (immersive || compact || tab.zoomed || !tab.layout.is_split()).then_some(tab.focused)
    }

    pub(super) fn visible_ids(&self) -> impl Iterator<Item = usize> + '_ {
        let single = self.single_pane(self.immersive, self.ui.compact);
        self.selected()
            .into_iter()
            .filter(|_| !self.dock.overlay || self.immersive)
            .flat_map(|tab| tab.layout.pane_ids())
            .filter(move |id| single.is_none_or(|only| *id == only))
    }

    fn remove_panes(&mut self, ids: &[usize], order: rustterm::config::TabSwitchOrder) {
        let previous: Vec<_> = self.tabs.iter().map(|tab| tab.id).collect();
        self.tabs = std::mem::take(&mut self.tabs)
            .into_iter()
            .filter_map(|tab| ids.iter().try_fold(tab, |tab, id| tab.remove_pane(*id)))
            .collect();
        self.restore_selection(order, &previous, self.active);
    }

    fn restore_selection(
        &mut self,
        order: rustterm::config::TabSwitchOrder,
        previous: &[usize],
        active: usize,
    ) {
        let selected =
            self.history
                .after_close(order, previous, active, self.tabs.iter().map(|tab| tab.id));
        self.active = selected
            .and_then(|id| self.tabs.iter().position(|tab| tab.id == id))
            .unwrap_or(0);
        self.ui.split_bounds.clear();
        self.ui.dragging = None;
        if let Some(tab) = self.tabs.get(self.active) {
            self.history.visit(tab.id);
        } else {
            self.dock.close();
            self.immersive = false;
        }
    }
}

fn take_tab(tabs: &mut Vec<Tab>, active: &mut usize, id: usize) -> Option<Tab> {
    let index = tabs.iter().position(|t| t.id == id)?;
    let tab = tabs.remove(index);
    if index < *active {
        *active -= 1;
    }
    *active = (*active).min(tabs.len().saturating_sub(1));
    Some(tab)
}

pub(super) fn insert_tab(tabs: &mut Vec<Tab>, tab: Tab, before: Option<usize>) -> usize {
    let prefix = tabs.iter().take_while(|t| t.pinned).count();
    let index = before
        .and_then(|id| tabs.iter().position(|t| t.id == id))
        .unwrap_or(tabs.len());
    let index = if tab.pinned {
        index.min(prefix)
    } else {
        index.max(prefix)
    };
    tabs.insert(index, tab);
    index
}

// GPUI leases the dispatching window until the event returns.
pub(super) fn with_window<R>(
    handle: AnyWindowHandle,
    current: &mut Window,
    cx: &mut App,
    f: impl FnOnce(&mut Window, &mut App) -> R,
) -> anyhow::Result<R> {
    if current.window_handle() == handle {
        Ok(f(current, cx))
    } else {
        handle.update(cx, |_, window, cx| f(window, cx))
    }
}

impl Workspace {
    /// Resolve the host after awaiting. The original window may have closed meanwhile.
    pub(super) fn update_primary<R>(
        owner: &gpui::WeakEntity<Self>,
        cx: &mut gpui::AsyncApp,
        action: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) -> R,
    ) -> anyhow::Result<R> {
        let host = owner.read_with(cx, |ws, _| ws.primary.state.handle)?;
        Self::update_host(owner, host, cx, action)
    }

    pub(super) fn update_host<R>(
        owner: &gpui::WeakEntity<Self>,
        host: AnyWindowHandle,
        cx: &mut gpui::AsyncApp,
        action: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) -> R,
    ) -> anyhow::Result<R> {
        host.update(cx, |_, window, cx| {
            owner.update(cx, |ws, cx| action(ws, window, cx))
        })?
    }

    /// Keep the native window and all its views in place. Only the responsibility
    /// for the shared application UI moves when its previous host closes.
    pub(super) fn promote_window(
        &mut self,
        window: &mut Window,
        closing: &[usize],
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(host) = self.detached.remove(&window.window_handle().window_id()) else {
            return false;
        };
        self.dismiss_modal(cx);
        self.remember_closed_tabs(self.primary.state.handle.window_id(), closing, cx);
        self.delete_pane_resources(closing, cx);
        self.notices
            .forget_window(self.primary.state.handle.window_id());
        self.primary = host;
        self.sidebar_visible = false;
        self.sidebar_overlay_requested = false;
        self.library_search = sidebar::LibrarySearch::new(window, cx);
        self.clear_connection_filter(cx);
        #[cfg(windows)]
        {
            self.activation = None;
            self.activation = crate::app::window_controls::native_handle(window).and_then(|hwnd| {
                crate::app::instance_activation::Registration::new(hwnd, &self.paths.config)
            });
        }
        self.sync_visibility(cx);
        self.mark_workspace_dirty(cx);
        cx.notify();
        true
    }

    pub(super) fn hosts(&self) -> impl Iterator<Item = &SessionWindow> {
        std::iter::once(&self.primary).chain(self.detached.values())
    }

    pub(super) fn host_by_id(&self, id: WindowId) -> Option<&SessionWindow> {
        if id == self.primary.state.handle.window_id() {
            Some(&self.primary)
        } else {
            self.detached.get(&id)
        }
    }

    pub(super) fn host_by_id_mut(&mut self, id: WindowId) -> Option<&mut SessionWindow> {
        self.host_and_profiles(id).map(|(host, _)| host)
    }

    pub(super) fn host_and_profiles(
        &mut self,
        id: WindowId,
    ) -> Option<(&mut SessionWindow, &targets::PaneProfiles)> {
        let host = if id == self.primary.state.handle.window_id() {
            &mut self.primary
        } else {
            self.detached.get_mut(&id)?
        };
        Some((host, &self.pane_profiles))
    }

    pub(super) fn host(&self, window: &Window) -> &SessionWindow {
        self.detached
            .get(&window.window_handle().window_id())
            .unwrap_or(&self.primary)
    }

    pub(super) fn host_mut(&mut self, window: &Window) -> &mut SessionWindow {
        self.detached
            .get_mut(&window.window_handle().window_id())
            .unwrap_or(&mut self.primary)
    }

    /// The library, picker and recovery use the same order, including split panes.
    pub(super) fn hosted_tabs(&self) -> impl Iterator<Item = (WindowId, &Tab)> {
        self.hosts().flat_map(|host| {
            host.tabs
                .iter()
                .map(|tab| (host.state.handle.window_id(), tab))
        })
    }

    pub(super) fn all_tabs(&self) -> impl Iterator<Item = &Tab> {
        self.hosted_tabs().map(|(_, tab)| tab)
    }

    pub(super) fn open_sessions(&self) -> impl Iterator<Item = (WindowId, usize, &Profile, &Pane)> {
        self.hosted_tabs().flat_map(move |(window, tab)| {
            tab.layout.pane_ids().filter_map(move |id| {
                Some((
                    window,
                    id,
                    self.pane_profiles.get(&id)?,
                    self.panes.get(&id)?,
                ))
            })
        })
    }

    pub(super) fn window_focus(&self, window: &Window) -> usize {
        self.host(window).focused()
    }

    pub(super) fn host_of_tab(&self, id: usize) -> Option<AnyWindowHandle> {
        self.hosts()
            .find(|host| host.tabs.iter().any(|tab| tab.id == id))
            .map(|host| host.state.handle)
    }

    pub(super) fn tab_host_for_pane(&self, pane: usize) -> Option<WindowId> {
        self.detached
            .iter()
            .find(|(_, host)| host.contains(pane))
            .map(|(id, _)| *id)
    }

    pub(super) fn workspace_handle(&self, id: WindowId) -> Option<AnyWindowHandle> {
        self.host_by_id(id).map(|host| host.state.handle)
    }

    pub(super) fn pane_window(&self, id: usize) -> Option<AnyWindowHandle> {
        if let Some(host) = self.tab_host_for_pane(id) {
            return self.detached.get(&host).map(|host| host.state.handle);
        }
        self.panes
            .contains_key(&id)
            .then_some(self.primary.state.handle)
    }

    pub(super) fn in_pane_window(
        &mut self,
        pane: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let Some(target) = self.pane_window(pane) else {
            return;
        };
        self.in_workspace_window(target, window, cx, move |ws, window, cx| {
            if ws.pane_window(pane) == Some(target)
                && !ws.ui_for(window).blocks_session_change()
                && ws.active_authentication(window, cx).is_none()
                && !ws.host_state(window).prompts.is_busy()
            {
                action(ws, window, cx);
            }
        });
    }

    pub(super) fn in_workspace_window(
        &mut self,
        target: AnyWindowHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.lock_screen.locked || self.closing {
            return;
        }
        if target == window.window_handle() {
            action(self, window, cx);
            return;
        }
        let owner = cx.weak_entity();
        let epoch = self.primary.state.prompts.lock_epoch();
        cx.defer(move |cx| {
            let _ = target.update(cx, |_, window, cx| {
                let _ = owner.update(cx, |ws, cx| {
                    if ws.lock_screen.locked
                        || ws.closing
                        || ws.primary.state.prompts.lock_epoch() != epoch
                    {
                        return;
                    }
                    window.activate_window();
                    action(ws, window, cx);
                });
            });
        });
    }

    pub(super) fn tab_is_active(&self, id: usize) -> bool {
        self.hosts()
            .any(|host| host.selected().is_some_and(|tab| tab.id == id))
    }

    pub(super) fn select_hosted_tab(
        &mut self,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.lock_screen.locked {
            return;
        }
        if let Some(index) = self.host(window).tabs.iter().position(|tab| tab.id == id) {
            self.set_active(index, window, cx);
        }
    }

    pub(super) fn window_tabs(&self, id: WindowId) -> (&[Tab], usize) {
        self.host_by_id(id)
            .map_or((&[], 0), |host| (&host.tabs, host.active))
    }

    pub(super) fn window_tabs_mut(&mut self, id: WindowId) -> Option<(&mut Vec<Tab>, &mut usize)> {
        self.host_by_id_mut(id)
            .map(|host| (&mut host.tabs, &mut host.active))
    }

    fn transfer_panes(
        &mut self,
        ids: impl Iterator<Item = usize>,
        from: &mut Window,
        to: &mut Window,
        state: &WindowState,
        cx: &mut App,
    ) {
        self.remember_pane_input(from, cx);
        for id in ids {
            if let Some(pane) = self.panes.get(&id) {
                pane.leave_window(from, cx);
            }
            self.rehost_pane(id, state, to, cx);
        }
    }

    fn rehost_layout(
        &mut self,
        layout: &PaneNode,
        source: AnyWindowHandle,
        destination: AnyWindowHandle,
        state: &WindowState,
        current: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        // Hold both windows before releasing resources. Failure to acquire either
        // leaves the original presentation, focus and order intact.
        let mut transfer = |from: &mut Window, to: &mut Window, cx: &mut App| {
            self.transfer_panes(layout.pane_ids(), from, to, state, cx);
        };
        if current.window_handle() == destination {
            source.update(cx, |_, from, cx| transfer(from, current, cx))
        } else {
            destination.update(cx, |_, to, cx| {
                with_window(source, current, cx, |from, cx| transfer(from, to, cx))
            })?
        }
    }

    fn open_tab_window(
        &mut self,
        source: &Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<WindowId> {
        let cursor = source.bounds().origin + source.mouse_position();
        let display = cx
            .displays()
            .into_iter()
            .find(|display| display.bounds().contains(&cursor))
            .or_else(|| source.display(cx));
        let (width, height) = (source.viewport_size().width, source.viewport_size().height);
        let mut bounds = gpui::Bounds::new(cursor - point(px(72.), px(20.)), size(width, height));
        if let Some(display) = &display {
            let screen = display.bounds();
            bounds.size.width = bounds.size.width.min(screen.size.width);
            bounds.size.height = bounds.size.height.min(screen.size.height);
            bounds.origin.x = bounds.origin.x.clamp(
                screen.left(),
                (screen.right() - bounds.size.width).max(screen.left()),
            );
            bounds.origin.y = bounds.origin.y.clamp(
                screen.top(),
                (screen.bottom() - bounds.size.height).max(screen.top()),
            );
        }
        let mut options = crate::app::workspace_window_options(bounds);
        options.display_id = display.as_ref().map(|display| display.id());
        let host = self.create_tab_window(options, None, cx)?;
        let id = host.state.handle.window_id();
        self.detached.insert(id, host);
        Ok(id)
    }

    fn create_tab_window(
        &self,
        options: gpui::WindowOptions,
        previous: Option<&rustterm::config::WindowPlacement>,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<SessionWindow> {
        #[cfg(target_os = "linux")]
        let mut options = options;
        #[cfg(target_os = "linux")]
        if cx.compositor_name() == "X11" {
            // Its final instance includes the WindowId, assigned during open_window.
            // Keep it distinguishable from the primary even during the first map.
            options.app_id = Some("io.rustterm.RustTerm.tab".into());
        }
        let owner = cx.entity();
        let state = self.primary.state.clone();
        let handle = cx.open_window(options, |window, cx| {
            cx.new(|cx| DetachedWindow::new(owner, window, cx))
        })?;
        let (state, placement) = handle.update(cx, |root, window, cx| {
            let state = state.for_window(window);
            root.attach(&state, window, cx);
            (
                state,
                crate::app::window_placement::capture(window, previous, cx),
            )
        })?;
        let mut host = SessionWindow::new(state, self.primary.ui.panels, cx);
        host.ui.placement = placement;
        Ok(host)
    }

    pub(super) fn restore_tab_window(
        &mut self,
        tabs: &mut Vec<Tab>,
        active: usize,
        saved: rustterm::config::SavedWindow,
        preferred: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let Some(selected) = tabs.get(active) else {
            return Ok(());
        };
        let placement = saved.placement;
        let mut options =
            crate::app::window_placement::options(window.bounds(), placement.as_ref(), cx);
        let focus = preferred && cx.active_window() == Some(window.window_handle());
        options.focus = focus;
        let mut host = self.create_tab_window(options, placement.as_ref(), cx)?;
        host.state.handle.update(cx, |_, destination, cx| {
            #[cfg(windows)]
            if let Some(placement) = placement {
                crate::app::window_placement::restore(placement, destination, cx);
            }
            if let Some(pane) = self.panes.get(&selected.focused) {
                pane.focus_handle(cx).focus(destination);
            }
            if focus && cx.active_window() == Some(window.window_handle()) {
                destination.activate_window();
            }
        })?;
        if let Some(panels) = saved.panels {
            host.ui.panels = panels;
        }
        host.state
            .rdp_toolbar_position
            .set(saved.rdp_toolbar_position);
        host.collapsed_tab_groups = saved.collapsed_ssh_tab_groups.into_iter().collect();
        host.history.sync_open(tabs.iter().map(|tab| tab.id));
        host.history.visit(selected.id);
        host.active = active;
        host.tabs = std::mem::take(tabs);
        host.regroup(&self.pane_profiles, false);
        self.detached.insert(host.state.handle.window_id(), host);
        Ok(())
    }

    pub(super) fn move_dragged_tab(
        &mut self,
        id: usize,
        target: Option<WindowId>,
        before: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_content(
            Dragged::Tab(id),
            target,
            Destination::Strip(before),
            window,
            cx,
        );
    }

    pub(super) fn move_content(
        &mut self,
        drag: Dragged,
        target: Option<WindowId>,
        placement: Destination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut plan) = self.plan_move(drag, target, placement, cx) else {
            return;
        };
        let Some(source) = self.host_of_tab(drag.tab()) else {
            return;
        };
        let new_layout = plan.split.is_some() || matches!(drag, Dragged::Pane { .. });
        if new_layout {
            self.release_rdp_control(cx);
            // Reserve the one new divider or tab identity in the validated plan.
            self.id();
        }
        let before = match placement {
            Destination::Strip(before) => before,
            Destination::Edge { .. } => None,
        };
        let destination = match target {
            Some(id) => id,
            None => match self.open_tab_window(window, cx) {
                Ok(id) => id,
                Err(error) => {
                    self.notices.report_in(
                        window,
                        NoticeSource::Workspace,
                        Message::from_error(error),
                    );
                    cx.notify();
                    return;
                }
            },
        };
        let main = self.primary.state.handle.window_id();
        let Some(target_host) = self.host_by_id(destination) else {
            return;
        };
        let target_state = target_host.state.clone();
        let target_handle = target_state.handle;
        let source_id = source.window_id();
        if source_id != destination
            && let Err(error) = self.rehost_layout(
                &plan.incoming.layout,
                source,
                target_handle,
                &target_state,
                window,
                cx,
            )
        {
            self.remove_empty_host(destination, window, cx);
            self.notices
                .report_in(window, NoticeSource::Workspace, Message::from_error(error));
            cx.notify();
            return;
        }
        let order = self.config.settings.tab_switch_order;
        let Some((origin, profiles)) = self.host_and_profiles(source_id) else {
            return;
        };
        let old_index = origin.active;
        let old_active = origin.selected().map(|tab| tab.id);
        let previous = (source_id != destination)
            .then(|| origin.tabs.iter().map(|t| t.id).collect::<Vec<_>>());
        plan.remove_source(&mut origin.tabs, &mut origin.active, drag.tab());
        if let Some(previous) = previous {
            origin.restore_selection(order, &previous, old_index);
            origin.regroup(profiles, false);
        }
        let Some((target, profiles)) = self.host_and_profiles(destination) else {
            return;
        };
        let id = plan.install(&mut target.tabs, &mut target.active, before);
        let select = source_id != destination || new_layout;
        target
            .history
            .sync_open(target.tabs.iter().map(|tab| tab.id));
        if select {
            target.history.visit(id);
            target.ui.split_bounds.clear();
            target.ui.dragging = None;
        } else if let Some(index) =
            old_active.and_then(|id| target.tabs.iter().position(|t| t.id == id))
        {
            target.active = index;
        }
        target.regroup(profiles, select);
        if main == source_id || main == destination {
            let _ = with_window(self.primary.state.handle, window, cx, |w, _| {
                self.sync_session_title(w);
            });
        }
        if source_id != destination {
            if source_id == main
                || self
                    .host_by_id(source_id)
                    .is_some_and(|host| host.selected().is_some())
            {
                let _ = with_window(source, window, cx, |w, cx| self.activate_pane(w, cx));
            }
            self.remove_empty_host(source_id, window, cx);
        }
        if select {
            let _ = with_window(target_handle, window, cx, |w, cx| {
                w.activate_window();
                self.activate_pane(w, cx);
            });
        }
        self.ui_for_mut(window).menu.open = None;
        self.sync_visibility(cx);
        self.mark_workspace_dirty(cx);
        cx.notify();
    }

    fn remove_empty_host(&mut self, id: WindowId, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .detached
            .get(&id)
            .is_some_and(|host| host.tabs.is_empty())
            && let Some(host) = self.detached.remove(&id)
        {
            if let Some(Modal::Auth {
                reconnect: Some(retry),
                ..
            }) = host.ui.dialog.modal
            {
                self.reset_reconnect(retry.pane());
            }
            self.notices.forget_window(id);
            let _ = with_window(host.state.handle, window, cx, |w, _| w.remove_window());
        }
    }

    pub(super) fn confirm_hosted_close(
        &mut self,
        ids: Vec<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.lock_screen.locked
            && ids
                .iter()
                .all(|&id| self.pane_window(id) == Some(window.window_handle()))
        {
            self.confirm_close(ids, window, cx);
        }
    }

    pub(super) fn remove_hosted_panes(
        &mut self,
        ids: &[usize],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host_id = window.window_handle().window_id();
        if !ids
            .iter()
            .all(|&id| self.pane_window(id) == Some(window.window_handle()))
        {
            return;
        }
        let order = self.config.settings.tab_switch_order;
        self.remember_closed_tabs(host_id, ids, cx);
        let Some((host, profiles)) = self.host_and_profiles(host_id) else {
            return;
        };
        // A background close can change the selected tab's index without changing
        // its pane. Only a replacement pane should take focus from the current input.
        let previous = host.focused();
        host.remove_panes(ids, order);
        let changed = host.focused() != previous;
        host.regroup(profiles, changed);
        let empty = host.tabs.is_empty();
        self.delete_pane_resources(ids, cx);
        if empty && window.window_handle() != self.primary.state.handle {
            self.remove_empty_host(host_id, window, cx);
            self.sync_visibility(cx);
        } else {
            self.sync_tab_selection(changed, window, cx);
        }
        self.mark_workspace_dirty(cx);
        cx.notify();
    }
}
