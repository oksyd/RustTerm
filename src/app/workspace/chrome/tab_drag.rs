//! A tab belongs to the session workspace throughout a gesture. Transferring
//! it on release keeps cancellation independent of the terminal/RDP lifecycle.
mod drop_site;
#[cfg(any(windows, target_os = "linux"))]
mod preview;
#[cfg(any(windows, target_os = "linux"))]
use preview::PreviewImage;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

use super::Workspace;
use crate::app::ui;
use drop_site::{Slot, insertion};
use gpui::prelude::*;
use gpui::{
    AnyWindowHandle, App, Bounds, Context, DispatchPhase, Div, Global, MouseButton, MouseUpEvent,
    Pixels, Point, Stateful, Subscription, WeakEntity, Window, WindowId, canvas, div, fill, point,
    px, rgb, size,
};
use std::{
    collections::HashMap,
    rc::{Rc, Weak},
};

#[derive(Clone)]
struct Label(String);
impl gpui::Render for Label {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if cx
            .try_global::<Targets>()
            .and_then(|t| t.active.as_ref())
            .is_some_and(|t| t.native_preview_visible)
        {
            return div();
        }
        div()
            .px_3()
            .py_2()
            .bg(rgb(ui::colors().selected))
            .child(self.0.clone())
    }
}

struct Strip {
    handle: AnyWindowHandle,
    bounds: Bounds<Pixels>,
    slots: Vec<Slot>,
    /// The current frame's input handler owns this token. A hidden tab bar must
    /// never accept a drop at an old position (fullscreen, lock, closed window).
    live: Weak<()>,
    native: usize,
    scale: f32,
}

#[derive(Clone, Copy, PartialEq)]
struct Marker {
    window: WindowId,
    before: Option<usize>,
    x: Pixels,
}

struct Active {
    serial: u64,
    source: AnyWindowHandle,
    tab: usize,
    owner: WeakEntity<Workspace>,
    marker: Option<Marker>,
    native_preview_visible: bool,
    #[cfg(windows)]
    preview: Option<windows::Preview>,
    _escape: Subscription,
}

#[derive(Default)]
struct Targets {
    building: HashMap<WindowId, Vec<Slot>>,
    strips: HashMap<WindowId, Strip>,
    active: Option<Active>,
    serial: u64,
    #[cfg(target_os = "linux")]
    quit: Option<Subscription>,
    #[cfg(target_os = "linux")]
    platform: linux::Platform,
}
impl Global for Targets {}

pub(in crate::app::workspace) fn drop_slot(element: Stateful<Div>, id: usize) -> Stateful<Div> {
    element.child(
        canvas(
            move |bounds, window, cx| {
                let list = cx
                    .default_global::<Targets>()
                    .building
                    .entry(window.window_handle().window_id())
                    .or_default();
                list.push(Slot {
                    first: id,
                    left: bounds.left().into(),
                    right: bounds.right().into(),
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0(),
    )
}

pub(in crate::app::workspace) fn tab(
    element: Stateful<Div>,
    id: usize,
    title: String,
    owner: WeakEntity<Workspace>,
) -> Stateful<Div> {
    drop_slot(element, id).on_drag(Label(title), move |label, _, window, cx| {
        let escape = cx.intercept_keystrokes(|event, window, cx| {
            if event.keystroke.key == "escape"
                && cx.default_global::<Targets>().active.take().is_some()
            {
                #[cfg(target_os = "linux")]
                cx.default_global::<Targets>().platform.end();
                cx.stop_active_drag(window);
                cx.stop_propagation();
                cx.refresh_windows();
            }
        });
        #[cfg(target_os = "linux")]
        if cx.default_global::<Targets>().quit.is_none() {
            let callback = cx.on_app_quit(|cx| {
                cx.default_global::<Targets>().platform = linux::Platform::default();
                std::future::ready(())
            });
            cx.default_global::<Targets>().quit = Some(callback);
        }
        let targets = cx.default_global::<Targets>();
        targets.serial = targets.serial.wrapping_add(1);
        let serial = targets.serial;
        targets.active = Some(Active {
            serial,
            source: window.window_handle(),
            tab: id,
            owner: owner.clone(),
            marker: None,
            native_preview_visible: false,
            #[cfg(windows)]
            preview: None,
            _escape: escape,
        });
        #[cfg(target_os = "linux")]
        targets.platform.begin(window);
        #[cfg(any(windows, target_os = "linux"))]
        preview::start(&label.0, serial, window, cx);
        cx.refresh_windows();
        cx.new(|cx| {
            cx.on_release(move |_, cx| {
                let targets = cx.default_global::<Targets>();
                if targets
                    .active
                    .as_ref()
                    .is_some_and(|drag| drag.serial == serial)
                {
                    targets.active = None;
                    #[cfg(target_os = "linux")]
                    targets.platform.end();
                    cx.refresh_windows();
                }
            })
            .detach();
            label.clone()
        })
    })
}

pub(in crate::app::workspace) fn strip(element: Stateful<Div>) -> Stateful<Div> {
    element
        .on_drag_move::<Label>(|event, window, cx| {
            if event.event.pressed_button == Some(MouseButton::Left) {
                update_marker(event.event.position, window, cx);
            }
        })
        .child(
            canvas(
                |bounds, window, cx| {
                    #[cfg(target_os = "linux")]
                    let compositor = cx.compositor_name();
                    let targets = cx.default_global::<Targets>();
                    let handle = window.window_handle();
                    let id = handle.window_id();
                    let live = Rc::new(());
                    targets
                        .strips
                        .retain(|_, strip| strip.live.strong_count() != 0);
                    #[cfg(target_os = "linux")]
                    let native = targets.platform.register(compositor, window);
                    #[cfg(windows)]
                    let native = windows::handle(window);
                    #[cfg(not(any(windows, target_os = "linux")))]
                    let native = 0;
                    let slots = targets.building.remove(&id).unwrap_or_default();
                    targets.strips.insert(
                        id,
                        Strip {
                            handle,
                            bounds,
                            slots,
                            live: Rc::downgrade(&live),
                            native,
                            scale: window.scale_factor(),
                        },
                    );
                    live
                },
                |bounds, live, window, cx| {
                    let id = window.window_handle().window_id();
                    #[cfg(target_os = "linux")]
                    if cx.compositor_name() == "Wayland"
                        && cx
                            .try_global::<Targets>()
                            .and_then(|t| t.active.as_ref())
                            .is_some_and(|a| a.source.window_id() == id && a.native_preview_visible)
                    {
                        window.set_window_cursor_style(gpui::CursorStyle::ClosedHand);
                        cx.defer(|cx| cx.default_global::<Targets>().platform.after_paint());
                    }
                    if let Some(marker) = cx
                        .try_global::<Targets>()
                        .and_then(|t| t.active.as_ref()?.marker)
                        && marker.window == id
                    {
                        let x = marker
                            .x
                            .clamp(bounds.left(), (bounds.right() - px(2.)).max(bounds.left()));
                        let line = Bounds::new(
                            point(x, bounds.top() + px(3.)),
                            size(px(2.), (bounds.size.height - px(6.)).max(px(1.))),
                        );
                        window.paint_quad(fill(line, rgb(ui::colors().accent)));
                    } else if cx.try_global::<Targets>().is_some_and(|t| {
                        t.active
                            .as_ref()
                            .is_some_and(|drag| drag.source.window_id() != id)
                    }) {
                        // Mark other eligible strips even on compositors that
                        // keep pointer focus on the source until button release.
                        let edge = Bounds::new(
                            point(bounds.left(), bounds.bottom() - px(2.)),
                            size(bounds.size.width, px(2.)),
                        );
                        window
                            .paint_quad(fill(edge, gpui::rgba((ui::colors().accent << 8) | 0x80)));
                    }
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                        let _ = &live;
                        if event.button == MouseButton::Left && phase == DispatchPhase::Capture {
                            release(event.position, window, cx);
                        }
                    });
                },
            )
            .absolute()
            .inset_0(),
        )
}

impl Targets {
    fn hit(&self, window: WindowId, position: Point<Pixels>) -> Option<Marker> {
        let strip = self.strips.get(&window)?;
        if strip.live.strong_count() == 0 || !strip.bounds.contains(&position) {
            return None;
        }
        let (before, edge) = insertion(&strip.slots, position.x.into());
        Some(Marker {
            window,
            before,
            x: if strip.slots.is_empty() {
                strip.bounds.left()
            } else {
                px(edge)
            },
        })
    }
}

fn hit_target(position: Point<Pixels>, window: &Window, cx: &mut App) -> Option<Marker> {
    let targets = cx.default_global::<Targets>();
    #[cfg(target_os = "linux")]
    if let Some(over) = targets.platform.target(&targets.strips) {
        return over.and_then(|(id, local)| targets.hit(id, local));
    }
    #[cfg(windows)]
    if let Some(over) = windows::target(&targets.strips) {
        return over.and_then(|(id, local)| targets.hit(id, local));
    }
    targets.hit(window.window_handle().window_id(), position)
}

fn update_marker(position: Point<Pixels>, window: &Window, cx: &mut App) {
    if cx
        .try_global::<Targets>()
        .is_none_or(|targets| targets.active.is_none())
    {
        return;
    }
    let marker = hit_target(position, window, cx);
    let targets = cx.default_global::<Targets>();
    let Some(active) = targets.active.as_mut() else {
        return;
    };
    let changed = active.marker != marker;
    active.marker = marker;
    #[cfg(target_os = "linux")]
    let changed = {
        let visible = targets.platform.motion();
        let changed = changed || active.native_preview_visible != visible;
        active.native_preview_visible = visible;
        changed
    };
    #[cfg(windows)]
    if let Some(preview) = &active.preview {
        preview.follow();
    }
    if changed {
        cx.refresh_windows();
    }
}

fn release(position: Point<Pixels>, window: &mut Window, cx: &mut App) {
    if cx
        .try_global::<Targets>()
        .is_none_or(|targets| targets.active.is_none())
    {
        return;
    }
    let marker = hit_target(position, window, cx);
    let targets = cx.default_global::<Targets>();
    let Some(active) = targets.active.take() else {
        return;
    };
    #[cfg(target_os = "linux")]
    targets.platform.hide_preview();
    #[cfg(windows)]
    let active = {
        let mut active = active;
        active.preview = None;
        active
    };
    let source = active.source.window_id();
    let strip = targets.strips.get(&source);
    let near = strip.is_some_and(|s| s.bounds.dilate(px(12.)).contains(&position));
    let event_in_source = source == window.window_handle().window_id();
    cx.stop_active_drag(window);
    window.prevent_default();
    cx.stop_propagation();
    cx.refresh_windows();

    #[cfg(target_os = "linux")]
    if event_in_source && linux::needs_focus_resolution(window, cx) {
        linux::finish_after_release(active, position, marker, near, cx);
        return;
    }
    finish(active, marker, near && event_in_source, cx);
}

fn finish(active: Active, marker: Option<Marker>, near: bool, cx: &mut App) {
    #[cfg(target_os = "linux")]
    cx.default_global::<Targets>().platform.end();
    if marker.is_none() && near {
        return;
    }
    let id = active.tab;
    let owner = active.owner;
    cx.defer(move |cx| {
        let _ = active.source.update(cx, |_, window, cx| {
            let _ = owner.update(cx, |ws, cx| {
                if ws.host_of_tab(id) != Some(active.source) {
                    return;
                }
                ws.move_dragged_tab(
                    id,
                    marker.map(|m| m.window),
                    marker.and_then(|m| m.before),
                    window,
                    cx,
                )
            });
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::workspace::Startup;
    use rustterm::config::{AppConfig, AppPaths, ConfigLock, LocalConfig, Profile};

    #[gpui::test]
    fn dragging_out_then_back_transfers_the_same_tab_and_escape_keeps_its_host(
        app: &mut gpui::TestAppContext,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let paths = AppPaths::discover(Some(directory.path().join("config"))).unwrap();
        let lock = ConfigLock::acquire(&paths.config).unwrap();
        let (ws, main) = app.add_window_view(|window, cx| {
            Workspace::new(
                AppConfig::default(),
                paths,
                lock,
                Startup {
                    profile: Profile::local("Local", LocalConfig::default()),
                    panes: 1,
                    restore: false,
                    exit_update: Default::default(),
                },
                window,
                cx,
            )
        });
        let locate = |cx: &mut gpui::VisualTestContext| {
            cx.update(|w, cx| {
                let strip = &cx.global::<Targets>().strips[&w.window_handle().window_id()];
                let slot = strip.slots.first().unwrap();
                point(px(slot.left.midpoint(slot.right)), strip.bounds.center().y)
            })
        };
        let initial = main.update(|_, cx| ws.read(cx).tabs[0].id);
        let origin = locate(main);
        let outside = origin + point(px(0.), px(90.));
        let start = |cx: &mut gpui::VisualTestContext, p: Point<Pixels>| {
            cx.simulate_mouse_down(p, MouseButton::Left, Default::default());
            cx.simulate_mouse_move(
                p + point(px(6.), px(1.)),
                MouseButton::Left,
                Default::default(),
            );
            assert!(cx.update(|_, cx| cx.global::<Targets>().active.is_some()));
        };
        start(main, origin);
        main.simulate_mouse_move(outside, MouseButton::Left, Default::default());
        main.simulate_keystrokes("escape");
        main.simulate_mouse_up(outside, MouseButton::Left, Default::default());
        assert!(main.update(|_, cx| ws.read(cx).detached.is_empty()));
        start(main, origin);
        main.simulate_mouse_move(outside, MouseButton::Left, Default::default());
        main.simulate_mouse_up(outside, MouseButton::Left, Default::default());
        let other = main.update(|_, cx| {
            let ws = ws.read(cx);
            assert!(ws.tabs.is_empty());
            let detached = ws.detached.values().next().unwrap();
            assert_eq!(detached.tabs[0].id, initial);
            detached.handle.into()
        });
        let mut detached = gpui::VisualTestContext::from_window(other, main);
        let origin = locate(&mut detached);
        start(&mut detached, origin);
        let destination = main.update(|w, cx| {
            cx.global::<Targets>().strips[&w.window_handle().window_id()]
                .bounds
                .center()
        });
        main.simulate_mouse_move(destination, MouseButton::Left, Default::default());
        main.simulate_mouse_up(destination, MouseButton::Left, Default::default());
        main.update(|_, cx| {
            assert_eq!(ws.read(cx).tabs[0].id, initial);
            assert!(ws.read(cx).detached.is_empty());
        });
        let origin = locate(main);
        start(main, origin);
        ws.update_in(main, |ws, window, cx| {
            ws.config.app_lock.password_hash =
                Some(rustterm::app_lock::create("fixture password").unwrap());
            ws.lock_workspace(window, cx);
        });
        main.run_until_parked();
        main.update(|_, cx| {
            assert!(
                !cx.has_active_drag(),
                "the lock screen must dismiss the tab preview"
            );
            assert!(cx.global::<Targets>().active.is_none());
        });
    }
}
