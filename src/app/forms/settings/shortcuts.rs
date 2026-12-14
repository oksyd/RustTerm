use super::{SettingsForm, SettingsSection, setting_row};
use crate::app::ui::{self, ButtonStyle, Icon};
use gpui::{Context, Div, FocusHandle, KeyDownEvent, Window, div, prelude::*, px, rgb};
use rustterm::config::{ShortcutAction, ShortcutChord, Shortcuts};
use rustterm::i18n::{messages as key, tr};

#[derive(Default)]
enum Edit {
    #[default]
    Idle,
    Recording(ShortcutAction),
    Conflict {
        action: ShortcutAction,
        proposed: Box<Shortcuts>,
        owner: ShortcutAction,
    },
}

pub(super) struct ShortcutEditor {
    edit: Edit,
    buttons: [FocusHandle; ShortcutAction::ALL.len()],
    notice: Option<String>,
}

impl ShortcutEditor {
    pub(super) fn new(cx: &mut Context<SettingsForm>) -> Self {
        Self {
            edit: Edit::Idle,
            buttons: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            notice: None,
        }
    }
    pub(super) fn cancel(&mut self) {
        self.edit = Edit::Idle;
        self.notice = None;
    }
}

impl SettingsForm {
    fn choose_shortcut(
        &mut self,
        action: ShortcutAction,
        chord: ShortcutChord,
        cx: &mut Context<Self>,
    ) {
        self.shortcut_editor.cancel();
        if let Some(label) = chord.reserved_action() {
            self.shortcut_editor.notice = Some(rustterm::trf!(
                key::SETTINGS_SHORTCUT_FIXED,
                shortcut = chord.label(),
                action = tr(label)
            ));
            self.shortcut_editor.edit = Edit::Recording(action);
        } else if let Some(owner) = self.values.shortcuts.owner(&chord)
            && owner != action
        {
            let mut proposed = Box::new(self.values.shortcuts.clone());
            proposed.assign(action, Some(chord));
            self.shortcut_editor.edit = Edit::Conflict {
                action,
                owner,
                proposed,
            };
        } else {
            self.values.shortcuts.assign(action, Some(chord));
        }
        cx.notify();
    }

    pub fn record_shortcut(
        &mut self,
        event: &KeyDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.section != SettingsSection::Shortcuts
            || matches!(self.shortcut_editor.edit, Edit::Idle)
        {
            return false;
        }
        let stroke = &event.keystroke;
        if stroke.key == "escape" && !stroke.modifiers.modified() {
            self.shortcut_editor.cancel();
            cx.notify();
            return true;
        }
        let Edit::Recording(action) = self.shortcut_editor.edit else {
            return false;
        };
        if !self.shortcut_editor.buttons[action as usize].is_focused(window) {
            self.shortcut_editor.cancel();
            cx.notify();
            return false;
        }
        if event.is_held {
            return true;
        }
        if let Some(chord) = ShortcutChord::capture(stroke) {
            self.choose_shortcut(action, chord, cx);
        } else {
            self.shortcut_editor.notice = Some(tr(key::SETTINGS_SHORTCUT_UNSUPPORTED).to_owned());
            cx.notify();
        }
        true
    }

    pub(super) fn shortcuts_page(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let mut page = div().flex().flex_col().gap_2().child(
            div()
                .pb_2()
                .text_color(rgb(ui::colors().muted))
                .child(tr(key::SETTINGS_SHORTCUT_HINT)),
        );
        for action in ShortcutAction::ALL {
            let handle = &self.shortcut_editor.buttons[action as usize];
            let recording = matches!(self.shortcut_editor.edit, Edit::Recording(a) if a == action)
                && handle.is_focused(window);
            page = page.child(setting_row(
                action.label(),
                None,
                self.shortcut_controls(action, recording, cx),
            ));
            if let Edit::Conflict {
                action: target,
                ref proposed,
                owner,
            } = self.shortcut_editor.edit
                && target == action
            {
                page = page.child(self.shortcut_conflict(action, owner, proposed, cx));
            }
            if recording && let Some(msg) = &self.shortcut_editor.notice {
                page = page.child(
                    div()
                        .text_color(rgb(ui::colors().warning))
                        .child(msg.clone()),
                );
            }
        }
        page
    }

    fn shortcut_controls(
        &self,
        action: ShortcutAction,
        recording: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let binding = self.values.shortcuts.binding(action);
        let handle = &self.shortcut_editor.buttons[action as usize];
        let label = if recording {
            tr(key::SETTINGS_SHORTCUT_RECORD)
        } else {
            binding_label(&self.values.shortcuts, action)
        };
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                ui::text_button_control(
                    ("shortcut-record", action as usize),
                    label.to_owned(),
                    ButtonStyle::Neutral,
                    true,
                )
                .track_focus(handle)
                .min_w(px(112.))
                .when(recording, |b| b.border_color(rgb(ui::colors().accent)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.shortcut_editor.cancel();
                    this.shortcut_editor.edit = Edit::Recording(action);
                    this.shortcut_editor.buttons[action as usize].focus(window);
                    cx.notify();
                })),
            )
            .child(
                ui::icon_button_with_reason(
                    ("shortcut-clear", action as usize),
                    Icon::Close,
                    key::SETTINGS_SHORTCUT_CLEAR,
                    binding.is_none().then_some(key::SETTINGS_NO_SHORTCUT),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.shortcut_editor.cancel();
                    this.values.shortcuts.assign(action, None);
                    cx.notify();
                })),
            )
            .child(
                ui::icon_button_with_reason(
                    ("shortcut-default", action as usize),
                    Icon::Refresh,
                    key::SETTINGS_SHORTCUT_DEFAULT,
                    (binding == Some(&action.default_binding()))
                        .then_some(key::SETTINGS_ALREADY_DEFAULT),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.choose_shortcut(action, action.default_binding(), cx)
                })),
            )
    }

    fn shortcut_conflict(
        &self,
        target: ShortcutAction,
        owner: ShortcutAction,
        proposed: &Shortcuts,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = ui::colors();
        let cancel = ui::text_button("shortcut-cancel", key::COMMON_CANCEL, ButtonStyle::Neutral)
            .debug_selector(|| "shortcut-cancel".into())
            .on_click(cx.listener(|this, _, _, cx| {
                this.shortcut_editor.cancel();
                cx.notify();
            }));
        let replace = ui::text_button(
            "shortcut-replace",
            key::SETTINGS_SHORTCUT_REPLACE,
            ButtonStyle::Primary,
        )
        .debug_selector(|| "shortcut-replace".into())
        .on_click(cx.listener(|this, _, _, cx| {
            if let Edit::Conflict { proposed, .. } = std::mem::take(&mut this.shortcut_editor.edit)
            {
                this.values.shortcuts = *proposed;
                cx.notify();
            }
        }));
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded(px(4.))
            .bg(rgb(colors.input))
            .child(
                div()
                    .text_color(rgb(colors.warning))
                    .child(tr(key::SETTINGS_SHORTCUT_CONFLICT)),
            )
            .children([target, owner].map(|action| {
                let unassigned = proposed.binding(action).is_none();
                div()
                    .debug_selector(move || {
                        if unassigned {
                            "shortcut-preview-unassigned".into()
                        } else {
                            "shortcut-preview-assigned".into()
                        }
                    })
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .justify_between()
                    .child(tr(action.label()))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                div().text_color(rgb(colors.muted)).child(
                                    binding_label(&self.values.shortcuts, action).to_owned(),
                                ),
                            )
                            .child("→")
                            .child(
                                div()
                                    .when(unassigned, |label| label.text_color(rgb(colors.warning)))
                                    .child(binding_label(proposed, action).to_owned()),
                            ),
                    )
            }))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(cancel)
                    .child(replace),
            )
    }
}

fn binding_label(shortcuts: &Shortcuts, action: ShortcutAction) -> &str {
    shortcuts
        .binding(action)
        .map_or(tr(key::SETTINGS_SHORTCUT_UNASSIGNED), ShortcutChord::label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::updates::Updates;
    use rustterm::config::{AppLockConfig, Settings};

    #[gpui::test]
    fn shortcut_conflicts_show_both_outcomes_before_replacement(app: &mut gpui::TestAppContext) {
        use ShortcutAction::{Palette, QuickOpen};
        let (form, cx) = app.add_window_view(|window, cx| {
            let settings = Settings {
                check_updates: false,
                ..Settings::default()
            };
            let updates = cx.new(|cx| Updates::new(&settings, cx));
            let mut form = SettingsForm::new(&settings, &AppLockConfig::default(), updates, cx);
            form.select_section(SettingsSection::Shortcuts, window, cx);
            form
        });
        for button in ["shortcut-cancel", "shortcut-replace"] {
            form.update_in(cx, |form, _, cx| {
                form.choose_shortcut(QuickOpen, Palette.default_binding(), cx);
                assert!(!form.is_dirty(cx));
            });
            let assigned = cx.debug_bounds("shortcut-preview-assigned").unwrap();
            let unassigned = cx.debug_bounds("shortcut-preview-unassigned").unwrap();
            let action = cx.debug_bounds(button).unwrap();
            assert!(assigned.bottom() <= unassigned.top() && unassigned.bottom() <= action.top());
            cx.simulate_click(action.center(), Default::default());
            cx.run_until_parked();
            cx.update(|_, cx| {
                let form = form.read(cx);
                let saved = form.settings(cx).unwrap().shortcuts;
                if button == "shortcut-cancel" {
                    assert_eq!(saved, form.initial.shortcuts);
                } else {
                    assert_eq!(saved.binding(QuickOpen), Some(&Palette.default_binding()));
                    assert!(saved.binding(Palette).is_none());
                }
            });
        }
    }
}
