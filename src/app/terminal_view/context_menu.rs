use super::TerminalView;
use crate::app::ui;
use gpui::{
    AnyElement, Context, CursorStyle, KeyDownEvent, Pixels, Point, Window, anchored, div,
    prelude::*, px, rgb,
};
use rustterm::i18n::messages as i18n_key;
use rustterm::{i18n::tr, session::Command, terminal::TerminalLink};

pub(super) struct ContextTarget {
    position: Point<Pixels>,
    run: Option<rustterm::config::Uuid>,
    // Keep the original target as output scrolls. The session reads the
    // actual text by ID at copy time, subject to its history and size limits.
    block: Option<CommandTarget>,
    link: Option<TerminalLink>,
}

struct CommandTarget {
    id: u64,
    has_command: bool,
    has_output: bool,
}

#[derive(Clone, Copy)]
pub(in crate::app) enum Action {
    Copy,
    CopyLink,
    OpenLink,
    Paste,
    SelectAll,
    SelectBlock,
    CopyCommand,
    CopyOutput,
    Find,
    Bottom,
}

const ACTIONS: [(Action, &str, &str); 7] = [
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
        self.show_context_menu(
            position,
            self.block_at_position(position),
            self.link_at_position(position, cx),
            window,
            cx,
        );
    }

    pub(super) fn show_context_menu(
        &mut self,
        position: Point<Pixels>,
        block: Option<u64>,
        link: Option<TerminalLink>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.content_visible() || self.chrome_blocked(cx) {
            return;
        }
        let block = block
            .and_then(|id| self.visible_block(id))
            .map(|block| CommandTarget {
                id: block.marker.id,
                has_command: !block.details.command.is_empty(),
                has_output: block.marker.output_rows > 0,
            });
        self.begin_menu(
            Some(ContextTarget {
                position,
                run: self.history_run(),
                block,
                link,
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
        let Some(bounds) = self.bounds else { return };
        let Some(snapshot) = self.snapshot.as_deref() else {
            return self.show_context_menu(bounds.origin, None, None, window, cx);
        };
        if let Some(block) = snapshot.focused_command_block() {
            let position = self.cell_origin(bounds, block.rows.start + 1, 0);
            return self.show_context_menu(position, Some(block.marker.id), None, window, cx);
        }
        if !snapshot.has_selection
            && snapshot.cursor.row >= snapshot.lines.len()
            && let Some((heading, height)) = self.pinned_command()
        {
            let position = gpui::point(bounds.left() + px(super::PADDING), bounds.top() + height);
            return self.show_context_menu(position, Some(heading.id), None, window, cx);
        }
        // The popup can be clamped to the viewport. Its link must come from
        // a real selected cell or visible cursor, never that fallback position.
        let cell = if snapshot.has_selection {
            snapshot.lines.iter().enumerate().find_map(|(row, line)| {
                let column = line.cells.iter().position(|cell| cell.selected)?;
                Some((column, row))
            })
        } else {
            snapshot
                .cursor
                .visible
                .then_some((snapshot.cursor.column, snapshot.cursor.row))
        };
        let position = match cell {
            Some((column, row)) if snapshot.has_selection => {
                self.cell_origin(bounds, row + 1, column)
            }
            _ => self.cursor_bounds().unwrap_or(bounds).origin,
        };
        self.show_context_menu(
            position,
            super::folding::keyboard_block(snapshot),
            cell.and_then(|(column, row)| self.link_at_cell(column, row)),
            window,
            cx,
        );
    }

    fn context_target(&self) -> Option<&ContextTarget> {
        self.menu.as_ref()?.context.as_ref()
    }

    fn current_target(&self) -> Option<&ContextTarget> {
        let run = self.history_run()?;
        self.context_target()
            .filter(|target| !self.show_final_alternate && target.run == Some(run))
    }

    fn visible_block(&self, id: u64) -> Option<&rustterm::terminal::CommandBlock> {
        self.snapshot
            .as_ref()?
            .command_blocks
            .iter()
            .find(|block| block.marker.id == id)
    }

    fn command_target(&self) -> Option<&CommandTarget> {
        self.current_target()?.block.as_ref()
    }

    fn selected_menu_block(&self) -> Option<&rustterm::terminal::CommandBlock> {
        self.visible_block(self.command_target()?.id)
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
            Action::CopyLink | Action::OpenLink | Action::Paste => {
                i18n_key::TERMINAL_NEEDS_LIVE_INPUT
            }
            Action::SelectAll | Action::Find => i18n_key::TERMINAL_NO_CONTENT,
            Action::CopyOutput if self.command_target().is_some() => {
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
            Action::CopyLink => self
                .current_target()
                .is_some_and(|target| target.link.is_some()),
            Action::OpenLink => self
                .current_target()
                .and_then(|target| target.link.as_ref())
                .is_some_and(|link| self.can_open_link(link)),
            Action::Paste => self.can_send_input(),
            Action::SelectAll => {
                !self.show_final_alternate && self.snapshot.as_ref().is_some_and(|s| s.has_content)
            }
            Action::SelectBlock => self.selected_menu_block().is_some(),
            Action::CopyCommand => self.command_target().is_some_and(|block| block.has_command),
            Action::CopyOutput => self.command_target().is_some_and(|target| {
                self.visible_block(target.id)
                    .map_or(target.has_output, |block| block.marker.output_rows > 0)
            }),
            Action::Find => self.snapshot.is_some(),
            Action::Bottom => {
                !self.show_final_alternate
                    && self.snapshot.as_ref().is_some_and(|s| s.display_offset > 0)
            }
        }
    }

    fn context_actions(&self) -> impl Iterator<Item = (Action, &'static str, &'static str)> {
        let target = self.context_target();
        let link_actions = target.and_then(|target| target.link.as_ref()).map(|link| {
            let (copy, open) = match link {
                TerminalLink::Url(_) => (
                    i18n_key::TERMINAL_COPY_LINK_ADDRESS,
                    i18n_key::TERMINAL_OPEN_LINK,
                ),
                TerminalLink::RemotePath(_) => (
                    i18n_key::SFTP_COPY_REMOTE_PATH,
                    i18n_key::TERMINAL_REVEAL_REMOTE_PATH,
                ),
            };
            [(Action::CopyLink, copy, ""), (Action::OpenLink, open, "")]
        });
        std::iter::once((
            Action::Copy,
            i18n_key::WORKSPACE_COPY_SELECTION,
            "Ctrl+Shift+C",
        ))
        .chain(link_actions.into_iter().flatten())
        .chain(ACTIONS.into_iter().filter(move |(action, _, _)| {
            let block = target.and_then(|target| target.block.as_ref());
            match action {
                Action::CopyCommand => block.is_some_and(|block| block.has_command),
                Action::SelectBlock | Action::CopyOutput => block.is_some(),
                _ => true,
            }
        }))
    }

    pub(super) fn context_menu_action(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .menu
            .as_ref()
            .is_some_and(|menu| menu.context.is_some() && !menu.cancelling())
            || self.window_state.is_locked()
            || self.chrome_blocked(cx)
            || !self.context_action_enabled(action)
        {
            return;
        }
        let Some(target) = self.menu.as_mut().and_then(|menu| menu.context.take()) else {
            return;
        };
        if matches!(
            action,
            Action::Copy
                | Action::CopyLink
                | Action::CopyCommand
                | Action::CopyOutput
                | Action::OpenLink
                | Action::Bottom
        ) {
            self.close_menu_restoring_focus(window, cx);
        } else {
            self.close_menu(window, cx);
        }
        self.run_terminal_action(action, Some(target), window, cx);
    }

    pub(super) fn run_terminal_action(
        &mut self,
        action: Action,
        target: Option<ContextTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            Action::Copy => self.copy_selection(cx),
            Action::CopyLink => {
                if let Some(TerminalLink::Url(text) | TerminalLink::RemotePath(text)) =
                    target.and_then(|t| t.link)
                {
                    crate::app::clipboard::write(cx, gpui::ClipboardItem::new_string(text));
                }
            }
            Action::OpenLink => {
                if let Some(link) = target.and_then(|t| t.link) {
                    self.open_link(link, cx);
                }
            }
            Action::Paste => self.paste(window, cx),
            Action::SelectAll => self.select(Command::SelectAll, cx),
            Action::CopyCommand | Action::CopyOutput => {
                if let Some(block) = target.and_then(|t| t.block) {
                    self.copy_block(
                        block.id,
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
                if let Some(block) = target.and_then(|t| t.block) {
                    self.select_block(block.id, cx);
                }
            }
            Action::Find => self.open_search(window, cx),
            Action::Bottom => self.scroll_viewport(Command::ScrollToBottom, cx),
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

    pub(super) fn selected_context_action(&self) -> Option<Action> {
        let (action, _, _) = self.context_actions().nth(self.context_menu_index)?;
        self.context_action_enabled(action).then_some(action)
    }

    pub(super) fn render_context_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let position = self.context_target()?.position;
        let bounds = self.bounds?;
        // The pane can be smaller than the window. Constrain both size and anchor
        // before letting GPUI fit the popup to the window's visible bounds.
        let width = (f32::from(bounds.size.width) - 8.).clamp(1., 296.);
        let height = (f32::from(bounds.size.height) - 8.).clamp(
            1.,
            self.context_actions().count() as f32 * ui::metrics::ROW + 2. * ui::popup::PADDING,
        );
        let position = ui::popup::fit(position, gpui::size(px(width), px(height)), bounds).origin;
        let mut popup = self
            .menu_surface("terminal-context-menu", cx)
            .w(px(width))
            .max_h(px(height));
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
                .debug_selector(move || format!("terminal-context-{label}"))
                .when(!enabled, |row| {
                    row.tooltip(ui::hint(tr(self.context_disabled_reason(action))))
                })
                .when(enabled, |d| {
                    d.on_mouse_move(ui::popup::select_on_hover(cx, move |this, _, cx| {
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
                    this.close_menu_restoring_focus(window, cx);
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

    fn right_click(cx: &mut gpui::VisualTestContext, hit: Point<Pixels>) {
        cx.simulate_mouse_down(hit, gpui::MouseButton::Right, Default::default());
        cx.simulate_mouse_up(hit, gpui::MouseButton::Right, Default::default());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn link_menu_uses_the_actual_keyboard_target_in_scrollback(app: &mut gpui::TestAppContext) {
        use rustterm::terminal::{SelectionKind, Terminal};
        let dir = tempfile::tempdir().unwrap();
        let (session, _peer) = connected_pair();
        let (pane, ref mut cx) = terminal(app, session, &dir);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let mut grid = Terminal::new(80, 4, 100);
        grid.feed(b"first\r\nsecond\r\nthird\r\nhttps://example.org/history\r\n$ ");
        grid.scroll(1);
        let snapshot = grid.snapshot();
        assert!(!snapshot.cursor.visible);
        assert!(snapshot.link_at(2, 3).is_some());
        pane.update_in(cx, |view, window, cx| {
            view.snapshot = Some(std::sync::Arc::new(snapshot));
            view.open_keyboard_context_menu(window, cx);
            assert!(
                !view
                    .context_actions()
                    .any(|(action, _, _)| matches!(action, Action::OpenLink)),
                "the offscreen cursor picked up the last visible row"
            );
            view.close_menu(window, cx);
            grid.begin_selection(2, 3, SelectionKind::Word);
            view.snapshot = Some(std::sync::Arc::new(grid.snapshot()));
            view.open_keyboard_context_menu(window, cx);
            assert!(
                view.context_actions()
                    .any(|(action, _, _)| matches!(action, Action::OpenLink))
            );
            assert!(matches!(view.selected_context_action(), Some(Action::Copy)));
        });
    }

    #[gpui::test]
    fn switching_windows_with_an_output_menu_restores_the_original_input(
        app: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, _peer) = super::super::test_support::focused_terminal(app, &dir);
        cx.simulate_keystrokes("ctrl-shift-f");
        cx.simulate_input("error X");
        cx.simulate_keystrokes("shift-left");
        let hit = pane.read_with(cx, |view, _| view.bounds.unwrap().center());
        right_click(cx, hit);
        assert!(pane.read_with(cx, |view, _| view.menu.is_some()));
        crate::app::switch_windows(cx);
        cx.simulate_input("42");
        cx.update(|window, cx| {
            let view = pane.read(cx);
            assert!(view.menu.is_none());
            assert_eq!(view.search_input.read(cx).value(), "error 42");
            assert!(!view.focus.is_focused(window));
        });

        cx.simulate_keystrokes("escape shift-f10");
        assert!(pane.read_with(cx, |view, _| view.menu.is_some()));
        crate::app::switch_windows(cx);
        cx.update(|window, cx| {
            let view = pane.read(cx);
            assert!(view.menu.is_none());
            assert!(view.focus.is_focused(window));
        });
    }

    #[gpui::test]
    fn link_menu_copy_returns_to_the_search_instead_of_typing_in_the_shell(
        app: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (session, _peer) = connected_pair();
        let (pane, ref mut cx) = terminal(app, session, &dir);
        pane.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.open_search(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("error X");
        cx.simulate_keystrokes("shift-left");
        cx.run_until_parked();
        let hit = pane.update_in(cx, |view, _, _| {
            let mut grid = rustterm::terminal::Terminal::new(80, 12, 100);
            grid.feed(b"https://example.org/logs\r\n");
            view.snapshot = Some(std::sync::Arc::new(grid.snapshot()));
            view.cell_origin(view.bounds.unwrap(), 0, 9) + gpui::point(px(1.), px(1.))
        });
        right_click(cx, hit);
        let copy = cx
            .debug_bounds("terminal-context-terminal-copy-link-address")
            .unwrap();
        cx.simulate_click(copy.center(), Default::default());
        cx.run_until_parked();
        cx.simulate_input("42");
        pane.read_with(cx, |view, cx| {
            assert_eq!(view.search_input.read(cx).value(), "error 42")
        });
    }

    #[gpui::test]
    fn context_scroll_to_bottom_keeps_the_terminal_search_selection(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::test_support::{focused_terminal, wait_for_terminal};
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, mut peer) = focused_terminal(app, &dir);
        peer.write_all(&b"output\r\n".repeat(100)).unwrap();
        wait_for_terminal(&pane, cx, "scrollback", |view, _| {
            view.snapshot.as_ref().is_some_and(|s| s.history_size > 0)
        });
        pane.update_in(cx, |view, window, cx| {
            view.open_search(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("error X");
        cx.simulate_keystrokes("shift-left");
        cx.run_until_parked();
        pane.update_in(cx, |view, _, cx| view.send(Command::Scroll(3), cx));
        wait_for_terminal(&pane, cx, "history", |view, _| {
            view.snapshot.as_ref().is_some_and(|s| s.display_offset > 0)
        });
        // Tab from the query to Match case before using the output menu.
        cx.update(|window, cx| window.focus_next(cx));
        cx.run_until_parked();
        let hit = pane.read_with(cx, |view, _| view.bounds.unwrap().center());
        right_click(cx, hit);
        let bottom = cx
            .debug_bounds("terminal-context-terminal-scroll-to-bottom")
            .unwrap();
        cx.simulate_click(bottom.center(), Default::default());
        wait_for_terminal(&pane, cx, "bottom", |view, _| {
            view.snapshot
                .as_ref()
                .is_some_and(|s| s.display_offset == 0)
        });
        cx.simulate_input("42");
        pane.read_with(cx, |view, cx| {
            assert!(view.menu.is_none());
            assert_eq!(view.search_input.read(cx).value(), "error 42");
        });
    }

    #[gpui::test]
    fn pressing_disabled_copy_output_does_not_copy_late_output(app: &mut gpui::TestAppContext) {
        use super::super::test_support::{focused_terminal, wait_for_terminal};
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, mut peer) = focused_terminal(app, &dir);
        peer.write_all(b"\x1b]133;A\x07$ \x1b]133;B\x07build\r\n\x1b]133;C\x07")
            .unwrap();
        wait_for_terminal(&pane, cx, "running command", |view, _| {
            view.snapshot
                .as_ref()
                .is_some_and(|s| !s.command_blocks.is_empty())
        });
        let hit = pane.read_with(cx, |view, _| {
            view.cell_origin(view.bounds.unwrap(), 0, 0) + gpui::point(px(1.), px(1.))
        });
        right_click(cx, hit);
        let copy = cx
            .debug_bounds("terminal-context-terminal-copy-command-output")
            .unwrap()
            .center();
        assert!(!pane.read_with(cx, |view, _| {
            view.context_action_enabled(Action::CopyOutput)
        }));
        cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("prior".into())));
        cx.simulate_mouse_down(copy, gpui::MouseButton::Left, Default::default());
        peer.write_all(b"done\r\n\x1b]133;D;0\x07").unwrap();
        wait_for_terminal(&pane, cx, "copy available", |view, _| {
            view.context_action_enabled(Action::CopyOutput)
        });
        cx.simulate_mouse_up(copy, gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        pane.read_with(cx, |view, cx| {
            assert!(view.menu.is_some(), "mouse up activated a disabled copy");
            assert_eq!(
                cx.read_from_clipboard().and_then(|i| i.text()).as_deref(),
                Some("prior")
            );
        });
        cx.simulate_click(copy, Default::default());
        wait_for_terminal(&pane, cx, "explicit copy", |_, cx| {
            cx.read_from_clipboard().and_then(|i| i.text()).as_deref() == Some("done\n")
        });
    }

    #[gpui::test]
    fn command_menu_copies_the_original_output_after_it_scrolls_off_screen(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::test_support::{focused_terminal, wait_for_terminal};
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, mut peer) = focused_terminal(app, &dir);
        peer.write_all(
            b"\x1b]133;A\x07$ \x1b]133;B\x07build\r\n\x1b]133;C\x07original\r\n\x1b]133;D;0\x07",
        )
        .unwrap();
        wait_for_terminal(&pane, cx, "first command", |view, _| {
            view.snapshot
                .as_ref()
                .unwrap()
                .command_blocks
                .iter()
                .any(|b| b.marker.output_rows == 1)
        });
        let (hit, rows) = pane.read_with(cx, |view, _| {
            let cell = view.cell_origin(view.bounds.unwrap(), 1, 0);
            (
                cell + gpui::point(px(1.), px(1.)),
                view.snapshot.as_ref().unwrap().rows,
            )
        });
        right_click(cx, hit);
        let copy = cx
            .debug_bounds("terminal-context-terminal-copy-command-output")
            .unwrap()
            .center();
        write!(
            peer,
            "\x1b]133;A\x07$ \x1b]133;B\x07watch\r\n\x1b]133;C\x07{}",
            "next\r\n".repeat(usize::from(rows))
        )
        .unwrap();
        wait_for_terminal(&pane, cx, "command in scrollback", |view, _| {
            let frame = view.snapshot.as_ref().unwrap();
            frame.history_size > 1
                && frame
                    .command_blocks
                    .iter()
                    .all(|b| b.details.command != "build")
        });
        cx.simulate_click(copy, Default::default());
        cx.run_until_parked();
        pane.read_with(cx, |view, _| {
            assert!(view.menu.is_none(), "copy output became unavailable")
        });
        wait_for_terminal(&pane, cx, "original command output", |_, cx| {
            cx.read_from_clipboard().and_then(|i| i.text()).as_deref() == Some("original\n")
        });
    }

    #[gpui::test]
    fn link_menu_copies_the_original_url_after_output_moves(app: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (session, _peer) = connected_pair();
        let (pane, ref mut cx) = terminal(app, session, &dir);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let line = |url: &str| {
            let mut grid = rustterm::terminal::Terminal::new(80, 12, 100);
            grid.feed(format!("site=<{url}>\r\n").as_bytes());
            std::sync::Arc::new(grid.snapshot())
        };
        let hit = pane.update_in(cx, |view, _, _| {
            view.snapshot = Some(line("https://example.org/api?a=1&b=2"));
            view.cell_origin(view.bounds.unwrap(), 0, 9) + gpui::point(px(1.), px(1.))
        });
        right_click(cx, hit);
        let copy = cx
            .debug_bounds("terminal-context-terminal-copy-link-address")
            .expect("right-click on a URL should offer its full address");
        pane.update_in(cx, |view, _, cx| {
            view.snapshot = Some(line("https://example.org/changed"));
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_click(copy.center(), Default::default());
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, cx| cx.read_from_clipboard().and_then(|i| i.text()))
                .as_deref(),
            Some("https://example.org/api?a=1&b=2")
        );
        assert!(cx.cx.opened_url().is_none());
        pane.update_in(cx, |view, _, _| {
            view.snapshot = Some(line("https://example.org/next"))
        });
        right_click(cx, hit);
        let open = cx
            .debug_bounds("terminal-context-terminal-open-link")
            .unwrap();
        cx.simulate_click(open.center(), Default::default());
        assert_eq!(
            cx.cx.opened_url().as_deref(),
            Some("https://example.org/next")
        );
        right_click(cx, hit + gpui::point(px(0.), px(40.)));
        assert!(
            cx.debug_bounds("terminal-context-terminal-open-link")
                .is_none()
        );
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn link_menu_reveals_the_ssh_path_without_diagnostics_in_the_same_run(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::pane::PaneEvent;
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        let (_server, config, [session, next]) = crate::app::test_ssh::with_session_outputs(
            dir.path(),
            [
                ("/srv", "(/srv/项目/src/main.rs:10:4)\r\n"),
                ("/opt", "new session\r\n"),
            ],
            |_| {},
        );
        let original = session.id();
        let (pane, ref mut cx) = super::super::test_support::terminal_pane(
            app,
            session,
            &dir,
            7,
            Some(rustterm::config::Profile::ssh("Test", config)),
        );
        cx.update(|window, _| window.activate_window());
        let wait_for_path = |cx: &mut gpui::VisualTestContext| {
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                cx.run_until_parked();
                if let Some(hit) = pane.read_with(cx, |view, _| {
                    if view.resize.is_pending() {
                        return None;
                    }
                    view.snapshot.as_ref()?.link_at(2, 0)?;
                    Some(view.cell_origin(view.bounds?, 0, 2) + gpui::point(px(1.), px(1.)))
                }) {
                    break hit;
                }
                assert!(Instant::now() < deadline, "missing SSH path");
                std::thread::sleep(Duration::from_millis(5));
                cx.background_executor
                    .advance_clock(Duration::from_millis(30));
            }
        };
        let hit = wait_for_path(cx);
        let mut events = cx.cx.events(&pane);
        right_click(cx, hit);
        let copy = cx
            .debug_bounds("terminal-context-sftp-copy-remote-path")
            .expect("missing copy path action");
        cx.simulate_click(copy.center(), Default::default());
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, cx| cx.read_from_clipboard().and_then(|i| i.text()))
                .as_deref(),
            Some("/srv/项目/src/main.rs")
        );
        right_click(cx, hit);
        let reveal = cx
            .debug_bounds("terminal-context-terminal-reveal-remote-path")
            .unwrap();
        cx.simulate_click(reveal.center(), Default::default());
        cx.run_until_parked();
        let reveals: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
            .filter_map(|event| match event {
                PaneEvent::RevealRemotePath { index, run, path } => Some((index, run, path)),
                _ => None,
            })
            .collect();
        assert_eq!(
            reveals,
            [(7, original, "/srv/项目/src/main.rs".to_string())]
        );

        pane.update_in(cx, |view, window, cx| {
            view.reconnect(next, cx);
            view.choose_run(0, window, cx);
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("other".into()));
        });
        let hit = wait_for_path(cx);
        cx.simulate_click(hit, gpui::Modifiers::control());
        right_click(cx, hit);
        let copy = cx
            .debug_bounds("terminal-context-sftp-copy-remote-path")
            .expect("an archived path should still be copyable");
        if let Some(reveal) = cx.debug_bounds("terminal-context-terminal-reveal-remote-path") {
            cx.simulate_click(reveal.center(), Default::default());
        }
        cx.simulate_click(copy.center(), Default::default());
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, cx| cx.read_from_clipboard().and_then(|i| i.text()))
                .as_deref(),
            Some("/srv/项目/src/main.rs")
        );
        assert!(
            !std::iter::from_fn(|| events.try_recv().ok())
                .any(|event| matches!(event, PaneEvent::RevealRemotePath { .. }))
        );
    }

    #[gpui::test]
    fn navigating_commands_on_one_screen_retargets_find_and_copy(app: &mut gpui::TestAppContext) {
        use rustterm::terminal::{SelectionKind, Terminal};
        let dir = tempfile::tempdir().unwrap();
        let (session, _peer) = connected_pair();
        let (pane, ref mut cx) = terminal(app, session, &dir);
        let mut grid = Terminal::new(40, 12, 100);
        // An empty submission has a fold marker but no command history record.
        for command in ["", "build", "test"] {
            grid.feed(
                format!("\x1b]133;A\x07$ \x1b]133;B\x07{command}\r\n\x1b]133;C\x07").as_bytes(),
            );
            grid.feed(b"result\r\n\x1b]133;D;0\x07");
        }
        grid.feed(b"next> ");
        grid.navigate_command(true, false);
        grid.navigate_command(true, false);
        let snapshot = grid.snapshot();
        assert_eq!(snapshot.history_size, 0);
        let build = &snapshot.command_blocks[1];
        assert_eq!(build.details.command, "build");
        assert_ne!(snapshot.shell.focused_command, Some(build.marker.id));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        pane.update_in(cx, |view, window, cx| {
            view.snapshot = Some(std::sync::Arc::new(grid.snapshot()));
            assert_eq!(view.search_command(cx), Some(build.marker.id));
            view.open_keyboard_context_menu(window, cx);
            assert_eq!(view.selected_menu_block().unwrap().details.command, "build");
            assert!(view.context_action_enabled(Action::CopyCommand));
            view.close_menu(window, cx);

            view.show_context_menu(
                view.bounds.unwrap().origin,
                Some(snapshot.command_blocks[0].marker.id),
                None,
                window,
                cx,
            );
            assert!(!view.context_action_enabled(Action::CopyCommand));
            assert!(view.context_action_enabled(Action::CopyOutput));
            view.close_menu(window, cx);

            grid.begin_selection(3, 4, SelectionKind::Word);
            view.snapshot = Some(std::sync::Arc::new(grid.snapshot()));
            assert_eq!(
                view.search_command(cx),
                Some(snapshot.command_blocks[2].marker.id)
            );
            grid.clear_selection();
            grid.scroll_to_bottom();
            view.snapshot = Some(std::sync::Arc::new(grid.snapshot()));
            assert_eq!(
                view.search_command(cx),
                Some(snapshot.command_blocks[2].marker.id)
            );
            view.close(cx);
        });
    }

    #[gpui::test]
    fn pinned_command_covers_links_under_the_whole_heading(app: &mut gpui::TestAppContext) {
        use super::super::test_support::{focused_terminal, wait_for_terminal};
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, mut peer) = focused_terminal(app, &dir);
        let rows = pane.read_with(cx, |view, _| view.resize.requested_size().1);
        write!(
            peer,
            "\x1b]133;A\x07$ \x1b]133;B\x07build\r\n\x1b]133;C\x07{}\x1b]133;D;0\x07",
            "https://example.org/log\r\n".repeat(usize::from(rows) + 2)
        )
        .unwrap();
        wait_for_terminal(&pane, cx, "pinned command", |view, _| {
            view.pinned_command().is_some()
        });
        pane.read_with(cx, |view, _| {
            assert_eq!(view.pinned_command().unwrap().0.text, "$ build");
            assert!(view.snapshot.as_ref().unwrap().link_at(3, 0).is_some());
        });
        let (covered, margin, visible) = pane.read_with(cx, |view, _| {
            let bounds = view.bounds.unwrap();
            let offset = gpui::point(px(2.), px(2.));
            (
                view.cell_origin(bounds, 0, 3) + offset,
                bounds.origin + offset,
                view.cell_origin(bounds, 1, 3) + offset,
            )
        });
        cx.run_until_parked();
        cx.simulate_mouse_move(covered, None, Default::default());
        cx.simulate_modifiers_change(gpui::Modifiers::control());
        pane.read_with(cx, |view, cx| {
            assert!(view.hovered_link(cx).is_none(), "hovered through heading")
        });
        cx.simulate_modifiers_change(Default::default());
        for hit in [covered, margin] {
            right_click(cx, hit);
            pane.update_in(cx, |view, window, cx| {
                let target = view.context_target().unwrap();
                assert!(
                    target.link.is_none(),
                    "URL behind the heading became the target"
                );
                assert_eq!(view.selected_menu_block().unwrap().details.command, "build");
                view.close_menu(window, cx);
            });
            cx.run_until_parked();
        }
        right_click(cx, visible);
        assert!(
            cx.debug_bounds("terminal-context-terminal-copy-link-address")
                .is_some()
        );
    }

    #[gpui::test]
    fn keyboard_menu_follows_the_pinned_command_and_visible_selection(
        app: &mut gpui::TestAppContext,
    ) {
        use rustterm::terminal::{SelectionKind, Terminal};
        let dir = tempfile::tempdir().unwrap();
        let (session, _peer) = connected_pair();
        let (pane, ref mut cx) = terminal(app, session, &dir);
        let mut grid = Terminal::new(40, 8, 100);
        for command in ["build", "test"] {
            grid.feed(
                format!("\x1b]133;A\x07$ \x1b]133;B\x07{command}\r\n\x1b]133;C\x07").as_bytes(),
            );
            grid.feed(b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\n\x1b]133;D;0\x07");
        }
        grid.feed(b"next> ");
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        pane.update_in(cx, |view, window, cx| {
            grid.scroll_to(3);
            let snapshot = grid.snapshot();
            assert_eq!(snapshot.sticky_command.as_ref().unwrap().text, "$ build");
            let top = view.bounds.unwrap().top() + px(super::super::PADDING);
            view.snapshot = Some(std::sync::Arc::new(snapshot));
            view.open_keyboard_context_menu(window, cx);
            assert_eq!(view.selected_menu_block().unwrap().details.command, "build");
            let anchor = view.context_target().unwrap().position.y;
            assert!(anchor >= top && anchor <= top + view.line_height);
            view.close_menu(window, cx);

            grid.begin_selection(3, 4, SelectionKind::Word);
            view.snapshot = Some(std::sync::Arc::new(grid.snapshot()));
            view.open_keyboard_context_menu(window, cx);
            assert_eq!(view.selected_menu_block().unwrap().details.command, "test");
            let anchor = view.context_target().unwrap().position.y;
            assert_eq!(anchor, top + view.line_height * 5.);
            view.close_menu(window, cx);

            grid.clear_selection();
            grid.scroll_to_bottom();
            view.snapshot = Some(std::sync::Arc::new(grid.snapshot()));
            view.open_keyboard_context_menu(window, cx);
            assert_eq!(view.selected_menu_block().unwrap().details.command, "test");
            assert_eq!(
                view.context_target().unwrap().position,
                view.cursor_bounds().unwrap().origin
            );
            view.close(cx);
        });
    }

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
        cx.simulate_keystrokes("ctrl-enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("ctrl-enter").unwrap(),
        });
        cx.run_until_parked();
        assert!(pane.read_with(cx, |pane, _| pane.menu.is_some()
            && pane.search_origin.is_none()));
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.run_until_parked();
        assert!(pane.read_with(cx, |pane, _| pane.search_origin.is_some()));
        pane.update_in(cx, |pane, _, cx| pane.close(cx));
    }
}
