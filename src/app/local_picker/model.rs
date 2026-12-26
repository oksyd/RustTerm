use crate::app::ui::file_sort::{FileKey, FileSort};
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
    fn identity(&self) -> (&OsStr, bool) {
        (self.path.as_os_str(), self.is_dir)
    }
}

#[derive(Clone, Debug)]
pub(super) struct Directory {
    pub path: PathBuf,
    entries: Vec<Entry>,
    // Only the display order changes. Selection and the Shift anchor use stable entry indices.
    order: Vec<usize>,
    mode: PickerMode,
    selected: BTreeSet<usize>,
    anchor: Option<usize>,
    // A new filename or the current folder can be chosen without checking a row.
    // No checked row and no such target means the user must choose again.
    unlisted_target: Option<PathBuf>,
}

impl Directory {
    /// Blocking filesystem work. Typing a file path selects it in its parent.
    pub(super) fn open(path: &Path, mode: PickerMode) -> io::Result<Self> {
        let requires_directory = path.to_string_lossy().ends_with(std::path::is_separator);
        let path = std::path::absolute(path)?;
        if requires_directory {
            return Self::browse(&path, mode);
        }
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() => return Self::browse(&path, mode),
            Ok(metadata) if metadata.is_file() && mode.accepts(false) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound && mode == PickerMode::SaveFile => {}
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
            listing.toggle(index);
        } else if mode == PickerMode::SaveFile {
            listing.unlisted_target = Some(listing.path.join(name));
        } else {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(listing)
    }

    /// Navigation and history restoration must never reinterpret a missing folder as a file.
    pub(super) fn browse(directory: &Path, mode: PickerMode) -> io::Result<Self> {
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
                && !child
                    .path()
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("rdp"))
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
        entries.sort_by_cached_key(|entry| (!entry.is_dir, entry.name.to_lowercase()));
        Ok(Self {
            unlisted_target: (mode == PickerMode::Directory).then(|| directory.clone()),
            path: directory,
            order: (0..entries.len()).collect(),
            entries,
            mode,
            selected: BTreeSet::new(),
            anchor: None,
        })
    }

    pub(super) fn initial(last: Option<&Path>, mode: PickerMode) -> io::Result<Self> {
        if let Some(last) = last
            && let Ok(dir) = Self::browse(last, mode)
        {
            return Ok(dir);
        }
        Self::browse(&initial_directory(mode), mode)
    }

    pub(super) fn len(&self) -> usize {
        self.order.len()
    }

    pub(super) fn row(&self, row: usize) -> Option<&Entry> {
        self.entries.get(*self.order.get(row)?)
    }

    /// Returning to an ancestor highlights the folder we came from. Only a
    /// file explicitly entered in the address bar starts out checked.
    pub(super) fn initial_cursor(&self, previous: Option<&Self>) -> Option<usize> {
        if self.has_file_input() {
            return (0..self.len()).find(|&row| self.is_selected(row));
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

    /// A typed file path deliberately replaces the selection. Reopening a
    /// directory keeps entries by native path and kind, never by row number.
    pub(super) fn restore(
        &mut self,
        previous: &Self,
        cursor: Option<usize>,
        top: usize,
    ) -> Option<(Option<usize>, usize)> {
        if self.path != previous.path || self.has_file_input() {
            return None;
        }
        if self.mode == PickerMode::Directory {
            // Losing a checked child must never expand a share to its parent.
            self.unlisted_target.clone_from(&previous.unlisted_target);
        }
        let identity = |i: usize| previous.entries.get(i).map(Entry::identity);
        let selected: HashSet<_> = previous
            .selected
            .iter()
            .copied()
            .filter_map(identity)
            .collect();
        let anchor = previous.anchor.and_then(identity);
        let current = cursor.and_then(|i| previous.row(i)).map(Entry::identity);
        let first = previous.row(top).map(Entry::identity);
        let mut cursor = None;
        let mut top = top.min(self.len().saturating_sub(1));
        for (row, &index) in self.order.iter().enumerate() {
            let key = self.entries[index].identity();
            if selected.contains(&key) {
                self.selected.insert(index);
            }
            if Some(key) == anchor {
                self.anchor = Some(index);
            }
            if Some(key) == current {
                cursor = Some(row);
            }
            if Some(key) == first {
                top = row;
            }
        }
        Some((cursor, top))
    }

    pub(super) fn sort(&mut self, sort: FileSort, cursor: Option<usize>) -> Option<usize> {
        let current = cursor.and_then(|row| self.order.get(row).copied());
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
        current.and_then(|index| self.order.iter().position(|&i| i == index))
    }

    pub(super) fn is_selected(&self, row: usize) -> bool {
        self.order
            .get(row)
            .is_some_and(|i| self.selected.contains(i))
    }

    // Entries stay in directory-first order even when the visible rows are sorted.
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
        self.selected.clear();
        if checked {
            self.selected.extend(sources);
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
        self.anchor = Some(index);
        if !self.selected.remove(&index) {
            if !self.mode.selects_sources() {
                self.selected.clear();
            }
            self.selected.insert(index);
        } else if self.mode == PickerMode::Directory {
            self.unlisted_target = Some(self.path.clone());
        }
    }

    pub(super) fn select_range(&mut self, index: usize, additive: bool, cursor: Option<usize>) {
        if !self
            .row(index)
            .is_some_and(|entry| self.mode.accepts(entry.is_dir))
        {
            return;
        }
        if self.mode == PickerMode::RdpFile {
            self.selected.clear();
            self.toggle(index);
            return;
        }
        let anchor = self
            .anchor
            .and_then(|id| self.order.iter().position(|&i| i == id))
            .or_else(|| cursor.filter(|&row| row < self.len()))
            .unwrap_or(index);
        self.anchor = Some(self.order[anchor]);
        if !additive {
            self.selected.clear();
        }
        self.selected.extend(
            self.order[anchor.min(index)..=anchor.max(index)]
                .iter()
                .copied()
                .filter(|&i| self.mode.accepts(self.entries[i].is_dir)),
        );
    }

    fn has_file_input(&self) -> bool {
        !self.selected.is_empty()
            || (self.mode == PickerMode::SaveFile && self.unlisted_target.is_some())
    }

    pub(super) fn single_target(&self) -> Option<&Path> {
        match &self.unlisted_target {
            Some(path) => Some(path),
            None => Some(&self.entries.get(*self.selected.first()?)?.path),
        }
    }

    pub(super) fn save_filename(&self) -> Option<&str> {
        if self.mode != PickerMode::SaveFile {
            return None;
        }
        self.single_target()?.file_name()?.to_str()
    }

    pub(super) fn selection(&self) -> Vec<PathBuf> {
        if let Some(path) = &self.unlisted_target {
            return vec![path.clone()];
        }
        self.order
            .iter()
            .filter(|i| self.selected.contains(*i))
            .map(|&i| self.entries[i].path.clone())
            .collect()
    }

    pub(super) fn selected_count(&self) -> usize {
        self.selected.len() + usize::from(self.unlisted_target.is_some())
    }

    pub(super) fn selected_size(&self) -> Option<u64> {
        if self.mode == PickerMode::Directory || self.unlisted_target.is_some() {
            return None;
        }
        self.selected.iter().try_fold(0u64, |total, &i| {
            total.checked_add(self.entries.get(i)?.size?)
        })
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
    let path = Path::new(input);
    if let Ok(suffix) = path.strip_prefix("~") {
        return dirs::home_dir()
            .map(|home| home.join(suffix))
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
    let downloads = matches!(mode, PickerMode::Directory | PickerMode::SaveFile)
        .then(dirs::download_dir)
        .flatten();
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
