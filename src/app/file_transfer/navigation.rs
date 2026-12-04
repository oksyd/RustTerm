use super::*;
use rustterm::i18n::messages as i18n_key;
use std::collections::{HashMap, VecDeque};

pub(super) fn path_input(directory: &str, cx: &mut Context<TextInput>) -> TextInput {
    let mut input = TextInput::new(i18n_key::TERMINAL_REMOTE_PATH, false, cx);
    input.set_compact(true, cx);
    display_path(&mut input, directory, cx);
    input
}

fn display_path(input: &mut TextInput, directory: &str, cx: &mut Context<TextInput>) {
    input.set_read_only(true, cx);
    input.set_value(directory, cx);
}

fn edit_path(input: &mut TextInput, cx: &mut Context<TextInput>) {
    input.set_read_only(false, cx);
    input.select_all(cx);
}

enum ListingTarget {
    Directory { selected: Option<String> },
    Reconnect,
    EnterDirectory,
    RevealPath,
}

fn initial_listing<'a>(
    followed: Option<&'a str>,
    last_browsed: Option<&'a str>,
) -> (&'a str, ListingTarget) {
    match (followed, last_browsed) {
        (None, Some(path)) => (path, ListingTarget::Reconnect),
        (followed, _) => (
            followed.unwrap_or("."),
            ListingTarget::Directory { selected: None },
        ),
    }
}

impl FileTransferView {
    pub(super) fn open_initial_directory(&mut self, cx: &mut Context<Self>) {
        let (path, target) = initial_listing(
            self.followed_directory.as_deref(),
            self.last_browsed_directory(),
        );
        self.navigate_requested(path.to_owned(), target, cx);
    }

    pub(super) fn editing_path(&self, cx: &App) -> bool {
        !self.path_input.read(cx).is_read_only()
    }

    pub(super) fn begin_path_edit(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.unavailable_reason(false).is_some() {
            return;
        }
        self.path_input.update(cx, edit_path);
        self.path_input.read(cx).focus(window);
        cx.notify();
    }

    pub(super) fn cancel_path_edit(&self, cx: &mut Context<Self>) {
        if self.editing_path(cx) {
            self.path_input
                .update(cx, |input, cx| display_path(input, &self.directory, cx));
            cx.notify();
        }
    }

    pub(super) fn submit_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editing_path(cx) || self.input_composing(cx) {
            return;
        }
        let path = self.path_input.read(cx).value().to_owned();
        self.navigate(path, cx);
        if self.editing_path(cx) {
            self.path_input.read(cx).focus(window);
        } else {
            self.focus(window, cx);
        }
    }

    pub(super) fn navigate(&mut self, requested: String, cx: &mut Context<Self>) {
        self.navigate_requested(requested, ListingTarget::Directory { selected: None }, cx);
    }

    pub(super) fn enter_directory(&mut self, path: String, cx: &mut Context<Self>) {
        self.navigate_requested(path, ListingTarget::EnterDirectory, cx);
    }

    pub(super) fn return_directory(&mut self, cx: &mut Context<Self>) {
        if let Some((parent, entry)) = self.history.origin() {
            self.navigate_requested(
                parent.to_owned(),
                ListingTarget::Directory {
                    selected: Some(entry.to_owned()),
                },
                cx,
            );
        }
    }

    pub fn reveal_path(&mut self, requested: String, cx: &mut Context<Self>) {
        self.navigate_requested(requested, ListingTarget::RevealPath, cx);
    }

    fn navigate_requested(
        &mut self,
        requested: String,
        target: ListingTarget,
        cx: &mut Context<Self>,
    ) {
        if self.closed
            || !self.client.is_connected()
            || self.mutating
            || self.prompt_pending
            || self.prompts.is_blocked()
        {
            return;
        }
        if self.editor.is_some() {
            self.error = Some(i18n_key::SFTP_FINISH_EDITING_BEFORE_CHANGING_FOLDERS.into());
            cx.notify();
            return;
        }
        if requested.is_empty() || requested.len() > 16 * 1024 || requested.contains('\0') {
            self.error = Some(i18n_key::TERMINAL_ENTER_A_VALID_REMOTE_PATH.into());
            cx.notify();
            return;
        }
        self.pending_directory = None;
        self.preview = None;
        self.cancel_path_edit(cx);
        self.load_directory(resolve_path(&self.directory, &requested), target, cx);
    }

    pub(super) fn refresh_directory(&mut self, cx: &mut Context<Self>) {
        self.refresh_directory_selecting(None, cx);
    }

    pub(super) fn refresh_directory_selecting(
        &mut self,
        selected: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.closed
            || !self.client.is_connected()
            || self.mutating
            || self.prompt_pending
            || self.preview.is_some()
            || self.editor.is_some()
            || self.prompts.is_blocked()
        {
            return;
        }
        self.load_directory(
            self.directory.clone(),
            ListingTarget::Directory { selected },
            cx,
        );
    }

    fn load_directory(&mut self, requested: String, target: ListingTarget, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.loading = true;
        self.error = None;
        self.notice = None;
        let client = self.client.clone();
        let entering = matches!(target, ListingTarget::EnterDirectory);
        let restoring = matches!(target, ListingTarget::Reconnect);
        let path = requested.clone();
        let task = cx.background_executor().spawn(async move {
            let resolved = client.canonicalize(&path).await?;
            let (directory, selected) = match target {
                ListingTarget::RevealPath if !client.is_dir(&resolved).await? => {
                    let (parent, name) = resolved.rsplit_once('/').ok_or_else(|| {
                        rustterm::session::SftpError::InvalidPath(resolved.clone())
                    })?;
                    (
                        if parent.is_empty() {
                            "/".into()
                        } else {
                            parent.to_owned()
                        },
                        Some(name.to_owned()),
                    )
                }
                ListingTarget::Directory { selected } => (resolved, selected),
                ListingTarget::Reconnect
                | ListingTarget::RevealPath
                | ListingTarget::EnterDirectory => (resolved, None),
            };
            let entries = client.list_dir(&directory).await?;
            Ok::<_, rustterm::session::SftpError>((directory, entries, selected))
        });
        self.listing_task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.closed || generation != this.generation {
                    return;
                }
                this.loading = false;
                match result {
                    Ok((directory, entries, selected)) => {
                        if directory != this.directory || selected.is_some() {
                            this.clear_file_search(cx);
                        }
                        let entered = entering
                            .then(|| requested.rsplit('/').next_back())
                            .flatten();
                        this.history.arrived(&this.directory, &directory, entered);
                        if directory != this.directory && !this.editing_path(cx) {
                            this.path_input
                                .update(cx, |input, cx| input.set_value(&directory, cx));
                        }
                        this.replace_listing(directory, entries);
                        this.update_file_matches(cx);
                        if let Some(name) = selected
                            && let Some(index) =
                                this.entries.iter().position(|entry| entry.name == name)
                        {
                            this.selected = BTreeSet::from([index]);
                            this.cursor = Some(index);
                            this.anchor = Some(index);
                            this.scroll
                                .scroll_to_item_strict(index, ScrollStrategy::Center);
                        }
                        this.directory_ready = this.client.is_connected();
                    }
                    Err(SftpError::Remote(_) | SftpError::InvalidPath(_))
                        if restoring && this.client.is_connected() =>
                    {
                        this.load_directory(
                            ".".into(),
                            ListingTarget::Directory { selected: None },
                            cx,
                        );
                        this.notice = Some(rustterm::i18n::Message::with_arg(
                            i18n_key::SFTP_PREVIOUS_DIRECTORY_UNAVAILABLE,
                            "path",
                            escaped_name(&requested).into_owned(),
                        ));
                    }
                    Err(error) => {
                        this.error = Some(rustterm::i18n::Message::with_arg(
                            i18n_key::SFTP_COULD_NOT_READ_DIRECTORY_ERROR,
                            "error",
                            rustterm::i18n::Message::from_error(error),
                        ));
                    }
                }
                this.refresh_completed_uploads(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn replace_listing(&mut self, directory: String, mut entries: Vec<SftpEntry>) {
        if self.sort != listing::FileSort::default() {
            self.sort.apply(&mut entries);
        }
        let offset = self.scroll.0.borrow().base_handle.offset();
        if directory == self.directory {
            let position = self.listing_position();
            self.entries = entries;
            self.restore_position(position);
        } else {
            if self.directory_ready {
                self.history.remember(
                    &self.directory,
                    &self.entries,
                    self.cursor.filter(|i| self.selected.contains(i)),
                    -f32::from(offset.y),
                );
            }
            let (cursor, offset) = self.history.restore(&directory, &self.directory, &entries);
            self.entries = entries;
            self.directory = directory;
            self.selected = cursor.into_iter().collect();
            self.cursor = cursor;
            self.anchor = cursor;
            self.set_scroll_offset(offset);
            if let Some(index) = cursor {
                self.scroll.scroll_to_item(index, ScrollStrategy::Center);
            }
        }
    }

    pub(super) fn listing_position(&self) -> ListingPosition {
        let scroll = self.scroll.0.borrow();
        ListingPosition::capture(
            &self.entries,
            &self.selected,
            self.cursor,
            self.anchor,
            -f32::from(scroll.base_handle.offset().y),
        )
    }

    pub(super) fn restore_position(&mut self, position: ListingPosition) {
        (self.selected, self.cursor, self.anchor) = position.selection(&self.entries);
        self.set_scroll_offset(position.scroll.restore(&self.entries));
    }

    fn set_scroll_offset(&self, offset: f32) {
        let mut scroll = self.scroll.0.borrow_mut();
        scroll.deferred_scroll_to_item = None;
        scroll
            .base_handle
            .set_offset(gpui::point(px(0.), px(-offset)));
    }
}

fn resolve_path(directory: &str, requested: &str) -> String {
    if requested.starts_with('/') || directory == "." {
        requested.to_owned()
    } else {
        remote_join(directory, requested)
    }
}

struct ScrollPosition {
    name: Option<String>,
    row: usize,
    inset: f32,
}

impl ScrollPosition {
    fn capture(entries: &[SftpEntry], offset: f32) -> Self {
        let offset = offset.max(0.);
        let row = (offset / FILE_ROW_HEIGHT) as usize;
        Self {
            name: entries.get(row).map(|e| e.name.clone()),
            row,
            inset: offset % FILE_ROW_HEIGHT,
        }
    }

    fn restore(&self, entries: &[SftpEntry]) -> f32 {
        if entries.is_empty() {
            return 0.;
        }
        let row = self
            .name
            .as_ref()
            .and_then(|name| entries.iter().position(|e| &e.name == name))
            .unwrap_or_else(|| self.row.min(entries.len() - 1));
        row as f32 * FILE_ROW_HEIGHT + self.inset
    }
}

pub(super) struct ListingPosition {
    selected: Vec<String>,
    cursor: Option<String>,
    anchor: Option<String>,
    scroll: ScrollPosition,
}

impl ListingPosition {
    fn capture(
        entries: &[SftpEntry],
        selected: &BTreeSet<usize>,
        cursor: Option<usize>,
        anchor: Option<usize>,
        offset: f32,
    ) -> Self {
        let name = |i: usize| entries.get(i).map(|e| e.name.clone());
        Self {
            selected: selected.iter().filter_map(|&i| name(i)).collect(),
            cursor: cursor.and_then(name),
            anchor: anchor.and_then(name),
            scroll: ScrollPosition::capture(entries, offset),
        }
    }

    fn selection(&self, entries: &[SftpEntry]) -> (BTreeSet<usize>, Option<usize>, Option<usize>) {
        let positions: HashMap<_, _> = entries
            .iter()
            .enumerate()
            .map(|(i, e)| (e.name.as_str(), i))
            .collect();
        let index = |name: &String| positions.get(name.as_str()).copied();
        (
            self.selected.iter().filter_map(index).collect(),
            self.cursor.as_ref().and_then(index),
            self.anchor.as_ref().and_then(index),
        )
    }
}

struct Visit {
    directory: String,
    cursor: Option<String>,
    scroll: ScrollPosition,
}

#[derive(Default)]
pub(super) struct DirectoryHistory {
    visits: VecDeque<Visit>,
    opened_from: VecDeque<(String, String)>,
}

impl DirectoryHistory {
    const LIMIT: usize = 32;

    pub(super) fn origin(&self) -> Option<(&str, &str)> {
        self.opened_from
            .back()
            .map(|(dir, entry)| (dir.as_str(), entry.as_str()))
    }

    fn arrived(&mut self, from: &str, to: &str, entered: Option<&str>) {
        if from == to {
            return;
        }
        if let Some(entry) = entered {
            if self.opened_from.len() == Self::LIMIT {
                self.opened_from.pop_front();
            }
            self.opened_from
                .push_back((from.to_owned(), entry.to_owned()));
        } else if self.origin().is_some_and(|(parent, _)| parent == to) {
            self.opened_from.pop_back();
        } else {
            self.opened_from.clear();
        }
    }

    fn remember(
        &mut self,
        directory: &str,
        entries: &[SftpEntry],
        cursor: Option<usize>,
        offset: f32,
    ) {
        self.visits.retain(|visit| visit.directory != directory);
        if self.visits.len() == Self::LIMIT {
            self.visits.pop_front();
        }
        self.visits.push_back(Visit {
            directory: directory.into(),
            cursor: cursor
                .and_then(|index| entries.get(index))
                .map(|entry| entry.name.clone()),
            scroll: ScrollPosition::capture(entries, offset),
        });
    }

    fn restore(
        &self,
        directory: &str,
        previous: &str,
        entries: &[SftpEntry],
    ) -> (Option<usize>, f32) {
        let visit = self
            .visits
            .iter()
            .find(|visit| visit.directory == directory);
        let child = entries.iter().position(|entry| entry.path == previous);
        let cursor = child.or_else(|| {
            let saved = visit?.cursor.as_ref()?;
            entries.iter().position(|entry| &entry.name == saved)
        });
        (cursor, visit.map_or(0., |v| v.scroll.restore(entries)))
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reopening_the_file_browser_restores_its_directory_unless_following_the_shell() {
        assert!(matches!(
            initial_listing(None, Some("/srv/app logs")),
            ("/srv/app logs", ListingTarget::Reconnect)
        ));
        assert!(matches!(
            initial_listing(Some("/work"), Some("/srv/logs")),
            ("/work", ListingTarget::Directory { selected: None })
        ));
        assert!(matches!(
            initial_listing(None, None),
            (".", ListingTarget::Directory { selected: None })
        ));
    }

    fn entry(name: &str) -> SftpEntry {
        SftpEntry {
            name: name.into(),
            path: format!("/data/{name}"),
            is_dir: false,
            is_symlink: false,
            size: 0,
            modified: None,
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn browsing_preserves_selected_path_text_when_the_selection_is_deleted() {
        gpui::Application::headless().run(|cx| {
            let path = cx.new(|cx| path_input("/srv/app", cx));
            path.update(cx, |path, cx| {
                path.select_all(cx);
                assert_eq!(path.selected_text(), Some("/srv/app"));
                path.insert_text("", cx);
                assert_eq!(path.value(), "/srv/app");
                edit_path(path, cx);
                path.insert_text("/srv/logs", cx);
                assert_eq!(path.value(), "/srv/logs");
                display_path(path, "/srv/app", cx);
                path.select_all(cx);
                path.insert_text("", cx);
                assert_eq!(path.value(), "/srv/app");
            });
            cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
        });
    }

    #[test]
    fn refresh_tracks_selection_and_scroll_by_path_not_row_number() {
        let previous = [entry("a"), entry("b"), entry("c"), entry("d")];
        let entries = [entry("new"), entry("a"), entry("c"), entry("d")];
        let position = ListingPosition::capture(
            &previous,
            &BTreeSet::from([1, 3]),
            Some(3),
            Some(1),
            2. * FILE_ROW_HEIGHT,
        );
        assert_eq!(
            position.selection(&entries),
            (BTreeSet::from([3]), Some(3), None)
        );
        assert_eq!(position.scroll.restore(&entries), 2. * FILE_ROW_HEIGHT);
        let reordered = [entry("d"), entry("new"), entry("a"), entry("c")];
        assert_eq!(
            position.selection(&reordered),
            (BTreeSet::from([0]), Some(0), None)
        );
        assert_eq!(position.scroll.restore(&reordered), 3. * FILE_ROW_HEIGHT);
        assert_eq!(position.selection(&[]), (BTreeSet::new(), None, None));
        assert_eq!(position.scroll.restore(&[]), 0.);
    }

    #[test]
    fn returning_to_a_directory_restores_the_child_and_partial_scroll_after_a_reorder() {
        let mut history = DirectoryHistory::default();
        let entries = [entry("a"), entry("b"), entry("logs")];
        history.remember("/data", &entries, Some(2), FILE_ROW_HEIGHT + 5.);
        let reordered = [entry("0"), entry("a"), entry("b"), entry("logs")];
        assert_eq!(
            history.restore("/data", "/data/logs", &reordered),
            (Some(3), 2. * FILE_ROW_HEIGHT + 5.)
        );
        assert_eq!(history.restore("/other", "/data", &reordered), (None, 0.));
        assert_eq!(history.restore("/data", "/data/logs", &[]), (None, 0.));
        assert_eq!(
            DirectoryHistory::default().restore("/data", "/data/logs", &reordered),
            (Some(3), 0.)
        );
    }

    #[test]
    fn escape_retraces_the_opened_symlink_and_refresh_keeps_the_origin() {
        let mut history = DirectoryHistory::default();
        history.arrived("/work", "/mnt/share", Some("shortcut"));
        history.arrived("/mnt/share", "/mnt/share/bin", Some("bin"));
        history.arrived("/mnt/share/bin", "/mnt/share/bin", None);
        assert_eq!(history.origin(), Some(("/mnt/share", "bin")));
        history.arrived("/mnt/share/bin", "/mnt/share", None);
        assert_eq!(history.origin(), Some(("/work", "shortcut")));
        history.arrived("/mnt/share", "/elsewhere", None);
        assert_eq!(history.origin(), None);
    }

    #[test]
    fn relative_paths_use_the_current_remote_folder_without_shell_expansion() {
        assert_eq!(resolve_path(".", "."), ".");
        assert_eq!(resolve_path("/srv/app", "logs"), "/srv/app/logs");
        assert_eq!(resolve_path("/srv/app", "../logs"), "/srv/app/../logs");
        assert_eq!(resolve_path("/srv/app", "/var/log"), "/var/log");
        assert_eq!(resolve_path("/", "tmp"), "/tmp");
        assert_eq!(
            resolve_path("/srv", "$(echo x) '报告'"),
            "/srv/$(echo x) '报告'"
        );
    }
}
