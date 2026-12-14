use super::*;
use crate::app::text_input::MAX_INPUT_BYTES;

pub(super) struct TextPreview {
    path: String,
    pub(super) input: Entity<TextInput>,
    truncated: bool,
}

fn preview_excerpt(text: &str) -> (String, bool) {
    let end = text.floor_char_boundary(MAX_INPUT_BYTES);
    let mut body = text[..end].replace("\r\n", "\n").replace('\r', "\n");
    body.retain(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'));
    (body, end < text.len())
}

fn preview_input(text: &str, cx: &mut Context<TextInput>) -> TextInput {
    let mut input = TextInput::new("", false, cx);
    input.set_literal(true, cx);
    input.set_value(text, cx);
    input.select_prefix(0, cx);
    input.set_read_only(true, cx);
    input
}

impl FileTransferView {
    pub(super) fn preview_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.unavailable_reason(true).is_some() {
            return;
        }
        let entries = self.selected_entries();
        let [entry] = entries.as_slice() else { return };
        if entry.is_dir || entry.is_symlink {
            return;
        }
        let path = entry.path.clone();
        let client = self.client.clone();
        self.loading = true;
        self.error = None;
        self.notice = None;
        let generation = self.generation;
        let task = cx.background_executor().spawn(async move {
            let text = client.read_text(&path).await?;
            Ok::<_, SftpError>((path, preview_excerpt(&text)))
        });
        self.listing_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.closed || this.generation != generation {
                    return;
                }
                this.loading = false;
                match result {
                    Ok((path, (body, truncated))) => {
                        let input = cx.new(|cx| preview_input(&body, cx));
                        if !this.prompts.is_busy()
                            && !this.prompts.is_blocked()
                            && this.owns_focus(window, cx)
                        {
                            input.read(cx).focus(window);
                        }
                        this.preview = Some(TextPreview {
                            path,
                            input,
                            truncated,
                        });
                    }
                    Err(error) => {
                        this.error = Some(rustterm::i18n::Message::with_arg(
                            i18n_key::SFTP_COULD_NOT_PREVIEW_FILE_ERROR,
                            "error",
                            rustterm::i18n::Message::from_error(error),
                        ));
                        this.refresh_completed_uploads(cx);
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn close_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompts.is_blocked() {
            return;
        }
        self.preview = None;
        self.focus(window, cx);
        self.navigate_pending(cx);
        self.refresh_completed_uploads(cx);
        cx.notify();
    }

    pub(super) fn render_preview(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(preview) = &self.preview else {
            return div().into_any_element();
        };
        let input = preview.input.clone();
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(ui::colors().muted))
                            .id("preview-path")
                            .tooltip(ui::hint(escaped_name(&preview.path).into_owned()))
                            .child(escaped_name(&preview.path).into_owned()),
                    )
                    .child(
                        ui::icon_button("close-preview", Icon::Close, i18n_key::COMMON_CLOSE)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.close_preview(window, cx)),
                            ),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(preview.input.clone())
                    .child(
                        gpui::canvas(
                            move |bounds, _, cx| {
                                input.update(cx, |input, cx| {
                                    input.set_multiline_height(f32::from(bounds.size.height), cx)
                                });
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    ),
            )
            .when(preview.truncated, |body| {
                body.child(
                    div()
                        .text_color(rgb(ui::colors().muted))
                        .child(tr(i18n_key::SFTP_PREVIEW_TRUNCATED)),
                )
            })
            .when_some(self.error.as_ref(), |body, error| {
                body.child(
                    div()
                        .text_color(rgb(ui::colors().danger))
                        .child(error.render()),
                )
            })
            .when_some(self.notice.as_ref(), |body, notice| {
                body.child(
                    div()
                        .text_color(rgb(ui::colors().muted))
                        .child(notice.render()),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_preserves_line_breaks_and_caps_remote_bytes_at_a_character_boundary() {
        assert_eq!(preview_excerpt(""), (String::new(), false));
        assert_eq!(preview_excerpt("a\r\nb\rc\n"), ("a\nb\nc\n".into(), false));
        let prefix = "a".repeat(MAX_INPUT_BYTES - 1);
        assert_eq!(
            preview_excerpt(&format!("{prefix}界")),
            (prefix.clone(), true)
        );
        assert_eq!(
            preview_excerpt(&format!("{prefix}\r\n")),
            (format!("{prefix}\n"), true)
        );
    }

    #[gpui::test]
    fn preview_allows_copy_and_rejects_keyboard_paste_and_ime_edits(
        app: &mut gpui::TestAppContext,
    ) {
        let source = "name=数据库\nlog_level=debug";
        let (input, cx) = app.add_window_view(|_, cx| preview_input(source, cx));
        cx.update(|window, cx| {
            window.activate_window();
            input.read(cx).focus(window);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-a ctrl-c");
        cx.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some(source)
            );
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("replacement".into()));
        });
        cx.simulate_keystrokes("backspace ctrl-v enter");
        cx.simulate_input("改");
        cx.update(|_, cx| assert_eq!(input.read(cx).value(), source));
    }
}
