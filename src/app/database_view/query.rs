use super::*;
use gpui::{AnyElement, div, prelude::*, px, rgb};
use ui::{ButtonStyle, Icon};

impl DatabaseView {
    pub(super) fn visible_editor_height(&self) -> f32 {
        let auto = (self.viewport_size.1 * 0.25).round().clamp(100., 180.);
        crate::app::data_workspace::editor_height(
            self.editor_height.unwrap_or(auto),
            self.viewport_size.1,
        )
    }

    pub(super) fn update_editor_height(&mut self, cx: &mut Context<Self>) {
        let height = self.visible_editor_height();
        for document in self.documents.iter().filter(|doc| doc.table.is_none()) {
            document
                .sql_input
                .update(cx, |input, cx| input.set_multiline_height(height, cx));
        }
    }
    pub(super) fn start_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let blank = self.documents.iter().position(|doc| {
            doc.table.is_none()
                && doc.editor_open
                && doc.output.is_none()
                && doc.history.is_empty()
                && doc.error.is_none()
                && !doc.dirty()
                && doc.sql_input.read(cx).value().is_empty()
        });
        if let Some(index) = blank {
            self.select_document(index, window, cx);
        } else {
            self.new_query(window, cx);
        }
    }

    pub(super) fn open_query_text(
        &mut self,
        sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.interactive() {
            return;
        }
        self.start_query(window, cx);
        self.documents[self.active_document]
            .sql_input
            .update(cx, |input, cx| input.set_value(sql, cx));
        self.documents[self.active_document].editor_dirty = true;
        cx.notify();
    }
    pub(super) fn render_editor(&self, cx: &Context<Self>) -> AnyElement {
        match self.page {
            WorkspacePage::Sessions => return self.render_sessions(cx),
            WorkspacePage::Overview => return self.render_overview(cx),
            WorkspacePage::Document => {}
        }
        let document = &self.documents[self.active_document];
        if document.value_view.is_some() {
            return self.render_value(cx);
        }
        if document.table.is_some() {
            return self.render_table_workspace(cx);
        }
        let width = self.document_width();
        let toolbar = ui::dock_toolbar()
            .px_2()
            .when(document.editor_open, |d| {
                let blocker = self.query_blocker(cx);
                d.child(
                    render::action(
                        "database-run",
                        if width < 456. {
                            i18n_key::DATABASE_RUN
                        } else {
                            i18n_key::DATABASE_RUN_STATEMENT
                        },
                        blocker,
                        ButtonStyle::Primary,
                    )
                    .debug_selector(|| "database-run".into())
                    .when(blocker.is_none(), |button| {
                        button.tooltip(ui::hint(tr(
                            i18n_key::DATABASE_EXECUTE_SELECTION_OR_STATEMENT_AT_CURSOR_CTRL_ENTER,
                        )))
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.run_sql(cx))),
                )
                .child(
                    render::action(
                        "database-run-script",
                        i18n_key::DATABASE_RUN_SCRIPT,
                        blocker,
                        ButtonStyle::Neutral,
                    )
                    .debug_selector(|| "database-run-script".into())
                    .on_click(cx.listener(|this, _, _, cx| this.run_script(cx))),
                )
                .when(!document.history.is_empty(), |d| {
                    d.child(
                        ui::icon_button_with_reason(
                            "query-history-previous",
                            Icon::ChevronUp,
                            i18n_key::DATABASE_PREVIOUS_QUERY,
                            self.interactive_blocker()
                                .or((document.history_index == Some(0))
                                    .then_some(i18n_key::COMMON_NO_PREVIOUS_QUERY)),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.recall(true, cx))),
                    )
                    .child(
                        ui::icon_button_with_reason(
                            "query-history-next",
                            Icon::ChevronDown,
                            i18n_key::DATABASE_NEXT_QUERY,
                            self.interactive_blocker().or(document
                                .history_index
                                .is_none()
                                .then_some(i18n_key::COMMON_NO_NEXT_QUERY)),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.recall(false, cx))),
                    )
                })
            })
            .when(!document.editor_open, |d| {
                d.child(tr(i18n_key::DATABASE_QUERY_RESULTS))
            })
            .child(div().flex_1())
            .when(document.editor_open, |d| {
                d.when(width >= 456., |d| {
                    d.child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(ui::colors().muted))
                            .child(tr(i18n_key::DATABASE_ROW_LIMIT)),
                    )
                })
                .child(
                    div()
                        .id("query-limit")
                        .w(px(64.))
                        .tooltip(ui::hint(tr(i18n_key::DATABASE_ROW_LIMIT)))
                        .child(document.row_limit.clone()),
                )
            })
            .when(document.output.is_some() || !document.editor_open, |d| {
                d.child(
                    ui::icon_button(
                        "database-expand-results",
                        if document.editor_open {
                            Icon::Maximize
                        } else {
                            Icon::Restore
                        },
                        if document.editor_open {
                            i18n_key::DATABASE_RESULTS_ONLY
                        } else {
                            i18n_key::DATABASE_SHOW_EDITOR
                        },
                    )
                    .debug_selector(|| "database-toggle-results".into())
                    .on_click(cx.listener(|this, _, window, cx| {
                        if !this.interactive() || this.input_composing(cx) {
                            return;
                        }
                        let doc = &mut this.documents[this.active_document];
                        doc.editor_open = !doc.editor_open;
                        if doc.editor_open {
                            doc.sql_input.read(cx).focus_handle().focus(window, cx);
                        } else {
                            this.focus.focus(window, cx);
                        }
                        cx.notify();
                    })),
                )
            });
        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(toolbar)
            .when(document.editor_open, |d| {
                d.child(document.sql_input.clone()).child(
                    crate::app::data_workspace::editor_divider(
                        "database-editor-divider",
                        cx,
                        |this, position, cx| {
                            if !this.interactive() {
                                return;
                            }
                            this.resize_drag = position.map(|start| ResizeDrag {
                                target: sizing::ResizeTarget::Editor,
                                start_x: start,
                                width: this.visible_editor_height(),
                            });
                            if position.is_none() {
                                this.editor_height = None;
                                this.update_editor_height(cx);
                                cx.notify();
                            }
                        },
                    ),
                )
            })
            .child(self.render_results(cx))
            .into_any_element()
    }
}
