//! Per-dialog navigation remembers where the user was looking, never a
//! listing or checked files that they might upload by accident.
use super::{Directory, FileSort, ListingState, Picker, PickerMode};
use crate::app::ui::RowViewport;
use gpui::{Context, NavigationDirection, Window};
use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

pub(super) enum Visit {
    Browse,
    Refresh,
    Input {
        text: String,
        next: super::Control,
        refresh: bool,
    },
    History(NavigationDirection),
}

#[derive(Default)]
pub(super) struct FolderHistory {
    back: Vec<Arc<FolderPosition>>,
    forward: Vec<Arc<FolderPosition>>,
}

pub(super) struct FolderPosition {
    path: PathBuf,
    cursor: Option<(OsString, bool)>,
    visible: Vec<(OsString, bool)>,
    viewport: RowViewport,
    sort: FileSort,
}

impl FolderPosition {
    fn capture(
        dir: &Directory,
        cursor: Option<usize>,
        viewport: RowViewport,
        sort: FileSort,
    ) -> Self {
        let key = |row| {
            let entry = dir.row(row)?;
            Some((entry.path.file_name()?.to_owned(), entry.is_dir))
        };
        Self {
            path: dir.path.clone(),
            cursor: cursor.and_then(key),
            visible: viewport.anchor_rows(dir.len()).filter_map(key).collect(),
            viewport,
            sort,
        }
    }

    pub(super) fn restore(
        &self,
        dir: &Directory,
        sort: FileSort,
    ) -> Option<(Option<usize>, Option<f32>)> {
        if self.path != dir.path {
            return None;
        }
        let find = |(name, is_dir): &(OsString, bool)| {
            (0..dir.len()).find(|&row| {
                dir.row(row).is_some_and(|entry| {
                    entry.is_dir == *is_dir && entry.path.file_name() == Some(name.as_os_str())
                })
            })
        };
        let cursor = self.cursor.as_ref().and_then(find);
        // A different sort keeps the focused file, but invalidates the old viewport.
        let offset = (self.sort == sort).then(|| {
            self.viewport
                .restore(dir.len(), self.visible.iter().map(find))
        });
        Some((cursor, offset))
    }
}

impl Directory {
    pub(super) fn refresh_position(
        &mut self,
        previous: &Self,
        cursor: Option<usize>,
        viewport: RowViewport,
        sort: FileSort,
    ) -> Option<(Option<usize>, Option<f32>)> {
        // A file typed in the address bar takes precedence over the previous listing.
        if self.has_file_input() || self.path != previous.path {
            return None;
        }
        let position =
            FolderPosition::capture(previous, cursor, viewport, sort).restore(self, sort)?;
        self.restore_selection(previous, position.0);
        Some(position)
    }
}

impl FolderHistory {
    fn stack(&self, direction: NavigationDirection) -> &[Arc<FolderPosition>] {
        match direction {
            NavigationDirection::Back => &self.back,
            NavigationDirection::Forward => &self.forward,
        }
    }

    pub(super) fn candidates(&self, visit: &Visit) -> Vec<Arc<FolderPosition>> {
        match visit {
            Visit::History(direction) => self.stack(*direction).to_vec(),
            _ => Vec::new(),
        }
    }

    pub(super) fn failed(&mut self, visit: &Visit, error: &io::Error) {
        // revisit returns NotFound only after exhausting the whole direction.
        // Keep the history available for retry on other errors.
        if let Visit::History(direction) = visit
            && error.kind() == io::ErrorKind::NotFound
        {
            match direction {
                NavigationDirection::Back => self.back.clear(),
                NavigationDirection::Forward => self.forward.clear(),
            }
        }
    }

    pub(super) fn arrived(
        &mut self,
        previous: &Directory,
        cursor: Option<usize>,
        viewport: RowViewport,
        sort: FileSort,
        current: &Path,
        visit: &Visit,
    ) {
        if previous.path == current {
            return;
        }
        let push = if let Visit::History(direction) = visit {
            let (from, to) = match direction {
                NavigationDirection::Back => (&mut self.back, &mut self.forward),
                NavigationDirection::Forward => (&mut self.forward, &mut self.back),
            };
            // Only commit history once this request has won the listing race.
            if let Some(index) = from.iter().rposition(|entry| entry.path == current) {
                from.truncate(index);
            }
            to
        } else {
            self.forward.clear();
            &mut self.back
        };
        if push.len() == 32 {
            push.remove(0);
        }
        push.push(Arc::new(FolderPosition::capture(
            previous, cursor, viewport, sort,
        )));
    }
}

fn revisit(entries: &[Arc<FolderPosition>], mode: PickerMode) -> io::Result<Directory> {
    for entry in entries.iter().rev() {
        match Directory::reopen(&entry.path, mode) {
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            result => return result,
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

impl Picker {
    pub(super) fn can_travel(&self, direction: NavigationDirection, cx: &gpui::App) -> bool {
        !self.editing_path()
            && self.menu.is_none()
            && self.listing_state == ListingState::Idle
            && !self.history.stack(direction).is_empty()
            && !self.has_pending_input(cx)
    }

    pub(super) fn travel(
        &mut self,
        direction: NavigationDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_travel(direction, cx) {
            return;
        }
        // A deleted detour can lead straight back to the current folder.
        let Some(current) = &self.directory else {
            return;
        };
        let entries: Vec<_> = self
            .history
            .stack(direction)
            .iter()
            .filter(|entry| entry.path != current.path)
            .cloned()
            .collect();
        let mode = self.purpose.mode();
        self.focus_for_navigation(window, cx);
        self.load(
            async move { revisit(&entries, mode) },
            Visit::History(direction),
            window,
            cx,
        );
    }
}
