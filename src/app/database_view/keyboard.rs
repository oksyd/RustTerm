use super::*;

#[cfg(test)]
thread_local! {
    pub(super) static ROW_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Document {
    // A click or a staged edit may have moved the source row since the last key.
    fn visible_position(&self, row: usize, hint: usize) -> Option<usize> {
        if self.visible_rows.get(hint) == Some(&row) {
            return Some(hint);
        }
        if self.visible_rows.get(row) == Some(&row) {
            return Some(row);
        }
        #[cfg(test)]
        ROW_SCANS.update(|n| n + 1);
        self.visible_rows.iter().position(|index| *index == row)
    }
}

impl DatabaseView {
    pub(super) fn capture_edit_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.interactive()
            || !self.document_actions_visible()
            || self.input_composing(cx)
            || !self.cell_edit_focused(window, cx)
        {
            return;
        }
        let modifiers = event.keystroke.modifiers;
        if modifiers.alt || modifiers.platform {
            return;
        }
        let inline = self.inline_edit_cell();
        match event.keystroke.key.as_str() {
            "escape" if !modifiers.control && !modifiers.shift => {
                self.cancel_cell_edit(window, cx);
            }
            "enter" if !modifiers.shift && (modifiers.control || inline.is_some()) => {
                self.stage_cell(window, cx);
            }
            "tab" if !modifiers.control => {
                let Some(current) = inline else { return };
                self.advance_inline_cell(current, modifiers.shift, window, cx);
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn advance_inline_cell(
        &mut self,
        current: (usize, usize),
        backwards: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let document = &self.documents[self.active_document];
        let Some(result) = document.current_result() else {
            return;
        };
        let next = document
            .visible_position(current.0, document.row_hint)
            .and_then(|visible| {
                let (position, column) = next_editable_cell(
                    &document.visible_rows,
                    result.columns.len(),
                    (visible, current.1),
                    backwards,
                    |row, column| self.can_edit_inline_cell(row, column),
                )?;
                Some((position, document.visible_rows[position], column))
            });
        if !self.stage_cell(window, cx) {
            return;
        }
        let Some((position, row, column)) = next else {
            return;
        };
        if let Some(visible) = self.documents[self.active_document].visible_position(row, position)
            && self.select_grid_cell(row, column, window, cx)
        {
            self.documents[self.active_document].row_hint = visible;
            self.reveal_grid_cell(row, column, cx);
            self.edit_cell(window, cx);
        }
    }

    pub(super) fn grid_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.document_actions_visible()
            || self
                .table_workspace()
                .is_some_and(|table| !table.grid_visible())
            || !self.focus.is_focused(window)
        {
            return false;
        }
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        if key == "c"
            && modifiers.control
            && !modifiers.shift
            && !modifiers.alt
            && !modifiers.platform
            && self.documents[self.active_document].selected_cell.is_some()
        {
            self.copy_cell(cx);
            return true;
        }
        if modifiers.control || modifiers.alt || modifiers.platform {
            return false;
        }
        if key == "enter" || (key == "f2" && !modifiers.shift) {
            let Some((row, column)) = self.documents[self.active_document].selected_cell else {
                return false;
            };
            if key == "enter" && !modifiers.shift && self.opens_value_viewer(row, column) {
                self.open_value(window, cx);
            } else if self.can_edit_cell(row, column) {
                self.reveal_grid_cell(row, column, cx);
                if modifiers.shift {
                    self.expand_cell_editor(window, cx);
                } else {
                    self.edit_cell(window, cx);
                }
            } else {
                self.open_value(window, cx);
            }
            return true;
        }
        if modifiers.shift {
            return false;
        }
        if key == "delete" && self.table_editable() {
            self.delete_table_row(cx);
            return true;
        }
        let document = &self.documents[self.active_document];
        let Some(result) = document.current_result() else {
            return false;
        };
        let columns = result.columns.len();
        if columns == 0 || document.visible_rows.is_empty() {
            return false;
        }
        let (row, column) = document
            .selected_cell
            .unwrap_or((document.visible_rows[0], 0));
        let visible = document
            .visible_position(row, document.row_hint)
            .unwrap_or(0);
        let last = document.visible_rows.len() - 1;
        let page = || {
            let height = document
                .result_scroll
                .0
                .borrow()
                .base_handle
                .bounds()
                .size
                .height;
            (f32::from(height) / sizing::ROW_HEIGHT).floor().max(1.) as usize
        };
        let (visible, column) = match key {
            "up" => (visible.saturating_sub(1), column),
            "down" => ((visible + 1).min(last), column),
            "left" => (visible, column.saturating_sub(1)),
            "right" => (visible, (column + 1).min(columns - 1)),
            "home" => (visible, 0),
            "end" => (visible, columns - 1),
            "pageup" => (visible.saturating_sub(page()), column),
            "pagedown" => ((visible + page()).min(last), column),
            _ => return false,
        };
        let row = document.visible_rows[visible];
        if self.select_grid_cell(row, column, window, cx) {
            self.documents[self.active_document].row_hint = visible;
            self.reveal_grid_cell(row, column, cx);
        }
        true
    }

    pub(super) fn reveal_grid_cell(&self, row: usize, column: usize, cx: &mut Context<Self>) {
        let document = &self.documents[self.active_document];
        let Some(visible) = document.visible_position(row, document.row_hint) else {
            return;
        };
        document
            .result_scroll
            .scroll_to_item(visible, gpui::ScrollStrategy::Center);
        let widths = &document.column_widths[document.result_index];
        let left: f32 = widths[..column]
            .iter()
            .map(sizing::ColumnWidth::pixels)
            .sum();
        let width = widths[column].pixels();
        let viewport = f32::from(document.horizontal_scroll.bounds().size.width);
        let mut offset = document.horizontal_scroll.offset();
        let scroll = -f32::from(offset.x);
        offset.x = gpui::px(-if left < scroll {
            left
        } else if left + width > scroll + viewport {
            (left + width - viewport).max(0.)
        } else {
            scroll
        });
        document.horizontal_scroll.set_offset(offset);
        cx.notify();
    }
}

fn next_editable_cell(
    rows: &[usize],
    columns: usize,
    current: (usize, usize),
    backwards: bool,
    editable: impl Fn(usize, usize) -> bool,
) -> Option<(usize, usize)> {
    if current.0 >= rows.len() || current.1 >= columns {
        return None;
    }
    let current = current.0 * columns + current.1;
    let end = rows.len() * columns;
    let step = |position: &usize| {
        if backwards {
            position.checked_sub(1)
        } else {
            position.checked_add(1).filter(|next| *next < end)
        }
    };
    std::iter::successors(step(&current), step)
        .map(|position| (position / columns, position % columns))
        .find(|&(visible, column)| editable(rows[visible], column))
}

#[cfg(test)]
mod tests {
    use super::next_editable_cell;

    #[test]
    fn tab_uses_visible_order_and_skips_read_only_cells() {
        let rows = [8, 3, 6];
        let editable = |row, column| row != 3 && column != 1;
        assert_eq!(
            next_editable_cell(&rows, 3, (0, 0), false, editable),
            Some((0, 2))
        );
        assert_eq!(
            next_editable_cell(&rows, 3, (0, 2), false, editable),
            Some((2, 0))
        );
        assert_eq!(
            next_editable_cell(&rows, 3, (2, 0), true, editable),
            Some((0, 2))
        );
    }

    #[test]
    fn tab_stops_at_page_edges_and_missing_rows() {
        let rows = [4, 1];
        assert_eq!(
            next_editable_cell(&rows, 2, (0, 0), true, |_, _| true),
            None
        );
        assert_eq!(
            next_editable_cell(&rows, 2, (1, 1), false, |_, _| true),
            None
        );
        assert_eq!(
            next_editable_cell(&rows, 2, (9, 0), false, |_, _| true),
            None
        );
        assert_eq!(
            next_editable_cell(&rows, 2, (0, 0), false, |_, _| false),
            None
        );
    }
}
