use super::*;
use std::time::Instant;

#[derive(Clone, Copy)]
pub(super) enum Unit {
    Caret,
    Word,
    Line,
}

#[derive(Default)]
pub(super) enum Interaction {
    #[default]
    Idle,
    // The paste belongs to this selection. Moving the caret, editing, or
    // leaving the field replaces the interaction and drops the waiting task.
    Pasting {
        _task: gpui::Task<()>,
    },
    Column(usize),
    Drag {
        unit: Unit,
        origin: Range<usize>,
        pointer: Point<Pixels>,
        edge: Option<Instant>,
    },
}

impl Interaction {
    pub(super) fn cancel_drag_or_paste(&mut self) {
        if matches!(self, Self::Drag { .. } | Self::Pasting { .. }) {
            *self = Self::Idle;
        }
    }

    pub(super) fn vertical_offset(
        &self,
        text: &str,
        cursor: usize,
        down: bool,
        rows: usize,
    ) -> (usize, usize) {
        let current = line_range(text, cursor);
        let column = match self {
            Self::Column(column) => *column,
            _ => text[current.start..cursor].graphemes(true).count(),
        };
        let mut next = current;
        for _ in 0..rows {
            next = if down && next.end < text.len() {
                line_range(text, next.end + 1)
            } else if !down && next.start > 0 {
                line_range(text, next.start - 1)
            } else {
                // A partial page or another arrow at the edge reaches the
                // document boundary. Keep the column for the return trip.
                return (if down { text.len() } else { 0 }, column);
            };
        }
        let target = text[next.clone()]
            .grapheme_indices(true)
            .nth(column)
            .map_or(next.end, |(offset, _)| next.start + offset);
        (target, column)
    }
}

impl TextInput {
    pub(super) fn move_vertical(&mut self, key: &str, extend: bool, cx: &mut Context<Self>) {
        let down = matches!(key, "down" | "pagedown" | "page-down");
        let page = !matches!(key, "up" | "down");
        // After scrolling past the caret, keep reading from the visible output.
        let scroll_only = self.read_only
            && !extend
            && (page
                || self.bounds.is_some_and(|bounds| {
                    !self
                        .visible_lines(bounds)
                        .any(|line| line.contains_caret(self.cursor))
                }));
        let mut rows = 1;
        if page || scroll_only {
            let Some(bounds) = self.bounds else { return };
            let height = self.line_height(bounds);
            if page {
                // Leave one line of context between pages.
                let visible = (f32::from(bounds.size.height) / f32::from(height)) as usize;
                rows = visible.max(2) - 1;
            }
            let delta = height * rows as f32;
            self.scroll_y += if down { delta } else { -delta };
            if scroll_only {
                self.reveal_cursor = false;
                cx.notify();
                return;
            }
        }
        let (target, column) =
            self.interaction
                .vertical_offset(&self.content, self.cursor, down, rows);
        self.move_cursor(target, extend, cx);
        self.interaction = Interaction::Column(column);
    }

    pub(super) fn horizontal_offset(&self, forward: bool, by_word: bool) -> usize {
        if !by_word {
            let mut cursor = GraphemeCursor::new(self.cursor, self.content.len(), true);
            return if forward {
                cursor.next_boundary(&self.content, 0)
            } else {
                cursor.prev_boundary(&self.content, 0)
            }
            .ok()
            .flatten()
            .unwrap_or(self.cursor);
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

    fn unit_at(&self, offset: usize, unit: Unit) -> Range<usize> {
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

    // Hit-test the text that was visible at press time. Cancelling preedit
    // restores the original selection and invalidates the shaped lines.
    fn press_offset(&mut self, position: Point<Pixels>, unit: Unit) -> usize {
        let hit = self.index_at(position, unit);
        let marked = self.marked.clone();
        let len = self.content.len();
        self.cancel_composition();
        let Some(marked) = marked else { return hit };
        // The unchanged suffix stays the same distance from the end.
        let offset = if hit >= marked.end {
            self.content.len().saturating_sub(len - hit)
        } else {
            hit.min(marked.start)
        };
        grapheme_boundary(&self.content, offset)
    }

    pub(super) fn start_selection(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let unit = match event.click_count {
            0 | 1 => Unit::Caret,
            2 => Unit::Word,
            _ => Unit::Line,
        };
        let offset = self.press_offset(event.position, unit);
        let mut origin = self.unit_at(offset, unit);
        let cursor = origin.end;
        if event.modifiers.shift && matches!(unit, Unit::Caret) {
            origin = self.anchor..self.anchor;
        }
        self.anchor = origin.start;
        self.move_cursor(cursor, true, cx);
        self.interaction = Interaction::Drag {
            unit,
            origin,
            pointer: event.position,
            edge: None,
        };
    }

    // A drag belongs to its starting field, including moves outside its hitbox.
    pub(super) fn capture_selection(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.interaction, Interaction::Drag { .. }) {
            return;
        }
        let input = cx.weak_entity();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase != gpui::DispatchPhase::Capture {
                return;
            }
            let Some(input) = input.upgrade() else { return };
            input.update(cx, |this, cx| {
                let Interaction::Drag { pointer, edge, .. } = &mut this.interaction else {
                    return;
                };
                if event.pressed_button != Some(MouseButton::Left)
                    || !window.is_window_active()
                    || !this.focus.is_focused(window)
                {
                    this.interaction = Interaction::Idle;
                    cx.notify();
                    return;
                }
                let position = event.position;
                cx.stop_propagation();
                if *pointer == position {
                    return;
                }
                *pointer = position;
                let outside = this
                    .bounds
                    .is_some_and(|bounds| !bounds.contains(&position));
                if outside {
                    edge.get_or_insert_with(|| cx.background_executor().now());
                } else {
                    *edge = None;
                }
                if this.extend_selection(position) || outside {
                    cx.notify();
                }
            });
        });
    }

    pub(super) fn finish_selection(
        &mut self,
        event: &gpui::MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Interaction::Drag { pointer, .. } = self.interaction else {
            return;
        };
        // A redraw under a stationary pointer is not a drag.
        if event.position != pointer && window.is_window_active() && self.focus.is_focused(window) {
            self.extend_selection(event.position);
        }
        self.interaction = Interaction::Idle;
        cx.notify();
    }

    pub(super) fn extend_selection(&mut self, position: Point<Pixels>) -> bool {
        let Interaction::Drag { unit, origin, .. } = &self.interaction else {
            return false;
        };
        let Some(bounds) = self.bounds else {
            return false;
        };
        // The lower edge is the start of the first row outside the viewport.
        let mut end = bounds.bottom_right();
        end.y = (end.y - px(1.)).max(bounds.top());
        let position = position.clamp(&bounds.origin, &end);
        let target = self.unit_at(self.index_at(position, *unit), *unit);
        let (anchor, cursor) = if target.start < origin.start {
            (origin.end, target.start)
        } else {
            (origin.start, target.end)
        };
        if (anchor, cursor) == (self.anchor, self.cursor) {
            return false;
        }
        self.anchor = anchor;
        self.cursor = cursor;
        self.reveal_cursor = false;
        true
    }

    // Only an active drag with more text to reveal requests another frame.
    pub(super) fn scroll_selection(
        &mut self,
        bounds: Bounds<Pixels>,
        max_y: Pixels,
        window: &mut Window,
        cx: &App,
    ) -> Option<Point<Pixels>> {
        let Interaction::Drag {
            pointer,
            edge: Some(last),
            ..
        } = &mut self.interaction
        else {
            return None;
        };
        let pointer = *pointer;
        let now = cx.background_executor().now();
        let seconds = now.saturating_duration_since(*last).as_secs_f32().min(0.05);
        *last = now;
        let distance = pointer - pointer.clamp(&bounds.origin, &bounds.bottom_right());
        let speed = distance.map(|d| (d * 14.).clamp(px(-2200.), px(2200.)));
        let offset = point(self.scroll_x, self.scroll_y);
        let limit = point(self.horizontal_scroll_limit(bounds), max_y);
        let next = (offset + speed * seconds).clamp(&Point::default(), &limit);
        self.scroll_x = next.x;
        self.scroll_y = next.y;
        if next != (next + distance).clamp(&Point::default(), &limit) {
            window.request_animation_frame();
        }
        Some(pointer)
    }
}
