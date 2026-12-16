use super::{DragTarget, Modal, Tab, Workspace};
use crate::app::layout::{Axis, DockPanel, PaneNode, WorkspaceLayout};
use crate::app::pane::Pane;
use crate::app::ui;
use crate::app::window_frame::WindowFrame;
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, CursorStyle, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Window, canvas, div, px, relative, rgb,
};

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

    pub(super) fn restore_focus(&self, window: &mut Window, cx: &App) {
        if self.lock_screen.locked {
            self.focus_lock_password(window, cx);
            return;
        }
        if window.window_handle() == self.main_window && self.authentication.read(cx).is_active() {
            self.authentication.read(cx).focus(window, cx);
            return;
        }
        if let Some(modal) = self.modal_in(window) {
            match modal {
                Modal::Settings(form) => form.read(cx).focus(window, cx),
                _ => {
                    if let Some(input) = self.ui_for(window).dialog.initial_input(cx) {
                        input.read(cx).focus(window);
                    } else {
                        self.ui_for(window).dialog.focus.focus(window);
                    }
                }
            }
            return;
        }
        if self.ui_for(window).palette.is_open() {
            self.focus_palette(window, cx);
        } else if window.window_handle() == self.main_window && self.sidebar_overlay_active() {
            self.focus_library(window, cx);
        } else if self.window_dock(window).overlay {
            self.focus_active_tool(window, cx);
        } else if let Some(pane) = self.panes.get(&self.window_focus(window)) {
            pane.focus_handle(cx).focus(window);
        }
    }
    pub(super) fn cycle_workspace_focus(&self, backwards: bool, window: &mut Window, cx: &App) {
        if backwards {
            window.focus_prev();
        } else {
            window.focus_next();
        }
        if window.window_handle() == self.main_window && self.sidebar_overlay_active() {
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

    pub(super) fn focus_active_tool(&self, window: &mut Window, cx: &App) {
        if let Some(ports) = self.active_ports(window) {
            ports.read(cx).focus(window, cx);
            return;
        }
        if let Some(commands) = self.active_commands(window) {
            commands.read(cx).focus(window, cx);
            return;
        }
        if let Some(docker) = self.active_docker(window) {
            docker.read(cx).focus_handle().focus(window);
            return;
        }
        if let Some(resources) = self.active_resources(window) {
            resources.read(cx).focus_handle().focus(window);
            return;
        }
        if let Some(files) = self.active_files(window) {
            files.read(cx).focus(window, cx);
            return;
        }
        self.window_dock(window).focus.focus(window);
    }
    pub(super) fn visible_ids(&self) -> Vec<usize> {
        if let Some(id) = self.immersive_rdp {
            return vec![id];
        }
        if let Some(id) = self.zoomed {
            return vec![id];
        }
        if self.main_ui.compact {
            return vec![self.focused];
        }
        self.tabs
            .get(self.active)
            .map(|t| t.layout.leaves())
            .unwrap_or_default()
    }
    pub(super) fn fitted_layout(&self, tab: &Tab, area: (f32, f32), cx: &App) -> PaneNode {
        let mut node = tab.layout.clone();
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
        let (tab, zoomed) = self.window_selection(window);
        if let Some(pane) = zoomed.and_then(|id| self.panes.get(&id)) {
            return pane.preferred_size(cx).0;
        }
        tab.map_or(360., |tab| {
            tab.layout
                .minimum_size(&|id| self.panes[&id].preferred_size(cx))
                .0
        })
    }
    pub(super) fn sync_visibility(&self, cx: &mut Context<Self>) {
        let mut visible = if self.dock.overlay {
            Vec::new()
        } else {
            self.visible_ids()
        };
        for host in self.detached.values() {
            if host.dock.overlay {
                continue;
            }
            if let Some(tab) = host.tabs.get(host.active) {
                if let Some(id) = (host.immersive || host.ui.compact)
                    .then_some(tab.focused)
                    .or(host.zoomed)
                {
                    visible.push(id)
                } else {
                    visible.extend(tab.layout.pane_ids());
                }
            }
        }
        for (id, pane) in &self.panes {
            pane.set_visible(!self.lock_screen.locked && visible.contains(id), cx);
        }
    }
    pub(super) fn focus_pane(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus_detached_pane(id, window, cx) {
            return;
        }
        if window.window_handle() != self.main_window {
            self.in_pane_window(id, window, cx, move |ws, window, cx| {
                ws.focus_pane(id, window, cx)
            });
            return;
        }
        let Some(tab) = self.tabs.iter().position(|tab| tab.layout.contains(id)) else {
            return;
        };
        if self.focused != id {
            self.release_rdp_control(cx);
        }
        if self.zoomed.is_some() {
            self.zoomed = Some(id);
        }
        self.focused = id;
        self.tabs[tab].focused = id;
        self.sidebar_overlay_requested = false;
        self.set_active(tab, window, cx);
    }
    pub(super) fn set_active(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.show_tab(index, window, cx);
        if let Some(tab) = self.tabs.get(self.active) {
            self.tab_history.visit(tab.id);
        }
    }

    pub(super) fn show_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let requested = self
            .tabs
            .get(index.min(self.tabs.len().saturating_sub(1)))
            .map(|tab| tab.id);
        let reveal_group = requested != self.tabs.get(self.active).map(|tab| tab.id)
            || self
                .tabs
                .get(index)
                .is_some_and(|tab| !tab.layout.contains(self.focused));
        self.regroup_tabs();
        let index = requested
            .and_then(|id| self.tabs.iter().position(|tab| tab.id == id))
            .unwrap_or(0);
        if self.active != index.min(self.tabs.len().saturating_sub(1)) {
            self.release_rdp_control(cx);
        }
        if self.lock_screen.locked {
            self.active = index.min(self.tabs.len().saturating_sub(1));
            self.sync_visibility(cx);
            return;
        }
        if self.tabs.is_empty() {
            self.zoomed = None;
            self.dock.overlay = false;
            window.set_window_title("RustTerm");
            cx.notify();
            return;
        }
        self.active = index.min(self.tabs.len() - 1);
        if reveal_group {
            self.expand_active_tab_group();
        }
        let tab = &self.tabs[self.active];
        window.set_window_title(&format!("{} — RustTerm", self.workspace_tab_title(tab)));
        let ids = tab.layout.leaves();
        if self.zoomed.is_some_and(|id| !ids.contains(&id)) {
            self.zoomed = None;
        }
        self.focused = if ids.contains(&tab.focused) {
            tab.focused
        } else {
            ids[0]
        };
        self.tabs[self.active].focused = self.focused;
        self.acknowledge_command(self.focused);
        let layout = WorkspaceLayout::new(
            f32::from(
                WindowFrame::new(window)
                    .content_size(window.viewport_size())
                    .width,
            ),
            &self.config.settings,
            self.sidebar_overlay_requested,
            self.preferred_content_width(window, cx),
            self.utility_is_open(),
        );
        if !layout.files_docked && self.dock.tool_for(self.focused).is_none() {
            // A narrow tool covers the terminal. Reveal the session the user switched to.
            self.dock.close();
        }
        self.dock.overlay = self.utility_is_open() && !layout.files_docked;
        self.follow_dock_tool(window, cx);
        self.sync_resources(window, cx);
        self.sync_docker(window, cx);
        self.sync_visibility(cx);
        self.restore_focus(window, cx);
        cx.notify();
    }
    pub(super) fn input_composing(&self, window: &Window, cx: &App) -> bool {
        self.active_ports(window)
            .is_some_and(|ports| ports.read(cx).input_composing(cx))
            || self
                .active_docker(window)
                .is_some_and(|view| view.read(cx).input_composing(cx))
            || (self.modal_in(window).is_some() && self.ui_for(window).dialog.composing(cx))
            || (window.window_handle() == self.main_window
                && (self.session_filter.read(cx).is_composing()
                    || self.library_search.query.read(cx).is_composing()))
            || self
                .panes
                .get(&self.window_focus(window))
                .is_some_and(|pane| pane.input_composing(cx))
            || self.active_files(window).is_some_and(|files| {
                files.read(cx).owns_focus(window, cx) && files.read(cx).input_composing(cx)
            })
    }
    pub(super) fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.lock_screen.locked
            || self.modal_in(window).is_some()
            || self.input_composing(window, cx)
            || self.window_state.prompts.is_busy()
        {
            return;
        }
        let had_tool = self.utility_is_open();
        self.dock.close();
        self.release_rdp_control(cx);
        self.sync_resources(window, cx);
        self.sync_docker(window, cx);
        self.sync_visibility(cx);
        let layout = WorkspaceLayout::new(
            f32::from(
                WindowFrame::new(window)
                    .content_size(window.viewport_size())
                    .width,
            ),
            &self.config.settings,
            self.sidebar_overlay_requested,
            self.preferred_content_width(window, cx),
            self.utility_is_open(),
        );
        if !layout.sidebar_fits {
            self.sidebar_overlay_requested = had_tool || !self.sidebar_overlay_requested;
            if self.sidebar_overlay_requested {
                self.focus_library(window, cx);
            } else {
                self.restore_focus(window, cx);
            }
        } else {
            self.config.settings.sidebar_visible =
                had_tool || !self.config.settings.sidebar_visible;
            if self.config.settings.sidebar_visible {
                self.focus_library(window, cx);
            } else {
                self.restore_focus(window, cx);
            }
            self.save(cx);
        }
        cx.notify();
    }
    pub(super) fn toggle_zoom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.lock_screen.locked
            || self.modal_in(window).is_some()
            || self.input_composing(window, cx)
            || self.window_state.prompts.is_busy()
        {
            return;
        }
        let (zoomed, tab) =
            if let Some(host) = self.detached.get_mut(&window.window_handle().window_id()) {
                (&mut host.zoomed, host.tabs.get(host.active))
            } else {
                (&mut self.zoomed, self.tabs.get(self.active))
            };
        let Some(tab) = tab else { return };
        if zoomed.take().is_none() && tab.layout.is_split() {
            *zoomed = Some(tab.focused);
        }
        self.sync_visibility(cx);
        self.restore_focus(window, cx);
        cx.notify();
    }
    pub(super) fn can_split_target(&self, target: usize, axis: Axis, cx: &App) -> bool {
        let Some(pane) = self.panes.get(&target) else {
            return false;
        };
        let (active, ui, zoomed) = match self
            .tab_host_for_pane(target)
            .and_then(|id| self.detached.get(&id))
        {
            Some(host) => (host.tabs.get(host.active), &host.ui, host.zoomed),
            None => (self.tabs.get(self.active), &self.main_ui, self.zoomed),
        };
        if zoomed.is_none() && !ui.compact {
            return pane.can_split(axis, cx);
        }
        let Some(size) = active.and_then(|tab| {
            self.fitted_layout(tab, ui.area, cx)
                .pane_size(target, ui.area)
        }) else {
            return false;
        };
        let minimum = pane.minimum_size(cx);
        match axis {
            Axis::Horizontal => size.0 >= 2. * minimum.0 + 5. && size.1 >= minimum.1,
            Axis::Vertical => size.1 >= 2. * minimum.1 + 5. && size.0 >= minimum.0,
        }
    }
    pub(super) fn finish_drag(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            self.ui_for_mut(window).dragging.take(),
            Some(DragTarget::Panel { .. })
        ) {
            self.save(cx);
        }
        if let Some(Pane::Terminal(terminal)) = self.panes.get(&self.window_focus(window)) {
            terminal.update(cx, |view, cx| {
                view.drag_selection(event.position, true, window, cx)
            });
        }
    }

    pub(super) fn drag_resize(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(DragTarget::Panel {
            panel,
            start_x,
            start_width,
        }) = self.ui_for(window).dragging
        {
            let viewport = WindowFrame::new(window).content_size(window.viewport_size());
            let available = WorkspaceLayout::dock_space(
                f32::from(viewport.width),
                self.preferred_content_width(window, cx),
            );
            let width = panel.resized_width(
                start_width,
                f32::from(event.position.x - start_x),
                available,
            );
            match panel {
                DockPanel::Connections => self.config.settings.sidebar_width = width,
                DockPanel::Tools => self.config.settings.files_width = width,
            }
            cx.notify();
            return;
        }
        if let Some(DragTarget::Split(id)) = self.ui_for(window).dragging
            && let Some(&(axis, bounds)) = self.ui_for(window).split_bounds.get(&id)
        {
            let ratio = match axis {
                Axis::Horizontal => {
                    f32::from(event.position.x - bounds.left()) / f32::from(bounds.size.width)
                }
                Axis::Vertical => {
                    f32::from(event.position.y - bounds.top()) / f32::from(bounds.size.height)
                }
            };
            let leaf = |id| self.panes[&id].minimum_size(cx);
            let host = window.window_handle().window_id();
            let tab = if let Some(host) = self.detached.get_mut(&host) {
                host.tabs.get_mut(host.active)
            } else {
                self.tabs.get_mut(self.active)
            };
            if let Some(tab) = tab {
                let extent = f32::from(match axis {
                    Axis::Horizontal => bounds.size.width,
                    Axis::Vertical => bounds.size.height,
                });
                tab.layout.set_ratio(id, ratio, extent, &leaf);
            }
            cx.notify();
        }
        let focused = self
            .detached_active_pane(window.window_handle().window_id())
            .unwrap_or(self.focused);
        if let Some(Pane::Terminal(p)) = self.panes.get(&focused) {
            p.update(cx, |p, cx| {
                p.drag_selection(event.position, false, window, cx)
            });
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
                    this.ui_for_mut(window).dragging = Some(DragTarget::Panel {
                        panel,
                        start_x: event.position.x,
                        start_width: width,
                    });
                    cx.stop_propagation();
                }),
            )
            .into_any_element()
    }
    pub(super) fn render_pane_switcher(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut strip = div()
            .id("compact-pane-switcher")
            .debug_selector(|| "compact-pane-switcher".into())
            .track_focus(&self.ui_for(window).switcher)
            .h(px(ui::TITLE_HEIGHT))
            .flex_shrink_0()
            .flex()
            .items_center()
            .overflow_x_scroll()
            .map(ui::preserve_scroll_axes)
            .bg(rgb(ui::colors().surface))
            .border_b_1()
            .border_color(rgb(ui::colors().border));
        let (tabs, active) = self.window_tabs(window.window_handle().window_id());
        if let Some(tab) = tabs.get(active) {
            for (position, id) in tab.layout.pane_ids().enumerate() {
                let Some(profile) = self.pane_profiles.get(&id) else {
                    continue;
                };
                let glyph = ui::Icon::for_connection(&profile.connection);
                strip = strip.child(
                    div()
                        .id(("compact-pane", id))
                        .debug_selector(move || format!("compact-pane-{position}"))
                        .tooltip(ui::hint(self.pane_display_name(id).unwrap_or_default()))
                        .tab_index(0)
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
                        .focus(|d| d.bg(rgb(ui::colors().selected)))
                        .hover(|d| d.bg(rgb(ui::colors().hover)))
                        .child(ui::icon(glyph))
                        .child(self.session_label(id, &profile.name))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.focus_pane(id, window, cx);
                        }))
                        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                this.focus_pane(id, window, cx);
                                window.prevent_default();
                                cx.stop_propagation();
                            }
                        })),
                );
            }
        }
        ui::scrollable(strip, None).into_any_element()
    }
    pub(super) fn render_node(
        &self,
        node: &PaneNode,
        size: (f32, f32),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match node {
            PaneNode::Leaf(id) => div()
                .relative()
                .size_full()
                .min_w_0()
                .min_h_0()
                .child(self.panes[id].element(size, cx))
                .children(self.render_reconnect_progress(*id, cx))
                .into_any_element(),
            PaneNode::Split {
                id,
                axis,
                ratio,
                first,
                second,
            } => {
                let id = *id;
                let axis = *axis;
                let weak = cx.weak_entity();
                let (first_size, second_size) = match axis {
                    Axis::Horizontal => (
                        (size.0 * ratio, size.1),
                        ((size.0 * (1. - ratio) - 5.).max(0.), size.1),
                    ),
                    Axis::Vertical => (
                        (size.0, size.1 * ratio),
                        (size.0, (size.1 * (1. - ratio) - 5.).max(0.)),
                    ),
                };
                let first = self.render_node(first, first_size, cx);
                let second = self.render_node(second, second_size, cx);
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
                                d.w(px(5.)).h_full().cursor(CursorStyle::ResizeLeftRight)
                            })
                            .when(axis == Axis::Vertical, |d| {
                                d.h(px(5.)).w_full().cursor(CursorStyle::ResizeUpDown)
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    this.ui_for_mut(window).dragging = Some(DragTarget::Split(id));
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
    (extent >= first + second + 5. && cross >= cross_min).then(|| {
        // Clamp in pixels before normalizing: subtracting two normalized
        // fractions can invert the bounds at an exact minimum-size fit.
        (extent * 0.5).clamp(first, (extent - second - 5.).max(first)) / extent
    })
}

#[cfg(test)]
mod tests {
    use super::*;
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
