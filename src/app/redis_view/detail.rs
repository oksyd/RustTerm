use super::editing::EditSurface;
use super::*;
use crate::app::json_view::JsonView;
use crate::app::ui::{
    ButtonStyle, Icon, icon_button, icon_button_with_reason, metrics, text_button_with_reason,
};
use gpui::{AnyElement, MouseButton, div, prelude::*, px, rgb};

impl RedisView {
    pub(super) fn render_detail(&self, cx: &mut Context<Self>) -> AnyElement {
        let pane = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .when(self.review_required() && self.is_running(), |d| {
                d.child(
                    ui::dock_toolbar()
                        .px_2()
                        .gap_2()
                        .child(
                            div()
                                .id("redis-review-message")
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .tooltip(ui::hint(tr(i18n_key::REDIS_REVIEW_DRAFT)))
                                .text_size(px(12.))
                                .text_color(rgb(ui::colors().warning))
                                .child(tr(i18n_key::REDIS_REVIEW_DRAFT)),
                        )
                        .child(
                            text_button_with_reason(
                                "redis-review-key",
                                i18n_key::COMMON_REFRESH,
                                ButtonStyle::Neutral,
                                self.request_blocker(),
                            )
                            .debug_selector(|| "redis-review-key".into())
                            .on_click(cx.listener(|this, _, _, cx| this.review_key(cx))),
                        ),
                )
            });
        if let Some(editor) = &self.doc.editor
            && editor.action.surface() == EditSurface::Form
        {
            return pane
                .child(self.render_editor(editor, cx))
                .into_any_element();
        }
        let (Some(key), Some(info)) = (&self.doc.selected_key, &self.doc.info) else {
            if self.layout() == Layout::Detail && self.scan.keys().is_empty() {
                return self.empty_scan(cx);
            }
            return ui::empty_state(
                Icon::Key,
                tr(i18n_key::REDIS_SELECT_A_KEY_TO_INSPECT_ITS_VALUE),
            )
            .flex_1()
            .when(
                self.doc.selected_key.is_none() && self.state == ConnectionState::Connected,
                |d| {
                    d.child(
                        div()
                            .text_xs()
                            .text_color(rgb(ui::colors().muted))
                            .child(tr(i18n_key::REDIS_KEY_GESTURES)),
                    )
                },
            )
            .into_any_element();
        };
        let mut pane = pane.child(self.key_header(key, info, cx));
        if let Some(editor) = &self.doc.editor
            && editor.action.surface() == EditSurface::Value
        {
            return pane
                .when(info.kind != KeyType::String, |d| {
                    d.child(self.collection(info, cx))
                })
                .child(self.value_editor(editor, cx))
                .into_any_element();
        }
        if self.doc.editor.is_none()
            && !matches!(info.kind, KeyType::Missing | KeyType::Unsupported)
        {
            pane = pane.child(self.value_toolbar(info, cx));
        }
        pane = match &info.data {
            KeyData::Missing => {
                pane.child(empty(i18n_key::REDIS_THIS_KEY_HAS_EXPIRED_OR_WAS_DELETED))
            }
            KeyData::Unsupported => pane.child(empty(
                i18n_key::REDIS_THIS_REDIS_DATA_TYPE_IS_NOT_SUPPORTED_BY_THE_VISUAL,
            )),
            KeyData::String(_) => pane.child(self.string_preview(cx)),
            _ => pane.child(self.collection(info, cx)),
        };
        if self.doc.editor.is_none() && (info.next.is_some() || !self.doc.detail_history.is_empty())
        {
            pane = pane.child(self.value_pages(info, cx));
        }
        pane.into_any_element()
    }

    pub(super) fn detail_inset(&self) -> f32 {
        if self.wide_detail() {
            metrics::SECTION
        } else {
            metrics::INSET
        }
    }

    fn key_header(&self, key: &[u8], info: &KeyInfo, cx: &mut Context<Self>) -> gpui::Div {
        let editing = self.doc.editor.is_some();
        let type_color = kind_color(&info.kind);
        let header = ui::dock_toolbar()
            .px(px(self.detail_inset()))
            .gap(px(if editing { metrics::GAP } else { 4. }))
            .when(self.compact_value_editor(), |d| d.h(px(metrics::INPUT)))
            .when(!editing || !self.compact_detail(), |d| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .px(px(6.))
                        .py(px(2.))
                        .mr(px(4.))
                        .rounded(px(metrics::RADIUS))
                        .text_size(px(metrics::BODY))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(rgb(type_color))
                        .bg(gpui::rgba((type_color << 8) | 0x20))
                        .child(kind_label(&info.kind)),
                )
            });
        let label = value::label(key);
        let name = div()
            .id("redis-key-title")
            .debug_selector(|| "redis-key-title".into())
            .min_w_0()
            .truncate()
            .tooltip(ui::hint(label.clone()))
            .font_family(ui::MONOSPACE_FONT)
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_size(px(if self.wide_detail() {
                metrics::HEADING
            } else {
                14.
            }))
            .child(label);
        if let Some(editor) = &self.doc.editor {
            return match editor.action {
                EditAction::Rename => header
                    .child(
                        div()
                            .id("redis-meta-key")
                            .debug_selector(|| "redis-meta-input".into())
                            .flex_1()
                            .min_w_0()
                            .tooltip(ui::hint(tr(editor.hint())))
                            .child(editor.name.clone()),
                    )
                    .child(self.encoding_choices(editor, cx))
                    .child(self.edit_buttons(true, cx)),
                EditAction::Ttl(_) => header
                    .child(name.flex_1())
                    .child("TTL")
                    .child(
                        div()
                            .id("redis-meta-ttl")
                            .debug_selector(|| "redis-meta-input".into())
                            .w(px(100.))
                            .flex_shrink_0()
                            .tooltip(ui::hint(tr(i18n_key::REDIS_SECONDS_1_REMOVES_EXPIRY)))
                            .child(editor.value.clone()),
                    )
                    .child("s")
                    .child(self.edit_buttons(true, cx)),
                _ => header
                    .child(name.flex_1())
                    .when(editor.action.text_fields()[1], |d| {
                        d.child(self.encoding_choices(editor, cx))
                    }),
            };
        }
        header
            .child(
                name.when(self.doc.details.key.editable && self.enabled(), |name| {
                    name.on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                            if event.click_count == 2 {
                                this.rename_key(window, cx);
                                cx.stop_propagation();
                            }
                        }),
                    )
                }),
            )
            .child(
                self.header_menu(
                    RedisMenu::Key,
                    icon_button(
                        "redis-key-menu",
                        Icon::ChevronDown,
                        i18n_key::REDIS_KEY_ACTIONS,
                    )
                    .debug_selector(|| "redis-key-menu".into())
                    .size(px(metrics::CONTROL_COMPACT)),
                    cx,
                ),
            )
            .when(self.doc.details.key.copyable, |d| {
                d.child(
                    icon_button_with_reason(
                        "redis-copy-key-name",
                        Icon::Copy,
                        i18n_key::REDIS_COPY_KEY_NAME,
                        self.disabled_reason(),
                    )
                    .debug_selector(|| "redis-copy-key-name".into())
                    .on_click(cx.listener(|this, _, _, cx| this.copy_key_name(cx))),
                )
            })
            .child(div().flex_1())
            .child(
                icon_button_with_reason(
                    "redis-refresh-value",
                    Icon::Refresh,
                    i18n_key::REDIS_REFRESH_VALUE,
                    self.refresh_blocker(),
                )
                .on_click(cx.listener(|this, _, _, cx| this.refresh_value(cx))),
            )
    }

    /// Count down a sampled PTTL locally. Zero needs an explicit refresh because
    /// a different client may have changed or recreated the key in the meantime.
    pub(super) fn remaining_ttl_ms(&self, info: &KeyInfo) -> i64 {
        if info.ttl_ms <= 0 {
            return info.ttl_ms;
        }
        let elapsed = self.doc.ttl_read_at.elapsed().as_millis();
        let elapsed = i64::try_from(elapsed).unwrap_or(i64::MAX);
        (info.ttl_ms - elapsed).max(0)
    }

    fn ttl_control(&self, info: &KeyInfo, cx: &mut Context<Self>) -> impl IntoElement {
        let seconds = value::ttl_seconds(self.remaining_ttl_ms(info));
        let compact = self.compact_detail();
        let (clock, hint) = match seconds {
            -1 => (
                tr(i18n_key::REDIS_NO_EXPIRY).to_owned(),
                tr(i18n_key::REDIS_SET_TTL).to_owned(),
            ),
            0 => (
                tr(i18n_key::REDIS_TTL_CHECK).to_owned(),
                tr(i18n_key::REDIS_TTL_CHECK).to_owned(),
            ),
            _ => (
                format!(
                    "{:02}:{:02}:{:02}",
                    seconds / 3600,
                    seconds / 60 % 60,
                    seconds % 60
                ),
                format!(
                    "{}\n{}",
                    rustterm::trf!(i18n_key::REDIS_TTL_SECONDS_S, seconds = seconds),
                    tr(i18n_key::REDIS_SET_TTL)
                ),
            ),
        };
        let writable = self.enabled();
        div()
            .id("redis-detail-ttl")
            .debug_selector(|| "redis-detail-ttl".into())
            .tab_index(0)
            .tab_stop(writable)
            .flex_shrink_0()
            .max_w(px(if compact { 88. } else { 166. }))
            .px(px(4.))
            .py(px(4.))
            .gap(px(6.))
            .flex()
            .items_center()
            .rounded(px(4.))
            .text_size(px(12.))
            .text_color(rgb(ui::colors().muted))
            .tooltip(ui::hint(
                self.disabled_reason()
                    .map_or(hint, |reason| tr(reason).to_owned()),
            ))
            .when(writable, |d| {
                d.cursor_pointer().hover(|s| {
                    s.bg(rgb(ui::colors().hover))
                        .text_color(rgb(ui::colors().text))
                })
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                if writable {
                    this.edit_ttl(window, cx);
                }
            }))
            .when(!compact && seconds != 0, |d| d.child("TTL"))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .when(seconds > 0, |d| d.font_family(ui::MONOSPACE_FONT))
                    .child(clock),
            )
            .when(!compact && writable, |d| {
                d.child(
                    ui::icon(if seconds == 0 {
                        Icon::Refresh
                    } else {
                        Icon::Edit
                    })
                    .size(px(13.)),
                )
            })
    }

    fn value_toolbar(&self, info: &KeyInfo, cx: &mut Context<Self>) -> gpui::Div {
        let wide = self.wide_detail();
        let compact = self.compact_detail();
        let string = info.kind == KeyType::String;
        let expanding_search = !wide && self.doc.entry_filter.is_some();
        let mut bar = ui::dock_toolbar()
            .h(px(metrics::ROW + metrics::GAP))
            .pb(px(4.))
            .px(px(self.detail_inset()))
            .gap(px(if wide { metrics::GAP } else { 4. }))
            .border_b_1()
            .border_color(rgb(ui::colors().border))
            .text_size(px(metrics::BODY))
            .text_color(rgb(ui::colors().muted));

        let size = match info.kind {
            KeyType::String => rustterm::trf!(i18n_key::COMMON_BYTE_COUNT, count = info.length),
            KeyType::Hash => rustterm::trf!(i18n_key::REDIS_FIELD_COUNT, count = info.length),
            _ => rustterm::trf!(i18n_key::REDIS_ENTRY_COUNT, count = info.length),
        };
        bar = bar.when(
            !expanding_search && (!compact || self.doc.details.json.is_none()),
            |d| {
                d.child(
                    div()
                        .id("redis-detail-size")
                        .min_w_0()
                        .truncate()
                        .tooltip(ui::hint(size.clone()))
                        .child(size),
                )
                .when_some(self.doc.details.encoding, |d, encoding| {
                    d.when(encoding == i18n_key::REDIS_BINARY || wide, |d| {
                        d.child("·")
                            .child(div().flex_shrink_0().child(tr(encoding)))
                    })
                })
                .when(info.ttl_ms >= -1, |d| {
                    d.child(
                        div()
                            .flex_shrink_0()
                            .w(px(1.))
                            .h(px(14.))
                            .bg(rgb(ui::colors().border)),
                    )
                })
            },
        );
        bar = bar
            .when(info.ttl_ms >= -1 && !(compact && expanding_search), |d| {
                d.child(self.ttl_control(info, cx))
            })
            .when(!expanding_search, |d| d.child(div().flex_1()));

        if string {
            return self.string_actions(bar, info, cx);
        }
        let total = collection::row_count(&info.data);
        let add = if info.kind == KeyType::Hash {
            i18n_key::REDIS_ADD_FIELD
        } else {
            i18n_key::REDIS_ADD_ENTRY
        };
        bar.when(self.doc.entry_filter.is_some() || total > 0, |d| {
            d.child(self.entry_search(total, cx))
        })
        .child(
            text_button_with_reason(
                "redis-add-entry",
                add,
                ButtonStyle::Primary,
                self.disabled_reason(),
            )
            .debug_selector(|| "redis-add-entry".into())
            .flex_shrink_0()
            .when(!compact, |d| {
                d.flex_row_reverse().gap(px(4.)).child(
                    ui::icon(Icon::Plus)
                        .size(px(14.))
                        .text_color(rgb(ui::colors().on_accent)),
                )
            })
            .on_click(cx.listener(|this, _, window, cx| this.edit_value(true, window, cx))),
        )
    }

    fn string_actions(
        &self,
        mut bar: gpui::Div,
        info: &KeyInfo,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        if self.doc.details.json.is_some() {
            bar = bar.child(crate::app::json_view::mode_switch(
                ["redis-preview-json", "redis-preview-raw"],
                self.doc.preview_json,
                cx,
                |this, json| {
                    this.doc.preview_json = json;
                    this.doc
                        .preview_scroll
                        .scroll_to_item_strict(0, ScrollStrategy::Top);
                },
            ));
        }
        bar = bar.when(self.json_foldable(), |d| d.child(self.json_fold_button(cx)));
        if self.doc.details.string.copyable {
            let copy = if value::partial_string(info, &self.doc.detail_page) {
                i18n_key::REDIS_COPY_PAGE
            } else {
                i18n_key::REDIS_COPY_VALUE
            };
            bar = bar.child(
                icon_button("redis-copy-value", Icon::Copy, copy)
                    .tab_index(0)
                    .on_click(cx.listener(|this, _, _, cx| this.copy_value(cx))),
            );
        }
        if self.doc.details.string.editable {
            bar.child(
                icon_button_with_reason(
                    "redis-edit-value",
                    Icon::Edit,
                    i18n_key::REDIS_EDIT_VALUE,
                    self.disabled_reason(),
                )
                .debug_selector(|| "redis-edit-value".into())
                .on_click(cx.listener(|this, _, window, cx| this.edit_value(false, window, cx))),
            )
        } else {
            let reason = if value::partial_string(info, &self.doc.detail_page) {
                i18n_key::REDIS_THIS_VALUE_IS_PAGED_ONLY_A_COMPLETE_VALUE_CAN_BE
            } else {
                i18n_key::REDIS_BINARY_OR_OVERSIZED_VALUES_ARE_READ_ONLY_IN_THIS_EDITOR
            };
            bar.child(
                div()
                    .id("redis-read-only")
                    .flex_shrink_0()
                    .tooltip(ui::hint(tr(reason)))
                    .child(tr(i18n_key::COMMON_READ_ONLY)),
            )
        }
    }

    fn value_pages(&self, info: &KeyInfo, cx: &mut Context<Self>) -> gpui::Div {
        let page = self.doc.detail_history.len() + 1;
        ui::dock_footer().h(px(34.))
            .child(div().id("redis-detail-page").flex_1().min_w_0().truncate()
                .tooltip(ui::hint(tr(i18n_key::REDIS_PAGES_REFLECT_LIVE_DATA_CONCURRENT_WRITES_MAY_CHANGE_RESULTS)))
                .child(rustterm::trf!(i18n_key::REDIS_PAGE_NUMBER, page = page)))
            .child(icon_button_with_reason("redis-prev-value", Icon::ChevronLeft, i18n_key::COMMON_PREVIOUS,
                self.disabled_reason().or(self.doc.detail_history.is_empty().then_some(i18n_key::COMMON_ALREADY_AT_THE_FIRST_PAGE)))
                .on_click(cx.listener(|this, _, _, cx| this.page_value(false, cx))))
            .child(icon_button_with_reason("redis-next-value", Icon::ChevronRight, i18n_key::COMMON_NEXT,
                self.disabled_reason().or(info.next.is_none().then_some(i18n_key::COMMON_ALREADY_AT_THE_LAST_PAGE)))
                .on_click(cx.listener(|this, _, _, cx| this.page_value(true, cx))))
    }
}

pub(super) fn empty(label: &'static str) -> gpui::Div {
    div()
        .flex_1()
        .min_h_0()
        .p_3()
        .text_color(rgb(ui::colors().muted))
        .child(tr(label))
}

pub(super) fn kind_color(kind: &KeyType) -> u32 {
    let colors = ui::colors();
    match kind {
        KeyType::Missing | KeyType::Unsupported => colors.muted,
        KeyType::String => colors.success,
        KeyType::Hash => colors.blue,
        KeyType::List => colors.warning,
        KeyType::Set => colors.pink,
        KeyType::ZSet => colors.accent,
        KeyType::Stream => colors.teal,
    }
}

pub(super) fn kind_label(kind: &KeyType) -> &'static str {
    match kind {
        KeyType::Missing => tr(i18n_key::REDIS_MISSING),
        KeyType::String => "String",
        KeyType::Hash => "Hash",
        KeyType::List => "List",
        KeyType::Set => "Set",
        KeyType::ZSet => "ZSet",
        KeyType::Stream => "Stream",
        KeyType::Unsupported => tr(i18n_key::REDIS_UNSUPPORTED),
    }
}
