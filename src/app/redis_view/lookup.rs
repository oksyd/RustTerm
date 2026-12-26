use super::*;
use crate::app::ui::{Icon, icon, icon_button, icon_button_with_reason};
use gpui::{MouseButton, div, prelude::*, px, rgb};

/// An exact lookup borrows the search box. The applied SCAN pattern and cursor
/// stay on the browser, even if the requested key is outside the current batch.
pub(super) struct KeyLookup {
    pub input: Entity<TextInput>,
    prior_pattern: Option<String>,
}

impl KeyLookup {
    pub fn new(cx: &mut Context<RedisView>) -> Self {
        let input = input(i18n_key::REDIS_FILTER_KEYS_E_G_USER, "", cx);
        input.update(cx, |input, cx| input.set_borderless(true, cx));
        Self {
            input,
            prior_pattern: None,
        }
    }

    fn exact(&self) -> bool {
        self.prior_pattern.is_some()
    }

    pub fn editing_exact_key(&self, window: &Window, cx: &App) -> bool {
        self.exact() && self.input.read(cx).focus_handle().is_focused(window)
    }

    fn select_all(&self, window: &mut Window, cx: &mut Context<RedisView>) {
        self.input.update(cx, |input, cx| {
            input.focus_handle().focus(window, cx);
            input.select_all(cx);
        });
        cx.notify();
    }
}

fn scan_pattern(text: &str) -> &[u8] {
    if text.is_empty() {
        b"*"
    } else {
        text.as_bytes()
    }
}

impl RedisView {
    pub(super) fn open_key_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_browser(window, cx);
        self.lookup.select_all(window, cx);
    }

    pub(super) fn restore_filter(&mut self, pattern: &str, cx: &mut Context<Self>) {
        self.finish_jump(cx);
        self.scan.pattern = scan_pattern(pattern).to_vec();
        self.lookup.input.update(cx, |input, cx| {
            input.set_value(if pattern == "*" { "" } else { pattern }, cx);
        });
    }

    fn toggle_jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.lookup.exact() {
            self.finish_jump(cx);
        } else {
            self.lookup.prior_pattern = Some(self.lookup.input.read(cx).value().to_owned());
            self.lookup.input.update(cx, |input, cx| {
                input.set_placeholder(i18n_key::REDIS_EXACT_KEY, cx);
            });
        }
        self.lookup.select_all(window, cx);
    }

    pub(super) fn finish_jump(&mut self, cx: &mut Context<Self>) {
        if let Some(pattern) = self.lookup.prior_pattern.take() {
            self.lookup.input.update(cx, |input, cx| {
                input.set_placeholder(i18n_key::REDIS_FILTER_KEYS_E_G_USER, cx);
                input.set_value(pattern, cx);
            });
            cx.notify();
        }
    }

    pub(super) fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.lookup.exact() {
            let key = self.lookup.input.read(cx).value().as_bytes().to_vec();
            if !key.is_empty() && self.can_select_key() {
                self.finish_jump(cx);
                self.reveal_key(&key);
                self.jump_to_key(key, window, cx);
            }
            return;
        }
        let pattern = scan_pattern(self.lookup.input.read(cx).value());
        self.scan(pattern.to_vec(), ScanIntent::Refresh, cx);
    }

    pub(super) fn clear_pattern(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_jump(cx);
        self.clear_filter(window, cx, true);
    }

    fn clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>, reset_type: bool) {
        if !self.can_browse() {
            return;
        }
        self.lookup.input.update(cx, |input, cx| {
            input.clear(cx);
            input.focus_handle().focus(window, cx);
        });
        if reset_type && self.scan.kind.is_some() {
            self.filter_by_type(None, cx);
        } else if !self.lookup.exact() && self.scan.pattern != b"*" {
            self.search(window, cx);
        }
        cx.notify();
    }

    pub(super) fn type_options(&self) -> impl Iterator<Item = Option<KeyType>> {
        std::iter::once(None).chain(KeyType::scannable().map(Some))
    }

    pub(super) fn filter_by_type(&mut self, kind: Option<KeyType>, cx: &mut Context<Self>) {
        if self.lookup.exact() || !self.can_browse() {
            return;
        }
        let pattern = scan_pattern(self.lookup.input.read(cx).value());
        if kind != self.scan.kind || pattern != self.scan.pattern {
            self.scan(pattern.to_vec(), ScanIntent::Filter(kind), cx);
        }
    }

    fn type_picker(&self, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        let selected = self.scan.kind;
        let open = self.menu == Some(RedisMenu::Type);
        let label = selected
            .as_ref()
            .map_or(tr(i18n_key::REDIS_KEY_TYPE), detail::kind_label);
        div()
            .id("redis-key-type-picker")
            .debug_selector(|| "redis-key-type-picker".into())
            .relative()
            .tab_index(0)
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(6.))
            .mr(px(3.))
            .h(px(24.))
            .text_size(px(12.))
            .rounded(px(ui::metrics::RADIUS))
            .text_color(rgb(selected
                .as_ref()
                .map_or(ui::colors().muted, detail::kind_color)))
            .when(open || selected.is_some(), |d| {
                d.bg(rgb(ui::colors().selected))
            })
            .hover(|s| s.bg(rgb(ui::colors().hover)))
            .focus(|s| s.bg(rgb(ui::colors().selected)))
            .cursor_pointer()
            .tooltip(ui::hint(tr(i18n_key::REDIS_KEY_TYPE)))
            .child(label)
            .child(icon(Icon::ChevronDown).size(px(12.)))
            .child(self.menu_anchor(RedisMenu::Type, cx))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, window, cx| {
                if this.can_browse() {
                    this.toggle_menu(RedisMenu::Type, window, cx);
                }
            }))
    }

    pub(super) fn render_filter(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let input = self.lookup.input.read(cx);
        let focused = input.focus_handle().is_focused(window);
        let exact = self.lookup.exact();
        let clearable = !input.value().is_empty() || (!exact && self.scan.pattern != b"*");
        let blocked = self.request_blocker();
        div()
            .flex_shrink_0()
            .m(px(10.))
            .h(px(ui::metrics::ROW))
            .overflow_hidden()
            .debug_selector(|| "redis-filter-box".into())
            .flex()
            .items_center()
            .rounded(px(ui::metrics::RADIUS))
            .bg(rgb(ui::colors().input))
            .border_1()
            .border_color(rgb(if focused {
                ui::colors().accent
            } else {
                ui::colors().border
            }))
            .when(
                self.compact() || self.browser_width() >= 245. || exact,
                |row| {
                    row.child(
                        icon_button_with_reason(
                            "redis-scan",
                            Icon::Search,
                            if exact {
                                i18n_key::REDIS_JUMP_TO_KEY
                            } else {
                                i18n_key::REDIS_SCAN_KEYS_ENTER
                            },
                            blocked,
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.search(window, cx))),
                    )
                },
            )
            .child(
                div()
                    .debug_selector(|| "redis-lookup-field".into())
                    .flex_1()
                    .min_w_0()
                    .child(self.lookup.input.clone()),
            )
            .when(clearable, |row| {
                row.child(
                    icon_button_with_reason(
                        "redis-clear-filter",
                        Icon::Close,
                        i18n_key::REDIS_CLEAR,
                        blocked,
                    )
                    .on_click(
                        cx.listener(|this, _, window, cx| this.clear_filter(window, cx, false)),
                    ),
                )
            })
            .child(
                icon_button(
                    "redis-lookup-mode",
                    Icon::Key,
                    if exact {
                        i18n_key::REDIS_BACK_TO_PATTERN
                    } else {
                        i18n_key::REDIS_JUMP_TO_KEY
                    },
                )
                .debug_selector(|| "redis-lookup-mode".into())
                .mr(px(4.))
                .size(px(24.))
                .when(exact, |d| {
                    d.w_auto()
                        .px(px(6.))
                        .gap(px(4.))
                        .text_size(px(12.))
                        .bg(rgb(ui::colors().selected))
                        .text_color(rgb(ui::colors().text))
                        .child(tr(i18n_key::REDIS_EXACT))
                })
                .on_click(cx.listener(|this, _, window, cx| this.toggle_jump(window, cx))),
            )
            .when(!exact, |row| {
                row.child(div().w(px(1.)).h(px(16.)).bg(rgb(ui::colors().border)))
                    .child(self.type_picker(cx))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_filter_scans_all_keys_without_trimming_literal_spaces() {
        assert_eq!(scan_pattern(""), b"*");
        assert_eq!(scan_pattern(" * "), b" * ");
    }
}
