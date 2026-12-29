//! Visible rows are shared by snapshots; retained history is never duplicated here.
use super::*;
use alacritty_terminal::term::{TermDamage, cell::Cell as GridCell};
use std::{collections::HashMap, ops::Range, sync::Weak};

const MAX_CACHED_CELLS: usize = 32_768;
#[cfg(test)]
thread_local! {
    static COPIED_CELLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static COMPARED_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Default)]
pub(super) struct Cache {
    style: Option<Style>,
    blank: Option<Arc<Vec<Cell>>>,
    content_version: u64,
    matches: Option<selection_matches::MatchCache>,
    validate_all: bool,
    rows: HashMap<u64, CachedRow>,
}
struct CachedRow {
    previous: Option<u64>,
    tail: Flags,
    damaged: bool,
    overlay: Overlay,
    storage: Storage,
}
enum Storage {
    Retained {
        raw: Vec<GridCell>,
        cells: Arc<Vec<Cell>>,
    },
    // Share the previous visible frame without keeping extra cells alive.
    Shared(Weak<Vec<Cell>>),
}
struct ReusedRow {
    raw: Option<Vec<GridCell>>,
    cells: Arc<Vec<Cell>>,
}
#[derive(PartialEq, Eq)]
struct Overlay {
    selected: Range<usize>,
    search: Vec<Option<SearchHighlight>>,
}
struct SourceRow {
    line: Line,
    id: u64,
    previous: Option<u64>,
    wrapped: bool,
    cached: Option<ReusedRow>,
    overlay: Overlay,
    marks: Range<usize>,
}

impl Storage {
    fn reuse(self, grid: &[GridCell], damaged: bool) -> Option<ReusedRow> {
        match self {
            Self::Retained { raw, cells } => {
                if damaged {
                    #[cfg(test)]
                    COMPARED_ROWS.update(|n| n + 1);
                    if raw != grid {
                        return None;
                    }
                }
                Some(ReusedRow {
                    raw: Some(raw),
                    cells,
                })
            }
            Self::Shared(cells) if !damaged => Some(ReusedRow {
                raw: None,
                cells: cells.upgrade()?,
            }),
            Self::Shared(_) => None,
        }
    }
}

impl Cache {
    fn take_rows(
        &mut self,
        term: &Terminal,
        viewport: &folding::Viewport,
        selection: Option<(Point, Point)>,
        matching: bool,
    ) -> Vec<SourceRow> {
        let lines = &viewport.lines;
        let mut search = term
            .search_visible_marks(viewport)
            .unwrap_or_default()
            .into_iter();
        let grid = term.term.grid();
        let id_at = |line: Line| {
            term.tracker()
                .id_at((grid.history_size() as i32 + line.0) as usize)
                .unwrap_or_default()
        };
        let mut rows = Vec::with_capacity(lines.len());
        for &line in lines {
            let overlay = Overlay {
                selected: term.selected_columns(line, selection),
                search: search.next().unwrap_or_default(),
            };
            let id = id_at(line);
            let previous =
                (line > grid.topmost_line() && term.row_wraps(line - 1)).then(|| id_at(line - 1));
            // Overwriting a wrapped wide glyph can clear its leading spacer
            // on the preceding row without damaging that row's cursor.
            let tail = grid[line][grid.last_column()].flags;
            let cached = self
                .rows
                .remove(&id)
                .filter(|entry| {
                    entry.previous == previous && entry.tail == tail && entry.overlay == overlay
                })
                .and_then(|entry| {
                    entry
                        .storage
                        .reuse(&grid[line][..], self.validate_all || entry.damaged)
                });
            rows.push(SourceRow {
                line,
                id,
                previous,
                wrapped: term.row_wraps(line),
                cached,
                overlay,
                marks: 0..0,
            });
        }
        self.rows.clear();
        self.validate_all = false;
        if self.content_version != term.content_version && (term.highlight_enabled || matching) {
            // A link, bracket or selected word can span multiple soft wraps.
            // Reuse its decoration only if the entire logical line is present
            // and unchanged, including the order of its physical rows.
            for group in rows.chunk_by_mut(|a, b| a.wrapped && b.line == a.line + 1) {
                if group[0].previous.is_some()
                    || group[group.len() - 1].wrapped
                    || group.iter().any(|row| row.cached.is_none())
                {
                    for row in group {
                        row.cached = None;
                    }
                }
            }
        }
        self.content_version = term.content_version;
        rows
    }
}
#[derive(PartialEq, Eq)]
struct Style {
    theme: Theme,
    palette: [Option<Rgb>; alacritty_terminal::term::color::COUNT],
    highlight: bool,
    alternate: bool,
    mouse: bool,
}
impl Style {
    fn new(term: &Terminal) -> Self {
        let colors = term
            .frozen_colors
            .as_ref()
            .unwrap_or_else(|| term.term.colors());
        Self {
            theme: term.theme.clone(),
            palette: std::array::from_fn(|index| colors[index]),
            highlight: term.highlight_enabled,
            alternate: term.is_alternate(),
            mouse: term.term.mode().intersects(TermMode::MOUSE_MODE),
        }
    }
}
impl Terminal {
    fn selected_columns(&self, line: Line, selection: Option<(Point, Point)>) -> Range<usize> {
        match selection {
            Some((first, last)) if first.line <= line && line <= last.line => {
                let start = if first.line == line {
                    first.column.0
                } else {
                    0
                };
                let mut end = self.selection_columns(line);
                if last.line == line {
                    end = end.min(last.column.0 + 1);
                }
                start..end
            }
            _ => 0..0,
        }
    }

    fn match_dirty_rows(
        &self,
        sources: &mut [SourceRow],
        query: Option<&[selection_matches::Glyph<'_>]>,
        unchanged: bool,
    ) -> Vec<bool> {
        let columns = usize::from(self.size.columns);
        // Only materialize marks for rows without reusable decorations.
        // Adjacent dirty rows share the same linear matcher and wrap context.
        let mut marks = Vec::new();
        if let Some(query) = query {
            for run in sources.chunk_by_mut(|a, b| {
                b.line == a.line + 1 && (!unchanged || a.cached.is_some() == b.cached.is_some())
            }) {
                if unchanged && run[0].cached.is_some() {
                    continue;
                }
                let mut offset = marks.len();
                self.match_run(
                    query,
                    run[0].line.0..run[run.len() - 1].line.0 + 1,
                    &mut marks,
                );
                for row in run {
                    row.marks = offset..offset + columns;
                    offset += columns;
                }
            }
        }

        marks
    }

    pub(super) fn record_snapshot_damage(&mut self) {
        let tracker = if self.is_alternate() {
            &self.alt_tracker
        } else {
            &self.main_tracker
        };
        let history = self.term.grid().history_size();
        let at_bottom = self.term.grid().display_offset() == 0;
        let cache = self
            .snapshot_cache
            .get_mut()
            .unwrap_or_else(|e| e.into_inner());
        // Alacritty clips partial damage to its own viewport. A scrolled or
        // folded snapshot can contain other rows, so verify those on reuse.
        match self.term.damage() {
            TermDamage::Partial(lines) if at_bottom && !cache.validate_all => {
                for line in lines {
                    if let Some(id) = tracker.id_at(history + line.line)
                        && let Some(row) = cache.rows.get_mut(&id)
                    {
                        row.damaged = true;
                    }
                }
            }
            _ => cache.validate_all = true,
        }
        self.term.reset_damage();
    }

    /// Copies visible cells and bounded text across soft-wrapped edges.
    /// Hidden sessions must not call this on output.
    pub fn snapshot(&self) -> Snapshot {
        let grid = self.term.grid();
        let viewport = self.viewport();
        let alternate = self.term.mode().contains(TermMode::ALT_SCREEN);
        let mut lines = Vec::with_capacity(self.size.rows as usize);
        let selection = self.selection_points();
        let mut cache = self
            .snapshot_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let style = Style::new(self);
        if cache.style.as_ref() != Some(&style) {
            cache.blank = None;
            cache.rows.clear();
        }
        let mut reused = Vec::with_capacity(viewport.lines.len());
        let mut raw_rows = Vec::with_capacity(viewport.lines.len());
        let default_cell = GridCell::default();
        let columns = usize::from(self.size.columns);
        let matching = cache.matches.is_some();
        let mut sources = cache.take_rows(self, &viewport, selection, matching);
        let needs_marks = matching && sources.iter().any(|row| row.cached.is_none());
        let (query, unchanged) = self.selection_matches(&mut cache.matches, needs_marks);
        let marks = self.match_dirty_rows(&mut sources, query.as_deref(), unchanged);
        for source in sources {
            let SourceRow {
                line,
                id,
                previous,
                wrapped,
                cached,
                overlay: row_overlay,
                marks: range,
            } = source;
            let matching = &marks[range];
            let overlay = |col| {
                (
                    row_overlay.selected.contains(&col),
                    row_overlay.search.get(col).copied().flatten(),
                    matching.get(col).copied().unwrap_or(false),
                )
            };
            let cached = cached.filter(|entry| {
                unchanged
                    || entry.cells.iter().enumerate().all(|(col, cell)| {
                        cell.selection_match == matching.get(col).copied().unwrap_or(false)
                    })
            });
            let grid_row = &grid[line][..];
            // Plain, unwrapped spaces have no semantic highlighting. Per-line
            // metadata (including the cursor and timestamps) lives outside cells.
            let plain_blank = if let Some(entry) = &cached {
                cache
                    .blank
                    .as_ref()
                    .is_some_and(|blank| Arc::ptr_eq(blank, &entry.cells))
            } else {
                !wrapped
                    && previous.is_none()
                    && grid_row.iter().enumerate().all(|(col, cell)| {
                        cell == &default_cell && overlay(col) == (false, None, false)
                    })
            };
            reused.push(cached.is_some() || plain_blank);
            let (cells, raw) = if let Some(cached) = cached {
                (cached.cells, cached.raw)
            } else if plain_blank
                && let Some(cells) = cache.blank.as_ref().filter(|cells| cells.len() == columns)
            {
                (cells.clone(), None)
            } else {
                let mut cells = Vec::with_capacity(columns);
                for col in 0..self.size.columns as usize {
                    let point = Point::new(line, Column(col));
                    let cell = &grid[point];
                    let flags = cell.flags;
                    let spacer =
                        flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER);
                    let text = if spacer {
                        Default::default()
                    } else if let Some(marks) = cell.zerowidth() {
                        std::iter::once(cell.c)
                            .chain(marks.iter().copied())
                            .collect()
                    } else {
                        cell.c.into()
                    };
                    let mut foreground = self.color(cell.fg);
                    let mut background = self.color(cell.bg);
                    if flags.contains(Flags::INVERSE) {
                        std::mem::swap(&mut foreground, &mut background);
                    }
                    if flags.contains(Flags::DIM) {
                        foreground = dim(foreground);
                    }
                    let (selected, search_highlight, selection_match) = overlay(col);
                    cells.push(Cell {
                        default_foreground: matches!(cell.fg, Color::Named(NamedColor::Foreground))
                            && !flags.intersects(Flags::INVERSE | Flags::HIDDEN),
                        selected,
                        search_highlight,
                        selection_match,
                        text,
                        width: if spacer {
                            0
                        } else if flags.contains(Flags::WIDE_CHAR) {
                            2
                        } else {
                            1
                        },
                        foreground,
                        background,
                        bold: flags.contains(Flags::BOLD),
                        italic: flags.contains(Flags::ITALIC),
                        underline: flags.intersects(Flags::ALL_UNDERLINES),
                        hidden: flags.contains(Flags::HIDDEN),
                        strikeout: flags.contains(Flags::STRIKEOUT),
                    });
                }
                let cells = Arc::new(cells);
                if plain_blank {
                    cache.blank = Some(cells.clone());
                }
                (cells, None)
            };
            raw_rows.push((raw, previous, plain_blank, row_overlay));
            let received_at = (!alternate)
                .then(|| self.line_times.get(grid, line))
                .flatten();
            lines.push(VisualLine {
                id,
                source_line: line,
                number: received_at
                    .filter(|_| !self.redraws.contains(timestamps::address(grid, line)))
                    .map(|_| (grid.history_size() as i32 + line.0 + 1) as usize),
                received_at,
                wrapped,
                cells,
            });
        }
        let cursor = self.term.renderable_content().cursor;
        let point = cursor.point;
        let cursor_row = viewport.row(point.line).unwrap_or(usize::MAX);
        let mut snapshot = Snapshot {
            scroll_fraction: self.scroll_fraction as f32,
            command_blocks: viewport.command_blocks(selection),
            sticky_command: self.sticky_command(&viewport),
            new_output: self.new_output && viewport.offset > 0 && !alternate,
            shell: self.shell_snapshot(viewport.physical_extent().start),
            search: self.search_status(),
            search_viewport: self.viewport_matches(&viewport),
            search_markers: self.search_markers(&viewport),
            has_selection: self.selection_anchor.is_some(),
            has_content: self.content_end().is_some(),
            selection_invalidated: self.selection_invalidated,
            viewport_evicted: self.viewport_evicted && !alternate,
            is_read_only: self.parser.is_none(),
            mouse_reporting: self.term.mode().intersects(TermMode::MOUSE_MODE),
            version: self.version,
            columns: self.size.columns,
            rows: self.size.rows,
            link_edges: self.link_edges(&lines),
            lines,
            cursor: Cursor {
                row: cursor_row,
                column: point.column.0,
                width: if grid[point].flags.contains(Flags::WIDE_CHAR) {
                    2
                } else {
                    1
                },
                shape: cursor.shape,
                visible: self.parser.is_some()
                    && cursor.shape != CursorShape::Hidden
                    && cursor_row < viewport.lines.len(),
            },
            alternate_screen: alternate,
            display_offset: viewport.offset,
            history_size: viewport.history,
            title: self.title.clone(),
            modes: self.modes(),
            history_limit: self.history_limit,
            history_budget_bytes: self.history_bytes,
        };
        self.decorate_snapshot(&mut snapshot, &reused);
        let mut remaining = MAX_CACHED_CELLS;
        for (line, (raw, previous, plain_blank, overlay)) in snapshot.lines.iter().zip(raw_rows) {
            if line.id == 0 {
                continue;
            }
            let storage = if !plain_blank && line.cells.len() <= remaining {
                remaining -= line.cells.len();
                // The grid copy is only for validating a retained row on reuse.
                let raw = raw.unwrap_or_else(|| {
                    let source = &grid[line.source_line][..];
                    #[cfg(test)]
                    COPIED_CELLS.update(|n| n + source.len());
                    source.to_vec()
                });
                Storage::Retained {
                    raw,
                    cells: line.cells.clone(),
                }
            } else {
                Storage::Shared(Arc::downgrade(&line.cells))
            };
            cache.rows.insert(
                line.id,
                CachedRow {
                    previous,
                    tail: grid[line.source_line][grid.last_column()].flags,
                    damaged: false,
                    overlay,
                    storage,
                },
            );
        }
        cache.style = Some(style);
        snapshot
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_snapshot_echo_reuses_every_unchanged_row_beyond_the_raw_cache_limit() {
        let mut terminal = Terminal::new(400, 100, 0);
        terminal.feed(&b"line\r\n".repeat(99));
        terminal.feed(b"last");
        COPIED_CELLS.set(0);
        let before = terminal.snapshot();
        assert_eq!(COPIED_CELLS.get(), 400 * (MAX_CACHED_CELLS / 400));
        COPIED_CELLS.set(0);
        COMPARED_ROWS.set(0);
        terminal.feed(b"\rL");
        let after = terminal.snapshot();
        assert_eq!(after.lines[99].cells[0].text, "L");
        assert_eq!(before.lines[99].cells[0].text, "l");
        for (a, b) in before.lines[..99].iter().zip(&after.lines) {
            assert!(
                Arc::ptr_eq(&a.cells, &b.cells),
                "rebuilt row {:?}",
                a.number
            );
        }
        assert_eq!(COMPARED_ROWS.get(), 0);
        assert_eq!(COPIED_CELLS.get(), 0);

        let overflow = Arc::downgrade(&after.lines[98].cells);
        drop(before);
        drop(after);
        assert!(overflow.upgrade().is_none());
        assert_eq!(terminal.snapshot().lines[98].cells[0].text, "l");
    }

    #[test]
    fn common_cell_text_lives_inside_the_row_allocation() {
        let mut terminal = Terminal::new(400, 2, 0);
        let cluster = format!("e{}", "\u{301}".repeat(20));
        terminal.feed(format!("abc中e\u{301}😀\r\n{cluster}").as_bytes());
        let screen = terminal.snapshot();
        assert_eq!(screen.lines[1].cells[0].text.as_str(), cluster);
        let row = &screen.lines[0].cells;
        assert_eq!(row[3].text, "中");
        assert_eq!(row[5].text, "e\u{301}");
        assert_eq!(row[6].text, "😀");
        let addresses = row.as_ptr_range();
        let bytes = addresses.start.addr()..addresses.end.addr();
        let external = row
            .iter()
            .filter(|cell| !cell.text.is_empty() && !bytes.contains(&cell.text.as_ptr().addr()))
            .count();
        assert_eq!(external, 0);
    }

    #[test]
    fn idle_terminal_shares_plain_rows_and_preserves_individual_row_content() {
        let mut term = Terminal::new(160, 50, 1000);
        term.feed(b"prompt\r\n\r\n");
        let screen = term.snapshot();
        let blank = &screen.lines[1];
        assert!(blank.number.is_some());
        assert!(screen.lines[3].number.is_none());
        assert!(
            screen.lines[1..]
                .iter()
                .all(|line| Arc::ptr_eq(&blank.cells, &line.cells))
        );
        assert_eq!(blank.cells.len(), 160);
        assert_ne!(screen.lines[0].cells[0].text, blank.cells[0].text);

        term.feed(b"\x1b[44m\x1b[2K\x1b[0m");
        let styled = term.snapshot();
        assert_ne!(
            styled.lines[2].cells[0].background,
            blank.cells[0].background
        );
        assert!(Arc::ptr_eq(&styled.lines[3].cells, &blank.cells));
        term.resize(80, 24);
        let resized = term.snapshot();
        assert!(resized.lines.iter().all(|line| line.cells.len() == 80));
    }

    fn matches_uncached(term: &Terminal) {
        let cached = term.snapshot();
        *term.snapshot_cache.lock().unwrap() = Cache::default();
        let fresh = term.snapshot();
        for (a, b) in cached.lines.iter().zip(&fresh.lines) {
            assert_eq!(a.cells, b.cells);
            assert_eq!(a.received_at, b.received_at);
            assert_eq!(a.number, b.number);
        }
    }

    #[test]
    fn overwriting_a_wrapped_wide_glyph_also_removes_the_previous_rows_spacer() {
        let mut term = Terminal::new(4, 3, 8);
        term.set_highlight(false);
        term.feed("abc中".as_bytes());
        let before = term.snapshot();
        assert_eq!(before.lines[0].cells[3].width, 0);
        term.feed(b"\rx");
        assert_eq!(term.snapshot().lines[0].cells[3].width, 1);
        matches_uncached(&term);
    }

    #[test]
    fn accumulated_edits_and_hidden_output_match_fresh_snapshots() {
        let mut term = Terminal::new(12, 4, 8);
        term.feed(b"old\r\nfirst\r\nsecond\r\nthird\r\nlast");
        let before = term.snapshot();
        term.feed(b"\x1b[1;1H\x1b[32mONE");
        term.feed(b"\x1b[3;2H\x1b[0m\x1b[K");
        term.feed(b"\x1b[4;1Hnew");
        let after = term.snapshot();
        assert_eq!(after.lines[0].cells[0].text, "O");
        assert_eq!(after.lines[2].cells[1].text, " ");
        assert!(Arc::ptr_eq(&before.lines[1].cells, &after.lines[1].cells));
        matches_uncached(&term);

        term.scroll(1);
        matches_uncached(&term);
        term.feed(b"\rhidden");
        term.scroll_to_bottom();
        assert_eq!(term.snapshot().lines[3].cells[0].text, "h");
        matches_uncached(&term);
        term.feed(b"\x1b[2;4r\x1b[4;1H\ninsert");
        matches_uncached(&term);
    }

    #[test]
    fn prompt_echo_reuses_unrelated_wrapped_text_but_link_edits_redecorate_it() {
        let mut term = Terminal::new(12, 6, 30);
        term.feed(b"https://example.com/path\r\nlong log line\r\n$ ");
        let before = term.snapshot();
        assert!(before.lines[1].cells[0].underline);
        COPIED_CELLS.set(0);
        term.feed(b"x");
        let after = term.snapshot();
        assert_eq!(after.lines[4].cells[2].text, "x");
        for (a, b) in before.lines[..4].iter().zip(&after.lines) {
            assert!(Arc::ptr_eq(&a.cells, &b.cells));
        }
        assert_eq!(COPIED_CELLS.get(), 12);
        term.feed(b"\x1b[1;1Hxxxxx");
        assert!(!term.snapshot().lines[1].cells[0].underline);
        matches_uncached(&term);
    }

    #[test]
    fn cached_rows_follow_wrapped_context_palette_selection_and_screen_changes() {
        let mut term = Terminal::new(12, 5, 30);
        for bytes in [
            b"https://example.com/path\r\nhello word\r\nnext".as_slice(),
            b"\x1b[1;1Hxxxxx",
            b"\x1b]10;#abcdef\x07",
            b"\x1b[3;1H\x1b[31mchanged\x1b[0m",
        ] {
            term.feed(bytes);
            matches_uncached(&term);
        }
        term.begin_selection(0, 2, SelectionKind::Word);
        matches_uncached(&term);
        term.clear_selection();
        matches_uncached(&term);
        term.set_highlight(false);
        matches_uncached(&term);
        term.set_highlight(true);
        term.set_theme(Theme {
            foreground: 0x123456,
            ..Theme::default()
        });
        matches_uncached(&term);
        term.resize(8, 4);
        matches_uncached(&term);
        term.feed(b"\x1b[?1049halt screen");
        matches_uncached(&term);
        term.feed(b"\x1b[?1049l");
        matches_uncached(&term);
        term.scroll_fractional(0.5);
        matches_uncached(&term);
    }
}
