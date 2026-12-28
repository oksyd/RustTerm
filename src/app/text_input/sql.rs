use super::{InputEvent, TextInput};
use crate::app::ui;
use gpui::{
    AnyElement, Context, IntoElement, ScrollStrategy, TextRun, UniformListScrollHandle, div,
    prelude::*, px, rgb, uniform_list,
};
use rustterm::{
    config::SqlEngine,
    database::sql::{KEYWORDS, Kind, Token, lex},
};
use std::ops::Range;

const COMPLETION_ROWS: usize = 6;
const ROW_HEIGHT: f32 = 24.;

pub(super) struct Completion {
    pub range: Range<usize>,
    pub items: Vec<(String, String)>,
    pub selected: usize,
    scroll: UniformListScrollHandle,
}

pub(super) struct Editor {
    pub engine: SqlEngine,
    pub tokens: Vec<Token>,
    pub completion: Option<Completion>,
    identifiers: Vec<String>,
}

impl Editor {
    pub fn new(engine: SqlEngine, text: &str) -> Self {
        Self {
            engine,
            tokens: lex(text, engine),
            completion: None,
            identifiers: Vec::new(),
        }
    }

    pub fn refresh(&mut self, text: &str) {
        self.tokens = lex(text, self.engine);
        self.completion = None;
    }

    pub fn set_identifiers(&mut self, mut names: Vec<String>) {
        names.sort_unstable();
        names.dedup();
        self.identifiers = names;
        self.completion = None;
    }

    pub fn complete(&mut self, text: &str, cursor: usize) {
        let token = self
            .tokens
            .iter()
            .find(|token| token.range.start < cursor && cursor <= token.range.end);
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
        let mut items = Vec::new();
        for name in &self.identifiers {
            let name_tokens = lex(name, self.engine);
            let part = name_tokens
                .iter()
                .rev()
                .find(|token| matches!(token.kind, Kind::Identifier | Kind::Keyword))
                .map_or(name.as_str(), |token| &name[token.range.clone()]);
            let candidate = part.trim_matches(['"', '`', '[', ']']).to_lowercase();
            if candidate.starts_with(&prefix)
                || (!qualified && name.to_lowercase().starts_with(&prefix))
            {
                items.push((
                    name.clone(),
                    if qualified {
                        part.to_owned()
                    } else {
                        name.clone()
                    },
                ));
            }
        }
        if !qualified {
            items.extend(
                KEYWORDS
                    .iter()
                    .filter(|keyword| keyword.to_lowercase().starts_with(&prefix))
                    .map(|keyword| ((*keyword).to_owned(), (*keyword).to_owned())),
            );
        }
        items.truncate(200);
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
            .tokens
            .iter()
            .filter_map(|token| {
                let start = token.range.start.max(range.start);
                let end = token.range.end.min(range.end);
                (start < end).then(|| {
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
            })
            .collect()
    }

    pub(super) fn render_sql_completions(
        &self,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let completion = self.sql.as_ref()?.completion.as_ref()?;
        if !self.accepts_text(window) {
            return None;
        }
        let bounds = self.bounds?;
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

    #[test]
    fn completion_avoids_literals_and_supports_qualified_names() {
        let mut editor = Editor::new(SqlEngine::Postgres, "SELECT u.na");
        editor.set_identifiers(vec!["\"name\"".into(), "public.users".into()]);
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
        let mut editor = Editor::new(SqlEngine::Postgres, "SELECT t.od");
        editor.set_identifiers(vec!["\"odd.name\"".into()]);
        editor.complete("SELECT t.od", 11);
        assert_eq!(
            editor.completion.as_ref().unwrap().items[0].1,
            "\"odd.name\""
        );
    }
}
