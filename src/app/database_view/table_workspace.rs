mod changes;
mod editing;
mod filter;
mod render;
pub(super) mod snapshot;
#[cfg(test)]
mod tests;

use super::*;
use changes::PendingRow;
use rustterm::database::table::{
    CellValue, ColumnFilter, FilterOperator, PageRequest, SortOrder, TablePage, TableSchema,
};
use rustterm::i18n::messages as i18n_key;
use std::collections::{BTreeMap, HashMap};

pub(super) struct TableWorkspace {
    pub info: TableInfo,
    pub schema: Option<TableSchema>,
    page: Option<Arc<LoadedPage>>,
    pub request: PageRequest,
    changes: Arc<BTreeMap<usize, PendingRow>>,
    submission_uncertain: bool,
    previous_connection: bool,
    pub section: TableAction,
    sections: HashMap<TableAction, GridSnapshot>,
    filter_input: Entity<TextInput>,
    filter_column: usize,
    filter_operator: FilterOperator,
    picker: Option<filter::Picker>,
    filter_open: bool,
    edit: Option<CellEdit>,
    edit_subscription: Option<Subscription>,
    review: bool,
    preview: Vec<String>,
    _subscription: Subscription,
}

/// Immutable, typed values for SQL guards and undo. The grid owns the display strings.
struct LoadedPage {
    originals: Vec<Vec<CellValue>>,
    offset: u64,
    has_next: bool,
}

#[derive(Clone)]
struct CellEdit {
    row: usize,
    column: usize,
    input: Entity<TextInput>,
    mode: CellMode,
    expanded: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CellMode {
    Value,
    Null,
    Default,
}

#[derive(Clone)]
struct GridSnapshot {
    output: Option<Arc<QueryOutput>>,
    result_index: usize,
    column_widths: Vec<Vec<sizing::ColumnWidth>>,
    state: documents::ResultState,
}

impl GridSnapshot {
    fn take(document: &mut Document, cx: &mut Context<DatabaseView>) -> Self {
        Self {
            output: document.output.take(),
            result_index: std::mem::take(&mut document.result_index),
            column_widths: std::mem::take(&mut document.column_widths),
            state: documents::ResultState::take(document, cx),
        }
    }

    fn restore(self, document: &mut Document, cx: &mut Context<DatabaseView>) {
        document.output = self.output;
        document.result_index = self.result_index;
        document.column_widths = self.column_widths;
        self.state.restore(document, cx);
    }
}

impl TableWorkspace {
    fn install_page(&mut self, page: TablePage, elapsed: std::time::Duration) -> QueryOutput {
        self.page = Some(Arc::new(LoadedPage {
            originals: page.originals,
            offset: page.offset,
            has_next: page.has_next,
        }));
        QueryOutput {
            results: vec![page.result],
            elapsed,
        }
    }

    fn current_value(&self, row: usize, column: usize) -> Option<&CellValue> {
        let original = self.page.as_ref().and_then(|page| page.originals.get(row));
        changes::current_value(self.changes.get(&row), original.map(Vec::as_slice), column)
    }

    fn snapshot_warning(&self) -> Option<&'static str> {
        if self.submission_uncertain {
            Some(i18n_key::DATABASE_UNCONFIRMED_CHANGES)
        } else if self.previous_connection && self.has_local_edit() {
            Some(i18n_key::DATABASE_RESTORED_DRAFT)
        } else if self.previous_connection {
            Some(i18n_key::DATABASE_RESTORED_TABLE)
        } else {
            None
        }
    }

    pub(super) fn archived_draft(&self) -> bool {
        self.submission_uncertain || self.previous_connection && self.has_local_edit()
    }

    pub(super) fn grid_visible(&self) -> bool {
        !self.review
            && self.picker.is_none()
            && !matches!(self.section, TableAction::Details | TableAction::Definition)
    }

    pub(super) fn editing(&self) -> bool {
        self.edit.is_some()
    }

    pub(super) fn editing_cell(&self) -> Option<(usize, usize)> {
        self.edit.as_ref().map(|edit| (edit.row, edit.column))
    }

    pub(super) fn composing(&self, cx: &App) -> bool {
        self.filter_input.read(cx).is_composing()
            || self
                .edit
                .as_ref()
                .is_some_and(|edit| edit.input.read(cx).is_composing())
    }

    pub(super) fn invalidate(&mut self) {
        self.page = None;
        self.sections.clear();
        self.edit = None;
        self.edit_subscription = None;
        self.review = false;
    }

    fn new(info: TableInfo, id: u64, cx: &mut Context<DatabaseView>) -> Self {
        let filter_input = cx.new(|cx| {
            let mut input = TextInput::new(i18n_key::DATABASE_FILTER_VALUE, false, cx);
            input.set_compact(true, cx);
            input
        });
        let subscription = cx.subscribe(&filter_input, move |this, _, event, cx| {
            if matches!(event, InputEvent::Submit) && this.documents[this.active_document].id == id
            {
                this.apply_table_filter(cx);
            }
        });
        Self {
            info,
            schema: None,
            page: None,
            request: PageRequest::default(),
            changes: Arc::default(),
            submission_uncertain: false,
            previous_connection: false,
            section: TableAction::Data,
            sections: HashMap::new(),
            filter_input,
            filter_column: 0,
            filter_operator: FilterOperator::Equals,
            picker: None,
            filter_open: false,
            edit: None,
            edit_subscription: None,
            review: false,
            preview: Vec::new(),
            _subscription: subscription,
        }
    }
}

impl DatabaseView {
    pub(super) fn refresh_active_table(&mut self, cx: &mut Context<Self>) {
        if !self.available() || !self.finish_cell_edit_first(cx) {
            return;
        }
        let document = &mut self.documents[self.active_document];
        let Some(table) = &mut document.table else {
            return;
        };
        if !table.changes.is_empty() {
            return;
        }
        if table.previous_connection {
            document.output = None;
            document.visible_rows.clear();
            document.selected_cell = None;
            document.value_view = None;
            table.previous_connection = false;
        }
        table.invalidate();
        let had_schema = table.schema.take().is_some();
        table.request.filter = None;
        table.request.order = None;
        table.request.offset = 0;
        table.filter_column = 0;
        table.filter_input.update(cx, |input, cx| input.clear(cx));
        let section = table.section;
        let request = table.request.clone();
        if had_schema {
            self.update_completions(cx);
        }
        if section == TableAction::Data {
            self.load_table_page(request, cx);
        } else {
            self.load_table_structure(section, cx);
        }
    }

    pub(super) fn finish_cell_edit_first(&mut self, cx: &mut Context<Self>) -> bool {
        if self.table_workspace().is_some_and(TableWorkspace::editing) {
            self.documents[self.active_document].error =
                Some(i18n_key::DATABASE_STAGE_OR_CANCEL_THE_CURRENT_CELL_EDIT_FIRST.into());
            cx.notify();
            false
        } else {
            true
        }
    }

    pub(super) fn dismiss_table_overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.busy.is_some() {
            return false;
        }
        let Some(table) = self.documents[self.active_document].table.as_mut() else {
            return false;
        };
        if table.archived_draft() && table.editing() && table.picker.is_none() {
            self.cancel_cell_edit(window, cx);
            return true;
        }
        let dismissed = if table.picker.take().is_some() || table.edit.take().is_some() {
            true
        } else if table.review {
            table.review = false;
            true
        } else {
            false
        };
        if dismissed {
            if table.edit.is_none() {
                table.edit_subscription = None;
            }
            self.documents[self.active_document].error = None;
            self.documents[self.active_document].filter_rows(cx);
            self.focus.focus(window, cx);
            cx.notify();
        }
        dismissed
    }

    pub(super) fn table_workspace(&self) -> Option<&TableWorkspace> {
        self.documents.get(self.active_document)?.table.as_ref()
    }

    pub(super) fn table_workspace_mut(&mut self) -> Option<&mut TableWorkspace> {
        self.documents.get_mut(self.active_document)?.table.as_mut()
    }

    pub(super) fn table_action(&mut self, action: TableAction, cx: &mut Context<Self>) {
        if !self.interactive() {
            return;
        }
        let Some(info) = self.selected_table.clone() else {
            return;
        };
        let index = if let Some(index) = self.documents.iter().position(|doc| {
            doc.table
                .as_ref()
                .is_some_and(|table| table.info == info && !table.archived_draft())
        }) {
            index
        } else {
            if !self.available() {
                return;
            }
            let id = self.next_document_id;
            self.next_document_id += 1;
            let title = info.name.clone();
            let mut document = Document::new(id, title, &self.completions, cx);
            document.editor_open = false;
            document
                .row_limit
                .update(cx, |input, cx| input.set_value("200", cx));
            document.table = Some(TableWorkspace::new(info, id, cx));
            self.documents.push(document);
            self.documents.len() - 1
        };
        self.active_document = index;
        self.document_scroll.scroll_to_item(index);
        self.reveal_selected_table();
        self.pause_monitor();
        self.page = WorkspacePage::Document;
        self.object_menu = None;
        self.sidebar.show_document();
        if self.available()
            && let Some(table) = self.table_workspace_mut()
            && table.previous_connection
            && !table.has_local_edit()
        {
            table.section = action;
            self.refresh_active_table(cx);
            return;
        }
        self.select_table_section(action, cx);
    }

    pub(super) fn select_table_section(&mut self, section: TableAction, cx: &mut Context<Self>) {
        if !self.available() {
            cx.notify();
            return;
        }
        if !self.finish_cell_edit_first(cx) {
            return;
        }
        let document = &mut self.documents[self.active_document];
        let Some(table) = document.table.as_ref() else {
            return;
        };
        if table.section != section {
            let previous = table.section;
            let snapshot = GridSnapshot::take(document, cx);
            let table = document.table.as_mut().unwrap();
            table.sections.insert(previous, snapshot);
            table.section = section;
            table.edit = None;
            table.edit_subscription = None;
            table.review = false;
            table.picker = None;
            if let Some(snapshot) = table.sections.remove(&section) {
                snapshot.restore(document, cx);
            }
            document.result_revision += 1;
        }
        if document.output.is_none() {
            if section == TableAction::Data {
                let request = document.table.as_ref().unwrap().request.clone();
                self.load_table_page(request, cx);
            } else {
                self.load_table_structure(section, cx);
            }
        }
        cx.notify();
    }

    fn load_table_structure(&mut self, section: TableAction, cx: &mut Context<Self>) {
        let document = &self.documents[self.active_document];
        let Some(table) = &document.table else { return };
        let Some(client) = self.client.clone() else {
            return;
        };
        let info = table.info.clone();
        let id = document.id;
        let generation = self.generation;
        self.busy = Some(i18n_key::DATABASE_LOADING_DATABASE_OBJECTS);
        self.running_document = Some(id);
        let task = cx.background_executor().spawn(async move {
            match section {
                TableAction::Details => client.table_details(info).await,
                TableAction::Constraints => client.constraints(info).await,
                TableAction::Parts => client.parts(info).await,
                TableAction::Columns => client.columns(info).await,
                TableAction::Indexes => client.indexes(info).await,
                TableAction::Definition => client.definition(info).await,
                TableAction::Data => Err(rustterm::database::DatabaseError::InvalidConfig),
            }
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.closed || this.generation != generation {
                    return;
                }
                this.busy = None;
                this.running_document = None;
                if let Some(index) = this.document_index(id) {
                    match result {
                        Ok(output) => this.documents[index].install_output(output, cx),
                        Err(error) => {
                            this.documents[index].error = Some(Message::from_error(error))
                        }
                    }
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn load_table_page(&mut self, mut request: PageRequest, cx: &mut Context<Self>) {
        if !self.available() {
            return;
        }
        if !self.finish_cell_edit_first(cx) {
            return;
        }
        match self.limit(cx) {
            Ok(limit) if limit != request.limit => {
                request.limit = limit;
                request.offset = 0;
            }
            Ok(_) => {}
            Err(error) => {
                self.documents[self.active_document].error = Some(error.into());
                cx.notify();
                return;
            }
        }
        let document = &self.documents[self.active_document];
        let Some(table) = &document.table else { return };
        if table.previous_connection {
            self.documents[self.active_document].error = table.snapshot_warning().map(Into::into);
            cx.notify();
            return;
        }
        if !table.changes.is_empty() {
            self.documents[self.active_document].error = Some(
                i18n_key::DATABASE_SUBMIT_OR_DISCARD_PENDING_CHANGES_BEFORE_RELOADING_DATA.into(),
            );
            cx.notify();
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let id = document.id;
        let info = table.info.clone();
        let schema = table.schema.clone();
        let generation = self.generation;
        self.busy = Some(i18n_key::DATABASE_LOADING_TABLE_DATA);
        self.running_document = Some(id);
        self.documents[self.active_document].error = None;
        let task = cx.background_executor().spawn(async move {
            let schema = match schema {
                Some(schema) => schema,
                None => client.table_schema(info).await?,
            };
            let start = std::time::Instant::now();
            let page = client.table_page(&schema, request.clone()).await?;
            Ok::<_, DatabaseError>((schema, page, request, start.elapsed()))
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.closed || this.generation != generation {
                    return;
                }
                this.busy = None;
                this.running_document = None;
                if let Some(index) = this.document_index(id) {
                    match result {
                        Ok((schema, page, request, elapsed)) => {
                            let document = &mut this.documents[index];
                            let table = document.table.as_mut().unwrap();
                            let loaded_schema = table.schema.replace(schema).is_none();
                            let output = table.install_page(page, elapsed);
                            table.request = request;
                            table.edit = None;
                            table.edit_subscription = None;
                            table.review = false;
                            document.install_output(output, cx);
                            if loaded_schema {
                                this.update_completions(cx);
                            }
                        }
                        Err(error) => {
                            this.documents[index].error = Some(Message::from_error(error))
                        }
                    }
                }
                cx.emit(PaneEvent::Activity);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn apply_table_filter(&mut self, cx: &mut Context<Self>) {
        if !self.document_actions_visible() || self.input_composing(cx) {
            return;
        }
        let Some(table) = self.table_workspace() else {
            return;
        };
        if !table.filter_open || table.section != TableAction::Data || !table.grid_visible() {
            return;
        }
        let Some(schema) = &table.schema else { return };
        let Some(column) = schema.columns.get(table.filter_column) else {
            return;
        };
        let text = table.filter_input.read(cx).value();
        let value = if !table.filter_operator.needs_value() {
            Ok(CellValue::Null)
        } else if table.filter_operator == FilterOperator::Contains {
            Ok(CellValue::Text(text.into()))
        } else {
            CellValue::parse(column, text)
        };
        let value = match value {
            Ok(value) => value,
            Err(error) => {
                self.documents[self.active_document].error = Some(Message::from_error(error));
                cx.notify();
                return;
            }
        };
        let mut request = table.request.clone();
        request.filter = Some(ColumnFilter {
            column: table.filter_column,
            operator: table.filter_operator,
            value,
        });
        request.offset = 0;
        self.load_table_page(request, cx);
    }

    fn clear_table_filter(&mut self, cx: &mut Context<Self>) {
        let Some(table) = self.table_workspace() else {
            return;
        };
        let mut request = table.request.clone();
        request.filter = None;
        request.offset = 0;
        self.load_table_page(request, cx);
    }

    pub(super) fn sort_table(&mut self, column: usize, cx: &mut Context<Self>) {
        let Some(table) = self.table_workspace() else {
            return;
        };
        let mut request = table.request.clone();
        request.order = match request.order {
            Some(order) if order.column == column && !order.descending => Some(SortOrder {
                column,
                descending: true,
            }),
            Some(order) if order.column == column => None,
            _ => Some(SortOrder {
                column,
                descending: false,
            }),
        };
        request.offset = 0;
        self.load_table_page(request, cx);
    }

    fn table_page_step(&mut self, next: bool, cx: &mut Context<Self>) {
        let Some(table) = self.table_workspace() else {
            return;
        };
        let Some(page) = &table.page else { return };
        if next && !page.has_next {
            return;
        }
        let mut request = table.request.clone();
        request.offset = if next {
            page.offset.saturating_add(request.limit as u64)
        } else {
            page.offset.saturating_sub(request.limit as u64)
        };
        self.load_table_page(request, cx);
    }
}
