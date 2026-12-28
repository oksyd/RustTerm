use super::{LibraryItem, Workspace};
use crate::app::ui;
use gpui::{Context, Window, div, prelude::*, px, rgb};
use rustterm::config::{Profile, Uuid};

pub(super) struct LibraryDrag {
    pub(super) id: Uuid,
    pub(super) group: bool,
}

struct LibraryDragPreview {
    name: String,
    scroll: gpui::ScrollHandle,
}

fn insertion_line(style: gpui::StyleRefinement, after: bool) -> gpui::StyleRefinement {
    let line = style.border_color(rgb(ui::colors().accent));
    if after {
        line.border_b_2()
    } else {
        line.border_t_2()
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
            cx.on_next_frame(window, move |preview, window, cx| {
                if !cx.has_active_drag() {
                    return;
                }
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
        drag: LibraryDrag,
        name: String,
    ) -> gpui::Stateful<gpui::Div> {
        let scroll = self.sidebar_scroll.clone();
        row.on_drag(drag, move |_, _, _, cx| {
            cx.new(|_| LibraryDragPreview {
                name: name.clone(),
                scroll: scroll.clone(),
            })
        })
    }

    pub(super) fn draggable_profile(
        &self,
        row: gpui::Stateful<gpui::Div>,
        index: usize,
        profile: &Profile,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let id = profile.id;
        let group = profile.group;
        let row =
            self.draggable_library_row(row, LibraryDrag { id, group: false }, profile.name.clone());
        if !cx.has_active_drag() {
            return row;
        }
        row.relative().children([false, true].map(|after| {
            div()
                .absolute()
                .left_0()
                .right_0()
                .h(gpui::relative(0.5))
                .when_else(after, |zone| zone.bottom_0(), |zone| zone.top_0())
                .drag_over::<LibraryDrag>(move |style, drag, _, _| {
                    if drag.id == id {
                        style
                    } else if drag.group {
                        style.bg(rgb(ui::colors().selected))
                    } else {
                        insertion_line(style, after)
                    }
                })
                .on_drop(cx.listener(move |this, drag: &LibraryDrag, window, cx| {
                    if drag.id == id {
                        return;
                    }
                    let before = if drag.group {
                        None
                    } else if after {
                        // Use the saved order, including siblings hidden by the filter.
                        this.config
                            .profiles
                            .iter()
                            .skip(index + 1)
                            .find(|p| p.group == group)
                            .map(|p| p.id)
                    } else {
                        Some(id)
                    };
                    this.move_library_item(drag, group, before, window, cx);
                }))
        }))
    }

    pub(super) fn group_drop_target(
        heading: gpui::Stateful<gpui::Div>,
        group: Option<Uuid>,
        parent: Option<Uuid>,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let heading = heading
            .drag_over::<LibraryDrag>(|style, _, _, _| style.bg(rgb(ui::colors().selected)))
            .on_drop(cx.listener(move |this, drag: &LibraryDrag, window, cx| {
                this.move_library_item(drag, group, None, window, cx);
            }));
        let Some(id) = group.filter(|_| cx.has_active_drag()) else {
            return heading;
        };
        // Only groups use the edges for sibling ordering. Connections can
        // drop anywhere on the heading.
        heading.children([false, true].map(|after| {
            div()
                .absolute()
                .when_else(after, |zone| zone.bottom_0(), |zone| zone.top_0())
                .left_0()
                .right_0()
                .h(px(5.))
                .drag_over::<LibraryDrag>(move |style, drag, _, _| {
                    if drag.group && drag.id != id {
                        insertion_line(style, after)
                    } else {
                        style
                    }
                })
                .on_drop(cx.listener(move |this, drag: &LibraryDrag, window, cx| {
                    if !drag.group {
                        this.move_library_item(drag, group, None, window, cx);
                    } else if drag.id != id {
                        let before = if after {
                            // The next sibling can be hidden by a filter.
                            this.config
                                .groups
                                .iter()
                                .filter(|g| g.parent == parent)
                                .skip_while(|g| g.id != id)
                                .nth(1)
                                .map(|g| g.id)
                        } else {
                            Some(id)
                        };
                        this.move_library_item(drag, parent, before, window, cx);
                    }
                }))
        }))
    }

    pub(super) fn move_library_item(
        &mut self,
        drag: &LibraryDrag,
        group: Option<Uuid>,
        before: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.closing
            || self.lock_screen.locked
            || self.primary.ui.dialog.modal.is_some()
            || self.primary.state.prompts.is_busy()
            || before == Some(drag.id)
        {
            return;
        }
        let moved = if drag.group {
            if self.config.move_group(drag.id, group, before).is_err() {
                return;
            }
            LibraryItem::Group(Some(drag.id))
        } else {
            let Some(from) = self
                .config
                .profiles
                .iter()
                .position(|item| item.id == drag.id)
            else {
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
            LibraryItem::Profile(drag.id)
        };
        self.reveal_library_item(moved);
        if self.sidebar_focus.is_focused(window) {
            self.release_rdp_control(cx);
            self.focus_library(window, cx);
        }
        self.save(cx);
        cx.notify();
    }
}
