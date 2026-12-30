//! Local and remote file lists use the same column and tie-breaking rules.
use super::{FileNameKey, SftpEntry};
use std::cmp::Ordering;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum FileColumn {
    #[default]
    Name,
    Modified,
    Size,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub struct FileSort {
    pub column: FileColumn,
    pub descending: bool,
}

pub struct FileKey<N, T> {
    pub name: N,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<T>,
}

impl FileSort {
    pub fn select(&mut self, column: FileColumn) {
        self.descending = if self.column == column {
            !self.descending
        } else {
            column != FileColumn::Name
        };
        self.column = column;
    }

    pub fn by_time(self) -> bool {
        self.column == FileColumn::Modified
    }

    pub fn compare<N: Ord, T: Ord>(self, a: FileKey<N, T>, b: FileKey<N, T>) -> Ordering {
        let order = |cmp: Ordering| if self.descending { cmp.reverse() } else { cmp };
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| match self.column {
                FileColumn::Name => order(a.name.cmp(&b.name)),
                FileColumn::Size if !a.is_dir => order(a.size.cmp(&b.size)),
                FileColumn::Size => Ordering::Equal,
                FileColumn::Modified => match (a.modified, b.modified) {
                    (Some(a), Some(b)) => order(a.cmp(&b)),
                    (a, b) => b.is_some().cmp(&a.is_some()),
                },
            })
            .then_with(|| a.name.cmp(&b.name))
    }

    pub fn sort_entries(self, entries: &mut [SftpEntry]) {
        fn key(file: &SftpEntry) -> FileKey<FileNameKey<'_>, u64> {
            FileKey {
                name: FileNameKey(&file.name),
                is_dir: file.is_dir,
                size: file.size,
                modified: file.modified,
            }
        }
        entries.sort_unstable_by(|a, b| self.compare(key(a), key(b)));
    }
}
