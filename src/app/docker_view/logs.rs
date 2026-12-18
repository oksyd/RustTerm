use gpui::{ScrollHandle, ScrollStrategy, UniformListScrollHandle, point, px};
use rustterm::docker::{LogBuffer, LogLine};
use std::sync::Arc;

pub(super) const LINE_HEIGHT: f32 = 22.;

#[derive(Default)]
pub(super) struct LogViewport {
    pub rows: Arc<Vec<(usize, LogLine)>>,
    pub width: f32,
    pub horizontal: ScrollHandle,
    pub vertical: UniformListScrollHandle,
}

impl LogViewport {
    pub fn update(&mut self, logs: &LogBuffer, query: &str) {
        // Read the previous layout before changing the row count. This works for
        // wheel, touchpad and scrollbar input without guessing the user's intent.
        let scroll = self.vertical.0.borrow().base_handle.clone();
        let offset = scroll.offset();
        let follow = self.rows.is_empty() || scroll.max_offset().height + offset.y <= px(1.);
        let removed = self
            .rows
            .partition_point(|(index, _)| *index < logs.evicted);
        let filter = query.to_lowercase();
        let mut columns = 50;
        let rows = logs
            .lines()
            .enumerate()
            .filter(|(_, line)| filter.is_empty() || line.text.to_lowercase().contains(&filter))
            .map(|(index, line)| {
                columns = columns.max(line.text.chars().count());
                (logs.evicted + index, line.clone())
            })
            .collect();
        self.width = columns as f32 * 8. + 24.;
        self.rows = Arc::new(rows);
        if follow {
            self.latest();
        } else if removed > 0 {
            // Only evicted rows matching the filter occupied space above the reader.
            let y = (offset.y + px(LINE_HEIGHT) * removed).min(px(0.));
            scroll.set_offset(point(offset.x, y));
        }
    }

    pub fn latest(&self) {
        if let Some(last) = self.rows.len().checked_sub(1) {
            self.vertical.scroll_to_item(last, ScrollStrategy::Bottom);
        }
    }
}
