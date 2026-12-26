use super::*;
use crate::app::text_input::TextInput;
use gpui::{Entity, FocusHandle, ScrollHandle};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::app::forms::profile) enum RdpPage {
    #[default]
    Connection,
    Display,
    Resources,
    Session,
    Advanced,
}

impl RdpPage {
    const ALL: [Self; 5] = [
        Self::Connection,
        Self::Display,
        Self::Resources,
        Self::Session,
        Self::Advanced,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Connection => i18n_key::RDP_CONNECTION,
            Self::Display => i18n_key::CONNECTIONS_DISPLAY_TAB,
            Self::Resources => i18n_key::RDP_LOCAL_RESOURCES,
            Self::Session => i18n_key::RDP_SESSION_TAB,
            Self::Advanced => i18n_key::CONNECTIONS_ADVANCED_TAB,
        }
    }
}

/// Keep field visibility, keyboard navigation and error recovery in sync.
pub(super) struct ExtraFields {
    id: &'static str,
    page: RdpPage,
    label: &'static str,
    fields: &'static [&'static str],
    hints: &'static [&'static str],
}

const LAUNCH: ExtraFields = ExtraFields {
    id: "rdp-launch-options",
    page: RdpPage::Connection,
    label: i18n_key::CONNECTIONS_LAUNCH_OPTIONS,
    fields: &[REMOTE_APP[1], REMOTE_APP[2]],
    hints: &[],
};
pub(super) const STARTUP: ExtraFields = ExtraFields {
    id: "rdp-startup-options",
    page: RdpPage::Session,
    label: i18n_key::RDP_STARTUP_OPTIONS,
    fields: PROGRAM,
    hints: &[],
};
#[cfg(feature = "rdp-enterprise")]
pub(super) const ROUTING: ExtraFields = ExtraFields {
    id: "rdp-routing-options",
    page: RdpPage::Advanced,
    label: i18n_key::RDP_ROUTING_OPTIONS,
    fields: &[
        i18n_key::RDP_BROKER_TARGETS,
        i18n_key::RDP_COLLECTION,
        i18n_key::RDP_PRECONNECTION_ID,
        i18n_key::RDP_PRECONNECTION_BLOB,
    ],
    hints: &[i18n_key::RDP_GATEWAY_HELP, i18n_key::RDP_PRECONNECTION_HELP],
};
pub(super) const LICENSING: ExtraFields = ExtraFields {
    id: "rdp-licensing-options",
    page: RdpPage::Advanced,
    label: i18n_key::RDP_LICENSE_OPTIONS,
    fields: &[i18n_key::RDP_LICENSE_CODE_PAGE],
    hints: &[i18n_key::RDP_LICENSE_CODE_PAGE_HELP],
};

const SECTIONS: &[ExtraFields] = &[
    LAUNCH,
    STARTUP,
    #[cfg(feature = "rdp-enterprise")]
    ROUTING,
    LICENSING,
];

pub(in crate::app::forms::profile) struct RdpFormView {
    pub page: RdpPage,
    #[cfg(feature = "rdp-enterprise")]
    pub gateway_password: Entity<TextInput>,
    #[cfg(feature = "rdp-enterprise")]
    pub gateway_password_cleared: bool,
    pub custom_dimensions: bool,
    pub(super) inactive_display: display::InactiveDisplay,
    pub displays: Vec<rustterm::rdp::monitors::Display>,
    #[cfg(feature = "rdp-enterprise")]
    pub(super) cards: Vec<(String, String)>,
    #[cfg(feature = "rdp-enterprise")]
    pub(super) card_scan: Option<gpui::Task<()>>,
    pub(super) devices: std::collections::BTreeMap<&'static str, resources::DeviceList>,
    pub custom_quality: bool,
    expanded: std::collections::BTreeSet<&'static str>,
    scroll: [ScrollHandle; RdpPage::ALL.len()],
    pub(super) tab_focus: [FocusHandle; RdpPage::ALL.len()],
}

impl RdpFormView {
    fn page_scroll(&self) -> ScrollHandle {
        self.scroll[self.page as usize].clone()
    }

    pub fn new(state: &RdpFormState, cx: &mut Context<ProfileForm>) -> Self {
        Self {
            page: RdpPage::Connection,
            #[cfg(feature = "rdp-enterprise")]
            gateway_password: cx.new(|cx| TextInput::new(i18n_key::RDP_GATEWAY_PASSWORD, true, cx)),
            #[cfg(feature = "rdp-enterprise")]
            gateway_password_cleared: false,
            displays: Vec::new(),
            #[cfg(feature = "rdp-enterprise")]
            cards: Vec::new(),
            #[cfg(feature = "rdp-enterprise")]
            card_scan: None,
            devices: Default::default(),
            custom_dimensions: !display::RESOLUTIONS
                .contains(&(state.settings.width, state.settings.height)),
            inactive_display: Default::default(),
            custom_quality: state.settings.quality() == RdpQuality::Custom,
            expanded: Default::default(),
            scroll: std::array::from_fn(|_| ScrollHandle::new()),
            tab_focus: std::array::from_fn(|_| cx.focus_handle()),
        }
    }
}

impl ProfileForm {
    pub fn scroll_handle(&self) -> Option<ScrollHandle> {
        if self.editing_vpn() {
            return self.vpn_editor_scroll();
        }
        Some(if self.kind == super::super::ProfileKind::Rdp {
            self.rdp_view.page_scroll()
        } else {
            self.page_scroll[usize::from(self.advanced)].clone()
        })
    }

    pub(in crate::app::forms::profile) fn rdp_inputs(&self, cx: &App) -> Vec<Entity<TextInput>> {
        self.rdp_page_inputs(self.rdp_view.page, false, cx)
    }

    pub(in crate::app::forms::profile) fn rejected_rdp_input(
        &mut self,
        cx: &App,
    ) -> Option<Entity<TextInput>> {
        for page in RdpPage::ALL {
            let inputs = self.rdp_page_inputs(page, true, cx);
            if let Some(input) = crate::app::forms::rejected_input(inputs, cx) {
                self.rdp_view.page = page;
                if let Some(section) = SECTIONS.iter().find(|section| {
                    section.page == page
                        && section
                            .fields
                            .iter()
                            .any(|key| self.fields.field(key) == &input)
                }) {
                    self.rdp_view.expanded.insert(section.id);
                }
                return Some(input);
            }
        }
        None
    }

    fn rdp_page_inputs(
        &self,
        page: RdpPage,
        include_collapsed: bool,
        cx: &App,
    ) -> Vec<Entity<TextInput>> {
        let append_options = |inputs: &mut Vec<_>| {
            for section in SECTIONS {
                if section.page == page
                    && (include_collapsed || self.rdp_view.expanded.contains(section.id))
                {
                    inputs.extend(self.fields.selected_inputs(section.fields));
                }
            }
        };
        match page {
            RdpPage::Connection => {
                let mut keys = self.address_fields(cx);
                keys.extend([i18n_key::WORKSPACE_USERNAME, i18n_key::RDP_DOMAIN_OPTIONAL]);
                let mut inputs = self.fields.selected_inputs(&keys);
                #[cfg(feature = "rdp-enterprise")]
                if self.rdp.settings.security.kerberos() {
                    inputs.push(self.fields.field(i18n_key::RDP_KDC).clone());
                }
                if self.credential_input_visible(cx) {
                    inputs.push(self.credentials.input.clone());
                }
                if self.rdp.settings.remote_app.is_some() {
                    inputs.push(self.fields.field(REMOTE_APP[0]).clone());
                    append_options(&mut inputs);
                }
                inputs.push(self.fields.field(i18n_key::COMMON_NAME).clone());
                inputs
            }
            RdpPage::Display
                if self.rdp_view.custom_dimensions
                    && matches!(
                        self.rdp.display_mode(),
                        DisplayMode::VirtualMonitors | DisplayMode::Fixed
                    ) =>
            {
                self.fields.selected_inputs(DIMENSIONS)
            }
            RdpPage::Resources => self.fields.selected_inputs(DEVICE_FIELDS),
            RdpPage::Session if self.rdp.settings.remote_app.is_none() => {
                let mut inputs = Vec::new();
                append_options(&mut inputs);
                inputs
            }
            RdpPage::Advanced => {
                let mut inputs = self.advanced_field_inputs(NETWORK, cx);
                #[cfg(feature = "rdp-enterprise")]
                {
                    inputs.push(self.fields.field(i18n_key::RDP_GATEWAY).clone());
                    if self.rdg_enabled(cx) {
                        if self.rdp.settings.security.gateway_only_kdc() {
                            inputs.push(self.fields.field(i18n_key::RDP_KDC).clone());
                        }
                        inputs.push(self.fields.field(i18n_key::RDP_GATEWAY_USER).clone());
                        if self.rdg_password_enabled(cx) {
                            inputs.push(self.rdp_view.gateway_password.clone());
                        }
                    }
                }
                append_options(&mut inputs);
                inputs
            }
            _ => Vec::new(),
        }
    }

    fn select_rdp_page(&mut self, page: RdpPage, window: &mut Window, cx: &mut Context<Self>) {
        if self.native_pending || self.prompts.is_blocked() {
            return;
        }
        if page == RdpPage::Display {
            self.rdp_view.displays = rustterm::rdp::monitors::attached();
        }
        #[cfg(feature = "rdp-enterprise")]
        if page == RdpPage::Connection && self.rdp.card_logon() {
            self.refresh_cards(cx);
        }
        if page == RdpPage::Resources {
            self.refresh_selected_devices(cx);
        }
        self.rdp_view.page = page;
        self.picker.close();
        self.rdp_view.tab_focus[page as usize].focus(window, cx);
        cx.notify();
    }

    pub(in crate::app::forms::profile) fn rdp_body(
        &self,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pages = RdpPage::ALL;
        let navigation =
            ui::preferences_navigation(compact).children(pages.into_iter().map(|page| {
                let glyph = match page {
                    RdpPage::Connection => Icon::Connections,
                    RdpPage::Display => Icon::Desktop,
                    RdpPage::Resources => Icon::Folder,
                    RdpPage::Session => Icon::Key,
                    RdpPage::Advanced => Icon::Settings,
                };
                ui::preferences_item(
                    ("rdp-section", page as usize),
                    tr(page.label()),
                    glyph,
                    self.rdp_view.page == page,
                    compact,
                )
                .track_focus(
                    &self.rdp_view.tab_focus[page as usize]
                        .clone()
                        .tab_stop(self.rdp_view.page == page),
                )
                .on_key_down(
                    cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
                        if event.keystroke.modifiers.modified()
                            || !this.rdp_view.tab_focus[page as usize].is_focused(window)
                        {
                            return;
                        }
                        let next = match event.keystroke.key.as_str() {
                            "left" | "up" => (page as usize + pages.len() - 1) % pages.len(),
                            "right" | "down" => (page as usize + 1) % pages.len(),
                            "home" => 0,
                            "end" => pages.len() - 1,
                            _ => return,
                        };
                        this.select_rdp_page(pages[next], window, cx);
                        window.prevent_default();
                        cx.stop_propagation();
                    }),
                )
                .on_click(
                    cx.listener(move |this, _, window, cx| this.select_rdp_page(page, window, cx)),
                )
            }));
        let body = match self.rdp_view.page {
            RdpPage::Connection => self.rdp_connection(cx),
            RdpPage::Display => self.rdp_display(cx),
            RdpPage::Resources => self.rdp_resources(cx),
            RdpPage::Session => self.rdp_session(cx),
            RdpPage::Advanced => self.rdp_advanced(cx),
        };
        ui::preferences_layout(
            navigation,
            ("rdp-profile-page", self.rdp_view.page as usize),
            tr(self.rdp_view.page.label()),
            body,
            self.rdp_view.page_scroll(),
            compact,
        )
        .into_any_element()
    }

    fn rdp_connection(&self, cx: &mut Context<Self>) -> AnyElement {
        column()
            .when(self.rdp.imported, |body| {
                body.child(hint(i18n_key::RDP_FILE_NOTICE))
            })
            .child(self.host_port(cx))
            .child(self.fields.selected_rows(&[i18n_key::WORKSPACE_USERNAME]))
            .child(self.authentication_options(cx))
            .when(self.rdp_requires_password(cx), |body| {
                body.child(self.credential_editor(cx))
            })
            .child(self.fields.selected_rows(&[i18n_key::RDP_DOMAIN_OPTIONAL]))
            .child(self.rdp_choices(
                "rdp-session-mode",
                i18n_key::RDP_REMOTE_APP_MODE,
                self.rdp.settings.remote_app.is_some(),
                [
                    (false, i18n_key::RDP_REMOTE_APP_DESKTOP),
                    (true, i18n_key::RDP_REMOTE_APP),
                ],
                |this, enabled, window, cx| {
                    if enabled != this.rdp.settings.remote_app.is_some() {
                        this.rdp.settings.remote_app = enabled.then(RdpRemoteApp::default);
                    }
                    this.fields
                        .field(if enabled {
                            REMOTE_APP[0]
                        } else {
                            i18n_key::WORKSPACE_USERNAME
                        })
                        .read(cx)
                        .focus_handle()
                        .focus(window, cx);
                },
                cx,
            ))
            .when(self.rdp.settings.remote_app.is_some(), |body| {
                body.child(self.fields.selected_rows(&REMOTE_APP[..1]))
                    .child(hint(i18n_key::RDP_REMOTE_APP_HINT))
                    .child(self.rdp_disclosure(&LAUNCH, cx))
            })
            .child(self.profile_details(cx))
            .into_any_element()
    }

    pub(super) fn rdp_disclosure(
        &self,
        section: &'static ExtraFields,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let configured = section
            .fields
            .iter()
            .any(|field| !self.fields.field(field).read(cx).value().is_empty());
        self.rdp_section(
            section.id,
            section.label,
            configured.then(|| tr(i18n_key::CONNECTIONS_CONFIGURED).into()),
            |_| {
                column()
                    .child(self.fields.selected_rows(section.fields))
                    .children(section.hints.iter().map(|key| hint(key)))
            },
            cx,
        )
    }

    pub(super) fn rdp_section(
        &self,
        id: &'static str,
        label: &'static str,
        summary: Option<gpui::SharedString>,
        content: impl FnOnce(&mut Context<Self>) -> gpui::Div,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let expanded = self.rdp_view.expanded.contains(id);
        let toggle = ui::disclosure(
            id,
            tr(label),
            expanded,
            if expanded { None } else { summary },
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            if this.native_pending || this.prompts.is_blocked() {
                return;
            }
            if !this.rdp_view.expanded.remove(id) {
                this.rdp_view.expanded.insert(id);
            }
            cx.notify();
        }));
        column()
            .child(toggle)
            .when(expanded, |body| body.child(content(cx)))
            .into_any_element()
    }

    pub(in crate::app::forms::profile) fn reveal_rdp_field(&mut self, field: &str) {
        if let Some(section) = SECTIONS.iter().find(|s| s.fields.contains(&field)) {
            self.rdp_view.page = section.page;
            self.rdp_view.expanded.insert(section.id);
        } else if DIMENSIONS.contains(&field) {
            self.rdp_view.page = RdpPage::Display;
            self.rdp_view.custom_dimensions = true;
        } else if DEVICE_FIELDS.contains(&field)
            || matches!(
                field,
                i18n_key::RDP_CAMERA | i18n_key::RDP_PRINTER | i18n_key::RDP_PORTABLE
            )
        {
            self.rdp_view.page = RdpPage::Resources;
        } else if field == i18n_key::RDP_PUBLIC_MODE {
            self.rdp_view.page = RdpPage::Session;
        } else if field == i18n_key::RDP_KDC && !self.rdp.settings.security.kerberos()
            || NETWORK.contains(&field)
            || Self::is_vpn_field(field)
            || matches!(
                field,
                i18n_key::RDP_GATEWAY | i18n_key::RDP_GATEWAY_USER | i18n_key::RDP_GATEWAY_PASSWORD
            )
        {
            self.rdp_view.page = RdpPage::Advanced;
        } else {
            self.rdp_view.page = RdpPage::Connection;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "rdp-enterprise")]
    #[gpui::test]
    fn gateway_inputs_follow_the_displayed_order(app: &mut gpui::TestAppContext) {
        let (form, cx) = app.add_window_view(|_, cx| {
            ProfileForm::new(
                None,
                crate::app::forms::ProfileKind::Rdp,
                vec![],
                vec![],
                None,
                Default::default(),
                cx,
            )
        });
        form.update_in(cx, |form, window, cx| {
            form.fields
                .field(i18n_key::RDP_GATEWAY)
                .update(cx, |field, cx| field.set_value("gateway.example", cx));
            form.rdp.settings.security.gateway_mode = RdpGatewayMode::Kerberos;
            form.select_rdp_page(RdpPage::Advanced, window, cx);
            let inputs = form.inputs(cx);
            let index = |key| {
                inputs
                    .iter()
                    .position(|f| f == form.fields.field(key))
                    .unwrap()
            };
            assert!(index(i18n_key::RDP_NETWORK_KEEPALIVE_SECONDS) < index(i18n_key::RDP_GATEWAY));
            assert!(index(i18n_key::RDP_GATEWAY) < index(i18n_key::RDP_KDC));
            assert!(index(i18n_key::RDP_KDC) < index(i18n_key::RDP_GATEWAY_USER));
        });
    }

    #[gpui::test]
    fn rejected_rdp_edit_reopens_the_collapsed_section(app: &mut gpui::TestAppContext) {
        let (form, cx) = app.add_window_view(|_, cx| {
            ProfileForm::new(
                None,
                crate::app::forms::ProfileKind::Rdp,
                vec![],
                vec![],
                None,
                Default::default(),
                cx,
            )
        });
        form.update_in(cx, |form, _, cx| {
            let license = form.fields.field(i18n_key::RDP_LICENSE_CODE_PAGE).clone();
            license.update(cx, |field, cx| {
                field.show_rejection(i18n_key::REDIS_TEXT_IS_LIMITED_TO_64_KIB, cx)
            });
            assert!(!form.inputs(cx).contains(&license));
            assert_eq!(form.reveal_rejected_edit(cx), Some(license.clone()));
            assert!(form.inputs(cx).contains(&license));
        });
    }

    #[gpui::test]
    fn optional_desktop_fields_stay_out_of_tab_order_until_needed(app: &mut gpui::TestAppContext) {
        let original = Profile::rdp(
            "Desktop",
            RdpConfig {
                host: "desktop.example".into(),
                username: "user".into(),
                ..Default::default()
            },
        );
        let (form, cx) = app.add_window_view(|_, cx| {
            ProfileForm::new(
                Some(original.clone()),
                crate::app::forms::ProfileKind::Rdp,
                vec![],
                vec![],
                None,
                Default::default(),
                cx,
            )
        });
        form.update_in(cx, |form, window, cx| {
            form.select_rdp_page(RdpPage::Session, window, cx);
            assert!(!form.inputs(cx).contains(form.fields.field(PROGRAM[0])));
            form.select_rdp_page(RdpPage::Advanced, window, cx);
            let license = form.fields.field(i18n_key::RDP_LICENSE_CODE_PAGE).clone();
            assert!(!form.inputs(cx).contains(&license));
            assert!(
                form.inputs(cx)
                    .contains(form.fields.field(i18n_key::RDP_NETWORK_KEEPALIVE_SECONDS))
            );
            #[cfg(feature = "rdp-enterprise")]
            assert!(
                !form
                    .inputs(cx)
                    .contains(form.fields.field(i18n_key::RDP_PRECONNECTION_ID))
            );
            assert!(!form.is_dirty(cx));
            license.update(cx, |f, cx| f.set_value("abc", cx));
            form.select_rdp_page(RdpPage::Connection, window, cx);
            let error = form
                .profile(std::slice::from_ref(&original), cx)
                .unwrap_err();
            assert!(form.reveal_validation_error(&error, window, cx));
            assert!(form.inputs(cx).contains(&license));
            assert!(license.read(cx).focus_handle().is_focused(window));
            license.update(cx, |f, cx| f.set_value("1252", cx));
            form.select_rdp_page(RdpPage::Session, window, cx);
            let profile = form.profile(&[original], cx).unwrap();
            let Connection::Rdp(config) = profile.connection else {
                panic!("expected desktop")
            };
            assert_eq!(config.license_code_page, Some(1252));
        });
    }

    #[gpui::test]
    fn returning_to_a_desktop_section_restores_its_own_scroll(app: &mut gpui::TestAppContext) {
        let (form, cx) = app.add_window_view(|_, cx| {
            ProfileForm::new(
                None,
                crate::app::forms::ProfileKind::Rdp,
                vec![],
                vec![],
                None,
                Default::default(),
                cx,
            )
        });
        form.update_in(cx, |form, window, cx| {
            let offset = |y| gpui::point(px(0.), px(y));
            form.scroll_handle().unwrap().set_offset(offset(-86.));
            form.select_rdp_page(RdpPage::Session, window, cx);
            assert_eq!(form.scroll_handle().unwrap().offset(), offset(0.));
            form.scroll_handle().unwrap().set_offset(offset(-42.));
            form.select_rdp_page(RdpPage::Connection, window, cx);
            assert_eq!(form.scroll_handle().unwrap().offset(), offset(-86.));
            form.select_rdp_page(RdpPage::Session, window, cx);
            assert_eq!(form.scroll_handle().unwrap().offset(), offset(-42.));
        });
    }
}
