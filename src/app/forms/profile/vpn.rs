use super::super::{column, field_error, row};
use super::{ProfileForm, TextInput};
use crate::app::{forms::ProbeScope, ui};
use gpui::{AnyElement, App, Context, Entity, EventEmitter, div, prelude::*};

impl EventEmitter<ProbeScope> for ProfileForm {}
use rustterm::{
    config::{CstpGateway, Profile, ProxyGateway, ProxyProtocol, Secret, VpnGateway},
    i18n::messages as key,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VpnKind {
    AnyConnect,
    WireGuard,
    Proxy(ProxyProtocol),
}

impl From<&VpnGateway> for VpnKind {
    fn from(gateway: &VpnGateway) -> Self {
        match gateway {
            VpnGateway::AnyConnect(_) => Self::AnyConnect,
            VpnGateway::WireGuard(_) => Self::WireGuard,
            VpnGateway::Proxy(proxy) => Self::Proxy(proxy.protocol),
        }
    }
}

const GATEWAY_FIELDS: [&str; 2] = [
    key::CONNECTIONS_CSTP_GATEWAY_URL,
    key::CONNECTIONS_CSTP_USERNAME,
];
pub(super) const PROXY_FIELDS: [&str; 2] = [
    key::CONNECTIONS_PROXY_ENDPOINT,
    key::CONNECTIONS_PROXY_USERNAME,
];

pub(super) fn gateway_values(gateway: &VpnGateway) -> Option<[&str; 2]> {
    match gateway {
        VpnGateway::AnyConnect(vpn) => Some([&vpn.url, &vpn.username]),
        VpnGateway::Proxy(proxy) => Some([&proxy.endpoint, &proxy.username]),
        VpnGateway::WireGuard(_) => None,
    }
}

pub(super) fn initial_fields(
    gateway: Option<&VpnGateway>,
    fields: &mut Vec<(&'static str, String)>,
) {
    let values = gateway.and_then(gateway_values).unwrap_or_default();
    let (vpn, proxy) = if matches!(gateway, Some(VpnGateway::Proxy(_))) {
        ([""; 2], values)
    } else {
        (values, [""; 2])
    };
    fields.extend(GATEWAY_FIELDS.into_iter().zip(vpn.map(str::to_owned)));
    fields.extend(PROXY_FIELDS.into_iter().zip(proxy.map(str::to_owned)));
}

impl ProfileForm {
    pub(super) fn is_proxy(&self) -> bool {
        matches!(self.vpn_kind, Some(VpnKind::Proxy(_)))
    }

    pub(super) fn gateway_fields(&self) -> [&'static str; 2] {
        if self.is_proxy() {
            PROXY_FIELDS
        } else {
            GATEWAY_FIELDS
        }
    }

    fn password_field(&self) -> &'static str {
        if self.is_proxy() {
            key::CONNECTIONS_PROXY_PASSWORD
        } else {
            key::CONNECTIONS_CSTP_PASSWORD
        }
    }

    pub(super) fn clear_vpn_password(&mut self, cx: &mut Context<Self>) {
        self.vpn_password.update(cx, |input, cx| input.clear(cx));
        self.vpn_password_cleared = false;
    }

    pub(super) fn gateway_password_visible(&self, cx: &App) -> bool {
        match self.vpn_kind {
            Some(VpnKind::AnyConnect) => true,
            Some(VpnKind::Proxy(_)) => !self
                .fields
                .field(key::CONNECTIONS_PROXY_USERNAME)
                .read(cx)
                .value()
                .trim()
                .is_empty(),
            _ => false,
        }
    }

    pub(super) fn is_vpn_field(field: &str) -> bool {
        GATEWAY_FIELDS.contains(&field)
            || PROXY_FIELDS.contains(&field)
            || matches!(
                field,
                key::CONNECTIONS_CSTP_PASSWORD
                    | key::CONNECTIONS_PROXY_PASSWORD
                    | key::CONNECTIONS_WG_PROFILE
            )
    }

    pub(super) fn advanced_field_inputs(
        &self,
        fields: &[&str],
        cx: &App,
    ) -> Vec<Entity<TextInput>> {
        let mut inputs = Vec::new();
        if matches!(self.vpn_kind, Some(VpnKind::AnyConnect | VpnKind::Proxy(_)))
            && (self.library.selected.is_none() || self.editing_vpn())
        {
            inputs.extend(self.fields.selected_inputs(&self.gateway_fields()));
            if self.gateway_password_visible(cx) {
                inputs.push(self.vpn_password.clone());
            }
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
        let get = |field| self.fields.get(field, cx).trim().to_owned();
        let mut gateway = match self.vpn_kind {
            None => return Ok(None),
            Some(VpnKind::AnyConnect) => VpnGateway::AnyConnect(CstpGateway {
                url: get(key::CONNECTIONS_CSTP_GATEWAY_URL),
                username: get(key::CONNECTIONS_CSTP_USERNAME),
                credential: None,
            }),
            Some(VpnKind::Proxy(protocol)) => VpnGateway::Proxy(ProxyGateway {
                protocol,
                endpoint: get(key::CONNECTIONS_PROXY_ENDPOINT),
                username: get(key::CONNECTIONS_PROXY_USERNAME),
                credential: None,
            }),
            Some(VpnKind::WireGuard) => {
                let gateway = self
                    .wireguard
                    .gateway(saved)
                    .map_err(|message| field_error(key::CONNECTIONS_WG_PROFILE, message))?;
                return Ok(Some(VpnGateway::WireGuard(gateway)));
            }
        };
        if gateway.requires_credential()
            && let Some(saved) = saved.filter(|g| g.same_identity(&gateway))
        {
            gateway.set_credential(saved.credential());
        }
        Ok(Some(gateway))
    }

    /// A proxy probe also opens the first target socket.
    pub fn test_affected_by_edit(&self, input: Option<&Entity<TextInput>>) -> bool {
        let Some(test) = &self.test else {
            return false;
        };
        if test.scope == ProbeScope::Destination {
            return input.is_none_or(|field| field != self.fields.field(key::COMMON_NAME));
        }
        let Some(input) = input else {
            return self.vpn_kind.is_none() || self.is_proxy();
        };
        input == &self.vpn_password
            || self.fields.0.iter().any(|(key, field)| {
                field == input
                    && (self.gateway_fields().contains(key)
                        || self.is_proxy() && super::proxy::TARGET_FIELDS.contains(key))
            })
    }

    pub(in crate::app) fn rejected_gateway_input(&self, cx: &App) -> Option<Entity<TextInput>> {
        super::super::rejected_input(self.advanced_field_inputs(&[], cx), cx)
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
        if !gateway.requires_credential() {
            return Ok(None);
        }
        let value = self.vpn_password.read(cx).value();
        if !value.is_empty() {
            if let VpnGateway::Proxy(proxy) = gateway {
                proxy.validate_password(value)?;
            }
            return Ok(Some(Secret::new(value.to_owned())));
        }
        if self.vpn_password_cleared || gateway.credential().is_none() {
            return Err(field_error(
                self.password_field(),
                if self.vpn_password_cleared {
                    key::CONNECTIONS_THE_PASSWORD_WAS_CLEARED_WHEN_RUSTTERM_LOCKED_RE_ENTER_IT
                } else if self.is_proxy() {
                    key::CONNECTIONS_PROXY_ENTER_PASSWORD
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
        } else if self.is_proxy() {
            key::CONNECTIONS_PROXY_TEST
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
            self.password_field()
        };
        self.vpn_password
            .update(cx, |input, cx| input.set_placeholder(placeholder, cx));
        let [endpoint, username] = self.gateway_fields();
        let show_password = self.gateway_password_visible(cx);
        column()
            .child(row(
                endpoint,
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(self.fields.field(endpoint).clone()),
                    )
                    .child(action),
            ))
            .child(row(username, self.fields.field(username).clone()))
            .when(show_password, |body| {
                body.child(row(self.password_field(), self.vpn_password.clone()))
            })
            .when(self.is_proxy(), |body| {
                body.child(self.proxy_help(show_password))
            })
            .into_any_element()
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn gateway_test_accepts_an_unfinished_destination_and_unsaved_vpn_credentials() {
    use super::super::ProfileKind;
    gpui_platform::headless().run(|cx| {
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
