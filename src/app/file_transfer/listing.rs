use super::*;
use rustterm::session::sftp_filename_parts as filename_parts;
use ui::{
    file_sort::{self, Column, modified_time},
    speed_search,
};

struct SearchPreview {
    entry: navigation::SavedEntry,
    row: Option<usize>,
}

pub(super) enum SearchChange {
    Query,
    Listing,
    ScrolledPastPreview,
}

pub(super) struct FileSearch {
    pub(super) query: Entity<TextInput>,
    pub(super) matches: speed_search::FileMatches,
    preview: Option<SearchPreview>,
    origin: Option<navigation::ScrollPosition>,
    _subscriptions: Vec<Subscription>,
}

impl FileSearch {
    pub(super) fn new(window: &mut Window, cx: &mut Context<FileTransferView>) -> Self {
        let query = speed_search::file_input(cx, i18n_key::SFTP_INVALID_INPUT);
        let subscriptions = vec![
            cx.subscribe(&query, |this, _, event, cx| {
                this.first_click = None;
                if matches!(event, InputEvent::Changed) {
                    this.sync_file_search(SearchChange::Query, cx);
                }
            }),
            cx.observe(&query, |_, _, cx| cx.notify()),
            speed_search::on_leave(&query, window, cx, |view, cx| {
                // The panel menu borrows focus without choosing a file.
                if !view.panel_menu_open() {
                    view.cancel_file_search(cx);
                }
            }),
        ];
        Self {
            query,
            matches: Default::default(),
            preview: None,
            origin: None,
            _subscriptions: subscriptions,
        }
    }

    pub(super) fn current(&self) -> Option<usize> {
        self.preview.as_ref()?.row
    }

    pub(super) fn is_previewing(&self) -> bool {
        // The original selection is suspended even if the query has no matches.
        self.origin.is_some()
    }

    fn update_matches(&mut self, files: &[SftpEntry], query: &str, change: &SearchChange) {
        if !matches!(change, SearchChange::Query) {
            self.matches.clear();
        }
        self.matches.update(query, files.len(), |i| {
            files.get(i).map(|entry| entry.name.as_str())
        });
    }
}

pub(super) fn wide_listing(width: f32) -> bool {
    width >= 520.
}

impl FileTransferView {
    pub(super) fn cancel_file_search(&mut self, cx: &mut Context<Self>) {
        self.reset_search_preview();
        self.finish_file_search(cx);
    }

    /// An explicit row action keeps the viewport where the user acted.
    pub(super) fn finish_file_search(&mut self, cx: &mut Context<Self>) {
        self.search.origin = None;
        self.search.preview = None;
        self.search.matches.clear();
        // Even an empty field can have a pending paste or undo history.
        self.search.query.update(cx, |input, cx| input.clear(cx));
    }

    pub(super) fn reset_search_preview(&mut self) {
        self.search.preview = None;
        if let Some(origin) = self.search.origin.take() {
            self.restore_scroll(origin);
        }
    }

    pub(super) fn sync_file_search(&mut self, change: SearchChange, cx: &mut Context<Self>) {
        let query = self.search.query.read(cx).value();
        self.search.update_matches(&self.entries, query, &change);
        if query.is_empty() {
            self.reset_search_preview();
        } else {
            if self.search.origin.is_none() {
                self.search.origin = Some(self.scroll_position());
            }
            // Only a listing change can move the preview to another row.
            // If its entry vanished, wait for an edit or explicit navigation.
            if let Some(preview) = &mut self.search.preview
                && !matches!(change, SearchChange::Query)
            {
                preview.row = preview.row.and_then(|_| {
                    self.search
                        .matches
                        .rows()
                        .iter()
                        .copied()
                        .find(|&i| preview.entry.matches(&self.entries[i]))
                });
                if let Some(index) = preview.row
                    && !matches!(change, SearchChange::ScrolledPastPreview)
                {
                    self.scroll.scroll_to_item(index, ScrollStrategy::Center);
                }
            } else {
                let index = speed_search::preferred_match(
                    self.search.matches.rows(),
                    self.search.current().or(self.cursor),
                    query,
                    |i| self.entries.get(i).map(|entry| entry.name.as_str()),
                );
                self.preview_match(index);
            }
        }
        cx.notify();
    }

    pub(super) fn preview_match(&mut self, index: Option<usize>) {
        self.search.preview = index.map(|i| SearchPreview {
            entry: navigation::SavedEntry::capture(&self.entries[i]),
            row: Some(i),
        });
        if let Some(index) = index {
            self.scroll.scroll_to_item(index, ScrollStrategy::Center);
        }
    }

    fn sort_files(&mut self, column: Column, cx: &mut Context<Self>) {
        if self.loading() || self.mutating || self.prompt_pending || self.prompts.is_blocked() {
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        let position = self.listing_position();
        self.sort.select(column);
        self.sort.sort_entries(&mut self.entries);
        self.restore_position(position);
        self.sync_file_search(SearchChange::Listing, cx);
    }

    fn column_header(&self, column: Column, cx: &Context<Self>) -> AnyElement {
        file_sort::header(self.sort, column)
            .w_full()
            .on_click(cx.listener(move |this, _, _, cx| this.sort_files(column, cx)))
            .into_any_element()
    }

    pub(super) fn listing_header(&self, cx: &Context<Self>) -> gpui::Div {
        file_list_row(
            div(),
            self.column_header(Column::Name, cx),
            self.wide
                .then(|| tr(i18n_key::COMMON_TYPE).into_any_element()),
            Some((self.column_header(Column::Modified, cx), self.wide)),
            self.column_header(Column::Size, cx),
        )
        .map(|header| self.keep_editor_focus(header, cx))
        .pr(px(10. + ui::SCROLLBAR_WIDTH))
        .h(px(FILE_ROW_HEIGHT))
        .flex_shrink_0()
        .text_size(px(11.))
        .text_color(rgb(ui::colors().muted))
        .bg(rgb(ui::colors().raised))
    }

    pub(super) fn render_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let entry = &self.entries[index];
        let preview = self.search.current() == Some(index);
        let selected = preview || (!self.search.is_previewing() && self.selected.contains(&index));
        let generation = self.generation;
        let name = escaped_name(&entry.name).into_owned();
        let modified = entry.modified;
        let name_cell = filename_cell(&name, entry.is_dir, self.search.query.read(cx).value());
        let metadata = |value: String| {
            div()
                .text_color(rgb(ui::colors().muted))
                .text_size(px(11.))
                .child(value)
                .into_any_element()
        };
        file_list_row(
            ui::file_icons::marker(&entry.name, entry.is_dir, entry.is_symlink, cx),
            name_cell,
            self.wide.then(|| {
                let kind = if entry.is_symlink {
                    i18n_key::TERMINAL_LINK
                } else if entry.is_dir {
                    i18n_key::TERMINAL_FOLDER
                } else {
                    i18n_key::COMMON_FILE
                };
                metadata(tr(kind).into())
            }),
            (self.wide || self.sort.by_time()).then(|| {
                let date = div()
                    .debug_selector(|| "sftp-modified-time".into())
                    .child(metadata(modified_time(entry.modified, !self.wide)))
                    .into_any_element();
                (date, self.wide)
            }),
            metadata(if entry.is_dir {
                "—".into()
            } else {
                format_bytes(entry.size)
            }),
        )
        .id(("remote-file", index))
        .h(px(FILE_ROW_HEIGHT))
        .tooltip(move |_, cx| {
            cx.new(|_| {
                ui::Tooltip(format!(
                    "{name}\n{} {}",
                    tr(i18n_key::SFTP_MODIFIED),
                    modified_time(modified, false)
                ))
            })
            .into()
        })
        .when(self.loading(), |d| d.opacity(0.5))
        .when(selected, |d| d.bg(rgb(ui::colors().selected)))
        .when(preview, |row| {
            row.debug_selector(|| "sftp-search-preview".into())
                .relative()
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(px(2.))
                        .bg(rgb(ui::colors().accent)),
                )
        })
        .when(self.dropping_into(index), |row| {
            row.debug_selector(|| "sftp-drop-folder".into())
                .bg(rgb(ui::colors().selected))
                .text_color(rgb(ui::colors().accent))
        })
        .when(!self.dropping_into(index), |row| {
            row.hover(|s| s.bg(rgb(ui::colors().hover)))
        })
        .cursor_pointer()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event, window, cx| {
                this.row_mouse_down(index, generation, event, window, cx)
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                this.open_listing_menu(Some(index), generation, event.position, window, cx);
                window.prevent_default();
                cx.stop_propagation();
            }),
        )
        .into_any_element()
    }
}

fn filename_cell(name: &str, directory: bool, query: &str) -> gpui::Div {
    let (stem, extension) = filename_parts(name, directory);
    let matches = speed_search::match_ranges(name, query);
    let part = |text: &str, start: usize| {
        let end = start + text.len();
        let ranges = matches.iter().filter_map(|m| {
            let left = m.start.max(start);
            let right = m.end.min(end);
            (left < right).then(|| left - start..right - start)
        });
        speed_search::highlighted_ranges(text.to_owned(), ranges)
    };
    div()
        .flex()
        .min_w_0()
        .child(div().min_w_0().truncate().child(part(stem, 0)))
        .when(!extension.is_empty(), |d| {
            d.child(
                div()
                    .max_w(gpui::relative(0.5))
                    .flex_shrink_0()
                    .truncate()
                    .child(part(extension, stem.len())),
            )
        })
}

fn file_list_row(
    marker: impl IntoElement,
    name: impl IntoElement,
    kind: Option<AnyElement>,
    modified: Option<(AnyElement, bool)>,
    size: impl IntoElement,
) -> gpui::Div {
    div()
        .w_full()
        .min_w_0()
        .px(px(10.))
        .flex()
        .items_center()
        .gap(px(6.))
        .child(ui::file_icons::column(marker))
        .child(div().flex_1().min_w_0().overflow_hidden().child(name))
        .when_some(kind, |d, kind| {
            d.child(div().w(px(48.)).flex_shrink_0().truncate().child(kind))
        })
        .when_some(modified, |d, (date, wide)| {
            d.child(
                div()
                    .w(px(if wide { 114. } else { 76. }))
                    .flex_shrink_0()
                    .truncate()
                    .child(date),
            )
        })
        .child(
            div()
                .w(px(64.))
                .flex_shrink_0()
                .text_right()
                .truncate()
                .child(size),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use file_sort::FileSort;

    fn matching_files(files: &[SftpEntry], query: &str) -> Vec<usize> {
        let mut matches = speed_search::FileMatches::default();
        matches.update(query, files.len(), |i| {
            files.get(i).map(|e| e.name.as_str())
        });
        matches.rows().to_vec()
    }

    fn entry(name: &str, is_dir: bool, size: u64, modified: Option<u64>) -> SftpEntry {
        SftpEntry {
            name: name.into(),
            path: format!("/data/{name}"),
            is_dir,
            is_symlink: false,
            size,
            modified,
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn narrowing_file_search_reuses_candidates_until_the_listing_changes(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        navigation::finish_listing(&files, cx);
        files.update_in(cx, |view, window, cx| {
            view.entries = ["alpha", "delta", "log-1", "log-2"]
                .map(|name| entry(name, false, 1, None))
                .into();
            view.focus_handle(cx).focus(window, cx);
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_input("log-");
        cx.run_until_parked();
        files.read_with(cx, |view, _| assert_eq!(view.search.matches.rows(), [2, 3]));
        speed_search::SEARCH_VISITS.set(0);
        cx.simulate_input("2");
        cx.run_until_parked();
        files.read_with(cx, |view, _| assert_eq!(view.search.matches.rows(), [3]));
        assert_eq!(speed_search::SEARCH_VISITS.get(), 2);
        cx.simulate_keystrokes("backspace");
        cx.run_until_parked();
        files.update_in(cx, |view, _, cx| {
            assert_eq!(view.search.matches.rows(), [2, 3]);
            view.entries = vec![entry("LOG-2", false, 1, None)];
            view.sync_file_search(SearchChange::ScrolledPastPreview, cx);
            assert_eq!(view.search.matches.rows(), [0]);
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn enter_rejects_a_batch_with_a_symlink_but_can_download_a_search_match(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        navigation::finish_listing(&files, cx);
        files.update_in(cx, |view, window, cx| {
            let mut link = entry("link", false, 0, None);
            link.is_symlink = true;
            view.entries = vec![link, entry("report.txt", false, 10, None)];
            view.focus_handle(cx).focus(window, cx);
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-a enter");
        files.read_with(cx, |view, _| {
            assert!(view.visible_error().is_some());
            assert!(!view.prompt_pending);
            assert!(view.queue.rows.is_empty());
        });
        cx.simulate_input("report");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("picker-filename").is_some());
        cx.simulate_keystrokes("escape");
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn file_search_pages_preserve_the_original_sftp_selection(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        navigation::finish_listing(&files, cx);
        files.update_in(cx, |view, window, cx| {
            view.entries = (0..100)
                .map(|i| entry(&format!("file-{i:02}.log"), false, 1, None))
                .collect();
            view.focus_handle(cx).focus(window, cx);
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("home shift-down");
        cx.simulate_input("log");
        cx.run_until_parked();
        let current =
            |cx: &gpui::VisualTestContext| files.read_with(cx, |view, _| view.search.current());
        assert_eq!(current(cx), Some(1));
        cx.simulate_keystrokes("pagedown");
        assert!(current(cx).is_some_and(|i| i > 2 && i < 99));
        cx.simulate_keystrokes("pageup pageup");
        assert_eq!(current(cx), Some(0));
        cx.simulate_keystrokes("escape");
        files.read_with(cx, |view, _| {
            assert_eq!(view.selected, BTreeSet::from([0, 1]));
            assert_eq!((view.anchor, view.cursor), (Some(0), Some(1)));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn file_search_refresh_finds_new_remote_files_without_retyping_the_query(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (server, files) = test_support::open_files(&ws, dir.path(), cx);
        navigation::finish_listing(&files, cx);
        files.update_in(cx, |view, window, cx| {
            view.focus_handle(cx).focus(window, cx)
        });
        cx.simulate_input("new-folder");
        let client = files.read_with(cx, |view, _| view.client.clone());
        server
            .block_on(client.mkdir("/srv/build/new-folder"))
            .unwrap();
        cx.simulate_keystrokes("f5");
        navigation::finish_listing(&files, cx);
        files.read_with(cx, |view, cx| {
            assert_eq!(view.search.query.read(cx).value(), "new-folder");
            assert_eq!(view.search.current(), Some(0));
            assert!(view.selected.is_empty());
        });
        cx.simulate_keystrokes("enter");
        navigation::finish_listing(&files, cx);
        files.read_with(cx, |view, _| {
            assert_eq!(view.directory, "/srv/build/new-folder")
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn cancelling_file_search_restores_multi_selection_anchor_and_scroll(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        navigation::finish_listing(&files, cx);
        files.update_in(cx, |view, window, cx| {
            view.entries = (0..100)
                .map(|i| entry(&format!("file-{i:02}.log"), false, 1, None))
                .collect();
            view.focus_handle(cx).focus(window, cx);
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("end shift-up shift-up");
        cx.run_until_parked();
        let original = files.read_with(cx, |view, _| {
            assert_eq!(view.selected, BTreeSet::from([97, 98, 99]));
            view.scroll.0.borrow().base_handle.offset()
        });
        assert!(original.y < px(0.));
        for (query, cancel) in [
            ("file-00", "escape"),
            ("missing", "escape"),
            ("x", "backspace"),
            ("file-00", "blur"),
            ("missing", "blur"),
        ] {
            cx.simulate_input(query);
            cx.run_until_parked();
            files.read_with(cx, |view, _| {
                assert_eq!(view.search.current(), (query == "file-00").then_some(0));
                assert_eq!(view.selected, BTreeSet::from([97, 98, 99]));
                assert_eq!((view.cursor, view.anchor), (Some(97), Some(99)));
            });
            if cancel == "blur" {
                cx.update(|window, cx| window.blur(cx));
                cx.run_until_parked();
                files.update_in(cx, |view, window, cx| {
                    view.focus_handle(cx).focus(window, cx)
                });
            } else {
                cx.simulate_keystrokes(cancel);
            }
            cx.run_until_parked();
            files.read_with(cx, |view, _| {
                assert_eq!(view.selected, BTreeSet::from([97, 98, 99]));
                assert_eq!((view.cursor, view.anchor), (Some(97), Some(99)));
                assert_eq!(view.scroll.0.borrow().base_handle.offset(), original);
            });
        }
        cx.simulate_keystrokes("shift-down");
        files.read_with(cx, |view, _| {
            assert_eq!(view.selected, BTreeSet::from([98, 99]))
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn sftp_footer_tracks_the_actionable_search_hit_and_restores_the_batch(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        navigation::finish_listing(&files, cx);
        files.update_in(cx, |view, window, cx| {
            view.entries = vec![
                entry("alpha", false, 1, None),
                entry("beta", false, 1, None),
                entry("log", false, 1, Some(1_700_000_000)),
            ];
            view.focus_handle(cx).focus(window, cx);
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("home shift-down");
        assert!(cx.debug_bounds("sftp-selected-count-2").is_some());
        cx.simulate_input("log");
        assert!(cx.debug_bounds("sftp-search-preview").is_some());
        assert!(cx.debug_bounds("sftp-selected-count-1").is_some());
        assert!(cx.debug_bounds("sftp-selection-modified").is_some());
        cx.simulate_input("x");
        assert!(cx.debug_bounds("sftp-selected-count-0").is_some());
        assert!(cx.debug_bounds("sftp-selection-modified").is_none());
        cx.simulate_keystrokes("escape ctrl-c");
        assert!(cx.debug_bounds("sftp-selected-count-2").is_some());
        assert!(cx.debug_bounds("sftp-selection-modified").is_none());
        let paths = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(paths.as_deref(), Some("/data/alpha\n/data/beta"));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn file_search_preview_respects_mouse_ranges_menu_targets_and_rehosting(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        navigation::finish_listing(&files, cx);
        files.update_in(cx, |view, window, cx| {
            view.entries = ["alpha", "beta", "gamma", "log-1", "log-2"]
                .map(|name| entry(name, false, 1, None))
                .to_vec();
            view.focus_handle(cx).focus(window, cx);
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("home shift-down");
        cx.simulate_input("log");
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        let preview = cx.debug_bounds("sftp-search-preview").unwrap();
        cx.simulate_click(preview.center(), gpui::Modifiers::control());
        files.read_with(cx, |view, _| {
            assert_eq!(view.selected, BTreeSet::from([0, 1, 4]))
        });
        cx.simulate_input("beta");
        cx.run_until_parked();
        let preview = cx.debug_bounds("sftp-search-preview").unwrap();
        cx.simulate_click(preview.center(), gpui::Modifiers::shift());
        files.read_with(cx, |view, _| {
            assert_eq!(view.selected, BTreeSet::from([1, 2, 3, 4]))
        });
        cx.simulate_input("missing");
        cx.simulate_keystrokes("enter shift-f10");
        files.read_with(cx, |view, _| {
            assert!(view.menu.is_none());
            assert!(!view.prompt_pending);
        });
        cx.simulate_keystrokes("escape");
        cx.simulate_input("alpha");
        files.update_in(cx, |view, window, cx| {
            view.rehost(&Default::default(), window, cx);
            view.focus_handle(cx).focus(window, cx);
            assert_eq!(view.selected, BTreeSet::from([1, 2, 3, 4]));
            assert!(view.search.current().is_none());
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_input("alpha");
        cx.simulate_keystrokes("shift-f10");
        files.read_with(cx, |view, _| {
            assert!(view.menu.is_some());
            assert_eq!(view.selected, BTreeSet::from([0]));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn sftp_upload_refresh_keeps_sort_changes_made_during_the_read(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (server, files) = test_support::open_files(&ws, dir.path(), cx);
        navigation::finish_listing(&files, cx);
        let client = files.read_with(cx, |view, _| view.client.clone());
        for folder in ["item-2", "item-10"] {
            server
                .block_on(client.mkdir(&format!("/srv/build/{folder}")))
                .unwrap();
        }
        files.update_in(cx, |view, _, cx| {
            view.queue.uploaded_paths.insert("/srv/build/item-2".into());
            view.refresh_completed_uploads(cx);
            assert!(view.listing_task.is_some());
            view.sort_files(Column::Name, cx);
        });
        navigation::finish_listing(&files, cx);
        files.read_with(cx, |view, _| {
            assert_eq!(
                view.entries
                    .iter()
                    .filter(|entry| entry.is_dir)
                    .map(|e| &*e.name)
                    .collect::<Vec<_>>(),
                ["item-10", "item-2"]
            );
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn file_headers_sort_by_time_in_the_default_sftp_dock_and_keep_the_anchor(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        navigation::finish_listing(&files, cx);
        files.update_in(cx, |view, _, cx| {
            assert!(!view.wide);
            view.entries = vec![
                entry("a.log", false, 11, Some(100)),
                entry("b.log", false, 10, Some(200)),
                entry("c.log", false, 12, Some(300)),
                entry("unknown.log", false, 13, None),
            ];
            cx.notify();
        });
        cx.run_until_parked();
        let list = cx.debug_bounds("sftp-drop-zone").unwrap();
        let row = |index: f32| {
            gpui::point(
                list.center().x,
                list.top() + px((index + 0.5) * FILE_ROW_HEIGHT),
            )
        };
        cx.simulate_click(row(0.), Default::default());
        let modified = cx
            .debug_bounds("sort-modified")
            .expect("sort by time in the narrow dock");
        cx.simulate_click(modified.center(), Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("sort-descending").is_some());
        assert!(cx.debug_bounds("sftp-modified-time").is_some());
        files.read_with(cx, |view, _| {
            assert_eq!(view.entries[0].name, "c.log");
            assert_eq!(view.selected_entries()[0].path, "/data/a.log");
        });
        cx.simulate_click(row(1.), gpui::Modifiers::shift());
        cx.simulate_click(modified.center(), Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("sort-ascending").is_some());
        files.read_with(cx, |view, _| {
            let paths = view
                .selected_entries()
                .into_iter()
                .map(|entry| entry.path)
                .collect::<Vec<_>>();
            assert_eq!(paths, ["/data/a.log", "/data/b.log"]);
            assert_eq!(view.entries.last().unwrap().name, "unknown.log");
        });
    }

    #[test]
    fn file_search_starts_at_the_cursor_and_cycles_through_loaded_names() {
        let files = [
            entry("Nginx", true, 0, None),
            entry("other", false, 0, None),
            entry("旧-nginx.conf", false, 0, None),
            entry("报告", false, 0, None),
        ];
        let preferred = |query, cursor| {
            let hits = matching_files(&files, query);
            assert_eq!(hits, [0, 2]);
            speed_search::preferred_match(&hits, Some(cursor), query, |i| Some(&files[i].name))
        };
        assert_eq!(preferred("NG", 1), Some(2));
        assert_eq!(preferred("NG", 2), Some(2));
        assert_eq!(preferred("NG", 3), Some(0));
        assert_eq!(preferred("NGINX", 1), Some(0));
        assert_eq!(matching_files(&files, "报告"), [3]);
        assert!(matching_files(&files, "/data").is_empty());
        assert!(matching_files(&files, "").is_empty());
    }

    #[test]
    fn a_filename_match_always_highlights_the_text_that_matched() {
        let files = [entry("ΟΣ.log", false, 0, None)];
        assert_eq!(matching_files(&files, "ΟΣ"), [0]);
        assert_eq!(speed_search::match_ranges(&files[0].name, "ΟΣ"), vec![0..4]);
        let files = [entry("log\nold.txt", false, 0, None)];
        assert_eq!(matching_files(&files, r"log\nold"), [0]);
    }

    #[test]
    fn sftp_orders_numbered_files_by_value_even_when_sizes_tie() {
        let mut files = [
            entry("Log-2.txt", false, 10, None),
            entry("log-10.txt", false, 10, None),
            entry("log-1.txt", false, 10, None),
            entry("z", true, 0, None),
        ];
        let mut sort = FileSort::default();
        for (column, names) in [
            (Column::Name, ["z", "log-10.txt", "Log-2.txt", "log-1.txt"]),
            (Column::Name, ["z", "log-1.txt", "Log-2.txt", "log-10.txt"]),
            (Column::Size, ["z", "log-1.txt", "Log-2.txt", "log-10.txt"]),
        ] {
            sort.select(column);
            sort.sort_entries(&mut files);
            assert_eq!(files.each_ref().map(|entry| entry.name.as_str()), names);
        }
    }

    #[test]
    fn sorting_keeps_folders_first_and_missing_timestamps_last_in_both_directions() {
        let mut files = [
            entry("b", false, 20, None),
            entry("a", false, 10, Some(42)),
            entry("c", false, 3, Some(50)),
            entry("logs", true, 0, None),
        ];
        let mut sort = FileSort::default();
        for (column, names) in [
            (Column::Size, ["logs", "b", "a", "c"]),
            (Column::Size, ["logs", "c", "a", "b"]),
            (Column::Modified, ["logs", "c", "a", "b"]),
            (Column::Modified, ["logs", "a", "c", "b"]),
            (Column::Name, ["logs", "a", "b", "c"]),
            (Column::Name, ["logs", "c", "b", "a"]),
        ] {
            sort.select(column);
            sort.sort_entries(&mut files);
            assert_eq!(files.each_ref().map(|entry| entry.name.as_str()), names);
        }
    }

    #[test]
    fn narrow_rows_preserve_file_extensions_including_compound_archives() {
        assert!(!wide_listing(360.));
        assert!(wide_listing(640.));
        for (name, expected) in [
            ("报告-final.json", ("报告-final", ".json")),
            ("backup.TAR.GZ", ("backup", ".TAR.GZ")),
            (".bashrc", (".bashrc", "")),
            ("name.", ("name.", "")),
        ] {
            assert_eq!(filename_parts(name, false), expected);
            assert_eq!(filename_parts(name, true), (name, ""));
        }
    }
}
