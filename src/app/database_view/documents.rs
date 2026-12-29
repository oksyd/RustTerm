use super::*;
use gpui::{AnyElement, MouseButton, div, prelude::*, px, rgb};
use rustterm::i18n::messages as i18n_key;
use table_workspace::TableWorkspace;
mod drafts;

/// A grid interaction belongs to one query tab and one version of its results.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct GridId {
    document: u64,
    revision: usize,
}

struct AppliedFilter {
    revision: usize,
    sort: Option<(usize, bool)>,
    needle: String,
}

impl AppliedFilter {
    fn narrows(&self, previous: &Self) -> bool {
        self.revision == previous.revision
            && self.sort == previous.sort
            && self.needle.len() > previous.needle.len()
            && self.needle.contains(&previous.needle)
    }
}

pub(super) struct Document {
    pub id: u64,
    pub title: Message,
    pub table: Option<TableWorkspace>,
    pub error: Option<Message>,
    pub sql_input: Entity<TextInput>,
    pub row_limit: Entity<TextInput>,
    pub result_filter: Entity<TextInput>,
    pub output: Option<Arc<QueryOutput>>,
    pub output_editor_revision: Option<usize>,
    pub result_index: usize,
    pub result_revision: usize,
    pub visible_rows: Vec<usize>,
    pub row_hint: usize,
    applied_filter: Option<AppliedFilter>,
    pub sort: Option<(usize, bool)>,
    pub selected_cell: Option<(usize, usize)>,
    pub column_widths: Vec<Vec<sizing::ColumnWidth>>,
    pub value_view: Option<ValueView>,
    pub result_scroll: gpui::UniformListScrollHandle,
    pub horizontal_scroll: gpui::ScrollHandle,
    pub history: Vec<String>,
    pub history_index: Option<usize>,
    pub history_draft: String,
    pub editor_dirty: bool,
    pub editor_revision: usize,
    pub editor_open: bool,
    pub search_open: bool,
    saved_results: std::collections::BTreeMap<usize, ResultState>,
    _subscriptions: Vec<Subscription>,
}

#[derive(PartialEq, Eq)]
struct DiscardVersion {
    revision: usize,
    sql: String,
    table: Option<table_workspace::snapshot::DiscardState>,
}

impl Document {
    pub fn new(
        id: u64,
        title: impl Into<Message>,
        completions: &SqlCompletions,
        cx: &mut Context<DatabaseView>,
    ) -> Self {
        let sql_input = cx.new(|cx| {
            let mut input = TextInput::new(
                i18n_key::DATABASE_WRITE_SQL_CTRL_ENTER_RUNS_THE_CURRENT_STATEMENT,
                false,
                cx,
            );
            input.set_sql_editor(completions.clone(), cx);
            input
        });
        let row_limit = cx.new(|cx| {
            let mut input = TextInput::new(i18n_key::DATABASE_RESULT_ROW_LIMIT, false, cx);
            input.set_value(DEFAULT_ROW_LIMIT.to_string(), cx);
            input.set_compact(true, cx);
            input
        });
        let result_filter =
            cx.new(|cx| TextInput::new(i18n_key::DATABASE_FIND_IN_LOADED_ROWS, false, cx));
        let subscriptions = Self::bind_inputs(id, &sql_input, &result_filter, cx);
        Self {
            id,
            title: title.into(),
            table: None,
            error: None,
            sql_input,
            row_limit,
            result_filter,
            output: None,
            output_editor_revision: None,
            result_index: 0,
            result_revision: 0,
            visible_rows: Vec::new(),
            row_hint: 0,
            applied_filter: None,
            sort: None,
            selected_cell: None,
            column_widths: Vec::new(),
            value_view: None,
            result_scroll: gpui::UniformListScrollHandle::default(),
            horizontal_scroll: gpui::ScrollHandle::new(),
            history: Vec::new(),
            history_index: None,
            history_draft: String::new(),
            editor_dirty: false,
            editor_revision: 0,
            editor_open: true,
            search_open: false,
            saved_results: Default::default(),
            _subscriptions: subscriptions,
        }
    }

    fn bind_inputs(
        id: u64,
        sql_input: &Entity<TextInput>,
        result_filter: &Entity<TextInput>,
        cx: &mut Context<DatabaseView>,
    ) -> Vec<Subscription> {
        vec![
            cx.subscribe(sql_input, move |this, _, event, cx| {
                if this.closed {
                    return;
                }
                let Some(index) = this.document_index(id) else {
                    return;
                };
                match event {
                    InputEvent::Changed => {
                        this.documents[index].editor_dirty = true;
                        this.documents[index].editor_revision += 1;
                        cx.notify();
                    }
                    InputEvent::Submit if index == this.active_document => this.run_sql(cx),
                    InputEvent::Rejected(message) => {
                        this.documents[index].error = Some((*message).into());
                        cx.notify();
                    }
                    _ => {}
                }
            }),
            cx.subscribe(result_filter, move |this, _, event, cx| {
                if !this.closed
                    && matches!(event, InputEvent::Changed)
                    && let Some(index) = this.document_index(id)
                {
                    this.documents[index].filter_rows(cx);
                    cx.notify();
                }
            }),
        ]
    }

    pub fn dirty(&self) -> bool {
        self.editor_dirty
            || self
                .table
                .as_ref()
                .is_some_and(TableWorkspace::has_local_edit)
    }

    fn discard_version(&self, cx: &App) -> DiscardVersion {
        DiscardVersion {
            revision: self.editor_revision,
            sql: self.sql_input.read(cx).value().to_owned(),
            table: self.table.as_ref().map(|table| table.discard_state(cx)),
        }
    }

    fn focus(&self, window: &mut Window, cx: &mut App) -> bool {
        if self.value_view.is_some() {
            return false;
        }
        if let Some(table) = &self.table {
            table.focus_edit(window, cx)
        } else if self.editor_open {
            self.sql_input.read(cx).focus_handle().focus(window, cx);
            true
        } else {
            false
        }
    }

    pub fn grid_id(&self) -> GridId {
        GridId {
            document: self.id,
            revision: self.result_revision,
        }
    }

    pub fn current_result(&self) -> Option<&ResultSet> {
        self.output.as_ref()?.results.get(self.result_index)
    }

    pub fn install_output(&mut self, output: QueryOutput, cx: &mut Context<DatabaseView>) {
        self.install_output_at_revision(output, self.editor_revision, cx);
    }

    pub fn install_output_at_revision(
        &mut self,
        output: QueryOutput,
        revision: usize,
        cx: &mut Context<DatabaseView>,
    ) {
        self.saved_results.clear();
        if self.table.is_none() {
            self.output_editor_revision = Some(revision);
            self.search_open = false;
            self.result_filter.update(cx, |input, cx| input.clear(cx));
        }
        self.column_widths = output
            .results
            .iter()
            .enumerate()
            .map(|(index, result)| {
                let previous = self
                    .output
                    .as_ref()
                    .and_then(|old| old.results.get(index))
                    .filter(|old| old.columns == result.columns)
                    .and_then(|_| self.column_widths.get(index));
                sizing::initial_widths(result, previous.map(Vec::as_slice))
            })
            .collect();
        self.output = Some(Arc::new(output));
        self.result_index = 0;
        self.result_revision += 1;
        self.sort = None;
        self.error = None;
        self.selected_cell = None;
        self.value_view = None;
        self.horizontal_scroll.set_offset(gpui::Point::default());
        self.filter_rows(cx);
    }

    pub fn switch_result(&mut self, index: usize, cx: &mut Context<DatabaseView>) {
        if index == self.result_index
            || self
                .output
                .as_ref()
                .is_none_or(|out| index >= out.results.len())
        {
            return;
        }
        let state = ResultState::take(self, cx);
        self.saved_results.insert(self.result_index, state);
        self.result_index = index;
        self.result_revision += 1;
        if let Some(state) = self.saved_results.remove(&index) {
            state.restore(self, cx);
        } else {
            self.filter_rows(cx);
        }
    }

    pub fn filter_rows(&mut self, cx: &App) {
        let filter = AppliedFilter {
            revision: self.result_revision,
            sort: self.sort,
            needle: self.result_filter.read(cx).value().to_lowercase(),
        };
        let result = self
            .output
            .as_ref()
            .and_then(|out| out.results.get(self.result_index));
        let valid_cell = |&(row, column): &(usize, usize)| {
            result
                .and_then(|result| result.rows.get(row))
                .is_some_and(|row| column < row.len())
        };
        let selected = self.selected_cell.filter(valid_cell);
        let editing = self
            .table
            .as_ref()
            .and_then(TableWorkspace::editing_cell)
            .filter(valid_cell);
        // An unfinished edit may pin a non-matching row at a temporary position.
        // Only refine a real set of matches with the same order and grid revision.
        let refine = editing.is_none()
            && self
                .applied_filter
                .as_ref()
                .is_some_and(|old| filter.narrows(old));
        let mut visible_rows = match result {
            Some(result) if refine => {
                let mut rows = std::mem::take(&mut self.visible_rows);
                results::retain_matching_rows(result, &filter.needle, &mut rows);
                rows
            }
            Some(result) => results::visible_rows(result, &filter.needle, self.sort),
            None => Vec::new(),
        };
        self.applied_filter =
            (result.is_some() && editing.is_none() && !filter.needle.is_empty()).then_some(filter);
        self.selected_cell =
            retain_filter_selection(&mut visible_rows, &self.visible_rows, selected, editing);
        self.visible_rows = visible_rows;
        self.value_view = None;
        self.row_hint = self
            .selected_cell
            .and_then(|(row, _)| self.visible_rows.iter().position(|index| *index == row))
            .unwrap_or(0);
        self.result_scroll
            .scroll_to_item(self.row_hint, gpui::ScrollStrategy::Top);
    }
}

/// Search, selection and both scroll axes belong to one result, even within a script.
#[derive(Clone)]
pub(super) struct ResultState {
    visible_rows: Vec<usize>,
    sort: Option<(usize, bool)>,
    selected_cell: Option<(usize, usize)>,
    result_scroll: gpui::UniformListScrollHandle,
    horizontal_scroll: gpui::ScrollHandle,
    filter: String,
    search_open: bool,
}

impl ResultState {
    pub(super) fn take(document: &mut Document, cx: &mut Context<DatabaseView>) -> Self {
        let filter = document.result_filter.read(cx).value().to_owned();
        document
            .result_filter
            .update(cx, |input, cx| input.clear(cx));
        document.value_view = None;
        Self {
            visible_rows: std::mem::take(&mut document.visible_rows),
            sort: document.sort.take(),
            selected_cell: document.selected_cell.take(),
            result_scroll: std::mem::take(&mut document.result_scroll),
            horizontal_scroll: std::mem::replace(
                &mut document.horizontal_scroll,
                gpui::ScrollHandle::new(),
            ),
            search_open: std::mem::take(&mut document.search_open),
            filter,
        }
    }
    pub(super) fn restore(self, document: &mut Document, cx: &mut Context<DatabaseView>) {
        document.visible_rows = self.visible_rows;
        document.sort = self.sort;
        document.selected_cell = self.selected_cell;
        document.result_scroll = self.result_scroll;
        document.horizontal_scroll = self.horizontal_scroll;
        document.search_open = self.search_open;
        document
            .result_filter
            .update(cx, |input, cx| input.set_value(self.filter, cx));
    }
}

fn retain_filter_selection(
    visible_rows: &mut Vec<usize>,
    previous_rows: &[usize],
    selected: Option<(usize, usize)>,
    editing: Option<(usize, usize)>,
) -> Option<(usize, usize)> {
    if let Some((row, column)) = editing {
        if !visible_rows.contains(&row) {
            let position = previous_rows
                .iter()
                .position(|index| *index == row)
                .unwrap_or(visible_rows.len())
                .min(visible_rows.len());
            visible_rows.insert(position, row);
        }
        Some((row, column))
    } else {
        selected.filter(|(row, _)| visible_rows.contains(row))
    }
}

impl DatabaseView {
    pub(super) fn document_index(&self, id: u64) -> Option<usize> {
        self.documents.iter().position(|document| document.id == id)
    }

    pub(super) fn new_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.interactive() {
            return;
        }
        let id = self.next_document_id;
        self.next_document_id += 1;
        let document = Document::new(
            id,
            rustterm::msg!(i18n_key::DATABASE_QUERY_NUMBER, number = id),
            &self.completions,
            cx,
        );
        self.documents.push(document);
        self.select_document(self.documents.len() - 1, window, cx);
        self.update_editor_height(cx);
    }

    pub(super) fn select_document(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.interactive() {
            return;
        }
        if index >= self.documents.len() {
            return;
        }
        self.pause_monitor();
        let document = &self.documents[index];
        self.active_document = index;
        self.document_scroll.scroll_to_item(index);
        self.page = WorkspacePage::Document;
        self.object_menu = None;
        self.selected_table = document.table.as_ref().map(|state| state.info.clone());
        self.reveal_selected_table();
        let document = &self.documents[index];
        self.resize_drag = None;
        self.success_notice = None;
        self.success_task = None;
        self.notice = None;
        self.sidebar.show_document();
        if !document.focus(window, cx) {
            self.focus.focus(window, cx);
        }
        let unloaded = document
            .table
            .as_ref()
            .filter(|_| document.output.is_none())
            .map(|table| table.section);
        if let Some(section) = unloaded
            && self.available()
        {
            self.select_table_section(section, cx);
        }
        cx.notify();
    }

    pub(super) fn close_document(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if !self.interactive() || self.running_document == Some(id) || self.input_composing(cx) {
            return;
        }
        let Some(index) = self.document_index(id) else {
            return;
        };
        if self.documents[index].dirty() {
            self.confirm_discard(index, true, window, cx);
        } else {
            self.remove_document(index, window, cx);
        }
    }

    pub(super) fn discard_active_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .table_workspace()
            .is_some_and(TableWorkspace::archived_draft)
        {
            self.close_document(self.documents[self.active_document].id, window, cx);
        } else if self.available()
            && self.finish_cell_edit_first(cx)
            && self
                .table_workspace()
                .is_some_and(TableWorkspace::has_local_edit)
        {
            self.confirm_discard(self.active_document, false, window, cx);
        }
    }

    fn confirm_discard(
        &mut self,
        index: usize,
        close: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.documents[index].id;
        let Some(permit) = self.window_state.prompts.acquire() else {
            return;
        };
        let version = self.documents[index].discard_version(cx);
        let generation = self.generation;
        let focus = window.focused(cx);
        self.native_pending = true;
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            tr(i18n_key::DATABASE_DISCARD_THIS_PAGE_S_CHANGES),
            None,
            &[tr(i18n_key::COMMON_CANCEL), tr(i18n_key::COMMON_DISCARD)],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let discard = answer.await == Ok(1);
            crate::app::interaction::update_origin(&this, cx, |this, window, cx| {
                let valid = permit.is_valid();
                drop(permit);
                this.native_pending = false;
                if this.closed || this.generation != generation || !valid || !this.interactive() {
                    cx.notify();
                    return;
                }
                if discard
                    && this.running_document != Some(id)
                    && let Some(index) = this.document_index(id)
                    && this.documents[index].discard_version(cx) == version
                {
                    if close {
                        let background = index != this.active_document;
                        this.remove_document(index, window, cx);
                        if background && let Some(focus) = focus {
                            focus.focus(window, cx);
                        }
                    } else if this.active_document == index {
                        this.discard_table_changes(cx);
                        this.focus.focus(window, cx);
                    }
                } else if let Some(focus) = focus {
                    focus.focus(window, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn remove_document(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.documents.get(index) else {
            return;
        };
        if !self.interactive() || self.running_document == Some(document.id) {
            return;
        }
        let closing_active = index == self.active_document && self.page == WorkspacePage::Document;
        let closed = self.documents.remove(index);
        if self.documents.is_empty() {
            let id = self.next_document_id;
            self.next_document_id += 1;
            self.documents.push(Document::new(
                id,
                rustterm::msg!(i18n_key::DATABASE_QUERY_NUMBER, number = id),
                &self.completions,
                cx,
            ));
            self.active_document = 0;
        } else if index < self.active_document {
            self.active_document -= 1;
        } else {
            self.active_document = self.active_document.min(self.documents.len() - 1);
        }
        self.update_editor_height(cx);
        if closed.table.is_some_and(|table| table.schema.is_some()) {
            self.update_completions(cx);
        }
        if closing_active {
            self.select_document(self.active_document, window, cx);
        } else {
            cx.notify();
        }
    }

    pub(super) fn update_completions(&mut self, cx: &mut Context<Self>) {
        let engine = self.engine();
        let mut names: Vec<_> = self
            .tables
            .iter()
            .map(|table| {
                let name = quote_identifier(engine, &table.name);
                if table.schema.is_empty() {
                    name
                } else {
                    format!("{}.{}", quote_identifier(engine, &table.schema), name)
                }
            })
            .collect();
        for document in &self.documents {
            if let Some(schema) = document
                .table
                .as_ref()
                .and_then(|table| table.schema.as_ref())
            {
                names.extend(
                    schema
                        .columns
                        .iter()
                        .map(|column| quote_identifier(engine, &column.name)),
                );
            }
        }
        self.completions = SqlCompletions::new(engine, names);
        for document in &self.documents {
            document.sql_input.update(cx, |input, cx| {
                input.set_sql_editor(self.completions.clone(), cx)
            });
        }
    }

    fn document_tab(
        &self,
        index: usize,
        document: &Document,
        qualify: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let id = document.id;
        let hint = document
            .table
            .as_ref()
            .map(|table| format!("{}.{}", table.info.schema, table.info.name))
            .unwrap_or_else(|| document.title.render());
        let title = if qualify {
            hint.clone()
        } else {
            document.title.render()
        };
        let active = index == self.active_document && self.page == WorkspacePage::Document;
        crate::app::data_workspace::tab(("database-document", id), active)
            .debug_selector(move || format!("database-document-{id}"))
            .max_w(px(240.))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _, window, cx| {
                    this.close_document(id, window, cx);
                    cx.stop_propagation();
                }),
            )
            .child(ui::icon(match document.table.as_ref() {
                Some(table) if dialect::is_view(&table.info) => ui::Icon::View,
                Some(_) => ui::Icon::Table,
                None => ui::Icon::Terminal,
            }))
            .tooltip(ui::hint(hint))
            .child(div().truncate().child(title))
            .when(document.dirty(), |d| {
                let mark = if self.running_document != Some(id)
                    && document
                        .table
                        .as_ref()
                        .is_some_and(TableWorkspace::archived_draft)
                {
                    tr(i18n_key::DATABASE_DRAFT)
                } else {
                    "•"
                };
                d.child(
                    div()
                        .flex_shrink_0()
                        .text_color(rgb(ui::colors().warning))
                        .child(mark),
                )
            })
            .when(self.running_document == Some(id), |d| {
                d.child(div().text_color(rgb(ui::colors().muted)).child("…"))
            })
            .on_click(
                cx.listener(move |this, _, window, cx| this.select_document(index, window, cx)),
            )
            .child(
                ui::icon_button_with_reason(
                    ("close-database-document", id),
                    ui::Icon::Close,
                    i18n_key::DATABASE_CLOSE_PAGE,
                    (self.running_document == Some(id)).then_some(
                        i18n_key::COMMON_WAIT_FOR_THE_CURRENT_DATABASE_REQUEST_OR_CANCEL_IT,
                    ),
                )
                .size(px(22.))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.close_document(id, window, cx);
                    cx.stop_propagation();
                })),
            )
            .into_any_element()
    }

    pub(super) fn render_documents(&self, cx: &Context<Self>) -> AnyElement {
        let mut names = std::collections::HashMap::new();
        for table in self.documents.iter().filter_map(|doc| doc.table.as_ref()) {
            *names.entry(table.info.name.as_str()).or_insert(0usize) += 1;
        }
        div()
            .id("database-documents")
            .h(px(38.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .bg(rgb(ui::colors().chrome))
            .border_b_1()
            .border_color(rgb(ui::colors().border))
            .child(self.render_overview_tab(cx))
            .children(self.render_sessions_tab(cx))
            .child(
                crate::app::data_workspace::strip(
                    "database-document-scroll",
                    &self.document_scroll,
                )
                .children(self.documents.iter().enumerate().map(
                    |(index, document)| {
                        let qualify = document.table.as_ref().is_some_and(|t| {
                            names
                                .get(t.info.name.as_str())
                                .is_some_and(|&count| count > 1)
                        });
                        self.document_tab(index, document, qualify, cx)
                    },
                )),
            )
            .child(
                ui::icon_button(
                    "new-database-query",
                    ui::Icon::Plus,
                    i18n_key::DATABASE_NEW_QUERY,
                )
                .tab_index(0)
                .on_click(cx.listener(|this, _, window, cx| this.new_query(window, cx))),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::retain_filter_selection;

    #[test]
    fn filtering_pins_an_unfinished_edit_and_releases_it_after_completion() {
        let previous = [8, 3, 6, 4];
        let mut filtered = vec![8, 4];
        assert_eq!(
            retain_filter_selection(&mut filtered, &previous, Some((8, 0)), Some((6, 2))),
            Some((6, 2))
        );
        assert_eq!(filtered, vec![8, 4, 6]);

        let mut finished = vec![8, 4];
        assert_eq!(
            retain_filter_selection(&mut finished, &filtered, Some((6, 2)), None),
            None
        );
        assert_eq!(finished, vec![8, 4]);
    }

    #[test]
    fn filtering_keeps_visible_selection_and_never_duplicates_the_edit_row() {
        let previous = [5, 9, 2];
        let mut filtered = vec![9, 2];
        assert_eq!(
            retain_filter_selection(&mut filtered, &previous, Some((2, 1)), None),
            Some((2, 1))
        );
        assert_eq!(
            retain_filter_selection(&mut filtered, &previous, Some((2, 1)), Some((9, 0))),
            Some((9, 0))
        );
        assert_eq!(filtered, vec![9, 2]);

        let mut empty = Vec::new();
        assert_eq!(
            retain_filter_selection(&mut empty, &previous, None, Some((2, 1))),
            Some((2, 1))
        );
        assert_eq!(empty, vec![2]);
    }
}
