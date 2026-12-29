use super::*;
use crate::app::ui::{Icon, icon_button};
use gpui::{AnyElement, MouseButton, div, prelude::*, px, relative, rgb, uniform_list};

mod filter;
pub(super) use filter::EntryFilter;

impl RedisView {
    pub(super) fn collection(&self, info: &KeyInfo, cx: &mut Context<Self>) -> gpui::Div {
        let (rows, selected) = self.entry_navigation();
        if self.compact_value_editor()
            && let Some(position) = selected
        {
            return div()
                .min_h_0()
                .overflow_hidden()
                .child(self.render_value_row(position, cx));
        }
        if rows == 0 {
            return detail::empty(if row_count(&info.data) == 0 {
                i18n_key::REDIS_NO_ENTRIES_IN_THIS_PAGE
            } else {
                i18n_key::REDIS_NO_MATCHES_ON_PAGE
            });
        }
        let (first, second) = column_labels(&info.kind);
        let header = cells(
            &info.kind,
            tr(first).into(),
            second.map(|label| tr(label).into()),
            None,
        )
        .px(px(self.detail_inset()))
        .h(px(ui::metrics::ROW))
        .text_size(px(ui::metrics::BODY))
        .text_color(rgb(ui::colors().muted))
        .bg(rgb(ui::colors().chrome));
        let table = div()
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .pr(px(ui::SCROLLBAR_WIDTH))
            .child(header)
            .child(
                uniform_list(
                    "redis-value-rows",
                    rows,
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        range
                            .map(|index| this.render_value_row(index, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .map(ui::preserve_scroll_axes)
                .track_scroll(&self.doc.row_scroll)
                .flex_1()
                .min_h_0(),
            )
            .child(ui::scrollbars(
                "redis-value-bars",
                None,
                Some(self.doc.row_scroll.0.borrow().base_handle.clone()),
            ));
        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(table)
            .when_some(
                self.doc.selected_row.filter(|_| self.doc.editor.is_none()),
                |d, row| d.child(self.entry_panel(&info.data, row)),
            )
    }

    pub(super) fn entry_context(&self, data: &KeyData, row: usize) -> Option<String> {
        match data {
            KeyData::Hash(rows) => rows.get(row).map(|(key, _)| {
                rustterm::trf!(i18n_key::REDIS_FIELD_FIELD, field = value::label(key))
            }),
            KeyData::List(_) => self
                .doc
                .detail_page
                .offset
                .checked_add(row as u64)
                .map(|index| rustterm::trf!(i18n_key::REDIS_INDEX_INDEX, index = index)),
            KeyData::Stream(rows) => rows.get(row).map(|entry| value::label(&entry.id)),
            KeyData::ZSet(rows) => rows.get(row).map(|(member, _)| value::label(member)),
            _ => None,
        }
    }

    fn entry_panel(&self, data: &KeyData, row: usize) -> gpui::Div {
        let context = self.entry_context(data, row);
        let title =
            ui::dock_toolbar()
                .h(px(32.))
                .text_size(px(12.))
                .text_color(rgb(ui::colors().muted))
                .child(div().flex_1().min_w_0().truncate().child(
                    context.unwrap_or_else(|| tr(i18n_key::REDIS_SELECTED_ENTRY).to_owned()),
                ));
        let content = div()
            .id("redis-selected-entry-content")
            .max_h(px(112.))
            .min_h_0()
            .overflow_y_scroll()
            .map(ui::preserve_scroll_axes)
            .px_3()
            .pb_2()
            .font_family(ui::MONOSPACE_FONT)
            .text_size(px(13.))
            .child(selected_preview(data, row));
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .max_h(relative(if self.key_pane_height() < 300. {
                0.30
            } else {
                0.42
            }))
            .overflow_hidden()
            .bg(rgb(ui::colors().surface))
            .border_t_1()
            .border_color(rgb(ui::colors().border))
            .child(title)
            .child(ui::scrollable(content, None))
    }

    pub(super) fn select_entry(
        &mut self,
        position: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.source_row(position) else {
            return;
        };
        self.doc.selected_row = Some(index);
        self.workspace.prefer_key();
        self.doc.navigation = Navigation::Values;
        self.focus.focus(window, cx);
        self.doc
            .row_scroll
            .scroll_to_item(position, ScrollStrategy::Center);
        cx.notify();
    }

    pub(super) fn can_remove_entry(&self, row: Option<usize>) -> bool {
        self.doc.info.as_ref().is_some_and(|info| {
            row.is_some_and(|i| i < row_count(&info.data))
                && matches!(
                    info.kind,
                    KeyType::Hash | KeyType::Set | KeyType::ZSet | KeyType::Stream
                )
        })
    }

    fn row_height(&self) -> f32 {
        if self.key_pane_height() >= 380. {
            38.
        } else {
            32.
        }
    }

    fn row_buttons(&self, position: usize, index: usize, cx: &mut Context<Self>) -> gpui::Div {
        type RowAction = fn(&mut RedisView, &mut Window, &mut Context<RedisView>);
        let selected = self.doc.selected_row == Some(index);
        let access = self.doc.details.entry(Some(index));
        let button = |id: &'static str, icon, label, run: RowAction| {
            icon_button((id, index), icon, label)
                .tab_stop(selected)
                .debug_selector(move || format!("{id}-{index}"))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    if this.available(cx) && this.source_row(position) == Some(index) {
                        this.select_entry(position, window, cx);
                        run(this, window, cx);
                    }
                }))
        };
        div()
            .absolute()
            .top(px((self.row_height() - ui::metrics::CONTROL) / 2.))
            .right(px(5.))
            .flex()
            .items_center()
            .pl(px(4.))
            .bg(rgb(if selected {
                ui::colors().selected
            } else {
                ui::colors().hover
            }))
            .when(!selected, |d| {
                d.invisible().group_hover("redis-entry", |s| s.visible())
            })
            .when(access.copyable, |d| {
                d.child(button(
                    "redis-row-copy",
                    Icon::Copy,
                    i18n_key::REDIS_COPY_VALUE,
                    |this, _, cx| this.copy_value(cx),
                ))
            })
            .when(access.editable, |d| {
                d.child(button(
                    "redis-row-edit",
                    Icon::Edit,
                    i18n_key::REDIS_EDIT_ENTRY,
                    |this, window, cx| this.edit_value(false, window, cx),
                ))
            })
            .when(self.can_remove_entry(Some(index)), |d| {
                d.child(
                    button(
                        "redis-row-more",
                        Icon::More,
                        i18n_key::REDIS_ENTRY_ACTIONS,
                        |this, window, cx| this.toggle_menu(RedisMenu::Entry, window, cx),
                    )
                    .when(selected, |more| {
                        more.relative()
                            .child(self.menu_anchor(RedisMenu::Entry, cx))
                    }),
                )
            })
    }

    fn render_value_row(&self, position: usize, cx: &mut Context<Self>) -> AnyElement {
        let (Some(info), Some(index)) = (&self.doc.info, self.source_row(position)) else {
            return div().into_any_element();
        };
        let Some((first, second)) = row_values(&info.data, self.doc.detail_page.offset, index)
        else {
            return div().into_any_element();
        };
        let selected = self.doc.selected_row == Some(index);
        let query = self
            .doc
            .entry_filter
            .as_ref()
            .map_or("", |filter| &filter.query);
        let row = cells(&info.kind, first, second, Some(query))
            .id(("redis-value-row", index))
            .debug_selector(move || format!("redis-item-{index}"))
            .px(px(self.detail_inset()))
            .h(px(self.row_height()))
            .font_family(ui::MONOSPACE_FONT)
            .text_size(px(13.))
            .when(selected, |d| d.bg(rgb(ui::colors().selected)));
        if self.doc.editor.is_some() {
            return row.into_any_element();
        }
        row.relative()
            .group("redis-entry")
            .when(self.enabled(), |d| {
                d.child(self.row_buttons(position, index, cx))
            })
            .when(
                selected || (position == 0 && self.doc.selected_row.is_none()),
                |d| d.tab_index(0),
            )
            .focus(|s| s.bg(rgb(ui::colors().selected)))
            .when(!selected, |d| d.hover(|s| s.bg(rgb(ui::colors().hover))))
            .cursor_pointer()
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    if this.available(cx) {
                        this.select_entry(position, window, cx);
                        if event.click_count() == 2 && this.entry_editable() {
                            this.edit_value(false, window, cx);
                        }
                    }
                }),
            )
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if matches!(
                    event.keystroke.key.as_str(),
                    "up" | "down" | "home" | "end" | "enter" | "f2" | "delete"
                ) {
                    this.select_entry(position, window, cx);
                    this.key_down(event, window, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    if this.available(cx) {
                        this.select_entry(position, window, cx);
                        this.open_context_menu(RedisMenu::Entry, event.position, window, cx);
                    }
                    cx.stop_propagation();
                }),
            )
            .into_any_element()
    }
}

fn cells(kind: &KeyType, first: String, second: Option<String>, query: Option<&str>) -> gpui::Div {
    let header = query.is_none();
    let cell = |text: String| {
        let text = match query {
            Some(q) if !q.is_empty() => ui::speed_search::highlighted(text, q),
            _ => gpui::StyledText::new(text),
        };
        div().min_w_0().truncate().child(text)
    };
    let first = cell(first);
    let row = div()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap_3()
        .border_b_1()
        .border_color(rgb(ui::colors().surface));
    let Some(second) = second else {
        return row.child(first.flex_1());
    };
    let second = cell(second).debug_selector(move || {
        if header {
            "redis-column-value".into()
        } else {
            "redis-cell-value".into()
        }
    });
    match kind {
        KeyType::List => row
            .child(
                first
                    .w(px(68.))
                    .flex_shrink_0()
                    .text_color(rgb(ui::colors().muted)),
            )
            .child(second.flex_1()),
        KeyType::Hash => row
            .child(
                first
                    .w(relative(0.30))
                    .flex_shrink_0()
                    .when(!header, |d| d.text_color(rgb(ui::colors().blue))),
            )
            .child(second.flex_1()),
        KeyType::Stream | KeyType::ZSet => row
            .child(first.flex_1())
            .child(second.w(relative(0.3)).flex_shrink_0().text_right()),
        _ => row.child(first.flex_1()),
    }
}

fn row_values(data: &KeyData, offset: u64, index: usize) -> Option<(String, Option<String>)> {
    match data {
        KeyData::List(rows) => Some((
            offset.checked_add(index as u64)?.to_string(),
            Some(value::label(rows.get(index)?)),
        )),
        KeyData::Set(rows) => Some((value::label(rows.get(index)?), None)),
        KeyData::Hash(rows) | KeyData::ZSet(rows) => {
            let (field, value) = rows.get(index)?;
            Some((value::label(field), Some(value::label(value))))
        }
        KeyData::Stream(rows) => {
            let entry = rows.get(index)?;
            Some((
                value::label(&entry.id),
                Some(rustterm::trf!(
                    i18n_key::REDIS_FIELD_COUNT,
                    count = entry.fields.len()
                )),
            ))
        }
        _ => None,
    }
}

pub(super) fn row_count(data: &KeyData) -> usize {
    match data {
        KeyData::Hash(rows) | KeyData::ZSet(rows) => rows.len(),
        KeyData::List(rows) | KeyData::Set(rows) => rows.len(),
        KeyData::Stream(rows) => rows.len(),
        _ => 0,
    }
}

fn selected_preview(data: &KeyData, row: usize) -> String {
    match data {
        KeyData::Hash(rows) => rows.get(row).map(|(_, value)| value::preview(value)),
        KeyData::List(rows) | KeyData::Set(rows) => {
            rows.get(row).map(|value| value::preview(value))
        }
        KeyData::ZSet(rows) => rows
            .get(row)
            .map(|(member, score)| format!("{}\n{}", value::preview(member), value::label(score))),
        KeyData::Stream(rows) => rows.get(row).map(|entry| {
            entry
                .fields
                .iter()
                .take(100)
                .map(|(field, value)| format!("{}: {}", value::label(field), value::label(value)))
                .collect::<Vec<_>>()
                .join("\n")
        }),
        _ => None,
    }
    .unwrap_or_default()
}

fn column_labels(kind: &KeyType) -> (&'static str, Option<&'static str>) {
    match kind {
        KeyType::Hash => (i18n_key::REDIS_FIELD, Some(i18n_key::CONNECTIONS_VALUE)),
        KeyType::List => (i18n_key::REDIS_INDEX, Some(i18n_key::CONNECTIONS_VALUE)),
        KeyType::Set => (i18n_key::REDIS_MEMBER, None),
        KeyType::ZSet => (i18n_key::REDIS_MEMBER, Some(i18n_key::REDIS_SCORE)),
        KeyType::Stream => (i18n_key::REDIS_ENTRY_ID, Some(i18n_key::REDIS_FIELDS)),
        _ => (i18n_key::CONNECTIONS_VALUE, None),
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::redis_pane;
    use super::*;

    fn open_hash(
        app: &mut gpui::TestAppContext,
    ) -> (Entity<RedisView>, &mut gpui::VisualTestContext) {
        let (view, cx) = redis_pane(app);
        cx.update(|window, _| window.activate_window());
        cx.simulate_resize(gpui::size(px(990.), px(520.)));
        view.update_in(cx, |view, _, cx| {
            view.state = ConnectionState::Connected;
            view.set_layout_size((990., 520.), cx);
            view.update_detail(
                b"job".to_vec(),
                KeyInfo {
                    kind: KeyType::Hash,
                    ttl_ms: 90_000,
                    length: 2,
                    data: KeyData::Hash(vec![
                        (b"title".to_vec(), b"demo".to_vec()),
                        (b"state".to_vec(), b"pending".to_vec()),
                    ]),
                    next: None,
                },
                PageRequest::default(),
                vec![],
            );
            cx.notify();
        });
        cx.run_until_parked();
        (view, cx)
    }

    #[gpui::test]
    fn saving_ttl_without_changing_it_must_not_extend_the_expiration(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = open_hash(app);
        let (client, _server) = super::super::tests::delayed_redis();
        view.update_in(cx, |view, window, cx| {
            view.client = Some(client);
            view.edit_ttl(window, cx);
            view.save_editor(cx);
            assert!(view.busy.is_none(), "unchanged TTL must not issue PEXPIRE");
            assert!(view.doc.editor.is_some());
            view.doc.ttl_read_at = std::time::Instant::now()
                .checked_sub(Duration::from_secs(91))
                .unwrap();
            view.doc
                .editor
                .as_ref()
                .unwrap()
                .value
                .update(cx, |input, cx| input.set_value("120", cx));
            view.save_editor(cx);
            assert!(
                view.review_required(),
                "an elapsed key needs another inspection"
            );
            assert!(
                view.busy.is_none(),
                "the old draft must not change a recreated key"
            );
            view.disconnect(cx);
        });
    }

    #[gpui::test]
    fn hash_title_copies_the_full_key_and_actions_fit_narrow_splits(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = open_hash(app);
        let key = "tenant:accounts:profile:10482";
        view.update_in(cx, |view, _, cx| {
            view.doc.selected_key = Some(key.as_bytes().to_vec());
            view.cache_preview();
            cx.notify();
        });
        cx.run_until_parked();
        let copy = cx
            .debug_bounds("redis-copy-key-name")
            .expect("copy beside key title");
        cx.simulate_click(copy.center(), Default::default());
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some(key.into())
        );
        let filter = cx.debug_bounds("redis-filter-page").unwrap();
        assert!(
            filter.size.width >= px(120.),
            "wide pane exposes a search field"
        );
        for width in [526., 360., 335.] {
            cx.simulate_resize(gpui::size(px(width), px(460.)));
            view.update_in(cx, |view, _, cx| {
                view.workspace.show_content();
                view.set_layout_size((width, 460.), cx);
            });
            cx.run_until_parked();
            let ttl = cx.debug_bounds("redis-detail-ttl").unwrap();
            let filter = cx.debug_bounds("redis-filter-page").unwrap();
            let add = cx.debug_bounds("redis-add-entry").unwrap();
            let copy = cx.debug_bounds("redis-copy-key-name").unwrap();
            assert!(ttl.right() <= filter.left());
            assert!(filter.right() <= add.left() && add.right() <= px(width));
            assert!(copy.bottom() <= ttl.top());
            assert!(add.bottom() <= cx.debug_bounds("redis-item-0").unwrap().top());
        }
    }

    #[gpui::test]
    fn metadata_changes_in_the_key_header_keep_the_table(app: &mut gpui::TestAppContext) {
        let (view, cx) = open_hash(app);
        for (trigger, initial) in [("redis-detail-ttl", "90"), ("redis-key-title", "job")] {
            let position = cx.debug_bounds(trigger).expect(trigger).center();
            if trigger == "redis-key-title" {
                cx.simulate_event(gpui::MouseDownEvent {
                    position,
                    modifiers: Default::default(),
                    button: MouseButton::Left,
                    click_count: 2,
                    first_mouse: false,
                });
                cx.simulate_mouse_up(position, MouseButton::Left, Default::default());
            } else {
                cx.simulate_click(position, Default::default());
            }
            cx.run_until_parked();
            let edit = cx
                .debug_bounds("redis-meta-input")
                .expect("metadata in header");
            let save = cx.debug_bounds("redis-save-edit").unwrap();
            let cancel = cx.debug_bounds("redis-cancel-edit").unwrap();
            assert!(save.top() < edit.bottom() && save.left() >= edit.right());
            assert!(edit.bottom() <= cx.debug_bounds("redis-item-0").unwrap().top());
            view.read_with(cx, |view, cx| {
                let editor = view.doc.editor.as_ref().unwrap();
                let input = if matches!(editor.action, EditAction::Rename) {
                    &editor.name
                } else {
                    &editor.value
                };
                assert_eq!(input.read(cx).selected_text(), Some(initial));
            });
            cx.simulate_input("42");
            cx.simulate_click(cancel.center(), Default::default());
            view.read_with(cx, |view, _| {
                assert!(!view.has_unsaved_changes());
                assert_eq!(view.doc.info.as_ref().unwrap().ttl_ms, 90_000);
                assert_eq!(view.doc.selected_key.as_deref(), Some(b"job".as_slice()));
            });
        }
    }

    #[gpui::test]
    fn field_search_keeps_add_reachable_and_medium_panes_keep_expiry(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = open_hash(app);
        let search = cx.debug_bounds("redis-filter-page").unwrap();
        cx.simulate_click(search.center(), Default::default());
        cx.simulate_input("title");
        for width in [520., 440., 360.] {
            cx.simulate_resize(gpui::size(px(width), px(460.)));
            view.update_in(cx, |view, _, cx| {
                view.workspace.show_content();
                view.set_layout_size((width, 460.), cx);
            });
            cx.run_until_parked();
            let close = cx.debug_bounds("redis-close-page-filter").unwrap();
            let add = cx
                .debug_bounds("redis-add-entry")
                .expect("creating a field remains available during filtering");
            assert!(close.right() <= add.left() && add.right() <= px(width));
            if width >= 440. {
                let ttl = cx
                    .debug_bounds("redis-detail-ttl")
                    .expect("TTL remains readable beside search");
                assert!(ttl.right() + px(120.) <= close.left());
            }
        }
        let add = cx.debug_bounds("redis-add-entry").unwrap();
        cx.simulate_click(add.center(), Default::default());
        view.read_with(cx, |view, _| {
            assert!(matches!(
                view.doc.editor.as_ref().map(|editor| &editor.action),
                Some(EditAction::Hash(None))
            ))
        });
    }

    #[gpui::test]
    fn key_toolbar_keeps_the_first_field_near_its_heading(app: &mut gpui::TestAppContext) {
        let (_view, cx) = open_hash(app);
        let tabs = cx.debug_bounds("redis-workspace-tabs").unwrap();
        let row = cx.debug_bounds("redis-item-0").unwrap();
        let add = cx.debug_bounds("redis-add-entry").unwrap();
        let title = cx.debug_bounds("redis-key-title").unwrap();
        let menu = cx.debug_bounds("redis-key-menu").unwrap();
        let copy = cx.debug_bounds("redis-copy-key-name").unwrap();
        assert!(title.right() <= menu.left() && menu.right() <= copy.left());
        assert!(menu.left() - title.right() <= px(ui::metrics::GAP));
        assert!(copy.bottom() <= add.top() && add.bottom() <= row.top());
        assert!(
            row.top() - tabs.bottom() <= px(2. * 40. + ui::metrics::ROW),
            "table should start within two normal toolbars and a column header: {tabs:?}, {row:?}"
        );
    }

    #[gpui::test]
    fn entry_overflow_targets_the_hovered_row_without_mutating_it(app: &mut gpui::TestAppContext) {
        let (view, cx) = open_hash(app);
        let row = cx.debug_bounds("redis-item-1").unwrap();
        cx.simulate_mouse_move(row.center(), None, Default::default());
        cx.run_until_parked();
        let more = cx.debug_bounds("redis-row-more-1").unwrap();
        cx.simulate_click(more.center(), Default::default());
        cx.run_until_parked();
        let menu = cx.debug_bounds("redis-actions-popup").unwrap();
        let trigger = cx.debug_bounds("redis-row-more-1").unwrap();
        // The anchor canvas sits inside the button's one-pixel focus border.
        assert!((menu.top() - trigger.bottom() - px(ui::popup::GAP)).abs() <= px(1.));
        assert!((menu.right() - trigger.right()).abs() <= px(1.));
        view.read_with(cx, |view, _| {
            assert!(view.menu == Some(RedisMenu::Entry));
            assert_eq!(view.doc.selected_row, Some(1));
            assert!(view.busy.is_none() && view.doc.editor.is_none());
        });
        // Copy and edit already have buttons. The remaining action asks for confirmation.
        cx.simulate_keystrokes("home enter");
        cx.run_until_parked();
        assert!(
            cx.cx.has_pending_prompt(),
            "row overflow should only offer deletion"
        );
        cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_CANCEL));
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert!(view.busy.is_none() && !view.native_pending)
        });
        let row = cx.debug_bounds("redis-item-1").unwrap();
        cx.simulate_mouse_down(row.center(), MouseButton::Right, Default::default());
        cx.simulate_mouse_up(row.center(), MouseButton::Right, Default::default());
        cx.simulate_keystrokes("home enter");
        cx.run_until_parked();
        assert_eq!(
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some("pending")
        );
    }

    #[gpui::test]
    fn row_actions_work_without_preselecting_the_field(app: &mut gpui::TestAppContext) {
        let (view, cx) = open_hash(app);
        let row = cx.debug_bounds("redis-item-1").unwrap();
        cx.simulate_mouse_move(row.center(), None, Default::default());
        cx.run_until_parked();
        let edit = cx
            .debug_bounds("redis-row-edit-1")
            .expect("direct edit on hover");
        assert!(row.contains(&edit.center()));
        assert!(cx.debug_bounds("redis-row-copy-1").is_some());
        assert!(cx.debug_bounds("redis-row-more-1").is_some());
        assert!(cx.debug_bounds("redis-row-delete-1").is_none());
        cx.simulate_click(edit.center(), Default::default());
        view.read_with(cx, |view, cx| {
            let editor = view.doc.editor.as_ref().unwrap();
            assert!(matches!(&editor.action, EditAction::Hash(Some((field, original))) if field == b"state" && original == b"pending"));
            assert_eq!(editor.value.read(cx).value(), "pending");
        });
    }

    #[gpui::test]
    fn editing_an_entry_keeps_its_table_and_selection(app: &mut gpui::TestAppContext) {
        let (view, cx) = open_hash(app);
        cx.simulate_resize(gpui::size(px(760.), px(396.)));
        view.update_in(cx, |view, window, cx| {
            view.set_layout_size((760., 396.), cx);
            view.select_entry(1, window, cx);
            view.edit_value(false, window, cx);
        });
        cx.run_until_parked();
        let row = cx
            .debug_bounds("redis-item-1")
            .expect("edited row remains visible");
        let cancel = cx.debug_bounds("redis-cancel-edit").unwrap();
        assert!(row.bottom() <= cancel.top());
        assert!(cx.debug_bounds("redis-save-edit").unwrap().bottom() <= px(396.));
        let (width, height) = RedisView::MINIMUM_SIZE;
        cx.simulate_resize(gpui::size(px(width), px(height)));
        view.update_in(cx, |view, _, cx| view.set_layout_size((width, height), cx));
        cx.run_until_parked();
        let field = cx.debug_bounds("redis-inline-value").unwrap();
        assert!(
            field.size.height >= px(80.),
            "multiline editor clipped: {field:?}"
        );
        assert!(cx.debug_bounds("redis-item-1").unwrap().bottom() <= field.top());
        assert!(cx.debug_bounds("redis-save-edit").unwrap().bottom() <= px(height));
        view.update_in(cx, |view, _, cx| {
            view.disconnect(cx);
            view.error = Some(i18n_key::REDIS_CONNECT_TO_BROWSE_KEYS.into());
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("redis-reconnect-edit").unwrap().bottom() < px(height));
        let cancel = cx.debug_bounds("redis-cancel-edit").unwrap();
        cx.simulate_click(cancel.center(), Default::default());
        view.read_with(cx, |view, _| {
            assert!(view.doc.editor.is_none());
            assert_eq!(view.doc.selected_row, Some(1));
        });
    }

    #[gpui::test]
    fn page_filter_uses_source_rows_for_navigation_and_editing(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        cx.update(|window, _| window.activate_window());
        cx.simulate_resize(gpui::size(px(960.), px(520.)));
        view.update_in(cx, |view, _, cx| {
            view.state = ConnectionState::Connected;
            view.set_layout_size((960., 520.), cx);
            view.update_detail(
                b"queue".to_vec(),
                KeyInfo {
                    kind: KeyType::List,
                    ttl_ms: -1,
                    length: 104,
                    data: KeyData::List(
                        ["ready", "Job A", "done", "job B"]
                            .map(|s| s.as_bytes().to_vec())
                            .into(),
                    ),
                    next: None,
                },
                PageRequest {
                    offset: 100,
                    ..Default::default()
                },
                vec![PageRequest::default()],
            );
            cx.notify();
        });
        cx.run_until_parked();
        let search = cx.debug_bounds("redis-filter-page").expect("page search");
        cx.simulate_click(search.center(), Default::default());
        cx.simulate_input("jo");
        filter::FILTER_VISITS.set(0);
        cx.simulate_input("B");
        assert_eq!(filter::FILTER_VISITS.get(), 2);
        cx.simulate_input("!");
        filter::FILTER_VISITS.set(0);
        cx.simulate_input("!");
        assert_eq!(filter::FILTER_VISITS.get(), 0);
        cx.simulate_keystrokes("backspace backspace");
        view.read_with(cx, |view, _| assert_eq!(view.entry_navigation().0, 2));
        cx.run_until_parked();
        let first = cx
            .debug_bounds("redis-item-1")
            .expect("case-insensitive match");
        cx.simulate_click(first.center(), Default::default());
        cx.simulate_keystrokes("down f2");
        view.read_with(cx, |view, _| {
            assert_eq!(view.doc.selected_row, Some(3));
            let action = &view.doc.editor.as_ref().unwrap().action;
            assert!(matches!(action, EditAction::List(Some((103, value))) if value == b"job B"));
        });
        cx.simulate_keystrokes("escape");
        let close = cx
            .debug_bounds("redis-close-page-filter")
            .expect("clear page search");
        cx.simulate_click(close.center(), Default::default());
        cx.simulate_keystrokes("up");
        view.read_with(cx, |view, _| assert_eq!(view.doc.selected_row, Some(2)));
    }

    #[gpui::test]
    fn page_search_keeps_the_query_but_not_row_selection_on_the_next_page(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = redis_pane(app);
        cx.update(|window, _| window.activate_window());
        let page = |states: &[&str]| KeyInfo {
            kind: KeyType::Stream,
            ttl_ms: -1,
            length: 5,
            data: KeyData::Stream(
                states
                    .iter()
                    .enumerate()
                    .map(|(id, state)| rustterm::redis::StreamEntry {
                        id: format!("{id}-1").into_bytes(),
                        fields: vec![(b"status".to_vec(), state.as_bytes().to_vec())],
                    })
                    .collect(),
            ),
            next: None,
        };
        view.update_in(cx, |view, _, cx| {
            view.state = ConnectionState::Connected;
            view.set_layout_size((900., 540.), cx);
            view.update_detail(
                b"events".to_vec(),
                page(&["before", "queued"]),
                PageRequest::default(),
                vec![],
            );
            cx.notify();
        });
        cx.run_until_parked();
        let search = cx.debug_bounds("redis-filter-page").expect("page search");
        cx.simulate_click(search.center(), Default::default());
        cx.simulate_input("queued");
        cx.simulate_keystrokes("enter");
        view.read_with(cx, |view, _| assert_eq!(view.doc.selected_row, Some(1)));
        view.update_in(cx, |view, _, cx| {
            view.update_detail(
                b"events".to_vec(),
                page(&["after", "running", "queued"]),
                PageRequest {
                    after: Some(b"1-1".to_vec()),
                    ..Default::default()
                },
                vec![PageRequest::default()],
            );
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("redis-close-page-filter").is_some());
        view.read_with(cx, |view, cx| {
            let filter = view.doc.entry_filter.as_ref().unwrap();
            assert_eq!(filter.input.read(cx).value(), "queued");
            assert_eq!(view.entry_navigation(), (1, None));
            assert_eq!(view.doc.selected_row, None);
        });
        cx.simulate_keystrokes("down");
        view.read_with(cx, |view, _| assert_eq!(view.doc.selected_row, Some(2)));
        view.update_in(cx, |view, _, cx| {
            // A reload can shrink this page and move the only match.
            view.update_detail(
                b"events".to_vec(),
                page(&["QUEUED"]),
                view.doc.detail_page.clone(),
                vec![PageRequest::default()],
            );
            assert_eq!(view.entry_navigation(), (1, None));
            assert_eq!(view.source_row(0), Some(0));
            view.update_detail(
                b"other".to_vec(),
                page(&["ready", "idle"]),
                PageRequest::default(),
                vec![],
            );
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("redis-filter-page").is_some());
        view.read_with(cx, |view, _| {
            assert!(view.doc.entry_filter.is_none());
            assert_eq!(view.entry_navigation(), (2, None));
        });
    }

    #[gpui::test]
    fn opening_an_entry_preview_keeps_the_clicked_row_visible(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(gpui::size(px(760.), px(396.)));
        view.update_in(cx, |view, _, cx| {
            view.state = ConnectionState::Connected;
            view.set_layout_size((760., 396.), cx);
            view.update_detail(
                b"items".to_vec(),
                KeyInfo {
                    kind: KeyType::List,
                    ttl_ms: -1,
                    length: 50,
                    next: None,
                    data: KeyData::List(vec![b"one\ntwo\nthree\nfour".to_vec(); 50]),
                },
                PageRequest {
                    offset: 100,
                    ..Default::default()
                },
                vec![],
            );
            cx.notify();
        });
        cx.run_until_parked();
        // Open the last fully visible row, independent of the toolbar or font metrics.
        let first = cx.debug_bounds("redis-item-0").unwrap();
        let list = view.read_with(cx, |view, _| {
            view.doc.row_scroll.0.borrow().base_handle.bounds()
        });
        let rows = (f32::from(list.size.height) / f32::from(first.size.height)).floor() as usize;
        assert!(rows >= 2);
        let index = rows - 1;
        let target = first.center() + gpui::point(px(0.), first.size.height * index as f32);
        cx.simulate_click(target, Default::default());
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.doc.selected_row, Some(index));
            let scroll = &view.doc.row_scroll.0.borrow().base_handle;
            assert!(scroll.offset().y < px(0.));
            let center = target.y + scroll.offset().y;
            assert!(center - first.size.height / 2. >= scroll.bounds().top());
            assert!(center + first.size.height / 2. <= scroll.bounds().bottom());
        });
    }

    #[test]
    fn list_rows_keep_absolute_indexes_and_set_rows_have_only_a_member() {
        let list = KeyData::List(vec![b"first".to_vec(), b"second".to_vec()]);
        assert_eq!(
            row_values(&list, 200, 1),
            Some(("201".into(), Some("second".into())))
        );
        assert_eq!(
            row_values(&KeyData::Set(vec![b"item".to_vec()]), 0, 0),
            Some(("item".into(), None))
        );
    }
}
