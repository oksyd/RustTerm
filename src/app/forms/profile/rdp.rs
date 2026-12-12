//! Remote desktop preferences retain credentials and certificate trust by identity.
use rustterm::i18n::messages as i18n_key;
mod display;
mod navigation;
mod resources;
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
const DEVICE_FIELDS: &[&str] = &[i18n_key::RDP_USB_DEVICE, i18n_key::RDP_SERIAL_PORT];
pub(super) const ADVANCED: &[&str] = &[
    i18n_key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS,
    i18n_key::RDP_NETWORK_KEEPALIVE_SECONDS,
    i18n_key::RDP_GATEWAY,
    i18n_key::RDP_BROKER_TARGETS,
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
    clear_certificate: bool,
}

impl RdpFormState {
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
            Connection::Rdp(settings) => Some(settings.clone()),
            _ => None,
        })
        .unwrap_or_default();
    let app = settings.remote_app.clone().unwrap_or_default();
    values.extend([
        (
            i18n_key::RDP_GATEWAY,
            settings.gateway.clone().unwrap_or_default(),
        ),
        (
            i18n_key::RDP_BROKER_TARGETS,
            settings.broker_targets.join(", "),
        ),
        (
            i18n_key::RDP_USB_DEVICE,
            settings.usb_device.clone().unwrap_or_default(),
        ),
        (
            i18n_key::RDP_SERIAL_PORT,
            settings.serial_port.clone().unwrap_or_default(),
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
    }
}

impl ProfileForm {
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

    pub(super) fn rdp_config(
        &self,
        current_profiles: &[Profile],
        cx: &App,
    ) -> anyhow::Result<RdpConfig> {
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
        (settings.gateway, settings.broker_targets) = self.rdp_route(cx);
        settings.usb_device = optional(i18n_key::RDP_USB_DEVICE);
        settings.serial_port = optional(i18n_key::RDP_SERIAL_PORT);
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
    current.certificate_sha256 = None;
    if let Some(Profile {
        connection: Connection::Rdp(previous),
        ..
    }) = profile_id.and_then(|id| profiles.iter().find(|profile| profile.id == id))
    {
        if previous.same_auth_identity(current) {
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
            connection: Connection::Rdp(RdpConfig {
                credential: None,
                certificate_sha256: None,
                ..saved
            }),
            ..profiles[0].clone()
        }];
        preserve_references(&mut preferences, id, &cleared, false);
        assert_eq!(preferences.credential, None);
        assert_eq!(preferences.certificate_sha256, None);
    }
}
