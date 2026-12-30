use rustterm::i18n::Message;
use rustterm::i18n::messages as i18n_key;
mod pages;
mod security;
mod sync;
pub use sync::SyncAction;
pub(crate) use sync::SyncForm;
mod shortcuts;
mod updates;
mod validation;
mod word_selection;
use crate::app::updates::Updates;

use super::{Fields, FocusRow, column, field_error, hint, parse_value};
use crate::app::{
    text_input::{InputEvent, TextInput},
    ui::{self, Icon},
};
use gpui::{
    App, Context, Div, Entity, FocusHandle, Focusable, ScrollHandle, Subscription, Window, div,
    prelude::*, px, rgb,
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
struct PaletteDraft {
    theme: Theme,
    // Keep the original text, including any unfinished hex value.
    colors: Vec<String>,
}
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
    initial: Settings,
    custom_palette: Option<PaletteDraft>,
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

impl Focusable for SettingsForm {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.inputs(cx).first().map_or_else(
            || self.section_focus[self.section as usize].clone(),
            |input| input.read(cx).focus_handle(),
        )
    }
}

impl SettingsForm {
    fn section_count() -> usize {
        SettingsSection::ALL.len()
    }
    pub fn new(
        settings: &Settings,
        lock: &AppLockConfig,
        updates: Entity<Updates>,
        window: &mut Window,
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
        let configured = lock.password_hash.is_some();
        let mut form = Self {
            fields,
            updates,
            update_proxy_expanded: false,
            values: settings.clone(),
            initial: settings.clone(),
            custom_palette: None,
            section: SettingsSection::General,
            shortcut_editor: shortcuts::ShortcutEditor::new(window, cx),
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
                cx.subscribe(input, |this, input, event, cx| {
                    if let InputEvent::Rejected(reason) = event {
                        input.update(cx, |field, cx| field.show_rejection(reason, cx));
                        cx.notify();
                    } else if matches!(event, InputEvent::Changed) {
                        this.clear_related_error(&input, cx);
                        cx.notify();
                    }
                })
            })
            .collect();
        // A partial edit (e.g. 10 on the way to 100) can match the saved timeout.
        form._subscriptions.push(cx.on_blur(
            &form.lock.idle.read(cx).focus_handle(),
            window,
            Self::leave_lock_timeout,
        ));
        form._subscriptions
            .push(cx.observe(&form.updates, |_, _, cx| cx.notify()));
        form
    }

    pub fn is_dirty(&self, cx: &App) -> bool {
        SettingsSection::ALL
            .into_iter()
            .any(|section| self.section_dirty(section, cx))
    }

    fn section_dirty(&self, section: SettingsSection, cx: &App) -> bool {
        let (saved, draft) = (&self.initial, &self.values);
        match section {
            SettingsSection::General => {
                saved.language != draft.language
                    || saved.tab_switch_order != draft.tab_switch_order
                    || saved.quick_open_order != draft.quick_open_order
                    || saved.restore_workspace != draft.restore_workspace
                    || saved.auto_reconnect != draft.auto_reconnect
                    || saved.status_bar_monitoring != draft.status_bar_monitoring
            }
            SettingsSection::Appearance => {
                saved.sftp_icon_theme != draft.sftp_icon_theme
                    || saved.app_theme != draft.app_theme
                    || saved.sidebar_connection_details != draft.sidebar_connection_details
                    || self.field_text(i18n_key::WORKSPACE_MONOSPACE_FONT, cx) != saved.font_family
                    || self.font_metrics(cx).ok() != Some((saved.font_size, saved.line_height))
                    || !self.draft_theme(cx).is_ok_and(|theme| theme == saved.theme)
            }
            SettingsSection::Terminal => {
                saved.line_numbers != draft.line_numbers
                    || saved.line_timestamps != draft.line_timestamps
                    || saved.cache_command_output != draft.cache_command_output
                    || saved.highlight != draft.highlight
                    || saved.highlight_selection_matches != draft.highlight_selection_matches
                    || saved.sftp_follow_directory != draft.sftp_follow_directory
                    || self.field_text(i18n_key::SETTINGS_WORD_DELIMITERS, cx)
                        != saved.word_delimiters
                    || self.history_limits(cx).ok()
                        != Some((
                            saved.history_lines,
                            saved.history_bytes,
                            saved.global_history_bytes,
                        ))
            }
            SettingsSection::Shortcuts => saved.shortcuts != draft.shortcuts,
            SettingsSection::Security => {
                saved.confirm_multiline_paste != draft.confirm_multiline_paste
                    || self.lock_is_dirty(cx)
            }
            // Git operations use their own explicit commit action.
            SettingsSection::Sync => false,
            SettingsSection::Updates => {
                saved.check_updates != draft.check_updates
                    || saved.auto_download_portable_updates != draft.auto_download_portable_updates
                    || self.proxy_text(cx) != saved.update_proxy
            }
        }
    }

    fn has_pending_input(&self, cx: &App) -> bool {
        super::has_pending_input(&self.inputs(cx), cx)
    }

    pub fn inputs(&self, cx: &App) -> Vec<Entity<TextInput>> {
        if self.section == SettingsSection::Updates && !self.update_proxy_expanded {
            return Vec::new();
        }
        self.section_inputs(self.section, cx)
    }

    pub(in crate::app) fn reveal_rejected_edit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<TextInput>> {
        for section in SettingsSection::ALL {
            // Filtering shortcuts and connecting a repository do not edit the saved settings.
            if matches!(section, SettingsSection::Shortcuts | SettingsSection::Sync) {
                continue;
            }
            if let Some(input) = super::rejected_input(self.section_inputs(section, cx), cx) {
                self.reveal_error_section(section, window, cx);
                return Some(input);
            }
        }
        None
    }

    fn section_inputs(&self, section: SettingsSection, cx: &App) -> Vec<Entity<TextInput>> {
        match section {
            SettingsSection::General => Vec::new(),
            SettingsSection::Shortcuts => vec![self.shortcut_editor.filter.clone()],
            SettingsSection::Appearance => {
                let mut inputs = self.fields.selected_inputs(FONT_FIELDS);
                inputs.extend(self.fields.selected_inputs(COLOR_FIELDS));
                inputs
            }
            SettingsSection::Terminal => self.fields.selected_inputs(TERMINAL_FIELDS),
            SettingsSection::Security => self.security_inputs(cx),
            SettingsSection::Sync => self.sync_inputs(cx),
            SettingsSection::Updates => self.fields.selected_inputs(&[i18n_key::UPDATES_PROXY]),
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
        if self.has_pending_input(cx) {
            return;
        }
        self.shortcut_editor.cancel();
        if self.git_sync_selected() && section != SettingsSection::Sync {
            self.sync.clear_secrets(cx);
        }
        self.section = section;
        self.section_focus[section as usize].focus(window, cx);
        cx.notify();
    }

    pub fn scroll_handle(&self) -> ScrollHandle {
        self.scroll_handles[self.section as usize].clone()
    }

    fn draft_theme(&self, cx: &App) -> anyhow::Result<Theme> {
        let color = |label| {
            parse_color(self.fields.field(label).read(cx).value()).ok_or_else(|| {
                field_error(
                    label,
                    rustterm::msg!(
                        i18n_key::CONNECTIONS_ENTER_SIX_HEXADECIMAL_DIGITS_FOR_FIELD,
                        field = Message::new(label)
                    ),
                )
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

    fn is_custom_draft(&self, theme: Option<&Theme>) -> bool {
        theme.is_none_or(|theme| theme != &self.initial.theme && *theme != theme.ansi.preset())
    }

    fn apply_terminal_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        let current = self.draft_theme(cx).ok();
        if self.is_custom_draft(current.as_ref()) {
            self.custom_palette = Some(PaletteDraft {
                theme: current.unwrap_or_else(|| self.values.theme.clone()),
                colors: COLOR_FIELDS
                    .iter()
                    .map(|field| self.fields.get(field, cx))
                    .collect(),
            });
        }
        for (field, value) in color_fields(&theme) {
            self.fields.field(field).update(cx, |input, cx| {
                input.set_value(format!("{value:06x}"), cx);
            });
        }
        self.values.theme = theme;
        cx.notify();
    }

    fn restore_palette(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.custom_palette.take() else {
            return;
        };
        for (field, value) in COLOR_FIELDS.iter().zip(draft.colors) {
            self.fields
                .field(field)
                .update(cx, |input, cx| input.set_value(value, cx));
        }
        self.values.theme = draft.theme;
        cx.notify();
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
            SettingsSection::Updates => {
                self.updates_page(ui::RenderPolicy::for_window(window, cx), cx)
            }
        };
        let body = body.when(self.has_pending_input(cx), |page| {
            page.map(ui::preserve_input_focus)
        });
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
                    .debug_selector(move || section.label().to_owned())
                    .relative()
                    .when(
                        self.section_dirty(section, cx)
                            || (section == SettingsSection::Sync && self.has_sync_edits(cx)),
                        |item| {
                            item.child(
                                div()
                                    .debug_selector(move || format!("dirty-{}", section.label()))
                                    .absolute()
                                    .top(px(5.))
                                    .right(px(5.))
                                    .size(px(5.))
                                    .rounded_full()
                                    .bg(rgb(ui::colors().accent)),
                            )
                        },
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
        let header = div()
            .flex()
            .items_center()
            .gap_3()
            .child(tr(self.section.label()))
            .when(self.section == SettingsSection::Shortcuts, |header| {
                header.child(self.shortcut_filter(cx))
            });
        ui::preferences_layout(
            navigation,
            ("settings-content", self.section as usize),
            header,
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

impl SettingsForm {
    fn toggle(
        &self,
        id: &'static str,
        label: &'static str,
        description: Option<&'static str>,
        selected: bool,
        change: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> FocusRow {
        self.focus_row(
            id,
            ui::toggle_row(id, tr(label), description.map(tr), selected).on_click(change),
        )
    }

    fn focus_row(&self, id: &'static str, row: impl IntoElement) -> FocusRow {
        FocusRow::new(id, row, self.scroll_handle())
    }
}

// Valid history budgets fit exactly in f64 (maximum 64 GiB). Dividing by a
// power of two preserves every byte, unlike the old integer-MiB display.
fn format_mib(bytes: usize) -> String {
    (bytes as f64 / 1_048_576.).to_string()
}
fn parse_mib(label: &'static str, text: &str) -> anyhow::Result<usize> {
    let bytes = parse_value::<f64>(label, text)? * 1_048_576.;
    if !bytes.is_finite() || !(0. ..=68_719_476_736.).contains(&bytes) || bytes.fract() != 0. {
        return Err(field_error(
            label,
            rustterm::msg!(
                i18n_key::CONNECTIONS_INVALID_VALUE_FOR_FIELD,
                field = Message::new(label)
            ),
        ));
    }
    usize::try_from(bytes as u64)
        .map_err(|_| field_error(label, i18n_key::WORKSPACE_HISTORY_BUDGET_IS_TOO_LARGE))
}

pub enum SettingsAction {
    RestartForUpdate,
    Sync(SyncAction),
}
impl gpui::EventEmitter<SettingsAction> for SettingsForm {}

fn parse_color(value: &str) -> Option<u32> {
    let value = value.trim();
    let value = value.strip_prefix('#').unwrap_or(value);
    (value.len() == 6 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| u32::from_str_radix(value, 16).ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn shortcut_reference_finds_actions_by_binding_and_keeps_shell_shortcuts_separate(
        app: &mut gpui::TestAppContext,
    ) {
        let (form, cx) = app.add_window_view(|window, cx| {
            let settings = Settings::default();
            let updates = cx.new(|cx| Updates::new(&settings, cx));
            SettingsForm::new(&settings, &AppLockConfig::default(), updates, window, cx)
        });
        form.update_in(cx, |form, window, cx| {
            window.activate_window();
            form.select_section(SettingsSection::Shortcuts, window, cx);
            form.focus_handle(cx).focus(window, cx);
        });
        cx.run_until_parked();
        let search = cx.debug_bounds("shortcut-filter").unwrap();
        let scroll = form.read_with(cx, |v, _| v.scroll_handle());
        assert!(scroll.max_offset().y > px(0.));
        cx.simulate_input("ctrl shift r");
        cx.run_until_parked();
        form.read_with(cx, |v, cx| {
            assert_eq!(v.shortcut_editor.filter.read(cx).value(), "ctrl shift r")
        });
        let reconnect = cx.debug_bounds("shortcut-Ctrl+Shift+R").unwrap();
        assert_eq!(scroll.max_offset().y, px(0.));
        assert!(
            search.bottom() < reconnect.top() && reconnect.bottom() <= scroll.bounds().bottom()
        );
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input(tr(i18n_key::TERMINAL_SHELL_SEARCH_HISTORY));
        cx.run_until_parked();
        let shell = cx.debug_bounds("shortcut-Ctrl+R").unwrap();
        assert_eq!(scroll.max_offset().y, px(0.));
        assert!(search.bottom() < shell.top() && shell.bottom() <= scroll.bounds().bottom());
        assert!(!form.read_with(cx, |v, cx| v.is_dirty(cx)));
    }

    #[gpui::test]
    fn narrow_navigation_gives_the_selected_label_room_and_keeps_every_section_clickable(
        app: &mut gpui::TestAppContext,
    ) {
        let (form, cx) = app.add_window_view(|window, cx| {
            let settings = Settings::default();
            let updates = cx.new(|cx| Updates::new(&settings, cx));
            SettingsForm::new(&settings, &AppLockConfig::default(), updates, window, cx)
        });
        cx.simulate_resize(gpui::size(px(560.), px(520.)));
        cx.run_until_parked();
        for next in SettingsSection::ALL {
            let target = cx.debug_bounds(next.label()).unwrap();
            assert!(target.left() >= px(0.) && target.right() <= px(560.));
            assert!(target.size.width >= px(32.));
            cx.simulate_click(target.center(), Default::default());
            cx.run_until_parked();
            assert_eq!(form.read_with(cx, |form, _| form.section), next);
            let selected = cx.debug_bounds(next.label()).unwrap();
            let other = if next == SettingsSection::General {
                SettingsSection::Updates
            } else {
                SettingsSection::General
            };
            let icon = cx.debug_bounds(other.label()).unwrap();
            assert!(
                selected.size.width > icon.size.width,
                "{next:?}: {selected:?}, {icon:?}"
            );
        }
    }

    #[gpui::test]
    fn tab_reveals_terminal_toggles_without_overriding_manual_scrolling(
        app: &mut gpui::TestAppContext,
    ) {
        let (form, cx) = app.add_window_view(|window, cx| {
            let settings = Settings::default();
            let updates = cx.new(|cx| Updates::new(&settings, cx));
            let mut form =
                SettingsForm::new(&settings, &AppLockConfig::default(), updates, window, cx);
            window.activate_window();
            form.select_section(SettingsSection::Terminal, window, cx);
            form
        });
        cx.simulate_resize(gpui::size(px(850.), px(360.)));
        cx.run_until_parked();
        let scroll = form.read_with(cx, |form, _| form.scroll_handle());
        for id in ["line-toggle", "timestamp-toggle"] {
            cx.update(|window, _| {
                scroll.scroll_to_bottom();
                window.refresh();
            });
            cx.run_until_parked();
            assert!(scroll.offset().y < px(-100.), "manual scroll was reset");
            cx.update(|window, cx| window.focus_next(cx));
            cx.run_until_parked();
            let target = cx.debug_bounds(id).unwrap();
            assert!(
                ui::fully_visible(target, scroll.bounds()),
                "{id} at {target:?} outside {:?}",
                scroll.bounds()
            );
        }
        cx.simulate_keystrokes("space");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("space").unwrap(),
        });
        form.read_with(cx, |form, _| {
            assert_eq!(form.values.line_numbers, form.initial.line_numbers);
            assert_ne!(form.values.line_timestamps, form.initial.line_timestamps);
        });
    }

    #[gpui::test]
    fn tab_back_from_background_reveals_the_terminal_preview_link(app: &mut gpui::TestAppContext) {
        let (form, cx) = appearance_page(app);
        cx.simulate_resize(gpui::size(px(850.), px(360.)));
        let scroll = form.update_in(cx, |form, window, cx| {
            form.fields
                .field(i18n_key::WORKSPACE_BACKGROUND_COLOR_RGB)
                .read(cx)
                .focus_handle()
                .focus(window, cx);
            form.scroll_handle()
        });
        cx.run_until_parked();
        cx.update(|window, _| {
            scroll.set_offset(Default::default());
            window.refresh();
        });
        cx.run_until_parked();
        let link = "terminal-preview-link";
        assert!(cx.debug_bounds(link).unwrap().top() > scroll.bounds().bottom());
        cx.update(|window, cx| window.focus_prev(cx));
        cx.run_until_parked();
        assert!(ui::fully_visible(
            cx.debug_bounds(link).unwrap(),
            scroll.bounds()
        ));
    }

    #[gpui::test]
    fn equivalent_values_clear_the_unsaved_marker_without_rewriting_the_edit(
        app: &mut gpui::TestAppContext,
    ) {
        let (form, cx) = appearance_page(app);
        use i18n_key::*;
        let check = |cx: &mut gpui::VisualTestContext, marker, key, text: &str| {
            let input = form.read_with(cx, |form, _| form.fields.field(key).clone());
            cx.update(|window, cx| input.read(cx).focus_handle().focus(window, cx));
            cx.simulate_keystrokes("ctrl-a");
            cx.simulate_input("invalid");
            cx.run_until_parked();
            assert!(cx.debug_bounds(marker).is_some(), "{key}");
            cx.simulate_keystrokes("ctrl-a");
            cx.simulate_input(text);
            cx.run_until_parked();
            input.read_with(cx, |field, _| assert_eq!(field.value(), text));
            assert!(cx.debug_bounds(marker).is_none(), "{key} = {text:?}");
            assert!(!form.read_with(cx, |form, cx| form.is_dirty(cx)));
        };
        let appearance = "dirty-connections-appearance";
        check(cx, appearance, WORKSPACE_FONT_SIZE, "13.0");
        check(cx, appearance, WORKSPACE_LINE_HEIGHT_MULTIPLIER, "1.60");
        click(cx, CONNECTIONS_TERMINAL);
        let terminal = "dirty-connections-terminal";
        check(cx, terminal, WORKSPACE_HISTORY_LINE_LIMIT, "050000");
        check(cx, terminal, WORKSPACE_HISTORY_PER_PANE_MIB, "64.0");
        check(cx, terminal, WORKSPACE_GLOBAL_HISTORY_MIB, "512.00");
        click(cx, UPDATES_TITLE);
        click(cx, "update-proxy-toggle");
        check(cx, "dirty-updates-title", UPDATES_PROXY, "  ");
    }

    #[gpui::test]
    fn restoring_the_saved_color_in_a_recovered_draft_clears_unsaved_changes(
        app: &mut gpui::TestAppContext,
    ) {
        let (form, cx) = app.add_window_view(|window, cx| {
            let settings = Settings::default();
            let updates = cx.new(|cx| Updates::new(&settings, cx));
            SettingsForm::new(&settings, &AppLockConfig::default(), updates, window, cx)
        });
        form.update_in(cx, |form, _, cx| {
            let warn = form
                .fields
                .field(i18n_key::WORKSPACE_WARN_COLOR_RGB)
                .clone();
            warn.update(cx, |field, cx| field.set_value("#3355AA", cx));
            form.apply_terminal_theme(rustterm::terminal::AnsiPalette::Nord.preset(), cx);
            form.restore_palette(cx);
            assert!(form.is_dirty(cx));
            warn.update(cx, |field, cx| {
                field.set_value(format!("#{:06X}", form.initial.theme.warn), cx)
            });
            assert_eq!(form.settings(cx).unwrap().theme, form.initial.theme);
            assert!(!form.is_dirty(cx));
        });
    }

    #[test]
    fn rgb_input_requires_six_hex_digits() {
        assert_eq!(parse_color("#ABC123"), Some(0xabc123));
        assert_eq!(parse_color("+12345"), None);
    }

    fn appearance_page(
        app: &mut gpui::TestAppContext,
    ) -> (Entity<SettingsForm>, &mut gpui::VisualTestContext) {
        let (form, cx) = app.add_window_view(|window, cx| {
            let settings = Settings {
                check_updates: false,
                ..Settings::default()
            };
            let updates = cx.new(|cx| Updates::new(&settings, cx));
            let mut form =
                SettingsForm::new(&settings, &AppLockConfig::default(), updates, window, cx);
            window.activate_window();
            form.select_section(SettingsSection::Appearance, window, cx);
            form
        });
        cx.simulate_resize(gpui::size(px(1080.), px(1480.)));
        (form, cx)
    }

    fn click(cx: &mut gpui::VisualTestContext, label: &'static str) {
        let bounds = cx.debug_bounds(label).expect(label);
        cx.simulate_click(bounds.center(), Default::default());
        cx.run_until_parked();
    }

    fn word_delimiters_page(
        app: &mut gpui::TestAppContext,
    ) -> (Entity<SettingsForm>, &mut gpui::VisualTestContext) {
        let (form, cx) = appearance_page(app);
        cx.run_until_parked();
        click(cx, SettingsSection::Terminal.label());
        cx.update(|window, cx| {
            form.read(cx)
                .fields
                .field(i18n_key::SETTINGS_WORD_DELIMITERS)
                .read(cx)
                .focus_handle()
                .focus(window, cx);
        });
        cx.run_until_parked();
        (form, cx)
    }

    #[gpui::test]
    fn resetting_word_delimiters_keeps_the_custom_selection_undoable(
        app: &mut gpui::TestAppContext,
    ) {
        let (form, cx) = word_delimiters_page(app);
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("-/；");
        cx.simulate_keystrokes("shift-left");
        click(cx, "word-delimiters-default");
        assert!(!form.read_with(cx, |form, cx| form.is_dirty(cx)));
        cx.simulate_keystrokes("ctrl-z");
        cx.simulate_input("_");
        form.read_with(cx, |form, cx| {
            assert_eq!(form.settings(cx).unwrap().word_delimiters, "-/_");
        });
    }

    #[gpui::test]
    fn word_delimiters_reset_recovers_from_a_rejected_paste(app: &mut gpui::TestAppContext) {
        let (form, cx) = word_delimiters_page(app);
        crate::app::text_input::paste_oversized_text(cx);
        assert!(cx.debug_bounds("input-validation-error").is_some());
        click(cx, "word-delimiters-default");
        assert!(cx.debug_bounds("input-validation-error").is_none());
        form.read_with(cx, |form, cx| {
            assert_eq!(
                form.settings(cx).unwrap().word_delimiters,
                form.initial.word_delimiters
            );
            assert!(!form.is_dirty(cx));
        });
    }

    #[gpui::test]
    fn palette_choices_preserve_an_uncommitted_color_edit(app: &mut gpui::TestAppContext) {
        use gpui::EntityInputHandler;
        use rustterm::terminal::AnsiPalette;
        let (form, cx) = appearance_page(app);
        let warn = form.read_with(cx, |form, _| {
            form.fields
                .field(i18n_key::WORKSPACE_WARN_COLOR_RGB)
                .clone()
        });
        cx.update(|window, cx| warn.read(cx).focus_handle().focus(window, cx));
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("#112233");
        click(cx, i18n_key::SETTINGS_PALETTE_NORD);
        warn.update_in(cx, |field, window, cx| {
            field.focus_handle().focus(window, cx);
            field.select_all(cx);
            field.replace_and_mark_text_in_range(None, "ab", None, window, cx);
        });
        cx.run_until_parked();
        for choice in [
            i18n_key::SETTINGS_PALETTE_GRUVBOX,
            i18n_key::SETTINGS_PALETTE_DRAFT,
        ] {
            click(cx, choice);
            warn.read_with(cx, |field, _| assert!(field.is_composing(), "{choice}"));
        }
        warn.update_in(cx, |field, window, cx| {
            field.replace_text_in_range(None, "abcdef", window, cx)
        });
        cx.run_until_parked();
        click(cx, i18n_key::SETTINGS_PALETTE_GRUVBOX);
        form.read_with(cx, |form, cx| {
            assert_eq!(
                form.settings(cx).unwrap().theme,
                AnsiPalette::GruvboxDark.preset()
            );
        });
        click(cx, i18n_key::SETTINGS_PALETTE_DRAFT);
        form.read_with(cx, |form, cx| {
            let theme = form.settings(cx).unwrap().theme;
            assert_eq!(theme.ansi, AnsiPalette::Nord);
            assert_eq!(theme.warn, 0xabcdef);
        });
    }

    #[gpui::test]
    fn comparing_presets_keeps_custom_colors_and_partial_edits(app: &mut gpui::TestAppContext) {
        use rustterm::terminal::AnsiPalette;
        let (form, cx) = appearance_page(app);
        click(cx, i18n_key::SETTINGS_PALETTE_NORD);
        for code in ["#3355AA", "#12"] {
            form.update_in(cx, |form, _, cx| {
                assert_eq!(form.values.theme.ansi, AnsiPalette::Nord);
                form.fields
                    .field(i18n_key::WORKSPACE_WARN_COLOR_RGB)
                    .update(cx, |field, cx| field.set_value(code, cx));
                cx.notify();
            });
            click(cx, i18n_key::SETTINGS_PALETTE_GRUVBOX);
            click(cx, i18n_key::SETTINGS_PALETTE_SOLARIZED);
            cx.update(|_, cx| {
                assert_eq!(
                    form.read(cx).settings(cx).unwrap().theme,
                    AnsiPalette::SolarizedLight.preset()
                )
            });
            click(cx, "settings-palette-draft");
            cx.update(|_, cx| {
                let form = form.read(cx);
                assert_eq!(
                    form.fields.get(i18n_key::WORKSPACE_WARN_COLOR_RGB, cx),
                    code
                );
                assert_eq!(form.values.theme.ansi, AnsiPalette::Nord);
                if code == "#12" {
                    assert!(form.settings(cx).is_err());
                } else {
                    assert_eq!(form.settings(cx).unwrap().theme.warn, 0x3355aa);
                }
            });
        }
    }

    #[gpui::test]
    fn git_sync_is_reachable_without_changing_preferences(app: &mut gpui::TestAppContext) {
        let (form, cx) = app.add_window_view(|window, cx| {
            let settings = Settings::default();
            let updates = cx.new(|cx| Updates::new(&settings, cx));
            SettingsForm::new(&settings, &AppLockConfig::default(), updates, window, cx)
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
