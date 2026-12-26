use super::*;
use crate::app::forms::validation_details;

impl SettingsForm {
    pub fn settings(&self, cx: &App) -> anyhow::Result<Settings> {
        let get = |key| self.fields.get(key, cx);
        let mut settings = self.values.clone();
        settings.font_family = get(i18n_key::WORKSPACE_MONOSPACE_FONT);
        settings.font_size = parse_value(
            i18n_key::WORKSPACE_FONT_SIZE,
            &get(i18n_key::WORKSPACE_FONT_SIZE),
        )?;
        settings.line_height = parse_value(
            i18n_key::WORKSPACE_LINE_HEIGHT_MULTIPLIER,
            &get(i18n_key::WORKSPACE_LINE_HEIGHT_MULTIPLIER),
        )?;
        settings.theme = self.draft_theme(cx)?;
        settings.word_delimiters = get(i18n_key::SETTINGS_WORD_DELIMITERS);
        settings.history_lines = parse_value(
            i18n_key::WORKSPACE_HISTORY_LINE_LIMIT,
            &get(i18n_key::WORKSPACE_HISTORY_LINE_LIMIT),
        )?;
        settings.history_bytes = parse_mib(
            i18n_key::WORKSPACE_HISTORY_PER_PANE_MIB,
            &get(i18n_key::WORKSPACE_HISTORY_PER_PANE_MIB),
        )?;
        settings.global_history_bytes = parse_mib(
            i18n_key::WORKSPACE_GLOBAL_HISTORY_MIB,
            &get(i18n_key::WORKSPACE_GLOBAL_HISTORY_MIB),
        )?;
        settings.update_proxy = get(i18n_key::UPDATES_PROXY).trim().to_owned();
        settings.validate()?;
        Ok(settings)
    }

    pub fn reveal_validation_error(
        &mut self,
        error: &anyhow::Error,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((field, message)) = validation_details(error) else {
            return false;
        };
        self.reveal_field(field, message, window, cx)
    }

    pub(crate) fn reveal_field(
        &mut self,
        field: &'static str,
        message: Message,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (section, input) = match field {
            i18n_key::UPDATES_PROXY => {
                // The proxy editor already displays its own live validation.
                self.select_section(SettingsSection::Updates, window, cx);
                return self.section == SettingsSection::Updates;
            }
            i18n_key::SETTINGS_CURRENT_LOCK_PASSWORD => {
                (SettingsSection::Security, &self.lock.current)
            }
            i18n_key::SYNC_PASSPHRASE => (SettingsSection::Sync, &self.sync.password),
            i18n_key::SYNC_REMOTE_SECRET => {
                (SettingsSection::Sync, self.sync.reveal_restore_input())
            }
            i18n_key::SETTINGS_NEW_LOCK_PASSWORD => {
                (SettingsSection::Security, &self.lock.password)
            }
            i18n_key::SETTINGS_CONFIRM_LOCK_PASSWORD => {
                (SettingsSection::Security, &self.lock.confirm)
            }
            i18n_key::CONNECTIONS_IDLE_MINUTES => (SettingsSection::Security, &self.lock.idle),
            _ if FONT_FIELDS.contains(&field) || COLOR_FIELDS.contains(&field) => {
                (SettingsSection::Appearance, self.fields.field(field))
            }
            _ if TERMINAL_FIELDS.contains(&field) => {
                (SettingsSection::Terminal, self.fields.field(field))
            }
            _ => return false,
        };
        let input = input.clone();
        self.select_section(section, window, cx);
        if self.section != section || !self.inputs(cx).contains(&input) {
            return false;
        }
        input.update(cx, |field, cx| field.set_validation_error(message, cx));
        input.read(cx).focus_handle().focus(window, cx);
        true
    }

    // A mismatch can also be resolved by editing the other half of a pair.
    pub(super) fn clear_related_error(&self, input: &Entity<TextInput>, cx: &mut App) {
        if input == &self.lock.password
            && !self.lock.confirm.read(cx).edit_rejected()
            && input.read(cx).value() == self.lock.confirm.read(cx).value()
        {
            self.lock
                .confirm
                .update(cx, |field, cx| field.clear_validation_error(cx));
        }
        if input == self.fields.field(i18n_key::WORKSPACE_HISTORY_PER_PANE_MIB) {
            let global = self.fields.field(i18n_key::WORKSPACE_GLOBAL_HISTORY_MIB);
            if global.read(cx).validation_message()
                == Some(
                    &i18n_key::CONNECTIONS_THE_GLOBAL_HISTORY_BUDGET_MUST_BE_AT_LEAST_THE_PER
                        .into(),
                )
            {
                global.update(cx, |field, cx| field.clear_validation_error(cx));
            }
        }
    }
}
