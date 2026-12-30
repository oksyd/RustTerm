use super::*;
use gpui::{Point, ShapedLine};
use rustterm::terminal::{Snapshot, VisualLine};
use std::{collections::HashMap, ops::Range};

#[derive(Clone, PartialEq)]
pub(super) struct RowStyle {
    pub font: Font,
    pub font_size: f32,
    pub cell_width: Pixels,
    pub scale: f32,
    pub columns: usize,
    pub theme: rustterm::config::Theme,
    pub selection_matches: bool,
    pub search_highlights: bool,
    pub active: bool,
}

const CACHE_BYTES: usize = 8 * 1024 * 1024;
#[cfg(test)]
thread_local! {
    static WEIGHED_CELLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static INDEXED_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PREPARED_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

type BlockCursor = Option<(usize, Range<usize>)>;

fn cursor_on_row(cursor: &BlockCursor, row: usize) -> Range<usize> {
    cursor
        .as_ref()
        .filter(|(index, _)| *index == row)
        .map_or(0..0, |(_, range)| range.clone())
}

struct Cached<T> {
    row: usize,
    charge: usize,
    value: Option<T>,
}

fn row_weight(cells: &[Cell], cursor: &Range<usize>) -> usize {
    #[cfg(test)]
    WEIGHED_CELLS.update(|n| n + cells.len());
    let mut previous: Option<(usize, &Cell)> = None;
    let mut runs = 0;
    let mut bytes = 0;
    for (column, cell) in cells.iter().enumerate() {
        bytes += cell.text.len();
        if cell.width == 0
            || cell.hidden
            || (cell.text == " " && !cell.underline && !cell.strikeout)
        {
            previous = None;
            continue;
        }
        let ascii = cell.width == 1 && cell.text.len() == 1 && cell.text.is_ascii();
        if !ascii
            || previous.is_none_or(|(index, last)| {
                !same_style(last, cell) || cursor.contains(&index) != cursor.contains(&column)
            })
        {
            runs += 1;
        }
        previous = ascii.then_some((column, cell));
    }
    runs * (std::mem::size_of::<Glyph>() + 256) + bytes * 8 + cells.len() * 24
}

pub(in crate::app::terminal_view) struct RowCache<T> {
    previous: Option<Arc<Snapshot>>,
    style: Option<RowStyle>,
    cursor: BlockCursor,
    rows: Vec<Cached<T>>,
}

impl<T> Default for RowCache<T> {
    fn default() -> Self {
        Self {
            previous: None,
            style: None,
            cursor: None,
            rows: Vec::new(),
        }
    }
}

impl<T> RowCache<T> {
    // Typing and selection normally leave rows in the same order. Only pay for
    // an index when scrolling or folding moves lines to other positions.
    fn moved_rows(&mut self, lines: &[VisualLine]) -> Option<HashMap<u64, Cached<T>>> {
        let previous = self.previous.as_ref()?;
        if previous
            .lines
            .iter()
            .zip(lines)
            .take(self.rows.len())
            .all(|(a, b)| a.id == b.id)
        {
            return None;
        }
        #[cfg(test)]
        INDEXED_ROWS.update(|n| n + self.rows.len());
        Some(
            self.rows
                .drain(..)
                .filter_map(|entry| {
                    let id = previous.lines[entry.row].id;
                    (id != 0).then_some((id, entry))
                })
                .collect(),
        )
    }

    pub(super) fn prepare(
        &mut self,
        snapshot: Arc<Snapshot>,
        style: RowStyle,
        rows: usize,
        cursor: BlockCursor,
        mut build: impl FnMut(&[Cell], Range<usize>) -> T,
    ) {
        let lines = &snapshot.lines[..rows.min(snapshot.lines.len())];
        if self.style.as_ref() != Some(&style) {
            self.rows.clear();
        } else if self.rows.len() == lines.len()
            && self.cursor == cursor
            && self
                .previous
                .as_ref()
                .is_some_and(|old| Arc::ptr_eq(old, &snapshot))
        {
            return;
        }
        let mut moved = self.moved_rows(lines);
        self.rows.truncate(lines.len());
        let mut remaining = CACHE_BYTES;
        for (row, line) in lines.iter().enumerate() {
            #[cfg(test)]
            PREPARED_ROWS.update(|n| n + 1);
            let span = cursor_on_row(&cursor, row);
            let cells = &line.cells[..line.cells.len().min(style.columns)];
            let mut shifted = moved.as_mut().and_then(|index| index.remove(&line.id));
            let cached = self.rows.get_mut(row).or(shifted.as_mut()).filter(|entry| {
                cursor_on_row(&self.cursor, entry.row) == span
                    && self.previous.as_ref().is_some_and(|previous| {
                        let old = &previous.lines[entry.row].cells;
                        Arc::ptr_eq(old, &line.cells)
                            || old[..old.len().min(style.columns)] == *cells
                    })
            });
            let charge = cached
                .as_ref()
                .map_or_else(|| row_weight(cells, &span), |entry| entry.charge);
            let value = if charge <= remaining {
                remaining -= charge;
                Some(
                    cached
                        .and_then(|entry| entry.value.take())
                        .unwrap_or_else(|| build(cells, span)),
                )
            } else {
                None
            };
            let entry = Cached { row, charge, value };
            if let Some(slot) = self.rows.get_mut(row) {
                *slot = entry;
            } else {
                self.rows.push(entry);
            }
        }
        self.cursor = cursor;
        self.style = Some(style);
        self.previous = Some(snapshot);
    }

    pub(super) fn rows(&self) -> impl Iterator<Item = (usize, Range<usize>, Option<&T>)> {
        self.rows.iter().map(|entry| {
            (
                entry.row,
                cursor_on_row(&self.cursor, entry.row),
                entry.value.as_ref(),
            )
        })
    }

    pub(in crate::app::terminal_view) fn clear(&mut self) {
        *self = Self::default();
    }
}

pub(in crate::app::terminal_view) struct PaintedRow {
    backgrounds: Vec<(usize, usize, u32)>,
    glyphs: Vec<Glyph>,
}
struct Glyph {
    column: usize,
    width: usize,
    clipped: bool,
    line: ShapedLine,
    strikeout: Option<u32>,
}

impl PaintedRow {
    pub(super) fn build(
        cells: &[Cell],
        cursor: Range<usize>,
        colors: &CellColors<'_>,
        style: &RowStyle,
        window: &mut Window,
    ) -> Self {
        let mut backgrounds = Vec::new();
        let mut glyphs = Vec::new();
        let mut column = 0;
        while column < cells.len() {
            let start = column;
            let background = colors.background(&cells[column], cursor.contains(&column));
            while column < cells.len()
                && colors.background(&cells[column], cursor.contains(&column)) == background
            {
                column += 1;
            }
            if background != style.theme.background {
                backgrounds.push((start, column - start, background));
            }
        }
        column = 0;
        let mut run_text = String::new();
        while column < cells.len() {
            let cell = &cells[column];
            if cell.width == 0
                || cell.hidden
                || (cell.text == " " && !cell.underline && !cell.strikeout)
            {
                column += 1;
                continue;
            }
            let start = column;
            let on_cursor = cursor.contains(&start);
            column += 1;
            let ascii = cell.width == 1 && cell.text.len() == 1 && cell.text.is_ascii();
            let text = if ascii {
                run_text.clear();
                run_text.push_str(&cell.text);
                while column < cells.len() {
                    let next = &cells[column];
                    if next.width != 1
                        || next.text.len() != 1
                        || !next.text.is_ascii()
                        || !same_style(cell, next)
                        || cursor.contains(&column) != on_cursor
                    {
                        break;
                    }
                    run_text.push_str(&next.text);
                    column += 1;
                }
                if cell.underline || cell.strikeout {
                    run_text.as_str()
                } else {
                    run_text.trim_end_matches(' ')
                }
            } else {
                cell.text.as_str()
            };
            let mut font = style.font.clone();
            if cell.bold {
                font = font.bold();
            }
            if cell.italic {
                font = font.italic();
            }
            let foreground = colors.foreground(cell, on_cursor);
            let run = TextRun {
                len: text.len(),
                font,
                color: rgb(foreground).into(),
                background_color: None,
                underline: cell.underline.then_some(UnderlineStyle {
                    thickness: px(1.),
                    color: Some(rgb(foreground).into()),
                    wavy: false,
                }),
                strikethrough: None,
            };
            glyphs.push(Glyph {
                column: start,
                width: if ascii {
                    column - start
                } else {
                    usize::from(cell.width)
                },
                clipped: !ascii,
                line: window.text_system().shape_line(
                    text.into(),
                    px(style.font_size),
                    &[run],
                    ascii.then_some(style.cell_width),
                ),
                strikeout: cell.strikeout.then_some(foreground),
            });
        }
        Self {
            backgrounds,
            glyphs,
        }
    }

    pub(super) fn paint(
        &self,
        origin: Point<Pixels>,
        cell_width: Pixels,
        line_height: Pixels,
        window: &mut Window,
        cx: &mut App,
    ) {
        for &(start, count, color) in &self.backgrounds {
            window.paint_quad(fill(
                Bounds::new(
                    origin + point(cell_width * start as f32, px(0.)),
                    size(cell_width * count as f32, line_height),
                ),
                rgb(color),
            ));
        }
        for glyph in &self.glyphs {
            let position = origin + point(cell_width * glyph.column as f32, px(0.));
            let mask = glyph.clipped.then_some(ContentMask {
                bounds: Bounds::new(position, size(cell_width * glyph.width as f32, line_height)),
            });
            window.with_content_mask(mask, |window| {
                let _ = glyph.line.paint(
                    position,
                    line_height,
                    gpui::TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            });
            if let Some(color) = glyph.strikeout {
                window.paint_quad(fill(
                    Bounds::new(
                        position + point(px(0.), line_height * 0.5),
                        size(cell_width * glyph.width as f32, px(1.)),
                    ),
                    rgb(color),
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustterm::terminal::{SelectionKind, Terminal};

    fn style(columns: usize) -> RowStyle {
        RowStyle {
            font: font("monospace"),
            font_size: 14.,
            cell_width: px(8.),
            scale: 1.,
            columns,
            theme: Default::default(),
            selection_matches: true,
            search_highlights: true,
            active: true,
        }
    }

    #[test]
    fn stable_terminal_repaints_skip_preparation_and_typing_skips_row_indexing() {
        let mut terminal = Terminal::new(16, 3, 32);
        terminal.feed(b"first\r\nsecond\r\nlast");
        let snapshot = Arc::new(terminal.snapshot());
        let mut cache = RowCache::default();
        let mut paint = |snapshot: Arc<Snapshot>, cursor| {
            INDEXED_ROWS.set(0);
            PREPARED_ROWS.set(0);
            cache.prepare(snapshot.clone(), style(16), 3, cursor, |cells, cursor| {
                (cells.to_vec(), cursor)
            });
            for (row, cursor, cached) in cache.rows() {
                let (cells, span) = cached.unwrap();
                assert_eq!(cells, snapshot.lines[row].cells.as_ref());
                assert_eq!(span, &cursor);
            }
            (INDEXED_ROWS.get(), PREPARED_ROWS.get())
        };
        assert_eq!(paint(snapshot.clone(), None), (0, 3));
        assert_eq!(paint(snapshot.clone(), None), (0, 0));
        assert_eq!(paint(snapshot, Some((2, 1..2))).0, 0);
        terminal.feed(b"!");
        assert_eq!(paint(Arc::new(terminal.snapshot()), None).0, 0);
        terminal.feed(b"\r\nnext");
        paint(Arc::new(terminal.snapshot()), None);
    }

    #[test]
    fn cached_rows_only_weigh_changed_text_or_cursor() {
        let mut terminal = Terminal::new(320, 100, 0);
        terminal.feed(b"top\x1b[100;1Hbottom");
        let mut cache = RowCache::default();
        let mut prepare = |terminal: &Terminal, cursor: Option<(usize, Range<usize>)>| {
            WEIGHED_CELLS.set(0);
            let expected = if cursor.is_some() { "B" } else { "b" };
            cache.prepare(
                Arc::new(terminal.snapshot()),
                style(320),
                100,
                cursor,
                |cells, _| cells[0].text.clone(),
            );
            let last = cache.rows().last().unwrap().2.unwrap();
            assert_eq!(last.as_str(), expected);
            WEIGHED_CELLS.get()
        };
        assert_eq!(prepare(&terminal, None), 32_000);
        terminal.feed(b"\rB");
        assert_eq!(prepare(&terminal, Some((99, 0..1))), 320);
        assert_eq!(prepare(&terminal, Some((99, 0..1))), 0);
        assert_eq!(prepare(&terminal, Some((98, 0..1))), 640);
    }

    #[test]
    fn row_reuse_survives_scrolling_and_invalidates_changed_cells_cursor_and_palette() {
        let mut terminal = Terminal::new(16, 3, 32);
        terminal.feed("first\r\n中文😀 second\r\nlast".as_bytes());
        let mut style = style(16);
        let mut cache = RowCache::default();
        let builds = std::cell::Cell::new(0);
        let verify = |cache: &mut RowCache<Vec<Cell>>,
                      terminal: &Terminal,
                      style: &RowStyle,
                      cursor: Option<(usize, Range<usize>)>| {
            builds.set(0);
            let snapshot = Arc::new(terminal.snapshot());
            cache.prepare(snapshot.clone(), style.clone(), 3, cursor, |cells, _| {
                builds.set(builds.get() + 1);
                cells.to_vec()
            });
            let actual: Vec<_> = cache
                .rows()
                .map(|(_, _, value)| value.unwrap().clone())
                .collect();
            let expected: Vec<_> = snapshot
                .lines
                .iter()
                .map(|line| line.cells.as_ref().clone())
                .collect();
            assert_eq!(actual, expected);
            builds.get()
        };
        assert_eq!(verify(&mut cache, &terminal, &style, None), 3);
        assert_eq!(verify(&mut cache, &terminal, &style, None), 0);
        terminal.feed(b"\r\nnext");
        assert_eq!(verify(&mut cache, &terminal, &style, None), 1);
        assert_eq!(verify(&mut cache, &terminal, &style, Some((0, 0..1))), 1);
        assert_eq!(verify(&mut cache, &terminal, &style, Some((1, 0..1))), 2);
        terminal.begin_selection(1, 2, SelectionKind::Word);
        assert_eq!(verify(&mut cache, &terminal, &style, Some((1, 0..1))), 1);
        style.active = false;
        assert_eq!(verify(&mut cache, &terminal, &style, Some((1, 0..1))), 3);
        style.theme.background ^= 0xffffff;
        assert_eq!(verify(&mut cache, &terminal, &style, Some((1, 0..1))), 3);
        cache.clear();
        assert_eq!(verify(&mut cache, &terminal, &style, None), 3);
    }

    #[test]
    fn dense_unicode_rows_exceeding_the_cache_budget_are_still_drawable_without_retention() {
        let mut terminal = Terminal::new(500, 1, 0);
        terminal.feed("中".repeat(250).as_bytes());
        let mut snapshot = terminal.snapshot();
        snapshot.rows = 200;
        snapshot.lines = (1..=200)
            .map(|id| {
                let mut line = snapshot.lines[0].clone();
                line.id = id;
                line
            })
            .collect();
        let snapshot = Arc::new(snapshot);
        let mut cache = RowCache::default();
        cache.prepare(snapshot.clone(), style(500), 200, None, |cells, _| {
            cells.to_vec()
        });
        let mut cached_bytes = 0;
        let mut bypassed = 0;
        for (row, cursor, prepared) in cache.rows() {
            let cells = &snapshot.lines[row].cells;
            if let Some(prepared) = prepared {
                assert_eq!(prepared, cells.as_ref());
                cached_bytes += row_weight(cells, &cursor);
            } else {
                bypassed += 1;
            }
        }
        assert!(cached_bytes <= CACHE_BYTES);
        assert!(bypassed > 0 && bypassed < 200);
        assert_eq!(cache.rows().count(), 200);
        let previous = Arc::downgrade(&snapshot);
        drop(snapshot);
        cache.clear();
        assert!(previous.upgrade().is_none());
    }
}
