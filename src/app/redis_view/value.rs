//! Lossless presentation for Redis bytes and explicit text/escaped editor modes.

use crate::app::json_view::{Document, line_width};
use crate::app::text_input::{can_edit_inline_literal, can_edit_literal};
use rustterm::{
    i18n::messages as i18n_key,
    redis::{KeyData, KeyInfo, PageRequest, STRING_PAGE_BYTES},
};

const PREVIEW_BYTES: usize = 4096;
const EDIT_BYTES: usize = 60 * 1024;

/// Preserve the PTTL sentinel values and round positive lifetimes up for EXPIRE input.
pub(super) fn ttl_seconds(milliseconds: i64) -> i64 {
    if milliseconds <= 0 {
        return milliseconds;
    }
    milliseconds / 1000 + i64::from(milliseconds % 1000 != 0)
}

pub(super) fn literal(text: &str, multiline: bool) -> bool {
    if multiline {
        can_edit_literal(text)
    } else {
        can_edit_inline_literal(text)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum EditEncoding {
    Text,
    Escaped,
}

impl EditEncoding {
    pub(super) fn encode(self, bytes: &[u8], multiline: bool) -> Result<String, &'static str> {
        if bytes.len() > EDIT_BYTES {
            return Err(i18n_key::REDIS_BINARY_OR_OVERSIZED_VALUES_ARE_READ_ONLY_IN_THIS_EDITOR);
        }
        let text = std::str::from_utf8(bytes)
            .map_err(|_| i18n_key::REDIS_BINARY_OR_OVERSIZED_VALUES_ARE_READ_ONLY_IN_THIS_EDITOR)?;
        match self {
            Self::Text => {
                if !literal(text, multiline) {
                    return Err(
                        i18n_key::REDIS_THIS_TEXT_CONTAINS_CONTROL_CHARACTERS_USE_ESCAPED_TEXT_TO_PRESERVE,
                    );
                }
                Ok(text.to_owned())
            }
            Self::Escaped => escaped(text)
                .ok_or(i18n_key::REDIS_BINARY_OR_OVERSIZED_VALUES_ARE_READ_ONLY_IN_THIS_EDITOR),
        }
    }

    pub(super) fn parse(self, text: &str) -> Result<Vec<u8>, &'static str> {
        if text.len() > EDIT_BYTES {
            return Err(i18n_key::REDIS_BINARY_OR_OVERSIZED_VALUES_ARE_READ_ONLY_IN_THIS_EDITOR);
        }
        match self {
            Self::Text => Ok(text.as_bytes().to_vec()),
            Self::Escaped => parse(text),
        }
    }
}

pub(super) fn partial_string(info: &KeyInfo, page: &PageRequest) -> bool {
    matches!(&info.data, KeyData::String(bytes)
        if page.offset != 0 || info.next.is_some() || info.length != bytes.len() as u64)
}

pub(super) fn label(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return "\"\"".into();
    }
    let mut output = String::new();
    if let Ok(text) = std::str::from_utf8(bytes) {
        let mut chars = text.chars();
        for ch in chars.by_ref().take(180) {
            output.extend(ch.escape_debug());
        }
        if chars.next().is_some() {
            output.push('…');
        }
    } else {
        use std::fmt::Write as _;
        output.push_str("0x");
        for byte in bytes.iter().take(80) {
            let _ = write!(output, "{byte:02x}");
        }
        if bytes.len() > 80 {
            output.push('…');
        }
    }
    output
}

pub(super) fn preview(bytes: &[u8]) -> String {
    preview_limit(bytes, std::str::from_utf8(bytes).ok(), PREVIEW_BYTES)
}

fn preview_limit(bytes: &[u8], text: Option<&str>, limit: usize) -> String {
    if let Some(text) = text {
        let mut end = text.len().min(limit);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let text = &text[..end];
        // Do not reserialize JSON here: parsing its numbers as floats could
        // silently change their precision in the displayed value.
        let mut result = String::with_capacity(text.len());
        for ch in text.chars() {
            if ch.is_control() && ch != '\n' && ch != '\t' {
                result.extend(ch.escape_debug());
            } else {
                result.push(ch);
            }
        }
        if end < bytes.len() {
            result.push_str("\n…");
        }
        result
    } else {
        use std::fmt::Write as _;
        let mut result = String::new();
        for (index, chunk) in bytes.chunks(16).take(limit / 16).enumerate() {
            let _ = write!(result, "{:08x}  ", index * 16);
            for byte in chunk {
                let _ = write!(result, "{byte:02x} ");
            }
            result.push('\n');
        }
        if bytes.len() > limit {
            result.push('…');
        }
        result
    }
}

/// Count the same escapes as the JSON editor, including its extra DEL/C1
/// handling, without allocating a draft for every entry on the page.
fn fits_escaped(text: &str) -> bool {
    let mut size = 2; // surrounding quotes
    for ch in text.chars() {
        size += match ch {
            '"' | '\\' | '\u{8}' | '\u{c}' | '\n' | '\r' | '\t' => 2,
            ch if ch.is_control() => 6,
            ch => ch.len_utf8(),
        };
        if size > EDIT_BYTES {
            return false;
        }
    }
    true
}

fn escaped(text: &str) -> Option<String> {
    let json = serde_json::to_string(text).ok()?;
    if json.len() > EDIT_BYTES {
        return None;
    }
    if !json.chars().any(char::is_control) {
        return Some(json);
    }
    // JSON allows literal DEL and C1 controls, but the shared single-line input
    // strips those characters. Escape them before assigning the draft as well.
    let mut encoded = String::with_capacity(json.len());
    for ch in json.chars() {
        if ch.is_control() {
            use std::fmt::Write as _;
            let _ = write!(encoded, "\\u{:04x}", u32::from(ch));
        } else {
            encoded.push(ch);
        }
    }
    (encoded.len() <= EDIT_BYTES).then_some(encoded)
}

fn parse(text: &str) -> Result<Vec<u8>, &'static str> {
    serde_json::from_str::<String>(text)
        .map(String::into_bytes)
        .map_err(|_| i18n_key::REDIS_ENTER_A_JSON_STRING_INCLUDING_QUOTES_USE_N_FOR_A)
}

/// Split once when a Redis reply arrives. The renderer only clones visible lines.
#[derive(Default)]
pub(super) struct Preview {
    pub lines: Vec<gpui::SharedString>,
    pub widest: usize,
}

impl Preview {
    fn new(text: String) -> Self {
        if !text.contains('\n') {
            return Self {
                lines: vec![text.into()],
                widest: 0,
            };
        }
        let lines: Vec<gpui::SharedString> = text
            .split('\n')
            .map(|line| line.to_owned().into())
            .collect();
        let widest = lines
            .iter()
            .enumerate()
            .max_by_key(|(_, line)| line_width(line))
            .map_or(0, |(index, _)| index);
        Self { lines, widest }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Access {
    pub(super) editable: bool,
    pub(super) copyable: bool,
}

impl Access {
    fn text(text: Option<&str>, multiline: bool) -> Self {
        Self {
            editable: text.is_some_and(|text| {
                text.len() <= EDIT_BYTES && (literal(text, multiline) || fits_escaped(text))
            }),
            copyable: text.is_some(),
        }
    }
}

/// Compute previews and available actions together once per reply. Keep only
/// flags for collection rows; the original response owns their bytes.
#[derive(Default)]
pub(super) struct Details {
    pub(super) id: uuid::Uuid,
    pub(super) raw: Preview,
    pub(super) json: Option<Document>,
    pub(super) encoding: Option<&'static str>,
    pub(super) key: Access,
    pub(super) string: Access,
    entries: Vec<Access>,
}

impl Details {
    pub(super) fn new(key: Option<&[u8]>, info: Option<&KeyInfo>, page: &PageRequest) -> Self {
        let Some(info) = info else {
            return Self::default();
        };
        let mut details = Self {
            id: uuid::Uuid::new_v4(),
            key: Access::text(key.and_then(|bytes| std::str::from_utf8(bytes).ok()), false),
            ..Self::default()
        };
        let is_text = |bytes: &[u8]| std::str::from_utf8(bytes).is_ok();
        let mut utf8 = true;
        match &info.data {
            KeyData::Missing => {
                details.key.editable = false;
                return details;
            }
            KeyData::Unsupported => return details,
            KeyData::String(bytes) => {
                let text = std::str::from_utf8(bytes).ok();
                utf8 = text.is_some();
                details.raw = Preview::new(preview_limit(bytes, text, STRING_PAGE_BYTES));
                if partial_string(info, page) {
                    details.string.copyable = utf8;
                } else {
                    details.string = Access::text(text, true);
                    details.json = text.and_then(Document::for_value);
                }
            }
            KeyData::Hash(rows) => {
                details.entries = rows
                    .iter()
                    .map(|(field, bytes)| {
                        let access = Access::text(std::str::from_utf8(bytes).ok(), true);
                        utf8 &= access.copyable && is_text(field);
                        access
                    })
                    .collect();
            }
            KeyData::List(rows) | KeyData::Set(rows) => {
                let list = matches!(info.data, KeyData::List(_));
                details.entries = rows
                    .iter()
                    .map(|bytes| {
                        let access = if list {
                            Access::text(std::str::from_utf8(bytes).ok(), true)
                        } else {
                            Access {
                                editable: false,
                                copyable: is_text(bytes),
                            }
                        };
                        utf8 &= access.copyable;
                        access
                    })
                    .collect();
            }
            KeyData::ZSet(rows) => {
                details.entries = rows
                    .iter()
                    .map(|(member, score)| {
                        // Edits change the score, while Copy targets the member.
                        let access = Access {
                            editable: is_text(score),
                            copyable: is_text(member),
                        };
                        utf8 &= access.editable && access.copyable;
                        access
                    })
                    .collect();
            }
            KeyData::Stream(rows) => {
                utf8 = rows.iter().all(|row| {
                    row.fields
                        .iter()
                        .all(|(key, value)| is_text(key) && is_text(value))
                });
            }
        }
        details.encoding = Some(if utf8 {
            i18n_key::REDIS_UTF_8
        } else {
            i18n_key::REDIS_BINARY
        });
        details
    }

    pub(super) fn entry(&self, row: Option<usize>) -> Access {
        row.and_then(|index| self.entries.get(index))
            .copied()
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::redis_pane;
    use super::*;
    use gpui::{px, size};
    use rustterm::redis::KeyType;

    fn show_string(
        view: &gpui::Entity<super::super::RedisView>,
        cx: &mut gpui::VisualTestContext,
        raw: &[u8],
        ttl_ms: i64,
    ) {
        view.update_in(cx, |view, _, cx| {
            view.set_layout_size((1000., 570.), cx);
            view.update_detail(
                b"json".to_vec(),
                KeyInfo {
                    kind: KeyType::String,
                    data: KeyData::String(raw.to_vec()),
                    ttl_ms,
                    length: raw.len() as u64,
                    next: None,
                },
                PageRequest::default(),
                vec![],
            );
            cx.notify();
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn raw_and_formatted_strings_keep_independent_reading_positions(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(size(px(1000.), px(570.)));
        let raw = serde_json::to_vec_pretty(&(0..120).collect::<Vec<_>>()).unwrap();
        show_string(&view, cx, &raw, -1);
        let switch = |cx: &mut gpui::VisualTestContext, id| {
            let point = cx.debug_bounds(id).unwrap().center();
            cx.simulate_click(point, Default::default());
            cx.run_until_parked();
        };
        crate::app::json_view::scroll_preview(cx, 30);
        let json = cx.debug_bounds("preview-line-33").unwrap();
        switch(cx, "redis-preview-raw");
        crate::app::json_view::scroll_preview(cx, 60);
        let original = cx.debug_bounds("preview-line-63").unwrap();
        switch(cx, "redis-preview-json");
        assert_eq!(cx.debug_bounds("preview-line-33"), Some(json));
        switch(cx, "redis-preview-raw");
        assert_eq!(cx.debug_bounds("preview-line-63"), Some(original));
    }

    #[gpui::test]
    fn refreshing_a_ttl_preserves_folds_only_for_unchanged_json(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(size(px(1000.), px(570.)));
        let raw = br#"{"items":[1,2],"total":2}"#;
        show_string(&view, cx, raw, 120_000);
        let toggle = cx.debug_bounds("json-fold-2").unwrap().center();
        cx.simulate_click(toggle, Default::default());
        assert!(cx.debug_bounds("preview-line-3").is_none());
        show_string(&view, cx, raw, 90_000);
        view.read_with(cx, |view, _| {
            assert_eq!(view.doc.info.as_ref().unwrap().ttl_ms, 90_000)
        });
        assert!(
            cx.debug_bounds("preview-line-3").is_none(),
            "a TTL-only refresh expanded the array"
        );
        show_string(&view, cx, br#"{"items":[1,3],"total":2}"#, 80_000);
        assert!(cx.debug_bounds("preview-line-3").is_some());
    }

    #[gpui::test]
    fn refreshing_json_during_copy_does_not_copy_the_new_value(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(size(px(1000.), px(570.)));
        show_string(&view, cx, br#"{"id":42}"#, -1);
        let row = cx.debug_bounds("preview-line-2").unwrap();
        cx.simulate_mouse_move(row.center(), None, Default::default());
        let point = cx.debug_bounds("json-copy-2").unwrap().center();
        cx.simulate_mouse_move(point, None, Default::default());
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("before".into()));
        cx.simulate_mouse_down(point, gpui::MouseButton::Left, Default::default());
        show_string(&view, cx, br#"{"id":99}"#, -1);
        cx.simulate_mouse_up(point, gpui::MouseButton::Left, Default::default());
        let clipboard =
            |cx: &gpui::VisualTestContext| cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(clipboard(cx).as_deref(), Some("before"));
        cx.simulate_click(point, Default::default());
        assert_eq!(clipboard(cx).as_deref(), Some("99"));
    }

    #[gpui::test]
    fn json_folding_retains_original_line_numbers_and_copy_bytes(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        let raw = br#"{"group":["a",{"id":123}],"after":"yes"}"#;
        cx.simulate_resize(size(px(1000.), px(570.)));
        show_string(&view, cx, raw, -1);
        let group = cx.debug_bounds("json-fold-2").expect("group fold toggle");
        let after = cx.debug_bounds("preview-line-8").unwrap();
        cx.simulate_click(group.center(), Default::default());
        let folded = cx.debug_bounds("preview-line-8").unwrap();
        assert_eq!(after.top() - folded.top(), px(5. * 23.));
        for (row_id, copy_id, expected) in [
            (
                "preview-line-2",
                "json-copy-2",
                "[\n  \"a\",\n  {\n    \"id\": 123\n  }\n]",
            ),
            ("preview-line-8", "json-copy-8", r#""yes""#),
        ] {
            let row = cx.debug_bounds(row_id).unwrap();
            cx.simulate_mouse_move(row.center(), None, Default::default());
            let copy = cx.debug_bounds(copy_id).expect("copy JSON value");
            cx.simulate_mouse_move(copy.center(), None, Default::default());
            cx.simulate_click(copy.center(), Default::default());
            let value = cx
                .read_from_clipboard()
                .and_then(|item| item.text())
                .unwrap();
            assert_eq!(value, expected);
            assert!(cx.debug_bounds("json-value-copied").is_some());
            let next_row = row.center() + gpui::point(px(0.), px(23.));
            cx.simulate_mouse_move(next_row, None, Default::default());
            cx.run_until_parked();
            assert!(cx.debug_bounds("json-value-copied").is_none());
            assert_eq!(
                cx.debug_bounds("preview-line-8").unwrap().top(),
                folded.top()
            );
        }
        view.read_with(cx, |view, _| {
            assert_eq!(view.doc.details.raw.lines[0].as_bytes(), raw);
            assert!(view.doc.details.string.copyable && view.doc.details.string.editable);
        });
        let all = cx.debug_bounds("json-fold-all").unwrap();
        cx.simulate_click(all.center(), Default::default());
        assert_eq!(
            after.top(),
            cx.debug_bounds("preview-line-8").unwrap().top()
        );
    }

    #[test]
    fn ttl_matches_the_editor_without_rounding_positive_lifetimes_down() {
        for (milliseconds, seconds) in [
            (-2, -2),
            (-1, -1),
            (0, 0),
            (1, 1),
            (999, 1),
            (1000, 1),
            (1001, 2),
            (i64::MAX, 9_223_372_036_854_776),
        ] {
            assert_eq!(ttl_seconds(milliseconds), seconds);
        }
    }

    fn details(key: &[u8], kind: KeyType, data: KeyData) -> Details {
        let info = KeyInfo {
            kind,
            ttl_ms: -1,
            length: match &data {
                KeyData::String(bytes) => bytes.len() as u64,
                _ => 1,
            },
            data,
            next: None,
        };
        Details::new(Some(key), Some(&info), &PageRequest::default())
    }

    #[test]
    fn value_permissions_follow_the_bytes_the_action_uses() {
        let hash = details(
            &[0xff],
            KeyType::Hash,
            KeyData::Hash(vec![
                (vec![0xff], b"OK".to_vec()),
                (b"name".to_vec(), vec![0xff]),
            ]),
        );
        assert!(!hash.key.editable && !hash.key.copyable);
        assert_eq!(hash.encoding, Some(i18n_key::REDIS_BINARY));
        let first = hash.entry(Some(0));
        assert!(first.editable && first.copyable);
        let second = hash.entry(Some(1));
        assert!(!second.editable && !second.copyable);
        assert!(!hash.entry(None).editable && !hash.entry(Some(2)).copyable);

        let zset = details(
            b"scores",
            KeyType::ZSet,
            KeyData::ZSet(vec![(vec![0xff], b"42".to_vec())]),
        );
        assert!(zset.key.editable && zset.key.copyable);
        let member = zset.entry(Some(0));
        assert!(member.editable && !member.copyable);

        let set = details(b"set", KeyType::Set, KeyData::Set(vec![b"abc".to_vec()]));
        let member = set.entry(Some(0));
        assert!(!member.editable && member.copyable);
    }

    #[test]
    fn rename_and_value_editing_respect_single_and_multiline_limits() {
        let data = vec![b'\n'; EDIT_BYTES];
        let list = details(
            &data,
            KeyType::List,
            KeyData::List(vec![data.clone(), vec![b'x'; EDIT_BYTES + 1]]),
        );
        assert!(!list.key.editable && list.key.copyable);
        assert!(list.entry(Some(0)).editable);
        let oversized = list.entry(Some(1));
        assert!(!oversized.editable && oversized.copyable);
        let missing = details(b"gone", KeyType::Missing, KeyData::Missing);
        assert!(!missing.key.editable && missing.key.copyable);
    }

    #[test]
    fn json_is_formatted_only_for_a_whole_string_and_copy_remains_available_on_pages() {
        let mut info = KeyInfo {
            kind: KeyType::String,
            ttl_ms: -1,
            length: 3,
            data: KeyData::String(b"[1]".to_vec()),
            next: None,
        };
        let complete = Details::new(Some(b"key"), Some(&info), &PageRequest::default());
        assert!(complete.string.editable && complete.string.copyable);
        assert!(complete.json.is_some());
        assert_eq!(complete.raw.lines[0].as_ref(), "[1]");
        info.length += 1;
        let partial = Details::new(Some(b"key"), Some(&info), &PageRequest::default());
        assert!(!partial.string.editable && partial.string.copyable);
        assert!(partial.json.is_none());
        let binary = details(b"key", KeyType::String, KeyData::String(vec![0xff]));
        assert!(!binary.string.editable && !binary.string.copyable);
        assert!(binary.json.is_none());
    }

    #[test]
    fn editor_preserves_controls_and_unicode_without_loss() {
        let data = "中\n\r\t\0\"\\\u{7f}\u{85}\u{9f}";
        let encoded = escaped(data).unwrap();
        assert!(!encoded.chars().any(char::is_control));
        assert_eq!(parse(&encoded).unwrap(), data.as_bytes());
        assert!(escaped(&"\n".repeat(EDIT_BYTES)).is_none());
        assert!(parse("unquoted").is_err());
    }

    #[test]
    fn editing_requires_a_lossless_draft_that_fits_the_input() {
        let data = "\0".repeat(EDIT_BYTES / 6);
        assert!(EditEncoding::Text.encode(data.as_bytes(), true).is_err());
        assert!(EditEncoding::Escaped.encode(data.as_bytes(), true).is_err());
        assert!(!Access::text(Some(&data), true).editable);
        assert!(Access::text(Some(&data[1..]), true).editable);
        assert!(Access::text(Some(&"\n".repeat(EDIT_BYTES)), true).editable);
    }

    #[test]
    fn escaped_draft_limit_matches_the_serialized_form() {
        let controls = "\0\u{8}\u{c}\n\r\t\u{7f}\u{85}\u{9f}\\\"中";
        let mut text = controls.repeat(100);
        let encoded = escaped(&text).unwrap();
        text.push_str(&"x".repeat(EDIT_BYTES - encoded.len()));
        assert_eq!(escaped(&text).unwrap().len(), EDIT_BYTES);
        assert!(Access::text(Some(&text), false).editable);
        text.push('x');
        assert!(escaped(&text).is_none());
        assert!(!Access::text(Some(&text), false).editable);
    }

    #[test]
    fn text_editor_treats_quotes_backslashes_and_newlines_as_literal_data() {
        let bytes = " {\"message\": \"中文\\n\\path\"}\n\t next line ".as_bytes();
        let text = EditEncoding::Text.encode(bytes, true).unwrap();
        assert_eq!(EditEncoding::Text.parse(&text).unwrap(), bytes);
        let escaped = EditEncoding::Escaped.encode(bytes, true).unwrap();
        assert_eq!(EditEncoding::Escaped.parse(&escaped).unwrap(), bytes);
        assert!(EditEncoding::Text.encode(bytes, false).is_err());
        for bytes in [b"a\r\nb".as_slice(), b"a\0b".as_slice()] {
            assert!(EditEncoding::Text.encode(bytes, true).is_err());
            let escaped = EditEncoding::Escaped.encode(bytes, true).unwrap();
            assert_eq!(EditEncoding::Escaped.parse(&escaped).unwrap(), bytes);
        }
        assert!(EditEncoding::Escaped.parse("unquoted").is_err());
    }

    #[test]
    fn previews_are_bounded_at_utf8_boundaries() {
        let large = "中".repeat(PREVIEW_BYTES);
        assert!(preview(large.as_bytes()).len() < PREVIEW_BYTES + 8);
        assert_eq!(label(b"a\nb"), "a\\nb");
        assert_eq!(label(&[0xff, 0]), "0xff00");
        assert_eq!(preview(b"184467440737095516161"), "184467440737095516161");
    }

    #[test]
    fn copy_scope_distinguishes_complete_first_last_and_changed_string_pages() {
        let mut info = KeyInfo {
            kind: KeyType::String,
            ttl_ms: -1,
            length: 3,
            data: KeyData::String(b"abc".to_vec()),
            next: None,
        };
        assert!(!partial_string(&info, &PageRequest::default()));
        info.next = Some(PageRequest {
            offset: 3,
            ..Default::default()
        });
        assert!(partial_string(&info, &PageRequest::default()));
        info.next = None;
        assert!(partial_string(
            &info,
            &PageRequest {
                offset: 3,
                ..Default::default()
            }
        ));
        info.length = 6;
        assert!(partial_string(&info, &PageRequest::default()));
        info.data = KeyData::List(vec![b"abc".to_vec()]);
        assert!(!partial_string(&info, &PageRequest::default()));
    }
}
