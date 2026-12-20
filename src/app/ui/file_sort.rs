use super::{Icon, colors, icon};
use gpui::{Div, Stateful, div, prelude::*, px, rgb};
use rustterm::i18n::{messages as key, tr};
use std::cmp::Ordering;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum Column {
    #[default]
    Name,
    Modified,
    Size,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub struct FileSort {
    column: Column,
    descending: bool,
}

pub struct FileKey<N, T> {
    pub name: N,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<T>,
}

impl FileSort {
    pub fn select(&mut self, column: Column) {
        self.descending = if self.column == column {
            !self.descending
        } else {
            column != Column::Name
        };
        self.column = column;
    }

    pub fn by_time(self) -> bool {
        self.column == Column::Modified
    }

    pub fn compare<N: Ord, T: Ord>(self, a: FileKey<N, T>, b: FileKey<N, T>) -> Ordering {
        let order = |cmp: Ordering| if self.descending { cmp.reverse() } else { cmp };
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| match self.column {
                Column::Name => order(a.name.cmp(&b.name)),
                Column::Size if !a.is_dir => order(a.size.cmp(&b.size)),
                Column::Size => Ordering::Equal,
                Column::Modified => match (a.modified, b.modified) {
                    (Some(a), Some(b)) => order(a.cmp(&b)),
                    (a, b) => b.is_some().cmp(&a.is_some()),
                },
            })
            .then_with(|| a.name.cmp(&b.name))
    }

    pub fn header(self, column: Column) -> Stateful<Div> {
        let (id, label) = match column {
            Column::Name => ("sort-name", key::COMMON_NAME),
            Column::Modified => ("sort-modified", key::SFTP_MODIFIED),
            Column::Size => ("sort-size", key::COMMON_SIZE),
        };
        div()
            .id(id)
            .debug_selector(move || id.into())
            .flex()
            .h(px(24.))
            .min_w_0()
            .items_center()
            .gap_1()
            .when(column == Column::Size, |d| d.justify_end())
            .cursor_pointer()
            .hover(|s| s.text_color(rgb(colors().text)))
            .child(div().min_w_0().truncate().child(tr(label)))
            .when(self.column == column, |d| {
                let (arrow, selector) = if self.descending {
                    (Icon::ChevronDown, "sort-descending")
                } else {
                    (Icon::ChevronUp, "sort-ascending")
                };
                d.text_color(rgb(colors().text)).child(
                    div()
                        .flex_none()
                        .debug_selector(move || selector.into())
                        .child(icon(arrow).size(px(10.))),
                )
            })
    }
}

pub fn modified_time(seconds: Option<u64>, compact: bool) -> String {
    use chrono::Datelike;
    seconds
        .and_then(|s| i64::try_from(s).ok())
        .and_then(|s| chrono::DateTime::from_timestamp(s, 0))
        .map(|ts| {
            let ts = ts.with_timezone(&chrono::Local);
            let format = if !compact {
                "%Y-%m-%d %H:%M"
            } else if ts.year() == chrono::Local::now().year() {
                "%m-%d %H:%M"
            } else {
                "%Y-%m-%d"
            };
            ts.format(format).to_string()
        })
        .unwrap_or_else(|| "—".into())
}
