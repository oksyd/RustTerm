mod scan;
mod tree;

pub(super) use scan::Scan;

use super::*;
use crate::app::ui::{
    ButtonStyle, Icon, icon, icon_button, icon_button_with_reason, text_button_with_reason,
};
use gpui::{AnyElement, MouseButton, div, prelude::*, px, rgb, uniform_list};

fn key_index(keys: &[Vec<u8>], key: &[u8]) -> Option<usize> {
    keys.binary_search_by(|item| item.as_slice().cmp(key)).ok()
}

pub(super) fn adjacent_index(key: &str, count: usize, current: Option<usize>) -> Option<usize> {
    let last = count.checked_sub(1)?;
    match key {
        "up" => Some(current.unwrap_or(0).saturating_sub(1).min(last)),
        "down" => Some(current.map_or(0, |index| index.saturating_add(1).min(last))),
        "home" => Some(0),
        "end" => Some(last),
        _ => None,
    }
}

fn key_parts(key: &[u8]) -> (String, String) {
    let Some((namespace, leaf)) = std::str::from_utf8(key)
        .ok()
        .and_then(|text| text.rsplit_once(':'))
        .filter(|(namespace, leaf)| !namespace.is_empty() && !leaf.is_empty())
    else {
        return (String::new(), value::label(key));
    };
    let mut prefix = value::label(namespace.as_bytes());
    prefix.push(':');
    (prefix, value::label(leaf.as_bytes()))
}

pub(super) fn key_name(id: impl Into<gpui::ElementId>, key: &[u8]) -> AnyElement {
    key_suffix(id, key, 0)
}

fn key_suffix(id: impl Into<gpui::ElementId>, key: &[u8], start: usize) -> AnyElement {
    let (prefix, leaf) = key_parts(&key[start..]);
    let hint = if start == 0 {
        format!("{prefix}{leaf}")
    } else {
        value::label(key)
    };
    div()
        .id(id)
        .flex()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .tooltip(ui::hint(hint))
        .when(!prefix.is_empty(), |row| {
            row.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(ui::colors().muted))
                    .child(prefix),
            )
        })
        .child(div().flex_shrink_0().max_w_full().truncate().child(leaf))
        .into_any_element()
}

impl RedisView {
    pub(super) fn reveal_key(&mut self, key: &[u8]) {
        self.scan.reveal(key);
    }

    pub(in crate::app) fn refresh_keys(&mut self, cx: &mut Context<Self>) {
        self.scan(self.scan.pattern.clone(), ScanIntent::Refresh, cx);
    }

    fn load_more(&mut self, cx: &mut Context<Self>) {
        self.scan(self.scan.pattern.clone(), ScanIntent::Append, cx);
    }

    pub(super) fn scan(&mut self, pattern: Vec<u8>, intent: ScanIntent, cx: &mut Context<Self>) {
        if !self.can_browse() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let (database, cursor, kind) = match intent {
            ScanIntent::Database(database) => (database, 0, self.scan.kind),
            ScanIntent::Append if self.scan.next() == 0 => return,
            ScanIntent::Append => (self.database, self.scan.next(), self.scan.kind),
            ScanIntent::Refresh => (self.database, 0, self.scan.kind),
            ScanIntent::Filter(kind) => (self.database, 0, kind),
        };
        self.start(
            i18n_key::REDIS_SCANNING_KEYS,
            async move {
                let page = client
                    .scan_with_type(database, cursor, &pattern, kind)
                    .await;
                Ok(Completion::Scan {
                    page,
                    pattern,
                    intent,
                })
            },
            cx,
        );
    }

    pub(super) fn finish_scan(
        &mut self,
        page: Result<KeyPage, RedisError>,
        pattern: Vec<u8>,
        intent: ScanIntent,
        cx: &mut Context<Self>,
    ) {
        let page = match page {
            Ok(page) => page,
            Err(error) => {
                let rejected = error == RedisError::Server;
                self.fail(error, cx);
                match intent {
                    ScanIntent::Database(database) if rejected => {
                        self.error = Some(ViewError::DatabaseRejected(database));
                    }
                    ScanIntent::Filter(Some(_)) if rejected => {
                        self.error = Some(i18n_key::REDIS_SCAN_TYPE_REJECTED.into());
                    }
                    _ => {}
                }
                return;
            }
        };
        if matches!(intent, ScanIntent::Append) {
            self.scan.append(page);
            return;
        }
        if let ScanIntent::Filter(kind) = intent {
            self.scan.kind = kind;
        }
        self.scan.pattern = pattern;
        self.scan.replace(page);
        if let ScanIntent::Database(database) = intent {
            self.commit_database(database, cx);
        }
    }

    fn current_key_index(&self) -> Option<usize> {
        let key = self.doc.selected_key.as_deref()?;
        key_index(self.scan.keys(), key)
    }

    fn focused_key_row(&self) -> Option<usize> {
        self.scan
            .tree
            .focused_group
            .or_else(|| self.scan.tree.locate(self.current_key_index()?))
    }

    pub(super) fn key_group_focused(&self) -> bool {
        self.scan.tree.focused_group.is_some()
    }

    pub(super) fn key_row_active(&self) -> bool {
        self.pending_key().is_none()
            && self
                .focused_key_row()
                .and_then(|index| self.scan.tree.rows.get(index))
                .is_some_and(|row| row.namespace.is_none())
    }

    fn key_layout_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let (glyph, label) = if self.scan.tree.flat {
            (Icon::Folder, i18n_key::REDIS_GROUP_KEYS)
        } else {
            (Icon::Table, i18n_key::REDIS_SHOW_FLAT_KEYS)
        };
        icon_button("redis-key-layout", glyph, label)
            .debug_selector(|| "redis-key-layout".into())
            .on_click(cx.listener(|this, _, window, cx| {
                this.scan.switch_layout();
                this.doc.navigation = Navigation::Keys;
                this.focus.focus(window, cx);
                if let Some(index) = this.focused_key_row() {
                    this.scan
                        .scroll
                        .scroll_to_item(index, ScrollStrategy::Center);
                }
                cx.notify();
            }))
            .into_any_element()
    }

    pub(super) fn move_key_selection(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.layout() == Layout::Detail {
            if let Some(index) =
                adjacent_index(key, self.scan.keys().len(), self.current_key_index())
            {
                let key = self.scan.keys()[index].clone();
                self.scan.reveal(&key);
                self.open_key(key, false, window, cx);
            }
            return;
        }
        if let Some(movement) =
            self.scan
                .tree
                .movement(self.scan.keys(), key, self.focused_key_row())
        {
            self.scan
                .scroll
                .scroll_to_item(movement.index(), ScrollStrategy::Center);
            self.activate_key_row(movement, false, window, cx);
        }
    }

    fn activate_key_row(
        &mut self,
        movement: tree::Movement,
        pinned: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = movement.index();
        let Some(row) = self.scan.tree.rows.get(index) else {
            return;
        };
        if row.namespace.is_none() {
            if self.can_select_key() {
                let key = self.scan.keys()[row.first].clone();
                self.scan.tree.focused_group = None;
                self.open_key(key, pinned, window, cx);
            }
            return;
        }
        if matches!(movement, tree::Movement::Toggle(_)) {
            self.scan.toggle(index);
        } else {
            self.scan.tree.focused_group = Some(index);
        }
        if self.compact() {
            self.workspace.set_browser(true);
        }
        self.doc.navigation = Navigation::Keys;
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn browser_header(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let blocked = self.request_blocker();
        let tool = self.workspace.selected() != operations::Section::Keys;
        let back = self.compact() && (self.doc.open() || tool);
        let width = if self.compact() {
            // The compact header also hosts the pane and back buttons.
            let controls = if self.pane_close_visible { 88. } else { 40. };
            self.workspace.size.0 - controls - if back { 30. } else { 0. }
        } else {
            self.browser_width()
        };
        let wide = width >= 285. || (width >= 255. && self.database < 1000);
        div()
            .h(px(dock::HEADER))
            .w(px(self.browser_width()))
            .when(self.compact(), |row| row.flex_1())
            .min_w_0()
            .px(px(if width >= 222. { 10. } else { 6. }))
            .bg(rgb(ui::colors().surface))
            .border_b_1()
            .border_color(rgb(ui::colors().border))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(2.))
            .when(width >= 245., |row| {
                row.child(
                    icon(Icon::Database)
                        .size(px(16.))
                        .text_color(rgb(ui::colors().accent)),
                )
            })
            .child(self.render_database(window, cx))
            .child(div().flex_1())
            .child(self.key_layout_button(cx))
            .child(
                icon_button_with_reason(
                    "redis-refresh-keys",
                    Icon::Refresh,
                    i18n_key::REDIS_REFRESH_KEYS,
                    blocked,
                )
                .on_click(cx.listener(|this, _, _, cx| this.refresh_keys(cx))),
            )
            .child(
                icon_button_with_reason(
                    "redis-create",
                    Icon::Plus,
                    i18n_key::REDIS_CREATE_KEY,
                    blocked,
                )
                .when(wide, |button| {
                    button
                        .w_auto()
                        .gap(px(4.))
                        .px(px(7.))
                        .bg(rgb(ui::colors().selected))
                        .text_color(rgb(ui::colors().accent))
                        .text_size(px(12.))
                        .child(tr(i18n_key::REDIS_CREATE_KEY))
                })
                .on_click(cx.listener(|this, _, window, cx| this.create_key(window, cx))),
            )
            .when(back, |row| {
                row.child(
                    icon_button(
                        "redis-hide-keys",
                        Icon::ChevronRight,
                        if tool {
                            self.workspace.selected().label()
                        } else {
                            i18n_key::REDIS_SHOW_VALUE
                        },
                    )
                    .debug_selector(|| "redis-hide-keys".into())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.workspace.show_content();
                        if this.tool_visible() {
                            this.focus_tool(window, cx);
                        } else {
                            this.focus.focus(window, cx);
                        }
                        cx.notify();
                    })),
                )
            })
    }

    pub(super) fn render_browser(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        div()
            .w_full()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(ui::colors().surface))
            .child(self.render_filter(window, cx))
            .child(self.render_key_list(cx))
            .when(!self.scan.keys().is_empty(), |d| {
                d.child(self.scan_footer(cx))
            })
            .into_any_element()
    }

    pub(super) fn empty_scan(&self, cx: &mut Context<Self>) -> AnyElement {
        let state = |icon, message| {
            ui::empty_state(icon, tr(message))
                .flex_1()
                .min_h_0()
                .when(self.workspace.size.1 < ui::PANE_HEADER_HEIGHT + 240., |d| {
                    d.p(px(6.)).gap(px(4.))
                })
        };
        if self.state != ConnectionState::Connected {
            let label = if self.is_running() {
                i18n_key::COMMON_CONNECTING_PROGRESS
            } else {
                i18n_key::REDIS_CONNECT_TO_BROWSE_KEYS
            };
            return state(Icon::Database, label).into_any_element();
        }
        if let Some(busy) = self.busy {
            return state(Icon::Search, busy).into_any_element();
        }
        let prompt = |id: &'static str,
                      message,
                      label,
                      run: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            state(Icon::Database, message)
                .child(
                    text_button_with_reason(
                        id,
                        label,
                        ButtonStyle::Neutral,
                        self.request_blocker(),
                    )
                    .debug_selector(move || id.into())
                    .on_click(cx.listener(move |this, _, window, cx| run(this, window, cx))),
                )
                .into_any_element()
        };
        if !self.scan.started() {
            prompt(
                "redis-empty-retry",
                i18n_key::REDIS_NO_RESULTS,
                i18n_key::REDIS_REFRESH_KEYS,
                |this, _, cx| this.refresh_keys(cx),
            )
        } else if self.scan.next() != 0 {
            prompt(
                "redis-empty-continue",
                i18n_key::REDIS_NO_KEYS_IN_THIS_BATCH,
                i18n_key::REDIS_LOAD_MORE,
                |this, _, cx| this.load_more(cx),
            )
        } else if self.scan.pattern != b"*" || self.scan.kind.is_some() {
            prompt(
                "redis-empty-clear",
                i18n_key::REDIS_NO_MATCHING_KEYS,
                i18n_key::REDIS_CLEAR_FILTER,
                Self::clear_pattern,
            )
        } else {
            prompt(
                "redis-empty-create",
                i18n_key::REDIS_DATABASE_EMPTY,
                i18n_key::REDIS_CREATE_KEY,
                Self::create_key,
            )
        }
    }

    fn render_key_list(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.scan.keys().is_empty() {
            return self.empty_scan(cx);
        }
        let list = uniform_list(
            "redis-keys",
            self.scan.tree.rows.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                let focused = this.focused_key_row();
                range
                    .map(|index| this.render_key(index, focused, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .map(ui::preserve_scroll_axes)
        .track_scroll(&self.scan.scroll)
        .w_full()
        .min_w_0()
        .flex_1()
        .min_h_0();
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .pr(px(ui::SCROLLBAR_WIDTH))
            .child(list)
            .child(ui::scrollbars(
                "redis-key-bars",
                None,
                Some(self.scan.scroll.0.borrow().base_handle.clone()),
            ))
            .into_any_element()
    }

    fn scan_footer(&self, cx: &mut Context<Self>) -> gpui::Div {
        let loaded = rustterm::trf!(
            i18n_key::REDIS_LOADED_KEY_COUNT,
            count = self.scan.keys().len()
        );
        let footer = div()
            .min_h(px(40.))
            .pl(px(14.))
            .pr(px(6.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(6.))
            .text_color(rgb(ui::colors().muted))
            .text_size(px(12.))
            .border_t_1()
            .border_color(rgb(ui::colors().border));
        if self.scan.limited() {
            return footer
                .py(px(4.))
                .whitespace_normal()
                .child(tr(i18n_key::REDIS_KEY_BROWSER_LIMIT));
        }
        footer
            .child(
                div()
                    .id("redis-loaded-keys")
                    .debug_selector(|| "redis-loaded-keys".into())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .tooltip(ui::hint(loaded.clone()))
                    .child(loaded),
            )
            .when(self.scan.next() != 0, |d| {
                d.child(
                    text_button_with_reason(
                        "redis-load-more",
                        i18n_key::REDIS_LOAD_MORE,
                        ButtonStyle::Neutral,
                        self.request_blocker(),
                    )
                    .debug_selector(|| "redis-load-more".into())
                    .text_size(px(12.))
                    .text_color(rgb(ui::colors().accent))
                    .flex_shrink_0()
                    .on_click(cx.listener(|this, _, _, cx| this.load_more(cx))),
                )
            })
    }

    fn render_key(
        &self,
        index: usize,
        focused: Option<usize>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(&row) = self.scan.tree.rows.get(index) else {
            return div().into_any_element();
        };
        let key = &self.scan.keys()[row.first];
        let selected = focused == Some(index);
        let offset = f32::from(row.depth)
            * if self.browser_width() >= 260. {
                20.
            } else {
                13.
            };
        let element = div()
            .id(("redis-key-row", index))
            .when(index == focused.unwrap_or(0), |d| d.tab_index(0))
            .focus(|style| {
                style
                    .bg(rgb(ui::colors().selected))
                    .text_color(rgb(ui::colors().text))
            })
            .h(px(ui::metrics::ROW))
            .w_full()
            .min_w_0()
            .pl(px(12. + offset))
            .pr(px(10.))
            .flex()
            .items_center()
            .gap(px(6.))
            .font_family(ui::MONOSPACE_FONT)
            .text_size(px(13.))
            .cursor_pointer()
            .border_l_2()
            .border_color(rgb(if selected {
                ui::colors().accent
            } else {
                ui::colors().surface
            }))
            .when(selected, |d| d.bg(rgb(ui::colors().selected)))
            .when(!selected, |d| {
                d.hover(|style| style.bg(rgb(ui::colors().hover)))
            })
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if matches!(
                    event.keystroke.key.as_str(),
                    "up" | "down" | "home" | "end" | "left" | "right" | "enter" | "f2" | "delete"
                ) {
                    this.doc.navigation = Navigation::Keys;
                    this.focus.focus(window, cx);
                    this.key_down(event, window, cx);
                }
            }));
        if let Some(group) = row.namespace {
            let arrow = if group.collapsed {
                Icon::ChevronRight
            } else {
                Icon::ChevronDown
            };
            return element
                .debug_selector(move || format!("redis-namespace-{index}"))
                .tooltip(ui::hint(value::label(&key[..group.end])))
                .child(
                    icon(arrow)
                        .size(px(12.))
                        .text_color(rgb(ui::colors().muted)),
                )
                .child(icon(Icon::Folder).text_color(rgb(if group.collapsed {
                    ui::colors().muted
                } else {
                    ui::colors().accent
                })))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(value::label(&key[row.start..group.end - 1])),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(11.))
                        .text_color(rgb(ui::colors().muted))
                        .child(group.count.to_string()),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.activate_key_row(tree::Movement::Toggle(index), false, window, cx);
                }))
                .into_any_element();
        }
        element
            .debug_selector(move || format!("redis-key-{}", row.first))
            .when(!self.scan.tree.flat, |d| {
                d.child(div().w(px(14.)).flex_shrink_0())
            })
            .child(key_suffix(("redis-key-name", row.first), key, row.start))
            .when_some(self.scan.key_type(key), |row_element, kind| {
                row_element.child(
                    div()
                        .debug_selector(move || format!("redis-key-type-{}", row.first))
                        .max_w(px(68.))
                        .truncate()
                        .flex_shrink_0()
                        .text_size(px(11.))
                        .text_color(rgb(detail::kind_color(&kind)))
                        .child(detail::kind_label(&kind)),
                )
            })
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    let modifiers = event.modifiers();
                    let pinned =
                        modifiers.control || modifiers.platform || event.click_count() == 2;
                    this.activate_key_row(tree::Movement::Focus(index), pinned, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if this.request_blocker().is_some() {
                        return;
                    }
                    this.activate_key_row(tree::Movement::Focus(index), false, window, cx);
                    // A rejected inspect must never enable actions on the previous key.
                    if this.current_key_index() == Some(row.first)
                        && (this.pending_key().is_some() || this.doc.info.is_some())
                    {
                        this.open_context_menu(RedisMenu::Key, event.position, window, cx);
                    }
                }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::redis_pane;
    use super::*;
    use rustterm::config::RedisTopology;

    fn loaded_string(key: &[u8]) -> Completion {
        Completion::Inspect {
            key: key.to_vec(),
            info: Ok(KeyInfo {
                kind: KeyType::String,
                data: KeyData::String(vec![]),
                ttl_ms: -1,
                length: 0,
                next: None,
            }),
            page: PageRequest::default(),
            history: vec![],
        }
    }

    #[gpui::test]
    fn browser_lookup_keeps_input_flexible_and_type_at_the_right(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        for (width, minimum) in [(1188., 140.), (760., 60.), (320., 130.)] {
            cx.simulate_resize(gpui::size(px(width), px(804.)));
            view.update_in(cx, |view, _, cx| {
                view.set_layout_size((width, 804.), cx);
                view.state = ConnectionState::Connected;
                view.restore_filter(if width == 1188. { "" } else { "order:*" }, cx);
                cx.notify();
            });
            cx.run_until_parked();
            let row = cx.debug_bounds("redis-filter-box").expect("key filter");
            let input = cx.debug_bounds("redis-lookup-field").expect("input");
            let exact = cx.debug_bounds("redis-lookup-mode").expect("exact lookup");
            let picker = cx.debug_bounds("redis-key-type-picker").expect("type menu");
            assert!(
                input.size.width >= px(minimum)
                    && input.right() <= exact.left()
                    && exact.right() <= picker.left()
                    && (row.right() - picker.right()).abs() <= px(5.),
                "width={width}, row={row:?}, input={input:?}, exact={exact:?}, picker={picker:?}"
            );
        }
    }

    #[gpui::test]
    fn the_browser_keeps_known_types_on_their_keys_across_preview_and_append(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(gpui::size(px(880.), px(520.)));
        view.update_in(cx, |view, _, cx| {
            view.set_layout_size((880., 520.), cx);
            view.state = ConnectionState::Connected;
            view.scan.replace(KeyPage {
                keys: vec![b"user:2".to_vec(), b"user:3".to_vec()],
                next_cursor: 1,
            });
            view.complete(loaded_string(b"user:2"), cx);
            view.complete(loaded_string(b"user:3"), cx);
            view.finish_scan(
                Ok(KeyPage {
                    keys: vec![b"user:1".to_vec()],
                    next_cursor: 0,
                }),
                b"*".to_vec(),
                ScanIntent::Append,
                cx,
            );
            cx.notify();
        });
        cx.run_until_parked();
        let label = cx.debug_bounds("redis-key-type-1").expect("cached type");
        let leaf = cx.debug_bounds("redis-key-1").unwrap();
        assert!(label.right() <= leaf.right() && label.left() > leaf.center().x);
        assert!(cx.debug_bounds("redis-key-type-2").is_some());
        assert!(cx.debug_bounds("redis-key-type-0").is_none());
    }

    #[gpui::test]
    fn reopening_type_picker_keeps_active_type_selected_until_reset(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(gpui::size(px(880.), px(520.)));
        view.update_in(cx, |view, _, cx| {
            view.set_layout_size((880., 520.), cx);
            view.state = ConnectionState::Connected;
            view.finish_scan(
                Ok(KeyPage {
                    keys: vec![b"order:1".to_vec()],
                    next_cursor: 56,
                }),
                b"*".to_vec(),
                ScanIntent::Filter(Some(KeyType::Hash)),
                cx,
            );
            cx.notify();
        });
        cx.run_until_parked();
        let choose = cx.debug_bounds("redis-key-type-picker").unwrap();
        cx.simulate_click(choose.center(), Default::default());
        view.read_with(cx, |view, _| {
            assert_eq!(
                view.type_options().nth(view.menu_index),
                Some(Some(KeyType::Hash))
            );
        });
        cx.simulate_keystrokes("enter");
        view.read_with(cx, |view, _| {
            assert_eq!(view.scan.kind, Some(KeyType::Hash));
            assert_eq!(view.scan.next(), 56);
        });
        cx.simulate_click(choose.center(), Default::default());
        cx.simulate_keystrokes("home");
        view.read_with(cx, |view, _| assert_eq!(view.menu_index, 0));
    }

    #[gpui::test]
    fn choosing_hash_from_the_browser_scans_the_pattern_on_the_server(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = redis_pane(app);
        let (client, mut server) = super::super::tests::delayed_redis();
        cx.simulate_resize(gpui::size(px(880.), px(520.)));
        view.update_in(cx, |view, _, cx| {
            view.set_layout_size((880., 520.), cx);
            view.state = ConnectionState::Connected;
            view.client = Some(client);
            view.restore_filter("order:*", cx);
            cx.notify();
        });
        cx.run_until_parked();
        let choose = cx.debug_bounds("redis-key-type-picker").expect("type menu");
        cx.simulate_click(choose.center(), Default::default());
        cx.simulate_keystrokes("down down enter");
        let request = redis::Parser::new().parse_value(&mut server).unwrap();
        let expected = [
            "SCAN", "0", "MATCH", "order:*", "COUNT", "100", "TYPE", "hash",
        ];
        assert_eq!(
            request,
            redis::Value::Array(
                expected
                    .into_iter()
                    .map(|arg| redis::Value::BulkString(arg.as_bytes().to_vec()))
                    .collect()
            )
        );
    }

    #[gpui::test]
    fn jumping_to_an_existing_key_reopens_the_collapsed_path(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(gpui::size(px(880.), px(520.)));
        view.update_in(cx, |view, _, cx| {
            view.set_layout_size((880., 520.), cx);
            view.state = ConnectionState::Connected;
            view.scan.replace(KeyPage {
                keys: vec![b"user:2".to_vec()],
                next_cursor: 9,
            });
            view.complete(loaded_string(b"user:2"), cx);
            view.scan.toggle(0);
            cx.notify();
        });
        cx.run_until_parked();
        let exact = cx.debug_bounds("redis-lookup-mode").unwrap();
        cx.simulate_click(exact.center(), Default::default());
        view.update_in(cx, |view, window, cx| {
            assert!(view.lookup.editing_exact_key(window, cx));
            view.lookup
                .input
                .update(cx, |input, cx| input.set_value("user:2", cx));
            view.search(window, cx);
            assert!(view.key_row_active());
            assert_eq!(view.scan.next(), 9);
        });
    }

    #[gpui::test]
    fn compact_browser_can_return_to_a_console_without_a_key(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(gpui::size(px(360.), px(400.)));
        view.update_in(cx, |view, window, cx| {
            view.set_layout_size((360., 400.), cx);
            view.state = ConnectionState::Connected;
            view.select_section(operations::Section::Console, window, cx);
            view.open_key_search(window, cx);
        });
        cx.run_until_parked();
        let back = cx
            .debug_bounds("redis-hide-keys")
            .expect("return to console");
        cx.simulate_click(back.center(), Default::default());
        view.read_with(cx, |view, _| {
            assert!(view.layout() == Layout::Detail);
            assert!(view.workspace.selected() == operations::Section::Console);
        });
    }

    #[gpui::test]
    fn load_more_retains_open_keys_across_empty_and_duplicate_scan_batches(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = redis_pane(app);
        view.update_in(cx, |view, _, cx| {
            view.state = ConnectionState::Connected;
            view.scan.replace(KeyPage {
                keys: vec![b"user:2".to_vec(), b"user:3".to_vec()],
                next_cursor: 42,
            });
            view.complete(loaded_string(b"user:3"), cx);
            for (keys, next_cursor) in [
                (vec![], 99),
                (vec![b"user:1".to_vec(), b"user:2".to_vec()], 0),
            ] {
                view.finish_scan(
                    Ok(KeyPage { keys, next_cursor }),
                    b"*".to_vec(),
                    ScanIntent::Append,
                    cx,
                );
                assert_eq!(view.doc.selected_key.as_deref(), Some(b"user:3".as_slice()));
                assert_eq!(view.scan.next(), next_cursor);
            }
            assert_eq!(
                view.scan.keys(),
                [b"user:1".to_vec(), b"user:2".to_vec(), b"user:3".to_vec()]
            );
        });
    }

    #[gpui::test]
    fn redis_browser_continues_the_current_tree_in_place(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(gpui::size(px(820.), px(520.)));
        view.update_in(cx, |view, _, cx| {
            view.set_layout_size((820., 520.), cx);
            view.state = ConnectionState::Connected;
            view.scan.replace(KeyPage {
                keys: vec![b"shop:1".to_vec()],
                next_cursor: 1,
            });
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("redis-load-more").is_some());
    }

    #[gpui::test]
    fn folding_namespaces_and_switching_to_flat_use_only_the_loaded_keys(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(gpui::size(px(880.), px(520.)));
        view.update_in(cx, |view, _, cx| {
            view.set_layout_size((880., 520.), cx);
            view.state = ConnectionState::Connected;
            view.scan.replace(KeyPage {
                keys: vec![
                    b"user:2".to_vec(),
                    b"user".to_vec(),
                    b"user:1".to_vec(),
                    b"z".to_vec(),
                ],
                next_cursor: 42,
            });
            cx.notify();
        });
        cx.run_until_parked();
        let group = cx.debug_bounds("redis-namespace-1").expect("user: group");
        // GPUI reuses frame debug bounds. Check how far the following key
        // actually moves instead of relying on old row selectors disappearing.
        let last_top =
            |cx: &mut gpui::VisualTestContext| cx.debug_bounds("redis-key-3").unwrap().top();
        let expanded = last_top(cx);
        assert_eq!(expanded, group.bottom() + group.size.height * 2.);
        cx.simulate_click(group.center(), Default::default());
        assert_eq!(last_top(cx), group.bottom());
        let mode = cx.debug_bounds("redis-key-layout").unwrap();
        cx.simulate_click(mode.center(), Default::default());
        assert_eq!(last_top(cx), expanded - group.size.height);
        cx.simulate_click(mode.center(), Default::default());
        assert_eq!(last_top(cx), group.bottom());
        cx.simulate_click(group.center(), Default::default());
        assert_eq!(last_top(cx), expanded);
        view.read_with(cx, |view, _| {
            assert!(view.busy.is_none() && view.doc.selected_key.is_none());
            assert_eq!(view.scan.next(), 42);
        });
    }

    #[gpui::test]
    fn a_namespace_focus_cannot_rename_the_previously_opened_key(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(gpui::size(px(880.), px(520.)));
        view.update_in(cx, |view, window, cx| {
            view.set_layout_size((880., 520.), cx);
            view.state = ConnectionState::Connected;
            view.scan.replace(KeyPage {
                keys: vec![b"a:1".to_vec(), b"a:2".to_vec(), b"z".to_vec()],
                next_cursor: 0,
            });
            view.complete(loaded_string(b"a:1"), cx);
            view.focus.focus(window, cx);
            cx.notify();
        });
        cx.run_until_parked();
        let first_top = cx.debug_bounds("redis-key-0").unwrap().top();
        let expanded = cx.debug_bounds("redis-key-2").unwrap().top();
        cx.simulate_keystrokes("left left f2");
        view.read_with(cx, |view, _| assert!(view.doc.editor.is_none()));
        assert_eq!(cx.debug_bounds("redis-key-2").unwrap().top(), first_top);
        cx.simulate_keystrokes("right");
        assert_eq!(cx.debug_bounds("redis-key-2").unwrap().top(), expanded);
        let other = cx.debug_bounds("redis-key-1").unwrap();
        // This test pane has no client to satisfy a request for the other key.
        cx.simulate_mouse_down(other.center(), MouseButton::Right, Default::default());
        view.read_with(cx, |view, _| assert!(view.menu.is_none()));
    }

    #[gpui::test]
    fn folding_while_a_read_finishes_keeps_the_compact_browser_open(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(gpui::size(px(400.), px(520.)));
        view.update_in(cx, |view, _, cx| {
            view.set_layout_size((400., 520.), cx);
            view.state = ConnectionState::Connected;
            view.scan.replace(KeyPage {
                keys: vec![b"user:1".to_vec(), b"user:2".to_vec()],
                next_cursor: 0,
            });
            view.reading = Some(b"user:1".to_vec());
            cx.notify();
        });
        cx.run_until_parked();
        let group = cx.debug_bounds("redis-namespace-0").unwrap();
        cx.simulate_click(group.center(), Default::default());
        view.update_in(cx, |view, _, cx| {
            view.complete(loaded_string(b"user:1"), cx);
            assert!(view.layout() == Layout::Browser);
            assert!(!view.key_row_active());
        });
    }

    #[gpui::test]
    fn cancelling_database_edit_keeps_the_current_database(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(gpui::size(px(360.), px(520.)));
        view.update_in(cx, |view, _, cx| {
            view.set_layout_size((360., 520.), cx);
            view.state = ConnectionState::Connected;
            view.database = 7;
            cx.notify();
        });
        cx.run_until_parked();
        let trigger = cx.debug_bounds("redis-switch-database").unwrap();
        cx.simulate_click(trigger.center(), Default::default());
        let editor = cx.debug_bounds("redis-database-editor").unwrap();
        assert!(editor.left() >= px(0.) && editor.right() <= px(360.));
        view.read_with(cx, |view, cx| {
            assert_eq!(view.database_input.read(cx).selected_text(), Some("7"));
        });
        cx.simulate_input("5");
        cx.simulate_keystrokes("escape");
        assert!(cx.debug_bounds("redis-database-editor").is_none());
        view.read_with(cx, |view, _| assert_eq!(view.database, 7));
    }

    #[gpui::test]
    fn clusters_show_only_the_fixed_database(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        view.update_in(cx, |view, _, cx| {
            view.state = ConnectionState::Connected;
            view.config.topology = RedisTopology::Cluster;
            view.database = 0;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("redis-fixed-database").is_some());
        assert!(cx.debug_bounds("redis-switch-database").is_none());
    }

    #[gpui::test]
    fn completed_scan_hides_load_more_and_shows_the_total(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(gpui::size(px(820.), px(520.)));
        view.update_in(cx, |view, _, cx| {
            view.set_layout_size((820., 520.), cx);
            view.state = ConnectionState::Connected;
            view.scan.replace(KeyPage {
                keys: vec![b"shop:1".to_vec()],
                next_cursor: 0,
            });
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("redis-loaded-keys").is_some());
        assert!(cx.debug_bounds("redis-load-more").is_none());
    }

    #[test]
    fn keys_keep_the_leaf_after_a_long_namespace_and_escape_non_text() {
        let key = format!("cache:{}:用户:42", "x".repeat(200));
        let (prefix, leaf) = key_parts(key.as_bytes());
        assert!(prefix.ends_with("…:"));
        assert_eq!(leaf, "42");
        assert_eq!(
            key_parts(b"jobs:pending:1"),
            ("jobs:pending:".into(), "1".into())
        );
        for bytes in [&b"\xff:a"[..], b"user:", b"", b"plain"] {
            assert_eq!(key_parts(bytes), (String::new(), value::label(bytes)));
        }
    }
}
