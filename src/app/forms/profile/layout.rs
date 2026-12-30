//! Presentation state stays separate from the draft that is saved and tested.
use super::super::{FocusRow, column, rejected_input, row};
use super::{ConnectionKind, ProfileForm, SshAuthentication, ssh::SSH_ADVANCED};
use crate::app::{text_input::TextInput, ui};
use gpui::{AnyElement, App, Context, Entity, Window, div, prelude::*, px, rgb};
use rustterm::{
    config::{ElasticsearchAuth, RedisTopology, known_hosts::normalize_host},
    i18n::{messages as key, tr},
};

impl ProfileForm {
    pub fn inputs(&self, cx: &App) -> Vec<Entity<TextInput>> {
        if let Some(inputs) = self.vpn_editor_inputs(cx) {
            return inputs;
        }
        if self.kind == ConnectionKind::Rdp {
            return self.rdp_inputs(cx);
        }
        self.page_inputs(self.advanced, cx)
    }

    pub(in crate::app) fn reveal_rejected_edit(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<Entity<TextInput>> {
        if let Some(inputs) = self.vpn_editor_inputs(cx) {
            return rejected_input(inputs, cx);
        }
        let input = if self.kind == ConnectionKind::Rdp {
            self.rejected_rdp_input(cx)?
        } else {
            let (page, input) = [self.advanced, !self.advanced]
                .into_iter()
                .find_map(|page| {
                    rejected_input(self.page_inputs(page, cx), cx).map(|input| (page, input))
                })?;
            self.advanced = page;
            input
        };
        self.picker.close();
        cx.notify();
        Some(input)
    }

    fn page_inputs(&self, advanced: bool, cx: &App) -> Vec<Entity<TextInput>> {
        if advanced {
            let mut inputs = if self.kind == ConnectionKind::Local {
                let mut inputs = self
                    .arguments
                    .iter()
                    .map(|row| row.value.clone())
                    .collect::<Vec<_>>();
                for row in &self.environment {
                    inputs.extend([row.key.clone(), row.value.clone()]);
                }
                inputs
            } else {
                self.advanced_field_inputs(&self.advanced_fields(cx), cx)
            };
            if let Some(editor) = &self.forward_editor {
                inputs.extend(editor.read(cx).inputs());
            }
            return inputs;
        }
        let mut keys = match self.kind {
            ConnectionKind::Local => vec![key::WORKSPACE_SHELL, key::COMMON_WORKING_DIRECTORY],
            ConnectionKind::Sqlite => vec![key::DATABASE_DATABASE_FILE],
            ConnectionKind::Pve => {
                let mut keys = vec![key::PVE_ENDPOINT];
                keys.extend_from_slice(self.pve_auth.identity_fields());
                keys
            }
            ConnectionKind::Elasticsearch => {
                let mut keys = vec![key::ES_ENDPOINT];
                if self.es_auth == ElasticsearchAuth::Basic {
                    keys.push(key::WORKSPACE_USERNAME);
                }
                keys
            }
            _ => self.address_fields(cx),
        };
        let database = match self.kind {
            ConnectionKind::Ssh => {
                keys.push(key::WORKSPACE_USERNAME);
                match self.ssh_auth {
                    SshAuthentication::PrivateKey if self.managed.id.is_none() => {
                        keys.push(key::CONNECTIONS_PRIVATE_KEY_PATH)
                    }
                    SshAuthentication::Agent => {
                        keys.push(key::CONNECTIONS_SSH_AGENT_SOCKET_OPTIONAL)
                    }
                    _ => {}
                }
                None
            }
            ConnectionKind::Mysql | ConnectionKind::Postgres | ConnectionKind::ClickHouse => {
                keys.push(key::DATABASE_DATABASE_USERNAME);
                Some(key::DATABASE_DATABASE_NAME)
            }
            ConnectionKind::Redis => {
                if self.redis_topology != RedisTopology::Standalone {
                    keys.push(key::REDIS_ADDITIONAL_REDIS_NODES);
                }
                if self.redis_topology == RedisTopology::Sentinel {
                    keys.extend([
                        key::REDIS_SENTINEL_SERVICE_NAME,
                        key::REDIS_SENTINEL_USERNAME,
                    ]);
                }
                keys.push(key::REDIS_ACL_USERNAME_OPTIONAL);
                (self.redis_topology != RedisTopology::Cluster).then_some(key::REDIS_DATABASE_INDEX)
            }
            _ => None,
        };
        let mut inputs = self.fields.selected_inputs(&keys);
        if self.kind == ConnectionKind::Ssh && self.ssh_auth == SshAuthentication::PrivateKey {
            inputs.extend(self.managed.inputs());
        }
        if self.credential_input_visible(cx) {
            inputs.push(self.credentials.input.clone());
        }
        if let Some(database) = database {
            inputs.push(self.fields.field(database).clone());
        }
        inputs.push(self.fields.field(key::COMMON_NAME).clone());
        inputs
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        if let Some(input) = self.inputs(cx).first() {
            input.read(cx).focus_handle().focus(window, cx);
        }
    }

    pub(super) fn advanced_fields(&self, cx: &App) -> Vec<&'static str> {
        match self.kind {
            ConnectionKind::Ssh => SSH_ADVANCED.to_vec(),
            ConnectionKind::Sqlite => vec![key::DATABASE_QUERY_TIMEOUT_SECONDS],
            ConnectionKind::Pve => {
                vec![key::PVE_CA_FILE, key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS]
            }
            ConnectionKind::Elasticsearch if self.elasticsearch_uses_ca(cx) => vec![
                key::ES_CA_FILE,
                key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS,
                key::DATABASE_QUERY_TIMEOUT_SECONDS,
            ],
            ConnectionKind::Elasticsearch
            | ConnectionKind::Mysql
            | ConnectionKind::Postgres
            | ConnectionKind::ClickHouse => vec![
                key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS,
                key::DATABASE_QUERY_TIMEOUT_SECONDS,
            ],
            ConnectionKind::Redis | ConnectionKind::Telnet => {
                vec![key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS]
            }
            _ => Vec::new(),
        }
    }

    pub(super) fn address_fields(&self, cx: &App) -> Vec<&'static str> {
        if self.has_inline_port(cx) {
            vec![key::WORKSPACE_HOST]
        } else {
            vec![key::WORKSPACE_HOST, key::WORKSPACE_PORT]
        }
    }

    pub(super) fn host_port(&self, cx: &App) -> AnyElement {
        if self.has_inline_port(cx) {
            return row(
                key::WORKSPACE_HOST,
                self.fields.field(key::WORKSPACE_HOST).clone(),
            )
            .into_any_element();
        }
        row(
            key::WORKSPACE_HOST,
            div()
                .flex()
                .items_start()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(self.fields.field(key::WORKSPACE_HOST).clone()),
                )
                .child(
                    div()
                        .h(px(ui::metrics::INPUT))
                        .flex()
                        .items_center()
                        .text_color(rgb(ui::colors().muted))
                        .child(tr(key::WORKSPACE_PORT)),
                )
                .child(
                    div()
                        .w(px(80.))
                        .flex_shrink_0()
                        .child(self.fields.field(key::WORKSPACE_PORT).clone()),
                ),
        )
        .into_any_element()
    }

    pub(super) fn page_label(&self, advanced: bool) -> &'static str {
        if !advanced {
            key::RDP_CONNECTION
        } else if self.kind == ConnectionKind::Local {
            key::CONNECTIONS_STARTUP_OPTIONS
        } else {
            key::CONNECTIONS_ADVANCED_TAB
        }
    }

    pub(super) fn page_navigation_blocked(&self, cx: &App) -> bool {
        self.native_pending
            || self.prompts.is_blocked()
            || super::super::has_pending_input(&self.inputs(cx), cx)
    }

    // Changing the mode can hide the active field or reset its editor.
    pub(super) fn mode_button(
        &self,
        label: &'static str,
        selected: bool,
        cx: &Context<Self>,
        select: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> FocusRow {
        let button = Self::navigation_button(
            ui::choice_button(label, label, selected, true).debug_selector(move || label.into()),
            cx,
            select,
        );
        FocusRow::new(label, button, self.scroll_handle())
    }

    pub(super) fn navigation_button(
        button: gpui::Stateful<gpui::Div>,
        cx: &Context<Self>,
        select: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> gpui::Stateful<gpui::Div> {
        button
            .capture_any_mouse_down(cx.listener(
                |this, event: &gpui::MouseDownEvent, window, cx| {
                    // A removed row can put another button under the same pointer.
                    // Block the second press before it steals focus from the next field.
                    if event.button == gpui::MouseButton::Left
                        && (event.click_count > 1 || this.page_navigation_blocked(cx))
                    {
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                },
            ))
            .on_click(cx.listener(move |this, _, window, cx| {
                if !this.page_navigation_blocked(cx) {
                    select(this, window, cx);
                }
            }))
    }

    pub(super) fn select_page(
        &mut self,
        advanced: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.page_navigation_blocked(cx) {
            return;
        }
        self.advanced = advanced;
        self.picker.close();
        self.page_focus[usize::from(advanced)].focus(window, cx);
        cx.notify();
    }

    pub(super) fn network_options(&self, cx: &mut Context<Self>) -> AnyElement {
        column()
            .gap(px(16.))
            .when(self.kind.uses_network(), |body| {
                body.child(self.tunnel_picker(cx))
            })
            .child(self.fields.selected_rows(&self.advanced_fields(cx)))
            .into_any_element()
    }

    pub(super) fn profile_details(&self, cx: &mut Context<Self>) -> AnyElement {
        column()
            .gap(px(12.))
            .mt_2()
            .pt_4()
            .border_t_1()
            .border_color(rgb(ui::colors().border))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(ui::colors().muted))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(tr(key::CONNECTIONS_PROFILE_DETAILS)),
            )
            .child(row(
                key::CONNECTIONS_DISPLAY_NAME_OPTIONAL,
                self.fields.field(key::COMMON_NAME).clone(),
            ))
            .when(!self.groups.is_empty(), |body| {
                body.child(self.group_picker(cx))
            })
            .into_any_element()
    }

    fn suggested_name(&self, cx: &App) -> String {
        let value = match self.kind {
            ConnectionKind::Local => self.fields.get(key::WORKSPACE_SHELL, cx),
            ConnectionKind::Sqlite => self.fields.get(key::DATABASE_DATABASE_FILE, cx),
            ConnectionKind::Elasticsearch => self.fields.get(key::ES_ENDPOINT, cx),
            ConnectionKind::Pve => self.fields.get(key::PVE_ENDPOINT, cx),
            _ => self.address_name(cx).unwrap_or_default(),
        };
        suggested_name(self.kind, &value)
    }

    fn address_name(&self, cx: &App) -> Option<String> {
        let (host, port) = self.host_and_port(cx).ok()?;
        let host = normalize_host(&host).ok()?;
        Some(if Some(port) == self.default_port {
            host
        } else {
            crate::app::route_labels::host(&host, port)
        })
    }

    pub(super) fn profile_name(&self, cx: &App) -> String {
        let name = self.fields.get(key::COMMON_NAME, cx);
        if name.trim().is_empty() {
            self.suggested_name(cx)
        } else {
            name
        }
    }

    pub(super) fn refresh_name_suggestion(&mut self, cx: &mut Context<Self>) {
        let suggestion = self.suggested_name(cx);
        if suggestion != self.name_suggestion {
            self.name_suggestion = suggestion.clone();
            self.fields
                .field(key::COMMON_NAME)
                .update(cx, |input, cx| input.set_placeholder(suggestion, cx));
        }
    }
}

fn suggested_name(kind: ConnectionKind, value: &str) -> String {
    let value = value.trim();
    let suggestion = match kind {
        ConnectionKind::Elasticsearch | ConnectionKind::Pve => url::Url::parse(value)
            .ok()
            .and_then(|url| {
                url.host_str().map(|host| match url.port() {
                    Some(port) => format!("{host}:{port}"),
                    None => host.to_owned(),
                })
            })
            .unwrap_or_default(),
        ConnectionKind::Local | ConnectionKind::Sqlite => value
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_owned(),
        _ => value.to_owned(),
    };
    let mut suggestion = suggestion
        .chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>();
    // Keep both the machine name and the domain/port visible.
    const LIMIT: usize = 128;
    if suggestion.len() > LIMIT {
        let half = (LIMIT - "…".len()) / 2;
        let left = suggestion.floor_char_boundary(half);
        let right = suggestion.ceil_char_boundary(suggestion.len() - half);
        suggestion.replace_range(left..right, "…");
    }
    if suggestion.is_empty() {
        tr(key::COMMON_NEW_CONNECTION).to_owned()
    } else {
        suggestion
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_names_are_bounded_and_exclude_url_credentials_and_paths() {
        assert_eq!(
            suggested_name(ConnectionKind::Ssh, " server.example "),
            "server.example"
        );
        assert_eq!(
            suggested_name(
                ConnectionKind::Elasticsearch,
                "https://user:secret@search.example:9200/private?q=secret"
            ),
            "search.example:9200"
        );
        assert_eq!(
            suggested_name(ConnectionKind::Sqlite, r"C:\data\catalog.sqlite"),
            "catalog.sqlite"
        );
        assert_eq!(suggested_name(ConnectionKind::Local, "/bin/bash"), "bash");
        let long = suggested_name(ConnectionKind::Ssh, &"界".repeat(80));
        assert!(long.len() <= 128);
        assert!(!long.is_empty());
        let address = format!("office.{}test:3390", "region.".repeat(20));
        let long = suggested_name(ConnectionKind::Rdp, &address);
        assert!(long.len() <= 128);
        assert!(long.starts_with("office.") && long.ends_with(".test:3390"));
    }
}
