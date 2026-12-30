use super::{Workspace, layout::DividerDrag, menus::Menu};
use crate::app::layout::{DockPanel, PaneNode, WorkspaceLayout};
use crate::app::pane::Pane;
use crate::app::ui;
use crate::app::window_frame::WindowFrame;
use gpui::prelude::*;
use gpui::{
    Context, KeyDownEvent, MouseButton, MouseMoveEvent, Window, canvas, div, px, rgb, rgba,
};
use rustterm::i18n::messages as i18n_key;
use rustterm::i18n::tr;

/// Per-frame geometry for both the primary and detached session surfaces.
pub(super) struct SessionLayout {
    panels: WorkspaceLayout,
    dock: Option<(DockPanel, f32)>,
    tool_width: Option<f32>,
    pub area: (f32, f32),
    single: Option<usize>,
    compact: bool,
}

impl SessionLayout {
    pub(super) fn dock_width(&self) -> Option<f32> {
        self.dock.map(|(_, width)| width)
    }
}

impl Workspace {
    pub(super) fn panel_layout(
        &self,
        window: &Window,
        tools: bool,
        cx: &gpui::App,
    ) -> WorkspaceLayout {
        let content = WindowFrame::new(window).content_size(window.viewport_size());
        let ui = self.ui_for(window);
        let mut panels = ui.panels;
        if let Some(drag) = ui.dragging {
            drag.apply_panel(&mut panels);
        }
        WorkspaceLayout::new(
            content.width.into(),
            &panels,
            window.window_handle() == self.primary.state.handle && self.sidebar_overlay_requested,
            self.preferred_content_width(window, cx),
            tools,
        )
    }

    pub(super) fn session_layout(
        &self,
        window: &Window,
        immersive: bool,
        cx: &gpui::App,
    ) -> SessionLayout {
        let main = window.window_handle() == self.primary.state.handle;
        let content = WindowFrame::new(window).content_size(window.viewport_size());
        let width = f32::from(content.width);
        let tools = !immersive && self.window_dock(window).tool().is_some();
        let mut panels = self.panel_layout(window, tools, cx);
        if !main || immersive {
            panels.sidebar_visible = false;
            panels.sidebar_inline = false;
        }
        let dock = if panels.sidebar_inline {
            Some((DockPanel::Connections, panels.sidebar_width))
        } else if tools && panels.files_docked {
            Some((DockPanel::Tools, panels.files_width))
        } else {
            None
        };
        let available =
            width - dock.map_or(0., |(_, width)| width + WorkspaceLayout::DIVIDER_WIDTH);
        let mut height = f32::from(content.height);
        if !immersive {
            height -= ui::TITLE_HEIGHT + ui::STATUS_HEIGHT;
        }
        let host = self.host(window);
        let compact = !immersive
            && host.selected().is_some_and(|tab| {
                if tab.zoomed || !tab.layout.is_split() {
                    return false;
                }
                let minimum = tab
                    .layout
                    .minimum_size(&|id| self.panes[&id].minimum_size(cx));
                available < minimum.0 || height < minimum.1
            });
        let single = host.single_pane(immersive, compact);
        if compact {
            height -= ui::TITLE_HEIGHT;
        }
        if single.is_some_and(|id| matches!(self.panes.get(&id), Some(Pane::Terminal(_)))) {
            height -= ui::PANE_HEADER_HEIGHT;
        }
        SessionLayout {
            tool_width: tools.then_some(panels.files_width.min(width)),
            panels,
            dock,
            compact,
            single,
            area: (available.max(0.), height.max(0.)),
        }
    }

    pub(super) fn render_session_area(
        &mut self,
        layout: &SessionLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let state = self.ui_for_mut(window);
        #[cfg(test)]
        {
            state.renders += 1;
        }
        let lost_focus =
            state.compact && !layout.compact && state.switcher.contains_focused(window, cx);
        state.area = layout.area;
        state.split_bounds.clear();
        // A release belongs only to the divider still visible in this layout.
        state.dragging.take_if(|drag| match drag {
            DividerDrag::Panel { panel, .. } => layout.dock.map(|(dock, _)| dock) != Some(*panel),
            DividerDrag::Split { .. } => layout.single.is_some(),
        });
        if state.compact != layout.compact {
            state.compact = layout.compact;
            state.dragging = None;
            self.sync_visibility(cx);
        }
        let splits = match layout.single.and_then(|id| self.panes.get(&id)) {
            Some(Pane::Terminal(_)) | None => self.split_layout(window, cx),
            Some(_) => None,
        };
        self.sync_pane_chrome(window, layout.single, splits.as_ref(), cx);
        self.sync_tool_overlay(
            layout.tool_width.is_some(),
            layout.panels.files_docked,
            window,
            cx,
        );
        if lost_focus {
            self.activate_pane(window, cx);
        }
        let header = layout.single.and_then(|id| match self.panes.get(&id)? {
            Pane::Terminal(view) => Some(view.update(cx, |view, cx| view.external_header(cx))),
            _ => None,
        });
        let (tabs, active) = self.window_tabs(window.window_handle().window_id());
        let node = layout
            .single
            .map(PaneNode::Leaf)
            .or_else(|| splits.map(|s| s.tree));
        let content =
            node.as_ref()
                .map(|node| self.render_node(node, layout.area, window, cx))
                .unwrap_or_else(|| {
                    ui::empty_state(ui::Icon::Terminal, tr(
                i18n_key::WORKSPACE_SELECT_A_CONNECTION_PROFILE_OR_CREATE_A_LOCAL_TERMINAL,
            )).size_full().into_any_element()
                });
        let detached = window.window_handle() != self.primary.state.handle;
        let previewing = self.host(window).history.preview().is_some();
        let weak = cx.weak_entity();
        let terminal = div()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .when(detached, |d| d.debug_selector(|| "detached-content".into()))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        super::chrome::tab_drag::begin_area(window, cx);
                        let _ = weak.update(cx, |this, _| {
                            this.ui_for_mut(window).area =
                                (f32::from(bounds.size.width), f32::from(bounds.size.height));
                        });
                    },
                    move |bounds, _, window, _| {
                        if previewing {
                            super::tab_history::capture_preview_gestures(bounds, window);
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
            .child(content)
            .children(super::chrome::tab_drag::detach_preview(window, cx));
        let surface = div().relative().flex().flex_1().min_w_0().min_h_0().child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .when(layout.compact, |d| {
                    d.child(self.render_pane_switcher(window, cx))
                })
                .relative()
                .children(self.render_gateway_issue(window, cx))
                .children(header)
                .child(terminal)
                .when_some(
                    layout
                        .single
                        .filter(|_| tabs.get(active).is_some_and(|tab| !tab.layout.is_split())),
                    |surface, id| {
                        surface.child(super::chrome::tab_drag::pane_site(id, self, window, cx))
                    },
                ),
        );
        self.compose_dock(surface, layout.dock, layout.tool_width, window, cx)
    }
}

impl gpui::Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !window.is_window_active() || self.lock_screen.locked || self.modal_saving {
            self.settings_position.grab = None;
        }
        let frame = WindowFrame::new(window);
        let rendering = ui::RenderPolicy::for_window(window, cx);
        frame.configure(window);
        self.sync_session_panels(window, cx);
        #[cfg(any(windows, target_os = "linux"))]
        {
            let layout = self.fullscreen_monitor_layout(window, cx);
            #[cfg(windows)]
            if self.primary.state.handle.downcast::<Self>().is_some() {
                self.window_placement
                    .sync_fullscreen(layout.as_ref(), window, cx);
            }
            #[cfg(target_os = "linux")]
            self.primary
                .state
                .visibility
                .set_fullscreen_layout(layout.as_ref());
        }
        if self.lock_screen.locked {
            self.command_notices.clear();
            return frame.wrap(self.render_locked(window, cx), window, rendering);
        }
        self.schedule_git_sync(cx);
        self.schedule_workspace_persistence(cx);
        self.bind_modal(window, cx);
        let immersive = self.sync_desktop_mode(window, cx);
        let surface = self.session_layout(window, immersive, cx);
        let layout = &surface.panels;
        if layout.sidebar_fits {
            self.sidebar_overlay_requested = false;
        }
        let sidebar_loses_focus = self.sidebar_visible
            && !layout.sidebar_visible
            && self.sidebar_focus.contains_focused(window, cx);
        self.sidebar_visible = layout.sidebar_visible;
        let lost_trigger = match self.menu_in(window) {
            Some(Menu::Create | Menu::ConnectionType | Menu::Profile(_) | Menu::Group(_)) => {
                !self.sidebar_visible
            }
            _ => false,
        };
        if lost_trigger {
            self.dismiss_menu(window, cx);
        }
        let workspace = self.render_session_area(&surface, window, cx);
        if sidebar_loses_focus {
            self.leave_library(window, cx);
        }
        let toolbar = (!immersive).then(|| self.render_titlebar(window, cx));
        let footer = self.window_footer(immersive, surface.dock_width(), window, cx);
        let mut root = self
            .session_root(window, &frame, cx)
            .children(toolbar)
            .child(workspace)
            .children(footer);
        if layout.sidebar_visible && !layout.sidebar_inline {
            root = root.child(
                div()
                    .absolute()
                    .top(px(ui::TITLE_HEIGHT))
                    .bottom(px(ui::STATUS_HEIGHT))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_end()
                    .bg(rgba(0x00000066))
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.leave_library(window, cx);
                            cx.stop_propagation();
                            window.refresh();
                        }),
                    )
                    .child(
                        div()
                            .h_full()
                            .w(px(layout.sidebar_width))
                            .occlude()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(self.render_sidebar(window, cx)),
                    ),
            );
        }
        if let Some(menu) = self.render_menu(window, cx) {
            root = root.child(menu);
        }
        if let Some(modal) = self.render_modal(window, cx) {
            root = root.child(modal);
        }
        if self.modal_saving {
            root = root.child(
                div()
                    .absolute()
                    .inset_0()
                    .occlude()
                    .track_focus(&self.primary.ui.dialog.focus)
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgba((ui::colors().bg << 8) | 0xdd))
                    .map(|d| frame.rounded(d))
                    .child(tr(i18n_key::WORKSPACE_SAVING_CHANGES)),
            );
        }
        if self.closing {
            root = root.child(
                div()
                    .absolute()
                    .inset_0()
                    .occlude()
                    .track_focus(&self.primary.ui.dialog.focus)
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgba((ui::colors().bg << 8) | 0xee))
                    .map(|d| frame.rounded(d))
                    .child(tr(
                        i18n_key::WORKSPACE_CLOSING_CONNECTIONS_AND_SAVING_SETTINGS,
                    )),
            );
        }
        if let Some(status) = self.recovery_status() {
            root = root.child(
                div()
                    .absolute()
                    .occlude()
                    .capture_any_mouse_down(
                        cx.listener(|this, _, _, cx| this.release_rdp_control(cx)),
                    )
                    .bottom(px(ui::STATUS_HEIGHT + 8.))
                    .right(px(12.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .bg(rgb(ui::colors().raised))
                    .border_1()
                    .border_color(rgb(ui::colors().border))
                    .child(status)
                    .child(
                        ui::text_button(
                            "cancel-workspace-recovery",
                            i18n_key::CONNECTIONS_STOP,
                            ui::ButtonStyle::Neutral,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.cancel_workspace_recovery(window, cx)
                        })),
                    ),
            );
        }
        if self.ui_for(window).palette.is_open() && self.active_authentication(window, cx).is_none()
        {
            root = root.child(self.render_palette(window, cx));
        }
        if let Some(prompt) = self.probe_authentication(cx) {
            root = root.child(prompt.clone());
        }
        frame.wrap(root, window, rendering)
    }
}

impl Workspace {
    pub(super) fn input_root(&self, window: &Window, cx: &gpui::App) -> gpui::Div {
        let host = self.host(window);
        let navigation = self.navigation_keys.clone();
        let shortcuts = host.state.shortcuts.clone();
        // A native prompt may receive key-up. A switch between session
        // windows, however, must keep the navigation press alive.
        if cx.compositor_name() == "X11" {
            if !window.is_window_active() || !host.ui.root.contains_focused(window, cx) {
                shortcuts.clear();
            }
            if cx.active_window().is_none() {
                navigation.clear();
            }
        }
        div()
            .track_focus(&host.ui.root)
            .capture_key_up(move |event, _, _| {
                let key = &event.keystroke.key;
                navigation.release(key);
                shortcuts.release(key);
            })
    }

    pub(super) fn session_root(
        &self,
        window: &Window,
        frame: &WindowFrame,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let host = self.host(window);
        // The window chrome, dock and these panes each paint their own
        // opaque surface. Keep the backdrop for empty and mixed layouts.
        let mut panes = host.visible_ids().peekable();
        let paint_background = !host.state.rendering(cx).avoid_overdraw()
            || panes.peek().is_none()
            || panes
                .any(|id| !matches!(self.panes.get(&id), Some(Pane::Terminal(_) | Pane::Rdp(_))));
        self.input_root(window, cx)
            .on_modifiers_changed(cx.listener(
                |this, event: &gpui::ModifiersChangedEvent, window, cx| {
                    if !event.modifiers.control {
                        this.commit_tab_switch(window, cx);
                    }
                },
            ))
            .capture_key_down(ui::root_key_listener(cx, Self::workspace_shortcuts))
            .capture_any_mouse_down(cx.listener(|this, _, window, cx| {
                if this.lock_screen.locked {
                    cx.stop_propagation();
                } else {
                    this.cancel_tab_switch(window);
                    this.remember_pane_input(window, cx);
                }
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .when(paint_background, |root| root.bg(rgb(ui::colors().bg)))
            .map(|d| frame.rounded(d))
            .overflow_hidden()
            .text_color(rgb(ui::colors().text))
            .font_family(".SystemUIFont")
            .text_size(px(13.))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                this.drag_resize(event, window, cx)
            }))
            // A divider owns its release even over a child that consumes mouse-up.
            .capture_any_mouse_up(cx.listener(Self::release_divider))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::release_divider))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::finish_selection))
            .on_key_down(cx.listener(Self::window_key))
            .child(self.activity_listener(cx))
    }

    pub(super) fn sync_desktop_mode(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let focused = self.window_focus(window);
        let immersive = window.is_fullscreen()
            && matches!(self.panes.get(&focused), Some(Pane::Rdp(view)) if view.read(cx).has_desktop());
        let changed =
            std::mem::replace(&mut self.host_mut(window).immersive, immersive) != immersive;
        if changed {
            self.sync_visibility(cx);
        }
        if immersive {
            if !matches!(self.menu_in(window), Some(Menu::Notices(_))) {
                self.dismiss_menu(window, cx);
            }
            self.sync_desktop_sessions(window, cx);
        }
        immersive
    }

    pub(super) fn window_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let main = window.window_handle() == self.primary.state.handle;
        if self.rdp_captures_keyboard(window, cx) {
            return;
        }
        if self.closing || (main && self.modal_saving) {
            cx.stop_propagation();
            return;
        }
        if self.ui_for(window).palette.is_open() || self.active_authentication(window, cx).is_some()
        {
            return;
        }
        if main && self.sidebar_key(event, window, cx) {
            return;
        }
        let modifiers = event.keystroke.modifiers;
        if main
            && event.keystroke.key == "escape"
            && !modifiers.modified()
            && self
                .session_filter
                .read(cx)
                .focus_handle()
                .is_focused(window)
            && !self.session_filter.read(cx).is_composing()
        {
            if !event.is_held {
                self.escape_connection_filter(window, cx);
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if self.modal_key(event, window, cx) {
            return;
        }
        // Terminal views consume their own Tab key. Unconsumed Tab in
        // chrome, forms and database views follows the focus order.
        if event.keystroke.key == "tab"
            && self.modal_in(window).is_none()
            && !modifiers.control
            && !modifiers.alt
            && !modifiers.platform
            && !self.input_composing(window, cx)
        {
            self.cycle_workspace_focus(modifiers.shift, window, cx);
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    pub(super) fn sync_session_panels(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_window_active() {
            let host = self.host_mut(window);
            host.history.cancel();
            host.ui.dragging = None;
            self.dismiss_menu(window, cx);
        }
        self.present_pane(window, cx);
        self.sync_dock_tool(window, cx);
        self.sync_resources(window, cx);
        // Transfer focus from an explicitly opened placeholder once the SSH channel is ready.
        if self.window_dock(window).tool().is_some()
            && self.window_dock(window).focus.is_focused(window)
            && self.modal_in(window).is_none()
            && !self.ui_for(window).palette.is_open()
            && !self.primary.state.prompts.is_blocked()
            && !self.host_state(window).prompts.is_busy()
            && self.active_authentication(window, cx).is_none()
        {
            self.focus_active_tool(window, cx);
        }
    }

    pub(super) fn sync_tool_overlay(
        &mut self,
        panel_open: bool,
        docked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let utility_overlay = panel_open && !docked;
        if self.window_dock(window).overlay != utility_overlay {
            let was_overlay = self.window_dock(window).overlay;
            self.window_dock_mut(window).overlay = utility_overlay;
            self.sync_visibility(cx);
            if (utility_overlay
                && !self.window_dock(window).focus.contains_focused(window, cx)
                && self.modal_in(window).is_none()
                && !self.ui_for(window).palette.is_open()
                && self.active_authentication(window, cx).is_none()
                && !self.host_state(window).prompts.is_busy())
                || (was_overlay && !panel_open)
            {
                self.restore_focus(window, cx);
            }
        }
    }

    pub(super) fn compose_dock(
        &mut self,
        mut workspace: gpui::Div,
        dock: Option<(DockPanel, f32)>,
        tool_width: Option<f32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let width = tool_width.unwrap_or_default();
        let mut utility_panel =
            tool_width.and_then(|width| self.render_utility_panel(width, window, cx));
        if let Some((panel, width)) = dock {
            let content = match panel {
                DockPanel::Connections => Some(self.render_sidebar(window, cx)),
                DockPanel::Tools => utility_panel.take(),
            };
            workspace = workspace.child(self.panel_divider(panel, width, cx)).child(
                div()
                    .w(px(width))
                    .h_full()
                    .flex_shrink_0()
                    .children(content),
            );
        }
        if let Some(panel) = utility_panel.take() {
            workspace = workspace.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_end()
                    .bg(rgba(0x00000055))
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.close_utility_panel(window, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        div()
                            .h_full()
                            .w(px(width))
                            .bg(rgb(ui::colors().surface))
                            .occlude()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(panel),
                    ),
            );
        }
        workspace
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn software_terminal_only_paints_one_opaque_background(app: &mut gpui::TestAppContext) {
        let (_directory, workspace, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        workspace.update_in(cx, |workspace, window, cx| {
            let frame = WindowFrame::new(window);
            assert!(matches!(
                workspace.panes.get(&workspace.primary.focused()),
                Some(Pane::Terminal(_))
            ));
            let fills_window = |workspace: &Workspace, window: &Window, cx: &Context<Workspace>| {
                workspace
                    .session_root(window, &frame, cx)
                    .style()
                    .background
                    .is_some()
            };
            assert!(fills_window(workspace, window, cx));
            ui::RenderPolicy::mark_software(window, cx);
            assert!(!fills_window(workspace, window, cx));
            workspace.split(crate::app::layout::Axis::Horizontal, window, cx);
            assert_eq!(workspace.primary.visible_ids().count(), 2);
            assert!(!fills_window(workspace, window, cx), "split terminals");
            let tabs = std::mem::take(&mut workspace.primary.tabs);
            assert!(
                fills_window(workspace, window, cx),
                "the empty state still needs its background"
            );
            workspace.primary.tabs = tabs;
        });
    }
}
