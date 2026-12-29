use super::*;

#[cfg(test)]
thread_local! {
    pub(super) static FILTER_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Only the virtual list uses visible positions. Selection and every write keep
/// using the original row on the Redis page.
pub(in super::super) struct EntryFilter {
    pub(in super::super) input: Entity<TextInput>,
    pub(super) query: String,
    rows: Vec<usize>,
    _changes: Subscription,
}

impl RedisView {
    pub(in super::super) fn open_entry_filter(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace.prefer_key();
        if let Some(filter) = &self.doc.entry_filter {
            filter.input.update(cx, |input, cx| {
                input.focus_handle().focus(window, cx);
                input.select_all(cx);
            });
            return;
        }
        self.doc.navigation = Navigation::Values;
        let input = input(i18n_key::REDIS_FILTER_PAGE, "", cx);
        let changes = cx.subscribe(&input, |this, input, event, cx| {
            if matches!(event, InputEvent::Changed)
                && let Some(filter) = &mut this.doc.entry_filter
                && filter.input == input
            {
                let query = input.read(cx).value().to_lowercase();
                if query == filter.query {
                    return;
                }
                let refine = query.contains(&filter.query);
                filter.query = query;
                this.filter_entry_rows(refine);
                this.reveal_filtered_selection();
                cx.notify();
            }
        });
        input.read(cx).focus_handle().focus(window, cx);
        self.doc.entry_filter = Some(EntryFilter {
            input,
            query: String::new(),
            rows: Vec::new(),
            _changes: changes,
        });
        self.filter_entry_rows(false);
        cx.notify();
    }

    pub(in super::super) fn close_entry_filter(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.doc.entry_filter = None;
        self.doc.navigation = Navigation::Values;
        self.focus.focus(window, cx);
        self.reveal_filtered_selection();
        cx.notify();
    }

    fn reveal_filtered_selection(&self) {
        if let (_, Some(position)) = self.entry_navigation() {
            self.doc
                .row_scroll
                .scroll_to_item(position, ScrollStrategy::Center);
        } else {
            self.doc
                .row_scroll
                .scroll_to_item_strict(0, ScrollStrategy::Top);
        }
    }

    pub(in super::super) fn refresh_entry_filter(&mut self, same_key: bool) {
        if same_key {
            // Even the same page may have been reloaded with different data.
            self.filter_entry_rows(false);
        } else {
            self.doc.entry_filter = None;
        }
    }

    fn filter_entry_rows(&mut self, refine: bool) {
        let Some(info) = &self.doc.info else {
            self.doc.entry_filter = None;
            return;
        };
        let Some(filter) = &mut self.doc.entry_filter else {
            return;
        };
        if !refine {
            filter.rows.clear();
            filter.rows.extend(0..row_count(&info.data));
        }
        retain_matching_rows(
            &info.data,
            self.doc.detail_page.offset,
            &filter.query,
            &mut filter.rows,
        );
        self.doc.selected_row = self
            .doc
            .selected_row
            .filter(|row| filter.rows.binary_search(row).is_ok());
    }

    pub(in super::super) fn entry_navigation(&self) -> (usize, Option<usize>) {
        match &self.doc.entry_filter {
            Some(filter) => (
                filter.rows.len(),
                self.doc
                    .selected_row
                    .and_then(|row| filter.rows.binary_search(&row).ok()),
            ),
            None => (
                self.doc
                    .info
                    .as_ref()
                    .map_or(0, |info| row_count(&info.data)),
                self.doc.selected_row,
            ),
        }
    }

    pub(super) fn source_row(&self, position: usize) -> Option<usize> {
        match &self.doc.entry_filter {
            Some(filter) => filter.rows.get(position).copied(),
            None => (position < row_count(&self.doc.info.as_ref()?.data)).then_some(position),
        }
    }

    pub(in super::super) fn entry_search(
        &self,
        total: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(filter) = &self.doc.entry_filter {
            return self.filter_bar(filter, total, cx).into_any_element();
        }
        let label = i18n_key::REDIS_FILTER_PAGE;
        let search = if !self.wide_detail() {
            ui::icon_button("redis-filter-page", Icon::Search, label)
        } else {
            div()
                .id("redis-filter-page")
                .tab_index(0)
                .w(px(self.entry_search_width()))
                .flex_shrink_0()
                .h(px(30.))
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .rounded(px(5.))
                .border_1()
                .border_color(rgb(ui::colors().border))
                .bg(rgb(ui::colors().input))
                .hover(|s| s.border_color(rgb(ui::colors().muted)))
                .focus(|s| s.border_color(rgb(ui::colors().accent)))
                .cursor(gpui::CursorStyle::IBeam)
                .child(ui::icon(Icon::Search).text_color(rgb(ui::colors().muted)))
                .child(tr(label))
        };
        search
            .debug_selector(|| "redis-filter-page".into())
            .on_click(cx.listener(|this, _, window, cx| this.open_entry_filter(window, cx)))
            .into_any_element()
    }

    fn entry_search_width(&self) -> f32 {
        (self.detail_width() * 0.28).clamp(190., 244.)
    }

    pub(in super::super) fn filter_bar(
        &self,
        filter: &EntryFilter,
        total: usize,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        div()
            .flex()
            .min_w_0()
            .gap_1()
            .items_center()
            .when(self.wide_detail(), |d| {
                d.w(px(self.entry_search_width())).flex_shrink_0()
            })
            .when(!self.wide_detail(), |d| d.flex_1())
            .child(ui::icon(Icon::Search).text_color(rgb(ui::colors().muted)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(filter.input.clone())
                    .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        if this.input_composing(cx) || event.keystroke.modifiers.modified() {
                            return;
                        }
                        let (count, _) = this.entry_navigation();
                        let position = match event.keystroke.key.as_str() {
                            "enter" | "down" => 0,
                            "up" => count.saturating_sub(1),
                            _ => return,
                        };
                        this.select_entry(position, window, cx);
                        window.prevent_default();
                        cx.stop_propagation();
                    })),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(ui::colors().muted))
                    .child(format!("{} / {total}", filter.rows.len())),
            )
            .child(
                ui::icon_button(
                    "redis-close-page-filter",
                    Icon::Close,
                    i18n_key::REDIS_CLEAR,
                )
                .debug_selector(|| "redis-close-page-filter".into())
                .on_click(cx.listener(|this, _, window, cx| this.close_entry_filter(window, cx))),
            )
    }
}

fn retain_matching_rows(data: &KeyData, offset: u64, query: &str, candidates: &mut Vec<usize>) {
    if query.is_empty() {
        return;
    }
    let contains = |bytes: &[u8]| match std::str::from_utf8(bytes) {
        Ok(text) => text.to_lowercase().contains(query),
        Err(_) => value::label(bytes).contains(query),
    };
    let pair = |(name, value): &(Vec<u8>, Vec<u8>)| contains(name) || contains(value);
    candidates.retain(|&i| {
        #[cfg(test)]
        FILTER_VISITS.update(|n| n + 1);
        match data {
            KeyData::Hash(rows) | KeyData::ZSet(rows) => pair(&rows[i]),
            KeyData::List(rows) => {
                contains(&rows[i])
                    || offset
                        .checked_add(i as u64)
                        .is_some_and(|index| index.to_string().contains(query))
            }
            KeyData::Set(rows) => contains(&rows[i]),
            KeyData::Stream(rows) => contains(&rows[i].id) || rows[i].fields.iter().any(pair),
            _ => false,
        }
    });
}
