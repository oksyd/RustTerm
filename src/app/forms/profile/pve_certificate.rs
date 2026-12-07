use super::{ProfileForm, ProfileKind};
use gpui::{App, Context};
use rustterm::{
    config::{Connection, Profile, PveConfig, SshConfig},
    pve::CertificateChallenge,
};

// An unsaved acknowledgement belongs to the same destination and trust configuration as the probe.
pub(crate) struct PveTrustTarget {
    config: PveConfig,
    gateway: Option<SshConfig>,
}

pub(super) struct DraftPin {
    target: PveTrustTarget,
    fingerprint: String,
}

fn gateway<'a>(config: &PveConfig, profiles: &'a [Profile]) -> Option<&'a SshConfig> {
    let id = config.ssh_profile?;
    match &profiles.iter().find(|profile| profile.id == id)?.connection {
        Connection::Ssh(ssh) => Some(ssh),
        _ => None,
    }
}

impl PveTrustTarget {
    fn applies(&self, current: &PveConfig, profiles: &[Profile]) -> bool {
        self.config.same_platform(current)
            && self.config.certificate_sha256 == current.certificate_sha256
            && match (&self.gateway, gateway(current, profiles)) {
                (Some(old), Some(now)) => old.same_auth_identity(now),
                (None, None) => current.ssh_profile.is_none(),
                _ => false,
            }
    }
}

impl ProfileForm {
    pub(crate) fn pve_trust_target(
        &self,
        profiles: &[Profile],
        cx: &App,
    ) -> Option<PveTrustTarget> {
        if self.kind != ProfileKind::Pve {
            return None;
        }
        let config = self.base_pve_config(profiles, cx).ok()?;
        let gateway = match config.ssh_profile {
            Some(_) => Some(gateway(&config, profiles)?.clone()),
            None => None,
        };
        Some(PveTrustTarget { config, gateway })
    }

    pub(super) fn apply_pve_certificate(&self, config: &mut PveConfig, profiles: &[Profile]) {
        if let Some(draft) = &self.pve_certificate
            && draft.target.applies(config, profiles)
        {
            config.certificate_sha256 = Some(draft.fingerprint.clone());
        }
    }

    pub(crate) fn remember_pve_certificate(
        &mut self,
        profiles: &[Profile],
        tested: PveTrustTarget,
        challenge: &CertificateChallenge,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.kind != ProfileKind::Pve {
            return false;
        }
        let Ok(mut config) = self.base_pve_config(profiles, cx) else {
            return false;
        };
        if !tested.applies(&config, profiles) {
            return false;
        }
        self.apply_pve_certificate(&mut config, profiles);
        let Ok(url) = config.url() else { return false };
        if url.host_str().map(|host| host.trim_matches(['[', ']']))
            != Some(challenge.host.trim_matches(['[', ']']))
            || url.port_or_known_default() != Some(challenge.port)
            || config.certificate_sha256 != challenge.previous_fingerprint
        {
            return false;
        }
        self.pve_certificate = Some(Box::new(DraftPin {
            target: tested,
            fingerprint: challenge.fingerprint.clone(),
        }));
        cx.notify();
        true
    }
}

#[cfg(all(test, target_os = "linux"))]
#[gpui::test]
fn probe_trust_is_saved_only_with_the_matching_profile_draft(cx: &mut gpui::TestAppContext) {
    use rustterm::{config::PveAuth, i18n::messages as key};
    let original = Profile::pve(
        "Node",
        PveConfig {
            auth: PveAuth::Password("root@pam".into()),
            ..Default::default()
        },
    );
    let profiles = [original.clone()];
    let (form, cx) = cx.add_window_view(|_, cx| {
        ProfileForm::new(
            Some(original.clone()),
            ProfileKind::Pve,
            vec![],
            vec![],
            None,
            Default::default(),
            cx,
        )
    });
    let challenge = CertificateChallenge {
        host: "127.0.0.1".into(),
        port: 8006,
        previous_fingerprint: None,
        fingerprint: "ab".repeat(32),
        cancelled: Default::default(),
        reply: tokio::sync::oneshot::channel().0,
    };
    cx.update(|_, cx| {
        form.update(cx, |form, cx| {
            assert!(!form.is_dirty(cx));
            let tested = form.pve_trust_target(&profiles, cx).unwrap();
            assert!(form.remember_pve_certificate(&profiles, tested, &challenge, cx));
            assert!(form.is_dirty(cx));
            let saved = form.profile(&profiles, cx).unwrap();
            let Connection::Pve(saved) = saved.connection else {
                panic!("expected PVE")
            };
            assert_eq!(
                saved.certificate_sha256.as_ref(),
                Some(&challenge.fingerprint)
            );
            // Another session changed trust while this editor was open.
            let mut newer = profiles.clone();
            let Connection::Pve(config) = &mut newer[0].connection else {
                panic!("expected PVE")
            };
            config.certificate_sha256 = Some("cd".repeat(32));
            assert_eq!(
                form.pve_config(&newer, cx).unwrap().certificate_sha256,
                Some("cd".repeat(32))
            );
            let tested = form.pve_trust_target(&profiles, cx).unwrap();
            form.fields
                .field(key::PVE_ENDPOINT)
                .update(cx, |field, cx| {
                    field.set_value("https://127.0.0.1:8007", cx)
                });
            assert!(
                form.pve_config(&profiles, cx)
                    .unwrap()
                    .certificate_sha256
                    .is_none()
            );
            assert!(!form.remember_pve_certificate(&profiles, tested, &challenge, cx));
        })
    });
    let Connection::Pve(saved) = original.connection else {
        panic!("expected PVE")
    };
    assert!(saved.certificate_sha256.is_none());
}
