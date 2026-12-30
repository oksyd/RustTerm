use super::{LibraryItem, Workspace};
use crate::app::ui;
use gpui::{
    Bounds, Context, DispatchPhase, HitboxBehavior, MouseButton, MouseUpEvent, Pixels, Window, div,
    prelude::*, px, rgb,
};
use rustterm::config::Uuid;

pub(in crate::app::workspace) struct LibraryDragPreview {
    source: LibraryItem,
    name: String,
    scroll: gpui::ScrollHandle,
    _activation: gpui::Subscription,
}

#[derive(Clone, Copy)]
enum Placement {
    Into(Option<Uuid>),
    Before(Uuid),
    After(Uuid),
}

impl Placement {
    fn at(
        source: LibraryItem,
        target: LibraryItem,
        parent: Option<Uuid>,
        bounds: Bounds<Pixels>,
        y: Pixels,
    ) -> Self {
        match (source, target) {
            (LibraryItem::Profile(_), LibraryItem::Profile(id)) => {
                if y < bounds.center().y {
                    Self::Before(id)
                } else {
                    Self::After(id)
                }
            }
            (LibraryItem::Group(_), LibraryItem::Group(Some(id))) if y < bounds.top() + px(5.) => {
                Self::Before(id)
            }
            (LibraryItem::Group(_), LibraryItem::Group(Some(id)))
                if y >= bounds.bottom() - px(5.) =>
            {
                Self::After(id)
            }
            (_, LibraryItem::Group(group)) => Self::Into(group),
            (_, LibraryItem::Profile(_)) => Self::Into(parent),
        }
    }

    fn paint(self, mut bounds: Bounds<Pixels>, window: &mut Window) {
        let accent = ui::colors().accent;
        if matches!(self, Self::Into(_)) {
            window.paint_quad(gpui::fill(bounds, gpui::rgba((accent << 8) | 0x28)));
            return;
        }
        if matches!(self, Self::After(_)) {
            bounds.origin.y = bounds.bottom() - px(2.);
        }
        bounds.size.height = px(2.);
        window.paint_quad(gpui::fill(bounds, rgb(accent)));
    }
}

impl LibraryDragPreview {
    fn edge(&self, window: &Window) -> gpui::Pixels {
        let bounds = self.scroll.bounds();
        let pointer = window.mouse_position();
        if !bounds.contains(&pointer) {
            return px(0.);
        }
        let inset = px(32.).min(bounds.size.height / 2.);
        let y = pointer.y - bounds.top();
        y.clamp(inset, bounds.size.height - inset) - y
    }
}

impl gpui::Render for LibraryDragPreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Scroll before the next layout so the drop target and insertion line agree.
        if self.edge(window) != px(0.) {
            let now = cx.background_executor().now();
            let preview = cx.weak_entity();
            window.on_next_frame(move |window, cx| {
                let Some(view) = preview.upgrade() else {
                    return;
                };
                let preview = view.read(cx);
                let elapsed = cx
                    .background_executor()
                    .now()
                    .saturating_duration_since(now);
                let dy = preview.edge(window) * (elapsed.as_secs_f32().min(0.05) * 24.);
                let mut offset = preview.scroll.offset();
                offset.y = (offset.y + dy).clamp(-preview.scroll.max_offset().y, px(0.));
                if offset != preview.scroll.offset() {
                    preview.scroll.set_offset(offset);
                    window.refresh();
                }
            });
        }
        div()
            .px_3()
            .py_2()
            .rounded(px(4.))
            .bg(rgb(ui::colors().selected))
            .text_color(rgb(ui::colors().text))
            .child(self.name.clone())
    }
}

impl Workspace {
    pub(super) fn draggable_library_row(
        &self,
        row: gpui::Stateful<gpui::Div>,
        source: LibraryItem,
        name: String,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let scroll = self.sidebar_scroll.handle.clone();
        let started = cx.listener(|this, preview: &gpui::Entity<LibraryDragPreview>, _, cx| {
            this.library_drag = Some(preview.downgrade());
            cx.notify();
        });
        row.on_drag(source, move |source, _, window, cx| {
            let preview = cx.new(|cx| LibraryDragPreview {
                source: *source,
                name: name.clone(),
                scroll: scroll.clone(),
                // Library moves are local to this window. Only a continuous
                // drag in the tree may change a saved connection's group.
                _activation: cx.observe_window_activation(window, |_, window, cx| {
                    if !window.is_window_active() {
                        cx.stop_active_drag(window);
                    }
                }),
            });
            started(&preview, window, cx);
            preview
        })
    }

    pub(super) fn library_drop_target(
        &self,
        row: gpui::Stateful<gpui::Div>,
        target: LibraryItem,
        parent: Option<Uuid>,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let Some(preview) = self.library_drag.as_ref().and_then(|drag| drag.upgrade()) else {
            return row;
        };
        let source = preview.read(cx).source;
        if source == target {
            return row;
        }
        let gesture = preview.downgrade();
        let dropped = cx.listener(move |this, placement: &Placement, window, cx| {
            if this.library_drag.as_ref() != Some(&gesture) || gesture.upgrade().is_none() {
                return;
            }
            this.library_drag = None;
            cx.stop_active_drag(window);
            cx.stop_propagation();
            let (group, before) = match *placement {
                Placement::Into(group) => (group, None),
                Placement::Before(id) => (parent, Some(id)),
                Placement::After(id) => (parent, this.next_sibling(target, parent, id)),
            };
            this.move_library_item(source, group, before, window, cx);
        });
        // GPUI suppresses hover after a key press. Use the pointer for both
        // the insertion mark and the drop, including after autoscroll.
        row.relative().child(
            gpui::canvas(
                |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                move |bounds, hitbox, window, _| {
                    let placement = move |y| Placement::at(source, target, parent, bounds, y);
                    if hitbox.should_handle_scroll(window) {
                        placement(window.mouse_position().y).paint(bounds, window);
                    }
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble
                            && event.button == MouseButton::Left
                            && cx.has_active_drag()
                            && bounds.contains(&event.position)
                            && hitbox.is_hovered_at(event.position, window)
                        {
                            dropped(&placement(event.position.y), window, cx);
                        }
                    });
                },
            )
            .absolute()
            .inset_0(),
        )
    }

    // The next sibling in the saved order can be hidden by a filter.
    fn next_sibling(&self, target: LibraryItem, parent: Option<Uuid>, id: Uuid) -> Option<Uuid> {
        match target {
            LibraryItem::Profile(_) => self
                .config
                .profiles
                .iter()
                .filter(|p| p.group == parent)
                .skip_while(|p| p.id != id)
                .nth(1)
                .map(|p| p.id),
            LibraryItem::Group(_) => self
                .config
                .groups
                .iter()
                .filter(|g| g.parent == parent)
                .skip_while(|g| g.id != id)
                .nth(1)
                .map(|g| g.id),
        }
    }

    pub(super) fn move_library_item(
        &mut self,
        source: LibraryItem,
        group: Option<Uuid>,
        before: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.closing
            || self.lock_screen.locked
            || self.primary.ui.dialog.modal.is_some()
            || self.primary.state.prompts.is_busy()
        {
            return;
        }
        match source {
            LibraryItem::Group(None) => return,
            LibraryItem::Group(Some(id)) => {
                if self.config.move_group(id, group, before).is_err() {
                    return;
                }
            }
            LibraryItem::Profile(id) => {
                if before == Some(id) {
                    return;
                }
                let Some(from) = self.config.profiles.iter().position(|item| item.id == id) else {
                    return;
                };
                let mut item = self.config.profiles.remove(from);
                item.group = group;
                let to = before
                    .and_then(|id| self.config.profiles.iter().position(|item| item.id == id))
                    .or_else(|| {
                        self.config
                            .profiles
                            .iter()
                            .rposition(|item| item.group == group)
                            .map(|i| i + 1)
                    })
                    .unwrap_or(self.config.profiles.len());
                self.config.profiles.insert(to, item);
            }
        }
        self.reveal_library_item(source);
        if self.sidebar_focus.is_focused(window) {
            self.release_rdp_control(cx);
            self.focus_library(window, cx);
        }
        self.save(cx);
        cx.notify();
    }
}
