use super::RedisView;
use crate::app::json_view::{Document, JsonView};
use gpui::{SharedString, UniformListScrollHandle};

impl JsonView for RedisView {
    fn can_copy_json(&self) -> bool {
        !self.window_state.is_locked() && !self.window_state.prompts.is_blocked()
    }

    fn preview_document(&self) -> Option<&Document> {
        self.doc
            .details
            .json
            .as_ref()
            .filter(|_| self.doc.preview_json)
    }
    fn preview_document_mut(&mut self) -> Option<&mut Document> {
        self.doc
            .details
            .json
            .as_mut()
            .filter(|_| self.doc.preview_json)
    }
    fn preview_scroll(&self) -> UniformListScrollHandle {
        if self.preview_document().is_some() {
            self.doc.json_scroll.clone()
        } else {
            self.doc.raw_scroll.clone()
        }
    }
    fn raw_lines(&self) -> (&[SharedString], usize) {
        let raw = &self.doc.details.raw;
        (&raw.lines, raw.widest)
    }
}
