use super::*;
use gpui::NavigationDirection::{Back, Forward};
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
    RevealPath(Option<gpui::AnyWindowHandle>),
    Travel(NavigationDirection),
}

struct DirectoryListing {
    directory: String,
    entries: Vec<SftpEntry>,
    selected: Option<String>,
}

impl ListingTarget {
    fn editor(&self) -> Option<gpui::AnyWindowHandle> {
        match self {
            Self::RevealPath(editor) => *editor,
            _ => None,
        }
    }

    async fn resolve(
        &self,
        client: &SftpClient,
        path: &str,
    ) -> Result<(String, Option<String>), SftpError> {
        let resolved = client.canonicalize(path).await?;
        if matches!(self, Self::RevealPath(_)) && !client.is_dir(&resolved).await? {
            let (parent, name) = resolved
                .rsplit_once('/')
                .ok_or_else(|| SftpError::InvalidPath(resolved.clone()))?;
            return Ok((
                if parent.is_empty() { "/" } else { parent }.into(),
                Some(name.into()),
            ));
        }
        Ok((resolved, None))
    }

    async fn read(&self, client: &SftpClient, path: &str) -> Result<DirectoryListing, SftpError> {
        let (directory, selected) = self.resolve(client, path).await?;
        let entries = client.list_dir(&directory).await?;
        if let Some(name) = &selected
            && !entries.iter().any(|entry| &entry.name == name)
        {
            return Err(SftpError::InvalidPath(path.into()));
        }
        Ok(DirectoryListing {
            directory,
            entries,
            selected,
        })
    }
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

    pub(super) fn cancel_path_edit(&mut self, cx: &mut Context<Self>) {
        if self.editing_path(cx) {
            self.path_error = None;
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
        self.path_input.read(cx).focus(window);
        self.navigate_requested(
            path,
            ListingTarget::RevealPath(Some(window.window_handle())),
            cx,
        );
    }

    pub(super) fn navigate(&mut self, requested: String, cx: &mut Context<Self>) {
        self.navigate_requested(requested, ListingTarget::Directory { selected: None }, cx);
    }

    pub(super) fn enter_directory(&mut self, path: String, cx: &mut Context<Self>) {
        self.navigate_requested(path, ListingTarget::EnterDirectory, cx);
    }

    pub(super) fn travel(&mut self, direction: NavigationDirection, cx: &mut Context<Self>) {
        if self.unavailable_reason(true).is_none()
            && self.menu.is_none()
            && !self.editing_path(cx)
            && let Some(path) = self.history.destination(direction)
        {
            self.navigate_requested(path.to_owned(), ListingTarget::Travel(direction), cx);
        }
    }

    pub fn reveal_path(&mut self, requested: String, cx: &mut Context<Self>) {
        self.navigate_requested(requested, ListingTarget::RevealPath(None), cx);
    }

    pub(super) fn reveal_upload(
        &mut self,
        directory: String,
        name: String,
        cx: &mut Context<Self>,
    ) {
        // Select a folder upload in its parent just like a single file.
        self.navigate_requested(
            directory,
            ListingTarget::Directory {
                selected: Some(name),
            },
            cx,
        );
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
            self.navigation_error(&target, i18n_key::TERMINAL_ENTER_A_VALID_REMOTE_PATH.into());
            cx.notify();
            return;
        }
        self.pending_directory = None;
        self.preview = None;
        if target.editor().is_none() {
            self.cancel_path_edit(cx);
        }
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

    fn navigation_error(&mut self, target: &ListingTarget, message: rustterm::i18n::Message) {
        if target.editor().is_some() {
            self.path_error = Some(message);
        } else {
            self.error = Some(message);
        }
    }

    fn load_directory(&mut self, requested: String, target: ListingTarget, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.loading = true;
        self.path_error = None;
        self.error = None;
        self.notice = None;
        let client = self.client.clone();
        let task = cx.background_executor().spawn(async move {
            let result = target.read(&client, &requested).await;
            (requested, target, result)
        });
        self.listing_task = Some(cx.spawn(async move |this, cx| {
            let (requested, target, result) = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.closed || generation != this.generation {
                    return;
                }
                this.loading = false;
                // A slow response must not replace a corrected or cancelled draft.
                if target.editor().is_some() && !this.matches_draft(&requested, cx) {
                    this.refresh_completed_uploads(cx);
                    cx.notify();
                    return;
                }
                match result {
                    Ok(listing) => this.arrive(&requested, target, listing, cx),
                    Err(SftpError::Remote(_) | SftpError::InvalidPath(_))
                        if matches!(target, ListingTarget::Reconnect)
                            && this.client.is_connected() =>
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
                        this.navigation_error(
                            &target,
                            rustterm::i18n::Message::with_arg(
                                i18n_key::SFTP_COULD_NOT_READ_DIRECTORY_ERROR,
                                "error",
                                rustterm::i18n::Message::from_error(error),
                            ),
                        );
                    }
                }
                this.refresh_completed_uploads(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn matches_draft(&self, requested: &str, cx: &App) -> bool {
        let input = self.path_input.read(cx);
        !input.is_read_only()
            && !input.is_composing()
            && resolve_path(&self.directory, input.value()) == requested
    }

    fn arrive(
        &mut self,
        requested: &str,
        target: ListingTarget,
        listing: DirectoryListing,
        cx: &mut Context<Self>,
    ) {
        let DirectoryListing {
            directory,
            entries,
            mut selected,
        } = listing;
        let editor = target.editor();
        let mut step = None;
        let mut entered = None;
        match target {
            ListingTarget::EnterDirectory => entered = requested.rsplit('/').next(),
            ListingTarget::Travel(direction) => {
                step = Some(direction);
                if direction == Back {
                    selected = self.history.origin().map(|(_, entry)| entry.to_owned());
                }
            }
            ListingTarget::Directory { selected: name } => selected = name,
            ListingTarget::Reconnect | ListingTarget::RevealPath(_) => {}
        }
        if directory != self.directory || selected.is_some() {
            self.clear_file_search(cx);
        }
        if self.directory_ready {
            self.history
                .arrived(&self.directory, &directory, entered, step);
        }
        if editor.is_some() || (directory != self.directory && !self.editing_path(cx)) {
            self.path_input
                .update(cx, |input, cx| display_path(input, &directory, cx));
        }
        self.replace_listing(directory, entries);
        self.update_file_matches(cx);
        if let Some(name) = selected
            && let Some(index) = self.entries.iter().position(|entry| entry.name == name)
        {
            self.selected = BTreeSet::from([index]);
            self.cursor = Some(index);
            self.anchor = Some(index);
            self.scroll.scroll_to_item(index, ScrollStrategy::Center);
        }
        self.directory_ready = self.client.is_connected();
        if let Some(editor) = editor {
            let _ = editor.update(cx, |_, window, cx| {
                if self.path_controls.contains_focused(window, cx) {
                    self.focus(window, cx);
                }
            });
        }
    }

    fn replace_listing(&mut self, directory: String, mut entries: Vec<SftpEntry>) {
        if self.sort != ui::file_sort::FileSort::default() {
            listing::sort_entries(&mut entries, self.sort);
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

struct Stop {
    directory: String,
    // The displayed name may be a symlink to a different canonical directory.
    via: Option<String>,
}

#[derive(Default)]
pub(super) struct DirectoryHistory {
    visits: VecDeque<Visit>,
    back: VecDeque<Stop>,
    forward: Vec<Stop>,
}

impl DirectoryHistory {
    const LIMIT: usize = 32;

    pub(super) fn destination(&self, direction: NavigationDirection) -> Option<&str> {
        match direction {
            Back => self.back.back(),
            Forward => self.forward.last(),
        }
        .map(|stop| stop.directory.as_str())
    }

    pub(super) fn origin(&self) -> Option<(&str, &str)> {
        let stop = self.back.back()?;
        Some((&stop.directory, stop.via.as_deref()?))
    }

    fn arrived(
        &mut self,
        from: &str,
        to: &str,
        entered: Option<&str>,
        step: Option<NavigationDirection>,
    ) {
        if from == to {
            return;
        }
        let retrace = entered.is_none()
            && step.is_none()
            && self.origin().is_some_and(|(parent, _)| parent == to);
        if (step == Some(Back) || retrace)
            && self.destination(Back) == Some(to)
            && let Some(stop) = self.back.pop_back()
        {
            self.forward.push(Stop {
                directory: from.into(),
                via: stop.via,
            });
            return;
        }
        let via = if step == Some(Forward) && self.destination(Forward) == Some(to) {
            self.forward.pop().and_then(|stop| stop.via)
        } else {
            self.forward.clear();
            entered.map(str::to_owned)
        };
        if self.back.len() == Self::LIMIT {
            self.back.pop_front();
        }
        self.back.push_back(Stop {
            directory: from.into(),
            via,
        });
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

#[cfg(all(test, target_os = "linux"))]
pub(super) fn finish_listing(files: &Entity<FileTransferView>, cx: &mut gpui::VisualTestContext) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        if !files.read_with(cx, |files, _| files.loading || files.mutating) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "SFTP file operation timed out"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn rejected_folder_names_remain_editable_and_success_selects_the_result(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        files.update_in(cx, |view, _, cx| view.navigate("/data".into(), cx));
        finish_listing(&files, cx);
        for (rename, corrected) in [(false, "releases"), (true, "archives")] {
            files.update_in(cx, |view, window, cx| view.begin_name(rename, window, cx));
            cx.simulate_input("unsent");
            cx.simulate_keystrokes("ctrl-a");
            cx.update(|_, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                    "x".repeat(rustterm::session::MAX_INPUT_BYTES + 1),
                ))
            });
            cx.simulate_keystrokes("ctrl-v");
            files.update_in(cx, |view, window, cx| {
                view.submit_name(window, cx);
                assert!(
                    !view.mutating,
                    "rejected edits must not submit the previous name"
                );
            });
            cx.simulate_keystrokes("ctrl-a");
            cx.simulate_input("report.txt");
            cx.simulate_keystrokes("enter");
            finish_listing(&files, cx);
            files.update_in(cx, |view, window, cx| {
                assert!(view.visible_error().is_some());
                let input = view
                    .editor
                    .as_ref()
                    .expect("keep the rejected name")
                    .input
                    .read(cx);
                assert_eq!(input.value(), "report.txt");
                assert!(!input.is_read_only());
                assert!(input.focus_handle().is_focused(window));
            });
            cx.simulate_keystrokes("ctrl-a");
            cx.simulate_input(corrected);
            files.update_in(cx, |view, window, cx| {
                assert!(view.visible_error().is_none());
                view.submit_name(window, cx);
                view.submit_name(window, cx);
                view.cancel_name(window, cx);
                assert!(view.editor.as_ref().unwrap().input.read(cx).is_read_only());
            });
            finish_listing(&files, cx);
            files.update_in(cx, |view, window, cx| {
                assert!(view.visible_error().is_none());
                assert!(view.editor.is_none());
                assert_eq!(view.selected_entries()[0].name, corrected);
                assert!(view.search.query.read(cx).focus_handle().is_focused(window));
            });
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn upload_history_reveals_the_final_name_without_refreshing_an_unrelated_directory(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        fn finish_upload(files: &Entity<FileTransferView>, cx: &mut gpui::VisualTestContext) {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while files.update_in(cx, |view, _, cx| view.poll_transfers(cx)) {
                assert!(std::time::Instant::now() < deadline, "upload timed out");
                std::thread::sleep(Duration::from_millis(5));
            }
            finish_listing(files, cx);
        }

        let (dir, ws, cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        let source = dir.path().join("report.txt");
        std::fs::create_dir(&source).unwrap();
        let generation = files.update_in(cx, |view, _, cx| {
            let job = TransferJob {
                name: "report.txt".into(),
                local: LocalTarget::Ready(source),
                remote: "/data/report.txt".into(),
                direction: Direction::Upload,
            };
            assert!(view.queue.enqueue(vec![job], SftpConflictPolicy::Rename));
            view.drive_queue(cx);
            view.generation
        });
        finish_upload(&files, cx);
        files.read_with(cx, |view, _| {
            assert_eq!(view.queue.rows[0].displayed_name(), "report.txt (1)");
            assert_eq!(view.directory, "/srv/build");
            assert_eq!(
                view.generation, generation,
                "unrelated directory was refreshed"
            );
        });
        let reveal = cx
            .debug_bounds("show-upload-0")
            .expect("show the uploaded item");
        cx.simulate_click(reveal.center(), Default::default());
        finish_listing(&files, cx);
        let other = dir.path().join("other");
        std::fs::create_dir(&other).unwrap();
        files.update_in(cx, |view, window, cx| {
            assert_eq!(view.directory, "/data");
            assert_eq!(view.selected_entries()[0].name, "report.txt (1)");
            view.terminal.read(cx).focus_handle().focus(window);
            view.enqueue_upload(view.directory.clone(), &[other], cx);
        });
        finish_upload(&files, cx);
        files.update_in(cx, |view, window, cx| {
            assert!(view.entries.iter().any(|entry| entry.name == "other"));
            assert_eq!(view.selected_entries()[0].name, "report.txt (1)");
            assert!(view.terminal.read(cx).focus_handle().is_focused(window));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn an_upload_collision_waits_for_a_decision_and_the_next_batch_asks_again(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        let source = dir.path().join("report.txt");
        std::fs::write(&source, b"report").unwrap();
        for iteration in 0..2 {
            files.update_in(cx, |view, _, cx| {
                let sources = vec![source.clone(); 2 - iteration];
                view.enqueue_upload("/data".into(), &sources, cx);
            });
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            loop {
                cx.run_until_parked();
                if files.read_with(cx, |view, _| {
                    view.queue
                        .rows
                        .iter()
                        .any(|row| matches!(row.progress.state, SftpTransferState::Conflict(_)))
                }) {
                    break;
                }
                files.update_in(cx, |view, _, cx| {
                    assert!(
                        view.poll_transfers(cx),
                        "unexpected completion before conflict resolution"
                    );
                });
                assert!(
                    std::time::Instant::now() < deadline,
                    "missing conflict controls"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(cx.debug_bounds("sftp-conflict-keep").is_some());
            assert!(cx.debug_bounds("sftp-conflict-overwrite").is_some());
            let incoming = cx
                .debug_bounds("sftp-conflict-incoming")
                .expect("incoming path and metadata");
            let existing = cx
                .debug_bounds("sftp-conflict-existing")
                .expect("existing path and metadata");
            assert!(incoming.bottom() <= existing.top());
            assert!(existing.bottom() <= cx.debug_bounds("sftp-conflict-keep").unwrap().top());
            if iteration == 0 {
                let apply = cx.debug_bounds("sftp-conflict-apply").unwrap();
                cx.simulate_click(apply.center(), Default::default());
                cx.run_until_parked();
                files.read_with(cx, |view, _| assert!(view.apply_conflict.is_some()));
            }
            let skip = cx.debug_bounds("sftp-conflict-skip").unwrap();
            cx.simulate_click(skip.center(), Default::default());
            while files.update_in(cx, |view, _, cx| view.poll_transfers(cx)) {
                assert!(
                    std::time::Instant::now() < deadline,
                    "skip did not finish on batch {iteration}"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            cx.run_until_parked();
            files.read_with(cx, |view, _| {
                assert!(view.queue.rows.iter().all(|row| row.progress.state
                    == SftpTransferState::Completed(SftpTransferOutcome::Skipped)));
            });
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn an_unanswered_conflict_preserves_failure_counts_and_clears_batch_consent_on_cancel(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        let source = dir.path().join("report.txt");
        std::fs::write(&source, b"report").unwrap();
        files.update_in(cx, |view, _, cx| {
            view.enqueue_upload(
                "/data".into(),
                &[dir.path().join("gone.txt"), source.clone(), source],
                cx,
            );
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !files.update_in(cx, |view, _, cx| {
            view.poll_transfers(cx);
            view.queue.failed_jobs().count() == 1
                && view
                    .queue
                    .rows
                    .iter()
                    .any(|row| matches!(row.progress.state, SftpTransferState::Conflict(_)))
        }) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        cx.run_until_parked();
        let apply = cx.debug_bounds("sftp-conflict-apply").unwrap();
        cx.simulate_click(apply.center(), Default::default());
        cx.run_until_parked();
        files.update_in(cx, |view, _, _| {
            let summary = view.transfer_activity().unwrap();
            assert_eq!((summary.count, summary.failed), (3, 1));
            assert!(summary.detail.contains(tr(i18n_key::SFTP_CONFLICT)));
            assert!(view.apply_conflict.is_some());
            view.queue.cancel_all();
        });
        while files.update_in(cx, |view, _, cx| view.poll_transfers(cx)) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        files.read_with(cx, |view, _| assert!(view.apply_conflict.is_none()));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn desktop_drag_holds_the_displayed_sftp_directory_until_exit(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, ws, cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        let terminal = files.read_with(cx, |view, _| view.terminal.clone());
        terminal.update_in(cx, |terminal, _, cx| {
            terminal.set_sftp_follow(false);
            cx.notify();
        });
        cx.run_until_parked();
        files.update_in(cx, |view, _, cx| view.navigate("/other".into(), cx));
        finish_listing(&files, cx);
        let panel = cx
            .debug_bounds("sftp-drop-zone")
            .expect("drop zone in the empty directory");
        cx.simulate_event(gpui::FileDropEvent::Entered {
            position: panel.center(),
            paths: Default::default(),
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("sftp-drop-target").is_some());
        files.update_in(cx, |_, _, cx| cx.emit(FileTransferEvent::ToggleFollow));
        cx.run_until_parked();
        files.read_with(cx, |view, _| {
            assert_eq!(view.directory, "/other");
            assert_eq!(view.pending_directory.as_deref(), Some("/srv/build"));
            assert!(!view.loading);
            assert!(view.queue.rows.is_empty());
        });
        cx.simulate_event(gpui::FileDropEvent::Exited);
        files.update_in(cx, |view, _, cx| assert!(view.drop_header(cx).is_none()));
        finish_listing(&files, cx);
        files.read_with(cx, |view, _| {
            assert_eq!(view.directory, "/srv/build");
            assert!(view.queue.rows.is_empty());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn desktop_drag_previews_the_folder_and_queues_only_that_upload(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        let local = dir.path().join("附件.pdf");
        std::fs::write(&local, b"test").unwrap();
        let generation = files.update_in(cx, |view, _, cx| {
            view.entries = vec![
                SftpEntry {
                    is_dir: true,
                    path: "/srv/build/docs".into(),
                    ..entry("docs")
                },
                SftpEntry {
                    is_dir: true,
                    is_symlink: true,
                    ..entry("link")
                },
            ];
            cx.notify();
            view.generation
        });
        cx.run_until_parked();
        let zone = cx.debug_bounds("sftp-drop-zone").unwrap();
        let folder = gpui::point(zone.center().x, zone.top() + px(FILE_ROW_HEIGHT / 2.));
        let symlink = gpui::point(folder.x, folder.y + px(FILE_ROW_HEIGHT));
        cx.simulate_event(gpui::FileDropEvent::Entered {
            position: symlink,
            paths: Default::default(),
        });
        files.read_with(cx, |view, _| assert!(view.drop_target.is_none()));
        cx.simulate_event(gpui::FileDropEvent::Pending { position: folder });
        assert!(
            cx.debug_bounds("sftp-drop-folder")
                .unwrap()
                .contains(&folder)
        );
        let paths = std::slice::from_ref(&local);
        files.update_in(cx, |view, _, cx| {
            view.drop_upload(None, generation, paths, cx);
            assert!(
                view.queue.rows.is_empty(),
                "no fallback to the containing directory"
            );
        });
        cx.simulate_event(gpui::FileDropEvent::Pending { position: folder });
        files.update_in(cx, |view, _, cx| {
            view.drop_upload(Some(0), generation, paths, cx);
            view.drop_upload(Some(0), generation, paths, cx);
            assert_eq!(view.queue.rows.len(), 1);
            let job = &view.queue.rows[0];
            assert_eq!(job.remote, "/srv/build/docs/附件.pdf");
            assert!(matches!(&job.local, LocalTarget::Ready(path) if path == &local));
            assert!(matches!(job.policy, SftpConflictPolicy::Ask(_)));
            assert!(job.transfer.is_some());
        });
        cx.simulate_event(gpui::FileDropEvent::Exited);
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn scrolled_drop_keeps_the_final_directory_visible_and_rejects_a_stale_row(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        files.update_in(cx, |view, _, cx| {
            view.entries = (0..120)
                .map(|i| {
                    let name = format!("dir-{i}");
                    SftpEntry {
                        is_dir: true,
                        path: format!("/srv/build/{}/{name}", "subdirectory/".repeat(16)),
                        ..entry(&name)
                    }
                })
                .collect();
            cx.notify();
        });
        cx.run_until_parked();
        files.update_in(cx, |view, _, cx| {
            view.set_scroll_offset(50. * FILE_ROW_HEIGHT);
            cx.notify();
        });
        cx.run_until_parked();
        let zone = cx.debug_bounds("sftp-drop-zone").unwrap();
        let position = gpui::point(zone.center().x, zone.top() + px(1.5 * FILE_ROW_HEIGHT));
        cx.simulate_event(gpui::FileDropEvent::Entered {
            position,
            paths: Default::default(),
        });
        cx.run_until_parked();
        files.read_with(cx, |view, _| assert!(view.dropping_into(51)));
        assert!(
            cx.debug_bounds("sftp-drop-folder")
                .unwrap()
                .contains(&position)
        );
        let leaf = cx
            .debug_bounds("sftp-drop-leaf")
            .expect("do not truncate away dir-51");
        assert!(
            leaf.size.width >= px(30.) && leaf.right() <= zone.right(),
            "{leaf:?}"
        );
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"contents").unwrap();
        files.update_in(cx, |view, _, cx| {
            let generation = view.generation;
            view.refresh_directory(cx);
            view.drop_upload(Some(51), generation, &[file], cx);
            assert!(view.queue.rows.is_empty());
            assert!(view.drop_target.is_none());
        });
        cx.simulate_event(gpui::FileDropEvent::Exited);
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn failed_path_stays_editable_and_correcting_it_reveals_the_file(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        assert!(files.read_with(cx, |files, _| files.directory_ready));
        cx.simulate_keystrokes("ctrl-l");
        cx.simulate_input("/data/report.tx");
        cx.simulate_keystrokes("enter");
        finish_listing(&files, cx);
        assert!(cx.debug_bounds("sftp-error").is_some());
        files.update_in(cx, |files, window, cx| {
            assert_eq!(files.directory, "/srv/build");
            assert_eq!(files.path_input.read(cx).value(), "/data/report.tx");
            assert!(files.path_input.read(cx).focus_handle().is_focused(window));
        });
        cx.simulate_input("t");
        assert!(files.read_with(cx, |files, _| files.visible_error().is_none()));
        cx.simulate_keystrokes("enter");
        finish_listing(&files, cx);
        files.update_in(cx, |files, window, cx| {
            assert!(files.visible_error().is_none());
            assert_eq!(files.directory, "/data");
            assert_eq!(files.path_input.read(cx).value(), "/data");
            assert!(!files.editing_path(cx));
            assert!(
                files
                    .search
                    .query
                    .read(cx)
                    .focus_handle()
                    .is_focused(window)
            );
            assert_eq!(files.selected_entries()[0].name, "report.txt");
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn escape_discards_the_path_and_its_error(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, ws, cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        cx.simulate_keystrokes("ctrl-l");
        cx.simulate_input("/missing");
        cx.simulate_keystrokes("enter");
        finish_listing(&files, cx);
        assert!(cx.debug_bounds("sftp-error").is_some());
        cx.simulate_keystrokes("escape");
        files.update_in(cx, |files, window, cx| {
            assert_eq!(files.path_input.read(cx).value(), "/srv/build");
            assert!(!files.editing_path(cx));
            assert!(files.visible_error().is_none());
            assert!(
                files
                    .search
                    .query
                    .read(cx)
                    .focus_handle()
                    .is_focused(window)
            );
            assert!(files.history.destination(Back).is_none());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn cancelled_or_corrected_paths_ignore_outstanding_responses(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, ws, cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        for cancel in [false, true] {
            files.update_in(cx, |files, window, cx| {
                files.begin_path_edit(window, cx);
                files
                    .path_input
                    .update(cx, |input, cx| input.set_value("/data/report.txt", cx));
                files.submit_path(window, cx);
                assert!(files.loading);
                if cancel {
                    files.cancel_path_edit(cx);
                } else {
                    files
                        .path_input
                        .update(cx, |input, cx| input.set_value("/other", cx));
                }
            });
            finish_listing(&files, cx);
            files.read_with(cx, |files, cx| {
                assert_eq!(files.directory, "/srv/build");
                assert_eq!(
                    files.path_input.read(cx).value(),
                    if cancel { "/srv/build" } else { "/other" }
                );
                assert!(files.history.destination(Back).is_none());
            });
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn path_history_retraces_jumps_and_discards_forward_after_a_new_branch(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        for (action, expected) in [
            ("/data", "/data"),
            ("/other", "/other"),
            ("alt-left", "/data"),
            ("alt-right", "/other"),
            ("alt-left", "/data"),
            ("/", "/"),
            ("alt-right", "/"),
            ("alt-left", "/data"),
            ("alt-left", "/srv/build"),
        ] {
            if action.starts_with('/') {
                cx.simulate_keystrokes("ctrl-l");
                cx.simulate_input(action);
                cx.simulate_keystrokes("enter");
            } else {
                cx.simulate_keystrokes(action);
            }
            finish_listing(&files, cx);
            assert_eq!(
                files.read_with(cx, |files, _| files.directory.clone()),
                expected,
                "{action}"
            );
        }
    }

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
        history.arrived("/work", "/mnt/share", Some("shortcut"), None);
        history.arrived("/mnt/share", "/mnt/share/bin", Some("bin"), None);
        history.arrived("/mnt/share/bin", "/mnt/share/bin", None, None);
        assert_eq!(history.origin(), Some(("/mnt/share", "bin")));
        history.arrived("/mnt/share/bin", "/mnt/share", None, None);
        assert_eq!(history.origin(), Some(("/work", "shortcut")));
        history.arrived("/mnt/share", "/elsewhere", None, None);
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
