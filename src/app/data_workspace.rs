//! Layout shared by the SQL, Redis and Elasticsearch workspaces.
use super::ui;
use gpui::{Div, ElementId, ScrollHandle, Stateful, div, prelude::*, px, rgb};

/// Choosing content in a single-column pane must not close a docked sidebar.
#[derive(Clone, Copy)]
pub(super) struct Sidebar {
    wide: bool,
    compact: bool,
}

impl Default for Sidebar {
    fn default() -> Self {
        Self {
            wide: true,
            compact: true,
        }
    }
}

impl Sidebar {
    pub fn with_document() -> Self {
        Self {
            wide: true,
            compact: false,
        }
    }

    pub fn visible(self, compact: bool) -> bool {
        if compact { self.compact } else { self.wide }
    }

    pub fn set_open(&mut self, open: bool, compact: bool) {
        if !compact {
            self.wide = open;
        }
        self.compact = open;
    }

    pub fn show_document(&mut self) {
        self.compact = false;
    }
}

pub(super) fn strip(id: &'static str, scroll: &ScrollHandle) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.into())
        .flex()
        .flex_1()
        .h_full()
        .min_w_0()
        .overflow_x_scroll()
        .track_scroll(scroll)
}

pub(super) fn tab(id: impl Into<ElementId>, active: bool) -> Stateful<Div> {
    let theme = ui::colors();
    div()
        .id(id)
        .h_full()
        .flex()
        .items_center()
        .flex_shrink_0()
        .px(px(8.))
        .gap(px(6.))
        .cursor_pointer()
        .tab_index(0)
        .border_b_2()
        .text_size(px(12.))
        .border_color(if active {
            rgb(theme.accent)
        } else {
            gpui::rgba(0)
        })
        .text_color(rgb(if active { theme.text } else { theme.muted }))
        .hover(|s| s.bg(rgb(theme.hover)))
        .when(active, |d| d.bg(rgb(theme.bg)))
}

/// A single drag coordinate also works when the pane is split or detached.
pub(super) fn editor_divider<T: 'static>(
    id: &'static str,
    cx: &gpui::Context<T>,
    start: impl Fn(&mut T, Option<f32>, &mut gpui::Context<T>) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.into())
        .h(px(5.))
        .w_full()
        .flex_shrink_0()
        .bg(rgb(ui::colors().border))
        .cursor(gpui::CursorStyle::ResizeUpDown)
        .hover(|s| s.bg(rgb(ui::colors().accent)))
        .tooltip(ui::hint(rustterm::i18n::tr(
            rustterm::i18n::messages::COMMON_EDITOR_RESIZE,
        )))
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                let position = (event.click_count != 2).then_some(f32::from(event.position.y));
                start(view, position, cx);
                window.prevent_default();
                cx.stop_propagation();
            }),
        )
}

pub(super) fn editor_height(requested: f32, pane_height: f32) -> f32 {
    requested.clamp(80., (pane_height - 290.).clamp(80., 2000.))
}
