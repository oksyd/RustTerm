use super::*;
use crate::app::ui::{Icon, icon_button, metrics};
use gpui::{AnyElement, MouseButton, SharedString, div, prelude::*, px, rgb};

use crate::app::data_workspace::{strip, tab};

fn key_title(key: &[u8], label: &str) -> String {
    // Retain the nearest namespace, so a list of numeric IDs stays meaningful.
    if let Ok(text) = std::str::from_utf8(key)
        && let Some((parents, leaf)) = text.rsplit_once(':')
        && let Some((prefix, parent)) = parents.rsplit_once(':')
        && !leaf.is_empty()
        && !parent.is_empty()
    {
        let tail = &key[prefix.len() + 1..];
        return compact(tail, &value::label(tail));
    }
    compact(key, label)
}

fn compact(key: &[u8], label: &str) -> String {
    // Long names in the same namespace usually differ at the end.
    let (len, tail) = if label.is_ascii() { (19, 10) } else { (10, 6) };
    if label.chars().take(len + 1).count() <= len {
        return label.to_owned();
    }
    let prefix: String = label.chars().take(len - tail - 1).collect();
    let suffix = if let Ok(text) = std::str::from_utf8(key) {
        let start = text
            .char_indices()
            .rev()
            .nth(tail - 1)
            .map_or(0, |(i, _)| i);
        value::label(&key[start..])
    } else {
        let mut result = String::new();
        use std::fmt::Write as _;
        for byte in &key[key.len().saturating_sub(tail / 2)..] {
            let _ = write!(result, "{byte:02x}");
        }
        result
    };
    format!("{prefix}…{suffix}")
}

struct Caption<'a> {
    doc: &'a Document,
    label: String,
    title: SharedString,
}

fn captions<'a>(documents: impl Iterator<Item = &'a Document>) -> Vec<Caption<'a>> {
    use std::collections::{HashMap, HashSet};

    let mut duplicates = HashMap::new();
    let mut tabs: Vec<_> = documents
        .map(|doc| {
            let (label, title) = if let Some(key) = &doc.selected_key {
                let label = value::label(key);
                let title = key_title(key, &label);
                (label, title)
            } else {
                let label = tr(i18n_key::REDIS_CREATE_KEY).to_owned();
                (label.clone(), label)
            };
            let title = SharedString::from(title);
            *duplicates
                .entry((doc.database, title.clone()))
                .or_insert(0usize) += 1;
            Caption { doc, label, title }
        })
        .collect();

    // Only restore omitted parents for ambiguous siblings in the same DB.
    // Extremely long/binary keys may still look identical after truncation.
    let mut used = HashSet::new();
    for tab in &mut tabs {
        let db = tab.doc.database;
        if duplicates
            .get(&(db, tab.title.clone()))
            .is_some_and(|count| *count > 1)
            && let Some(key) = &tab.doc.selected_key
        {
            tab.title = compact(key, &tab.label).into();
        }
        if !used.insert((db, tab.title.clone())) {
            tab.title = format!("#{} {}", tab.doc.id.saturating_add(1), tab.title).into();
        }
    }
    tabs
}

impl RedisView {
    pub(in crate::app::redis_view) fn reveal_tab(&self) {
        if self.doc.open() {
            self.tabs.scroll.scroll_to_item(self.tabs.slot);
        }
    }

    pub(in crate::app::redis_view) fn render_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let scroll = self.tabs.scroll.clone();
        let old_bounds = scroll.bounds();
        let view = cx.entity_id();
        let slot = self.tabs.slot;
        let tabs = strip("redis-workspace-tabs", &self.tabs.scroll)
            .items_center()
            .gap(px(2.))
            .children(
                captions(self.tabs.documents(&self.doc))
                    .into_iter()
                    .map(|caption| self.key_tab(caption, cx)),
            );
        // GPUI scroll_to_item runs before the strip's new bounds are published.
        // Repeat the reveal only when the viewport changed and clipped the tab.
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(tabs)
            .on_children_prepainted(move |_, _, cx| {
                let bounds = scroll.bounds();
                if bounds == old_bounds {
                    return;
                }
                let Some(tab) = scroll.bounds_for_item(slot) else {
                    return;
                };
                let x = scroll.offset().x;
                if tab.left() + x < bounds.left() || tab.right() + x > bounds.right() {
                    scroll.scroll_to_item(slot);
                    cx.defer(move |cx| cx.notify(view));
                }
            })
            .into_any_element()
    }

    fn key_tab(&self, caption: Caption<'_>, cx: &mut Context<Self>) -> AnyElement {
        let Caption { doc, label, title } = caption;
        let id = doc.id;
        let active = self.key_pane_visible() && id == self.doc.id;
        let mut hint = format!("DB{} · {label}", doc.database);
        if !doc.pinned {
            hint.push('\n');
            hint.push_str(tr(i18n_key::REDIS_KEEP_PREVIEW));
        }
        tab(("redis-key-tab", id), active)
            .h(px(metrics::ROW))
            .border_b_0()
            .rounded(px(metrics::RADIUS))
            .pl(px(metrics::INSET))
            .pr(px(4.))
            .gap(px(metrics::GAP))
            .when(active, |d| d.bg(rgb(ui::colors().selected)))
            .debug_selector(move || format!("redis-key-tab-{id}"))
            .tooltip(ui::hint(hint))
            .when(doc.database != self.database, |d| {
                d.child(format!("DB{}", doc.database))
            })
            .when(doc.editor.is_some(), |d| {
                d.child(
                    div()
                        .rounded_full()
                        .size(px(6.))
                        .bg(rgb(ui::colors().accent)),
                )
            })
            .child(
                div()
                    .min_w(px(48.))
                    .max_w(px(158.))
                    .font_family(ui::MONOSPACE_FONT)
                    .truncate()
                    .when(!doc.pinned, |d| d.italic())
                    .child(title),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _, window, cx| this.close_document(id, window, cx)),
            )
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    this.activate_document(id, event.click_count() >= 2, window, cx)
                }),
            )
            .child(
                icon_button(("redis-close-key", id), Icon::Close, i18n_key::COMMON_CLOSE)
                    .size(px(metrics::CONTROL_COMPACT))
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_document(id, window, cx)
                    })),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::value;

    fn key_title(key: &[u8]) -> String {
        super::key_title(key, &value::label(key))
    }

    #[test]
    fn key_header_titles_prefer_the_two_nearest_namespace_segments() {
        assert_eq!(key_title(b"account:profile:10482"), "profile:10482");
        assert_eq!(key_title(b"account:cart:10482"), "cart:10482");
        assert_eq!(key_title(b"order:10482"), "order:10482");
    }

    #[test]
    fn key_header_restores_distinguishing_parents_only_in_the_same_database() {
        let docs = [
            (0, "east:profile:100"),
            (0, "west:profile:100"),
            (1, "east:profile:100"),
        ]
        .map(|(database, key)| {
            let mut doc = super::Document::new(0, database);
            doc.selected_key = Some(key.as_bytes().to_vec());
            doc
        });
        let captions = super::captions(docs.iter());
        let titles: Vec<_> = captions.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(
            titles,
            ["east:profile:100", "west:profile:100", "profile:100"]
        );
    }

    #[test]
    fn long_preview_titles_distinguish_sibling_keys_by_suffix() {
        let first = key_title("shop:customer:preference:1234".as_bytes());
        let second = key_title("shop:customer:preference:1235".as_bytes());
        assert!(
            first.chars().count() <= 19 && first.ends_with("1234"),
            "{first}"
        );
        assert_ne!(first, second);
        assert_eq!(key_title("服务:订单".as_bytes()), "服务:订单");
        assert!(key_title("生产环境:电商:数据:订单:档案".as_bytes()).ends_with("订单:档案"));
        let mut raw = vec![0xff; 190];
        raw.push(0x36);
        assert!(key_title(&raw).ends_with("ff36"));
    }
}
