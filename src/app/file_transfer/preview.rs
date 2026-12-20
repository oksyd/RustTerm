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

impl FileTransferView {
    pub(super) fn preview_selected(&mut self, cx: &mut Context<Self>) {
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
        let task = cx.background_executor().spawn(async move {
            let text = client.read_text(&path).await?;
            Ok::<_, SftpError>((path, preview_excerpt(&text)))
        });
        self.await_listing(task, cx, |this, result, window, cx| match result {
            Ok((path, (body, truncated))) => {
                let input = cx.new(|cx| TextInput::read_only_preview(&body, cx));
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
        });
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
}

impl TextPreview {
    pub(super) fn header(&self, cx: &Context<FileTransferView>) -> gpui::Div {
        let path = escaped_name(&self.path).into_owned();
        div()
            .flex()
            .items_center()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(
                ui::icon_button(
                    "close-preview",
                    Icon::ChevronLeft,
                    i18n_key::SFTP_BACK_TO_FILES,
                )
                .on_click(cx.listener(|this, _, window, cx| this.close_preview(window, cx))),
            )
            .child(
                div()
                    .id("preview-path")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .tooltip(ui::hint(path.clone()))
                    .child(path),
            )
            .when(self.truncated, |header| {
                header.child(
                    div()
                        .id("preview-truncated")
                        .debug_selector(|| "preview-truncated".into())
                        .flex_shrink_0()
                        .text_size(px(ui::metrics::CAPTION))
                        .text_color(rgb(ui::colors().muted))
                        .tooltip(ui::hint(tr(i18n_key::SFTP_PREVIEW_TRUNCATED)))
                        .child(tr(i18n_key::SFTP_PREVIEW_LIMIT)),
                )
            })
    }

    pub(super) fn render(&self, panel: gpui::Stateful<gpui::Div>) -> gpui::Stateful<gpui::Div> {
        let input = self.input.clone();
        panel.child(
            div()
                .debug_selector(|| "sftp-preview-content".into())
                .relative()
                .flex_1()
                .min_h(px(80.))
                .m_2()
                .overflow_hidden()
                .child(self.input.clone())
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
        let (input, cx) = app.add_window_view(|_, cx| TextInput::read_only_preview(source, cx));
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

#[cfg(all(test, target_os = "linux"))]
mod transfer_tests {
    use super::super::navigation::finish_listing;
    use super::*;
    use crate::app::workspace::test_support;
    fn open_preview(
        files: &Entity<FileTransferView>,
        cx: &mut gpui::VisualTestContext,
        truncated: bool,
    ) -> Entity<TextInput> {
        // The in-process SFTP fixture serves metadata but not file contents.
        files.update_in(cx, |view, window, cx| {
            let input =
                cx.new(|cx| TextInput::read_only_preview("saved selection\nsecond line", cx));
            input.update(cx, |input, cx| input.select_prefix(5, cx));
            input.read(cx).focus(window);
            view.preview = Some(TextPreview {
                path: "/data/report.txt".into(),
                input: input.clone(),
                truncated,
            });
            cx.notify();
            input
        })
    }

    #[gpui::test]
    fn preview_keeps_the_exact_transfer_reachable_from_the_status_bar(
        app: &mut gpui::TestAppContext,
    ) {
        let (dir, ws, cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        files.update_in(cx, |view, _, cx| {
            view.reveal_path("/data/report.txt".into(), cx)
        });
        finish_listing(&files, cx);
        files.update_in(cx, |view, _, cx| {
            let jobs = (0..8)
                .map(|n| TransferJob {
                    name: format!("job-{n}"),
                    local: LocalTarget::Ready(dir.path().join(format!("job-{n}"))),
                    remote: format!("/other/job-{n}"),
                    direction: Direction::Upload,
                })
                .collect();
            assert!(view.queue.enqueue(jobs, SftpConflictPolicy::Skip));
            cx.emit(FileTransferEvent::Updated);
            cx.notify();
        });
        let preview = open_preview(&files, cx, false);
        cx.simulate_resize(gpui::size(px(960.), px(460.)));
        cx.run_until_parked();
        for _ in 0..2 {
            let badge = cx.debug_bounds("background-transfers").unwrap();
            cx.simulate_click(badge.center(), Default::default());
            cx.run_until_parked();
            cx.simulate_keystrokes("end enter");
            cx.run_until_parked();
            let target = cx
                .debug_bounds("revealed-file-transfer-7")
                .expect("opening a transfer while previewing must show the requested row");
            let editor = cx.debug_bounds("sftp-preview-content").unwrap();
            assert!(editor.size.height >= px(80.) && editor.bottom() <= target.top());
            assert!(target.bottom() <= badge.top());
            let toggle = cx.debug_bounds("toggle-file-transfers").unwrap();
            cx.simulate_click(toggle.center(), Default::default());
            cx.run_until_parked();
            assert!(
                cx.debug_bounds("sftp-preview-content").unwrap().size.height > editor.size.height
            );
            files.read_with(cx, |view, cx| {
                assert_eq!(view.preview.as_ref().unwrap().input, preview);
                assert_eq!(preview.read(cx).selected_text(), Some("saved"));
            });
        }
        let toggle = cx.debug_bounds("toggle-file-transfers").unwrap();
        cx.simulate_click(toggle.center(), Default::default());
        cx.run_until_parked();
        let cancel = cx.debug_bounds("cancel-transfer-7").unwrap();
        cx.simulate_click(cancel.center(), Default::default());
        cx.run_until_parked();
        files.read_with(cx, |view, _| {
            assert!(matches!(
                view.queue.rows[7].progress.state,
                SftpTransferState::Cancelled
            ));
            assert!(
                view.queue.rows[..7]
                    .iter()
                    .all(|r| matches!(r.progress.state, SftpTransferState::Queued))
            );
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        files.read_with(cx, |view, _| {
            assert!(view.preview.is_none());
            assert_eq!(view.selected_entries()[0].path, "/data/report.txt");
        });
    }

    #[gpui::test]
    fn preview_keeps_collision_decisions_visible_in_a_short_window(app: &mut gpui::TestAppContext) {
        let (dir, ws, cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        let source = dir.path().join("report.txt");
        std::fs::write(&source, b"report").unwrap();
        files.update_in(cx, |view, _, cx| {
            view.enqueue_upload("/data".into(), &vec![source; 6], cx)
        });
        let preview = open_preview(&files, cx, true);
        cx.simulate_resize(gpui::size(px(960.), px(460.)));
        cx.run_until_parked();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while files.update_in(cx, |view, _, cx| {
            view.poll_transfers(cx);
            view.pending_conflict().is_none()
        }) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        cx.run_until_parked();
        let skip = cx
            .debug_bounds("sftp-conflict-skip")
            .expect("a preview must not hide a collision");
        let editor = cx.debug_bounds("sftp-preview-content").unwrap();
        let limit = cx.debug_bounds("preview-truncated").unwrap();
        assert!(limit.bottom() <= editor.top());
        assert!(
            editor.size.height >= px(80.) && editor.bottom() <= skip.top(),
            "{editor:?} {skip:?}"
        );
        let badge = cx.debug_bounds("background-transfers").unwrap();
        cx.simulate_click(badge.center(), Default::default());
        cx.run_until_parked();
        cx.simulate_keystrokes("end enter");
        cx.run_until_parked();
        let target = cx.debug_bounds("revealed-file-transfer-5").unwrap();
        assert!(
            target.top() >= skip.bottom() && target.bottom() <= badge.top(),
            "{target:?} vs {skip:?} {badge:?}"
        );
        let toggle = cx.debug_bounds("toggle-file-transfers").unwrap();
        cx.simulate_click(toggle.center(), Default::default());
        cx.run_until_parked();
        let apply = cx.debug_bounds("sftp-conflict-apply").unwrap();
        cx.simulate_click(apply.center(), Default::default());
        cx.run_until_parked();
        let skip = cx.debug_bounds("sftp-conflict-skip").unwrap();
        cx.simulate_click(skip.center(), Default::default());
        while files.update_in(cx, |view, _, cx| view.poll_transfers(cx)) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        files.read_with(cx, |view, _| {
            assert_eq!(view.preview.as_ref().unwrap().input, preview);
            assert!(view.queue.rows.iter().all(|row| row.progress.state
                == SftpTransferState::Completed(SftpTransferOutcome::Skipped)));
        });
    }

    #[gpui::test]
    fn download_naming_returns_to_the_open_preview_without_losing_selection(
        app: &mut gpui::TestAppContext,
    ) {
        let (dir, ws, cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        let preview = open_preview(&files, cx, false);
        files.update_in(cx, |view, _, cx| {
            let job = TransferJob {
                name: "notes".into(),
                local: LocalTarget::NeedsName {
                    directory: dir.path().into(),
                    is_dir: false,
                },
                remote: "/data/notes".into(),
                direction: Direction::Download,
            };
            assert!(view.queue.enqueue(vec![job], SftpConflictPolicy::Skip));
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("skip-download-0").is_some());
        let name = cx
            .debug_bounds("name-download-0")
            .expect("name this download while reading");
        cx.simulate_click(name.center(), Default::default());
        cx.run_until_parked();
        files.update_in(cx, |view, window, cx| {
            assert!(matches!(
                view.editor.as_ref().unwrap().action,
                NameAction::Download { id: 0, .. }
            ));
            assert!(
                view.editor
                    .as_ref()
                    .unwrap()
                    .input
                    .read(cx)
                    .focus_handle()
                    .is_focused(window)
            );
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        files.update_in(cx, |view, window, cx| {
            assert!(view.editor.is_none());
            assert_eq!(view.preview.as_ref().unwrap().input, preview);
            assert_eq!(preview.read(cx).selected_text(), Some("saved"));
            assert!(preview.read(cx).focus_handle().is_focused(window));
        });
    }
}
