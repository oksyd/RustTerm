use super::Workspace;
use crate::app::ui;
use gpui::{Bounds, Context, Div, Pixels, ScrollHandle, Window, div, point, prelude::*, px, size};
use std::{cell::RefCell, ops::Range, rc::Rc};

// GPUI indexes physical children, including spacers. Keyboard navigation,
// drag targets and search anchors all refer to logical tree rows instead.
#[derive(Clone, Default)]
pub(in crate::app::workspace) struct LibraryScroll {
    pub(super) handle: ScrollHandle,
    rows: Rc<RefCell<Rows>>,
}

#[derive(Default)]
struct Rows {
    // Includes the end of the final row.
    edges: Rc<[Pixels]>,
    reveal: Option<usize>,
}

impl Rows {
    fn at(&self, y: Pixels) -> usize {
        self.edges
            .partition_point(|&edge| edge <= y)
            .saturating_sub(1)
            .min(self.edges.len().saturating_sub(2))
    }
}

impl LibraryScroll {
    pub(super) fn bounds(&self) -> Bounds<Pixels> {
        self.handle.bounds()
    }

    pub(super) fn offset(&self) -> gpui::Point<Pixels> {
        self.handle.offset()
    }

    pub(super) fn top_item(&self) -> usize {
        self.rows.borrow().at(-self.offset().y)
    }

    pub(super) fn bottom_item(&self) -> usize {
        self.rows
            .borrow()
            .at(self.bounds().size.height - self.offset().y)
    }

    pub(super) fn logical_scroll_top(&self) -> (usize, Pixels) {
        let index = self.top_item();
        let top = self
            .rows
            .borrow()
            .edges
            .get(index)
            .copied()
            .unwrap_or_default();
        (index, top + self.offset().y)
    }

    pub(super) fn bounds_for_item(&self, index: usize) -> Option<Bounds<Pixels>> {
        let rows = self.rows.borrow();
        let top = *rows.edges.get(index)?;
        let height = *rows.edges.get(index + 1)? - top;
        let bounds = self.bounds();
        Some(Bounds::new(
            point(bounds.left(), bounds.top() + top),
            size(bounds.size.width, height),
        ))
    }

    pub(super) fn scroll_to_item(&self, index: usize) {
        // A filter or fold may have changed since the last layout.
        self.rows.borrow_mut().reveal = Some(index);
    }

    pub(super) fn set_offset(&self, offset: gpui::Point<Pixels>) {
        self.rows.borrow_mut().reveal = None;
        self.handle.set_offset(offset);
    }

    fn visible(&self, index: usize) -> bool {
        let viewport = self.bounds();
        !viewport.is_empty()
            && self.bounds_for_item(index).is_some_and(|item| {
                let row = item + self.offset();
                ui::fully_visible(row, viewport)
                    || (row.top() <= viewport.top() && row.bottom() >= viewport.bottom())
            })
    }

    pub(super) fn ensure_visible(&self, index: usize, cx: &mut Context<Workspace>) -> bool {
        if self.visible(index) {
            return true;
        }
        self.scroll_to_item(index);
        cx.notify();
        false
    }

    pub(super) fn layout(
        &self,
        edges: &Rc<[Pixels]>,
        selected: Option<usize>,
        window: &Window,
        cx: &Context<Workspace>,
    ) -> (Div, Range<usize>, Pixels) {
        let follow = selected.filter(|&index| self.visible(index));
        let mut rows = self.rows.borrow_mut();
        rows.edges = edges.clone();
        let height = if self.bounds().is_empty() {
            window.viewport_size().height
        } else {
            self.bounds().size.height
        };
        let count = rows.edges.len() - 1;
        let target = rows.reveal.take().or(follow).filter(|&i| i < count);
        let mut top = -self.offset().y;
        if let Some(i) = target {
            top = top.max(rows.edges[i + 1] - height).min(rows.edges[i]);
            self.handle.set_offset(point(px(0.), -top));
        }
        // Anticipate the scroll clamp when folding or filtering near the
        // bottom. Leave one extra row at each edge for partial wheel steps.
        let first = top.min((rows.edges[count] - height).max(px(0.)));
        let start = rows.at(first).saturating_sub(1);
        let end = (rows.at(top + height) + 2).min(count);
        let before = rows.edges[start];
        let bottom = rows.edges[end];
        let after = rows.edges[count] - bottom;
        if let Some(i) = target {
            // Let GPUI finish the reveal against the actual resized viewport.
            self.handle
                .scroll_to_item(i - start + usize::from(start != 0));
        }
        let scroll = self.handle.clone();
        let view = cx.entity_id();
        let list = div()
            .when(start != 0, |list| list.child(div().h(before)))
            .on_children_prepainted(move |_, _, cx| {
                // A resize or offset clamp can expose a spacer during layout.
                // Only redraw if there are missing rows, never for rounding.
                let top = -scroll.offset().y;
                if top < before || (end < count && top + scroll.bounds().size.height > bottom) {
                    cx.defer(move |cx| cx.notify(view));
                }
            });
        (list, start..end, after)
    }
}
