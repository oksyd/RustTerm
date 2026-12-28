use super::super::{column, field_error, hint, row};
use super::{ConnectionKind, ProfileForm, ui, vpn::VpnKind};
use gpui::{App, Context, Div, div, prelude::*, rgb};
use rustterm::{
    config::{ElasticsearchConfig, ProxyProtocol, PveConfig, known_hosts, ssh},
    i18n::{Message, messages as key, tr},
};

pub(super) const PROTOCOLS: [ProxyProtocol; 3] = [
    ProxyProtocol::Socks5,
    ProxyProtocol::Http,
    ProxyProtocol::Https,
];

pub(super) const TARGET_FIELDS: [&str; 5] = [
    key::WORKSPACE_HOST,
    key::WORKSPACE_PORT,
    key::PVE_ENDPOINT,
    key::ES_ENDPOINT,
    key::CONNECTIONS_JUMP_HOSTS_COMMA_SEPARATED,
];

impl ProfileForm {
    pub(super) fn proxy_help(&self, authenticated: bool) -> Div {
        let cleartext = matches!(
            self.vpn_kind,
            Some(VpnKind::Proxy(ProxyProtocol::Socks5 | ProxyProtocol::Http))
        );
        column()
            .when(authenticated && cleartext, |body| {
                body.child(
                    hint(key::CONNECTIONS_PROXY_CLEARTEXT).text_color(rgb(ui::colors().warning)),
                )
            })
            .child(hint(key::CONNECTIONS_PROXY_TEST_HELP))
    }

    pub(super) fn proxy_protocol_picker(&self, cx: &mut Context<Self>) -> Div {
        let options = PROTOCOLS.map(|protocol| {
            let kind = Some(VpnKind::Proxy(protocol));
            let label = protocol.name();
            ui::choice_button(label, label, self.vpn_kind == kind, true)
                .debug_selector(move || format!("proxy-{label}"))
                .tab_index(0)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.vpn_kind != kind && !this.prompts.is_blocked() {
                        this.vpn_kind = kind;
                        this.clear_vpn_password(cx);
                        this.test = None;
                        cx.notify();
                    }
                }))
        });
        row(
            key::CONNECTIONS_PROXY_PROTOCOL,
            div().flex().flex_wrap().gap_2().children(options),
        )
    }

    /// Probe the same first TCP hop as a real connection, before target authentication.
    pub fn proxy_test_target(&self, cx: &App) -> anyhow::Result<(String, u16)> {
        let target = self.proxy_target_fields(cx);
        if self.editing_vpn() && target.is_err() {
            // Destination fields cannot receive focus in the shared gateway editor.
            anyhow::bail!(tr(key::CONNECTIONS_PROXY_TEST_TARGET));
        }
        target
    }

    fn proxy_target_fields(&self, cx: &App) -> anyhow::Result<(String, u16)> {
        let get = |key| {
            let field = self.fields.field(key).read(cx);
            if let Some(reason) = field.rejection() {
                return Err(field_error(key, reason));
            }
            Ok(field.value())
        };
        let url = match self.kind {
            ConnectionKind::Pve => PveConfig {
                endpoint: get(key::PVE_ENDPOINT)?.trim().to_owned(),
                ..Default::default()
            }
            .url()?,
            ConnectionKind::Elasticsearch => ElasticsearchConfig {
                endpoint: get(key::ES_ENDPOINT)?.trim().to_owned(),
                ..Default::default()
            }
            .url()?,
            ConnectionKind::Local | ConnectionKind::Sqlite => {
                anyhow::bail!(tr(
                    key::CONNECTIONS_THIS_CONNECTION_TYPE_DOES_NOT_SUPPORT_A_CONNECTION_TEST
                ));
            }
            _ => {
                if self.kind == ConnectionKind::Ssh
                    && let Some(hop) =
                        ssh::first_jump_endpoint(get(key::CONNECTIONS_JUMP_HOSTS_COMMA_SEPARATED)?)?
                {
                    return Ok(hop);
                }
                for field in self.address_fields(cx) {
                    get(field)?;
                }
                let (host, port) = self.host_and_port(cx)?;
                let host = known_hosts::normalize_host(&host).map_err(|error| {
                    field_error(key::WORKSPACE_HOST, Message::from_error(error))
                })?;
                return Ok((host, port));
            }
        };
        let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) else {
            anyhow::bail!(tr(key::CONNECTIONS_PROXY_TEST_TARGET));
        };
        Ok((known_hosts::normalize_host(host)?, port))
    }
}
