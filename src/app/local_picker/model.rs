use crate::app::ui::{
    self,
    file_sort::{FileKey, FileSort},
};
use rustterm::session::FileNameKey;
use std::{
    collections::{BTreeSet, HashSet},
    ffi::OsStr,
    fs, io,
    path::{Component, Path, PathBuf},
    time::SystemTime,
};

#[path = "places.rs"]
mod locations;
pub(super) use locations::{Place, PlaceKind, places};
pub(super) use rustterm::session::local_transfer_path as save_target;

#[cfg(test)]
thread_local! {
    static SIZE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PickerMode {
    Files,
    RdpFile,
    Directory,
    FilesAndDirectories,
    SaveFile,
}

impl PickerMode {
    pub(super) fn selects_sources(self) -> bool {
        matches!(self, Self::Files | Self::FilesAndDirectories)
    }

    pub(super) fn needs_destination(self) -> bool {
        matches!(self, Self::Directory | Self::SaveFile)
    }

    pub(super) fn accepts(self, is_dir: bool) -> bool {
        match self {
            Self::Files | Self::RdpFile | Self::SaveFile => !is_dir,
            Self::Directory => is_dir,
            Self::FilesAndDirectories => true,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
}

impl Entry {
    fn sort_key(&self) -> (bool, FileNameKey<'_>, &Path) {
        (!self.is_dir, FileNameKey(&self.name), &self.path)
    }

    fn identity(&self) -> (&OsStr, bool) {
        (self.path.as_os_str(), self.is_dir)
    }
}

#[derive(Clone, Debug)]
enum UnlistedTarget {
    CurrentFolder,
    NewFile(PathBuf),
}

#[derive(Clone, Debug, Default)]
struct SelectionSize {
    bytes: u128,
    unknown: usize,
}

impl SelectionSize {
    fn change(&mut self, entry: &Entry, added: bool) {
        #[cfg(test)]
        SIZE_READS.set(SIZE_READS.get() + 1);
        match (entry.size, added) {
            (Some(size), true) => self.bytes += u128::from(size),
            (Some(size), false) => self.bytes -= u128::from(size),
            (None, true) => self.unknown += 1,
            (None, false) => self.unknown -= 1,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Directory {
    pub path: PathBuf,
    entries: Vec<Entry>,
    // Cursor, checks and anchor use display rows. Sorting remaps all three
    // through stable entry indices, so extending a range never scans the list.
    order: Vec<usize>,
    mode: PickerMode,
    selected: BTreeSet<usize>,
    total: SelectionSize,
    anchor: Option<usize>,
    // A new filename or the current folder can be chosen without checking a row.
    // No checked row and no such target means the user must choose again.
    unlisted_target: Option<UnlistedTarget>,
}

impl Directory {
    /// Blocking filesystem work. Typing a file path selects it in its parent.
    pub(super) fn open(path: &Path, mode: PickerMode) -> io::Result<Self> {
        // A trailing slash or "/." requires a directory. Inspect the final
        // component itself so a trailing slash cannot make metadata follow a link.
        let target = path.components().as_path();
        let accepts_file = mode.accepts(false) && target.as_os_str() == path.as_os_str();
        let can_create = accepts_file && mode == PickerMode::SaveFile;
        let path = std::path::absolute(target)?;
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() => return Self::read_directory(&path, mode),
            Ok(metadata) if accepts_file && metadata.is_file() => {}
            Err(e) if can_create && e.kind() == io::ErrorKind::NotFound => {}
            Ok(_) => return Err(io::ErrorKind::InvalidInput.into()),
            Err(e) => return Err(e),
        }
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let mut listing = Self::browse(parent, mode)?;
        let find = |name: &OsStr| {
            listing
                .entries
                .iter()
                .position(|e| e.path.file_name() == Some(name))
        };
        let index = find(name);
        #[cfg(windows)]
        let index = index.or_else(|| {
            // Windows accepts a differently cased name or a short 8.3 alias.
            // Resolve it before matching instead of folding names in case-sensitive directories.
            fs::canonicalize(&path)
                .ok()
                .and_then(|p| p.file_name().and_then(find))
        });
        if let Some(index) = index {
            listing.select(index);
        } else if mode == PickerMode::SaveFile {
            listing.unlisted_target = Some(UnlistedTarget::NewFile(listing.path.join(name)));
        } else {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(listing)
    }

    /// A refresh can restore checks by name. Don't follow a replacement link
    /// into a different folder when reopening a known directory.
    pub(super) fn reopen(directory: &Path, mode: PickerMode) -> io::Result<Self> {
        let directory = directory.components().as_path();
        if !directory.symlink_metadata()?.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Self::read_directory(directory, mode)
    }

    /// A known location such as Downloads may itself be a link. Keep its
    /// resolved directory for subsequent selections and refreshes.
    pub(super) fn browse(directory: &Path, mode: PickerMode) -> io::Result<Self> {
        let directory = directory.components().as_path();
        if directory.symlink_metadata()?.is_symlink() {
            return Self::read_directory(&fs::canonicalize(directory)?, mode);
        }
        Self::read_directory(directory, mode)
    }

    fn read_directory(directory: &Path, mode: PickerMode) -> io::Result<Self> {
        // Resolve .. through the filesystem so that the displayed parent matches
        // what the OS opened, even when a prefix is a link.
        let directory = if directory.components().any(|c| c == Component::ParentDir) {
            fs::canonicalize(directory)?
        } else {
            directory.to_owned()
        };
        let mut entries = Vec::new();
        for child in directory.read_dir()?.flatten() {
            let Ok(metadata) = child.metadata() else {
                // An unreadable or vanished child does not prevent browsing its siblings.
                continue;
            };
            if mode == PickerMode::RdpFile
                && metadata.is_file()
                && !crate::app::is_rdp_file(&child.path())
            {
                continue;
            }
            if metadata.is_dir() || (metadata.is_file() && mode != PickerMode::Directory) {
                entries.push(Entry {
                    path: child.path(),
                    name: child.file_name().to_string_lossy().into_owned(),
                    is_dir: metadata.is_dir(),
                    size: metadata.is_file().then_some(metadata.len()),
                    modified: metadata.modified().ok(),
                });
            }
        }
        entries.sort_unstable_by(|a, b| a.sort_key().cmp(&b.sort_key()));
        Ok(Self {
            unlisted_target: mode
                .needs_destination()
                .then_some(UnlistedTarget::CurrentFolder),
            path: directory,
            order: (0..entries.len()).collect(),
            entries,
            mode,
            selected: BTreeSet::new(),
            total: SelectionSize::default(),
            anchor: None,
        })
    }

    pub(super) fn initial(last: Option<&Path>, mode: PickerMode) -> io::Result<Self> {
        if let Some(last) = last
            && let Ok(dir) = Self::browse(last, mode)
        {
            return Ok(dir);
        }
        let mut dir = Self::browse(&initial_directory(mode), mode)?;
        // A different starting point for browsing is not a replacement destination.
        if last.is_some() && mode.needs_destination() {
            dir.clear_destination();
        }
        Ok(dir)
    }

    pub(super) fn len(&self) -> usize {
        self.order.len()
    }

    pub(super) fn row(&self, row: usize) -> Option<&Entry> {
        self.entries.get(*self.order.get(row)?)
    }

    // Only the display order changes on sort. Check both groups without
    // reading the filesystem or scanning the listing on every keystroke.
    pub(super) fn entry_at(&self, path: &Path) -> Option<&Entry> {
        let name = path.file_name()?.to_string_lossy();
        [false, true].into_iter().find_map(|file| {
            let key = (file, FileNameKey(&name), path);
            let index = self
                .entries
                .binary_search_by(|entry| entry.sort_key().cmp(&key))
                .ok()?;
            self.entries.get(index)
        })
    }

    /// Returning to an ancestor highlights the folder we came from. Only a
    /// file explicitly entered in the address bar starts out checked.
    pub(super) fn initial_cursor(&self, previous: Option<&Self>) -> Option<usize> {
        if self.has_file_input() {
            return self.selected.first().copied();
        }
        let child = previous?
            .path
            .strip_prefix(&self.path)
            .ok()?
            .iter()
            .next()?;
        self.order.iter().position(|&i| {
            let entry = &self.entries[i];
            entry.is_dir && entry.path.file_name() == Some(child)
        })
    }

    /// Restore checks by native path and kind. In Save mode the filename field owns the target.
    pub(super) fn restore_selection(&mut self, previous: &Self, cursor: Option<usize>) {
        if self.mode == PickerMode::SaveFile {
            if previous.destination_folder().is_none() {
                self.clear_destination();
            }
            return;
        }
        if self.mode == PickerMode::Directory {
            // Losing a checked child must never expand a share to its parent.
            self.unlisted_target.clone_from(&previous.unlisted_target);
        }
        let identity = |row| previous.row(row).map(Entry::identity);
        let selected: HashSet<_> = previous
            .selected
            .iter()
            .copied()
            .filter_map(identity)
            .collect();
        let anchor = previous.anchor.and_then(identity);
        for (row, &index) in self.order.iter().enumerate() {
            let entry = &self.entries[index];
            if selected.contains(&entry.identity()) && self.selected.insert(row) {
                self.total.change(entry, true);
            }
            if Some(entry.identity()) == anchor {
                self.anchor = Some(row);
            }
        }
        if let Some(old) = previous.anchor
            && self.anchor.is_none()
        {
            self.anchor = ui::restore_selection_anchor(
                old,
                previous.selected.iter().copied(),
                cursor,
                self.selected.iter().copied(),
            );
        }
    }

    pub(super) fn sort(&mut self, sort: FileSort, cursor: Option<usize>) -> Option<usize> {
        let entry_id = |row| self.order.get(row).copied();
        let current = cursor.and_then(entry_id);
        let anchor = self.anchor.and_then(entry_id);
        let selected: HashSet<_> = self.selected_in_order().collect();
        let key = |index: usize| {
            let entry = &self.entries[index];
            FileKey {
                name: index,
                is_dir: entry.is_dir,
                size: entry.size.unwrap_or_default(),
                modified: entry.modified,
            }
        };
        self.order
            .sort_unstable_by(|&a, &b| sort.compare(key(a), key(b)));
        let row_of = |index| self.order.iter().position(|&i| i == index);
        self.anchor = anchor.and_then(row_of);
        if !selected.is_empty() {
            self.selected = self
                .order
                .iter()
                .enumerate()
                .filter_map(|(row, id)| selected.contains(id).then_some(row))
                .collect();
        }
        current.and_then(row_of)
    }

    pub(super) fn is_selected(&self, row: usize) -> bool {
        self.selected.contains(&row)
    }

    /// An import has one current file. Other modes keep explicit checks or a save name.
    pub(super) fn follow_cursor(&mut self, row: Option<usize>) {
        if self.mode != PickerMode::RdpFile {
            return;
        }
        if let Some(row) = row.filter(|&i| self.row(i).is_some_and(|entry| !entry.is_dir)) {
            self.select(row);
        } else {
            self.clear_destination();
            // A folder can be the point to return to after search, even though
            // it cannot be imported. The anchor follows sorting and refresh.
            self.anchor = row;
        }
    }

    pub(super) fn import_cursor(&self) -> Option<usize> {
        self.anchor
    }

    // Every sort keeps directories before files, so eligible rows form one range.
    pub(super) fn source_indices(&self) -> std::ops::Range<usize> {
        if !self.mode.selects_sources() {
            return 0..0;
        }
        let first = if self.mode.accepts(true) {
            0
        } else {
            self.entries.partition_point(|entry| entry.is_dir)
        };
        first..self.entries.len()
    }

    pub(super) fn set_all(&mut self, checked: bool) {
        let sources = self.source_indices();
        if sources.is_empty() {
            return;
        }
        self.anchor = None;
        if checked {
            self.check_range(sources, false);
        } else {
            self.clear_checks();
        }
    }

    pub(super) fn select(&mut self, row: usize) {
        if !self.is_selected(row) {
            self.toggle(row);
        }
    }

    pub(super) fn toggle(&mut self, row: usize) {
        let Some(&index) = self.order.get(row) else {
            return;
        };
        if !self.mode.accepts(self.entries[index].is_dir) {
            return;
        }
        self.unlisted_target = None;
        self.anchor = Some(row);
        if !self.mode.selects_sources() && !self.selected.contains(&row) {
            self.clear_checks();
        }
        let added = self.selected.insert(row);
        if !added {
            self.selected.remove(&row);
            if self.mode == PickerMode::Directory {
                self.unlisted_target = Some(UnlistedTarget::CurrentFolder);
            }
        }
        self.total.change(&self.entries[index], added);
    }

    fn clear_checks(&mut self) {
        self.selected.clear();
        self.total = SelectionSize::default();
    }

    fn selected_in_order(&self) -> impl Iterator<Item = usize> + '_ {
        self.selected.iter().map(|&row| self.order[row])
    }

    // Only navigation may resume a missing cursor. Enter must never
    // confirm another file after the focused file disappears.
    pub(super) fn navigation_cursor(&self) -> Option<usize> {
        ui::opposite_selection_edge(self.anchor?, self.selected.iter().copied())
    }

    fn check_range(&mut self, range: std::ops::Range<usize>, additive: bool) {
        ui::file_selection::select_range(&mut self.selected, range, additive, |row, added| {
            self.total.change(&self.entries[self.order[row]], added);
        });
    }

    pub(super) fn select_range(&mut self, origin: usize, index: usize, additive: bool) {
        if !self.mode.selects_sources() {
            self.select(index);
            return;
        }
        if index >= self.len() {
            return;
        }
        let anchor = *self.anchor.get_or_insert(origin);
        let first = anchor.min(index).max(self.source_indices().start);
        self.check_range(first..anchor.max(index) + 1, additive);
    }

    pub(super) fn has_file_input(&self) -> bool {
        !self.selected.is_empty()
            || matches!(self.unlisted_target, Some(UnlistedTarget::NewFile(_)))
    }

    fn unlisted_selection(&self) -> Option<&Path> {
        match &self.unlisted_target {
            Some(UnlistedTarget::CurrentFolder) if self.mode == PickerMode::Directory => {
                Some(&self.path)
            }
            Some(UnlistedTarget::NewFile(path)) => Some(path),
            _ => None,
        }
    }

    pub(super) fn single_target(&self) -> Option<&Path> {
        match self.unlisted_selection() {
            Some(path) => Some(path),
            None => Some(&self.row(*self.selected.first()?)?.path),
        }
    }

    pub(super) fn destination_folder(&self) -> Option<&Path> {
        match self.mode {
            PickerMode::Directory => self.single_target(),
            PickerMode::SaveFile if self.unlisted_target.is_some() || !self.selected.is_empty() => {
                Some(&self.path)
            }
            _ => None,
        }
    }

    pub(super) fn clear_destination(&mut self) {
        self.unlisted_target = None;
        self.clear_checks();
        self.anchor = None;
    }

    pub(super) fn save_filename(&self) -> Option<&str> {
        if self.mode != PickerMode::SaveFile {
            return None;
        }
        self.single_target()?.file_name()?.to_str()
    }

    pub(super) fn selection(&self) -> Vec<PathBuf> {
        if let Some(path) = self.unlisted_selection() {
            return vec![path.to_owned()];
        }
        self.selected_in_order()
            .map(|i| self.entries[i].path.clone())
            .collect()
    }

    pub(super) fn checked_paths_text(&self) -> Option<String> {
        if self.selected.is_empty() || self.mode == PickerMode::SaveFile {
            return None;
        }
        // Each checked path must fit on one line without changing its spelling.
        let paths = self
            .selected_in_order()
            .map(|i| {
                self.entries[i]
                    .path
                    .to_str()
                    .filter(|path| crate::app::text_input::can_edit_inline_literal(path))
            })
            .collect::<Option<Vec<_>>>()?;
        Some(paths.join("\n"))
    }

    pub(super) fn selected_count(&self) -> usize {
        self.selected.len() + usize::from(self.unlisted_selection().is_some())
    }

    pub(super) fn selected_size(&self) -> Option<u64> {
        if self.mode == PickerMode::Directory || self.unlisted_selection().is_some() {
            return None;
        }
        if self.total.unknown != 0 {
            return None;
        }
        self.total.bytes.try_into().ok()
    }
}

pub(super) fn resolve_path(current: &Path, input: &str) -> io::Result<PathBuf> {
    // Explorer's "Copy as path" encloses each path in double quotes.
    #[cfg(windows)]
    let input = {
        let path = input
            .strip_prefix('"')
            .and_then(|path| path.strip_suffix('"'))
            .unwrap_or(input);
        if path.contains('"') {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        path
    };
    if input.is_empty() || input.contains('\0') {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    if input.starts_with("file://") {
        let uri = url::Url::parse(input).map_err(|_| io::ErrorKind::InvalidInput)?;
        if uri.host().is_some() || uri.query().is_some() || uri.fragment().is_some() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        return uri
            .to_file_path()
            .ok()
            .filter(|path| {
                path.to_str()
                    .is_some_and(crate::app::text_input::can_edit_inline_literal)
            })
            .ok_or_else(|| io::ErrorKind::InvalidInput.into());
    }
    let path = Path::new(input);
    // Path::strip_prefix normalizes away the user's trailing directory marker.
    if let Some(suffix) = input.strip_prefix('~')
        && (suffix.is_empty() || suffix.starts_with(std::path::is_separator))
    {
        return dirs::home_dir()
            .map(|home| home.join(suffix.trim_start_matches(std::path::is_separator)))
            .ok_or_else(|| io::ErrorKind::NotFound.into());
    }
    #[cfg(windows)]
    if let Some(Component::Prefix(prefix)) = path.components().next()
        && !path.has_root()
    {
        if matches!(prefix.kind(), std::path::Prefix::Disk(_)) && input.len() == 2 {
            return Ok(PathBuf::from(format!(r"{input}\")));
        }
        // Drive-relative paths use another drive's process-local working directory.
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(current.join(path))
}

pub(super) fn breadcrumbs(path: &Path) -> Vec<(String, PathBuf)> {
    let home = dirs::home_dir();
    let mut crumbs = Vec::new();
    for ancestor in path.ancestors() {
        if Some(ancestor) == home.as_deref() {
            crumbs.push(("~".into(), ancestor.to_owned()));
            break;
        }
        let name = ancestor
            .file_name()
            .unwrap_or(ancestor.as_os_str())
            .to_string_lossy();
        crumbs.push((name.into_owned(), ancestor.to_owned()));
    }
    crumbs.reverse();
    crumbs
}

pub(super) fn initial_directory(mode: PickerMode) -> PathBuf {
    let downloads = mode.needs_destination().then(dirs::download_dir).flatten();
    [downloads, dirs::home_dir()]
        .into_iter()
        .flatten()
        .find(|p| p.is_dir())
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from(std::path::MAIN_SEPARATOR_STR))
}

#[cfg(test)]
#[path = "model_tests.rs"]
mod tests;
