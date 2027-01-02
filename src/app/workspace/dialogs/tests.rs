use super::super::test_support::workspace;
use super::*;
use crate::app::connection_progress::{Attempt, Route};
use crate::app::forms::SettingsSection;
use crate::app::workspace::NoticeSource;
use gpui::{Modifiers, TestAppContext, VisualTestContext, point, size};
use rustterm::config::{AppConfig, Profile, RdpConfig};

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let position = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing {selector}"))
        .center();
    cx.simulate_click(position, Default::default());
    cx.run_until_parked();
}

fn edit_ssh(
    owner: &gpui::Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> gpui::Entity<crate::app::forms::ProfileForm> {
    let form = Workspace::in_test_window(owner, cx, |ws, window, cx| {
        window.activate_window();
        let profile = Profile::ssh(
            "Server",
            rustterm::config::SshConfig {
                host: "host.example".into(),
                username: "user".into(),
                ..Default::default()
            },
        );
        ws.config.profiles.push(profile.clone());
        ws.edit_profile(profile.into(), window, cx);
        match ws.modal_in(window) {
            Some(Modal::Profile { form, .. }) => Some(form.clone()),
            _ => None,
        }
        .expect("SSH connection editor")
    });
    cx.run_until_parked();
    form
}

#[gpui::test]
fn changing_connection_pages_waits_for_the_pasted_host(app: &mut TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    cx.simulate_resize(size(px(940.), px(700.)));
    let form = edit_ssh(&owner, cx);
    let host = form.read_with(cx, |form, cx| {
        form.inputs(cx)
            .into_iter()
            .find(|input| input.read(cx).value() == "host.example")
            .expect("SSH host field")
    });
    cx.update(|window, cx| host.read(cx).focus_handle().focus(window, cx));
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("ctrl-a ctrl-v");
    assert!(host.read_with(cx, |input, _| input.is_pasting()));
    click(cx, i18n_key::CONNECTIONS_ADVANCED_TAB);
    cx.update(|_, cx| copy.publish("build.example".into(), cx));
    cx.run_until_parked();
    host.read_with(cx, |input, _| assert_eq!(input.value(), "build.example"));
    click(cx, i18n_key::CONNECTIONS_ADVANCED_TAB);
    assert!(!form.read_with(cx, |form, cx| form.inputs(cx).contains(&host)));
}

#[gpui::test]
fn route_picker_and_connection_close_one_layer_per_plain_escape(app: &mut TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    cx.simulate_resize(size(px(940.), px(700.)));
    edit_ssh(&owner, cx);
    click(cx, i18n_key::CONNECTIONS_ADVANCED_TAB);
    click(cx, "ssh-tunnel");
    let search = cx.update(|window, cx| window.focused(cx).unwrap());
    for key in ["ctrl-tab", "shift-escape"] {
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        assert!(cx.debug_bounds("profile-picker").is_some(), "{key}");
        cx.update(|window, _| assert!(search.is_focused(window), "{key}"));
    }
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("ctrl-v escape");
    cx.update(|_, cx| copy.publish("late".into(), cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("profile-picker").is_some());
    cx.update(|window, _| assert!(search.is_focused(window)));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("profile-picker").is_none());
    assert!(cx.debug_bounds("ssh-tunnel").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| assert!(ws.primary.ui.dialog.modal.is_none()));
}

fn show_ssh_rules(
    owner: &gpui::Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> gpui::Entity<crate::app::forms::ProfileForm> {
    cx.simulate_resize(size(px(930.), px(650.)));
    let form = edit_ssh(owner, cx);
    click(cx, i18n_key::CONNECTIONS_ADVANCED_TAB);
    form.update_in(cx, |form, _, cx| {
        form.scroll_handle().scroll_to_bottom();
        cx.notify();
    });
    cx.run_until_parked();
    form
}

#[gpui::test]
fn switching_windows_interrupts_a_connection_rule_edit(app: &mut TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    show_ssh_rules(&owner, cx);
    crate::app::interrupt_click(cx, "ssh-add-port");
    assert!(cx.debug_bounds("ssh-add-port").is_some());
    assert!(cx.debug_bounds("port-editor-save").is_none());
    click(cx, "ssh-add-port");
    assert!(cx.debug_bounds("port-editor-save").is_some());
}

#[gpui::test]
fn switching_windows_interrupts_a_dialog_close(app: &mut TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    cx.simulate_resize(size(px(1024.), px(700.)));
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.open_settings(SettingsSection::Appearance, window, cx);
    });
    cx.run_until_parked();
    crate::app::interrupt_click(cx, "settings-cancel");
    assert!(cx.debug_bounds("settings-dialog").is_some());
    cx.deactivate_window();
    let button = cx.debug_bounds("settings-cancel").unwrap().center();
    cx.simulate_mouse_down(button, MouseButton::Left, Modifiers::default());
    cx.update(|window, _| window.activate_window());
    cx.simulate_mouse_up(button, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("settings-dialog").is_none());
}

#[gpui::test]
fn pending_forward_returns_save_test_and_enter_to_the_rule(app: &mut TestAppContext) {
    let (_directory, owner, ref mut cx) = workspace(app, AppConfig::default());
    let form = show_ssh_rules(&owner, cx);
    click(cx, "ssh-add-port");
    cx.simulate_input("Preview");
    let rule_name = form.read_with(cx, |form, cx| {
        form.inputs(cx)
            .into_iter()
            .find(|input| input.read(cx).value() == "Preview")
            .expect("new rule name")
    });
    for submit in ["save", "test", "enter"] {
        click(cx, i18n_key::RDP_CONNECTION);
        match submit {
            "save" => owner.update_in(cx, |ws, window, cx| ws.save_modal(window, cx)),
            "test" => owner.update_in(cx, |ws, window, cx| {
                ws.test_profile(ProbeScope::Destination, window, cx)
            }),
            _ => {
                form.update_in(cx, |form, window, cx| form.focus(window, cx));
                cx.simulate_keystrokes("enter");
            }
        }
        cx.run_until_parked();
        cx.update(|window, cx| {
            let form = form.read(cx);
            assert!(
                form.inputs(cx).contains(&rule_name),
                "{submit} left the pending rule hidden"
            );
            assert!(rule_name.read(cx).focus_handle().is_focused(window));
            assert_eq!(rule_name.read(cx).value(), "Preview");
            assert!(form.test.is_none() && !owner.read(cx).modal_saving);
        });
        assert!(cx.debug_bounds("profile-pending-rule").is_some());
        assert!(cx.debug_bounds("modal-error").is_none());
    }
}

#[gpui::test]
fn releasing_cancel_after_the_destination_test_finishes_keeps_the_result(app: &mut TestAppContext) {
    check_late_cancel(app, ProbeScope::Destination, "test-profile");
}

#[gpui::test]
fn releasing_cancel_after_the_gateway_test_finishes_keeps_the_result(app: &mut TestAppContext) {
    check_late_cancel(app, ProbeScope::Gateway, "test-vpn-gateway");
}

fn check_late_cancel(app: &mut TestAppContext, scope: ProbeScope, selector: &'static str) {
    use crate::app::forms::ProfileTest;
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    cx.simulate_resize(size(px(1024.), px(840.)));
    let form = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        // Leave both endpoints empty so a fresh test only runs local validation.
        ws.edit_profile(ConnectionKind::Ssh.into(), window, cx);
        let Some(Modal::Profile { form, .. }) = ws.modal_in(window) else {
            panic!("expected the SSH editor");
        };
        form.clone()
    });
    cx.run_until_parked();
    if scope == ProbeScope::Gateway {
        click(cx, i18n_key::CONNECTIONS_ADVANCED_TAB);
        click(cx, "ssh-tunnel");
        cx.simulate_input("anyconnect");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
    }
    form.update_in(cx, |form, _, cx| {
        form.test = Some(ProfileTest::new(
            1,
            scope,
            Default::default(),
            gpui::Task::ready(()),
            Attempt::start(Route::direct(form.kind), cx).1,
        ));
        cx.notify();
    });
    cx.run_until_parked();
    let point = cx.debug_bounds(selector).unwrap().center();
    cx.simulate_mouse_down(point, MouseButton::Left, Default::default());
    form.update_in(cx, |form, _, cx| {
        form.test.as_mut().unwrap().finish(
            Err("offline".to_owned().into()),
            std::time::Duration::from_millis(10),
        );
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds(selector).unwrap().contains(&point));
    cx.simulate_mouse_up(point, MouseButton::Left, Default::default());
    cx.run_until_parked();
    assert!(form.read_with(cx, |form, _| {
        form.test.as_ref().is_some_and(ProfileTest::failed)
    }));
    click(cx, selector);
    assert!(form.read_with(cx, |form, _| form.test.is_none()));
}

#[gpui::test]
fn ssh_editor_draft_keeps_probes_across_organization_changes(app: &mut TestAppContext) {
    use crate::app::forms::ProfileTest;
    use rustterm::connection_probe::{ProbeKind, ProbeOutcome};
    use tokio_util::sync::CancellationToken;

    let group = rustterm::config::Group::new("Team");
    let config = AppConfig {
        groups: vec![group.clone()],
        ..Default::default()
    };
    let (_directory, owner, ref mut cx) = workspace(app, config);
    cx.simulate_resize(size(px(1024.), px(780.)));
    let form = edit_ssh(&owner, cx);
    let start = |cx: &mut VisualTestContext| {
        let token = CancellationToken::new();
        form.update_in(cx, |form, _, cx| {
            form.test = Some(ProfileTest::new(
                1,
                ProbeScope::Destination,
                token.clone(),
                gpui::Task::ready(()),
                Attempt::start(Route::direct(form.kind), cx).1,
            ));
            cx.notify();
        });
        token
    };
    let token = start(cx);
    let inputs = form.read_with(cx, |form, cx| form.inputs(cx));
    cx.update(|window, cx| {
        inputs
            .last()
            .unwrap()
            .read(cx)
            .focus_handle()
            .focus(window, cx)
    });
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Renamed");
    cx.run_until_parked();
    assert!(
        !token.is_cancelled(),
        "renaming cancelled the running probe"
    );
    form.update_in(cx, |form, _, cx| {
        assert_eq!(form.profile(&[], cx).unwrap().name, "Renamed");
        form.test.as_mut().unwrap().finish(
            Ok(ProbeOutcome {
                kind: ProbeKind::Authenticated,
                server: None,
            }),
            std::time::Duration::from_millis(10),
        );
        form.scroll_handle().scroll_to_bottom();
        cx.notify();
    });
    cx.run_until_parked();
    let trigger = cx.debug_bounds("profile-group").unwrap();
    cx.simulate_click(trigger.center(), Default::default());
    cx.simulate_input("Team");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    form.read_with(cx, |form, cx| {
        assert_eq!(form.profile(&[], cx).unwrap().group, Some(group.id));
        assert!(form.is_dirty(cx));
        assert!(
            form.test
                .as_ref()
                .is_some_and(|test| !test.is_running() && !test.failed())
        );
    });
    cx.update(|window, cx| inputs[0].read(cx).focus_handle().focus(window, cx));
    cx.simulate_input("x");
    cx.run_until_parked();
    assert!(
        token.is_cancelled(),
        "host edits must invalidate the result"
    );
    let token = start(cx);
    cx.update(|window, cx| inputs[3].read(cx).focus_handle().focus(window, cx));
    cx.simulate_input("x");
    cx.run_until_parked();
    assert!(token.is_cancelled(), "password edits must cancel the probe");
}

#[gpui::test]
fn ssh_editor_draft_keeps_position_after_continue_editing(app: &mut TestAppContext) {
    check_resume_editing(app, false);
}

#[gpui::test]
fn ssh_editor_draft_keeps_position_after_write_failure(app: &mut TestAppContext) {
    check_resume_editing(app, true);
}

fn check_resume_editing(app: &mut TestAppContext, fail_save: bool) {
    let (directory, owner, ref mut cx) = workspace(app, AppConfig::default());
    cx.simulate_resize(size(px(760.), px(430.)));
    let form = edit_ssh(&owner, cx);
    let (name, scroll) = form.update_in(cx, |form, window, cx| {
        let name = form.inputs(cx).pop().unwrap();
        name.read(cx).focus_handle().focus(window, cx);
        (name, form.scroll_handle())
    });
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Server name");
    cx.simulate_keystrokes("ctrl-a");
    cx.run_until_parked();
    let offset = scroll.offset();
    assert!(offset.y < px(0.));
    if fail_save {
        let blocked = directory.path().join("file-not-directory");
        std::fs::write(&blocked, []).unwrap();
        owner.update_in(cx, |ws, window, cx| {
            ws.paths.config = blocked;
            ws.save_modal(window, cx);
        });
        cx.run_until_parked();
        assert!(owner.read_with(cx, |ws, _| ws.config_writer.failed()));
    } else {
        cx.simulate_keystrokes("escape");
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer(tr(i18n_key::WORKSPACE_KEEP_EDITING));
        cx.run_until_parked();
    }
    cx.update(|window, cx| {
        assert!(name.read(cx).focus_handle().is_focused(window));
        assert_eq!(name.read(cx).selected_text(), Some("Server name"));
        if !fail_save {
            assert_eq!(scroll.offset(), offset);
        }
    });
    cx.simulate_input("Revised");
    name.read_with(cx, |input, _| assert_eq!(input.value(), "Revised"));
}

fn save_trusted_gateway(path: &std::path::Path, ports: &[u16]) -> String {
    use russh::keys::{Algorithm, PrivateKey};
    use rustterm::config::KnownHosts;
    let mut hosts = KnownHosts::default();
    for &port in ports {
        let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        hosts
            .trust(
                "gateway.example",
                port,
                "ssh-ed25519",
                &key.public_key().to_openssh().unwrap(),
            )
            .unwrap();
    }
    hosts.save(path).unwrap();
    hosts.entries().last().unwrap().keys[0]
        .fingerprint()
        .unwrap()
}

#[gpui::test]
fn removing_a_trusted_host_keeps_the_list_at_the_reviewed_position(app: &mut TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    let path = owner.read_with(cx, |ws, _| ws.path.join("known_hosts.toml"));
    save_trusted_gateway(&path, &(2200..2224).collect::<Vec<_>>());
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.open_trust(window, cx);
    });
    cx.run_until_parked();
    let position = cx.debug_bounds("trust-host-0").unwrap().center();
    cx.simulate_mouse_move(position, None, Default::default());
    for _ in 0..12 {
        cx.simulate_event(gpui::ScrollEvent {
            position,
            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-180.))),
            ..Default::default()
        });
    }
    cx.run_until_parked();
    click(cx, "trust-remove-23");
    cx.simulate_prompt_answer(tr(i18n_key::WORKSPACE_REMOVE_TRUST));
    cx.run_until_parked();
    assert!(cx.debug_bounds("trust-host-23").is_none());
    assert!(
        cx.debug_bounds("trust-host-22").is_some(),
        "scrolled back to the start"
    );
}

#[gpui::test]
fn trust_removal_reloads_a_key_changed_while_confirming_without_removing_it(
    app: &mut TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    let path = owner.read_with(cx, |ws, _| ws.path.join("known_hosts.toml"));
    let old = save_trusted_gateway(&path, &[22]);
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.open_trust(window, cx);
    });
    cx.run_until_parked();
    click(cx, "trust-remove-0");
    let new = save_trusted_gateway(&path, &[22]);
    assert_ne!(old, new);
    cx.simulate_prompt_answer(tr(i18n_key::WORKSPACE_REMOVE_TRUST));
    cx.run_until_parked();
    assert!(cx.debug_bounds("modal-error").is_some());
    assert_eq!(
        rustterm::config::KnownHosts::load(&path).unwrap().entries()[0].keys[0]
            .fingerprint()
            .unwrap(),
        new
    );
    click(cx, "trust-copy-0-0");
    let copied = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.read_text(cx));
    assert_eq!(copied.as_deref(), Some(new.as_str()));
}

#[gpui::test]
fn trust_filter_clear_keeps_composition_and_undo_restores_the_matching_host(
    app: &mut TestAppContext,
) {
    use gpui::EntityInputHandler;
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    let path = owner.read_with(cx, |ws, _| ws.path.join("known_hosts.toml"));
    let expected = save_trusted_gateway(&path, &[22, 2222]);
    let filter = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.open_trust(window, cx);
        ws.ui_for(window).dialog.initial_input(cx).unwrap()
    });
    cx.run_until_parked();
    cx.simulate_input("gateway ");
    filter.update_in(cx, |input, window, cx| {
        input.replace_and_mark_text_in_range(None, "22", None, window, cx);
    });
    cx.run_until_parked();
    click(cx, "clear-trust-filter");
    assert!(filter.read_with(cx, |input, _| input.is_composing()));
    click(cx, "trust-remove-0");
    assert!(
        !cx.has_pending_prompt(),
        "a pending edit cannot confirm the previous result"
    );
    assert!(filter.read_with(cx, |input, _| input.is_composing()));
    cx.simulate_keystrokes("escape");
    cx.simulate_input("2222");
    cx.run_until_parked();
    for mouse in [true, false] {
        assert!(cx.debug_bounds("trust-host-1").is_none());
        if mouse {
            click(cx, "clear-trust-filter");
        } else {
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
        }
        assert!(cx.debug_bounds("trust-host-1").is_some());
        cx.simulate_keystrokes("ctrl-z");
        cx.run_until_parked();
        assert!(cx.debug_bounds("trust-host-1").is_none());
        click(cx, "trust-copy-0-0");
        let copied =
            cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.read_text(cx));
        assert_eq!(copied.as_deref(), Some(expected.as_str()));
    }
}

#[gpui::test]
fn trust_search_distinguishes_ports_and_copies_only_the_selected_fingerprint(
    app: &mut TestAppContext,
) {
    use rustterm::config::KnownHosts;
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    cx.simulate_resize(size(px(510.), px(420.)));
    let path = owner.read_with(cx, |ws, _| ws.path.join("known_hosts.toml"));
    let expected = save_trusted_gateway(&path, &[22, 2222]);
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.open_trust(window, cx);
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("trust-filter").is_some(),
        "trusted hosts need a filter"
    );
    cx.simulate_input("GATEWAY 2222");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("modal-error").is_none());
    assert!(cx.debug_bounds("trust-host-1").is_none());
    click(cx, "trust-copy-0-0");
    let copied = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.read_text(cx));
    assert_eq!(copied.as_deref(), Some(expected.as_str()));
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("missing");
    cx.run_until_parked();
    assert!(cx.debug_bounds("trust-no-results").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("trust-host-1").is_some());
    cx.simulate_input(&expected);
    cx.run_until_parked();
    click(cx, "trust-remove-0");
    cx.simulate_prompt_answer(tr(i18n_key::COMMON_CANCEL));
    cx.run_until_parked();
    assert_eq!(KnownHosts::load(&path).unwrap().entries().len(), 2);
    click(cx, "trust-remove-0");
    cx.simulate_prompt_answer(tr(i18n_key::WORKSPACE_REMOVE_TRUST));
    cx.run_until_parked();
    let remaining = KnownHosts::load(&path).unwrap();
    assert_eq!(remaining.entries().len(), 1);
    assert_eq!(remaining.entries()[0].port, 22);
    assert!(cx.debug_bounds("trust-no-results").is_some());
    cx.simulate_keystrokes("escape escape");
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| assert!(ws.primary.ui.dialog.modal.is_none()));
}

#[gpui::test]
fn about_dialog_fits_a_small_window_without_scrolling(app: &mut TestAppContext) {
    use crate::app::workspace::menus::MenuAction;
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    cx.simulate_resize(size(px(480.), px(360.)));
    owner.update_in(cx, |ws, window, cx| {
        ws.menu_action(MenuAction::Help, window, cx)
    });
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, _| {
        assert!(matches!(ws.modal_in(window), Some(Modal::Help)));
        assert_eq!(ws.ui_for(window).dialog.scroll.max_offset().y, px(0.));
    });
    cx.simulate_keystrokes("escape");
    owner.update_in(cx, |ws, window, _| assert!(ws.modal_in(window).is_none()));
}

#[gpui::test]
fn workspace_notice_does_not_become_an_authentication_error(app: &mut TestAppContext) {
    let (_directory, workspace, ref mut cx) = workspace(app, AppConfig::default());
    let message = rustterm::i18n::Message::new(i18n_key::UPDATES_BUSY_EXIT);
    workspace.update_in(cx, |ws, window, cx| {
        ws.notices.report(NoticeSource::Workspace, message.clone());
        ws.open_profile(
            Profile::rdp("Desktop", RdpConfig::default()),
            None,
            window,
            cx,
        );
    });
    assert!(cx.debug_bounds("connection-auth-dialog").is_some());
    assert!(cx.debug_bounds("modal-error").is_none());
    workspace.update_in(cx, |ws, window, cx| {
        ws.request_leave_modal(LeaveAction::CloseModal, window, cx);
        assert_eq!(ws.notices.latest().cloned(), Some(message));
    });
}

#[gpui::test]
fn showing_and_dismissing_a_global_error_never_resizes_the_session(app: &mut TestAppContext) {
    let (_directory, workspace, ref mut cx) = workspace(app, AppConfig::default());
    cx.simulate_resize(size(px(760.), px(520.)));
    cx.run_until_parked();
    let size = workspace.read_with(cx, |ws, _| ws.primary.ui.area);
    let text = "Configuration save failed\n".repeat(10);
    workspace.update_in(cx, |ws, _, cx| {
        ws.notices.report(
            NoticeSource::Workspace,
            rustterm::i18n::Message::from_error(text),
        );
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(workspace.read_with(cx, |ws, _| ws.primary.ui.area), size);
    let close = cx.debug_bounds("dismiss-workspace-error").unwrap();
    cx.simulate_click(close.center(), Modifiers::default());
    cx.run_until_parked();
    workspace.read_with(cx, |ws, _| {
        assert!(ws.notices.latest().is_none());
        assert_eq!(ws.primary.ui.area, size);
    });
}

#[gpui::test]
fn dismissing_the_workspace_banner_keeps_the_failed_save_retry(app: &mut TestAppContext) {
    let (_directory, workspace, ref mut cx) = workspace(app, AppConfig::default());
    let failure = workspace.update_in(cx, |ws, _, cx| {
        let failure = ws.record_save_failure(rustterm::i18n::Message::from_error("write failed"));
        cx.notify();
        failure
    });
    let close = cx.debug_bounds("dismiss-workspace-error").unwrap();
    cx.simulate_click(close.center(), Modifiers::default());
    cx.update(|_, cx| {
        let ws = workspace.read(cx);
        assert!(ws.notices.latest().is_none());
        assert!(ws.config_writer.failed());
        assert_eq!(ws.config_writer.error(), Some(&failure));
    });
}

#[gpui::test]
fn a_late_lock_password_failure_does_not_reach_a_reopened_dialog(app: &mut TestAppContext) {
    let (_directory, workspace, ref mut cx) = workspace(app, AppConfig::default());
    workspace.update_in(cx, |ws, window, cx| {
        ws.open_settings(SettingsSection::Sync, window, cx);
        let generation = ws.modal_generation;
        ws.dismiss_modal(cx);
        ws.open_settings(SettingsSection::General, window, cx);
        ws.reject_lock_change(
            generation,
            super::super::locking::LockChangeError::IncorrectPassword,
            i18n_key::SETTINGS_CURRENT_LOCK_PASSWORD,
            window,
            cx,
        );
        assert!(ws.primary.ui.dialog.error.is_none());
    });
}

#[gpui::test]
fn successful_save_only_clears_its_own_errors(app: &mut TestAppContext) {
    let (_directory, workspace, ref mut cx) = workspace(app, AppConfig::default());
    workspace.update_in(cx, |ws, _, _| {
        let failure = rustterm::i18n::Message::from_error("write failed");
        ws.primary.ui.dialog.error = Some(ws.record_save_failure(failure));
        ws.notices
            .report(NoticeSource::Workspace, i18n_key::UPDATES_BUSY_EXIT.into());
        ws.clear_save_failure();
        assert!(ws.primary.ui.dialog.error.is_none());
        assert_eq!(
            ws.notices.latest().cloned(),
            Some(i18n_key::UPDATES_BUSY_EXIT.into())
        );
    });
}

#[gpui::test]
fn group_validation_stays_in_the_editor(app: &mut TestAppContext) {
    let (_directory, workspace, ref mut cx) = workspace(app, AppConfig::default());
    let name = workspace.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.edit_group(None, None, window, cx);
        ws.primary.ui.dialog.inputs(cx)[0].clone()
    });
    cx.run_until_parked();
    workspace.update_in(cx, |ws, window, cx| {
        ws.primary.ui.dialog.save.focus(window, cx);
        ws.save_modal(window, cx);
    });
    cx.update(|window, cx| {
        assert!(workspace.read(cx).notices.latest().is_none());
        assert!(name.read(cx).focus_handle().is_focused(window));
    });
    assert!(cx.debug_bounds("input-validation-error").is_some());
    cx.simulate_input("Operations");
    cx.run_until_parked();
    cx.update(|_, cx| assert_eq!(name.read(cx).value(), "Operations"));
    assert!(cx.debug_bounds("input-validation-error").is_none());
    assert!(cx.debug_bounds("modal-error").is_none());
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    workspace.read_with(cx, |ws, _| {
        assert!(ws.primary.ui.dialog.modal.is_none());
        assert_eq!(ws.config.groups[0].name, "Operations");
    });
}

#[gpui::test]
fn closing_a_pending_repository_draft_does_not_silently_discard_or_connect(
    app: &mut TestAppContext,
) {
    let (_directory, workspace, ref mut cx) = workspace(app, AppConfig::default());
    let repository = workspace.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.config.app_lock.password_hash = Some("configured".into());
        ws.open_settings(SettingsSection::Sync, window, cx);
        let repository = ws.primary.ui.dialog.inputs(cx)[0].clone();
        repository.read(cx).focus_handle().focus(window, cx);
        repository
    });
    cx.run_until_parked();
    cx.simulate_input("git@example.invalid:personal.gix");
    cx.simulate_keystrokes("shift-left");
    cx.run_until_parked();
    click(cx, "settings-cancel");
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer(tr(i18n_key::WORKSPACE_KEEP_EDITING));
    cx.run_until_parked();
    cx.simulate_keystrokes("t");
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert_eq!(
            repository.read(cx).value(),
            "git@example.invalid:personal.git"
        );
        assert!(!workspace.read(cx).modal_submit_enabled(window, cx));
        assert!(workspace.read(cx).git_sync.session.is_none());
    });
    workspace.update_in(cx, |ws, window, cx| {
        ws.request_leave_modal(LeaveAction::CloseModal, window, cx);
    });
    cx.simulate_prompt_answer(tr(i18n_key::WORKSPACE_DISCARD_CHANGES));
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert!(workspace.read(cx).primary.ui.dialog.modal.is_none());
        assert!(workspace.read(cx).git_sync.session.is_none());
    });
}

#[gpui::test]
fn an_incorrect_current_password_returns_to_its_input(app: &mut TestAppContext) {
    let (_directory, workspace, ref mut cx) = workspace(app, AppConfig::default());
    workspace.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.config.app_lock.password_hash =
            Some(rustterm::app_lock::create("example password").unwrap());
        ws.open_settings(SettingsSection::Security, window, cx);
    });
    let toggle = cx.debug_bounds("enable-app-lock").unwrap();
    cx.simulate_click(toggle.center(), Default::default());
    cx.simulate_input("wrong password");
    let current = workspace.update_in(cx, |ws, window, cx| {
        let input = ws.primary.ui.dialog.inputs(cx)[0].clone();
        ws.save_modal(window, cx);
        input
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert!(workspace.read(cx).config.app_lock.password_hash.is_some());
        assert!(workspace.read(cx).primary.ui.dialog.error.is_none());
        assert!(current.read(cx).focus_handle().is_focused(window));
        assert_eq!(
            current.read(cx).validation_message(),
            Some(&i18n_key::SETTINGS_INCORRECT_LOCK_PASSWORD.into())
        );
    });
}

fn open_sync_settings(
    workspace: &gpui::Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> (gpui::Entity<TextInput>, gpui::Entity<TextInput>) {
    cx.simulate_resize(size(px(1080.), px(840.)));
    workspace.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.config.app_lock.password_hash =
            Some(rustterm::app_lock::create("example password").unwrap());
        ws.paths.save_config(&ws.config).unwrap();
        ws.open_settings(SettingsSection::Sync, window, cx);
        let inputs = ws.primary.ui.dialog.inputs(cx);
        (inputs[0].clone(), inputs[1].clone())
    })
}

#[gpui::test]
fn a_cancelled_paste_cannot_replace_a_sync_address(app: &mut TestAppContext) {
    let (_directory, workspace, ref mut cx) = workspace(app, AppConfig::default());
    let (repository, _) = open_sync_settings(&workspace, cx);
    click(cx, "sync-address-input");
    cx.simulate_input("repository");
    for action in ["caret", "escape"] {
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        assert!(repository.read_with(cx, |field, _| field.is_pasting()));
        if action == "caret" {
            click(cx, "sync-address-input");
        } else {
            cx.simulate_keystrokes("escape");
        }
        cx.update(|_, cx| copy.publish("late".into(), cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("sync-address-input").is_some());
        repository.read_with(cx, |field, _| assert_eq!(field.value(), "repository"));
    }
}

#[gpui::test]
fn sync_rejects_a_wrong_device_password_in_place_and_keeps_the_repository(
    app: &mut TestAppContext,
) {
    let (directory, workspace, ref mut cx) = workspace(app, AppConfig::default());
    let address = directory.path().join("repository").display().to_string();
    let (repository, password) = open_sync_settings(&workspace, cx);
    click(cx, "sync-address-input");
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("ctrl-v");
    click(cx, "sync-password-input");
    let target = cx.debug_bounds("sync-password-input").unwrap().center();
    cx.simulate_mouse_down(target, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(target, MouseButton::Right, Modifiers::none());
    cx.update(|_, cx| copy.publish(address.clone(), cx));
    cx.run_until_parked();
    cx.update(|_, cx| assert_eq!(repository.read(cx).value(), address));
    click(cx, "sync-password-input");
    cx.simulate_input("wrong password");
    cx.update(|_, cx| assert_eq!(password.read(cx).value(), "wrong password"));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.update(|window, cx| {
        let ws = workspace.read(cx);
        assert!(!ws.git_sync.busy);
        assert!(ws.git_sync.session.is_none());
        assert_eq!(repository.read(cx).value(), address);
        assert!(ws.primary.ui.dialog.error.is_none());
        assert!(password.read(cx).value().is_empty());
        assert_eq!(
            password.read(cx).validation_message(),
            Some(&i18n_key::SETTINGS_INCORRECT_LOCK_PASSWORD.into())
        );
        assert!(password.read(cx).focus_handle().is_focused(window));
    });
    cx.simulate_input("retry");
    cx.update(|_, cx| assert!(password.read(cx).validation_message().is_none()));
}

#[gpui::test]
fn setting_up_a_lock_from_sync_returns_to_an_empty_repository_form(app: &mut TestAppContext) {
    let (_directory, workspace, ref mut cx) = workspace(app, AppConfig::default());
    workspace.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.open_settings(SettingsSection::Sync, window, cx);
    });
    let setup = cx.debug_bounds("sync-configure-lock").unwrap();
    cx.simulate_click(setup.center(), Modifiers::default());
    cx.simulate_input("example password");
    let confirm = workspace.update_in(cx, |ws, window, cx| {
        let inputs = ws.primary.ui.dialog.inputs(cx);
        assert_eq!(inputs[0].read(cx).value(), "example password");
        ws.save_modal(window, cx);
        inputs[1].clone()
    });
    cx.update(|window, cx| {
        assert!(confirm.read(cx).focus_handle().is_focused(window));
        assert_eq!(
            confirm.read(cx).validation_message(),
            Some(&i18n_key::SETTINGS_THE_NEW_PASSWORDS_DO_NOT_MATCH.into())
        );
    });
    cx.simulate_input("example password");
    workspace.update_in(cx, |ws, window, cx| ws.save_modal(window, cx));
    cx.run_until_parked();
    cx.update(|_, cx| {
        let ws = workspace.read(cx);
        assert!(ws.config.app_lock.password_hash.is_some());
        assert!(!ws.modal_dirty(cx));
        assert!(
            matches!(&ws.primary.ui.dialog.modal, Some(Modal::Settings(form)) if form.read(cx).git_sync_selected())
        );
        let inputs = ws.primary.ui.dialog.inputs(cx);
        assert_eq!(inputs.len(), 2);
        assert!(inputs.iter().all(|field| field.read(cx).value().is_empty()));
        assert!(ws.git_sync.session.is_none());
    });
}

#[gpui::test]
fn saving_preferences_from_sync_returns_to_the_sync_page(app: &mut TestAppContext) {
    let (_directory, workspace, ref mut cx) = workspace(app, AppConfig::default());
    workspace.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.open_settings(SettingsSection::General, window, cx);
    });
    let restore = cx.debug_bounds("restore-workspace").unwrap();
    cx.simulate_click(restore.center(), Modifiers::default());
    workspace.update_in(cx, |ws, window, cx| {
        assert!(ws.modal_dirty(cx));
        ws.open_settings(SettingsSection::Sync, window, cx);
        ws.save_modal(window, cx);
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let ws = workspace.read(cx);
        assert!(!ws.config.settings.restore_workspace);
        assert!(!ws.modal_dirty(cx));
        assert!(
            matches!(&ws.primary.ui.dialog.modal, Some(Modal::Settings(form)) if form.read(cx).git_sync_selected())
        );
        assert!(ws.git_sync.session.is_none());
    });
}

#[gpui::test]
fn connection_footer_distinguishes_renaming_from_changes_to_a_live_desktop(
    app: &mut TestAppContext,
) {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let config = RdpConfig {
        host: "127.0.0.1".into(),
        port: listener.local_addr().unwrap().port(),
        username: "user".into(),
        ..Default::default()
    };
    let profile = Profile::rdp("Desktop", config.clone());
    let (_directory, workspace, ref mut cx) = workspace(app, AppConfig::default());
    cx.simulate_resize(size(px(1024.), px(700.)));
    workspace.update_in(cx, |ws, window, cx| {
        window.activate_window();
        let slot = ws.reserve_pane(None, None);
        ws.add_rdp(
            profile.clone(),
            crate::app::rdp_view::RdpLaunch {
                reconnect: None,
                config,
                ssh: None,
                view: None,
                secret: rustterm::config::Secret::new(String::new()).into(),
            },
            slot,
            window,
            cx,
        );
        ws.edit_profile(profile.into(), window, cx);
    });
    assert!(cx.debug_bounds("profile-unsaved").is_none());
    assert!(cx.debug_bounds("profile-next-connection").is_none());
    let inputs = workspace.read_with(cx, |ws, cx| ws.primary.ui.dialog.inputs(cx));
    let update = |input: &gpui::Entity<crate::app::text_input::TextInput>,
                  text: &str,
                  cx: &mut VisualTestContext| {
        cx.update(|_, cx| input.update(cx, |input, cx| input.set_value(text, cx)));
        cx.run_until_parked();
    };
    update(inputs.last().unwrap(), "Renamed", cx);
    assert!(cx.debug_bounds("profile-unsaved").is_some());
    assert!(cx.debug_bounds("profile-next-connection").is_none());
    update(&inputs[0], "new.example", cx);
    assert!(cx.debug_bounds("profile-next-connection").is_some());
    update(&inputs[0], "127.0.0.1", cx);
    assert!(cx.debug_bounds("profile-next-connection").is_none());
    assert!(cx.debug_bounds("profile-unsaved").is_some());
}

#[gpui::test]
fn shortcut_search_enter_and_escape_stay_inside_the_settings_dialog(app: &mut TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    cx.simulate_resize(size(px(560.), px(440.)));
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.open_settings(SettingsSection::Shortcuts, window, cx);
    });
    cx.run_until_parked();
    let filter = cx.debug_bounds("shortcut-filter").unwrap();
    let dialog = cx.debug_bounds("settings-dialog").unwrap();
    assert!(filter.size.width >= px(160.) && filter.right() <= dialog.right());
    cx.simulate_click(filter.center(), Default::default());
    cx.simulate_input("ctrl shift r");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let query = owner.read_with(cx, |ws, cx| ws.primary.ui.dialog.inputs(cx)[0].clone());
    query.read_with(cx, |input, _| assert_eq!(input.value(), "ctrl shift r"));
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("ctrl-a ctrl-v");
    assert!(query.read_with(cx, |input, _| input.is_pasting()));
    cx.simulate_keystrokes("escape");
    cx.update(|_, cx| copy.publish("ctrl shift b".into(), cx));
    cx.run_until_parked();
    query.read_with(cx, |input, _| {
        assert!(!input.is_pasting());
        assert_eq!(input.value(), "ctrl shift r");
        assert_eq!(input.selected_text(), Some("ctrl shift r"));
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        assert!(matches!(ws.modal_in(window), Some(Modal::Settings(_))));
        assert!(query.read(cx).value().is_empty());
        assert!(!ws.modal_dirty(cx));
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| assert!(ws.primary.ui.dialog.modal.is_none()));
}

#[gpui::test]
fn dismissing_a_field_menu_does_not_close_the_settings_dialog(app: &mut TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    cx.simulate_resize(size(px(1024.), px(700.)));
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.open_settings(SettingsSection::Shortcuts, window, cx);
    });
    cx.run_until_parked();
    let filter = cx.debug_bounds("shortcut-filter").unwrap().center();
    cx.simulate_mouse_down(filter, gpui::MouseButton::Right, Default::default());
    cx.simulate_mouse_up(filter, gpui::MouseButton::Right, Default::default());
    cx.run_until_parked();
    let close = cx.debug_bounds("settings-cancel").unwrap().center();
    assert!(
        !cx.debug_bounds("input-edit-paste")
            .unwrap()
            .contains(&close)
    );
    cx.simulate_click(close, Default::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("input-edit-paste").is_none());
    assert!(cx.debug_bounds("settings-dialog").is_some());
    cx.simulate_click(close, Default::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("settings-dialog").is_none());
}

#[gpui::test]
fn pending_settings_paste_stays_in_its_field_until_the_new_value_arrives(app: &mut TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    cx.simulate_resize(size(px(1024.), px(700.)));
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.open_settings(SettingsSection::Appearance, window, cx);
    });
    cx.run_until_parked();
    let font = owner.read_with(cx, |ws, cx| ws.primary.ui.dialog.inputs(cx)[0].clone());
    for (key, value) in [
        ("tab", "Example Mono"),
        ("shift-tab", "Other Mono"),
        ("save", "Last Mono"),
        ("section", "Another Mono"),
    ] {
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        assert!(font.read_with(cx, |input, _| input.is_pasting()));
        match key {
            "section" => click(cx, i18n_key::CONNECTIONS_GENERAL),
            "save" => click(cx, "settings-save"),
            _ => cx.simulate_keystrokes(key),
        }
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("settings-dialog").is_some(),
            "{key} submitted stale settings"
        );
        cx.update(|_, cx| copy.publish(value.into(), cx));
        cx.run_until_parked();
        font.read_with(cx, |input, _| {
            assert_eq!(input.value(), value, "{key} discarded the paste")
        });
    }
    cx.simulate_keystrokes("tab");
    cx.update(|window, cx| assert!(!font.read(cx).focus_handle().is_focused(window)));
}

#[gpui::test]
fn a_held_space_cannot_save_settings_after_switching_windows_or_pressing_cancel(
    app: &mut TestAppContext,
) {
    let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
    cx.simulate_resize(size(px(1024.), px(700.)));
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.open_settings(SettingsSection::Appearance, window, cx);
    });
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Example Mono");
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        ws.primary.ui.dialog.save.focus(window, cx)
    });
    cx.simulate_keystrokes("space");
    crate::app::switch_windows(cx);
    crate::app::repeat_key(cx, "space");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("space").unwrap(),
    });
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| assert!(!ws.modal_saving && ws.modal_dirty(cx)));
    crate::app::interrupt_space_with_click(cx, "settings-cancel");
    assert!(cx.has_pending_prompt());
    owner.read_with(cx, |ws, cx| assert!(!ws.modal_saving && ws.modal_dirty(cx)));
}

#[gpui::test]
fn settings_footer_tracks_edits_and_keeps_save_retries_available(app: &mut TestAppContext) {
    let (_directory, workspace, ref mut cx) = workspace(app, AppConfig::default());
    cx.simulate_resize(size(px(1024.), px(700.)));
    workspace.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.open_settings(SettingsSection::Appearance, window, cx);
    });
    let dialog = cx.debug_bounds("settings-dialog").unwrap();
    let close = cx.debug_bounds("settings-cancel").unwrap();
    assert!(dialog.right() - close.right() < px(30.));
    let original = cx.update(|_, cx| {
        workspace.read(cx).primary.ui.dialog.inputs(cx)[0]
            .read(cx)
            .value()
            .to_owned()
    });
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Example Mono");
    cx.run_until_parked();
    let cancel = cx.debug_bounds("settings-cancel").unwrap();
    assert!(cancel.right() < close.left());
    assert!(cx.debug_bounds("dirty-connections-appearance").is_some());
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input(&original);
    cx.run_until_parked();
    assert_eq!(cx.debug_bounds("settings-cancel"), Some(close));
    workspace.update_in(cx, |ws, _, cx| {
        ws.record_save_failure(rustterm::i18n::Message::from_error("write failed"));
        cx.notify();
    });
    assert!(cx.debug_bounds("settings-cancel").unwrap().right() < close.left());
}

#[gpui::test]
fn saving_from_another_page_reveals_and_focuses_the_invalid_setting(app: &mut TestAppContext) {
    let (_directory, workspace, ref mut cx) = workspace(app, AppConfig::default());
    cx.simulate_resize(size(px(740.), px(520.)));
    let budget = workspace.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.open_settings(SettingsSection::Terminal, window, cx);
        let budget = ws.primary.ui.dialog.inputs(cx).last().unwrap().clone();
        budget.update(cx, |input, cx| input.set_value("1", cx));
        ws.open_settings(SettingsSection::Updates, window, cx);
        budget
    });
    workspace.update_in(cx, |ws, window, cx| ws.save_modal(window, cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("modal-error").is_none());
    let error = cx.debug_bounds("input-validation-error").unwrap();
    let previous_height = cx.update(|window, cx| {
        let Some(Modal::Settings(form)) = &workspace.read(cx).primary.ui.dialog.modal else {
            panic!("the settings draft must remain open");
        };
        let scroll = form.read(cx).scroll_handle();
        let page = scroll.bounds();
        assert!(budget.read(cx).focus_handle().is_focused(window));
        assert!(error.top() >= page.top() && error.bottom() <= page.bottom());
        scroll.max_offset().y
    });
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("512");
    cx.run_until_parked();
    cx.update(|_, cx| {
        let Some(Modal::Settings(form)) = &workspace.read(cx).primary.ui.dialog.modal else {
            panic!("correcting the budget must not close settings");
        };
        assert_eq!(budget.read(cx).value(), "512");
        assert!(budget.read(cx).validation_message().is_none());
        assert!(form.read(cx).scroll_handle().max_offset().y < previous_height);
        assert!(!workspace.read(cx).modal_dirty(cx));
    });
}

#[gpui::test]
fn settings_drag_stays_in_the_window_and_resets_on_reopen(app: &mut TestAppContext) {
    let (_directory, workspace, ref mut cx) = workspace(app, AppConfig::default());
    let viewport = size(px(1320.), px(900.));
    cx.simulate_resize(viewport);
    let open = |cx: &mut VisualTestContext| {
        workspace.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.open_settings(SettingsSection::General, window, cx)
        });
        cx.run_until_parked();
    };
    open(cx);
    let original = cx.debug_bounds("settings-dialog").unwrap();
    let start = cx.debug_bounds("settings-title").unwrap().center();
    let delta = point(px(80.), px(54.));
    let modifiers = Modifiers::default();
    cx.simulate_mouse_down(start, MouseButton::Left, modifiers);
    cx.simulate_mouse_move(start + delta, MouseButton::Left, modifiers);
    let moved = cx.debug_bounds("settings-dialog").unwrap();
    assert_eq!(moved.origin, original.origin + delta);
    cx.simulate_mouse_up(start + delta, MouseButton::Left, modifiers);
    cx.simulate_mouse_move(start, None, modifiers);
    assert_eq!(cx.debug_bounds("settings-dialog"), Some(moved));

    cx.simulate_mouse_down(moved.center(), MouseButton::Left, modifiers);
    cx.simulate_mouse_move(moved.center() - delta, MouseButton::Left, modifiers);
    cx.simulate_mouse_up(moved.center() - delta, MouseButton::Left, modifiers);
    assert_eq!(cx.debug_bounds("settings-dialog"), Some(moved));

    let edge = point(viewport.width - px(2.), viewport.height - px(2.));
    cx.simulate_mouse_down(start + delta, MouseButton::Left, modifiers);
    cx.simulate_mouse_move(edge, MouseButton::Left, modifiers);
    cx.simulate_mouse_up(edge, MouseButton::Left, modifiers);
    let clamped = cx.debug_bounds("settings-dialog").unwrap();
    assert!(clamped.left() > moved.left() && clamped.top() > moved.top());
    assert!(clamped.right() <= viewport.width && clamped.bottom() <= viewport.height);
    cx.simulate_resize(size(px(760.), px(510.)));
    let small = cx.debug_bounds("settings-dialog").unwrap();
    assert!(small.right() <= px(760.) && small.bottom() <= px(510.));

    let cancel = cx.debug_bounds("settings-cancel").unwrap();
    assert!(small.contains(&cancel.center()));
    cx.update(|_, cx| assert!(!workspace.read(cx).modal_dirty(cx)));
    cx.simulate_click(cancel.center(), modifiers);
    cx.update(|_, cx| assert!(workspace.read(cx).primary.ui.dialog.modal.is_none()));
    cx.simulate_resize(viewport);
    open(cx);
    assert_eq!(cx.debug_bounds("settings-dialog"), Some(original));

    cx.simulate_mouse_down(start, MouseButton::Left, modifiers);
    cx.simulate_mouse_up(point(px(1.), px(1.)), MouseButton::Left, modifiers);
    let clamped = cx.debug_bounds("settings-dialog").unwrap();
    assert!(clamped.left() >= px(0.) && clamped.top() >= px(0.));
    assert!(clamped.left() < original.left() && clamped.top() < original.top());

    let title = cx.debug_bounds("settings-title").unwrap();
    cx.simulate_mouse_down(title.center(), MouseButton::Left, modifiers);
    cx.deactivate_window();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.simulate_mouse_up(start, MouseButton::Left, modifiers);
    assert_eq!(cx.debug_bounds("settings-dialog"), Some(clamped));
}

#[gpui::test]
fn testing_without_a_required_secret_focuses_the_matching_field(app: &mut TestAppContext) {
    use crate::app::forms::CredentialChange;
    use rustterm::config::{ElasticsearchAuth, ElasticsearchConfig, PveAuth, PveConfig, SshConfig};

    for (profile, label) in [
        (
            Profile::ssh(
                "SSH",
                SshConfig {
                    host: "host.invalid".into(),
                    username: "user".into(),
                    ..Default::default()
                },
            ),
            i18n_key::WORKSPACE_PASSWORD,
        ),
        (
            Profile::rdp(
                "RDP",
                RdpConfig {
                    host: "host.invalid".into(),
                    username: "user".into(),
                    ..Default::default()
                },
            ),
            i18n_key::WORKSPACE_PASSWORD,
        ),
        (
            Profile::pve(
                "PVE",
                PveConfig {
                    endpoint: "https://host.invalid:8006".into(),
                    auth: PveAuth::ApiToken("user@pve!desktop".into()),
                    ..Default::default()
                },
            ),
            i18n_key::PVE_TOKEN_SECRET,
        ),
        (
            Profile::elasticsearch(
                "ES",
                ElasticsearchConfig {
                    endpoint: "https://host.invalid:9200".into(),
                    auth: ElasticsearchAuth::ApiKey,
                    ..Default::default()
                },
            ),
            i18n_key::ES_ENCODED_API_KEY,
        ),
    ] {
        let (_dir, owner, ref mut cx) = workspace(app, AppConfig::default());
        cx.simulate_resize(size(px(940.), px(640.)));
        let form = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.edit_profile(profile.into(), window, cx);
            let Some(Modal::Profile { form, .. }) = ws.modal_in(window) else {
                panic!("expected profile editor");
            };
            form.clone()
        });
        cx.run_until_parked();
        if form.read_with(cx, |form, _| form.kind != ConnectionKind::Rdp) {
            click(cx, i18n_key::CONNECTIONS_ADVANCED_TAB);
        }
        click(cx, "test-profile");
        cx.update(|window, cx| {
            let form = form.read(cx);
            assert!(
                form.test.is_none(),
                "{label} started a probe with no credential"
            );
            assert!(
                form.inputs(cx).iter().any(|input| {
                    let field = input.read(cx);
                    field.focus_handle().is_focused(window)
                        && field
                            .validation_message()
                            .is_some_and(|message| message.render().contains(tr(label)))
                }),
                "{label} did not receive the error and focus"
            );
            assert!(matches!(
                form.credential_change(cx).unwrap(),
                CredentialChange::Keep
            ));
        });
        assert!(cx.debug_bounds("input-validation-error").is_some());
        cx.simulate_input("draft");
        cx.run_until_parked();
        assert!(cx.debug_bounds("input-validation-error").is_none());
        form.read_with(cx, |form, cx| {
            assert!(matches!(form.credential_change(cx).unwrap(), CredentialChange::Store(secret) if secret.expose() == "draft"));
        });
    }
}

#[gpui::test]
fn modal_rejected_host_paste_returns_save_and_test_to_the_field(app: &mut TestAppContext) {
    let (_directory, owner, ref mut cx) = workspace(app, AppConfig::default());
    cx.simulate_resize(size(px(930.), px(650.)));
    let form = edit_ssh(&owner, cx);
    let host = form.update_in(cx, |form, window, cx| {
        let host = form
            .inputs(cx)
            .into_iter()
            .find(|input| input.read(cx).value() == "host.example")
            .unwrap();
        host.read(cx).focus_handle().focus(window, cx);
        host
    });
    crate::app::text_input::paste_oversized_text(cx);
    assert!(cx.debug_bounds("input-validation-error").is_some());
    for test in [true, false] {
        click(cx, i18n_key::CONNECTIONS_ADVANCED_TAB);
        owner.update_in(cx, |ws, window, cx| {
            if test {
                ws.test_profile(ProbeScope::Destination, window, cx);
            } else {
                ws.save_modal(window, cx);
            }
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(form.read(cx).test.is_none() && !owner.read(cx).modal_saving);
            assert!(form.read(cx).inputs(cx).contains(&host));
            assert!(host.read(cx).focus_handle().is_focused(window));
            assert_eq!(host.read(cx).value(), "host.example");
        });
    }
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("host.example");
    cx.run_until_parked();
    assert!(cx.debug_bounds("input-validation-error").is_none());
}

#[gpui::test]
fn modal_rejected_destination_does_not_block_or_disappear_during_gateway_validation(
    app: &mut TestAppContext,
) {
    let (_directory, owner, ref mut cx) = workspace(app, AppConfig::default());
    cx.simulate_resize(size(px(930.), px(760.)));
    let form = edit_ssh(&owner, cx);
    let host = form.update_in(cx, |form, window, cx| {
        form.focus(window, cx);
        form.inputs(cx).remove(0)
    });
    crate::app::text_input::paste_oversized_text(cx);
    assert!(host.read_with(cx, |input, _| input.edit_rejected()));
    click(cx, i18n_key::CONNECTIONS_ADVANCED_TAB);
    click(cx, "ssh-tunnel");
    cx.simulate_input("anyconnect");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("test-vpn-gateway").is_some());
    owner.update_in(cx, |ws, window, cx| {
        ws.test_profile(ProbeScope::Gateway, window, cx)
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let form = form.read(cx);
        assert!(form.test.is_none());
        assert!(
            !form.inputs(cx).contains(&host),
            "validate the empty gateway first"
        );
        assert!(
            form.inputs(cx)
                .iter()
                .any(|input| input.read(cx).focus_handle().is_focused(window)
                    && input.read(cx).validation_message().is_some())
        );
        assert!(host.read(cx).edit_rejected());
    });
}

#[gpui::test]
fn modal_rejected_setting_paste_cannot_save_the_old_value_from_another_section(
    app: &mut TestAppContext,
) {
    let (_directory, owner, ref mut cx) = workspace(app, AppConfig::default());
    cx.simulate_resize(size(px(940.), px(700.)));
    let budget = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.open_settings(SettingsSection::Terminal, window, cx);
        ws.primary.ui.dialog.inputs(cx).pop().unwrap()
    });
    cx.run_until_parked();
    cx.update(|window, cx| budget.read(cx).focus_handle().focus(window, cx));
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("1024");
    crate::app::text_input::paste_oversized_text(cx);
    assert!(cx.debug_bounds("input-validation-error").is_some());
    owner.update_in(cx, |ws, window, cx| {
        ws.open_settings(SettingsSection::Updates, window, cx);
        ws.save_modal(window, cx);
        assert!(!ws.modal_saving);
        assert!(ws.primary.ui.dialog.inputs(cx).contains(&budget));
        assert!(budget.read(cx).focus_handle().is_focused(window));
        assert_eq!(budget.read(cx).value(), "1024");
    });
}

#[gpui::test]
fn modal_rejected_alias_paste_cannot_rename_the_session_to_the_previous_draft(
    app: &mut TestAppContext,
) {
    let (_directory, owner, ref mut cx) = workspace(app, AppConfig::default());
    let pane = owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        let slot = ws.reserve_pane(None, None);
        let profile = Profile::ssh("Server", Default::default());
        ws.add_session(profile, Err(anyhow::anyhow!("offline")), slot, window, cx);
        ws.edit_session_alias(slot.id, window, cx);
        slot.id
    });
    cx.run_until_parked();
    cx.simulate_input("previous");
    crate::app::text_input::paste_oversized_text(cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.update(|window, cx| {
        let ws = owner.read(cx);
        let Some(Modal::SessionAlias { input, .. }) = ws.modal_in(window) else {
            panic!("rejected paste submitted the previous alias")
        };
        assert_eq!(input.read(cx).value(), "previous");
        assert!(input.read(cx).focus_handle().is_focused(window));
    });
    assert!(cx.debug_bounds("input-validation-error").is_some());
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("corrected");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.update(|window, cx| {
        let ws = owner.read(cx);
        assert!(ws.modal_in(window).is_none());
        assert_eq!(ws.pane_display_name(pane).as_deref(), Some("corrected"));
    });
}

#[gpui::test]
fn modal_password_paste_blocks_enter_and_connect_until_accepted(app: &mut TestAppContext) {
    let profile = Profile::rdp(
        "Desktop",
        RdpConfig {
            host: "desktop.invalid".into(),
            username: "operator".into(),
            ..Default::default()
        },
    );
    let mut config = AppConfig::default();
    config.profiles.push(profile.clone());
    let (_directory, owner, ref mut cx) = workspace(app, config);
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.open_profile(profile, None, window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input("previous");
    crate::app::text_input::paste_oversized_text(cx);
    assert!(cx.debug_bounds("input-validation-error").is_some());
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    click(cx, "connection-auth-submit");
    cx.update(|window, cx| {
        let Some(Modal::Auth { secret, .. }) = owner.read(cx).modal_in(window) else {
            panic!("rejected password replacement started a connection")
        };
        assert_eq!(secret.read(cx).value(), "previous");
        secret.read(cx).focus_handle().focus(window, cx);
    });
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("ctrl-a ctrl-v");
    click(cx, "connection-auth-submit");
    cx.update(|_, cx| copy.publish("corrected".into(), cx));
    cx.run_until_parked();
    cx.update(|window, cx| {
        let Some(Modal::Auth { secret, .. }) = owner.read(cx).modal_in(window) else {
            panic!("submitted a password before the paste completed")
        };
        assert_eq!(secret.read(cx).value(), "corrected");
    });
    assert!(cx.debug_bounds("input-validation-error").is_none());
    cx.update(|window, cx| assert!(owner.read(cx).modal_submit_enabled(window, cx)));
}

#[gpui::test]
fn password_prompt_fits_the_window_and_keeps_actions_within_reach(app: &mut TestAppContext) {
    let profile = Profile::rdp(
        "Operations desktop with a very long connection name".repeat(3),
        RdpConfig {
            host: "desktop.example.test".into(),
            username: "operator".into(),
            ..Default::default()
        },
    );
    let mut config = AppConfig::default();
    config.profiles.push(profile.clone());
    let (_directory, workspace, ref mut cx) = workspace(app, config);
    cx.simulate_resize(size(px(1000.), px(700.)));
    workspace.update_in(cx, |ws, window, cx| {
        ws.open_profile(profile, None, window, cx)
    });
    let card = cx
        .debug_bounds("connection-auth-dialog")
        .expect("authentication dialog");
    assert!(
        card.size.width <= px(500.),
        "single password prompts should be compact: {card:?}"
    );
    for viewport in [size(px(1000.), px(700.)), size(px(360.), px(280.))] {
        cx.simulate_resize(viewport);
        let body = cx.debug_bounds("connection-auth-body").unwrap();
        let field = cx.debug_bounds("connection-auth-field").unwrap();
        let submit = cx.debug_bounds("connection-auth-submit").unwrap();
        assert_eq!(
            field.right(),
            submit.right(),
            "short password forms should align with the connection button"
        );
        let remember = cx.debug_bounds("remember-secret").unwrap();
        let indicator = cx.debug_bounds("remember-secret-box").unwrap();
        let label = cx.debug_bounds("remember-secret-label").unwrap();
        assert!(
            label.size.width > px(0.)
                && label.left() >= indicator.right()
                && label.top() <= indicator.center().y
                && label.bottom() >= indicator.center().y
                && label.top() >= remember.top()
                && label.bottom() <= remember.bottom(),
            "the label should sit beside its checkbox: {remember:?} {indicator:?} {label:?}"
        );
        assert!(crate::app::ui::fully_visible(remember, body));
        assert!(
            remember.right() <= label.right() + px(8.),
            "blank space after the label should not toggle saving: {remember:?} {label:?}"
        );
    }
    let card = cx.debug_bounds("connection-auth-dialog").unwrap();
    let submit = cx.debug_bounds("connection-auth-submit").unwrap();
    assert!(card.size.width <= px(360.) && card.size.height <= px(280.));
    assert!(card.contains(&submit.center()) && submit.bottom() <= card.bottom());
    let label = cx.debug_bounds("remember-secret-label").unwrap();
    cx.simulate_click(label.center(), Modifiers::default());
    assert_eq!(cx.debug_bounds("remember-secret-label"), Some(label));
    for repeated in [false, true] {
        cx.simulate_keystrokes("space");
        cx.deactivate_window();
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        if repeated {
            crate::app::repeat_key(cx, "space");
        }
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("space").unwrap(),
        });
        cx.update(|_, cx| {
            assert!(matches!(
                &workspace.read(cx).primary.ui.dialog.modal,
                Some(Modal::Auth { remember: true, .. })
            ))
        });
    }
    cx.simulate_keystrokes("space");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("space").unwrap(),
    });
    cx.update(|_, cx| {
        assert!(matches!(
            &workspace.read(cx).primary.ui.dialog.modal,
            Some(Modal::Auth {
                remember: false,
                ..
            })
        ))
    });
    cx.simulate_resize(size(px(360.), px(190.)));
    let body = cx.debug_bounds("connection-auth-body").unwrap();
    let submit = cx.debug_bounds("connection-auth-submit").unwrap();
    let scroll = cx.update(|_, cx| workspace.read(cx).primary.ui.dialog.scroll.clone());
    assert!(scroll.max_offset().y > px(0.));
    cx.simulate_event(gpui::ScrollEvent {
        position: body.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-200.))),
        ..Default::default()
    });
    cx.run_until_parked();
    assert!(scroll.offset().y < px(0.));
    assert_eq!(cx.debug_bounds("connection-auth-submit"), Some(submit));
}

fn edit_office_gateway(
    app: &mut TestAppContext,
) -> (
    tempfile::TempDir,
    gpui::Entity<Workspace>,
    VisualTestContext,
    gpui::Entity<crate::app::forms::ProfileForm>,
    rustterm::config::VpnProfile,
) {
    use rustterm::config::{CredentialRef, CstpGateway, Uuid, VpnGateway, VpnProfile};
    let gateway = VpnProfile {
        id: Uuid::new_v4(),
        name: "Office".into(),
        gateway: VpnGateway::AnyConnect(CstpGateway {
            url: "https://office.example.invalid".into(),
            username: "employee".into(),
            credential: Some(CredentialRef::new()),
        }),
    };
    let config = AppConfig {
        vpn_gateways: vec![gateway.clone()],
        ..Default::default()
    };
    let (_directory, owner, mut cx) = workspace(app, config);
    cx.simulate_resize(size(px(960.), px(720.)));
    let form = edit_ssh(&owner, &mut cx);
    click(&mut cx, i18n_key::CONNECTIONS_ADVANCED_TAB);
    click(&mut cx, "ssh-tunnel");
    cx.simulate_input("Office");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    click(&mut cx, "manage-vpn");
    (_directory, owner, cx, form, gateway)
}

#[gpui::test]
fn testing_a_gateway_waits_for_the_pasted_url(app: &mut TestAppContext) {
    let (_directory, _owner, ref mut cx, form, _) = edit_office_gateway(app);
    let url = form.read_with(cx, |form, cx| form.inputs(cx)[1].clone());
    cx.update(|window, cx| url.read(cx).focus_handle().focus(window, cx));
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("ctrl-a backspace ctrl-v");
    url.read_with(cx, |input, _| {
        assert!(input.value().is_empty() && input.is_pasting());
    });
    click(cx, "test-vpn-gateway");
    cx.update(|_, cx| copy.publish("https://vpn.example.invalid".into(), cx));
    cx.run_until_parked();
    url.read_with(cx, |input, _| {
        assert_eq!(input.value(), "https://vpn.example.invalid");
        assert!(input.validation_message().is_none());
    });
}

#[gpui::test]
fn gateway_cancel_protects_only_the_active_draft_and_resumes_the_same_field(
    app: &mut TestAppContext,
) {
    let (_directory, owner, ref mut cx, form, gateway) = edit_office_gateway(app);
    let name = form.read_with(cx, |form, cx| form.inputs(cx)[0].clone());
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Renamed");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer(tr(i18n_key::WORKSPACE_KEEP_EDITING));
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert!(name.read(cx).focus_handle().is_focused(window));
        assert_eq!(name.read(cx).value(), "Renamed");
    });
    cx.simulate_keystrokes("escape");
    cx.simulate_prompt_answer(tr(i18n_key::WORKSPACE_DISCARD_CHANGES));
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        assert!(!form.read(cx).editing_vpn());
        assert!(ws.modal_dirty(cx));
        assert_eq!(ws.config.vpn_gateways, [gateway]);
        assert_eq!(
            form.read(cx)
                .profile(&ws.config.profiles, cx)
                .unwrap()
                .vpn_profile,
            Some(ws.config.vpn_gateways[0].id)
        );
    });
    click(cx, "manage-vpn");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        !cx.has_pending_prompt(),
        "the outer draft must not block closing an unchanged gateway"
    );
    assert!(!form.read_with(cx, |form, _| form.editing_vpn()));
}

#[gpui::test]
fn gateway_held_escape_never_closes_a_second_layer(app: &mut TestAppContext) {
    let (_directory, _owner, ref mut cx, form, _) = edit_office_gateway(app);
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("escape").unwrap(),
        is_held: true,
        prefer_character_input: false,
    });
    cx.run_until_parked();
    assert!(form.read_with(cx, |form, _| form.editing_vpn()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!form.read_with(cx, |form, _| form.editing_vpn()));
}

#[gpui::test]
fn gateway_cancel_delete_returns_to_the_unsaved_gateway(app: &mut TestAppContext) {
    let (_directory, owner, ref mut cx, form, gateway) = edit_office_gateway(app);
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("In progress");
    click(cx, "delete-vpn");
    assert!(form.read_with(cx, |form, _| form.deleting_vpn()));
    cx.update(|window, cx| assert!(owner.read(cx).primary.ui.dialog.cancel.is_focused(window)));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    owner.read_with(cx, |ws, cx| {
        assert_eq!(ws.config.vpn_gateways, [gateway]);
        let editor = form.read(cx);
        assert!(editor.editing_vpn() && !editor.deleting_vpn());
        assert_eq!(editor.inputs(cx)[0].read(cx).value(), "In progress");
    });
}

#[gpui::test]
fn gateway_save_during_lock_keeps_the_password_field_focused(app: &mut TestAppContext) {
    let (_dir, owner, ref mut cx, form, _) = edit_office_gateway(app);
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Updated");
    let password = owner.update_in(cx, |ws, window, cx| {
        ws.config.app_lock.password_hash = Some(rustterm::app_lock::create("test lock").unwrap());
        ws.save_modal(window, cx);
        assert!(ws.modal_saving);
        ws.lock_workspace(window, cx);
        window.focused(cx).unwrap()
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let ws = owner.read(cx);
        assert!(ws.lock_screen.locked && !ws.modal_saving);
        assert_eq!(ws.config.vpn_gateways[0].name, "Updated");
        assert!(!form.read(cx).editing_vpn());
        assert!(
            password.is_focused(window),
            "hidden connection editor stole lock focus"
        );
    });
}

#[gpui::test]
fn detached_quit_asks_the_window_that_owns_the_unsaved_connection(app: &mut TestAppContext) {
    let (_dir, owner, ref mut cx) = workspace(app, Default::default());
    let pane = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        window.activate_window();
        let pane = ws.primary.focused();
        ws.open_profile(Profile::local("Main", Default::default()), None, window, cx);
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
        pane
    });
    cx.run_until_parked();
    let other = owner.read_with(cx, |ws, _| ws.pane_window(pane).unwrap());
    let form = edit_ssh(&owner, cx);
    cx.simulate_input("draft");
    let before = owner.read_with(cx, |ws, cx| {
        assert!(ws.modal_dirty(cx));
        form.read(cx).inputs(cx)[0].read(cx).value().to_owned()
    });
    let mut detached = gpui::VisualTestContext::from_window(other, cx);
    Workspace::in_test_window(&owner, &mut detached, |ws, window, cx| {
        window.activate_window();
        ws.menu_action(crate::app::workspace::menus::MenuAction::Quit, window, cx);
    });
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    owner.read_with(cx, |ws, cx| {
        assert!(cx.active_window() == Some(ws.primary.state.handle));
        assert!(ws.primary.state.prompts.is_busy());
    });
    cx.simulate_prompt_answer(tr(i18n_key::WORKSPACE_KEEP_EDITING));
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        assert!(!ws.closing && !ws.confirming_close);
        assert!(ws.primary.ui.dialog.modal.is_some());
        assert_eq!(ws.detached.len(), 1);
        assert_eq!(form.read(cx).inputs(cx)[0].read(cx).value(), before);
    });
}

#[gpui::test]
fn gateway_quit_saves_the_gateway_then_checks_the_connection_separately(app: &mut TestAppContext) {
    let (_directory, owner, ref mut cx, form, _) = edit_office_gateway(app);
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Edited");
    owner.update_in(cx, |ws, window, cx| assert!(!ws.request_exit(window, cx)));
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer(tr(i18n_key::COMMON_SAVE));
    cx.run_until_parked();
    assert!(
        cx.has_pending_prompt(),
        "the unfinished SSH draft still needs a decision"
    );
    cx.simulate_prompt_answer(tr(i18n_key::WORKSPACE_KEEP_EDITING));
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        assert_eq!(ws.config.vpn_gateways[0].name, "Edited");
        assert!(ws.config.profiles.iter().all(|p| p.vpn_profile.is_none()));
        assert!(!form.read(cx).editing_vpn());
        assert!(ws.modal_dirty(cx));
        assert!(!ws.closing);
    });
}

#[gpui::test]
fn vpn_edits_commit_independently_and_used_gateways_cannot_be_deleted(app: &mut TestAppContext) {
    let (_directory, owner, ref mut cx, form, gateway) = edit_office_gateway(app);
    let delete_at = cx.debug_bounds("delete-vpn").unwrap().center();
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Shared");
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| ws.save_modal(window, cx));
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        assert_eq!(ws.config.vpn_gateways[0].name, "Shared");
        assert_eq!(ws.config.vpn_gateways[0].gateway, gateway.gateway);
        assert!(ws.config.profiles.iter().all(|p| p.vpn_profile.is_none()));
        let draft = form.read(cx).profile(&ws.config.profiles, cx).unwrap();
        assert_eq!(draft.vpn_profile, Some(gateway.id));
        assert_eq!(draft.connection.vpn_gateway(), Some(&gateway.gateway));
    });
    owner.update_in(cx, |ws, window, cx| ws.save_modal(window, cx));
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        let profile = ws
            .config
            .profiles
            .iter()
            .find(|p| p.vpn_profile == Some(gateway.id))
            .cloned()
            .unwrap();
        assert!(ws.config.remove_vpn_profile(gateway.id).is_err());
        ws.edit_profile(profile.into(), window, cx);
    });
    cx.run_until_parked();
    click(cx, i18n_key::CONNECTIONS_ADVANCED_TAB);
    click(cx, "manage-vpn");
    assert!(cx.debug_bounds("vpn-affected-connections").is_some());
    // GPUI retains old debug bounds. Dispatch the original click and check its effect.
    cx.simulate_click(delete_at, Default::default());
    cx.run_until_parked();
    owner.read_with(cx, |ws,cx| {
        assert!(matches!(&ws.primary.ui.dialog.modal,Some(Modal::Profile{form,..}) if form.read(cx).editing_vpn() && !form.read(cx).deleting_vpn()));
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    owner.read_with(cx, |ws,cx| {
        assert!(matches!(&ws.primary.ui.dialog.modal,Some(Modal::Profile{form,..}) if !form.read(cx).editing_vpn()));
    });
}

#[gpui::test]
fn cancelling_save_as_gateway_restores_the_private_route_draft(app: &mut TestAppContext) {
    let (_directory, owner, ref mut cx) = workspace(app, AppConfig::default());
    cx.simulate_resize(size(px(960.), px(720.)));
    let form = edit_ssh(&owner, cx);
    click(cx, i18n_key::CONNECTIONS_ADVANCED_TAB);
    click(cx, "ssh-tunnel");
    cx.simulate_input("AnyConnect");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let type_gateway = |cx: &mut VisualTestContext, url: &str, password: &str| {
        let fields = form.read_with(cx, |form, cx| form.inputs(cx));
        let index = usize::from(form.read_with(cx, |form, _| form.editing_vpn()));
        for (input, value) in fields[index..].iter().zip([url, "user", password]) {
            input.update(cx, |input, cx| input.set_value(value, cx));
        }
        cx.run_until_parked();
    };
    type_gateway(cx, "https://before.example.invalid", "before");
    click(cx, "manage-vpn");
    assert!(form.read_with(cx, |form, _| form.editing_vpn()));
    type_gateway(cx, "https://after.example.invalid", "after");
    cx.simulate_keystrokes("escape");
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer(tr(i18n_key::WORKSPACE_DISCARD_CHANGES));
    cx.run_until_parked();
    form.read_with(cx, |form, cx| {
        assert!(!form.editing_vpn());
        let (route, password) = form.gateway_for_test(&[], cx).unwrap();
        let rustterm::config::VpnGateway::AnyConnect(gateway) = route else {
            panic!("wrong route")
        };
        assert_eq!(gateway.url, "https://before.example.invalid");
        assert!(password.is_some_and(|value| value.expose() == "before"));
    });
    click(cx, "manage-vpn");
    form.update(cx, |form, cx| form.clear_sensitive(cx));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    form.read_with(cx, |form, cx| {
        assert!(!form.editing_vpn());
        assert!(
            form.gateway_for_test(&[], cx).is_err(),
            "cancelling after lock must not restore the password"
        );
    });
}
