use super::super::{column, field_error, row};
use super::{ProfileForm, TextInput};
use crate::app::{forms::ProbeScope, ui};
use gpui::{AnyElement, App, Context, Entity, EventEmitter, div, prelude::*};

impl EventEmitter<ProbeScope> for ProfileForm {}
use rustterm::{
    config::{CstpGateway, Profile, Secret, VpnGateway},
    i18n::messages as key,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VpnKind {
    AnyConnect,
    WireGuard,
}

impl From<&VpnGateway> for VpnKind {
    fn from(gateway: &VpnGateway) -> Self {
        match gateway {
            VpnGateway::AnyConnect(_) => Self::AnyConnect,
            VpnGateway::WireGuard(_) => Self::WireGuard,
        }
    }
}

pub(super) const GATEWAY_FIELDS: [&str; 2] = [
    key::CONNECTIONS_CSTP_GATEWAY_URL,
    key::CONNECTIONS_CSTP_USERNAME,
];

impl ProfileForm {
    pub(super) fn is_vpn_field(field: &str) -> bool {
        GATEWAY_FIELDS.contains(&field)
            || matches!(
                field,
                key::CONNECTIONS_CSTP_PASSWORD | key::CONNECTIONS_WG_PROFILE
            )
    }

    pub(super) fn advanced_field_inputs(&self, fields: &[&str]) -> Vec<Entity<TextInput>> {
        let mut inputs = Vec::new();
        if self.vpn_kind == Some(VpnKind::AnyConnect)
            && (self.library.selected.is_none() || self.editing_vpn())
        {
            inputs.extend(self.fields.selected_inputs(&GATEWAY_FIELDS));
            inputs.push(self.vpn_password.clone());
        }
        inputs.extend(self.fields.selected_inputs(fields));
        inputs
    }

    pub(super) fn vpn_config(
        &self,
        profiles: &[Profile],
        cx: &App,
    ) -> anyhow::Result<Option<VpnGateway>> {
        let saved = self.saved_vpn(profiles);
        if self.library.selected.is_some() && !self.editing_vpn() {
            return saved.cloned().map(Some).ok_or_else(|| {
                anyhow::anyhow!(rustterm::i18n::tr(key::CONNECTIONS_INVALID_VPN_REFERENCE))
            });
        }
        match self.vpn_kind {
            None => Ok(None),
            Some(VpnKind::AnyConnect) => {
                let mut gateway = VpnGateway::AnyConnect(CstpGateway {
                    url: self.fields.get(GATEWAY_FIELDS[0], cx).trim().to_owned(),
                    username: self.fields.get(GATEWAY_FIELDS[1], cx).trim().to_owned(),
                    credential: None,
                });
                let saved = saved.filter(|g| g.same_identity(&gateway));
                gateway.set_credential(saved.and_then(VpnGateway::credential));
                Ok(Some(gateway))
            }
            Some(VpnKind::WireGuard) => {
                let gateway = self
                    .wireguard
                    .gateway(saved)
                    .map_err(|message| field_error(key::CONNECTIONS_WG_PROFILE, message))?;
                Ok(Some(VpnGateway::WireGuard(gateway)))
            }
        }
    }

    /// A gateway result remains valid while editing only the destination.
    pub fn test_affected_by_edit(&self, input: Option<&Entity<TextInput>>) -> bool {
        self.test.as_ref().is_some_and(|test| match test.scope {
            ProbeScope::Destination => {
                input.is_none_or(|field| field != self.fields.field(key::COMMON_NAME))
            }
            ProbeScope::Gateway => {
                self.vpn_kind.is_none()
                    || input.is_some_and(|input| {
                        input == &self.vpn_password
                            || GATEWAY_FIELDS
                                .iter()
                                .any(|key| input == self.fields.field(key))
                    })
            }
        })
    }

    pub fn gateway_for_test(
        &self,
        profiles: &[Profile],
        cx: &App,
    ) -> anyhow::Result<(VpnGateway, Option<Secret>)> {
        let gateway = self.vpn_config(profiles, cx)?.ok_or_else(|| {
            field_error(
                key::CONNECTIONS_CSTP_GATEWAY_URL,
                key::CONNECTIONS_INVALID_VPN_GATEWAY,
            )
        })?;
        gateway.validate()?;
        let password = self.gateway_password(&gateway, cx)?;
        Ok((gateway, password))
    }

    pub fn vpn_password_override(
        &self,
        profiles: &[Profile],
        cx: &App,
    ) -> anyhow::Result<Option<Secret>> {
        if self.library.selected.is_some() && !self.editing_vpn() {
            return Ok(None);
        }
        let Some(gateway) = self.vpn_config(profiles, cx)? else {
            return Ok(None);
        };
        self.gateway_password(&gateway, cx)
    }

    fn gateway_password(&self, gateway: &VpnGateway, cx: &App) -> anyhow::Result<Option<Secret>> {
        if matches!(gateway, VpnGateway::WireGuard(_)) {
            return Ok(self.wireguard.secret());
        }
        let value = self.vpn_password.read(cx).value();
        if !value.is_empty() {
            return Ok(Some(Secret::new(value.to_owned())));
        }
        if self.vpn_password_cleared || gateway.credential().is_none() {
            return Err(field_error(
                key::CONNECTIONS_CSTP_PASSWORD,
                if self.vpn_password_cleared {
                    key::CONNECTIONS_THE_PASSWORD_WAS_CLEARED_WHEN_RUSTTERM_LOCKED_RE_ENTER_IT
                } else {
                    key::CONNECTIONS_ENTER_CSTP_PASSWORD
                },
            ));
        }
        Ok(None)
    }

    pub(super) fn test_vpn_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let running = self
            .test
            .as_ref()
            .filter(|t| t.is_running())
            .map(|t| t.scope);
        let label = if running == Some(ProbeScope::Gateway) {
            key::CONNECTIONS_CANCEL_TEST
        } else {
            key::CONNECTIONS_TEST_VPN_GATEWAY
        };
        ui::text_button_with_reason(
            "test-vpn-gateway",
            label,
            ui::ButtonStyle::Neutral,
            (running == Some(ProbeScope::Destination)).then_some(key::CONNECTIONS_WAIT_FOR_TEST),
        )
        .debug_selector(|| "test-vpn-gateway".into())
        .on_click(cx.listener(|_, _, _, cx| cx.emit(ProbeScope::Gateway)))
    }

    pub(super) fn vpn_fields(&self, cx: &mut Context<Self>) -> AnyElement {
        let action = self.test_vpn_button(cx);
        if self.vpn_kind == Some(VpnKind::WireGuard) {
            return self.wireguard_fields(action, cx);
        }
        let saved = self
            .vpn_config(self.original.as_slice(), cx)
            .is_ok_and(|vpn| vpn.is_some_and(|gateway| gateway.credential().is_some()));
        let placeholder = if saved {
            key::CONNECTIONS_CSTP_PASSWORD_SAVED
        } else {
            key::CONNECTIONS_CSTP_PASSWORD
        };
        self.vpn_password
            .update(cx, |input, cx| input.set_placeholder(placeholder, cx));
        column()
            .child(row(
                GATEWAY_FIELDS[0],
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(self.fields.field(GATEWAY_FIELDS[0]).clone()),
                    )
                    .child(action),
            ))
            .child(row(
                GATEWAY_FIELDS[1],
                self.fields.field(GATEWAY_FIELDS[1]).clone(),
            ))
            .child(row(
                key::CONNECTIONS_CSTP_PASSWORD,
                self.vpn_password.clone(),
            ))
            .into_any_element()
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn gateway_test_accepts_an_unfinished_destination_and_unsaved_vpn_credentials() {
    use super::super::ProfileKind;
    gpui::Application::headless().run(|cx| {
        for kind in [ProfileKind::Ssh, ProfileKind::Rdp, ProfileKind::Pve] {
            let form = cx.new(|cx| {
                ProfileForm::new(None, kind, vec![], vec![], None, Default::default(), cx)
            });
            form.update(cx, |form, cx| {
                form.vpn_kind = Some(VpnKind::AnyConnect);
                form.fields
                    .field(GATEWAY_FIELDS[0])
                    .update(cx, |input, cx| {
                        input.set_value("https://vpn.example.test/group", cx)
                    });
                form.fields
                    .field(GATEWAY_FIELDS[1])
                    .update(cx, |input, cx| input.set_value("vpn-user", cx));
                assert!(form.gateway_for_test(&[], cx).is_err());
                form.vpn_password
                    .update(cx, |input, cx| input.set_value("draft-vpn-password", cx));
                assert!(form.profile(&[], cx).is_err());
                let (gateway, password) = form.gateway_for_test(&[], cx).unwrap();
                let VpnGateway::AnyConnect(gateway) = gateway else {
                    panic!("expected AnyConnect")
                };
                assert_eq!(gateway.username, "vpn-user");
                assert!(gateway.credential.is_none());
                assert_eq!(password.unwrap().expose(), "draft-vpn-password");
            });
        }
        cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
    });
}
