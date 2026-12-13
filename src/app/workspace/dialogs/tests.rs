use super::super::test_support::workspace;
use super::*;
use crate::app::forms::SettingsSection;
use gpui::{Modifiers, TestAppContext, VisualTestContext, point, size};
use rustterm::config::{AppConfig, Profile, RdpConfig};

#[gpui::test]
fn workspace_notice_does_not_become_an_authentication_error(app: &mut TestAppContext) {
    let (_directory, workspace, cx) = workspace(app, AppConfig::default());
    let message = rustterm::i18n::Message::new(i18n_key::UPDATES_BUSY_EXIT);
    workspace.update_in(cx, |ws, window, cx| {
        ws.error = Some(message.clone());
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
        assert_eq!(ws.error, Some(message));
    });
}

#[gpui::test]
fn dismissing_the_workspace_banner_keeps_the_failed_save_retry(app: &mut TestAppContext) {
    let (_directory, workspace, cx) = workspace(app, AppConfig::default());
    let failure = rustterm::i18n::Message::from_error("write failed");
    workspace.update_in(cx, |ws, _, cx| {
        ws.save_failed = true;
        ws.last_save_error = Some(failure.clone());
        ws.error = Some(failure.clone());
        cx.notify();
    });
    let close = cx.debug_bounds("dismiss-workspace-error").unwrap();
    cx.simulate_click(close.center(), Modifiers::default());
    cx.update(|_, cx| {
        let ws = workspace.read(cx);
        assert!(ws.error.is_none());
        assert!(ws.save_failed);
        assert_eq!(ws.last_save_error, Some(failure));
    });
}

#[gpui::test]
fn a_late_lock_password_failure_does_not_reach_a_reopened_dialog(app: &mut TestAppContext) {
    let (_directory, workspace, cx) = workspace(app, AppConfig::default());
    workspace.update_in(cx, |ws, window, cx| {
        ws.open_settings(SettingsSection::Sync, window, cx);
        let generation = ws.modal_generation;
        ws.dismiss_modal(cx);
        ws.open_settings(SettingsSection::General, window, cx);
        ws.reject_lock_change(
            generation,
            super::super::locking::LockChangeError::IncorrectPassword,
        );
        assert!(ws.modal_error.is_none());
    });
}

#[gpui::test]
fn successful_save_only_clears_its_own_errors(app: &mut TestAppContext) {
    let (_directory, workspace, cx) = workspace(app, AppConfig::default());
    workspace.update_in(cx, |ws, _, _| {
        let failure = rustterm::i18n::Message::from_error("write failed");
        ws.last_save_error = Some(failure.clone());
        ws.modal_error = Some(failure);
        ws.error = Some(i18n_key::UPDATES_BUSY_EXIT.into());
        ws.clear_save_failure();
        assert!(ws.modal_error.is_none());
        assert_eq!(ws.error, Some(i18n_key::UPDATES_BUSY_EXIT.into()));
    });
}

#[gpui::test]
fn group_validation_stays_in_the_editor(app: &mut TestAppContext) {
    let (_directory, workspace, cx) = workspace(app, AppConfig::default());
    workspace.update_in(cx, |ws, window, cx| {
        ws.edit_group(None, None, window, cx);
        ws.save_modal(window, cx);
    });
    assert!(cx.debug_bounds("modal-error").is_some());
    cx.update(|_, cx| assert!(workspace.read(cx).error.is_none()));
}

#[gpui::test]
fn settings_drag_stays_in_the_window_and_resets_on_reopen(app: &mut TestAppContext) {
    let (_directory, workspace, cx) = workspace(app, AppConfig::default());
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
    cx.update(|_, cx| assert!(workspace.read(cx).modal.is_none()));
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
    let (_directory, workspace, cx) = workspace(app, config);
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
        assert!(body.contains(&remember.origin) && body.contains(&remember.bottom_right()));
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
    cx.update(|_, cx| {
        assert!(matches!(
            &workspace.read(cx).modal,
            Some(Modal::Auth { remember: true, .. })
        ))
    });
    cx.simulate_keystrokes("space");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("space").unwrap(),
    });
    cx.update(|_, cx| {
        assert!(matches!(
            &workspace.read(cx).modal,
            Some(Modal::Auth {
                remember: false,
                ..
            })
        ))
    });
    cx.simulate_resize(size(px(360.), px(190.)));
    let body = cx.debug_bounds("connection-auth-body").unwrap();
    let submit = cx.debug_bounds("connection-auth-submit").unwrap();
    let scroll = cx.update(|_, cx| workspace.read(cx).modal_scroll.clone());
    assert!(scroll.max_offset().height > px(0.));
    cx.simulate_event(gpui::ScrollWheelEvent {
        position: body.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-200.))),
        ..Default::default()
    });
    cx.run_until_parked();
    assert!(scroll.offset().y < px(0.));
    assert_eq!(cx.debug_bounds("connection-auth-submit"), Some(submit));
}
