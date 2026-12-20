use super::*;
use gpui::{
    AnyElement, CursorStyle, Div, IntoElement, MouseButton, MouseMoveEvent, Render, Stateful, div,
    prelude::*, px, rgb, uniform_list,
};
use rustterm::i18n::messages as i18n_key;
use ui::{ButtonStyle, Icon};

impl Render for DatabaseView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity().downgrade();
        let document_error = if self.page != WorkspacePage::Document {
            None
        } else {
            self.documents[self.active_document].error.clone()
        };
        let compact = self.viewport_size.0 < BROWSER_MIN_WIDTH;
        let browser = self.browser_open() && self.page != WorkspacePage::Sessions;
        let mut body = div().flex_1().min_w_0().min_h_0().flex();
        if browser {
            body = body.child(self.render_browser(compact, cx));
            if !compact {
                body = body.child(
                    div()
                        .id("database-browser-divider")
                        .w(px(5.))
                        .h_full()
                        .flex_shrink_0()
                        .cursor(CursorStyle::ResizeLeftRight)
                        .bg(rgb(ui::colors().border))
                        .hover(|style| style.bg(rgb(ui::colors().accent)))
                        .tooltip(|_, cx| {
                            cx.new(|_| {
                                ui::Tooltip(
                                    tr(i18n_key::COMMON_DRAG_TO_RESIZE_DATABASE_BROWSER).into(),
                                )
                            })
                            .into()
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                                if this.interactive() {
                                    this.resize_drag = Some(ResizeDrag {
                                        target: sizing::ResizeTarget::Browser,
                                        start_x: f32::from(event.position.x),
                                        width: this.browser_width(),
                                    });
                                }
                                window.prevent_default();
                                cx.stop_propagation();
                            }),
                        )
                        .on_click(|_, _, cx| cx.stop_propagation()),
                );
            }
        }
        if !compact || !browser {
            body = body.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(self.render_documents(cx))
                    .child(self.render_editor(cx)),
            );
        }
        div()
            .id(("database-pane", self.index))
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(rgb(ui::colors().bg))
            .text_color(rgb(ui::colors().text))
            .text_size(px(12.))
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::capture_edit_key))
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.object_menu = None;
                    this.focus.focus(window);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(
                cx.listener(|this, event: &MouseMoveEvent, _, cx| this.drag_resize(event, cx)),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.resize_drag = None),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.resize_drag = None),
            )
            .child(self.render_header(cx))
            .child(body)
            .when_some(
                document_error.clone().or_else(|| self.error.clone()),
                |panel, error| {
                    panel.child(
                        ui::feedback(error.render(), true)
                            .id("database-error")
                            .max_h(px(64.))
                            .overflow_y_scroll()
                            .map(ui::preserve_scroll_axes)
                            .flex_shrink_0()
                            .border_t_1()
                            .border_color(rgb(ui::colors().border))
                            .map(|content| ui::scrollable(content, None)),
                    )
                },
            )
            .when(self.error.is_none() && document_error.is_none(), |panel| {
                if let Some(busy) = self.busy {
                    panel.child(notice(tr(busy).to_owned(), ui::colors().muted))
                } else if let Some(message) = &self.notice {
                    panel.child(notice(message.render(), ui::colors().muted))
                } else {
                    panel
                }
            })
            .when(
                self.error.is_none() && document_error.is_none() && self.busy.is_none(),
                |panel| {
                    panel.when_some(self.success_notice.as_ref(), |panel, message| {
                        panel.child(
                            div()
                                .absolute()
                                .bottom(px(8.))
                                .right(px(8.))
                                .max_w(px((self.viewport_size.0 - 16.).min(420.)))
                                .px_3()
                                .py_2()
                                .rounded(px(4.))
                                .bg(rgb(ui::colors().raised))
                                .border_1()
                                .border_color(rgb(ui::colors().border))
                                .text_size(px(11.))
                                .text_color(rgb(ui::colors().success))
                                .when(self.window_state.rendering(cx).shadows(), |panel| {
                                    panel.shadow_sm()
                                })
                                .occlude()
                                .child(message.render()),
                        )
                    })
                },
            )
            .children(self.render_menu(cx))
            .children(self.render_database_picker(cx))
            .children(self.render_object_menu(cx))
            .children(self.render_filter_picker(cx))
            .children(self.render_grid_menu(cx))
            .child(
                gpui::canvas(
                    move |bounds, _, cx| {
                        let _ = entity.update(cx, |this, _| this.pane_origin = bounds.origin);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
    }
}

impl DatabaseView {
    pub(super) fn document_width(&self) -> f32 {
        if self.browser_open() && self.viewport_size.0 >= BROWSER_MIN_WIDTH {
            self.viewport_size.0 - self.browser_width() - 5.
        } else {
            self.viewport_size.0
        }
    }

    fn render_header(&self, cx: &Context<Self>) -> Div {
        let address = match &self.config {
            DatabaseConfig::Mysql(config)
            | DatabaseConfig::Postgres(config)
            | DatabaseConfig::ClickHouse(config) => {
                let host = if config.host.contains(':') && !config.host.starts_with('[') {
                    format!("[{}]", config.host)
                } else {
                    config.host.clone()
                };
                let scheme = if self.engine() == SqlEngine::Mysql {
                    "mysql"
                } else if self.engine() == SqlEngine::ClickHouse {
                    if config.tls { "https" } else { "http" }
                } else {
                    "postgresql"
                };
                format!(
                    "{scheme}://{}@{host}:{}/{}",
                    config.username, config.port, config.database
                )
            }
            DatabaseConfig::Sqlite(config) => config.path.display().to_string(),
        };
        let compact = self.viewport_size.0 < 560.;
        let title = if compact {
            match &self.config {
                DatabaseConfig::Sqlite(config) => config
                    .path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or(&address)
                    .to_owned(),
                _ => self.config.server().map_or_else(
                    || address.clone(),
                    |c| {
                        if c.database.is_empty() {
                            c.host.clone()
                        } else {
                            c.database.clone()
                        }
                    },
                ),
            }
        } else {
            address.clone()
        };
        crate::app::pane::header(self.index, self.pane_close_visible)
            .min_w_0()
            .when(compact, |d| d.px_1().gap_1())
            .child(
                ui::icon(Icon::for_sql_engine(self.engine())).text_color(rgb(self.engine_color())),
            )
            .when(!compact, |d| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .px_2()
                        .text_size(px(11.))
                        .text_color(rgb(self.engine_color()))
                        .child(self.engine().label()),
                )
            })
            .child(
                div()
                    .id("database-identity")
                    .flex_1()
                    .min_w_0()
                    .px_1()
                    .truncate()
                    .child(title)
                    .tooltip(ui::hint(address.clone())),
            )
            .when(!compact || !self.has_pending_transaction(), |d| {
                d.child(
                    ui::icon_button("database-copy-address", Icon::Copy, i18n_key::COMMON_COPY)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            crate::app::clipboard::write(
                                cx,
                                ClipboardItem::new_string(address.clone()),
                            )
                        })),
                )
            })
            .when_some(
                match &self.config {
                    DatabaseConfig::Sqlite(config) if config.read_only || !compact => {
                        Some(if config.read_only {
                            i18n_key::COMMON_READ_ONLY_BADGE
                        } else {
                            i18n_key::DATABASE_READ_WRITE
                        })
                    }
                    _ => None,
                },
                |header, mode| {
                    header.child(
                        div()
                            .flex_shrink_0()
                            .px_2()
                            .text_size(px(11.))
                            .text_color(rgb(ui::colors().muted))
                            .child(tr(mode)),
                    )
                },
            )
            .when(
                self.document_visible()
                    && self.supports_transactions()
                    && self
                        .client
                        .as_ref()
                        .is_some_and(DatabaseClient::is_connected),
                |d| d.child(self.render_transaction(cx)),
            )
            .when(self.running_document.is_some(), |d| {
                d.child(
                    ui::icon_button(
                        "database-cancel",
                        Icon::Stop,
                        i18n_key::DATABASE_CANCEL_QUERY,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_query(cx))),
                )
            })
            .child(
                ui::icon_button(
                    "database-browser-toggle",
                    Icon::Sidebar,
                    i18n_key::DATABASE_TOGGLE_DATABASE_BROWSER,
                )
                .tab_index(0)
                .flex_shrink_0()
                .whitespace_nowrap()
                .when(
                    self.browser_open() && self.page != WorkspacePage::Sessions,
                    |button| {
                        button
                            .bg(rgb(ui::colors().selected))
                            .text_color(rgb(ui::colors().accent))
                    },
                )
                .on_click(cx.listener(|this, _, window, cx| this.toggle_browser(window, cx))),
            )
            .child(
                ui::icon_button(
                    "database-menu",
                    Icon::More,
                    i18n_key::WORKSPACE_DATABASE_ACTIONS,
                )
                .tab_index(0)
                .relative()
                .child(ui::popup::measure_button(cx, |this, bounds| {
                    this.menu_button.replace(bounds) != Some(bounds) && this.menu_open
                }))
                .when(self.menu_open, |button| {
                    button.bg(rgb(ui::colors().selected))
                })
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(cx.listener(|this, _, window, cx| this.toggle_menu(window, cx))),
            )
            .when(self.pane_close_visible, |header| {
                header.child(
                    ui::icon_button(
                        "database-close",
                        Icon::Close,
                        i18n_key::TERMINAL_CLOSE_PANE_CTRL_SHIFT_W,
                    )
                    .tab_index(0)
                    .debug_selector(|| "database-close".into())
                    .on_click(cx.listener(|this, _, _, cx| cx.emit(PaneEvent::Close(this.index)))),
                )
            })
    }

    pub(super) fn render_results(&self, cx: &Context<Self>) -> AnyElement {
        let document = &self.documents[self.active_document];
        let (Some(output), Some(result)) = (document.output.as_deref(), self.current_result())
        else {
            return div()
                .flex_1()
                .min_h_0()
                .flex()
                .items_center()
                .justify_center()
                .p_3()
                .text_color(rgb(ui::colors().muted))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_2()
                        .child(
                            ui::icon(Icon::Table)
                                .size(px(28.))
                                .text_color(rgb(ui::colors().faint)),
                        )
                        .child(tr(i18n_key::DATABASE_QUERY_READY))
                        .child(
                            div()
                                .text_size(px(11.))
                                .child(tr(i18n_key::DATABASE_QUERY_READY_HINT)),
                        ),
                )
                .into_any_element();
        };
        let mut results = div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(rgb(ui::colors().border));
        if output.results.len() > 1 {
            results = results.child(
                div()
                    .id("database-result-tabs")
                    .h(px(30.))
                    .flex()
                    .flex_shrink_0()
                    .overflow_x_scroll()
                    .map(ui::preserve_scroll_axes)
                    .children(output.results.iter().enumerate().map(|(index, _)| {
                        div()
                            .id(("database-result-tab", index))
                            .h_full()
                            .px_3()
                            .flex()
                            .items_center()
                            .flex_shrink_0()
                            .cursor_pointer()
                            .tab_index(0)
                            .when(
                                index == self.documents[self.active_document].result_index,
                                |d| {
                                    d.bg(rgb(ui::colors().selected))
                                        .text_color(rgb(ui::colors().accent))
                                },
                            )
                            .hover(|s| s.bg(rgb(ui::colors().hover)))
                            .child(rustterm::trf!(
                                i18n_key::DATABASE_RESULT_NUMBER,
                                number = index + 1
                            ))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.select_result(index, cx)),
                            )
                    }))
                    .map(|d| ui::scrollable(d, None)),
            );
        }
        let data = self
            .table_workspace()
            .is_some_and(|t| t.section == TableAction::Data);
        if !data {
            results = results.child(
                ui::dock_toolbar()
                    .h(px(36.))
                    .px_2()
                    .when(
                        document.table.is_none()
                            && document.output_editor_revision != Some(document.editor_revision),
                        |bar| {
                            bar.child(
                                div()
                                    .debug_selector(|| "database-previous-results".into())
                                    .flex_shrink_0()
                                    .text_size(px(11.))
                                    .text_color(rgb(ui::colors().warning))
                                    .child(tr(i18n_key::DATABASE_PREVIOUS_RESULTS)),
                            )
                        },
                    )
                    .child(self.result_status(result, output, cx))
                    .when(!result.columns.is_empty(), |d| {
                        d.child(self.result_tools(cx))
                    }),
            );
        }
        if document.search_open && !result.columns.is_empty() {
            results = results.child(
                ui::dock_toolbar()
                    .h(px(36.))
                    .px_2()
                    .child(ui::icon(Icon::Search))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(document.result_filter.clone()),
                    )
                    .child(
                        ui::icon_button("close-result-search", Icon::Close, i18n_key::COMMON_CLOSE)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_result_search(window, cx)
                            })),
                    ),
            );
        }
        if result.columns.is_empty() {
            return results
                .child(
                    div()
                        .flex_1()
                        .p_3()
                        .text_color(rgb(ui::colors().muted))
                        .child(tr(i18n_key::DATABASE_NO_ROWS_RETURNED)),
                )
                .into_any_element();
        }
        let layout = sizing::GridLayout::new(
            &document.column_widths[document.result_index],
            -f32::from(document.horizontal_scroll.offset().x),
            self.document_width() - ui::SCROLLBAR_WIDTH,
        );
        let width = layout.width;
        let header = self.grid_header(result, &layout, cx);
        let table = div()
            .w(px(width))
            .h_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(header)
            .child(
                uniform_list(
                    "database-result-rows",
                    self.documents[self.active_document].visible_rows.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        range
                            .map(|row| this.render_result_row(row, &layout, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .map(ui::preserve_scroll_axes)
                .track_scroll(self.documents[self.active_document].result_scroll.clone())
                .w(px(width))
                .flex_1()
                .min_h_0(),
            );
        results = results.child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .flex()
                .flex_col()
                .pr(px(ui::SCROLLBAR_WIDTH))
                .pb(px(ui::SCROLLBAR_WIDTH))
                .child(
                    div()
                        .id("database-result-horizontal")
                        .track_scroll(&self.documents[self.active_document].horizontal_scroll)
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .overflow_x_scroll()
                        .map(ui::preserve_scroll_axes)
                        .child(table),
                )
                .child(ui::scrollbars(
                    "database-result-bars",
                    Some(
                        self.documents[self.active_document]
                            .horizontal_scroll
                            .clone(),
                    ),
                    Some(
                        self.documents[self.active_document]
                            .result_scroll
                            .0
                            .borrow()
                            .base_handle
                            .clone(),
                    ),
                )),
        );
        if let Some(modes) = self.render_inline_modes(cx) {
            results = results.child(
                ui::dock_toolbar()
                    .h(px(36.))
                    .px_2()
                    .child(modes)
                    .child(div().flex_1())
                    .child(
                        ui::icon_button(
                            "database-expand-edit",
                            Icon::Maximize,
                            i18n_key::DATABASE_EXPANDED_EDITOR_SHIFT_ENTER,
                        )
                        .on_click(
                            cx.listener(|this, _, window, cx| this.expand_cell_editor(window, cx)),
                        ),
                    )
                    .child(
                        ui::icon_button(
                            "database-cancel-cell",
                            Icon::Close,
                            i18n_key::COMMON_CANCEL,
                        )
                        .on_click(
                            cx.listener(|this, _, window, cx| this.cancel_cell_edit(window, cx)),
                        ),
                    )
                    .child(
                        ui::styled_icon_button(
                            "database-stage-cell",
                            Icon::Check,
                            i18n_key::DATABASE_STAGE_CHANGE,
                            ButtonStyle::Primary,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.stage_cell(window, cx);
                        })),
                    ),
            );
        }
        results.into_any_element()
    }

    pub(super) fn result_status(&self, result: &ResultSet, output: &QueryOutput, cx: &App) -> Div {
        let doc = &self.documents[self.active_document];
        let elapsed = output.elapsed.as_millis();
        let text = if result.columns.is_empty() {
            rustterm::trf!(
                i18n_key::DATABASE_AFFECTED_STATUS,
                rows = result.affected_rows,
                elapsed = elapsed
            )
        } else if !doc.result_filter.read(cx).value().is_empty() {
            rustterm::trf!(
                i18n_key::DATABASE_MATCHING_ROWS,
                shown = doc.visible_rows.len(),
                loaded = result.rows.len()
            )
        } else if self
            .table_workspace()
            .is_some_and(|table| table.section == TableAction::Data)
        {
            rustterm::trf!(i18n_key::DATABASE_PAGE_ELAPSED, elapsed = elapsed)
        } else {
            rustterm::trf!(
                i18n_key::DATABASE_QUERY_STATUS,
                rows = doc.visible_rows.len(),
                elapsed = elapsed
            )
        };
        div()
            .debug_selector(|| "database-result-status".into())
            .flex_1()
            .min_w_0()
            .truncate()
            .text_size(px(11.))
            .text_color(rgb(ui::colors().muted))
            .child(text)
            .when(result.truncated, |d| {
                d.child(format!(" · {}", tr(i18n_key::DATABASE_RESULT_TRUNCATED)))
            })
    }

    pub(super) fn result_tools(&self, cx: &Context<Self>) -> Div {
        let doc = &self.documents[self.active_document];
        let labels = self.document_width() >= 490.;
        div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .gap(px(2.))
            .when(
                doc.selected_cell.is_some() && !self.table_workspace().is_some_and(|t| t.editing()),
                |bar| {
                    bar.child(
                        ui::icon_button(
                            "database-open-value",
                            Icon::Maximize,
                            i18n_key::COMMON_VIEW_FULL_VALUE,
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.open_value(window, cx))),
                    )
                    .child(
                        ui::icon_button(
                            "database-copy-cell",
                            Icon::Copy,
                            i18n_key::DATABASE_COPY_CELL,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.copy_cell(cx))),
                    )
                },
            )
            .child(
                ui::icon_button(
                    "database-find-result",
                    Icon::Search,
                    i18n_key::DATABASE_FIND_IN_LOADED_ROWS,
                )
                .debug_selector(|| "database-find-result".into())
                .when(doc.search_open, |d| d.bg(rgb(ui::colors().selected)))
                .on_click(cx.listener(|this, _, window, cx| this.toggle_result_search(window, cx))),
            )
            .child(
                ui::icon_button(
                    "database-copy",
                    if labels { Icon::Copy } else { Icon::Table },
                    i18n_key::DATABASE_COPY_DISPLAYED_RESULT_AS_TSV,
                )
                .when(labels, |d| {
                    d.w(px(58.)).gap_1().text_size(px(11.)).child("TSV")
                })
                .on_click(cx.listener(|this, _, _, cx| this.copy_result(cx))),
            )
            .child(
                ui::icon_button_with_reason(
                    "database-export",
                    Icon::Download,
                    i18n_key::DATABASE_EXPORT_CSV,
                    self.interactive_blocker(),
                )
                .when(labels, |d| {
                    d.w(px(58.)).gap_1().text_size(px(11.)).child("CSV")
                })
                .on_click(cx.listener(|this, _, _, cx| this.export_csv(cx))),
            )
    }

    fn grid_header(
        &self,
        result: &ResultSet,
        layout: &sizing::GridLayout,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let grid = self.documents[self.active_document].grid_id();
        let sort = self
            .table_workspace()
            .filter(|table| table.section == TableAction::Data)
            .and_then(|table| {
                table
                    .request
                    .order
                    .map(|order| (order.column, order.descending))
            })
            .or(self.documents[self.active_document].sort);
        div()
            .w(px(layout.width))
            .h(px(28.))
            .flex_shrink_0()
            .flex()
            .bg(rgb(ui::colors().raised))
            .pl(px(layout.inset))
            .children(layout.cells(&result.columns).map(|(column, name)| {
                let suffix = match sort {
                    Some((selected, false)) if selected == column => " ↑",
                    Some((selected, true)) if selected == column => " ↓",
                    _ => "",
                };
                div()
                    .id(("database-column", column))
                    .relative()
                    .w(px(self.column_width(column)))
                    .h_full()
                    .flex_shrink_0()
                    .px_2()
                    .flex()
                    .items_center()
                    .border_r_1()
                    .border_color(rgb(ui::colors().border))
                    .cursor_pointer()
                    .tab_index(0)
                    .hover(|style| style.bg(rgb(ui::colors().hover)))
                    .tooltip(ui::hint(name.clone()))
                    .child(div().truncate().child(format!("{name}{suffix}")))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.documents[this.active_document].grid_id() == grid {
                            this.sort_rows(column, cx);
                        }
                    }))
                    .child(Self::resize_handle(grid, column, cx))
            }))
    }

    fn resize_handle(grid: documents::GridId, column: usize, cx: &Context<Self>) -> Stateful<Div> {
        div()
            .id(("database-column-resize", column))
            .absolute()
            .right_0()
            .top_0()
            .w(px(6.))
            .h_full()
            .cursor(CursorStyle::ResizeLeftRight)
            .hover(|style| style.bg(rgb(ui::colors().accent)))
            .tooltip(ui::hint(tr(
                i18n_key::COMMON_DRAG_TO_RESIZE_DOUBLE_CLICK_TO_FIT_COLUMN,
            )))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    if this.interactive() && this.documents[this.active_document].grid_id() == grid
                    {
                        if event.click_count == 2 {
                            this.resize_drag = None;
                            this.fit_column(column, window, cx);
                        } else {
                            this.resize_drag = Some(ResizeDrag {
                                target: sizing::ResizeTarget::Column { grid, column },
                                start_x: f32::from(event.position.x),
                                width: this.column_width(column),
                            });
                        }
                    }
                    window.prevent_default();
                    cx.stop_propagation();
                }),
            )
            .on_click(|_, _, cx| cx.stop_propagation())
    }

    fn render_result_row(
        &self,
        visible_index: usize,
        layout: &sizing::GridLayout,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(result) = self.current_result() else {
            return div().into_any_element();
        };
        let Some(&row_index) = self.documents[self.active_document]
            .visible_rows
            .get(visible_index)
        else {
            return div().into_any_element();
        };
        let Some(row) = result.rows.get(row_index) else {
            return div().into_any_element();
        };
        let grid = self.documents[self.active_document].grid_id();
        div()
            .w(px(layout.width))
            .pl(px(layout.inset))
            .h(px(sizing::ROW_HEIGHT))
            .flex()
            .bg(rgb(if visible_index.is_multiple_of(2) {
                ui::colors().bg
            } else {
                ui::colors().surface
            }))
            .children(layout.cells(row).map(|(column, cell)| {
                if let Some(input) = self.inline_cell_input(row_index, column) {
                    return div()
                        .id((
                            "database-cell-editor",
                            row_index * result.columns.len() + column,
                        ))
                        .w(px(self.column_width(column)))
                        .h_full()
                        .flex_shrink_0()
                        .child(input)
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .into_any_element();
                }
                div()
                    .id(("database-cell", row_index * result.columns.len() + column))
                    .debug_selector(move || format!("database-cell-{row_index}-{column}"))
                    .w(px(self.column_width(column)))
                    .h_full()
                    .flex_shrink_0()
                    .px_2()
                    .flex()
                    .items_center()
                    .border_r_1()
                    .border_b_1()
                    .border_color(rgb(ui::colors().border))
                    .cursor_pointer()
                    .when(
                        self.documents[self.active_document].selected_cell
                            == Some((row_index, column)),
                        |item| item.bg(rgb(ui::colors().selected)),
                    )
                    .hover(|style| style.bg(rgb(ui::colors().hover)))
                    .text_color(rgb(self.cell_color(row_index, column, cell.is_none())))
                    .child(div().truncate().child(self.cell_preview(
                        row_index,
                        column,
                        cell.as_deref(),
                    )))
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            let doc = &this.documents[this.active_document];
                            if doc.grid_id() == grid
                                && this.select_grid_cell(row_index, column, window, cx)
                            {
                                this.open_grid_menu(event.position, window, cx);
                            }
                        }),
                    )
                    .on_click(
                        cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                            if this.interactive()
                                && this.documents[this.active_document].grid_id() == grid
                            {
                                if !this.select_grid_cell(row_index, column, window, cx) {
                                    return;
                                }
                                if event.click_count() == 2 {
                                    if this.opens_value_viewer(row_index, column) {
                                        this.open_value(window, cx);
                                    } else {
                                        this.edit_cell(window, cx);
                                    }
                                }
                                cx.notify();
                            }
                        }),
                    )
                    .into_any_element()
            }))
            .into_any_element()
    }
}

pub(super) fn action(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    unavailable: Option<&'static str>,
    style: ButtonStyle,
) -> Stateful<Div> {
    ui::text_button_with_reason(id, label, style, unavailable)
        .flex_shrink_0()
        .whitespace_nowrap()
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
}
fn notice(message: String, color: u32) -> Div {
    div()
        .px_3()
        .py_1()
        .flex_shrink_0()
        .border_t_1()
        .border_color(rgb(ui::colors().border))
        .text_size(px(11.))
        .text_color(rgb(color))
        .child(message)
}
pub(super) fn preview(cell: Option<&str>, limit: usize) -> String {
    let Some(value) = cell else {
        return "NULL".into();
    };
    if value.is_empty() {
        return "\"\"".into();
    }
    let mut chars = value.chars();
    let mut result = String::new();
    for ch in chars.by_ref().take(limit) {
        if ch.is_control() {
            result.extend(ch.escape_debug());
        } else {
            result.push(ch);
        }
    }
    if chars.next().is_some() {
        result.push('…');
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct QueryToolbar {
        running: bool,
    }

    impl Render for QueryToolbar {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().flex().child(
                action(
                    "database-run-script",
                    i18n_key::DATABASE_RUN_SCRIPT,
                    self.running.then_some(
                        i18n_key::COMMON_WAIT_FOR_THE_CURRENT_DATABASE_REQUEST_OR_CANCEL_IT,
                    ),
                    ButtonStyle::Neutral,
                )
                .debug_selector(|| "database-run-script".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.running = true;
                    cx.notify();
                })),
            )
        }
    }

    #[gpui::test]
    fn a_running_query_explains_why_run_script_is_unavailable(app: &mut gpui::TestAppContext) {
        let (toolbar, cx) = app.add_window_view(|_, _| QueryToolbar::default());
        cx.run_until_parked();
        let run = cx.debug_bounds("database-run-script").unwrap().center();
        cx.simulate_click(run, Default::default());
        assert!(toolbar.read_with(cx, |view, _| view.running));
        cx.simulate_mouse_move(run, None, Default::default());
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        assert!(cx.debug_bounds("ui-tooltip").is_some());
    }
}
