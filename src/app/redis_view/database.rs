use super::*;
use crate::app::ui::{Icon, icon, icon_button, metrics};
use gpui::{AnyElement, MouseButton, div, prelude::*, px, rgb};
use rustterm::config::RedisTopology;

const RECENT_LIMIT: usize = 5;

impl RedisView {
    // Only a completed scan can promote a database to the current one.
    pub(super) fn commit_database(&mut self, database: u32, cx: &mut Context<Self>) {
        if database == self.database {
            return;
        }
        self.recent_databases
            .retain(|&db| db != database && db != self.database);
        self.recent_databases.insert(0, self.database);
        self.recent_databases.truncate(RECENT_LIMIT);
        self.console.switch_database(self.database, database, cx);
        self.database = database;
        let by_tab = self.tabs.switching.is_some();
        self.tabs.database_changed(&mut self.doc, database);
        if by_tab {
            self.workspace.prefer_key();
            self.workspace.show_content();
        }
        if let Some(key) = self.doc.selected_key.clone() {
            self.reveal_key(&key);
        }
        self.load_document(false, cx);
        self.reveal_tab();
    }

    fn database_options(&self) -> Vec<u32> {
        let mut options = vec![self.database];
        options.extend_from_slice(&self.recent_databases);
        for db in [self.config.database, 0] {
            if !options.contains(&db) {
                options.push(db);
            }
        }
        options
    }

    fn can_change_database(&self) -> bool {
        self.config.topology != RedisTopology::Cluster && self.can_select_section()
    }

    pub(super) fn render_database(&self, _window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let width = if self.layout() == Layout::Split {
            (self.browser_width() - 112.).clamp(68., 105.)
        } else {
            105.
        };
        let control = div()
            .id("redis-database")
            .relative()
            .flex_shrink_0()
            .max_w(px(width))
            .flex()
            .items_center()
            .gap(px(4.))
            .h(px(metrics::CONTROL))
            .px(px(5.))
            .rounded(px(metrics::RADIUS))
            .text_size(px(metrics::BODY))
            .child(div().min_w_0().truncate().child(format!(
                "{} {}",
                tr(i18n_key::REDIS_DB),
                self.database
            )));
        if !self.can_change_database() {
            return control
                .debug_selector(|| "redis-fixed-database".into())
                .text_color(rgb(ui::colors().muted))
                .into_any_element();
        }
        control
            .debug_selector(|| "redis-switch-database".into())
            .tab_index(0)
            .cursor_pointer()
            .hover(|s| s.bg(rgb(ui::colors().hover)))
            .focus(|s| s.bg(rgb(ui::colors().selected)))
            .when(self.menu == Some(RedisMenu::Database), |s| {
                s.bg(rgb(ui::colors().selected))
            })
            .tooltip(ui::hint(tr(i18n_key::REDIS_SWITCH_DATABASE)))
            .child(icon(Icon::ChevronDown).size(px(12.)).flex_shrink_0())
            .child(self.menu_anchor(RedisMenu::Database, cx))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_menu(RedisMenu::Database, window, cx);
                if this.menu == Some(RedisMenu::Database) {
                    this.preview_database(this.database, window, cx);
                }
            }))
            .into_any_element()
    }

    fn preview_database(&self, db: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.database_input.update(cx, |input, cx| {
            input.set_value(db.to_string(), cx);
            input.focus_handle().focus(window, cx);
            input.select_all(cx);
        });
        cx.notify();
    }

    fn entered_database(&self, cx: &App) -> Option<u32> {
        self.database_input
            .read(cx)
            .value()
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|db| *db <= i32::MAX as u32)
    }

    pub(super) fn change_database(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(db) = self.entered_database(cx) {
            self.select_database(db, window, cx);
        } else {
            self.database_input.update(cx, |input, cx| {
                input.set_validation_error(
                    i18n_key::REDIS_REDIS_DATABASE_INDEX_MUST_BE_BETWEEN_0_AND_2147483647.into(),
                    cx,
                );
                input.focus_handle().focus(window, cx);
            });
            cx.notify();
        }
    }

    fn select_database(&mut self, database: u32, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu != Some(RedisMenu::Database) || !self.can_change_database() {
            return;
        }
        self.close_menu(window, cx);
        if database != self.database {
            self.scan(
                self.scan.pattern.clone(),
                ScanIntent::Database(database),
                cx,
            );
        }
    }

    pub(super) fn navigate_databases(
        &self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let options = self.database_options();
        let entered = self.entered_database(cx);
        let current = options
            .iter()
            .position(|&db| Some(db) == entered)
            .unwrap_or(options.len());
        let enabled = vec![true; options.len()];
        if let Some(index) = ui::popup::next_index(event, current, &enabled)
            && let Some(&database) = options.get(index)
        {
            self.preview_database(database, window, cx);
            self.menu_scroll.scroll_to_item(index);
        }
    }

    pub(super) fn database_picker(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let options = self.database_options();
        let entered = self.entered_database(cx);
        let editor = div()
            .debug_selector(|| "redis-database-editor".into())
            .flex()
            .flex_shrink_0()
            .items_start()
            .px(px(8.))
            .pb(px(4.))
            .mb(px(4.))
            .gap(px(4.))
            .border_b_1()
            .border_color(rgb(ui::colors().border))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .pt(px(2.))
                    .child(self.database_input.clone()),
            )
            .child(
                icon_button(
                    "redis-db-apply",
                    Icon::Enter,
                    i18n_key::REDIS_SWITCH_DATABASE,
                )
                .on_click(cx.listener(|this, _, window, cx| this.change_database(window, cx))),
            );
        let editor_height = metrics::CONTROL
            + 9.
            + if self.database_input.read(cx).validation_message().is_some() {
                52.
            } else {
                0.
            };
        let popup = self.menu_surface(RedisMenu::Database, options.len(), editor_height, cx)?;
        let list = div()
            .id("redis-db-choices")
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .map(ui::preserve_scroll_axes)
            .children(options.into_iter().map(|db| {
                ui::popup::row(("redis-db-choice", db as usize), true, entered == Some(db))
                    .debug_selector(move || format!("redis-db-{db}"))
                    .child(
                        div()
                            .flex_1()
                            .child(format!("{} {db}", tr(i18n_key::REDIS_DB))),
                    )
                    .when(self.database == db, |row| {
                        row.child(icon(Icon::Check).text_color(rgb(ui::colors().accent)))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_database(db, window, cx);
                    }))
            }));
        Some(
            popup
                .child(editor)
                .child(ui::scrollable(list, Some(self.menu_scroll.clone())))
                .into_any_element(),
        )
    }
}
