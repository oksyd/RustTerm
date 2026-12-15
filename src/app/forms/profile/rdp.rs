//! Remote desktop preferences retain credentials and certificate trust by identity.
#[cfg(feature = "rdp-enterprise")]
use rustterm::config::RdpGatewayMode;
use rustterm::i18n::messages as i18n_key;
mod display;
mod navigation;
mod resources;
mod session;
pub(super) use navigation::RdpFormView;

use super::super::{column, hint, parse_value, row};
use super::ProfileForm;
use crate::app::ui::{self, ButtonStyle, Icon};
use gpui::{AnyElement, App, Context, Window, div, prelude::*, px, rgb};
use rustterm::{
    config::{Connection, Profile, RdpConfig, RdpQuality, RdpRemoteApp, RdpSharedFolder, Uuid},
    i18n::tr,
};

const FIELDS: &[&str] = &[
    i18n_key::WORKSPACE_HOST,
    i18n_key::WORKSPACE_PORT,
    i18n_key::WORKSPACE_USERNAME,
    i18n_key::RDP_DOMAIN_OPTIONAL,
];
const REMOTE_APP: &[&str] = &[
    i18n_key::RDP_REMOTE_APP_PROGRAM,
    i18n_key::RDP_REMOTE_APP_ARGUMENTS,
    i18n_key::RDP_REMOTE_APP_DIRECTORY,
];
const DIMENSIONS: &[&str] = &[
    i18n_key::RDP_DESKTOP_WIDTH_PIXELS,
    i18n_key::RDP_DESKTOP_HEIGHT_PIXELS,
];
const PROGRAM: &[&str] = &[
    i18n_key::RDP_STARTUP_PROGRAM,
    i18n_key::RDP_STARTUP_DIRECTORY,
];
#[cfg(not(feature = "rdp-enterprise"))]
const DEVICE_FIELDS: &[&str] = &[];
#[cfg(feature = "rdp-enterprise")]
const DEVICE_FIELDS: &[&str] = &[
    i18n_key::RDP_USB_DEVICE,
    i18n_key::RDP_SERIAL_PORT,
    i18n_key::RDP_PARALLEL_PORT,
];
pub(super) const ADVANCED: &[&str] = &[
    i18n_key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS,
    i18n_key::RDP_NETWORK_KEEPALIVE_SECONDS,
    #[cfg(feature = "rdp-enterprise")]
    i18n_key::RDP_GATEWAY,
    #[cfg(feature = "rdp-enterprise")]
    i18n_key::RDP_BROKER_TARGETS,
    #[cfg(feature = "rdp-enterprise")]
    i18n_key::RDP_COLLECTION,
    #[cfg(feature = "rdp-enterprise")]
    i18n_key::RDP_PRECONNECTION_ID,
    #[cfg(feature = "rdp-enterprise")]
    i18n_key::RDP_PRECONNECTION_BLOB,
    i18n_key::RDP_LICENSE_CODE_PAGE,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DisplayMode {
    FollowWindow,
    Fixed,
    VirtualMonitors,
    LocalMonitors,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClipboardMode {
    Off,
    Text,
    Files,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct RdpFormState {
    settings: RdpConfig,
    pub(super) imported: bool,
    clear_certificate: bool,
}

impl RdpFormState {
    pub(super) fn uses_nla(&self) -> bool {
        self.settings.security.uses_nla()
    }
    #[cfg(feature = "rdp-enterprise")]
    pub(super) fn gateway_uses_kdc(&self) -> bool {
        self.settings.security.gateway_mode == RdpGatewayMode::Kerberos
    }
    pub(super) fn card_logon(&self) -> bool {
        self.settings.security.card_logon()
    }
    pub(super) fn public_mode(&self) -> bool {
        self.settings.session.public_mode
    }
    fn display_mode(&self) -> DisplayMode {
        if self.settings.remote_app.is_some() {
            DisplayMode::Fixed
        } else if self.settings.local_monitors.is_some() {
            DisplayMode::LocalMonitors
        } else if self.settings.monitor_count > 1 {
            DisplayMode::VirtualMonitors
        } else if self.settings.dynamic_resolution {
            DisplayMode::FollowWindow
        } else {
            DisplayMode::Fixed
        }
    }

    fn clipboard_mode(&self) -> ClipboardMode {
        match (self.settings.clipboard, self.settings.clipboard_files) {
            (false, _) => ClipboardMode::Off,
            (true, false) => ClipboardMode::Text,
            (true, true) => ClipboardMode::Files,
        }
    }
}

pub(super) fn initial_fields(
    profile: Option<&Profile>,
    values: &mut Vec<(&'static str, String)>,
) -> RdpFormState {
    let settings = profile
        .and_then(|profile| match &profile.connection {
            Connection::Rdp(settings) => Some((**settings).clone()),
            _ => None,
        })
        .unwrap_or_default();
    #[cfg(feature = "rdp-enterprise")]
    values.extend([
        (
            i18n_key::RDP_PRECONNECTION_ID,
            settings
                .session
                .preconnection_id
                .map(|v| v.to_string())
                .unwrap_or_default(),
        ),
        (
            i18n_key::RDP_PRECONNECTION_BLOB,
            settings
                .session
                .preconnection_blob
                .clone()
                .unwrap_or_default(),
        ),
        (
            i18n_key::RDP_GATEWAY,
            settings.gateway.clone().unwrap_or_default(),
        ),
        (
            i18n_key::RDP_GATEWAY_USER,
            settings
                .gateway_account
                .as_ref()
                .map(|a| a.username.clone())
                .unwrap_or_default(),
        ),
        (
            i18n_key::RDP_KDC,
            settings.security.kdc.clone().unwrap_or_default(),
        ),
        (
            i18n_key::RDP_BROKER_TARGETS,
            settings.broker_targets.join(", "),
        ),
        (
            i18n_key::RDP_COLLECTION,
            settings.load_balance_info.clone().unwrap_or_default(),
        ),
        (i18n_key::RDP_USB_DEVICE, settings.usb_devices.join(", ")),
        (i18n_key::RDP_SERIAL_PORT, settings.serial_ports.join(", ")),
        (
            i18n_key::RDP_PARALLEL_PORT,
            settings.parallel_ports.join(", "),
        ),
    ]);
    let app = settings.remote_app.clone().unwrap_or_default();
    values.extend([
        (PROGRAM[0], settings.session.alternate_shell.clone()),
        (PROGRAM[1], settings.session.working_directory.clone()),
        (
            i18n_key::RDP_LICENSE_CODE_PAGE,
            settings
                .license_code_page
                .map(|v| v.to_string())
                .unwrap_or_default(),
        ),
        (REMOTE_APP[0], app.program),
        (REMOTE_APP[1], app.arguments),
        (REMOTE_APP[2], app.working_directory),
    ]);
    values.extend([
        (i18n_key::WORKSPACE_HOST, settings.host.clone()),
        (i18n_key::WORKSPACE_PORT, settings.port.to_string()),
        (i18n_key::WORKSPACE_USERNAME, settings.username.clone()),
        (
            i18n_key::RDP_DOMAIN_OPTIONAL,
            settings.domain.clone().unwrap_or_default(),
        ),
        (
            i18n_key::RDP_DESKTOP_WIDTH_PIXELS,
            settings.width.to_string(),
        ),
        (
            i18n_key::RDP_DESKTOP_HEIGHT_PIXELS,
            settings.height.to_string(),
        ),
        (
            i18n_key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS,
            settings.timeout_secs.to_string(),
        ),
        (
            i18n_key::RDP_NETWORK_KEEPALIVE_SECONDS,
            settings.keepalive_secs.to_string(),
        ),
    ]);
    RdpFormState {
        settings,
        clear_certificate: false,
        imported: false,
    }
}

impl ProfileForm {
    #[cfg(feature = "rdp-enterprise")]
    pub(super) fn rdg_enabled(&self, cx: &App) -> bool {
        self.kind == super::ProfileKind::Rdp
            && !self.fields.get(i18n_key::RDP_GATEWAY, cx).trim().is_empty()
    }
    pub(super) fn rdp_requires_password(&self, _cx: &App) -> bool {
        #[cfg(feature = "rdp-enterprise")]
        let shared_gateway = self.rdg_enabled(_cx) && !self.rdg_independent(_cx);
        #[cfg(not(feature = "rdp-enterprise"))]
        let shared_gateway = false;
        self.rdp.settings.security.requires_password(shared_gateway)
    }
    #[cfg(feature = "rdp-enterprise")]
    fn rdg_independent(&self, cx: &App) -> bool {
        !self
            .fields
            .get(i18n_key::RDP_GATEWAY_USER, cx)
            .trim()
            .is_empty()
    }
    #[cfg(feature = "rdp-enterprise")]
    pub(super) fn rdg_password_enabled(&self, cx: &App) -> bool {
        self.rdg_enabled(cx) && !self.rdp.public_mode() && self.rdg_independent(cx)
    }

    pub fn route_password_override(
        &self,
        profiles: &[Profile],
        cx: &App,
    ) -> anyhow::Result<Option<rustterm::config::Secret>> {
        #[cfg(feature = "rdp-enterprise")]
        if self.rdg_password_enabled(cx) {
            let value = self.rdp_view.gateway_password.read(cx).value();
            if value.is_empty() && self.rdp_view.gateway_password_cleared {
                return Err(super::super::field_error(
                    i18n_key::RDP_GATEWAY_PASSWORD,
                    i18n_key::CONNECTIONS_THE_PASSWORD_WAS_CLEARED_WHEN_RUSTTERM_LOCKED_RE_ENTER_IT,
                ));
            }
            return Ok((!value.is_empty()).then(|| rustterm::config::Secret::new(value.to_owned())));
        }
        self.vpn_password_override(profiles, cx)
    }

    pub fn mark_imported_rdp(&mut self) {
        self.original = None;
        self.rdp.imported = true;
    }
    #[cfg(feature = "rdp-enterprise")]
    fn rdp_route(&self, cx: &App) -> (Option<String>, Vec<String>) {
        let gateway = self.fields.get(i18n_key::RDP_GATEWAY, cx).trim().to_owned();
        let targets = self
            .fields
            .get(i18n_key::RDP_BROKER_TARGETS, cx)
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        ((!gateway.is_empty()).then_some(gateway), targets)
    }

    fn rdp_draft(&self, current_profiles: &[Profile], cx: &App) -> anyhow::Result<RdpConfig> {
        let get = |key| self.fields.get(key, cx);
        let domain = get(i18n_key::RDP_DOMAIN_OPTIONAL);
        let mut settings = self.rdp.settings.clone();
        if settings.remote_app.is_some() {
            settings.remote_app = Some(RdpRemoteApp {
                program: get(REMOTE_APP[0]),
                arguments: get(REMOTE_APP[1]),
                working_directory: get(REMOTE_APP[2]),
            });
        }
        let optional = |key| {
            let value = get(key).trim().to_owned();
            (!value.is_empty()).then_some(value)
        };
        settings.session.alternate_shell = if settings.remote_app.is_none() {
            get(PROGRAM[0]).trim().to_owned()
        } else {
            String::new()
        };
        settings.session.working_directory = if settings.remote_app.is_none() {
            get(PROGRAM[1]).trim().to_owned()
        } else {
            String::new()
        };
        settings.license_code_page = optional(i18n_key::RDP_LICENSE_CODE_PAGE)
            .map(|value| parse_value(i18n_key::RDP_LICENSE_CODE_PAGE, &value))
            .transpose()?;
        #[cfg(feature = "rdp-enterprise")]
        {
            (settings.gateway, settings.broker_targets) = self.rdp_route(cx);
            settings.gateway_account = settings
                .gateway
                .as_ref()
                .and_then(|_| optional(i18n_key::RDP_GATEWAY_USER))
                .map(|username| {
                    Box::new(rustterm::config::RdpGatewayAccount {
                        username,
                        credential: None,
                    })
                });
            if settings.gateway.is_none() {
                settings.security.gateway_mode = RdpGatewayMode::Auto;
            }
            if settings.security.card_logon() && !settings.smart_card {
                return Err(super::super::field_error(
                    i18n_key::RDP_AUTHENTICATION,
                    i18n_key::RDP_CARD_SELECT,
                ));
            }
            settings.security.kdc = settings
                .security
                .requires_kdc()
                .then(|| optional(i18n_key::RDP_KDC))
                .flatten();
            settings.load_balance_info = optional(i18n_key::RDP_COLLECTION);
            settings.session.preconnection_id = optional(i18n_key::RDP_PRECONNECTION_ID)
                .map(|v| parse_value(i18n_key::RDP_PRECONNECTION_ID, &v))
                .transpose()?;
            settings.session.preconnection_blob = optional(i18n_key::RDP_PRECONNECTION_BLOB);
            let devices = |key| {
                optional(key)
                    .map(|text| {
                        text.split([',', '，'])
                            .map(|value| value.trim().to_owned())
                            .collect()
                    })
                    .unwrap_or_default()
            };
            settings.usb_devices = devices(i18n_key::RDP_USB_DEVICE);
            settings.serial_ports = devices(i18n_key::RDP_SERIAL_PORT);
            settings.parallel_ports = devices(i18n_key::RDP_PARALLEL_PORT);
        }
        settings.ssh_profile = self.ssh_profile;
        settings.vpn = self.vpn_config(current_profiles, cx);
        settings.host = get(i18n_key::WORKSPACE_HOST);
        settings.port = parse_value(i18n_key::WORKSPACE_PORT, &get(i18n_key::WORKSPACE_PORT))?;
        settings.username = get(i18n_key::WORKSPACE_USERNAME);
        settings.domain = (!domain.is_empty()).then_some(domain);
        if settings.remote_app.is_none() {
            settings.dynamic_resolution = self.rdp.display_mode() == DisplayMode::FollowWindow;
        }
        if matches!(
            self.rdp.display_mode(),
            DisplayMode::VirtualMonitors | DisplayMode::Fixed
        ) {
            settings.width = parse_value(
                i18n_key::RDP_DESKTOP_WIDTH_PIXELS,
                &get(i18n_key::RDP_DESKTOP_WIDTH_PIXELS),
            )?;
            settings.height = parse_value(
                i18n_key::RDP_DESKTOP_HEIGHT_PIXELS,
                &get(i18n_key::RDP_DESKTOP_HEIGHT_PIXELS),
            )?;
        }
        settings.timeout_secs = parse_value(
            i18n_key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS,
            &get(i18n_key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS),
        )?;
        settings.keepalive_secs = parse_value(
            i18n_key::RDP_NETWORK_KEEPALIVE_SECONDS,
            &get(i18n_key::RDP_NETWORK_KEEPALIVE_SECONDS),
        )?;
        preserve_references(
            &mut settings,
            self.original.as_ref().map(|profile| profile.id),
            current_profiles,
            self.rdp.clear_certificate,
        );
        Ok(settings)
    }

    pub(super) fn rdp_config(
        &self,
        current_profiles: &[Profile],
        cx: &App,
    ) -> anyhow::Result<RdpConfig> {
        let settings = self.rdp_draft(current_profiles, cx)?;
        rustterm::rdp::check_support(&settings)?;
        settings.validate()?;
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(ids) = settings
            .local_monitors
            .as_deref()
            .filter(|_| settings.remote_app.is_none())
        {
            rustterm::rdp::monitors::PhysicalLayout::resolve(
                &rustterm::rdp::monitors::attached(),
                ids,
            )?;
        }
        Ok(settings)
    }

    pub(super) fn saved_rdp_draft(&self, cx: &App) -> Option<RdpConfig> {
        self.rdp_draft(std::slice::from_ref(self.original.as_ref()?), cx)
            .ok()
    }

    #[cfg(feature = "rdp-enterprise")]
    pub(super) fn clear_gateway_password(&mut self, cx: &mut Context<Self>) {
        if !self.rdp.uses_nla() {
            self.credentials.reset(cx);
        }
        self.rdp_view
            .gateway_password
            .update(cx, |field, cx| field.clear(cx));
        self.rdp_view.gateway_password_cleared = false;
    }

    fn rdp_choices<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        label: &'static str,
        selected: T,
        choices: impl IntoIterator<Item = (T, &'static str)>,
        select: fn(&mut Self, T, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        row(
            label,
            div()
                .flex()
                .flex_wrap()
                .gap_1()
                .children(
                    choices
                        .into_iter()
                        .enumerate()
                        .map(|(index, (value, label))| {
                            ui::choice_button((id, index), label, selected == value, true)
                                .whitespace_nowrap()
                                .focus(|style| style.border_color(rgb(ui::colors().text)))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if this.native_pending || this.prompts.is_blocked() {
                                        return;
                                    }
                                    select(this, value, window, cx);
                                    cx.notify();
                                }))
                        }),
                ),
        )
        .into_any_element()
    }

    fn rdp_toggle(
        &self,
        id: &'static str,
        label: &'static str,
        checked: bool,
        toggle: fn(&mut RdpConfig),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        ui::toggle_row(id, tr(label), Option::<&str>::None, checked)
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.native_pending || this.prompts.is_blocked() {
                    return;
                }
                toggle(&mut this.rdp.settings);
                cx.notify();
            }))
            .into_any_element()
    }
}

fn preserve_references(
    current: &mut RdpConfig,
    profile_id: Option<Uuid>,
    profiles: &[Profile],
    clear_certificate: bool,
) {
    // Use the latest persisted references: vault operations can finish while the form is open.
    current.credential = None;
    if let Some(account) = &mut current.gateway_account {
        account.credential = None;
    }
    current.certificate_sha256 = None;
    if let Some(Profile {
        connection: Connection::Rdp(previous),
        ..
    }) = profile_id.and_then(|id| profiles.iter().find(|profile| profile.id == id))
    {
        if let Some(identity) = current.gateway_identity()
            && previous.gateway_identity().as_ref() == Some(&identity)
            && let (Some(before), Some(after)) =
                (&previous.gateway_account, &mut current.gateway_account)
        {
            after.credential = before.credential;
        }
        if previous.same_auth_identity(current) && current.can_save_password() {
            current.credential = previous.credential;
        }
        if previous.same_server(current) && !clear_certificate {
            current.certificate_sha256 = previous
                .certificate_sha256
                .as_ref()
                .map(|pin| pin.to_ascii_lowercase());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::preserve_references;
    use rustterm::config::{Connection, CredentialRef, Profile, RdpConfig, Uuid};

    #[cfg(target_os = "linux")]
    #[gpui::test]
    #[cfg(feature = "rdp-enterprise")]
    fn interactive_desktop_prompts_only_for_the_active_gateway_account(
        app: &mut gpui::TestAppContext,
    ) {
        use super::{ProfileForm, i18n_key};
        use crate::app::forms::ProfileKind;
        let mut settings = RdpConfig {
            host: "desktop.example.org".into(),
            username: "alice".into(),
            gateway: Some("gateway.example.org".into()),
            ..Default::default()
        };
        settings.security.authentication = rustterm::config::RdpAuthentication::Tls;
        let profile = Profile::rdp("desktop", settings);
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
        cx.update(|_, cx| {
            form.update(cx, |form, cx| {
                assert!(form.credential_input_visible(cx));
                assert!(!form.rdg_password_enabled(cx));
                form.fields
                    .field(i18n_key::RDP_GATEWAY_USER)
                    .update(cx, |f, cx| f.set_value("gate", cx));
                assert!(form.rdg_password_enabled(cx));
                assert!(!form.credential_input_visible(cx));
                form.rdp.settings.security.gateway_mode = super::RdpGatewayMode::Kerberos;
                form.fields
                    .field(i18n_key::RDP_GATEWAY)
                    .update(cx, |f, cx| f.clear(cx));
                assert!(!form.credential_input_visible(cx) && !form.rdg_password_enabled(cx));
                let draft = form.rdp_config(&[profile], cx).unwrap();
                assert!(draft.gateway_account.is_none());
                assert_eq!(draft.security.gateway_mode, super::RdpGatewayMode::Auto);
            })
        });
    }

    #[test]
    fn gateway_references_survive_desktop_edits_but_not_gateway_edits_or_public_mode() {
        let saved = RdpConfig {
            gateway: Some("gateway.example.org".into()),
            username: "alice".into(),
            credential: Some(CredentialRef::new()),
            gateway_account: Some(Box::new(rustterm::config::RdpGatewayAccount {
                username: "router".into(),
                credential: Some(CredentialRef::new()),
            })),
            ..Default::default()
        };
        let profile = Profile::rdp("test", saved.clone());
        let mut changed = saved.clone();
        changed.username = "bob".into();
        let refresh = |config: &mut RdpConfig| {
            preserve_references(
                config,
                Some(profile.id),
                std::slice::from_ref(&profile),
                false,
            )
        };
        refresh(&mut changed);
        assert!(changed.credential.is_none());
        assert_eq!(changed.gateway_account, saved.gateway_account);
        changed.security.authentication = rustterm::config::RdpAuthentication::Kerberos;
        changed.security.kdc = Some("https://auth.example.org/KdcProxy".into());
        refresh(&mut changed);
        assert_eq!(changed.gateway_account, saved.gateway_account);
        for change in 0..4 {
            let mut changed = saved.clone();
            match change {
                0 => changed.gateway_account.as_mut().unwrap().username = "other".into(),
                1 => changed.gateway = Some("other.example.org".into()),
                2 => changed.security.gateway_mode = rustterm::config::RdpGatewayMode::Kerberos,
                _ => changed.session.public_mode = true,
            }
            refresh(&mut changed);
            assert!(changed.gateway_account.unwrap().credential.is_none());
            assert!(changed.credential.is_none());
        }
    }

    #[test]
    fn identity_changes_clear_only_the_relevant_rdp_references() {
        let saved = RdpConfig {
            username: "operator".into(),
            domain: Some("WORK".into()),
            credential: Some(CredentialRef(Uuid::from_u128(80))),
            certificate_sha256: Some("ab".repeat(32)),
            ..RdpConfig::default()
        };
        let profiles = [Profile::rdp("Desktop", saved.clone())];
        let id = Some(profiles[0].id);
        let mut preferences = RdpConfig {
            width: 1920,
            height: 1080,
            dynamic_resolution: false,
            clipboard: false,
            timeout_secs: 30,
            keepalive_secs: 60,
            prevent_idle: true,
            ..saved.clone()
        };
        preserve_references(&mut preferences, id, &profiles, false);
        assert_eq!(preferences.credential, saved.credential);
        assert_eq!(preferences.certificate_sha256, saved.certificate_sha256);

        for field in 0..7 {
            let mut changed = saved.clone();
            match field {
                0 => changed.host = "another.example.invalid".into(),
                1 => changed.port = 3390,
                2 => changed.username = "another-user".into(),
                3 => changed.domain = None,
                4 => changed.ssh_profile = Some(Uuid::new_v4()),
                5 => changed.gateway = Some("gateway.example".into()),
                _ => changed.broker_targets.push("host.example".into()),
            }
            preserve_references(&mut changed, id, &profiles, false);
            assert_eq!(changed.credential, None);
            assert_eq!(
                changed.certificate_sha256,
                if !(2..4).contains(&field) {
                    None
                } else {
                    saved.certificate_sha256.clone()
                }
            );
        }
        preserve_references(&mut preferences, id, &profiles, true);
        assert_eq!(preferences.certificate_sha256, None);
        assert_eq!(preferences.credential, saved.credential);

        let cleared = [Profile {
            connection: Connection::Rdp(Box::new(RdpConfig {
                credential: None,
                certificate_sha256: None,
                ..saved
            })),
            ..profiles[0].clone()
        }];
        preserve_references(&mut preferences, id, &cleared, false);
        assert_eq!(preferences.credential, None);
        assert_eq!(preferences.certificate_sha256, None);
    }
}
