use super::{InputEvent, TextInput};
use crate::app::ui;
use gpui::{
    AnyElement, Context, IntoElement, ScrollStrategy, SharedString, TextRun,
    UniformListScrollHandle, div, prelude::*, px, rgb, uniform_list,
};
use rustterm::{
    config::SqlEngine,
    database::sql::{KEYWORDS, Kind, Token, lex, tokens_from},
};
use std::{ops::Range, rc::Rc};

const COMPLETION_ROWS: usize = 6;
const COMPLETION_LIMIT: usize = 200;
const ROW_HEIGHT: f32 = 24.;

pub(super) struct Completion {
    pub range: Range<usize>,
    pub items: Vec<(SharedString, SharedString)>,
    pub selected: usize,
    scroll: UniformListScrollHandle,
}

struct Identifier {
    label: SharedString,
    part: SharedString,
    label_key: String,
    part_key: String,
}

impl Identifier {
    fn new(label: String, engine: SqlEngine) -> Self {
        // A dot can be part of a quoted name, not a schema separator.
        let part = tokens_from(&label, engine, 0)
            .filter(|token| matches!(token.kind, Kind::Identifier | Kind::Keyword))
            .last()
            .map_or(0..label.len(), |token| token.range);
        let label: SharedString = label.into();
        let part = if part.len() == label.len() {
            label.clone()
        } else {
            label[part].to_owned().into()
        };
        Self {
            label_key: label.to_lowercase(),
            part_key: part.trim_matches(['"', '`', '[', ']']).to_lowercase(),
            label,
            part,
        }
    }
}

/// One immutable set of database objects shared by the view's SQL editors.
#[derive(Clone)]
pub(in crate::app) struct SqlCompletions {
    pub(super) engine: SqlEngine,
    identifiers: Rc<[Identifier]>,
}

impl SqlCompletions {
    pub(in crate::app) fn new(engine: SqlEngine, mut names: Vec<String>) -> Self {
        names.sort_unstable();
        names.dedup();
        Self {
            engine,
            identifiers: names
                .into_iter()
                .map(|name| Identifier::new(name, engine))
                .collect(),
        }
    }

    fn matching(&self, prefix: &str, qualified: bool) -> Vec<(SharedString, SharedString)> {
        let identifiers = self
            .identifiers
            .iter()
            .filter(|id| {
                id.part_key.starts_with(prefix) || !qualified && id.label_key.starts_with(prefix)
            })
            .map(|id| {
                let insertion = if qualified { &id.part } else { &id.label };
                (id.label.clone(), insertion.clone())
            });
        let keywords = KEYWORDS
            .iter()
            .copied()
            .filter(|word| {
                !qualified
                    && word
                        .get(..prefix.len())
                        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
            })
            .map(|word| (word.into(), word.into()));
        identifiers.chain(keywords).take(COMPLETION_LIMIT).collect()
    }
}

pub(super) struct Editor {
    pub catalog: SqlCompletions,
    pub tokens: Vec<Token>,
    pub completion: Option<Completion>,
}

// Called after the input has validated and committed one UTF-8 replacement.
// The range refers to the previous query, the tokens have not moved yet.
fn lex_edit(
    tokens: &[Token],
    text: &str,
    engine: SqlEngine,
    old_len: usize,
    replaced: Range<usize>,
) -> (Range<usize>, Vec<Token>) {
    // The preceding two tokens can become MySQL's "-- " or a "$tag$" opener.
    // A token spanning the edit restarts at its own opening delimiter.
    let first = tokens
        .partition_point(|t| t.range.end <= replaced.start)
        .saturating_sub(2);
    let start = tokens.get(first).map_or(0, |t| t.range.start);
    let new_end = text.len() - (old_len - replaced.end);
    // At a shared token boundary the only look-behind is PostgreSQL E'...'.
    // Include two unchanged characters so its interpretation is stable.
    let stable = text[new_end..]
        .char_indices()
        .nth(2)
        .map_or(text.len(), |(i, _)| new_end + i);
    let mut tail = tokens.partition_point(|t| t.range.start < replaced.end);
    let mut changed = Vec::new();
    for token in tokens_from(text, engine, start) {
        let end = token.range.end;
        changed.push(token);
        if end < stable {
            continue;
        }
        let old_end = old_len - (text.len() - end);
        while tokens.get(tail).is_some_and(|t| t.range.start < old_end) {
            tail += 1;
        }
        if tokens.get(tail).is_some_and(|t| t.range.start == old_end) {
            break;
        }
    }
    // The look-ahead can reach into the next line. Retain that suffix if
    // both token boundaries and colors still match after the byte shift.
    while tail > first
        && let Some(last) = changed.last()
    {
        let old = &tokens[tail - 1];
        if last.range.start < new_end
            || text.len() - last.range.start != old_len - old.range.start
            || last.kind != old.kind
            || last.complete != old.complete
        {
            break;
        }
        changed.pop();
        tail -= 1;
    }
    (first..tail, changed)
}

impl Editor {
    pub fn new(catalog: SqlCompletions, text: &str) -> Self {
        Self {
            tokens: lex(text, catalog.engine),
            completion: None,
            catalog,
        }
    }

    pub fn refresh(&mut self, text: &str) {
        self.tokens = lex(text, self.catalog.engine);
        self.completion = None;
    }

    /// Return the end of the new text whose syntax coloring may have changed.
    pub fn edit(&mut self, text: &str, range: Range<usize>, cursor: Option<usize>) -> usize {
        let old_len = self.tokens.last().map_or(0, |last| last.range.end);
        let (range, changed) = lex_edit(&self.tokens, text, self.catalog.engine, old_len, range);
        let recolor_end = changed.last().map_or(0, |token| token.range.end);
        if text.len() != old_len {
            for token in &mut self.tokens[range.end..] {
                token.range.start = text.len() - (old_len - token.range.start);
                token.range.end = text.len() - (old_len - token.range.end);
            }
        }
        self.tokens.splice(range, changed);
        if self.completion.take().is_some()
            && let Some(cursor) = cursor
        {
            self.complete(text, cursor);
        }
        recolor_end
    }

    fn tokens_for_line(&self, line: &Range<usize>) -> &[Token] {
        // A block comment or literal can begin above the viewport.
        let first = self
            .tokens
            .partition_point(|token| token.range.end <= line.start);
        let rest = &self.tokens[first..];
        &rest[..rest.partition_point(|token| token.range.start < line.end)]
    }

    pub fn complete(&mut self, text: &str, cursor: usize) {
        let index = self
            .tokens
            .partition_point(|token| token.range.end < cursor);
        let token = self
            .tokens
            .get(index)
            .filter(|token| token.range.start < cursor);
        if token.is_some_and(|token| matches!(token.kind, Kind::String | Kind::Comment)) {
            self.completion = None;
            return;
        }
        let range = token
            .filter(|token| matches!(token.kind, Kind::Keyword | Kind::Identifier))
            .map_or(cursor..cursor, |token| token.range.clone());
        let prefix = text[range.start..cursor]
            .trim_start_matches(['"', '`', '['])
            .to_lowercase();
        let qualified = text[..range.start].ends_with('.');
        let items = self.catalog.matching(&prefix, qualified);
        self.completion = (!items.is_empty()).then_some(Completion {
            range,
            items,
            selected: 0,
            scroll: UniformListScrollHandle::new(),
        });
    }
}

impl TextInput {
    pub(super) fn sql_key_down(
        &mut self,
        key: &str,
        command: bool,
        shift: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(editor) = &mut self.sql else {
            return false;
        };
        if command && key == "space" {
            if !self.read_only {
                editor.complete(&self.content, self.cursor);
                self.reveal_cursor = true;
                cx.notify();
            }
            return true;
        }
        if command || shift {
            return false;
        }
        let Some(completion) = editor.completion.as_mut() else {
            return false;
        };
        match key {
            "enter" | "tab" => {
                let index = completion.selected;
                if ui::ensure_uniform_selection_visible(
                    &completion.scroll,
                    index,
                    px(ROW_HEIGHT),
                    cx,
                ) {
                    self.accept_sql_completion(index, cx);
                }
            }
            "escape" => editor.completion = None,
            "home" | "end" => return false,
            _ => {
                let Some(index) = ui::list_destination(
                    key,
                    Some(completion.selected),
                    completion.items.len(),
                    ui::page_rows(&completion.scroll, ROW_HEIGHT),
                ) else {
                    return false;
                };
                completion.selected = index;
                completion
                    .scroll
                    .scroll_to_item(index, ScrollStrategy::Nearest);
            }
        }
        cx.notify();
        true
    }

    fn accept_sql_completion(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.read_only || self.is_composing() {
            return;
        }
        let Some(completion) = self
            .sql
            .as_mut()
            .and_then(|editor| editor.completion.take())
        else {
            return;
        };
        let Some((_, insertion)) = completion.items.get(index) else {
            return;
        };
        if self.replace(completion.range, insertion, cx) {
            cx.emit(InputEvent::Changed);
            cx.notify();
        }
    }

    pub(super) fn sql_runs(&self, range: Range<usize>, base: &TextRun) -> Vec<TextRun> {
        let Some(editor) = &self.sql else {
            return vec![base.clone()];
        };
        if range.is_empty() {
            return vec![base.clone()];
        }
        editor
            .tokens_for_line(&range)
            .iter()
            .map(|token| {
                let start = token.range.start.max(range.start);
                let end = token.range.end.min(range.end);
                let mut run = base.clone();
                run.len = end - start;
                run.color = rgb(match token.kind {
                    Kind::Keyword => ui::colors().accent,
                    Kind::String => ui::colors().success,
                    Kind::Number => ui::colors().brand,
                    Kind::Comment => ui::colors().faint,
                    Kind::Operator => ui::colors().muted,
                    _ => ui::colors().text,
                })
                .into();
                run
            })
            .collect()
    }

    pub(super) fn render_sql_completions(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.sql.as_ref()?.completion.is_none() || !self.accepts_text(window) {
            return None;
        }
        let bounds = self.layout_for_input(window, cx)?;
        let completion = self.sql.as_ref()?.completion.as_ref()?;
        let line = self
            .layout
            .iter()
            .find(|line| line.range.start <= self.cursor && self.cursor <= line.range.end)?;
        let left = (f32::from(self.line_x(line, self.cursor) - self.scroll_x) + 9.)
            .clamp(0., (f32::from(bounds.size.width) - 260.).max(0.));
        let line_height = f32::from(self.line_height(bounds));
        let line_top = line.row as f32 * line_height - f32::from(self.scroll_y) + 5.;
        let line_bottom = line_top + line_height;
        let below = self.multiline_height - line_bottom - 2.;
        let available = line_top.max(below);
        let rows = completion
            .items
            .len()
            .min(COMPLETION_ROWS)
            .min(((available - 2.) / ROW_HEIGHT) as usize);
        let height = rows as f32 * ROW_HEIGHT + 2.;
        let top = if below >= height {
            line_bottom
        } else {
            line_top - height
        };

        let scroll = &completion.scroll;
        ui::keep_uniform_selection_visible(scroll, Some(completion.selected), px(ROW_HEIGHT));
        let list = uniform_list(
            "sql-suggestions",
            completion.items.len(),
            cx.processor(|this, range: Range<usize>, _, cx| {
                range
                    .filter_map(|index| this.completion_row(index, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(scroll)
        .map(ui::preserve_scroll_axes)
        .min_h_0()
        .flex_1();
        Some(
            ui::popup::surface(
                ui::RenderPolicy::for_window(window, cx),
                "sql-completion-menu",
            )
            .debug_selector(|| "sql-completion-menu".into())
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(260.))
            .max_w_full()
            .py_0()
            .h(px(height))
            .child(list)
            .when(rows < completion.items.len(), |menu| {
                menu.pr(px(ui::SCROLLBAR_WIDTH)).child(ui::scrollbars(
                    "sql-completion-scroll",
                    None,
                    Some(scroll.0.borrow().base_handle.clone()),
                ))
            })
            .into_any_element(),
        )
    }

    fn completion_row(&self, index: usize, cx: &Context<Self>) -> Option<AnyElement> {
        let completion = self.sql.as_ref()?.completion.as_ref()?;
        let (label, _) = completion.items.get(index)?;
        Some(
            ui::popup::row(
                ("sql-completion", index),
                true,
                index == completion.selected,
            )
            .debug_selector(move || format!("sql-completion-{index}"))
            .h(px(ROW_HEIGHT))
            .child(div().min_w_0().truncate().child(label.clone()))
            .on_click(cx.listener(move |this, _, _, cx| this.accept_sql_completion(index, cx)))
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn postgres(text: &str, names: Vec<String>) -> Editor {
        Editor::new(SqlCompletions::new(SqlEngine::Postgres, names), text)
    }

    #[test]
    fn editing_one_word_resumes_at_the_unchanged_suffix() {
        let side = "SELECT 1;\n".repeat(80);
        let mut text = format!("{side}SELECT 名 FROM t;\n{side}");
        let mut editor = postgres(&text, vec![]);
        let old_len = text.len();
        let start = text.find('名').unwrap();
        let replaced = start..start + '名'.len_utf8();
        text.replace_range(replaced.clone(), "用户");
        let (range, changed) = lex_edit(
            &editor.tokens,
            &text,
            SqlEngine::Postgres,
            old_len,
            replaced.clone(),
        );
        assert!(
            range.len() < 10 && changed.len() < 10,
            "replaced {} tokens with {}",
            range.len(),
            changed.len()
        );
        editor.edit(&text, replaced, None);
        assert_eq!(editor.tokens, lex(&text, SqlEngine::Postgres));
    }

    #[test]
    fn incremental_lexing_matches_whole_queries_at_dialect_boundaries() {
        for (engine, original) in [
            (
                SqlEngine::Postgres,
                "1E'中\\'文' $tag$x$tag$ /* a /* b */ c */\nSELECT 1;",
            ),
            (
                SqlEngine::Mysql,
                "--x 'a\\'b' -- x\n# comment\nSELECT `ab``c`",
            ),
            (
                SqlEngine::ClickHouse,
                "#! test\n#x //x\n$$x$$ /*x*/ SELECT 3;",
            ),
            (
                SqlEngine::Sqlite,
                "SELECT [a.b], \"词\" FROM t\nWHERE s='it''s';",
            ),
        ] {
            let catalog = SqlCompletions::new(engine, vec![]);
            for (start, ch) in original.char_indices().chain([(original.len(), '\0')]) {
                let end = (start + ch.len_utf8()).min(original.len());
                for range in [start..start, start..end] {
                    for insert in ["", " ", "'", "$", "*/", "-", "E", "\n语"] {
                        let mut text = original.to_owned();
                        text.replace_range(range.clone(), insert);
                        let mut editor = Editor::new(catalog.clone(), original);
                        editor.edit(&text, range.clone(), None);
                        assert_eq!(
                            editor.tokens,
                            lex(&text, engine),
                            "{engine:?} {range:?} {text:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn broad_completion_limits_storage_to_the_sorted_unique_results() {
        let names = (0..600)
            .rev()
            .flat_map(|i| {
                [
                    format!(r#"sales."Order{i:03}""#),
                    format!(r#"sales."Order{i:03}""#),
                ]
            })
            .collect();
        let mut editor = postgres("SELECT * FROM or", names);
        editor.complete("SELECT * FROM or", 16);
        let items = &editor.completion.as_ref().unwrap().items;
        assert_eq!(items.len(), 200);
        assert_eq!(items[0].0, r#"sales."Order000""#);
        assert_eq!(items[199].1, r#"sales."Order199""#);
        assert!(
            items.capacity() <= 2 * items.len(),
            "retained capacity {}",
            items.capacity()
        );
    }

    #[test]
    fn sql_paints_only_tokens_intersecting_the_visible_line() {
        let prefix = "SELECT 1;\n".repeat(100);
        let suffix = "/* start\n部分 */ 'end\nof string'\nSELECT 2;";
        let text = format!("{prefix}{suffix}");
        let editor = postgres(&text, vec![]);
        let start = prefix.len() + "/* start\n".len();
        let tokens = editor.tokens_for_line(&(start..start + "部分 */ 'end".len()));
        assert_eq!(tokens.len(), 3);
        assert_eq!(tokens[0].kind, Kind::Comment);
        assert_eq!(tokens[1].kind, Kind::Plain);
        assert_eq!(tokens[2].kind, Kind::String);
    }

    #[test]
    fn completion_avoids_literals_and_supports_qualified_names() {
        let mut editor = postgres(
            "SELECT u.na",
            vec!["\"name\"".into(), "public.users".into()],
        );
        editor.complete("SELECT u.na", 11);
        let completion = editor.completion.as_ref().unwrap();
        assert_eq!(completion.range, 9..11);
        assert_eq!(completion.items[0].1, "\"name\"");
        editor.refresh("SELECT 'na'");
        editor.complete("SELECT 'na'", 10);
        assert!(editor.completion.is_none());
    }

    #[test]
    fn qualified_completion_preserves_dots_inside_quoted_identifiers() {
        let mut editor = postgres("SELECT t.od", vec!["\"odd.name\"".into()]);
        editor.complete("SELECT t.od", 11);
        assert_eq!(
            editor.completion.as_ref().unwrap().items[0].1,
            "\"odd.name\""
        );
    }
}
