use rustterm::i18n::messages as i18n_key;
mod probe;
pub(crate) use probe::{ProbeScope, ProfileTest};
mod profile;
mod settings;
pub(crate) use profile::{CredentialChange, ProfileForm, ProfileSource};
pub use settings::{LockChange, SettingsAction, SettingsForm, SettingsSection, SyncAction};

use crate::app::{text_input::TextInput, ui};
use gpui::{AnyElement, App, Context, Div, Entity, div, prelude::*, px, rgb};
use rustterm::i18n::{Message, tr};
use std::str::FromStr;

pub(super) fn has_pending_input(inputs: &[Entity<TextInput>], cx: &App) -> bool {
    inputs
        .iter()
        .any(|input| input.read(cx).has_pending_input())
}

pub(super) fn rejected_input(
    inputs: Vec<Entity<TextInput>>,
    cx: &App,
) -> Option<Entity<TextInput>> {
    inputs
        .into_iter()
        .find(|input| input.read(cx).edit_rejected())
}

/// Keep raw initial values so invalid drafts still count as unsaved changes.
pub struct Fields(pub Vec<(&'static str, Entity<TextInput>)>, Vec<String>);
impl Fields {
    pub fn new<T: 'static>(values: Vec<(&'static str, String)>, cx: &mut Context<T>) -> Self {
        let fields = values
            .into_iter()
            .map(|(key, value)| (key, input(key, value, cx)))
            .collect();
        let mut result = Self(fields, Vec::new());
        result.1 = result.values(cx);
        result
    }
    pub(crate) fn field(&self, key: &str) -> &Entity<TextInput> {
        &self
            .0
            .iter()
            .find(|(label, _)| *label == key)
            .expect("known form field")
            .1
    }
    pub fn get(&self, key: &str, cx: &App) -> String {
        self.field(key).read(cx).value().to_owned()
    }
    fn values(&self, cx: &App) -> Vec<String> {
        self.0
            .iter()
            .map(|(_, field)| field.read(cx).value().to_owned())
            .collect()
    }
    pub(super) fn mark_saved(&mut self, cx: &App) {
        self.1 = self.values(cx);
    }
    fn changed_in(&self, keys: &[&str], cx: &App) -> bool {
        self.any_changed(cx, |key| keys.contains(&key))
    }
    pub(super) fn any_changed(&self, cx: &App, includes: impl Fn(&str) -> bool) -> bool {
        self.0
            .iter()
            .zip(&self.1)
            .any(|((key, field), initial)| includes(key) && field.read(cx).value() != initial)
    }
    pub fn inputs(&self) -> Vec<Entity<TextInput>> {
        self.0.iter().map(|(_, input)| input.clone()).collect()
    }
    fn selected_inputs(&self, keys: &[&str]) -> Vec<Entity<TextInput>> {
        keys.iter().map(|key| self.field(key).clone()).collect()
    }
    fn selected_rows(&self, keys: &[&str]) -> AnyElement {
        column()
            .children(keys.iter().map(|key| {
                let (label, input) = self.0.iter().find(|(label, _)| label == key).unwrap();
                row(label, input.clone())
            }))
            .into_any_element()
    }
}

fn input<T: 'static>(
    placeholder: &'static str,
    value: impl AsRef<str>,
    cx: &mut Context<T>,
) -> Entity<TextInput> {
    cx.new(|cx| {
        let mut input = TextInput::new(placeholder, false, cx);
        input.set_value(value, cx);
        input
    })
}
fn column() -> Div {
    div().flex().flex_col().gap(px(8.))
}
fn row(label: &'static str, content: impl IntoElement) -> Div {
    ui::form_row(tr(label), content)
}
#[derive(gpui::IntoElement)]
pub(super) struct FocusRow {
    id: gpui::ElementId,
    row: AnyElement,
    reveal: bool,
    scroll: gpui::ScrollHandle,
}

impl FocusRow {
    pub(super) fn new(
        id: impl Into<gpui::ElementId>,
        row: impl IntoElement,
        scroll: gpui::ScrollHandle,
    ) -> Self {
        Self {
            id: id.into(),
            row: row.into_any_element(),
            reveal: false,
            scroll,
        }
    }
}

impl gpui::RenderOnce for FocusRow {
    fn render(self, window: &mut gpui::Window, cx: &mut App) -> impl IntoElement {
        // Follow a newly focused control once, leaving subsequent scrolling to the user.
        let (focus, reveal) = window.with_global_id(self.id, |id, window| {
            window.with_element_state(id, |previous, window| {
                let (focus, last) = previous.unwrap_or_else(|| (cx.focus_handle(), None));
                let current = window.focused(cx).map(|handle| handle.downgrade());
                let reveal = last != current && focus.contains_focused(window, cx);
                ((focus.clone(), reveal), (focus, current))
            })
        });
        div()
            .track_focus(&focus)
            .child(self.row)
            .when(self.reveal || reveal, |row| {
                row.on_children_prepainted(move |children, window, cx| {
                    if let Some(bounds) = children.first() {
                        ui::reveal_bounds(&self.scroll, *bounds, false, window, cx);
                    }
                })
            })
    }
}

fn hint(source: &'static str) -> Div {
    div()
        .text_size(px(11.))
        .text_color(rgb(ui::colors().muted))
        .child(tr(source))
}
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
struct FieldError {
    field: &'static str,
    message: Message,
}

pub(super) fn field_error(field: &'static str, message: impl Into<Message>) -> anyhow::Error {
    FieldError {
        field,
        message: message.into(),
    }
    .into()
}

pub(super) fn validation_details(error: &anyhow::Error) -> Option<(&'static str, Message)> {
    if let Some(error) = error.downcast_ref::<FieldError>() {
        return Some((error.field, error.message.clone()));
    }
    match error.downcast_ref::<rustterm::config::ConfigError>()? {
        rustterm::config::ConfigError::FieldValidation { field, message } => {
            Some((*field, message.clone()))
        }
        _ => None,
    }
}

fn parse_value<T: FromStr>(label: &'static str, text: &str) -> anyhow::Result<T> {
    text.trim().parse().map_err(|_| {
        field_error(
            label,
            rustterm::msg!(
                i18n_key::CONNECTIONS_INVALID_VALUE_FOR_FIELD,
                field = Message::new(label)
            ),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::{FieldError, i18n_key, parse_value};

    #[test]
    fn numeric_parse_failures_retain_the_input_identity() {
        for value in ["", "abc", "-1", "65536"] {
            let error = parse_value::<u16>(i18n_key::WORKSPACE_PORT, value).unwrap_err();
            assert_eq!(
                error.downcast_ref::<FieldError>().unwrap().field,
                i18n_key::WORKSPACE_PORT
            );
        }
        assert_eq!(
            parse_value::<u16>(i18n_key::WORKSPACE_PORT, " 22 ").unwrap(),
            22
        );
    }
}
