use super::*;
use gpui::{AnyElement, Pixels, Point, div, prelude::*, px};
use ui::Icon;

#[derive(Clone, Copy)]
pub(super) struct GridMenu {
    anchor: Point<Pixels>,
    grid: documents::GridId,
    cell: (usize, usize),
    selected: usize,
}

#[derive(Clone, Copy)]
enum Action {
    CopyCell,
    CopyRow,
    View,
    Edit,
}

impl Action {
    fn label(self) -> (&'static str, Icon, &'static str) {
        match self {
            Self::CopyCell => (
                "database-copy-cell-menu",
                Icon::Copy,
                i18n_key::DATABASE_COPY_CELL,
            ),
            Self::CopyRow => (
                "database-copy-row",
                Icon::Table,
                i18n_key::DATABASE_COPY_ROW,
            ),
            Self::View => (
                "database-view-cell-menu",
                Icon::Maximize,
                i18n_key::COMMON_VIEW_FULL_VALUE,
            ),
            Self::Edit => (
                "database-edit-cell-menu",
                Icon::Edit,
                i18n_key::DATABASE_EDIT_VALUE_F2,
            ),
        }
    }
}

impl DatabaseView {
    pub(super) fn open_grid_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let doc = &self.documents[self.active_document];
        let Some(cell) = doc.selected_cell else {
            return;
        };
        if !self.interactive()
            || !doc.visible_rows.contains(&cell.0)
            || self.table_workspace().is_some_and(|t| t.editing())
        {
            return;
        }
        self.grid_menu = Some(GridMenu {
            anchor: position - self.pane_origin,
            grid: doc.grid_id(),
            cell,
            selected: 0,
        });
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn grid_actions(&self, menu: GridMenu) -> Vec<Action> {
        let (row, column) = menu.cell;
        let mut actions = vec![Action::CopyCell, Action::CopyRow, Action::View];
        if self.can_edit_cell(row, column) {
            actions.push(Action::Edit);
        }
        actions
    }

    fn grid_menu_valid(&self, menu: GridMenu) -> bool {
        let doc = &self.documents[self.active_document];
        self.document_visible()
            && self.interactive()
            && doc.grid_id() == menu.grid
            && doc.selected_cell == Some(menu.cell)
    }

    fn run_grid_action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.grid_menu.take() else {
            return;
        };
        cx.notify();
        if !self.grid_menu_valid(menu) {
            return;
        }
        match action {
            Action::CopyCell => self.copy_cell(cx),
            Action::CopyRow => self.copy_rows(Some(menu.cell.0), cx),
            Action::View => self.open_value(window, cx),
            Action::Edit => self.edit_cell(window, cx),
        }
    }

    pub(super) fn grid_menu_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.grid_menu else {
            return;
        };
        let actions = self.grid_actions(menu);
        match ui::popup::command_key(event) {
            Some("escape") => self.grid_menu = None,
            Some("space" | "enter" | "return") => {
                if let Some(&action) = actions.get(menu.selected) {
                    self.run_grid_action(action, window, cx);
                }
            }
            _ => {
                if let Some(selected) =
                    ui::popup::next_index(event, menu.selected, &vec![true; actions.len()])
                {
                    self.grid_menu = Some(GridMenu { selected, ..menu });
                }
            }
        }
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn render_grid_menu(&mut self, cx: &Context<Self>) -> Option<AnyElement> {
        let menu = self.grid_menu?;
        if !self.grid_menu_valid(menu) {
            self.grid_menu = None;
            return None;
        }
        let actions = self.grid_actions(menu);
        let bounds = ui::popup::in_pane(
            None,
            Some(menu.anchor),
            gpui::Bounds::new(
                self.pane_origin,
                gpui::size(px(self.viewport_size.0), px(self.viewport_size.1)),
            ),
            gpui::size(
                px(222.),
                px(actions.len() as f32 * ui::metrics::ROW + 2. * ui::popup::PADDING),
            ),
        );
        let popup = ui::popup::surface(self.window_state.rendering(cx), "database-row-popup")
            .absolute()
            .left(bounds.origin.x)
            .top(bounds.origin.y)
            .w(bounds.size.width)
            .max_h(bounds.size.height)
            .overflow_y_scroll()
            .map(ui::preserve_scroll_axes)
            .children(actions.into_iter().enumerate().map(|(index, action)| {
                let (id, icon, label) = action.label();
                ui::popup::row(id, true, menu.selected == index)
                    .debug_selector(move || id.into())
                    .child(ui::icon(icon))
                    .child(div().min_w_0().truncate().child(tr(label)))
                    .on_mouse_move(ui::popup::select_on_hover(cx, move |this, _, cx| {
                        if let Some(menu) = this.grid_menu.as_mut()
                            && menu.selected != index
                        {
                            menu.selected = index;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.run_grid_action(action, window, cx)
                    }))
            }));
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .on_any_mouse_down(cx.listener(|this, _, _, cx| {
                    this.grid_menu = None;
                    cx.stop_propagation();
                    cx.notify();
                }))
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(ui::scrollable(popup, None))
                .into_any_element(),
        )
    }
}
