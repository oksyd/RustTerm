use super::local::{StartupError, StartupField};
use super::{ConnectionKind, ProfileForm};
use crate::app::forms::validation_details;
use gpui::{Context, Window};
use rustterm::i18n::messages as i18n_key;
use rustterm::{connection_progress::Step, rdp::ConnectionStage};

impl ProfileForm {
    pub(in crate::app) fn focus_route(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.kind == ConnectionKind::Rdp {
            self.rdp_view.page = super::rdp::RdpPage::Advanced;
        } else {
            self.advanced = true;
        }
        self.tunnel_focus.focus(window, cx);
        cx.notify();
    }

    /// A failed test must keep its draft intact, including any unsaved secret.
    pub(in crate::app) fn review_step(
        &mut self,
        step: Step,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.native_pending || self.prompts.is_blocked() {
            return;
        }
        self.picker.close();
        if (self.ssh_profile.is_some() && crate::app::connection_progress::gateway_step(step))
            || (matches!(step, Step::Vpn | Step::Proxy)
                && (self.vpn_kind == Some(super::vpn::VpnKind::WireGuard)
                    || self.library.selected.is_some() && !self.editing_vpn()))
        {
            self.focus_route(window, cx);
            return;
        }
        let field = match step {
            Step::Vpn => i18n_key::CONNECTIONS_CSTP_GATEWAY_URL,
            Step::Proxy => i18n_key::CONNECTIONS_PROXY_ENDPOINT,
            Step::DatabaseFile => i18n_key::DATABASE_DATABASE_FILE,
            Step::Jump(_) => i18n_key::CONNECTIONS_JUMP_HOSTS_COMMA_SEPARATED,
            Step::SshAuthentication | Step::Rdp(ConnectionStage::Authentication) => {
                i18n_key::WORKSPACE_USERNAME
            }
            _ => i18n_key::WORKSPACE_HOST,
        };
        self.reveal_field_page(field, cx);
        if let Some((_, input)) = self.fields.0.iter().find(|(label, _)| *label == field) {
            input.read(cx).focus_handle().focus(window, cx);
        } else {
            self.focus(window, cx);
        }
        cx.notify();
    }

    fn reveal_field_page(&mut self, field: &'static str, cx: &gpui::App) {
        if self.editing_vpn() {
            return;
        }
        if self.kind == ConnectionKind::Rdp {
            self.reveal_rdp_field(field);
        } else {
            self.advanced = self.advanced_fields(cx).contains(&field) || Self::is_vpn_field(field);
        }
    }

    /// Present a local validation failure at its input; connection failures stay global.
    pub fn reveal_validation_error(
        &mut self,
        error: &anyhow::Error,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.picker.close();
        if let Some(error) = error.downcast_ref::<StartupError>() {
            let input = match error.field {
                StartupField::Argument(index) => {
                    self.arguments.get(index).map(|row| row.value.clone())
                }
                StartupField::EnvironmentKey(index) => {
                    self.environment.get(index).map(|row| row.key.clone())
                }
                StartupField::EnvironmentValue(index) => {
                    self.environment.get(index).map(|row| row.value.clone())
                }
            };
            if let Some(input) = input {
                self.advanced = true;
                for input in self.inputs(cx) {
                    input.update(cx, |input, cx| input.clear_validation_error(cx));
                }
                input.update(cx, |input, cx| {
                    input.set_validation_error(error.message.clone(), cx)
                });
                input.read(cx).focus_handle().focus(window, cx);
                cx.notify();
                return true;
            }
        }
        let Some((field, message)) = validation_details(error) else {
            return false;
        };
        if field == i18n_key::CONNECTIONS_PORT_FORWARDS_SEMICOLON_SEPARATED {
            return self.reveal_pending_forward(window, cx);
        }
        if field == i18n_key::CONNECTIONS_WG_PROFILE {
            self.reveal_field_page(field, cx);
            self.wireguard = super::wireguard::WireGuardDraft::Error(message);
            self.tunnel_focus.focus(window, cx);
            cx.notify();
            return true;
        }
        if field == i18n_key::ES_CA_FILE
            && self.kind == ConnectionKind::Elasticsearch
            && !self.elasticsearch_uses_ca(cx)
        {
            return false;
        }
        let input = match field {
            i18n_key::COMMON_NAME if self.editing_vpn() => {
                let Some(name) = self.inputs(cx).first().cloned() else {
                    return false;
                };
                name
            }
            i18n_key::CONNECTIONS_PASSWORD_OR_PRIVATE_KEY_PASSPHRASE => {
                self.credentials.input.clone()
            }
            #[cfg(feature = "rdp-enterprise")]
            i18n_key::RDP_GATEWAY_PASSWORD => self.rdp_view.gateway_password.clone(),
            i18n_key::CONNECTIONS_CSTP_PASSWORD | i18n_key::CONNECTIONS_PROXY_PASSWORD => {
                if self.library.selected.is_some() && !self.editing_vpn() {
                    self.open_vpn_editor(true, window, cx);
                }
                self.vpn_password.clone()
            }
            _ => {
                let Some((_, input)) = self.fields.0.iter().find(|(label, _)| *label == field)
                else {
                    return false;
                };
                input.clone()
            }
        };
        // A gateway check can validate different fields than a destination check.
        // Do not discard rejected edits in the rest of the draft.
        let mut clear = |field: &gpui::Entity<super::TextInput>| {
            if !field.read(cx).edit_rejected() {
                field.update(cx, |field, cx| field.clear_validation_error(cx));
            }
        };
        for (_, field) in &self.fields.0 {
            clear(field);
        }
        clear(&self.credentials.input);
        clear(&self.vpn_password);
        #[cfg(feature = "rdp-enterprise")]
        clear(&self.rdp_view.gateway_password);
        self.reveal_field_page(field, cx);
        if !input.read(cx).edit_rejected() {
            input.update(cx, |input, cx| input.set_validation_error(message, cx));
        }
        input.read(cx).focus_handle().focus(window, cx);
        cx.notify();
        true
    }
}
