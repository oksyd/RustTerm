//! Selection anchors and incremental search state. Metadata never replaces the grid.
use super::{SearchHighlight, SearchMarker, SearchMarkers, Terminal};
use alacritty_terminal::{
    grid::{Dimensions, Scroll},
    index::Side,
    index::{Column, Direction, Line, Point},
    selection::{Selection, SelectionType},
    term::cell::{Cell, Flags, LineLength},
};
use regex::{Regex, RegexBuilder};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::sync::{Arc, OnceLock};

#[cfg(test)]
thread_local! {
    static MARK_CANDIDATES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static ROW_REINDEXES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static INDEXED_MATCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static STAMPED_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub const MAX_SEARCH_RESULTS: usize = 10_000;
pub const MAX_QUERY_BYTES: usize = 4096;
const MAX_MATCHER_BYTES: usize = 1024 * 1024;
const SEARCH_CHUNK_BYTES: usize = 64 * 1024;
// Independent caps cover result payloads, scan metadata and the UTF-8 byte map.
// Including geometric allocation growth, these stay below a conservative
// 32 MiB search working-set allowance per terminal.
const MAX_SEARCH_ROWS: usize = 65_536;
const MAX_RESULT_BYTES: usize = 2 * 1024 * 1024;
type SearchKey = (u64, usize, u64, usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionKind {
    /// Anchor a character drag; the initial press does not select a cell.
    Character,
    Word,
    Enclosed,
    Line,
    CommandBlock {
        trailing_newline: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionSide {
    Left,
    Right,
}

impl SelectionSide {
    fn side(self) -> Side {
        match self {
            Self::Left => Side::Left,
            Self::Right => Side::Right,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectionPoint {
    pub column: u16,
    pub row: u16,
    pub side: SelectionSide,
}

impl SelectionPoint {
    pub const fn new(column: u16, row: u16, side: SelectionSide) -> Self {
        Self { column, row, side }
    }
}

/// Pointer position in fractional cells from the viewport's top-left corner.
/// A queued drag must use the grid and partial row *after* preceding scrolls.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SelectionPointer {
    pub column: f32,
    pub row: f32,
}

impl SelectionPointer {
    fn row_index(self, fraction: f32) -> u16 {
        (self.row + fraction) as u16
    }

    fn boundary(self, last: usize, width: impl Fn(usize) -> u8) -> (usize, SelectionSide) {
        let column = (self.column as usize).min(last);
        let cell = width(column);
        if cell == 0 && column > 0 {
            // The trailing half of a wide glyph or padding before a wrapped glyph.
            let end = if width(column - 1) == 2 {
                column
            } else {
                column - 1
            };
            return (end, SelectionSide::Right);
        }
        let span = usize::from(cell.max(1));
        if self.column >= column as f32 + span as f32 / 2. {
            ((column + span - 1).min(last), SelectionSide::Right)
        } else {
            (column, SelectionSide::Left)
        }
    }

    pub fn hit(self, snapshot: &super::Snapshot) -> Option<SelectionPoint> {
        let row = usize::from(self.row_index(snapshot.scroll_fraction))
            .min(snapshot.lines.len().checked_sub(1)?);
        let cells = &snapshot.lines[row].cells;
        let (column, side) = self.boundary(cells.len().checked_sub(1)?, |i| cells[i].width);
        Some(SelectionPoint::new(column as u16, row as u16, side))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchScope {
    #[default]
    Session,
    Command(u64),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchStatus {
    pub scope: SearchScope,
    pub scope_unavailable: bool,
    pub query_id: u64,
    pub query: String,
    pub case_sensitive: bool,
    pub scanned_rows: usize,
    pub total_rows: usize,
    pub complete: bool,
    pub paused: bool,
    pub truncated: bool,
    pub matches: usize,
    pub current: Option<usize>,
    pub current_unavailable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RowStamp {
    pub id: u64,
    pub fingerprint: u64,
    pub start_column: usize,
    pub end_column: usize,
    pub check_wrap: bool,
}
#[derive(Clone, Debug)]
pub struct SearchMatch {
    pub query_id: u64,
    pub start_column: usize,
    pub end_column: usize,
    pub(super) rows: Vec<RowStamp>,
}
impl SearchMatch {
    fn key(&self) -> SearchKey {
        (
            self.rows[0].id,
            self.start_column,
            self.rows[self.rows.len() - 1].id,
            self.end_column,
        )
    }
    fn charge(&self) -> usize {
        std::mem::size_of::<Self>() + self.rows.capacity() * std::mem::size_of::<RowStamp>() + 64
    }
}
#[derive(Default)]
pub(super) struct Positions {
    entries: HashMap<u64, usize>,
    origin: usize,
}
impl Positions {
    pub fn get(&self, id: &u64) -> Option<usize> {
        self.entries
            .get(id)
            .map(|value| value.wrapping_sub(self.origin))
    }
    pub fn contains_key(&self, id: &u64) -> bool {
        self.entries.contains_key(id)
    }
    fn insert(&mut self, id: u64, index: usize) {
        #[cfg(test)]
        ROW_REINDEXES.update(|n| n + 1);
        self.entries.insert(id, self.origin.wrapping_add(index));
    }
    fn remove(&mut self, id: &u64) {
        self.entries.remove(id);
    }
}

#[derive(Default)]
pub(super) struct Tracker {
    ids: HashMap<usize, u64>,
    order: VecDeque<usize>,
    history: usize,
    pub positions: Positions,
}

struct RowChanges {
    removed: Vec<usize>,
    retained_history: Range<usize>,
    unchanged_positions: usize,
}

impl Tracker {
    pub fn retire(&mut self, address: usize) {
        if let Some(id) = self.ids.remove(&address) {
            self.positions.remove(&id);
        }
    }
    // Retained history is immutable between structural changes. Reconcile only
    // the newly historical/live tail; a logical origin makes eviction O(1) per row.
    fn sync(
        &mut self,
        history: usize,
        rows: usize,
        mut address: impl FnMut(usize) -> usize,
        next_id: &mut u64,
    ) -> RowChanges {
        let first = address(0);
        let dropped = self.ids.get(&first).and_then(|id| self.positions.get(id));
        let mut removed = Vec::new();
        let stable = if let Some(dropped) = dropped {
            for _ in 0..dropped {
                if let Some(old) = self.order.pop_front() {
                    self.retire(old);
                    removed.push(old);
                }
            }
            self.positions.origin = self.positions.origin.wrapping_add(dropped);
            self.history.saturating_sub(dropped).min(history)
        } else {
            0
        };
        let dropped = dropped.unwrap_or(0);
        // In-place edits preserve the live row identities, but only history
        // is immutable for search. A retired row can reuse its old address.
        let mut unchanged = stable;
        if self.ids.len() == self.order.len() {
            let shared = self.order.len().min(history + rows);
            while unchanged < shared && self.order[unchanged] == address(unchanged) {
                unchanged += 1;
            }
        }
        let previous: HashMap<_, _> = self
            .order
            .drain(unchanged..)
            .enumerate()
            .map(|(index, old)| {
                let id = self.ids.remove(&old);
                if let Some(id) = id {
                    self.positions.remove(&id);
                }
                (old, (id, unchanged + index + dropped))
            })
            .collect();
        for index in unchanged..history + rows {
            let current = if index == 0 { first } else { address(index) };
            let id = previous
                .get(&current)
                .filter(|(_, before)| index <= *before)
                .and_then(|(id, _)| *id)
                .unwrap_or_else(|| {
                    *next_id = next_id.wrapping_add(1);
                    *next_id
                });
            self.ids.insert(current, id);
            self.positions.insert(id, index);
            self.order.push_back(current);
        }
        removed.extend(previous.keys().copied());
        removed.retain(|address| !self.ids.contains_key(address));
        self.history = history;
        self.shrink_excess();
        RowChanges {
            removed,
            retained_history: dropped..dropped + stable,
            unchanged_positions: if dropped == 0 { unchanged } else { 0 },
        }
    }
    pub fn reset(&mut self, addresses: impl Iterator<Item = usize>, next_id: &mut u64) {
        *self = Self::default();
        for address in addresses {
            *next_id = next_id.wrapping_add(1);
            self.ids.insert(address, *next_id);
            self.positions.insert(*next_id, self.order.len());
            self.order.push_back(address);
        }
    }
    fn shrink_excess(&mut self) {
        let limit = self.order.len().saturating_mul(3).max(64);
        if self.ids.capacity() > limit {
            self.ids.shrink_to_fit();
        }
        if self.positions.entries.capacity() > limit {
            self.positions.entries.shrink_to_fit();
        }
        if self.order.capacity() > limit {
            self.order.shrink_to_fit();
        }
    }
    pub fn clear(&mut self) {
        *self = Self::default();
    }
    pub fn id_at(&self, index: usize) -> Option<u64> {
        self.ids.get(self.order.get(index)?).copied()
    }
}

#[cfg(test)]
mod tracker_tests {
    use super::*;

    #[test]
    fn plain_history_search_uses_columns_directly_even_on_hits() {
        let mut terminal = Terminal::new(100, 5, 100);
        terminal.feed(&b"plain text\r\nanother line\r\n".repeat(40));
        terminal.start_search("text".into(), true);
        assert_eq!(terminal.search_step(100).matches, 40);
        let state = terminal.search.as_ref().unwrap();
        assert!(
            state
                .results
                .iter()
                .all(|hit| hit.start_column == 6 && hit.end_column == 9)
        );
        assert_eq!(
            state.map.capacity(),
            0,
            "plain lines do not need a byte map"
        );
    }

    #[test]
    fn unchanged_selected_word_preserves_highlights_without_reading_its_text_again() {
        let mut terminal = Terminal::new(20, 3, 10);
        terminal.feed(b"word word\r\nother");
        terminal.begin_selection(1, 0, SelectionKind::Word);
        let first = terminal.snapshot();
        assert!(first.lines[0].cells[5].selection_match);
        STAMPED_ROWS.set(0);
        let again = terminal.snapshot();
        assert!(Arc::ptr_eq(&first.lines[0].cells, &again.lines[0].cells));
        assert!(again.lines[0].cells[5].selection_match);
        assert_eq!(STAMPED_ROWS.get(), 0);
        terminal.set_selection_highlight(false);
        assert!(!terminal.snapshot().lines[0].cells[5].selection_match);
    }

    #[test]
    fn dragging_both_ways_restamps_only_the_changed_edges() {
        for (start, end, next) in [(0, 61, 62), (62, 1, 0)] {
            let mut terminal = Terminal::new(16, 64, 100);
            terminal.feed(&b"abcdef\r\n".repeat(63));
            terminal.begin_selection(1, start, SelectionKind::Character);
            terminal.update_selection(4, end);
            for row in [next, end] {
                STAMPED_ROWS.set(0);
                terminal.update_selection(4, row);
                let visits = STAMPED_ROWS.get();
                let text = terminal.selected_text().unwrap();
                assert_eq!(text.lines().count(), usize::from(start.abs_diff(row)) + 1);
                if start < row {
                    assert!(text.starts_with("bcdef\n") && text.ends_with("\nabcde"));
                } else {
                    assert!(text.starts_with("ef\n") && text.ends_with("\nab"));
                }
                assert!(visits <= 4, "drag stamped {visits} rows");
            }
            terminal.feed(b"\x1b[32;1HX");
            assert!(terminal.snapshot().selection_invalidated);
            assert!(terminal.selected_text().is_none());
        }
    }

    #[test]
    fn output_reuses_search_ticks_until_their_rows_move_even_between_search_steps() {
        let mut terminal = Terminal::new(16, 3, 4);
        terminal.feed(b"hit\r\n1\r\nhit\r\n3\r\n4\r\n5");
        let query = terminal.start_search("hit".into(), true);
        assert_eq!(terminal.search_step(30).matches, 2);
        let initial = terminal.snapshot().search_markers.rows;
        for output in [b"\r42%".as_slice(), b"\r\n6"] {
            terminal.feed(output);
            let ticks = terminal.snapshot().search_markers.rows;
            assert!(Arc::ptr_eq(&ticks, &initial));
        }
        terminal.feed(b"\r\n7");
        let moved = terminal.snapshot().search_markers.rows;
        assert_eq!(
            moved.as_ref(),
            &[SearchMarker {
                row: 1,
                line_id: initial[1].line_id
            }]
        );
        assert_eq!(initial[1].row, 2);
        assert!(!terminal.select_search_marker(query, initial[0].line_id));
        assert!(terminal.select_search_marker(query, moved[0].line_id));
        assert_eq!(terminal.snapshot().search_markers.current, Some(1));
    }

    #[test]
    fn sequential_search_slices_index_each_hit_once_and_keep_published_markers() {
        let mut terminal = Terminal::new(16, 3, 300);
        terminal.feed(&b"hit hit\r\n".repeat(200));
        terminal.start_search("hit".into(), true);
        INDEXED_MATCHES.set(0);
        assert_eq!(terminal.search_step(1).matches, 2);
        let first = terminal.snapshot().search_markers;
        while !terminal.search_step(1).complete {}
        assert_eq!(first.rows.len(), 1);
        let snapshot = terminal.snapshot();
        assert_eq!(snapshot.search_markers.rows.len(), 200);
        assert_eq!(snapshot.search_markers.rows[199].row, 199);
        assert_eq!(terminal.search_results().len(), 400);
        assert_eq!(INDEXED_MATCHES.get(), 400);
    }

    #[test]
    fn in_place_echo_keeps_row_positions_without_reindexing() {
        let mut terminal = Terminal::new(20, 100, 100);
        terminal.feed(b"header\x1b[100;1Hprogress");
        let before = terminal.snapshot();
        ROW_REINDEXES.set(0);
        terminal.feed(b"\r42%");
        let after = terminal.snapshot();
        assert_eq!(after.lines[99].cells[2].text, "%");
        assert!(
            before
                .lines
                .iter()
                .zip(&after.lines)
                .all(|(a, b)| a.id == b.id)
        );
        assert_eq!(ROW_REINDEXES.get(), 0);
        terminal.feed(b"\r\nnext");
        let scrolled = terminal.snapshot();
        assert_eq!(scrolled.lines[98].id, after.lines[99].id);
        assert_ne!(scrolled.lines[99].id, after.lines[99].id);
    }

    #[test]
    fn ordinary_output_updates_only_the_changed_tail_of_history() {
        let mut tracker = Tracker::default();
        let mut next = 0;
        tracker.sync(100, 4, |row| row + 1, &mut next);
        let retained = tracker.id_at(50);
        let mut visits = 0;
        tracker.sync(
            101,
            4,
            |row| {
                visits += 1;
                row + 1
            },
            &mut next,
        );
        assert_eq!(tracker.id_at(50), retained);
        assert!(visits <= 6, "append visited {visits} rows");
        tracker.retire(1);
        visits = 0;
        tracker.sync(
            101,
            4,
            |row| {
                visits += 1;
                row + 2
            },
            &mut next,
        );
        assert_eq!(tracker.id_at(49), retained);
        assert!(visits <= 6, "eviction visited {visits} rows");
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SelectionAnchor {
    pub stamps: VecDeque<RowStamp>,
    pub start: (u64, usize),
    pub end: (u64, usize),
}

impl SelectionAnchor {
    // Both ends can change their column bounds or soft-wrap checks. Only
    // rows strictly inside both ranges are guaranteed to use the same stamp.
    fn retain_interior(
        mut self,
        positions: &Positions,
        first: usize,
        last: usize,
    ) -> Option<(VecDeque<RowStamp>, Range<usize>)> {
        let old = positions.get(&self.start.0)?;
        let start = old.max(first) + 1;
        let end = (old + self.stamps.len() - 1).min(last);
        if start >= end {
            return None;
        }
        self.stamps.truncate(end - old);
        self.stamps.drain(..start - old);
        Some((self.stamps, start..end))
    }
}

pub(super) enum SelectionOrigin {
    Boundary {
        anchor: SelectionAnchor,
        pressed: (u64, usize),
        side: Side,
    },
    Character {
        anchor: SelectionAnchor,
        pressed: (u64, usize),
    },
    Range {
        start: (u64, usize),
        end: (u64, usize),
        pressed: (u64, usize),
    },
}

impl From<&SelectionAnchor> for SelectionOrigin {
    fn from(anchor: &SelectionAnchor) -> Self {
        Self::Range {
            start: anchor.start,
            end: anchor.end,
            pressed: anchor.start,
        }
    }
}

/// Only the first key chooses an edge of the viewport. Later keys move
/// relative to that match, even if the scanner has not reached it yet.
#[derive(Clone, Copy, Default)]
pub struct SearchSteps {
    first_backwards: Option<bool>,
    steps: i32,
}

impl SearchSteps {
    pub fn push(&mut self, backwards: bool) {
        self.first_backwards.get_or_insert(backwards);
        self.steps = self.steps.saturating_add(if backwards { -1 } else { 1 });
    }

    /// Without a current match, enter from the first or past-the-last index
    /// of the viewed region. Only completed scans may wrap around.
    pub fn destination(
        self,
        current: Option<usize>,
        count: usize,
        complete: bool,
        boundary: impl FnOnce(bool) -> Option<usize>,
    ) -> Option<usize> {
        let backwards = self.first_backwards?;
        if count == 0 {
            return None;
        }
        let origin = match current {
            Some(index) => index as i64,
            None => boundary(backwards)? as i64 - i64::from(!backwards),
        };
        let destination = origin + i64::from(self.steps);
        if !complete && !(0..count as i64).contains(&destination) {
            return None;
        }
        Some(destination.rem_euclid(count as i64) as usize)
    }
}

#[derive(PartialEq, Eq)]
enum ResultCoverage {
    Prefix,
    Restoring,
    Complete,
}

pub(super) struct SearchState {
    pub status: SearchStatus,
    pub results: Vec<SearchMatch>,
    by_row: HashMap<u64, Range<usize>>,
    marker_rows: Vec<SearchMarker>,
    published_markers: OnceLock<Arc<[SearchMarker]>>,
    pub watermark: Vec<u64>,
    pub cursor: usize,
    pub pending: String,
    // Row slot and inclusive columns, only for nontrivial byte-to-cell mappings.
    map: Vec<(usize, usize, usize)>,
    pub pending_rows: Vec<RowStamp>,
    pub matcher: Option<Regex>,
    pub scanned: HashMap<u64, u64>,
    // History present at the start of the pass and still immutable. Rows
    // scrolled off the live screen since then may have changed before scrolling.
    stable_history: usize,
    // Prefix with the same row IDs at the same indices since validation.
    // In-place edits invalidate matches but leave scrollbar positions intact.
    unchanged_positions: usize,
    pub dirty: bool,
    validated_content_version: Option<u64>,
    result_keys: HashSet<SearchKey>,
    result_bytes: usize,
    row_limit_reached: bool,
    coverage: ResultCoverage,
    pending_navigation: SearchSteps,
}
impl SearchState {
    fn new(id: u64, mut query: String, case_sensitive: bool, scope: SearchScope) -> Self {
        let oversized = query.len() > MAX_QUERY_BYTES;
        if oversized {
            let mut end = MAX_QUERY_BYTES;
            while !query.is_char_boundary(end) {
                end -= 1;
            }
            // Do not retain an arbitrarily large String capacity or search a
            // silently truncated query. Status keeps only a bounded preview.
            query = query[..end].to_owned();
        }
        let searchable = !oversized && !query.is_empty() && !query.contains(['\n', '\r']);
        // Escape the literal query and let Unicode simple case folding handle
        // equivalences such as Σ/σ/ς. Keep compilation and cache sizes bounded.
        let matcher = searchable
            .then(|| {
                RegexBuilder::new(&regex::escape(&query))
                    .case_insensitive(!case_sensitive)
                    .size_limit(MAX_MATCHER_BYTES)
                    .dfa_size_limit(MAX_MATCHER_BYTES)
                    .build()
                    .ok()
            })
            .flatten();
        let truncated = oversized || (searchable && matcher.is_none());
        Self {
            status: SearchStatus {
                query_id: id,
                query,
                case_sensitive,
                scope,
                complete: matcher.is_none(),
                truncated,
                ..Default::default()
            },
            results: Vec::new(),
            by_row: HashMap::new(),
            marker_rows: Vec::new(),
            published_markers: OnceLock::new(),
            watermark: Vec::new(),
            cursor: 0,
            pending: String::new(),
            map: Vec::new(),
            pending_rows: Vec::new(),
            matcher,
            scanned: HashMap::new(),
            stable_history: 0,
            unchanged_positions: usize::MAX,
            dirty: false,
            validated_content_version: None,
            result_keys: HashSet::new(),
            result_bytes: 0,
            row_limit_reached: false,
            coverage: ResultCoverage::Prefix,
            pending_navigation: SearchSteps::default(),
        }
    }
    fn reconcile_rows(&mut self, changes: &RowChanges) {
        let retained = &changes.retained_history;
        self.stable_history = self
            .stable_history
            .min(retained.end)
            .saturating_sub(retained.start);
        self.unchanged_positions = self.unchanged_positions.min(changes.unchanged_positions);
        if self
            .marker_rows
            .last()
            .is_some_and(|m| m.row >= changes.unchanged_positions)
        {
            self.published_markers.take();
        }
    }

    fn markers(&self, positions: &Positions) -> Arc<[SearchMarker]> {
        self.published_markers
            .get_or_init(|| {
                let split = self
                    .marker_rows
                    .partition_point(|m| m.row < self.unchanged_positions);
                if split == self.marker_rows.len() {
                    return self.marker_rows.as_slice().into();
                }
                // A paint can precede the next search step, especially for capped
                // searches. Resolve each affected line once, regardless of hit count.
                let mut rows = Vec::with_capacity(self.marker_rows.len());
                rows.extend_from_slice(&self.marker_rows[..split]);
                rows.extend(self.marker_rows[split..].iter().filter_map(|m| {
                    let row = positions.get(&m.line_id)?;
                    Some(SearchMarker { row, ..*m })
                }));
                rows[split..].sort_unstable_by_key(|m| m.row);
                rows.into()
            })
            .clone()
    }

    fn index_results(&mut self, positions: &Positions, start: usize) {
        if start == 0 {
            self.by_row.clear();
            self.marker_rows.clear();
        }
        self.published_markers.take();
        for (index, item) in self.results.iter().enumerate().skip(start) {
            #[cfg(test)]
            INDEXED_MATCHES.update(|n| n + 1);
            for stamp in &item.rows {
                self.by_row.entry(stamp.id).or_insert(index..index).end = index + 1;
            }
        }
        Self::append_markers(&mut self.marker_rows, &self.results[start..], positions);
    }

    fn append_markers(
        rows: &mut Vec<SearchMarker>,
        matches: &[SearchMatch],
        positions: &Positions,
    ) {
        for item in matches {
            let line_id = item.rows[0].id;
            if let Some(row) = positions.get(&line_id) {
                let marker = SearchMarker { row, line_id };
                if rows.last() != Some(&marker) {
                    rows.push(marker);
                }
            }
        }
    }

    // Only the new suffix and its boundary need checking for an ordered scan.
    // Reflow, overlapping matches or edits above the tail require a full merge.
    fn can_append(&self, retained: usize, positions: &Positions) -> bool {
        self.results[retained.saturating_sub(1)..]
            .windows(2)
            .all(|pair| {
                let (_, _, last, end) = pair[0].key();
                let (first, start, _, _) = pair[1].key();
                (positions.get(&last), end) < (positions.get(&first), start)
            })
    }

    fn collect_matches(&mut self) -> usize {
        let mut consumed = 0;
        if !self.pending.is_empty()
            && let Some(matcher) = &self.matcher
        {
            for found in matcher.find_iter(&self.pending) {
                consumed = found.end();
                let (first, start_column, last, end_column) = if self.map.is_empty() {
                    (0, found.start(), 0, found.end() - 1)
                } else {
                    let (first, start, _) = self.map[found.start()];
                    let (last, _, end) = self.map[found.end() - 1];
                    (first, start, last, end)
                };
                let key = (
                    self.pending_rows[first].id,
                    start_column,
                    self.pending_rows[last].id,
                    end_column,
                );
                if self.result_keys.contains(&key) {
                    continue;
                }
                let charge = std::mem::size_of::<SearchMatch>()
                    + (last - first + 1) * std::mem::size_of::<RowStamp>()
                    + 64;
                if self.results.len() >= MAX_SEARCH_RESULTS
                    || self.result_bytes + charge > MAX_RESULT_BYTES
                {
                    self.status.truncated = true;
                    break;
                }
                let candidate = SearchMatch {
                    query_id: self.status.query_id,
                    start_column,
                    end_column,
                    rows: self.pending_rows[first..=last].to_vec(),
                };
                self.result_bytes += candidate.charge();
                self.result_keys.insert(key);
                self.results.push(candidate);
            }
        }
        consumed
    }

    fn continue_logical_line(&mut self) {
        let consumed = self.collect_matches();
        // Literal matching with Unicode simple folding consumes one scalar per
        // query scalar. Keep at most N-1 unmatched scalars across the boundary.
        let overlap = self.status.query.chars().count().saturating_sub(1);
        let split = self
            .pending
            .char_indices()
            .rev()
            .nth(overlap)
            .map_or(0, |(offset, ch)| offset + ch.len_utf8())
            .max(consumed);
        self.pending.drain(..split);
        self.map.drain(..split);
        let rows = self
            .map
            .first()
            .map_or(self.pending_rows.len() - 1, |pos| pos.0);
        self.pending_rows.drain(..rows);
        for (slot, _, _) in &mut self.map {
            *slot -= rows;
        }
    }

    fn finish_logical_line(&mut self) {
        self.collect_matches();
        self.pending.clear();
        self.map.clear();
        self.pending_rows.clear();
    }
}

#[derive(Default)]
pub(super) enum SearchNavigation {
    #[default]
    Closed,
    Searching(SearchPosition),
    Restoring(SearchPosition),
}

/// The row identity survives output that changes its distance from the bottom.
#[derive(Clone, Copy)]
pub(super) struct SearchPosition {
    pub(super) row: Option<u64>,
    fraction: f64,
    evicted: bool,
    new_output: bool,
}

// Search and copy must agree about which characters occupy each column.
fn append_visible_cell(text: &mut String, cell: &Cell) {
    if cell
        .flags
        .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
    {
        return;
    }
    if cell.flags.contains(Flags::HIDDEN) {
        text.push(' ');
        return;
    }
    // Alacritty stores a marker in the first tab cell and spaces in the rest.
    text.push(if cell.c == '\t' { ' ' } else { cell.c });
    text.extend(cell.zerowidth().unwrap_or_default());
}

impl Terminal {
    pub(super) fn note_output(&mut self) {
        if self.term.grid().display_offset() > 0 {
            self.new_output = true;
        }
        if let SearchNavigation::Searching(position) | SearchNavigation::Restoring(position) =
            &mut self.search_navigation
        {
            position.new_output |= position.row.is_some();
        }
    }

    pub(crate) fn begin_search_navigation(&mut self) {
        // A retained run can be revisited many times during one Find.
        let position = match self.search_navigation {
            SearchNavigation::Searching(position) | SearchNavigation::Restoring(position) => {
                position
            }
            SearchNavigation::Closed => SearchPosition {
                row: self.viewport_anchor,
                fraction: self.scroll_fraction,
                evicted: self.viewport_evicted,
                new_output: self.new_output,
            },
        };
        self.search_navigation = SearchNavigation::Searching(position);
    }

    pub(crate) fn finish_search_navigation(&mut self, restore_position: bool) {
        self.cancel_search();
        if let SearchNavigation::Searching(position) = self.search_navigation {
            self.search_navigation = SearchNavigation::Closed;
            if restore_position {
                self.search_navigation = SearchNavigation::Restoring(position);
                self.restore_viewport();
            }
        }
    }

    pub(crate) fn cancel_search_navigation(&mut self) {
        // Keep the query, selected match and scan progress. Only discard the jump.
        if let Some(search) = &mut self.search {
            search.pending_navigation = SearchSteps::default();
        }
    }

    pub(super) fn finish_history_scroll(&mut self) {
        self.cancel_search_navigation();
        self.shell.snapshot.focused_command = None;
        self.shell.snapshot.command_unavailable = None;
        self.viewport_evicted = false;
        self.anchor_viewport();
        self.version = self.version.wrapping_add(1);
    }

    pub(super) fn anchor_viewport(&mut self) {
        if self.is_alternate() {
            return;
        }
        let grid = self.term.grid();
        if grid.display_offset() == 0 {
            self.scroll_fraction = 0.;
            self.new_output = false;
        }
        self.viewport_anchor = (grid.display_offset() > 0)
            .then(|| {
                self.main_tracker
                    .id_at(grid.history_size() - grid.display_offset())
            })
            .flatten();
    }
    pub(super) fn restore_viewport(&mut self) {
        if self.is_alternate() {
            return;
        }
        // The primary grid is inaccessible while a full-screen program owns
        // the alternate grid. Apply a pending return on the first main frame.
        if let SearchNavigation::Restoring(position) = self.search_navigation {
            self.search_navigation = SearchNavigation::Closed;
            if position.row.is_none() {
                self.scroll_to_bottom();
                return;
            }
            self.viewport_anchor = position.row;
            self.scroll_fraction = position.fraction;
            self.viewport_evicted = position.evicted;
            self.new_output = position.new_output;
        }
        let Some(id) = self.viewport_anchor else {
            self.anchor_viewport();
            return;
        };
        let history = self.term.grid().history_size();
        if let Some(index) = self.main_tracker.positions.get(&id) {
            let offset = history.saturating_sub(index);
            let delta = offset as i64 - self.term.grid().display_offset() as i64;
            self.term.scroll_display(Scroll::Delta(
                delta.clamp(i32::MIN as i64, i32::MAX as i64) as i32
            ));
        } else {
            self.term.scroll_display(Scroll::Top);
            self.viewport_evicted = true;
            self.scroll_fraction = 0.;
            // Keep the earliest content anchored, including when all history was
            // removed. A later append must not silently resume following output.
            self.viewport_anchor = self.main_tracker.id_at(0);
        }
    }
    pub(super) fn tracker(&self) -> &Tracker {
        if self.is_alternate() {
            &self.alt_tracker
        } else {
            &self.main_tracker
        }
    }
    pub(super) fn reconcile_rows(&mut self) {
        self.blocks.invalidate_layout();
        let grid = self.term.grid();
        let tracker = if self.is_alternate() {
            &mut self.alt_tracker
        } else {
            &mut self.main_tracker
        };
        let changes = tracker.sync(
            grid.history_size(),
            grid.screen_lines(),
            |index| {
                super::timestamps::address(grid, Line(index as i32 - grid.history_size() as i32))
            },
            &mut self.next_row_id,
        );
        if !self.is_alternate() {
            if let Some(search) = &mut self.search {
                search.reconcile_rows(&changes);
            }
            for address in changes.removed {
                self.line_times.retire(address);
            }
        }
    }

    pub(super) fn reset_rows(&mut self) {
        self.blocks.invalidate_layout();
        let alternate = self.is_alternate();
        let grid = self.term.grid();
        let addresses = (grid.topmost_line().0..=grid.bottommost_line().0)
            .map(|line| &grid[Point::new(Line(line), Column(0))] as *const _ as usize);
        if alternate {
            self.main_tracker.clear();
            self.alt_tracker.reset(addresses, &mut self.next_row_id);
        } else {
            self.alt_tracker.clear();
            self.main_tracker.reset(addresses, &mut self.next_row_id);
        }
    }
    pub(super) fn row_stamp(&self, index: usize) -> Option<RowStamp> {
        self.range_stamp(index, 0, self.size.columns as usize - 1, true)
    }
    fn range_stamp(
        &self,
        index: usize,
        start_column: usize,
        end_column: usize,
        check_wrap: bool,
    ) -> Option<RowStamp> {
        let id = self.tracker().id_at(index)?;
        let line = Line(index as i32 - self.term.grid().history_size() as i32);
        if line < self.term.grid().topmost_line() || line > self.term.grid().bottommost_line() {
            return None;
        }
        #[cfg(test)]
        STAMPED_ROWS.update(|n| n + 1);
        // A content fingerprint is always checked at use time, never merely a global version.
        let mut hash = 0xcbf29ce484222325u64;
        for col in start_column..=end_column {
            let cell = &self.term.grid()[Point::new(line, Column(col))];
            for n in std::iter::once(cell.c as u32)
                .chain(
                    cell.zerowidth()
                        .unwrap_or_default()
                        .iter()
                        .map(|&c| c as u32),
                )
                .chain(std::iter::once((cell.flags - Flags::WRAPLINE).bits() as u32))
            {
                hash ^= n as u64;
                hash = hash.wrapping_mul(0x100000001b3);
            }
        }
        if check_wrap {
            hash ^= u64::from(
                self.term.grid()[Point::new(line, Column(self.size.columns as usize - 1))]
                    .flags
                    .contains(Flags::WRAPLINE),
            );
            hash = hash.wrapping_mul(0x100000001b3);
        }
        // Erasing an emitted space changes its meaning even when its grid cell
        // remains identical to padding. Appends beyond the stamped range do not.
        hash ^= self
            .selection_columns(line)
            .clamp(start_column, end_column + 1) as u64;
        hash = hash.wrapping_mul(0x100000001b3);
        Some(RowStamp {
            id,
            fingerprint: hash,
            start_column,
            end_column,
            check_wrap,
        })
    }
    pub(super) fn stamp_valid(&self, stamp: RowStamp) -> bool {
        self.tracker().positions.get(&stamp.id).and_then(|i| {
            self.range_stamp(i, stamp.start_column, stamp.end_column, stamp.check_wrap)
        }) == Some(stamp)
    }
    pub(super) fn point_for(&self, id: u64, column: usize) -> Option<Point> {
        let index = self.tracker().positions.get(&id)?;
        Some(Point::new(
            Line(index as i32 - self.term.grid().history_size() as i32),
            Column(column.min(self.size.columns as usize - 1)),
        ))
    }
    fn viewport_point(&self, column: u16, row: u16) -> Point {
        let viewport = self.viewport();
        Point::new(
            viewport
                .lines
                .get(usize::from(row).min(viewport.lines.len().saturating_sub(1)))
                .copied()
                .unwrap_or(self.term.grid().bottommost_line()),
            Column(column.min(self.size.columns - 1) as usize),
        )
    }
    pub(super) fn selection_anchor(&self, selection: &Selection) -> Option<SelectionAnchor> {
        let (start, end) = self.selection_range(selection)?;
        self.anchor_between(start, end)
    }

    pub(super) fn content_selection_anchor(
        &self,
        selection: &Selection,
    ) -> Option<SelectionAnchor> {
        self.drag_anchor(selection, None)
    }

    fn drag_anchor(
        &self,
        selection: &Selection,
        previous: Option<SelectionAnchor>,
    ) -> Option<SelectionAnchor> {
        let (start, end) = self.selection_range(selection)?;
        let (start, end) = self.clip_selection(start, end)?;
        self.build_anchor(start, end, previous)
    }

    fn selection_range(&self, selection: &Selection) -> Option<(Point, Point)> {
        let mut range = selection.to_range(&self.term)?;
        range.start = self.term.expand_wide(range.start, Direction::Left);
        range.end = self.term.expand_wide(range.end, Direction::Right);
        Some((range.start, range.end))
    }

    fn anchor_between(&self, start: Point, end: Point) -> Option<SelectionAnchor> {
        self.build_anchor(start, end, None)
    }

    fn build_anchor(
        &self,
        start: Point,
        end: Point,
        previous: Option<SelectionAnchor>,
    ) -> Option<SelectionAnchor> {
        let history = self.term.grid().history_size() as i32;
        let first = (start.line.0 + history) as usize;
        let last = (end.line.0 + history) as usize;
        let (mut stamps, kept) = previous
            .and_then(|a| a.retain_interior(&self.tracker().positions, first, last))
            .unwrap_or_else(|| (VecDeque::with_capacity(last - first + 1), first..first));
        let stamp = |i| {
            self.range_stamp(
                i,
                if i == first { start.column.0 } else { 0 },
                if i == last {
                    end.column.0
                } else {
                    self.size.columns as usize - 1
                },
                i < last,
            )
        };
        for i in (first..kept.start).rev() {
            stamps.push_front(stamp(i)?);
        }
        for i in kept.end..=last {
            stamps.push_back(stamp(i)?);
        }
        Some(SelectionAnchor {
            start: (stamps.front()?.id, start.column.0),
            end: (stamps.back()?.id, end.column.0),
            stamps,
        })
    }

    fn update_drag_range(&mut self, selection: Selection) {
        // Output and resize already validate or replace the active range.
        // A pointer move changes the endpoints without mutating the grid.
        let previous = self.selection_anchor.take();
        self.selection_anchor = self.drag_anchor(&selection, previous);
        self.term.selection = Some(selection);
        self.version = self.version.wrapping_add(1);
    }
    pub fn begin_selection(&mut self, column: u16, row: u16, kind: SelectionKind) {
        let point = self.viewport_point(column, row);
        if kind == SelectionKind::Character {
            self.prepare_selection(point);
            return;
        }
        if kind == SelectionKind::Enclosed {
            match self.enclosed_range(point) {
                Some(super::enclosed::Enclosure::Empty) => {
                    self.clear_selection();
                    return;
                }
                Some(super::enclosed::Enclosure::Content(start, end)) => {
                    let mut selection = Selection::new(SelectionType::Simple, start, Side::Left);
                    selection.update(end, Side::Right);
                    self.selection_anchor = self.content_selection_anchor(&selection);
                    self.selection_origin =
                        self.selection_anchor.as_ref().map(SelectionOrigin::from);
                    // Mouse-up on the pressed delimiter must not add it back to the copy.
                    let pressed_point = self.tracked_point(point);
                    if let (Some(SelectionOrigin::Range { pressed, .. }), Some(point)) =
                        (&mut self.selection_origin, pressed_point)
                    {
                        *pressed = point;
                    }
                    self.selection_kind = Some(kind);
                    self.term.selection = Some(selection);
                    self.selection_invalidated = false;
                    self.version = self.version.wrapping_add(1);
                    return;
                }
                None => return self.begin_selection(column, row, SelectionKind::Word),
            }
        }
        let ty = match kind {
            SelectionKind::Character | SelectionKind::CommandBlock { .. } => SelectionType::Simple,
            SelectionKind::Word | SelectionKind::Enclosed => SelectionType::Semantic,
            SelectionKind::Line => SelectionType::Lines,
        };
        let mut selection = Selection::new(ty, point, Side::Left);
        selection.update(point, Side::Right);
        // Upstream line selection crosses soft wraps; the product's triple click is a visual row.
        if kind == SelectionKind::Line {
            selection = Selection::new(
                SelectionType::Simple,
                Point::new(point.line, Column(0)),
                Side::Left,
            );
            selection.update(
                Point::new(point.line, Column(self.size.columns as usize - 1)),
                Side::Right,
            );
        }
        self.selection_anchor = self.content_selection_anchor(&selection);
        self.selection_kind = Some(kind);
        self.selection_origin = self.selection_anchor.as_ref().map(SelectionOrigin::from);
        self.term.selection = Some(selection);
        self.selection_invalidated = false;
        self.version = self.version.wrapping_add(1);
    }

    pub fn begin_selection_at(
        &mut self,
        position: SelectionPoint,
        kind: SelectionKind,
        extend: bool,
    ) {
        if extend && self.extend_selection_at(position) {
            return;
        }
        self.begin_selection(position.column, position.row, kind);
        if kind == SelectionKind::Character
            && let Some(SelectionOrigin::Character { anchor, pressed }) =
                self.selection_origin.take()
        {
            self.selection_origin = Some(SelectionOrigin::Boundary {
                anchor,
                pressed,
                side: position.side.side(),
            });
        }
    }

    pub fn update_selection_at(&mut self, position: SelectionPoint) {
        let point = self.viewport_point(position.column, position.row);
        self.update_selection_to(point, position.side.side());
    }

    pub fn drag_selection(&mut self, pointer: SelectionPointer) {
        let row = pointer.row_index(self.scroll_fraction as f32);
        let line = self.viewport_point(0, row).line;
        let cells = &self.term.grid()[line];
        let (column, side) = pointer.boundary(self.term.last_column().0, |i| {
            super::content::cell_width(cells[Column(i)].flags)
        });
        self.update_selection_to(Point::new(line, Column(column)), side.side());
    }

    fn extend_selection_at(&mut self, position: SelectionPoint) -> bool {
        let (pressed, side) = match &self.selection_origin {
            Some(
                SelectionOrigin::Boundary { anchor, .. }
                | SelectionOrigin::Character { anchor, .. },
            ) if !self.anchor_valid(anchor, 0) => {
                self.clear_selection();
                return true;
            }
            Some(SelectionOrigin::Boundary { pressed, side, .. }) => (*pressed, *side),
            Some(SelectionOrigin::Character { pressed, .. }) => (*pressed, Side::Left),
            Some(SelectionOrigin::Range { start, .. }) => (*start, Side::Left),
            None => return false,
        };
        let Some(point) = self.point_for(pressed.0, pressed.1) else {
            return false;
        };
        let Some(origin) = self.boundary_origin(point, side) else {
            return false;
        };
        self.selection_origin = Some(origin);
        self.update_selection_at(position);
        true
    }

    fn tracked_point(&self, point: Point) -> Option<(u64, usize)> {
        let index = (point.line.0 + self.term.grid().history_size() as i32) as usize;
        self.tracker().id_at(index).map(|id| (id, point.column.0))
    }

    pub(super) fn boundary_origin(&self, point: Point, side: Side) -> Option<SelectionOrigin> {
        let mut fixed = Selection::new(SelectionType::Simple, point, Side::Left);
        fixed.update(point, Side::Right);
        Some(SelectionOrigin::Boundary {
            anchor: self.selection_anchor(&fixed)?,
            pressed: self.tracked_point(point)?,
            side,
        })
    }

    fn prepare_selection(&mut self, point: Point) {
        self.clear_selection();
        // Retain the pressed cell's identity and content, without publishing a
        // selected range. A click focuses the terminal; only a drag selects.
        let mut selection = Selection::new(SelectionType::Simple, point, Side::Left);
        selection.update(point, Side::Right);
        if let (Some(anchor), Some(pressed)) =
            (self.selection_anchor(&selection), self.tracked_point(point))
        {
            self.selection_origin = Some(SelectionOrigin::Character { anchor, pressed });
        }
    }

    fn update_character_selection(&mut self, point: Point, end_side: Side) -> bool {
        let (anchor, pressed, start_side, precise) = match &self.selection_origin {
            Some(SelectionOrigin::Character { anchor, pressed }) => {
                (anchor, pressed, Side::Left, false)
            }
            Some(SelectionOrigin::Boundary {
                anchor,
                pressed,
                side,
            }) => (anchor, pressed, *side, true),
            _ => return false,
        };
        let Some(origin) = self
            .point_for(pressed.0, pressed.1)
            .filter(|_| self.anchor_valid(anchor, 0))
        else {
            self.clear_selection();
            return true;
        };
        if point == origin
            && (!precise || start_side == end_side)
            && self.selection_anchor.is_none()
        {
            return true;
        }
        let mut selection = Selection::new(SelectionType::Simple, origin, start_side);
        selection.update(point, end_side);
        if !precise {
            selection.include_all();
        }
        self.selection_kind = Some(SelectionKind::Character);
        self.update_drag_range(selection);
        true
    }
    /// Select the retained buffer without materializing its text on the input path.
    pub fn select_all(&mut self) {
        let grid = self.term.grid();
        // Ignore untouched rows below the cursor, but retain output below a
        // repositioned cursor and blank lines already emitted by the shell.
        let last = (grid.cursor.point.line.0..=grid.bottommost_line().0)
            .rev()
            .map(Line)
            .find(|&line| {
                line == grid.cursor.point.line
                    || grid[line].line_length().0 > 0
                    || (!self.is_alternate() && self.line_times.get(grid, line).is_some())
            })
            .unwrap_or(grid.cursor.point.line);
        let mut selection = Selection::new(
            SelectionType::Simple,
            Point::new(grid.topmost_line(), Column(0)),
            Side::Left,
        );
        selection.update(
            Point::new(last, Column(self.size.columns as usize - 1)),
            Side::Right,
        );
        self.selection_anchor = self.content_selection_anchor(&selection);
        self.selection_kind = Some(SelectionKind::Line);
        self.selection_origin = self.selection_anchor.as_ref().map(SelectionOrigin::from);
        self.term.selection = Some(selection);
        self.selection_invalidated = false;
        self.version = self.version.wrapping_add(1);
    }
    pub fn update_selection(&mut self, column: u16, row: u16) {
        let point = self.viewport_point(column, row);
        self.update_selection_to(point, Side::Right);
    }

    fn update_selection_to(&mut self, point: Point, side: Side) {
        if self.update_character_selection(point, side) {
            return;
        }
        if self.selection_anchor.is_none() {
            return;
        }
        if let Some(mut selection) = self.term.selection.take() {
            if self.selection_kind == Some(SelectionKind::Line)
                && let Some(SelectionOrigin::Range { start, .. }) = &self.selection_origin
                && let Some(origin) = self.point_for(start.0, 0)
            {
                let first = origin.line.min(point.line);
                let last = origin.line.max(point.line);
                selection = Selection::new(
                    SelectionType::Simple,
                    Point::new(first, Column(0)),
                    Side::Left,
                );
                selection.update(
                    Point::new(last, Column(self.size.columns as usize - 1)),
                    Side::Right,
                );
            } else if self.selection_kind == Some(SelectionKind::Enclosed)
                && let Some(SelectionOrigin::Range {
                    start,
                    end,
                    pressed,
                }) = &self.selection_origin
                && let (Some(start), Some(end)) = (
                    self.point_for(start.0, start.1),
                    self.point_for(end.0, end.1),
                )
            {
                let pressed = self.point_for(pressed.0, pressed.1);
                let point = if pressed == Some(point) { start } else { point };
                selection = Selection::new(SelectionType::Simple, start.min(point), Side::Left);
                selection.update(end.max(point), Side::Right);
            } else {
                selection.update(point, Side::Right);
                selection.include_all();
            }
            self.update_drag_range(selection);
        }
    }
    pub(super) fn selection_valid(&self, unchanged_prefix: usize) -> bool {
        self.selection_anchor
            .as_ref()
            .is_some_and(|anchor| self.anchor_valid(anchor, unchanged_prefix))
    }

    fn anchor_valid(&self, anchor: &SelectionAnchor, unchanged_prefix: usize) -> bool {
        let positions = &self.tracker().positions;
        let history = self.term.grid().history_size();
        let mut previous = None;
        anchor.stamps.iter().enumerate().all(|(offset, &stamp)| {
            let Some(index) = positions.get(&stamp.id) else {
                return false;
            };
            let adjacent = previous.is_none_or(|p| p + 1 == index);
            previous = Some(index);
            adjacent
                && ((offset < unchanged_prefix && index < history)
                    || self.range_stamp(
                        index,
                        stamp.start_column,
                        stamp.end_column,
                        stamp.check_wrap,
                    ) == Some(stamp))
        })
    }
    pub fn clear_selection(&mut self) {
        self.term.selection = None;
        self.selection_anchor = None;
        self.selection_invalidated = false;
        self.selection_kind = None;
        self.selection_origin = None;
        self.version = self.version.wrapping_add(1);
    }
    pub fn selection_search_query(&self) -> Option<String> {
        const MAX_CHARACTERS: usize = 256;
        const MAX_BYTES: usize = MAX_CHARACTERS * 4;
        let anchor = self.selection_anchor.as_ref()?;
        let first = self.point_for(anchor.start.0, anchor.start.1)?;
        let last = self.point_for(anchor.end.0, anchor.end.1)?;
        // Reject large ranges before walking rows or allocating their text. Wide
        // characters and soft wraps still belong to the same logical query.
        let rows = usize::try_from(last.line.0.checked_sub(first.line.0)?).ok()?;
        let cells = rows
            .checked_mul(usize::from(self.size.columns))?
            .checked_add(last.column.0 + 1)?
            .checked_sub(first.column.0)?;
        if cells > MAX_BYTES {
            return None;
        }
        let text = self.selected_text_bounded(MAX_BYTES)?;
        (text.chars().count() <= MAX_CHARACTERS
            && !text.trim().is_empty()
            && !text.chars().any(char::is_control))
        .then_some(text)
    }

    pub fn selected_text(&self) -> Option<String> {
        self.selected_text_bounded(usize::MAX)
    }

    pub(crate) fn selected_text_bounded(&self, limit: usize) -> Option<String> {
        if !self.selection_valid(0) {
            return None;
        }
        let a = self.selection_anchor.as_ref()?;
        let first = self.point_for(a.start.0, a.start.1)?;
        let last = self.point_for(a.end.0, a.end.1)?;
        let mut text = String::new();
        // Main-screen metadata retains emitted spaces while excluding padding.
        // Full-screen applications retain their existing grid-selection behavior.
        let trim_padding = first.line != last.line
            || matches!(
                self.selection_kind,
                Some(SelectionKind::Line | SelectionKind::CommandBlock { .. })
            );
        let trailing_newline = matches!(
            self.selection_kind,
            Some(SelectionKind::CommandBlock {
                trailing_newline: true
            })
        );
        for line in first.line.0..=last.line.0 {
            let start = if line == first.line.0 {
                first.column.0
            } else {
                0
            };
            let end = if line == last.line.0 {
                last.column.0
            } else {
                self.size.columns as usize - 1
            };
            let end = if !self.is_alternate() {
                (end + 1).min(self.content_columns(Line(line)))
            } else if trim_padding {
                (end + 1).min(self.term.grid()[Line(line)].line_length().0)
            } else {
                end + 1
            };
            let row = self.row_text(Line(line), start..end);
            if row.len() > limit - text.len() {
                return None;
            }
            text.push_str(&row);
            if (line < last.line.0 || trailing_newline)
                && !self.term.grid()[Point::new(Line(line), Column(self.size.columns as usize - 1))]
                    .flags
                    .contains(Flags::WRAPLINE)
            {
                if text.len() == limit {
                    return None;
                }
                text.push('\n');
            }
        }
        Some(text)
    }
    pub(super) fn row_text(&self, line: Line, columns: Range<usize>) -> String {
        let mut text = String::new();
        for col in columns {
            append_visible_cell(&mut text, &self.term.grid()[Point::new(line, Column(col))]);
        }
        text
    }

    pub(super) fn refresh_selection(&mut self, unchanged_prefix: usize) {
        if self.selection_anchor.is_some() && !self.selection_valid(unchanged_prefix) {
            self.clear_selection();
            self.selection_invalidated = true;
        }
    }
    pub(super) fn selection_points(&self) -> Option<(Point, Point)> {
        let anchor = self.selection_anchor.as_ref()?;
        Some((
            self.point_for(anchor.start.0, anchor.start.1)?,
            self.point_for(anchor.end.0, anchor.end.1)?,
        ))
    }
    pub fn start_search(&mut self, query: String, case_sensitive: bool) -> u64 {
        self.start_scoped_search(query, case_sensitive, SearchScope::Session)
    }

    fn search_range(&self, scope: SearchScope) -> Option<Range<usize>> {
        match scope {
            SearchScope::Session => Some(0..self.term.grid().total_lines()),
            SearchScope::Command(id) => self.command_block_range(id),
        }
    }

    fn begin_search_pass(&self, state: &mut SearchState, range: &Range<usize>) {
        let end = range.end.min(range.start + MAX_SEARCH_ROWS);
        // Start at a logical line boundary so matches can straddle the live
        // screen. An already archived command needs no additional scan.
        let mut first = state.stable_history.clamp(range.start, end);
        while first > range.start && first < end && self.row_wrapped(first - 1) {
            first -= 1;
        }
        state.stable_history = self.term.grid().history_size().min(end);
        state.scanned.retain(|id, _| {
            self.main_tracker
                .positions
                .get(id)
                .is_some_and(|i| i >= state.stable_history && i < end)
        });
        // Preserve a fixed list of row identities across budgeted slices.
        state.watermark.clear();
        state
            .watermark
            .extend((first..end).filter_map(|i| self.main_tracker.id_at(i)));
        state.cursor = 0;
        state.dirty = false;
        state.row_limit_reached = end < range.end;
        state.status.complete = state.watermark.is_empty();
        state.status.scanned_rows = first - range.start;
        state.status.total_rows = state.status.scanned_rows + state.watermark.len();
    }

    pub fn start_scoped_search(
        &mut self,
        query: String,
        case_sensitive: bool,
        scope: SearchScope,
    ) -> u64 {
        self.next_query_id = self.next_query_id.wrapping_add(1);
        let mut state = SearchState::new(self.next_query_id, query, case_sensitive, scope);
        if let Some(range) = self.search_range(scope) {
            if !self.is_alternate() && state.matcher.is_some() {
                self.begin_search_pass(&mut state, &range);
            }
        } else {
            state.status.scope_unavailable = true;
        }
        self.search = Some(state);
        self.version = self.version.wrapping_add(1);
        self.next_query_id
    }
    pub fn cancel_search(&mut self) {
        self.search = None;
        self.next_query_id = self.next_query_id.wrapping_add(1);
        self.version = self.version.wrapping_add(1);
    }
    pub fn search_status(&self) -> SearchStatus {
        let mut status = self
            .search
            .as_ref()
            .map(|s| s.status.clone())
            .unwrap_or_default();
        if status.query.is_empty() {
            status.complete = true;
        } else if self
            .search
            .as_ref()
            .is_some_and(|s| s.dirty && s.matcher.is_some() && !s.status.truncated)
        {
            // The actor only schedules incomplete searches. Expose pending
            // refresh work without discarding the current pass's fixed waterline.
            status.complete = false;
        }
        status.paused = self.is_alternate() && !status.query.is_empty();
        status
    }
    pub fn search_results(&self) -> Vec<SearchMatch> {
        self.search
            .as_ref()
            .map(|s| s.results.clone())
            .unwrap_or_default()
    }

    pub(super) fn current_search_points(&self) -> Option<(Point, Point)> {
        let state = self.search.as_ref()?;
        let item = state.results.get(state.status.current?)?;
        if !item.rows.iter().all(|&stamp| self.stamp_valid(stamp)) {
            return None;
        }
        self.search_points(item)
    }

    fn search_points(&self, item: &SearchMatch) -> Option<(Point, Point)> {
        Some((
            self.point_for(item.rows.first()?.id, item.start_column)?,
            self.point_for(item.rows.last()?.id, item.end_column)?,
        ))
    }

    pub(super) fn current_search_visible(&self) -> bool {
        !self.is_alternate()
            && self
                .current_search_points()
                .is_some_and(|(start, end)| self.viewport().overlaps(start.line, end.line))
    }

    pub(super) fn keep_current_search_visible(&mut self) {
        let Some((start, end)) = self.current_search_points() else {
            return;
        };
        let viewport = self.viewport();
        // Resizing must not rewind a reader partway through a long match.
        let visible = if end.line.0 - start.line.0 >= i32::from(self.size.rows) {
            viewport.overlaps(start.line, end.line)
        } else {
            viewport.row(start.line).is_some() && viewport.row(end.line).is_some()
        };
        if !visible {
            self.reveal_search_lines(start.line, end.line);
        }
    }

    pub(super) fn search_after_reflow(&mut self, current: Option<(Point, Point, bool)>) {
        let Some(previous) = self.search.take() else {
            return;
        };
        if previous.matcher.is_none() {
            // A rejected query keeps only a bounded preview. Never search that preview.
            self.search = Some(previous);
            return;
        }
        self.start_scoped_search(
            previous.status.query,
            previous.status.case_sensitive,
            previous.status.scope,
        );
        let restored = current
            .and_then(|(start, end, visible)| Some((self.anchor_between(start, end)?, visible)));
        let Some(state) = &mut self.search else {
            return;
        };
        state.pending_navigation = previous.pending_navigation;
        state.status.current_unavailable =
            previous.status.current_unavailable || previous.status.current.is_some();
        if let Some((anchor, visible)) = restored.filter(|_| !state.status.scope_unavailable) {
            let item = SearchMatch {
                query_id: state.status.query_id,
                start_column: anchor.start.1,
                end_column: anchor.end.1,
                rows: anchor.stamps.into(),
            };
            state.result_bytes = item.charge();
            state.result_keys.insert(item.key());
            state.results.push(item);
            // This restored hit can be anywhere ahead of the scan cursor.
            state.coverage = ResultCoverage::Restoring;
            state.index_results(&self.main_tracker.positions, 0);
            state.status.matches = 1;
            state.status.current = Some(0);
            state.status.current_unavailable = false;
            if visible {
                self.keep_current_search_visible();
            }
        }
    }
    fn retain_valid_results(
        &self,
        state: &mut SearchState,
        scope: &Range<usize>,
        start: usize,
        stable_history: usize,
    ) {
        let mut stamps = HashMap::new();
        let removed = state.results.extract_if(start.., |item| {
            let mut previous = None;
            !item.rows.iter().all(|stamp| {
                let Some(index) = self.main_tracker.positions.get(&stamp.id) else {
                    return false;
                };
                if !scope.contains(&index) || previous.is_some_and(|i| i + 1 != index) {
                    return false;
                }
                previous = Some(index);
                if index < stable_history {
                    return true;
                }
                let current = stamps
                    .entry((
                        stamp.id,
                        stamp.start_column,
                        stamp.end_column,
                        stamp.check_wrap,
                    ))
                    .or_insert_with(|| {
                        self.range_stamp(
                            index,
                            stamp.start_column,
                            stamp.end_column,
                            stamp.check_wrap,
                        )
                    });
                *current == Some(*stamp)
            })
        });
        for item in removed {
            state.result_keys.remove(&item.key());
            state.result_bytes -= item.charge();
            // A row may change back before the next pass reaches it. Its old
            // fingerprint must not suppress rediscovery of the removed match.
            for stamp in item.rows {
                state.scanned.remove(&stamp.id);
                if let Some(index) = self.main_tracker.positions.get(&stamp.id) {
                    state.stable_history = state.stable_history.min(index);
                }
            }
        }
    }
    fn refresh_search_results(&self, state: &mut SearchState, scope: &Range<usize>) -> bool {
        if state.validated_content_version == Some(self.content_version) {
            return false;
        }
        let previous = state.results.len();
        let positions = &self.main_tracker.positions;
        let unchanged = std::mem::replace(&mut state.unchanged_positions, usize::MAX);
        let stable = unchanged.min(state.stable_history);
        let start = if state.status.scope == SearchScope::Session && stable > 0 {
            state.results.partition_point(|item| {
                item.rows
                    .last()
                    .and_then(|stamp| positions.get(&stamp.id))
                    .is_some_and(|row| row < stable)
            })
        } else {
            0
        };
        self.retain_valid_results(state, scope, start, state.stable_history);
        state.validated_content_version = Some(self.content_version);
        state.results.len() != previous
            || state.marker_rows.last().is_some_and(|m| m.row >= unchanged)
    }
    /// Advances at most `max_rows` physical rows; cancellation is replacing the query ID.
    /// Call from the session actor between I/O batches, never while painting.
    pub fn search_step(&mut self, max_rows: usize) -> SearchStatus {
        self.search_step_until(max_rows, None)
    }

    pub(crate) fn search_step_budgeted(
        &mut self,
        max_rows: usize,
        budget: std::time::Duration,
    ) -> SearchStatus {
        self.search_step_until(max_rows, Some(std::time::Instant::now() + budget))
    }

    fn search_step_until(
        &mut self,
        max_rows: usize,
        deadline: Option<std::time::Instant>,
    ) -> SearchStatus {
        if self.is_alternate() {
            return self.search_status();
        }
        let Some(mut state) = self.search.take() else {
            return self.search_status();
        };
        let Some(scope) = self.search_range(state.status.scope) else {
            let mut expired = SearchState::new(
                state.status.query_id,
                state.status.query,
                state.status.case_sensitive,
                state.status.scope,
            );
            expired.status.scope_unavailable = true;
            expired.status.complete = true;
            self.search = Some(expired);
            return self.search_status();
        };
        let current = state
            .status
            .current
            .and_then(|i| state.results.get(i))
            .map(SearchMatch::key);
        let content_changed = self.refresh_search_results(&mut state, &scope);
        let retained_count = state.results.len();
        if state.status.complete
            && state.dirty
            && state.matcher.is_some()
            && !state.status.truncated
        {
            self.begin_search_pass(&mut state, &scope);
        }
        if !state.status.complete && !state.status.truncated {
            let end = (state.cursor + max_rows.clamp(1, 256)).min(state.watermark.len());
            let begin = state.cursor;
            while state.cursor < end {
                if state.cursor > begin
                    && deadline.is_some_and(|end| std::time::Instant::now() >= end)
                {
                    break;
                }
                let id = state.watermark[state.cursor];
                state.cursor += 1;
                let Some(index) = self.main_tracker.positions.get(&id) else {
                    state.finish_logical_line();
                    continue;
                };
                let Some(stamp) = self.row_stamp(index) else {
                    continue;
                };
                if state.pending.is_empty()
                    && !self.row_wrapped(index)
                    && state.scanned.get(&id) == Some(&stamp.fingerprint)
                {
                    continue;
                }

                // Never concatenate rows that ceased to be adjacent during output/eviction.
                if let Some(previous) = state.pending_rows.last()
                    && self
                        .main_tracker
                        .positions
                        .get(&previous.id)
                        .is_none_or(|p| p + 1 != index)
                {
                    state.finish_logical_line();
                }
                self.append_search_row(index, stamp, &mut state);
                if index >= state.stable_history {
                    state.scanned.insert(id, stamp.fingerprint);
                }
                if !self.row_wrapped(index) {
                    state.finish_logical_line();
                }
                if state.status.truncated {
                    break;
                }
            }
            state.status.scanned_rows += state.cursor - begin;
            if state.cursor >= state.watermark.len() {
                state.finish_logical_line();
                state.status.complete = true;
                state.status.truncated |= state.row_limit_reached;
            }
        }
        // A logical line can span slices and include rows changed between them.
        // Validate just the new matches; existing matches share the content revision.
        self.retain_valid_results(&mut state, &scope, retained_count, 0);
        for item in &mut state.results[retained_count..] {
            let last = item.rows.len() - 1;
            for (offset, stamp) in item.rows.iter_mut().enumerate() {
                let index = self.main_tracker.positions.get(&stamp.id).unwrap();
                let start = if offset == 0 { item.start_column } else { 0 };
                let end = if offset == last {
                    item.end_column
                } else {
                    self.size.columns as usize - 1
                };
                let check_wrap = offset < last;
                if stamp.start_column != start
                    || stamp.end_column != end
                    || stamp.check_wrap != check_wrap
                {
                    *stamp = self
                        .range_stamp(index, start, end, check_wrap)
                        .expect("validated match row");
                }
            }
        }
        let positions = &self.main_tracker.positions;
        if content_changed || !state.can_append(retained_count, positions) {
            self.order_results(&mut state, current, retained_count);
        } else if state.results.len() > retained_count {
            state.index_results(positions, retained_count);
        }
        state.status.matches = state.results.len();
        if state.status.truncated {
            state.status.complete = true;
            state.pending.clear();
            state.map.clear();
            state.pending_rows.clear();
        }
        if state.status.complete {
            // Refresh passes keep the previous index usable during live output.
            state.coverage = ResultCoverage::Complete;
        }
        self.resume_navigation(&mut state);
        let status = state.status.clone();
        self.search = Some(state);
        status
    }
    fn row_wrapped(&self, index: usize) -> bool {
        let line = Line(index as i32 - self.term.grid().history_size() as i32);
        self.term.grid()[Point::new(line, Column(self.size.columns as usize - 1))]
            .flags
            .contains(Flags::WRAPLINE)
    }
    fn append_search_row(&self, index: usize, stamp: RowStamp, state: &mut SearchState) {
        const MAX_CELL_BYTES: usize = 4 * (1 + super::MAX_COMBINING);
        let line = Line(index as i32 - self.term.grid().history_size() as i32);
        let columns = self.content_columns(line);
        let mut direct = state.pending_rows.is_empty()
            && !self.row_wraps(line)
            && columns + MAX_CELL_BYTES <= SEARCH_CHUNK_BYTES;
        state.pending_rows.push(stamp);
        for col in 0..columns {
            if state.pending.len() + MAX_CELL_BYTES > SEARCH_CHUNK_BYTES {
                state.continue_logical_line();
            }
            let cell = &self.term.grid()[Point::new(line, Column(col))];
            append_visible_cell(&mut state.pending, cell);
            let end = (col + usize::from(cell.flags.contains(Flags::WIDE_CHAR)))
                .min(self.size.columns as usize - 1);
            // In a single unwrapped row bytes are columns until the first
            // wide, skipped or multibyte cell. Backfill that prefix only then.
            if direct {
                if state.pending.len() == col + 1 && end == col {
                    continue;
                }
                state.map.extend((0..col).map(|i| (0, i, i)));
                direct = false;
            }
            state.map.resize(
                state.pending.len(),
                (state.pending_rows.len() - 1, col, end),
            );
        }
    }
    fn navigation_state(&mut self) -> Option<SearchState> {
        if self.is_alternate() {
            return None;
        }
        let mut state = self.search.take()?;
        let current = state
            .status
            .current
            .and_then(|i| state.results.get(i))
            .map(SearchMatch::key);
        let scope = self.search_range(state.status.scope).unwrap_or_default();
        if self.refresh_search_results(&mut state, &scope) {
            self.order_results(&mut state, current, 0);
        }
        state.status.matches = state.results.len();
        Some(state)
    }

    pub(crate) fn select_search_match(&mut self, query_id: u64, index: usize) -> bool {
        self.select_search_target(query_id, |_| Some(index))
    }

    pub(crate) fn select_search_marker(&mut self, query_id: u64, line_id: u64) -> bool {
        self.select_search_target(query_id, |state| {
            let on_line = |&index: &usize| state.results[index].rows[0].id == line_id;
            state
                .status
                .current
                .filter(on_line)
                .or_else(|| state.by_row.get(&line_id)?.clone().find(on_line))
        })
    }

    fn select_search_target(
        &mut self,
        query_id: u64,
        target: impl FnOnce(&SearchState) -> Option<usize>,
    ) -> bool {
        if self
            .search
            .as_ref()
            .is_none_or(|state| state.status.query_id != query_id)
        {
            return false;
        }
        let Some(mut state) = self.navigation_state() else {
            return false;
        };
        let moved = target(&state).is_some_and(|index| self.reveal_search_match(&mut state, index));
        self.search = Some(state);
        moved
    }

    pub fn search_next(&mut self, backwards: bool) -> bool {
        let Some(mut state) = self.navigation_state() else {
            return false;
        };
        state.pending_navigation.push(backwards);
        let moved = self.resume_navigation(&mut state);
        self.search = Some(state);
        moved
    }

    fn resume_navigation(&mut self, state: &mut SearchState) -> bool {
        if state.coverage == ResultCoverage::Restoring {
            return false;
        }
        if let Some(index) = state.pending_navigation.destination(
            state.status.current,
            state.results.len(),
            state.coverage == ResultCoverage::Complete,
            |backwards| self.search_boundary(state, backwards),
        ) {
            return self.reveal_search_match(state, index);
        }
        if state.status.complete {
            state.pending_navigation = SearchSteps::default();
        }
        false
    }

    fn search_boundary(&self, state: &SearchState, backwards: bool) -> Option<usize> {
        let complete = state.coverage == ResultCoverage::Complete;
        if backwards && !complete {
            // A later match may still start inside the viewport.
            return None;
        }
        let boundary = self.match_boundary(state, &self.viewport(), backwards);
        if boundary == state.results.len() && !complete {
            return None;
        }
        Some(boundary)
    }

    pub(super) fn viewport_matches(&self, viewport: &super::folding::Viewport) -> Range<usize> {
        let Some(state) = self.search.as_ref().filter(|_| !self.is_alternate()) else {
            return 0..0;
        };
        self.match_boundary(state, viewport, false)..self.match_boundary(state, viewport, true)
    }

    fn match_boundary(
        &self,
        state: &SearchState,
        viewport: &super::folding::Viewport,
        backwards: bool,
    ) -> usize {
        let extent = viewport.physical_extent();
        // Matches are in buffer order. Include soft-wrapped hits that overlap
        // the viewport without walking the whole prefix on each scan slice.
        state.results.partition_point(|item| {
            let (row, edge) = if backwards {
                (item.rows.first(), extent.end)
            } else {
                (item.rows.last(), extent.start)
            };
            row.and_then(|row| self.main_tracker.positions.get(&row.id))
                .is_some_and(|index| index < edge)
        })
    }

    fn reveal_search_match(&mut self, state: &mut SearchState, index: usize) -> bool {
        let Some((start, end)) = state
            .results
            .get(index)
            .and_then(|item| self.search_points(item))
        else {
            return false;
        };
        state.pending_navigation = SearchSteps::default();
        state.status.current = Some(index);
        state.status.current_unavailable = false;
        self.reveal_search_lines(start.line, end.line);
        self.viewport_evicted = false;
        self.version = self.version.wrapping_add(1);
        true
    }

    fn order_results(
        &self,
        state: &mut SearchState,
        current: Option<SearchKey>,
        retained_count: usize,
    ) {
        // Appending/replacing text can discover an earlier match after later ones.
        // Navigation follows buffer order and retains its selected match identity.
        state.results.sort_unstable_by_key(|item| {
            (
                self.main_tracker.positions.get(&item.rows[0].id).unwrap(),
                item.start_column,
                item.end_column,
            )
        });
        if retained_count > 0 && state.results.len() > retained_count {
            // An earlier match can mask a still-valid one after an edit.
            // Keep the same non-overlapping results as a fresh literal scan.
            let positions = &self.main_tracker.positions;
            let mut previous_end = None;
            state.results.retain(|item| {
                let (start, first, end, last) = item.key();
                if previous_end.is_some_and(|point| (positions.get(&start), first) <= point) {
                    state.result_keys.remove(&item.key());
                    state.result_bytes -= item.charge();
                    return false;
                }
                previous_end = Some((positions.get(&end), last));
                true
            });
        }
        state.index_results(&self.main_tracker.positions, 0);
        state.status.current =
            current.and_then(|key| state.results.iter().position(|m| m.key() == key));
        state.status.current_unavailable |= current.is_some() && state.status.current.is_none();
    }
    pub(super) fn search_markers(&self, viewport: &super::folding::Viewport) -> SearchMarkers {
        let Some(state) = self.search.as_ref().filter(|state| {
            !self.is_alternate() && !state.results.is_empty() && viewport.history > 0
        }) else {
            return SearchMarkers::default();
        };
        let positions = &self.main_tracker.positions;
        let rows = state.markers(positions);
        let current = state
            .status
            .current
            .and_then(|index| state.results.get(index))
            .and_then(|item| positions.get(&item.rows[0].id));
        viewport.project_search_markers(rows, current)
    }

    pub(super) fn search_visible_marks(
        &self,
        viewport: &super::folding::Viewport,
    ) -> Option<Vec<Vec<Option<SearchHighlight>>>> {
        if self.is_alternate() {
            return None;
        }
        let state = self.search.as_ref()?;
        if state.results.is_empty() {
            return None;
        }
        let columns = self.size.columns as usize;
        let grid = self.term.grid();
        // Index by retained row ID: still valid if output arrives between a
        // search step and a paint, or if folds hide intervening physical rows.
        let mut ranges: Vec<_> = viewport
            .lines
            .iter()
            .filter_map(|line| {
                let id = self
                    .main_tracker
                    .id_at((grid.history_size() as i32 + line.0) as usize)?;
                state.by_row.get(&id).cloned()
            })
            .collect();
        if ranges.is_empty() {
            return None;
        }
        let mut marks = vec![Vec::new(); viewport.lines.len()];
        ranges.sort_unstable_by_key(|range| range.start);
        let mut end = 0;
        let candidates = ranges.into_iter().flat_map(|range| {
            let start = range.start.max(end);
            end = end.max(range.end);
            start..range.end
        });
        let mut stamps = HashMap::new();
        for match_index in candidates {
            let item = &state.results[match_index];
            #[cfg(test)]
            MARK_CANDIDATES.set(MARK_CANDIDATES.get() + 1);
            let mut previous = None;
            let valid = state.validated_content_version == Some(self.content_version)
                || item.rows.iter().all(|stamp| {
                    let Some(index) = self.main_tracker.positions.get(&stamp.id) else {
                        return false;
                    };
                    if previous.is_some_and(|p| p + 1 != index) {
                        return false;
                    }
                    previous = Some(index);
                    let current = stamps
                        .entry((
                            stamp.id,
                            stamp.start_column,
                            stamp.end_column,
                            stamp.check_wrap,
                        ))
                        .or_insert_with(|| {
                            self.main_tracker.positions.get(&stamp.id).and_then(|i| {
                                self.range_stamp(
                                    i,
                                    stamp.start_column,
                                    stamp.end_column,
                                    stamp.check_wrap,
                                )
                            })
                        });
                    *current == Some(*stamp)
                });
            if !valid {
                continue;
            }
            for (offset, stamp) in item.rows.iter().enumerate() {
                let Some(index) = self.main_tracker.positions.get(&stamp.id) else {
                    continue;
                };
                let Some(row) = viewport.row(Line(index as i32 - grid.history_size() as i32))
                else {
                    continue;
                };
                let start = if offset == 0 { item.start_column } else { 0 };
                let end = if offset + 1 == item.rows.len() {
                    item.end_column
                } else {
                    self.size.columns as usize - 1
                };
                let row_marks = &mut marks[row];
                row_marks.resize(columns, None);
                let highlight = if state.status.current == Some(match_index) {
                    SearchHighlight::Current
                } else {
                    SearchHighlight::Match
                };
                row_marks[start..=end].fill(Some(highlight));
            }
        }
        Some(marks)
    }
}

#[cfg(test)]
mod visible_search_tests {
    use super::*;

    #[test]
    fn search_highlights_inspect_only_matches_on_displayed_rows() {
        let mut term = Terminal::new(20, 4, 100);
        term.feed("found found\r\n".repeat(64).as_bytes());
        term.start_search("found".into(), true);
        while !term.search_step(128).complete {}
        assert_eq!(term.search_status().matches, 128);
        for delta in [0, 11, -3] {
            term.scroll(delta);
            MARK_CANDIDATES.set(0);
            let snap = term.snapshot();
            assert!(
                snap.lines
                    .iter()
                    .any(|line| line.cells[0].search_highlight.is_some())
            );
            assert!(
                MARK_CANDIDATES.get() <= 8,
                "visited {}",
                MARK_CANDIDATES.get()
            );
        }
        term.scroll_to_bottom();
        term.feed(b"\r\nunmatched\r\nunmatched\r\nunmatched\r\nunmatched");
        assert!(term.search_visible_marks(&term.viewport()).is_none());
        assert!(term.snapshot().lines.iter().all(|line| {
            line.cells
                .iter()
                .all(|cell| cell.search_highlight.is_none())
        }));
    }
}
