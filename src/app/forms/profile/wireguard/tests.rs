use super::*;
use crate::app::forms::ProfileKind;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use rustterm::config::{CredentialRef, Profile, RdpConfig, SshConfig};

fn sample() -> String {
    format!(
        "[Interface]\nAddress = 10.0.0.2/32\nPrivateKey = {}\n[Peer]\nPublicKey = {}\nEndpoint = vpn.example:51820\nAllowedIPs = 10.0.0.0/8\n",
        STANDARD.encode([1; 32]),
        STANDARD.encode([2; 32])
    )
}

#[gpui::test]
fn network_services_keep_wireguard_on_edit_and_clear_it_when_selecting_ssh(
    app: &mut gpui::TestAppContext,
) {
    let text = sample();
    let gateway = WireGuardGateway::from_config(&text).unwrap();
    let tunnel = Profile::ssh(
        "Jump",
        SshConfig {
            host: "10.0.0.4".into(),
            username: "test".into(),
            vpn: Some(VpnGateway::WireGuard(WireGuardGateway {
                credential: Some(CredentialRef::new()),
                ..gateway.clone()
            })),
            ..Default::default()
        },
    );
    for kind in [
        ProfileKind::Telnet,
        ProfileKind::Redis,
        ProfileKind::Elasticsearch,
        ProfileKind::Mysql,
        ProfileKind::Postgres,
        ProfileKind::ClickHouse,
    ] {
        let new = app
            .new(|cx| ProfileForm::new(None, kind, vec![], vec![], None, Default::default(), cx));
        let mut saved = new.update(app, |form, cx| {
            if kind == ProfileKind::Elasticsearch {
                form.es_auth = rustterm::config::ElasticsearchAuth::ApiKey;
            } else {
                form.fields
                    .field(key::WORKSPACE_HOST)
                    .update(cx, |input, cx| input.set_value("10.0.0.3", cx));
            }
            let index = form
                .route_choices()
                .iter()
                .position(|choice| choice.title == "WireGuard")
                .unwrap();
            form.select_route(index, cx);
            form.wireguard = WireGuardDraft::Imported(gateway.clone(), Secret::new(text.clone()));
            let profile = form.profile(&[], cx).unwrap();
            assert_eq!(
                profile.connection.vpn_gateway(),
                Some(&VpnGateway::WireGuard(gateway.clone()))
            );
            assert_eq!(
                form.route_password_override(&[], cx)
                    .unwrap()
                    .unwrap()
                    .expose(),
                text
            );
            profile
        });
        saved
            .connection
            .vpn_gateway_mut()
            .unwrap()
            .set_credential(Some(CredentialRef::new()));
        saved.connection.set_credential(Some(CredentialRef::new()));
        let profiles = vec![saved.clone(), tunnel.clone()];
        let edit = app.new(|cx| {
            ProfileForm::new(
                Some(saved.clone()),
                kind,
                vec![],
                profiles.clone(),
                None,
                Default::default(),
                cx,
            )
        });
        edit.update(app, |form, cx| {
            let reopened = form.profile(&profiles, cx).unwrap().connection;
            assert_eq!(reopened, saved.connection);
            assert!(form.gateway_for_test(&profiles, cx).unwrap().1.is_none());
            let choices = form.route_choices();
            let index = choices
                .iter()
                .position(|choice| choice.title == tunnel.name)
                .unwrap();
            let detail = choices[index].detail.as_deref().unwrap();
            assert!(detail.starts_with("WireGuard → SSH"));
            assert!(detail.contains("test@10.0.0.4:22"));
            assert!(!detail.contains(&gateway.endpoint));
            form.select_route(index, cx);
            let switched = form.profile(&profiles, cx).unwrap().connection;
            assert_eq!(switched.ssh_profile(), Some(tunnel.id));
            assert!(switched.vpn_gateway().is_none());
            assert!(switched.credential_ref().is_none());
            assert!(
                form.route_password_override(&profiles, cx)
                    .unwrap()
                    .is_none()
            );
        });
    }
}

#[gpui::test]
fn saved_route_is_reusable_and_replacement_is_private_and_cleared_on_lock(
    app: &mut gpui::TestAppContext,
) {
    let mut saved = WireGuardGateway::from_config(&sample()).unwrap();
    saved.credential = Some(CredentialRef::new());
    let profile = Profile::rdp(
        "Desktop",
        RdpConfig {
            host: "10.0.0.3".into(),
            username: "test".into(),
            credential: Some(CredentialRef::new()),
            certificate_sha256: Some("ab".repeat(32)),
            vpn: Some(VpnGateway::WireGuard(saved.clone())),
            ..Default::default()
        },
    );
    let profiles = [profile.clone()];
    let (view, cx) = app.add_window_view(|_, cx| {
        ProfileForm::new(
            Some(profile),
            ProfileKind::Rdp,
            vec![],
            profiles.to_vec(),
            None,
            Default::default(),
            cx,
        )
    });
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("office.conf");
    let replacement = sample().replace(&STANDARD.encode([2; 32]), &STANDARD.encode([3; 32]));
    std::fs::write(&path, &replacement).unwrap();
    view.update(cx, |form, cx| {
        let (gateway, secret) = form.gateway_for_test(&profiles, cx).unwrap();
        assert_eq!(gateway, VpnGateway::WireGuard(saved));
        assert!(secret.is_none());
        assert!(!form.is_dirty(cx));
        assert!(
            form.profile(&profiles, cx)
                .unwrap()
                .connection
                .credential_ref()
                .is_some()
        );
        assert!(
            form.route_password_override(&profiles, cx)
                .unwrap()
                .is_none()
        );
        form.wireguard = WireGuardDraft::read(&path);
        assert!(form.is_dirty(cx));
        let (gateway, secret) = form.gateway_for_test(&profiles, cx).unwrap();
        assert_eq!(secret.unwrap().expose(), replacement);
        assert!(gateway.credential().is_none());
        let updated = form.profile(&profiles, cx).unwrap();
        assert_eq!(updated.connection.vpn_gateway(), Some(&gateway));
        // A different peer can listen at the same endpoint. Never carry over
        // a login or a certificate pin into a replacement tunnel.
        assert!(updated.connection.credential_ref().is_none());
        let rustterm::config::Connection::Rdp(rdp) = &updated.connection else {
            panic!("expected desktop")
        };
        assert!(rdp.certificate_sha256.is_none());
        let stored = toml::to_string(&updated).unwrap();
        assert!(stored.contains("vpn.example:51820"));
        assert!(!stored.contains("office.conf"));
        assert!(!stored.contains(&STANDARD.encode([1; 32])));
        assert_eq!(
            form.route_password_override(&profiles, cx)
                .unwrap()
                .unwrap()
                .expose(),
            replacement
        );
        form.clear_sensitive(cx);
        assert!(form.gateway_for_test(&profiles, cx).is_err());
        assert!(form.route_password_override(&profiles, cx).is_err());
    });
}

#[test]
fn invalid_imports_do_not_expose_files_or_secret_contents() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("sensitive-name.conf");
    for body in [
        "private data".to_owned(),
        format!("{}#{}", sample(), "x".repeat(WIREGUARD_CONFIG_LIMIT)),
    ] {
        std::fs::write(&file, &body).unwrap();
        let WireGuardDraft::Error(message) = WireGuardDraft::read(&file) else {
            panic!("invalid file imported")
        };
        assert!(!message.render().contains("sensitive-name"));
        assert!(!message.render().contains("private data"));
    }
}
