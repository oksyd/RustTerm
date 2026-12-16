use super::Workspace;
use crate::app::{
    text_input::TextInput,
    ui,
    workspace::{CredentialState, Modal, auth_fields},
};
use gpui::{AnyElement, Context, Div, Entity, FontWeight, MouseButton, div, prelude::*, px, rgb};
use rustterm::{
    config::{Connection, Profile},
    i18n::{messages as key, tr},
};

#[derive(Clone, Copy)]
enum Owner {
    Destination,
    Tunnel,
}

impl Workspace {
    pub(super) fn credential_fields(
        &self,
        modal: &Modal,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Modal::Auth {
            profile,
            secret,
            secondary_secret,
            remember,
            tunnel,
            ..
        } = modal
        else {
            return div().into_any_element();
        };
        let secondary = secondary_secret.as_ref();
        let tunnel = tunnel.as_deref();
        let destination =
            self.credential_field(Owner::Destination, profile, secret, *remember, window, cx);
        let telnet = matches!(profile.connection, Connection::Telnet(_));
        let has_target_details = destination.is_some() || secondary.is_some() || telnet;
        div()
            .flex()
            .flex_col()
            .gap_3()
            .min_w_0()
            .children(destination)
            .when(telnet, |body| {
                body.child(field_hint(key::CONNECTIONS_TELNET_IS_UNENCRYPTED_ENTER_LOGIN_CREDENTIALS_IN_THE_TERMINAL_WHEN))
            })
            .when_some(secondary, |body, input| {
                if let Some(account)=profile.connection.rdp_gateway_account() {
                    let text=rustterm::trf!(key::RDP_GATEWAY_PASSWORD_FOR,user=&account.username);
                    return body.child(field_label(text,input.clone()));
                }
                body.child(field_label(
                    tr(key::WORKSPACE_SENTINEL_PASSWORD_THIS_CONNECTION_ONLY),
                    input.clone(),
                ))
            })
            .when_some(tunnel, |body, tunnel| {
                let name =
                    rustterm::trf!(key::WORKSPACE_AUTH_TUNNEL_NAME, name = &tunnel.profile.name);
                let identity = auth_fields::identity(&tunnel.profile.connection);
                body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .min_w_0()
                        .when(
                            has_target_details,
                            |group| {
                                group
                                    .pt_3()
                                    .border_t_1()
                                    .border_color(rgb(ui::colors().border))
                            },
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .whitespace_normal()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(name),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .whitespace_normal()
                                        .text_color(rgb(ui::colors().muted))
                                        .child(identity),
                                ),
                        )
                        .children(self.credential_field(
                            Owner::Tunnel,
                            &tunnel.profile,
                            &tunnel.secret,
                            tunnel.remember,
                            window,
                            cx,
                        )),
                )
            })
            .into_any_element()
    }

    fn credential_field(
        &self,
        owner: Owner,
        profile: &Profile,
        input: &Entity<TextInput>,
        remember: bool,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let field = auth_fields::credential(&profile.connection)?;
        let (edit_id, remember_id, scope) = match owner {
            Owner::Destination => ("edit-saved-target-secret", "remember-secret", "target"),
            Owner::Tunnel => (
                "edit-saved-tunnel-secret",
                "remember-tunnel-secret",
                "tunnel",
            ),
        };
        match self.ui_for(window).dialog.credential_state(input) {
            CredentialState::Loading => {
                return Some(
                    div()
                        .debug_selector(move || format!("reading-{scope}-secret"))
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().font_weight(FontWeight::MEDIUM).child(tr(field.label)))
                        .child(field_hint(key::WORKSPACE_AUTH_READING_CREDENTIALS))
                        .into_any_element(),
                );
            }
            CredentialState::Saved => {
                let input = input.clone();
                return Some(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .min_w_0()
                        .w_full()
                        .child(
                            div()
                                .debug_selector(move || format!("saved-{scope}-secret-label"))
                                .flex_1()
                                .min_w_0()
                                .whitespace_normal()
                                .text_color(rgb(ui::colors().muted))
                                .child(tr(key::WORKSPACE_AUTH_USING_SAVED_CREDENTIAL)),
                        )
                        .child(
                            ui::text_button(edit_id, field.change_label, ui::ButtonStyle::Neutral)
                                .debug_selector(|| edit_id.to_owned())
                                .flex_shrink_0()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.edit_saved_secret(&input, window, cx)
                                })),
                        )
                        .into_any_element(),
                );
            }
            CredentialState::Manual => {}
        }
        let can_save = self.can_save_connection_credential(profile);
        Some(
            div()
                .flex()
                .flex_col()
                .items_start()
                .gap_1()
                .w_full()
                .child(field_label(tr(field.label), input.clone()))
                .when_some(field.hint, |group, hint| group.child(field_hint(hint)))
                .when(!can_save, |group| {
                    group.child(field_hint(key::WORKSPACE_AUTH_SESSION_ONLY))
                })
                .when(can_save, |group| {
                    group.child(
                        remember_checkbox(remember_id, field.remember_label, remember).on_click(
                            cx.listener(move |this, _, window, cx| {
                                if let Some(Modal::Auth {
                                    remember, tunnel, ..
                                }) = &mut this.ui_for_mut(window).dialog.modal
                                {
                                    match owner {
                                        Owner::Destination => *remember = !*remember,
                                        Owner::Tunnel => {
                                            if let Some(tunnel) = tunnel {
                                                tunnel.remember = !tunnel.remember;
                                            }
                                        }
                                    }
                                    cx.notify();
                                }
                            }),
                        ),
                    )
                })
                .into_any_element(),
        )
    }
}

fn field_hint(key: &'static str) -> Div {
    div()
        .whitespace_normal()
        .text_size(px(ui::metrics::CAPTION))
        .text_color(rgb(ui::colors().muted))
        .child(tr(key))
}

fn field_label(label: impl IntoElement, input: Entity<TextInput>) -> Div {
    let target = input.clone();
    div()
        .debug_selector(|| "connection-auth-field".into())
        .flex()
        .flex_col()
        .gap_1()
        .w_full()
        .min_w_0()
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .child(label)
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    window.prevent_default();
                    target.read(cx).focus(window);
                }),
        )
        .child(input)
}

fn remember_checkbox(id: &'static str, label: &'static str, checked: bool) -> gpui::Stateful<Div> {
    let palette = ui::colors();
    div()
        .id(id)
        .debug_selector(|| id.to_owned())
        .tab_index(0)
        .flex()
        .items_center()
        .gap_2()
        .min_h(px(ui::metrics::CONTROL_COMPACT))
        .px_1()
        .rounded(px(ui::metrics::RADIUS))
        .cursor_pointer()
        .border_1()
        .border_color(gpui::rgba(0))
        .hover(|s| s.bg(rgb(ui::colors().hover)))
        .focus(|s| s.border_color(rgb(ui::colors().accent)))
        .child(
            div()
                .debug_selector(move || format!("{id}-box"))
                .size(px(15.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(3.))
                .border_1()
                .border_color(rgb(if checked {
                    palette.accent
                } else {
                    palette.muted
                }))
                .when(checked, |mark| {
                    mark.bg(rgb(palette.accent)).child(
                        ui::icon(ui::Icon::Check)
                            .size(px(12.))
                            .text_color(rgb(palette.on_accent)),
                    )
                }),
        )
        .child(
            div()
                .debug_selector(move || format!("{id}-label"))
                .flex_shrink_0()
                .whitespace_nowrap()
                .child(tr(label)),
        )
}
