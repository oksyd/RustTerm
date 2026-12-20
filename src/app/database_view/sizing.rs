use super::*;
use gpui::{MouseButton, MouseMoveEvent};

const MIN_COLUMN_WIDTH: f32 = 64.;
const MAX_COLUMN_WIDTH: f32 = 960.;
const AUTO_COLUMN_WIDTH: f32 = 560.;

#[derive(Clone, Copy)]
pub(super) enum ColumnWidth {
    Automatic(f32),
    User(f32),
}

impl ColumnWidth {
    pub fn pixels(&self) -> f32 {
        match self {
            Self::Automatic(width) | Self::User(width) => *width,
        }
    }
}

pub(super) fn initial_widths(
    result: &ResultSet,
    previous: Option<&[ColumnWidth]>,
) -> Vec<ColumnWidth> {
    // Estimate once per response. Keep work bounded for wide grids and large
    // values, and reserve exact font measurement for an explicit auto-fit.
    const SAMPLE_CELLS: usize = 2048;
    let sample_rows = (SAMPLE_CELLS / result.columns.len().max(1)).min(32);
    result
        .columns
        .iter()
        .enumerate()
        .map(|(column, heading)| {
            if let Some(&width @ ColumnWidth::User(_)) =
                previous.and_then(|widths| widths.get(column))
            {
                return width;
            }
            let title = estimated_width(heading) + 38.;
            let width = result
                .rows
                .iter()
                .take(sample_rows)
                .filter_map(|row| row.get(column)?.as_deref())
                .map(|value| estimated_width(value) + 24.)
                .fold(title, f32::max);
            ColumnWidth::Automatic(width.clamp(MIN_COLUMN_WIDTH, 300.))
        })
        .collect()
}

fn estimated_width(value: &str) -> f32 {
    value
        .chars()
        .take(48)
        .map(|ch| {
            if ch.is_ascii_graphic() || ch == ' ' {
                7.5
            } else {
                14.
            }
        })
        .sum()
}

pub(super) const ROW_HEIGHT: f32 = 30.;

/// Rows and headers share this window. Keep the full content width for
/// horizontal scrolling, but only build cells around the viewport.
pub(super) struct GridLayout {
    pub columns: std::ops::Range<usize>,
    pub inset: f32,
    pub width: f32,
}

impl GridLayout {
    pub fn cells<'a, T>(&self, cells: &'a [T]) -> impl Iterator<Item = (usize, &'a T)> {
        cells
            .iter()
            .enumerate()
            .take(self.columns.end)
            .skip(self.columns.start)
    }

    pub fn new(widths: &[ColumnWidth], offset: f32, viewport: f32) -> Self {
        let width: f32 = widths.iter().map(ColumnWidth::pixels).sum();
        let viewport = viewport.max(MIN_COLUMN_WIDTH);
        let left = offset.clamp(0., (width - viewport).max(0.));
        let mut inset = 0.;
        let mut start = 0;
        let mut end = 0;
        let mut edge = 0.;
        for (index, column) in widths.iter().enumerate() {
            if edge > left + viewport + MIN_COLUMN_WIDTH {
                break;
            }
            edge += column.pixels();
            if edge < left - MIN_COLUMN_WIDTH {
                start = index + 1;
                inset = edge;
            }
            end = index + 1;
        }
        Self {
            columns: start..end,
            inset,
            width,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum ResizeTarget {
    Browser,
    Editor,
    Column {
        grid: documents::GridId,
        column: usize,
    },
}

#[derive(Clone, Copy)]
pub(super) struct ResizeDrag {
    pub target: ResizeTarget,
    pub start_x: f32,
    pub width: f32,
}

impl DatabaseView {
    pub(super) fn column_width(&self, column: usize) -> f32 {
        self.documents[self.active_document].column_widths
            [self.documents[self.active_document].result_index][column]
            .pixels()
    }

    pub(super) fn browser_width(&self) -> f32 {
        self.browser_width.clamp(180., self.browser_max_width())
    }

    fn browser_max_width(&self) -> f32 {
        (self.viewport_size.0 - 360.).clamp(180., 480.)
    }

    pub(super) fn drag_resize(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = self.resize_drag else { return };
        if !self.interactive() || event.pressed_button != Some(MouseButton::Left) {
            self.resize_drag = None;
            return;
        }
        let position = if matches!(drag.target, ResizeTarget::Editor) {
            event.position.y
        } else {
            event.position.x
        };
        let requested = drag.width + f32::from(position) - drag.start_x;
        let changed = match drag.target {
            ResizeTarget::Editor => {
                let height =
                    crate::app::data_workspace::editor_height(requested, self.viewport_size.1);
                let changed = (self.visible_editor_height() - height).abs() > 0.5;
                if changed {
                    self.editor_height = Some(height);
                    self.update_editor_height(cx);
                }
                changed
            }
            ResizeTarget::Browser => {
                let width = requested.clamp(180., self.browser_max_width());
                let changed = (self.browser_width - width).abs() > 0.5;
                self.browser_width = width;
                changed
            }
            ResizeTarget::Column { grid, column } => {
                let width = requested.clamp(MIN_COLUMN_WIDTH, MAX_COLUMN_WIDTH);
                let document = &mut self.documents[self.active_document];
                if document.grid_id() != grid {
                    self.resize_drag = None;
                    return;
                }
                let previous = &mut document.column_widths[document.result_index][column];
                let changed = (previous.pixels() - width).abs() > 0.5;
                *previous = ColumnWidth::User(width);
                changed
            }
        };
        if changed {
            cx.notify();
        }
    }

    pub(super) fn fit_column(&mut self, column: usize, window: &Window, cx: &mut Context<Self>) {
        if !self.interactive() {
            return;
        }
        let Some(result) = self.current_result() else {
            return;
        };
        let width =
            fitted_column_width(result, column, |value| ui::label_width(value, 12., window));
        let document = &mut self.documents[self.active_document];
        document.column_widths[document.result_index][column] = ColumnWidth::User(width);
        cx.notify();
    }
}

fn fitted_column_width(result: &ResultSet, column: usize, measure: impl Fn(&str) -> f32) -> f32 {
    // Exact measurement is done only on explicit auto-fit. It never scales with all loaded
    // rows or with the size of an individual BLOB/long text cell.
    let title = result
        .columns
        .get(column)
        .map_or(0., |value| measure(&render::preview(Some(value), 80)) + 20.);
    let content = result
        .rows
        .iter()
        .take(128)
        .filter_map(|row| row.get(column))
        .map(|cell| measure(&render::preview(cell.as_deref(), 80)))
        .fold(0., f32::max);
    (title.max(content) + 24.).clamp(MIN_COLUMN_WIDTH, AUTO_COLUMN_WIDTH)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measure(value: &str) -> f32 {
        value
            .chars()
            .map(|ch| if ch.is_ascii() { 7.5 } else { 14. })
            .sum()
    }

    #[test]
    fn auto_fit_is_bounded_and_handles_non_ascii_text() {
        let mut result = ResultSet {
            columns: vec!["id".into(), "详情".into()],
            rows: vec![vec![Some("1".into()), Some("示例内容".into())]],
            ..Default::default()
        };
        assert_eq!(fitted_column_width(&result, 0, measure), MIN_COLUMN_WIDTH);
        assert!(fitted_column_width(&result, 1, measure) > MIN_COLUMN_WIDTH);
        result.rows[0][1] = Some("x".repeat(2000));
        assert_eq!(fitted_column_width(&result, 1, measure), AUTO_COLUMN_WIDTH);
    }
}
