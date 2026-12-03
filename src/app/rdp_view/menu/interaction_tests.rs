// GPUI's TestWindow has no HWND for the Windows native input hook.
#![cfg(not(windows))]

use super::super::test_support::connected_desktop;
use super::*;
use gpui::{Entity, KeyUpEvent, Keystroke, Modifiers, MouseDownEvent, VisualTestContext};

fn take_control(view: &Entity<RdpView>, cx: &mut VisualTestContext) {
    view.update(&mut cx.cx, |view, _| {
        view.control = control::KeyboardControl::Limited(Message::new(
            i18n_key::RDP_THE_DESKTOP_DID_NOT_GRANT_EXCLUSIVE_KEYBOARD_CONTROL,
        ));
    });
}

fn open_menu(view: &Entity<RdpView>, cx: &mut VisualTestContext, page: Page) {
    let trigger = cx.update(|_, cx| {
        view.read(cx).menu_anchors[page.button_index()]
            .unwrap()
            .center()
    });
    cx.simulate_click(trigger, Modifiers::default());
    cx.update(|window, cx| assert!(view.read(cx).menu_focus.is_focused(window)));
}

fn run(view: &Entity<RdpView>, cx: &mut VisualTestContext, action: Action) {
    cx.update(|window, cx| view.update(cx, |view, cx| view.run_menu_action(action, window, cx)));
    cx.update(|window, cx| assert!(!view.read(cx).menu_focus.is_focused(window)));
}

fn press(cx: &mut VisualTestContext, key: &str, is_held: bool) {
    cx.simulate_event(KeyDownEvent {
        keystroke: Keystroke::parse(key).unwrap(),
        is_held,
    });
}

fn release(cx: &mut VisualTestContext, key: &str) {
    cx.simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse(key).unwrap(),
    });
}

#[gpui::test]
fn menu_returns_control_for_the_next_desktop_click(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    take_control(&view, cx);
    open_menu(&view, cx, Page::Display);
    run(&view, cx, Action::Fit);
    cx.update(|window, cx| {
        let view = view.read(cx);
        assert!(view.focus.is_focused(window));
        assert!(view.zoom == Zoom::Fit);
        assert!(
            view.remote_input_enabled(),
            "the very next desktop click must work"
        );
        assert!(matches!(
            &view.control,
            control::KeyboardControl::Limited(reason)
                if reason.render() == tr(i18n_key::RDP_THE_DESKTOP_DID_NOT_GRANT_EXCLUSIVE_KEYBOARD_CONTROL)
        ));
        for page in [Page::Actions, Page::Display] {
            let trigger = view.menu_anchors[page.button_index()].unwrap().center();
            let press = MouseDownEvent {
                position: trigger,
                button: MouseButton::Left,
                ..Default::default()
            };
            assert!(
                view.keeps_control_on_press(&press),
                "workspace capture must not discard the menu owner's control before the click"
            );
            assert!(!view.keeps_control_on_press(&MouseDownEvent {
                button: MouseButton::Right,
                ..press
            }));
        }
    });
    let desktop = cx.update(|_, cx| view.read(cx).bounds.unwrap().center());
    cx.simulate_mouse_down(desktop, MouseButton::Left, Modifiers::default());
    cx.update(|_, cx| {
        assert!(
            view.read(cx)
                .pressed_buttons
                .contains(&RdpMouseButton::Left)
        )
    });
    cx.simulate_mouse_up(desktop, MouseButton::Left, Modifiers::default());

    open_menu(&view, cx, Page::Display);
    cx.simulate_click(desktop, Modifiers::default());
    cx.update(|_, cx| {
        assert!(view.read(cx).remote_input_enabled());
        assert!(view.read(cx).pressed_buttons.is_empty());
    });

    open_menu(&view, cx, Page::Display);
    // Inside the header's left padding, outside every desktop/menu control.
    cx.simulate_click(point(px(1.), px(1.)), Modifiers::default());
    cx.update(|window, cx| {
        assert!(!view.read(cx).menu_focus.is_focused(window));
        assert!(!view.read(cx).captures_keyboard());
    });
}

#[gpui::test]
fn menu_keys_restore_control_only_after_the_local_key_is_released(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    take_control(&view, cx);
    for (page, key) in [(Page::Actions, "escape"), (Page::Display, "enter")] {
        open_menu(&view, cx, page);
        for is_held in [false, true] {
            press(cx, key, is_held);
            cx.update(|window, cx| {
                let view = view.read(cx);
                assert!(view.menu_focus.is_focused(window));
                assert!(!view.captures_keyboard());
                assert!(view.pressed_keys.is_empty());
            });
        }
        release(cx, key);
        cx.update(|window, cx| {
            let view = view.read(cx);
            assert!(view.focus.is_focused(window));
            assert!(view.remote_input_enabled());
        });
    }
}

#[gpui::test]
fn escape_returns_through_the_fullscreen_toolbar_to_the_desktop(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    cx.update(|window, cx| {
        window.toggle_fullscreen();
        view.update(cx, |_, cx| cx.notify());
    });
    take_control(&view, cx);
    press(cx, "ctrl-alt-home", false);
    release(cx, "home");
    open_menu(&view, cx, Page::Display);
    press(cx, "escape", false);
    release(cx, "escape");
    cx.update(|window, cx| {
        let view = view.read(cx);
        assert!(
            view.toolbar_focus
                .handle(fullscreen::ToolbarButton::Display)
                .is_focused(window)
        );
        assert!(!view.captures_keyboard());
    });
    press(cx, "escape", false);
    release(cx, "escape");
    cx.update(|_, cx| assert!(view.read(cx).remote_input_enabled()));
}

#[gpui::test]
fn held_menu_key_cannot_repeat_into_the_remote_desktop(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    for click in [true, false] {
        take_control(&view, cx);
        open_menu(&view, cx, Page::Display);
        press(cx, "enter", false);
        press(cx, "a", false);
        release(cx, "a");
        if click {
            run(&view, cx, Action::Fit);
        } else {
            press(cx, "escape", false);
            release(cx, "escape");
        }
        press(cx, "enter", true);
        cx.update(|_, cx| {
            assert!(
                view.read(cx).pressed_keys.is_empty(),
                "a repeated local Enter reached the remote desktop"
            );
        });
        release(cx, "enter");
    }
    take_control(&view, cx);
    open_menu(&view, cx, Page::Display);
    press(cx, "down", false);
    press(cx, "enter", false);
    release(cx, "enter");
    press(cx, "down", true);
    cx.update(|_, cx| {
        assert!(view.read(cx).remote_input_enabled());
        assert!(
            view.read(cx).pressed_keys.is_empty(),
            "a locally held arrow repeated remotely"
        );
    });
    release(cx, "down");
}

#[gpui::test]
fn closing_a_local_menu_respects_released_or_lost_control(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    view.update(&mut cx.cx, |view, cx| view.release_control(cx));
    open_menu(&view, cx, Page::Display);
    run(&view, cx, Action::Actual);
    cx.update(|_, cx| assert!(!view.read(cx).captures_keyboard()));

    take_control(&view, cx);
    open_menu(&view, cx, Page::Display);
    view.update(&mut cx.cx, |view, cx| view.release_control(cx));
    run(&view, cx, Action::Fit);
    cx.update(|_, cx| assert!(!view.read(cx).captures_keyboard()));

    take_control(&view, cx);
    open_menu(&view, cx, Page::Actions);
    view.update(&mut cx.cx, |view, cx| view.set_visible(false, cx));
    view.update(&mut cx.cx, |view, cx| view.set_visible(true, cx));
    open_menu(&view, cx, Page::Display);
    run(&view, cx, Action::Fit);
    cx.update(|_, cx| assert!(!view.read(cx).captures_keyboard()));

    take_control(&view, cx);
    open_menu(&view, cx, Page::Actions);
    cx.deactivate_window();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    open_menu(&view, cx, Page::Display);
    run(&view, cx, Action::Fit);
    cx.update(|_, cx| assert!(!view.read(cx).captures_keyboard()));

    take_control(&view, cx);
    open_menu(&view, cx, Page::Actions);
    let modal = view.update(&mut cx.cx, |view, _| {
        view.window_state.prompts.acquire().unwrap()
    });
    cx.update(|window, cx| view.update(cx, |view, cx| view.close_menu(window, cx)));
    drop(modal);
    cx.update(|_, cx| assert!(!view.read(cx).captures_keyboard()));

    take_control(&view, cx);
    open_menu(&view, cx, Page::Actions);
    run(&view, cx, Action::Disconnect);
    cx.update(|_, cx| {
        let view = view.read(cx);
        assert!(view.state == State::Disconnected);
        assert!(!view.captures_keyboard());
    });
}
