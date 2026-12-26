use super::*;

#[derive(Default)]
pub(in crate::app::database_view) struct DatabasePicker {
    anchor: Option<gpui::Bounds<Pixels>>,
    visible: Vec<usize>,
    selected: Option<usize>,
    scroll: gpui::UniformListScrollHandle,
}

impl DatabaseView {
    fn switch_blocker(&self) -> Option<&'static str> {
        if let Some(reason) = self.request_blocker() {
            return Some(reason);
        }
        if self.documents.iter().any(|document| {
            document
                .table
                .as_ref()
                .is_some_and(table_workspace::TableWorkspace::has_local_edit)
        }) {
            return Some(
                i18n_key::DATABASE_SUBMIT_OR_DISCARD_TABLE_EDITS_BEFORE_SWITCHING_DATABASES,
            );
        }
        if self.client.as_ref().is_some_and(|client| {
            client.transaction_status() != rustterm::database::TransactionStatus::Idle
        }) {
            return Some(
                i18n_key::DATABASE_RESOLVE_THE_ACTIVE_TRANSACTION_BEFORE_SWITCHING_DATABASES,
            );
        }
        None
    }

    pub(super) fn render_database_selector(&self, cx: &Context<Self>) -> AnyElement {
        let (name, hint, switchable) = match &self.config {
            DatabaseConfig::Sqlite(config) => {
                let filename = config
                    .path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("SQLite");
                (filename, config.path.display().to_string(), false)
            }
            _ => {
                let name = if self.database().is_empty() {
                    tr(i18n_key::DATABASE_CHOOSE_DATABASE)
                } else {
                    self.database()
                };
                let reason = self.switch_blocker();
                let hint = reason.map_or_else(
                    || name.to_owned(),
                    |reason| format!("{name}\n{}", tr(reason)),
                );
                (name, hint, reason.is_none())
            }
        };
        div()
            .id("database-selector")
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .h(px(30.))
            .px_2()
            .gap_2()
            .items_center()
            .rounded(px(5.))
            .tooltip(ui::hint(hint))
            .child(ui::icon(Icon::Database).text_color(rgb(self.engine_color())))
            .child(div().flex_1().min_w_0().truncate().child(name.to_owned()))
            .when(self.engine() != SqlEngine::Sqlite, |d| {
                d.child(ui::icon(Icon::ChevronDown).text_color(rgb(ui::colors().muted)))
                    .child(ui::popup::measure_button(
                        cx,
                        |this: &mut DatabaseView, bounds| {
                            let changed = this.database_picker.anchor != Some(bounds);
                            this.database_picker.anchor = Some(bounds);
                            this.database_open && changed
                        },
                    ))
                    .when(switchable, |d| {
                        d.cursor_pointer()
                            .tab_index(0)
                            .hover(|s| s.bg(rgb(ui::colors().hover)))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_database_picker(window, cx)
                            }))
                    })
            })
            .into_any_element()
    }

    fn open_database_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.switch_blocker().is_some()
            || self.engine() == SqlEngine::Sqlite
            || self.input_composing(cx)
        {
            return;
        }
        self.database_open = true;
        self.menu_return_focus = window.focused(cx);
        self.database_input.update(cx, |input, cx| {
            input.set_value("", cx);
            input.focus_handle().focus(window, cx);
        });
        self.filter_databases(cx);
        if let Some(index) = self.databases.iter().position(|db| db == self.database()) {
            self.database_picker.selected = Some(index);
            self.database_picker
                .scroll
                .scroll_to_item(index, gpui::ScrollStrategy::Center);
        }
        cx.notify();
    }

    pub(in crate::app::database_view) fn filter_databases(&mut self, cx: &mut Context<Self>) {
        if !self.database_open {
            return;
        }
        let query = self.database_input.read(cx).value().to_lowercase();
        let picker = &mut self.database_picker;
        picker.visible = self
            .databases
            .iter()
            .enumerate()
            .filter_map(|(index, name)| {
                (query.is_empty() || name.to_lowercase().contains(&query)).then_some(index)
            })
            .collect();
        picker.selected = None;
        picker
            .scroll
            .scroll_to_item_strict(0, gpui::ScrollStrategy::Top);
        cx.notify();
    }

    pub(in crate::app::database_view) fn database_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ui::popup::command_key(event) {
            Some("escape") => self.close_database_picker(window, cx),
            Some("enter" | "return") => self.change_database(window, cx),
            Some("up") => self.move_database_choice(true, window, cx),
            Some("down") => self.move_database_choice(false, window, cx),
            Some("tab") => self.move_database_choice(event.keystroke.modifiers.shift, window, cx),
            None if matches!(event.keystroke.key.as_str(), "enter" | "return") => {}
            _ => return,
        }
        cx.stop_propagation();
        window.prevent_default();
    }

    fn move_database_choice(
        &mut self,
        previous: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picker = &mut self.database_picker;
        let Some(last) = picker.visible.len().checked_sub(1) else {
            return;
        };
        let next = if previous {
            picker.selected.map_or(last, |i| i.saturating_sub(1))
        } else {
            picker.selected.map_or(0, |i| (i + 1).min(last))
        };
        picker.selected = Some(next);
        picker
            .scroll
            .scroll_to_item(next, gpui::ScrollStrategy::Center);
        self.database_input
            .read(cx)
            .focus_handle()
            .focus(window, cx);
        cx.notify();
    }

    fn close_database_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.database_open = false;
        let current = self.database().to_owned();
        self.database_input
            .update(cx, |input, cx| input.set_value(current, cx));
        self.menu_return_focus
            .take()
            .unwrap_or_else(|| self.focus.clone())
            .focus(window, cx);
        cx.notify();
    }

    fn selected_database_name(&self, cx: &App) -> String {
        let picker = &self.database_picker;
        if let Some(name) = picker
            .selected
            .and_then(|i| picker.visible.get(i))
            .and_then(|&i| self.databases.get(i))
        {
            return name.clone();
        }
        self.database_input.read(cx).value().to_owned()
    }

    pub(in crate::app::database_view) fn change_database(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.database_open || self.switch_blocker().is_some() || self.input_composing(cx) {
            return;
        }
        let mut config = match &self.config {
            DatabaseConfig::Mysql(config)
            | DatabaseConfig::Postgres(config)
            | DatabaseConfig::ClickHouse(config) => config.clone(),
            DatabaseConfig::Sqlite(_) => return,
        };
        let database = self.selected_database_name(cx);
        if database.is_empty() {
            return;
        }
        if database == config.database {
            self.close_database_picker(window, cx);
            return;
        }
        config.database = database.clone();
        if let Err(error) = config.validate() {
            self.database_input.update(cx, |input, cx| {
                input.set_validation_error(Message::from_error(error), cx)
            });
            return;
        }
        self.close_database_picker(window, cx);
        cx.emit(PaneEvent::DatabaseChanged {
            index: self.index,
            database,
        });
    }

    pub(in crate::app::database_view) fn render_database_picker(
        &self,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if !self.database_open || !self.browser_open() || self.page == WorkspacePage::Sessions {
            return None;
        }
        let picker = &self.database_picker;
        let button = picker.anchor.map_or(
            gpui::Bounds::new(gpui::point(px(6.), px(65.)), gpui::size(px(230.), px(30.))),
            |button| gpui::Bounds::new(button.origin - self.pane_origin, button.size),
        );
        let bounds = ui::popup::at_button(
            button,
            gpui::size(
                button.size.width.max(px(268.)).min(px(420.)),
                px(54. + picker.visible.len().clamp(1, 8) as f32 * ui::metrics::ROW),
            ),
            gpui::Bounds::new(
                gpui::point(px(4.), px(4.)),
                gpui::size(
                    px((self.viewport_size.0 - 8.).max(0.)),
                    px((self.viewport_size.1 - 8.).max(0.)),
                ),
            ),
            false,
        );
        let scroll = picker.scroll.0.borrow().base_handle.clone();
        let popup = ui::popup::surface(self.window_state.rendering(cx), "database-picker")
            .absolute()
            .top(bounds.top())
            .left(bounds.left())
            .w(bounds.size.width)
            .h(bounds.size.height)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .pb_1()
                    .flex_shrink_0()
                    .child(div().flex_1().min_w_0().child(self.database_input.clone()))
                    .child(
                        ui::icon_button_with_reason(
                            "database-go",
                            Icon::Enter,
                            i18n_key::COMMON_GO,
                            self.switch_blocker(),
                        )
                        .on_click(
                            cx.listener(|this, _, window, cx| this.change_database(window, cx)),
                        ),
                    ),
            )
            .when(picker.visible.is_empty(), |p| {
                p.child(
                    div()
                        .px_2()
                        .text_color(rgb(ui::colors().muted))
                        .child(tr(i18n_key::DATABASE_NO_MATCHING_DATABASES)),
                )
            })
            .when(!picker.visible.is_empty(), |p| {
                p.child(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .pr(px(ui::SCROLLBAR_WIDTH))
                        .child(
                            uniform_list(
                                "database-choices",
                                picker.visible.len(),
                                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                                    range
                                        .map(|index| this.render_database_choice(index, cx))
                                        .collect::<Vec<_>>()
                                }),
                            )
                            .flex_1()
                            .min_h_0()
                            .track_scroll(&picker.scroll)
                            .map(ui::preserve_scroll_axes),
                        )
                        .child(ui::scrollbars("database-choice-bars", None, Some(scroll))),
                )
            });
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .on_any_mouse_down(cx.listener(|this, _, window, cx| {
                    this.close_database_picker(window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                }))
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(popup)
                .into_any_element(),
        )
    }

    fn render_database_choice(&self, index: usize, cx: &Context<Self>) -> AnyElement {
        let picker = &self.database_picker;
        let name = &self.databases[picker.visible[index]];
        ui::popup::row(
            ("database-choice", index),
            true,
            picker.selected == Some(index),
        )
        .child(ui::icon(Icon::Database).text_color(rgb(self.engine_color())))
        .child(div().flex_1().min_w_0().truncate().child(name.clone()))
        .tooltip(ui::hint(name.clone()))
        .when(name == self.database(), |r| {
            r.child(ui::icon(Icon::Check).text_color(rgb(ui::colors().accent)))
        })
        .on_click(cx.listener(move |this, _, window, cx| {
            this.database_picker.selected = Some(index);
            this.change_database(window, cx);
        }))
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::database_view::tests::database_pane;

    #[gpui::test]
    fn filtering_databases_allows_both_list_navigation_and_exact_names(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = database_pane(app);
        view.update_in(cx, |view, window, cx| {
            view.config = DatabaseConfig::Postgres(rustterm::config::SqlConfig::postgres());
            view.database_open = true;
            view.databases = vec!["app".into(), "logs".into(), "AppTest".into()];
            view.database_input.update(cx, |input, cx| {
                input.set_value("", cx);
                input.focus_handle().focus(window, cx);
            });
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_input("ap");
        cx.simulate_keystrokes("down down");
        view.update_in(cx, |view, _, cx| {
            assert_eq!(view.selected_database_name(cx), "AppTest");
            assert_eq!(view.database_input.read(cx).value(), "ap");
        });
        cx.simulate_input("p_custom");
        view.update_in(cx, |view, _, cx| {
            assert!(view.database_picker.visible.is_empty());
            assert_eq!(view.selected_database_name(cx), "app_custom");
        });
    }
}
