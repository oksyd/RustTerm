use super::*;
use crate::app::ui::Icon;
use gpui::{AnyElement, Div, UniformListScrollHandle, div, prelude::*, px, rgb, uniform_list};

pub(super) const WIDTH: f32 = 240.;

impl Query {
    fn scope(&self) -> &str {
        self.index
            .as_deref()
            .unwrap_or_else(|| tr(msg::ES_ALL_INDICES))
    }

    fn preview(&self) -> String {
        self.body
            .chars()
            .take(200)
            .collect::<String>()
            .replace(['\n', '\r'], " ")
    }
}

impl ElasticsearchView {
    pub(super) fn compact(&self) -> bool {
        self.viewport_size.0 < WIDTH + 510.
    }

    fn may_navigate(&self) -> bool {
        self.task.is_none()
            && !self.window_state.is_locked()
            && !self.window_state.prompts.is_blocked()
    }

    fn select_index(&mut self, index: Option<String>, cx: &mut Context<Self>) {
        if !self.may_navigate() {
            return;
        }
        self.browser_cursor = None;
        if self.selected != index {
            self.selected = index;
            self.results = Results::default();
            if self.client.is_some() {
                self.error = None;
            }
        }
        self.sidebar.show_document();
        cx.notify();
    }

    fn restore_history(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_navigate() || self.input_composing(cx) {
            return;
        }
        let Some(query) = self.history.get(index).cloned() else {
            return;
        };
        if self.editor_has_draft(cx) {
            let current = self.editor_query(cx);
            self.drafts.retain(|draft| draft != &current);
            if self.drafts.len() >= HISTORY_ITEMS {
                self.results
                    .set_error(Target::Search, Some(msg::ES_DRAFT_LIMIT.into()));
                self.focus_query(window, cx);
                return;
            }
            self.drafts.push_front(current);
        }
        self.open_query(query, window, cx);
    }

    fn return_to_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_navigate() || self.input_composing(cx) {
            return;
        }
        let Some(query) = self.drafts.pop_front() else {
            return;
        };
        // Rotate edits to the back so repeated returns reach every unsubmitted query.
        if self.editor_has_draft(cx) {
            let current = self.editor_query(cx);
            if current != query && !self.drafts.contains(&current) {
                self.drafts.push_back(current);
            }
        }
        self.open_query(query, window, cx);
    }

    fn open_query(&mut self, query: Query, window: &mut Window, cx: &mut Context<Self>) {
        self.select_index(query.index, cx);
        self.results.set_error(Target::Search, None);
        self.query
            .update(cx, |input, cx| input.set_value(query.body, cx));
        self.focus_query(window, cx);
    }

    pub(super) fn draft_button(&self, cx: &Context<Self>) -> Option<gpui::Stateful<Div>> {
        let next = self.drafts.front()?;
        Some(
            ui::text_button_enabled(
                "es-return-draft",
                msg::ES_RETURN_DRAFT,
                ui::ButtonStyle::Neutral,
                self.may_navigate(),
            )
            .debug_selector(|| "es-return-draft".into())
            .flex_shrink_0()
            .px_2()
            .h(px(24.))
            .text_size(px(11.))
            .when(self.drafts.len() > 1, |d| {
                d.child(format!(" ({})", self.drafts.len()))
            })
            .tooltip(ui::hint(format!("{}\n{}", next.scope(), next.preview())))
            .on_click(cx.listener(|this, _, window, cx| this.return_to_draft(window, cx))),
        )
    }

    fn browser_controls(&self, filter: &Entity<TextInput>, cx: &mut Context<Self>) -> [Div; 2] {
        let history = self.history_open;
        let tabs = render::tab_bar()
            .children(
                [
                    ("es-index-tab", msg::ES_INDICES, false),
                    ("es-history-tab", msg::ES_HISTORY, true),
                ]
                .map(|(id, label, open_history)| {
                    render::tab(id, label, history == open_history, true).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.history_open = open_history;
                            this.browser_cursor = None;
                            cx.notify();
                        },
                    ))
                }),
            )
            .child(div().flex_1())
            .when(history, |d| {
                d.child(
                    ui::icon_button_enabled(
                        "es-clear-history",
                        Icon::Trash,
                        tr(msg::ES_CLEAR_HISTORY),
                        !self.history.is_empty(),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        if !this.window_state.is_locked() && !this.window_state.prompts.is_blocked()
                        {
                            this.history.clear();
                            this.browser_cursor = None;
                            this.history_filter
                                .update(cx, |filter, cx| filter.clear(cx));
                            cx.notify();
                        }
                    })),
                )
            })
            .when(!history, |d| {
                d.child(
                    ui::icon_button_with_reason(
                        "es-refresh",
                        Icon::Refresh,
                        msg::ES_REFRESH,
                        self.request_blocker(),
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                )
            });

        [
            tabs,
            ui::dock_toolbar()
                .px_2()
                .h(px(44.))
                .child(div().flex_1().min_w_0().child(filter.clone())),
        ]
    }
    pub(super) fn browser_filter(&self) -> &Entity<TextInput> {
        if self.history_open {
            &self.history_filter
        } else {
            &self.filter
        }
    }

    pub(super) fn browser_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = &event.keystroke;
        if !self.browser_open()
            || key.modifiers != gpui::Modifiers::default()
            || !matches!(key.key.as_str(), "escape" | "enter" | "up" | "down")
            || self.input_composing(cx)
            || self.window_state.is_locked()
            || self.window_state.prompts.is_blocked()
            || !self
                .browser_filter()
                .read(cx)
                .focus_handle()
                .is_focused(window)
        {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
        if key.key == "escape" {
            self.browser_cursor = None;
            if self.browser_filter().read(cx).value().is_empty() {
                self.sidebar.show_document();
                self.focus.focus(window, cx);
            } else {
                self.browser_filter()
                    .update(cx, |filter, cx| filter.clear(cx));
            }
            cx.notify();
            return;
        }
        let (_, rows) = self.browser_matches(self.browser_filter(), cx);
        let Some(last) = rows.len().checked_sub(1) else {
            return;
        };
        if key.key == "enter" {
            let Some(index) = self
                .browser_cursor
                .or((last == 0).then_some(0))
                .and_then(|i| rows.get(i))
            else {
                return;
            };
            if self.history_open {
                self.restore_history(*index, window, cx);
            } else if self.may_navigate()
                && let Some(entry) = self.indices.get(*index)
            {
                self.select_index(Some(entry.index.clone()), cx);
                if self.results.target == Target::Search && self.editor_open {
                    self.query.read(cx).focus_handle().focus(window, cx);
                } else {
                    self.focus.focus(window, cx);
                }
            }
            return;
        }
        let next = if key.key == "down" {
            self.browser_cursor.map_or(0, |i| (i + 1).min(last))
        } else {
            self.browser_cursor
                .map_or(last, |i| i.saturating_sub(1).min(last))
        };
        self.browser_cursor = Some(next);
        let handle = if self.history_open {
            &self.history_scroll
        } else {
            &self.index_scroll
        };
        handle.scroll_to_item(next, gpui::ScrollStrategy::Center);
        cx.notify();
    }

    fn browser_matches(&self, filter: &Entity<TextInput>, cx: &App) -> (usize, Vec<usize>) {
        let filter = filter.read(cx).value().trim().to_lowercase();
        if self.history_open {
            (
                self.history.len(),
                self.history
                    .iter()
                    .enumerate()
                    .filter_map(|(index, query)| {
                        (filter.is_empty()
                            || query.scope().to_lowercase().contains(&filter)
                            || query.body.to_lowercase().contains(&filter))
                        .then_some(index)
                    })
                    .collect::<Vec<_>>(),
            )
        } else {
            (
                self.indices.len(),
                self.indices
                    .iter()
                    .enumerate()
                    .filter_map(|(i, entry)| {
                        (filter.is_empty() || entry.index.to_lowercase().contains(&filter))
                            .then_some(i)
                    })
                    .collect(),
            )
        }
    }
    pub(super) fn render_browser(&self, cx: &mut Context<Self>) -> Div {
        let history = self.history_open;
        let filter = self.browser_filter();
        let mut browser = div()
            .flex()
            .flex_col()
            .min_h_0()
            .flex_shrink_0()
            .border_r_1()
            .border_color(rgb(ui::colors().border))
            .bg(rgb(ui::colors().surface))
            .text_size(px(ui::metrics::BODY))
            .when(self.compact(), |panel| panel.flex_1().min_w_0())
            .when(!self.compact(), |panel| panel.w(px(WIDTH)))
            .children(self.browser_controls(filter, cx))
            .when(!history, |d| {
                d.child(
                    div()
                        .pr(px(ui::SCROLLBAR_WIDTH))
                        .child(self.index_row(None, 0, false, cx)),
                )
            });
        let (total, rows) = self.browser_matches(filter, cx);
        let count = rows.len();
        if count == 0 {
            let label = match (history, total == 0) {
                (true, true) => msg::ES_HISTORY_EMPTY,
                (true, false) => msg::ES_HISTORY_NO_MATCH,
                (false, true) if self.task.is_some() => msg::ES_LOADING,
                (false, _) => msg::ES_NO_INDICES,
            };
            browser = browser.child(
                div()
                    .p_3()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .text_size(px(12.))
                    .text_color(rgb(ui::colors().muted))
                    .child(tr(label)),
            );
        } else {
            let handle = if history {
                &self.history_scroll
            } else {
                &self.index_scroll
            };
            let id = if history {
                "es-history-list"
            } else {
                "es-index-list"
            };
            browser = browser.child(browser_list(
                handle,
                uniform_list(
                    id,
                    count,
                    cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                        let cursor = this.browser_cursor.filter(|_| {
                            this.browser_filter()
                                .read(cx)
                                .focus_handle()
                                .is_focused(window)
                        });
                        range
                            .filter_map(|row| {
                                let index = *rows.get(row)?;
                                if history {
                                    Some(this.history_row(
                                        this.history.get(index)?,
                                        index,
                                        cursor == Some(row),
                                        cx,
                                    ))
                                } else {
                                    Some(this.index_row(
                                        Some(this.indices.get(index)?),
                                        index,
                                        cursor == Some(row),
                                        cx,
                                    ))
                                }
                            })
                            .collect()
                    }),
                ),
            ));
        }
        browser.child(
            ui::dock_footer()
                .child(tr(if history {
                    msg::ES_HISTORY
                } else {
                    msg::ES_INDICES
                }))
                .child(div().flex_1())
                .child(if count == total {
                    count.to_string()
                } else {
                    format!("{count} / {total}")
                })
                .when(!history && self.indices_truncated, |d| {
                    d.child(
                        div()
                            .id("es-truncated")
                            .text_color(rgb(ui::colors().warning))
                            .tooltip(ui::hint(tr(msg::ES_INDEX_LIMIT)))
                            .child("…"),
                    )
                }),
        )
    }

    fn index_row(
        &self,
        index: Option<&Index>,
        position: usize,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = index.map(|entry| &entry.index) == self.selected.as_ref();
        let name = index.map(|entry| entry.index.clone());
        let label = name
            .clone()
            .unwrap_or_else(|| tr(msg::ES_ALL_INDICES).to_owned());
        let attributes = index.map_or(&[][..], |entry| entry.attributes.as_slice());
        let tooltip = if attributes.is_empty() {
            label.clone()
        } else {
            let states = attributes
                .iter()
                .map(|name| attribute_name(name))
                .collect::<Vec<_>>()
                .join(" · ");
            format!("{label}\n{states}")
        };
        let meta = attributes
            .iter()
            .filter(|name| name.as_str() != "open")
            .map(|name| attribute_name(name))
            .collect::<Vec<_>>()
            .join(" · ");
        let id = if index.is_some() {
            "es-index"
        } else {
            "es-all-indices"
        };
        div()
            .id((id, position))
            .w_full()
            .debug_selector(move || format!("{id}-{position}"))
            .flex()
            .items_center()
            .min_w_0()
            .gap_2()
            .px_3()
            .h(px(ui::metrics::ROW))
            .flex_shrink_0()
            .border_l_2()
            .border_color(rgb(if selected {
                ui::colors().accent
            } else {
                ui::colors().surface
            }))
            .cursor_pointer()
            .tooltip(ui::hint(tooltip))
            .when(selected, |d| {
                d.bg(rgb(ui::colors().selected))
                    .text_color(rgb(ui::colors().accent))
            })
            .when(!selected, |d| d.hover(|s| s.bg(rgb(ui::colors().hover))))
            .when(focused, |d| {
                d.bg(rgb(ui::colors().hover))
                    .border_color(rgb(ui::colors().accent))
            })
            .child(
                ui::icon(if index.is_some() {
                    Icon::Table
                } else {
                    Icon::Database
                })
                .size(px(14.))
                .text_color(rgb(ui::colors().accent)),
            )
            .child(div().flex_1().min_w_0().truncate().child(label))
            .when(!meta.is_empty(), |d| {
                d.child(
                    div()
                        .debug_selector(move || format!("es-attributes-{position}"))
                        .max_w(px(88.))
                        .truncate()
                        .text_size(px(11.))
                        .text_color(rgb(ui::colors().muted))
                        .child(meta),
                )
            })
            .on_click(cx.listener(move |this, _, _, cx| this.select_index(name.clone(), cx)))
            .into_any_element()
    }

    fn history_row(
        &self,
        query: &Query,
        index: usize,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = query.scope().to_owned();
        div()
            .id(("es-history", index))
            .w_full()
            .debug_selector(move || format!("es-history-{index}"))
            .h(px(54.))
            .px_3()
            .flex()
            .flex_col()
            .justify_center()
            .gap_1()
            .cursor_pointer()
            .tooltip(ui::hint(name.clone()))
            .when(focused, |d| {
                d.bg(rgb(ui::colors().hover))
                    .border_l_2()
                    .border_color(rgb(ui::colors().accent))
            })
            .hover(|s| s.bg(rgb(ui::colors().hover)))
            .child(div().truncate().child(name))
            .child(
                div()
                    .truncate()
                    .text_size(px(11.))
                    .text_color(rgb(ui::colors().muted))
                    .font_family(ui::MONOSPACE_FONT)
                    .child(query.preview()),
            )
            .on_click(
                cx.listener(move |this, _, window, cx| this.restore_history(index, window, cx)),
            )
            .into_any_element()
    }
}

fn attribute_name(name: &str) -> &str {
    match name {
        "open" => tr(msg::ES_INDEX_OPEN),
        "close" | "closed" => tr(msg::ES_INDEX_CLOSED),
        "hidden" => tr(msg::ES_INDEX_HIDDEN),
        "system" => tr(msg::ES_INDEX_SYSTEM),
        other => other,
    }
}

fn browser_list(handle: &UniformListScrollHandle, list: gpui::UniformList) -> Div {
    let scroll = handle.0.borrow().base_handle.clone();
    div()
        .relative()
        .flex()
        .flex_col()
        .min_h_0()
        .flex_1()
        .pr(px(ui::SCROLLBAR_WIDTH))
        .child(
            list.track_scroll(handle)
                .w_full()
                .min_w_0()
                .min_h_0()
                .flex_1(),
        )
        .child(ui::scrollbars("es-browser-scroll", None, Some(scroll)))
}
