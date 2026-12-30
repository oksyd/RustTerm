use super::{Icon, colors, icon};
use gpui::{Div, Stateful, div, prelude::*, px, rgb};
use rustterm::i18n::{messages as key, tr};
pub use rustterm::session::{FileColumn as Column, FileKey, FileSort};

pub fn header(sort: FileSort, column: Column) -> Stateful<Div> {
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
        .when(sort.column == column, |d| {
            let (arrow, selector) = if sort.descending {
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
