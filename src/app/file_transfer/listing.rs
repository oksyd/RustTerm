use super::*;
use rustterm::session::sftp_filename_parts as filename_parts;
use ui::{
    file_sort::{Column, FileKey, FileSort, modified_time},
    speed_search::{self, nearest_match},
};

pub(super) struct FileSearch {
    pub(super) query: Entity<TextInput>,
    pub(super) matches: Vec<usize>,
    origin: Option<navigation::ListingPosition>,
    _subscriptions: Vec<Subscription>,
}

impl FileSearch {
    pub(super) fn new(window: &mut Window, cx: &mut Context<FileTransferView>) -> Self {
        let query = speed_search::input(cx);
        let subscriptions = vec![
            cx.subscribe(&query, |this, _, event, cx| {
                if matches!(event, InputEvent::Changed) {
                    this.update_file_matches(cx);
                }
            }),
            cx.observe(&query, |_, _, cx| cx.notify()),
            cx.on_blur(&query.read(cx).focus_handle(), window, |this, _, cx| {
                this.clear_file_search(cx)
            }),
        ];
        Self {
            query,
            matches: Vec::new(),
            origin: None,
            _subscriptions: subscriptions,
        }
    }
}

fn matching_files(files: &[SftpEntry], query: &str) -> Vec<usize> {
    if query.is_empty() {
        return Vec::new();
    }
    speed_search::matching_names(files.iter().map(|file| escaped_name(&file.name)), query)
}

pub(super) fn sort_entries(entries: &mut [SftpEntry], sort: FileSort) {
    fn key(file: &SftpEntry) -> FileKey<&str, u64> {
        FileKey {
            name: &file.name,
            is_dir: file.is_dir,
            size: file.size,
            modified: file.modified,
        }
    }
    entries.sort_unstable_by(|a, b| sort.compare(key(a), key(b)));
}

pub(super) fn wide_listing(width: f32) -> bool {
    width >= 520.
}

impl FileTransferView {
    pub(super) fn clear_file_search(&mut self, cx: &mut Context<Self>) {
        self.search.origin = None;
        self.search.matches.clear();
        if !self.search.query.read(cx).value().is_empty()
            || self.search.query.read(cx).is_composing()
        {
            self.search.query.update(cx, |input, cx| input.clear(cx));
        }
    }

    pub(super) fn restore_search_origin(&mut self) {
        if let Some(origin) = self.search.origin.take() {
            self.restore_position(origin);
        }
    }

    pub(super) fn update_file_matches(&mut self, cx: &mut Context<Self>) {
        let query = self.search.query.read(cx).value();
        self.search.matches = matching_files(&self.entries, query);
        if query.is_empty() {
            self.restore_search_origin();
        } else {
            if self.search.origin.is_none() {
                self.search.origin = Some(self.listing_position());
            }
            self.select_match(nearest_match(&self.search.matches, self.cursor));
        }
        cx.notify();
    }

    pub(super) fn select_match(&mut self, index: Option<usize>) {
        self.selected = index.into_iter().collect();
        self.cursor = index;
        self.anchor = index;
        if let Some(index) = index {
            self.scroll.scroll_to_item(index, ScrollStrategy::Center);
        }
    }

    fn sort_files(&mut self, column: Column, cx: &mut Context<Self>) {
        if self.loading || self.mutating || self.prompt_pending || self.prompts.is_blocked() {
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        let position = self.listing_position();
        self.sort.select(column);
        sort_entries(&mut self.entries, self.sort);
        self.restore_position(position);
        self.scroll.scroll_to_item_strict(
            self.cursor.unwrap_or(0),
            if self.cursor.is_some() {
                ScrollStrategy::Center
            } else {
                ScrollStrategy::Top
            },
        );
        self.update_file_matches(cx);
    }

    fn column_header(&self, column: Column, cx: &Context<Self>) -> AnyElement {
        self.sort
            .header(column)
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
        .pr(px(10. + ui::SCROLLBAR_WIDTH))
        .h(px(FILE_ROW_HEIGHT))
        .flex_shrink_0()
        .text_size(px(11.))
        .text_color(rgb(ui::colors().muted))
        .bg(rgb(ui::colors().raised))
    }

    pub(super) fn render_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let entry = &self.entries[index];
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
        .when(self.loading, |d| d.opacity(0.5))
        .when(self.selected.contains(&index), |d| {
            d.bg(rgb(ui::colors().selected))
        })
        .when(self.dropping_into(index), |row| {
            row.debug_selector(|| "sftp-drop-folder".into())
                .bg(rgb(ui::colors().selected))
                .text_color(rgb(ui::colors().accent))
        })
        .when(!self.dropping_into(index), |row| {
            row.hover(|s| s.bg(rgb(ui::colors().hover)))
        })
        .on_drop(
            cx.listener(move |this, paths: &gpui::ExternalPaths, _, cx| {
                this.drop_upload(Some(index), generation, paths.paths(), cx);
            }),
        )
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
    fn enter_rejects_a_batch_with_a_symlink_but_can_download_a_search_match(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        navigation::finish_listing(&files, cx);
        files.update_in(cx, |view, window, cx| {
            let mut link = entry("link", false, 0, None);
            link.is_symlink = true;
            view.entries = vec![link, entry("report.txt", false, 10, None)];
            view.focus(window, cx);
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
    fn cancelling_file_search_restores_multi_selection_anchor_and_scroll(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        navigation::finish_listing(&files, cx);
        files.update_in(cx, |view, window, cx| {
            view.entries = (0..100)
                .map(|i| entry(&format!("file-{i:02}.log"), false, 1, None))
                .collect();
            view.focus(window, cx);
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
        ] {
            cx.simulate_input(query);
            cx.run_until_parked();
            files.read_with(cx, |view, _| {
                assert_eq!(view.cursor, (query == "file-00").then_some(0));
            });
            cx.simulate_keystrokes(cancel);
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
    fn file_headers_sort_by_time_in_the_default_sftp_dock_and_keep_the_anchor(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, cx) = test_support::workspace(app, Default::default());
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
        let hits = matching_files(&files, "NGINX");
        assert_eq!(hits, [0, 2]);
        assert_eq!(nearest_match(&hits, Some(1)), Some(2));
        assert_eq!(nearest_match(&hits, Some(2)), Some(2));
        assert_eq!(nearest_match(&hits, Some(3)), Some(0));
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
            sort_entries(&mut files, sort);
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
