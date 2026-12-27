//! Route selection for direct connections, saved SSH tunnels, VPNs and proxies.
use super::super::{column, hint, row};
use super::picker::{Choice, Field};
use super::vpn::VpnKind;
use super::{ProfileForm, ProfileKind};
use crate::app::route_labels::{RouteLabels, host};
use gpui::{AnyElement, Context, prelude::*};
use rustterm::i18n::messages as i18n_key;
use rustterm::{
    config::{Connection, Profile},
    i18n::tr,
};

#[derive(Clone, Copy)]
enum Route<'a> {
    Direct,
    Vpn(VpnKind),
    Saved(&'a rustterm::config::VpnProfile),
    Ssh(&'a Profile),
}

impl Route<'_> {
    fn choice<'a>(
        self,
        labels: &RouteLabels<'_>,
        path: impl FnOnce(&Profile) -> &'a str,
    ) -> Choice {
        match self {
            Self::Direct => Choice::label(tr(i18n_key::REDIS_DIRECT_CONNECTION)),
            Self::Vpn(VpnKind::AnyConnect) => Choice::label(tr(i18n_key::CONNECTIONS_CSTP_VPN)),
            Self::Vpn(VpnKind::WireGuard) => Choice::label(tr(i18n_key::CONNECTIONS_WIREGUARD)),
            Self::Vpn(VpnKind::Proxy(protocol)) => Choice::label(protocol.name()),
            Self::Saved(vpn) => Choice {
                title: vpn.name.clone(),
                detail: Some(vpn.gateway.protocol_name().to_owned()),
                address: None,
                group: None,
            },
            Self::Ssh(profile) => match &profile.connection {
                Connection::Ssh(ssh) => {
                    let address = format!("{}@{}", ssh.username, host(&ssh.host, ssh.port));
                    let route = labels
                        .vpn(profile)
                        .map_or_else(String::new, |vpn| format!("{vpn} → SSH · "));
                    let group = path(profile);
                    Choice {
                        title: profile.name.clone(),
                        detail: Some(format!("{route}{group} · {address}")),
                        address: Some(address),
                        group: Some(group.to_owned()),
                    }
                }
                _ => Choice::label(&profile.name),
            },
        }
    }
}

impl ProfileForm {
    fn routes(&self) -> impl Iterator<Item = Route<'_>> {
        let ssh_profiles = if self.kind == ProfileKind::Ssh {
            &[][..]
        } else {
            self.ssh_profiles.as_slice()
        };
        std::iter::once(Route::Direct)
            .chain(self.library.entries.iter().map(Route::Saved))
            .chain([
                Route::Vpn(VpnKind::AnyConnect),
                Route::Vpn(VpnKind::WireGuard),
            ])
            .chain(super::proxy::PROTOCOLS.map(|protocol| Route::Vpn(VpnKind::Proxy(protocol))))
            .chain(ssh_profiles.iter().map(Route::Ssh))
            .filter(|_| self.kind.uses_network())
    }

    pub(super) fn selected_route_index(&self) -> Option<usize> {
        self.routes().position(|route| match route {
            Route::Direct => self.vpn_kind.is_none() && self.ssh_profile.is_none(),
            Route::Vpn(kind) => self.library.selected.is_none() && self.vpn_kind == Some(kind),
            Route::Saved(p) => self.library.selected == Some(p.id),
            Route::Ssh(p) => self.ssh_profile == Some(p.id),
        })
    }

    pub(super) fn select_route(&mut self, index: usize, cx: &mut Context<Self>) {
        let (vpn, named, ssh) = match self.routes().nth(index) {
            Some(Route::Direct) => (None, None, None),
            Some(Route::Vpn(kind)) => (Some(kind), None, None),
            Some(Route::Saved(p)) => (Some(VpnKind::from(&p.gateway)), Some(p.id), None),
            Some(Route::Ssh(p)) => (None, None, Some(p.id)),
            None => return,
        };
        if self.vpn_kind != vpn || self.library.selected != named {
            self.test = None;
            self.pve_certificate = None;
            self.wireguard = Default::default();
            self.clear_vpn_password(cx);
        }
        self.library.selected = named;
        self.vpn_kind = vpn;
        self.ssh_profile = ssh;
    }

    pub(super) fn route_choices(&self) -> Vec<Choice> {
        let labels = RouteLabels::from_profiles(&self.library.entries, &self.ssh_profiles);
        let paths: std::collections::HashMap<_, _> = self
            .groups
            .iter()
            .map(|(id, path)| (*id, path.as_str()))
            .collect();
        self.routes()
            .map(|route| {
                route.choice(&labels, |profile| {
                    profile
                        .group
                        .and_then(|id| paths.get(&id).copied())
                        .unwrap_or_else(|| tr(i18n_key::WORKSPACE_UNGROUPED))
                })
            })
            .collect()
    }

    pub(super) fn tunnel_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let label = self
            .selected_route_index()
            .and_then(|index| self.routes().nth(index))
            .map(|route| {
                route
                    .choice(
                        &RouteLabels::from_profiles(&self.library.entries, &self.ssh_profiles),
                        |profile| self.group_path(profile.group),
                    )
                    .caption()
            })
            .unwrap_or_else(|| tr(i18n_key::REDIS_UNAVAILABLE_SSH_PROFILE).to_owned());
        let picker = self.picker_button(Field::Route, label, cx);
        column()
            .child(row(i18n_key::CONNECTIONS_NETWORK_ROUTE, picker))
            .when(self.vpn_kind.is_some(), |body| {
                body.child(self.vpn_panel(cx))
            })
            .when(self.ssh_profile.is_some(), |body| {
                body.child(hint(i18n_key::CONNECTIONS_SSH_ROUTE_HELP))
            })
            .into_any_element()
    }
}

#[cfg(test)]
const NETWORK_KINDS: [ProfileKind; 9] = [
    ProfileKind::Ssh,
    ProfileKind::Rdp,
    ProfileKind::Pve,
    ProfileKind::Telnet,
    ProfileKind::Redis,
    ProfileKind::Elasticsearch,
    ProfileKind::Mysql,
    ProfileKind::Postgres,
    ProfileKind::ClickHouse,
];

#[cfg(test)]
#[gpui::test]
fn proxy_routes_are_available_for_each_network_profile(app: &mut gpui::TestAppContext) {
    for kind in NETWORK_KINDS {
        let form = app
            .new(|cx| ProfileForm::new(None, kind, vec![], vec![], None, Default::default(), cx));
        form.update(app, |form, cx| {
            for (key, field) in &form.fields.0 {
                match *key {
                    i18n_key::WORKSPACE_HOST => {
                        field.update(cx, |input, cx| input.set_value("target.example", cx))
                    }
                    i18n_key::PVE_ENDPOINT => field.update(cx, |input, cx| {
                        input.set_value("https://pve.example:8006", cx)
                    }),
                    i18n_key::WORKSPACE_USERNAME | i18n_key::PVE_USERNAME => {
                        field.update(cx, |input, cx| input.set_value("operator", cx))
                    }
                    _ => {}
                }
            }
            for protocol in ["SOCKS5", "HTTP CONNECT", "HTTPS CONNECT"] {
                let choices = form.route_choices();
                let index = choices
                    .iter()
                    .position(|choice| choice.title == protocol)
                    .unwrap_or_else(|| panic!("Missing {protocol} for {kind:?}"));
                form.select_route(index, cx);
                let inputs = form.advanced_field_inputs(&[], cx);
                inputs[0].update(cx, |input, cx| input.set_value("[::1]:8080", cx));
                let (gateway, password) = form.gateway_for_test(&[], cx).unwrap();
                assert_eq!(gateway.protocol_name(), protocol);
                let saved = form.profile(&[], cx).unwrap();
                assert_eq!(saved.connection.vpn_gateway(), Some(&gateway));
                assert!(gateway.credential().is_none());
                assert!(password.is_none());
                assert!(form.route_password_override(&[], cx).unwrap().is_none());
            }
        });
    }
}

#[cfg(test)]
#[gpui::test]
fn same_named_tunnels_show_their_distinct_saved_gateways(app: &mut gpui::TestAppContext) {
    let config = crate::app::workspace::test_support::routed_desktops();
    let form = app.new(|cx| {
        let mut form = ProfileForm::new(
            None,
            ProfileKind::Rdp,
            vec![],
            config.profiles.clone(),
            None,
            Default::default(),
            cx,
        );
        form.set_vpn_library(&config);
        form
    });
    form.read_with(app, |form, _| {
        let choices = form.route_choices();
        for site in ["West VPN", "East VPN"] {
            assert!(choices.iter().any(|choice| choice.title == "Bastion"
                && choice.caption().contains(&format!("{site} → SSH"))));
        }
    });
}

#[cfg(test)]
#[gpui::test]
fn wireguard_is_available_for_each_vpn_capable_profile_and_never_reuses_a_vpn_password(
    app: &mut gpui::TestAppContext,
) {
    for kind in NETWORK_KINDS {
        let form = app
            .new(|cx| ProfileForm::new(None, kind, vec![], vec![], None, Default::default(), cx));
        form.update(app, |form, cx| {
            let choices = form.route_choices();
            let wireguard = choices
                .iter()
                .position(|choice| choice.title == "WireGuard")
                .expect("WireGuard route in network settings");
            let anyconnect = choices
                .iter()
                .position(|choice| choice.title == tr(i18n_key::CONNECTIONS_CSTP_VPN))
                .unwrap();
            form.select_route(anyconnect, cx);
            form.fields
                .field(i18n_key::CONNECTIONS_CSTP_GATEWAY_URL)
                .update(cx, |input, cx| input.set_value("https://vpn.example", cx));
            form.fields
                .field(i18n_key::CONNECTIONS_CSTP_USERNAME)
                .update(cx, |input, cx| input.set_value("vpn-user", cx));
            form.vpn_password
                .update(cx, |input, cx| input.set_value("draft-vpn-password", cx));
            let (_, password) = form.gateway_for_test(&[], cx).unwrap();
            assert_eq!(password.unwrap().expose(), "draft-vpn-password");
            form.select_route(wireguard, cx);
            assert_eq!(form.selected_route_index(), Some(wireguard));
            assert!(form.vpn_password.read(cx).value().is_empty());
            assert!(form.gateway_for_test(&[], cx).is_err());
            assert!(form.route_password_override(&[], cx).is_err());
            form.select_route(0, cx);
            assert!(form.route_password_override(&[], cx).unwrap().is_none());
            use rustterm::config::{
                AppConfig, CredentialRef, Uuid, VpnGateway, VpnProfile, WireGuardGateway,
            };
            let gateway = VpnGateway::WireGuard(WireGuardGateway {
                endpoint: "gw.example.invalid:51820".into(),
                credential: Some(CredentialRef::new()),
            });
            form.set_vpn_library(&AppConfig {
                vpn_gateways: vec![VpnProfile {
                    id: Uuid::new_v4(),
                    name: "Lab".into(),
                    gateway: gateway.clone(),
                }],
                ..Default::default()
            });
            let index = form
                .route_choices()
                .iter()
                .position(|choice| choice.title == "Lab")
                .unwrap();
            form.select_route(index, cx);
            let (route, replacement) = form.gateway_for_test(&[], cx).unwrap();
            assert_eq!(route, gateway);
            assert!(replacement.is_none());
        });
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn editing_gateway_identity_requires_its_own_password_for_ssh_and_rdp() {
    use rustterm::config::{CredentialRef, CstpGateway, RdpConfig, SshConfig, VpnGateway};
    gpui_platform::headless().run(|cx| {
        let gateway = VpnGateway::AnyConnect(CstpGateway {
            url: "https://vpn.example".into(),
            username: "employee".into(),
            credential: Some(CredentialRef::new()),
        });
        let ssh = Profile::ssh(
            "Shell",
            SshConfig {
                host: "shell.example".into(),
                username: "target".into(),
                vpn: Some(gateway.clone()),
                ..Default::default()
            },
        );
        let rdp = Profile::rdp(
            "Desktop",
            RdpConfig {
                username: "target".into(),
                vpn: Some(gateway.clone()),
                ..Default::default()
            },
        );
        for (kind, profile) in [(ProfileKind::Ssh, ssh), (ProfileKind::Rdp, rdp)] {
            let profiles = vec![profile.clone()];
            let form = cx.new(|cx| {
                ProfileForm::new(
                    Some(profile),
                    kind,
                    vec![],
                    profiles.clone(),
                    None,
                    Default::default(),
                    cx,
                )
            });
            form.update(cx, |form, cx| {
                assert!(matches!(
                    form.selected_route_index()
                        .and_then(|i| form.routes().nth(i)),
                    Some(Route::Vpn(VpnKind::AnyConnect))
                ));
                assert!(form.vpn_password_override(&profiles, cx).unwrap().is_none());
                assert_eq!(
                    form.profile(&profiles, cx)
                        .unwrap()
                        .connection
                        .vpn_gateway(),
                    Some(&gateway)
                );
                form.fields
                    .field(i18n_key::CONNECTIONS_CSTP_USERNAME)
                    .update(cx, |input, cx| input.set_value("other-employee", cx));
                assert!(form.vpn_password_override(&profiles, cx).is_err());
                assert!(
                    form.profile(&profiles, cx)
                        .unwrap()
                        .connection
                        .vpn_gateway()
                        .unwrap()
                        .credential()
                        .is_none()
                );
                form.vpn_password
                    .update(cx, |input, cx| input.set_value("draft password", cx));
                assert_eq!(
                    form.vpn_password_override(&profiles, cx)
                        .unwrap()
                        .unwrap()
                        .expose(),
                    "draft password"
                );
                form.clear_sensitive(cx);
                assert!(form.vpn_password_override(&profiles, cx).is_err());
                form.select_route(0, cx);
                assert!(
                    form.profile(&profiles, cx)
                        .unwrap()
                        .connection
                        .vpn_gateway()
                        .is_none()
                );
                assert!(form.vpn_password_override(&profiles, cx).unwrap().is_none());
            });
        }
        cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
    });
}

#[cfg(test)]
#[gpui::test]
fn editing_destination_preserves_named_vpn_binding(app: &mut gpui::TestAppContext) {
    use rustterm::config::{CredentialRef, CstpGateway, SshConfig, Uuid, VpnGateway};
    let mut profile = Profile::ssh(
        "Shell",
        SshConfig {
            host: "ssh.example.invalid".into(),
            username: "operator".into(),
            auth: rustterm::config::AuthMethod::Password {
                credential: Some(CredentialRef::new()),
            },
            vpn: Some(VpnGateway::AnyConnect(CstpGateway {
                url: "https://vpn.example.invalid".into(),
                username: "employee".into(),
                credential: Some(CredentialRef::new()),
            })),
            ..Default::default()
        },
    );
    profile.vpn_profile = Some(Uuid::new_v4());
    let profiles = vec![profile.clone()];
    let form = app.new(|cx| {
        ProfileForm::new(
            Some(profile.clone()),
            ProfileKind::Ssh,
            vec![],
            profiles.clone(),
            None,
            Default::default(),
            cx,
        )
    });
    form.update(app, |form, cx| {
        let gateway = rustterm::config::VpnProfile {
            id: profile.vpn_profile.unwrap(),
            name: "Office".into(),
            gateway: profile.connection.vpn_gateway().unwrap().clone(),
        };
        let second = rustterm::config::VpnProfile {
            id: Uuid::new_v4(),
            name: "Office 2".into(),
            gateway: gateway.gateway.clone(),
        };
        let config = rustterm::config::AppConfig {
            profiles: profiles.clone(),
            vpn_gateways: vec![gateway, second],
            ..Default::default()
        };
        form.set_vpn_library(&config);
        assert_eq!(
            form.profile(&profiles, cx).unwrap().vpn_profile,
            profile.vpn_profile
        );
        let chosen = form.selected_route_index().unwrap();
        assert_eq!(form.route_choices()[chosen].title, "Office");
        assert!(form.secret_for_test(&profiles, cx).unwrap().0.is_some());
        form.select_route(chosen + 1, cx);
        assert!(
            form.secret_for_test(&profiles, cx).unwrap().0.is_none(),
            "switching to another named gateway must not carry the saved SSH password"
        );
        form.select_route(0, cx);
        let direct = form.profile(&profiles, cx).unwrap();
        assert!(direct.vpn_profile.is_none() && direct.connection.vpn_gateway().is_none());
    });
}
