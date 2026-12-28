//! A terminal owns only the local composition. Committed text goes to the session.
use super::{PADDING, TerminalView};
use crate::app::{text_input::from_utf16, ui};
use gpui::{
    App, Bounds, ContentMask, Context, EntityInputHandler, Pixels, Point, ShapedLine, SharedString,
    TextRun, UTF16Selection, UnderlineStyle, Window, fill, point, px, rgb,
};
use rustterm::{i18n::messages as i18n_key, session::Command};
use std::ops::Range;

#[derive(Default)]
pub(super) struct Preedit {
    text: String,
    selection: Range<usize>,
    layout: Option<Box<PreeditLayout>>,
}

impl EntityInputHandler for TerminalView {
    fn accepts_text_input(&self, window: &mut Window, _: &mut Context<Self>) -> bool {
        self.accepts_text_input(window)
    }

    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let bytes = from_utf16(&self.preedit.text, range);
        *actual = Some(
            self.preedit.text[..bytes.start].encode_utf16().count()
                ..self.preedit.text[..bytes.end].encode_utf16().count(),
        );
        Some(self.preedit.text[bytes].into())
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.preedit.selection.clone(),
            reversed: false,
        })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.composing()
            .then(|| 0..self.preedit.text.encode_utf16().count())
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.preedit = Default::default();
        cx.notify();
    }
    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.preedit = Default::default();
        self.commit_text(text, window, cx);
        cx.notify();
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.accepts_text_input(window) {
            return;
        }
        if self.snapshot.as_ref().is_some_and(|s| s.display_offset > 0) {
            self.send(Command::ScrollToBottom, cx);
        }
        let bytes = range
            .map(|r| from_utf16(&self.preedit.text, r))
            .unwrap_or(0..self.preedit.text.len());
        if self.preedit.text.len() - bytes.len() + text.len() > 8192
            || text.chars().any(char::is_control)
        {
            self.notices.report(
                i18n_key::TERMINAL_IME_COMPOSITION_WAS_NOT_SENT_TOO_LONG_OR_CONTAINS_CONTROL.into(),
            );
            cx.notify();
            return;
        }
        let start = self.preedit.text[..bytes.start].encode_utf16().count();
        self.preedit.layout = None;
        self.preedit.text.replace_range(bytes, text);
        let inserted = text.encode_utf16().count();
        self.preedit.selection = selection
            .map(|r| {
                start + r.start.min(inserted)
                    ..start + r.end.min(inserted).max(r.start.min(inserted))
            })
            .unwrap_or(start + inserted..start + inserted);
        cx.notify(); // Preedit is visual-only; no session command is sent.
    }
    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        if !self.composing() {
            return self.cursor_bounds();
        }
        let layout = self.preedit_layout(window)?;
        Some(layout.bounds_for(range))
    }
    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let layout = self.preedit_layout(window)?;
        let index = layout.line.closest_index_for_x(point.x - layout.x);
        Some(layout.line.text[..index].encode_utf16().count())
    }
}

impl TerminalView {
    pub fn composing(&self) -> bool {
        !self.preedit.text.is_empty()
    }

    pub(super) fn paint_preedit(&mut self, window: &mut Window, cx: &mut App) {
        // A new frame may change the font, viewport or shell cursor.
        self.preedit.layout = None;
        if let Some(layout) = self.preedit_layout(window) {
            layout.paint(window, cx);
        }
    }

    fn preedit_layout(&mut self, window: &Window) -> Option<&PreeditLayout> {
        if self.preedit.layout.is_none() {
            self.preedit.layout = self.shape_preedit(window).map(Box::new);
        }
        self.preedit.layout.as_deref()
    }

    fn shape_preedit(&self, window: &Window) -> Option<PreeditLayout> {
        if !self.composing() {
            return None;
        }
        let area = self.bounds?;
        let cursor = self.cursor_bounds()?;
        let left = self.cell_origin(area, 0, 0).x;
        let right = area.right() - px(PADDING);
        if right - left < px(1.) {
            return None;
        }
        let text: SharedString = self.preedit.text.clone().into();
        let run = TextRun {
            len: text.len(),
            font: self.font.clone(),
            color: rgb(ui::colors().text).into(),
            background_color: None,
            underline: Some(UnderlineStyle {
                thickness: px(1.),
                color: None,
                wavy: false,
            }),
            strikethrough: None,
        };
        let line = window
            .text_system()
            .shape_line(text, px(self.font_size), &[run], None);
        let offsets = utf16_offsets(&line);
        let selection = self.preedit.selection.clone();
        // Move the whole composition left at the margin. Only scroll inside
        // the composition when it is wider than the terminal text area.
        let width = line.width() + px(1.);
        let x = if width <= right - left {
            cursor.left().min(right - width)
        } else {
            left.min(right - px(1.) - offsets[selection.end])
        };
        let clip = Bounds::from_corners(
            point(x.max(left), cursor.top()),
            point((x + width).min(right), cursor.bottom()),
        );
        Some(PreeditLayout {
            line,
            offsets,
            x,
            clip,
            selection,
        })
    }
}

// GPUI walks the marked UTF-16 range backwards to locate the candidate window.
// Index the shaped glyphs once so those queries do not repeatedly scan the text.
fn utf16_offsets(line: &ShapedLine) -> Vec<Pixels> {
    let mut offsets = Vec::with_capacity(line.text.len() + 1);
    let mut glyphs = line
        .runs
        .iter()
        .flat_map(|run| run.glyphs.iter())
        .peekable();
    let mut units = 0;
    for (byte, ch) in line.text.char_indices() {
        while glyphs.next_if(|glyph| glyph.index < byte).is_some() {}
        let x = glyphs.peek().map_or(line.width(), |glyph| glyph.position.x);
        offsets.resize(units + 1, x);
        units += ch.len_utf16();
    }
    offsets.resize(units + 1, line.width());
    offsets
}

struct PreeditLayout {
    line: ShapedLine,
    offsets: Vec<Pixels>,
    x: Pixels,
    clip: Bounds<Pixels>,
    selection: Range<usize>,
}

impl PreeditLayout {
    fn bounds_for(&self, range: Range<usize>) -> Bounds<Pixels> {
        let x = |index: usize| self.x + self.offsets[index.min(self.offsets.len() - 1)];
        let left = x(range.start).clamp(self.clip.left(), self.clip.right() - px(1.));
        let right = x(range.end).min(self.clip.right()).max(left + px(1.));
        Bounds::from_corners(
            point(left, self.clip.top()),
            point(right, self.clip.bottom()),
        )
    }

    fn paint(&self, window: &mut Window, cx: &mut App) {
        window.with_content_mask(Some(ContentMask { bounds: self.clip }), |window| {
            window.paint_quad(fill(self.clip, rgb(ui::colors().raised)));
            let selection = self.bounds_for(self.selection.clone());
            if !self.selection.is_empty() {
                window.paint_quad(fill(selection, rgb(ui::colors().selected)));
            }
            let _ = self.line.paint(
                point(self.x, self.clip.top()),
                self.clip.size.height,
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            );
            if self.selection.is_empty() {
                window.paint_quad(fill(selection, rgb(ui::colors().text)));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::wait_for_terminal;
    use super::*;

    #[gpui::test]
    fn terminal_ime_follows_the_focused_live_run(app: &mut gpui::TestAppContext) {
        use super::super::test_support::{focused_terminal, ready_terminal_pair};

        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, _first_peer) = focused_terminal(app, &dir);
        let (second, _second_peer) = ready_terminal_pair();
        pane.update_in(cx, |view, window, cx| {
            assert!(EntityInputHandler::accepts_text_input(view, window, cx));
            view.reconnect(second, cx);
            view.choose_run(0, window, cx);
            assert!(view.focus.is_focused(window));
            assert!(!EntityInputHandler::accepts_text_input(view, window, cx));
            view.choose_run(1, window, cx);
            assert!(EntityInputHandler::accepts_text_input(view, window, cx));
        });
    }

    #[gpui::test]
    fn terminal_ime_releases_unfinished_composition_on_disconnect(app: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, peer) = super::super::test_support::focused_terminal(app, &dir);
        let connected = pane.update_in(cx, |view, window, cx| {
            view.replace_and_mark_text_in_range(None, "ni", None, window, cx);
            assert!(view.composing());
            view.state.clone()
        });
        drop(peer);
        wait_for_terminal(&pane, cx, "disconnected", |view, _| {
            !view.is_running() && view.state != connected
        });
        pane.update_in(cx, |view, window, cx| {
            assert!(!view.composing());
            assert!(!EntityInputHandler::accepts_text_input(view, window, cx));
        });
    }

    #[gpui::test]
    fn terminal_multiline_text_commit_waits_for_review_before_reaching_the_shell(
        app: &mut gpui::TestAppContext,
    ) {
        let sent = super::super::test_support::capture_terminal_input(app, |pane, cx, _| {
            pane.update_in(cx, |view, window, cx| {
                view.replace_text_in_range(None, "echo one\r\necho two\r\n", window, cx);
            });
            cx.run_until_parked();
            pane.read_with(cx, |view, cx| {
                let preview = view.paste_preview.as_ref().expect("review multiline text");
                assert_eq!(preview.input.read(cx).value(), "echo one\necho two\n");
            });
            cx.simulate_keystrokes("escape");
            pane.update_in(cx, |view, window, cx| {
                view.replace_and_mark_text_in_range(None, "ni", None, window, cx);
                view.replace_text_in_range(None, "你", window, cx);
                view.replace_text_in_range(None, "\r", window, cx);
            });
        });
        assert_eq!(sent, "你\r\n".as_bytes());
    }

    #[gpui::test]
    fn terminal_ime_keeps_pinyin_and_its_candidate_anchor_in_the_last_column(
        app: &mut gpui::TestAppContext,
    ) {
        use std::io::Write;
        let sent = super::super::test_support::capture_terminal_input(app, |view, cx, mut peer| {
            wait_for_terminal(view, cx, "resize", |view, _| !view.resize.is_pending());
            peer.write_all(b"\x1b[1;9999H").unwrap();
            wait_for_terminal(view, cx, "last column", |view, _| {
                let grid = view.snapshot.as_ref().unwrap();
                grid.cursor.column + 1 == usize::from(grid.columns)
            });
            view.update_in(cx, |view, window, cx| {
                let area = view.bounds.unwrap();
                let cursor = view.cursor_bounds().unwrap();
                view.replace_and_mark_text_in_range(None, "zhongwen", Some(5..5), window, cx);
                let start = view.bounds_for_range(0..0, area, window, cx).unwrap();
                let caret = view.bounds_for_range(5..5, area, window, cx).unwrap();
                let end = view.bounds_for_range(8..8, area, window, cx).unwrap();
                assert!(start.left() < caret.left() && caret.left() < end.left());
                assert!(start.left() < cursor.left() && end.right() <= area.right() - px(PADDING));
                assert_eq!(
                    view.character_index_for_point(start.origin, window, cx),
                    Some(0)
                );
                assert_eq!(
                    view.character_index_for_point(caret.origin, window, cx),
                    Some(5)
                );
                view.unmark_text(window, cx);
                assert_eq!(view.bounds_for_range(0..0, area, window, cx), Some(cursor));
            });
        });
        assert!(sent.is_empty());
    }

    #[gpui::test]
    fn terminal_ime_scrolls_long_composition_inside_the_text_area(app: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, _peer) = super::super::test_support::focused_terminal(app, &dir);
        pane.update_in(cx, |view, window, cx| {
            let area = view.bounds.unwrap();
            let start = view.cell_origin(area, 0, 0);
            let text = format!("😀{}", "abc".repeat(128));
            let end = text.encode_utf16().count();
            for offset in [end, 2, end] {
                view.replace_and_mark_text_in_range(None, &text, Some(offset..offset), window, cx);
                let caret = view
                    .bounds_for_range(offset..offset, area, window, cx)
                    .unwrap();
                assert!(caret.left() > start.x && caret.right() <= area.right() - px(PADDING));
                assert_eq!(
                    view.character_index_for_point(caret.origin, window, cx),
                    Some(offset)
                );
            }
        });
        cx.simulate_resize(gpui::size(px(536.), px(380.)));
        cx.run_until_parked();
        pane.update_in(cx, |view, window, cx| {
            let area = view.bounds.unwrap();
            let selection = view.selected_text_range(false, window, cx).unwrap();
            let caret = view
                .bounds_for_range(selection.range, area, window, cx)
                .unwrap();
            assert!((caret.right() - area.right() + px(PADDING)).abs() < px(0.1));
        });
    }

    #[gpui::test]
    fn terminal_ime_covers_underlying_cells_and_paints_the_composition_selection(
        app: &mut gpui::TestAppContext,
    ) {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, mut peer) = super::super::test_support::focused_terminal(app, &dir);
        peer.write_all(b"existing text\r").unwrap();
        wait_for_terminal(&pane, cx, "existing text", |view, _| {
            view.snapshot.as_ref().unwrap().lines[0].cells[0].text == "e"
        });
        pane.update_in(cx, |view, window, cx| {
            view.replace_and_mark_text_in_range(None, "zhongwen", Some(0..5), window, cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let cursor = pane.read(cx).cursor_bounds().unwrap();
            let quads = window.painted_quads();
            for (column, color) in [(2., ui::colors().selected), (6., ui::colors().raised)] {
                let location = cursor.center() + point(cursor.size.width * column, px(0.));
                assert!(
                    quads.iter().any(
                        |q| q.bounds.contains(&location.scale(window.scale_factor()))
                            && q.background == rgb(color).into()
                    ),
                    "preedit column {column}"
                );
            }
        });
    }

    #[test]
    fn ime_utf16_ranges_never_split_utf8_or_surrogates() {
        let text = "中😀e\u{301}";
        assert_eq!(&text[from_utf16(text, 1..3)], "😀");
        assert_eq!(&text[from_utf16(text, 2..3)], "");
        assert_eq!(&text[from_utf16(text, 0..99)], text);
        assert_eq!(&text[from_utf16(text, Range { start: 5, end: 2 })], "");
    }
}
