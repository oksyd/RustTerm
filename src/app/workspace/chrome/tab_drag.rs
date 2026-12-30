//! A tab belongs to the session workspace throughout a gesture. Transferring
//! it on release keeps cancellation independent of the terminal/RDP lifecycle.
mod drop_site;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(windows, target_os = "linux"))]
mod preview;
#[cfg(windows)]
mod windows;

use super::Workspace;
use crate::app::layout::Axis;
use crate::app::ui;
use crate::app::workspace::tab_groups::tab_profile;
use crate::app::workspace::tab_windows::moves::{Destination, Dragged, Edge};
use drop_site::{Slot, insertion};
use gpui::prelude::*;
use gpui::{
    AnyWindowHandle, App, Bounds, Context, DispatchPhase, Div, Global, MouseButton, MouseUpEvent,
    Pixels, Point, Stateful, Subscription, WeakEntity, Window, WindowId, canvas, div, fill, point,
    px, rgb, size,
};
use rustterm::config::Uuid;
use rustterm::i18n::{messages as key, tr};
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
    owner: WeakEntity<Workspace>,
    handle: AnyWindowHandle,
    hitbox: gpui::Hitbox,
    viewport: Bounds<Pixels>,
    selected: Option<usize>,
    following: Option<usize>,
    visible_pins: usize,
    slots: Vec<Slot>,
    /// The current frame's input handler owns this token. A hidden tab bar must
    /// never accept a drop at an old position (fullscreen, lock, closed window).
    live: Weak<()>,
    native: usize,
    scale: f32,
}

// An unavailable native lookup falls back to GPUI's event coordinates.
// Only a known external target can bypass the workspace drop zones.
#[cfg(any(windows, target_os = "linux"))]
enum NativeTarget {
    Workspace(WindowId, Point<Pixels>),
    Outside,
}

#[derive(Clone, Copy, PartialEq)]
enum Marker {
    Detach,
    Strip {
        window: WindowId,
        before: Option<usize>,
        x: Pixels,
    },
    Pane {
        window: WindowId,
        pane: usize,
        edge: Edge,
    },
}

struct Active {
    serial: u64,
    source: AnyWindowHandle,
    drag: Dragged,
    pinned: bool,
    profile: Option<Uuid>,
    owner: WeakEntity<Workspace>,
    marker: Option<Marker>,
    native_preview_visible: bool,
    #[cfg(windows)]
    preview: Option<windows::Preview>,
    _escape: Subscription,
}

struct GroupDrag {
    source: WindowId,
    profile: Uuid,
    preview: WeakEntity<Label>,
}

#[derive(Default)]
struct Targets {
    building: HashMap<WindowId, Vec<Slot>>,
    strips: HashMap<WindowId, Strip>,
    panes: HashMap<WindowId, Vec<(usize, Bounds<Pixels>)>>,
    active: Option<Active>,
    group: Option<GroupDrag>,
    serial: u64,
    #[cfg(target_os = "linux")]
    quit: Option<Subscription>,
    #[cfg(target_os = "linux")]
    platform: linux::Platform,
}
impl Global for Targets {}

pub(in crate::app) fn pane_grip(pane: usize) -> Stateful<Div> {
    let dots = (0..2).map(|_| {
        div()
            .flex()
            .flex_col()
            .gap(px(3.))
            .children((0..3).map(|_| {
                div()
                    .size(px(2.))
                    .rounded_full()
                    .bg(rgb(ui::colors().muted))
            }))
    });
    let grip = div()
        .id(("pane-drag", pane))
        .debug_selector(|| "pane-drag-handle".into())
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(3.))
        .w(px(17.))
        .h(px(26.))
        .rounded(px(4.))
        .hover(|style| style.bg(rgb(ui::colors().hover)))
        .cursor(gpui::CursorStyle::OpenHand)
        .tooltip(ui::hint(tr(key::WORKSPACE_DRAG_PANE).to_owned()))
        .children(dots)
        .on_mouse_down(MouseButton::Left, |_, w, _| w.prevent_default());
    draggable_pane(grip, pane)
}

pub(in crate::app::workspace) fn draggable_pane(
    element: Stateful<Div>,
    pane: usize,
) -> Stateful<Div> {
    element.on_drag(Label(String::new()), move |_, _, window, cx| {
        let Some((owner, tab, title)) = cx.try_global::<Targets>().and_then(|targets| {
            let strip = targets.strips.get(&window.window_handle().window_id())?;
            let workspace = strip.owner.upgrade()?;
            let ws = workspace.read(cx);
            let tab = ws
                .host(window)
                .selected()
                .filter(|tab| tab.layout.is_split() && tab.layout.contains(pane))?;
            Some((
                strip.owner.clone(),
                tab.id,
                ws.pane_display_name(pane)
                    .unwrap_or_else(|| tab.title.clone()),
            ))
        }) else {
            return cx.new(|_| Label(String::new()));
        };
        begin(
            Dragged::Pane { tab, pane },
            false,
            owner,
            &Label(title),
            window,
            cx,
        )
    })
}

pub(in crate::app::workspace) fn begin_area(window: &Window, cx: &mut App) {
    let targets = cx.default_global::<Targets>();
    targets.panes.retain(|id, _| {
        targets
            .strips
            .get(id)
            .is_some_and(|s| s.live.strong_count() > 0)
    });
    targets
        .panes
        .entry(window.window_handle().window_id())
        .or_default()
        .clear();
}

pub(in crate::app::workspace) fn detach_preview(window: &Window, cx: &App) -> Option<Div> {
    let active = cx.try_global::<Targets>()?.active.as_ref()?;
    (active.source == window.window_handle() && active.marker == Some(Marker::Detach)).then(|| {
        div()
            .absolute()
            .top(px(10.))
            .w_full()
            .flex()
            .justify_center()
            .debug_selector(|| "tab-detach-preview".into())
            .child(ui::tooltip_surface(tr(key::WORKSPACE_DRAG_DETACH), window))
    })
}

pub(in crate::app::workspace) fn pane_site(
    id: usize,
    ws: &Workspace,
    window: &Window,
    cx: &App,
) -> impl IntoElement + use<> {
    let host = window.window_handle().window_id();
    let covered = ws.window_dock(window).overlay
        || (window.window_handle() == ws.primary.state.handle && ws.sidebar_overlay_active());
    let preview = cx.try_global::<Targets>().and_then(|targets| {
        let active = targets.active.as_ref()?;
        let Marker::Pane { window, pane, edge } = active.marker? else {
            return None;
        };
        if window != host || pane != id {
            return None;
        }
        ws.preview_split(active.drag, host, id, edge, cx)
            .map(|ratio| (edge, ratio))
    });
    canvas(
        move |bounds, _, cx| {
            if covered {
                return;
            }
            cx.default_global::<Targets>()
                .panes
                .entry(host)
                .or_default()
                .push((id, bounds));
        },
        move |mut bounds, _, window, _| {
            let Some((edge, ratio)) = preview else {
                return;
            };
            let (origin, extent) = match edge.axis() {
                Axis::Horizontal => (&mut bounds.origin.x, &mut bounds.size.width),
                Axis::Vertical => (&mut bounds.origin.y, &mut bounds.size.height),
            };
            let first = *extent * ratio;
            if edge.before() {
                *extent = first;
            } else {
                let divider = px(crate::app::layout::WorkspaceLayout::DIVIDER_WIDTH);
                *origin += first + divider;
                *extent = (*extent - first - divider).max(px(0.));
            }
            let accent = ui::colors().accent;
            window.paint_quad(gpui::quad(
                bounds.inset(px(3.)),
                px(5.),
                gpui::rgba((accent << 8) | 0x36),
                px(2.),
                rgb(accent),
                gpui::BorderStyle::default(),
            ));
        },
    )
    .absolute()
    .inset_0()
}

fn drop_slot(element: Stateful<Div>, id: usize, group: Option<Uuid>) -> Stateful<Div> {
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
                    group,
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

pub(super) fn group(
    element: Stateful<Div>,
    first: usize,
    profile: Uuid,
    title: String,
) -> Stateful<Div> {
    drop_slot(element, first, Some(profile)).on_drag(Label(title), move |label, _, window, cx| {
        let preview = cx.new(|_| label.clone());
        cx.default_global::<Targets>().group = Some(GroupDrag {
            source: window.window_handle().window_id(),
            profile,
            preview: preview.downgrade(),
        });
        preview
    })
}

pub(in crate::app::workspace) fn tab(
    element: Stateful<Div>,
    tab: &super::Tab,
    title: String,
    group: Option<Uuid>,
    owner: WeakEntity<Workspace>,
) -> Stateful<Div> {
    let (id, pinned) = (tab.id, tab.pinned);
    drop_slot(element, id, group).on_drag(Label(title), move |label, _, window, cx| {
        begin(Dragged::Tab(id), pinned, owner.clone(), label, window, cx)
    })
}

fn begin(
    drag: Dragged,
    pinned: bool,
    owner: WeakEntity<Workspace>,
    label: &Label,
    window: &mut Window,
    cx: &mut App,
) -> gpui::Entity<Label> {
    // A lone SSH tab can join a group in another window. A torn-off pane
    // belongs to its own connection, even in a mixed split.
    let profile = owner.upgrade().and_then(|owner| {
        let ws = owner.read(cx);
        match drag {
            Dragged::Tab(id) => {
                let tab = ws.host(window).tabs.iter().find(|tab| tab.id == id)?;
                tab_profile(tab, &ws.pane_profiles)
            }
            Dragged::Pane { pane, .. } => ws.pane_profiles.current(&pane).map(|p| p.id),
        }
    });
    let escape = cx.intercept_keystrokes(|event, window, cx| {
        if event.keystroke.key == "escape" && cx.default_global::<Targets>().active.take().is_some()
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
        drag,
        pinned,
        profile,
        owner,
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
}

pub(in crate::app::workspace) fn strip(
    element: Stateful<Div>,
    selected: Option<usize>,
    following: Option<usize>,
    visible_pins: usize,
    owner: WeakEntity<Workspace>,
) -> Stateful<Div> {
    element
        .on_drag_move::<Label>(|event, window, cx| {
            if event.event.pressed_button == Some(MouseButton::Left) {
                update_marker(event.event.position, window, cx);
            }
        })
        .child(
            canvas(
                move |bounds, window, cx| {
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
                            owner,
                            handle,
                            hitbox: window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
                            viewport: Bounds::new(Point::default(), window.viewport_size()),
                            selected,
                            following,
                            visible_pins,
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
                    if let Some(x) = cx
                        .try_global::<Targets>()
                        .and_then(|t| t.insertion_line(window))
                    {
                        let x =
                            x.clamp(bounds.left(), (bounds.right() - px(2.)).max(bounds.left()));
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

impl Strip {
    fn insertion(&self, x: Pixels, pinned: bool, profile: Option<Uuid>) -> (Option<usize>, Pixels) {
        let (before, edge) = insertion(&self.slots, x.into(), self.visible_pins, pinned, profile);
        let line = if self.slots.is_empty() {
            self.hitbox.left()
        } else {
            px(edge)
        };
        (before.or(self.following), line)
    }
}

impl Targets {
    fn insertion_line(&self, window: &Window) -> Option<Pixels> {
        let id = window.window_handle().window_id();
        if let Some(active) = &self.active {
            return match active.marker {
                Some(Marker::Strip { window, x, .. }) if window == id => Some(x),
                _ => None,
            };
        }
        let group = self.group.as_ref()?;
        let strip = self.strips.get(&id)?;
        let cursor = window.mouse_position();
        (group.source == id && group.preview.upgrade().is_some() && strip.hitbox.contains(&cursor))
            .then(|| strip.insertion(cursor.x, false, None).1)
    }

    fn hit(&self, active: &Active, window: WindowId, position: Point<Pixels>) -> Option<Marker> {
        let drag = active.drag;
        let strip = self.strips.get(&window)?;
        if strip.live.strong_count() == 0 {
            return None;
        }
        if !strip.hitbox.contains(&position) {
            if !strip.viewport.contains(&position) {
                return (!strip.hitbox.dilate(px(12.)).contains(&position))
                    .then_some(Marker::Detach);
            }
            let &(pane, bounds) = self
                .panes
                .get(&window)?
                .iter()
                .find(|(_, bounds)| bounds.contains(&position))?;
            // Dragging down over the active tab's own contents must still work
            // in a maximized window. Other neutral areas have no drop action.
            if matches!(drag, Dragged::Tab(id) if Some(id) == strip.selected) {
                return (position.y > strip.hitbox.bottom() + px(12.)).then_some(Marker::Detach);
            }
            if matches!(drag, Dragged::Pane { pane: from, .. } if from == pane) {
                return None;
            }
            return Some(Marker::Pane {
                window,
                pane,
                edge: drop_site::edge(bounds, position)?,
            });
        }
        let (before, x) = strip.insertion(position.x, active.pinned, active.profile);
        Some(Marker::Strip { window, before, x })
    }

    fn hit_target(&mut self, position: Point<Pixels>, window: &Window) -> Option<Marker> {
        let active = self.active.as_ref()?;
        #[cfg(target_os = "linux")]
        let native = self.platform.target(&self.strips);
        #[cfg(windows)]
        let native = windows::target(&self.strips);
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(over) = native {
            return match over {
                NativeTarget::Workspace(id, local) => self.hit(active, id, local),
                NativeTarget::Outside => Some(Marker::Detach),
            };
        }
        self.hit(active, window.window_handle().window_id(), position)
    }
}

fn update_marker(position: Point<Pixels>, window: &Window, cx: &mut App) {
    let targets = cx.default_global::<Targets>();
    let marker = targets.hit_target(position, window);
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
    let targets = cx.default_global::<Targets>();
    let marker = targets.hit_target(position, window);
    let Some(active) = targets.active.take() else {
        // Group headers only reorder within their own strip. Recheck the
        // release point even when a key press suppressed pointer hover.
        if let Some(group) = targets.group.take()
            && group.source == window.window_handle().window_id()
            && group.preview.upgrade().is_some()
            && let Some(strip) = targets.strips.get(&group.source)
            && strip.hitbox.is_hovered_at(position, window)
        {
            let (before, _) = strip.insertion(position.x, false, None);
            let owner = strip.owner.clone();
            if cx.stop_active_drag(window) {
                window.prevent_default();
                cx.stop_propagation();
                let _ = owner.update(cx, |ws, cx| {
                    ws.reorder_group(group.profile, before, window, cx)
                });
            }
        }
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
    cx.stop_active_drag(window);
    window.prevent_default();
    cx.stop_propagation();
    cx.refresh_windows();

    #[cfg(target_os = "linux")]
    if active.source == window.window_handle() && linux::needs_focus_resolution(window, cx) {
        linux::finish_after_release(active, marker, cx);
        return;
    }
    finish(active, marker, cx);
}

fn finish(active: Active, marker: Option<Marker>, cx: &mut App) {
    #[cfg(target_os = "linux")]
    cx.default_global::<Targets>().platform.end();
    let (host, placement) = match marker {
        Some(Marker::Strip { window, before, .. }) => (Some(window), Destination::Strip(before)),
        Some(Marker::Pane { window, pane, edge }) => {
            (Some(window), Destination::Edge { pane, edge })
        }
        Some(Marker::Detach) => (None, Destination::Strip(None)),
        None => return,
    };
    let drag = active.drag;
    let id = drag.tab();
    let owner = active.owner;
    cx.defer(move |cx| {
        let _ = active.source.update(cx, |_, window, cx| {
            let _ = owner.update(cx, |ws, cx| {
                if ws.host_of_tab(id) != Some(active.source) {
                    return;
                }
                if let (Dragged::Tab(tab), Destination::Strip(before)) = (drag, placement) {
                    ws.move_dragged_tab(tab, host, before, window, cx);
                } else {
                    ws.move_content(drag, host, placement, window, cx);
                }
            });
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::workspace::test_support;
    use rustterm::config::{AppConfig, LocalConfig, Profile};

    fn first_tab(cx: &mut gpui::VisualTestContext) -> (usize, Point<Pixels>) {
        cx.update(|window, cx| {
            let strip = &cx.global::<Targets>().strips[&window.window_handle().window_id()];
            let slot = strip.slots.first().expect("drag requires a visible tab");
            (
                slot.first,
                point(px(slot.left.midpoint(slot.right)), strip.hitbox.center().y),
            )
        })
    }

    fn start(cx: &mut gpui::VisualTestContext, from: Point<Pixels>) {
        cx.simulate_mouse_down(from, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(
            from + point(px(6.), px(1.)),
            MouseButton::Left,
            Default::default(),
        );
        assert!(cx.update(|_, cx| cx.global::<Targets>().active.is_some()));
    }

    fn drag(cx: &mut gpui::VisualTestContext, from: Point<Pixels>, to: Point<Pixels>) {
        start(cx, from);
        cx.simulate_mouse_move(to, MouseButton::Left, Default::default());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn dragging_a_regular_tab_over_a_pin_previews_its_actual_drop_position(
        app: &mut gpui::TestAppContext,
    ) {
        check_pin_boundary(app, false);
    }

    #[gpui::test]
    fn dragging_a_pin_over_regular_tabs_previews_its_actual_drop_position(
        app: &mut gpui::TestAppContext,
    ) {
        check_pin_boundary(app, true);
    }

    fn check_pin_boundary(app: &mut gpui::TestAppContext, dragging_pin: bool) {
        let (_dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        cx.simulate_resize(size(px(1480.), px(700.)));
        ws.update_in(cx, |ws, window, cx| {
            window.activate_window();
            for name in ["Second", "Third", "Fourth"] {
                let slot = ws.reserve_pane(None, None);
                ws.add_session(
                    Profile::local(name, LocalConfig::default()),
                    Err(anyhow::anyhow!("Disconnected")),
                    slot,
                    window,
                    cx,
                );
            }
            ws.set_tab_pinned(ws.primary.tabs[0].id, true, cx);
            ws.set_tab_pinned(ws.primary.tabs[1].id, true, cx);
            ws.set_active(if dragging_pin { 0 } else { 3 }, window, cx);
        });
        cx.run_until_parked();
        let (to, boundary) = cx.update(|window, cx| {
            let strip = &cx.global::<Targets>().strips[&window.window_handle().window_id()];
            let [first, second, _, last] = strip.slots.as_slice() else {
                panic!("expected two pinned and two regular tabs");
            };
            let x = if dragging_pin {
                last.right - 4.
            } else {
                first.left + 4.
            };
            (point(px(x), strip.hitbox.center().y), px(second.right))
        });
        let from = cx.debug_bounds("active-workspace-tab").unwrap().center();
        let preview = drop_on_strip(cx, from, to);
        let dropped = cx.debug_bounds("active-workspace-tab").unwrap();
        let edge = if dragging_pin {
            dropped.right()
        } else {
            dropped.left()
        };
        assert_eq!(edge, boundary);
        assert_eq!(preview, edge);
    }

    fn drop_on_strip(
        cx: &mut gpui::VisualTestContext,
        from: Point<Pixels>,
        to: Point<Pixels>,
    ) -> Pixels {
        drag(cx, from, to);
        let preview = cx.update(|_, cx| {
            let active = cx.global::<Targets>().active.as_ref().unwrap();
            let Some(Marker::Strip { x, .. }) = active.marker else {
                panic!("expected an insertion line");
            };
            x
        });
        cx.simulate_mouse_up(to, MouseButton::Left, Default::default());
        cx.run_until_parked();
        preview
    }

    #[gpui::test]
    fn a_member_drag_stays_inside_its_ssh_group_even_over_another_tab(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, ws, ref mut cx) = super::super::strip_tests::grouped_workspace(app);
        cx.simulate_resize(size(px(1480.), px(700.)));
        cx.run_until_parked();
        let [local, first, last] = ws.read_with(cx, |ws, _| {
            ws.primary
                .tabs
                .first_chunk::<3>()
                .unwrap()
                .each_ref()
                .map(|t| t.id)
        });
        let header = cx.debug_bounds("ssh-tab-group-expanded").unwrap();
        let from = cx.debug_bounds("active-workspace-tab").unwrap().center();
        let to = cx.update(|window, cx| {
            let strip = &cx.global::<Targets>().strips[&window.window_handle().window_id()];
            point(px(strip.slots[0].left + 3.), from.y)
        });
        let preview = drop_on_strip(cx, from, to);
        ws.read_with(cx, |ws, _| {
            assert_eq!(
                ws.primary.tabs.iter().map(|t| t.id).collect::<Vec<_>>(),
                [local, last, first]
            );
            assert_eq!(ws.primary.selected().unwrap().id, last);
        });
        assert_eq!(preview, header.right());
        assert_eq!(
            cx.debug_bounds("active-workspace-tab").unwrap().left(),
            preview
        );
    }

    #[gpui::test]
    fn group_drag_uses_the_same_insertion_line_at_the_start_and_in_empty_space(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, ws, ref mut cx) = super::super::strip_tests::grouped_workspace(app);
        cx.simulate_resize(size(px(1480.), px(700.)));
        let [local, first, last] = ws.update_in(cx, |ws, window, cx| {
            ws.set_active(0, window, cx);
            ws.primary
                .tabs
                .first_chunk::<3>()
                .unwrap()
                .each_ref()
                .map(|t| t.id)
        });
        cx.run_until_parked();
        let local_tab = cx.debug_bounds("active-workspace-tab").unwrap();
        let header = cx.debug_bounds("ssh-tab-group-expanded").unwrap();
        cx.simulate_click(header.center(), Default::default());
        cx.run_until_parked();
        for at_end in [false, true] {
            let header = cx.debug_bounds("ssh-tab-group-collapsed").unwrap();
            let to = if at_end {
                let plus = cx.debug_bounds("new-workspace-tab").unwrap();
                point(plus.right() + px(28.), header.center().y)
            } else {
                point(local_tab.left() + px(5.), header.center().y)
            };
            cx.simulate_mouse_down(header.center(), MouseButton::Left, Default::default());
            cx.simulate_mouse_move(
                header.center() + point(px(6.), px(0.)),
                MouseButton::Left,
                Default::default(),
            );
            cx.simulate_mouse_move(to, MouseButton::Left, Default::default());
            cx.run_until_parked();
            let local_bounds = cx.debug_bounds("active-workspace-tab").unwrap();
            let marker = if at_end {
                local_bounds.right()
            } else {
                local_bounds.left()
            };
            let line = cx.update(|window, _| {
                let scale = window.scale_factor();
                window.painted_quads().iter().any(|q| {
                    q.background == rgb(ui::colors().accent).into()
                        && q.bounds.left() == marker.scale(scale)
                        && q.bounds.size.width == px(2.).scale(scale)
                })
            });
            cx.simulate_mouse_up(to, MouseButton::Left, Default::default());
            cx.run_until_parked();
            ws.read_with(cx, |ws, _| {
                let order = ws.primary.tabs.iter().map(|t| t.id).collect::<Vec<_>>();
                assert_eq!(
                    order,
                    if at_end {
                        [local, first, last]
                    } else {
                        [first, last, local]
                    }
                );
                assert_eq!(ws.primary.selected().unwrap().id, local);
            });
            assert!(cx.debug_bounds("ssh-tab-group-collapsed").is_some());
            assert!(line, "missing group insertion line, at_end={at_end}");
        }
    }

    #[gpui::test]
    fn expanded_ssh_group_accepts_member_reordering_and_previews_external_drops_at_its_edges(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, ws, ref mut cx) = super::super::strip_tests::grouped_workspace(app);
        cx.simulate_resize(size(px(1480.), px(700.)));
        cx.run_until_parked();
        let order = |cx: &mut gpui::VisualTestContext| {
            ws.read_with(cx, |ws, _| {
                ws.primary.tabs.iter().map(|t| t.id).collect::<Vec<_>>()
            })
        };
        let [local, first, last] = order(cx)[..] else {
            panic!("expected a local tab and two SSH tabs");
        };
        let header = cx.debug_bounds("ssh-tab-group-expanded").unwrap();
        let last_tab = cx.debug_bounds("active-workspace-tab").unwrap();
        let (_, local_center) = first_tab(cx);
        let left = point(header.right() + px(5.), header.center().y);
        let right = point(last_tab.left() + px(5.), last_tab.center().y);
        let preview = drop_on_strip(cx, last_tab.center(), left);
        assert_eq!(order(cx), [local, last, first]);
        assert_eq!(preview, header.right());

        let before = drop_on_strip(cx, local_center, left);
        assert_eq!(order(cx), [local, last, first]);
        let after = drop_on_strip(cx, local_center, right);
        assert_eq!(order(cx), [last, first, local]);
        assert_eq!((before, after), (header.left(), last_tab.right()));
    }

    #[gpui::test]
    fn external_drop_keeps_offscreen_ssh_members_together_before_the_next_tab(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, ws, ref mut cx) = super::super::strip_tests::grouped_workspace(app);
        cx.simulate_resize(size(px(1100.), px(700.)));
        let mut expected = ws.update_in(cx, |ws, window, cx| {
            let ssh = ws
                .pane_profiles
                .current(&ws.primary.tabs[1].focused)
                .unwrap();
            let extra = std::iter::repeat_n(ssh.clone(), 6);
            for profile in extra.chain([Profile::local("Tail", LocalConfig::default())]) {
                let slot = ws.reserve_pane(None, None);
                ws.add_session(profile, Err(anyhow::anyhow!("offline")), slot, window, cx);
            }
            ws.set_active(0, window, cx);
            ws.primary.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>()
        });
        cx.run_until_parked();
        let (_, from) = first_tab(cx);
        let (to, edge) = cx.update(|window, cx| {
            let strip = &cx.global::<Targets>().strips[&window.window_handle().window_id()];
            let last = strip.slots.last().unwrap();
            assert!(last.group.is_some());
            assert!(strip.slots.len() < expected.len());
            (
                point(px(last.right - 3.), strip.hitbox.center().y),
                px(last.right),
            )
        });
        assert_eq!(drop_on_strip(cx, from, to), edge);
        let tail = expected.len() - 1;
        expected[..tail].rotate_left(1);
        ws.read_with(cx, |ws, _| {
            assert!(ws.primary.tabs.iter().map(|tab| tab.id).eq(expected));
        });
    }

    #[gpui::test]
    fn overflow_keeps_a_background_tab_visible_when_dragged_to_the_leading_edge(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, ws, ref mut cx) = super::super::strip_tests::overflowing_workspace(app);
        let (active, moved) = ws.update_in(cx, |ws, window, cx| {
            ws.set_active(0, window, cx);
            (ws.primary.tabs[0].id, ws.primary.tabs[1].id)
        });
        cx.run_until_parked();
        let first = cx.debug_bounds("active-workspace-tab").unwrap();
        let from = first.center() + point(first.size.width, px(0.));
        let to = point(first.left() + px(4.), first.center().y);
        assert_eq!(drop_on_strip(cx, from, to), first.left());
        ws.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.tabs[0].id, moved);
            assert_eq!(ws.primary.selected().unwrap().id, active);
        });
        assert_eq!(first_tab(cx).0, moved);
    }

    #[gpui::test]
    fn overflow_drop_after_a_visible_tab_keeps_hidden_tabs_after_it(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        cx.simulate_resize(size(px(860.), px(600.)));
        let mut expected = ws.update_in(cx, |ws, window, cx| {
            window.activate_window();
            for i in 1..7 {
                let slot = ws.reserve_pane(None, None);
                ws.add_session(
                    Profile::local(format!("Local {i}"), LocalConfig::default()),
                    Err(anyhow::anyhow!("Disconnected")),
                    slot,
                    window,
                    cx,
                );
            }
            ws.set_active(0, window, cx);
            ws.primary.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>()
        });
        cx.run_until_parked();
        let (first, from) = first_tab(cx);
        assert_eq!(first, expected[0]);
        let (visible, to) = cx.update(|window, cx| {
            let strip = &cx.global::<Targets>().strips[&window.window_handle().window_id()];
            let last = strip.slots.last().unwrap();
            (
                strip.slots.len(),
                point(px(last.right - 3.), strip.hitbox.center().y),
            )
        });
        assert!((2..expected.len()).contains(&visible));
        expected[..visible].rotate_left(1);
        drag(cx, from, to);
        cx.simulate_mouse_up(to, MouseButton::Left, Default::default());
        cx.run_until_parked();
        ws.read_with(cx, |ws, _| {
            let actual: Vec<_> = ws.primary.tabs.iter().map(|tab| tab.id).collect();
            assert_eq!(actual, expected);
        });
    }

    #[gpui::test]
    fn dragging_a_live_tab_to_an_edge_and_back_preserves_both_sessions(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::pane::Pane;
        let (_dir, ws, ref mut cx) = test_support::workspace(app, AppConfig::default());
        cx.simulate_resize(size(px(1500.), px(900.)));
        let (first, second, entity) = ws.update_in(cx, |ws, window, cx| {
            let first = ws.primary.focused();
            let Pane::Terminal(view) = &ws.panes[&first] else {
                panic!("terminal")
            };
            let entity = view.entity_id();
            let config = LocalConfig {
                #[cfg(unix)]
                shell: "/bin/true".into(),
                ..Default::default()
            };
            let slot = ws.reserve_pane(None, None);
            ws.add_session(
                Profile::local("Second", config.clone()),
                ws.local_session(&config),
                slot,
                window,
                cx,
            );
            (first, ws.primary.focused(), entity)
        });
        cx.run_until_parked();
        let (_, from) = first_tab(cx);
        let edge = cx.update(|window, _| point(px(18.), window.viewport_size().height / 2.));
        drag(cx, from, edge);
        cx.simulate_keystrokes("escape");
        cx.simulate_mouse_up(edge, MouseButton::Left, Default::default());
        cx.update(|_, cx| assert_eq!(ws.read(cx).primary.tabs.len(), 2));
        drag(cx, from, edge);
        cx.update(|_, cx| {
            let workspace = ws.read(cx);
            assert_eq!(workspace.primary.tabs.len(), 2);
            let active = cx.global::<Targets>().active.as_ref().unwrap();
            let Some(Marker::Pane {
                window,
                pane,
                edge: Edge::Left,
            }) = active.marker
            else {
                panic!("left edge preview")
            };
            assert_eq!(pane, second);
            assert!(
                workspace
                    .preview_split(active.drag, window, pane, Edge::Left, cx)
                    .is_some()
            );
        });
        cx.simulate_mouse_up(edge, MouseButton::Left, Default::default());
        cx.run_until_parked();
        cx.update(|_, cx| {
            let ws = ws.read(cx);
            assert_eq!(ws.primary.tabs.len(), 1);
            assert!(
                ws.detached.is_empty(),
                "the edge should split inside the current window"
            );
            assert_eq!(ws.primary.tabs[0].layout.leaves(), [first, second]);
            assert_eq!(ws.primary.focused(), first);
        });
        let grip = cx
            .debug_bounds("pane-drag-handle")
            .expect("split grip")
            .center();
        drag(cx, grip, from);
        cx.simulate_mouse_up(from, MouseButton::Left, Default::default());
        cx.run_until_parked();
        cx.update(|_, cx| {
            let ws = ws.read(cx);
            assert_eq!(ws.primary.tabs.len(), 2);
            assert!(ws.primary.tabs.iter().all(|tab| !tab.layout.is_split()));
            assert_eq!(ws.panes.len(), 2);
            assert!(matches!(&ws.panes[&first],Pane::Terminal(view) if view.entity_id()==entity));
        });
    }

    #[gpui::test]
    fn tool_overlay_does_not_accept_drops_on_the_hidden_session(app: &mut gpui::TestAppContext) {
        let (_dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let minimum = crate::app::workspace_window_options(Bounds::default())
            .window_min_size
            .expect("minimum workspace size");
        cx.simulate_resize(minimum);
        ws.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.open_session_tool(crate::app::pane::SessionTool::Commands, window, cx);
        });
        cx.run_until_parked();
        assert!(ws.read_with(cx, |ws, _| ws.primary.dock.overlay));
        let (_, origin) = first_tab(cx);
        let overlay = cx.debug_bounds("session-utility").unwrap().center();
        drag(cx, origin, overlay);
        assert!(cx.debug_bounds("tab-detach-preview").is_none());
        cx.simulate_mouse_up(overlay, MouseButton::Left, Default::default());
        cx.run_until_parked();
        ws.read_with(cx, |ws, _| {
            assert!(ws.detached.is_empty());
            assert!(ws.primary.dock.overlay);
        });
    }

    #[gpui::test]
    fn dropping_over_window_chrome_cancels_but_crossing_the_window_detaches(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        cx.simulate_resize(size(px(1360.), px(800.)));
        cx.run_until_parked();
        let (tab, origin) = first_tab(cx);
        let outside =
            cx.update(|window, _| point(window.viewport_size().width + px(90.), px(250.)));
        let footer = cx.debug_bounds("panel-buttons").unwrap().center();
        drag(cx, origin, footer);
        cx.simulate_mouse_up(footer, MouseButton::Left, Default::default());
        cx.run_until_parked();
        ws.read_with(cx, |ws, _| {
            assert!(
                ws.detached.is_empty(),
                "the footer is not a new-window target"
            );
            assert_eq!(ws.primary.tabs[0].id, tab);
        });
        drag(cx, origin, outside);
        cx.simulate_mouse_up(outside, MouseButton::Left, Default::default());
        cx.run_until_parked();
        ws.read_with(cx, |ws, _| {
            assert!(ws.primary.tabs.is_empty());
            assert_eq!(ws.detached.values().next().unwrap().tabs[0].id, tab);
        });
    }

    #[gpui::test]
    fn dragging_out_then_back_transfers_the_same_tab_and_escape_keeps_its_host(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, ws, ref mut main) = test_support::workspace(app, AppConfig::default());
        let (initial, origin) = first_tab(main);
        let outside = origin + point(px(0.), px(90.));
        start(main, origin);
        main.simulate_mouse_move(outside, MouseButton::Left, Default::default());
        main.run_until_parked();
        assert!(main.debug_bounds("tab-detach-preview").is_some());
        main.simulate_keystrokes("escape");
        main.simulate_mouse_up(outside, MouseButton::Left, Default::default());
        assert!(main.update(|_, cx| ws.read(cx).detached.is_empty()));
        start(main, origin);
        main.simulate_mouse_move(outside, MouseButton::Left, Default::default());
        main.simulate_mouse_up(outside, MouseButton::Left, Default::default());
        let other = main.update(|_, cx| {
            let ws = ws.read(cx);
            assert!(ws.primary.tabs.is_empty());
            let detached = ws.detached.values().next().unwrap();
            assert_eq!(detached.tabs[0].id, initial);
            detached.state.handle
        });
        let mut detached = gpui::VisualTestContext::from_window(other, main);
        let (_, origin) = first_tab(&mut detached);
        start(&mut detached, origin);
        let destination = main.update(|w, cx| {
            cx.global::<Targets>().strips[&w.window_handle().window_id()]
                .hitbox
                .center()
        });
        main.simulate_mouse_move(destination, MouseButton::Left, Default::default());
        main.simulate_mouse_up(destination, MouseButton::Left, Default::default());
        main.update(|_, cx| {
            assert_eq!(ws.read(cx).primary.tabs[0].id, initial);
            assert!(ws.read(cx).detached.is_empty());
        });
        let (_, origin) = first_tab(main);
        start(main, origin);
        Workspace::in_test_window(&ws, main, |ws, window, cx| {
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
