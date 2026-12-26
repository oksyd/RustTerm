use super::*;
use gpui::{AnyElement, Bounds, Div, Pixels, div, prelude::*, px, rgb};
use ui::Icon;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Column,
    Operator,
}

pub(super) struct Picker {
    field: Field,
    index: usize,
    anchor: Option<Bounds<Pixels>>,
    scroll: gpui::ScrollHandle,
}

impl Field {
    fn selected(self, table: &TableWorkspace) -> usize {
        match self {
            Self::Column => table.filter_column,
            Self::Operator => FilterOperator::ALL
                .iter()
                .position(|op| *op == table.filter_operator)
                .unwrap_or_default(),
        }
    }

    fn count(self, table: &TableWorkspace) -> usize {
        match self {
            Self::Column => table.schema.as_ref().map_or(0, |s| s.columns.len()),
            Self::Operator => FilterOperator::ALL.len(),
        }
    }

    fn label(self, table: &TableWorkspace, index: usize) -> Option<&str> {
        match self {
            Self::Column => table
                .schema
                .as_ref()?
                .columns
                .get(index)
                .map(|column| column.name.as_str()),
            Self::Operator => FilterOperator::ALL.get(index).map(|op| op.label()),
        }
    }
}

impl DatabaseView {
    pub(super) fn render_table_filter(&self, table: &TableWorkspace, cx: &Context<Self>) -> Div {
        let blocker = self.table_reload_blocker(table).or(table
            .schema
            .is_none()
            .then_some(i18n_key::DATABASE_LOADING_TABLE_DATA));
        let compact = self.document_width() < 520.;
        ui::dock_toolbar()
            .h(px(36.))
            .px_2()
            .debug_selector(|| "table-filter-controls".into())
            .child(self.filter_trigger(Field::Column, table, blocker, cx))
            .child(self.filter_trigger(Field::Operator, table, blocker, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when(table.filter_operator.needs_value(), |d| {
                        d.child(table.filter_input.clone())
                    }),
            )
            .child(
                if compact {
                    ui::icon_button_with_reason(
                        "apply-server-filter",
                        Icon::Check,
                        i18n_key::DATABASE_APPLY_FILTER,
                        blocker,
                    )
                } else {
                    ui::text_button_with_reason(
                        "apply-server-filter",
                        i18n_key::DATABASE_APPLY_FILTER,
                        ui::ButtonStyle::Neutral,
                        blocker,
                    )
                }
                .on_click(cx.listener(|this, _, _, cx| this.apply_table_filter(cx))),
            )
            .child(
                ui::icon_button_with_reason(
                    "clear-server-filter",
                    Icon::Close,
                    i18n_key::WORKSPACE_CLEAR_FILTER,
                    blocker.or(table
                        .request
                        .filter
                        .is_none()
                        .then_some(i18n_key::DATABASE_NO_ACTIVE_FILTER)),
                )
                .on_click(cx.listener(|this, _, _, cx| this.clear_table_filter(cx))),
            )
    }

    fn filter_trigger(
        &self,
        field: Field,
        table: &TableWorkspace,
        blocker: Option<&'static str>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let id = match field {
            Field::Column => "filter-column",
            Field::Operator => "filter-operator",
        };
        let index = field.selected(table);
        let text = field
            .label(table, index)
            .unwrap_or_else(|| tr(i18n_key::DATABASE_COLUMN))
            .to_owned();
        let compact = self.document_width() < 520.;
        div()
            .id(id)
            .debug_selector(move || id.into())
            .relative()
            .h(px(28.))
            .px_2()
            .min_w_0()
            .w(px(match field {
                Field::Column if compact => 90.,
                Field::Column => 142.,
                Field::Operator if compact => 72.,
                Field::Operator => 106.,
            }))
            .flex()
            .items_center()
            .justify_between()
            .gap_1()
            .rounded(px(4.))
            .bg(rgb(ui::colors().input))
            .when(blocker.is_none(), |d| {
                d.tab_index(0)
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(ui::colors().hover)))
            })
            .when(blocker.is_some(), |d| d.opacity(0.45))
            .tooltip(ui::hint(
                blocker.map_or_else(|| text.clone(), |key| tr(key).to_owned()),
            ))
            .child(div().min_w_0().truncate().child(text))
            .child(ui::icon(Icon::ChevronDown))
            .when(
                table.picker.as_ref().is_some_and(|p| p.field == field),
                |d| {
                    d.child(ui::popup::measure_button(cx, move |this, bounds| {
                        let Some(picker) =
                            this.table_workspace_mut().and_then(|t| t.picker.as_mut())
                        else {
                            return false;
                        };
                        picker.field == field && picker.anchor.replace(bounds) != Some(bounds)
                    }))
                },
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                if blocker.is_some() || !this.available() || this.input_composing(cx) {
                    return;
                }
                let Some(table) = this.table_workspace_mut() else {
                    return;
                };
                if field.count(table) == 0 {
                    return;
                }
                let scroll = gpui::ScrollHandle::new();
                scroll.scroll_to_item(index);
                table.picker = Some(Picker {
                    field,
                    index,
                    anchor: None,
                    scroll,
                });
                this.focus.focus(window, cx);
                cx.notify();
            }))
    }

    fn close_filter_picker(
        &mut self,
        choice: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let apply = choice.filter(|_| self.available());
        let Some(table) = self.table_workspace_mut() else {
            return;
        };
        let Some(picker) = table.picker.take() else {
            return;
        };
        if let Some(index) = apply.filter(|i| *i < picker.field.count(table)) {
            match picker.field {
                Field::Column => table.filter_column = index,
                Field::Operator => table.filter_operator = FilterOperator::ALL[index],
            }
        }
        if table.filter_operator.needs_value() {
            table.filter_input.read(cx).focus_handle().focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    pub(in crate::app::database_view) fn filter_picker_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.document_visible() {
            return false;
        }
        let Some(table) = self.table_workspace() else {
            return false;
        };
        let Some(picker) = &table.picker else {
            return false;
        };
        let count = picker.field.count(table);
        match ui::popup::command_key(event) {
            Some("escape") => self.close_filter_picker(None, window, cx),
            Some("enter" | "return" | "space") => {
                self.close_filter_picker(Some(picker.index), window, cx)
            }
            _ => {
                if let Some(index) = ui::popup::next_index(event, picker.index, &vec![true; count])
                    && let Some(picker) = self.table_workspace_mut().and_then(|t| t.picker.as_mut())
                {
                    picker.index = index;
                    picker.scroll.scroll_to_item(index);
                    cx.notify();
                }
            }
        }
        true
    }

    pub(in crate::app::database_view) fn render_filter_picker(
        &self,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if !self.document_visible() {
            return None;
        }
        let table = self.table_workspace()?;
        let picker = table.picker.as_ref()?;
        let trigger = picker.anchor?;
        let count = picker.field.count(table);
        let bounds = ui::popup::at_button(
            Bounds::new(trigger.origin - self.pane_origin, trigger.size),
            gpui::size(
                px(240.),
                px(count.min(8) as f32 * ui::metrics::ROW + 2. * ui::popup::PADDING),
            ),
            Bounds::new(
                gpui::point(px(4.), px(4.)),
                gpui::size(
                    px((self.viewport_size.0 - 8.).max(0.)),
                    px((self.viewport_size.1 - 8.).max(0.)),
                ),
            ),
            false,
        );
        let popup = ui::popup::surface(self.window_state.rendering(cx), "table-filter-picker")
            .debug_selector(|| "table-filter-picker".into())
            .absolute()
            .top(bounds.top())
            .left(bounds.left())
            .w(bounds.size.width)
            .max_h(bounds.size.height)
            .overflow_y_scroll()
            .map(ui::preserve_scroll_axes)
            .track_scroll(&picker.scroll)
            .children((0..count).filter_map(|index| {
                let text = picker.field.label(table, index)?.to_owned();
                Some(
                    ui::popup::row(("table-filter-choice", index), true, picker.index == index)
                        .tooltip(ui::hint(text.clone()))
                        .child(div().min_w_0().truncate().child(text))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.close_filter_picker(Some(index), window, cx)
                        })),
                )
            }));
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .on_any_mouse_down(cx.listener(|this, _, window, cx| {
                    this.close_filter_picker(None, window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                }))
                .child(ui::scrollable(popup, Some(picker.scroll.clone())))
                .into_any_element(),
        )
    }
}
