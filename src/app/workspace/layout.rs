use super::{HashSet, Modal, Workspace, recovery::RecoveryOverlay, tab_windows::SessionWindow};
use crate::app::layout::{Axis, DockPanel, PaneNode, WorkspaceLayout};
use crate::app::pane::{LayoutActions, Pane, PaneCommand};
use crate::app::ui;
use crate::app::window_frame::WindowFrame;
use gpui::Focusable;
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, CursorStyle, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Window, canvas, div, px, relative, rgb,
};
use rustterm::config::{Profile, WindowPanels};
use rustterm::i18n::messages as key;

/// One fitted tree supplies both the session surface and its split commands.
pub(super) struct SplitLayout {
    pub(super) tree: PaneNode,
    area: (f32, f32),
    full: bool,
}

// Only the rendered copy changes during a drag. Autosave sees the last committed layout.
#[derive(Clone, Copy)]
pub(super) enum DividerDrag {
    Split {
        id: usize,
        offset: f32,
        start: f32,
        preview: Option<(f32, f32)>,
    },
    Panel {
        panel: DockPanel,
        start_x: gpui::Pixels,
        start_width: f32,
        preview: Option<f32>,
    },
}

impl DividerDrag {
    fn apply_split(self, tree: &mut PaneNode, minimum: &impl Fn(usize) -> (f32, f32)) -> bool {
        let Self::Split {
            id,
            preview: Some((ratio, extent)),
            ..
        } = self
        else {
            return false;
        };
        tree.set_ratio(id, ratio, extent, minimum)
    }

    pub(super) fn apply_panel(self, panels: &mut WindowPanels) -> bool {
        let Self::Panel {
            panel,
            preview: Some(width),
            ..
        } = self
        else {
            return false;
        };
        let current = match panel {
            DockPanel::Connections => &mut panels.sidebar_width,
            DockPanel::Tools => &mut panels.files_width,
        };
        std::mem::replace(current, width) != width
    }
}

enum SessionVisit {
    Select { tab: usize, pane: usize },
    SignIn,
}

impl Workspace {
    pub(super) fn rdp_captures_keyboard(&self, window: &Window, cx: &App) -> bool {
        matches!(
            self.panes.get(&self.window_focus(window)),
            Some(Pane::Rdp(view)) if view.read(cx).captures_keyboard()
        )
    }

    pub(super) fn release_rdp_control(&self, cx: &mut Context<Self>) {
        for pane in self.panes.values() {
            if let Pane::Rdp(view) = pane
                && view.read(cx).captures_keyboard()
            {
                view.update(cx, |view, cx| view.release_control(cx));
            }
        }
    }

    pub(super) fn sidebar_overlay_active(&self) -> bool {
        self.sidebar_overlay_requested && !self.utility_is_open()
    }

    pub(super) fn restore_focus(&self, window: &mut Window, cx: &mut App) {
        if !self.focus_foreground(window, cx) {
            self.session_focus(window, cx).focus(window, cx);
        }
    }

    pub(super) fn session_focus(&self, window: &Window, cx: &App) -> gpui::FocusHandle {
        self.panes
            .get(&self.window_focus(window))
            .map_or(&self.ui_for(window).root, |pane| pane.focus_handle(cx))
            .clone()
    }

    pub(super) fn focus_foreground(&self, window: &mut Window, cx: &mut App) -> bool {
        if self.lock_screen.locked {
            self.focus_lock_password(window, cx);
        } else if let Some(prompt) = self.active_authentication(window, cx) {
            prompt.update(cx, |prompt, cx| prompt.focus(window, cx));
        } else if let Some(modal) = self.modal_in(window) {
            if let Modal::Settings(form) = modal {
                form.focus_handle(cx).focus(window, cx);
            } else if let Some(input) = self.ui_for(window).dialog.initial_input(cx) {
                input.read(cx).focus_handle().focus(window, cx);
            } else {
                self.ui_for(window).dialog.focus.focus(window, cx);
            }
        } else if self.ui_for(window).palette.is_open() {
            self.focus_palette(window, cx);
        } else if window.window_handle() == self.primary.state.handle
            && self.sidebar_overlay_active()
        {
            self.focus_library(window, cx);
        } else if self.window_dock(window).overlay {
            self.focus_active_tool(window, cx);
        } else {
            return false;
        }
        true
    }
    pub(super) fn cycle_workspace_focus(
        &mut self,
        backwards: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.remember_pane_input(window, cx);
        if backwards {
            window.focus_prev(cx);
        } else {
            window.focus_next(cx);
        }
        if window.window_handle() == self.primary.state.handle && self.sidebar_overlay_active() {
            if !self.sidebar_focus.contains_focused(window, cx) {
                self.focus_library(window, cx);
            }
            return;
        }
        let dock = self.window_dock(window);
        if !dock.overlay || dock.focus.contains_focused(window, cx) {
            return;
        }
        let header_focused = match self.panes.get(&self.window_focus(window)) {
            Some(Pane::Terminal(terminal)) => terminal.read(cx).header_owns_focus(window, cx),
            _ => false,
        };
        if !header_focused {
            self.restore_focus(window, cx);
        }
    }

    pub(super) fn focus_active_tool(&self, window: &mut Window, cx: &mut App) {
        if let Some(ports) = self.active_ports(window) {
            ports.focus_handle(cx).focus(window, cx);
            return;
        }
        if let Some(commands) = self.active_commands(window) {
            commands.focus_handle(cx).focus(window, cx);
            return;
        }
        if let Some(resources) = self.active_resources(window) {
            resources.read(cx).focus_handle().clone().focus(window, cx);
            return;
        }
        if let Some(files) = self.active_files(window) {
            files.focus_handle(cx).focus(window, cx);
            return;
        }
        self.window_dock(window).focus.focus(window, cx);
    }
    pub(super) fn fitted_layout(&self, mut node: PaneNode, area: (f32, f32), cx: &App) -> PaneNode {
        let preferred = node.minimum_size(&|id| self.panes[&id].preferred_size(cx));
        let full_views = area.0 >= preferred.0 && area.1 >= preferred.1;
        node.fit(area, &|id| {
            if full_views {
                self.panes[&id].preferred_size(cx)
            } else {
                self.panes[&id].minimum_size(cx)
            }
        });
        node
    }
    pub(super) fn preferred_content_width(&self, window: &Window, cx: &App) -> f32 {
        self.host(window).selected().map_or(360., |tab| {
            if tab.zoomed {
                return self.panes[&tab.focused].preferred_size(cx).0;
            }
            tab.layout
                .minimum_size(&|id| self.panes[&id].preferred_size(cx))
                .0
        })
    }
    pub(super) fn sync_visibility(&self, cx: &mut App) {
        let visible: HashSet<_> = self.hosts().flat_map(|host| host.visible_ids()).collect();
        for (id, pane) in self.panes.iter() {
            pane.set_visible(!self.lock_screen.locked && visible.contains(id), cx);
        }
    }

    pub(super) fn focus_pane(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        // A background focus notification must never dismiss a picker.
        if !self.ui_for(window).palette.is_open() {
            let _ = self.switch_session(id, window, cx);
        }
    }

    pub(super) fn switch_session(
        &mut self,
        pane: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let missing = key::WORKSPACE_SESSION_NO_LONGER_OPEN;
        if !self.panes.contains_key(&pane) {
            return Err(missing);
        }
        let (host, tab) = self
            .hosts()
            .find_map(|host| {
                let index = host.tabs.iter().position(|tab| tab.layout.contains(pane))?;
                Some((host, index))
            })
            .ok_or(missing)?;
        self.visit_session_window(
            host.state.handle.window_id(),
            SessionVisit::Select { tab, pane },
            window,
            cx,
        )
    }

    pub(super) fn reveal_sign_in(
        &mut self,
        id: gpui::WindowId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        self.visit_session_window(id, SessionVisit::SignIn, window, cx)
    }

    fn visit_session_window(
        &mut self,
        id: gpui::WindowId,
        visit: SessionVisit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let missing = key::WORKSPACE_SESSION_NO_LONGER_OPEN;
        let host = self.host_by_id(id).ok_or(missing)?;
        if self.lock_screen.locked || self.closing {
            return Err(key::WORKSPACE_FINISH_WINDOW_DIALOG);
        }
        let handle = host.state.handle;
        let picker = self.ui_for(window).palette.is_open();
        let local = handle == window.window_handle();
        let busy = host.state.prompts.is_busy();
        let blocked = busy
            || (matches!(visit, SessionVisit::Select { .. })
                && (host.ui.dialog.modal.is_some() || (!local && host.ui.palette.is_open())));
        if local && picker && !blocked {
            self.close_palette(window, cx);
        }
        super::tab_windows::with_window(handle, window, cx, |destination, cx| {
            if !local {
                destination.activate_window();
            }
            // Raise the existing dialog without resetting its input or selecting a
            // different tab underneath it. Keep the source picker available for retry.
            if blocked || (!local && self.active_authentication(destination, cx).is_some()) {
                if !busy && destination.focused(cx).is_none() {
                    self.focus_foreground(destination, cx);
                }
                return Err(key::WORKSPACE_FINISH_WINDOW_DIALOG);
            }
            match visit {
                SessionVisit::SignIn => {
                    if !self
                        .ui_for(destination)
                        .dialog
                        .focus
                        .contains_focused(destination, cx)
                    {
                        self.restore_focus(destination, cx);
                    }
                }
                SessionVisit::Select { tab, pane } => {
                    if handle == self.primary.state.handle {
                        self.sidebar_overlay_requested = false;
                    }
                    // Switching panes remounts the dock automatically. Reselecting
                    // the same pane must also uncover it in a narrow window.
                    if self.window_focus(destination) == pane
                        && self.window_dock(destination).overlay
                    {
                        self.hide_session_tool(destination);
                    }
                    self.select_tab(tab, Some(pane), destination, cx);
                }
            }
            Ok(())
        })
        .map_err(|_| missing)??;
        if !local && picker {
            self.close_palette(window, cx);
        }
        cx.notify();
        Ok(())
    }

    pub(super) fn set_active(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.select_tab(index, None, window, cx);
        cx.notify();
    }

    fn select_tab(&mut self, index: usize, pane: Option<usize>, window: &mut Window, cx: &mut App) {
        let id = window.window_handle().window_id();
        if let Some(host) = self.host_by_id(id)
            && pane.is_some_and(|focus| focus != host.focused())
            && let Some(Pane::Rdp(view)) = self.panes.get(&host.focused())
            && view.read(cx).captures_keyboard()
        {
            view.update(cx, |view, cx| view.suspend_control(cx));
        }
        let Some(host) = self.host_by_id_mut(id) else {
            return;
        };
        let index = index.min(host.tabs.len().saturating_sub(1));
        // Explicitly locating a session also reveals an already active, folded tab.
        // Reapplying a window's saved selection must preserve its collapsed groups.
        let reveal = pane.is_some() || host.active != index;
        if let Some(tab) = host.tabs.get_mut(index) {
            if let Some(focus) = pane {
                tab.focused = focus;
            }
            host.history.visit(tab.id);
        }
        host.active = index;
        if reveal {
            host.reveal_selected_group();
        }
        self.sync_tab_selection(true, window, cx);
    }

    pub(super) fn sync_tab_selection(&mut self, activate: bool, window: &mut Window, cx: &mut App) {
        self.sync_visibility(cx);
        if self.lock_screen.locked {
            return;
        }
        self.sync_session_title(window);
        if activate {
            if let Some(tab) = self.host(window).selected() {
                self.acknowledge_command(tab.focused);
            }
            self.activate_pane(window, cx);
        }
    }

    pub(super) fn input_composing(&self, window: &Window, cx: &App) -> bool {
        let ui = self.ui_for(window);
        ui.menu.has_pending_input(cx)
            || ui.palette.has_pending_input(cx)
            || self
                .active_authentication(window, cx)
                .is_some_and(|prompt| prompt.read(cx).has_pending_input(cx))
            || self
                .active_ports(window)
                .is_some_and(|ports| ports.read(cx).has_pending_input(cx))
            || (self.modal_in(window).is_some() && ui.dialog.has_pending_input(cx))
            || (window.window_handle() == self.primary.state.handle
                && self.library_input_pending(cx))
            || self
                .panes
                .get(&self.window_focus(window))
                .is_some_and(|pane| pane.input_composing(cx))
            || self.active_files(window).is_some_and(|files| {
                files.read(cx).owns_focus(window, cx) && files.read(cx).has_pending_input(cx)
            })
    }
    pub(super) fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.lock_screen.locked
            || self.modal_in(window).is_some()
            || self.input_composing(window, cx)
            || self.host_state(window).prompts.is_busy()
        {
            return;
        }
        let had_tool = self.utility_is_open();
        self.hide_session_tool(window);
        self.release_rdp_control(cx);
        self.sync_resources(window, cx);
        self.sync_visibility(cx);
        let layout = self.panel_layout(window, self.utility_is_open(), cx);
        let show = had_tool || !layout.sidebar_visible;
        if layout.sidebar_fits {
            self.primary.ui.panels.sidebar_visible = show;
            self.mark_workspace_dirty(cx);
        } else {
            self.sidebar_overlay_requested = show;
        }
        if show {
            self.remember_pane_input(window, cx);
            self.focus_library(window, cx);
        } else {
            self.leave_library(window, cx);
        }
        window.refresh();
    }

    pub(super) fn leave_library(&mut self, window: &mut Window, cx: &mut App) {
        if window.window_handle() == self.primary.state.handle {
            self.sidebar_overlay_requested = false;
        }
        self.activate_pane(window, cx);
    }

    pub(super) fn toggle_zoom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.lock_screen.locked
            || self.modal_in(window).is_some()
            || self.input_composing(window, cx)
            || self.host_state(window).prompts.is_busy()
        {
            return;
        }
        let host = self.host_mut(window);
        if let Some(tab) = host.tabs.get_mut(host.active)
            && tab.layout.is_split()
        {
            tab.zoomed = !tab.zoomed;
            self.dismiss_menu(window, cx);
            self.mark_workspace_dirty(cx);
        }
        // Keep typing in the same field while zoom hides or restores neighbouring panes.
        self.sync_visibility(cx);
        cx.notify();
    }
    // A single terminal keeps its header outside the pane tree. When the tree
    // becomes visible again each pane includes its own header in its minimum.
    pub(super) fn split_area(&self, host: &SessionWindow, mut area: (f32, f32)) -> (f32, f32) {
        if area != (0., 0.) {
            if host.ui.compact {
                area.1 += ui::TITLE_HEIGHT;
            }
            if let Some(id) = host.single_pane(host.immersive, host.ui.compact)
                && matches!(self.panes.get(&id), Some(Pane::Terminal(_)))
            {
                area.1 += ui::PANE_HEADER_HEIGHT;
            }
        }
        area
    }

    pub(super) fn split_layout(&self, window: &Window, cx: &App) -> Option<SplitLayout> {
        let host = self.host(window);
        let tab = host.selected()?;
        let area = self.split_area(host, host.ui.area);
        let mut tree = tab.layout.clone();
        if let Some(drag) = host.ui.dragging {
            drag.apply_split(&mut tree, &|id| self.panes[&id].minimum_size(cx));
        }
        Some(SplitLayout {
            tree: self.fitted_layout(tree, area, cx),
            area,
            full: tab.layout.pane_ids().count() >= PaneNode::MAX_PANES,
        })
    }

    pub(super) fn layout_actions(&self, window: &Window, target: usize, cx: &App) -> LayoutActions {
        self.split_actions(self.split_layout(window, cx).as_ref(), target, None, cx)
    }

    pub(super) fn profile_split_disabled(
        &self,
        profile: &Profile,
        axis: Axis,
        window: &Window,
        cx: &App,
    ) -> Option<&'static str> {
        self.split_actions(
            self.split_layout(window, cx).as_ref(),
            self.window_focus(window),
            Some(profile),
            cx,
        )
        .disabled_reason(PaneCommand::Split(axis))
    }

    pub(super) fn split_actions(
        &self,
        layout: Option<&SplitLayout>,
        target: usize,
        chosen: Option<&Profile>,
        cx: &App,
    ) -> LayoutActions {
        let (Some(layout), Some(pane)) = (layout, self.panes.get(&target)) else {
            return LayoutActions {
                split_blocked: Some(key::WORKSPACE_ACTION_NEEDS_SESSION),
                ..Default::default()
            };
        };
        let profile = chosen.or_else(|| self.pane_profiles.get(&target));
        let split_blocked = if layout.full {
            Some(key::WORKSPACE_A_TAB_CAN_CONTAIN_UP_TO_16_PANES_OPEN_A)
        } else if chosen.is_none()
            && (profile.is_none()
                || matches!(pane, Pane::Pending(_) | Pane::Pve(_) | Pane::PveConsole(_)))
        {
            Some(key::WORKSPACE_ACTION_NOT_SUPPORTED)
        } else if chosen.is_none() && self.pane_profiles.previous_target(target) {
            self.pane_profiles
                .change(target, &self.config.profiles)
                .map(|change| change.message())
        } else {
            None
        };
        let mut actions = LayoutActions {
            multiple: layout.tree.is_split(),
            split_blocked,
            ..Default::default()
        };
        if let Some(profile) = profile
            && actions.split_blocked.is_none()
            && let Some(extent) = layout.tree.pane_size(target, layout.area)
        {
            let current = pane.minimum_size(cx);
            let incoming = Pane::initial_minimum_size(&profile.connection, &self.config.settings);
            actions.right = split_ratio(Axis::Horizontal, extent, current, incoming).is_some();
            actions.below = split_ratio(Axis::Vertical, extent, current, incoming).is_some();
        }
        actions
    }

    pub(super) fn cancel_resize(&mut self, window: &mut Window) -> bool {
        if self.ui_for_mut(window).dragging.take().is_none() {
            return false;
        }
        window.refresh();
        true
    }

    fn finish_resize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let host = self
            .detached
            .get_mut(&window.window_handle().window_id())
            .unwrap_or(&mut self.primary);
        let Some(drag) = host.ui.dragging.take() else {
            return;
        };
        cx.stop_propagation();
        if !window.is_window_active() {
            window.refresh();
            return;
        }
        let changed = match drag {
            DividerDrag::Panel { .. } => drag.apply_panel(&mut host.ui.panels),
            DividerDrag::Split { .. } => host.tabs.get_mut(host.active).is_some_and(|tab| {
                drag.apply_split(&mut tab.layout, &|id| self.panes[&id].minimum_size(cx))
            }),
        };
        if changed {
            self.mark_workspace_dirty(cx);
        }
    }

    pub(super) fn release_divider(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button == MouseButton::Left {
            if window.is_window_active() {
                self.resize_divider(event.position, window, cx);
            }
            self.finish_resize(window, cx);
        }
    }

    pub(super) fn finish_selection(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(Pane::Terminal(terminal)) = self.panes.get(&self.window_focus(window)) {
            terminal.update(cx, |view, cx| {
                view.drag_selection(event.position, true, window, cx)
            });
        }
    }

    fn split_pointer(
        &self,
        window: &Window,
        id: usize,
        position: gpui::Point<gpui::Pixels>,
    ) -> Option<(f32, f32)> {
        let (axis, bounds) = self.ui_for(window).split_bounds.get(&id)?;
        let (distance, extent) = match axis {
            Axis::Horizontal => (position.x - bounds.left(), bounds.size.width),
            Axis::Vertical => (position.y - bounds.top(), bounds.size.height),
        };
        Some((distance.into(), extent.into()))
    }

    pub(super) fn drag_resize(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The compositor can deliver the release to a different window.
        if self.ui_for(window).dragging.is_some() {
            if event.dragging() && window.is_window_active() {
                self.resize_divider(event.position, window, cx);
            } else {
                self.finish_resize(window, cx);
            }
        } else if let Some(Pane::Terminal(p)) = self.panes.get(&self.window_focus(window)) {
            p.update(cx, |p, cx| {
                p.drag_selection(event.position, false, window, cx)
            });
        }
    }

    fn resize_divider(
        &mut self,
        position: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &App,
    ) {
        let Some(mut drag) = self.ui_for(window).dragging else {
            return;
        };
        // Keep the saved dimensions when the pointer only slides along the divider.
        let changed = match &mut drag {
            DividerDrag::Panel {
                panel,
                start_x,
                start_width,
                preview,
            } => {
                let width = (position.x != *start_x).then(|| {
                    let viewport = WindowFrame::new(window).content_size(window.viewport_size());
                    let available = WorkspaceLayout::dock_space(
                        viewport.width.into(),
                        self.preferred_content_width(window, cx),
                    );
                    panel.resized_width(*start_width, (position.x - *start_x).into(), available)
                });
                std::mem::replace(preview, width) != width
            }
            DividerDrag::Split {
                id,
                offset,
                start,
                preview,
            } => {
                let Some((distance, extent)) = self.split_pointer(window, *id, position) else {
                    return;
                };
                let ratio = (distance != *start).then_some(((distance - *offset) / extent, extent));
                std::mem::replace(preview, ratio) != ratio
            }
        };
        if changed {
            self.ui_for_mut(window).dragging = Some(drag);
            window.refresh();
        }
    }

    pub(super) fn panel_divider(
        &self,
        panel: DockPanel,
        width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(match panel {
                DockPanel::Connections => "sidebar-divider",
                DockPanel::Tools => "files-divider",
            })
            .w(px(WorkspaceLayout::DIVIDER_WIDTH))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(ui::colors().bg))
            .cursor(CursorStyle::ResizeLeftRight)
            .hover(|style| style.bg(rgb(ui::colors().accent)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.ui_for_mut(window).dragging = Some(DividerDrag::Panel {
                        panel,
                        start_x: event.position.x,
                        start_width: width,
                        preview: None,
                    });
                    cx.stop_propagation();
                }),
            )
            .into_any_element()
    }

    fn pane_switcher_key(
        &mut self,
        buttons: &[gpui::FocusHandle],
        scroll: &gpui::ScrollHandle,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let direction = match ui::popup::command_key(event) {
            Some("escape") => {
                if self.host_state(window).shortcuts.consume(event, window, cx) {
                    self.activate_pane(window, cx);
                }
                return;
            }
            Some("left") => "up",
            Some("right") => "down",
            Some(key @ ("home" | "end")) => key,
            _ => return,
        };
        let current = buttons.iter().position(|button| button.is_focused(window));
        if let Some(index) = ui::list_destination(direction, current, buttons.len(), 1) {
            window.prevent_default();
            cx.stop_propagation();
            if current == Some(index) {
                // Manual scrolling can hide a button without changing focus.
                scroll.scroll_to_item(index);
                window.refresh();
            } else {
                buttons[index].focus(window, cx);
            }
        }
    }

    pub(super) fn render_pane_switcher(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut strip = div()
            .h(px(ui::TITLE_HEIGHT))
            .flex_shrink_0()
            .flex()
            .items_center()
            .bg(rgb(ui::colors().surface))
            .border_b_1()
            .border_color(rgb(ui::colors().border));
        // This state lives only while the switcher is visible in this window.
        let state = window.use_state(cx, |_, _| (gpui::ScrollHandle::new(), None));
        let scroll = state.read(cx).0.clone();
        let mut target = None;
        let mut pane_buttons = Vec::new();
        let (tabs, active) = self.window_tabs(window.window_handle().window_id());
        if let Some(tab) = tabs.get(active) {
            let panes = tab
                .layout
                .pane_ids()
                .filter_map(|id| self.pane_profiles.get(&id).map(|profile| (id, profile)));
            for (position, (id, profile)) in panes.enumerate() {
                let focus = window.use_keyed_state(("compact-pane-focus", id), cx, |_, cx| {
                    cx.focus_handle().tab_stop(true)
                });
                // Tab previews a button. Keep its pane inactive until GPUI delivers a click.
                let focus = focus.read(cx);
                let focused = focus.is_focused(window);
                pane_buttons.push(focus.clone());
                if focused || (target.is_none() && id == tab.focused) {
                    target = Some((id, position, focused));
                }
                let glyph = ui::Icon::for_connection(&profile.connection);
                let buttons = scroll.clone();
                strip = strip.child(
                    div()
                        .id(("compact-pane", id))
                        .debug_selector(move || format!("compact-pane-{position}"))
                        .tooltip(ui::hint(self.pane_display_name(id).unwrap_or_default()))
                        .track_focus(focus)
                        .h_full()
                        .max_w(px(200.))
                        .flex_shrink_0()
                        .px_3()
                        .flex()
                        .gap_2()
                        .items_center()
                        .cursor_pointer()
                        .text_size(px(12.))
                        .text_color(rgb(ui::colors().muted))
                        .when(id == tab.focused, |d| {
                            d.bg(rgb(ui::colors().selected))
                                .text_color(rgb(ui::colors().accent))
                        })
                        .border_b_2()
                        .border_color(gpui::rgba(0))
                        .focus(|d| d.border_color(rgb(ui::colors().accent)))
                        .hover(|d| d.bg(rgb(ui::colors().hover)))
                        .child(ui::icon(glyph))
                        .child(self.session_label(id, &profile.name))
                        .map(|d| super::chrome::tab_drag::draggable_pane(d, id))
                        .map(Self::tab_activation(cx, move |this, event, window, cx| {
                            // A wheel gesture can hide the focused pane button.
                            if let gpui::ClickEvent::Keyboard(key) = event {
                                let viewport = buttons.bounds();
                                let visible = key.bounds.intersect(&viewport).size.width;
                                if visible < key.bounds.size.width.min(viewport.size.width) {
                                    buttons.scroll_to_item(position);
                                    cx.notify();
                                    return;
                                }
                            }
                            this.focus_pane(id, window, cx);
                        })),
                );
            }
        }
        // Ordinary repaints must leave a manually scrolled strip alone.
        state.update(cx, |(scroll, previous), _| {
            if target != *previous
                && let Some((_, position, _)) = target
            {
                scroll.scroll_to_item(position);
            }
            *previous = target;
        });
        let navigation_scroll = scroll.clone();
        let strip = strip
            .when_some(target, |strip, (_, position, _)| {
                ui::reveal_on_resize(strip, &scroll, position, cx)
            })
            // Keep the focused pane button and scroll offset across Alt+Tab,
            // but retire GPUI's pending Enter/Space press on its old controls.
            .id((
                "compact-pane-switcher",
                usize::from(window.is_window_active()),
            ))
            .debug_selector(|| "compact-pane-switcher".into())
            .track_focus(&self.ui_for(window).switcher)
            .map(ui::ignore_activation_repeats)
            .capture_key_down(cx.listener(move |this, event, window, cx| {
                this.pane_switcher_key(&pane_buttons, &navigation_scroll, event, window, cx);
            }))
            .overflow_x_scroll();
        ui::scrollable(strip, Some(scroll)).into_any_element()
    }

    pub(super) fn render_node(
        &self,
        node: &PaneNode,
        size: (f32, f32),
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match node {
            PaneNode::Leaf(id) => {
                let (failure_card, recovery) = match self.render_reconnect_progress(*id, cx) {
                    Some(RecoveryOverlay::Failure(card)) => (true, Some(card)),
                    Some(RecoveryOverlay::Progress(bar)) => (false, Some(bar)),
                    None => (false, None),
                };
                div()
                    .relative()
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .when(matches!(self.panes[id], Pane::Redis(_)), |pane| {
                        pane.flex().flex_col()
                    })
                    .child(self.panes[id].element(size, failure_card, cx))
                    .when(
                        self.host(window)
                            .selected()
                            .is_some_and(|tab| tab.layout.is_split()),
                        |leaf| {
                            leaf.child(super::chrome::tab_drag::pane_site(*id, self, window, cx))
                        },
                    )
                    .children(recovery)
                    .children(self.pending_connection_card(*id, window, cx))
                    .map(|pane| {
                        if *id == self.window_focus(window) {
                            return pane.children(self.session_authentication(window, cx).cloned());
                        }
                        // A neighboring pane takes focus on mouse-down, cancelling a pending paste.
                        pane.capture_any_mouse_down(cx.listener(|this, _, window, cx| {
                            if this.input_composing(window, cx) {
                                window.prevent_default();
                                cx.stop_propagation();
                            }
                        }))
                    })
                    .into_any_element()
            }
            PaneNode::Split {
                id,
                axis,
                ratio,
                first,
                second,
            } => {
                let id = *id;
                let axis = *axis;
                let split_ratio = *ratio;
                let weak = cx.weak_entity();
                let (first_size, second_size) = match axis {
                    Axis::Horizontal => (
                        (size.0 * ratio, size.1),
                        (
                            (size.0 * (1. - ratio) - WorkspaceLayout::DIVIDER_WIDTH).max(0.),
                            size.1,
                        ),
                    ),
                    Axis::Vertical => (
                        (size.0, size.1 * ratio),
                        (
                            size.0,
                            (size.1 * (1. - ratio) - WorkspaceLayout::DIVIDER_WIDTH).max(0.),
                        ),
                    ),
                };
                let first = self.render_node(first, first_size, window, cx);
                let second = self.render_node(second, second_size, window, cx);
                div()
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .relative()
                    .flex()
                    .when(axis == Axis::Vertical, |d| d.flex_col())
                    .child(
                        canvas(
                            move |bounds, window, cx| {
                                let _ = weak.update(cx, |this, _| {
                                    this.ui_for_mut(window)
                                        .split_bounds
                                        .insert(id, (axis, bounds));
                                });
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .min_h_0()
                            .flex_shrink_0()
                            .when(axis == Axis::Horizontal, |d| d.w(relative(*ratio)).h_full())
                            .when(axis == Axis::Vertical, |d| d.h(relative(*ratio)).w_full())
                            .child(first),
                    )
                    .child(
                        div()
                            .id(("divider", id))
                            .flex_shrink_0()
                            .bg(rgb(ui::colors().bg))
                            .hover(|s| s.bg(rgb(ui::colors().accent)))
                            .when(axis == Axis::Horizontal, |d| {
                                d.w(px(WorkspaceLayout::DIVIDER_WIDTH))
                                    .h_full()
                                    .cursor(CursorStyle::ResizeLeftRight)
                            })
                            .when(axis == Axis::Vertical, |d| {
                                d.h(px(WorkspaceLayout::DIVIDER_WIDTH))
                                    .w_full()
                                    .cursor(CursorStyle::ResizeUpDown)
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                    if let Some((distance, extent)) =
                                        this.split_pointer(window, id, event.position)
                                    {
                                        this.ui_for_mut(window).dragging =
                                            Some(DividerDrag::Split {
                                                id,
                                                offset: distance - split_ratio * extent,
                                                start: distance,
                                                preview: None,
                                            });
                                    }
                                    cx.stop_propagation();
                                }),
                            ),
                    )
                    .child(div().flex_1().min_w_0().min_h_0().child(second))
                    .into_any_element()
            }
        }
    }
}
/// Start near an even split, allocating enough room for each concrete view.
pub(super) fn split_ratio(
    axis: Axis,
    size: (f32, f32),
    first: (f32, f32),
    second: (f32, f32),
) -> Option<f32> {
    let (extent, cross, first, second, cross_min) = match axis {
        Axis::Horizontal => (size.0, size.1, first.0, second.0, first.1.max(second.1)),
        Axis::Vertical => (size.1, size.0, first.1, second.1, first.0.max(second.0)),
    };
    (extent >= first + second + WorkspaceLayout::DIVIDER_WIDTH && cross >= cross_min).then(|| {
        // Clamp in pixels before normalizing: subtracting two normalized
        // fractions can invert the bounds at an exact minimum-size fit.
        (extent * 0.5).clamp(
            first,
            (extent - second - WorkspaceLayout::DIVIDER_WIDTH).max(first),
        ) / extent
    })
}

#[cfg(test)]
mod tests {
    use super::super::test_support::workspace;
    use super::*;
    use gpui::{point, size};

    fn split_divider(
        owner: &gpui::Entity<Workspace>,
        cx: &mut gpui::VisualTestContext,
    ) -> gpui::Point<gpui::Pixels> {
        cx.update(|window, cx| {
            let ws = owner.read(cx);
            let PaneNode::Split { id, ratio, .. } = ws.split_layout(window, cx).unwrap().tree
            else {
                panic!("expected a split");
            };
            let (axis, bounds) = ws.ui_for(window).split_bounds[&id];
            match axis {
                Axis::Horizontal => point(
                    bounds.left() + bounds.size.width * ratio + px(2.),
                    bounds.center().y,
                ),
                Axis::Vertical => point(
                    bounds.center().x,
                    bounds.top() + bounds.size.height * ratio + px(2.),
                ),
            }
        })
    }

    fn drag_divider(
        cx: &mut gpui::VisualTestContext,
        start: gpui::Point<gpui::Pixels>,
        end: gpui::Point<gpui::Pixels>,
    ) {
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(end, MouseButton::Left, Default::default());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn escape_cancels_split_resize_without_closing_terminal_search(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = workspace(app, Default::default());
        cx.simulate_resize(size(px(1600.), px(800.)));
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.split(Axis::Horizontal, window, cx);
            ws.panes[&ws.primary.focused()].open_search(window, cx);
        });
        cx.run_until_parked();
        let search = cx.update(|window, cx| window.focused(cx).unwrap());
        let start = split_divider(&owner, cx);
        let end = start + point(px(85.), px(0.));
        drag_divider(cx, start, end);
        assert_ne!(split_divider(&owner, cx), start);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(
            cx.update(|window, _| search.is_focused(window)),
            "resize Escape closed Find"
        );
        assert_eq!(split_divider(&owner, cx), start);
        cx.simulate_mouse_up(end, MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert_eq!(split_divider(&owner, cx), start);
    }

    #[gpui::test]
    fn zooming_during_a_split_drag_keeps_the_last_committed_layout(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = workspace(app, Default::default());
        cx.simulate_resize(size(px(1600.), px(800.)));
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.split(Axis::Horizontal, window, cx);
        });
        cx.run_until_parked();
        let start = split_divider(&owner, cx);
        let end = start + point(px(85.), px(0.));
        drag_divider(cx, start, end);
        assert_ne!(split_divider(&owner, cx), start);
        cx.simulate_keystrokes("ctrl-shift-enter");
        cx.run_until_parked();
        assert!(owner.read_with(cx, |ws, _| ws.primary.selected().unwrap().zoomed));
        cx.simulate_mouse_up(end, MouseButton::Left, Default::default());
        cx.simulate_keystrokes("ctrl-shift-enter");
        cx.run_until_parked();
        assert_eq!(split_divider(&owner, cx), start);
    }

    #[gpui::test]
    fn divider_previews_are_not_saved_before_release(app: &mut gpui::TestAppContext) {
        let mut config = rustterm::config::AppConfig::default();
        config.settings.sidebar_visible = true;
        config.settings.sidebar_width = 300.;
        let (_dir, owner, ref mut cx) = workspace(app, config);
        cx.simulate_resize(size(px(1600.), px(800.)));
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.split(Axis::Vertical, window, cx);
        });
        cx.run_until_parked();
        let saved = |cx: &mut gpui::VisualTestContext| {
            owner.read_with(cx, |ws, cx| {
                let snapshot = ws.workspace_for_profiles(&ws.config.profiles, cx);
                let window = &snapshot.windows[0];
                (window.panels, window.tabs[0].layout.clone())
            })
        };
        for panel in [false, true] {
            let divider = |cx: &mut gpui::VisualTestContext| {
                if !panel {
                    return split_divider(&owner, cx);
                }
                cx.update(|window, cx| {
                    let content = WindowFrame::new(window).content_bounds(window.viewport_size());
                    let width = owner
                        .read(cx)
                        .session_layout(window, false, cx)
                        .dock_width()
                        .unwrap();
                    point(content.right() - px(width + 2.), content.center().y)
                })
            };
            let before = saved(cx);
            let start = divider(cx);
            let end = start + point(px(40.), px(40.));
            cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
            cx.simulate_mouse_move(end, MouseButton::Left, Default::default());
            cx.run_until_parked();
            let preview = divider(cx);
            assert_ne!(preview, start);
            assert_eq!(saved(cx), before, "autosave kept an unfinished drag");
            cx.simulate_mouse_up(end, MouseButton::Left, Default::default());
            cx.run_until_parked();
            assert_eq!(divider(cx), preview);
            assert_ne!(saved(cx), before);
        }
    }

    #[gpui::test]
    fn interrupting_a_tool_resize_drops_the_unfinished_drag(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = workspace(app, Default::default());
        cx.simulate_resize(size(px(1400.), px(800.)));
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.open_session_tool(super::super::SessionTool::Commands, window, cx);
        });
        cx.run_until_parked();
        let dock = cx.debug_bounds("session-utility").unwrap();
        let start = dock.left_center() - point(px(2.), px(0.));
        let end = start - point(px(60.), px(0.));
        drag_divider(cx, start, end);
        assert_ne!(cx.debug_bounds("session-utility").unwrap(), dock);
        crate::app::switch_windows(cx);
        cx.simulate_mouse_move(end, None, Default::default());
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("session-utility").unwrap(), dock);

        drag_divider(cx, start, end);
        assert_ne!(cx.debug_bounds("session-utility").unwrap(), dock);
        owner.update_in(cx, |ws, window, cx| ws.close_utility_panel(window, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("session-utility").is_none());
        cx.simulate_mouse_up(end, MouseButton::Left, Default::default());
        owner.update_in(cx, |ws, window, cx| {
            ws.open_session_tool(super::super::SessionTool::Commands, window, cx);
        });
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("session-utility").unwrap(), dock);
    }

    #[gpui::test]
    fn split_drag_keeps_the_grab_point_and_stops_after_an_outside_release(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = workspace(app, Default::default());
        cx.simulate_resize(size(px(1600.), px(800.)));
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.split(Axis::Horizontal, window, cx);
        });
        cx.run_until_parked();
        let divider = |cx: &mut gpui::VisualTestContext| split_divider(&owner, cx);
        for release_y in [Some(px(240.)), Some(px(-2.)), None] {
            let start = divider(cx);
            let end = point(start.x + px(60.), start.y);
            cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
            cx.simulate_mouse_move(end, MouseButton::Left, Default::default());
            cx.run_until_parked();
            let moved = divider(cx);
            assert!(
                (moved.x - end.x).abs() < px(0.01),
                "grab point moved from {end:?} to {moved:?}"
            );
            if let Some(y) = release_y {
                let release = point(end.x + px(20.), y);
                cx.simulate_mouse_up(release, MouseButton::Left, Default::default());
                cx.run_until_parked();
                assert!(
                    (divider(cx).x - release.x).abs() < px(0.01),
                    "divider stopped at {moved:?} before release at {release:?}"
                );
            }
            let released = divider(cx);
            cx.simulate_mouse_move(start, None, Default::default());
            cx.run_until_parked();
            assert_eq!(
                divider(cx),
                released,
                "resized on hover, release={release_y:?}"
            );
        }
    }

    #[gpui::test]
    fn sliding_along_a_fitted_divider_preserves_the_split_ratio(app: &mut gpui::TestAppContext) {
        for (axis, resize, along) in [
            (
                Axis::Horizontal,
                point(px(220.), px(0.)),
                point(px(0.), px(3.)),
            ),
            (
                Axis::Vertical,
                point(px(0.), px(170.)),
                point(px(3.), px(0.)),
            ),
        ] {
            let (_dir, owner, ref mut cx) = workspace(app, Default::default());
            let large = size(px(1600.), px(800.));
            cx.simulate_resize(large);
            owner.update_in(cx, |ws, window, cx| {
                window.activate_window();
                ws.split(axis, window, cx);
            });
            cx.run_until_parked();
            let start = split_divider(&owner, cx);
            cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
            cx.simulate_mouse_up(start + resize, MouseButton::Left, Default::default());
            cx.run_until_parked();
            let expanded = split_divider(&owner, cx);
            assert_ne!(expanded, start);
            cx.simulate_resize(size(px(750.), px(520.)));
            cx.run_until_parked();
            let constrained = split_divider(&owner, cx);
            cx.simulate_click(constrained, Default::default());
            cx.simulate_mouse_down(constrained, MouseButton::Left, Default::default());
            cx.simulate_mouse_move(constrained + along, MouseButton::Left, Default::default());
            cx.simulate_mouse_up(constrained + along, MouseButton::Left, Default::default());
            cx.simulate_resize(large);
            cx.run_until_parked();
            assert_eq!(split_divider(&owner, cx), expanded, "{axis:?}");
        }
    }

    fn compact_panes(
        app: &mut gpui::TestAppContext,
    ) -> (
        tempfile::TempDir,
        gpui::Entity<Workspace>,
        gpui::VisualTestContext,
    ) {
        let (dir, owner, mut cx) = workspace(app, Default::default());
        cx.simulate_resize(size(px(1960.), px(900.)));
        owner.update_in(&mut cx, |ws, window, cx| {
            window.activate_window();
            let first = ws.primary.focused();
            ws.split(Axis::Horizontal, window, cx);
            ws.split(Axis::Vertical, window, cx);
            for id in ws.primary.selected().unwrap().layout.leaves() {
                let mut profile = ws.pane_profiles.get(&id).unwrap().clone();
                profile.name = format!("Long project workspace session {id}");
                ws.pane_profiles.bind(id, profile, &[]);
            }
            ws.focus_pane(first, window, cx);
        });
        cx.simulate_resize(size(px(390.), px(300.)));
        cx.run_until_parked();
        (dir, owner, cx)
    }

    fn focus_first_button(owner: &gpui::Entity<Workspace>, cx: &mut gpui::VisualTestContext) {
        owner.update_in(cx, |ws, window, cx| {
            let strip = &ws.ui_for(window).switcher;
            strip.focus(window, cx);
            window.focus_next(cx);
            assert!(strip.contains_focused(window, cx) && !strip.is_focused(window));
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn clicking_a_neighboring_split_keeps_a_pending_search_paste(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = workspace(app, Default::default());
        cx.simulate_resize(size(px(1580.), px(760.)));
        let right = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.split(Axis::Horizontal, window, cx);
            ws.panes[&ws.primary.focused()].open_search(window, cx);
            ws.primary.focused()
        });
        cx.run_until_parked();
        cx.simulate_input("log X");
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("shift-left ctrl-v");
        let left = point(px(140.), px(220.));
        cx.simulate_click(left, Default::default());
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), right);
        cx.update(|_, cx| copy.publish("42".into(), cx));
        cx.run_until_parked();
        cx.simulate_click(left, Default::default());
        cx.run_until_parked();
        assert_ne!(owner.read_with(cx, |ws, _| ws.primary.focused()), right);
        cx.simulate_keystrokes("ctrl-shift-j");
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-a ctrl-c");
        let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.as_deref(), Some("log 42"));
    }

    #[gpui::test]
    fn compact_pane_click_preserves_the_pending_paste_and_restores_search_on_return(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = compact_panes(app);
        let panes = owner.update_in(cx, |ws, window, cx| {
            ws.panes[&ws.primary.focused()].open_search(window, cx);
            ws.primary.selected().unwrap().layout.leaves()
        });
        cx.run_until_parked();
        let search = cx.update(|window, cx| window.focused(cx).unwrap());
        cx.simulate_input("log X");
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("shift-left ctrl-v");
        let click = |cx: &mut gpui::VisualTestContext, id| {
            let button = cx.debug_bounds(id).unwrap();
            cx.simulate_click(
                button.left_center() + point(px(18.), px(0.)),
                Default::default(),
            );
            cx.run_until_parked();
            owner.read_with(cx, |ws, _| ws.primary.focused())
        };
        assert_eq!(click(cx, "compact-pane-1"), panes[0]);
        assert!(cx.update(|window, _| search.is_focused(window)));
        cx.update(|_, cx| copy.publish("42".into(), cx));
        cx.run_until_parked();
        assert_eq!(click(cx, "compact-pane-1"), panes[1]);
        assert_eq!(click(cx, "compact-pane-0"), panes[0]);
        assert!(cx.update(|window, _| search.is_focused(window)));
        cx.simulate_keystrokes("ctrl-a ctrl-c");
        let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.as_deref(), Some("log 42"));
    }

    #[gpui::test]
    fn compact_pane_focus_reveals_buttons_without_selecting_the_session(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = compact_panes(app);
        let first = owner.read_with(cx, |ws, _| ws.primary.focused());
        let strip = cx.debug_bounds("compact-pane-switcher").unwrap();
        assert!(cx.debug_bounds("compact-pane-2").unwrap().right() > strip.right());
        focus_first_button(&owner, cx);
        cx.simulate_keystrokes("tab tab");
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), first);
        assert!(cx.debug_bounds("compact-pane-2").unwrap().right() <= strip.right());
    }

    #[gpui::test]
    fn compact_pane_arrows_preview_and_reveal_before_enter_switches(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = compact_panes(app);
        let panes = owner.read_with(cx, |ws, _| ws.primary.selected().unwrap().layout.leaves());
        focus_first_button(&owner, cx);
        let strip = cx.debug_bounds("compact-pane-switcher").unwrap();
        for (keys, button) in [
            ("end right", "compact-pane-2"),
            ("home left", "compact-pane-0"),
            ("right right", "compact-pane-2"),
            ("left shift-left", "compact-pane-1"),
        ] {
            cx.simulate_keystrokes(keys);
            cx.run_until_parked();
            let bounds = cx.debug_bounds(button).unwrap();
            assert!(
                bounds.left() >= strip.left() && bounds.right() <= strip.right(),
                "{keys}"
            );
            cx.update(|window, cx| {
                let ws = owner.read(cx);
                assert!(ws.ui_for(window).switcher.contains_focused(window, cx));
                assert_eq!(ws.primary.focused(), panes[0]);
            });
        }
        cx.simulate_keystrokes("enter");
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), panes[0]);
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), panes[1]);
    }

    #[gpui::test]
    fn compact_pane_end_brings_a_hidden_last_button_back_into_view(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = compact_panes(app);
        focus_first_button(&owner, cx);
        cx.simulate_keystrokes("end");
        cx.run_until_parked();
        let strip = cx.debug_bounds("compact-pane-switcher").unwrap();
        let last_visible = |cx: &mut gpui::VisualTestContext| {
            cx.debug_bounds("compact-pane-2").unwrap().right() <= strip.right()
        };
        assert!(last_visible(cx));
        cx.simulate_event(gpui::ScrollEvent {
            position: strip.center(),
            delta: gpui::ScrollDelta::Lines(point(0., 20.)),
            ..Default::default()
        });
        cx.run_until_parked();
        assert!(!last_visible(cx));
        cx.simulate_keystrokes("end");
        cx.run_until_parked();
        assert!(last_visible(cx));
    }

    #[gpui::test]
    fn compact_pane_activation_requires_an_unmodified_key_release(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = compact_panes(app);
        let panes = owner.read_with(cx, |ws, _| ws.primary.selected().unwrap().layout.leaves());
        focus_first_button(&owner, cx);
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        for (chord, expected) in [("shift-enter", panes[0]), ("enter", panes[1])] {
            cx.simulate_keystrokes(chord);
            cx.run_until_parked();
            assert_eq!(
                owner.read_with(cx, |ws, _| ws.primary.focused()),
                panes[0],
                "{chord} down"
            );
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse(chord).unwrap(),
            });
            cx.run_until_parked();
            assert_eq!(
                owner.read_with(cx, |ws, _| ws.primary.focused()),
                expected,
                "{chord} up"
            );
        }
    }

    #[gpui::test]
    fn compact_pane_activation_does_not_follow_a_window_switch(app: &mut gpui::TestAppContext) {
        for key in ["enter", "space"] {
            let (_dir, owner, ref mut cx) = compact_panes(app);
            let panes = owner.read_with(cx, |ws, _| ws.primary.selected().unwrap().layout.leaves());
            focus_first_button(&owner, cx);
            cx.simulate_keystrokes("tab");
            let release = |cx: &mut gpui::VisualTestContext| {
                cx.simulate_event(gpui::KeyUpEvent {
                    keystroke: gpui::Keystroke::parse(key).unwrap(),
                });
            };
            for repeated in [false, true] {
                cx.simulate_keystrokes(key);
                cx.deactivate_window();
                cx.update(|window, _| window.activate_window());
                cx.run_until_parked();
                if repeated {
                    crate::app::repeat_key(cx, key);
                }
                release(cx);
                assert_eq!(
                    owner.read_with(cx, |ws, _| ws.primary.focused()),
                    panes[0],
                    "{key}"
                );
            }
            cx.simulate_keystrokes(key);
            release(cx);
            assert_eq!(
                owner.read_with(cx, |ws, _| ws.primary.focused()),
                panes[1],
                "{key}"
            );
        }
    }

    #[gpui::test]
    fn leaving_the_compact_switcher_restores_the_search_field_and_selection(
        app: &mut gpui::TestAppContext,
    ) {
        for expand in [false, true] {
            let (_dir, owner, ref mut cx) = compact_panes(app);
            let switcher = owner.update_in(cx, |ws, window, cx| {
                ws.panes[&ws.primary.focused()].open_search(window, cx);
                ws.ui_for(window).switcher.clone()
            });
            cx.run_until_parked();
            cx.simulate_input("log X");
            let search = cx.update(|window, cx| window.focused(cx).unwrap());
            cx.simulate_keystrokes("shift-left");
            assert!((0..12).any(|_| {
                cx.simulate_keystrokes("shift-tab");
                cx.run_until_parked();
                cx.update(|window, cx| switcher.contains_focused(window, cx))
            }));
            cx.simulate_keystrokes("left");
            if expand {
                cx.simulate_resize(size(px(1960.), px(900.)));
                cx.run_until_parked();
                assert!(cx.debug_bounds("compact-pane-switcher").is_none());
            } else {
                cx.simulate_keystrokes("escape");
            }
            cx.run_until_parked();
            assert!(cx.update(|window, _| search.is_focused(window)));
            cx.simulate_input("42");
            cx.simulate_keystrokes("ctrl-a ctrl-c");
            let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
            assert_eq!(copied.as_deref(), Some("log 42"));
        }
    }

    #[gpui::test]
    fn compact_pane_escape_returns_to_the_current_session(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = compact_panes(app);
        let first = owner.read_with(cx, |ws, _| ws.primary.focused());
        focus_first_button(&owner, cx);
        cx.simulate_keystrokes("tab tab escape");
        cx.run_until_parked();
        cx.update(|window, cx| {
            let ws = owner.read(cx);
            assert_eq!(ws.primary.focused(), first);
            assert!(
                ws.panes[&first]
                    .focus_handle(cx)
                    .contains_focused(window, cx)
            );
        });
    }

    #[gpui::test]
    fn compact_pane_keys_reveal_a_scrolled_away_button_before_switching(
        app: &mut gpui::TestAppContext,
    ) {
        for key in ["enter", "space"] {
            let (_dir, owner, ref mut cx) = compact_panes(app);
            let panes = owner.read_with(cx, |ws, _| ws.primary.selected().unwrap().layout.leaves());
            focus_first_button(&owner, cx);
            cx.simulate_keystrokes("tab tab");
            cx.run_until_parked();
            let strip = cx.debug_bounds("compact-pane-switcher").unwrap();
            assert!(cx.debug_bounds("compact-pane-2").unwrap().right() <= strip.right());
            cx.simulate_event(gpui::ScrollEvent {
                position: strip.center(),
                delta: gpui::ScrollDelta::Lines(point(0., 20.)),
                ..Default::default()
            });
            cx.run_until_parked();
            assert!(cx.debug_bounds("compact-pane-2").unwrap().right() > strip.right());
            for expected in [panes[0], panes[2]] {
                cx.simulate_keystrokes(key);
                cx.simulate_event(gpui::KeyUpEvent {
                    keystroke: gpui::Keystroke::parse(key).unwrap(),
                });
                cx.run_until_parked();
                assert_eq!(
                    owner.read_with(cx, |ws, _| ws.primary.focused()),
                    expected,
                    "{key}"
                );
                assert!(cx.debug_bounds("compact-pane-2").unwrap().right() <= strip.right());
            }
        }
    }

    #[gpui::test]
    fn compact_panes_are_reachable_with_a_vertical_mouse_wheel(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = compact_panes(app);
        let strip = cx.debug_bounds("compact-pane-switcher").unwrap();
        let first = owner.read_with(cx, |ws, _| ws.primary.focused());
        assert!(cx.debug_bounds("compact-pane-2").unwrap().right() > strip.right());
        cx.simulate_event(gpui::ScrollEvent {
            position: strip.center(),
            delta: gpui::ScrollDelta::Lines(point(0., -20.)),
            ..Default::default()
        });
        cx.run_until_parked();
        let last = cx.debug_bounds("compact-pane-2").unwrap();
        assert!(
            last.right() <= strip.right(),
            "last pane stayed out of reach"
        );
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), first);
        cx.simulate_click(last.center(), Default::default());
        assert_ne!(owner.read_with(cx, |ws, _| ws.primary.focused()), first);
    }

    #[test]
    fn mixed_split_reserves_the_minimum_for_each_view() {
        let terminal = (200., 100.);
        let redis = (460., 300.);
        let ratio = split_ratio(Axis::Horizontal, (700., 400.), terminal, redis).unwrap();
        assert!(700. * ratio >= terminal.0);
        assert!(700. * (1. - ratio) - 5. >= redis.0 - 0.001);
        assert!(split_ratio(Axis::Horizontal, (660., 400.), terminal, redis).is_none());
        assert!(split_ratio(Axis::Horizontal, (900., 280.), terminal, redis).is_none());
        assert!(split_ratio(Axis::Vertical, (480., 405.), terminal, redis).is_some());
    }
}
