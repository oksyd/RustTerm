use super::*;
use crate::app::forms::validation_details;

impl SettingsForm {
    pub(super) fn field_text<'a>(&self, key: &'static str, cx: &'a App) -> &'a str {
        self.fields.field(key).read(cx).value()
    }

    pub(super) fn font_metrics(&self, cx: &App) -> anyhow::Result<(f32, f32)> {
        let number = |key| parse_value(key, self.field_text(key, cx));
        Ok((
            number(i18n_key::WORKSPACE_FONT_SIZE)?,
            number(i18n_key::WORKSPACE_LINE_HEIGHT_MULTIPLIER)?,
        ))
    }

    pub(super) fn history_limits(&self, cx: &App) -> anyhow::Result<(usize, usize, usize)> {
        let lines = i18n_key::WORKSPACE_HISTORY_LINE_LIMIT;
        let bytes = |key| parse_mib(key, self.field_text(key, cx));
        Ok((
            parse_value(lines, self.field_text(lines, cx))?,
            bytes(i18n_key::WORKSPACE_HISTORY_PER_PANE_MIB)?,
            bytes(i18n_key::WORKSPACE_GLOBAL_HISTORY_MIB)?,
        ))
    }

    pub fn settings(&self, cx: &App) -> anyhow::Result<Settings> {
        let mut settings = self.values.clone();
        settings.font_family = self.fields.get(i18n_key::WORKSPACE_MONOSPACE_FONT, cx);
        (settings.font_size, settings.line_height) = self.font_metrics(cx)?;
        settings.theme = self.draft_theme(cx)?;
        settings.word_delimiters = self.fields.get(i18n_key::SETTINGS_WORD_DELIMITERS, cx);
        (
            settings.history_lines,
            settings.history_bytes,
            settings.global_history_bytes,
        ) = self.history_limits(cx)?;
        settings.update_proxy = self.proxy_text(cx).to_owned();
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

    pub(super) fn reveal_error_section(
        &mut self,
        section: SettingsSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.select_section(section, window, cx);
        if self.section != section {
            return false;
        }
        if section == SettingsSection::Updates {
            self.expand_update_proxy(window, cx);
        }
        true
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
                return self.reveal_error_section(SettingsSection::Updates, window, cx);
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
        if !self.reveal_error_section(section, window, cx) || !self.inputs(cx).contains(&input) {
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
