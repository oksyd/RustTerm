mod navigation;
mod picker;

pub(super) use navigation::Navigation;
pub(super) use picker::DatabasePicker;

use super::*;
use gpui::{AnyElement, MouseButton, Pixels, Point, div, prelude::*, px, rgb, uniform_list};
use std::collections::BTreeSet;
use ui::Icon;

#[cfg(test)]
thread_local! {
    static OBJECT_COMPARISONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static OBJECT_FILTER_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum GroupKey {
    Schema(String),
    Kind(String, bool),
}
#[derive(Clone)]
pub(super) enum ObjectRow {
    Group {
        key: GroupKey,
        label: String,
        count: usize,
        depth: usize,
        expanded: bool,
    },
    Object {
        index: usize,
        depth: usize,
    },
}
pub(super) struct ObjectMenu {
    table: TableInfo,
    position: Point<Pixels>,
    selected: usize,
}

#[derive(Clone, Copy)]
struct ObjectRef {
    index: usize,
    view: bool,
}

impl ObjectRef {
    fn ordered(tables: &[TableInfo], grouped: bool) -> Vec<Self> {
        let mut items: Vec<_> = tables
            .iter()
            .enumerate()
            .map(|(index, table)| Self {
                index,
                view: dialect::is_view(table),
            })
            .collect();
        let key = |item: &Self| {
            (
                item.schema(tables, grouped),
                item.view,
                &tables[item.index].name,
            )
        };
        items.sort_by(|a, b| {
            #[cfg(test)]
            OBJECT_COMPARISONS.update(|count| count + 1);
            key(a).cmp(&key(b))
        });
        items
    }

    fn schema(self, tables: &[TableInfo], grouped: bool) -> &str {
        if grouped {
            &tables[self.index].schema
        } else {
            ""
        }
    }
}

// Filtering preserves catalog order, so each schema and kind occupies a
// contiguous run. Changing a fold only needs to project the matching rows.
fn object_rows(
    tables: &[TableInfo],
    visible: &[ObjectRef],
    grouped: bool,
    collapsed: &BTreeSet<GroupKey>,
) -> Vec<ObjectRow> {
    let mut rows = Vec::with_capacity(visible.len());
    for objects in visible.chunk_by(|a, b| a.schema(tables, grouped) == b.schema(tables, grouped)) {
        let schema = objects[0].schema(tables, grouped);
        if grouped {
            let key = GroupKey::Schema(schema.into());
            let expanded = !collapsed.contains(&key);
            rows.push(ObjectRow::Group {
                key,
                label: schema.into(),
                count: objects.len(),
                depth: 0,
                expanded,
            });
            if !expanded {
                continue;
            }
        }
        for items in objects.chunk_by(|a, b| a.view == b.view) {
            let views = items[0].view;
            let key = GroupKey::Kind(schema.into(), views);
            let expanded = !collapsed.contains(&key);
            rows.push(ObjectRow::Group {
                key,
                label: tr(if views {
                    i18n_key::DATABASE_VIEWS
                } else {
                    i18n_key::DATABASE_TABLES
                })
                .into(),
                count: items.len(),
                depth: usize::from(grouped),
                expanded,
            });
            if expanded {
                rows.extend(items.iter().map(|item| ObjectRow::Object {
                    index: item.index,
                    depth: usize::from(grouped) + 1,
                }));
            }
        }
    }
    rows
}

impl DatabaseView {
    pub(in crate::app::database_view) fn toggle_browser(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.interactive() || self.input_composing(cx) {
            return;
        }
        if self.page == WorkspacePage::Sessions || !self.browser_open() {
            self.open_search(window, cx);
            return;
        }
        self.set_browser_open(false);
        self.database_open = false;
        self.object_menu = None;
        let document = &self.documents[self.active_document];
        if self.page == WorkspacePage::Document
            && document.editor_open
            && document.value_view.is_none()
        {
            document.sql_input.read(cx).focus_handle().focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    pub fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.interactive() || self.input_composing(cx) {
            return;
        }
        if self.page == WorkspacePage::Sessions {
            self.pause_monitor();
            self.page = WorkspacePage::Overview;
        }
        self.set_browser_open(true);
        self.database_open = false;
        self.object_menu = None;
        self.grid_menu = None;
        self.menu_open = false;
        self.menu_return_focus = None;
        self.table_filter.update(cx, |input, cx| {
            input.focus_handle().focus(window, cx);
            input.select_all(cx);
        });
        cx.notify();
    }

    fn clear_object_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.interactive() || self.input_composing(cx) {
            return;
        }
        self.table_filter.update(cx, |input, cx| {
            input.set_value("", cx);
            input.focus_handle().focus(window, cx);
        });
        self.filter_objects(true, cx);
    }

    fn open_object(&mut self, section: TableAction, window: &mut Window, cx: &mut Context<Self>) {
        self.table_action(section, cx);
        if !self.browser_open() {
            self.focus.focus(window, cx);
        }
    }

    pub(super) fn render_browser(&self, compact: bool, cx: &Context<Self>) -> AnyElement {
        let filtering = !self.table_filter.read(cx).value().is_empty();
        let mut browser = div()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .bg(rgb(ui::colors().surface))
            .when(compact, |b| b.flex_1())
            .when(!compact, |b| b.w(px(self.browser_width())).flex_shrink_0())
            .child(
                div()
                    .h(px(40.))
                    .px_2()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(self.render_database_selector(cx))
                    .child(
                        ui::icon_button_with_reason(
                            "database-refresh",
                            Icon::Refresh,
                            i18n_key::DATABASE_REFRESH_DATABASE_OBJECTS,
                            self.request_blocker(),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.refresh_browser(cx))),
                    )
                    .when(compact, |d| {
                        d.child(
                            ui::icon_button(
                                "database-hide-browser",
                                Icon::ChevronRight,
                                i18n_key::DATABASE_TOGGLE_DATABASE_BROWSER,
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| this.toggle_browser(window, cx)),
                            ),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .pb_2()
                    .flex_shrink_0()
                    .child(div().flex_1().min_w_0().child(self.table_filter.clone()))
                    .when(filtering, |d| {
                        d.child(
                            ui::icon_button(
                                "database-clear-object-filter",
                                Icon::Close,
                                i18n_key::DATABASE_CLEAR_OBJECT_FILTER,
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| this.clear_object_filter(window, cx),
                            )),
                        )
                    }),
            );
        if self.object_rows.is_empty() {
            browser = browser.child(
                div()
                    .flex_1()
                    .p_3()
                    .text_color(rgb(ui::colors().muted))
                    .child(tr(
                        if self.busy == Some(i18n_key::DATABASE_LOADING_DATABASE_OBJECTS) {
                            i18n_key::DATABASE_LOADING_DATABASE_OBJECTS
                        } else if self.state != State::Connected {
                            i18n_key::DATABASE_CONNECT_TO_BROWSE_DATABASE_OBJECTS
                        } else if filtering {
                            i18n_key::DATABASE_NO_MATCHING_TABLES_OR_VIEWS
                        } else if self.database().is_empty() {
                            i18n_key::DATABASE_CHOOSE_DATABASE
                        } else {
                            i18n_key::DATABASE_EMPTY_OBJECTS
                        },
                    )),
            );
        } else {
            browser = browser.child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .id("database-tree-focus")
                    .track_focus(&self.navigation.focus)
                    .pr(px(ui::SCROLLBAR_WIDTH))
                    .child(
                        uniform_list(
                            "database-object-tree",
                            self.object_rows.len(),
                            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                                range
                                    .map(|i| this.render_object_row(i, cx))
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .map(ui::preserve_scroll_axes)
                        .track_scroll(&self.table_scroll)
                        .flex_1()
                        .min_h_0()
                        .w_full(),
                    )
                    .child(ui::scrollbars(
                        "database-tree-bars",
                        None,
                        Some(self.table_scroll.0.borrow().base_handle.clone()),
                    )),
            );
        }
        let count = if filtering {
            format!(
                "{} / {}",
                self.navigation.visible().len(),
                self.tables.len()
            )
        } else {
            self.tables.len().to_string()
        };
        browser
            .child(
                div()
                    .id("database-object-count")
                    .px_3()
                    .h(px(29.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(rgb(ui::colors().border))
                    .text_size(px(11.))
                    .text_color(rgb(ui::colors().muted))
                    .tooltip(ui::hint(tr(i18n_key::DATABASE_OBJECT_HINT)))
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .child(tr(i18n_key::DATABASE_TABLES_AND_VIEWS)),
                    )
                    .child(count),
            )
            .into_any_element()
    }

    fn render_object_row(&self, index: usize, cx: &Context<Self>) -> AnyElement {
        let row = &self.object_rows[index];
        let selected = self.object_selected(row);
        let indent = 8. + row.depth() as f32 * 14.;
        let base = div()
            .id(("object-row", index))
            .h(px(ui::metrics::ROW))
            .w_full()
            .min_w_0()
            .pr_2()
            .flex()
            .items_center()
            .gap(px(6.))
            .cursor_pointer()
            .border_l_2()
            .border_color(rgb(if selected {
                ui::colors().accent
            } else {
                ui::colors().surface
            }))
            .when(selected, |row| row.bg(rgb(ui::colors().selected)))
            .when(!selected, |row| {
                row.hover(|s| s.bg(rgb(ui::colors().hover)))
            });
        match row {
            ObjectRow::Group {
                key,
                label,
                count,
                expanded,
                ..
            } => {
                let key = key.clone();
                base.pl(px(indent))
                    .text_color(rgb(ui::colors().muted))
                    .child(
                        ui::icon(if *expanded {
                            Icon::ChevronDown
                        } else {
                            Icon::ChevronRight
                        })
                        .size(px(12.)),
                    )
                    .child(ui::icon(Icon::Folder).text_color(rgb(self.engine_color())))
                    .tooltip(ui::hint(label.clone()))
                    .child(div().flex_1().truncate().child(label.clone()))
                    .child(div().text_size(px(10.)).child(count.to_string()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.toggle_group(key.clone(), window, cx);
                    }))
                    .into_any_element()
            }
            ObjectRow::Object {
                index: table_index, ..
            } => {
                let table = self.tables[*table_index].clone();
                let context_table = table.clone();
                let hint = format!("{}.{}\n{}", table.schema, table.name, table.kind);
                // Keep the same 12 px disclosure slot and 6 px gap as a folder.
                base.pl(px(indent + 18.))
                    .child(
                        ui::icon(if dialect::is_view(&table) {
                            Icon::View
                        } else {
                            Icon::Table
                        })
                        .text_color(rgb(self.engine_color())),
                    )
                    .child(div().flex_1().truncate().child(table.name.clone()))
                    .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(hint.clone())).into())
                    .on_click(
                        cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                            if !this.interactive() {
                                return;
                            }
                            this.navigation.group = None;
                            this.navigation.focus.focus(window, cx);
                            this.selected_table = Some(table.clone());
                            this.object_menu = None;
                            if event.click_count() == 2 || this.viewport_size.0 < BROWSER_MIN_WIDTH
                            {
                                this.open_object(TableAction::Data, window, cx);
                            }
                            cx.notify();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                            if !this.interactive() {
                                return;
                            }
                            this.navigation.group = None;
                            this.selected_table = Some(context_table.clone());
                            if this.object_menu.is_none() && !this.menu_open {
                                this.menu_return_focus = window.focused(cx);
                            }
                            this.menu_scroll.scroll_to_item(0);
                            this.object_menu = Some(ObjectMenu {
                                table: context_table.clone(),
                                position: event.position - this.pane_origin,
                                selected: if this.available() {
                                    0
                                } else {
                                    dialect::sections(this.engine(), &context_table).len()
                                },
                            });
                            this.menu_open = false;
                            this.focus.focus(window, cx);
                            window.prevent_default();
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .into_any_element()
            }
        }
    }

    fn activate_object_menu(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.interactive() {
            return;
        }
        let Some(menu) = self.object_menu.as_ref() else {
            return;
        };
        let actions = dialect::sections(self.engine(), &menu.table);
        if index >= actions.len() + 2 || (index < actions.len() && !self.available()) {
            return;
        }
        let Some(menu) = self.object_menu.take() else {
            return;
        };
        self.menu_return_focus
            .take()
            .unwrap_or_else(|| self.focus.clone())
            .focus(window, cx);
        if let Some(&section) = actions.get(index) {
            if self.available() {
                self.selected_table = Some(menu.table);
                self.open_object(section, window, cx);
            }
        } else {
            let qualified = format!(
                "{}.{}",
                quote_identifier(self.engine(), &menu.table.schema),
                quote_identifier(self.engine(), &menu.table.name)
            );
            if index == actions.len() {
                self.open_query_text(
                    format!("SELECT *\nFROM {qualified}\nLIMIT 100;"),
                    window,
                    cx,
                );
            } else {
                crate::app::clipboard::write(cx, ClipboardItem::new_string(qualified));
            }
        }
        cx.notify();
    }

    pub(super) fn object_menu_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let engine = self.engine();
        let available = self.available();
        let interactive = self.interactive();
        let Some(menu) = &mut self.object_menu else {
            return;
        };
        let count = dialect::sections(engine, &menu.table).len() + 2;
        match ui::popup::command_key(event) {
            Some("escape") => self.close_object_menu(window, cx),
            Some("up" | "down" | "tab" | "home" | "end") => {
                let enabled: Vec<_> = (0..count)
                    .map(|i| {
                        if i + 2 < count {
                            available
                        } else {
                            interactive
                        }
                    })
                    .collect();
                if let Some(index) = ui::popup::next_index(event, menu.selected, &enabled) {
                    menu.selected = index;
                    self.menu_scroll.scroll_to_item(index);
                }
            }
            Some("enter" | "return" | "space") => {
                let selected = menu.selected;
                self.activate_object_menu(selected, window, cx);
            }
            _ => {}
        }
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    fn close_object_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.object_menu = None;
        self.menu_return_focus
            .take()
            .unwrap_or_else(|| self.focus.clone())
            .focus(window, cx);
        cx.notify();
    }

    pub(super) fn render_object_menu(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let menu = self.object_menu.as_ref()?;
        let mut actions: Vec<_> = dialect::sections(self.engine(), &menu.table)
            .into_iter()
            .map(|section| {
                (
                    section.icon(),
                    section.label(self.engine()),
                    self.request_blocker(),
                )
            })
            .collect();
        actions.push((
            Icon::Terminal,
            i18n_key::DATABASE_QUERY_OBJECT,
            self.interactive_blocker(),
        ));
        actions.push((
            Icon::Copy,
            i18n_key::DATABASE_COPY_OBJECT_NAME,
            self.interactive_blocker(),
        ));
        let bounds = ui::popup::fit(
            menu.position,
            gpui::size(
                px(240.),
                px(actions.len() as f32 * ui::metrics::ROW + 2. * ui::popup::PADDING),
            ),
            gpui::Bounds::new(
                gpui::point(px(0.), px(0.)),
                gpui::size(px(self.viewport_size.0), px(self.viewport_size.1)),
            ),
        );
        let popup =
            ui::popup::surface(self.window_state.rendering(cx), "database-object-menu")
                .absolute()
                .left(bounds.left())
                .top(bounds.top())
                .w(bounds.size.width)
                .max_h(bounds.size.height)
                .overflow_y_scroll()
                .map(ui::preserve_scroll_axes)
                .track_scroll(&self.menu_scroll)
                .children(actions.into_iter().enumerate().map(
                    |(i, (icon, label, unavailable))| {
                        let enabled = unavailable.is_none();
                        ui::popup::row(("object-menu", i), enabled, i == menu.selected)
                            .when_some(unavailable, |row, reason| row.tooltip(ui::hint(tr(reason))))
                            .child(ui::icon(icon))
                            .child(div().flex_1().min_w_0().truncate().child(tr(label)))
                            .on_mouse_move(ui::popup::select_on_hover(cx, move |this, _, cx| {
                                if enabled
                                    && let Some(menu) = &mut this.object_menu
                                    && menu.selected != i
                                {
                                    menu.selected = i;
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if enabled {
                                    this.activate_object_menu(i, window, cx);
                                }
                                cx.stop_propagation();
                            }))
                    },
                ));
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .on_any_mouse_down(cx.listener(|this, _, window, cx| {
                    this.close_object_menu(window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                }))
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(ui::scrollable(popup, Some(self.menu_scroll.clone())))
                .into_any_element(),
        )
    }
}
#[cfg(test)]
mod tests {
    use super::super::tests::database_pane;
    use super::*;

    #[gpui::test]
    fn incremental_tree_filter_reuses_sorted_candidates_until_metadata_changes(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = database_pane(app);
        view.update_in(cx, |view, _, cx| {
            view.tables = ["orders_22", "invoices", "orders_21", "orders_31", "staff"]
                .into_iter()
                .map(|name| TableInfo {
                    schema: "main".into(),
                    name: name.into(),
                    kind: "TABLE".into(),
                })
                .collect();
            view.filter_tables(cx);
            let visible = |view: &DatabaseView| {
                view.object_rows
                    .iter()
                    .filter_map(|row| match row {
                        ObjectRow::Object { index, .. } => Some(*index),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(visible(view), [1, 2, 0, 3, 4]);
            view.table_filter
                .update(cx, |input, cx| input.set_value("Orders", cx));
            view.filter_objects(true, cx);
            assert_eq!(visible(view), [2, 0, 3]);
            OBJECT_FILTER_VISITS.set(0);
            OBJECT_COMPARISONS.set(0);
            view.table_filter
                .update(cx, |input, cx| input.set_value("ORDERS_2", cx));
            view.filter_objects(true, cx);
            assert_eq!(visible(view), [2, 0]);
            assert_eq!(
                (OBJECT_FILTER_VISITS.get(), OBJECT_COMPARISONS.get()),
                (3, 0)
            );
            view.table_filter
                .update(cx, |input, cx| input.set_value("order", cx));
            view.filter_objects(true, cx);
            assert_eq!(visible(view), [2, 0, 3]);
            view.tables = vec![view.tables[1].clone(), view.tables[3].clone()];
            view.filter_tables(cx);
            assert_eq!(visible(view), [1]);
        });
    }

    #[gpui::test]
    fn search_from_sessions_opens_a_visible_object_browser(app: &mut gpui::TestAppContext) {
        let (view, cx) = database_pane(app);
        view.update_in(cx, |view, window, cx| {
            view.page = WorkspacePage::Sessions;
            view.set_browser_open(false);
            view.open_search(window, cx);
            assert!(view.browser_open() && view.page != WorkspacePage::Sessions);
            assert!(view.table_filter.read(cx).focus_handle().is_focused(window));
        });
    }

    #[gpui::test]
    fn object_filter_navigation_expands_matches_and_escape_restores_folders(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = database_pane(app);
        view.update_in(cx, |view, window, cx| {
            view.tables = ["customers", "orders", "orders_2025"]
                .into_iter()
                .map(|name| TableInfo {
                    schema: "main".into(),
                    name: name.into(),
                    kind: "TABLE".into(),
                })
                .collect();
            view.collapsed_objects
                .insert(GroupKey::Schema("main".into()));
            view.filter_tables(cx);
            view.open_search(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("OrDeRs");
        cx.simulate_keystrokes("down down");
        view.update_in(cx, |view, _, _| {
            assert_eq!(view.object_rows.len(), 4);
            assert_eq!(
                view.selected_table.as_ref().map(|t| t.name.as_str()),
                Some("orders_2025")
            );
        });
        cx.simulate_keystrokes("left left");
        view.update_in(cx, |view, _, _| assert_eq!(view.object_rows.len(), 2));
        cx.simulate_keystrokes("escape");
        view.update_in(cx, |view, _, cx| {
            assert!(view.table_filter.read(cx).value().is_empty());
            assert_eq!(view.object_rows.len(), 1);
        });
    }

    #[gpui::test]
    fn cancelling_a_database_choice_restores_the_current_database(app: &mut gpui::TestAppContext) {
        let (view, cx) = database_pane(app);
        view.update_in(cx, |view, window, cx| {
            view.config = DatabaseConfig::Postgres(rustterm::config::SqlConfig::postgres());
            view.databases = vec!["app".into(), "analytics".into()];
            view.database_open = true;
            view.database_input.update(cx, |input, cx| {
                input.set_value("ana", cx);
                input.focus_handle().focus(window, cx);
            });
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        view.update_in(cx, |view, _, cx| {
            assert!(!view.database_open);
            assert_eq!(view.database_input.read(cx).value(), view.database());
        });
    }
    #[test]
    fn object_catalog_sorts_by_schema_kind_and_name_without_changing_table_ids() {
        let tables = [
            ("reports", "hourly", "MATERIALIZED VIEW"),
            ("shared", "events", "TABLE"),
            ("reports", "jobs", "TABLE"),
            ("reports", "daily", "VIEW"),
            ("shared", "events", "VIEW"),
        ]
        .map(|(schema, name, kind)| TableInfo {
            schema: schema.into(),
            name: name.into(),
            kind: kind.into(),
        });
        for (grouped, expected) in [(true, [2, 3, 0, 1, 4]), (false, [1, 2, 3, 4, 0])] {
            let catalog = ObjectRef::ordered(&tables, grouped);
            OBJECT_COMPARISONS.set(0);
            let rows = object_rows(&tables, &catalog, grouped, &BTreeSet::new());
            let indices: Vec<_> = rows
                .iter()
                .filter_map(|row| match row {
                    ObjectRow::Group { .. } => None,
                    ObjectRow::Object { index, .. } => Some(*index),
                })
                .collect();
            assert_eq!(indices, expected);
            assert_eq!(OBJECT_COMPARISONS.get(), 0);
        }
    }

    #[test]
    fn filters_reveal_matches_in_collapsed_schema_and_view_groups() {
        let tables = vec![
            TableInfo {
                schema: "app".into(),
                name: "events".into(),
                kind: "TABLE".into(),
            },
            TableInfo {
                schema: "report".into(),
                name: "daily".into(),
                kind: "VIEW".into(),
            },
        ];
        let collapsed = BTreeSet::from([
            GroupKey::Schema("report".into()),
            GroupKey::Kind("app".into(), false),
        ]);
        let items = ObjectRef::ordered(&tables, true);
        let rows = object_rows(&tables, &items, true, &collapsed);
        assert!(!rows.iter().any(|r| matches!(r, ObjectRow::Object { .. })));
        let rows = object_rows(&tables, &items[1..], true, &BTreeSet::new());
        assert!(matches!(
            rows.last(),
            Some(ObjectRow::Object { index: 1, depth: 2 })
        ));
        assert_eq!(rows.len(), 3);
    }
}
