use super::*;
use crate::app::Startup;
use gpui::{Modifiers, TestAppContext, size};
use rustterm::config::{AppConfig, AppPaths, ConfigLock, LocalConfig, Profile, RdpConfig};

#[gpui::test]
fn password_prompt_fits_the_window_and_keeps_actions_within_reach(app: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let paths = AppPaths::discover(Some(directory.path().join("config"))).unwrap();
    let lock = ConfigLock::acquire(&paths.config).unwrap();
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
