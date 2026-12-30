use super::listing::SearchChange;
use super::*;
use crate::app::ui::{RowViewport, file_sort::FileSort};
use gpui::NavigationDirection::{Back, Forward};
use rustterm::i18n::messages as i18n_key;
use std::collections::{HashMap, VecDeque};

fn within_remote_tree(path: &str, root: &str) -> bool {
    path.strip_prefix(root)
        .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('/'))
}

fn rebase_directory(path: &mut String, entry: &SftpEntry, new_path: &str) {
    if entry.is_dir && !entry.is_symlink && within_remote_tree(path, &entry.path) {
        path.replace_range(..entry.path.len(), new_path);
    }
}

impl TransferQueue {
    fn upload_links(&mut self) -> impl Iterator<Item = &mut TransferRow> {
        self.rows
            .iter_mut()
            .filter(|row| matches!(row.reveal, Some(RevealLocation::Remote)))
    }

    pub(super) fn renamed(&mut self, entry: &SftpEntry, new_path: &str) {
        for row in self.upload_links() {
            if row.remote == entry.path {
                new_path.clone_into(&mut row.remote);
            } else {
                rebase_directory(&mut row.remote, entry, new_path);
            }
        }
    }

    pub(super) fn forget_uploads(&mut self, removed: &BTreeSet<String>) {
        if removed.is_empty() {
            return;
        }
        for row in self.upload_links() {
            if removed.contains(&row.remote) {
                row.reveal = None;
            }
        }
    }
}

pub(super) fn path_input(directory: &str, cx: &mut Context<TextInput>) -> TextInput {
    let mut input = TextInput::new(i18n_key::TERMINAL_REMOTE_PATH, false, cx);
    input.set_literal(false, cx);
    input.set_compact(true, cx);
    display_path(&mut input, directory, cx);
    input
}

fn display_path(input: &mut TextInput, directory: &str, cx: &mut Context<TextInput>) {
    input.set_read_only(true, cx);
    input.set_exact_line(
        Some(&escaped_name(directory)),
        i18n_key::SFTP_INVALID_INPUT,
        cx,
    );
}

fn edit_path(input: &mut TextInput, directory: &str, cx: &mut Context<TextInput>) {
    if input.is_read_only() {
        input.set_read_only(false, cx);
        input.set_exact_line(Some(directory), i18n_key::SFTP_INVALID_INPUT, cx);
    }
    input.select_all(cx);
}

pub(super) enum ListingSource {
    Browser,
    Address,
    UploadRefresh(BTreeSet<String>),
}

enum ListingTarget {
    Directory { selected: Option<String> },
    Reconnect,
    Follow,
    EnterDirectory,
    OpenSymlink,
    RevealPath(Option<gpui::AnyWindowHandle>),
    Travel(NavigationDirection),
}

struct DirectoryListing {
    directory: String,
    entries: Vec<SftpEntry>,
    selected: Option<String>,
}

enum ListingOutcome {
    Directory(DirectoryListing),
    FileSymlink,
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

    async fn read(
        &self,
        client: &SftpClient,
        path: &str,
        sort: FileSort,
    ) -> Result<ListingOutcome, SftpError> {
        if matches!(self, Self::OpenSymlink) && !client.is_dir(path).await? {
            return Ok(ListingOutcome::FileSymlink);
        }
        let (directory, selected) = self.resolve(client, path).await?;
        let entries = client.list_dir_sorted(&directory, sort).await?;
        if let Some(name) = &selected
            && !entries.iter().any(|entry| &entry.name == name)
        {
            return Err(SftpError::InvalidPath(path.into()));
        }
        Ok(ListingOutcome::Directory(DirectoryListing {
            directory,
            entries,
            selected,
        }))
    }
}

fn initial_listing<'a>(
    followed: Option<&'a str>,
    last_browsed: Option<&'a str>,
) -> (&'a str, ListingTarget) {
    match (followed, last_browsed) {
        (Some(path), _) => (path, ListingTarget::Follow),
        (None, Some(path)) => (path, ListingTarget::Reconnect),
        (None, None) => (".", ListingTarget::Directory { selected: None }),
    }
}

impl FileTransferView {
    pub(super) fn loading(&self) -> bool {
        matches!(
            self.listing_task,
            Some((ListingSource::Browser | ListingSource::Address, _))
        )
    }

    // Keep completed uploads pending until their listing actually reaches the screen.
    fn cancel_listing(&mut self) {
        if let Some((ListingSource::UploadRefresh(paths), _)) = self.listing_task.take() {
            self.queue.uploaded_paths.extend(paths);
        }
    }

    pub(super) fn open_initial_directory(&mut self, cx: &mut Context<Self>) {
        let (path, target) = initial_listing(
            self.followed_directory.as_deref(),
            self.last_browsed_directory(),
        );
        self.navigate_requested(path.to_owned(), target, cx);
    }

    fn can_follow(&self, cx: &App) -> bool {
        self.session_unavailable().is_none()
            && self.drop_target.is_none()
            && self.menu.is_none()
            && !self.editing_path(cx)
            && !self.has_pending_input(cx)
            && self.search.query.read(cx).accepted_value() == Some("")
    }

    pub(super) fn navigate_pending(&mut self, cx: &mut Context<Self>) {
        if !self.loading()
            && self.pending_directory.is_some()
            && self.can_follow(cx)
            && let Some(path) = self.pending_directory.take()
            && (!self.directory_ready || path != self.directory)
        {
            self.navigate_requested(path, ListingTarget::Follow, cx);
        }
    }

    // Shell reports can change while the request is in flight. Do not replace a
    // listing that the user has started searching or editing in the meantime.
    fn accept_follow(&mut self, path: &str, cx: &mut Context<Self>) -> bool {
        if self.followed_directory.as_deref() != Some(path) {
            if !self.directory_ready && self.followed_directory.is_none() {
                self.open_initial_directory(cx);
            }
            return false;
        }
        if self.directory_ready && !self.can_follow(cx) {
            self.pending_directory.clone_from(&self.followed_directory);
            return false;
        }
        true
    }

    pub(super) fn editing_path(&self, cx: &App) -> bool {
        !self.path_input.read(cx).is_read_only()
    }

    pub(super) fn begin_path_edit(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session_unavailable().is_some() {
            return;
        }
        self.path_input
            .update(cx, |input, cx| edit_path(input, &self.directory, cx));
        self.path_input.read(cx).focus_handle().focus(window, cx);
        cx.notify();
    }

    // A submission belongs to one edit, even when a later draft has identical text.
    pub(super) fn cancel_path_lookup(&mut self, cx: &mut Context<Self>) {
        if matches!(self.listing_task, Some((ListingSource::Address, _))) {
            self.cancel_listing();
            cx.notify();
        }
    }

    pub(super) fn cancel_path_edit(&mut self, cx: &mut Context<Self>) {
        if self.editing_path(cx) {
            self.cancel_path_lookup(cx);
            self.path_error = None;
            self.path_input
                .update(cx, |input, cx| display_path(input, &self.directory, cx));
            cx.notify();
        }
    }

    pub(super) fn submit_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editing_path(cx) || self.has_pending_input(cx) {
            return;
        }
        let Some(path) = self.path_input.read(cx).accepted_value().map(str::to_owned) else {
            return;
        };
        self.path_error = None;
        self.path_input.read(cx).focus_handle().focus(window, cx);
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

    pub(super) fn open_symlink(&mut self, path: String, cx: &mut Context<Self>) {
        self.navigate_requested(path, ListingTarget::OpenSymlink, cx);
    }

    pub(super) fn history_destination(
        &self,
        direction: NavigationDirection,
        cx: &App,
    ) -> Option<&str> {
        if self.busy_or_unavailable().is_some()
            || self.menu.is_some()
            || self.editing_path(cx)
            || self.has_pending_input(cx)
        {
            return None;
        }
        self.history.destination(direction)
    }

    pub(super) fn travel(
        &mut self,
        direction: NavigationDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(path) = self.history_destination(direction, cx) {
            if self.path_controls.contains_focused(window, cx) {
                self.focus_handle(cx).focus(window, cx);
            }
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
        if target.editor().is_none() {
            self.cancel_path_edit(cx);
        }
        // Opening a row already ended the previous search.
        if matches!(
            target,
            ListingTarget::Travel(_)
                | ListingTarget::Directory { .. }
                | ListingTarget::RevealPath(_)
        ) {
            self.cancel_file_search(cx);
        }
        self.load_directory(resolve_path(&self.directory, &requested), target, cx);
    }

    pub(super) fn refresh_directory(&mut self, cx: &mut Context<Self>) {
        if !self.loading() {
            self.refresh_directory_selecting(None, cx);
        }
    }

    fn can_apply_uploads(&self, cx: &App) -> bool {
        self.listing_unavailable().is_none()
            && self.menu.is_none()
            && self.drop_target.is_none()
            && !self.editing_path(cx)
    }

    pub(super) fn refresh_completed_uploads(&mut self, cx: &mut Context<Self>) {
        if self.queue.uploaded_paths.is_empty()
            || self.listing_task.is_some()
            || !self.can_apply_uploads(cx)
        {
            return;
        }
        // The transfer poll retries coalesced changes. Flush the last batch immediately.
        let now = cx.background_executor().now();
        if self
            .last_upload_refresh
            .is_some_and(|last| now.duration_since(last) < UPLOAD_REFRESH_INTERVAL)
            && self.queue.has_work()
        {
            return;
        }
        // A merged upload can change the folder currently being browsed at any depth.
        let uploads = std::mem::take(&mut self.queue.uploaded_paths);
        if !uploads.iter().any(|path| {
            within_remote_tree(&self.directory, path) || remote_parent(path) == self.directory
        }) {
            return;
        }

        // Read the current canonical path without disabling the browser. Foreground
        // navigation replaces this task and always wins over a late listing.
        self.last_upload_refresh = Some(now);
        let directory = self.directory.clone();
        let client = self.client.clone();
        let mut sort = self.sort;
        let refresh = cx.spawn(async move |this, cx| {
            let mut result = client.list_dir_sorted(&directory, sort).await;
            // The upload refresh leaves column headers active. Reuse the response if
            // the user changed the sort order while the request was in flight.
            while let Ok(entries) = &mut result
                && let Ok(latest) = this.read_with(cx, |this, _| this.sort)
                && latest != sort
            {
                sort = latest;
                let mut batch = std::mem::take(entries);
                *entries = cx
                    .background_executor()
                    .spawn(async move {
                        sort.sort_entries(&mut batch);
                        batch
                    })
                    .await;
            }
            let _ = this.update(cx, |this, cx| {
                if !this.can_apply_uploads(cx) {
                    this.cancel_listing();
                    return;
                }
                this.listing_task = None;
                match result {
                    Ok(entries) => {
                        this.generation = this.generation.wrapping_add(1);
                        let change = this.replace_listing(directory, entries, None);
                        this.sync_file_search(change, cx);
                    }
                    Err(error) => this.listing_failed(
                        &directory,
                        &ListingTarget::Directory { selected: None },
                        error,
                        cx,
                    ),
                }
                this.refresh_completed_uploads(cx);
                cx.notify();
            });
        });
        self.listing_task = Some((ListingSource::UploadRefresh(uploads), refresh));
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
            return;
        }
        // Enter must not download an unrelated file after an explicit reveal failed.
        if matches!(
            target,
            ListingTarget::RevealPath(None) | ListingTarget::Directory { selected: Some(_) }
        ) {
            self.select_only(None);
        }
        self.error = Some(message);
    }

    fn listing_failed(
        &mut self,
        requested: &str,
        target: &ListingTarget,
        error: SftpError,
        cx: &mut Context<Self>,
    ) {
        let message = rustterm::i18n::Message::with_arg(
            if matches!(target, ListingTarget::OpenSymlink) {
                i18n_key::TERMINAL_COULD_NOT_OPEN_ITEM_ERROR
            } else {
                i18n_key::SFTP_COULD_NOT_READ_DIRECTORY_ERROR
            },
            "error",
            rustterm::i18n::Message::from_error(error),
        );
        // Reopening the current path is a refresh. Its error belongs to the
        // unavailable listing even when the request came from the address bar.
        if same_remote_directory(requested, &self.directory) {
            self.directory_ready = false;
            self.drop_target = None;
            self.menu = None;
            let change = self.replace_listing(self.directory.clone(), Vec::new(), None);
            self.sync_file_search(change, cx);
            self.error = Some(message);
        } else {
            self.navigation_error(target, message);
        }
    }

    fn load_directory(&mut self, requested: String, target: ListingTarget, cx: &mut Context<Self>) {
        self.cancel_listing();
        self.blocked_selection = None;
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let source = if target.editor().is_some() {
            ListingSource::Address
        } else {
            ListingSource::Browser
        };
        self.error = None;
        self.notice = None;
        let client = self.client.clone();
        let sort = self.sort;
        let task = cx.background_executor().spawn(async move {
            let result = target.read(&client, &requested, sort).await;
            (requested, target, result)
        });
        let listing = cx.spawn(async move |this, cx| {
            let (requested, target, result) = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.closed || generation != this.generation {
                    return;
                }
                this.listing_task = None;
                // A slow response must not replace a corrected or cancelled draft.
                if (target.editor().is_some() && !this.matches_draft(&requested, cx))
                    || (matches!(target, ListingTarget::Follow)
                        && !this.accept_follow(&requested, cx))
                {
                    this.refresh_completed_uploads(cx);
                    cx.notify();
                    return;
                }
                match (&target, result) {
                    (_, Ok(ListingOutcome::Directory(listing))) => {
                        this.arrive(&requested, target, listing, cx)
                    }
                    (_, Ok(ListingOutcome::FileSymlink)) => {
                        this.blocked_selection = Some(SelectionAction::Download)
                    }
                    (ListingTarget::Travel(direction), Err(SftpError::MissingPath(_))) => {
                        this.history.skip_missing(*direction, &this.directory);
                        if let Some(next) = this.history_destination(*direction, cx) {
                            this.load_directory(next.to_owned(), target, cx);
                        }
                        this.notice = Some(i18n_key::SFTP_SKIPPED_MISSING_FOLDERS.into());
                    }
                    (
                        ListingTarget::Reconnect | ListingTarget::Follow,
                        Err(
                            SftpError::MissingPath(_)
                            | SftpError::Remote(_)
                            | SftpError::InvalidPath(_),
                        ),
                    ) if !this.directory_ready && this.client.is_connected() => {
                        this.load_directory(
                            ".".into(),
                            ListingTarget::Directory { selected: None },
                            cx,
                        );
                        this.notice = Some(rustterm::i18n::Message::with_arg(
                            if matches!(target, ListingTarget::Follow) {
                                i18n_key::SFTP_TERMINAL_DIRECTORY_UNAVAILABLE
                            } else {
                                i18n_key::SFTP_PREVIOUS_DIRECTORY_UNAVAILABLE
                            },
                            "path",
                            escaped_name(&requested).into_owned(),
                        ));
                    }
                    (_, Err(error)) => this.listing_failed(&requested, &target, error, cx),
                }
                this.refresh_completed_uploads(cx);
                cx.notify();
            });
        });
        self.listing_task = Some((source, listing));
        cx.notify();
    }

    fn matches_draft(&self, requested: &str, cx: &App) -> bool {
        let input = self.path_input.read(cx);
        !input.is_read_only()
            && !input.has_pending_input()
            && input
                .accepted_value()
                .is_some_and(|path| resolve_path(&self.directory, path) == requested)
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
        // A relative draft belongs to the folder where editing started.
        let keep_draft = editor.is_none() && self.editing_path(cx);
        if keep_draft && directory != self.directory && self.last_browsed_directory().is_some() {
            return;
        }
        let mut step = None;
        let mut entered = None;
        let mut position = None;
        match target {
            ListingTarget::EnterDirectory | ListingTarget::OpenSymlink => {
                entered = requested.rsplit('/').next()
            }
            ListingTarget::Travel(direction) => {
                step = Some(direction);
                position = self.history.take_position(&directory);
                if direction == Back
                    && position
                        .as_ref()
                        .is_none_or(|p| p.selected.is_empty() && p.cursor.is_none())
                {
                    selected = self.history.origin().map(|(_, entry)| entry.to_owned());
                }
            }
            ListingTarget::Directory { selected: name } => selected = name,
            ListingTarget::Reconnect | ListingTarget::Follow | ListingTarget::RevealPath(_) => {}
        }
        if selected.is_some() && step.is_none() {
            self.cancel_file_search(cx);
        } else if entered.is_some() || directory != self.directory {
            // Rematch text typed during the round trip against the destination.
            self.reset_search_preview();
        }
        let retracing = step == Some(Back) && self.history.origin().is_some();
        // Failed refreshes invalidate rows, not the location in history.
        if self.last_browsed_directory().is_some() {
            self.history
                .arrived(&self.directory, &directory, entered, step);
        }
        if !keep_draft && (editor.is_some() || directory != self.directory) {
            self.path_input
                .update(cx, |input, cx| display_path(input, &directory, cx));
        }
        let change = self.replace_listing(directory, entries, position);
        if let Some(name) = selected {
            let index = self.entries.iter().position(|entry| {
                entry.name == name && (step != Some(Back) || entry.is_dir || entry.is_symlink)
            });
            if let Some(index) = index {
                self.select_only(Some(index));
                self.scroll.scroll_to_item(index, ScrollStrategy::Center);
            } else if step.is_none() {
                self.select_only(None);
                self.error = Some(rustterm::i18n::Message::with_arg(
                    i18n_key::SFTP_ENTRY_NOT_FOUND,
                    "name",
                    escaped_name(&name).into_owned(),
                ));
            }
        } else if retracing && let Some(row) = self.selected_row() {
            // New siblings can push the folder we just left out of its saved viewport.
            ui::ensure_uniform_selection_visible(&self.scroll, row, px(FILE_ROW_HEIGHT), cx);
        }
        self.sync_file_search(change, cx);
        self.directory_ready = self.client.is_connected();
        if let Some(editor) = editor {
            let _ = editor.update(cx, |_, window, cx| {
                if self.path_controls.contains_focused(window, cx) {
                    self.focus_handle(cx).focus(window, cx);
                }
            });
        }
    }

    fn replace_listing(
        &mut self,
        directory: String,
        entries: Vec<SftpEntry>,
        position: Option<ListingPosition>,
    ) -> SearchChange {
        // Read visibility before the refreshed listing moves the viewport and row indices.
        let change = if self.search.current().is_some_and(|row| {
            !ui::visible_uniform_rows(&self.scroll, px(FILE_ROW_HEIGHT)).contains(&row)
        }) {
            SearchChange::ScrolledPastPreview
        } else {
            SearchChange::Listing
        };
        let position = if directory == self.directory {
            Some(self.listing_position())
        } else {
            self.first_click = None;
            if self.directory_ready {
                self.history
                    .remember(&self.directory, self.listing_position());
            }
            position
        };
        if let Some(position) = position {
            self.directory = directory;
            self.entries = entries;
            self.restore_position(position);
        } else {
            let (cursor, offset) = self.history.restore(&directory, &self.directory, &entries);
            self.entries = entries;
            self.directory = directory;
            self.select_only(cursor);
            self.set_scroll_offset(offset);
            if let Some(index) = cursor {
                self.scroll.scroll_to_item(index, ScrollStrategy::Center);
            }
        }
        change
    }

    pub(super) fn scroll_position(&self) -> ScrollPosition {
        let viewport = RowViewport::read(&self.scroll.0.borrow().base_handle, FILE_ROW_HEIGHT);
        ScrollPosition::capture(&self.entries, viewport, self.sort)
    }

    pub(super) fn restore_scroll(&mut self, position: ScrollPosition) {
        if self.sort == position.sort {
            self.set_scroll_offset(position.restore(&self.entries));
        } else if let Some(row) = self.primary_selection().or(self.cursor) {
            // Ctrl-click may have left the range anchor on a deselected row.
            if self.cursor.is_some_and(|cursor| cursor != row) {
                self.cursor = Some(row);
                self.anchor = Some(row);
            }
            self.scroll
                .scroll_to_item_strict(row, ScrollStrategy::Center);
        } else {
            self.scroll.scroll_to_item_strict(0, ScrollStrategy::Top);
        }
    }

    pub(super) fn listing_position(&self) -> ListingPosition {
        ListingPosition::capture(
            &self.entries,
            &self.selected,
            self.cursor,
            self.anchor,
            self.scroll_position(),
        )
    }

    pub(super) fn restore_position(&mut self, position: ListingPosition) {
        (self.selected, self.cursor, self.anchor) = position.selection(&self.entries);
        if let Some(anchor) = &position.anchor
            && self.anchor.is_none()
        {
            self.anchor = ui::restore_selection_anchor(
                anchor,
                position.selected.iter(),
                self.cursor,
                self.selected.iter().copied(),
            );
        }
        self.restore_scroll(position.scroll);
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

fn same_remote_directory(left: &str, right: &str) -> bool {
    // A failed request has no canonical path. Ignore separators and "." only.
    // The server must resolve ".." because a preceding folder may be a symlink.
    fn components(path: &str) -> impl Iterator<Item = &str> {
        path.split('/').filter(|part| !matches!(*part, "" | "."))
    }
    left.starts_with('/') == right.starts_with('/') && components(left).eq(components(right))
}

#[derive(PartialEq, Eq)]
pub(super) struct SavedEntry {
    name: String,
    is_dir: bool,
    is_symlink: bool,
}

impl SavedEntry {
    pub(super) fn capture(entry: &SftpEntry) -> Self {
        Self {
            name: entry.name.clone(),
            is_dir: entry.is_dir,
            is_symlink: entry.is_symlink,
        }
    }

    pub(super) fn matches(&self, entry: &SftpEntry) -> bool {
        self.name == entry.name
            && self.is_dir == entry.is_dir
            && self.is_symlink == entry.is_symlink
    }
}

pub(super) struct ScrollPosition {
    viewport: RowViewport,
    sort: FileSort,
    visible: Vec<SavedEntry>,
}

impl ScrollPosition {
    fn capture(entries: &[SftpEntry], viewport: RowViewport, sort: FileSort) -> Self {
        Self {
            visible: entries[viewport.anchor_rows(entries.len())]
                .iter()
                .map(SavedEntry::capture)
                .collect(),
            viewport,
            sort,
        }
    }

    fn restore(&self, entries: &[SftpEntry]) -> f32 {
        self.viewport.restore(
            entries.len(),
            self.visible
                .iter()
                .map(|saved| entries.iter().position(|entry| saved.matches(entry))),
        )
    }
}

pub(super) struct ListingPosition {
    selected: Vec<SavedEntry>,
    cursor: Option<SavedEntry>,
    anchor: Option<SavedEntry>,
    scroll: ScrollPosition,
}

impl ListingPosition {
    fn capture(
        entries: &[SftpEntry],
        selected: &BTreeSet<usize>,
        cursor: Option<usize>,
        anchor: Option<usize>,
        scroll: ScrollPosition,
    ) -> Self {
        let saved = |i: usize| entries.get(i).map(SavedEntry::capture);
        Self {
            selected: selected.iter().filter_map(|&i| saved(i)).collect(),
            cursor: cursor.and_then(saved),
            anchor: anchor.and_then(saved),
            scroll,
        }
    }

    fn selection(&self, entries: &[SftpEntry]) -> (BTreeSet<usize>, Option<usize>, Option<usize>) {
        let positions: HashMap<_, _> = entries
            .iter()
            .enumerate()
            .map(|(i, e)| (e.name.as_str(), i))
            .collect();
        let index = |saved: &SavedEntry| {
            positions
                .get(saved.name.as_str())
                .copied()
                .filter(|&i| saved.matches(&entries[i]))
        };
        (
            self.selected.iter().filter_map(index).collect(),
            self.cursor.as_ref().and_then(index),
            self.anchor.as_ref().and_then(index),
        )
    }
}

struct Visit {
    directory: String,
    position: ListingPosition,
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
    forward: VecDeque<Stop>,
}

impl DirectoryHistory {
    const LIMIT: usize = 32;

    pub(super) fn destination(&self, direction: NavigationDirection) -> Option<&str> {
        match direction {
            Back => self.back.back(),
            Forward => self.forward.back(),
        }
        .map(|stop| stop.directory.as_str())
    }

    pub(super) fn origin(&self) -> Option<(&str, &str)> {
        let stop = self.back.back()?;
        Some((&stop.directory, stop.via.as_deref()?))
    }

    fn skip_missing(&mut self, direction: NavigationDirection, current: &str) {
        let stops = match direction {
            Back => &mut self.back,
            Forward => &mut self.forward,
        };
        stops.pop_back();
        // A → missing → A is no longer a move. The next edge also no
        // longer describes a direct parent/child (or symlink) transition.
        while stops.back().is_some_and(|stop| stop.directory == current) {
            stops.pop_back();
        }
        if let Some(next) = stops.back_mut() {
            next.via = None;
        }
    }

    pub(super) fn renamed(&mut self, parent: &str, entry: &SftpEntry, new_path: &str) {
        let Some((_, name)) = new_path.rsplit_once('/') else {
            return;
        };
        let rename_child = |child: &mut Option<String>| {
            if let Some(child) = child
                && *child == entry.name
            {
                name.clone_into(child);
            }
        };
        for visit in &mut self.visits {
            if visit.directory == parent {
                let position = &mut visit.position;
                for saved in position
                    .selected
                    .iter_mut()
                    .chain(&mut position.cursor)
                    .chain(&mut position.anchor)
                    .chain(&mut position.scroll.visible)
                    .filter(|saved| saved.matches(entry))
                {
                    name.clone_into(&mut saved.name);
                }
            }
            rebase_directory(&mut visit.directory, entry, new_path);
        }
        // 'via' names the entry in the directory we left. On the forward
        // stack that directory is the previous stop, starting at the panel.
        for stop in &mut self.back {
            if stop.directory == parent {
                rename_child(&mut stop.via);
            }
            rebase_directory(&mut stop.directory, entry, new_path);
        }
        let mut from_parent = true;
        for stop in self.forward.iter_mut().rev() {
            if from_parent {
                rename_child(&mut stop.via);
            }
            from_parent = stop.directory == parent;
            rebase_directory(&mut stop.directory, entry, new_path);
        }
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
            self.forward.push_back(Stop {
                directory: from.into(),
                via: stop.via,
            });
            return;
        }
        let via = if step == Some(Forward) && self.destination(Forward) == Some(to) {
            self.forward.pop_back().and_then(|stop| stop.via)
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

    fn remember(&mut self, directory: &str, position: ListingPosition) {
        self.visits.retain(|visit| visit.directory != directory);
        if self.visits.len() == Self::LIMIT {
            self.visits.pop_front();
        }
        self.visits.push_back(Visit {
            directory: directory.into(),
            position,
        });
    }

    fn take_position(&mut self, directory: &str) -> Option<ListingPosition> {
        let index = self
            .visits
            .iter()
            .position(|visit| visit.directory == directory)?;
        self.visits.remove(index).map(|visit| visit.position)
    }

    fn restore(
        &self,
        directory: &str,
        previous: &str,
        entries: &[SftpEntry],
    ) -> (Option<usize>, f32) {
        let position = self
            .visits
            .iter()
            .find(|visit| visit.directory == directory)
            .map(|visit| &visit.position);
        let child = entries.iter().position(|entry| {
            (entry.is_dir || entry.is_symlink) && within_remote_tree(previous, &entry.path)
        });
        let cursor = child.or_else(|| {
            let position = position?;
            let saved = position
                .cursor
                .as_ref()
                .filter(|cursor| position.selected.contains(cursor))?;
            entries.iter().position(|entry| saved.matches(entry))
        });
        (cursor, position.map_or(0., |p| p.scroll.restore(entries)))
    }
}

#[cfg(all(test, target_os = "linux"))]
pub(super) fn finish_listing(files: &Entity<FileTransferView>, cx: &mut gpui::VisualTestContext) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        if !files.read_with(cx, |files, _| {
            files.listing_task.is_some() || files.mutating
        }) {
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
    fn sftp_listing_arrives_already_in_selected_order(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        let client = files.read_with(cx, |view, _| view.client.clone());
        for folder in ["item-2", "item-10"] {
            server
                .block_on(client.mkdir(&format!("/srv/build/{folder}")))
                .unwrap();
        }
        let mut sort = FileSort::default();
        sort.select(ui::file_sort::Column::Name);
        let result = server
            .block_on(ListingTarget::Reconnect.read(&client, "/srv/build", sort))
            .unwrap();
        let ListingOutcome::Directory(listing) = result else {
            panic!("expected directory");
        };
        assert_eq!(
            listing
                .entries
                .iter()
                .filter(|entry| entry.is_dir)
                .map(|e| &*e.name)
                .collect::<Vec<_>>(),
            ["item-10", "item-2"]
        );
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn first_shift_click_anchors_the_next_range(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        files.update_in(cx, |view, _, cx| {
            view.entries = ["a", "b", "c", "d"].map(entry).into();
            cx.notify();
        });
        cx.run_until_parked();
        let list = cx.debug_bounds("sftp-drop-zone").unwrap();
        for index in [1., 3.] {
            let point = gpui::point(
                list.center().x,
                list.top() + px((index + 0.5) * FILE_ROW_HEIGHT),
            );
            cx.simulate_click(point, gpui::Modifiers::shift());
        }
        files.read_with(cx, |view, _| {
            assert_eq!(view.selected, BTreeSet::from([1, 2, 3]));
            assert_eq!(view.anchor, Some(1));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn sftp_history_restores_ranges_and_scroll_only_for_surviving_entries(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        files.update_in(cx, |view, _, cx| {
            let listing = |path: &str, entries| DirectoryListing {
                directory: path.into(),
                entries,
                selected: None,
            };
            let mut initial = ["a", "b", "c", "d", "shortcut"].map(entry);
            initial[4].is_symlink = true;
            view.arrive(
                "/data",
                ListingTarget::Reconnect,
                listing("/data", initial.into()),
                cx,
            );
            view.selected = BTreeSet::from([1, 2, 3, 4]);
            view.anchor = Some(1);
            view.cursor = Some(4);
            view.set_scroll_offset(FILE_ROW_HEIGHT + 3.);
            let other = || listing("/other", ["x", "y", "z"].map(entry).into());
            view.arrive("/data/shortcut", ListingTarget::EnterDirectory, other(), cx);
            view.selected = BTreeSet::from([0, 2]);
            view.anchor = Some(2);
            view.cursor = Some(0);
            let mut reordered = ["c", "a", "b", "shortcut"].map(entry);
            reordered[0].is_symlink = true;
            reordered[3].is_symlink = true;
            view.arrive(
                "/data",
                ListingTarget::Travel(Back),
                listing("/data", reordered.into()),
                cx,
            );
            assert_eq!(view.selected, BTreeSet::from([2, 3]));
            assert_eq!((view.cursor, view.anchor), (Some(3), Some(2)));
            assert_eq!(
                view.scroll.0.borrow().base_handle.offset().y,
                px(-2. * FILE_ROW_HEIGHT - 3.)
            );
            assert!(view.scroll.0.borrow().deferred_scroll_to_item.is_none());
            view.arrive("/other", ListingTarget::Travel(Forward), other(), cx);
            assert_eq!(view.selected, BTreeSet::from([0, 2]));
            assert_eq!((view.cursor, view.anchor), (Some(0), Some(2)));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn rejected_folder_names_remain_editable_and_success_selects_the_result(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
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

        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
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
            view.drive_queue(view.queue.summary_batch, cx);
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
            view.terminal
                .read(cx)
                .focus_handle()
                .clone()
                .focus(window, cx);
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
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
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
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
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
    fn browse_data_without_following(
        files: &Entity<FileTransferView>,
        cx: &mut gpui::VisualTestContext,
    ) {
        files.update_in(cx, |view, window, cx| {
            view.terminal
                .update(cx, |terminal, _| terminal.set_sftp_follow(false));
            view.navigate("/data".into(), cx);
            view.focus_handle(cx).focus(window, cx);
        });
        finish_listing(files, cx);
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn sftp_follow_button_preserves_the_address_edit_until_submit_or_cancel(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        for (key, expected) in [("enter", "/other"), ("escape", "/srv/build")] {
            browse_data_without_following(&files, cx);
            cx.simulate_keystrokes("ctrl-l");
            cx.simulate_input("/othr");
            cx.simulate_keystrokes("left");
            let button = cx.debug_bounds("follow-terminal").unwrap();
            cx.simulate_click(button.center(), Default::default());
            finish_listing(&files, cx);
            cx.update(|window, cx| {
                let view = files.read(cx);
                assert_eq!(view.followed_directory(), Some("/srv/build"));
                assert_eq!(view.directory, "/data");
                assert!(view.path_input.read(cx).focus_handle().is_focused(window));
            });
            cx.simulate_input("e");
            files.read_with(cx, |view, cx| {
                assert_eq!(view.path_input.read(cx).value(), "/other")
            });
            cx.simulate_keystrokes(key);
            finish_listing(&files, cx);
            files.read_with(cx, |view, _| assert_eq!(view.directory, expected));
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn sftp_leaving_more_for_the_terminal_resumes_directory_follow(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        browse_data_without_following(&files, cx);
        cx.simulate_keystrokes("ctrl-l");
        cx.simulate_input("/draft");
        files.update_in(cx, |_, _, cx| cx.emit(FileTransferEvent::ToggleFollow));
        finish_listing(&files, cx);
        let more = files.read_with(cx, |view, _| view.menu_button.unwrap().center());
        cx.simulate_click(more, Default::default());
        let shell = files.read_with(cx, |view, cx| {
            assert!(view.panel_menu_open());
            assert_eq!(view.directory, "/data");
            view.terminal.read(cx).focus_handle().clone()
        });
        cx.update(|window, cx| shell.focus(window, cx));
        finish_listing(&files, cx);
        cx.update(|window, cx| {
            assert!(shell.is_focused(window));
            assert_eq!(files.read(cx).directory, "/srv/build");
            assert_eq!(files.read(cx).path_input.read(cx).value(), "/srv/build");
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn sftp_follow_resumes_after_dismissing_a_rejected_search(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        browse_data_without_following(&files, cx);
        crate::app::text_input::paste_oversized_text(cx);
        assert!(cx.debug_bounds("input-validation-error").is_some());
        files.update_in(cx, |_, _, cx| cx.emit(FileTransferEvent::ToggleFollow));
        finish_listing(&files, cx);
        files.read_with(cx, |view, _| assert_eq!(view.directory, "/data"));
        cx.simulate_keystrokes("escape");
        finish_listing(&files, cx);
        files.read_with(cx, |view, _| assert_eq!(view.directory, "/srv/build"));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn sftp_follow_waits_for_the_file_search_before_changing_directory(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        for already_loading in [false, true] {
            browse_data_without_following(&files, cx);
            if already_loading {
                files.update_in(cx, |view, _, cx| {
                    view.terminal
                        .update(cx, |terminal, _| terminal.set_sftp_follow(true));
                    view.follow_directory(Some("/srv/build".into()), cx);
                    assert!(view.loading());
                    view.search
                        .query
                        .update(cx, |input, cx| input.insert_text("report", cx));
                });
            } else {
                cx.simulate_input("report");
                files.update_in(cx, |_, _, cx| cx.emit(FileTransferEvent::ToggleFollow));
            }
            finish_listing(&files, cx);
            files.read_with(cx, |view, cx| {
                assert_eq!(view.followed_directory(), Some("/srv/build"));
                assert_eq!(view.directory, "/data");
                assert_eq!(view.search.query.read(cx).value(), "report");
                assert_eq!(view.search.current(), Some(0));
            });
            cx.simulate_keystrokes("escape");
            finish_listing(&files, cx);
            files.read_with(cx, |view, _| assert_eq!(view.directory, "/srv/build"));
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn sftp_follow_off_ignores_late_directory_responses_and_keeps_the_selection(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        files.update_in(cx, |view, _, cx| {
            view.terminal
                .update(cx, |terminal, _| terminal.set_sftp_follow(false));
            view.reveal_path("/data/report.txt".into(), cx);
        });
        finish_listing(&files, cx);
        files.update_in(cx, |view, _, cx| {
            view.follow_directory(Some("/srv/build".into()), cx);
            assert!(view.loading());
            view.follow_directory(None, cx);
        });
        finish_listing(&files, cx);
        files.read_with(cx, |view, _| {
            assert_eq!(view.directory, "/data");
            assert_eq!(view.selected, BTreeSet::from([0]));
            assert_eq!(view.history.destination(Back), Some("/srv/build"));
            assert!(view.error.is_none());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn sftp_follow_opens_home_when_the_initial_shell_path_is_missing(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::interaction::WindowState;
        use rustterm::config::{AppPaths, Profile};
        app.background_executor.allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::discover(Some(dir.path().to_owned())).unwrap();
        let (_server, config, [session]) =
            crate::app::test_ssh::with_session_outputs(dir.path(), [("/missing", "Ready")], |_| {});
        let client = session.sftp().unwrap();
        let (terminal, cx) = app.add_window_view(|window, cx| {
            let mut terminal = TerminalView::new(
                1,
                "Files".into(),
                Ok(session),
                &Default::default(),
                WindowState::new(window, &paths),
                window,
                cx,
            );
            terminal.set_profile(&Profile::ssh("Files", config), cx);
            terminal.set_sftp_follow(true);
            terminal
        });
        cx.run_until_parked();
        let files = cx.update(|window, cx| {
            assert_eq!(terminal.read(cx).sftp_follow().target(), Some("/missing"));
            cx.new(|cx| FileTransferView::new(client, terminal, PromptGate::default(), window, cx))
        });
        finish_listing(&files, cx);
        files.read_with(cx, |view, cx| {
            assert_eq!(view.directory, "/srv/build");
            assert_eq!(view.path_input.read(cx).value(), "/srv/build");
            assert!(view.directory_ready);
            assert!(view.notice.as_ref().unwrap().render().contains("/missing"));
            assert!(view.error.is_none());
            assert!(view.history.destination(Back).is_none());
        });
        // A later failure must leave the already usable folder and its selection intact.
        files.update_in(cx, |view, _, cx| {
            view.reveal_path("/data/report.txt".into(), cx);
        });
        finish_listing(&files, cx);
        files.update_in(cx, |view, _, cx| {
            view.follow_directory(Some("/missing".into()), cx)
        });
        finish_listing(&files, cx);
        files.read_with(cx, |view, _| {
            assert_eq!(view.directory, "/data");
            assert_eq!(view.selected, BTreeSet::from([0]));
            assert!(view.directory_ready);
            assert!(view.error.is_some());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn desktop_drag_holds_the_displayed_sftp_directory_until_exit(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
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
            assert!(!view.loading());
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
    fn desktop_drop_after_typing_uploads_once_to_the_hovered_folder(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        let local = dir.path().join("note.txt");
        std::fs::write(&local, b"test").unwrap();
        files.update_in(cx, |view, _, cx| {
            view.entries = vec![SftpEntry {
                is_dir: true,
                path: "/srv/build/docs".into(),
                ..entry("docs")
            }];
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("a");
        let zone = cx.debug_bounds("sftp-drop-zone").unwrap();
        let position = gpui::point(zone.center().x, zone.top() + px(FILE_ROW_HEIGHT / 2.));
        cx.simulate_event(gpui::FileDropEvent::Entered {
            position,
            paths: gpui::ExternalPaths([local].into_iter().collect()),
        });
        cx.simulate_event(gpui::FileDropEvent::Pending { position });
        files.read_with(cx, |view, _| assert!(view.dropping_into(0)));
        cx.simulate_event(gpui::FileDropEvent::Submit { position });
        files.read_with(cx, |view, _| {
            assert_eq!(view.queue.rows.len(), 1);
            assert_eq!(view.queue.rows[0].remote, "/srv/build/docs/note.txt");
            assert!(view.drop_target.is_none());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn desktop_drag_previews_the_folder_and_queues_only_that_upload(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        let local = dir.path().join("附件.pdf");
        std::fs::write(&local, b"test").unwrap();
        files.update_in(cx, |view, _, cx| {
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
        });
        cx.run_until_parked();
        let zone = cx.debug_bounds("sftp-drop-zone").unwrap();
        let folder = gpui::point(zone.center().x, zone.top() + px(FILE_ROW_HEIGHT / 2.));
        let symlink = gpui::point(folder.x, folder.y + px(FILE_ROW_HEIGHT));
        let paths = gpui::ExternalPaths([local.clone()].into_iter().collect());
        cx.simulate_event(gpui::FileDropEvent::Entered {
            position: symlink,
            paths: paths.clone(),
        });
        files.read_with(cx, |view, _| assert!(view.drop_target.is_none()));
        cx.simulate_event(gpui::FileDropEvent::Pending { position: folder });
        assert!(
            cx.debug_bounds("sftp-drop-folder")
                .unwrap()
                .contains(&folder)
        );
        cx.simulate_event(gpui::FileDropEvent::Submit {
            position: zone.center(),
        });
        files.read_with(cx, |view, _| {
            assert!(
                view.queue.rows.is_empty(),
                "no fallback to the containing directory"
            );
        });
        cx.simulate_event(gpui::FileDropEvent::Entered {
            position: folder,
            paths,
        });
        cx.simulate_event(gpui::FileDropEvent::Submit { position: folder });
        cx.simulate_event(gpui::FileDropEvent::Submit { position: folder });
        files.read_with(cx, |view, _| {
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
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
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
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"contents").unwrap();
        cx.simulate_event(gpui::FileDropEvent::Entered {
            position,
            paths: gpui::ExternalPaths([file].into_iter().collect()),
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
        files.update_in(cx, |view, _, cx| view.refresh_directory(cx));
        cx.simulate_event(gpui::FileDropEvent::Submit { position });
        files.read_with(cx, |view, _| {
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
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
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
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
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
    fn rejected_path_paste_does_not_open_the_previous_file(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        cx.simulate_keystrokes("ctrl-l");
        cx.simulate_input("/data/report.txt");
        crate::app::text_input::paste_oversized_text(cx);
        assert!(cx.debug_bounds("sftp-error").is_some());
        cx.simulate_keystrokes("enter");
        finish_listing(&files, cx);
        files.update_in(cx, |files, window, cx| {
            assert_eq!(files.directory, "/srv/build");
            assert!(files.path_input.read(cx).focus_handle().is_focused(window));
            assert!(files.history.destination(Back).is_none());
        });
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("/data");
        cx.simulate_keystrokes("enter");
        finish_listing(&files, cx);
        files.read_with(cx, |files, _| {
            assert_eq!(files.directory, "/data");
            assert!(files.selected_entries().is_empty());
            assert!(files.visible_error().is_none());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn cancelled_or_corrected_paths_ignore_outstanding_responses(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        for cancel in [false, true] {
            files.update_in(cx, |files, window, cx| {
                files.begin_path_edit(window, cx);
                files
                    .path_input
                    .update(cx, |input, cx| input.set_value("/data/report.txt", cx));
                files.submit_path(window, cx);
                assert!(files.loading());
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
    fn file_search_failed_refresh_retires_stale_rows_until_the_directory_recovers(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        let client = files.read_with(cx, |view, _| view.client.clone());
        server.block_on(client.mkdir("/data/team")).unwrap();
        server.block_on(client.mkdir("/data/team/item")).unwrap();
        files.update_in(cx, |view, window, cx| {
            view.navigate("/data/team".into(), cx);
            view.focus_handle(cx).focus(window, cx);
        });
        finish_listing(&files, cx);
        cx.simulate_keystrokes("home");
        assert_eq!(files.read_with(cx, |view, _| view.selected.len()), 1);
        server
            .block_on(client.rename("/data/team", "/data/moved"))
            .unwrap();
        cx.simulate_keystrokes("f5");
        finish_listing(&files, cx);
        files.read_with(cx, |view, _| {
            assert!(view.visible_error().is_some());
            assert!(
                view.listing_unavailable().is_some(),
                "the deleted folder still accepts uploads"
            );
            assert!(view.entries.is_empty() && view.selected.is_empty());
        });
        server
            .block_on(client.rename("/data/moved", "/data/team"))
            .unwrap();
        cx.simulate_keystrokes("f5");
        finish_listing(&files, cx);
        files.read_with(cx, |view, _| {
            assert!(view.listing_unavailable().is_none());
            assert_eq!(view.entries.len(), 1);
            assert!(view.selected.is_empty());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn a_new_relative_path_edit_keeps_its_base_while_back_is_loading(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        let client = files.read_with(cx, |view, _| view.client.clone());
        for path in ["/data", "/other"] {
            server
                .block_on(client.mkdir(&format!("{path}/child")))
                .unwrap();
            files.update_in(cx, |view, _, cx| view.navigate(path.into(), cx));
            finish_listing(&files, cx);
        }
        files.update_in(cx, |view, window, cx| {
            view.travel(Back, window, cx);
            assert!(view.loading());
            view.begin_path_edit(window, cx);
            view.path_input
                .update(cx, |field, cx| field.insert_text("child", cx));
        });
        finish_listing(&files, cx);
        files.read_with(cx, |view, cx| {
            assert_eq!(view.path_input.read(cx).value(), "child");
            assert_eq!(view.directory, "/other");
            assert_eq!(view.history.destination(Back), Some("/data"));
        });
        cx.simulate_keystrokes("enter");
        finish_listing(&files, cx);
        files.read_with(cx, |view, _| assert_eq!(view.directory, "/other/child"));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn a_slow_symlink_lookup_cannot_replace_a_new_path_edit(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        let original = files.update_in(cx, |view, window, cx| {
            view.entries = vec![SftpEntry {
                path: "/other".into(),
                is_symlink: true,
                ..entry("link")
            }];
            view.open_entry(0, window, cx);
            assert!(view.loading());
            view.begin_path_edit(window, cx);
            view.path_input
                .update(cx, |field, cx| field.insert_text("/data", cx));
            view.directory.clone()
        });
        finish_listing(&files, cx);
        files.read_with(cx, |view, cx| {
            assert_eq!(view.path_input.read(cx).value(), "/data");
            assert_eq!(view.directory, original);
        });
        cx.simulate_keystrokes("enter");
        finish_listing(&files, cx);
        files.read_with(cx, |view, _| assert_eq!(view.directory, "/data"));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn opening_symlinks_browses_folders_but_never_downloads_files(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        files.update_in(cx, |view, window, cx| {
            view.entries = [
                ("report-link", "/data/report.txt"),
                ("folder-link", "/data"),
            ]
            .map(|(name, path)| SftpEntry {
                path: path.into(),
                is_symlink: true,
                ..entry(name)
            })
            .into();
            view.focus_handle(cx).focus(window, cx);
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("home enter");
        finish_listing(&files, cx);
        files.read_with(cx, |view, _| {
            assert_eq!(view.directory, "/srv/build");
            assert!(view.visible_error().is_some());
            assert!(view.queue.rows.is_empty());
        });
        assert!(cx.debug_bounds("picker-filename").is_none());
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("sftp-error").is_none(),
            "the file warning followed the selection onto a browsable folder"
        );
        cx.simulate_keystrokes("enter");
        finish_listing(&files, cx);
        files.read_with(cx, |view, _| {
            assert_eq!(view.directory, "/data");
            assert!(view.visible_error().is_none());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn skipping_a_missing_history_entry_respects_a_new_path_edit(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        let client = files.read_with(cx, |view, _| view.client.clone());
        server.block_on(client.mkdir("/data/old")).unwrap();
        for path in ["/data/old", "/other"] {
            files.update_in(cx, |view, _, cx| view.navigate(path.into(), cx));
            finish_listing(&files, cx);
        }
        server
            .block_on(client.rename("/data/old", "/data/new"))
            .unwrap();
        files.update_in(cx, |view, window, cx| {
            view.travel(Back, window, cx);
            assert!(view.loading());
            view.begin_path_edit(window, cx);
            view.path_input
                .update(cx, |field, cx| field.insert_text("child", cx));
        });
        finish_listing(&files, cx);
        files.read_with(cx, |view, cx| {
            assert_eq!(view.path_input.read(cx).value(), "child");
            assert_eq!(
                view.directory, "/other",
                "the base of the relative draft changed"
            );
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_skips_missing_folders_in_both_directions(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        let client = files.read_with(cx, |view, _| view.client.clone());
        for path in ["/data/a", "/data/b"] {
            server.block_on(client.mkdir(path)).unwrap();
        }
        for path in ["/data/a", "/data/b", "/other"] {
            files.update_in(cx, |view, _, cx| view.navigate(path.into(), cx));
            finish_listing(&files, cx);
            files.read_with(cx, |view, _| assert_eq!(view.directory, path));
        }
        cx.simulate_keystrokes("alt-left");
        finish_listing(&files, cx);
        files.read_with(cx, |view, _| assert_eq!(view.directory, "/data/b"));
        for (old, new, key, expected) in [
            ("/data/a", "/data/gone-a", "alt-left", "/srv/build"),
            ("/data/b", "/data/gone-b", "alt-right", "/other"),
        ] {
            server.block_on(client.rename(old, new)).unwrap();
            cx.simulate_keystrokes(key);
            finish_listing(&files, cx);
            files.read_with(cx, |view, _| {
                assert_eq!(view.directory, expected);
                assert!(view.visible_error().is_none());
                assert!(view.notice.is_some());
            });
        }
        cx.simulate_keystrokes("alt-left");
        finish_listing(&files, cx);
        files.read_with(cx, |view, _| {
            assert_eq!(view.directory, "/srv/build");
            assert_eq!(view.history.destination(Back), None);
            assert!(view.notice.is_none());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_tracks_a_folder_renamed_in_the_file_panel(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (server, files) = test_support::open_files(&ws, dir.path(), cx);
        finish_listing(&files, cx);
        let client = files.read_with(cx, |view, _| view.client.clone());
        server.block_on(client.mkdir("/data/logs")).unwrap();
        files.update_in(cx, |view, _, cx| view.navigate("/data".into(), cx));
        finish_listing(&files, cx);
        files.update_in(cx, |view, _, cx| {
            view.enter_directory("/data/logs".into(), cx)
        });
        finish_listing(&files, cx);
        cx.simulate_keystrokes("alt-left");
        finish_listing(&files, cx);
        files.update_in(cx, |view, window, cx| view.begin_name(true, window, cx));
        cx.simulate_input("archives");
        cx.simulate_keystrokes("enter");
        finish_listing(&files, cx);
        files.read_with(cx, |view, _| {
            assert_eq!(view.selected_entries()[0].name, "archives")
        });
        cx.simulate_keystrokes("alt-right");
        finish_listing(&files, cx);
        files.read_with(cx, |view, _| {
            assert_eq!(view.directory, "/data/archives");
            assert_eq!(view.history.origin(), Some(("/data", "archives")));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn path_history_retraces_jumps_and_discards_forward_after_a_new_branch(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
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
    fn moving_a_folder_only_rebases_completed_uploads_inside_it() {
        let mut queue = TransferQueue::default();
        let jobs = ["logs/2026", "logs-old", "logs/pending"].map(|directory| TransferJob {
            direction: Direction::Upload,
            name: "build.zip".into(),
            local: LocalTarget::Ready("build.zip".into()),
            remote: format!("/data/{directory}/build.zip"),
        });
        assert!(queue.enqueue(jobs.into(), SftpConflictPolicy::Rename));
        for row in &mut queue.rows[..2] {
            row.finish_locally(
                SftpTransferState::Completed(SftpTransferOutcome::Transferred {
                    name: "build.zip".into(),
                    files: 1,
                    skipped: 0,
                    needs_names: Default::default(),
                }),
                &mut queue.plans,
            );
        }
        let folder = SftpEntry {
            is_dir: true,
            ..entry("logs")
        };
        queue.renamed(&folder, "/data/archive");
        assert!(
            queue.rows[0]
                .path_hint()
                .contains("/data/archive/2026/build.zip")
        );
        assert!(
            queue.rows[1]
                .path_hint()
                .contains("/data/logs-old/build.zip")
        );
        assert!(
            queue.rows[2]
                .path_hint()
                .contains("/data/logs/pending/build.zip")
        );
    }

    #[test]
    fn history_rename_moves_nested_visits_without_touching_a_similar_name() {
        let mut history = DirectoryHistory::default();
        history.arrived("/data/logs-old", "/data/logs/2026", None, None);
        history.arrived("/data/logs/2026", "/data", None, None);
        let files = [entry("a"), entry("b")];
        history.remember(
            "/data/logs/2026",
            ListingPosition::capture(
                &files,
                &BTreeSet::from([1]),
                Some(1),
                Some(1),
                scroll_at(&files, 4.),
            ),
        );
        let folder = SftpEntry {
            is_dir: true,
            ..entry("logs")
        };
        history.renamed("/data", &folder, "/data/archives");
        assert_eq!(history.destination(Back), Some("/data/archives/2026"));
        assert_eq!(
            history.restore("/data/archives/2026", "/data", &files),
            (Some(1), 4.)
        );
        history.arrived("/data", "/data/archives/2026", None, Some(Back));
        assert_eq!(history.destination(Back), Some("/data/logs-old"));
    }

    #[test]
    fn history_does_not_get_stuck_after_the_last_folder_disappears() {
        let mut history = DirectoryHistory::default();
        history.arrived("/work", "/cache", None, None);
        history.arrived("/cache", "/work", None, None);
        assert_eq!(history.destination(Back), Some("/cache"));
        history.skip_missing(Back, "/work");
        assert_eq!(history.destination(Back), None);
        assert_eq!(history.destination(Forward), None);
    }

    #[test]
    fn reopening_the_file_browser_restores_its_directory_unless_following_the_shell() {
        assert!(matches!(
            initial_listing(None, Some("/srv/app logs")),
            ("/srv/app logs", ListingTarget::Reconnect)
        ));
        assert!(matches!(
            initial_listing(Some("/work"), Some("/srv/logs")),
            ("/work", ListingTarget::Follow)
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

    fn scroll_at(entries: &[SftpEntry], offset: f32) -> ScrollPosition {
        ScrollPosition::capture(
            entries,
            RowViewport {
                offset,
                height: FILE_ROW_HEIGHT * 3.,
                row_height: FILE_ROW_HEIGHT,
            },
            FileSort::default(),
        )
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn browsing_preserves_selected_path_text_when_the_selection_is_deleted() {
        gpui_platform::headless().run(|cx| {
            let path = cx.new(|cx| path_input("/srv/app", cx));
            path.update(cx, |path, cx| {
                path.select_all(cx);
                assert_eq!(path.selected_text(), Some("/srv/app"));
                path.insert_text("", cx);
                assert_eq!(path.value(), "/srv/app");
                edit_path(path, "/srv/app", cx);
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
            scroll_at(&previous, 2. * FILE_ROW_HEIGHT),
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
        let folder = || SftpEntry {
            is_dir: true,
            ..entry("logs")
        };
        let entries = [entry("a"), entry("b"), folder()];
        history.remember(
            "/data",
            ListingPosition::capture(
                &entries,
                &BTreeSet::from([2]),
                Some(2),
                Some(2),
                scroll_at(&entries, FILE_ROW_HEIGHT + 5.),
            ),
        );
        let reordered = [entry("0"), entry("a"), entry("b"), folder()];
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
