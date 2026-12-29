use super::TextInput;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

pub(super) struct Snapshot {
    pub text: Zeroizing<String>,
    pub anchor: usize,
    pub cursor: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Edit {
    Preedit,
    Single,
    Typing,
    Backspace,
    Delete,
}

#[derive(Default)]
pub(super) struct History {
    // The current text lives in the input. Undo and redo swap a snapshot
    // with it, keeping one allocation per step and preserving selection direction.
    steps: VecDeque<Snapshot>,
    position: usize,
    recent: Option<(Edit, usize, Instant)>,
}

impl History {
    pub fn continues(&self, edit: Edit, selection: std::ops::Range<usize>, now: Instant) -> bool {
        self.recent.is_some_and(|(kind, end, time)| {
            kind == edit
                && selection.is_empty()
                && selection.start == end
                && now.saturating_duration_since(time) < Duration::from_millis(750)
        })
    }

    pub fn record(&mut self, before: Option<Snapshot>, edit: Edit, cursor: usize, now: Instant) {
        let continuous = matches!(edit, Edit::Typing | Edit::Backspace | Edit::Delete);
        self.recent = continuous.then_some((edit, cursor, now));
        let Some(before) = before else {
            return;
        };

        self.steps.truncate(self.position);
        self.steps.push_back(before);
        // Reserve space for the live value, which may move here on undo.
        let mut bytes: usize = self.steps.iter().map(|s| s.text.capacity()).sum();
        while self.steps.len() > 100 || bytes > 1024 * 1024 - super::MAX_INPUT_BYTES {
            if let Some(removed) = self.steps.pop_front() {
                bytes -= removed.text.capacity();
            }
        }
        self.position = self.steps.len();
    }

    pub fn boundary(&mut self) {
        self.recent = None;
    }

    pub(super) fn can_step(&self, redo: bool) -> bool {
        if redo {
            self.position < self.steps.len()
        } else {
            self.position > 0
        }
    }

    fn step(&mut self, redo: bool) -> Option<&mut Snapshot> {
        self.boundary();
        let index = if redo {
            self.position
        } else {
            self.position.checked_sub(1)?
        };
        let step = self.steps.get_mut(index)?;
        self.position = index + usize::from(redo);
        Some(step)
    }
}

impl TextInput {
    pub(super) fn restore_edit(&mut self, redo: bool, cx: &mut gpui::Context<Self>) {
        if self.password || self.read_only {
            return;
        }
        let Some(saved) = self.history.step(redo) else {
            return;
        };
        std::mem::swap(&mut self.content, &mut saved.text);
        std::mem::swap(&mut self.anchor, &mut saved.anchor);
        std::mem::swap(&mut self.cursor, &mut saved.cursor);
        self.index_lines();
        self.reveal_cursor = true;
        self.validation_error = None;
        if let Some(editor) = &mut self.sql {
            editor.refresh(&self.content);
        }
        cx.emit(super::InputEvent::Changed);
        cx.notify();
    }
}
