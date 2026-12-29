use super::*;

pub(in crate::app::database_view) struct Navigation {
    pub(super) focus: FocusHandle,
    pub(super) group: Option<GroupKey>,
    ordered: Vec<ObjectRef>,
    qualified: Vec<String>,
    search: Option<Search>,
}

struct Search {
    query: String,
    matches: Vec<ObjectRef>,
    collapsed: BTreeSet<GroupKey>,
    offset: Point<Pixels>,
}

impl Navigation {
    pub(in crate::app::database_view) fn new(focus: FocusHandle) -> Self {
        Self {
            focus,
            group: None,
            ordered: Vec::new(),
            qualified: Vec::new(),
            search: None,
        }
    }

    pub(super) fn visible(&self) -> &[ObjectRef] {
        self.search
            .as_ref()
            .map_or(&self.ordered, |search| &search.matches)
    }
}

impl ObjectRow {
    pub(super) fn depth(&self) -> usize {
        match self {
            Self::Group { depth, .. } | Self::Object { depth, .. } => *depth,
        }
    }
}

impl DatabaseView {
    fn group_schemas(&self) -> bool {
        matches!(self.engine(), SqlEngine::Postgres | SqlEngine::Sqlite)
    }

    pub(in crate::app::database_view) fn filter_tables(&mut self, cx: &mut Context<Self>) {
        self.navigation.ordered = ObjectRef::ordered(&self.tables, self.group_schemas());
        self.navigation.qualified = self
            .tables
            .iter()
            .map(|table| format!("{}.{}", table.schema, table.name).to_lowercase())
            .collect();
        self.filter_objects(false, cx);
    }

    pub(in crate::app::database_view) fn filter_objects(
        &mut self,
        typed: bool,
        cx: &mut Context<Self>,
    ) {
        let filter = self.table_filter.read(cx).value().to_lowercase();
        let scroll = self.table_scroll.0.borrow().base_handle.clone();
        if filter.is_empty() {
            if let Some(search) = self.navigation.search.take() {
                scroll.set_offset(search.offset);
            }
        } else {
            let search = self.navigation.search.get_or_insert_with(|| Search {
                query: String::new(),
                matches: Vec::new(),
                collapsed: BTreeSet::new(),
                offset: scroll.offset(),
            });
            // A metadata reload can reuse an index for a different table.
            if !typed || search.query.is_empty() || !filter.contains(&search.query) {
                search.matches.clone_from(&self.navigation.ordered);
            }
            search.matches.retain(|item| {
                #[cfg(test)]
                OBJECT_FILTER_VISITS.update(|count| count + 1);
                self.navigation.qualified[item.index].contains(&filter)
            });
            search.query = filter;
            if typed {
                search.collapsed.clear();
                scroll.set_offset(Default::default());
            }
        }
        if typed {
            self.navigation.group = None;
            self.selected_table = None;
        }
        self.rebuild_object_tree();
        cx.notify();
    }

    fn collapsed(&mut self) -> &mut BTreeSet<GroupKey> {
        match &mut self.navigation.search {
            Some(search) => &mut search.collapsed,
            None => &mut self.collapsed_objects,
        }
    }

    pub(in crate::app::database_view) fn rebuild_object_tree(&mut self) {
        let collapsed = self
            .navigation
            .search
            .as_ref()
            .map_or(&self.collapsed_objects, |s| &s.collapsed);
        self.object_rows = object_rows(
            &self.tables,
            self.navigation.visible(),
            self.group_schemas(),
            collapsed,
        );
    }

    pub(super) fn object_selected(&self, row: &ObjectRow) -> bool {
        match row {
            ObjectRow::Group { key, .. } => self.navigation.group.as_ref() == Some(key),
            ObjectRow::Object { index, .. } => {
                self.navigation.group.is_none()
                    && self.selected_table.as_ref() == Some(&self.tables[*index])
            }
        }
    }

    fn current_object_row(&self) -> Option<usize> {
        self.object_rows
            .iter()
            .position(|row| self.object_selected(row))
    }

    pub(in crate::app::database_view) fn reveal_selected_table(&mut self) {
        self.navigation.group = None;
        let Some(table) = self.selected_table.as_ref() else {
            return;
        };
        if !self
            .navigation
            .visible()
            .iter()
            .any(|item| &self.tables[item.index] == table)
        {
            return;
        }
        let schema = if self.group_schemas() {
            table.schema.clone()
        } else {
            String::new()
        };
        let kind = GroupKey::Kind(schema.clone(), dialect::is_view(table));
        let collapsed = self.collapsed();
        let opened = collapsed.remove(&GroupKey::Schema(schema));
        if collapsed.remove(&kind) || opened {
            self.rebuild_object_tree();
        }
        if let Some(index) = self.current_object_row() {
            self.table_scroll
                .scroll_to_item(index, gpui::ScrollStrategy::Center);
        }
    }

    pub(super) fn toggle_group(
        &mut self,
        group: GroupKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.interactive() {
            return;
        }
        let collapsed = self.collapsed();
        if !collapsed.remove(&group) {
            collapsed.insert(group.clone());
        }
        self.navigation.group = Some(group);
        self.navigation.focus.focus(window, cx);
        self.rebuild_object_tree();
        cx.notify();
    }

    fn focus_row(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        match self.object_rows.get(index) {
            Some(ObjectRow::Group { key, .. }) => self.navigation.group = Some(key.clone()),
            Some(ObjectRow::Object { index, .. }) => {
                self.navigation.group = None;
                self.selected_table = Some(self.tables[*index].clone());
            }
            None => return,
        }
        self.table_scroll
            .scroll_to_item(index, gpui::ScrollStrategy::Center);
        self.navigation.focus.focus(window, cx);
        cx.notify();
    }

    pub(in crate::app::database_view) fn submit_filter(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.interactive() || self.input_composing(cx) {
            return;
        }
        if let Some(index) = self
            .object_rows
            .iter()
            .position(|r| matches!(r, ObjectRow::Object { .. }))
        {
            self.focus_row(index, window, cx);
            self.open_object(TableAction::Data, window, cx);
        }
    }

    pub(in crate::app::database_view) fn explorer_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        if !self.browser_open() || self.page == WorkspacePage::Sessions {
            return false;
        }
        let filter = self.table_filter.read(cx).focus_handle().is_focused(window);
        if !filter && !self.navigation.focus.is_focused(window) {
            return false;
        }
        if modifiers.control || modifiers.platform || modifiers.alt || modifiers.shift {
            return key == "enter";
        }
        match key {
            "escape" => {
                if self.navigation.search.is_some() {
                    self.clear_object_filter(window, cx);
                } else if self.viewport_size.0 < BROWSER_MIN_WIDTH {
                    self.toggle_browser(window, cx);
                } else {
                    self.focus.focus(window, cx);
                }
            }
            "f5" => self.refresh_browser(cx),
            "up" | "down" if filter => {
                let selectable = |row: &ObjectRow| matches!(row, ObjectRow::Object { .. });
                let index = if key == "up" {
                    self.object_rows.iter().rposition(selectable)
                } else {
                    self.object_rows.iter().position(selectable)
                };
                if let Some(index) = index {
                    self.focus_row(index, window, cx);
                }
            }
            _ if filter => return false,
            _ => return self.navigate_tree(key, window, cx),
        }
        true
    }

    fn navigate_tree(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let current = self.current_object_row();
        let Some(last) = self.object_rows.len().checked_sub(1) else {
            return false;
        };
        let index = current.unwrap_or(0);
        let row = &self.object_rows[index];
        let target = match key {
            "up" => index.saturating_sub(1),
            "down" => current.map_or(0, |i| (i + 1).min(last)),
            "home" => 0,
            "end" => last,
            "left" | "right" | "enter" | "return" | "space" => {
                if let ObjectRow::Group {
                    key: group,
                    expanded,
                    ..
                } = row
                    && (key == "left" && *expanded
                        || key == "right" && !expanded
                        || !matches!(key, "left" | "right"))
                {
                    self.toggle_group(group.clone(), window, cx);
                    return true;
                }
                match key {
                    "left" => self.object_rows[..index]
                        .iter()
                        .rposition(|other| other.depth() < row.depth())
                        .unwrap_or(index),
                    "right" if matches!(row, ObjectRow::Group { .. }) => (index + 1).min(last),
                    "enter" | "return" | "space" => {
                        self.focus_row(index, window, cx);
                        self.open_object(TableAction::Data, window, cx);
                        return true;
                    }
                    _ => index,
                }
            }
            _ => return false,
        };
        self.focus_row(target, window, cx);
        true
    }
}
