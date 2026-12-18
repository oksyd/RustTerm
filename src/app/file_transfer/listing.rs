use super::*;
use rustterm::session::sftp_filename_parts as filename_parts;
use std::cmp::Ordering;
use ui::speed_search;

pub(super) struct FileSearch {
    pub(super) query: Entity<TextInput>,
    pub(super) matches: Vec<usize>,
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

fn nearest_match(matches: &[usize], cursor: Option<usize>) -> Option<usize> {
    let start = matches.partition_point(|&index| index < cursor.unwrap_or(0));
    matches.get(start).or(matches.first()).copied()
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Column {
    #[default]
    Name,
    Modified,
    Size,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct FileSort {
    column: Column,
    descending: bool,
}

impl FileSort {
    fn select(&mut self, column: Column) {
        self.descending = if self.column == column {
            !self.descending
        } else {
            column != Column::Name
        };
        self.column = column;
    }

    pub(super) fn apply(self, entries: &mut [SftpEntry]) {
        let order = |cmp: Ordering| if self.descending { cmp.reverse() } else { cmp };
        entries.sort_unstable_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| match self.column {
                    Column::Name => order(a.name.cmp(&b.name)),
                    Column::Size if !a.is_dir => order(a.size.cmp(&b.size)),
                    Column::Size => Ordering::Equal,
                    Column::Modified => match (a.modified, b.modified) {
                        (Some(a), Some(b)) => order(a.cmp(&b)),
                        _ => b.modified.is_some().cmp(&a.modified.is_some()),
                    },
                })
                .then_with(|| a.name.cmp(&b.name))
        });
    }
}

pub(super) fn wide_listing(width: f32) -> bool {
    width >= 520.
}

impl FileTransferView {
    pub(super) fn clear_file_search(&mut self, cx: &mut Context<Self>) {
        self.search.matches.clear();
        if !self.search.query.read(cx).value().is_empty()
            || self.search.query.read(cx).is_composing()
        {
            self.search.query.update(cx, |input, cx| input.clear(cx));
        }
    }

    pub(super) fn update_file_matches(&mut self, cx: &mut Context<Self>) {
        let query = self.search.query.read(cx).value();
        self.search.matches = matching_files(&self.entries, query);
        if !query.is_empty() {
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
        self.sort.apply(&mut self.entries);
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
        let (id, label) = match column {
            Column::Name => ("sort-name", i18n_key::COMMON_NAME),
            Column::Modified => ("sort-modified", i18n_key::SFTP_MODIFIED),
            Column::Size => ("sort-size", i18n_key::COMMON_SIZE),
        };
        div()
            .id(id)
            .flex()
            .w_full()
            .items_center()
            .gap_1()
            .when(column == Column::Size, |d| d.justify_end())
            .cursor_pointer()
            .hover(|s| s.text_color(rgb(ui::colors().text)))
            .child(tr(label))
            .when(self.sort.column == column, |d| {
                d.child(
                    ui::icon(if self.sort.descending {
                        Icon::ChevronDown
                    } else {
                        Icon::ChevronUp
                    })
                    .size(px(10.)),
                )
            })
            .on_click(cx.listener(move |this, _, _, cx| this.sort_files(column, cx)))
            .into_any_element()
    }

    pub(super) fn listing_header(&self, cx: &Context<Self>) -> gpui::Div {
        file_list_row(
            div(),
            self.column_header(Column::Name, cx),
            self.wide.then(|| {
                (
                    tr(i18n_key::COMMON_TYPE).into_any_element(),
                    self.column_header(Column::Modified, cx),
                )
            }),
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
                let modified = entry
                    .modified
                    .and_then(|s| i64::try_from(s).ok())
                    .and_then(|s| chrono::DateTime::from_timestamp(s, 0))
                    .map(|ts| {
                        ts.with_timezone(&chrono::Local)
                            .format("%Y-%m-%d %H:%M")
                            .to_string()
                    })
                    .unwrap_or_else(|| "—".into());
                (metadata(tr(kind).into()), metadata(modified))
            }),
            metadata(if entry.is_dir {
                "—".into()
            } else {
                format_bytes(entry.size)
            }),
        )
        .id(("remote-file", index))
        .h(px(FILE_ROW_HEIGHT))
        .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(name.clone())).into())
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
    details: Option<(AnyElement, AnyElement)>,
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
        .when_some(details, |d, (kind, modified)| {
            d.child(div().w(px(48.)).flex_shrink_0().truncate().child(kind))
                .child(div().w(px(114.)).flex_shrink_0().truncate().child(modified))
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
            sort.apply(&mut files);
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
