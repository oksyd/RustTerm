use super::TerminalView;
use crate::app::ui;
use gpui::{
    AnyElement, Context, CursorStyle, KeyDownEvent, Pixels, Point, Window, anchored, div,
    prelude::*, px, rgb,
};
use rustterm::i18n::messages as i18n_key;
use rustterm::{i18n::tr, session::Command};

#[derive(Clone, Copy)]
pub(super) struct ContextTarget {
    position: Point<Pixels>,
    block: Option<(rustterm::config::Uuid, u64)>,
}

#[derive(Clone, Copy)]
pub(in crate::app) enum Action {
    Copy,
    Paste,
    SelectAll,
    SelectBlock,
    CopyCommand,
    CopyOutput,
    Find,
    Bottom,
}

const ACTIONS: [(Action, &str, &str); 8] = [
    (
        Action::Copy,
        i18n_key::WORKSPACE_COPY_SELECTION,
        "Ctrl+Shift+C",
    ),
    (Action::Paste, i18n_key::COMMON_PASTE, "Ctrl+Shift+V"),
    (Action::CopyCommand, i18n_key::TERMINAL_COPY_COMMAND, ""),
    (
        Action::CopyOutput,
        i18n_key::TERMINAL_COPY_COMMAND_OUTPUT,
        "",
    ),
    (
        Action::SelectBlock,
        i18n_key::TERMINAL_SELECT_COMMAND_BLOCK,
        "",
    ),
    (
        Action::SelectAll,
        i18n_key::COMMON_SELECT_ALL,
        "Ctrl+Shift+A",
    ),
    (Action::Find, i18n_key::WORKSPACE_SEARCH_TERMINAL_OUTPUT, ""),
    (
        Action::Bottom,
        i18n_key::TERMINAL_SCROLL_TO_BOTTOM,
        "Shift+End",
    ),
];

impl TerminalView {
    pub(super) fn open_context_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_context_menu(position, self.block_at_position(position), window, cx);
    }

    fn show_context_menu(
        &mut self,
        position: Point<Pixels>,
        block: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.visible
            || !self.window_state.visibility.is_visible()
            || self.window_state.is_locked()
            || self.chrome_blocked(cx)
        {
            return;
        }
        self.begin_menu(
            Some(ContextTarget {
                position,
                block: self.history_run().zip(block),
            }),
            window,
            cx,
        );
        let first = self
            .context_actions()
            .position(|(action, _, _)| self.context_action_enabled(action))
            .unwrap_or(0);
        self.context_menu_index = first;
        self.menu_scroll.scroll_to_item(first);
    }

    pub(super) fn open_keyboard_context_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| super::folding::keyboard_block(snapshot));
        if let Some(bounds) = self.cursor_bounds().or(self.bounds) {
            self.show_context_menu(bounds.origin, target, window, cx);
        }
    }

    fn selected_menu_block(&self) -> Option<&rustterm::terminal::CommandBlock> {
        let (run, id) = self.menu?.context?.block?;
        if Some(run) != self.history_run() || self.show_final_alternate {
            return None;
        }
        self.snapshot
            .as_ref()?
            .command_blocks
            .iter()
            .find(|block| block.marker.id == id)
    }

    pub(in crate::app) fn action_disabled_reason(
        &self,
        action: Action,
        cx: &gpui::App,
    ) -> Option<&'static str> {
        if self.chrome_blocked(cx) {
            return Some(i18n_key::COMMON_FINISH_THE_CURRENT_INPUT_OR_DIALOG_FIRST);
        }
        (!self.context_action_enabled(action)).then(|| self.context_disabled_reason(action))
    }

    fn context_disabled_reason(&self, action: Action) -> &'static str {
        if self.show_final_alternate {
            return i18n_key::TERMINAL_FINAL_ALTERNATE_SCREEN_SNAPSHOT_READ_ONLY;
        }
        match action {
            Action::Copy => i18n_key::TERMINAL_NO_SELECTION,
            Action::Paste => i18n_key::TERMINAL_NEEDS_LIVE_INPUT,
            Action::SelectAll | Action::Find => i18n_key::TERMINAL_NO_CONTENT,
            Action::CopyOutput if self.selected_menu_block().is_some() => {
                i18n_key::TERMINAL_BLOCK_NO_OUTPUT
            }
            Action::SelectBlock | Action::CopyCommand | Action::CopyOutput => {
                i18n_key::TERMINAL_NEEDS_COMMAND_BLOCK
            }
            Action::Bottom => i18n_key::TERMINAL_AT_BOTTOM,
        }
    }

    fn context_action_enabled(&self, action: Action) -> bool {
        match action {
            Action::Copy => {
                !self.show_final_alternate
                    && self.snapshot.as_ref().is_some_and(|s| s.has_selection)
            }
            Action::Paste => self.can_send_input(),
            Action::SelectAll => {
                !self.show_final_alternate && self.snapshot.as_ref().is_some_and(|s| s.has_content)
            }
            Action::SelectBlock | Action::CopyCommand => self.selected_menu_block().is_some(),
            Action::CopyOutput => self
                .selected_menu_block()
                .is_some_and(|block| block.marker.output_rows > 0),
            Action::Find => self.snapshot.is_some(),
            Action::Bottom => {
                !self.show_final_alternate
                    && self.snapshot.as_ref().is_some_and(|s| s.display_offset > 0)
            }
        }
    }

    fn context_actions(&self) -> impl Iterator<Item = (Action, &'static str, &'static str)> {
        ACTIONS.into_iter().filter(|(action, _, _)| {
            self.menu.and_then(|menu| menu.context?.block).is_some()
                || !matches!(
                    action,
                    Action::SelectBlock | Action::CopyCommand | Action::CopyOutput
                )
        })
    }

    fn context_menu_action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if !self
            .menu
            .is_some_and(|menu| menu.context.is_some() && !menu.cancelling())
            || self.window_state.is_locked()
            || self.chrome_blocked(cx)
            || !self.context_action_enabled(action)
        {
            return;
        }
        let block = self.selected_menu_block().map(|block| block.marker.id);
        self.close_menu(window, cx);
        match action {
            Action::Copy => self.copy_selection(cx),
            Action::Paste => self.paste(window, cx),
            Action::SelectAll => self.select(Command::SelectAll, cx),
            Action::CopyCommand | Action::CopyOutput => {
                if let Some(id) = block {
                    self.copy_block(
                        id,
                        if matches!(action, Action::CopyCommand) {
                            rustterm::terminal::BlockCopy::Command
                        } else {
                            rustterm::terminal::BlockCopy::Output
                        },
                        cx,
                    );
                }
            }
            Action::SelectBlock => {
                if let Some(id) = block {
                    self.select_block(id, cx);
                }
            }
            Action::Find => self.open_search(window, cx),
            Action::Bottom => self.send(Command::ScrollToBottom, cx),
        }
    }

    pub(super) fn navigate_context_menu(&mut self, event: &KeyDownEvent) {
        let enabled: Vec<_> = self
            .context_actions()
            .map(|(action, _, _)| self.context_action_enabled(action))
            .collect();
        if let Some(index) = ui::popup::next_index(event, self.context_menu_index, &enabled) {
            self.context_menu_index = index;
            self.menu_scroll.scroll_to_item(index);
        }
    }

    pub(super) fn activate_context_item(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.context_actions().nth(self.context_menu_index);
        if let Some((action, _, _)) = selected {
            self.context_menu_action(action, window, cx);
        }
    }

    pub(super) fn render_context_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let position = self.menu?.context?.position;
        let bounds = self.bounds?;
        // The pane can be smaller than the window. Constrain both size and anchor
        // before letting GPUI fit the popup to the window's visible bounds.
        let width = (f32::from(bounds.size.width) - 8.).clamp(1., 296.);
        let height = (f32::from(bounds.size.height) - 8.).clamp(
            1.,
            self.context_actions().count() as f32 * ui::metrics::ROW + 2. * ui::popup::PADDING,
        );
        let position = ui::popup::fit(position, gpui::size(px(width), px(height)), bounds).origin;
        let rendering = self.window_state.rendering(cx);
        let mut popup = ui::popup::surface(rendering, ("terminal-context-menu", self.index))
            .w(px(width))
            .max_h(px(height))
            .overflow_y_scroll()
            .map(ui::preserve_scroll_axes)
            .track_scroll(&self.menu_scroll)
            .track_focus(&self.menu_focus)
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation());
        for (index, (action, label, shortcut)) in self.context_actions().enumerate() {
            let shortcut = if matches!(action, Action::Find) {
                self.settings
                    .shortcuts
                    .label(rustterm::config::ShortcutAction::Search)
            } else {
                shortcut
            };
            let enabled = self.context_action_enabled(action);
            popup = popup.child(
                ui::popup::row(
                    ("terminal-context-action", index),
                    enabled,
                    index == self.context_menu_index,
                )
                .when(!enabled, |row| {
                    row.tooltip(ui::hint(tr(self.context_disabled_reason(action))))
                })
                .when(enabled, |d| {
                    d.on_mouse_move(cx.listener(move |this, _, _, cx| {
                        if this.context_menu_index != index
                            && let Some(menu) = &mut this.menu
                            && !menu.cancelling()
                        {
                            menu.pressed = None;
                            this.context_menu_index = index;
                            cx.notify();
                        }
                    }))
                })
                .child(div().flex_1().min_w_0().truncate().child(tr(label)))
                .when(width >= 260., |d| {
                    d.child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(9.))
                            .text_color(rgb(ui::colors().muted))
                            .child(shortcut.to_owned()),
                    )
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.context_menu_action(action, window, cx);
                })),
            );
        }
        Some(
            div()
                .absolute()
                .inset_0()
                .cursor(CursorStyle::Arrow)
                .occlude()
                .on_any_mouse_down(cx.listener(|this, _, window, cx| {
                    this.cancel_menu(window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                }))
                .on_mouse_move(|_, _, cx| cx.stop_propagation())
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(
                    anchored()
                        .position(position)
                        .child(ui::scrollable(popup, Some(self.menu_scroll.clone()))),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{connected_pair, terminal};
    use super::*;

    #[gpui::test]
    fn plain_context_menu_fits_at_the_bottom_and_end_reveals_search_in_a_short_pane(
        app: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (session, _peer) = connected_pair();
        let (pane, ref mut cx) = terminal(app, session, &dir);
        cx.update(|window, cx| {
            window.activate_window();
            pane.read(cx).focus.clone().focus(window, cx);
        });
        cx.run_until_parked();
        pane.update_in(cx, |pane, window, cx| {
            let bounds = pane.bounds.unwrap();
            pane.open_context_menu(
                gpui::point(bounds.left() + px(8.), bounds.bottom() - px(2.)),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            let bottom_gap = pane.bounds.unwrap().bottom() - pane.menu_scroll.bounds().bottom();
            assert!(
                bottom_gap.abs() < px(2.),
                "hidden commands left a {bottom_gap:?} gap"
            );
        });
        pane.update_in(cx, |pane, window, cx| pane.close_menu(window, cx));
        cx.simulate_resize(gpui::size(px(440.), px(130.)));
        cx.run_until_parked();
        cx.simulate_keystrokes("shift-f10 end");
        pane.read_with(cx, |pane, _| {
            let menu = &pane.menu_scroll;
            let search = menu.bounds_for_item(3).unwrap();
            assert!(search.bottom() + menu.offset().y <= menu.bounds().bottom());
        });
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.run_until_parked();
        assert!(pane.read_with(cx, |pane, _| pane.search_origin.is_some()));
        pane.update_in(cx, |pane, _, cx| pane.close(cx));
    }
}
