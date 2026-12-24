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

    // Section headings occupy their own visual row but never a selectable index.
    pub(super) fn rows_through(&self, count: usize) -> usize {
        if self.headings && count > 0 {
            count + 1 + usize::from(count > self.first.len())
        } else {
            count
        }
    }

    pub(super) fn reveal(&self, index: usize, scroll: &UniformListScrollHandle) {
        if index < self.len() {
            scroll.scroll_to_item(self.rows_through(index + 1) - 1, ScrollStrategy::Center);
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

    fn row_height(self, window: &Window) -> gpui::Pixels {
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

    pub(super) fn navigate(&mut self, items: &Results, key: &str, window: &Window) {
        let count = items.len();
        self.selected = match (key, self.selected) {
            _ if count == 0 => None,
            ("up", current) => Some((current.unwrap_or(0) + count - 1) % count),
            ("down", Some(current)) => Some((current + 1) % count),
            (_, None) => Some(0),
            (_, Some(current)) => {
                let page = ui::page_rows(&self.scroll, f32::from(self.scope.row_height(window)));
                let row = items.rows_through(current + 1) - 1;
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
            items.reveal(index, &self.scroll);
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
                        let container = div().h(height).flex().flex_col().justify_center();
                        if is_heading {
                            return Some(container.child(heading(item)).into_any_element());
                        }
                        let selected = Some(index) == this.ui_for(window).palette.selected;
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
        .track_scroll(panel.scroll.clone())
        .map(ui::preserve_scroll_axes)
        .min_h_0()
        .flex_1();
        div()
            .relative()
            .flex()
            .flex_col()
            .min_h_0()
            .h((height * rows).min(px(420.)))
            .pr(px(ui::SCROLLBAR_WIDTH))
            .child(list)
            .child(ui::scrollbars("palette-results-bars", None, Some(scroll)))
    }
}
