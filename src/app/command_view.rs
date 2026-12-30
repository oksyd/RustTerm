use crate::app::{
    terminal_view::TerminalView,
    text_input::{MIN_MULTILINE_HEIGHT, TextInput},
    ui::{self, ButtonStyle, Icon},
};
use gpui::{
    AnyElement, App, Bounds, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent,
    MouseButton, MouseDownEvent, Pixels, Point, Render, ScrollHandle, Subscription, Window, div,
    point, prelude::*, px, rgb,
};
use rustterm::i18n::messages as i18n_key;
use rustterm::{config::Uuid, i18n::tr, terminal::ShellCommand};
use std::sync::Arc;

mod menu;

// One line for the command, one for its directory and exit status.
// Only the selected command can grow beyond these two lines.
const COMMAND_ROW_HEIGHT: f32 = 2. * ui::metrics::ROW;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Execution {
    run: Uuid,
    command: u64,
}

#[derive(Clone, Copy)]
struct CommandMenu {
    target: Execution,
    position: Point<Pixels>,
    index: usize,
    return_to_output: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum CommandHistoryEvent {
    Close,
    Reveal { run: Uuid, command: u64 },
    Insert { run: Uuid, command: u64 },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Selection {
    Latest,
    // Keep the expanded command stable while scrolling. Only an explicit
    // selection remains pinned once the list is back at the top.
    Browsing(u64),
    Reading(u64),
    Expired,
}

pub struct CommandHistoryView {
    terminal: Entity<TerminalView>,
    run: Option<Uuid>,
    records: Arc<[ShellCommand]>,
    selection: Selection,
    page_up_target: Option<Execution>,
    integration_enabled: bool,
    integration_available: bool,
    insertion_available: bool,
    location_unavailable: Option<&'static str>,
    focus: FocusHandle,
    focused_output: Option<(Execution, FocusHandle)>,
    resume_output: bool,
    scroll: ScrollHandle,
    bounds: Option<Bounds<Pixels>>,
    menu: Option<CommandMenu>,
    pressed: Option<menu::Pressed>,
    menu_focus: FocusHandle,
    menu_scroll: ScrollHandle,
    _window_events: [Subscription; 3],
    _observe: Subscription,
}

fn command_output(command: &ShellCommand) -> Result<&str, &'static str> {
    match command.output.as_deref() {
        Some("") => Err(i18n_key::TERMINAL_THIS_COMMAND_PRODUCED_NO_OUTPUT),
        Some(output) => Ok(output),
        None if command.output_cache_disabled => {
            Err(i18n_key::TERMINAL_COMMAND_OUTPUT_CACHE_WAS_DISABLED)
        }
        None => Err(i18n_key::TERMINAL_COMMAND_OUTPUT_IS_NO_LONGER_RETAINED_OR_EXCEEDS_64_KIB),
    }
}

impl EventEmitter<CommandHistoryEvent> for CommandHistoryView {}
impl Focusable for CommandHistoryView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl CommandHistoryView {
    pub fn new(
        terminal: Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let _observe = cx.observe(&terminal, |this, _, cx| {
            this.sync(cx);
        });
        let run = terminal.read(cx).history_run();
        let records = terminal.read(cx).command_records();
        let integration_enabled = terminal.read(cx).history_integration_enabled();
        let integration_available = terminal.read(cx).can_enable_shell_integration(cx);
        let insertion_available =
            run.is_some_and(|run| terminal.read(cx).can_insert_history_command(run));
        let location_unavailable = terminal.read(cx).command_location_unavailable();
        let focus = cx.focus_handle().tab_stop(true);
        let menu_focus = cx.focus_handle();
        let _window_events = Self::window_events(&focus, &menu_focus, window, cx);
        Self {
            terminal,
            run,
            records,
            selection: Selection::Latest,
            page_up_target: None,
            integration_enabled,
            integration_available,
            insertion_available,
            location_unavailable,
            focus,
            focused_output: None,
            resume_output: false,
            scroll: ScrollHandle::new(),
            bounds: None,
            menu: None,
            pressed: None,
            menu_focus,
            menu_scroll: ScrollHandle::new(),
            _window_events,
            _observe,
        }
    }

    fn window_events(
        focus: &FocusHandle,
        menu_focus: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> [Subscription; 3] {
        [
            cx.on_blur(menu_focus, window, Self::close_menu),
            cx.on_focus_out(focus, window, |this, _, window, _| {
                this.pressed = None;
                // Switching windows keeps logical focus on the history list.
                if !this.focus.is_focused(window) {
                    this.resume_output = false;
                }
            }),
            cx.observe_window_activation(window, |this, window, _| {
                if !window.is_window_active() {
                    this.pressed = None;
                }
            }),
        ]
    }

    pub fn rehost(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.pressed = None;
        self.focused_output = None;
        self.resume_output = false;
        self.bounds = None;
        self._window_events = Self::window_events(&self.focus, &self.menu_focus, window, cx);
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let terminal = self.terminal.read(cx);
        let run = terminal.history_run();
        let records = terminal.command_records();
        let integration_enabled = terminal.history_integration_enabled();
        let integration_available = terminal.can_enable_shell_integration(cx);
        let insertion_available = run.is_some_and(|run| terminal.can_insert_history_command(run));
        let location_unavailable = terminal.command_location_unavailable();
        if self.menu.is_some_and(|menu| {
            Some(menu.target.run) != run
                || !records
                    .iter()
                    .any(|record| record.id == menu.target.command)
                || !terminal.history_actions_allowed(cx)
        }) {
            self.menu = None;
            self.pressed = None;
            cx.notify();
        }
        let actions_changed = self.integration_enabled != integration_enabled
            || self.integration_available != integration_available
            || self.location_unavailable != location_unavailable
            || self.insertion_available != insertion_available;
        self.integration_enabled = integration_enabled;
        self.integration_available = integration_available;
        self.insertion_available = insertion_available;
        self.location_unavailable = location_unavailable;
        if self.run == run && Arc::ptr_eq(&records, &self.records) {
            if actions_changed {
                cx.notify();
            }
            return;
        }
        self.update_records(run, records);
        cx.notify();
    }

    fn selected_id(&self) -> Option<u64> {
        match self.selection {
            Selection::Latest => self.records.last().map(|record| record.id),
            Selection::Reading(id) | Selection::Browsing(id) => Some(id),
            Selection::Expired => None,
        }
    }

    fn selection_on_update(&self, run: Option<Uuid>) -> Selection {
        if self.run != run {
            return Selection::Latest;
        }
        if let Some(menu) = self.menu {
            return Selection::Reading(menu.target.command);
        }
        match self.selection {
            Selection::Latest if self.scroll.offset().y < px(0.) => self
                .records
                .last()
                .map_or(Selection::Latest, |last| Selection::Browsing(last.id)),
            Selection::Browsing(_) if self.scroll.offset().y >= px(0.) => Selection::Latest,
            selection => selection,
        }
    }

    fn update_records(&mut self, run: Option<Uuid>, records: Arc<[ShellCommand]>) {
        self.selection = self.selection_on_update(run);
        self.run = run;
        match self.selection {
            Selection::Latest => self.scroll.scroll_to_top_of_item(0),
            Selection::Reading(id) | Selection::Browsing(id)
                if !records.iter().any(|record| record.id == id) =>
            {
                self.selection = Selection::Expired;
            }
            Selection::Reading(_) | Selection::Browsing(_) => {
                if let Some(previous) = self.records.last()
                    && let Some(added) = records
                        .iter()
                        .rev()
                        .position(|entry| entry.id == previous.id)
                    && added > 0
                {
                    let mut offset = self.scroll.offset();
                    offset.y -= px(COMMAND_ROW_HEIGHT * added as f32);
                    self.scroll.set_offset(offset);
                }
            }
            Selection::Expired => {}
        }
        self.records = records;
    }

    fn select(&mut self, run: Uuid, id: u64, cx: &mut Context<Self>) {
        self.sync(cx);
        if self.run == Some(run)
            && let Some(row) = self
                .records
                .iter()
                .rev()
                .position(|command| command.id == id)
        {
            self.pressed = None;
            self.page_up_target = None;
            self.selection = if row == 0 {
                Selection::Latest
            } else {
                Selection::Reading(id)
            };
            self.scroll.scroll_to_item(row);
            cx.notify();
        }
    }

    fn selection_target(&self) -> Option<Execution> {
        Some(Execution {
            run: self.run?,
            command: self.selected_id()?,
        })
    }

    fn selected_row(&self) -> Option<(usize, &ShellCommand)> {
        let id = self.selected_id()?;
        self.records
            .iter()
            .rev()
            .enumerate()
            .find(|(_, record)| record.id == id)
    }

    fn ensure_command_visible(&self, cx: &mut Context<Self>) -> bool {
        let Some((row, _)) = self.selected_row() else {
            return false;
        };
        ui::popup::ensure_selection_visible(&self.scroll, row, cx)
    }

    fn page_wrapped_command(&self, row: usize, next: usize, key: &str) -> bool {
        let Some(bounds) = self.scroll.bounds_for_item(row) else {
            return false;
        };
        let viewport = self.scroll.bounds();
        let command = bounds + self.scroll.offset();
        if command.size.height <= viewport.size.height || !command.intersects(&viewport) {
            return false;
        }
        // Read the rest of an expanded row before switching commands. At the
        // list edge reselecting the same row would jump back to its first line.
        if (next > row && command.bottom() <= viewport.bottom())
            || (next < row && command.top() >= viewport.top())
            || !ui::prompt::page_body(&self.scroll, key)
        {
            return false;
        }
        // Keep the last page on the selected command so Enter can reveal it.
        let mut offset = self.scroll.offset();
        offset.y = offset.y.clamp(
            viewport.bottom() - bounds.bottom(),
            viewport.top() - bounds.top(),
        );
        self.scroll.set_offset(offset);
        true
    }

    fn selected_record(&self, target: Execution, cx: &App) -> Option<&ShellCommand> {
        let terminal = self.terminal.read(cx);
        let (_, command) = self.selected_row()?;
        (self.run == Some(target.run)
            && command.id == target.command
            && terminal.history_run() == Some(target.run)
            && terminal.history_actions_allowed(cx))
        .then_some(command)
    }

    // A newly selected command expands during layout. Enter it from the end
    // when paging backwards so the reader doesn't skip all its later lines.
    fn finish_page_up(&mut self) -> bool {
        let viewport = self.scroll.bounds();
        if let Some(target) = self.page_up_target.take()
            && self.selection_target() == Some(target)
            && let Some((row, _)) = self.selected_row()
            && let Some(bounds) = self.scroll.bounds_for_item(row)
            && bounds.size.height > viewport.size.height
        {
            let mut offset = self.scroll.offset();
            offset.y = viewport.bottom() - bounds.bottom();
            self.scroll.set_offset(offset);
            return true;
        }
        false
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.resume_output = false;
        if self.action_key_down(event, window, cx) {
            return;
        }
        if event.keystroke.modifiers.control
            || event.keystroke.modifiers.alt
            || event.keystroke.modifiers.platform
        {
            return;
        }
        let (Some(run), false) = (self.run, self.records.is_empty()) else {
            return;
        };
        // Menu positions, paging and the list all use newest-first order.
        let mut rows = self.records.iter().rev();
        let current = self.selected_row();
        if (event.keystroke.modifiers.shift && event.keystroke.key == "f10")
            || (!event.keystroke.modifiers.shift && event.keystroke.key == "menu")
        {
            window.prevent_default();
            cx.stop_propagation();
            let Some((index, record)) = current else {
                return;
            };
            if !event.is_held
                && ui::popup::ensure_selection_visible(&self.scroll, index, cx)
                && let Some(bounds) = self.scroll.bounds_for_item(index)
            {
                let position = bounds.origin + self.scroll.offset() + point(px(12.), px(12.));
                self.open_menu(run, record.id, position, window, cx);
            }
            return;
        }
        let page = (f32::from(self.scroll.bounds().size.height) / COMMAND_ROW_HEIGHT) as usize;
        let current = current.map(|(index, _)| index);
        let key = event.keystroke.key.as_str();
        let Some(next) = ui::list_destination(key, current, rows.len(), page) else {
            return;
        };
        if current == Some(next) && matches!(key, "up" | "down") {
            self.pressed = None;
            self.ensure_command_visible(cx);
        } else if current.is_some_and(|row| self.page_wrapped_command(row, next, key)) {
            self.pressed = None;
            cx.notify();
        } else if ui::can_move_selection(event, current)
            && let Some(record) = rows.nth(next)
        {
            let command = record.id;
            self.select(run, command, cx);
            if key == "end" && self.selection_target() == Some(Execution { run, command }) {
                self.scroll.scroll_to_bottom();
            } else if key == "pageup" && current.is_some_and(|row| next < row) {
                self.page_up_target = Some(Execution { run, command });
            }
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn row(&self, run: Uuid, command: &ShellCommand, cx: &Context<Self>) -> AnyElement {
        let id = command.id;
        let selected = self.selected_id() == Some(id);
        let status = match command.exit_status {
            Some(0) => (ui::colors().success, "0".into()),
            Some(code) => (ui::colors().danger, code.to_string()),
            None => (ui::colors().muted, "—".into()),
        };
        div()
            .id(("history-command", id))
            .flex_shrink_0()
            .when(!selected, |row| row.h(px(COMMAND_ROW_HEIGHT)))
            .when(selected, |row| {
                row.min_h(px(COMMAND_ROW_HEIGHT))
                    .debug_selector(|| "history-command-selected".into())
            })
            .px_3()
            .py_2()
            .flex()
            .flex_col()
            .gap_1()
            .border_l_2()
            .border_color(rgb(if selected {
                ui::colors().accent
            } else {
                ui::colors().surface
            }))
            .bg(rgb(if selected {
                ui::colors().selected
            } else {
                ui::colors().surface
            }))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(ui::colors().hover)))
            .when(!selected, |row| {
                row.on_click(ui::first_click(cx, move |this, _, cx| {
                    this.select(run, id, cx)
                }))
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.open_menu(run, id, event.position, window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                }),
            )
            .child(
                div()
                    .font_family(ui::MONOSPACE_FONT)
                    .text_size(px(12.))
                    .min_w_0()
                    .when(selected, |text| {
                        text.whitespace_normal().child(command.command.clone())
                    })
                    .when(!selected, |text| {
                        text.truncate()
                            .child(command.command.replace(['\n', '\r'], " ↵ "))
                    }),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .text_size(px(10.))
                    .text_color(rgb(ui::colors().muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(command.cwd.clone().unwrap_or_default()),
                    )
                    .child(format!("{:.1}s", command.duration.as_secs_f64()))
                    .child(div().text_color(rgb(status.0)).child(format!(
                        "{} {}",
                        tr(i18n_key::TERMINAL_EXIT),
                        status.1
                    ))),
            )
            .into_any_element()
    }

    fn output_preview(
        target: Execution,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextInput> {
        let owner = cx.weak_entity();
        // Command IDs restart on reconnect. Keep the preview and its selection
        // tied to one execution, including when the reader never takes focus.
        window.with_id(target.run, |window| {
            window.use_keyed_state(("command-output", target.command), cx, |window, cx| {
                let input = TextInput::read_only_preview(text, cx);
                let pin = move |input: &TextInput, cx: &mut Context<TextInput>| {
                    let _ = owner.update(cx, |history, _| {
                        if history.selection_target() == Some(target) {
                            history.selection = Selection::Reading(target.command);
                            history.focused_output = Some((target, input.focus_handle()));
                        }
                    });
                };
                let on_focus = pin.clone();
                cx.on_focus(&input.focus_handle(), window, move |input, _, cx| {
                    on_focus(input, cx)
                })
                .detach();
                let mut offset = input.scroll_offset();
                cx.observe_self(move |input, cx| {
                    if offset != input.scroll_offset() {
                        offset = input.scroll_offset();
                        pin(input, cx);
                    }
                })
                .detach();
                input
            })
        })
    }

    fn detail(
        &self,
        run: Uuid,
        command: &ShellCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // Leave one two-line command visible above the preview and its heading.
        let toolbar = if self.integration_enabled {
            0.
        } else {
            ui::metrics::DOCK_TOOLBAR
        };
        const PREVIEW_HEADING_AND_INSETS: f32 = 40.;
        let available = f32::from(self.bounds?.size.height)
            - toolbar
            - COMMAND_ROW_HEIGHT
            - PREVIEW_HEADING_AND_INSETS;
        let mut panel = div()
            .flex_shrink_0()
            .p_2()
            .border_t_1()
            .border_color(rgb(ui::colors().border))
            .flex()
            .flex_col()
            .gap_1()
            .text_size(px(ui::metrics::CAPTION))
            .text_color(rgb(ui::colors().muted))
            .child(
                div()
                    .debug_selector(|| "command-output-title".into())
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .flex_shrink_0()
                            .child(tr(i18n_key::TERMINAL_SELECTED_COMMAND_OUTPUT)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(ui::MONOSPACE_FONT)
                            .text_color(rgb(ui::colors().text))
                            .child(command.command.replace(['\n', '\r'], " ↵ ")),
                    ),
            );
        match command_output(command) {
            Ok(text) => {
                let target = Execution {
                    run,
                    command: command.id,
                };
                let preview = Self::output_preview(target, text, window, cx);
                if available < MIN_MULTILINE_HEIGHT {
                    return None;
                }
                let height = 20. * (1 + text.lines().take(7).count()) as f32;
                preview.update(cx, |input, cx| {
                    input.set_multiline_height(height.min(available), cx)
                });
                panel = panel.child(
                    div()
                        .debug_selector(|| "command-output-preview".into())
                        .child(preview),
                );
            }
            Err(_) if available < ui::metrics::ROW => return None,
            Err(reason) => panel = panel.child(tr(reason)),
        }
        Some(panel.into_any_element())
    }

    fn enable_integration_button(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let integration_hint = if self.terminal.read(cx).production_protected() {
            i18n_key::CONNECTIONS_PRODUCTION_BLOCKED
        } else if !self.terminal.read(cx).is_running() {
            i18n_key::COMMON_CONNECT_THE_TERMINAL_BEFORE_ENABLING_SHELL_INTEGRATION
        } else {
            i18n_key::COMMON_RETURN_TO_THE_LIVE_TERMINAL_AND_LEAVE_FULL_SCREEN_APPLICATIONS
        };
        ui::text_button_enabled(
            "command-shell-integration",
            i18n_key::TERMINAL_ENABLE_SHELL_INTEGRATION,
            ButtonStyle::Neutral,
            self.integration_available,
        )
        .text_size(px(11.))
        .when(!self.integration_available, |button| {
            button.tooltip(move |_, cx| cx.new(|_| ui::Tooltip(tr(integration_hint).into())).into())
        })
        .when(self.integration_available, |button| {
            button.on_click(cx.listener(|this, _, window, cx| {
                this.terminal.update(cx, |terminal, cx| {
                    terminal.enable_shell_integration(window, cx);
                });
            }))
        })
    }
}

impl Render for CommandHistoryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync(cx);
        // Eviction or reconnect can remove the focused preview between frames.
        // Never pull focus back from a shell the user has already returned to.
        let target = self.selection_target();
        if let Some((_, focus)) = self.focused_output.take_if(|(old, _)| Some(*old) != target)
            && focus.is_focused(window)
        {
            self.focus.focus(window, cx);
        }
        if self.menu.is_none() && self.menu_focus.is_focused(window) {
            self.focus.focus(window, cx);
        }
        let selected = self.selected_row();
        let mut list = div()
            .when_some(selected, |list, (row, _)| {
                ui::keep_selection_visible(list, &self.scroll, row, cx)
            })
            // A press on the old run must not follow a reused row ID after reconnect.
            .id(self.run.unwrap_or_default())
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .map(ui::preserve_scroll_axes)
            .track_scroll(&self.scroll);
        if self.records.is_empty() {
            list = list.child(div().p_4().flex().flex_col().gap_3().text_color(rgb(ui::colors().muted))
                .child(ui::icon(Icon::Terminal).size(px(24.)))
                .child(tr(i18n_key::TERMINAL_NO_COMMANDS_RECORDED_YET))
                .child(div().text_size(px(12.)).child(tr(if self.integration_enabled {
                    i18n_key::TERMINAL_COMPLETED_COMMANDS_WILL_APPEAR_HERE_SELECT_ONE_TO_INSPECT_ITS
                } else {
                    i18n_key::TERMINAL_SHELL_INTEGRATION_RECORDS_COMPLETED_COMMANDS_AND_THEIR_OUTPUT
                }))));
        } else if let Some(run) = self.run {
            list = list.children(
                self.records
                    .iter()
                    .rev()
                    .map(|command| self.row(run, command, cx)),
            );
        }
        let detail = self
            .run
            .zip(selected)
            .and_then(|(run, (_, command))| self.detail(run, command, window, cx));
        // A compact layout borrows focus for the list only until the user
        // acts on it. Otherwise Ctrl+C must still copy the output selection.
        if let Some((_, output)) = &self.focused_output {
            if detail.is_none() && output.is_focused(window) {
                self.resume_output = true;
                self.focus.focus(window, cx);
            } else if detail.is_some()
                && std::mem::take(&mut self.resume_output)
                && self.focus.is_focused(window)
            {
                output.focus(window, cx);
            }
        } else {
            self.resume_output = false;
        }
        div()
            .id(ui::press_scope("command-history", window, cx))
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(ui::colors().surface))
            .text_color(rgb(ui::colors().text))
            .text_size(px(12.))
            .track_focus(&self.focus)
            .when(self.menu.is_none(), |panel| {
                panel.map(ui::popup::cancel_on_interrupt(cx, |this, _| this.pressed = None))
            })
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(Self::action_key_up))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.resume_output = false;
                    if !window.default_prevented() {
                        this.focus.focus(window, cx);
                    }
                    cx.stop_propagation();
                }),
            )
            .when(!self.integration_enabled, |panel| {
                panel.child(ui::dock_toolbar()
                    .justify_end().child(self.enable_integration_button(cx)))
            })
            .child(ui::scrollable(list, Some(self.scroll.clone())))
            .children(detail)
            .child(ui::popup::measure_button(cx, |this, bounds| {
                let previous = this.bounds.replace(bounds);
                this.finish_page_up()
                    || previous.map(|b| b.size.height) != Some(bounds.size.height)
                    || (this.menu.is_some() && previous != Some(bounds))
            }))
            .children(self.render_menu(window, cx))
            .when(self.selection == Selection::Expired, |d| {
                d.child(div().p_3().text_color(rgb(ui::colors().muted)).child(tr(
                    i18n_key::TERMINAL_THE_SELECTED_COMMAND_IS_NO_LONGER_RETAINED_SELECT_ANOTHER_COMMAND,
                )))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustterm::terminal::Terminal;

    #[cfg(target_os = "linux")]
    fn open_history(
        app: &mut gpui::TestAppContext,
        session: rustterm::session::Session,
        paths: &rustterm::config::AppPaths,
    ) -> (Entity<CommandHistoryView>, gpui::VisualTestContext) {
        use crate::app::interaction::WindowState;
        use rustterm::config::Settings;
        // This fixture receives SSH events from the real session runtime.
        app.background_executor.allow_parking();
        crate::app::test_window(app, |window, cx| {
            let terminal = cx.new(|cx| {
                TerminalView::new(
                    1,
                    "Build".into(),
                    Ok(session),
                    &Settings::default(),
                    WindowState::new(window, paths),
                    window,
                    cx,
                )
            });
            CommandHistoryView::new(terminal, window, cx)
        })
    }

    #[cfg(target_os = "linux")]
    fn with_commands(
        app: &mut gpui::TestAppContext,
        test: impl FnOnce(
            Entity<CommandHistoryView>,
            &mut gpui::VisualTestContext,
            Uuid,
            &[ShellCommand],
        ),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let paths = rustterm::config::AppPaths::discover(Some(dir.path().into())).unwrap();
        let output = concat!(
            "\x1b]133;P;RustTerm=bash\x07",
            "\x1b]133;A\x07$ \x1b]133;B\x07pwd\r\n\x1b]133;C\x07/srv/build\r\n\x1b]133;D;0\x07",
            "\x1b]133;A\x07$ \x1b]133;B\x07whoami\r\n\x1b]133;C\x07tester\r\n\x1b]133;D;0\x07",
        );
        let (_server, _, [session]) = crate::app::test_ssh::with_output(dir.path(), output);
        let run = session.id();
        let records = session.command_history();
        let (history, ref mut cx) = open_history(app, session, &paths);
        cx.simulate_resize(gpui::size(px(275.), px(390.)));
        cx.update(|window, cx| {
            window.activate_window();
            history.focus_handle(cx).focus(window, cx);
        });
        cx.run_until_parked();
        test(history, cx, run, &records);
    }

    #[cfg(target_os = "linux")]
    fn release(cx: &mut gpui::VisualTestContext, key: &'static str) {
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
        });
        cx.run_until_parked();
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_list_copies_and_reveals_the_selected_execution_without_inserting(
        app: &mut gpui::TestAppContext,
    ) {
        with_commands(app, |history, cx, run, records| {
            let mut events = cx.cx.events(&history);
            for (keys, expected) in [("ctrl-insert", "whoami"), ("down ctrl-c", "pwd")] {
                cx.simulate_keystrokes(keys);
                cx.run_until_parked();
                assert_eq!(
                    cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()))
                        .as_deref(),
                    Some(expected)
                );
            }
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            assert!(events.try_recv().is_err());
            release(cx, "enter");
            assert!(matches!(events.try_recv(),
                Ok(CommandHistoryEvent::Reveal { run: target, command })
                    if target == run && command == records[0].id
            ));
            assert!(events.try_recv().is_err());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_activation_waits_for_release_and_cancels_if_the_target_changes(
        app: &mut gpui::TestAppContext,
    ) {
        with_commands(app, |history, cx, _, records| {
            let mut events = cx.cx.events(&history);
            cx.simulate_keystrokes("enter down");
            release(cx, "enter");
            assert!(events.try_recv().is_err());
            for key in ["enter", "space"] {
                cx.simulate_keystrokes("shift-f10 home");
                cx.simulate_keystrokes(key);
                cx.simulate_event(KeyDownEvent {
                    keystroke: gpui::Keystroke::parse(key).unwrap(),
                    is_held: true,
                    prefer_character_input: false,
                });
                assert!(
                    events.try_recv().is_err(),
                    "focus left the menu before key-up"
                );
                release(cx, key);
                assert!(matches!(events.try_recv(),
                    Ok(CommandHistoryEvent::Reveal { command, .. }) if command == records[0].id
                ));
                assert!(events.try_recv().is_err());
            }
        });
    }

    #[cfg(target_os = "linux")]
    fn older_command(
        history: &Entity<CommandHistoryView>,
        cx: &gpui::VisualTestContext,
    ) -> Point<Pixels> {
        history.read_with(cx, |view, _| {
            (view.scroll.bounds_for_item(1).unwrap() + view.scroll.offset()).center()
        })
    }

    #[cfg(target_os = "linux")]
    fn copy_from_history(cx: &mut gpui::VisualTestContext) -> Option<String> {
        cx.simulate_keystrokes("ctrl-c");
        release(cx, "ctrl-c");
        cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()))
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_mouse_down_cancels_reveal_before_the_new_row_is_selected(
        app: &mut gpui::TestAppContext,
    ) {
        with_commands(app, |history, cx, _, records| {
            let mut events = cx.cx.events(&history);
            let older = older_command(&history, cx);
            cx.simulate_keystrokes("enter");
            cx.simulate_mouse_down(older, MouseButton::Left, Default::default());
            release(cx, "enter");
            assert!(events.try_recv().is_err(), "revealed the previous command");
            cx.simulate_mouse_up(older, MouseButton::Left, Default::default());
            cx.simulate_keystrokes("home enter");
            cx.simulate_click(older, Default::default());
            release(cx, "enter");
            assert!(
                events.try_recv().is_err(),
                "reused Enter on the new command"
            );
            cx.simulate_keystrokes("enter");
            release(cx, "enter");
            assert!(matches!(events.try_recv(),
                Ok(CommandHistoryEvent::Reveal { command, .. }) if command == records[0].id
            ));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_release_after_switching_windows_keeps_the_original_copy_target(
        app: &mut gpui::TestAppContext,
    ) {
        with_commands(app, |history, cx, _, _| {
            let older = older_command(&history, cx);
            cx.simulate_mouse_down(older, MouseButton::Left, Default::default());
            crate::app::switch_windows(cx);
            cx.simulate_mouse_up(older, MouseButton::Left, Default::default());
            assert_eq!(copy_from_history(cx).as_deref(), Some("whoami"));
            cx.simulate_click(older, Default::default());
            assert_eq!(copy_from_history(cx).as_deref(), Some("pwd"));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_click_cannot_follow_a_command_id_across_reconnect(app: &mut gpui::TestAppContext) {
        with_commands(app, |history, cx, _, records| {
            let dir = tempfile::tempdir().unwrap();
            let output = concat!(
                "\x1b]133;P;RustTerm=bash\x07",
                "\x1b]133;A\x07$ \x1b]133;B\x07date\r\n\x1b]133;C\x07today\r\n\x1b]133;D;0\x07",
                "\x1b]133;A\x07$ \x1b]133;B\x07hostname\r\n\x1b]133;C\x07build\r\n\x1b]133;D;0\x07",
            );
            let (_server, _, [next]) = crate::app::test_ssh::with_output(dir.path(), output);
            assert_eq!(next.command_history()[0].id, records[0].id);
            let older = older_command(&history, cx);
            cx.simulate_mouse_down(older, MouseButton::Left, Default::default());
            history.update_in(cx, |view, _, cx| {
                view.terminal
                    .update(cx, |terminal, cx| terminal.reconnect(next, cx));
            });
            cx.run_until_parked();
            history.read_with(cx, |view, _| {
                assert_eq!(view.selected_row().unwrap().1.command, "hostname");
            });
            cx.simulate_mouse_up(older, MouseButton::Left, Default::default());
            assert_eq!(copy_from_history(cx).as_deref(), Some("hostname"));
            cx.simulate_click(older, Default::default());
            assert_eq!(copy_from_history(cx).as_deref(), Some("date"));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_menu_never_substitutes_the_latest_command_for_an_expired_selection(
        app: &mut gpui::TestAppContext,
    ) {
        with_commands(app, |history, cx, run, records| {
            cx.simulate_keystrokes("down");
            history.update_in(cx, |view, _, cx| {
                view.update_records(Some(run), records[1..].to_vec().into());
                assert!(view.selected_id().is_none());
                cx.notify();
            });
            cx.run_until_parked();
            crate::app::repeat_key(cx, "down");
            cx.simulate_keystrokes("shift-f10");
            history.read_with(cx, |view, _| {
                assert!(view.menu.is_none());
                assert!(view.selected_id().is_none());
            });
            cx.simulate_keystrokes("home shift-f10");
            assert!(history.read_with(cx, |view, _| view.menu.is_some()));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_menu_shortcuts_target_the_same_row_and_cancel_on_navigation(
        app: &mut gpui::TestAppContext,
    ) {
        with_commands(app, |history, cx, _, _| {
            let mut events = cx.cx.events(&history);
            cx.simulate_keystrokes("down shift-f10 home enter end");
            release(cx, "enter");
            assert!(events.try_recv().is_err());
            assert!(
                cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()))
                    .is_none()
            );
            cx.simulate_keystrokes("ctrl-c");
            assert_eq!(
                cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()))
                    .as_deref(),
                Some("pwd")
            );
            assert!(history.read_with(cx, |view, _| view.menu.is_none()));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn dragging_off_copy_output_does_not_redirect_enter_to_another_action(
        app: &mut gpui::TestAppContext,
    ) {
        with_commands(app, |history, cx, _, records| {
            let mut events = cx.cx.events(&history);
            cx.simulate_keystrokes("shift-f10 end");
            cx.run_until_parked();
            let scroll = history.read_with(cx, |view, _| view.menu_scroll.clone());
            let row = |i| (scroll.bounds_for_item(i).unwrap() + scroll.offset()).center();
            cx.simulate_mouse_down(row(3), MouseButton::Left, Default::default());
            cx.simulate_mouse_move(row(0), MouseButton::Left, Default::default());
            cx.simulate_mouse_up(row(0), MouseButton::Left, Default::default());
            cx.run_until_parked();
            assert!(events.try_recv().is_err());
            assert!(cx.read(|cx| cx.read_from_clipboard().is_none()));
            cx.simulate_keystrokes("enter");
            release(cx, "enter");
            assert!(
                events.try_recv().is_err(),
                "Enter revealed a different action"
            );
            assert_eq!(
                cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()))
                    .as_deref(),
                records[1].output.as_deref()
            );
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_menu_click_cancels_a_held_reveal(app: &mut gpui::TestAppContext) {
        with_commands(app, |history, cx, _, _| {
            let mut events = cx.cx.events(&history);
            cx.simulate_keystrokes("down shift-f10");
            cx.run_until_parked();
            let copy = history.read_with(cx, |view, _| {
                (view.menu_scroll.bounds_for_item(2).unwrap() + view.menu_scroll.offset()).center()
            });
            cx.simulate_event(gpui::MouseMoveEvent {
                position: copy,
                ..Default::default()
            });
            cx.simulate_keystrokes("home space");
            cx.simulate_mouse_down(copy, MouseButton::Left, Default::default());
            release(cx, "space");
            cx.simulate_mouse_up(copy, MouseButton::Left, Default::default());
            cx.run_until_parked();
            assert!(
                events.try_recv().is_err(),
                "Space activated a command during Copy"
            );
            assert_eq!(
                cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
                    .as_deref(),
                Some("pwd")
            );
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn overlapping_history_keys_do_not_confirm_the_menu_or_leave_the_panel(
        app: &mut gpui::TestAppContext,
    ) {
        with_commands(app, |history, cx, _, _| {
            let mut events = cx.cx.events(&history);
            cx.simulate_keystrokes("shift-f10 home");
            for (first, other) in [("space", "enter"), ("enter", "space")] {
                cx.simulate_keystrokes(first);
                cx.simulate_keystrokes(other);
                release(cx, other);
                release(cx, first);
                assert!(
                    events.try_recv().is_err(),
                    "unexpected activation after {first} + {other}"
                );
                assert!(history.read_with(cx, |view, _| view.menu.is_some()));
            }
            cx.simulate_keystrokes("enter");
            release(cx, "enter");
            assert!(matches!(
                events.try_recv(),
                Ok(CommandHistoryEvent::Reveal { .. })
            ));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn interrupted_history_press_keeps_the_selection_and_clipboard(app: &mut gpui::TestAppContext) {
        with_commands(app, |history, cx, _, _| {
            let mut events = cx.cx.events(&history);
            let text = |cx: &mut gpui::VisualTestContext| {
                cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()))
            };
            cx.simulate_keystrokes("enter");
            release(cx, "ctrl-enter");
            assert!(events.try_recv().is_err(), "Ctrl+Enter left history");
            cx.simulate_keystrokes("down enter");
            cx.simulate_modifiers_change(gpui::Modifiers::shift());
            cx.simulate_modifiers_change(Default::default());
            release(cx, "enter");
            assert!(events.try_recv().is_err(), "interrupted Enter left history");
            cx.simulate_keystrokes("shift-f10 end up space");
            cx.simulate_modifiers_change(gpui::Modifiers::control());
            cx.simulate_modifiers_change(Default::default());
            release(cx, "space");
            assert!(text(cx).is_none(), "interrupted Space copied a command");
            cx.simulate_keystrokes("enter");
            release(cx, "enter");
            assert_eq!(text(cx).as_deref(), Some("pwd"));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_focus_change_cancels_pending_keys(app: &mut gpui::TestAppContext) {
        with_commands(app, |history, cx, _, _| {
            let mut events = cx.cx.events(&history);
            for key in ["enter", "escape"] {
                cx.simulate_keystrokes(key);
                cx.update(|window, cx| window.blur(cx));
                cx.run_until_parked();
                cx.update(|window, cx| history.focus_handle(cx).focus(window, cx));
                release(cx, key);
                assert!(events.try_recv().is_err(), "stale {key}");
            }
            cx.simulate_keystrokes("enter");
            release(cx, "enter");
            assert!(matches!(
                events.try_recv(),
                Ok(CommandHistoryEvent::Reveal { .. })
            ));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_menu_escape_dismisses_a_single_layer_until_released(app: &mut gpui::TestAppContext) {
        with_commands(app, |history, cx, _, _| {
            let mut events = cx.cx.events(&history);
            cx.simulate_keystrokes("shift-f10 shift-escape");
            release(cx, "shift-escape");
            assert!(history.read_with(cx, |view, _| view.menu.is_some()));
            cx.simulate_keystrokes("escape");
            // X11 can report a repeated press without setting the repeat bit.
            cx.simulate_keystrokes("escape");
            cx.simulate_event(KeyDownEvent {
                keystroke: gpui::Keystroke::parse("escape").unwrap(),
                is_held: true,
                prefer_character_input: false,
            });
            let copy = history.read_with(cx, |view, _| {
                (view.menu_scroll.bounds_for_item(2).unwrap() + view.menu_scroll.offset()).center()
            });
            cx.simulate_event(gpui::MouseMoveEvent {
                position: copy,
                ..Default::default()
            });
            cx.update(|_, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string("keep".into()))
            });
            cx.simulate_click(copy, Default::default());
            cx.run_until_parked();
            assert_eq!(
                cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()))
                    .as_deref(),
                Some("keep")
            );
            release(cx, "escape");
            assert!(events.try_recv().is_err());
            assert!(history.read_with(cx, |view, _| view.menu.is_none()));
            cx.simulate_keystrokes("escape");
            release(cx, "escape");
            assert!(matches!(events.try_recv(), Ok(CommandHistoryEvent::Close)));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn moving_the_history_menu_on_the_same_command_keeps_the_selected_output(
        app: &mut gpui::TestAppContext,
    ) {
        with_commands(app, |history, cx, _, _| {
            let preview = cx.debug_bounds("command-output-preview").unwrap().center();
            cx.simulate_click(preview, Default::default());
            cx.simulate_keystrokes("ctrl-home shift-right shift-right shift-right");
            let command = cx.debug_bounds("history-command-selected").unwrap();
            for y in [command.bottom() - px(4.), command.top() + px(4.)] {
                let hit = point(command.center().x, y);
                cx.simulate_mouse_down(hit, MouseButton::Right, Default::default());
                cx.simulate_mouse_up(hit, MouseButton::Right, Default::default());
                cx.run_until_parked();
                assert!(history.read_with(cx, |view, _| view.menu.is_some()));
            }
            cx.simulate_keystrokes("escape");
            release(cx, "escape");
            assert!(history.read_with(cx, |view, _| view.menu.is_none()));
            assert_eq!(copy_from_history(cx).as_deref(), Some("tes"));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn dismissing_the_command_menu_returns_copy_to_the_same_output_selection(
        app: &mut gpui::TestAppContext,
    ) {
        with_commands(app, |history, cx, _, _| {
            let preview = cx.debug_bounds("command-output-preview").unwrap().center();
            cx.simulate_click(preview, Default::default());
            cx.simulate_keystrokes("ctrl-home shift-right shift-right shift-right");
            cx.run_until_parked();
            for (row, switch_window, compact, expected) in [
                (0, false, false, "tes"),
                (0, true, false, "tes"),
                (0, false, true, "tes"),
                (0, true, true, "tes"),
                (1, false, false, "pwd"),
            ] {
                let point = history.read_with(cx, |view, _| {
                    (view.scroll.bounds_for_item(row).unwrap() + view.scroll.offset()).center()
                });
                cx.simulate_mouse_down(point, MouseButton::Right, Default::default());
                cx.simulate_mouse_up(point, MouseButton::Right, Default::default());
                cx.run_until_parked();
                assert!(history.read_with(cx, |v, _| v.menu.is_some()));
                if compact {
                    cx.simulate_resize(gpui::size(px(275.), px(132.)));
                    cx.run_until_parked();
                    assert!(cx.debug_bounds("command-output-preview").is_none());
                }
                if switch_window {
                    cx.deactivate_window();
                    cx.update(|window, _| window.activate_window());
                    cx.run_until_parked();
                } else {
                    cx.simulate_keystrokes("escape");
                    release(cx, "escape");
                }
                assert!(history.read_with(cx, |v, _| v.menu.is_none()));
                if compact {
                    cx.simulate_resize(gpui::size(px(275.), px(390.)));
                    cx.run_until_parked();
                }
                cx.update(|_, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string("old".into()))
                });
                cx.simulate_keystrokes("ctrl-c");
                release(cx, "ctrl-c");
                assert_eq!(
                    cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
                        .as_deref(),
                    Some(expected),
                    "row={row}, switch_window={switch_window}, compact={compact}"
                );
            }
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_output_selection_stays_on_the_execution_being_read(app: &mut gpui::TestAppContext) {
        with_commands(app, |history, cx, run, records| {
            let output = cx.debug_bounds("command-output-preview").unwrap();
            cx.simulate_click(output.center(), Default::default());
            cx.simulate_keystrokes("ctrl-a");
            cx.run_until_parked();
            history.update_in(cx, |view, _, _| {
                let mut next = records.to_vec();
                let mut command = records[1].clone();
                command.id += 1;
                next.push(command);
                view.update_records(Some(run), next.into());
                assert_eq!(view.selected_id(), Some(records[1].id));
            });
            cx.simulate_keystrokes("ctrl-c");
            assert_eq!(
                cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()))
                    .as_deref(),
                records[1].output.as_deref()
            );
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn alternate_screen_keeps_history_copy_available_without_a_dead_locate_action(
        app: &mut gpui::TestAppContext,
    ) {
        use rustterm::config::AppPaths;
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::discover(Some(dir.path().into())).unwrap();
        let output = "\x1b]133;P;RustTerm=bash\x07\x1b]133;A\x07$ \x1b]133;B\x07pwd\r\n\x1b]133;C\x07/srv/build\r\n\x1b]133;D;0\x07\x1b[?1049h";
        let (_server, _, [session]) = crate::app::test_ssh::with_output(dir.path(), output);
        let run = session.id();
        assert!(session.alternate_screen());
        let (history, ref mut cx) = open_history(app, session, &paths);
        let mut events = cx.cx.events(&history);
        cx.simulate_resize(gpui::size(px(275.), px(390.)));
        cx.update(|window, cx| {
            window.activate_window();
            history.focus_handle(cx).focus(window, cx);
        });
        cx.run_until_parked();
        cx.update(|window, _| assert!(window.is_window_active()));
        cx.simulate_keystrokes("shift-f10 home enter");
        release(cx, "enter");
        assert!(!matches!(
            events.try_recv(),
            Ok(CommandHistoryEvent::Reveal { .. })
        ));
        assert_eq!(
            cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
                .as_deref(),
            Some("pwd")
        );

        // Disconnecting freezes the main buffer. Navigation becomes available again
        // even if the command list stayed open and no grid snapshot was requested.
        cx.simulate_keystrokes("shift-f10");
        history.update_in(cx, |view, _, cx| {
            assert!(view.menu.is_some());
            view.terminal
                .update(cx, |terminal, cx| terminal.disconnect(cx));
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while history.read_with(cx, |view, cx| {
            view.terminal
                .read(cx)
                .command_location_unavailable()
                .is_some()
        }) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        cx.run_until_parked();
        cx.simulate_keystrokes("home enter");
        release(cx, "enter");
        assert!(
            matches!(events.try_recv(), Ok(CommandHistoryEvent::Reveal { run: target, .. }) if target == run)
        );
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_page_keys_reveal_another_command_and_leave_the_output_independent(
        app: &mut gpui::TestAppContext,
    ) {
        with_long_history(app, |history, cx| {
            cx.update(|window, cx| {
                window.activate_window();
                history.focus_handle(cx).focus(window, cx);
            });
            cx.run_until_parked();
            let selected = |cx: &mut gpui::VisualTestContext| {
                history.read_with(cx, |view, _| {
                    view.records
                        .iter()
                        .rev()
                        .position(|row| Some(row.id) == view.selected_id())
                        .unwrap()
                })
            };
            assert_eq!(selected(cx), 0);
            cx.simulate_keystrokes("pagedown");
            cx.run_until_parked();
            let page = selected(cx);
            assert!(page > 1 && page < 19);
            cx.simulate_keystrokes("pagedown");
            cx.run_until_parked();
            assert_eq!(selected(cx), 2 * page);
            let row = cx.debug_bounds("history-command-selected").unwrap();
            assert!(history.read_with(cx, |view, _| view.scroll.bounds().contains(&row.center())));
            cx.simulate_keystrokes("pageup");
            assert_eq!(selected(cx), page);
            let preview = cx.debug_bounds("command-output-preview").unwrap();
            cx.simulate_click(preview.center(), Default::default());
            cx.simulate_keystrokes("pagedown");
            assert_eq!(selected(cx), page);
        });
    }

    #[cfg(target_os = "linux")]
    fn with_long_history(
        app: &mut gpui::TestAppContext,
        test: impl FnOnce(Entity<CommandHistoryView>, &mut gpui::VisualTestContext),
    ) {
        use rustterm::config::AppPaths;
        use std::fmt::Write;

        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::discover(Some(dir.path().into())).unwrap();
        let mut output = String::from("\x1b]133;P;RustTerm=bash\x07");
        for id in 1..=20 {
            write!(
                output,
                "\x1b]133;A\x07$ \x1b]133;B\x07cmd{id}\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;0\x07"
            )
            .unwrap();
        }
        let (_server, _, [session]) = crate::app::test_ssh::with_output(dir.path(), &output);
        let (history, ref mut cx) = open_history(app, session, &paths);
        cx.simulate_resize(gpui::size(px(310.), px(410.)));
        cx.run_until_parked();
        test(history, cx);
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn dismissing_history_menu_keeps_the_copy_target_until_the_next_click(
        app: &mut gpui::TestAppContext,
    ) {
        with_long_history(app, |history, cx| {
            cx.update(|window, cx| {
                window.activate_window();
                history.focus_handle(cx).focus(window, cx);
            });
            cx.simulate_keystrokes("shift-f10");
            cx.run_until_parked();
            let older = history.read_with(cx, |view, _| {
                assert!(view.menu.is_some());
                let row = view.scroll.bounds_for_item(3).unwrap() + view.scroll.offset();
                assert!(ui::fully_visible(row, view.scroll.bounds()));
                assert!(row.top() > view.menu_scroll.bounds().bottom());
                row.center()
            });
            for expected in ["cmd20", "cmd17"] {
                cx.simulate_click(older, Default::default());
                cx.run_until_parked();
                assert!(history.read_with(cx, |view, _| view.menu.is_none()));
                cx.simulate_keystrokes("ctrl-c");
                release(cx, "ctrl-c");
                assert_eq!(
                    cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
                        .as_deref(),
                    Some(expected)
                );
            }
            cx.simulate_keystrokes("shift-f10");
            cx.run_until_parked();
            let newest = history.read_with(cx, |view, _| {
                assert!(view.menu.is_some());
                (view.scroll.bounds_for_item(0).unwrap() + view.scroll.offset()).center()
            });
            cx.simulate_mouse_down(newest, MouseButton::Right, Default::default());
            cx.simulate_mouse_up(newest, MouseButton::Right, Default::default());
            cx.run_until_parked();
            history.read_with(cx, |view, _| {
                assert_eq!(
                    view.menu.unwrap().target.command,
                    view.records.last().unwrap().id
                );
            });
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn shrinking_history_keeps_the_visible_command_above_its_preview(
        app: &mut gpui::TestAppContext,
    ) {
        with_long_history(app, |history, cx| {
            cx.update(|window, cx| {
                window.activate_window();
                history.focus_handle(cx).focus(window, cx);
            });
            cx.simulate_keystrokes("pagedown");
            cx.run_until_parked();
            let (scroll, row) = history.read_with(cx, |view, _| {
                (view.scroll.clone(), view.selected_row().unwrap().0)
            });
            let selected = || scroll.bounds_for_item(row).unwrap() + scroll.offset();
            assert!(ui::fully_visible(selected(), scroll.bounds()));
            cx.simulate_resize(gpui::size(px(310.), px(212.)));
            cx.run_until_parked();
            assert!(ui::fully_visible(selected(), scroll.bounds()));
            cx.simulate_event(gpui::ScrollEvent {
                position: scroll.bounds().center(),
                delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-280.))),
                ..Default::default()
            });
            cx.run_until_parked();
            assert!(selected().bottom() < scroll.bounds().top());
            cx.simulate_resize(gpui::size(px(310.), px(310.)));
            cx.run_until_parked();
            assert!(selected().bottom() < scroll.bounds().top());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_resize_returns_copy_to_the_output_that_was_being_read(
        app: &mut gpui::TestAppContext,
    ) {
        with_commands(app, |_, cx, _, _| {
            let output = cx.debug_bounds("command-output-preview").unwrap();
            cx.simulate_click(output.center(), Default::default());
            cx.simulate_keystrokes("ctrl-home shift-right shift-right shift-right");
            cx.simulate_resize(gpui::size(px(300.), px(132.)));
            cx.run_until_parked();
            assert!(cx.debug_bounds("command-output-preview").is_none());
            cx.simulate_resize(gpui::size(px(300.), px(420.)));
            cx.run_until_parked();
            cx.simulate_keystrokes("ctrl-c");
            assert_eq!(
                cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
                    .as_deref(),
                Some("tes")
            );
            cx.simulate_resize(gpui::size(px(300.), px(132.)));
            cx.run_until_parked();
            cx.simulate_keystrokes("down");
            cx.simulate_resize(gpui::size(px(300.), px(420.)));
            cx.run_until_parked();
            cx.simulate_keystrokes("ctrl-c");
            assert_eq!(
                cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
                    .as_deref(),
                Some("pwd")
            );
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_compact_window_keeps_a_command_accessible_and_restores_its_output(
        app: &mut gpui::TestAppContext,
    ) {
        with_commands(app, |history, cx, _, records| {
            let mut events = cx.cx.events(&history);
            let scroll = history.read_with(cx, |view, _| view.scroll.clone());
            cx.simulate_resize(gpui::size(px(300.), px(132.)));
            cx.run_until_parked();
            cx.simulate_keystrokes("down");
            cx.run_until_parked();
            let selected = scroll.bounds_for_item(1).unwrap() + scroll.offset();
            assert!(
                ui::fully_visible(selected, scroll.bounds()),
                "command {selected:?} was clipped by its preview in {:?}",
                scroll.bounds()
            );
            cx.simulate_keystrokes("enter");
            release(cx, "enter");
            assert!(matches!(events.try_recv(),
                Ok(CommandHistoryEvent::Reveal { command, .. }) if command == records[0].id
            ));
            cx.simulate_resize(gpui::size(px(300.), px(420.)));
            cx.run_until_parked();
            let output = cx.debug_bounds("command-output-preview").unwrap();
            cx.simulate_click(output.center(), Default::default());
            cx.simulate_keystrokes("ctrl-a ctrl-c");
            assert_eq!(
                cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()))
                    .as_deref(),
                records[0].output.as_deref()
            );
        });
    }

    #[cfg(target_os = "linux")]
    fn with_wrapped_command(
        app: &mut gpui::TestAppContext,
        earlier: &str,
        test: impl FnOnce(Entity<CommandHistoryView>, &mut gpui::VisualTestContext),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let paths = rustterm::config::AppPaths::discover(Some(dir.path().into())).unwrap();
        let output = format!(
            "\x1b]133;P;RustTerm=bash\x07{earlier}\x1b]133;A\x07$ \x1b]133;B\x07echo {}\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;0\x07",
            "long argument ".repeat(36)
        );
        let (_server, _, [session]) = crate::app::test_ssh::with_output(dir.path(), &output);
        let (history, ref mut cx) = open_history(app, session, &paths);
        cx.simulate_resize(gpui::size(px(240.), px(280.)));
        cx.update(|window, cx| {
            window.activate_window();
            history.focus_handle(cx).focus(window, cx);
        });
        cx.run_until_parked();
        let scroll = history.read_with(cx, |view, _| view.scroll.clone());
        let row = scroll.bounds_for_item(0).unwrap() + scroll.offset();
        assert!(row.size.height > scroll.bounds().size.height);
        test(history, cx);
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_activation_accepts_a_wrapped_command_taller_than_the_list(
        app: &mut gpui::TestAppContext,
    ) {
        with_wrapped_command(app, "", |history, cx| {
            let mut events = cx.cx.events(&history);
            cx.simulate_keystrokes("enter");
            release(cx, "enter");
            assert!(matches!(
                events.try_recv(),
                Ok(CommandHistoryEvent::Reveal { .. })
            ));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_navigation_respects_the_edges_of_a_wrapped_command(app: &mut gpui::TestAppContext) {
        let older = format!(
            "\x1b]133;A\x07$ \x1b]133;B\x07ls {}\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;0\x07",
            "old argument ".repeat(36)
        );
        for (earlier, last) in [("", 0), (older.as_str(), 1)] {
            with_wrapped_command(app, earlier, |history, cx| {
                let scroll = history.read_with(cx, |view, _| view.scroll.clone());
                let viewport = scroll.bounds();
                let command = |index| scroll.bounds_for_item(index).unwrap() + scroll.offset();
                for key in ["end", "down", "end"] {
                    cx.simulate_keystrokes(key);
                    cx.run_until_parked();
                    assert!(command(last).size.height > viewport.size.height);
                    assert_eq!(command(last).bottom(), viewport.bottom(), "after {key}");
                }
                cx.simulate_keystrokes("home");
                cx.run_until_parked();
                assert_eq!(command(0).top(), viewport.top());
            });
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_page_keys_read_the_whole_wrapped_command(app: &mut gpui::TestAppContext) {
        let older = "\x1b]133;A\x07$ \x1b]133;B\x07pwd\r\n\x1b]133;C\x07/srv\r\n\x1b]133;D;0\x07";
        for earlier in ["", older] {
            with_wrapped_command(app, earlier, |history, cx| {
                let mut events = cx.cx.events(&history);
                let scroll = history.read_with(cx, |view, _| view.scroll.clone());
                let viewport = scroll.bounds();
                let command = || scroll.bounds_for_item(0).unwrap() + scroll.offset();
                assert_eq!(command().top(), viewport.top());
                cx.simulate_keystrokes("pagedown");
                cx.run_until_parked();
                assert!(command().top() < viewport.top());
                assert!(command().top() > viewport.top() - viewport.size.height);
                assert!(command().bottom() > viewport.bottom());
                cx.simulate_keystrokes("pageup");
                cx.run_until_parked();
                assert_eq!(command().top(), viewport.top());
                while command().bottom() > viewport.bottom() {
                    let before = command().bottom();
                    cx.simulate_keystrokes("pagedown");
                    cx.run_until_parked();
                    assert!(command().bottom() < before);
                }
                cx.simulate_keystrokes("enter");
                release(cx, "enter");
                assert!(matches!(
                    events.try_recv(),
                    Ok(CommandHistoryEvent::Reveal { .. })
                ));
                cx.simulate_keystrokes("pagedown");
                cx.run_until_parked();
                if earlier.is_empty() {
                    assert_eq!(command().bottom(), viewport.bottom());
                } else {
                    history.read_with(cx, |view, _| {
                        assert_eq!(view.selected_row().unwrap().1.command, "pwd")
                    });
                    cx.simulate_keystrokes("pageup");
                    cx.run_until_parked();
                    assert_eq!(command().bottom(), viewport.bottom());
                }
            });
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn double_click_keeps_the_command_below_a_collapsing_row(app: &mut gpui::TestAppContext) {
        let earlier = (1..=8)
            .map(|n| {
                format!(
                    "\x1b]133;A\x07$ \x1b]133;B\x07cmd{n}\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;0\x07"
                )
            })
            .collect::<String>();
        with_wrapped_command(app, &earlier, |history, cx| {
            cx.simulate_resize(gpui::size(px(780.), px(680.)));
            cx.run_until_parked();
            let scroll = history.read_with(cx, |view, _| view.scroll.clone());
            let point = (scroll.bounds_for_item(1).unwrap() + scroll.offset()).center();
            cx.simulate_click(point, Default::default());
            cx.run_until_parked();
            let selected = cx.debug_bounds("history-command-selected").unwrap();
            assert!(!selected.contains(&point));
            crate::app::second_click(cx, point);
            cx.simulate_keystrokes("ctrl-c");
            release(cx, "ctrl-c");
            assert_eq!(
                cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
                    .as_deref(),
                Some("cmd8")
            );
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_clicking_a_wrapped_command_preserves_the_reading_position(
        app: &mut gpui::TestAppContext,
    ) {
        with_wrapped_command(app, "", |history, cx| {
            let scroll = history.read_with(cx, |view, _| view.scroll.clone());
            let position = scroll.bounds().center();
            cx.simulate_event(gpui::ScrollEvent {
                position,
                delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-85.))),
                ..Default::default()
            });
            cx.run_until_parked();
            let offset = scroll.offset();
            assert!(offset.y < px(0.));
            for button in [MouseButton::Left, MouseButton::Right] {
                cx.simulate_mouse_down(position, button, Default::default());
                cx.simulate_mouse_up(position, button, Default::default());
                cx.run_until_parked();
                assert_eq!(scroll.offset(), offset, "{button:?}");
            }
            assert!(history.read_with(cx, |view, _| view.menu.is_some()));
            cx.simulate_keystrokes("ctrl-c");
            release(cx, "ctrl-c");
            let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
            assert_eq!(
                copied,
                history.read_with(cx, |view, _| Some(view.records[0].command.clone()))
            );
            assert_eq!(scroll.offset(), offset);
            cx.simulate_keystrokes("home");
            cx.run_until_parked();
            assert_eq!(scroll.offset().y, px(0.));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_keeps_the_first_wrapped_command_in_place_when_the_second_arrives(
        app: &mut gpui::TestAppContext,
    ) {
        let mut collapsed = None;
        with_commands(app, |history, cx, _, _| {
            collapsed = history.read_with(cx, |view, _| view.scroll.bounds_for_item(1));
        });
        let added = collapsed.unwrap().size.height;
        with_wrapped_command(app, "", |history, cx| {
            let scroll = history.read_with(cx, |view, _| view.scroll.clone());
            cx.simulate_event(gpui::ScrollEvent {
                position: scroll.bounds().center(),
                delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-85.))),
                ..Default::default()
            });
            cx.run_until_parked();
            history.update_in(cx, |view, _, _| {
                let before = scroll.offset().y;
                assert!(before < px(0.));
                let reading = view.selected_id();
                append_command(view);
                assert_eq!(view.selected_id(), reading);
                assert_eq!(scroll.offset().y + added, before);
            });
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_activation_reveals_a_scrolled_away_command_before_leaving_the_panel(
        app: &mut gpui::TestAppContext,
    ) {
        with_long_history(app, |history, cx| {
            cx.update(|window, cx| {
                window.activate_window();
                history.focus_handle(cx).focus(window, cx);
            });
            let mut events = cx.cx.events(&history);
            let scroll = history.read_with(cx, |view, _| view.scroll.clone());
            let scroll_away = |cx: &mut gpui::VisualTestContext| {
                cx.simulate_event(gpui::ScrollEvent {
                    position: scroll.bounds().center(),
                    delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-280.))),
                    ..Default::default()
                });
                cx.run_until_parked();
                let row = scroll.bounds_for_item(0).unwrap() + scroll.offset();
                assert!(row.bottom() < scroll.bounds().top());
            };
            scroll_away(cx);
            cx.simulate_keystrokes("enter");
            release(cx, "enter");
            assert!(
                events.try_recv().is_err(),
                "Enter jumped to an invisible command"
            );
            let row = scroll.bounds_for_item(0).unwrap() + scroll.offset();
            assert!(ui::fully_visible(row, scroll.bounds()));

            let copied = |cx: &mut gpui::VisualTestContext| {
                cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
            };
            for key in ["ctrl-c", "ctrl-insert", "shift-f10"] {
                cx.update(|_, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string("keep".into()))
                });
                scroll_away(cx);
                cx.simulate_keystrokes(key);
                release(cx, key);
                assert!(
                    history.read_with(cx, |view, _| view.menu.is_none()),
                    "{key}"
                );
                let row = scroll.bounds_for_item(0).unwrap() + scroll.offset();
                assert!(ui::fully_visible(row, scroll.bounds()), "{key}");

                if key == "shift-f10" {
                    assert_eq!(copied(cx).as_deref(), Some("keep"));
                    cx.simulate_keystrokes(key);
                    release(cx, key);
                    assert!(history.read_with(cx, |view, _| view.menu.is_some()));
                    cx.simulate_keystrokes("ctrl-c");
                    release(cx, "ctrl-c");
                    assert!(history.read_with(cx, |view, _| view.menu.is_none()));
                }
                assert_eq!(copied(cx).as_deref(), Some("cmd20"), "{key}");
                assert!(events.try_recv().is_err());
            }

            cx.simulate_keystrokes("enter");
            scroll_away(cx);
            release(cx, "enter");
            assert!(
                events.try_recv().is_err(),
                "wheel moved the target before release"
            );
            cx.simulate_keystrokes("home enter");
            release(cx, "enter");
            let command = history.read_with(cx, |view, _| view.records.last().unwrap().id);
            assert!(matches!(events.try_recv(),
                Ok(CommandHistoryEvent::Reveal { command: id, .. }) if id == command
            ));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_menu_keeps_the_selected_action_visible_when_shrunk(app: &mut gpui::TestAppContext) {
        with_commands(app, |history, cx, _, records| {
            cx.simulate_keystrokes("shift-f10 end");
            cx.run_until_parked();
            let scroll = history.read_with(cx, |view, _| view.menu_scroll.clone());
            let copy_output = || scroll.bounds_for_item(3).unwrap() + scroll.offset();
            assert!(ui::fully_visible(copy_output(), scroll.bounds()));
            cx.simulate_resize(gpui::size(px(275.), px(82.)));
            cx.run_until_parked();
            assert!(ui::fully_visible(copy_output(), scroll.bounds()));
            cx.simulate_keystrokes("enter");
            release(cx, "enter");
            assert_eq!(
                cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
                    .as_deref(),
                records[1].output.as_deref()
            );
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_activation_reveals_a_hidden_context_action_before_accepting_it(
        app: &mut gpui::TestAppContext,
    ) {
        with_commands(app, |history, cx, _, records| {
            let mut events = cx.cx.events(&history);
            cx.simulate_keystrokes("shift-f10 home");
            cx.simulate_resize(gpui::size(px(275.), px(82.)));
            cx.run_until_parked();
            let scroll = history.read_with(cx, |view, _| view.menu_scroll.clone());
            cx.simulate_event(gpui::ScrollEvent {
                position: scroll.bounds().center(),
                delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-150.))),
                ..Default::default()
            });
            cx.run_until_parked();
            let first_row = || scroll.bounds_for_item(0).unwrap() + scroll.offset();
            assert!(first_row().bottom() < scroll.bounds().top());
            cx.simulate_keystrokes("space");
            release(cx, "space");
            assert!(
                events.try_recv().is_err(),
                "activated an offscreen menu item"
            );
            assert!(ui::fully_visible(first_row(), scroll.bounds()));
            cx.simulate_keystrokes("space");
            release(cx, "space");
            assert!(matches!(events.try_recv(),
                Ok(CommandHistoryEvent::Reveal { command, .. }) if command == records[1].id
            ));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_keeps_the_chosen_command_visible_when_its_output_expands(
        app: &mut gpui::TestAppContext,
    ) {
        use std::fmt::Write;
        let dir = tempfile::tempdir().unwrap();
        let paths = rustterm::config::AppPaths::discover(Some(dir.path().into())).unwrap();
        let mut output = String::from("\x1b]133;P;RustTerm=bash\x07");
        for id in 1..=8 {
            write!(
                output,
                "\x1b]133;A\x07$ \x1b]133;B\x07build{id}\r\n\x1b]133;C\x07"
            )
            .unwrap();
            output.push_str(&"step\r\n".repeat(if id == 8 { 1 } else { 8 }));
            output.push_str("\x1b]133;D;0\x07");
        }
        let (_server, _, [session]) = crate::app::test_ssh::with_output(dir.path(), &output);
        let (history, ref mut cx) = open_history(app, session, &paths);
        cx.simulate_resize(gpui::size(px(310.), px(410.)));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let scroll = history.read_with(cx, |view, _| view.scroll.clone());
        let list = scroll.bounds();
        let (row, hit) = (1..8)
            .rev()
            .find_map(|row| {
                let bounds = scroll.bounds_for_item(row)? + scroll.offset();
                ui::fully_visible(bounds, list).then_some((row, bounds.center()))
            })
            .unwrap();
        cx.simulate_click(hit, Default::default());
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-c");
        assert_eq!(
            cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text())),
            Some(format!("build{}", 8 - row))
        );
        assert!(scroll.bounds().size.height < list.size.height);
        let selected = scroll.bounds_for_item(row).unwrap() + scroll.offset();
        assert!(
            ui::fully_visible(selected, scroll.bounds()),
            "the output pushed {selected:?} outside {:?}",
            scroll.bounds()
        );
        cx.simulate_event(gpui::ScrollEvent {
            position: scroll.bounds().center(),
            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(400.))),
            ..Default::default()
        });
        history.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert_eq!(scroll.offset().y, px(0.), "manual scrolling was undone");
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        let next = scroll.bounds_for_item(row + 1).unwrap() + scroll.offset();
        assert!(ui::fully_visible(next, scroll.bounds()));
    }

    #[cfg(target_os = "linux")]
    fn append_command(view: &mut CommandHistoryView) {
        let mut records = view.records.to_vec();
        let mut next = records.last().unwrap().clone();
        next.id += 1;
        records.push(next);
        view.update_records(view.run, records.into());
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn scrolling_output_without_focusing_it_keeps_the_command_open(app: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let paths = rustterm::config::AppPaths::discover(Some(dir.path().into())).unwrap();
        let output = format!(
            "\x1b]133;P;RustTerm=bash\x07\x1b]133;A\x07$ \x1b]133;B\x07build\r\n\x1b]133;C\x07{}\x1b]133;D;0\x07",
            "step\r\n".repeat(30)
        );
        let (_server, _, [session]) = crate::app::test_ssh::with_output(dir.path(), &output);
        let (history, ref mut cx) = open_history(app, session, &paths);
        cx.update(|window, cx| {
            window.activate_window();
            history.focus_handle(cx).focus(window, cx);
        });
        cx.run_until_parked();
        let preview = cx.debug_bounds("command-output-preview").unwrap();
        let wheel = |dy| gpui::ScrollEvent {
            position: preview.center(),
            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(dy))),
            ..Default::default()
        };
        cx.simulate_event(wheel(100.));
        cx.run_until_parked();
        assert!(history.read_with(cx, |view, _| view.selection == Selection::Latest));
        for scrollbar in [false, true] {
            if scrollbar {
                let track = point(
                    preview.right() - px(ui::SCROLLBAR_WIDTH / 2.),
                    preview.center().y,
                );
                cx.simulate_click(track, Default::default());
            } else {
                cx.simulate_event(wheel(-100.));
            }
            cx.run_until_parked();
            let current = history.read_with(cx, |view, _| {
                assert!(matches!(view.selection, Selection::Reading(_)));
                view.selected_id().unwrap()
            });
            if scrollbar {
                let row = cx
                    .debug_bounds("history-command-selected")
                    .unwrap()
                    .center();
                cx.simulate_mouse_down(row, MouseButton::Right, Default::default());
                cx.simulate_mouse_up(row, MouseButton::Right, Default::default());
            } else {
                cx.simulate_keystrokes("shift-f10");
            }
            assert!(history.read_with(cx, |view, _| view.menu.is_some()));
            cx.simulate_keystrokes("escape");
            release(cx, "escape");
            history.update_in(cx, |view, window, cx| {
                assert!(view.menu.is_none());
                assert!(view.focus.is_focused(window));
                append_command(view);
                assert_eq!(view.selected_id(), Some(current), "scrollbar: {scrollbar}");
                // Home must target a real shell record, not the simulated arrival.
                view.sync(cx);
            });
            cx.simulate_keystrokes("home");
            cx.run_until_parked();
            assert!(history.read_with(cx, |view, _| view.selection == Selection::Latest));
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn scrolling_without_clicking_keeps_the_same_history_row(app: &mut gpui::TestAppContext) {
        with_long_history(app, |history, cx| {
            cx.simulate_event(gpui::ScrollEvent {
                position: history.read_with(cx, |v, _| v.scroll.bounds().center()),
                delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-257.))),
                ..Default::default()
            });
            cx.run_until_parked();
            history.update_in(cx, |view, _, _| {
                let (top, offset) = view.scroll.logical_scroll_top();
                assert!(top > 0);
                let selected = view.selected_id();
                append_command(view);
                assert_eq!(view.scroll.logical_scroll_top(), (top + 1, offset));
                assert_eq!(view.selected_id(), selected, "keep the open output");
                view.scroll.set_offset(Default::default());
                append_command(view);
                assert_eq!(view.selected_id(), view.records.last().map(|r| r.id));
            });
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn history_shows_the_full_selection_and_copies_only_the_highlighted_output(
        app: &mut gpui::TestAppContext,
    ) {
        use rustterm::config::AppPaths;
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::discover(Some(dir.path().into())).unwrap();
        let long = "printf '%s' alpha beta gamma delta epsilon zeta eta theta iota kappa";
        let output = format!(
            "\x1b]133;P;RustTerm=bash\x07\x1b]133;A\x07$ \x1b]133;B\x07pwd\r\n\x1b]133;C\x07/srv/build\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07{long}\r\n\x1b]133;C\x07alpha beta\r\n\x1b]133;D;0\x07"
        );
        let (_server, _, [session]) = crate::app::test_ssh::with_output(dir.path(), &output);
        let records = session.command_history();
        assert_eq!(records.len(), 2);
        assert_eq!(records[1].command, long);
        let (history, ref mut cx) = open_history(app, session, &paths);
        cx.simulate_resize(gpui::size(px(275.), px(390.)));
        history.update_in(cx, |view, _, cx| {
            // Replay the panel's previous frame before the second command completed.
            view.records = records[..1].to_vec().into();
            assert_eq!(view.selected_id(), Some(records[0].id));
            view.sync(cx);
            assert_eq!(
                view.selected_id(),
                Some(records[1].id),
                "follow the latest completion"
            );
        });
        cx.update(|window, cx| {
            window.activate_window();
            history.focus_handle(cx).focus(window, cx);
        });
        cx.run_until_parked();
        let preview = cx
            .debug_bounds("command-output-preview")
            .expect("read-only command output");
        let title = cx
            .debug_bounds("command-output-title")
            .expect("compact command title above the output");
        assert!(title.bottom() <= preview.top());
        cx.simulate_click(preview.center(), Default::default());
        cx.simulate_keystrokes(
            "ctrl-home shift-right shift-right shift-right shift-right shift-right ctrl-c",
        );
        cx.run_until_parked();
        let copied = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()))
        };
        assert_eq!(copied(cx).as_deref(), Some("alpha"));
        cx.simulate_keystrokes("backspace ctrl-v ctrl-a ctrl-c");
        cx.run_until_parked();
        assert_eq!(copied(cx).as_deref(), records[1].output.as_deref());
        let expanded = cx.debug_bounds("history-command-selected").unwrap();
        cx.update(|window, cx| history.focus_handle(cx).focus(window, cx));
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("history-command-selected")
                .unwrap()
                .size
                .height
                < expanded.size.height
        );
        let preview = cx.debug_bounds("command-output-preview").unwrap();
        cx.simulate_click(preview.center(), Default::default());
        cx.simulate_keystrokes("ctrl-a ctrl-c");
        cx.run_until_parked();
        assert_eq!(copied(cx).as_deref(), records[0].output.as_deref());
        history.update_in(cx, |view, window, cx| {
            assert!(!view.focus.is_focused(window));
            let row = view.scroll.bounds_for_item(0).unwrap();
            let mut next = records.to_vec();
            let mut newest = records[1].clone();
            newest.id += 1;
            next.push(newest);
            let previous_offset = view.scroll.offset();
            view.update_records(view.run, next.clone().into());
            assert_eq!(view.selected_id(), Some(records[0].id));
            assert_eq!(view.scroll.offset().y, previous_offset.y - row.size.height);
            // Evict only the command being read. Do not silently switch output.
            view.update_records(view.run, next[1..].to_vec().into());
            assert!(view.selected_id().is_none());
            assert!(view.selection == Selection::Expired);
            view.sync(cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("command-output-preview").is_none());
        cx.simulate_keystrokes("home ctrl-c");
        cx.run_until_parked();
        assert_eq!(copied(cx).as_deref(), Some(records[1].command.as_str()));
        history.read_with(cx, |view, _| {
            assert!(view.selection == Selection::Latest);
            assert_eq!(view.selected_id(), Some(records[1].id));
        });
    }

    #[test]
    fn copying_command_output_distinguishes_empty_from_whitespace() {
        for (output, expected) in [
            ("", Err(i18n_key::TERMINAL_THIS_COMMAND_PRODUCED_NO_OUTPUT)),
            ("   ", Ok("   ")),
            ("\r\n", Ok("\n")),
            ("  \r\n", Ok("  \n")),
        ] {
            let mut terminal = Terminal::new(24, 4, 20);
            terminal.feed(
                format!("\x1b]133;B\x07cmd\r\n\x1b]133;C\x07{output}\x1b]133;D;0\x07").as_bytes(),
            );
            assert_eq!(command_output(&terminal.command_history()[0]), expected);
        }
    }
}
