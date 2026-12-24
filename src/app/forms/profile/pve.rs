use super::super::{column, hint, parse_value, row};
use super::ProfileForm;
use crate::app::ui;
use gpui::{AnyElement, App, Context, div, prelude::*};
use rustterm::{
    config::{Connection, Profile, PveAuth, PveConfig},
    i18n::messages as key,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum AuthMode {
    #[default]
    Password,
    ApiToken,
}

impl AuthMode {
    pub(super) fn identity_fields(self) -> &'static [&'static str] {
        match self {
            Self::Password => &[key::PVE_USERNAME, key::PVE_REALM],
            Self::ApiToken => &[key::PVE_TOKEN_ID],
        }
    }
}

pub(super) fn initial_fields(
    profile: Option<&Profile>,
    fields: &mut Vec<(&'static str, String)>,
) -> AuthMode {
    let defaults = PveConfig {
        endpoint: String::new(),
        ..Default::default()
    };
    let config = match profile.map(|p| &p.connection) {
        Some(Connection::Pve(config)) => config,
        _ => &defaults,
    };
    let (mode, username, realm, token_id) = match &config.auth {
        PveAuth::Password(account) => {
            let (user, realm) = account.rsplit_once('@').unwrap_or((account, ""));
            (AuthMode::Password, user, realm, "")
        }
        PveAuth::ApiToken(token) => (AuthMode::ApiToken, "", "", token.as_str()),
    };
    fields.extend([
        (key::PVE_ENDPOINT, config.endpoint.clone()),
        (key::PVE_USERNAME, username.to_owned()),
        (key::PVE_REALM, realm.to_owned()),
        (key::PVE_TOKEN_ID, token_id.to_owned()),
        (
            key::PVE_CA_FILE,
            config
                .ca_file
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
        ),
        (
            key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS,
            config.timeout_secs.to_string(),
        ),
    ]);
    mode
}

impl ProfileForm {
    pub(super) fn pve_config(&self, profiles: &[Profile], cx: &App) -> anyhow::Result<PveConfig> {
        let mut config = self.base_pve_config(profiles, cx)?;
        self.apply_pve_certificate(&mut config, profiles);
        Ok(config)
    }

    pub(super) fn base_pve_config(
        &self,
        profiles: &[Profile],
        cx: &App,
    ) -> anyhow::Result<PveConfig> {
        let get = |key| self.fields.get(key, cx);
        let ca_file = get(key::PVE_CA_FILE);
        let mut config = PveConfig {
            endpoint: get(key::PVE_ENDPOINT).trim().to_owned(),
            auth: match self.pve_auth {
                AuthMode::Password => {
                    PveAuth::password_account(&get(key::PVE_USERNAME), &get(key::PVE_REALM))?
                }
                AuthMode::ApiToken => PveAuth::ApiToken(get(key::PVE_TOKEN_ID).trim().to_owned()),
            },
            ca_file: (!ca_file.is_empty()).then(|| ca_file.into()),
            timeout_secs: parse_value(
                key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS,
                &get(key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS),
            )?,
            ssh_profile: self.ssh_profile,
            vpn: self.vpn_config(profiles, cx)?,
            ..PveConfig::default()
        };
        if let Some(previous) = self
            .credential_source_id()
            .and_then(|id| profiles.iter().find(|p| p.id == id))
            && let Connection::Pve(previous) = &previous.connection
            && config.same_platform(previous)
        {
            config.vm_connections.clone_from(&previous.vm_connections);
            config
                .certificate_sha256
                .clone_from(&previous.certificate_sha256);
            if config.auth == previous.auth {
                config.credential = previous.credential;
            }
        }
        config.validate()?;
        Ok(config)
    }

    fn set_pve_auth(&mut self, mode: AuthMode, cx: &mut Context<Self>) {
        if self.pve_auth != mode && !self.native_pending && !self.prompts.is_blocked() {
            self.credentials.reset(cx);
            self.pve_auth = mode;
            cx.notify();
        }
    }

    pub(super) fn pve_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let modes = div().flex().flex_wrap().gap_2().children(
            [
                (AuthMode::Password, key::PVE_AUTH_PASSWORD),
                (AuthMode::ApiToken, key::PVE_AUTH_API_TOKEN),
            ]
            .map(|(mode, label)| {
                ui::choice_button(label, label, self.pve_auth == mode, true)
                    .debug_selector(|| label.to_owned())
                    .tab_index(0)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_pve_auth(mode, cx)))
            }),
        );
        if self.pve_auth == AuthMode::Password {
            let placeholder = if self
                .fields
                .field(key::PVE_USERNAME)
                .read(cx)
                .value()
                .contains('@')
            {
                key::PVE_REALM_FROM_USERNAME
            } else {
                PveAuth::DEFAULT_REALM
            };
            self.fields
                .field(key::PVE_REALM)
                .update(cx, |input, cx| input.set_placeholder(placeholder, cx));
        }
        column()
            .child(self.fields.selected_rows(&[key::PVE_ENDPOINT]))
            .child(hint(key::PVE_ENDPOINT_HELP))
            .child(row(key::COMMON_AUTHENTICATION, modes))
            .child(self.fields.selected_rows(self.pve_auth.identity_fields()))
            .when(self.pve_auth == AuthMode::Password, |body| {
                body.child(hint(key::PVE_USERNAME_HELP))
            })
            .child(self.credential_editor(cx))
            .into_any_element()
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn pve_edit_preserves_current_vm_links_and_keeps_credentials_bound_to_their_recipient() {
    use crate::app::forms::ProfileKind;
    use rustterm::config::{CredentialRef, Uuid};
    gpui::Application::headless().run(|cx| {
        let mut settings = PveConfig {
            auth: PveAuth::ApiToken("operator@pve!desktop".into()),
            ..Default::default()
        };
        let old = Profile::pve("PVE", settings.clone());
        let form = cx.new(|cx| {
            ProfileForm::new(
                Some(old.clone()),
                ProfileKind::Pve,
                vec![],
                vec![],
                None,
                Default::default(),
                cx,
            )
        });
        let guest = Uuid::new_v4();
        settings.set_vm_connection(101, Some(guest));
        let reference = CredentialRef::new();
        settings.credential = Some(reference);
        let pin = "ab".repeat(32);
        settings.certificate_sha256 = Some(pin.clone());
        let latest = [Profile {
            connection: Connection::Pve(settings),
            ..old
        }];
        form.update(cx, |form, cx| {
            let saved = form.pve_config(&latest, cx).unwrap();
            assert_eq!(saved.vm_connection(101), Some(guest));
            assert_eq!(saved.credential, Some(reference));
            assert_eq!(saved.certificate_sha256.as_deref(), Some(pin.as_str()));
            let (stored, draft) = form.secret_for_test(&latest, cx).unwrap();
            assert_eq!(stored, Some(reference));
            assert!(draft.is_none());
            form.credentials
                .input
                .update(cx, |input, cx| input.set_value("temporary-secret", cx));
            let (stored, draft) = form.secret_for_test(&latest, cx).unwrap();
            assert!(stored.is_none());
            assert_eq!(draft.unwrap().expose(), "temporary-secret");
            form.set_pve_auth(AuthMode::Password, cx);
            form.fields
                .field(key::PVE_USERNAME)
                .update(cx, |input, cx| input.set_value("operator@pve", cx));
            let edited = form.pve_config(&latest, cx).unwrap();
            assert_eq!(edited.vm_connection(101), Some(guest));
            assert_eq!(edited.certificate_sha256.as_deref(), Some(pin.as_str()));
            let (stored, draft) = form.secret_for_test(&latest, cx).unwrap();
            assert!(stored.is_none());
            assert!(draft.unwrap().expose().is_empty());
            form.set_pve_auth(AuthMode::ApiToken, cx);
            form.fields
                .field(key::PVE_TOKEN_ID)
                .update(cx, |input, cx| input.set_value("operator@pve!other", cx));
            let edited = form.pve_config(&latest, cx).unwrap();
            assert!(edited.credential.is_none());
            assert_eq!(edited.vm_connection(101), Some(guest));
            form.fields
                .field(key::PVE_ENDPOINT)
                .update(cx, |input, cx| {
                    input.set_value("https://other.example:8006", cx)
                });
            let edited = form.pve_config(&latest, cx).unwrap();
            assert!(edited.credential.is_none());
            assert!(edited.vm_connections.is_empty());
            assert!(edited.certificate_sha256.is_none());
        });
        cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
    });
}

#[cfg(all(test, target_os = "linux"))]
#[gpui::test]
fn editing_a_pve_directory_account_keeps_its_username_realm_and_saved_password(
    app: &mut gpui::TestAppContext,
) {
    use crate::app::forms::ProfileKind;
    use rustterm::config::CredentialRef;

    let reference = CredentialRef::new();
    let profile = Profile::pve(
        "Directory",
        PveConfig {
            auth: PveAuth::Password("alice@example.org@employees".into()),
            credential: Some(reference),
            ..Default::default()
        },
    );
    let (form, cx) = app.add_window_view(|_, cx| {
        ProfileForm::new(
            Some(profile.clone()),
            ProfileKind::Pve,
            vec![],
            vec![],
            None,
            Default::default(),
            cx,
        )
    });
    cx.update(|_, cx| {
        form.update(cx, |form, cx| {
            let profiles = std::slice::from_ref(&profile);
            assert_eq!(form.fields.get(key::PVE_USERNAME, cx), "alice@example.org");
            assert_eq!(form.fields.get(key::PVE_REALM, cx), "employees");
            assert_eq!(
                form.profile(profiles, cx).unwrap().connection,
                profile.connection
            );
            assert_eq!(
                form.secret_for_test(profiles, cx).unwrap().0,
                Some(reference)
            );
            form.fields
                .field(key::PVE_REALM)
                .update(cx, |input, cx| input.set_value("partners", cx));
            let edited = form.pve_config(profiles, cx).unwrap();
            assert_eq!(
                edited.auth,
                PveAuth::Password("alice@example.org@partners".into())
            );
            assert!(edited.credential.is_none());
        });
    });
}

#[cfg(all(test, target_os = "linux"))]
#[gpui::test]
fn new_pve_connection_accepts_a_realm_password_and_drops_it_when_switching_methods(
    app: &mut gpui::TestAppContext,
) {
    use crate::app::forms::ProfileKind;
    let (form, cx) = app.add_window_view(|_, cx| {
        ProfileForm::new(
            None,
            ProfileKind::Pve,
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
            for (field, value) in [
                (key::PVE_ENDPOINT, "https://node.example:8006"),
                (key::PVE_USERNAME, "root"),
                (key::COMMON_NAME, "Cluster"),
            ] {
                form.fields
                    .field(field)
                    .update(cx, |input, cx| input.set_value(value, cx));
            }
            let password = " password with spaces ";
            form.credentials
                .input
                .update(cx, |input, cx| input.set_value(password, cx));
            let Connection::Pve(config) = form.profile(&[], cx).unwrap().connection else {
                panic!("expected a PVE connection");
            };
            assert_eq!(config.auth, PveAuth::Password("root@pam".into()));
            assert_eq!(
                form.secret_for_test(&[], cx).unwrap().1.unwrap().expose(),
                password
            );
        });
    });
    cx.run_until_parked();
    let token = cx.debug_bounds(key::PVE_AUTH_API_TOKEN).unwrap().center();
    cx.simulate_click(token, Default::default());
    cx.update(|_, cx| {
        form.update(cx, |form, cx| {
            assert!(form.credentials.input.read(cx).value().is_empty());
            let token_id = "operator@pve!client";
            form.fields
                .field(key::PVE_TOKEN_ID)
                .update(cx, |input, cx| input.set_value(token_id, cx));
            let Connection::Pve(config) = form.profile(&[], cx).unwrap().connection else {
                panic!("expected a PVE connection");
            };
            assert_eq!(config.auth, PveAuth::ApiToken(token_id.into()));
            let (reference, secret) = form.secret_for_test(&[], cx).unwrap();
            assert!(reference.is_none());
            assert!(secret.unwrap().expose().is_empty());
        });
    });
}
