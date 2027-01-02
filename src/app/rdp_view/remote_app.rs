//! Native windows belonging to one RDP session. Closing a window asks the remote
//! application to close; only a server deletion actually destroys the local view.
mod shell;
mod surface;
mod window;

use super::*;
use gpui::{
    AnyElement, TitlebarOptions, WindowBounds, WindowHandle, WindowOptions, div, point, px, rgb,
    size,
};
use rustrdp::remote_app::{RemoteAppCommand, RemoteAppEvent, RemoteWindow, SystemCommand};
use rustterm::rdp::RdpError;
use std::{cell::Cell, collections::BTreeMap, rc::Rc};
use window::ApplicationWindow;

const MAX_PIXELS: u64 = 33_554_432;
const MAX_NATIVE_WINDOWS: usize = 64;
const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
type SizeLimits = ((u16, u16), (u16, u16));

#[derive(Default)]
pub(super) struct Applications {
    windows: BTreeMap<u32, RemoteWindow>,
    pub(super) shell: shell::Shell,
    native: BTreeMap<u32, WindowHandle<ApplicationWindow>>,
    // One activation flag per open request. A weak reference distinguishes an
    // obsolete request from a later window reusing the same server ID.
    opening: BTreeMap<u32, Rc<Cell<bool>>>,
    limits: BTreeMap<u32, SizeLimits>,
    pub(super) active: Option<u32>,
    pub(super) parent: Option<gpui::AnyWindowHandle>,
    launched: bool,
    suspended: bool,
}

impl RdpView {
    fn can_activate_application(&self, cx: &App) -> bool {
        !self.window_state.is_locked()
            && cx.active_window().is_some_and(|active| {
                (self.visible && self.applications.parent == Some(active))
                    || self
                        .applications
                        .native
                        .values()
                        .any(|handle| active == (*handle).into())
            })
    }

    fn activate_application(&mut self, id: u32, cx: &mut App) {
        // A newer activation supersedes all pending requests. Dropping an
        // opening window also drops its request, even if the ID is reused.
        let foreground = self.can_activate_application(cx);
        for (&target, activate) in &self.applications.opening {
            activate.set(foreground && target == id);
        }
        if foreground && let Some(handle) = self.applications.native.get(&id) {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
        }
    }

    pub(super) fn set_application_active(&mut self, id: u32, active: bool, cx: &mut Context<Self>) {
        // A previous window's blur can arrive after the new one took focus.
        let next = if active {
            Some(id)
        } else {
            self.applications.active.filter(|&current| current != id)
        };
        if next == self.applications.active {
            return;
        }
        let muted = self.effective_audio_mute();
        if self.applications.active.is_some() {
            self.cancel_file_clipboard_read();
        }
        self.applications.active = next;
        if muted != self.effective_audio_mute() {
            self.sync_audio_mute(cx);
        }
    }

    pub(super) fn remote_app_event(
        &mut self,
        event: RemoteAppEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.applications.parent = Some(window.window_handle());
        match event {
            RemoteAppEvent::Taskbar(tab) => self.applications.shell.tabs.apply(tab),
            RemoteAppEvent::Ime(status) => {
                let ime = rustrdp::KeyboardIme {
                    open: status.open,
                    conversion_mode: status.conversion,
                };
                self.keyboard.remote_ime = Some(ime);
                #[cfg(windows)]
                for handle in self.applications.native.values() {
                    let _ = handle.update(cx, |_, _, cx| cx.notify());
                }
            }
            RemoteAppEvent::Notification(icon) => self.notification(icon, window, cx),
            RemoteAppEvent::NotificationDeleted(id) => {
                render::retire_images(window, self.applications.shell.remove(id))
            }
            RemoteAppEvent::WindowIcon {
                window_id,
                overlay,
                image,
            } => self
                .applications
                .shell
                .replace_window(window, window_id, overlay, image),
            RemoteAppEvent::ExecuteResult { result, status } => {
                self.applications.launched = result == 0;
                if result != 0 {
                    self.presentation_failed(RdpError::RemoteAppLaunch { result, status });
                    self.close_application_windows(cx);
                } else {
                    cx.emit(PaneEvent::ConnectionReady);
                }
            }
            RemoteAppEvent::Window(remote) => {
                self.applications.suspended = false;
                if !remote.is_visible() {
                    self.set_application_active(remote.id, false, cx);
                }
                self.applications.windows.insert(remote.id, remote);
                self.sync_application_windows(window, cx);
                self.refresh_application_frames(cx);
            }
            RemoteAppEvent::Deleted(id) => {
                self.set_application_active(id, false, cx);
                self.applications.windows.remove(&id);
                self.applications.shell.tabs.remove(id);
                for overlay in [false, true] {
                    self.applications
                        .shell
                        .replace_window(window, id, overlay, None);
                }
                self.applications.limits.remove(&id);
                self.applications.opening.remove(&id);
                if let Some(handle) = self.applications.native.remove(&id) {
                    let _ = handle.update(cx, |view, window, _| view.remove(window));
                }
            }
            RemoteAppEvent::Desktop { active_window, .. } => {
                self.applications.suspended = false;
                if let Some(id) = active_window {
                    self.activate_application(id, cx);
                }
            }
            RemoteAppEvent::Suspended => {
                if let Some(id) = self.applications.active {
                    self.set_application_active(id, false, cx);
                }
                self.applications.suspended = true;
                self.applications.windows.clear();
                self.applications.limits.clear();
                self.applications.shell.clear(window);
                self.notice = Some(i18n_key::RDP_REMOTE_APP_SUSPENDED);
                self.close_application_windows(cx);
            }
            RemoteAppEvent::LocalMoveSize {
                window_id,
                start,
                kind,
                ..
            } => {
                if let Some(handle) = self.applications.native.get(&window_id) {
                    let _ = handle.update(cx, |view, window, cx| {
                        view.local_move_size(start, kind, window, cx)
                    });
                }
            }
            RemoteAppEvent::MinMax {
                window_id,
                min,
                max,
            } => {
                if self.applications.limits.len() < 256
                    || self.applications.limits.contains_key(&window_id)
                {
                    self.applications.limits.insert(window_id, (min, max));
                }
                if let Some(handle) = self.applications.native.get(&window_id) {
                    let _ = handle.update(cx, |view, _, _| view.limits = (min, max));
                }
            }
        }
        cx.notify();
    }

    fn sync_application_windows(&mut self, parent: &Window, cx: &mut Context<Self>) {
        if self.window_state.is_locked() || self.applications.suspended {
            return;
        }
        let pixels: u64 = self
            .applications
            .windows
            .values()
            .filter(|w| w.is_visible())
            .map(|w| {
                let rect = surface::content(w);
                (rect.right - rect.left).max(0) as u64 * (rect.bottom - rect.top).max(0) as u64
            })
            .sum();
        if pixels > MAX_PIXELS
            || self
                .applications
                .windows
                .values()
                .filter(|w| w.is_visible())
                .count()
                > MAX_NATIVE_WINDOWS
        {
            self.presentation_failed(RdpError::Limit("RemoteApp windows"));
            self.close_application_windows(cx);
            return;
        }
        let mut focus_on_open = None;
        for remote in self.applications.windows.values() {
            if !remote.is_visible() {
                self.applications.opening.remove(&remote.id);
                if let Some(handle) = self.applications.native.remove(&remote.id) {
                    let _ = handle.update(cx, |view, window, _| view.remove(window));
                }
                continue;
            }
            if let Some(handle) = self.applications.native.get(&remote.id) {
                let _ = handle.update(cx, |view, window, cx| {
                    if &view.remote != remote {
                        view.update_remote(remote.clone(), window, cx);
                    }
                });
                continue;
            }
            if self.applications.opening.contains_key(&remote.id) {
                continue;
            }
            let Some(sender) = self.sender.clone() else {
                return;
            };
            let content = surface::content(remote);
            let scale = parent.scale_factor().max(1.);
            let dimensions = size(
                px((content.right - content.left) as f32 / scale),
                px((content.bottom - content.top) as f32 / scale),
            );
            let decorated = surface::decorated(remote);
            let mut bounds = Bounds::centered(
                parent.display(cx).map(|display| display.id()),
                dimensions,
                cx,
            );
            if let Some(display) = parent.display(cx) {
                bounds.origin = display.bounds().origin
                    + point(
                        px(content.left.max(0) as f32 / scale),
                        px(content.top.max(0) as f32 / scale),
                    );
            }
            if remote.style & 0x00c0_0000 == 0 {
                // Menus/dialogs are positioned relative to their owning local
                // window, even when that window has been moved on the host.
                let owner = self
                    .applications
                    .native
                    .get(&remote.owner)
                    .or_else(|| self.applications.native.values().next());
                if let Some(owner) = owner
                    && let Ok((origin, origin_remote)) = owner.update(cx, |view, window, _| {
                        (window.bounds().origin, surface::content(&view.remote))
                    })
                {
                    bounds.origin = origin
                        + point(
                            px((content.left - origin_remote.left) as f32 / scale),
                            px((content.top - origin_remote.top) as f32 / scale),
                        );
                }
            }
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                app_id: Some("io.rustterm.RustTerm".into()),
                titlebar: decorated.then(|| TitlebarOptions {
                    title: Some(remote.title.clone().into()),
                    ..Default::default()
                }),
                window_decorations: Some(if decorated {
                    gpui::WindowDecorations::Server
                } else {
                    gpui::WindowDecorations::Client
                }),
                is_resizable: remote.style & 0x0004_0000 != 0,
                is_minimizable: remote.style & 0x0002_0000 != 0,
                // Decide focus once the window exists. The server can change
                // its target or the user can switch apps while it opens.
                focus: false,
                kind: if remote.style & 0x00c0_0000 != 0 {
                    gpui::WindowKind::Normal
                } else {
                    gpui::WindowKind::PopUp
                },
                ..Default::default()
            };
            let state = self.window_state.clone();
            let remote = remote.clone();
            let id = remote.id;
            if remote.extended_style & WS_EX_NOACTIVATE == 0 {
                focus_on_open = Some(id);
            }
            let clipboard = self.config.clipboard;
            let activate = Rc::new(Cell::new(false));
            let request = Rc::downgrade(&activate);
            self.applications.opening.insert(id, activate);
            cx.spawn(async move |this, cx| {
                if request.strong_count() == 0 {
                    return;
                }
                let owner = this.clone();
                let result = cx
                    .open_window(options, move |window, cx| {
                        cx.new(|cx| {
                            ApplicationWindow::new(
                                remote, owner, sender, state, clipboard, window, cx,
                            )
                        })
                    })
                    .await;
                // A server deletion can race native creation. Always collect
                // its result so a cancelled request cannot leave a window.
                let Some(activate) = request.upgrade() else {
                    if let Ok(handle) = result {
                        let _ = handle.update(cx, |view, window, _| view.remove(window));
                    }
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    this.applications.opening.remove(&id);
                    let Ok(handle) = result else {
                        this.error = Some(Message::new(i18n_key::RDP_REMOTE_APP_WINDOW_FAILED));
                        cx.notify();
                        return;
                    };
                    this.applications.native.insert(id, handle);
                    let activate = activate.get() && this.can_activate_application(cx);
                    let _ = handle.update(cx, |view, window, cx| {
                        view.follow_layout =
                            this.config.session.keyboard == rustterm::config::RdpKeyboard::Local;
                        if let Some(limits) = this.applications.limits.get(&id) {
                            view.limits = *limits;
                        }
                        view.desktop_size = this.desktop_size;
                        if let Some(remote) = this.applications.windows.get(&id)
                            && &view.remote != remote
                        {
                            view.update_remote(remote.clone(), window, cx);
                        }
                        if activate {
                            window.activate_window();
                        }
                    });
                    this.refresh_application_frames(cx);
                });
            })
            .detach();
        }
        if let Some(id) = focus_on_open {
            self.activate_application(id, cx);
        }
    }

    pub(super) fn refresh_application_frames(&mut self, cx: &mut Context<Self>) {
        if self.applications.native.is_empty()
            || self.applications.suspended
            || self.window_state.is_locked()
        {
            return;
        }
        let frame = self
            .frames
            .as_ref()
            .and_then(|frames| frames.borrow().clone());
        if let Some(frame) = frame {
            for handle in self.applications.native.values() {
                let result =
                    handle.update(cx, |view, window, cx| view.update_frame(&frame, window, cx));
                if let Ok(Err(error)) = result {
                    self.presentation_failed(error);
                    self.close_application_windows(cx);
                    cx.notify();
                    return;
                }
            }
        }
    }

    pub(super) fn close_application_windows(&mut self, cx: &mut App) {
        self.applications.active = None;
        self.applications.opening.clear();
        for (_, handle) in std::mem::take(&mut self.applications.native) {
            let _ = handle.update(cx, |view, window, _| view.remove(window));
        }
    }

    pub(super) fn notify_application_lock(&mut self, locked: bool, cx: &mut Context<Self>) {
        if locked {
            self.applications.opening.clear();
        }
        for handle in self.applications.native.values() {
            let _ = handle.update(cx, |view, window, cx| {
                if locked {
                    view.release();
                    view.clear_images(window);
                }
                cx.notify();
            });
        }
        if !locked {
            let entity = cx.weak_entity();
            if let Some(parent) = self.applications.parent {
                cx.defer(move |cx| {
                    let _ = parent.update(cx, |_, window, cx| {
                        let _ = entity.update(cx, |this, cx| {
                            this.sync_application_windows(window, cx);
                            this.refresh_application_frames(cx);
                        });
                    });
                });
            }
        }
    }

    pub(super) fn application_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("remote-app-panel")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .p_4()
            .gap_2()
            .child(tr(i18n_key::RDP_REMOTE_APP_WINDOWS))
            .when(self.applications.windows.is_empty(), |panel| {
                panel.child(tr(if self.applications.launched {
                    i18n_key::RDP_REMOTE_APP_NO_WINDOWS
                } else {
                    i18n_key::RDP_REMOTE_APP_WAITING
                }))
            })
            .children(
                self.applications
                    .shell
                    .tabs
                    .order(
                        self.applications
                            .windows
                            .values()
                            .filter(|remote| remote.style & 0x00c0_0000 != 0)
                            .map(|remote| remote.id),
                    )
                    .into_iter()
                    .filter_map(|(id, active)| {
                        self.applications.windows.get(&id).map(|w| (w, active))
                    })
                    .map(|(remote, active)| {
                        let id = remote.id;
                        div()
                            .id(("remote-app-window", id as usize))
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgb(if active {
                                ui::colors().selected
                            } else {
                                ui::colors().surface
                            }))
                            .when(self.applications.shell.tabs.is_tab(id), |row| row.ml_3())
                            .cursor_pointer()
                            .flex()
                            .gap_2()
                            .items_center()
                            .children(self.applications.shell.window_image(id))
                            .child(div().truncate().child(remote.title.clone()))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.send(
                                    RdpCommand::RemoteApp(RemoteAppCommand::System {
                                        window_id: id,
                                        command: SystemCommand::Restore,
                                    }),
                                    cx,
                                );
                                this.sync_application_windows(window, cx);
                                this.activate_application(id, cx);
                            }))
                    }),
            )
            .children(self.notification_area(cx))
            .when_some(self.error.as_ref(), |panel, error| {
                panel.child(
                    div()
                        .text_color(rgb(ui::colors().danger))
                        .child(ui::copyable_error(error.render())),
                )
            })
            .when_some(self.notice, |panel, notice| panel.child(tr(notice)))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(id: u32) -> RemoteAppEvent {
        RemoteAppEvent::Window(RemoteWindow {
            id,
            size: (640, 480),
            show_state: 5,
            ..Default::default()
        })
    }

    fn activate(id: u32) -> RemoteAppEvent {
        RemoteAppEvent::Desktop {
            active_window: Some(id),
            z_order: None,
        }
    }

    #[gpui::test]
    fn opening_windows_honor_the_latest_activation_in_the_batch(app: &mut gpui::TestAppContext) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        view.update_in(cx, |view, window, cx| {
            for event in [
                show(41),
                show(42),
                activate(42),
                activate(41),
                RemoteAppEvent::Desktop {
                    active_window: None,
                    z_order: Some(vec![41, 42]),
                },
            ] {
                view.remote_app_event(event, window, cx);
            }
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.applications.native.len(), 2);
            assert_eq!(view.applications.active, Some(41));
        });
        view.update_in(cx, |view, window, cx| {
            view.remote_app_event(activate(42), window, cx)
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| assert_eq!(view.applications.active, Some(42)));
    }

    #[gpui::test]
    fn reused_window_id_does_not_inherit_an_activation(app: &mut gpui::TestAppContext) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        view.update_in(cx, |view, window, cx| {
            let replacement = RemoteAppEvent::Window(RemoteWindow {
                id: 41,
                size: (640, 480),
                show_state: 5,
                extended_style: WS_EX_NOACTIVATE,
                ..Default::default()
            });
            for event in [
                show(41),
                activate(41),
                RemoteAppEvent::Deleted(41),
                replacement,
            ] {
                view.remote_app_event(event, window, cx);
            }
        });
        cx.run_until_parked();
        assert_eq!(cx.cx.windows().len(), 2, "only the parent and replacement");
        view.read_with(cx, |view, _| {
            assert_eq!(view.applications.native.len(), 1);
            assert_eq!(view.applications.active, None);
        });
    }

    #[gpui::test]
    fn suspension_cancels_an_opening_dialog(app: &mut gpui::TestAppContext) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        view.update_in(cx, |view, window, cx| {
            for event in [show(41), activate(41), RemoteAppEvent::Suspended] {
                view.remote_app_event(event, window, cx);
            }
        });
        cx.run_until_parked();
        assert_eq!(cx.cx.windows().len(), 1, "only the parent");
        view.read_with(cx, |view, _| assert!(view.applications.native.is_empty()));
    }

    #[gpui::test]
    fn pending_activation_does_not_steal_focus_after_switching_away(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::test_support::connected_desktop(app);
        view.update_in(cx, |view, window, cx| {
            view.remote_app_event(show(41), window, cx);
            view.remote_app_event(activate(41), window, cx);
        });
        cx.deactivate_window();
        view.read_with(cx, |view, cx| {
            assert_eq!(view.applications.native.len(), 1);
            assert!(cx.active_window().is_none());
        });
    }
}
