//! The formatter has already validated the payload and retained its tokens.
//! Index visible rows once. Folding never affects the data used for editing or copying.
use super::ui::{self, Icon, icon, icon_button};
use gpui::{
    AnyElement, HighlightStyle, SharedString, StyledText, div, prelude::*, px, rgb, uniform_list,
};
use gpui::{Context, ScrollStrategy, UniformListScrollHandle};
use rustterm::i18n::messages as msg;
use std::ops::Range;

pub(super) fn line_width(line: &str) -> usize {
    line.chars()
        .map(|ch| match ch {
            '\t' => 4,
            ch if ch.is_ascii() => 1,
            _ => 2,
        })
        .sum()
}

/// Validate without materializing numbers, then add only insignificant whitespace.
/// This preserves numeric precision, duplicate object keys and string escapes.
/// Both limits bound formatting work for remote, potentially hostile values.
pub(super) fn pretty_json(text: &str, max_output: usize, max_lines: usize) -> Option<String> {
    serde_json::from_str::<serde::de::IgnoredAny>(text).ok()?;
    let mut output = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut previous = '\0';
    let mut lines = 1;
    while let Some(ch) = chars.next() {
        if in_string {
            output.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
        } else {
            match ch {
                '"' => {
                    output.push(ch);
                    in_string = true;
                }
                '{' | '[' => {
                    output.push(ch);
                    depth += 1;
                    while chars.peek().is_some_and(|c| c.is_ascii_whitespace()) {
                        chars.next();
                    }
                    if !chars.peek().is_some_and(|c| matches!(c, '}' | ']')) {
                        output.push('\n');
                        output.push_str(&"  ".repeat(depth));
                        lines += 1;
                    }
                }
                '}' | ']' => {
                    depth = depth.saturating_sub(1);
                    if !matches!(previous, '{' | '[') {
                        output.push('\n');
                        output.push_str(&"  ".repeat(depth));
                        lines += 1;
                    }
                    output.push(ch);
                }
                ',' => {
                    output.push_str(",\n");
                    output.push_str(&"  ".repeat(depth));
                    lines += 1;
                }
                ':' => output.push_str(": "),
                ch if ch.is_ascii_whitespace() => continue,
                _ => output.push(ch),
            }
        }
        previous = ch;
        if output.len() > max_output || lines > max_lines {
            return None;
        }
    }
    Some(output)
}

#[derive(Clone, Copy)]
struct Branch {
    end: usize,
    closing: &'static str,
    collapsed: bool,
}

#[derive(Clone)]
struct Line {
    text: SharedString,
    width: usize,
    key: Range<usize>,
    value: Range<usize>,
    token: Option<u8>,
    continuation: bool,
    branch: Option<Branch>,
}

const MAX_ROW_BYTES: usize = 4096;

// Split only at UTF-8 boundaries. The row budget must match the displayed
// chunks even for documents whose line index has not been built yet.
fn row_chunks(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut next = Some(0);
    std::iter::from_fn(move || {
        let start = next?;
        let end = text.floor_char_boundary(start + MAX_ROW_BYTES);
        next = (end < text.len()).then_some(end);
        Some(start..end)
    })
}

impl Line {
    fn new(text: &str) -> Self {
        let member = text.trim_start();
        let start = text.len() - member.len();
        let key_end = property_end(member).map(|index| start + index);
        let value_start = key_end.map_or(start, |end| end + 2);
        let value_end = text.strip_suffix(',').unwrap_or(text).len();
        Self {
            text: text.to_owned().into(),
            width: line_width(text),
            key: start..key_end.unwrap_or(start),
            value: value_start..value_end,
            continuation: false,
            token: text.as_bytes().get(value_start).copied(),
            branch: None,
        }
    }

    fn push_wrapped(self, lines: &mut Vec<Self>, limit: usize) -> Option<()> {
        // Limit text shaping per row. Token spans and structural delimiters belong
        // to logical lines, even when a chunk ends with a brace inside a string.
        if self.text.len() <= MAX_ROW_BYTES {
            lines.push(self);
            return Some(());
        }
        for Range { start, end } in row_chunks(&self.text) {
            if lines.len() >= limit {
                return None;
            }
            let offset = |pos: usize| pos.clamp(start, end) - start;
            let text = &self.text[start..end];
            lines.push(Self {
                text: text.to_owned().into(),
                key: offset(self.key.start)..offset(self.key.end),
                value: offset(self.value.start)..offset(self.value.end),
                token: self.token,
                continuation: start > 0,
                width: line_width(text),
                branch: None,
            });
        }
        Some(())
    }

    fn starts_value(&self) -> bool {
        !self.continuation && !matches!(self.token, None | Some(b']' | b'}'))
    }

    fn highlights(&self) -> impl Iterator<Item = (Range<usize>, HighlightStyle)> {
        let palette = ui::colors();
        let key = (!self.key.is_empty()).then(|| (self.key.clone(), palette.blue));
        let value = match self.token {
            Some(b'"') => Some(palette.success),
            Some(b'-' | b'0'..=b'9') => Some(palette.accent),
            Some(b't' | b'f') => Some(palette.pink),
            Some(b'n') => Some(palette.muted),
            _ => None,
        };
        key.into_iter()
            .chain(
                value
                    .filter(|_| !self.value.is_empty())
                    .map(|color| (self.value.clone(), color)),
            )
            .map(|(range, color)| {
                (
                    range,
                    HighlightStyle {
                        color: Some(rgb(color).into()),
                        ..Default::default()
                    },
                )
            })
    }
}

/// Each formatted line contains at most one key and one scalar. A colon inside
/// an escaped string or an array member is never a property separator.
fn property_end(text: &str) -> Option<usize> {
    let mut escaped = false;
    for (index, byte) in text.strip_prefix('"')?.bytes().enumerate() {
        if escaped {
            escaped = false;
        } else if byte == b'\\' {
            escaped = true;
        } else if byte == b'"' {
            let end = index + 2;
            return text[end..].starts_with(": ").then_some(end);
        }
    }
    None
}

#[derive(Clone)]
pub(super) struct Document {
    lines: Vec<Line>,
    visible: Vec<usize>,
    widest: usize,
    copied: Option<usize>,
}

impl Document {
    pub(super) fn fits(formatted: &str, limit: usize) -> bool {
        formatted.lines().flat_map(row_chunks).nth(limit).is_none()
    }

    pub(super) fn for_value(text: &str) -> Option<Self> {
        if text.len() > 64 * 1024 {
            return None;
        }
        let formatted = pretty_json(text, 256 * 1024, 4096)?;
        Self::new(&formatted, 4096)
    }

    pub(super) fn new(formatted: &str, limit: usize) -> Option<Self> {
        let mut stack = Vec::new();
        let mut lines: Vec<Line> = Vec::new();
        for text in formatted.lines() {
            if lines.len() >= limit {
                return None;
            }
            if text.ends_with(['{', '[']) {
                stack.push(lines.len());
            } else if let Some(closing) = match text.trim_start() {
                "]" => Some(" … ]"),
                "]," => Some(" … ],"),
                "}" => Some(" … }"),
                "}," => Some(" … },"),
                _ => None,
            } && let Some(start) = stack.pop()
            {
                lines[start].branch = Some(Branch {
                    end: lines.len(),
                    closing,
                    collapsed: false,
                });
            }
            Line::new(text).push_wrapped(&mut lines, limit)?;
        }
        let mut document = Self {
            visible: Vec::with_capacity(lines.len()),
            lines,
            widest: 0,
            copied: None,
        };
        document.index_lines();
        Some(document)
    }

    fn index_lines(&mut self) {
        self.visible.clear();
        let mut longest = 0;
        self.widest = 0;
        let mut index = 0;
        while let Some(line) = self.lines.get(index) {
            let folded = line.branch.filter(|branch| branch.collapsed);
            let width = line.width + folded.map_or(0, |branch| line_width(branch.closing));
            if width > longest {
                self.widest = self.visible.len();
                longest = width;
            }
            self.visible.push(index);
            index = folded.map_or(index, |branch| branch.end) + 1;
        }
    }

    /// Copy from source lines, including hidden children and wrapped tokens.
    /// Do not deserialize: numbers, escapes and duplicate keys must survive.
    fn value_json(&self, source: usize) -> Option<String> {
        let first = self.lines.get(source).filter(|line| line.starts_value())?;
        let mut value = first.text[first.value.clone()].to_owned();
        let rest = &self.lines[source + 1..];
        for line in rest.iter().take_while(|line| line.continuation) {
            value.push_str(&line.text[line.value.clone()]);
        }
        if let Some(branch) = first.branch {
            let indent = first.text.len() - first.text.trim_start().len();
            // Skip the rest of the opening line, already copied above.
            for line in self.lines[source + 1..=branch.end]
                .iter()
                .skip_while(|line| line.continuation)
            {
                if line.continuation {
                    value.push_str(&line.text);
                } else {
                    value.push('\n');
                    value.push_str(line.text.get(indent..)?);
                }
            }
            if value.ends_with(',') {
                value.pop();
            }
        }
        Some(value)
    }

    fn folded(&self) -> bool {
        self.visible.len() != self.lines.len()
    }

    fn toggle(&mut self, index: usize) {
        if let Some(branch) = self
            .lines
            .get_mut(index)
            .and_then(|line| line.branch.as_mut())
        {
            branch.collapsed = !branch.collapsed;
            self.index_lines();
        }
    }

    fn toggle_all(&mut self) {
        // A collapsed document still shows the properties at the first level.
        let nested = self.lines.iter().skip(1).any(|line| line.branch.is_some());
        let collapse = !self.folded();
        for (index, line) in self.lines.iter_mut().enumerate() {
            if let Some(branch) = &mut line.branch {
                branch.collapsed = collapse && (index != 0 || !nested);
            }
        }
        self.index_lines();
    }
}

pub(super) fn mode_switch<T: 'static>(
    [formatted, raw]: [&'static str; 2],
    active: bool,
    cx: &Context<T>,
    select: impl Fn(&mut T, bool) + Copy + 'static,
) -> gpui::Div {
    let choices = [
        (formatted, msg::COMMON_JSON, true),
        (raw, msg::COMMON_RAW_VALUE, false),
    ];
    div()
        .flex_shrink_0()
        .flex()
        .p(px(2.))
        .rounded(px(5.))
        .bg(rgb(ui::colors().input))
        .children(choices.map(|(id, label, json)| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .tab_index(0)
                .h(px(22.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(px(3.))
                .cursor_pointer()
                .hover(|s| s.text_color(rgb(ui::colors().text)))
                .when(active == json, |d| {
                    d.bg(rgb(ui::colors().selected))
                        .text_color(rgb(ui::colors().accent))
                })
                .child(rustterm::i18n::tr(label))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if active != json {
                        select(this, json);
                        cx.notify();
                    }
                }))
        }))
}

pub(super) trait JsonView: Sized + 'static {
    fn can_copy_json(&self) -> bool;
    fn preview_document(&self) -> Option<&Document>;
    fn preview_document_mut(&mut self) -> Option<&mut Document>;
    fn preview_scroll(&self) -> UniformListScrollHandle;
    fn raw_lines(&self) -> (&[SharedString], usize) {
        (&[], 0)
    }

    fn json_foldable(&self) -> bool {
        self.preview_document()
            .and_then(|doc| doc.lines.first())
            .is_some_and(|line| line.branch.is_some())
    }

    fn json_fold_button(&self, cx: &Context<Self>) -> AnyElement {
        let (glyph, label) = if self.preview_document().is_some_and(Document::folded) {
            (Icon::ChevronDown, msg::COMMON_EXPAND_JSON)
        } else {
            (Icon::ChevronUp, msg::COMMON_COLLAPSE_JSON)
        };
        icon_button("json-fold-all", glyph, label)
            .debug_selector(|| "json-fold-all".into())
            .tab_index(0)
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(doc) = this.preview_document_mut() {
                    doc.toggle_all();
                    this.preview_scroll()
                        .scroll_to_item_strict(0, ScrollStrategy::Top);
                    cx.notify();
                }
            }))
            .into_any_element()
    }

    fn string_preview(&self, cx: &Context<Self>) -> gpui::Div {
        let (lines, widest) = match self.preview_document() {
            Some(doc) => (doc.visible.len(), doc.widest),
            None => {
                let (lines, widest) = self.raw_lines();
                (lines.len(), widest)
            }
        };
        let list_scroll = self.preview_scroll();
        let scroll = list_scroll.0.borrow().base_handle.clone();
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .pr(px(ui::SCROLLBAR_WIDTH))
            .pb(px(ui::SCROLLBAR_WIDTH))
            .child(
                uniform_list(
                    "string-preview",
                    lines,
                    cx.processor(|this, range: Range<usize>, _, cx| {
                        range
                            .map(|index| this.render_preview_line(index, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .map(ui::preserve_scroll_axes)
                .with_width_from_item(Some(widest))
                .with_horizontal_sizing_behavior(gpui::ListHorizontalSizingBehavior::Unconstrained)
                .track_scroll(&list_scroll)
                .flex_1()
                .min_h_0()
                .min_w_0()
                .py(px(10.)),
            )
            .child(ui::scrollbars(
                "preview-bars",
                Some(scroll.clone()),
                Some(scroll),
            ))
    }

    fn json_copy_button(&self, source: usize, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        let copied = self
            .preview_document()
            .is_some_and(|doc| doc.copied == Some(source));
        let (glyph, label) = if copied {
            (Icon::Check, msg::COMMON_JSON_VALUE_COPIED)
        } else {
            (Icon::Copy, msg::COMMON_COPY_JSON_VALUE)
        };
        icon_button(("json-copy", source), glyph, label)
            .debug_selector(move || {
                if copied {
                    "json-value-copied".into()
                } else {
                    format!("json-copy-{}", source + 1)
                }
            })
            .absolute()
            .right(px(4.))
            .top_0()
            .size(px(22.))
            .tab_stop(false)
            .invisible()
            .group_hover("json-line", |s| s.visible())
            .on_mouse_down(gpui::MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.can_copy_json()
                    && let Some(doc) = this.preview_document_mut()
                    && let Some(value) = doc.value_json(source)
                {
                    super::clipboard::write(cx, gpui::ClipboardItem::new_string(value));
                    doc.copied = Some(source);
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
                if !*hovering
                    && this
                        .preview_document()
                        .is_some_and(|doc| doc.copied == Some(source))
                    && let Some(doc) = this.preview_document_mut()
                {
                    doc.copied = None;
                    cx.notify();
                }
            }))
    }

    fn render_preview_line(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let (source, content, branch, copyable) = if let Some(document) = self.preview_document() {
            let Some(&source) = document.visible.get(index) else {
                return div().into_any_element();
            };
            let line = &document.lines[source];
            let styled = StyledText::new(line.text.clone()).with_highlights(line.highlights());
            (
                source,
                styled.into_any_element(),
                line.branch,
                line.starts_value(),
            )
        } else {
            let text = self.raw_lines().0.get(index).cloned().unwrap_or_default();
            (index, text.into_any_element(), None, false)
        };
        let number = source + 1;
        let lines_width = self
            .preview_document()
            .map_or_else(|| self.raw_lines().0.len(), |doc| doc.lines.len())
            >= 10_000;
        div()
            .group("json-line")
            .debug_selector(move || format!("preview-line-{number}"))
            .h(px(23.))
            .px(px(8.))
            .flex()
            .items_center()
            .font_family(ui::MONOSPACE_FONT)
            .text_size(px(13.))
            .line_height(px(23.))
            .whitespace_nowrap()
            .child(
                div()
                    .w(px(if lines_width { 60. } else { 42. }))
                    .flex_shrink_0()
                    .pr(px(6.))
                    .border_r_1()
                    .border_color(rgb(ui::colors().border))
                    .text_right()
                    .text_color(rgb(ui::colors().muted))
                    .relative()
                    .child(
                        div()
                            .child(number.to_string())
                            .when(copyable, |d| d.group_hover("json-line", |s| s.invisible())),
                    )
                    .when(copyable, |gutter| {
                        gutter.child(self.json_copy_button(source, cx))
                    }),
            )
            .child(
                div()
                    .w(px(22.))
                    .flex_shrink_0()
                    .when_some(branch, |gutter, branch| {
                        let arrow = if branch.collapsed {
                            Icon::ChevronRight
                        } else {
                            Icon::ChevronDown
                        };
                        gutter.child(
                            div()
                                .id(("json-fold", number))
                                .debug_selector(move || format!("json-fold-{number}"))
                                .size(px(22.))
                                .rounded(px(4.))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .hover(|style| style.bg(rgb(ui::colors().hover)))
                                .child(icon(arrow).text_color(rgb(ui::colors().muted)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(doc) = this.preview_document_mut() {
                                        doc.toggle(source);
                                        cx.notify();
                                    }
                                })),
                        )
                    }),
            )
            .child(content)
            .when_some(branch.filter(|branch| branch.collapsed), |row, branch| {
                row.child(
                    div()
                        .text_color(rgb(ui::colors().muted))
                        .child(branch.closing),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
pub(super) fn scroll_preview(cx: &mut gpui::VisualTestContext, lines: usize) {
    let row = cx.debug_bounds("preview-line-2").unwrap();
    cx.simulate_event(gpui::ScrollEvent {
        position: row.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), -row.size.height * lines as f32)),
        ..Default::default()
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("preview-line-2").is_none());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copying_json_uses_the_complete_value_without_reparsing_or_joining_other_rows() {
        let long = "界".repeat(3200);
        let text =
            format!(r#"{{"{long}":"{long}","n":987654321098765432109876543210,"n":"\u0062"}}"#);
        let doc = Document::for_value(&text).unwrap();
        assert_eq!(doc.value_json(1).unwrap(), format!(r#""{long}""#));
        assert!(doc.value_json(2).is_none());
        let end = doc.lines.len() - 1;
        assert_eq!(
            doc.value_json(end - 2).unwrap(),
            "987654321098765432109876543210"
        );
        assert_eq!(doc.value_json(end - 1).unwrap(), r#""\u0062""#);
        assert!(doc.value_json(end).is_none());
        assert_eq!(
            doc.value_json(0).unwrap(),
            pretty_json(&text, 65536, 50).unwrap()
        );
    }

    #[test]
    fn unicode_wraps_on_boundaries_without_folding_braces_inside_strings() {
        let text = format!(
            "{{\n  \"value\": \"{}{{{}\"\n}}",
            "a".repeat(4083),
            "中😀".repeat(3000)
        );
        let doc = Document::new(&text, 100).unwrap();
        assert!(doc.lines.len() > 4);
        assert!(Document::fits(&text, doc.lines.len()));
        assert!(!Document::fits(&text, doc.lines.len() - 1));
        assert!(doc.lines.iter().all(|line| line.text.len() <= 4096));
        assert!(doc.lines[0].branch.is_some());
        assert!(doc.lines[1..].iter().all(|line| line.branch.is_none()));
        assert!(Document::new(&text, 4).is_none());
    }

    #[test]
    fn folding_a_parent_preserves_child_folds_and_comma_boundaries() {
        let mut doc = Document::new("{\n  \"items\": [\n    {\n      \"n\": 123\n    },\n    true\n  ],\n  \"empty\": {}\n}",4096).unwrap();
        assert_eq!(doc.visible, (0..9).collect::<Vec<_>>());
        assert!(doc.lines[7].branch.is_none());
        doc.toggle(2);
        assert_eq!(doc.visible, [0, 1, 2, 5, 6, 7, 8]);
        assert_eq!(doc.lines[2].branch.unwrap().closing, " … },");
        doc.toggle(1);
        assert_eq!(doc.visible, [0, 1, 7, 8]);
        assert_eq!(doc.lines[1].branch.unwrap().closing, " … ],");
        doc.toggle(1);
        assert_eq!(doc.visible, [0, 1, 2, 5, 6, 7, 8]);
        doc.toggle_all();
        assert!(!doc.folded());
        doc.toggle_all();
        assert_eq!(doc.visible, [0, 1, 7, 8]);
    }

    #[test]
    fn syntax_ranges_keep_exact_escapes_unicode_and_numeric_tokens() {
        let line = Line::new(r#"  "前缀\"[]": -1.2300e+04,"#);
        assert_eq!(&line.text[line.key], r#""前缀\"[]""#);
        assert_eq!(&line.text[line.value], "-1.2300e+04");
        let member = Line::new(r#"    "]: \"{","#);
        assert!(member.key.is_empty());
        assert_eq!(&member.text[member.value], r#""]: \"{""#);
    }
    #[test]
    fn json_formatting_preserves_tokens_and_bounds() {
        let source = r#"{"n":184467440737095516161,"n":1.2300e+40,"s":"a\\b\"c","empty":[]}"#;
        let formatted = pretty_json(source, 256 * 1024, 4096).unwrap();
        assert!(formatted.contains("184467440737095516161"));
        assert!(formatted.contains("1.2300e+40"));
        assert_eq!(formatted.matches("\"n\"").count(), 2);
        assert!(formatted.contains(r#""s": "a\\b\"c""#));
        assert!(formatted.contains("\"empty\": []"));
        assert!(Document::for_value("not json").is_none());
        assert!(Document::for_value(&format!("[{}]", " ".repeat(65535))).is_none());
    }
}
