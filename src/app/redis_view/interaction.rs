//! Resolve the keyboard target once. A tool being open does not give it
//! ownership of keyboard events in the browser or current document.
use super::{operations::Section, *};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Area {
    Browser,
    Document,
    Editor,
    Tool(Section),
}

impl RedisView {
    fn active_area(&self, window: &Window, cx: &App) -> Area {
        let focused = |input: &Entity<TextInput>| input.read(cx).focus_handle().is_focused(window);
        if self.layout() == Layout::Browser
            || focused(&self.lookup.input)
            || focused(&self.database_input)
        {
            return Area::Browser;
        }
        if self.tool_visible()
            && (self.tool_focus.contains_focused(window, cx)
                || self.tool_focus.is_focused(window)
                || (self.workspace.selected() == Section::Console && focused(&self.console.input))
                || self.active_report_filter().is_some_and(focused)
                || (!self.key_pane_visible() && self.layout() == Layout::Detail))
        {
            return Area::Tool(self.workspace.selected());
        }
        if self.key_pane_visible() {
            if self.doc.editor.is_some() {
                return Area::Editor;
            }
            if self.doc.open()
                && (self.layout() == Layout::Detail
                    || matches!(self.doc.navigation, Navigation::Values)
                    || self
                        .doc
                        .entry_filter
                        .as_ref()
                        .is_some_and(|filter| focused(&filter.input)))
            {
                return Area::Document;
            }
        }
        Area::Browser
    }

    pub fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.window_state.is_locked() || self.input_composing(cx) {
            return;
        }
        self.find_in(self.active_area(window, cx), window, cx);
    }

    fn find_in(&mut self, area: Area, window: &mut Window, cx: &mut Context<Self>) {
        match area {
            Area::Tool(Section::Console) => self.open_console_find(window, cx),
            Area::Tool(Section::Server | Section::SlowLog) => {
                if let Some(filter) = self.active_report_filter() {
                    filter.update(cx, |input, cx| {
                        input.focus_handle().focus(window, cx);
                        input.select_all(cx);
                    });
                }
            }
            Area::Document
                if self.doc.entry_filter.is_some()
                    || self
                        .doc
                        .info
                        .as_ref()
                        .is_some_and(|info| collection::row_count(&info.data) > 0) =>
            {
                self.open_entry_filter(window, cx);
            }
            _ => self.open_key_search(window, cx),
        }
    }

    fn escape_area(&mut self, area: Area, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match area {
            Area::Tool(Section::Console) if self.close_console_find(window, cx) => {}
            Area::Tool(Section::Server | Section::SlowLog)
                if self
                    .active_report_filter()
                    .is_some_and(|input| input.read(cx).focus_handle().is_focused(window)) =>
            {
                self.clear_report_filter(cx);
                self.tool_focus.focus(window, cx);
            }
            Area::Tool(_) => self.select_section(Section::Keys, window, cx),
            Area::Browser if self.lookup.editing_exact_key(window, cx) => {
                self.finish_jump(cx);
                self.focus.focus(window, cx);
            }
            Area::Document if self.doc.entry_filter.is_some() => {
                self.close_entry_filter(window, cx)
            }
            Area::Editor if self.busy.is_none() => self.cancel_editor(window, cx),
            _ => return false,
        }
        true
    }

    pub(super) fn key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.window_state.is_locked() || self.input_composing(cx) {
            return;
        }
        if self.menu.is_some() {
            self.menu_key_down(event, window, cx);
            return;
        }
        let stroke = &event.keystroke;
        let m = stroke.modifiers;
        if m.alt || m.platform {
            return;
        }
        let area = self.active_area(window, cx);
        let key = stroke.key.as_str();
        match (key, m.control, m.shift) {
            (_, true, true) => {
                let Some(command) = crate::app::pane::PaneCommand::from_key(stroke) else {
                    return;
                };
                if let Some(action) = command.key_event(event, self.index, &self.window_state, cx) {
                    cx.emit(action);
                }
            }
            ("f", true, false) => self.find_in(area, window, cx),
            ("s", true, false) if area == Area::Editor => self.save_editor(cx),
            ("escape", false, false) => {
                if !self.escape_area(area, window, cx) {
                    return;
                }
            }
            ("f5", false, false) => match area {
                Area::Browser => self.refresh_keys(cx),
                Area::Document => self.refresh_value(cx),
                Area::Tool(Section::Server | Section::SlowLog) => self.refresh_operations(cx),
                _ => return,
            },
            ("enter", false, false)
                if area == Area::Tool(Section::PubSub)
                    && self.ops.payload.read(cx).focus_handle().is_focused(window) =>
            {
                self.publish_message(cx)
            }
            ("up" | "down", false, false)
                if area == Area::Tool(Section::Console)
                    && self
                        .console
                        .input
                        .read(cx)
                        .focus_handle()
                        .is_focused(window) =>
            {
                self.console.recall_command(key == "up", cx)
            }
            (_, false, false) if self.focus.is_focused(window) => {
                if !self.navigate(area, key, window, cx) {
                    return;
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        window.prevent_default();
    }

    fn navigate(
        &mut self,
        area: Area,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match (area, key) {
            (Area::Browser, "up" | "down" | "home" | "end" | "left" | "right" | "enter")
                if self.layout() != Layout::Detail =>
            {
                self.move_key_selection(key, window, cx)
            }
            (Area::Document, "f2")
                if matches!(self.doc.navigation, Navigation::Keys)
                    && self.doc.details.key.editable =>
            {
                self.rename_key(window, cx)
            }
            (Area::Document, "delete") if matches!(self.doc.navigation, Navigation::Keys) => {
                self.delete_key(window, cx)
            }
            (Area::Document, "up" | "down" | "home" | "end")
                if matches!(self.doc.navigation, Navigation::Keys) =>
            {
                self.move_key_selection(key, window, cx)
            }
            (Area::Document, "up" | "down" | "home" | "end") => {
                if self.available(cx) {
                    let (count, current) = self.entry_navigation();
                    if let Some(index) = browser::adjacent_index(key, count, current) {
                        self.select_entry(index, window, cx);
                    }
                }
            }
            (Area::Document, "enter" | "f2") if self.entry_editable() => {
                self.edit_value(false, window, cx)
            }
            (Area::Document, "delete") if self.entry_removable() => self.delete_row(window, cx),
            (Area::Browser, "f2") if self.key_row_active() && self.doc.details.key.editable => {
                self.rename_key(window, cx)
            }
            (Area::Browser, "delete") if self.key_row_active() => self.delete_key(window, cx),
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        operations::Section,
        tests::{delayed_redis, redis_pane},
        *,
    };
    use gpui::{VisualTestContext, px, size};

    fn workspace(
        app: &mut gpui::TestAppContext,
        section: Section,
    ) -> (Entity<RedisView>, &mut VisualTestContext) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(size(px(980.), px(620.)));
        view.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.set_layout_size((980., 620.), cx);
            view.state = ConnectionState::Connected;
            view.scan.replace(KeyPage {
                keys: vec![b"job".to_vec()],
                next_cursor: 0,
            });
            view.update_detail(
                b"job".to_vec(),
                KeyInfo {
                    kind: KeyType::Hash,
                    ttl_ms: -1,
                    length: 2,
                    data: KeyData::Hash(vec![
                        (b"state".to_vec(), b"ready".to_vec()),
                        (b"name".to_vec(), b"demo".to_vec()),
                    ]),
                    next: None,
                },
                PageRequest::default(),
                vec![],
            );
            view.select_section(section, window, cx);
        });
        cx.run_until_parked();
        (view, cx)
    }

    fn click(cx: &mut VisualTestContext, target: &'static str) {
        let bounds = cx
            .debug_bounds(target)
            .unwrap_or_else(|| panic!("missing {target}"));
        cx.simulate_click(bounds.center(), Default::default());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn find_targets_the_clicked_area_with_a_report_open(app: &mut gpui::TestAppContext) {
        let (view, cx) = workspace(app, Section::Server);
        click(cx, "redis-item-0");
        cx.simulate_keystrokes("ctrl-f");
        cx.run_until_parked();
        view.update_in(cx, |v, w, cx| {
            assert!(
                v.doc.entry_filter.as_ref().is_some_and(|filter| filter
                    .input
                    .read(cx)
                    .focus_handle()
                    .is_focused(w)),
                "field filter should have focus"
            );
        });
        cx.simulate_input("state");
        cx.run_until_parked();
        view.read_with(cx, |view, cx| {
            assert_eq!(view.entry_navigation().0, 1, "Find should filter hash rows");
            assert_eq!(view.active_report_filter().unwrap().read(cx).value(), "");
        });
        cx.simulate_keystrokes("ctrl-f");
        cx.simulate_input("demo");
        cx.run_until_parked();
        view.read_with(cx, |view, _| assert_eq!(view.entry_navigation().0, 1));
        cx.simulate_keystrokes("enter");
        view.read_with(cx, |v, _| assert_eq!(v.doc.selected_row, Some(1)));
        cx.simulate_keystrokes("escape");
        click(cx, "redis-lookup-field");
        cx.simulate_keystrokes("ctrl-f");
        cx.simulate_input("job*");
        cx.run_until_parked();
        view.read_with(cx, |view, cx| {
            assert_eq!(view.lookup.input.read(cx).value(), "job*")
        });
        click(cx, "redis-report-filter");
        cx.simulate_keystrokes("ctrl-f");
        cx.simulate_input("used_memory");
        cx.run_until_parked();
        view.read_with(cx, |view, cx| {
            assert_eq!(
                view.active_report_filter().unwrap().read(cx).value(),
                "used_memory"
            )
        });
    }

    #[gpui::test]
    fn refresh_of_a_field_reads_the_key_without_scanning_the_database(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = workspace(app, Section::Server);
        let (client, _wire) = delayed_redis();
        view.update_in(cx, |v, _, _| v.client = Some(client));
        click(cx, "redis-item-0");
        cx.simulate_keystrokes("f5");
        view.update_in(cx, |view, _, cx| {
            assert_eq!(view.pending_key(), Some(b"job".as_slice()));
            view.disconnect(cx);
        });
    }

    #[gpui::test]
    fn compact_height_keeps_key_edit_visible_and_restores_the_dock(app: &mut gpui::TestAppContext) {
        let (view, cx) = workspace(app, Section::Console);
        click(cx, "redis-item-0");
        cx.simulate_keystrokes("f2");
        cx.run_until_parked();
        view.read_with(cx, |v, _| {
            assert!(v.doc.editor.is_some() && v.tool_visible())
        });
        for (height, split) in [(360., false), (620., true)] {
            cx.simulate_resize(size(px(980.), px(height)));
            view.update_in(cx, |v, _, cx| v.set_layout_size((980., height), cx));
            cx.run_until_parked();
            view.read_with(cx, |v, _| {
                assert!(
                    v.doc.editor.is_some() && v.key_pane_visible(),
                    "editing should retain the available space"
                );
                assert_eq!(v.tool_visible(), split);
            });
        }
    }

    #[gpui::test]
    fn shrinking_after_refocusing_the_editor_does_not_hide_the_input(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = workspace(app, Section::Keys);
        click(cx, "redis-item-0");
        cx.simulate_keystrokes("f2");
        cx.run_until_parked();
        click(cx, "redis-tool-console");
        click(cx, "redis-inline-value");
        cx.simulate_resize(size(px(980.), px(370.)));
        view.update_in(cx, |v, _, cx| v.set_layout_size((980., 370.), cx));
        cx.run_until_parked();
        view.update_in(cx, |v, window, cx| {
            assert!(
                v.key_pane_visible()
                    && v.doc
                        .editor
                        .as_ref()
                        .unwrap()
                        .value
                        .read(cx)
                        .focus_handle()
                        .is_focused(window)
            );
        });
    }

    #[gpui::test]
    fn copy_confirmation_stays_clear_of_save_when_the_console_folds(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = workspace(app, Section::Console);
        click(cx, "redis-item-0");
        cx.simulate_keystrokes("f2");
        cx.run_until_parked();
        cx.simulate_resize(size(px(980.), px(370.)));
        view.update_in(cx, |v, _, cx| {
            v.show_success(i18n_key::COMMON_RESULT_COPIED, cx);
            v.set_layout_size((980., 370.), cx);
        });
        cx.run_until_parked();
        let notice = cx.debug_bounds("redis-success").unwrap();
        let save = cx.debug_bounds("redis-save-edit").unwrap();
        assert!(!notice.intersects(&save), "{notice:?} overlaps {save:?}");
        let value = cx.debug_bounds("redis-inline-value").unwrap();
        assert!(!notice.intersects(&value), "{notice:?} covers {value:?}");
    }

    #[gpui::test]
    fn returning_to_the_key_tree_does_not_edit_a_hidden_field(app: &mut gpui::TestAppContext) {
        let (view, cx) = workspace(app, Section::Keys);
        click(cx, "redis-item-0");
        cx.simulate_resize(size(px(410.), px(570.)));
        view.update_in(cx, |v, _, cx| v.set_layout_size((410., 570.), cx));
        cx.run_until_parked();
        click(cx, "redis-back-to-keys");
        cx.simulate_keystrokes("f2");
        cx.run_until_parked();
        view.read_with(cx, |v, _| {
            assert!(!matches!(
                v.doc.editor.as_ref().map(|e| &e.action),
                Some(EditAction::Hash(_))
            ))
        });
    }
}
