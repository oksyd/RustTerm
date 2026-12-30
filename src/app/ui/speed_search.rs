use super::{self as ui, Icon};
use crate::app::text_input::{InputEvent, TextInput};
use gpui::{
    AnyElement, App, AppContext, Context, Entity, Subscription, Window, div, prelude::*, px, rgb,
};
use rustterm::i18n::{messages as i18n_key, tr};
use std::ops::Range;

pub(crate) fn input(cx: &mut App) -> Entity<TextInput> {
    search_input(cx, None)
}

/// Flattening pasted lines into spaces can silently select a different file.
pub(crate) fn file_input(cx: &mut App, invalid_name: &'static str) -> Entity<TextInput> {
    search_input(cx, Some(invalid_name))
}

fn search_input(cx: &mut App, invalid_name: Option<&'static str>) -> Entity<TextInput> {
    cx.new(move |cx| {
        let mut input = TextInput::new("", false, cx);
        input.set_borderless(true, cx);
        input.set_compact(true, cx);
        if invalid_name.is_some() {
            input.set_literal(false, cx);
        }
        cx.subscribe_self(move |field, event, cx| {
            if let InputEvent::Rejected(reason) = event {
                let message = match (invalid_name, *reason) {
                    (_, i18n_key::REDIS_TEXT_IS_LIMITED_TO_64_KIB) | (None, _) => *reason,
                    (Some(message), _) => message,
                };
                field.show_rejection(message, cx);
            }
        })
        .detach();
        input
    })
}

pub(crate) fn on_leave<T: 'static>(
    query: &Entity<TextInput>,
    window: &mut Window,
    cx: &mut Context<T>,
    leave: fn(&mut T, &mut Context<T>),
) -> Subscription {
    let focus = query.read(cx).focus_handle();
    cx.on_blur(&focus.clone(), window, move |this, window, cx| {
        // Window deactivation also emits blur without moving focus off the list.
        if !focus.is_focused(window) {
            leave(this, cx);
        }
    })
}

pub(crate) fn active(query: &Entity<TextInput>, window: &Window, cx: &App) -> bool {
    let input = query.read(cx);
    input.focus_handle().is_focused(window)
        && (!input.value().is_empty() || input.is_composing() || input.edit_rejected())
}

/// Escape dismisses just the rejected edit when a valid query remains.
/// Navigation clears the error and continues on the list in the same stroke.
pub(crate) fn handle_rejected_key(
    query: &Entity<TextInput>,
    event: &gpui::KeyDownEvent,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    if !query.read(cx).edit_rejected() {
        return false;
    }
    let key = event.keystroke.key.as_str();
    let empty = query.read(cx).value().is_empty();
    let dismiss = key == "escape" && !empty;
    let blocked = if !event.keystroke.modifiers.modified() && (dismiss || navigation_key(key)) {
        if !event.is_held {
            query.update(cx, |field, cx| field.clear_validation_error(cx));
        }
        dismiss || event.is_held
    } else {
        matches!(key, "enter" | "return" | "menu" | "f10") || (key == "space" && empty)
    };
    if blocked {
        window.prevent_default();
        cx.stop_propagation();
    }
    blocked
}

pub(crate) fn field(
    rendering: ui::RenderPolicy,
    query: &Entity<TextInput>,
    active: bool,
    position: usize,
    count: usize,
    top: f32,
) -> AnyElement {
    // Keep the input handler mounted to accept the first IME composition.
    // The field floats over the heading without moving rows.
    div()
        .absolute()
        .top(px(top))
        .left_2()
        .flex()
        .items_center()
        .when(active, |d| {
            d.right_2()
                .min_h(px(32.))
                .rounded(px(4.))
                .border_1()
                .border_color(rgb(if count == 0 {
                    ui::colors().danger
                } else {
                    ui::colors().accent
                }))
                .bg(rgb(ui::colors().input))
                .when(rendering.shadows(), |field| field.shadow_md())
                .occlude()
        })
        .when(!active, |d| {
            d.w(px(40.)).h(px(1.)).opacity(0.).overflow_hidden()
        })
        .when(active, |d| {
            d.child(div().pl_2().child(ui::icon(Icon::Search).size(px(12.))))
        })
        .child(div().flex_1().min_w_0().child(query.clone()))
        .when(active, |d| {
            d.child(
                div()
                    .id("speed-search-count")
                    .pr_2()
                    .text_size(px(11.))
                    .text_color(rgb(if count == 0 {
                        ui::colors().danger
                    } else {
                        ui::colors().muted
                    }))
                    .tooltip(|_, cx| {
                        cx.new(|_| ui::Tooltip(tr(i18n_key::WORKSPACE_SPEED_SEARCH).to_owned()))
                            .into()
                    })
                    .child(format!("{position}/{count}")),
            )
        })
        .into_any_element()
}

pub(crate) fn highlighted(name: String, query: &str) -> gpui::StyledText {
    let ranges = match_ranges(&name, query);
    highlighted_ranges(name, ranges)
}

pub(crate) fn highlighted_ranges(
    name: String,
    ranges: impl IntoIterator<Item = Range<usize>>,
) -> gpui::StyledText {
    gpui::StyledText::new(name).with_highlights(ranges.into_iter().map(|range| {
        (
            range,
            gpui::HighlightStyle {
                color: Some(gpui::rgb(ui::colors().accent).into()),
                background_color: Some(gpui::rgba((ui::colors().accent << 8) | 0x30).into()),
                font_weight: Some(gpui::FontWeight::SEMIBOLD),
                ..Default::default()
            },
        )
    }))
}

pub(crate) fn folded(text: &str) -> String {
    folded_chars(text).collect()
}

fn folded_chars(text: &str) -> impl Iterator<Item = char> {
    text.chars().flat_map(char::to_lowercase)
}

#[cfg(test)]
thread_local! {
    pub(crate) static SEARCH_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Row numbers are valid only for one directory in one sort order.
#[derive(Default)]
pub(crate) struct FileMatches {
    needle: String,
    rows: Vec<usize>,
}

impl FileMatches {
    pub(crate) fn rows(&self) -> &[usize] {
        &self.rows
    }

    pub(crate) fn clear(&mut self) {
        self.needle.clear();
        self.rows.clear();
    }

    pub(crate) fn update<'a>(
        &mut self,
        query: &str,
        len: usize,
        name: impl Fn(usize) -> Option<&'a str>,
    ) {
        let needle = folded(query);
        let matches = |&index: &usize| {
            #[cfg(test)]
            SEARCH_VISITS.update(|count| count + 1);
            name(index).is_some_and(|name| folded(&ui::escaped_name(name)).contains(&needle))
        };
        if !self.needle.is_empty() && needle.contains(&self.needle) {
            self.rows.retain(matches);
        } else {
            self.rows.clear();
            if !needle.is_empty() {
                self.rows.extend((0..len).filter(matches));
            }
        }
        self.needle = needle;
    }
}

pub(crate) fn matching_names<S: AsRef<str>>(
    names: impl Iterator<Item = S>,
    query: &str,
) -> Vec<usize> {
    let query = folded(query);
    names
        .enumerate()
        .filter_map(|(i, name)| {
            (query.is_empty() || folded(name.as_ref()).contains(&query)).then_some(i)
        })
        .collect()
}

// Map lowercase matches back to the original UTF-8 text. A lowercase mapping
// can expand a character (for example, İ), so byte offsets cannot be reused.
pub(crate) fn match_ranges(name: &str, query: &str) -> Vec<Range<usize>> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut folded = String::new();
    let mut original = Vec::new();
    for (start, ch) in name.char_indices() {
        for lower in ch.to_lowercase() {
            folded.push(lower);
            original.extend(std::iter::repeat_n(
                start..start + ch.len_utf8(),
                lower.len_utf8(),
            ));
        }
    }
    let query = self::folded(query);
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for (start, _) in folded.match_indices(&query) {
        let range = original[start].start..original[start + query.len() - 1].end;
        if let Some(previous) = ranges.last_mut()
            && range.start <= previous.end
        {
            previous.end = previous.end.max(range.end);
        } else {
            ranges.push(range);
        }
    }
    ranges
}

/// Prefer a whole name on a fresh edit. Keep rows in display order for arrow
/// keys and break ties from the current row, wrapping once.
pub(crate) fn preferred_match<'a>(
    matches: &[usize],
    cursor: Option<usize>,
    query: &str,
    name: impl Fn(usize) -> Option<&'a str>,
) -> Option<usize> {
    let start = matches.partition_point(|&index| index < cursor.unwrap_or(0));
    let (before, after) = matches.split_at(start);
    let nearest = after.first().or(before.first()).copied();
    if matches.len() < 2 || query.is_empty() {
        return nearest;
    }
    let mut whole = None;
    for &index in after.iter().chain(before) {
        let Some(candidate) = name(index) else {
            continue;
        };
        if candidate == query {
            return Some(index);
        }
        if whole.is_none() && folded_chars(candidate).eq(folded_chars(query)) {
            whole = Some(index);
        }
    }
    whole.or(nearest)
}

pub(crate) fn navigation_key(key: &str) -> bool {
    matches!(
        key,
        "up" | "down" | "pageup" | "page-up" | "pagedown" | "page-down"
    )
}

/// Arrow keys wrap. Pages count all visible rows and advance by at least
/// one match across a gap, stopping at the first or last match.
pub(crate) fn destination(
    key: &str,
    matches: &[usize],
    current: Option<usize>,
    page: usize,
) -> Option<usize> {
    let last = matches.len().checked_sub(1)?;
    let Some(index) = current.and_then(|row| matches.binary_search(&row).ok()) else {
        return Some(matches[if key == "up" { last } else { 0 }]);
    };
    let row = matches[index];
    let next = match key {
        "up" => index.checked_sub(1).unwrap_or(last),
        "down" => (index + 1) % matches.len(),
        "pageup" | "page-up" => matches
            .partition_point(|&i| i < row.saturating_sub(page))
            .min(index.saturating_sub(1)),
        "pagedown" | "page-down" => matches
            .partition_point(|&i| i <= row.saturating_add(page))
            .saturating_sub(1)
            .max(index + 1)
            .min(last),
        _ => return None,
    };
    Some(matches[next])
}

#[cfg(test)]
mod tests {
    use super::destination;

    #[test]
    fn navigation_wraps_only_through_matches_and_handles_no_match() {
        let matches = [1, 4, 7];
        assert_eq!(destination("down", &matches, Some(1), 4), Some(4));
        assert_eq!(destination("down", &matches, Some(7), 4), Some(1));
        assert_eq!(destination("up", &matches, Some(1), 4), Some(7));
        assert_eq!(destination("down", &matches, None, 4), Some(1));
        assert_eq!(destination("up", &matches, None, 4), Some(7));
        assert_eq!(destination("down", &[4], Some(4), 4), Some(4));
        assert_eq!(destination("down", &[], Some(4), 4), None);
    }
}
