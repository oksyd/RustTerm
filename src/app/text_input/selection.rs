use super::*;

#[derive(Clone, Copy)]
pub(super) enum Unit {
    Caret,
    Word,
    Line,
}

#[derive(Default)]
pub(super) enum Motion {
    #[default]
    Idle,
    Column(usize),
    Drag {
        unit: Unit,
        origin: Range<usize>,
    },
}

impl Motion {
    pub(super) fn vertical_offset(&self, text: &str, cursor: usize, down: bool) -> (usize, usize) {
        let current = line_range(text, cursor);
        let column = match self {
            Self::Column(column) => *column,
            _ => text[current.start..cursor].graphemes(true).count(),
        };
        let next = if down && current.end < text.len() {
            line_range(text, current.end + 1)
        } else if !down && current.start > 0 {
            line_range(text, current.start - 1)
        } else {
            return (cursor, column);
        };
        let target = text[next.clone()]
            .grapheme_indices(true)
            .nth(column)
            .map_or(next.end, |(offset, _)| next.start + offset);
        (target, column)
    }
}

impl TextInput {
    pub(super) fn horizontal_offset(&self, forward: bool, by_word: bool) -> usize {
        if !by_word {
            let mut boundaries = self.content.grapheme_indices(true).map(|(i, _)| i);
            return if forward {
                boundaries
                    .find(|&i| i > self.cursor)
                    .unwrap_or(self.content.len())
            } else {
                boundaries.rfind(|&i| i < self.cursor).unwrap_or(0)
            };
        }
        // Word boundaries must not disclose the structure of a secret.
        if self.password {
            return if forward { self.content.len() } else { 0 };
        }
        let line = line_range(&self.content, self.cursor);
        let mut starts = self.content[line.clone()]
            .split_word_bound_indices()
            .filter(|(_, part)| !part.trim().is_empty())
            .map(|(i, _)| line.start + i);
        match forward {
            true if self.cursor == line.end => (line.end + 1).min(self.content.len()),
            false if self.cursor == line.start => line.start.saturating_sub(1),
            true => starts.find(|&i| i > self.cursor).unwrap_or(line.end),
            false => starts.rfind(|&i| i < self.cursor).unwrap_or(line.start),
        }
    }

    fn unit_at(&self, position: Point<Pixels>, unit: Unit) -> Range<usize> {
        let offset = self.index_at(position, unit);
        if matches!(unit, Unit::Caret) {
            return offset..offset;
        }
        if self.password {
            return 0..self.content.len();
        }
        let line = line_range(&self.content, offset);
        if offset == line.end {
            return offset..offset;
        }
        if matches!(unit, Unit::Line) {
            return line;
        }
        self.content[line.clone()]
            .split_word_bound_indices()
            .map(|(i, part)| line.start + i..line.start + i + part.len())
            .find(|part| part.contains(&offset))
            .unwrap_or(offset..offset)
    }

    pub(super) fn start_selection(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let unit = match event.click_count {
            0 | 1 => Unit::Caret,
            2 => Unit::Word,
            _ => Unit::Line,
        };
        let mut origin = self.unit_at(event.position, unit);
        let cursor = origin.end;
        if event.modifiers.shift && matches!(unit, Unit::Caret) {
            origin = self.anchor..self.anchor;
        }
        self.anchor = origin.start;
        self.motion = Motion::Drag { unit, origin };
        self.move_cursor(cursor, true, cx);
    }

    pub(super) fn extend_selection(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Motion::Drag { unit, origin } = &self.motion else {
            return;
        };
        let target = self.unit_at(position, *unit);
        let (anchor, cursor) = if target.start < origin.start {
            (origin.end, target.start)
        } else {
            (origin.start, target.end)
        };
        if (anchor, cursor) != (self.anchor, self.cursor) {
            self.anchor = anchor;
            self.move_cursor(cursor, true, cx);
        }
    }
}
