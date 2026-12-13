use super::*;
use crate::app::Startup;
use crate::app::forms::SettingsSection;
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext, point, size};
use rustterm::config::{AppConfig, AppPaths, ConfigLock, LocalConfig, Profile, RdpConfig};

fn workspace(
    app: &mut TestAppContext,
    config: AppConfig,
) -> (tempfile::TempDir, Entity<Workspace>, &mut VisualTestContext) {
    let directory = tempfile::tempdir().unwrap();
    let paths = AppPaths::discover(Some(directory.path().join("config"))).unwrap();
    let lock = ConfigLock::acquire(&paths.config).unwrap();
    let (workspace, cx) = app.add_window_view(|window, cx| {
        Workspace::new(
            config,
            paths,
            lock,
            Startup {
                profile: Profile::local(
                    "Local",
                    LocalConfig {
                        shell: "/bin/true".into(),
                        ..Default::default()
                    },
                ),
                panes: 1,
                restore: false,
                exit_update: Default::default(),
            },
            window,
            cx,
        )
    });
    (directory, workspace, cx)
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
