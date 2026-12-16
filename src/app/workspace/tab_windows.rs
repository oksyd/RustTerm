//! The workspace owns every live session. A window owns only its tab order and selection.
use super::*;
use crate::app::window_frame::WindowFrame;
use gpui::{AnyWindowHandle, App, WindowHandle, WindowId, point, px, size};

pub(super) mod moves;
use moves::{Destination, Dragged};
mod view;
use view::DetachedWindow;
#[cfg(test)]
mod tests;

pub(super) struct DetachedTabs {
    pub(super) tabs: Vec<Tab>,
    pub(super) active: usize,
    pub(super) handle: WindowHandle<DetachedWindow>,
    pub(super) zoomed: Option<usize>,
    pub(super) immersive: bool,
    pub(super) history: tab_history::TabHistory,
    pub(super) state: WindowState,
    pub(super) dock: utilities::SessionDock,
    pub(super) ui: window_ui::WindowUi,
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
        let host = owner.read_with(cx, |ws, _| ws.main_window)?;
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
        self.delete_pane_resources(closing, cx);
        self.main_window = host.handle.into();
        self.window_state = host.state;
        self.tabs = host.tabs;
        self.active = host.active;
        self.focused = self.tabs.get(self.active).map_or(0, |tab| tab.focused);
        self.zoomed = host.zoomed;
        self.immersive_rdp = host.immersive.then_some(self.focused);
        self.tab_history = host.history;
        self.dock = host.dock;
        self.main_ui = host.ui;
        self.sidebar_visible = false;
        self.sidebar_overlay_requested = false;
        self.library_search = sidebar::LibrarySearch::new(window, cx);
        self.session_filter.update(cx, |input, cx| input.clear(cx));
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

    /// The library, picker and recovery use the same order, including split panes.
    pub(super) fn hosted_tabs(&self) -> impl Iterator<Item = (WindowId, &Tab)> {
        self.tabs
            .iter()
            .map(|tab| (self.main_window.window_id(), tab))
            .chain(
                self.detached
                    .iter()
                    .flat_map(|(&id, host)| host.tabs.iter().map(move |tab| (id, tab))),
            )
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
        if window.window_handle() == self.main_window {
            self.focused
        } else {
            self.detached_active_pane(window.window_handle().window_id())
                .unwrap_or_default()
        }
    }

    pub(super) fn window_selection(&self, window: &Window) -> (Option<&Tab>, Option<usize>) {
        if window.window_handle() == self.main_window {
            return (self.tabs.get(self.active), self.zoomed);
        }
        self.detached
            .get(&window.window_handle().window_id())
            .map_or((None, None), |host| {
                (host.tabs.get(host.active), host.zoomed)
            })
    }

    pub(super) fn host_of_tab(&self, id: usize) -> Option<AnyWindowHandle> {
        if self.tabs.iter().any(|tab| tab.id == id) {
            return Some(self.main_window);
        }
        self.detached
            .values()
            .find(|host| host.tabs.iter().any(|tab| tab.id == id))
            .map(|host| host.handle.into())
    }

    pub(super) fn tab_host_for_pane(&self, pane: usize) -> Option<WindowId> {
        self.detached
            .iter()
            .find(|(_, host)| host.tabs.iter().any(|tab| tab.layout.contains(pane)))
            .map(|(id, _)| *id)
    }

    pub(super) fn workspace_handle(&self, id: WindowId) -> Option<AnyWindowHandle> {
        if self.main_window.window_id() == id {
            Some(self.main_window)
        } else {
            self.detached.get(&id).map(|host| host.handle.into())
        }
    }

    pub(super) fn pane_window(&self, id: usize) -> Option<AnyWindowHandle> {
        if let Some(host) = self.tab_host_for_pane(id) {
            return self.detached.get(&host).map(|host| host.handle.into());
        }
        self.panes.contains_key(&id).then_some(self.main_window)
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
                && !ws.window_state.prompts.is_busy()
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
        let epoch = self.window_state.prompts.lock_epoch();
        cx.defer(move |cx| {
            let _ = target.update(cx, |_, window, cx| {
                let _ = owner.update(cx, |ws, cx| {
                    if ws.lock_screen.locked
                        || ws.closing
                        || ws.window_state.prompts.lock_epoch() != epoch
                    {
                        return;
                    }
                    window.activate_window();
                    action(ws, window, cx);
                });
            });
        });
    }

    pub(super) fn detached_active_pane(&self, window: WindowId) -> Option<usize> {
        let host = self.detached.get(&window)?;
        host.tabs.get(host.active).map(|tab| tab.focused)
    }

    pub(super) fn tab_is_active(&self, id: usize) -> bool {
        self.tabs.get(self.active).is_some_and(|t| t.id == id)
            || self
                .detached
                .values()
                .any(|host| host.tabs.get(host.active).is_some_and(|t| t.id == id))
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
        let host = window.window_handle().window_id();
        let Some(index) = self.window_tabs(host).0.iter().position(|tab| tab.id == id) else {
            return;
        };
        if let Some(host) = self.detached.get_mut(&host) {
            host.history.visit(id);
        } else {
            self.tab_history.visit(id);
        }
        self.show_hosted_tab(index, window, cx);
    }

    pub(super) fn show_hosted_tab(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(host) = self.detached.get_mut(&window.window_handle().window_id()) {
            let Some(tab) = host.tabs.get(index) else {
                return;
            };
            if host.active != index {
                host.zoomed = None;
            }
            host.active = index;
            let focused = tab.focused;
            self.activate_pane(window, cx);
            self.acknowledge_command(focused);
            self.sync_visibility(cx);
            cx.notify();
        } else {
            self.show_tab(index, window, cx);
        }
    }

    pub(super) fn focus_detached_pane(
        &mut self,
        pane: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(id) = self.tab_host_for_pane(pane) else {
            return false;
        };
        if self.lock_screen.locked || self.ui_for_id(id).blocks_session_change() {
            return true;
        }
        let Some(host) = self.detached.get_mut(&id) else {
            return false;
        };
        let Some(index) = host.tabs.iter().position(|tab| tab.layout.contains(pane)) else {
            return false;
        };
        let changed = host.active != index || host.tabs[index].focused != pane;
        if host.active != index {
            host.zoomed = None;
        }
        if host.zoomed.is_some() {
            host.zoomed = Some(pane);
        }
        host.active = index;
        host.tabs[index].focused = pane;
        host.history.visit(host.tabs[index].id);
        self.in_pane_window(pane, window, cx, move |ws, window, cx| {
            if ws.detached_active_pane(id) == Some(pane)
                && let Some(view) = ws.panes.get(&pane)
                && !view.focus_handle(cx).contains_focused(window, cx)
            {
                ws.activate_pane(window, cx);
            }
        });
        let acknowledged = self.acknowledge_command(pane);
        if changed {
            self.sync_visibility(cx);
        }
        if changed || acknowledged {
            cx.notify();
        }
        true
    }

    pub(super) fn window_tabs(&self, id: WindowId) -> (&[Tab], usize) {
        if id == self.main_window.window_id() {
            (&self.tabs, self.active)
        } else {
            self.detached
                .get(&id)
                .map_or((&[], 0), |host| (&host.tabs, host.active))
        }
    }

    pub(super) fn window_tabs_mut(&mut self, id: WindowId) -> Option<(&mut Vec<Tab>, &mut usize)> {
        if id == self.main_window.window_id() {
            return Some((&mut self.tabs, &mut self.active));
        }
        self.detached
            .get_mut(&id)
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
        let id = host.handle.window_id();
        self.detached.insert(id, host);
        Ok(id)
    }

    fn create_tab_window(
        &self,
        options: gpui::WindowOptions,
        previous: Option<&rustterm::config::WindowPlacement>,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<DetachedTabs> {
        #[cfg(target_os = "linux")]
        let mut options = options;
        #[cfg(target_os = "linux")]
        if cx.compositor_name() == "X11" {
            // Its final instance includes the WindowId, assigned during open_window.
            // Keep it distinguishable from the primary even during the first map.
            options.app_id = Some("io.rustterm.RustTerm.tab".into());
        }
        let owner = cx.entity();
        let state = self.window_state.clone();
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
        let mut ui = window_ui::WindowUi::new(handle.into(), self.main_ui.panels, cx);
        ui.placement = placement;
        Ok(DetachedTabs {
            tabs: Vec::new(),
            active: 0,
            handle,
            state,
            history: Default::default(),
            dock: utilities::SessionDock::new(cx),
            ui,
            zoomed: None,
            immersive: false,
        })
    }

    pub(super) fn restore_tab_window(
        &mut self,
        tabs: &mut Vec<Tab>,
        active: usize,
        placement: Option<rustterm::config::WindowPlacement>,
        panels: Option<rustterm::config::WindowPanels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let Some(selected) = tabs.get(active) else {
            return Ok(());
        };
        let mut options =
            crate::app::window_placement::options(window.bounds(), placement.as_ref(), cx);
        options.focus = false;
        let mut host = self.create_tab_window(options, placement.as_ref(), cx)?;
        host.handle.update(cx, |_, destination, cx| {
            #[cfg(windows)]
            if let Some(placement) = placement {
                crate::app::window_placement::restore(placement, destination, cx);
            }
            if let Some(pane) = self.panes.get(&selected.focused) {
                pane.focus_handle(cx).focus(destination);
            }
        })?;
        if let Some(panels) = panels {
            host.ui.panels = panels;
        }
        host.history.sync_open(tabs.iter().map(|tab| tab.id));
        host.history.visit(selected.id);
        host.active = active;
        host.tabs = std::mem::take(tabs);
        self.detached.insert(host.handle.window_id(), host);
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
        let Some(plan) = self.plan_move(drag, target, placement, cx) else {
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
                    self.notices
                        .report(NoticeSource::Workspace, Message::from_error(error));
                    cx.notify();
                    return;
                }
            },
        };
        let main = self.main_window.window_id();
        let (target_handle, target_state) = if destination == main {
            (self.main_window, self.window_state.clone())
        } else if let Some(host) = self.detached.get(&destination) {
            (host.handle.into(), host.state.clone())
        } else {
            return;
        };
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
                .report(NoticeSource::Workspace, Message::from_error(error));
            cx.notify();
            return;
        }
        let Some((tabs, active)) = self.window_tabs_mut(source_id) else {
            return;
        };
        let old_active = tabs.get(*active).map(|t| t.id);
        plan.remove_source(tabs, active, drag.tab());
        let Some((tabs, active)) = self.window_tabs_mut(destination) else {
            return;
        };
        let id = plan.install(tabs, active, before);
        let select = source_id != destination || new_layout;
        if !select
            && let Some(index) = old_active.and_then(|id| tabs.iter().position(|t| t.id == id))
        {
            *active = index;
        }
        for host_id in
            std::iter::once(source_id).chain((destination != source_id).then_some(destination))
        {
            if let Some(host) = self.detached.get_mut(&host_id) {
                host.history.sync_open(host.tabs.iter().map(|tab| tab.id));
                if select {
                    host.zoomed = None;
                    if let Some(tab) = host.tabs.get(host.active) {
                        host.history.visit(tab.id);
                    }
                }
            }
        }
        if main == source_id || main == destination {
            self.focused = self
                .tabs
                .get(self.active)
                .map(|tab| tab.focused)
                .unwrap_or(0);
            if select {
                self.immersive_rdp = None;
                self.zoomed = None;
            }
            self.regroup_tabs();
            if main == destination && select {
                self.expand_active_tab_group();
                self.tab_history.visit(id);
            }
            self.tab_history
                .sync_open(self.tabs.iter().map(|tab| tab.id));
            if self.tabs.is_empty() {
                self.dock.close();
            }
            let title = self
                .tabs
                .get(self.active)
                .map(|t| self.workspace_tab_title(t));
            let _ = with_window(self.main_window, window, cx, |w, _| {
                w.set_window_title(&title.map_or_else(
                    || "RustTerm".to_owned(),
                    |name| format!("{name} — RustTerm"),
                ));
            });
        }
        if source_id != destination {
            let next_pane = if source_id == main {
                self.tabs.get(self.active).map(|t| t.focused)
            } else {
                self.detached_active_pane(source_id)
            };
            if source_id == main || next_pane.is_some() {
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
            let _ = with_window(host.handle.into(), window, cx, |w, _| w.remove_window());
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
        let Some(host) = self.detached.get_mut(&host_id) else {
            self.remove_panes(ids, window, cx);
            return;
        };
        let active = host.tabs.get(host.active).map(|t| t.id);
        host.tabs.retain_mut(|tab| {
            let mut node = Some(tab.layout.clone());
            for id in ids {
                node = node.and_then(|n| n.remove(*id));
            }
            let Some(node) = node else { return false };
            tab.layout = node;
            if ids.contains(&tab.focused)
                && let Some(next) = tab.layout.leaves().first()
            {
                tab.focused = *next;
            }
            true
        });
        host.active = active
            .and_then(|id| host.tabs.iter().position(|t| t.id == id))
            .unwrap_or(host.active.min(host.tabs.len().saturating_sub(1)));
        host.history.sync_open(host.tabs.iter().map(|tab| tab.id));
        if host.zoomed.is_some_and(|id| ids.contains(&id)) {
            host.zoomed = None;
        }
        if !host.tabs.is_empty() {
            self.activate_pane(window, cx);
        }
        self.delete_pane_resources(ids, cx);
        self.remove_empty_host(host_id, window, cx);
        self.sync_visibility(cx);
        self.mark_workspace_dirty(cx);
        cx.notify();
    }
}
