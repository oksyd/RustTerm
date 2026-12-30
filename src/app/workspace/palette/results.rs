use super::*;
use gpui::{ScrollStrategy, UniformListScrollHandle, uniform_list};

/// Keep the live rows and the cached saved profiles separate. An updated status
/// or selection should never copy the entire connection list.
#[derive(Clone)]
pub(super) struct Results {
    first: Rc<[Item]>,
    second: Rc<[Item]>,
    headings: bool,
}

impl Results {
    pub(super) fn connections(first: Rc<[Item]>, second: Rc<[Item]>) -> Self {
        let (first, second) = if first.is_empty() {
            (second, first)
        } else {
            (first, second)
        };
        Self {
            first,
            second,
            headings: true,
        }
    }

    pub(super) fn plain(first: Rc<[Item]>, second: Rc<[Item]>) -> Self {
        Self {
            first,
            second,
            headings: false,
        }
    }

    pub(super) fn len(&self) -> usize {
        self.first.len() + self.second.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &Item> {
        self.first.iter().chain(self.second.iter())
    }

    pub(super) fn get(&self, index: usize) -> Option<&Item> {
        self.first
            .get(index)
            .or_else(|| self.second.get(index - self.first.len()))
    }

    pub(super) fn match_index(&self, previous: &Self, index: usize) -> Option<usize> {
        let action = &previous.get(index)?.action;
        if self
            .get(index)
            .is_some_and(|item| action.same_target(&item.action))
        {
            return Some(index);
        }
        self.iter()
            .position(|item| action.same_target(&item.action))
    }

    // Section headings occupy their own visual row but never a selectable index.
    fn rows_through(&self, count: usize) -> usize {
        if self.headings && count > 0 {
            count + 1 + usize::from(count > self.first.len())
        } else {
            count
        }
    }

    pub(super) fn item_row(&self, index: usize) -> usize {
        self.rows_through(index + 1) - 1
    }

    pub(super) fn reveal(&self, index: usize, scroll: &UniformListScrollHandle) {
        if index < self.len() {
            scroll.scroll_to_item(self.item_row(index), ScrollStrategy::Center);
        }
    }

    fn row(&self, row: usize) -> Option<(usize, &Item, bool)> {
        let first = self.first.len();
        let (index, heading) = match row {
            _ if !self.headings => (row, false),
            0 => (0, true),
            _ if row <= first => (row - 1, false),
            _ if row == first + 1 => (first, true),
            _ => (row - 2, false),
        };
        Some((index, self.get(index)?, heading))
    }
}

impl Displayed {
    // If a wheel scroll left the keyboard selection offscreen, keep the first
    // visible result under the pointer when headings or row heights change.
    pub(super) fn keep_browsing(
        &self,
        selected: Option<usize>,
        items: &Results,
        height: gpui::Pixels,
        scroll: &UniformListScrollHandle,
    ) -> bool {
        let state = scroll.0.borrow();
        let handle = &state.base_handle;
        let offset = -handle.offset().y;
        if state.deferred_scroll_to_item.is_some()
            || selected.is_some_and(|index| {
                let y = self.row_height * self.items.item_row(index) - offset;
                y >= px(0.) && y + self.row_height <= handle.bounds().size.height
            })
        {
            return false;
        }
        if offset > px(0.)
            && let Some((index, _, _)) = self.items.row((offset / self.row_height).floor() as usize)
            && let Some(next) = items.match_index(&self.items, index)
        {
            let row = self.items.item_row(index);
            let new_row = items.item_row(next);
            if height != self.row_height || row != new_row {
                let clipped = (offset - self.row_height * row) / self.row_height;
                handle.set_offset(gpui::point(px(0.), -(height * (new_row as f32 + clipped))));
            }
        }
        true
    }
}

#[cfg(test)]
impl std::ops::Index<usize> for Results {
    type Output = Item;

    fn index(&self, index: usize) -> &Item {
        self.get(index).unwrap()
    }
}

fn heading(item: &Item) -> gpui::Div {
    let (id, label) = if matches!(item.action, Action::Switch { .. }) {
        ("quick-open-sessions", i18n_key::WORKSPACE_OPEN_SESSIONS)
    } else {
        ("quick-open-saved", i18n_key::WORKSPACE_QUICK_OPEN_SAVED)
    };
    div()
        .debug_selector(move || id.into())
        .px_3()
        .text_size(px(11.))
        .text_color(rgb(ui::colors().muted))
        .child(tr(label))
}

impl PaletteScope {
    pub(super) fn stacked(self, window: &Window) -> bool {
        self != Self::Commands && window.viewport_size().width < px(560.)
    }

    pub(super) fn row_height(self, window: &Window) -> gpui::Pixels {
        px(if self.stacked(window) { 56. } else { 38. })
    }
}

impl Palette {
    fn displayed_action(&self, index: usize) -> Option<Action> {
        let item = self.displayed_items.as_ref()?.items.get(index)?;
        Some(item.action.clone())
    }

    fn click_result(&mut self, index: usize, event: &gpui::ClickEvent) -> Option<Action> {
        let action = self.displayed_action(index)?;
        if matches!(event, gpui::ClickEvent::Mouse(_)) {
            let Pressed::Mouse(original) = self.pressed.take()? else {
                return None;
            };
            if !original.same_target(&action) {
                return None;
            }
        }
        self.selected = Some(index);
        Some(action)
    }

    pub(super) fn navigate(&mut self, items: &Results, key: &str, window: &Window, cx: &App) {
        let count = items.len();
        self.selected = match (key, self.active_selection(cx)) {
            _ if count == 0 => None,
            ("up", current) => Some((current.unwrap_or(0) + count - 1) % count),
            ("down", Some(current)) => Some((current + 1) % count),
            ("end", _) => Some(count - 1),
            (_, None) => Some(0),
            (_, Some(current)) => {
                let page = ui::page_rows(&self.scroll, f32::from(self.scope.row_height(window)));
                let row = items.item_row(current);
                ui::list_destination(key, Some(row), items.rows_through(count), page).and_then(
                    |dest| {
                        let (index, _, heading) = items.row(dest)?;
                        Some(if heading && dest < row {
                            index.saturating_sub(1)
                        } else {
                            index
                        })
                    },
                )
            }
        };
        if let Some(index) = self.selected {
            self.scroll
                .scroll_to_item(items.item_row(index), ui::navigation_scroll(key));
        }
    }
}

impl Workspace {
    pub(super) fn palette_results(
        &self,
        items: Results,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let panel = &self.ui_for(window).palette;
        let height = panel.scope.row_height(window);
        let rows = items.rows_through(items.len());
        let scroll = panel.scroll.0.borrow().base_handle.clone();
        let list = uniform_list(
            "palette-results",
            rows,
            cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                range
                    .filter_map(|row| {
                        let (index, item, is_heading) = items.row(row)?;
                        let container = div().w_full().h(height).flex().flex_col().justify_center();
                        if is_heading {
                            return Some(container.child(heading(item)).into_any_element());
                        }
                        let selected =
                            Some(index) == this.ui_for(window).palette.active_selection(cx);
                        let description =
                            this.palette_description(window, item, index, selected, cx);
                        let result = container
                            .id(item.element_id(index))
                            .tooltip(ui::hint(format!("{}\n{}", item.label, item.detail)))
                            .when(item.history_record().is_some(), |row| {
                                row.group("palette-history-row")
                            })
                            .px_3()
                            .cursor_pointer()
                            .when(selected, |row| row.bg(rgb(ui::colors().selected)))
                            .hover(|row| row.bg(rgb(ui::colors().hover)))
                            .child(description)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, _| {
                                    let panel = &mut this.ui_for_mut(window).palette;
                                    panel.pressed =
                                        panel.displayed_action(index).map(Pressed::Mouse);
                                }),
                            )
                            .on_click(cx.listener(move |this, event, window, cx| {
                                let panel = &mut this.ui_for_mut(window).palette;
                                if let Some(action) = panel.click_result(index, event) {
                                    this.run_palette_action(action, window, cx);
                                    cx.notify();
                                }
                            }));
                        Some(result.into_any_element())
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&panel.scroll)
        .map(ui::preserve_scroll_axes)
        .min_h_0()
        .flex_1();
        div()
            .relative()
            .when(
                panel.query.read(cx).focus_handle().is_focused(window),
                ui::preserve_input_focus,
            )
            .capture_any_mouse_down(preserve_pending_input(&panel.query))
            .flex()
            .flex_col()
            .min_h_0()
            .h((height * rows).min(px(420.)))
            .pr(px(ui::SCROLLBAR_WIDTH))
            .child(list)
            .child(ui::scrollbars("palette-results-bars", None, Some(scroll)))
    }
}
