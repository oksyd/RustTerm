use super::*;
use gpui::{Div, PromptLevel};
use std::collections::HashMap;

// A saved command can be edited from multiple windows or replaced by a sync.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Draft {
    New(String),
    Saved(QuickCommand),
}

impl Draft {
    fn fields(&self) -> (&str, &str) {
        match self {
            Self::New(text) => ("", text),
            Self::Saved(original) => (&original.name, &original.command),
        }
    }

    // The editor displays LF. Keep the saved line endings on a rename.
    fn same_text(&self, edited: &str) -> bool {
        let original = self.fields().1;
        original == edited
            || original.contains('\r')
                && crate::app::text_input::normalize_line_endings(original) == edited
    }

    fn conflicted(&self, commands: &[QuickCommand]) -> bool {
        matches!(self, Self::Saved(original) if !commands.contains(original))
    }
}

// Existing or synced profiles can contain duplicates. Use the same comparison
// as palette search and keep display numbering out of the saved name.
pub(super) struct CommandNames(HashMap<String, Vec<Uuid>>);

impl CommandNames {
    pub(super) fn new(commands: &[QuickCommand]) -> Self {
        let mut groups = HashMap::<_, Vec<_>>::new();
        for command in commands {
            groups
                .entry(Self::key(&command.name))
                .or_default()
                .push(command.id);
        }
        Self(groups)
    }

    fn key(name: &str) -> String {
        name.trim().to_lowercase()
    }

    fn conflicts(&self, name: &str, draft: &Draft) -> bool {
        let Some(group) = self.0.get(&Self::key(name)) else {
            return false;
        };
        match draft {
            Draft::New(_) => true,
            Draft::Saved(original) => {
                name != original.name.trim() && group.as_slice() != [original.id]
            }
        }
    }

    pub(super) fn label(&self, command: &QuickCommand) -> String {
        let name = command.name.trim();
        if let Some(group) = self.0.get(&Self::key(name))
            && group.len() > 1
            && let Some(index) = group.iter().position(|id| *id == command.id)
        {
            return format!("[{}/{}] {name}", index + 1, group.len());
        }
        name.to_owned()
    }

    fn copy_name(&self, base: String) -> String {
        let mut name = base.clone();
        let mut number = 2;
        while self.0.contains_key(&Self::key(&name)) {
            let suffix = format!(" ({number})");
            let end = base.floor_char_boundary(256 - suffix.len());
            name = format!("{}{suffix}", base[..end].trim_end());
            number += 1;
        }
        name
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static PASTE_SNAPSHOTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn sorted_words(text: &str) -> Vec<&str> {
    let mut words: Vec<_> = text.split_whitespace().collect();
    words.sort_unstable();
    words
}

pub(super) fn saved_items(
    commands: &[QuickCommand],
    query: &str,
    paste_run: Option<Uuid>,
) -> impl Iterator<Item = Item> {
    let names = CommandNames::new(commands);
    let detail = tr(i18n_key::WORKSPACE_SAVED_COMMAND);
    let words = query
        .contains(char::is_whitespace)
        .then(|| sorted_words(query));
    let mut matches = Vec::new();
    for command in commands {
        let name = names.label(command);
        let paste = paste_run.and_then(|run| {
            let label = rustterm::trf!(i18n_key::WORKSPACE_PASTE_SAVED_COMMAND_NAME, name = name);
            matches_label(&label, detail, query).then_some((run, label))
        });
        let edit = rustterm::trf!(i18n_key::WORKSPACE_EDIT_SAVED_COMMAND_NAME, name = name);
        let edit = matches_label(&edit, "", query).then_some(edit);
        if paste.is_some() || edit.is_some() {
            // Matching accepts words in any order. Keep a complete name ahead
            // of longer variants while still preferring the exact phrase.
            let rank = ConnectionRank::name(command.name.trim(), query);
            let complete = rank == ConnectionRank::Name
                || words
                    .as_ref()
                    .is_some_and(|terms| sorted_words(&command.name.to_lowercase()) == *terms);
            matches.push(((!complete, rank), command, paste, edit));
        }
    }
    if !query.is_empty() {
        matches.sort_by_key(|(rank, ..)| *rank);
    }
    matches
        .into_iter()
        .flat_map(move |(_, command, paste, edit)| {
            let paste = paste.map(|(run, label)| {
                #[cfg(test)]
                PASTE_SNAPSHOTS.update(|n| n + 1);
                Item {
                    label: label.into(),
                    detail: detail.into(),
                    action: Action::PasteSaved {
                        run,
                        command: command.clone(),
                    },
                }
            });
            let edit = edit.map(|label| Item {
                label: label.into(),
                detail: SharedString::default(),
                action: Action::Edit(command.id),
            });
            paste.into_iter().chain(edit)
        })
}

impl Palette {
    pub(in crate::app::workspace) fn has_command_edits(&self, cx: &App) -> bool {
        self.editing.as_ref().is_some_and(|draft| {
            self.has_pending_input(cx)
                || draft.fields().0 != self.name.read(cx).value()
                || !draft.same_text(self.command.read(cx).value())
        })
    }
}

#[derive(Clone, Copy)]
enum Confirmation {
    Discard,
    Delete,
}

impl Workspace {
    pub(super) fn edit_quick_command(
        &mut self,
        id: Option<Uuid>,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let draft = match id {
            Some(id) => {
                let Some(original) = self.config.quick_commands.iter().find(|cmd| cmd.id == id)
                else {
                    return;
                };
                Draft::Saved(original.clone())
            }
            None => Draft::New(text),
        };
        let panel = &mut self.ui_for_mut(window).palette;
        let (name, text) = draft.fields();
        panel.name.update(cx, |input, cx| input.set_value(name, cx));
        panel
            .command
            .update(cx, |input, cx| input.set_value(text, cx));
        panel.editing = Some(draft);
        panel.name.read(cx).focus_handle().focus(window, cx);
        window.refresh();
    }

    pub(super) fn request_palette_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ui_for(window).palette.has_command_edits(cx) {
            self.confirm_command(Confirmation::Discard, window, cx);
        } else {
            self.close_palette(window, cx);
        }
    }

    fn confirm_command(
        &mut self,
        action: Confirmation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panel = &self.ui_for(window).palette;
        if panel.has_pending_input(cx) {
            return;
        }
        let Some(draft) = panel.editing.clone() else {
            return;
        };
        let (title, choices) = match action {
            Confirmation::Discard => (
                tr(i18n_key::WORKSPACE_DISCARD_COMMAND).to_owned(),
                [
                    tr(i18n_key::WORKSPACE_KEEP_EDITING),
                    tr(i18n_key::WORKSPACE_DISCARD_CHANGES),
                ],
            ),
            Confirmation::Delete => {
                let Draft::Saved(original) = &draft else {
                    return;
                };
                if self.modal_saving || draft.conflicted(&self.config.quick_commands) {
                    return;
                }
                (
                    rustterm::trf!(
                        i18n_key::WORKSPACE_DELETE_COMMAND,
                        name = CommandNames::new(&self.config.quick_commands).label(original)
                    ),
                    [tr(i18n_key::COMMON_CANCEL), tr(i18n_key::COMMON_DELETE)],
                )
            }
        };
        let Some(permit) = self.host_state(window).prompts.acquire() else {
            return;
        };
        let response = window.prompt(PromptLevel::Warning, &title, None, &choices, cx);
        cx.spawn_in(window, async move |owner, cx| {
            let answer = response.await;
            let _ = owner.update_in(cx, |ws, window, cx| {
                let panel = &ws.ui_for(window).palette;
                if !permit.is_valid()
                    || ws.closing
                    || !panel.is_open()
                    || panel.editing.as_ref() != Some(&draft)
                {
                    return;
                }
                drop(permit);
                if answer != Ok(1) {
                    return;
                }
                if let Confirmation::Delete = action {
                    let Draft::Saved(original) = draft else {
                        return;
                    };
                    if ws.modal_saving || !ws.config.quick_commands.contains(&original) {
                        cx.notify();
                        return;
                    }
                    ws.config
                        .quick_commands
                        .retain(|command| command.id != original.id);
                    ws.save(cx);
                }
                ws.close_palette(window, cx);
            });
        })
        .detach();
    }

    pub(super) fn save_quick_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.write_command(false, window, cx);
    }

    fn write_command(&mut self, copy: bool, window: &mut Window, cx: &mut Context<Self>) {
        let panel = &self.ui_for(window).palette;
        if !panel.is_open()
            || self.closing
            || self.modal_saving
            || self.lock_screen.locked
            || self.host_state(window).prompts.is_busy()
            || panel.has_pending_input(cx)
        {
            return;
        }
        let Some(draft) = &panel.editing else { return };
        if draft.conflicted(&self.config.quick_commands) != copy {
            if !copy {
                // Reveal the conflict, but require a separate action to save a copy.
                panel.editor_scroll.scroll_to_bottom();
                panel.editor_save.focus(window, cx);
            }
            cx.notify();
            return;
        }
        // A rejected paste leaves the previous field value intact.
        for field in [&panel.name, &panel.command] {
            if TextInput::focus_rejected(field, window, cx) {
                return;
            }
        }
        let name = panel.name.read(cx).value().trim().to_owned();
        let command = panel.command.read(cx).value().to_owned();
        let invalid_name = name.is_empty() || name.len() > 256;
        if invalid_name || command.trim().is_empty() {
            let field = if invalid_name {
                &panel.name
            } else {
                &panel.command
            };
            field.update(cx, |input, cx| {
                input.set_validation_error(
                    i18n_key::WORKSPACE_ENTER_A_COMMAND_NAME_AND_COMMAND_TEXT.into(),
                    cx,
                );
                input.focus_handle().focus(window, cx);
            });
            return;
        }
        let names = CommandNames::new(&self.config.quick_commands);
        if !copy && names.conflicts(&name, draft) {
            panel.name.update(cx, |input, cx| {
                input.set_validation_error(i18n_key::WORKSPACE_COMMAND_NAME_IN_USE.into(), cx);
                input.focus_handle().focus(window, cx);
            });
            return;
        }
        let mut candidate = self.config.clone();
        if let Draft::Saved(original) = draft
            && !copy
        {
            let Some(existing) = candidate
                .quick_commands
                .iter_mut()
                .find(|cmd| cmd.id == original.id)
            else {
                return;
            };
            existing.name = name;
            if !draft.same_text(&command) {
                existing.command = command;
            }
        } else {
            if candidate.quick_commands.len() >= 256 {
                panel.name.update(cx, |input, cx| {
                    input.set_validation_error(
                        i18n_key::WORKSPACE_TOO_MANY_SAVED_COMMANDS.into(),
                        cx,
                    );
                });
                return;
            }
            let name = if copy { names.copy_name(name) } else { name };
            candidate.quick_commands.push(QuickCommand {
                id: Uuid::new_v4(),
                name,
                command,
            });
        }
        if let Err(error) = candidate.validate() {
            panel.command.update(cx, |input, cx| {
                input.set_validation_error(Message::from_error(error), cx);
            });
            return;
        }
        self.config.quick_commands = candidate.quick_commands;
        self.save(cx);
        self.close_palette(window, cx);
    }

    pub(super) fn command_editor(
        &self,
        card: gpui::Stateful<Div>,
        panel: &Palette,
        draft: &Draft,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Stateful<Div> {
        let busy = self.modal_saving.then_some(i18n_key::WORKSPACE_SAVING);
        let conflict = draft.conflicted(&self.config.quick_commands);
        let (save_id, save_label) = if conflict {
            ("save-command-copy", i18n_key::WORKSPACE_SAVE_COMMAND_COPY)
        } else {
            ("save-command", i18n_key::COMMON_SAVE)
        };
        let field = |input: &Entity<TextInput>, other: &Entity<TextInput>| {
            div()
                .flex_shrink_0()
                .capture_any_mouse_down(preserve_pending_input(other))
                .child(input.clone())
        };
        let fields = div()
            .id("command-edit-fields")
            .flex()
            .flex_col()
            .gap_2()
            .min_h_0()
            .overflow_y_scroll()
            .map(ui::preserve_scroll_axes)
            .child(field(&panel.name, &panel.command))
            .child(field(&panel.command, &panel.name))
            .when(conflict, |card| {
                card.child(ui::feedback(tr(i18n_key::WORKSPACE_COMMAND_CHANGED), false))
            });
        card.child(tr(i18n_key::WORKSPACE_SAVED_COMMAND))
            .child(ui::scrollable(fields, Some(panel.editor_scroll.clone())))
            .child(
                ui::form_actions([&panel.name, &panel.command], window, cx)
                    .flex_shrink_0()
                    .gap_2()
                    .justify_end()
                    .when(matches!(draft, Draft::Saved(_)) && !conflict, |row| {
                        row.child(
                            ui::text_button_with_reason(
                                "delete-saved-command",
                                i18n_key::COMMON_DELETE,
                                ui::ButtonStyle::Danger,
                                busy,
                            )
                            .debug_selector(|| "delete-saved-command".into())
                            .on_click(cx.listener(
                                |ws, _, window, cx| {
                                    ws.confirm_command(Confirmation::Delete, window, cx)
                                },
                            )),
                        )
                        .child(div().flex_1())
                    })
                    .child(
                        ui::text_button(
                            "cancel-command-edit",
                            i18n_key::COMMON_CANCEL,
                            ui::ButtonStyle::Neutral,
                        )
                        .debug_selector(|| "cancel-command-edit".into())
                        .track_focus(&panel.editor_cancel)
                        .on_click(
                            cx.listener(|ws, _, window, cx| ws.request_palette_close(window, cx)),
                        ),
                    )
                    .child(
                        ui::text_button_with_reason(
                            save_id,
                            save_label,
                            ui::ButtonStyle::Primary,
                            busy,
                        )
                        .debug_selector(move || save_id.into())
                        .track_focus(&panel.editor_save.clone().tab_stop(busy.is_none()))
                        .on_click(cx.listener(move |ws, _, window, cx| {
                            ws.write_command(conflict, window, cx)
                        })),
                    ),
            )
    }
}
