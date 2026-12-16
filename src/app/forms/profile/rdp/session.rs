use super::*;
use rustterm::config::{RdpKeyboard, RdpShortcuts};

impl ProfileForm {
    pub(super) fn authentication_options(&self, cx: &mut Context<Self>) -> AnyElement {
        use rustterm::config::RdpAuthentication;
        let security = &self.rdp.settings.security;
        let body = column()
            .child(self.rdp_choices(
                "rdp-authentication",
                i18n_key::RDP_AUTHENTICATION,
                security.authentication,
                [
                    (RdpAuthentication::Ntlm, i18n_key::RDP_AUTH_NTLM),
                    #[cfg(feature = "rdp-enterprise")]
                    (RdpAuthentication::Kerberos, i18n_key::RDP_AUTH_KERBEROS),
                    #[cfg(feature = "rdp-enterprise")]
                    (RdpAuthentication::SmartCard, i18n_key::RDP_AUTH_CARD),
                    (RdpAuthentication::Tls, i18n_key::RDP_AUTH_TLS),
                ],
                |this, authentication, _, cx| {
                    let security = &mut this.rdp.settings.security;
                    if security.authentication != authentication {
                        if security.card_logon() {
                            this.rdp.settings.smart_card = false;
                        }
                        security.authentication = authentication;
                        if !security.uses_nla() || security.card_logon() {
                            security.restricted_admin = false;
                        }
                        security.card_certificate = None;
                        #[cfg(feature = "rdp-enterprise")]
                        if security.card_logon() {
                            this.refresh_cards(cx);
                        } else {
                            this.rdp_view.cards.clear();
                            this.rdp_view.card_scan = None;
                        }
                        this.credentials.reset(cx);
                    }
                },
                cx,
            ))
            .when(!security.uses_nla(), |d| {
                d.child(hint(i18n_key::RDP_INTERACTIVE_HELP))
            });
        #[cfg(feature = "rdp-enterprise")]
        let body = body
            .when(security.kerberos(), |d| {
                d.child(self.fields.selected_rows(&[i18n_key::RDP_KDC]))
                    .child(hint(i18n_key::RDP_KDC_HELP))
            })
            .when(security.card_logon(), |d| d.child(self.card_picker(cx)))
            .when(security.uses_nla() && !security.card_logon(), |d| {
                d.child(
                    ui::toggle_row(
                        "rdp-restricted-admin",
                        tr(i18n_key::RDP_RESTRICTED_ADMIN),
                        Some(tr(i18n_key::RDP_RESTRICTED_ADMIN_HELP)),
                        security.restricted_admin,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.native_pending || this.prompts.is_blocked() {
                            return;
                        }
                        let security = &mut this.rdp.settings.security;
                        security.restricted_admin = !security.restricted_admin;
                        this.credentials.reset(cx);
                        cx.notify();
                    })),
                )
            });
        body.into_any_element()
    }

    #[cfg(feature = "rdp-enterprise")]
    pub(super) fn refresh_cards(&mut self, cx: &mut Context<Self>) {
        if self.rdp_view.card_scan.is_some() || self.native_pending || self.prompts.is_blocked() {
            return;
        }
        let worker = cx
            .background_executor()
            .spawn(async { rustterm::rdp::smart_card_certificates() });
        self.rdp_view.card_scan = Some(cx.spawn(async move |this, cx| {
            let cards = worker.await;
            let _ = this.update(cx, |this, cx| {
                this.rdp_view.cards = cards;
                this.rdp_view.card_scan = None;
                cx.notify();
            });
        }));
        cx.notify();
    }
    #[cfg(feature = "rdp-enterprise")]
    fn card_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let cards = &self.rdp_view.cards;
        let selected = self
            .rdp
            .settings
            .security
            .card_certificate
            .as_deref()
            .filter(|_| self.rdp.settings.smart_card);
        let buttons =
            column()
                .gap_1()
                .children(cards.iter().enumerate().map(|(index, (id, name))| {
                    let active = selected == Some(id.as_str());
                    let id = id.clone();
                    ui::text_button_control(
                        ("rdp-card", index),
                        name.clone(),
                        ButtonStyle::Neutral,
                        true,
                    )
                    .tooltip(ui::hint(format!("{name} · {id}")))
                    .debug_selector(move || format!("rdp-card-{index}"))
                    .max_w_full()
                    .truncate()
                    .when(active, |v| {
                        v.border_color(rgb(ui::colors().accent))
                            .text_color(rgb(ui::colors().accent))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.native_pending || this.prompts.is_blocked() {
                            return;
                        }
                        this.rdp.settings.security.card_certificate = Some(id.clone());
                        this.rdp.settings.smart_card = true;
                        this.credentials.reset(cx);
                        cx.notify();
                    }))
                }));
        let body = column()
            .gap_1()
            .child(buttons)
            .child(
                ui::icon_button("rdp-card-refresh", Icon::Refresh, i18n_key::COMMON_REFRESH)
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_cards(cx))),
            )
            .when(self.rdp_view.card_scan.is_some(), |b| {
                b.child(hint(i18n_key::COMMON_LOADING))
            })
            .when(
                self.rdp_view.card_scan.is_none()
                    && (cards.is_empty()
                        || selected.is_some_and(|s| !cards.iter().any(|(id, _)| s == id))),
                |b| b.child(hint(i18n_key::RDP_CARD_MISSING)),
            );
        row(i18n_key::RDP_CARD_CERTIFICATE, body).into_any_element()
    }

    pub(super) fn rdp_session(&self, cx: &mut Context<Self>) -> AnyElement {
        let s = &self.rdp.settings.session;
        let mut layouts = vec![
            (RdpKeyboard::Server, i18n_key::RDP_ACCOUNT_LAYOUT),
            (RdpKeyboard::Local, i18n_key::RDP_LOCAL_LAYOUT),
        ];
        if let RdpKeyboard::Layout(_) = s.keyboard {
            layouts.push((s.keyboard, i18n_key::RDP_CUSTOM));
        }
        column()
            .gap(px(8.))
            .child(self.rdp_choices(
                "rdp-shortcuts",
                i18n_key::RDP_SYSTEM_KEYS,
                s.shortcuts,
                [
                    (RdpShortcuts::Local, i18n_key::RDP_LOCAL_COMPUTER),
                    (RdpShortcuts::Remote, i18n_key::RDP_REMOTE_COMPUTER),
                    (RdpShortcuts::Fullscreen, i18n_key::RDP_FULLSCREEN_ONLY),
                ],
                |this, v, _, _| this.rdp.settings.session.shortcuts = v,
                cx,
            ))
            .child(self.rdp_choices(
                "rdp-keyboard-layout",
                i18n_key::RDP_KEYBOARD_LAYOUT,
                s.keyboard,
                layouts,
                |this, v, _, _| this.rdp.settings.session.keyboard = v,
                cx,
            ))
            .when(self.rdp.settings.remote_app.is_none(), |body| {
                body.child(self.rdp_toggle(
                    "rdp-start-fullscreen",
                    i18n_key::RDP_FULLSCREEN_ON_CONNECT,
                    s.fullscreen,
                    |c| c.session.fullscreen = !c.session.fullscreen,
                    cx,
                ))
            })
            .child(self.rdp_toggle(
                "rdp-admin",
                i18n_key::RDP_ADMIN_SESSION,
                s.admin,
                |c| c.session.admin = !c.session.admin,
                cx,
            ))
            .child(
                ui::toggle_row(
                    "rdp-public",
                    tr(i18n_key::RDP_PUBLIC_MODE),
                    Some(tr(i18n_key::RDP_PUBLIC_MODE_HELP)),
                    s.public_mode,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if this.native_pending || this.prompts.is_blocked() {
                        return;
                    }
                    let settings = &mut this.rdp.settings;
                    settings.session.public_mode = !settings.session.public_mode;
                    if settings.session.public_mode {
                        settings.persistent_bitmap_cache = false;
                        #[cfg(feature = "rdp-enterprise")]
                        this.clear_gateway_password(cx);
                    }
                    this.credentials.reset(cx);
                    cx.notify();
                })),
            )
            .when(self.rdp.settings.remote_app.is_none(), |body| {
                body.child(self.rdp_disclosure(&navigation::STARTUP, cx))
            })
            .into_any_element()
    }

    pub(super) fn desktop_effects(&self, cx: &mut Context<Self>) -> AnyElement {
        let s = &self.rdp.settings.session;
        column()
            .child(self.rdp_toggle(
                "rdp-wallpaper",
                i18n_key::RDP_WALLPAPER,
                s.wallpaper,
                |c| c.session.wallpaper = !c.session.wallpaper,
                cx,
            ))
            .child(self.rdp_toggle(
                "rdp-full-window-drag",
                i18n_key::RDP_FULL_WINDOW_DRAG,
                s.show_window_contents,
                |c| c.session.show_window_contents = !c.session.show_window_contents,
                cx,
            ))
            .child(self.rdp_toggle(
                "rdp-menu-animations",
                i18n_key::RDP_MENU_ANIMATIONS,
                s.menu_animations,
                |c| c.session.menu_animations = !c.session.menu_animations,
                cx,
            ))
            .child(self.rdp_toggle(
                "rdp-window-themes",
                i18n_key::RDP_WINDOW_THEMES,
                s.themes,
                |c| c.session.themes = !c.session.themes,
                cx,
            ))
            .child(self.rdp_toggle(
                "rdp-font-smoothing",
                i18n_key::RDP_FONT_SMOOTHING,
                s.font_smoothing,
                |c| c.session.font_smoothing = !c.session.font_smoothing,
                cx,
            ))
            .child(self.rdp_toggle(
                "rdp-cursor-shadow",
                i18n_key::RDP_CURSOR_SHADOW,
                s.cursor_shadow,
                |c| c.session.cursor_shadow = !c.session.cursor_shadow,
                cx,
            ))
            .child(self.rdp_toggle(
                "rdp-cursor-blink",
                i18n_key::RDP_CURSOR_BLINK,
                s.cursor_settings,
                |c| c.session.cursor_settings = !c.session.cursor_settings,
                cx,
            ))
            .into_any_element()
    }
}

#[cfg(all(test, target_os = "linux"))]
#[gpui::test]
#[cfg(feature = "rdp-enterprise")]
fn selecting_a_sign_in_certificate_confirms_redirection_without_saving_the_pin(
    app: &mut gpui::TestAppContext,
) {
    use crate::app::forms::{CredentialChange, ProfileKind};
    let mut config = RdpConfig {
        host: "desktop.example.org".into(),
        username: "user@example.org".into(),
        ..Default::default()
    };
    config.security.kdc = Some("tcp://dc.example.org".into());
    config.security.authentication = rustterm::config::RdpAuthentication::SmartCard;
    config.security.card_certificate = Some("ad".repeat(32));
    let profile = Profile::rdp("Desktop", config);
    let (form, cx) = app.add_window_view(|_, cx| {
        ProfileForm::new(
            Some(profile.clone()),
            ProfileKind::Rdp,
            vec![],
            vec![],
            None,
            Default::default(),
            cx,
        )
    });
    cx.update(|window, cx| {
        window.activate_window();
        form.update(cx, |form, cx| {
            assert!(
                form.rdp_config(std::slice::from_ref(&profile), cx).is_err(),
                "a synced certificate must be explicitly selected on this device"
            );
            form.rdp_view.cards = vec![("ab".repeat(32), "Reader A".into())];
            cx.notify();
        });
    });
    cx.run_until_parked();
    let card = cx.debug_bounds("rdp-card-0").unwrap().center();
    cx.simulate_click(card, Default::default());
    cx.update(|_, cx| {
        form.update(cx, |form, cx| {
            let saved = form.rdp_config(&[profile], cx).unwrap();
            assert!(saved.smart_card && saved.credential.is_none());
            assert_eq!(saved.security.card_certificate, Some("ab".repeat(32)));
            assert!(matches!(
                form.credential_change(cx).unwrap(),
                CredentialChange::Keep
            ));
        })
    });
}
