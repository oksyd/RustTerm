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

/// Shared, read-only session data available while updating one window.
pub(super) struct Sessions<'a> {
    pub(super) profiles: &'a targets::PaneProfiles,
    pub(super) names: &'a session_names::SessionNames,
    pub(super) recovery: &'a recovery::Recovery,
}

/// A drag belongs to its source window. Startup belongs to the workspace,
/// whose primary window can change while the native window is opening.
pub(super) enum WindowRequest {
    Detach(AnyWindowHandle),
    Restore(Option<rustterm::config::WindowPlacement>),
}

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

    fn remove_pane(mut self, pane: usize, profiles: &targets::PaneProfiles) -> Option<Self> {
        if !self.layout.contains(pane) {
            return Some(self);
        }
        let was_focused = self.focused == pane;
        self.layout = self.layout.remove(pane, &mut self.focused)?;
        self.zoomed &= !was_focused && self.layout.is_split();
        // Only a title inherited from the removed pane follows the new focus.
        if profiles.get(&pane).is_some_and(|p| self.title == p.name)
            && let Some(next) = profiles.get(&self.focused)
        {
            self.title.clone_from(&next.name);
        }
        Some(self)
    }
}

pub(super) struct SessionWindow {
    pub(super) tabs: Vec<Tab>,
    // Rebuilt when tabs or their SSH associations change, never on selection.
    pub(super) tab_groups: Vec<tab_groups::TabGroup>,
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
        Self {
            ui: window_ui::WindowUi::new(state.handle, panels, cx),
            dock: utilities::SessionDock::new(cx),
            state,
            tabs: Vec::new(),
            tab_groups: Vec::new(),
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

    fn regroup_after_removal(
        &mut self,
        profiles: &targets::PaneProfiles,
        previous_focus: usize,
    ) -> bool {
        // Removing a background tab can change the index without changing the pane.
        let changed = self.focused() != previous_focus;
        self.regroup(profiles, changed);
        changed
    }

    fn remove_panes(
        &mut self,
        ids: &[usize],
        order: rustterm::config::TabSwitchOrder,
        profiles: &targets::PaneProfiles,
    ) {
        let previous: Vec<_> = self.tabs.iter().map(|tab| tab.id).collect();
        self.tabs = std::mem::take(&mut self.tabs)
            .into_iter()
            .filter_map(|tab| {
                ids.iter()
                    .try_fold(tab, |tab, id| tab.remove_pane(*id, profiles))
            })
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

fn insert_tab(tabs: &mut Vec<Tab>, tab: Tab, before: Option<usize>) -> usize {
    let index = before
        .and_then(|id| tabs.iter().position(|t| t.id == id))
        .unwrap_or(tabs.len());
    insert_at(tabs, tab, index)
}

fn insert_at(tabs: &mut Vec<Tab>, tab: Tab, index: usize) -> usize {
    let prefix = tabs.iter().take_while(|t| t.pinned).count();
    let index = tab_insertion_index(index.min(tabs.len()), prefix, tab.pinned);
    tabs.insert(index, tab);
    index
}

pub(super) fn tab_insertion_index(index: usize, pin_count: usize, pinned: bool) -> usize {
    if pinned {
        index.min(pin_count)
    } else {
        index.max(pin_count)
    }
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
        self.host_and_sessions(id).map(|(host, ..)| host)
    }

    pub(super) fn host_and_sessions(
        &mut self,
        id: WindowId,
    ) -> Option<(&mut SessionWindow, Sessions<'_>)> {
        let host = if id == self.primary.state.handle.window_id() {
            &mut self.primary
        } else {
            self.detached.get_mut(&id)?
        };
        Some((
            host,
            Sessions {
                profiles: &self.pane_profiles,
                names: &self.session_names,
                recovery: &self.recovery,
            },
        ))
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

    fn should_focus_replacement(&self, window: &Window, cx: &App) -> bool {
        // Closing or detaching a tab can reveal a shell while the user is filtering connections.
        !self.sidebar_focus.contains_focused(window, cx)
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

    pub(super) fn insert_hosted_tab(&mut self, tab: Tab, position: usize, window: &Window) {
        let Some((host, sessions)) = self.host_and_sessions(window.window_handle().window_id())
        else {
            return;
        };
        let index = insert_at(&mut host.tabs, tab, position);
        // The old pane still owns keyboard input until activation completes.
        if index <= host.active && host.tabs.len() > 1 {
            host.active += 1;
        }
        host.regroup(sessions.profiles, false);
    }

    pub(super) fn select_hosted_tab(
        &mut self,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.host(window).tabs.iter().find(|tab| tab.id == id) {
            let pane = tab.focused;
            self.dismiss_menu(window, cx);
            self.focus_pane(pane, window, cx);
        }
    }

    pub(super) fn window_tabs(&self, id: WindowId) -> (&[Tab], usize) {
        self.host_by_id(id)
            .map_or((&[], 0), |host| (&host.tabs, host.active))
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

    fn detached_window_options(source: &Window, cx: &App) -> gpui::WindowOptions {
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
        options
    }

    pub(super) fn open_tab_window(
        &self,
        request: WindowRequest,
        options: gpui::WindowOptions,
        cx: &mut Context<Self>,
        finish: impl FnOnce(&mut Self, anyhow::Result<SessionWindow>, &mut Window, &mut Context<Self>)
        + 'static,
    ) {
        let owner = cx.entity();
        let opening = cx.open_window(options, move |window, cx| {
            cx.new(|cx| DetachedWindow::new(owner, window, cx))
        });
        cx.spawn(async move |owner, cx| {
            let opened = opening.await;
            let handle = opened.as_ref().ok().copied();
            let install = |ws: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                if ws.closing {
                    return false;
                }
                let previous = match &request {
                    WindowRequest::Detach(_) => None,
                    WindowRequest::Restore(placement) => placement.as_ref(),
                };
                let host = opened.and_then(|handle| ws.attach_tab_window(handle, previous, cx));
                finish(ws, host, window, cx);
                true
            };
            let installed = match request {
                WindowRequest::Detach(source) => Self::update_host(&owner, source, cx, install),
                WindowRequest::Restore(_) => Self::update_primary(&owner, cx, install),
            };
            if !matches!(installed, Ok(true))
                && let Some(handle) = handle
            {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
        })
        .detach();
    }

    fn attach_tab_window(
        &self,
        handle: gpui::WindowHandle<DetachedWindow>,
        previous: Option<&rustterm::config::WindowPlacement>,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<SessionWindow> {
        let (state, placement) = handle.update(cx, |root, window, cx| {
            let state = self.primary.state.for_window(window);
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
        // Moving the last tab destroys a detached window and its local editor.
        if matches!(drag, Dragged::Tab(_))
            && target != Some(source.window_id())
            && let Some(host) = self.detached.get(&source.window_id())
            && host.tabs.len() == 1
            && let Some(panel) = host.dock.edited_ports(cx)
        {
            panel.update(cx, |panel, cx| panel.explain_blocked_move(cx));
            self.in_workspace_window(source, window, cx, Self::open_all_ports);
            return;
        }
        let Some(destination) = target else {
            let options = Self::detached_window_options(window, cx);
            self.open_tab_window(
                WindowRequest::Detach(source),
                options,
                cx,
                move |ws, result, window, cx| {
                    match result {
                        Ok(host) => {
                            let id = host.state.handle.window_id();
                            ws.detached.insert(id, host);
                            // Re-plan after the await. The tab or its split may have moved or closed.
                            if ws.host_of_tab(drag.tab()) == Some(source) {
                                ws.move_content(drag, Some(id), placement, window, cx);
                            }
                            ws.remove_empty_host(id, window, cx);
                        }
                        Err(error) => {
                            ws.notices.report_in(
                                window,
                                NoticeSource::Workspace,
                                Message::from_error(error),
                            );
                            cx.notify();
                        }
                    }
                },
            );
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
        let Some((origin, sessions)) = self.host_and_sessions(source_id) else {
            return;
        };
        let old_index = origin.active;
        let old_active = origin.selected().map(|tab| tab.id);
        let old_focus = origin.focused();
        let previous = (source_id != destination)
            .then(|| origin.tabs.iter().map(|t| t.id).collect::<Vec<_>>());
        plan.remove_source(&mut origin.tabs, &mut origin.active, drag.tab());
        let activate_source = if let Some(previous) = previous {
            origin.restore_selection(order, &previous, old_index);
            origin.regroup_after_removal(sessions.profiles, old_focus)
                && (source_id == main || origin.selected().is_some())
        } else {
            false
        };
        let Some((target, sessions)) = self.host_and_sessions(destination) else {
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
        target.regroup(sessions.profiles, select);
        if main == source_id || main == destination {
            let _ = with_window(self.primary.state.handle, window, cx, |w, _| {
                self.sync_session_title(w);
            });
        }
        if source_id != destination {
            if activate_source {
                let _ = with_window(source, window, cx, |w, cx| {
                    if self.should_focus_replacement(w, cx) {
                        self.activate_pane(w, cx);
                    }
                });
            }
            self.remove_empty_host(source_id, window, cx);
        }
        if select {
            let _ = with_window(target_handle, window, cx, |w, cx| {
                w.activate_window();
                self.leave_library(w, cx);
            });
        }
        self.ui_for_mut(window).menu.close();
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
            && !self.input_composing(window, cx)
            && ids.iter().all(|&id| {
                self.pane_window(id) == Some(window.window_handle())
                    && self
                        .panes
                        .get(&id)
                        .is_some_and(|pane| !pane.input_composing(cx))
            })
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
        let Some((host, sessions)) = self.host_and_sessions(host_id) else {
            return;
        };
        let previous = host.focused();
        host.remove_panes(ids, order, sessions.profiles);
        let changed = host.regroup_after_removal(sessions.profiles, previous);
        let empty = host.tabs.is_empty();
        self.delete_pane_resources(ids, cx);
        if empty && window.window_handle() != self.primary.state.handle {
            self.remove_empty_host(host_id, window, cx);
            self.sync_visibility(cx);
        } else {
            let activate = changed && self.should_focus_replacement(window, cx);
            self.sync_tab_selection(activate, window, cx);
        }
        self.mark_workspace_dirty(cx);
        cx.notify();
    }
}
