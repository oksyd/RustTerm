use super::*;
use crate::app::ui;
use gpui::{AnyElement, KeyDownEvent, MouseButton, Render, div, rgb};

pub(in crate::app::workspace) struct DetachedWindow {
    // Every native window keeps the application alive until its own close.
    owner: Entity<Workspace>,
    // GPUI performs an initial draw inside open_window, before the workspace receives the handle.
    pub(super) ready: bool,
    _changes: Subscription,
    _bounds: Subscription,
    title: String,
    #[cfg(windows)]
    placement: crate::app::window_placement::Tracker,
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
            weak.update(cx, |ws, cx| ws.request_window_close(window, cx))
                .unwrap_or(true)
        });
        Self {
            owner: owner.clone(),
            ready: false,
            title: String::new(),
            #[cfg(windows)]
            placement: Default::default(),
            _changes: cx.observe(&owner, |_, _, cx| cx.notify()),
            _bounds: cx.observe_window_bounds(window, move |this, window, cx| {
                if this.ready {
                    this.owner.update(cx, |ws, cx| {
                        if ws.workspace_handle(id).is_some() {
                            ws.record_window_bounds(window, cx);
                        }
                    });
                }
            }),
        }
    }

    pub(super) fn attach(
        &mut self,
        _state: &WindowState,
        _window: &Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(target_os = "linux")]
        Workspace::observe_monitor_failure(self.owner.downgrade(), _state, _window, cx);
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
        if self.ready {
            let owner = &self.owner;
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
            if owner.read(cx).main_window == window.window_handle() {
                return owner.clone().into_any_element();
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
        owner: gpui::WeakEntity<Self>,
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
    fn detached_titlebar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let controls = super::super::chrome::window_controls_width(window);
        let width = WindowFrame::new(window)
            .content_size(window.viewport_size())
            .width;
        let strip = self.render_tabs(f32::from(width) - controls, window, cx);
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
        if controls > 0. {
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
        if self.menu_key(event, window, cx) {
            return;
        }
        if self.rdp_captures_keyboard(window, cx) {
            return;
        }
        if Self::is_lock_shortcut(event) {
            self.in_workspace_window(self.main_window, window, cx, Self::lock_workspace);
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if self.closing || self.authentication_key(event, window, cx) {
            return;
        }
        if !self.navigate_session(event, window, cx) {
            self.session_shortcuts(event, window, cx);
        }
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
        self.bind_modal(window, cx);
        self.sync_session_panels(window, cx);
        let immersive = self.sync_desktop_mode(window, cx);
        let Some(host) = self.detached.get(&id) else {
            return div().into_any_element();
        };
        let Some(tab) = host.tabs.get(host.active) else {
            return div().into_any_element();
        };
        let title = format!("{} — RustTerm", self.workspace_tab_title(tab));
        if title != *last_title {
            window.set_window_title(&title);
            *last_title = title;
        }
        if !window.is_window_active() || immersive {
            self.dismiss_menu(window, cx);
        }
        let toolbar = (!immersive).then(|| self.detached_titlebar(window, cx));
        let layout = self.session_layout(window, immersive, cx);
        let body = self.render_session_area(&layout, window, cx);
        let footer = self.window_footer(immersive, layout.dock_width(), window, cx);
        let root = div()
            .track_focus(&self.ui_for(window).root)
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
            .capture_any_mouse_down(cx.listener(|ws, _, window, cx| {
                ws.note_activity();
                ws.remember_pane_input(window, cx);
            }))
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
            .on_mouse_up(MouseButton::Left, cx.listener(Self::finish_drag))
            .child(body)
            .children(footer)
            .on_key_down(cx.listener(Self::window_key))
            .children(self.render_menu(window, cx))
            .children(self.render_modal(window, cx))
            .when(
                self.ui_for(window).palette.is_open()
                    && self.active_authentication(window, cx).is_none(),
                |root| root.child(self.render_palette(window, cx)),
            );
        frame.wrap(root, window)
    }
}
