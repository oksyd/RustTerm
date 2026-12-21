//! Route selection for direct connections, saved SSH tunnels and VPNs.
use super::super::{column, hint, row};
use super::picker::{Choice, Field};
use super::vpn::VpnKind;
use super::{ProfileForm, ProfileKind};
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
    Ssh(&'a Profile),
}

impl Route<'_> {
    fn choice<'a>(self, path: impl FnOnce(&Profile) -> &'a str) -> Choice {
        match self {
            Self::Direct => Choice::label(tr(i18n_key::REDIS_DIRECT_CONNECTION)),
            Self::Vpn(VpnKind::AnyConnect) => Choice::label(tr(i18n_key::CONNECTIONS_CSTP_VPN)),
            Self::Vpn(VpnKind::WireGuard) => Choice::label(tr(i18n_key::CONNECTIONS_WIREGUARD)),
            Self::Ssh(profile) => match &profile.connection {
                Connection::Ssh(ssh) => {
                    let route = ssh.vpn.as_ref().map_or_else(String::new, |vpn| {
                        format!("{} → SSH · ", vpn.protocol_name())
                    });
                    Choice {
                        title: profile.name.clone(),
                        detail: Some(format!(
                            "{route}{} · {}@{}:{}",
                            path(profile),
                            ssh.username,
                            ssh.host,
                            ssh.port
                        )),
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
        [
            Route::Direct,
            Route::Vpn(VpnKind::AnyConnect),
            Route::Vpn(VpnKind::WireGuard),
        ]
        .into_iter()
        .chain(ssh_profiles.iter().map(Route::Ssh))
        .filter(|_| self.kind.uses_network())
    }

    pub(super) fn selected_route_index(&self) -> Option<usize> {
        self.routes().position(|route| match route {
            Route::Direct => self.vpn_kind.is_none() && self.ssh_profile.is_none(),
            Route::Vpn(kind) => self.vpn_kind == Some(kind),
            Route::Ssh(p) => self.ssh_profile == Some(p.id),
        })
    }

    pub(super) fn select_route(&mut self, index: usize, cx: &mut Context<Self>) {
        let (vpn, ssh) = match self.routes().nth(index) {
            Some(Route::Direct) => (None, None),
            Some(Route::Vpn(kind)) => (Some(kind), None),
            Some(Route::Ssh(p)) => (None, Some(p.id)),
            None => return,
        };
        if self.vpn_kind != vpn {
            self.test = None;
            self.wireguard = Default::default();
            self.vpn_password.update(cx, |input, cx| input.clear(cx));
            self.vpn_password_cleared = false;
        }
        self.vpn_kind = vpn;
        self.ssh_profile = ssh;
    }

    pub(super) fn route_choices(&self) -> Vec<Choice> {
        let paths: std::collections::HashMap<_, _> = self
            .groups
            .iter()
            .map(|(id, path)| (*id, path.as_str()))
            .collect();
        self.routes()
            .map(|route| {
                route.choice(|profile| {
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
                    .choice(|profile| self.group_path(profile.group))
                    .caption()
            })
            .unwrap_or_else(|| tr(i18n_key::REDIS_UNAVAILABLE_SSH_PROFILE).to_owned());
        let picker = self.picker_button(Field::Route, label, cx);
        column()
            .child(row(i18n_key::CONNECTIONS_NETWORK_ROUTE, picker))
            .when(self.vpn_kind.is_some(), |body| {
                body.child(self.vpn_fields(cx))
            })
            .when(self.ssh_profile.is_some(), |body| {
                body.child(hint(i18n_key::CONNECTIONS_SSH_ROUTE_HELP))
            })
            .into_any_element()
    }
}

#[cfg(test)]
#[gpui::test]
fn wireguard_is_available_for_each_vpn_capable_profile_and_never_reuses_a_vpn_password(
    app: &mut gpui::TestAppContext,
) {
    for kind in [
        ProfileKind::Ssh,
        ProfileKind::Rdp,
        ProfileKind::Pve,
        ProfileKind::Telnet,
        ProfileKind::Redis,
        ProfileKind::Elasticsearch,
        ProfileKind::Mysql,
        ProfileKind::Postgres,
        ProfileKind::ClickHouse,
    ] {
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
        });
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn editing_gateway_identity_requires_its_own_password_for_ssh_and_rdp() {
    use rustterm::config::{CredentialRef, CstpGateway, RdpConfig, SshConfig, VpnGateway};
    gpui::Application::headless().run(|cx| {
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
