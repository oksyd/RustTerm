use super::*;
use gpui::{AnyElement, MouseButton, div, prelude::*, px, rgb};
use rustterm::i18n::messages as i18n_key;
use ui::{ButtonStyle, Icon};

impl DatabaseView {
    pub(in crate::app::database_view) fn render_table_workspace(
        &self,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(table) = self.table_workspace() else {
            return div().into_any_element();
        };
        let edit_blocker = self.table_edit_blocker().or(table
            .editing()
            .then_some(i18n_key::DATABASE_STAGE_OR_CANCEL_THE_CURRENT_CELL_EDIT_FIRST));
        let no_changes = table
            .changes
            .is_empty()
            .then_some(i18n_key::DATABASE_NO_PENDING_CHANGES);
        let table_name = format!("{} / {}", table.info.schema, table.info.name);
        let toolbar = div()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .border_b_1()
            .border_color(rgb(ui::colors().border))
            .child(
                div()
                    .px_3()
                    .h(px(36.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        ui::icon(if super::super::dialect::is_view(&table.info) {
                            Icon::View
                        } else {
                            Icon::Table
                        })
                        .text_color(rgb(self.engine_color())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .id("table-name")
                            .tooltip(ui::hint(table_name.clone()))
                            .child(table_name),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(rgb(ui::colors().muted))
                            .child(table.info.kind.clone()),
                    )
                    .child(
                        ui::icon_button_with_reason(
                            "refresh-table",
                            Icon::Refresh,
                            i18n_key::DATABASE_REFRESH_TABLE,
                            self.table_reload_blocker(table),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.refresh_active_table(cx))),
                    )
                    .when(self.busy.is_some(), |d| {
                        d.child(
                            ui::icon_button(
                                "cancel-table-query",
                                Icon::Stop,
                                i18n_key::DATABASE_CANCEL_QUERY,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_query(cx))),
                        )
                    }),
            )
            .child(
                div()
                    .id("table-section-tabs")
                    .h(px(34.))
                    .flex()
                    .overflow_x_scroll()
                    .map(ui::preserve_scroll_axes)
                    .children(
                        super::super::dialect::sections(self.engine(), &table.info)
                            .into_iter()
                            .enumerate()
                            .map(|(index, section)| {
                                div()
                                    .id(("table-section", index))
                                    .h_full()
                                    .px_3()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .cursor_pointer()
                                    .tab_index(0)
                                    .border_b_2()
                                    .border_color(rgb(if table.section == section {
                                        self.engine_color()
                                    } else {
                                        ui::colors().bg
                                    }))
                                    .text_color(rgb(if table.section == section {
                                        ui::colors().text
                                    } else {
                                        ui::colors().muted
                                    }))
                                    .hover(|s| s.bg(rgb(ui::colors().hover)))
                                    .child(tr(section.label(self.engine())))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.select_table_section(section, cx)
                                    }))
                            }),
                    )
                    .map(|d| ui::scrollable(d, None)),
            );
        let mut body = div()
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .child(toolbar)
            .when(self.supports_transactions(), |d| {
                d.child(
                    div()
                        .px_2()
                        .py_1()
                        .flex_shrink_0()
                        .flex()
                        .justify_end()
                        .child(self.render_transaction(cx)),
                )
            });
        if table.section == TableAction::Data {
            body = body.child(self.render_table_filter(cx));
            let selected = self.documents[self.active_document].selected_cell;
            let deleted = selected.is_some_and(|(row, _)| {
                matches!(table.changes.get(&row), Some(RowChange::Delete { .. }))
            });
            if table
                .schema
                .as_ref()
                .is_some_and(|schema| schema.editable())
            {
                body = body.child(
                    div()
                        .px_2()
                        .py_1()
                        .flex_shrink_0()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .child(
                            super::super::render::action(
                                "table-add-row",
                                i18n_key::DATABASE_ADD_ROW,
                                edit_blocker,
                                ButtonStyle::Neutral,
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| this.add_table_row(window, cx)),
                            ),
                        )
                        .child(
                            super::super::render::action(
                                "table-delete-row",
                                if deleted {
                                    i18n_key::DATABASE_RESTORE_ROW
                                } else {
                                    i18n_key::DATABASE_DELETE_ROW
                                },
                                edit_blocker.or(selected
                                    .is_none()
                                    .then_some(i18n_key::DATABASE_SELECT_ROW_FIRST)),
                                ButtonStyle::Neutral,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.delete_table_row(cx))),
                        )
                        .child(div().flex_1())
                        .when(!table.changes.is_empty(), |bar| {
                            bar.child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(ui::colors().warning))
                                    .child(rustterm::trf!(
                                        i18n_key::DATABASE_PENDING_ROW_COUNT,
                                        count = table.changes.len()
                                    )),
                            )
                        })
                        .child(
                            super::super::render::action(
                                "table-discard",
                                i18n_key::COMMON_DISCARD,
                                self.request_blocker().or(no_changes),
                                ButtonStyle::Neutral,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.discard_table_changes(cx))),
                        )
                        .child(
                            super::super::render::action(
                                "table-review",
                                i18n_key::DATABASE_REVIEW_CHANGES,
                                edit_blocker.or(no_changes),
                                ButtonStyle::Primary,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.review_table_changes(cx))),
                        ),
                );
            }
            let reason = if matches!(&self.config, DatabaseConfig::Sqlite(config) if config.read_only)
            {
                Some(i18n_key::COMMON_READ_ONLY_BADGE)
            } else {
                table
                    .schema
                    .as_ref()
                    .and_then(|schema| schema.read_only_reason)
            };
            if let Some(reason) = reason {
                body = body.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_size(px(11.))
                        .text_color(rgb(ui::colors().muted))
                        .child(tr(reason)),
                );
            }
        }
        if table.review {
            body = body.child(self.render_change_review(cx));
        } else {
            body = body.child(match table.section {
                TableAction::Definition => self.render_object_definition(cx),
                TableAction::Details => self.render_object_details(),
                _ => self.render_results(cx),
            });
            if table.section == TableAction::Data {
                body = body.child(self.render_table_pagination(cx));
                if table.edit.as_ref().is_some_and(|edit| edit.expanded) {
                    body = body.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right_0()
                            .w(px(380.))
                            .max_w_full()
                            .bg(rgb(ui::colors().surface))
                            .border_l_1()
                            .border_color(rgb(ui::colors().border))
                            .when(self.window_state.rendering(cx).shadows(), |panel| {
                                panel.shadow_md()
                            })
                            .occlude()
                            .flex()
                            .flex_col()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(self.render_cell_editor(cx)),
                    );
                }
            }
        }
        body.children(self.render_filter_picker(cx))
            .into_any_element()
    }

    fn table_reload_blocker(&self, table: &TableWorkspace) -> Option<&'static str> {
        self.request_blocker().or(table
            .has_local_edit()
            .then_some(i18n_key::DATABASE_SUBMIT_OR_DISCARD_PENDING_CHANGES_BEFORE_RELOADING_DATA))
    }

    fn render_table_filter(&self, cx: &Context<Self>) -> AnyElement {
        let Some(table) = self.table_workspace() else {
            return div().into_any_element();
        };
        let unavailable = self.table_reload_blocker(table).or(table
            .schema
            .is_none()
            .then_some(i18n_key::DATABASE_LOADING_TABLE_DATA));
        let enabled = unavailable.is_none();
        let column = table
            .schema
            .as_ref()
            .and_then(|schema| schema.columns.get(table.filter_column))
            .map(|column| column.name.clone())
            .unwrap_or_else(|| tr(i18n_key::DATABASE_COLUMN).into());
        div()
            .px_2()
            .py_1()
            .flex_shrink_0()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(
                div()
                    .id("filter-column")
                    .w(px(142.))
                    .h(px(30.))
                    .px_2()
                    .flex()
                    .items_center()
                    .justify_between()
                    .rounded_sm()
                    .bg(rgb(ui::colors().hover))
                    .when(enabled, |field| {
                        field
                            .cursor_pointer()
                            .tab_index(0)
                            .tooltip(ui::hint(column.clone()))
                    })
                    .when_some(unavailable, |field, reason| {
                        field.opacity(0.4).tooltip(ui::hint(tr(reason)))
                    })
                    .child(div().min_w_0().truncate().child(column))
                    .child(ui::icon(Icon::ChevronDown))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if enabled && this.available() {
                            let Some(table) = this.table_workspace_mut() else {
                                return;
                            };
                            table.picker = if table.picker == Some(Picker::Column) {
                                None
                            } else {
                                Some(Picker::Column)
                            };
                            cx.notify();
                        }
                    })),
            )
            .child(
                div()
                    .id("filter-operator")
                    .w(px(106.))
                    .h(px(30.))
                    .px_2()
                    .flex()
                    .items_center()
                    .justify_between()
                    .rounded_sm()
                    .bg(rgb(ui::colors().hover))
                    .when(enabled, |field| field.cursor_pointer().tab_index(0))
                    .when_some(unavailable, |field, reason| {
                        field.opacity(0.4).tooltip(ui::hint(tr(reason)))
                    })
                    .child(tr(table.filter_operator.label()))
                    .child(ui::icon(Icon::ChevronDown))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if enabled && this.available() {
                            let Some(table) = this.table_workspace_mut() else {
                                return;
                            };
                            table.picker = if table.picker == Some(Picker::Operator) {
                                None
                            } else {
                                Some(Picker::Operator)
                            };
                            cx.notify();
                        }
                    })),
            )
            .when(table.filter_operator.needs_value(), |row| {
                row.child(
                    div()
                        .flex_1()
                        .min_w(px(100.))
                        .child(table.filter_input.clone()),
                )
            })
            .child(
                super::super::render::action(
                    "apply-server-filter",
                    i18n_key::DATABASE_APPLY_FILTER,
                    unavailable,
                    ButtonStyle::Neutral,
                )
                .on_click(cx.listener(|this, _, _, cx| this.apply_table_filter(cx))),
            )
            .child(
                ui::icon_button_with_reason(
                    "clear-server-filter",
                    Icon::Close,
                    i18n_key::WORKSPACE_CLEAR_FILTER,
                    unavailable.or(table
                        .request
                        .filter
                        .is_none()
                        .then_some(i18n_key::DATABASE_NO_ACTIVE_FILTER)),
                )
                .on_click(cx.listener(|this, _, _, cx| this.clear_table_filter(cx))),
            )
            .into_any_element()
    }

    fn render_filter_picker(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let table = self.table_workspace()?;
        let picker = table.picker?;
        let choices: Vec<String> = match picker {
            Picker::Column => table
                .schema
                .as_ref()?
                .columns
                .iter()
                .map(|column| column.name.clone())
                .collect(),
            Picker::Operator => FilterOperator::ALL
                .iter()
                .map(|operator| operator.label().into())
                .collect(),
        };
        Some(
            div()
                .id("table-filter-picker")
                .absolute()
                .top(px(if self.supports_transactions() {
                    144.
                } else {
                    106.
                }))
                .left(px(if picker == Picker::Column { 8. } else { 154. }))
                .w(px(240.))
                .max_h(px(240.))
                .overflow_y_scroll()
                .map(ui::preserve_scroll_axes)
                .bg(rgb(ui::colors().raised))
                .border_1()
                .border_color(rgb(ui::colors().border))
                .when(self.window_state.rendering(cx).shadows(), |panel| {
                    panel.shadow_md()
                })
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    if let Some(table) = this.documents[this.active_document].table.as_mut() {
                        table.picker = None;
                        cx.notify();
                    }
                }))
                .children(choices.into_iter().enumerate().map(|(index, label)| {
                    div()
                        .id(("table-filter-choice", index))
                        .px_2()
                        .py_1()
                        .cursor_pointer()
                        .tab_index(0)
                        .hover(|style| style.bg(rgb(ui::colors().hover)))
                        .child(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.available() {
                                return;
                            }
                            let Some(table) = this.table_workspace_mut() else {
                                return;
                            };
                            match picker {
                                Picker::Column => table.filter_column = index,
                                Picker::Operator => {
                                    table.filter_operator = FilterOperator::ALL[index]
                                }
                            }
                            table.picker = None;
                            cx.notify();
                        }))
                }))
                .map(|content| ui::scrollable(content, None))
                .into_any_element(),
        )
    }

    fn render_table_pagination(&self, cx: &Context<Self>) -> AnyElement {
        let Some(table) = self.table_workspace() else {
            return div().into_any_element();
        };
        let unavailable = self.table_reload_blocker(table);
        let offset = table.page.as_ref().map_or(0, |page| page.offset);
        let count = table.page.as_ref().map_or(0, |page| page.result.rows.len());
        div()
            .px_2()
            .py_1()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_2()
            .border_t_1()
            .border_color(rgb(ui::colors().border))
            .child(
                ui::icon_button_with_reason(
                    "previous-table-page",
                    Icon::ChevronLeft,
                    i18n_key::DATABASE_PREVIOUS_PAGE,
                    unavailable
                        .or((offset == 0).then_some(i18n_key::COMMON_ALREADY_AT_THE_FIRST_PAGE)),
                )
                .on_click(cx.listener(|this, _, _, cx| this.table_page_step(false, cx))),
            )
            .child(div().text_size(px(11.)).child(rustterm::trf!(
                i18n_key::DATABASE_ROWS_FIRST_LAST,
                first = if count == 0 { 0 } else { offset + 1 },
                last = offset + count as u64
            )))
            .child(
                ui::icon_button_with_reason(
                    "next-table-page",
                    Icon::ChevronRight,
                    i18n_key::DATABASE_NEXT_PAGE,
                    unavailable.or(table
                        .page
                        .as_ref()
                        .is_none_or(|page| !page.has_next)
                        .then_some(i18n_key::COMMON_ALREADY_AT_THE_LAST_PAGE)),
                )
                .on_click(cx.listener(|this, _, _, cx| this.table_page_step(true, cx))),
            )
            .child(div().flex_1())
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(ui::colors().muted))
                    .child(tr(i18n_key::DATABASE_ROWS_PER_PAGE)),
            )
            .child(
                div()
                    .w(px(64.))
                    .child(self.documents[self.active_document].row_limit.clone()),
            )
            .child(
                super::super::render::action(
                    "apply-page-size",
                    i18n_key::DATABASE_APPLY,
                    unavailable,
                    ButtonStyle::Neutral,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(table) = this.table_workspace() {
                        let mut request = table.request.clone();
                        request.offset = 0;
                        this.load_table_page(request, cx);
                    }
                })),
            )
            .into_any_element()
    }

    pub(in crate::app::database_view) fn inline_cell_input(
        &self,
        row: usize,
        column: usize,
    ) -> Option<Entity<TextInput>> {
        let edit = self.table_workspace()?.edit.as_ref()?;
        (!edit.expanded && (edit.row, edit.column) == (row, column)).then(|| edit.input.clone())
    }

    pub(in crate::app::database_view) fn render_inline_modes(
        &self,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let table = self.table_workspace()?;
        let edit = table.edit.as_ref().filter(|edit| !edit.expanded)?;
        let column = &table.schema.as_ref()?.columns[edit.column];
        Some(
            div()
                .flex()
                .gap_1()
                .children(
                    [
                        (CellMode::Value, i18n_key::CONNECTIONS_VALUE, true),
                        (CellMode::Null, "NULL", column.nullable),
                        (
                            CellMode::Default,
                            "DEFAULT",
                            matches!(table.changes.get(&edit.row), Some(RowChange::Insert { .. })),
                        ),
                    ]
                    .into_iter()
                    .filter(|(_, _, allowed)| *allowed)
                    .enumerate()
                    .map(|(index, (mode, label, _))| {
                        super::super::render::action(
                            ("inline-cell-mode", index),
                            label,
                            self.request_blocker(),
                            ButtonStyle::Neutral,
                        )
                        .when(edit.mode == mode, |button| {
                            button
                                .bg(rgb(ui::colors().selected))
                                .text_color(rgb(ui::colors().accent))
                        })
                        .on_click(cx.listener(
                            move |this, _, window, cx| this.set_cell_mode(mode, window, cx),
                        ))
                    }),
                )
                .into_any_element(),
        )
    }

    fn render_cell_editor(&self, cx: &Context<Self>) -> AnyElement {
        let Some(table) = self.table_workspace() else {
            return div().into_any_element();
        };
        let Some(edit) = &table.edit else {
            return div().into_any_element();
        };
        let Some(column) = table
            .schema
            .as_ref()
            .and_then(|schema| schema.columns.get(edit.column))
        else {
            return div().into_any_element();
        };
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .border_t_1()
            .border_color(rgb(ui::colors().accent))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .flex_shrink_0()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(column.name.clone()),
                    )
                    .child(
                        div()
                            .text_color(rgb(ui::colors().muted))
                            .text_size(px(11.))
                            .child(column.data_type.clone()),
                    )
                    .child(div().flex_1())
                    .children(
                        [
                            (CellMode::Value, i18n_key::CONNECTIONS_VALUE),
                            (CellMode::Null, "NULL"),
                            (CellMode::Default, "DEFAULT"),
                        ]
                        .into_iter()
                        .filter(|(mode, _)| {
                            *mode != CellMode::Default
                                || matches!(
                                    table.changes.get(&edit.row),
                                    Some(RowChange::Insert { .. })
                                )
                        })
                        .enumerate()
                        .map(|(index, (mode, label))| {
                            super::super::render::action(
                                ("cell-mode", index),
                                label,
                                self.request_blocker().or((mode == CellMode::Null
                                    && !column.nullable)
                                    .then_some(i18n_key::DATABASE_THIS_COLUMN_DOES_NOT_ALLOW_NULL)),
                                ButtonStyle::Neutral,
                            )
                            .when(edit.mode == mode, |button| {
                                button
                                    .bg(rgb(ui::colors().selected))
                                    .text_color(rgb(ui::colors().accent))
                            })
                            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.set_cell_mode(mode, window, cx);
                                },
                            ))
                        }),
                    ),
            )
            .when(edit.mode == CellMode::Value, |body| {
                body.child(
                    div()
                        .id("cell-editor-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .map(ui::preserve_scroll_axes)
                        .child(edit.input.clone())
                        .map(|content| ui::scrollable(content, None)),
                )
            })
            .when(edit.mode != CellMode::Value, |body| {
                body.child(div().flex_1().text_color(rgb(ui::colors().muted)).child(
                    if edit.mode == CellMode::Null {
                        "NULL"
                    } else {
                        "DEFAULT"
                    },
                ))
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        super::super::render::action(
                            "cancel-cell-edit",
                            i18n_key::COMMON_CANCEL,
                            self.interactive_blocker(),
                            ButtonStyle::Neutral,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.cancel_cell_edit(window, cx);
                        })),
                    )
                    .child(
                        super::super::render::action(
                            "stage-cell-edit",
                            i18n_key::DATABASE_STAGE_CHANGE,
                            self.request_blocker(),
                            ButtonStyle::Primary,
                        )
                        .on_mouse_down(MouseButton::Left, |_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.stage_cell(window, cx);
                        })),
                    ),
            )
            .into_any_element()
    }

    fn render_change_review(&self, cx: &Context<Self>) -> AnyElement {
        let Some(table) = self.table_workspace() else {
            return div().into_any_element();
        };
        let Some(schema) = &table.schema else {
            return div().into_any_element();
        };
        let mut rows = Vec::new();
        for (row, change) in &table.changes {
            let label = match change {
                RowChange::Insert { .. } => i18n_key::DATABASE_INSERT_ROW,
                RowChange::Update { .. } => i18n_key::DATABASE_UPDATE_ROW,
                RowChange::Delete { .. } => i18n_key::DATABASE_DELETE_ROW,
            };
            let mut item = div()
                .py_2()
                .border_b_1()
                .border_color(rgb(ui::colors().border))
                .child(div().font_weight(gpui::FontWeight::MEDIUM).child(format!(
                    "{} · {}",
                    tr(label),
                    row + 1
                )));
            match change {
                RowChange::Insert { values } | RowChange::Update { values, .. } => {
                    for (column, value) in values {
                        let before = match change {
                            RowChange::Update { original, .. } => super::super::render::preview(
                                schema.display_cell(&original[*column]).as_deref(),
                                200,
                            ),
                            _ => "DEFAULT".into(),
                        };
                        item = item.child(
                            div()
                                .py_1()
                                .font_family(ui::MONOSPACE_FONT)
                                .text_size(px(12.))
                                .whitespace_normal()
                                .child(format!(
                                    "{}: {} → {}",
                                    schema.columns[*column].name,
                                    before,
                                    super::super::render::preview(
                                        schema.display_cell(value).as_deref(),
                                        200
                                    )
                                )),
                        );
                    }
                }
                RowChange::Delete { original } => {
                    for column in schema.primary_key() {
                        item = item.child(div().text_size(px(12.)).child(format!(
                            "{} = {}",
                            schema.columns[column].name,
                            super::super::render::preview(
                                schema.display_cell(&original[column]).as_deref(),
                                200
                            )
                        )));
                    }
                }
            }
            rows.push(item);
        }
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("table-change-review")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .map(ui::preserve_scroll_axes)
                    .p_3()
                    .children(rows)
                    .child(
                        div()
                            .mt_3()
                            .text_color(rgb(ui::colors().muted))
                            .text_size(px(11.))
                            .child(tr(i18n_key::DATABASE_SQL_PREVIEW)),
                    )
                    .children(table.preview.iter().map(|sql| {
                        div()
                            .py_2()
                            .font_family(ui::MONOSPACE_FONT)
                            .text_size(px(12.))
                            .whitespace_normal()
                            .child(sql.clone())
                    }))
                    .map(|content| ui::scrollable(content, None)),
            )
            .child(
                div()
                    .p_2()
                    .flex_shrink_0()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .border_t_1()
                    .border_color(rgb(ui::colors().border))
                    .child(
                        super::super::render::action(
                            "back-to-table",
                            i18n_key::DATABASE_BACK_TO_DATA,
                            self.request_blocker(),
                            ButtonStyle::Neutral,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            let Some(table) = this.table_workspace_mut() else {
                                return;
                            };
                            table.review = false;
                            cx.notify();
                        })),
                    )
                    .child(
                        super::super::render::action(
                            "submit-table-changes",
                            i18n_key::DATABASE_SUBMIT_CHANGES,
                            self.table_edit_blocker(),
                            ButtonStyle::Primary,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.submit_table_changes(cx))),
                    ),
            )
            .into_any_element()
    }
}

impl DatabaseView {
    fn render_object_definition(&self, cx: &Context<Self>) -> AnyElement {
        let sql = self
            .current_result()
            .and_then(|r| r.rows.first())
            .and_then(|r| r.first())
            .and_then(Option::as_ref)
            .cloned();
        let text = sql
            .clone()
            .unwrap_or_else(|| tr(i18n_key::DATABASE_DEFINITION_EMPTY).into());
        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .px_3()
                    .h(px(38.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(11.))
                            .text_color(rgb(ui::colors().muted))
                            .child("SQL"),
                    )
                    .child(
                        ui::icon_button_with_reason(
                            "copy-definition",
                            Icon::Copy,
                            i18n_key::DATABASE_COPY_DEFINITION,
                            sql.is_none().then_some(i18n_key::DATABASE_DEFINITION_EMPTY),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.interactive()
                                && let Some(sql) = &sql
                            {
                                crate::app::clipboard::write(
                                    cx,
                                    ClipboardItem::new_string(sql.clone()),
                                );
                            }
                        })),
                    ),
            )
            .child(
                div()
                    .id("object-definition-sql")
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_scroll()
                    .map(ui::preserve_scroll_axes)
                    .p_4()
                    .font_family(ui::MONOSPACE_FONT)
                    .text_size(px(12.))
                    .text_color(rgb(ui::colors().text))
                    .child(text)
                    .map(|d| ui::scrollable(d, None)),
            )
            .into_any_element()
    }
    fn render_object_details(&self) -> AnyElement {
        let result = self.current_result();
        let row = result.and_then(|r| r.rows.first());
        let panel = div()
            .id("object-details")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .map(ui::preserve_scroll_axes)
            .p_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(rgb(ui::colors().border))
                    .overflow_hidden()
                    .children(
                        result
                            .into_iter()
                            .flat_map(|r| r.columns.iter().enumerate())
                            .map(|(i, name)| {
                                let value = row
                                    .and_then(|r| r.get(i))
                                    .and_then(Option::as_deref)
                                    .filter(|v| !v.is_empty())
                                    .unwrap_or("—");
                                div()
                                    .px_3()
                                    .py_3()
                                    .flex()
                                    .gap_3()
                                    .when(i % 2 == 0, |d| d.bg(rgb(ui::colors().surface)))
                                    .child(
                                        div()
                                            .w(px(140.))
                                            .flex_shrink_0()
                                            .text_color(rgb(ui::colors().muted))
                                            .child(name.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .font_family(ui::MONOSPACE_FONT)
                                            .child(value.to_owned()),
                                    )
                            }),
                    ),
            )
            .when(row.is_none(), |d| {
                d.child(
                    div()
                        .mt_3()
                        .text_color(rgb(ui::colors().muted))
                        .child(tr(i18n_key::DATABASE_DETAILS_EMPTY)),
                )
            });
        ui::scrollable(panel, None).into_any_element()
    }
}
