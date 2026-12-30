use crate::app::forms::profile::{ConnectionKind, ProfileForm, SshAuthentication};
use gpui::Entity;
use rustterm::config::{Profile, SshConfig};
use rustterm::i18n::{messages as key, tr};

fn form(
    app: &mut gpui::TestAppContext,
    existing: bool,
) -> (Entity<ProfileForm>, &mut gpui::VisualTestContext) {
    let profile = existing.then(|| {
        Profile::ssh(
            "Server",
            SshConfig {
                host: "target".into(),
                username: "alice".into(),
                port: 2202,
                keepalive_secs: 45,
                forwards: rustterm::config::ssh::parse_forwards("D 1080").unwrap(),
                ..Default::default()
            },
        )
    });
    let (view, cx) = app.add_window_view(|_, cx| {
        ProfileForm::new(
            profile.map_or_else(|| ConnectionKind::Ssh.into(), Into::into),
            vec![],
            vec![],
            None,
            Default::default(),
            cx,
        )
    });
    view.update(cx, |form, cx| {
        form.fields
            .field(key::WORKSPACE_HOST)
            .update(cx, |edit, cx| edit.set_value("target", cx));
        form.auto_forward.enabled = true;
    });
    (view, cx)
}

fn read(view: &Entity<ProfileForm>, cx: &mut gpui::VisualTestContext, body: &str) {
    read_config(view, cx, body);
    view.read_with(cx, |form, _| assert!(form.ssh_import_error.is_none()));
}

fn read_config(view: &Entity<ProfileForm>, cx: &mut gpui::VisualTestContext, body: &str) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config");
    std::fs::write(&path, format!("Host target\n{body}\n")).unwrap();
    view.update_in(cx, |form, window, cx| {
        form.import_ssh_from(path, window, cx)
    });
    cx.run_until_parked();
}

#[gpui::test]
fn importing_a_host_keeps_the_typed_alias_and_earlier_edits_undoable(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx) = form(app, true);
    let host = view.read_with(cx, |form, _| form.fields.field(key::WORKSPACE_HOST).clone());
    cx.update(|window, cx| {
        window.activate_window();
        host.read(cx).focus_handle().focus(window, cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("target:2222");
    read(&view, cx, "HostName server.example");
    apply(cx);
    cx.update(|window, cx| {
        assert_eq!(host.read(cx).value(), "server.example:2222");
        host.read(cx).focus_handle().focus(window, cx);
    });
    for (keys, expected) in [
        ("ctrl-z", "target:2222"),
        ("ctrl-z", "target"),
        ("ctrl-shift-z", "target:2222"),
        ("ctrl-shift-z", "server.example:2222"),
    ] {
        cx.simulate_keystrokes(keys);
        host.read_with(cx, |input, _| assert_eq!(input.value(), expected));
    }
}

#[gpui::test]
fn importing_an_inline_alias_preserves_the_explicit_port_until_a_change_is_approved(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx) = form(app, false);
    view.update(cx, |form, cx| {
        form.fields
            .field(key::WORKSPACE_HOST)
            .update(cx, |input, cx| input.set_value("target:2222", cx));
        form.fields
            .field(key::WORKSPACE_USERNAME)
            .update(cx, |input, cx| input.set_value("alex", cx));
    });
    read(&view, cx, "Port 2323");
    assert!(cx.cx.has_pending_prompt());
    view.read_with(cx, |form, cx| {
        assert_eq!(form.proxy_test_target(cx).unwrap(), ("target".into(), 2222))
    });
    apply(cx);
    view.read_with(cx, |form, cx| {
        assert_eq!(form.proxy_test_target(cx).unwrap(), ("target".into(), 2323))
    });
    read(&view, cx, "HostName server.example");
    apply(cx);
    view.read_with(cx, |form, cx| {
        assert_eq!(
            form.proxy_test_target(cx).unwrap(),
            ("server.example".into(), 2323)
        )
    });
}

#[gpui::test]
fn saving_an_imported_jump_preserves_its_identity_file_until_the_host_changes(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx) = form(app, false);
    read(
        &view,
        cx,
        "User alice\nProxyJump gateway\nHost gateway\nHostName Gateway.Example\nUser bob\nIdentityFile work-key",
    );
    view.update(cx, |form, cx| {
        form.fields
            .field(key::COMMON_NAME)
            .update(cx, |input, cx| input.set_value("Work", cx));
        let saved = form.profile(&[], cx).unwrap();
        let rustterm::config::Connection::Ssh(ssh) = saved.connection else {
            panic!("expected an SSH profile");
        };
        assert_eq!(ssh.jump_hosts.len(), 1);
        assert_eq!(
            ssh.jump_hosts[0].identity_file.as_deref(),
            Some(std::path::Path::new("work-key"))
        );
        for address in [
            "bob@other.example",
            "alice@gateway.example",
            "bob@gateway.example:2222",
        ] {
            form.fields
                .field(key::CONNECTIONS_JUMP_HOSTS_COMMA_SEPARATED)
                .update(cx, |input, cx| input.set_value(address, cx));
            let changed = form.ssh_config(&[], cx).unwrap();
            assert!(changed.jump_hosts[0].identity_file.is_none(), "{address}");
        }
    });
}

#[gpui::test]
fn invalid_merged_forwards_leave_all_fields_untouched(app: &mut gpui::TestAppContext) {
    let (view, cx) = form(app, true);
    let before = view.update(cx, |form, cx| {
        let rules = (1024..1056)
            .map(|port| format!("D {port}"))
            .collect::<Vec<_>>()
            .join(";");
        form.forwards = rustterm::config::ssh::parse_forwards(&rules).unwrap();
        form.draft(cx)
    });
    read_config(&view, cx, "User bob\nDynamicForward 1081");
    assert!(!cx.cx.has_pending_prompt());
    view.read_with(cx, |form, cx| {
        assert!(form.ssh_import_error.is_some());
        assert_eq!(form.draft(cx), before);
    });
}

#[gpui::test]
fn an_ssh_import_error_stays_with_the_failed_host(app: &mut gpui::TestAppContext) {
    let (view, cx) = form(app, false);
    for (field, value, visible) in [
        (key::COMMON_NAME, "Office", true),
        (key::WORKSPACE_PORT, "2222", false),
        (key::WORKSPACE_USERNAME, "bob", false),
        (key::WORKSPACE_HOST, "other.example", false),
    ] {
        read_config(&view, cx, "Port invalid");
        assert!(view.read_with(cx, |form, _| form.ssh_import_error.is_some()));
        view.update_in(cx, |form, window, cx| {
            window.activate_window();
            form.fields
                .field(field)
                .read(cx)
                .focus_handle()
                .focus(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input(value);
        cx.run_until_parked();
        view.read_with(cx, |form, cx| {
            assert_eq!(form.fields.get(field, cx), value);
            assert_eq!(form.ssh_import_error.is_some(), visible);
        });
    }
}

#[gpui::test]
fn stale_confirmation_does_not_replace_newer_edits(app: &mut gpui::TestAppContext) {
    let (view, cx) = form(app, true);
    read(&view, cx, "User bob");
    view.update(cx, |form, cx| {
        form.fields
            .field(key::WORKSPACE_USERNAME)
            .update(cx, |edit, cx| edit.set_value("newer", cx));
    });
    apply(cx);
    view.read_with(cx, |form, cx| {
        assert_eq!(form.fields.get(key::WORKSPACE_USERNAME, cx), "newer");
        assert!(form.ssh_import_error.is_some());
    });
}

#[gpui::test]
fn identical_settings_do_not_reset_implicit_fields_or_drafts(app: &mut gpui::TestAppContext) {
    let (view, cx) = form(app, true);
    let before = view.update(cx, |form, cx| {
        form.credentials
            .input
            .update(cx, |edit, cx| edit.set_value("unsaved", cx));
        form.draft(cx)
    });
    read(&view, cx, "User alice");
    assert!(!cx.cx.has_pending_prompt());
    view.read_with(cx, |form, cx| {
        assert_eq!(form.credentials.input.read(cx).value(), "unsaved");
        assert_eq!(form.draft(cx), before);
    });
}

#[gpui::test]
fn cancel_keeps_the_whole_draft_and_never_previews_a_password(app: &mut gpui::TestAppContext) {
    let (view, cx) = form(app, true);
    let before = view.update(cx, |form, cx| {
        form.credentials
            .input
            .update(cx, |edit, cx| edit.set_value("unsaved", cx));
        form.fields
            .field(key::WORKSPACE_PORT)
            .update(cx, |edit, cx| edit.set_value("2222", cx));
        form.draft(cx)
    });
    read(&view, cx, "Port 22\nUser alice");
    let (_, detail) = cx.cx.pending_prompt().expect("review the edited port");
    assert!(detail.contains("2222 → 22"));
    assert!(!detail.contains("alice"));
    assert!(!detail.contains("unsaved"));
    cx.cx.simulate_prompt_answer(tr(key::COMMON_CANCEL));
    cx.run_until_parked();
    view.read_with(cx, |form, cx| {
        assert_eq!(form.draft(cx), before);
        assert_eq!(form.credentials.input.read(cx).value(), "unsaved");
    });
}

#[gpui::test]
fn blank_form_accepts_explicit_host_and_auth_without_confirmation(app: &mut gpui::TestAppContext) {
    let (view, cx) = form(app, false);
    read(
        &view,
        cx,
        "HostName server.test\nPort 2233\nUser bob\nPreferredAuthentications publickey",
    );
    assert!(!cx.cx.has_pending_prompt());
    view.read_with(cx, |form, cx| {
        assert_eq!(form.fields.get(key::WORKSPACE_HOST, cx), "server.test");
        assert_eq!(form.fields.get(key::WORKSPACE_PORT, cx), "2233");
        assert_eq!(form.ssh_auth, SshAuthentication::Agent);
        assert!(form.auto_forward.enabled);
    });
}

fn apply(cx: &mut gpui::VisualTestContext) {
    cx.cx
        .simulate_prompt_answer(tr(key::CONNECTIONS_SSH_IMPORT_APPLY));
    cx.run_until_parked();
}

#[gpui::test]
fn applying_timeout_and_forward_changes_preserves_identity_and_rule_metadata(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx) = form(app, true);
    let original = view.update(cx, |form, cx| {
        form.credentials
            .input
            .update(cx, |edit, cx| edit.set_value("unsaved", cx));
        form.forwards[0].name = "Development".into();
        form.forwards[0].enabled = false;
        form.forwards[0].clone()
    });
    let body = "ServerAliveInterval 30\nLocalForward 1080 example.test:8080\nDynamicForward 1081";
    read(&view, cx, body);
    let (_, detail) = cx.cx.pending_prompt().unwrap();
    assert!(detail.contains("45 → 30"));
    assert!(detail.contains("example.test:8080"));
    apply(cx);
    let after = view.read_with(cx, |form, cx| {
        assert_eq!(form.credentials.input.read(cx).value(), "unsaved");
        assert_eq!(form.fields.get(key::WORKSPACE_USERNAME, cx), "alice");
        assert_eq!(form.fields.get(key::WORKSPACE_PORT, cx), "2202");
        assert_eq!(
            form.fields
                .get(key::WORKSPACE_KEEPALIVE_INTERVAL_SECONDS_0_DISABLES, cx),
            "30"
        );
        assert!(form.auto_forward.enabled);
        assert_eq!(form.forwards.len(), 2);
        assert_eq!(form.forwards[0].id, original.id);
        assert_eq!(form.forwards[0].name, original.name);
        assert!(!form.forwards[0].enabled);
        form.draft(cx)
    });
    read(&view, cx, body);
    assert!(!cx.cx.has_pending_prompt());
    view.read_with(cx, |form, cx| assert_eq!(form.draft(cx), after));
}

#[gpui::test]
fn changing_identity_requires_consent_even_on_a_new_unsaved_connection(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx) = form(app, false);
    view.update(cx, |form, cx| {
        form.fields
            .field(key::WORKSPACE_USERNAME)
            .update(cx, |edit, cx| edit.set_value("alice", cx));
        form.fields
            .field(key::WORKSPACE_PORT)
            .update(cx, |edit, cx| edit.set_value(" 2222 ", cx));
        form.credentials
            .input
            .update(cx, |edit, cx| edit.set_value("unsaved", cx));
    });
    read(&view, cx, "IdentityFile key-%r-%p");
    let (_, detail) = cx.cx.pending_prompt().unwrap();
    assert!(detail.contains("key-alice-2222"));
    assert!(!detail.contains("unsaved"));
    apply(cx);
    view.read_with(cx, |form, cx| {
        assert_eq!(form.ssh_auth, SshAuthentication::PrivateKey);
        assert_eq!(form.fields.get(key::WORKSPACE_PORT, cx), " 2222 ");
        assert_eq!(form.proxy_test_target(cx).unwrap(), ("target".into(), 2222));
        assert_eq!(
            form.fields.get(key::CONNECTIONS_PRIVATE_KEY_PATH, cx),
            "key-alice-2222"
        );
        assert!(form.credentials.input.read(cx).value().is_empty());
    });
}

#[gpui::test]
fn invalid_port_cannot_import_an_identity_for_the_default_port(app: &mut gpui::TestAppContext) {
    let (view, cx) = form(app, false);
    view.update(cx, |form, cx| {
        form.fields
            .field(key::WORKSPACE_PORT)
            .update(cx, |edit, cx| edit.set_value("65536", cx));
    });
    read_config(&view, cx, "User alice\nIdentityFile key-%p");
    assert!(!cx.cx.has_pending_prompt());
    view.read_with(cx, |form, cx| {
        assert!(
            form.fields
                .get(key::CONNECTIONS_PRIVATE_KEY_PATH, cx)
                .is_empty()
        );
        let port = form.fields.field(key::WORKSPACE_PORT).read(cx);
        assert_eq!(port.value(), "65536");
        assert!(port.validation_message().is_some());
    });
}

#[gpui::test]
fn reimporting_the_pasted_endpoint_preserves_the_draft_password(app: &mut gpui::TestAppContext) {
    let (view, cx) = form(app, true);
    view.update(cx, |form, cx| {
        form.fields
            .field(key::WORKSPACE_HOST)
            .update(cx, |edit, cx| edit.set_value(" target ", cx));
        form.fields
            .field(key::WORKSPACE_PORT)
            .update(cx, |edit, cx| edit.set_value(" 2202 ", cx));
        form.credentials
            .input
            .update(cx, |edit, cx| edit.set_value("unsaved", cx));
    });
    read(
        &view,
        cx,
        "HostName target\nPort 2202\nServerAliveInterval 30",
    );
    let (_, detail) = cx.cx.pending_prompt().unwrap();
    assert!(detail.contains("45 → 30"));
    assert!(!detail.contains("target"));
    assert!(!detail.contains("2202"));
    apply(cx);
    view.read_with(cx, |form, cx| {
        assert_eq!(form.fields.get(key::WORKSPACE_HOST, cx), " target ");
        assert_eq!(form.fields.get(key::WORKSPACE_PORT, cx), " 2202 ");
        assert_eq!(form.credentials.input.read(cx).value(), "unsaved");
    });
}

#[gpui::test]
fn explicit_default_port_is_reviewed_but_implicit_publickey_details_stay_intact(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx) = form(app, true);
    view.update(cx, |form, cx| {
        form.ssh_auth = SshAuthentication::Agent;
        form.fields
            .field(key::CONNECTIONS_SSH_AGENT_SOCKET_OPTIONAL)
            .update(cx, |edit, cx| edit.set_value("custom-agent", cx));
    });
    read(&view, cx, "Port 22\nPreferredAuthentications publickey");
    let (_, detail) = cx.cx.pending_prompt().unwrap();
    assert!(detail.contains("2202 → 22"));
    assert!(!detail.contains("custom-agent"));
    apply(cx);
    view.read_with(cx, |form, cx| {
        assert_eq!(form.fields.get(key::WORKSPACE_PORT, cx), "22");
        assert_eq!(
            form.fields
                .get(key::CONNECTIONS_SSH_AGENT_SOCKET_OPTIONAL, cx),
            "custom-agent"
        );
    });
}
