use super::*;
use crate::app::ui;
use gpui::{
    AnyElement, Decorations, KeyDownEvent, MouseButton, Render, WeakEntity, WindowControlArea, div,
    rgb,
};

pub(in crate::app::workspace) struct DetachedWindow {
    owner: WeakEntity<Workspace>,
    // GPUI performs an initial draw inside open_window, before the workspace receives the handle.
    pub(super) ready: bool,
    _changes: Subscription,
    title: String,
    #[cfg(windows)]
    placement: crate::app::window_placement::Tracker,
}

pub(in crate::app::workspace) fn content_size(window: &Window, immersive: bool) -> (f32, f32) {
    let area = WindowFrame::new(window).content_size(window.viewport_size());
    (
        f32::from(area.width),
        (f32::from(area.height) - if immersive { 0. } else { ui::TITLE_HEIGHT }).max(0.),
    )
}

impl DetachedWindow {
    pub(super) fn new(
        owner: Entity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        WindowFrame::new(window).configure(window);
        let weak = owner.downgrade();
        let id = window.window_handle().window_id();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |ws, cx| ws.request_detached_close(id, window, cx))
                .unwrap_or(true)
        });
        Self {
            owner: owner.downgrade(),
            ready: false,
            title: String::new(),
            #[cfg(windows)]
            placement: Default::default(),
            _changes: cx.observe(&owner, |_, _, cx| cx.notify()),
        }
    }

    pub(super) fn attach(
        &mut self,
        _state: &WindowState,
        _window: &Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(target_os = "linux")]
        Workspace::observe_monitor_failure(self.owner.clone(), _state, _window, cx);
        #[cfg(windows)]
        {
            let mut displays = _state.visibility.subscribe_displays();
            cx.spawn(async move |this, cx| {
                while displays.changed().await.is_ok() {
                    if this
                        .update(cx, |this, cx| {
                            if this.placement.invalidate_displays() {
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        self.ready = true;
        cx.notify();
    }
}

impl Render for DetachedWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.ready
            && let Some(owner) = self.owner.upgrade()
        {
            #[cfg(any(target_os = "linux", windows))]
            {
                let ws = owner.read(cx);
                let layout = ws.fullscreen_monitor_layout(window, cx);
                #[cfg(windows)]
                self.placement.sync_fullscreen(layout.as_ref(), window, cx);
                #[cfg(target_os = "linux")]
                if let Some(host) = ws.detached.get(&window.window_handle().window_id()) {
                    host.state.visibility.set_fullscreen_layout(layout.as_ref());
                }
            }
            return owner.update(cx, |ws, cx| ws.render_detached(window, &mut self.title, cx));
        }
        div()
            .size_full()
            .bg(rgb(ui::colors().bg))
            .into_any_element()
    }
}

impl Workspace {
    #[cfg(any(target_os = "linux", windows))]
    fn fullscreen_monitor_view(
        &self,
        window: &Window,
    ) -> Option<&Entity<crate::app::rdp_view::RdpView>> {
        if !window.is_fullscreen() || self.lock_screen.locked {
            return None;
        }
        let host = window.window_handle().window_id();
        let focused = if host == self.main_window.window_id() {
            self.focused
        } else {
            self.detached_active_pane(host)?
        };
        match self.panes.get(&focused)? {
            Pane::Rdp(view) => Some(view),
            _ => None,
        }
    }

    #[cfg(any(target_os = "linux", windows))]
    pub(in crate::app::workspace) fn fullscreen_monitor_layout(
        &self,
        window: &Window,
        cx: &App,
    ) -> Option<std::sync::Arc<rustterm::rdp::monitors::PhysicalLayout>> {
        self.fullscreen_monitor_view(window)?
            .read(cx)
            .physical_layout()
            .cloned()
    }

    #[cfg(target_os = "linux")]
    pub(in crate::app::workspace) fn observe_monitor_failure(
        owner: WeakEntity<Self>,
        state: &WindowState,
        window: &Window,
        cx: &App,
    ) {
        if cx.compositor_name() != "X11" {
            return;
        }
        let mut failures = state.visibility.subscribe_fullscreen_failure();
        window
            .spawn(cx, async move |cx| {
                while failures.changed().await.is_ok() {
                    let Some(layout) = failures.borrow_and_update().clone() else {
                        continue;
                    };
                    if cx
                        .update(|window, cx| {
                            let workspace = owner.upgrade()?;
                            let view = workspace.read(cx).fullscreen_monitor_view(window)?.clone();
                            if view
                                .read(cx)
                                .physical_layout()
                                .is_some_and(|current| std::sync::Arc::ptr_eq(current, &layout))
                            {
                                view.update(cx, |view, cx| view.monitor_failure(window, cx));
                            }
                            Some(())
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
    }
    fn detached_titlebar(
        &self,
        host: &DetachedTabs,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let mut strip = div()
            .id("detached-tab-strip")
            .relative()
            .h_full()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .overflow_x_scroll();
        for tab in &host.tabs {
            strip = strip.child(self.render_workspace_tab(tab, None, cx));
        }
        let custom =
            cfg!(windows) || matches!(window.window_decorations(), Decorations::Client { .. });
        let filler = div()
            .id("detached-window-drag-area")
            .min_w(px(32.))
            .flex_1()
            .h_full()
            .when(custom, |el| {
                el.window_control_area(WindowControlArea::Drag)
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::caption_mouse_down))
            });
        let strip = super::super::chrome::tab_drag::strip(strip.child(filler));
        let bar = div()
            .id("detached-window-titlebar")
            .h(px(ui::TITLE_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .bg(rgb(ui::colors().chrome))
            .border_b_1()
            .border_color(rgb(ui::colors().border))
            .child(strip);
        if custom {
            self.add_window_controls(bar, window, cx).into_any_element()
        } else {
            bar.into_any_element()
        }
    }

    fn detached_shortcuts(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.note_activity();
        let id = window.window_handle().window_id();
        let Some(focused) = self.detached_active_pane(id) else {
            return;
        };
        if matches!(self.panes.get(&focused), Some(Pane::Rdp(view)) if view.read(cx).captures_keyboard())
        {
            return;
        }
        if Self::is_lock_shortcut(event) {
            let owner = cx.weak_entity();
            let main = self.main_window;
            cx.defer(move |cx| {
                let _ = main.update(cx, |_, w, cx| {
                    let _ = owner.update(cx, |ws, cx| {
                        w.activate_window();
                        ws.lock_workspace(w, cx);
                    });
                });
            });
        } else if super::super::palette::is_reconnect_shortcut(&event.keystroke)
            && let Some(Pane::Terminal(view)) = self.panes.get(&focused)
        {
            if !event.is_held
                && !self.window_state.prompts.is_busy()
                && !view.read(cx).input_composing(cx)
            {
                view.update(cx, |view, cx| view.reconnect_ended(None, window, cx));
            }
        } else {
            let modifiers = event.keystroke.modifiers;
            if event.keystroke.key != "tab"
                || !modifiers.control
                || modifiers.platform
                || modifiers.alt
                || self.window_state.prompts.is_busy()
                || self
                    .panes
                    .get(&focused)
                    .is_some_and(|pane| pane.input_composing(cx))
            {
                return;
            }
            let Some(host) = self.detached.get_mut(&id) else {
                return;
            };
            let next = match self.config.settings.tab_switch_order {
                rustterm::config::TabSwitchOrder::TabBar => {
                    tab_history::adjacent(host.active, host.tabs.len(), modifiers.shift)
                }
                rustterm::config::TabSwitchOrder::RecentlyUsed => host
                    .tabs
                    .get(host.active)
                    .and_then(|tab| host.history.step(tab.id, modifiers.shift))
                    .and_then(|id| host.tabs.iter().position(|tab| tab.id == id)),
            };
            if let Some(index) = next {
                host.active = index;
                host.zoomed = None;
                if let Some(pane) = self.panes.get(&host.tabs[index].focused) {
                    pane.focus_handle(cx).focus(window);
                }
                self.sync_visibility(cx);
                cx.notify();
            }
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn render_detached(
        &mut self,
        window: &mut Window,
        last_title: &mut String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = window.window_handle().window_id();
        let frame = WindowFrame::new(window);
        frame.configure(window);
        if self.lock_screen.locked {
            if last_title != "RustTerm" {
                window.set_window_title("RustTerm");
                "RustTerm".clone_into(last_title);
            }
            let main = self.main_window;
            let mask = div()
                .id("detached-locked")
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgb(ui::colors().bg))
                .child(
                    ui::text_button(
                        "unlock-detached",
                        i18n_key::SETTINGS_UNLOCK,
                        ui::ButtonStyle::Primary,
                    )
                    .on_click(move |_, _, cx| {
                        let _ = main.update(cx, |_, w, _| w.activate_window());
                    }),
                );
            return frame.wrap(mask, window);
        }
        let Some(host) = self.detached.get(&id) else {
            return div().into_any_element();
        };
        let Some(tab) = host.tabs.get(host.active) else {
            return div().into_any_element();
        };
        let focused = tab.focused;
        let immersive = window.is_fullscreen()
            && matches!(self.panes.get(&focused), Some(Pane::Rdp(view)) if view.read(cx).has_desktop());
        let title = format!("{} — RustTerm", self.workspace_tab_title(tab));
        if title != *last_title {
            window.set_window_title(&title);
            *last_title = title;
        }
        let toolbar = (!immersive).then(|| self.detached_titlebar(host, window, cx));
        let mut node = if immersive {
            Some(focused)
        } else {
            host.zoomed
        }
        .map(PaneNode::Leaf)
        .unwrap_or_else(|| tab.layout.clone());
        let area = content_size(window, immersive);
        node.fit(area, &|pane| self.panes[&pane].minimum_size(cx));
        if immersive {
            self.sync_desktop_sessions(window, cx);
        }
        let body = self.render_node(&node, area, cx);
        let root = div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(ui::colors().bg))
            .text_color(rgb(ui::colors().text))
            .font_family(".SystemUIFont")
            .text_size(px(13.))
            .children(toolbar)
            .capture_any_mouse_down(cx.listener(|ws, _, _, _| ws.note_activity()))
            .capture_key_down(
                cx.listener(|ws, event, window, cx| ws.detached_shortcuts(event, window, cx)),
            )
            .on_modifiers_changed(cx.listener(
                move |ws, event: &gpui::ModifiersChangedEvent, _, _| {
                    if !event.modifiers.control
                        && let Some(host) = ws.detached.get_mut(&id)
                    {
                        host.history.finish();
                    }
                },
            ))
            .on_mouse_move(cx.listener(|ws, event, window, cx| ws.drag_resize(event, window, cx)))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |ws, event: &gpui::MouseUpEvent, window, cx| {
                    ws.dragging = None;
                    if let Some(Pane::Terminal(view)) = ws.panes.get(&focused) {
                        view.update(cx, |view, cx| {
                            view.drag_selection(event.position, true, window, cx)
                        });
                    }
                }),
            )
            .child(div().flex_1().min_h_0().min_w_0().child(body));
        frame.wrap(root, window)
    }
}
