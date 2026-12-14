use rustterm::i18n::Message;
use rustterm::i18n::messages as i18n_key;
mod pages;
mod security;
mod sync;
pub use sync::SyncAction;
pub(crate) use sync::SyncForm;
mod shortcuts;
mod updates;
mod word_selection;
use crate::app::updates::Updates;

use super::{Fields, column, hint, parse_value};
use crate::app::{
    text_input::{InputEvent, TextInput},
    ui::{self, Icon},
};
use gpui::{
    App, Context, Div, Entity, FocusHandle, ScrollHandle, Subscription, Window, div, prelude::*,
    px, rgb,
};
use rustterm::{
    app_lock,
    config::{
        AppLockConfig, AppTheme, QuickOpenOrder, Secret, Settings, SftpIconTheme, TabSwitchOrder,
        Theme,
    },
    i18n::{Language, tr},
};

const FONT_FIELDS: &[&str] = &[
    i18n_key::WORKSPACE_MONOSPACE_FONT,
    i18n_key::WORKSPACE_FONT_SIZE,
    i18n_key::WORKSPACE_LINE_HEIGHT_MULTIPLIER,
];
const COLOR_FIELDS: &[&str] = &[
    i18n_key::WORKSPACE_BACKGROUND_COLOR_RGB,
    i18n_key::WORKSPACE_TEXT_COLOR_RGB,
    i18n_key::WORKSPACE_WARN_COLOR_RGB,
    i18n_key::WORKSPACE_ERROR_COLOR_RGB,
];
fn color_fields(theme: &Theme) -> impl Iterator<Item = (&'static str, u32)> {
    COLOR_FIELDS
        .iter()
        .copied()
        .zip([theme.background, theme.foreground, theme.warn, theme.error])
}

const TERMINAL_FIELDS: &[&str] = &[
    i18n_key::SETTINGS_WORD_DELIMITERS,
    i18n_key::WORKSPACE_HISTORY_LINE_LIMIT,
    i18n_key::WORKSPACE_HISTORY_PER_PANE_MIB,
    i18n_key::WORKSPACE_GLOBAL_HISTORY_MIB,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsSection {
    General,
    Appearance,
    Terminal,
    Shortcuts,
    Security,
    Sync,
    Updates,
}
impl SettingsSection {
    const ALL: [Self; 7] = [
        Self::General,
        Self::Appearance,
        Self::Terminal,
        Self::Shortcuts,
        Self::Security,
        Self::Sync,
        Self::Updates,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Shortcuts => i18n_key::SETTINGS_SHORTCUTS,
            Self::General => i18n_key::CONNECTIONS_GENERAL,
            Self::Appearance => i18n_key::CONNECTIONS_APPEARANCE,
            Self::Terminal => i18n_key::CONNECTIONS_TERMINAL,
            Self::Security => i18n_key::CONNECTIONS_SECURITY,
            Self::Sync => i18n_key::SYNC_TITLE,
            Self::Updates => i18n_key::UPDATES_TITLE,
        }
    }
}

pub struct LockChange {
    pub current: Secret,
    pub password: Secret,
    pub enabled: bool,
    pub idle_minutes: u32,
}

#[derive(PartialEq, Eq)]
struct SettingsDraft {
    fields: Vec<String>,
    shortcuts: rustterm::config::Shortcuts,
    language: Language,
    tab_switch_order: TabSwitchOrder,
    quick_open_order: QuickOpenOrder,
    sftp_follow_directory: bool,
    sftp_icon_theme: SftpIconTheme,
    app_theme: AppTheme,
    terminal_theme: Theme,
    sidebar_connection_details: bool,
    line_numbers: bool,
    line_timestamps: bool,
    cache_command_output: bool,
    highlight: bool,
    highlight_selection_matches: bool,
    confirm_multiline_paste: bool,
    restore_workspace: bool,
    auto_reconnect: bool,
    status_bar_monitoring: bool,
    check_updates: bool,
    auto_download_portable_updates: bool,
}

struct LockFields {
    configured: bool,
    initial_idle: u32,
    enabled: bool,
    automatic: bool,
    password_pending: bool,
    password_editing: bool,
    current: Entity<TextInput>,
    password: Entity<TextInput>,
    confirm: Entity<TextInput>,
    idle: Entity<TextInput>,
}

pub struct SettingsForm {
    fields: Fields,
    values: Settings,
    initial: SettingsDraft,
    section: SettingsSection,
    shortcut_editor: shortcuts::ShortcutEditor,
    word_preview: Entity<word_selection::WordSelectionPreview>,
    section_focus: [FocusHandle; SettingsSection::ALL.len()],
    scroll_handles: [ScrollHandle; SettingsSection::ALL.len()],
    updates: Entity<Updates>,
    update_proxy_expanded: bool,
    _subscriptions: Vec<Subscription>,
    lock: LockFields,
    pub(crate) sync: SyncForm,
}
impl SettingsForm {
    fn section_count() -> usize {
        SettingsSection::ALL.len()
    }
    pub fn new(
        settings: &Settings,
        lock: &AppLockConfig,
        updates: Entity<Updates>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut field_values = vec![
            (i18n_key::UPDATES_PROXY, settings.update_proxy.clone()),
            (
                i18n_key::SETTINGS_WORD_DELIMITERS,
                settings.word_delimiters.clone(),
            ),
            (
                i18n_key::WORKSPACE_MONOSPACE_FONT,
                settings.font_family.clone(),
            ),
            (
                i18n_key::WORKSPACE_FONT_SIZE,
                settings.font_size.to_string(),
            ),
            (
                i18n_key::WORKSPACE_LINE_HEIGHT_MULTIPLIER,
                settings.line_height.to_string(),
            ),
            (
                i18n_key::WORKSPACE_HISTORY_LINE_LIMIT,
                settings.history_lines.to_string(),
            ),
            (
                i18n_key::WORKSPACE_HISTORY_PER_PANE_MIB,
                format_mib(settings.history_bytes),
            ),
            (
                i18n_key::WORKSPACE_GLOBAL_HISTORY_MIB,
                format_mib(settings.global_history_bytes),
            ),
        ];
        field_values.extend(
            color_fields(&settings.theme).map(|(key, value)| (key, format!("{value:06x}"))),
        );
        let fields = Fields::new(field_values, cx);
        let delimiter_field = fields.field(i18n_key::SETTINGS_WORD_DELIMITERS).clone();
        delimiter_field.update(cx, |field, cx| field.set_literal(false, cx));
        let word_preview =
            cx.new(|cx| word_selection::WordSelectionPreview::new(delimiter_field, cx));
        let initial = SettingsDraft {
            fields: fields.values(cx),
            shortcuts: settings.shortcuts.clone(),
            language: settings.language,
            tab_switch_order: settings.tab_switch_order,
            quick_open_order: settings.quick_open_order,
            sftp_follow_directory: settings.sftp_follow_directory,
            sftp_icon_theme: settings.sftp_icon_theme,
            app_theme: settings.app_theme,
            terminal_theme: settings.theme.clone(),
            sidebar_connection_details: settings.sidebar_connection_details,
            line_numbers: settings.line_numbers,
            line_timestamps: settings.line_timestamps,
            cache_command_output: settings.cache_command_output,
            highlight: settings.highlight,
            highlight_selection_matches: settings.highlight_selection_matches,
            confirm_multiline_paste: settings.confirm_multiline_paste,
            restore_workspace: settings.restore_workspace,
            auto_reconnect: settings.auto_reconnect,
            status_bar_monitoring: settings.status_bar_monitoring,
            check_updates: settings.check_updates,
            auto_download_portable_updates: settings.auto_download_portable_updates,
        };
        let configured = lock.password_hash.is_some();
        let mut form = Self {
            fields,
            updates,
            update_proxy_expanded: false,
            values: settings.clone(),
            initial,
            section: SettingsSection::General,
            shortcut_editor: shortcuts::ShortcutEditor::new(cx),
            word_preview,
            section_focus: std::array::from_fn(|_| cx.focus_handle()),
            scroll_handles: std::array::from_fn(|_| ScrollHandle::new()),
            _subscriptions: Vec::new(),
            sync: SyncForm::new(cx),
            lock: LockFields {
                configured,
                initial_idle: lock.idle_minutes,
                enabled: configured,
                automatic: !configured || lock.idle_minutes > 0,
                password_pending: false,
                password_editing: false,
                current: cx
                    .new(|cx| TextInput::new(i18n_key::SETTINGS_CURRENT_LOCK_PASSWORD, true, cx)),
                password: cx
                    .new(|cx| TextInput::new(i18n_key::SETTINGS_NEW_LOCK_PASSWORD, true, cx)),
                confirm: cx
                    .new(|cx| TextInput::new(i18n_key::SETTINGS_CONFIRM_LOCK_PASSWORD, true, cx)),
                idle: cx.new(|cx| {
                    let mut input = TextInput::new(i18n_key::CONNECTIONS_IDLE_MINUTES, false, cx);
                    input.set_value(default_idle_minutes(lock.idle_minutes).to_string(), cx);
                    input
                }),
            },
        };
        let mut inputs = form.fields.inputs();
        inputs.extend(form.sync.all_inputs());
        inputs.extend([
            form.lock.current.clone(),
            form.lock.password.clone(),
            form.lock.confirm.clone(),
            form.lock.idle.clone(),
        ]);
        form._subscriptions = inputs
            .iter()
            .map(|input| {
                cx.subscribe(input, |this, _, event, cx| {
                    if matches!(event, InputEvent::Changed) {
                        this.refresh_lock_inputs(cx);
                        cx.notify();
                    }
                })
            })
            .collect();
        form._subscriptions
            .push(cx.observe(&form.updates, |_, _, cx| cx.notify()));
        form
    }

    pub fn is_dirty(&self, cx: &App) -> bool {
        self.initial
            != SettingsDraft {
                fields: self.fields.values(cx),
                shortcuts: self.values.shortcuts.clone(),
                language: self.values.language,
                tab_switch_order: self.values.tab_switch_order,
                quick_open_order: self.values.quick_open_order,
                sftp_follow_directory: self.values.sftp_follow_directory,
                sftp_icon_theme: self.values.sftp_icon_theme,
                app_theme: self.values.app_theme,
                terminal_theme: self
                    .draft_theme(cx)
                    .unwrap_or_else(|_| self.values.theme.clone()),
                sidebar_connection_details: self.values.sidebar_connection_details,
                line_numbers: self.values.line_numbers,
                line_timestamps: self.values.line_timestamps,
                cache_command_output: self.values.cache_command_output,
                highlight: self.values.highlight,
                highlight_selection_matches: self.values.highlight_selection_matches,
                confirm_multiline_paste: self.values.confirm_multiline_paste,
                restore_workspace: self.values.restore_workspace,
                auto_reconnect: self.values.auto_reconnect,
                status_bar_monitoring: self.values.status_bar_monitoring,
                check_updates: self.values.check_updates,
                auto_download_portable_updates: self.values.auto_download_portable_updates,
            }
            || self.lock_is_dirty(cx)
    }

    pub fn inputs(&self, cx: &App) -> Vec<Entity<TextInput>> {
        match self.section {
            SettingsSection::General | SettingsSection::Shortcuts => Vec::new(),
            SettingsSection::Appearance => {
                let mut inputs = self.fields.selected_inputs(FONT_FIELDS);
                inputs.extend(self.fields.selected_inputs(COLOR_FIELDS));
                inputs
            }
            SettingsSection::Terminal => self.fields.selected_inputs(TERMINAL_FIELDS),
            SettingsSection::Security => self.security_inputs(cx),
            SettingsSection::Sync => self.sync_inputs(),
            SettingsSection::Updates if self.update_proxy_expanded => {
                self.fields.selected_inputs(&[i18n_key::UPDATES_PROXY])
            }
            SettingsSection::Updates => Vec::new(),
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &App) {
        if let Some(input) = self.inputs(cx).first() {
            input.read(cx).focus(window);
        } else {
            self.section_focus[self.section as usize].focus(window);
        }
    }

    pub fn select_section(
        &mut self,
        section: SettingsSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.section == SettingsSection::Sync && self.sync.busy {
            return;
        }
        if self
            .inputs(cx)
            .iter()
            .any(|input| input.read(cx).is_composing())
        {
            return;
        }
        self.shortcut_editor.cancel();
        self.section = section;
        self.section_focus[section as usize].focus(window);
        if section == SettingsSection::Updates && self.update_proxy(cx).is_err() {
            self.expand_update_proxy(window, cx);
        }
        cx.notify();
    }

    pub fn scroll_handle(&self) -> ScrollHandle {
        self.scroll_handles[self.section as usize].clone()
    }

    pub fn validation_section(&self, cx: &App) -> Option<SettingsSection> {
        self.parsed_settings(cx)
            .err()
            .map(|(section, _)| section)
            .or_else(|| {
                self.lock_change(cx)
                    .err()
                    .map(|_| SettingsSection::Security)
            })
    }

    pub fn settings(&self, cx: &App) -> anyhow::Result<Settings> {
        self.parsed_settings(cx).map_err(|(_, error)| error)
    }

    fn draft_theme(&self, cx: &App) -> anyhow::Result<Theme> {
        let color = |label| {
            parse_color(&self.fields.get(label, cx)).ok_or_else(|| {
                anyhow::anyhow!(rustterm::msg!(
                    i18n_key::CONNECTIONS_ENTER_SIX_HEXADECIMAL_DIGITS_FOR_FIELD,
                    field = Message::new(label)
                ))
            })
        };
        Ok(Theme {
            background: color(i18n_key::WORKSPACE_BACKGROUND_COLOR_RGB)?,
            foreground: color(i18n_key::WORKSPACE_TEXT_COLOR_RGB)?,
            warn: color(i18n_key::WORKSPACE_WARN_COLOR_RGB)?,
            error: color(i18n_key::WORKSPACE_ERROR_COLOR_RGB)?,
            ..self.values.theme.clone()
        })
    }

    fn apply_terminal_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        for (field, value) in color_fields(&theme) {
            self.fields.field(field).update(cx, |input, cx| {
                input.set_value(format!("{value:06x}"), cx);
            });
        }
        self.values.theme = theme;
        cx.notify();
    }

    fn parsed_settings(&self, cx: &App) -> Result<Settings, (SettingsSection, anyhow::Error)> {
        let get = |key| self.fields.get(key, cx);
        let mut settings = self.values.clone();
        let appearance = || -> anyhow::Result<Settings> {
            let mut settings = settings.clone();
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
            settings.validate()?;
            Ok(settings)
        };
        settings = appearance().map_err(|error| (SettingsSection::Appearance, error))?;
        let history = || -> anyhow::Result<Settings> {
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
            settings.validate()?;
            Ok(settings)
        };
        let mut settings = history().map_err(|error| (SettingsSection::Terminal, error))?;
        settings.update_proxy = self
            .update_proxy(cx)
            .map_err(|error| (SettingsSection::Updates, error))?
            .to_owned();
        Ok(settings)
    }
}

impl Render for SettingsForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let compact = crate::app::window_frame::WindowFrame::new(window)
            .content_size(window.viewport_size())
            .width
            < px(720.);
        let body = match self.section {
            SettingsSection::Shortcuts => self.shortcuts_page(window, cx),
            SettingsSection::General => self.general(cx),
            SettingsSection::Appearance => self.appearance(cx),
            SettingsSection::Terminal => self.terminal(cx),
            SettingsSection::Security => self.security(cx),
            SettingsSection::Sync => self.sync_page(cx),
            SettingsSection::Updates => self.updates_page(cx),
        };
        let navigation =
            ui::preferences_navigation(compact).children(SettingsSection::ALL.into_iter().map(
                |section| {
                    let selected = section == self.section;
                    let icon = match section {
                        SettingsSection::Shortcuts => Icon::Key,
                        SettingsSection::General => Icon::Settings,
                        SettingsSection::Appearance => Icon::Eye,
                        SettingsSection::Terminal => Icon::Terminal,
                        SettingsSection::Security => Icon::Shield,
                        SettingsSection::Sync => Icon::Link,
                        SettingsSection::Updates => Icon::Refresh,
                    };
                    ui::preferences_item(
                        ("settings-section", section as usize),
                        tr(section.label()),
                        icon,
                        selected,
                        compact,
                    )
                    .track_focus(
                        &self.section_focus[section as usize]
                            .clone()
                            .tab_stop(selected),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_section(section, window, cx)
                    }))
                    .on_key_down(cx.listener(
                        move |this, event: &gpui::KeyDownEvent, window, cx| {
                            if event.keystroke.modifiers.modified() {
                                return;
                            }
                            let index = match event.keystroke.key.as_str() {
                                "left" | "up" => {
                                    (section as usize + Self::section_count() - 1)
                                        % Self::section_count()
                                }
                                "right" | "down" => (section as usize + 1) % Self::section_count(),
                                "home" => 0,
                                "end" => Self::section_count() - 1,
                                _ => return,
                            };
                            this.select_section(SettingsSection::ALL[index], window, cx);
                            window.prevent_default();
                            cx.stop_propagation();
                        },
                    ))
                },
            ));
        ui::preferences_layout(
            navigation,
            ("settings-content", self.section as usize),
            tr(self.section.label()),
            body,
            self.scroll_handle(),
            compact,
        )
    }
}

fn default_idle_minutes(minutes: u32) -> u32 {
    if minutes == 0 { 10 } else { minutes }
}

fn section_heading(label: &'static str) -> Div {
    div()
        .pt(px(20.))
        .pb(px(4.))
        .text_size(px(11.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(rgb(ui::colors().muted))
        .child(tr(label))
}

fn setting_row(
    label: &'static str,
    description: Option<&'static str>,
    control: impl IntoElement,
) -> Div {
    ui::setting_row(tr(label), description.map(tr), control)
}

fn toggle(
    id: &'static str,
    label: &'static str,
    description: Option<&'static str>,
    selected: bool,
) -> gpui::Stateful<Div> {
    ui::toggle_row(id, tr(label), description.map(tr), selected)
}
// Valid history budgets fit exactly in f64 (maximum 64 GiB). Dividing by a
// power of two preserves every byte, unlike the old integer-MiB display.
fn format_mib(bytes: usize) -> String {
    (bytes as f64 / 1_048_576.).to_string()
}
fn parse_mib(label: &'static str, text: &str) -> anyhow::Result<usize> {
    let bytes = parse_value::<f64>(label, text)? * 1_048_576.;
    if !bytes.is_finite() || !(0. ..=68_719_476_736.).contains(&bytes) || bytes.fract() != 0. {
        anyhow::bail!(rustterm::msg!(
            i18n_key::CONNECTIONS_INVALID_VALUE_FOR_FIELD,
            field = Message::new(label)
        ));
    }
    usize::try_from(bytes as u64).map_err(|_| {
        anyhow::anyhow!(Message::new(
            i18n_key::WORKSPACE_HISTORY_BUDGET_IS_TOO_LARGE
        ))
    })
}

pub enum SettingsAction {
    RestartForUpdate,
    Sync(SyncAction),
}
impl gpui::EventEmitter<SettingsAction> for SettingsForm {}

fn parse_color(value: &str) -> Option<u32> {
    let value = value.trim();
    let value = value.strip_prefix('#').unwrap_or(value);
    (value.len() == 6)
        .then(|| u32::from_str_radix(value, 16).ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn git_sync_is_reachable_without_changing_preferences(app: &mut gpui::TestAppContext) {
        let (form, cx) = app.add_window_view(|_, cx| {
            let settings = Settings::default();
            let updates = cx.new(|cx| Updates::new(&settings, cx));
            SettingsForm::new(&settings, &AppLockConfig::default(), updates, cx)
        });
        let sync = SettingsSection::ALL
            .into_iter()
            .find(|section| section.label() == i18n_key::SYNC_TITLE)
            .expect("settings navigation must expose Git configuration sync");
        cx.update(|window, cx| {
            form.update(cx, |form, cx| {
                form.select_section(sync, window, cx);
                assert!(!form.is_dirty(cx));
            });
        });
    }

    #[test]
    fn history_budget_preserves_sub_mib_values() {
        for bytes in [1024, 1_048_577, 67_108_865, 68_719_476_736] {
            assert_eq!(
                parse_mib(i18n_key::WORKSPACE_GLOBAL_HISTORY_MIB, &format_mib(bytes)).unwrap(),
                bytes
            );
        }
        assert!(parse_mib(i18n_key::WORKSPACE_GLOBAL_HISTORY_MIB, "NaN").is_err());
        assert!(parse_mib(i18n_key::WORKSPACE_GLOBAL_HISTORY_MIB, "-1").is_err());
        assert!(parse_mib(i18n_key::WORKSPACE_GLOBAL_HISTORY_MIB, "65537").is_err());
    }
}
