//! Route selection for direct connections, saved SSH tunnels and AnyConnect VPNs.
use super::super::{column, hint, row};
use super::{ProfileForm, ProfileKind};
use crate::app::ui::{self, Icon};
use gpui::{AnyElement, Context, KeyDownEvent, KeyUpEvent, Window, div, prelude::*, px, rgb};
use rustterm::i18n::messages as i18n_key;
use rustterm::{
    config::{Connection, Profile},
    i18n::tr,
};

#[derive(Clone, Copy)]
enum Route<'a> {
    Direct,
    Vpn,
    Ssh(&'a Profile),
}

impl Route<'_> {
    fn label(self) -> String {
        match self {
            Self::Direct => tr(i18n_key::REDIS_DIRECT_CONNECTION).to_owned(),
            Self::Vpn => tr(i18n_key::CONNECTIONS_CSTP_VPN).to_owned(),
            Self::Ssh(profile) => match &profile.connection {
                Connection::Ssh(ssh) => format!(
                    "{} · {}@{}:{}",
                    profile.name, ssh.username, ssh.host, ssh.port
                ),
                _ => profile.name.clone(),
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
            .chain(self.kind.supports_vpn().then_some(Route::Vpn))
            .chain(ssh_profiles.iter().map(Route::Ssh))
    }

    fn selected_route_index(&self) -> Option<usize> {
        self.routes().position(|route| match route {
            Route::Direct => !self.vpn_enabled && self.ssh_profile.is_none(),
            Route::Vpn => self.vpn_enabled,
            Route::Ssh(p) => self.ssh_profile == Some(p.id),
        })
    }

    fn select_route(&mut self, index: usize, cx: &mut Context<Self>) {
        let (vpn, ssh) = match self.routes().nth(index) {
            Some(Route::Direct) => (false, None),
            Some(Route::Vpn) => (true, None),
            Some(Route::Ssh(p)) => (false, Some(p.id)),
            None => return,
        };
        self.vpn_enabled = vpn;
        self.ssh_profile = ssh;
        if !vpn {
            self.vpn_password.update(cx, |input, cx| input.clear(cx));
            self.vpn_password_cleared = false;
        }
        self.tunnel_open = false;
    }

    fn tunnel_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tunnel_focus.is_focused(window) {
            return;
        }
        let key = event.keystroke.key.as_str();
        if key == "tab" {
            if self.tunnel_open {
                self.tunnel_open = false;
                cx.notify();
            }
            return;
        }
        if event.keystroke.modifiers.modified() {
            return;
        }
        if event.is_held && matches!(key, "enter" | "space") {
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        if !self.tunnel_open {
            if !matches!(key, "enter" | "space" | "down" | "up") {
                return;
            }
            self.tunnel_open = true;
            self.group_open = false;
            self.tunnel_cursor = self.selected_route_index().unwrap_or_default();
        } else {
            let count = self.routes().count();
            match key {
                "up" => self.tunnel_cursor = (self.tunnel_cursor + count - 1) % count,
                "down" => self.tunnel_cursor = (self.tunnel_cursor + 1) % count,
                "home" => self.tunnel_cursor = 0,
                "end" => self.tunnel_cursor = count - 1,
                "enter" | "space" => {
                    self.select_route(self.tunnel_cursor, cx);
                }
                "escape" => self.tunnel_open = false,
                _ => return,
            }
        }
        if matches!(key, "enter" | "space") {
            self.suppress_tunnel_key_up = true;
        }
        self.tunnel_scroll.scroll_to_item(self.tunnel_cursor);
        cx.stop_propagation();
        window.prevent_default();
        cx.notify();
    }

    fn tunnel_key_up(&mut self, event: &KeyUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.suppress_tunnel_key_up && matches!(event.keystroke.key.as_str(), "enter" | "space")
        {
            self.suppress_tunnel_key_up = false;
            cx.stop_propagation();
            window.prevent_default();
        }
    }

    pub(super) fn tunnel_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.selected_route_index();
        let selected_label = selected
            .and_then(|index| self.routes().nth(index))
            .map(Route::label)
            .unwrap_or_else(|| tr(i18n_key::REDIS_UNAVAILABLE_SSH_PROFILE).to_owned());
        let mut picker = column().child(
            div()
                .id("ssh-tunnel")
                .tooltip(ui::hint(selected_label.clone()))
                .track_focus(&self.tunnel_focus)
                .tab_index(0)
                .flex()
                .items_center()
                .justify_between()
                .gap_1()
                .h(px(32.))
                .px_2()
                .bg(rgb(ui::colors().input))
                .border_1()
                .border_color(rgb(if self.tunnel_open {
                    ui::colors().accent
                } else {
                    ui::colors().border
                }))
                .rounded(px(2.))
                .cursor_pointer()
                .focus(|style| style.border_color(rgb(ui::colors().accent)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_ellipsis()
                        .child(selected_label),
                )
                .child(ui::icon(Icon::ChevronDown))
                .on_key_down(cx.listener(Self::tunnel_key))
                .capture_key_up(cx.listener(Self::tunnel_key_up))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.tunnel_open = !this.tunnel_open;
                    this.group_open = false;
                    this.tunnel_cursor = this.selected_route_index().unwrap_or_default();
                    this.tunnel_scroll.scroll_to_item(this.tunnel_cursor);
                    this.tunnel_focus.focus(window);
                    cx.notify();
                })),
        );
        if self.tunnel_open {
            picker = picker.child(
                div()
                    .id("ssh-tunnel-options")
                    .max_h(px(180.))
                    .overflow_y_scroll()
                    .map(ui::preserve_scroll_axes)
                    .track_scroll(&self.tunnel_scroll)
                    .border_1()
                    .border_color(rgb(ui::colors().border))
                    .bg(rgb(ui::colors().raised))
                    .children(self.routes().enumerate().map(|(index, route)| {
                        let name = route.label();
                        div()
                            .id(("redis-tunnel-option", index))
                            .px_2()
                            .py_1()
                            .cursor_pointer()
                            .bg(rgb(if self.tunnel_cursor == index {
                                ui::colors().selected
                            } else {
                                ui::colors().raised
                            }))
                            .text_color(rgb(if selected == Some(index) {
                                ui::colors().accent
                            } else {
                                ui::colors().text
                            }))
                            .hover(|style| style.bg(rgb(ui::colors().hover)))
                            .tab_index(0)
                            .tab_stop(false)
                            .border_1()
                            .border_color(rgb(ui::colors().border))
                            .focus(|style| style.border_color(rgb(ui::colors().accent)))
                            .tooltip(ui::hint(name.clone()))
                            .child(div().min_w_0().truncate().child(name))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.select_route(index, cx);
                                this.tunnel_focus.focus(window);
                                cx.notify();
                            }))
                    }))
                    .map(|content| ui::scrollable(content, Some(self.tunnel_scroll.clone()))),
            );
        }
        column()
            .child(row(
                if self.kind.supports_vpn() {
                    i18n_key::CONNECTIONS_NETWORK_ROUTE
                } else {
                    i18n_key::REDIS_SSH_TUNNEL
                },
                picker,
            ))
            .when(self.vpn_enabled, |body| body.child(self.vpn_fields(cx)))
            .when(self.ssh_profile.is_some(), |body| {
                body.child(hint(i18n_key::CONNECTIONS_SSH_ROUTE_HELP))
            })
            .when(
                !self.kind.supports_vpn() && self.ssh_profiles.is_empty(),
                |body| {
                    body.child(hint(
                        i18n_key::REDIS_ADD_AN_SSH_PROFILE_FIRST_TO_CONNECT_THROUGH_A_TUNNEL,
                    ))
                },
            )
            .into_any_element()
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn editing_gateway_identity_requires_its_own_password_for_ssh_and_rdp() {
    use rustterm::config::{CredentialRef, CstpGateway, RdpConfig, SshConfig};
    gpui::Application::headless().run(|cx| {
        let gateway = CstpGateway {
            url: "https://vpn.example".into(),
            username: "employee".into(),
            credential: Some(CredentialRef::new()),
        };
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
                    Some(Route::Vpn)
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
                        .credential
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
