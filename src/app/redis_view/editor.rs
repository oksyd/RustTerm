use super::editing::EditSurface;
use super::*;
use crate::app::ui::{
    ButtonStyle, Icon, choice_button, icon_button_with_reason, styled_icon_button,
    text_button_with_reason,
};
use gpui::{AnyElement, div, prelude::*, px, rgb};

impl RedisView {
    pub(super) fn render_editor(&self, editor: &Editor, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(self.editor_title(editor))
            .child(self.editor_fields(editor, cx))
            .child(self.editor_actions(None, cx))
            .into_any_element()
    }

    /// Reserve one 32px row and TextInput's 80px minimum editor, even in a
    /// minimum-height split. Drop the column labels before clipping the caret.
    pub(super) fn compact_value_editor(&self) -> bool {
        self.doc
            .editor
            .as_ref()
            .is_some_and(|e| e.action.surface() == EditSurface::Value)
            && self.key_pane_height() < 242.
    }

    pub(super) fn value_editor(&self, editor: &Editor, cx: &mut Context<Self>) -> gpui::Div {
        let score = matches!(editor.action, EditAction::ZSet(Some(_)));
        let compact = self.compact_value_editor();
        let context = if matches!(editor.action, EditAction::String) {
            Some(tr(editor.hint()).to_owned())
        } else {
            self.doc
                .selected_row
                .and_then(|row| self.entry_context(&self.doc.info.as_ref()?.data, row))
        };
        let mut pane = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(if compact { 68. } else { 88. }))
            .min_w_0()
            .when(!matches!(editor.action, EditAction::String), |d| {
                d.max_h(px(260.))
                    .border_t_1()
                    .border_color(rgb(ui::colors().border))
            });
        if score {
            pane = pane.max_h(px(94.)).child(
                ui::dock_toolbar()
                    .h(px(if compact { 32. } else { 46. }))
                    .child(tr(i18n_key::REDIS_SCORE))
                    .child(div().flex_1().min_w_0().child(editor.extra.clone())),
            );
        } else {
            pane = match editor.encoding {
                value::EditEncoding::Text if compact => pane,
                value::EditEncoding::Text => pane.min_h(px(140.)),
                value::EditEncoding::Escaped => pane.max_h(px(98.)),
            }
            .child(value_input(editor.value.clone(), compact));
        }
        pane.child(self.editor_actions(context, cx))
    }

    fn editor_title(&self, editor: &Editor) -> gpui::Div {
        let creating = matches!(editor.action, EditAction::Create(_));
        let title = match editor.action {
            EditAction::Create(_) => i18n_key::REDIS_CREATE_KEY,
            EditAction::Hash(None) => i18n_key::REDIS_ADD_FIELD,
            _ => i18n_key::REDIS_ADD_ENTRY,
        };
        ui::dock_toolbar()
            .gap_3()
            .border_b_1()
            .border_color(rgb(ui::colors().border))
            .child(
                div()
                    .flex_shrink_0()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(tr(title)),
            )
            .when(!creating, |d| {
                d.when_some(self.doc.selected_key.as_ref(), |d, key| {
                    d.child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .font_family(ui::MONOSPACE_FONT)
                            .child(browser::key_name("redis-editor-key", key)),
                    )
                })
            })
    }

    fn editor_actions(&self, context: Option<String>, cx: &mut Context<Self>) -> gpui::Div {
        ui::dock_toolbar()
            .h(px(if self.compact_value_editor() {
                34.
            } else {
                42.
            }))
            .justify_end()
            .border_t_1()
            .border_color(rgb(ui::colors().border))
            .when_some(context, |d, label| {
                d.child(
                    div()
                        .id("redis-edit-target")
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(rgb(ui::colors().muted))
                        .tooltip(ui::hint(label.clone()))
                        .child(label),
                )
            })
            .children(self.success_feedback(true))
            .child(self.edit_buttons(false, cx))
    }

    pub(super) fn edit_buttons(&self, inline: bool, cx: &mut Context<Self>) -> gpui::Div {
        let pending = self
            .busy
            .map(|_| i18n_key::COMMON_WAIT_FOR_THE_CURRENT_REDIS_REQUEST_TO_FINISH);
        let button = |id: &'static str, glyph, label, style, reason: Option<&'static str>| {
            let control = if !inline {
                text_button_with_reason(id, label, style, reason)
            } else if reason.is_some() {
                icon_button_with_reason(id, glyph, label, reason)
            } else {
                styled_icon_button(id, glyph, label, style)
            };
            control.debug_selector(move || id.into())
        };
        let actions = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(if inline { 4. } else { 8. }))
            .child(
                button(
                    "redis-cancel-edit",
                    Icon::Close,
                    i18n_key::COMMON_CANCEL,
                    ButtonStyle::Neutral,
                    pending,
                )
                .on_click(cx.listener(|this, _, window, cx| this.cancel_editor(window, cx))),
            );
        if self.is_running() {
            actions.child(
                button(
                    "redis-save-edit",
                    Icon::Check,
                    i18n_key::COMMON_SAVE,
                    ButtonStyle::Primary,
                    self.save_blocker(cx),
                )
                .on_click(cx.listener(|this, _, _, cx| this.save_editor(cx))),
            )
        } else {
            actions.child(
                button(
                    "redis-reconnect-edit",
                    Icon::Refresh,
                    i18n_key::COMMON_RECONNECT,
                    ButtonStyle::Primary,
                    pending,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if !this.is_running() {
                        cx.emit(PaneEvent::Reconnect(this.index));
                    }
                })),
            )
        }
    }

    pub(super) fn encoding_choices(&self, editor: &Editor, cx: &mut Context<Self>) -> gpui::Div {
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .children(
                [
                    (value::EditEncoding::Text, i18n_key::REDIS_TEXT),
                    (value::EditEncoding::Escaped, i18n_key::REDIS_ESCAPED_TEXT),
                ]
                .into_iter()
                .enumerate()
                .map(|(index, (encoding, label))| {
                    choice_button(
                        ("redis-editor-encoding", index),
                        label,
                        editor.encoding == encoding,
                        self.busy.is_none(),
                    )
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.set_edit_encoding(encoding, cx)),
                    )
                }),
            )
    }

    fn editor_fields(&self, editor: &Editor, cx: &mut Context<Self>) -> AnyElement {
        let mut form = div()
            .id("redis-editor")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .map(ui::preserve_scroll_axes)
            .p_3()
            .flex()
            .flex_col()
            .gap_3();
        let editing = self.busy.is_none();
        if let EditAction::Create(kind) = editor.action {
            form = form.child(
                div().flex().flex_shrink_0().flex_wrap().gap_1().children(
                    DataKind::ALL
                        .into_iter()
                        .enumerate()
                        .map(|(index, option)| {
                            choice_button(
                                ("redis-kind", index),
                                option.name(),
                                option == kind,
                                editing,
                            )
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.set_edit_kind(option, cx)),
                            )
                        }),
                ),
            );
        }
        let escaped = editor.encoding == value::EditEncoding::Escaped;
        form = form.child(self.encoding_choices(editor, cx));
        if matches!(editor.action, EditAction::Create(_)) {
            form = form.child(field(
                if escaped {
                    i18n_key::REDIS_KEY_AS_JSON_STRING
                } else {
                    i18n_key::REDIS_KEY
                },
                editor.name.clone(),
            ));
        }
        let extra_label = match &editor.action {
            EditAction::Create(DataKind::Hash | DataKind::Stream)
            | EditAction::Hash(None)
            | EditAction::Stream => Some(if escaped {
                i18n_key::REDIS_FIELD_AS_JSON_STRING
            } else {
                i18n_key::REDIS_FIELD
            }),
            EditAction::Create(DataKind::ZSet) | EditAction::ZSet(_) => Some(i18n_key::REDIS_SCORE),
            _ => None,
        };
        if let Some(label) = extra_label {
            form = form.child(field(label, editor.extra.clone()));
        }
        form = form
            .child(field(
                if escaped {
                    i18n_key::REDIS_VALUE_AS_JSON_STRING
                } else {
                    i18n_key::CONNECTIONS_VALUE
                },
                editor.value.clone(),
            ))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(ui::colors().muted))
                    .child(tr(editor.hint())),
            );
        ui::scrollable(form, None).into_any_element()
    }
}

impl Editor {
    pub(super) fn hint(&self) -> &'static str {
        if self.encoding == value::EditEncoding::Escaped {
            i18n_key::REDIS_JSON_STRINGS_PRESERVE_NEWLINES_AND_CONTROL_CHARACTERS_EXAMPLE_HELLO_NWORLD
        } else if matches!(self.action, EditAction::Rename) {
            i18n_key::REDIS_ENTER_THE_KEY_NAME_DIRECTLY_WITHOUT_EXTRA_QUOTES
        } else {
            i18n_key::REDIS_ENTER_INSERTS_A_NEWLINE_CTRL_ENTER_SAVES
        }
    }
}

fn value_input(input: Entity<TextInput>, compact: bool) -> impl IntoElement {
    let measure = gpui::canvas(
        {
            let input = input.clone();
            move |bounds, _, cx| {
                input.update(cx, |input, cx| {
                    input.set_multiline_height(f32::from(bounds.size.height), cx);
                });
            }
        },
        |_, _, _, _| {},
    );
    div()
        .id("redis-inline-content")
        .relative()
        .flex_1()
        .min_h_0()
        .mx_3()
        .when(!compact, |d| d.my_2())
        .font_family(ui::MONOSPACE_FONT)
        .debug_selector(|| "redis-inline-value".into())
        .overflow_y_scroll()
        .map(ui::preserve_scroll_axes)
        .child(input)
        .child(measure.absolute().size_full())
}

fn field(label: &'static str, input: Entity<TextInput>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap(px(4.))
        .child(
            div()
                .text_size(px(12.))
                .text_color(rgb(ui::colors().muted))
                .child(tr(label)),
        )
        .child(input)
        .into_any_element()
}
