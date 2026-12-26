//! The gateway editor commits independently of the unfinished destination.
use super::super::{column, hint, input, row};
use super::{
    ProfileForm, TextInput, Uuid, ui,
    vpn::{VpnKind, gateway_values},
    wireguard::WireGuardDraft,
};
use gpui::{AnyElement, App, Context, Entity, ScrollHandle, Window, div, prelude::*};
use rustterm::{
    config::{AppConfig, Profile, Secret, VpnGateway, VpnProfile},
    i18n::{messages as key, tr},
};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Library {
    pub entries: Vec<VpnProfile>,
    pub selected: Option<Uuid>,
    users: HashMap<Uuid, Vec<String>>,
    editor: Option<Editor>,
}

struct Editor {
    id: Uuid,
    name: Entity<TextInput>,
    original_kind: Option<VpnKind>,
    original: [String; 2],
    password: Option<Secret>,
    password_cleared: bool,
    previous_import: Option<WireGuardDraft>,
    scroll: ScrollHandle,
    deleting: bool,
    return_to_connection: bool,
}

impl Library {
    pub fn new(selected: Option<Uuid>) -> Self {
        Self {
            selected,
            ..Self::default()
        }
    }

    pub(super) fn clear_sensitive(&mut self) {
        if let Some(editor) = &mut self.editor {
            editor.password_cleared |= editor.password.take().is_some();
            if let Some(draft) = &mut editor.previous_import {
                draft.clear_sensitive();
            }
        }
    }

    pub(super) fn replacing_import(&mut self, previous: WireGuardDraft) {
        if let Some(editor) = &mut self.editor {
            editor.previous_import.get_or_insert(previous);
        }
    }

    fn selected(&self) -> Option<&VpnProfile> {
        let id = self.selected?;
        self.entries.iter().find(|entry| entry.id == id)
    }
}

impl ProfileForm {
    pub fn set_vpn_library(&mut self, config: &AppConfig) {
        self.library.entries.clone_from(&config.vpn_gateways);
        self.library.users.clear();
        if !self.library.entries.is_empty() {
            for (id, profile) in config.vpn_usage() {
                self.library
                    .users
                    .entry(id)
                    .or_default()
                    .push(profile.name.clone());
            }
        }
    }

    pub(super) fn saved_vpn<'a>(&'a self, profiles: &'a [Profile]) -> Option<&'a VpnGateway> {
        if self.library.selected.is_some() {
            return self.library.selected().map(|p| &p.gateway);
        }
        profiles
            .iter()
            .find(|p| p.id == self.id && p.vpn_profile.is_none())
            .and_then(|p| p.connection.vpn_gateway())
    }

    /// The same endpoint can serve multiple independently managed routes.
    pub(super) fn credential_source_id(&self) -> Option<Uuid> {
        let profile = self.original.as_ref()?;
        (profile.vpn_profile == self.library.selected).then_some(profile.id)
    }

    pub fn editing_vpn(&self) -> bool {
        self.library.editor.is_some()
    }

    pub fn deleting_vpn(&self) -> bool {
        self.library.editor.as_ref().is_some_and(|e| e.deleting)
    }

    // Gateways are saved independently. Compare with the fields visible when
    // the editor opened, not the parent connection's initial values.
    pub fn vpn_edit_dirty(&self, cx: &App) -> bool {
        let Some(editor) = &self.library.editor else {
            return false;
        };
        let saved = self.library.selected();
        let original = saved
            .and_then(|entry| gateway_values(&entry.gateway))
            .unwrap_or_else(|| editor.original.each_ref().map(String::as_str));
        self.vpn_kind != editor.original_kind
            || editor.name.read(cx).value() != saved.map_or("", |entry| entry.name.as_str())
            || self
                .gateway_fields()
                .into_iter()
                .zip(original)
                .any(|(key, value)| self.fields.field(key).read(cx).value() != value)
            || self.vpn_password.read(cx).value()
                != editor.password.as_ref().map_or("", Secret::expose)
            || (editor.previous_import.is_some()
                && matches!(self.wireguard, WireGuardDraft::Imported(..)))
    }

    pub fn cancel_vpn_deletion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.library.editor {
            editor.deleting = false;
            editor.name.read(cx).focus_handle().focus(window, cx);
            cx.notify();
        }
    }

    pub fn vpn_editor_id(&self) -> Option<Uuid> {
        self.library.editor.as_ref().map(|e| e.id)
    }

    pub(super) fn vpn_editor_scroll(&self) -> Option<ScrollHandle> {
        self.library.editor.as_ref().map(|e| e.scroll.clone())
    }

    pub(super) fn vpn_editor_inputs(&self, cx: &App) -> Option<Vec<Entity<TextInput>>> {
        let editor = self.library.editor.as_ref()?;
        if editor.deleting {
            return Some(Vec::new());
        }
        let mut inputs = vec![editor.name.clone()];
        inputs.extend(self.advanced_field_inputs(&[], cx));
        Some(inputs)
    }

    pub fn apply_vpn_edit(&self, config: &mut AppConfig, cx: &App) -> anyhow::Result<()> {
        let missing = || anyhow::anyhow!(tr(key::CONNECTIONS_INVALID_VPN_REFERENCE));
        let editor = self.library.editor.as_ref().ok_or_else(missing)?;
        if config.vpn_gateways.iter().find(|g| g.id == editor.id) != self.library.selected() {
            return Err(missing());
        }
        if editor.deleting {
            config.remove_vpn_profile(editor.id)?;
        } else {
            let gateway = self.vpn_config(&config.profiles, cx)?.ok_or_else(missing)?;
            config.upsert_vpn_profile(VpnProfile {
                id: editor.id,
                name: editor.name.read(cx).value().trim().to_owned(),
                gateway,
            })?;
        }
        Ok(())
    }

    pub fn return_to_connection(&self) -> bool {
        self.library
            .editor
            .as_ref()
            .is_some_and(|editor| editor.return_to_connection)
    }

    pub fn review_vpn(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_vpn_editor(false, window, cx);
    }

    /// The new file is installed, but directory sync failed. Retry from the
    /// installed credential reference without replaying a secret or deletion.
    pub fn resume_vpn_after_commit(
        &mut self,
        config: &AppConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reopen = !self.deleting_vpn();
        let nested = self.return_to_connection();
        self.close_vpn_editor(Some(config), window, cx);
        if reopen {
            self.open_vpn_editor(nested, window, cx);
        }
    }

    pub(super) fn open_vpn_editor(
        &mut self,
        return_to_connection: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = self.library.selected();
        let name = input(
            key::CONNECTIONS_VPN_NAME,
            saved.map_or("", |g| g.name.as_str()),
            cx,
        );
        let fields = self.gateway_fields();
        let original = fields.map(|key| self.fields.get(key, cx));
        if let Some(values) = saved.and_then(|g| gateway_values(&g.gateway)) {
            for (field, value) in fields.into_iter().zip(values) {
                self.fields
                    .field(field)
                    .update(cx, |field, cx| field.set_value(value, cx));
            }
        }
        self.test = None;
        if !self.prompts.is_blocked() {
            name.read(cx).focus_handle().focus(window, cx);
        }
        let password = self.vpn_password.read(cx).value();
        self.library.editor = Some(Editor {
            id: self.library.selected.unwrap_or_else(Uuid::new_v4),
            name,
            original_kind: self.vpn_kind,
            original,
            password: (!password.is_empty()).then(|| Secret::new(password.to_owned())),
            password_cleared: self.vpn_password_cleared,
            previous_import: None,
            scroll: ScrollHandle::new(),
            deleting: false,
            return_to_connection,
        });
        cx.notify();
    }

    pub fn close_vpn_editor(
        &mut self,
        committed: Option<&AppConfig>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.library.editor.take() else {
            return;
        };
        self.test = None;
        self.vpn_kind = editor.original_kind;
        for (field, value) in self.gateway_fields().into_iter().zip(editor.original) {
            self.fields
                .field(field)
                .update(cx, |field, cx| field.set_value(value, cx));
        }
        let restored = editor.password.filter(|_| committed.is_none());
        self.vpn_password.update(cx, |input, cx| {
            input.set_value(restored.as_ref().map_or("", Secret::expose), cx)
        });
        self.vpn_password_cleared = committed.is_none() && editor.password_cleared;
        if let Some(previous) = editor.previous_import {
            self.wireguard = previous;
        }
        if let Some(config) = committed {
            self.wireguard = Default::default();
            self.set_vpn_library(config);
            self.library.selected = (!editor.deleting).then_some(editor.id);
            self.vpn_kind = self.library.selected().map(|g| VpnKind::from(&g.gateway));
            self.ssh_profiles = config
                .profiles
                .iter()
                .filter(|p| matches!(p.connection, rustterm::config::Connection::Ssh(_)))
                .cloned()
                .collect();
        }
        if !self.prompts.is_blocked() {
            self.tunnel_focus.focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn vpn_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let saved = self.library.selected.is_some();
        let manage = ui::text_button(
            "manage-vpn",
            if saved {
                key::CONNECTIONS_EDIT_VPN
            } else {
                key::CONNECTIONS_SAVE_AS_VPN
            },
            ui::ButtonStyle::Neutral,
        )
        .debug_selector(|| "manage-vpn".into())
        .on_click(cx.listener(|this, _, window, cx| this.open_vpn_editor(true, window, cx)));
        if saved {
            let actions = row(
                if self.is_proxy() {
                    key::WORKSPACE_STEP_PROXY
                } else {
                    key::CONNECTIONS_STEP_VPN
                },
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(self.test_vpn_button(cx))
                    .child(manage),
            );
            return column()
                .child(actions)
                .when(self.is_proxy(), |body| {
                    let authenticated = self
                        .library
                        .selected()
                        .is_some_and(|p| p.gateway.requires_credential());
                    body.child(self.proxy_help(authenticated))
                })
                .into_any_element();
        }
        column()
            .child(self.vpn_fields(cx))
            .child(div().flex().justify_end().child(manage))
            .into_any_element()
    }

    pub(super) fn vpn_editor_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(editor) = &self.library.editor else {
            return div().into_any_element();
        };
        let mut body = column()
            .id("vpn-editor")
            .size_full()
            .p_4()
            .gap_4()
            .overflow_y_scroll()
            .track_scroll(&editor.scroll)
            .map(ui::preserve_scroll_axes);
        if editor.deleting {
            let name = self.library.selected().map_or("", |p| p.name.as_str());
            body = body.child(rustterm::trf!(
                key::CONNECTIONS_DELETE_VPN_PROMPT,
                name = name
            ));
        } else {
            body = body
                .child(row(key::CONNECTIONS_VPN_NAME, editor.name.clone()))
                .when(self.is_proxy(), |body| {
                    body.child(self.proxy_protocol_picker(cx))
                })
                .child(self.vpn_fields(cx));
            if let Some(users) = self.library.users.get(&editor.id) {
                body = body
                    .child(hint(key::CONNECTIONS_VPN_IN_USE))
                    .child(
                        div()
                            .debug_selector(|| "vpn-affected-connections".into())
                            .text_sm()
                            .child(users.join(" · ")),
                    )
                    .child(hint(key::CONNECTIONS_VPN_CHANGE_IMPACT));
            } else if self.library.selected.is_some() {
                body = body.child(
                    div().flex().child(
                        ui::text_button(
                            "delete-vpn",
                            key::CONNECTIONS_DELETE_VPN,
                            ui::ButtonStyle::Danger,
                        )
                        .debug_selector(|| "delete-vpn".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(editor) = this.library.editor.as_mut() {
                                editor.deleting = true;
                                this.test = None;
                                cx.notify();
                            }
                        })),
                    ),
                );
            } else {
                body = body.child(hint(key::CONNECTIONS_VPN_INDEPENDENT));
            }
        }
        ui::scrollable(body, Some(editor.scroll.clone())).into_any_element()
    }
}
