// GPUI's TestWindow has no HWND for the Windows native input hook.
#![cfg(not(windows))]

use super::super::test_support::{TestConnection, connected_desktop};
use super::*;
use gpui::{Entity, KeyUpEvent, Keystroke, Modifiers, MouseDownEvent, VisualTestContext};

#[derive(Default)]
struct PaintedMetrics {
    fps: String,
    rtt: String,
    ssh: String,
    clipboard: String,
}

impl gpui::Global for PaintedMetrics {}

// GPUI's test window exposes geometry but has no public accessibility/text tree.
// Read the same shaped text element and clip rectangle used by the popup.
pub(super) fn observe_metric(
    cell: gpui::Div,
    label: &'static str,
    value: &gpui::StyledText,
) -> gpui::Div {
    if !matches!(
        label,
        i18n_key::RDP_QUALITY_DESKTOP_FPS
            | i18n_key::RDP_QUALITY_NETWORK_RTT
            | i18n_key::RDP_QUALITY_SSH_RTT
            | i18n_key::RDP_CLIPBOARD_CONTENT
    ) {
        return cell;
    }
    let layout = value.layout().clone();
    cell.on_children_prepainted(move |_, window, cx| {
        if cx.has_global::<PaintedMetrics>() {
            let bounds = layout.bounds();
            let clip = window.content_mask().bounds;
            let visible = !bounds.is_empty() && clip.intersect(&bounds) == bounds;
            let metrics = cx.global_mut::<PaintedMetrics>();
            let cell = match label {
                i18n_key::RDP_QUALITY_DESKTOP_FPS => &mut metrics.fps,
                i18n_key::RDP_QUALITY_SSH_RTT => &mut metrics.ssh,
                i18n_key::RDP_CLIPBOARD_CONTENT => &mut metrics.clipboard,
                _ => &mut metrics.rtt,
            };
            *cell = if visible {
                layout.text()
            } else {
                String::new()
            };
        }
    })
}

#[gpui::test]
fn session_shares_require_hotplug_and_withdraw_stale_menu_choices(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    open_menu(&view, cx, Page::Actions);
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            assert!(
                !view
                    .menu_rows()
                    .any(|(_, action)| action == Action::SharedFolders)
            );
            let folder = rustterm::config::RdpSharedFolder {
                name: "Local1".into(),
                path: std::env::current_dir().unwrap(),
                read_only: true,
            };
            let saved = view.config.shared_folders.clone();
            view.handle_event(
                RdpEvent::SharedFolders {
                    enabled: true,
                    folders: vec![(42, folder)],
                },
                window,
                cx,
            );
            assert!(
                view.menu_rows()
                    .any(|(_, action)| action == Action::SharedFolders)
            );
            view.run_menu_action(Action::SharedFolders, window, cx);
            assert!(view.menu_page == Page::SharedFolders);
            let index = view
                .menu_rows()
                .find_map(|(i, a)| (a == Action::UnshareFolder(42)).then_some(i))
                .unwrap();
            view.select_menu_item(Page::SharedFolders, index);
            view.handle_event(
                RdpEvent::SharedFolders {
                    enabled: true,
                    folders: Vec::new(),
                },
                window,
                cx,
            );
            assert!(!view.menu_action_enabled(Action::UnshareFolder(42)));
            assert!(view.menu_action_enabled(Action::ShareFolder));
            assert_eq!(view.menu_index, 0);
            view.handle_event(
                RdpEvent::SharedFolders {
                    enabled: false,
                    folders: Vec::new(),
                },
                window,
                cx,
            );
            assert!(view.menu_page == Page::Actions);
            assert!(!view.menu_action_enabled(Action::ShareFolder));
            assert_eq!(view.config.shared_folders, saved);
        })
    });
}

#[gpui::test]
fn relative_mouse_requires_negotiation_and_an_explicit_desktop_click(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    open_menu(&view, cx, Page::Actions);
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            assert!(
                !view
                    .menu_rows()
                    .any(|(_, action)| action == Action::RelativeMouse)
            );
            view.handle_event(RdpEvent::RelativeMouseReady(true), window, cx);
            assert!(
                view.menu_rows()
                    .any(|(_, action)| action == Action::RelativeMouse)
            );
            assert!(!view.relative.enabled);
            view.run_menu_action(Action::RelativeMouse, window, cx);
            assert!(view.relative.enabled);
            assert!(!view.relative.captured());
            assert!(!view.captures_keyboard());
            view.handle_event(RdpEvent::RelativeMouseReady(false), window, cx);
            assert!(!view.relative.enabled);
        })
    });
}

#[gpui::test]
fn relative_mouse_finishes_the_capture_click_after_typing(app: &mut gpui::TestAppContext) {
    use gpui::MouseButton::Left;
    let (view, cx, _session) = connected_desktop(app);
    open_menu(&view, cx, Page::Actions);
    view.update_in(cx, |view, window, cx| {
        view.handle_event(RdpEvent::RelativeMouseReady(true), window, cx);
        view.run_menu_action(Action::RelativeMouse, window, cx);
        assert!(view.relative.enabled);
    });
    cx.run_until_parked();
    let desktop = view.read_with(cx, |v, _| v.bounds.unwrap());
    let at = desktop.center();
    let outside = gpui::point(at.x, desktop.top() - px(1.));
    cx.simulate_mouse_down(at, Left, Modifiers::default());
    cx.simulate_mouse_move(outside, Left, Modifiers::default());
    cx.simulate_mouse_up(outside, Left, Modifiers::default());
    cx.simulate_mouse_up(at, Left, Modifiers::default());
    view.read_with(cx, |v, _| {
        assert!(v.physical_buttons.is_empty());
        assert!(v.relative.enabled && !v.relative.captured());
    });
    cx.simulate_mouse_down(at, Left, Modifiers::default());
    cx.simulate_keystrokes("w");
    view.read_with(cx, |v, _| {
        assert!(v.captures_keyboard());
        assert!(!v.relative.captured());
    });
    cx.simulate_mouse_up(at, Left, Modifiers::default());
    cx.run_until_parked();
    view.read_with(cx, |v, _| {
        assert!(v.physical_buttons.is_empty());
        // A test window has no native pointer to lock.
        assert_eq!(v.notice, Some(i18n_key::RDP_RELATIVE_MOUSE_FAILED));
    });
}

#[gpui::test]
fn connection_details_show_the_painted_frame_rate_and_refresh_to_zero_when_idle(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, session) = connected_desktop(app);
    cx.simulate_resize(size(px(250.), px(220.)));
    cx.update(|_, cx| cx.set_global(PaintedMetrics::default()));
    open_menu(&view, cx, Page::Actions);
    for key in ["end", "up", "up", "enter"] {
        press(cx, key, false);
        release(cx, key);
    }
    cx.run_until_parked();
    let fps =
        |cx: &mut VisualTestContext| cx.update(|_, cx| cx.global::<PaintedMetrics>().fps.clone());
    assert_eq!(fps(cx), "1 FPS");
    for sequence in 2..=5 {
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(200));
        session.paint_frame(&view, cx, sequence, sequence as u8);
    }
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(200));
    cx.run_until_parked();
    assert_eq!(fps(cx), "4 FPS");
    cx.background_executor
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(fps(cx), "0 FPS");
}

#[gpui::test]
fn tunnel_and_rdp_rtt_are_separate_and_age_without_new_frames(app: &mut gpui::TestAppContext) {
    use rustterm::session::SshLatency;
    use std::time::Duration;
    let (view, cx, _session) = connected_desktop(app);
    let now = cx.background_executor.now();
    let (_tx, rx) = watch::channel(SshLatency {
        last_reply: Some((now, Duration::from_millis(186))),
        pending_since: None,
    });
    cx.update(|window, cx| {
        cx.set_global(PaintedMetrics::default());
        window.toggle_fullscreen();
    });
    view.update(&mut cx.cx, |view, cx| {
        view.toolbar_pinned = true;
        view.toolbar_metrics = true;
        view.ssh_latency = Some(rx);
        view.quality = Some(view.performance.quality(rustterm::rdp::RdpPerformance {
            network_rtt: Some((now, Duration::from_millis(18))),
            ..Default::default()
        }));
        cx.notify();
    });
    cx.run_until_parked();
    open_menu(&view, cx, Page::ConnectionInfo);
    cx.run_until_parked();
    cx.update(|_, cx| {
        let metrics = cx.global::<PaintedMetrics>();
        assert_eq!(metrics.rtt, "18 ms");
        assert_eq!(metrics.ssh, "186 ms");
    });
    cx.background_executor.advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    cx.update(|_, cx| {
        let metrics = cx.global::<PaintedMetrics>();
        assert!(metrics.rtt.contains('5') && metrics.ssh.contains('5'));
        assert_eq!(view.read(cx).live_metrics.rtt_label(), "SSH — ms");
    });
}

#[gpui::test]
fn opening_connection_details_shows_the_latest_rtt_before_the_next_toolbar_tick(
    app: &mut gpui::TestAppContext,
) {
    use std::time::Duration;
    let (view, cx, _session) = connected_desktop(app);
    cx.update(|window, cx| {
        cx.set_global(PaintedMetrics::default());
        window.toggle_fullscreen();
        view.update(cx, |view, cx| {
            view.toolbar_metrics = true;
            view.toolbar_pinned = true;
            cx.notify();
        });
    });
    cx.run_until_parked();
    let metrics = cx.debug_bounds("rdp-toolbar-metrics").unwrap().center();
    view.update(&mut cx.cx, |view, cx| {
        view.quality = Some(view.performance.quality(rustterm::rdp::RdpPerformance {
            network_rtt: Some((cx.background_executor().now(), Duration::from_millis(18))),
            ..Default::default()
        }));
    });
    cx.simulate_click(metrics, Modifiers::default());
    let rtt =
        |cx: &mut VisualTestContext| cx.update(|_, cx| cx.global::<PaintedMetrics>().rtt.clone());
    assert_eq!(rtt(cx), "18 ms");
    cx.background_executor
        .advance_clock(Duration::from_secs(31));
    cx.run_until_parked();
    let stale = rtt(cx);
    assert!(stale.contains("18 ms") && stale.contains("31"), "{stale:?}");
}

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

fn press(cx: &mut VisualTestContext, key: &'static str, is_held: bool) {
    cx.simulate_event(KeyDownEvent {
        keystroke: Keystroke::parse(key).unwrap(),
        is_held,
        prefer_character_input: false,
    });
}

fn release(cx: &mut VisualTestContext, key: &'static str) {
    cx.simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse(key).unwrap(),
    });
}

#[gpui::test]
fn holding_ctrl_c_keeps_the_original_remote_copy_pending(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    take_control(&view, cx);
    let revision = |cx: &VisualTestContext| view.read_with(cx, |v, _| v.clipboard.revision());
    let before = revision(cx);
    press(cx, "ctrl-c", false);
    let first = revision(cx);
    assert_ne!(first, before);
    // X11 coalesces auto-repeat releases but leaves is_held false on each press.
    for held in [true, false] {
        press(cx, "ctrl-c", held);
        assert_eq!(revision(cx), first);
        view.read_with(cx, |v, _| {
            assert!(v.clipboard.awaiting_copy_offer());
            assert!(v.pressed_keys.contains(&0x2e), "C must stay down remotely");
        });
    }
    release(cx, "c");
    assert!(!view.read_with(cx, |v, _| v.pressed_keys.contains(&0x2e)));
    press(cx, "ctrl-c", false);
    assert_ne!(revision(cx), first);
    release(cx, "c");
}

#[gpui::test]
fn print_screen_releases_when_alt_changes_the_xkb_name(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    take_control(&view, cx);
    for (down, up) in [("print", "sys_req"), ("alt-sys_req", "print")] {
        press(cx, down, false);
        view.read_with(cx, |v, _| {
            assert!(v.pressed_keys.contains(&0xe037), "{down}")
        });
        release(cx, up);
        view.read_with(cx, |v, _| {
            assert!(!v.pressed_keys.contains(&0xe037), "{up}")
        });
    }
}

#[gpui::test]
fn windowed_menu_escape_returns_to_the_keyboard_trigger(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    // The workspace routes Shift+Tab through GPUI's focus order.
    cx.update(|window, cx| window.focus_prev(cx)); // Fullscreen
    for page in [Page::Actions, Page::Display] {
        let trigger = cx.update(|window, cx| {
            window.focus_prev(cx);
            window.focused(cx).unwrap()
        });
        press(cx, "enter", false);
        release(cx, "enter");
        cx.update(|window, cx| {
            let view = view.read(cx);
            assert!(view.menu_trigger() == Some(page) && view.menu_focus.is_focused(window));
        });
        press(cx, "escape", false);
        release(cx, "escape");
        cx.update(|window, cx| {
            assert!(view.read(cx).menu.is_none());
            assert!(trigger.is_focused(window), "Escape lost the menu button");
        });
    }
}

#[gpui::test]
fn changing_scale_without_remote_control_returns_to_the_keyboard_trigger(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    let tap = |cx: &mut VisualTestContext, key| {
        press(cx, key, false);
        release(cx, key);
    };
    for fullscreen in [true, false] {
        if fullscreen {
            set_fullscreen_list(&view, &[], cx);
            press(cx, "ctrl-alt-home", false);
            release(cx, "home");
        } else {
            let exit = cx.debug_bounds("rdp-exit-fullscreen").unwrap();
            cx.simulate_click(exit.center(), Modifiers::default());
            cx.update(|window, cx| {
                window.focus_prev(cx); // Fullscreen
                window.focus_prev(cx); // Actions
                window.focus_prev(cx); // Display
            });
        }
        let trigger = cx.update(|window, cx| window.focused(cx).unwrap());
        tap(cx, "down");
        if fullscreen {
            tap(cx, "right");
        }
        tap(cx, "end");
        if !fullscreen {
            tap(cx, "up");
        }
        tap(cx, "enter");
        cx.update(|window, cx| {
            let v = view.read(cx);
            assert!(v.menu.is_none() && !v.captures_keyboard());
            assert_eq!(v.zoom, if fullscreen { Zoom::Actual } else { Zoom::Fit });
            assert!(
                trigger.is_focused(window),
                "lost keyboard navigation after changing scale"
            );
        });
        tap(cx, "down");
        cx.update(|window, cx| assert!(view.read(cx).menu_focus.is_focused(window)));
        tap(cx, "escape");
    }
}

#[gpui::test]
fn windowed_menu_activation_does_not_resume_on_repeat_after_switching_windows(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    cx.update(|window, cx| window.focus_prev(cx)); // Fullscreen
    for page in [Page::Actions, Page::Display] {
        cx.update(|window, cx| window.focus_prev(cx));
        press(cx, "space", false);
        crate::app::switch_windows(cx);
        press(cx, "space", true);
        release(cx, "space");
        assert!(view.read_with(cx, |v, _| v.menu.is_none()));
        press(cx, "space", false);
        release(cx, "space");
        assert!(view.read_with(cx, |v, _| v.menu_trigger() == Some(page)));
        press(cx, "escape", false);
        release(cx, "escape");
    }
}

#[gpui::test]
fn windowed_menu_stays_closed_when_a_cancelled_enter_repeats(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    let trigger = cx.update(|window, cx| {
        window.focus_prev(cx); // Fullscreen
        window.focus_prev(cx); // Actions
        window.focused(cx).unwrap()
    });
    press(cx, "up", false);
    release(cx, "up");
    assert!(view.read_with(cx, |v, _| visible_action(v).1 == Action::Disconnect));
    press(cx, "enter", false);
    press(cx, "escape", false);
    release(cx, "escape");
    cx.update(|window, _| assert!(trigger.is_focused(window)));
    // X11 can repeat a held Enter without setting the repeat flag.
    press(cx, "enter", false);
    release(cx, "enter");
    view.read_with(cx, |v, _| {
        assert!(v.state == State::Connected);
        assert!(v.menu.is_none(), "a cancelled Enter reopened the menu");
    });
    press(cx, "enter", false);
    release(cx, "enter");
    assert!(view.read_with(cx, |v, _| v.menu_trigger() == Some(Page::Actions)));
}

#[cfg(target_os = "linux")]
fn choose_by_keyboard(view: &Entity<RdpView>, cx: &mut VisualTestContext, action: Action) {
    for _ in 0..ACTIONS.len() {
        press(cx, "down", false);
        release(cx, "down");
        if view.read_with(cx, |v, _| v.selected_menu_action() == Some(action)) {
            break;
        }
    }
    assert!(view.read_with(cx, |v, _| v.selected_menu_action() == Some(action)));
    press(cx, "enter", false);
    release(cx, "enter");
    cx.run_until_parked();
}

#[cfg(target_os = "linux")]
fn keyboard_clipboard_action(view: &Entity<RdpView>, cx: &mut VisualTestContext, action: Action) {
    let trigger = cx.update(|window, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("local text".into()));
        window.focus_prev(cx); // Fullscreen
        window.focus_prev(cx); // Actions
        window.focused(cx).unwrap()
    });
    choose_by_keyboard(view, cx, action);
    cx.update(|window, cx| {
        assert!(view.read(cx).menu.is_none());
        assert!(trigger.is_focused(window));
        assert!(!view.read(cx).captures_keyboard());
    });
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn keyboard_clipboard_send_reaches_the_remote_confirmation_step(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    keyboard_clipboard_action(&view, cx, Action::SendClipboard);
    view.read_with(cx, |v, _| {
        let waiting = tr(i18n_key::RDP_WAITING_FOR_REMOTE_CLIPBOARD_CONFIRMATION);
        assert!(
            v.clipboard
                .feedback_text()
                .is_some_and(|text| text.contains(waiting))
        );
    });
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn leaving_the_keyboard_toolbar_cancels_a_late_clipboard_reply(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    keyboard_clipboard_action(&view, cx, Action::CopyRemote);
    let revision = view.read_with(cx, |v, _| v.clipboard.revision());
    cx.update(|window, cx| window.blur(cx));
    cx.run_until_parked();
    view.update_in(cx, |v, window, cx| v.focus.focus(window, cx));
    cx.run_until_parked();
    view.update_in(cx, |v, window, cx| {
        v.handle_event(
            RdpEvent::Clipboard {
                revision,
                event: RdpClipboardEvent::Text("late reply".into()),
            },
            window,
            cx,
        );
        assert_eq!(v.read_clipboard(cx), Ok(Some("local text".into())));
    });
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn keyboard_clipboard_copy_receives_only_the_requested_text(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    keyboard_clipboard_action(&view, cx, Action::CopyRemote);
    view.update_in(cx, |v, window, cx| {
        let revision = v.clipboard.revision();
        for text in ["remote text", "unsolicited update"] {
            for event in [
                RdpClipboardEvent::Offer,
                RdpClipboardEvent::Text(text.into()),
            ] {
                v.handle_event(RdpEvent::Clipboard { revision, event }, window, cx);
            }
            assert_eq!(v.read_clipboard(cx), Ok(Some("remote text".into())));
        }
    });
}

#[gpui::test]
fn windowed_menu_arrows_open_the_focused_button_and_escape_returns_to_it(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    let zoom = view.read_with(cx, |v, _| v.zoom);
    cx.update(|window, cx| window.focus_prev(cx)); // Fullscreen
    for (page, key, expected) in [
        (Page::Actions, "up", Action::Disconnect),
        (Page::Display, "down", Action::Scale(zoom)),
    ] {
        let trigger = cx.update(|window, cx| {
            window.focus_prev(cx);
            window.focused(cx).unwrap()
        });
        press(cx, "ctrl-up", false);
        release(cx, "up");
        press(cx, key, true);
        release(cx, key);
        assert!(view.read_with(cx, |v, _| v.menu.is_none()));
        press(cx, key, false);
        cx.update(|window, cx| {
            let v = view.read(cx);
            assert!(
                v.menu_trigger() == Some(page),
                "{key} did not open the focused menu"
            );
            assert!(v.menu_focus.is_focused(window));
            assert!(
                v.menu_rows()
                    .any(|(i, a)| i == v.menu_index && a == expected)
            );
        });
        press(cx, "escape", false);
        release(cx, "escape");
        // An X11 repeat can look like a fresh press while the arrow is still down.
        press(cx, key, false);
        release(cx, key);
        cx.update(|window, cx| {
            assert!(trigger.is_focused(window));
            assert!(view.read(cx).menu.is_none());
            assert!(view.read(cx).state == State::Connected);
        });
    }
}

#[gpui::test]
fn windowed_display_menu_confirms_the_current_scale(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    for expected in [Zoom::Actual, Zoom::Fit] {
        open_menu(&view, cx, Page::Display);
        run(&view, cx, Action::Scale(expected));
        open_menu(&view, cx, Page::Display);
        press(cx, "enter", false);
        release(cx, "enter");
        view.read_with(cx, |view, _| {
            assert!(view.menu.is_none());
            assert!(view.zoom == expected, "Enter changed the displayed scale");
        });
    }
    cx.update(|window, cx| {
        window.toggle_fullscreen();
        view.update(cx, |_, cx| cx.notify());
    });
    cx.run_until_parked();
    open_menu(&view, cx, Page::Actions);
    for key in ["right", "enter"] {
        press(cx, key, false);
        release(cx, key);
    }
    view.read_with(cx, |view, _| {
        assert!(view.menu.is_none());
        assert_eq!(view.zoom, Zoom::Fit);
    });
}

#[gpui::test]
fn display_menu_opens_with_resolution_and_scale_after_scrolling_actions(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    cx.simulate_resize(size(px(540.), px(176.)));
    view.update_in(cx, |view, window, cx| {
        view.handle_event(RdpEvent::DisplayControlReady(true), window, cx);
        view.handle_event(RdpEvent::RefreshReady(true), window, cx);
    });
    cx.run_until_parked();
    open_menu(&view, cx, Page::Display);
    run(&view, cx, Action::Scale(Zoom::Fit));
    select_disconnect(&view, cx);
    press(cx, "escape", false);
    release(cx, "escape");
    open_menu(&view, cx, Page::Display);
    cx.run_until_parked();
    view.read_with(cx, |v, _| {
        assert!(v.menu_page == Page::Display);
        let scroll = &v.menu_scroll;
        for row in [0, v.selected_menu_row().unwrap()] {
            let item = scroll.bounds_for_item(row).unwrap() + scroll.offset();
            assert!(
                crate::app::ui::fully_visible(item, scroll.bounds()),
                "Display row {row} inherited the actions menu scroll position"
            );
        }
    });
}

#[gpui::test]
fn fullscreen_display_end_reveals_resolution_and_scale(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    cx.simulate_resize(size(px(540.), px(160.)));
    set_fullscreen_list(&view, &[], cx);
    open_menu(&view, cx, Page::Actions);
    for key in ["right", "end"] {
        press(cx, key, false);
        release(cx, key);
        cx.run_until_parked();
    }
    view.read_with(cx, |v, _| {
        assert!(v.menu_page == Page::Display);
        let scroll = &v.menu_scroll;
        let last = v.menu_rows().count() - 1;
        assert_eq!(visible_action(v).0, last);
        let summary = scroll.bounds_for_item(last + 1).unwrap() + scroll.offset();
        assert!(
            ui::fully_visible(summary, scroll.bounds()),
            "End left the display summary below the viewport"
        );
    });
    // When only one row fits, keep the highlighted command readable.
    cx.simulate_resize(size(px(540.), px(96.)));
    cx.run_until_parked();
    for key in ["home", "end"] {
        press(cx, key, false);
        release(cx, key);
        cx.run_until_parked();
    }
    view.read_with(cx, |v, _| {
        assert_eq!(visible_action(v).0, v.menu_rows().count() - 1)
    });
}

#[gpui::test]
fn windowed_actions_keep_the_highlight_visible_on_resize(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    select_disconnect(&view, cx);
    cx.simulate_resize(size(px(540.), px(176.)));
    cx.run_until_parked();
    let scroll = view.read_with(cx, |view, _| {
        let (row, action) = visible_action(view);
        assert!(action == Action::Disconnect && row > 0);
        view.menu_scroll.clone()
    });
    assert!(scroll.offset().y < px(0.));
    cx.simulate_event(gpui::ScrollEvent {
        position: scroll.bounds().center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(400.))),
        ..Default::default()
    });
    view.update(&mut cx.cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert_eq!(scroll.offset().y, px(0.), "repaint undid manual scrolling");
    cx.simulate_resize(size(px(540.), px(160.)));
    cx.run_until_parked();
    assert_eq!(scroll.offset().y, px(0.), "resize undid manual scrolling");

    // The selected disconnect action is now outside the viewport.
    press(cx, "enter", false);
    press(cx, "enter", true);
    release(cx, "enter");
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        assert!(
            view.state == State::Connected,
            "activated an offscreen disconnect"
        );
        assert!(view.menu.is_some() && visible_action(view).1 == Action::Disconnect);
    });
    press(cx, "enter", false);
    release(cx, "enter");
    view.read_with(cx, |view, _| assert!(view.state == State::Disconnected));
}

fn visible_action(view: &RdpView) -> (usize, Action) {
    let (row, (_, action)) = view
        .menu_rows()
        .enumerate()
        .find(|(_, (i, _))| *i == view.menu_index)
        .unwrap();
    assert!(view.menu_action_enabled(action));
    let scroll = &view.menu_scroll;
    let rect = scroll.bounds_for_item(row).unwrap() + scroll.offset();
    assert!(
        crate::app::ui::fully_visible(rect, scroll.bounds()),
        "{rect:?} outside {:?}",
        scroll.bounds()
    );
    (row, action)
}

#[gpui::test]
fn windowed_actions_page_past_disabled_rows_and_stop_at_the_edges(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    cx.simulate_resize(size(px(540.), px(176.)));
    cx.run_until_parked();
    select_disconnect(&view, cx);
    let row = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| visible_action(v).0);
    let end = row(cx);
    press(cx, "pageup", false);
    release(cx, "pageup");
    assert!(
        (1..end).contains(&row(cx)),
        "Page Up did not move one screen"
    );
    for _ in 0..2 {
        press(cx, "pagedown", false);
        release(cx, "pagedown");
        assert_eq!(row(cx), end);
    }
}

#[gpui::test]
fn connection_information_scrolls_in_a_short_window(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    cx.update(|_, cx| cx.set_global(PaintedMetrics::default()));
    cx.simulate_resize(size(px(540.), px(204.)));
    cx.run_until_parked();
    open_menu(&view, cx, Page::Actions);
    let tap = |cx: &mut VisualTestContext, key: &'static str| {
        press(cx, key, false);
        release(cx, key);
        cx.run_until_parked();
    };
    for key in ["end", "up", "up", "enter"] {
        tap(cx, key);
    }
    let scroll = view.read_with(cx, |view, _| {
        assert!(view.menu_page == Page::ConnectionInfo);
        view.menu_scroll.clone()
    });
    let bottom = -scroll.max_offset().y;
    assert!(bottom < px(0.));
    assert_eq!(scroll.offset().y, px(0.));
    cx.update(|_, cx| assert!(cx.global::<PaintedMetrics>().clipboard.is_empty()));
    tap(cx, "down");
    let line = scroll.offset().y;
    assert!(line < px(0.));
    tap(cx, "up");
    assert_eq!(scroll.offset().y, px(0.));
    press(cx, "enter", false);
    tap(cx, "pagedown");
    let page = scroll.offset().y;
    assert!(page < line);
    release(cx, "enter");
    cx.run_until_parked();
    assert_eq!(
        scroll.offset().y,
        page,
        "Enter interrupted reading the details"
    );
    tap(cx, "pageup");
    assert_eq!(scroll.offset().y, px(0.));
    tap(cx, "end");
    assert_eq!(scroll.offset().y, bottom);
    cx.update(|_, cx| assert!(!cx.global::<PaintedMetrics>().clipboard.is_empty()));
    tap(cx, "home");
    assert_eq!(scroll.offset().y, px(0.));
    tap(cx, "escape");
    cx.update(|window, cx| {
        let view = view.read(cx);
        assert!(view.menu_page == Page::Actions && view.menu_focus.is_focused(window));
        assert!(view.pressed_keys.is_empty());
    });
}

#[gpui::test]
fn paging_keyboard_help_keeps_a_split_shortcut_readable(app: &mut gpui::TestAppContext) {
    let (view, cx, _connection) = connected_desktop(app);
    cx.simulate_resize(size(px(540.), px(180.)));
    cx.run_until_parked();
    open_menu(&view, cx, Page::Actions);
    let tap = |cx: &mut VisualTestContext, key| {
        press(cx, key, false);
        release(cx, key);
        cx.run_until_parked();
    };
    for key in ["end", "up", "enter"] {
        tap(cx, key);
    }
    let scroll = view.read_with(cx, |v, _| v.menu_scroll.clone());
    let chord = "rdp-shortcut-Ctrl+Alt+End";
    // Put the page boundary through the shortcut regardless of font metrics.
    let delta = cx.debug_bounds(chord).unwrap().center().y - scroll.bounds().bottom();
    cx.simulate_resize(size(px(540.), px(180.) + delta));
    cx.run_until_parked();
    let row = cx.debug_bounds(chord).unwrap();
    assert!(row.top() < scroll.bounds().bottom() && row.bottom() > scroll.bounds().bottom());
    press(cx, "space", false);
    tap(cx, "pagedown");
    assert!(
        ui::fully_visible(cx.debug_bounds(chord).unwrap(), scroll.bounds()),
        "Page Down left half of the shortcut on the previous page"
    );
    tap(cx, "pageup");
    assert_eq!(scroll.offset().y, px(0.));
    release(cx, "space");
    cx.update(|window, cx| {
        let v = view.read(cx);
        assert!(v.menu_page == Page::KeyboardHelp && v.menu_focus.is_focused(window));
    });
}

#[gpui::test]
fn keyboard_help_stays_readable_and_esc_returns_to_the_menu(app: &mut gpui::TestAppContext) {
    let (view, cx, _connection) = connected_desktop(app);
    open_menu(&view, cx, Page::Actions);
    for key in ["end", "up", "enter"] {
        press(cx, key, false);
        release(cx, key);
    }
    cx.background_executor
        .advance_clock(std::time::Duration::from_secs(7));
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert!(
            view.read(cx).menu_focus.is_focused(window),
            "help closed before the user dismissed it"
        )
    });
    for key in [
        "rdp-shortcut-Ctrl+Alt",
        "rdp-shortcut-Ctrl+Alt+Home",
        "rdp-shortcut-Ctrl+Alt+End",
        "rdp-shortcut-↓ / ↑",
        "rdp-shortcut-Ctrl+C",
        "rdp-shortcut-Ctrl+V",
        "rdp-shortcut-Ctrl+Shift+C",
        "rdp-shortcut-Ctrl+Shift+V",
    ] {
        assert!(cx.debug_bounds(key).is_some(), "{key}");
    }
    press(cx, "escape", false);
    release(cx, "escape");
    cx.update(|window, cx| {
        let view = view.read(cx);
        assert!(view.menu_focus.is_focused(window));
        assert!(view.menu_page == Page::Actions);
        assert!(
            view.menu_rows()
                .any(|(i, a)| i == view.menu_index && a == Action::KeyboardHelp)
        );
    });
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn microphone_pause_survives_desktop_replacement_but_not_a_new_tab(app: &mut gpui::TestAppContext) {
    use rustterm::config::{Profile, RdpConfig};
    let (_dir, ws, ref mut cx) =
        crate::app::workspace::test_support::workspace(app, Default::default());
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let profile = Profile::rdp(
        "Desktop",
        RdpConfig {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            username: "test".into(),
            audio_input: true,
            ..Default::default()
        },
    );
    let open = |replace, cx: &mut VisualTestContext| {
        let view = ws.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.open_test_desktop(&profile, replace, window, cx)
        });
        cx.run_until_parked();
        view
    };
    let first = open(None, cx);
    let _frames = first.update(cx, |view, cx| {
        cx.notify();
        view.simulate_desktop()
    });
    cx.run_until_parked();
    open_menu(&first, cx, Page::Actions);
    run(&first, cx, Action::Microphone);
    let id = first.update(cx, |view, cx| {
        assert!(view.audio.microphone_paused);
        view.disconnect_if_running(cx);
        view.index
    });
    let replacement = open(Some(id), cx);
    assert_ne!(first.entity_id(), replacement.entity_id());
    cx.read(|cx| {
        assert!(
            replacement.read(cx).audio.microphone_paused,
            "reconnect resumed a paused microphone"
        )
    });
    let fresh = open(None, cx);
    cx.read(|cx| assert!(!fresh.read(cx).audio.microphone_paused));
}

#[gpui::test]
fn actual_viewport_pans_both_axes_only_after_release(app: &mut gpui::TestAppContext) {
    let (view, cx, _connection) = connected_desktop(app);
    view.update_in(cx, |view, window, cx| {
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(32.), px(24.)));
        view.bounds = Some(bounds);
        view.desktop_size = view.image_size;
        view.device_scale = 2.;
        view.zoom = Zoom::Actual;
        view.release_control(cx);
        let wheel = gpui::ScrollEvent {
            position: bounds.center(),
            delta: gpui::ScrollDelta::Pixels(point(px(-5.), px(-3.))),
            ..Default::default()
        };
        view.scroll(&wheel, window, cx);
        assert_eq!(view.remote_position(bounds.origin, false), Some((10, 6)));
        view.scroll(
            &gpui::ScrollEvent {
                delta: gpui::ScrollDelta::Lines(point(0., -3.)),
                ..wheel.clone()
            },
            window,
            cx,
        );
        assert_eq!(view.remote_position(bounds.origin, false), Some((10, 48)));
        view.control = control::KeyboardControl::Suspended;
        view.scroll(&wheel, window, cx);
        assert_eq!(view.remote_position(bounds.origin, false), Some((10, 48)));
        view.control = control::KeyboardControl::LocalShortcuts;
        view.scroll(&wheel, window, cx);
        assert_eq!(view.remote_position(bounds.origin, false), Some((10, 48)));
        view.relative.enabled = true;
        view.release_control(cx);
        assert!(view.relative.enabled && !view.relative.captured());
        view.scroll(&wheel, window, cx);
        assert_eq!(view.remote_position(bounds.origin, false), Some((20, 48)));
        view.scroll(
            &gpui::ScrollEvent {
                modifiers: Modifiers::control() | Modifiers::shift() | Modifiers::alt(),
                ..wheel
            },
            window,
            cx,
        );
        assert_eq!(view.remote_position(bounds.origin, false), Some((26, 48)));
        assert!(view.relative.enabled);
    });
}

#[gpui::test]
fn actual_viewport_wheel_reaches_the_sides_of_a_wide_desktop(app: &mut gpui::TestAppContext) {
    let (view, cx, _connection) = connected_desktop(app);
    open_menu(&view, cx, Page::Display);
    run(&view, cx, Action::Scale(Zoom::Actual));
    cx.simulate_scale_factor_change(1.);
    let scroll = |cx: &mut VisualTestContext, delta, modifiers| {
        let position = view.read_with(cx, |v, _| v.bounds.unwrap().center());
        cx.simulate_event(gpui::ScrollEvent {
            position,
            delta,
            modifiers,
            ..Default::default()
        });
        cx.run_until_parked();
        view.read_with(cx, |v, _| v.remote_position(position, false).unwrap())
    };
    let wheel = |cx: &mut VisualTestContext, x, y, modifiers| {
        scroll(cx, gpui::ScrollDelta::Lines(point(x, y)), modifiers)
    };
    // Only width overflows. A vertical wheel should reach the right edge.
    cx.simulate_resize(size(px(96.), px(220.)));
    cx.run_until_parked();
    let center = view.read_with(cx, |v, _| {
        let bounds = v.bounds.unwrap();
        assert_eq!(v.pan_limits(bounds), (32., 0.));
        v.remote_position(bounds.center(), false).unwrap()
    });
    let swipe = gpui::ScrollDelta::Pixels(point(px(0.), px(-40.)));
    assert_eq!(scroll(cx, swipe, Modifiers::default()), center);
    assert_eq!(wheel(cx, 0., -1., Modifiers::control()), center);
    assert_eq!(
        wheel(cx, 0., -1., Modifiers::default()),
        (center.0 + 32, center.1)
    );
    // Both axes overflow. Shift chooses horizontal whether the platform
    // reports the original wheel axis or has already converted it.
    cx.simulate_resize(size(px(96.), px(104.)));
    cx.run_until_parked();
    let left = wheel(cx, 0., 1., Modifiers::shift());
    assert_eq!(left.0, center.0);
    assert_eq!(
        wheel(cx, -1., 0., Modifiers::shift()),
        (left.0 + 32, left.1)
    );
    let bottom = wheel(cx, 0., -1., Modifiers::default());
    assert!(bottom.1 > left.1 && bottom.0 == left.0 + 32);
    assert!(view.read_with(cx, |v, _| v.pressed_keys.is_empty()));
    take_control(&view, cx);
    assert_eq!(wheel(cx, 0., 1., Modifiers::shift()), bottom);
    assert!(view.read_with(cx, |v, _| v.pressed_keys.contains(&0x2a)));
}

#[gpui::test]
fn actual_viewport_saves_one_position_after_continuous_scrolling(app: &mut gpui::TestAppContext) {
    let (view, cx, _connection) = connected_desktop(app);
    let mut events = cx.cx.events(&view);
    let mut saved_positions = || {
        std::iter::from_fn(|| events.try_recv().ok())
            .filter_map(|event| match event {
                PaneEvent::RdpViewChanged { view, .. } => Some(view.pan),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let scroll = |cx: &mut VisualTestContext| {
        view.update_in(cx, |view, window, cx| {
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(64.), px(48.)));
            view.bounds = Some(bounds);
            view.device_scale = 1.;
            view.zoom = Zoom::Actual;
            view.release_control(cx);
            let wheel = gpui::ScrollEvent {
                position: bounds.center(),
                delta: gpui::ScrollDelta::Pixels(point(px(-2.), px(-3.))),
                ..Default::default()
            };
            for _ in 0..8 {
                view.scroll(&wheel, window, cx);
            }
            (
                view.remote_position(bounds.origin, false),
                view.view_state().pan,
            )
        })
    };
    let (origin, expected) = scroll(cx);
    assert_eq!(origin, Some((16, 24)));
    assert!(saved_positions().is_empty());
    advance_resize(cx, 500);
    assert_eq!(saved_positions(), vec![expected]);
    let (origin, last) = scroll(cx);
    assert_eq!(origin, Some((32, 48)));
    view.update(&mut cx.cx, |view, cx| {
        assert_eq!(view.take_pending_view().unwrap().pan, last);
        view.close(cx);
    });
    advance_resize(cx, 500);
    assert!(saved_positions().is_empty());
}

#[gpui::test]
fn actual_viewport_keeps_the_viewed_region_across_display_choices(app: &mut gpui::TestAppContext) {
    let (view, cx, _connection) = connected_desktop(app);
    view.update_in(cx, |view, window, cx| {
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(64.), px(48.)));
        view.bounds = Some(bounds);
        view.desktop_size = view.image_size;
        view.device_scale = 1.;
        view.zoom = Zoom::Actual;
        view.release_control(cx);
        view.scroll(
            &gpui::ScrollEvent {
                position: bounds.center(),
                delta: gpui::ScrollDelta::Pixels(point(px(-52.), px(-31.))),
                ..Default::default()
            },
            window,
            cx,
        );
        let saved = view.view_state().pan;
        for zoom in [Zoom::Fit, Zoom::Actual, Zoom::Actual] {
            view.toggle_menu(Page::Display, window, cx);
            view.run_menu_action(Action::Scale(zoom), window, cx);
            assert_eq!(view.view_state().pan, saved);
            if zoom == Zoom::Actual {
                assert_eq!(view.remote_position(bounds.origin, false), Some((52, 31)));
            }
        }
    });
}

#[gpui::test]
fn actual_viewport_tracks_the_painted_size_and_preserves_axes_that_temporarily_fit(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _connection) = connected_desktop(app);
    view.update_in(cx, |view, window, cx| {
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(64.), px(48.)));
        view.desktop_size = (1920, 1080); // New layout announced before its first frame.
        view.device_scale = 1.;
        view.zoom = Zoom::Actual;
        view.release_control(cx);
        let edge = gpui::ScrollEvent {
            position: bounds.center(),
            delta: gpui::ScrollDelta::Pixels(point(px(-500.), px(-500.))),
            ..Default::default()
        };
        view.bounds = Some(bounds);
        view.scroll(&edge, window, cx);
        assert_eq!(view.view_state().pan, (u16::MAX, u16::MAX));
        let wide = Bounds::new(bounds.origin, size(px(200.), px(48.)));
        view.bounds = Some(wide);
        view.scroll(
            &gpui::ScrollEvent {
                delta: gpui::ScrollDelta::Pixels(point(px(0.), px(20.))),
                ..edge
            },
            window,
            cx,
        );
        view.bounds = Some(bounds);
        assert_eq!(view.remote_position(bounds.origin, false), Some((64, 28)));
    });
}

#[gpui::test]
fn control_hint_keeps_the_fullscreen_title_and_controls_in_place(app: &mut gpui::TestAppContext) {
    let (view, cx, _connection) = connected_desktop(app);
    cx.update(|window, cx| {
        window.toggle_fullscreen();
        view.update(cx, |view, cx| {
            view.toolbar_pinned = true;
            cx.notify();
        });
    });
    let title = cx.debug_bounds("rdp-session-title").unwrap();
    let exit = cx.debug_bounds("rdp-exit-fullscreen").unwrap();
    let hint = cx.debug_bounds("rdp-control-hint").unwrap();
    assert_eq!(hint.intersect(&title), hint);
    take_control(&view, cx);
    view.update(&mut cx.cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert!(cx.debug_bounds("rdp-control-hint").is_none());
    assert_eq!(cx.debug_bounds("rdp-session-title").unwrap(), title);
    assert_eq!(cx.debug_bounds("rdp-exit-fullscreen").unwrap(), exit);
}

#[cfg(target_os = "linux")]
fn receive_files(view: &Entity<RdpView>, cx: &mut VisualTestContext, id: u64) -> u64 {
    let revision = view.update_in(cx, |v, window, cx| {
        let revision = v.clipboard.revision();
        v.clipboard.capture_export(Ok(None), None);
        v.file_export_snapshot = Some(cx.background_executor().spawn(std::future::pending()));
        v.handle_event(
            super::super::test_support::file_offer(revision, id),
            window,
            cx,
        );
        assert!(matches!(
            v.active_transfer(),
            Some((TransferSource::RdpReceive(current), Direction::Download)) if current == id
        ));
        revision
    });
    cx.run_until_parked();
    revision
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn cancelling_from_the_actions_menu_never_stops_a_replacement_transfer(
    app: &mut gpui::TestAppContext,
) {
    for keyboard in [true, false] {
        let (view, cx, _session) = connected_desktop(app);
        receive_files(&view, cx, 7);
        open_menu(&view, cx, Page::Actions);
        let point = view.read_with(cx, |v, _| {
            let row = v
                .menu_rows()
                .position(|(_, action)| action == Action::CancelFiles)
                .unwrap()
                + usize::from(v.menu_transfer().is_some());
            v.menu_scroll.bounds_for_item(row).unwrap().center() + v.menu_scroll.offset()
        });
        cx.simulate_mouse_move(point, None, Modifiers::default());
        if keyboard {
            press(cx, "enter", false);
        } else {
            cx.simulate_mouse_down(point, MouseButton::Left, Modifiers::default());
        }
        receive_files(&view, cx, 8);
        if keyboard {
            release(cx, "enter");
        } else {
            cx.simulate_mouse_up(point, MouseButton::Left, Modifiers::default());
        }
        cx.run_until_parked();
        view.read_with(cx, |v, _| {
            assert_eq!(
                v.incoming_files.as_ref().map(|t| t.offer_id),
                Some(8),
                "stale Cancel stopped a new transfer, keyboard={keyboard}"
            );
            assert!(v.menu.is_some());
        });
        press(cx, "escape", false);
        release(cx, "escape");
        assert!(view.read_with(cx, |v, _| v.menu.is_none()));
        open_menu(&view, cx, Page::Actions);
        assert!(cx.debug_bounds("rdp-active-transfer").is_some());
        cx.simulate_click(point, Modifiers::default());
        assert!(view.read_with(cx, |v, _| v.incoming_files.is_none()));
    }
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn cancelling_a_keyboard_picker_returns_to_actions_without_remote_control(
    app: &mut gpui::TestAppContext,
) {
    for fullscreen in [false, true] {
        let (view, cx, _session) = connected_desktop(app);
        if fullscreen {
            let enter = cx.debug_bounds("rdp-enter-fullscreen").unwrap();
            cx.simulate_click(enter.center(), Modifiers::default());
            press(cx, "ctrl-alt-home", false);
            release(cx, "home");
        } else {
            cx.update(|window, cx| {
                window.focus_prev(cx); // Fullscreen
                window.focus_prev(cx); // Actions
            });
        }
        refresh_folders(&view, cx, &[]);
        for action in [Action::SendFiles, Action::ShareFolder] {
            if action == Action::ShareFolder {
                choose_by_keyboard(&view, cx, Action::SharedFolders);
            }
            choose_by_keyboard(&view, cx, action);
            assert!(cx.debug_bounds("local-picker").is_some());
            // Allow the unpinned toolbar to hide while the picker is open.
            cx.background_executor
                .advance_clock(std::time::Duration::from_secs(2));
            cx.run_until_parked();
            press(cx, "escape", false);
            release(cx, "escape");
            cx.run_until_parked();
            assert!(cx.debug_bounds("local-picker").is_none());
            assert!(!view.read_with(cx, |v, _| v.captures_keyboard()));
            press(cx, "down", false);
            release(cx, "down");
            cx.update(|window, cx| {
                let v = view.read(cx);
                assert!(
                    v.menu_focus.is_focused(window),
                    "lost Actions after cancelling, fullscreen={fullscreen}"
                );
                assert!(v.menu_trigger() == Some(Page::Actions));
            });
        }
    }
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn cancelling_the_file_picker_keeps_an_incoming_transfer(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    take_control(&view, cx);
    let revision = receive_files(&view, cx, 7);
    open_menu(&view, cx, Page::Actions);
    run(&view, cx, Action::SendFiles);
    cx.run_until_parked();
    assert!(cx.debug_bounds("local-picker").is_some());
    for cancel in [false, true] {
        if cancel {
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
        }
        cx.update(|_, cx| {
            let view = view.read(cx);
            assert!(matches!(
                view.active_transfer(),
                Some((_, Direction::Download))
            ));
            assert_eq!(view.incoming_files.as_ref().unwrap().offer_id, 7);
            assert_eq!(view.clipboard.revision(), revision);
            assert_eq!(view.window_state.prompts.is_busy(), !cancel);
            assert_eq!(view.remote_input_enabled(), cancel);
        });
    }
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn picker_dismissal_keys_cannot_repeat_into_the_desktop(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    take_control(&view, cx);
    for key in ["escape", "enter", "space"] {
        open_menu(&view, cx, Page::Actions);
        run(&view, cx, Action::SendFiles);
        cx.run_until_parked();
        if key != "escape" {
            cx.simulate_keystrokes("tab"); // Focus Cancel from the file list.
        }
        press(cx, key, false);
        cx.run_until_parked();
        assert!(view.read_with(cx, |v, _| v.remote_input_enabled()), "{key}");
        press(cx, key, true);
        assert!(
            view.read_with(cx, |v, _| v.pressed_keys.is_empty()),
            "{key} repeated remotely"
        );
        release(cx, key);
        press(cx, key, false);
        assert!(
            view.read_with(cx, |v, _| !v.pressed_keys.is_empty()),
            "fresh {key}"
        );
        press(cx, key, true);
        assert!(view.read_with(cx, |v, _| !v.pressed_keys.is_empty()));
        release(cx, key);
    }
}

#[gpui::test]
fn folder_picker_only_returns_control_to_the_original_active_desktop(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    view.update_in(cx, |view, _, cx| {
        view.update_shared_folders(true, vec![], cx)
    });
    for change in [
        "released", "switched", "hidden", "explicit", "cancel", "confirm",
    ] {
        if change != "released" {
            take_control(&view, cx);
        }
        open_menu(&view, cx, Page::Actions);
        view.update_in(cx, |view, window, cx| {
            view.run_menu_action(Action::SharedFolders, window, cx)
        });
        run(&view, cx, Action::ShareFolder);
        cx.run_until_parked();
        assert!(cx.debug_bounds("local-picker").is_some());
        assert!(!view.read_with(cx, |v, _| v.captures_keyboard()));
        match change {
            "switched" => {
                cx.deactivate_window();
                cx.run_until_parked();
                cx.update(|window, _| window.activate_window());
                cx.run_until_parked();
            }
            "hidden" => view.update_in(cx, |v, _, cx| {
                v.set_visible(false, cx);
                v.set_visible(true, cx);
            }),
            "explicit" => view.update_in(cx, |v, _, cx| v.release_control(cx)),
            _ => {}
        }
        if change == "confirm" {
            let button = cx.debug_bounds("picker-accept").unwrap();
            cx.simulate_click(button.center(), Modifiers::default());
        } else {
            cx.simulate_keystrokes("escape");
        }
        cx.run_until_parked();
        view.read_with(cx, |v, _| {
            assert!(!v.window_state.prompts.is_busy(), "{change}");
            assert_eq!(
                v.remote_input_enabled(),
                matches!(change, "cancel" | "confirm"),
                "{change}"
            );
        });
    }
}

fn advance_resize(cx: &mut VisualTestContext, millis: u64) {
    cx.run_until_parked();
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(millis));
    cx.run_until_parked();
}

fn begin_resize(view: &Entity<RdpView>, cx: &mut VisualTestContext) {
    view.update_in(cx, |view, window, cx| {
        view.handle_event(RdpEvent::DisplayControlReady(true), window, cx);
        view.config.timeout_secs = 2;
        view.zoom = Zoom::Dynamic;
        view.desktop_size = (800, 600);
        view.set_layout_size(
            (
                1600. / view.device_scale,
                900. / view.device_scale + ui::PANE_HEADER_HEIGHT,
            ),
            cx,
        );
    });
}

fn viewport(view: &RdpView, size: (u16, u16)) -> RdpDesktopLayout {
    RdpDesktopLayout {
        size,
        desktop_scale: resolved_desktop_scale(view.config.desktop_scale, view.device_scale),
    }
}

fn viewport_written(view: &Entity<RdpView>, cx: &mut VisualTestContext, size: (u16, u16)) {
    view.update_in(cx, |view, window, cx| {
        view.handle_event(RdpEvent::ViewportSent(viewport(view, size)), window, cx);
    });
}

#[gpui::test]
fn viewport_without_display_control_never_claims_to_be_waiting_for_a_reply(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    begin_resize(&view, cx);
    view.update_in(cx, |view, window, cx| {
        view.handle_event(RdpEvent::DisplayControlReady(false), window, cx);
    });
    for elapsed in [180, 2100] {
        advance_resize(cx, elapsed);
        view.read_with(cx, |view, _| {
            assert_eq!(
                view.display_status(),
                Some(i18n_key::RDP_DISPLAY_LOCAL_SCALING)
            );
            assert_eq!(view.display_label(), i18n_key::RDP_DISPLAY_SCALED_SHORT);
            assert!(!view.can_retry_viewport());
        });
    }
    view.update_in(cx, |view, window, cx| {
        view.handle_event(RdpEvent::DisplayControlReady(true), window, cx);
        assert_eq!(view.display_status(), Some(i18n_key::RDP_DISPLAY_ADJUSTING));
    });
    viewport_written(&view, cx, (1600, 900));
    assert_eq!(
        cx.read(|cx| view.read(cx).display_status()),
        Some(i18n_key::RDP_DISPLAY_WAITING)
    );
}

#[gpui::test]
fn stale_viewport_receipts_and_limits_never_replace_a_newer_request(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    begin_resize(&view, cx);
    advance_resize(cx, 180);
    view.update_in(cx, |view, _, cx| {
        view.set_layout_size(
            (
                1280. / view.device_scale,
                720. / view.device_scale + ui::PANE_HEADER_HEIGHT,
            ),
            cx,
        );
    });
    advance_resize(cx, 180);
    view.update_in(cx, |view, window, cx| {
        let previous = viewport(view, (1600, 900));
        view.handle_event(RdpEvent::ViewportSent(previous), window, cx);
        view.handle_event(RdpEvent::ViewportLimited(previous), window, cx);
        assert_eq!(view.display_status(), Some(i18n_key::RDP_DISPLAY_ADJUSTING));
    });
    viewport_written(&view, cx, (1280, 720));
    view.update_in(cx, |view, window, cx| {
        assert_eq!(view.display_status(), Some(i18n_key::RDP_DISPLAY_WAITING));
        view.handle_event(RdpEvent::DisplayControlReady(false), window, cx);
    });
    advance_resize(cx, 2100);
    view.read_with(cx, |view, _| {
        assert_eq!(
            view.display_status(),
            Some(i18n_key::RDP_DISPLAY_LOCAL_SCALING)
        );
        assert!(!view.can_retry_viewport());
    });
}

#[gpui::test]
fn viewport_timeout_only_starts_when_the_protocol_submits_a_layout(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    // The test connection keeps the command in the mailbox during the handshake.
    begin_resize(&view, cx);
    advance_resize(cx, 180);
    advance_resize(cx, 2100);
    view.read_with(cx, |view, _| {
        assert_eq!(view.display_status(), Some(i18n_key::RDP_DISPLAY_ADJUSTING));
        assert!(!view.can_retry_viewport());
    });
}

#[gpui::test]
fn an_unmatched_resize_stops_waiting_and_the_same_viewport_can_be_requested_again(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    begin_resize(&view, cx);
    advance_resize(cx, 180);
    viewport_written(&view, cx, (1600, 900));
    let details = |cx: &VisualTestContext| cx.read(|cx| view.read(cx).display_details());
    assert!(
        details(cx).contains(tr(i18n_key::RDP_DISPLAY_WAITING)),
        "{}",
        details(cx)
    );
    advance_resize(cx, 2100);
    assert!(!details(cx).contains(tr(i18n_key::RDP_DISPLAY_WAITING)));
    assert!(details(cx).contains(tr(i18n_key::RDP_DISPLAY_UNANSWERED)));
    assert!(details(cx).contains("800"));
    open_menu(&view, cx, Page::Display);
    run(&view, cx, Action::Scale(Zoom::Dynamic));
    advance_resize(cx, 180);
    viewport_written(&view, cx, (1600, 900));
    assert!(details(cx).contains(tr(i18n_key::RDP_DISPLAY_WAITING)));
    view.update_in(cx, |view, _, _| {
        view.desktop_size = (1600, 900);
        view.displays.observed(view.desktop_size);
    });
    advance_resize(cx, 2100);
    assert!(!details(cx).contains(tr(i18n_key::RDP_DISPLAY_WAITING)));
    assert!(details(cx).contains(tr(i18n_key::RDP_DISPLAY_MATCHED)));
    assert!(details(cx).contains("1600"));
}

#[gpui::test]
fn a_late_intermediate_frame_after_reversing_a_resize_cannot_leave_the_menu_waiting(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    begin_resize(&view, cx);
    advance_resize(cx, 180);
    viewport_written(&view, cx, (1600, 900));
    view.update_in(cx, |view, _, cx| {
        view.set_layout_size(
            (
                800. / view.device_scale,
                600. / view.device_scale + ui::PANE_HEADER_HEIGHT,
            ),
            cx,
        );
    });
    advance_resize(cx, 180);
    viewport_written(&view, cx, (800, 600));
    view.update_in(cx, |view, _, cx| {
        view.desktop_size = (1600, 900);
        view.displays.observed(view.desktop_size);
        view.request_resize(cx);
    });
    advance_resize(cx, 2100);
    assert!(cx.read(|cx| view.read(cx).can_retry_viewport()));
}

#[gpui::test]
fn display_status_does_not_claim_a_match_during_the_resize_delay(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    begin_resize(&view, cx);
    assert!(cx.read(|cx| {
        view.read(cx)
            .display_details()
            .contains(tr(i18n_key::RDP_DISPLAY_ADJUSTING))
    }));
}

#[gpui::test]
fn late_server_limits_refine_the_timeout_instead_of_interrupting_the_desktop(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    begin_resize(&view, cx);
    advance_resize(cx, 180);
    viewport_written(&view, cx, (1600, 900));
    advance_resize(cx, 2100);
    view.update_in(cx, |view, window, cx| {
        assert_eq!(
            view.display_status(),
            Some(i18n_key::RDP_DISPLAY_UNANSWERED)
        );
        view.handle_event(
            RdpEvent::ViewportLimited(viewport(view, (1600, 900))),
            window,
            cx,
        );
        assert_eq!(view.display_status(), Some(i18n_key::RDP_DISPLAY_LIMITED));
        assert!(view.error.is_none());
    });
}

#[gpui::test]
fn a_server_display_limit_uses_local_scaling_until_a_late_frame_matches(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    begin_resize(&view, cx);
    advance_resize(cx, 180);
    view.update_in(cx, |view, window, cx| {
        view.handle_event(
            RdpEvent::ViewportLimited(viewport(view, (1600, 900))),
            window,
            cx,
        );
        assert!(view.error.is_none());
        assert!(
            !view.can_retry_viewport(),
            "the same size exceeds the negotiated limit"
        );
        assert_eq!(view.display_label(), i18n_key::RDP_DISPLAY_SCALED_SHORT);
        assert_eq!(view.display_status(), Some(i18n_key::RDP_DISPLAY_LIMITED));
        view.handle_event(
            RdpEvent::ViewportSent(viewport(view, (1600, 900))),
            window,
            cx,
        );
        assert_eq!(view.display_status(), Some(i18n_key::RDP_DISPLAY_WAITING));
        view.desktop_size = (1600, 900);
        view.displays.observed(view.desktop_size);
        assert_eq!(view.display_status(), Some(i18n_key::RDP_DISPLAY_MATCHED));
        assert!(!view.can_retry_viewport());
    });
}

fn select_disconnect(view: &Entity<RdpView>, cx: &mut VisualTestContext) -> Point<Pixels> {
    open_menu(view, cx, Page::Actions);
    press(cx, "end", false);
    release(cx, "end");
    view.read_with(cx, |v, _| {
        let row = v
            .menu_rows()
            .position(|(i, a)| i == v.menu_index && a == Action::Disconnect)
            .unwrap();
        v.menu_scroll.bounds_for_item(row).unwrap().center() + v.menu_scroll.offset()
    })
}

#[gpui::test]
fn an_interrupted_key_press_cannot_disconnect_the_desktop(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    take_control(&view, cx);
    select_disconnect(&view, cx);
    for (key, modifier) in [
        ("space", Modifiers::control()),
        ("enter", Modifiers::shift()),
    ] {
        press(cx, key, false);
        cx.simulate_modifiers_change(modifier);
        cx.simulate_modifiers_change(Modifiers::default());
        release(cx, key);
        view.read_with(cx, |v, _| {
            assert!(v.is_running(), "interrupted {key} disconnected the desktop");
            assert!(v.menu.is_some() && visible_action(v).1 == Action::Disconnect);
        });
    }
    for other in ["a", "space", "ctrl-c"] {
        press(cx, "enter", false);
        press(cx, other, false);
        release(cx, other);
        press(cx, "enter", true);
        release(cx, "enter");
        view.read_with(cx, |v, _| {
            assert!(
                v.is_running(),
                "Enter interrupted by {other} disconnected the desktop"
            );
            assert!(v.menu.is_some() && visible_action(v).1 == Action::Disconnect);
        });
    }
    press(cx, "enter", false);
    release(cx, "enter");
    view.read_with(cx, |v, _| assert!(v.state == State::Disconnected));
}

#[gpui::test]
fn rdp_menu_shortcuts_never_activate_a_highlighted_disconnect(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    take_control(&view, cx);
    let disconnect = select_disconnect(&view, cx);
    for (shortcut, released) in [
        ("ctrl-enter", "enter"),
        ("shift-enter", "enter"),
        ("alt-space", "space"),
    ] {
        press(cx, shortcut, false);
        // Releasing the modifier first must not turn the remainder into a click.
        press(cx, released, true);
        press(cx, released, false); // X11 repeats without a key-up or repeat flag.
        release(cx, released);
        // The modifier can also arrive while the activation key is already down.
        press(cx, released, false);
        release(cx, shortcut);
        view.read_with(cx, |v, _| {
            assert!(v.is_running(), "{shortcut} disconnected the desktop");
            assert!(v.menu.is_some() && visible_action(v).1 == Action::Disconnect);
            assert!(v.pressed_keys.is_empty());
        });
    }
    press(cx, "shift-tab", false);
    release(cx, "tab");
    view.read_with(cx, |v, _| {
        assert!(visible_action(v).1 == Action::KeyboardHelp)
    });
    press(cx, "ctrl-alt-end", false);
    press(cx, "end", true);
    press(cx, "end", false);
    release(cx, "end");
    view.read_with(cx, |v, _| {
        assert!(
            visible_action(v).1 == Action::KeyboardHelp,
            "Ctrl+Alt+End moved the menu to Disconnect"
        );
        assert!(v.pressed_keys.is_empty());
    });
    press(cx, "enter", false);
    release(cx, "enter");
    view.read_with(cx, |v, _| assert!(v.menu_page == Page::KeyboardHelp));
    press(cx, "escape", false);
    release(cx, "escape");
    cx.simulate_click(disconnect, Modifiers::default());
    view.read_with(cx, |v, _| assert!(v.state == State::Disconnected));
}

#[gpui::test]
fn stale_disconnect_never_reconnects_after_the_server_closes(app: &mut gpui::TestAppContext) {
    for keyboard in [true, false] {
        let (view, cx, _session) = connected_desktop(app);
        let mut events = cx.cx.events(&view);
        let point = select_disconnect(&view, cx);
        if keyboard {
            press(cx, "enter", false);
        } else {
            cx.simulate_mouse_down(point, MouseButton::Left, Modifiers::default());
        }
        view.update_in(cx, |v, window, cx| {
            v.handle_event(RdpEvent::Disconnected, window, cx);
            assert!(v.menu_rows().any(|(_, a)| a == Action::Reconnect));
            assert!(!v.menu_action_enabled(Action::Disconnect));
        });
        cx.run_until_parked();
        if keyboard {
            release(cx, "enter");
        } else {
            cx.simulate_mouse_up(point, MouseButton::Left, Modifiers::default());
        }
        cx.run_until_parked();
        assert!(
            !std::iter::from_fn(|| events.try_recv().ok())
                .any(|e| matches!(e, PaneEvent::Reconnect(_))),
            "stale disconnect reconnected the desktop, keyboard={keyboard}"
        );
        press(cx, "end", false);
        release(cx, "end");
        press(cx, "enter", false);
        release(cx, "enter");
        cx.run_until_parked();
        assert_eq!(
            std::iter::from_fn(|| events.try_recv().ok())
                .filter(|e| matches!(e, PaneEvent::Reconnect(_)))
                .count(),
            1
        );
    }
}

fn redirect_desktop(view: &Entity<RdpView>, cx: &mut VisualTestContext, session: &TestConnection) {
    session.frames.send_replace(None);
    view.update_in(cx, RdpView::simulate_redirection);
    session.paint_frame(view, cx, 2, 63);
}

#[gpui::test]
fn a_held_disconnect_cannot_close_a_redirected_desktop(app: &mut gpui::TestAppContext) {
    for keyboard in [true, false] {
        let (view, cx, session) = connected_desktop(app);
        let button = select_disconnect(&view, cx);
        if keyboard {
            press(cx, "enter", false);
        } else {
            cx.simulate_mouse_down(button, MouseButton::Left, Modifiers::default());
        }
        redirect_desktop(&view, cx, &session);
        if keyboard {
            release(cx, "enter");
        } else {
            cx.simulate_mouse_up(button, MouseButton::Left, Modifiers::default());
        }
        view.read_with(cx, |v, _| {
            assert!(
                v.has_live_desktop(),
                "stale Disconnect, keyboard={keyboard}"
            );
        });
        let button = select_disconnect(&view, cx);
        cx.simulate_click(button, Modifiers::default());
        view.read_with(cx, |v, _| assert!(v.state == State::Disconnected));
    }
}

fn open_upload_disconnect_prompt(view: &Entity<RdpView>, cx: &mut VisualTestContext) {
    view.update_in(cx, |v, _, cx| {
        let revision = v.clipboard.begin();
        v.clipboard.publish_files(None);
        v.update_file_upload(revision, 1, 512, rustterm::rdp::RdpFileStage::Reading, cx);
    });
    open_menu(view, cx, Page::Actions);
    run(view, cx, Action::Disconnect);
    cx.run_until_parked();
    view.read_with(cx, |v, _| assert!(v.window_state.prompts.is_busy()));
}

#[gpui::test]
fn a_pending_disconnect_prompt_cannot_close_a_redirected_desktop(app: &mut gpui::TestAppContext) {
    let (view, cx, session) = connected_desktop(app);
    cx.update(|_, cx| ui::prompt::install(cx));
    open_upload_disconnect_prompt(&view, cx);
    redirect_desktop(&view, cx, &session);
    cx.simulate_keystrokes("right enter");
    cx.run_until_parked();
    view.read_with(cx, |v, _| {
        assert!(!v.window_state.prompts.is_busy());
        assert!(
            v.has_live_desktop(),
            "a stale prompt disconnected the new desktop"
        );
    });
}

#[gpui::test]
fn confirming_disconnect_after_a_timeout_preserves_the_failed_session(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    let mut events = cx.cx.events(&view);
    cx.update(|_, cx| ui::prompt::install(cx));
    open_upload_disconnect_prompt(&view, cx);
    view.update_in(cx, |v, window, cx| {
        v.handle_event(
            RdpEvent::Failed(rustterm::rdp::RdpError::Timeout),
            window,
            cx,
        );
    });
    cx.simulate_keystrokes("right enter");
    cx.run_until_parked();
    view.read_with(cx, |v, _| {
        assert!(!v.window_state.prompts.is_busy());
        assert!(v.connection_failed());
    });
    assert!(
        !std::iter::from_fn(|| events.try_recv().ok())
            .any(|e| matches!(e, PaneEvent::Reconnect(_)))
    );
}

#[gpui::test]
fn cancelling_disconnect_only_returns_typing_to_the_same_controlled_desktop(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    cx.update(|_, cx| ui::prompt::install(cx));
    for change in [
        "released", "hidden", "explicit", "locked", "switched", "cancel", "escape", "confirm",
    ] {
        if change != "released" {
            take_control(&view, cx);
        }
        open_upload_disconnect_prompt(&view, cx);
        view.update_in(cx, |v, _, cx| {
            assert!(!v.captures_keyboard());
            match change {
                "hidden" => {
                    v.set_visible(false, cx);
                    v.set_visible(true, cx);
                }
                "explicit" => v.release_control(cx),
                "locked" => {
                    v.window_state.set_locked(true);
                    v.window_state.set_locked(false);
                }
                _ => {}
            }
        });
        if change == "switched" {
            cx.deactivate_window();
            cx.run_until_parked();
            cx.update(|window, _| window.activate_window());
            cx.run_until_parked();
        }
        cx.simulate_keystrokes(match change {
            "cancel" => "enter",
            "confirm" => "right enter",
            _ => "escape",
        });
        cx.run_until_parked();
        press(cx, "a", false);
        view.read_with(cx, |view, _| {
            assert!(!view.window_state.prompts.is_busy());
            assert_eq!(view.is_running(), change != "confirm", "{change}");
            assert!(view.prompt_resume.is_none(), "stale return after {change}");
            assert_eq!(
                view.pressed_keys.contains(&0x1e),
                matches!(change, "cancel" | "escape"),
                "{change}"
            );
        });
        release(cx, "a");
    }
}

#[gpui::test]
fn desktop_input_actions_wait_for_the_current_sessions_first_frame(app: &mut gpui::TestAppContext) {
    let (view, cx, session) = connected_desktop(app);
    session.frames.send_replace(None);
    view.update_in(cx, |v, window, cx| {
        v.simulate_redirection(window, cx);
        v.handle_event(RdpEvent::RefreshReady(true), window, cx);
        v.handle_event(
            RdpEvent::SharedFolders {
                enabled: true,
                folders: vec![],
            },
            window,
            cx,
        );
    });
    cx.run_until_parked();
    open_menu(&view, cx, Page::Actions);
    let send = view.read_with(cx, |v, _| {
        assert!(v.stale_desktop && !v.images.is_empty());
        let row = v
            .menu_rows()
            .position(|(_, a)| a == Action::SendClipboard)
            .unwrap();
        v.menu_scroll.bounds_for_item(row).unwrap().center() + v.menu_scroll.offset()
    });
    cx.simulate_click(send, Modifiers::default());
    let actions = [
        Action::SendClipboard,
        Action::CopyRemote,
        #[cfg(target_os = "linux")]
        Action::SendFiles,
        Action::ShareFolder,
        Action::SecureAttention,
    ];
    view.read_with(cx, |v, _| {
        assert!(
            v.menu.is_some(),
            "Send silently dismissed the menu over an old desktop"
        );
        for action in actions {
            assert!(!v.menu_action_enabled(action));
            assert_eq!(
                v.disabled_action_reason(action),
                i18n_key::RDP_WAITING_FOR_THE_FIRST_DESKTOP_FRAME
            );
        }
        assert!(v.menu_action_enabled(Action::RefreshDesktop));
        assert!(v.menu_action_enabled(Action::Disconnect));
    });
    let revision = view.read_with(cx, |v, _| v.clipboard.revision());
    cx.simulate_mouse_down(send, MouseButton::Left, Modifiers::default());
    session.paint_frame(&view, cx, 2, 63);
    cx.simulate_mouse_up(send, MouseButton::Left, Modifiers::default());
    view.read_with(cx, |v, _| {
        assert!(v.has_live_desktop());
        assert_eq!(
            v.clipboard.revision(),
            revision,
            "a disabled Send started a clipboard transfer"
        );
        assert!(v.menu.is_some());
        for action in actions {
            assert!(v.menu_action_enabled(action));
        }
    });
    cx.simulate_click(send, Modifiers::default());
    view.read_with(cx, |v, _| {
        assert!(v.menu.is_none());
        assert_ne!(v.clipboard.revision(), revision);
    });
}

#[gpui::test]
fn disconnect_protects_an_active_file_read_but_not_the_lingering_counter(
    app: &mut gpui::TestAppContext,
) {
    use rustterm::rdp::RdpFileStage;
    let (view, cx, _session) = connected_desktop(app);
    let revision = view.update(&mut cx.cx, |view, _| {
        let revision = view.clipboard.begin();
        view.clipboard.publish_files(None);
        revision
    });
    for stage in [RdpFileStage::Reading, RdpFileStage::Idle] {
        view.update_in(cx, |view, window, cx| {
            view.handle_event(
                RdpEvent::FileTransfer {
                    offer_id: revision,
                    files: 1,
                    bytes_sent: 512,
                    stage,
                },
                window,
                cx,
            );
            assert!(view.transfer_activity().is_some());
        });
        open_menu(&view, cx, Page::Actions);
        run(&view, cx, Action::Disconnect);
        if stage == RdpFileStage::Reading {
            let (_, detail) = cx
                .cx
                .pending_prompt()
                .expect("disconnect would stop the upload");
            assert!(detail.contains(tr(i18n_key::WORKSPACE_CLOSE_UPLOADS)));
            cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_CANCEL));
            cx.run_until_parked();
            cx.read(|cx| assert!(view.read(cx).is_running()));
        } else {
            assert!(!cx.cx.has_pending_prompt());
            cx.read(|cx| assert!(!view.read(cx).is_running()));
        }
    }
}

#[gpui::test]
fn home_reveals_the_live_transfer_above_the_first_action(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    cx.simulate_resize(size(px(540.), px(176.)));
    view.update_in(cx, |view, window, cx| {
        let offer_id = view.clipboard.begin();
        view.clipboard.publish_files(None);
        view.handle_event(
            RdpEvent::FileTransfer {
                offer_id,
                files: 1,
                bytes_sent: 4096,
                stage: rustterm::rdp::RdpFileStage::Reading,
            },
            window,
            cx,
        );
    });
    cx.run_until_parked();
    open_menu(&view, cx, Page::Actions);
    let scroll = view.read_with(cx, |v, _| v.menu_scroll.clone());
    let progress_visible = |cx: &mut VisualTestContext| {
        let progress = cx.debug_bounds("rdp-active-transfer").unwrap();
        crate::app::ui::fully_visible(progress, scroll.bounds())
    };
    assert!(progress_visible(cx));
    press(cx, "end", false);
    release(cx, "end");
    cx.run_until_parked();
    assert!(!progress_visible(cx));
    press(cx, "home", false);
    release(cx, "home");
    cx.run_until_parked();
    assert!(progress_visible(cx), "Home hid the live transfer progress");
}

#[gpui::test]
fn jumping_to_a_file_transfer_shows_live_progress_without_selecting_cancel(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    let upload =
        |desktop: &mut RdpView, window: &mut Window, cx: &mut Context<RdpView>, bytes_sent| {
            desktop.handle_event(
                RdpEvent::FileTransfer {
                    offer_id: desktop.clipboard.revision(),
                    files: 2,
                    bytes_sent,
                    stage: rustterm::rdp::RdpFileStage::Reading,
                },
                window,
                cx,
            );
        };
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.clipboard.begin();
            view.clipboard.publish_files(None);
            upload(view, window, cx, 2048);
            view.show_transfer_actions(window, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("rdp-active-transfer").is_some());
    cx.update(|window, cx| {
        let desktop = view.read(cx);
        assert!(desktop.menu_focus.is_focused(window));
        assert!(desktop.menu_page == Page::Actions);
        assert!(
            desktop
                .menu_rows()
                .any(|(_, action)| action == Action::CancelFiles)
        );
        assert!(
            !desktop
                .menu_rows()
                .any(|(i, action)| i == desktop.menu_index && action == Action::CancelFiles)
        );
    });
    cx.update(|window, cx| {
        view.update(cx, |desktop, cx| {
            let first = desktop.menu_transfer().unwrap().detail;
            upload(desktop, window, cx, 4096);
            assert_ne!(desktop.menu_transfer().unwrap().detail, first);
            desktop.clipboard.begin();
            desktop.clipboard.publish_files(None);
            upload(desktop, window, cx, 512);
            assert!(desktop.menu_transfer().is_none());
            desktop.run_menu_action(Action::CancelFiles, window, cx);
            assert!(desktop.clipboard.has_file_offer());
            assert!(desktop.menu_focus.is_focused(window));
        });
    });
    press(cx, "escape", false);
    release(cx, "escape");
    assert!(view.read_with(cx, |v, _| v.menu.is_none() && v.clipboard.has_file_offer()));
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn selected_files_only_replace_the_clipboard_that_opened_the_picker(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("send.txt");
    std::fs::write(&file, b"selected").unwrap();
    for change in ["remote copy", "reconnect", "confirm"] {
        take_control(&view, cx);
        cx.update(|_, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(file.display().to_string()))
        });
        open_menu(&view, cx, Page::Actions);
        run(&view, cx, Action::SendFiles);
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-l ctrl-v enter");
        cx.run_until_parked();
        let revision = cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                match change {
                    "remote copy" => {
                        view.receive_clipboard_offer(view.clipboard.revision(), window, cx)
                    }
                    // A newly connected session starts again at clipboard revision zero.
                    "reconnect" => view.clipboard = clipboard::ClipboardState::default(),
                    _ => {}
                }
                view.clipboard.revision()
            })
        });
        let confirm = cx.debug_bounds("picker-accept").unwrap();
        cx.simulate_click(confirm.center(), Modifiers::default());
        cx.run_until_parked();
        cx.update(|_, cx| {
            let view = view.read(cx);
            assert!(!view.window_state.prompts.is_busy());
            assert_eq!(
                view.clipboard.has_selected_files(),
                change == "confirm",
                "{change}"
            );
            assert_eq!(
                view.clipboard.revision(),
                revision + u64::from(change == "confirm")
            );
            assert_eq!(view.remote_input_enabled(), change == "confirm", "{change}");
        });
    }
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn picker_paste_waits_for_its_own_confirmation_and_respects_later_input(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    for change in ["no key", "typing", "clipboard", "release", "paste"] {
        take_control(&view, cx);
        let revision = view.update_in(cx, |v, _, cx| {
            let revision = v.clipboard.begin();
            v.clipboard.publish_files(Some(v.read_clipboard(cx)));
            v.update_file_upload(
                revision,
                1,
                0,
                rustterm::rdp::RdpFileStage::Offered { expects_read: true },
                cx,
            );
            revision
        });
        if change != "no key" {
            cx.simulate_keystrokes("ctrl-v");
        }
        match change {
            "typing" => cx.simulate_keystrokes("a"),
            "clipboard" => cx.update(|_, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string("changed".into()))
            }),
            "release" => view.update_in(cx, |v, _, cx| v.release_control(cx)),
            _ => {}
        }
        for published in [revision - 1, revision] {
            view.update_in(cx, |v, window, cx| {
                v.handle_event(
                    RdpEvent::Clipboard {
                        revision: published,
                        event: RdpClipboardEvent::Published,
                    },
                    window,
                    cx,
                )
            });
            cx.run_until_parked();
            cx.background_executor
                .advance_clock(std::time::Duration::from_millis(400));
            cx.run_until_parked();
            view.read_with(cx, |v, _| {
                assert_eq!(
                    matches!(
                        v.clipboard.feedback,
                        Some(clipboard::Feedback::WaitingForRead)
                    ),
                    change == "paste" && published == revision,
                    "{change}"
                );
            });
        }
    }
}

#[gpui::test]
fn checking_actions_after_a_window_switch_preserves_the_first_desktop_drag(
    app: &mut gpui::TestAppContext,
) {
    for fullscreen in [false, true] {
        let (view, cx, _session) = connected_desktop(app);
        if fullscreen {
            let enter = cx.debug_bounds("rdp-enter-fullscreen").unwrap();
            cx.simulate_click(enter.center(), Modifiers::default());
        }
        take_control(&view, cx);
        crate::app::switch_windows(cx);
        if fullscreen {
            cx.background_executor
                .advance_clock(std::time::Duration::from_secs(2));
            cx.run_until_parked();
            assert!(cx.debug_bounds("rdp-actions").is_none());
            press(cx, "ctrl-alt-home", false);
            release(cx, "home");
            press(cx, "down", false);
            release(cx, "down");
        } else {
            open_menu(&view, cx, Page::Actions);
        }
        assert!(view.read_with(cx, |v, _| v.menu_trigger() == Some(Page::Actions)));
        press(cx, "escape", false);
        release(cx, "escape");
        let desktop = view.read_with(cx, |v, _| {
            assert!(v.menu.is_none() && !v.captures_keyboard());
            v.bounds.unwrap().center()
        });
        cx.simulate_mouse_down(desktop, MouseButton::Left, Modifiers::default());
        view.read_with(cx, |v, _| {
            assert!(v.remote_input_enabled());
            assert!(
                v.pressed_buttons.contains(&RdpMouseButton::Left),
                "the menu swallowed the first drag, fullscreen={fullscreen}"
            );
        });
        cx.simulate_mouse_up(desktop, MouseButton::Left, Modifiers::default());
    }
}

#[gpui::test]
fn menu_returns_control_for_the_next_desktop_click(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    take_control(&view, cx);
    open_menu(&view, cx, Page::Display);
    run(&view, cx, Action::Scale(Zoom::Fit));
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
    for (page, key) in [
        (Page::Actions, "escape"),
        (Page::Display, "enter"),
        (Page::ConnectionInfo, "escape"),
    ] {
        if page == Page::ConnectionInfo {
            set_fullscreen_list(&view, &[], cx);
        }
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
        press(cx, "a", false);
        view.read_with(cx, |v, _| assert!(v.pressed_keys.contains(&0x1e)));
        release(cx, "a");
    }
}

#[gpui::test]
fn pressing_another_menu_button_cancels_a_pending_disconnect(app: &mut gpui::TestAppContext) {
    for page in [Page::Display, Page::ConnectionInfo] {
        let (view, cx, _session) = connected_desktop(app);
        if page == Page::ConnectionInfo {
            cx.update(|window, cx| {
                window.toggle_fullscreen();
                view.update(cx, |v, cx| {
                    v.toolbar_metrics = true;
                    cx.notify();
                });
            });
        }
        take_control(&view, cx);
        select_disconnect(&view, cx);
        let button = view.read_with(cx, |v, _| {
            v.menu_anchors[page.button_index()].unwrap().center()
        });
        press(cx, "enter", false);
        cx.simulate_mouse_down(button, MouseButton::Left, Modifiers::none());
        release(cx, "enter");
        cx.simulate_mouse_up(button, MouseButton::Left, Modifiers::none());
        cx.update(|window, cx| {
            let v = view.read(cx);
            assert!(
                v.is_running(),
                "Enter disconnected the desktop while changing menus"
            );
            assert!(v.menu_page == page && v.menu_focus.is_focused(window));
        });
    }
}

#[gpui::test]
fn pressing_a_menu_row_cancels_a_keyboard_disconnect_before_mouse_up(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    take_control(&view, cx);
    let disconnect = select_disconnect(&view, cx);
    let help = disconnect - point(px(0.), px(ui::metrics::ROW));
    cx.simulate_mouse_move(help, None, Modifiers::default());
    view.read_with(cx, |v, _| {
        assert!(visible_action(v).1 == Action::KeyboardHelp)
    });
    // The pointer stays over Help while the keyboard moves the highlight.
    press(cx, "end", false);
    release(cx, "end");
    view.read_with(cx, |v, _| {
        assert!(visible_action(v).1 == Action::Disconnect)
    });
    press(cx, "enter", false);
    cx.simulate_mouse_down(help, MouseButton::Left, Modifiers::default());
    release(cx, "enter");
    cx.simulate_mouse_up(help, MouseButton::Left, Modifiers::default());
    cx.update(|window, cx| {
        let v = view.read(cx);
        assert!(
            v.is_running(),
            "Enter disconnected the desktop during a click on Help"
        );
        assert!(v.menu_page == Page::KeyboardHelp && v.menu_focus.is_focused(window));
    });
}

#[gpui::test]
fn navigating_away_cancels_a_held_disconnect(app: &mut gpui::TestAppContext) {
    for (activate, navigate) in [("enter", "up"), ("space", "shift-tab")] {
        let (view, cx, _session) = connected_desktop(app);
        take_control(&view, cx);
        select_disconnect(&view, cx);
        press(cx, activate, false);
        press(cx, navigate, false);
        release(cx, navigate);
        press(cx, activate, true);
        release(cx, activate);
        cx.update(|window, cx| {
            let v = view.read(cx);
            assert!(v.is_running(), "{navigate} did not cancel Disconnect");
            assert!(v.menu_focus.is_focused(window));
            assert!(visible_action(v).1 == Action::KeyboardHelp);
            assert!(v.pressed_keys.is_empty());
        });
        press(cx, activate, false);
        release(cx, activate);
        view.read_with(cx, |v, _| assert!(v.menu_page == Page::KeyboardHelp));
    }
}

#[gpui::test]
fn escape_cancels_a_held_disconnect_in_either_release_order(app: &mut gpui::TestAppContext) {
    for escape_first in [false, true] {
        let (view, cx, _session) = connected_desktop(app);
        take_control(&view, cx);
        select_disconnect(&view, cx);
        press(cx, "enter", false);
        press(cx, "escape", false);
        if escape_first {
            release(cx, "escape");
            press(cx, "enter", true);
            release(cx, "enter");
        } else {
            release(cx, "enter");
            release(cx, "escape");
        }
        cx.update(|window, cx| {
            let v = view.read(cx);
            assert!(
                v.state == State::Connected,
                "Escape failed to cancel Disconnect"
            );
            assert!(v.menu.is_none() && v.focus.is_focused(window));
            assert!(v.remote_input_enabled() && v.pressed_keys.is_empty());
        });
    }
}

#[gpui::test]
fn escape_cancels_a_pressed_disconnect_before_mouse_up(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    take_control(&view, cx);
    let point = select_disconnect(&view, cx);
    cx.simulate_mouse_down(point, MouseButton::Left, Modifiers::default());
    press(cx, "escape", false);
    cx.simulate_mouse_up(point, MouseButton::Left, Modifiers::default());
    release(cx, "escape");
    cx.update(|window, cx| {
        let v = view.read(cx);
        assert!(
            v.state == State::Connected,
            "Escape failed to cancel a pending click"
        );
        assert!(v.menu.is_none() && v.focus.is_focused(window));
        assert!(v.remote_input_enabled() && v.pressed_keys.is_empty());
    });
}

#[gpui::test]
fn held_menu_activation_cannot_move_to_a_different_action(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    take_control(&view, cx);
    open_menu(&view, cx, Page::Actions);
    let help = cx.update(|_, cx| {
        let view = view.read(cx);
        let row = view
            .menu_rows()
            .position(|(_, action)| action == Action::KeyboardHelp)
            .unwrap();
        view.menu_scroll.bounds_for_item(row).unwrap().center() + view.menu_scroll.offset()
    });
    press(cx, "enter", false);
    cx.simulate_mouse_move(help, None, Modifiers::default());
    cx.update(|_, cx| {
        let view = view.read(cx);
        assert!(
            view.menu_rows()
                .any(|(index, action)| index == view.menu_index && action == Action::KeyboardHelp)
        );
    });
    press(cx, "enter", false);
    release(cx, "enter");
    cx.update(|window, cx| {
        let view = view.read(cx);
        assert!(view.menu_page == Page::Actions && view.menu_focus.is_focused(window));
        assert!(!view.captures_keyboard() && view.pressed_keys.is_empty());
    });
    press(cx, "enter", false);
    release(cx, "enter");
    cx.update(|_, cx| assert!(view.read(cx).menu_page == Page::KeyboardHelp));
}

fn set_fullscreen_desktops(
    view: &Entity<RdpView>,
    other: &Entity<RdpView>,
    cx: &mut VisualTestContext,
) {
    set_fullscreen_list(view, std::slice::from_ref(other), cx);
}

fn set_fullscreen_list(
    view: &Entity<RdpView>,
    others: &[Entity<RdpView>],
    cx: &mut VisualTestContext,
) {
    view.update_in(cx, |view, window, cx| {
        if !window.is_fullscreen() {
            window.toggle_fullscreen();
        }
        view.toolbar_pinned = true;
        let mut rows = vec![view.desktop_session(cx.entity_id(), view.desktop_status(false, None))];
        for (index, other) in others.iter().enumerate() {
            rows.push(other.update(cx, |other, cx| {
                other.index = index + 1;
                other.desktop_session(cx.entity_id(), other.desktop_status(true, None))
            }));
        }
        view.set_desktop_sessions(rows, |_| Vec::new(), window, cx);
    });
    cx.run_until_parked();
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn fullscreen_session_page_keys_keep_the_selected_desktop_in_view(app: &mut gpui::TestAppContext) {
    use crate::app::workspace::test_support::workspace;
    use rustterm::config::Profile;

    let (_dir, ws, ref mut cx) = workspace(app, Default::default());
    cx.simulate_resize(size(px(640.), px(240.)));
    let current = ws.update_in(cx, |ws, window, cx| {
        window.activate_window();
        let mut open = |i| {
            let profile = Profile::rdp(format!("Desktop {i}"), Default::default());
            let view = ws.open_test_desktop(&profile, None, window, cx);
            view.update(cx, |view, _| view.simulate_desktop())(1, 255);
            view
        };
        for i in 0..9 {
            open(i);
        }
        let current = open(9);
        window.toggle_fullscreen();
        cx.notify();
        current
    });
    cx.run_until_parked();
    open_menu(&current, cx, Page::Sessions);
    let selection = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            let v = current.read(cx);
            assert!(v.menu_focus.is_focused(window));
            let scroll = &v.menu_scroll;
            let row = scroll.bounds_for_item(v.menu_index).unwrap().center() + scroll.offset();
            assert!(
                scroll.bounds().contains(&row),
                "session {} at {row:?} outside {:?}",
                v.menu_index,
                scroll.bounds()
            );
            v.menu_index
        })
    };
    assert_eq!(selection(cx), 9);
    press(cx, "pageup", false);
    release(cx, "pageup");
    assert!(
        (1..8).contains(&selection(cx)),
        "Page Up should advance one screen"
    );
    for _ in 0..3 {
        press(cx, "pagedown", false);
        release(cx, "pagedown");
        assert_eq!(selection(cx), 9);
    }
    press(cx, "up", false);
    release(cx, "up");
    assert_eq!(selection(cx), 8);
    let mut events = cx.cx.events(&current);
    let scroll = current.read_with(cx, |view, _| view.menu_scroll.clone());
    press(cx, "space", false);
    cx.simulate_event(gpui::ScrollEvent {
        position: scroll.bounds().center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(500.))),
        ..Default::default()
    });
    cx.run_until_parked();
    assert_eq!(scroll.offset().y, px(0.));
    release(cx, "space");
    cx.run_until_parked();
    assert_eq!(
        scroll.offset().y,
        px(0.),
        "key release undid wheel scrolling"
    );
    assert!(current.read_with(cx, |v, _| v.menu_index == 8
        && v.menu_page == Page::Sessions));
    // Only a fresh press should bring the selected desktop back into view.
    press(cx, "space", false);
    release(cx, "space");
    cx.run_until_parked();
    assert!(
        !std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, PaneEvent::SwitchDesktop { .. })),
        "switched to a desktop scrolled out of view during the key press"
    );
    assert_eq!(selection(cx), 8);
    press(cx, "escape", false);
    release(cx, "escape");
    current.read_with(cx, |view, _| assert!(view.menu.is_none()));
}

#[gpui::test]
fn mouse_release_never_acts_on_the_new_menu_page(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    cx.update(|window, cx| {
        window.toggle_fullscreen();
        view.update(cx, |v, cx| {
            v.toolbar_pinned = true;
            cx.notify();
        });
    });
    cx.run_until_parked();
    open_menu(&view, cx, Page::Actions);
    let first = view.read_with(cx, |v, _| {
        v.menu_scroll.bounds_for_item(0).unwrap().center()
    });
    cx.simulate_mouse_down(first, MouseButton::Left, Modifiers::default());
    press(cx, "right", false);
    release(cx, "right");
    cx.run_until_parked();
    cx.update(|_, cx| assert!(view.read(cx).menu_page == Page::Display));
    cx.simulate_mouse_up(first, MouseButton::Left, Modifiers::default());
    cx.update(|_, cx| {
        assert!(
            view.read(cx).menu_page == Page::Display,
            "mouse up hit Back on the new page"
        )
    });
    cx.simulate_click(first, Modifiers::default());
    cx.update(|_, cx| assert!(view.read(cx).menu_page == Page::Actions));
}

#[gpui::test]
fn fullscreen_switcher_preserves_manual_scroll_when_a_background_desktop_reconnects(
    app: &mut gpui::TestAppContext,
) {
    let (mut others, _connections): (Vec<_>, Vec<_>) = (0..6)
        .map(|_| {
            let (view, _, session) = connected_desktop(app);
            (view, session)
        })
        .unzip();
    let replacement = others.pop().unwrap();
    let (view, cx, _session) = connected_desktop(app);
    cx.simulate_resize(size(px(640.), px(176.)));
    set_fullscreen_list(&view, &others, cx);
    open_menu(&view, cx, Page::Sessions);
    let scroll = view.read_with(cx, |v, _| v.menu_scroll.clone());
    cx.simulate_event(gpui::ScrollEvent {
        position: scroll.bounds().center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-87.))),
        ..Default::default()
    });
    cx.run_until_parked();
    let reading = scroll.offset();
    assert!(reading.y < px(-40.));
    others[0] = replacement;
    set_fullscreen_list(&view, &others, cx);
    assert_eq!(
        scroll.offset(),
        reading,
        "a reconnect pulled the list back to the active desktop"
    );
    cx.simulate_resize(size(px(640.), px(160.)));
    cx.run_until_parked();
    assert_eq!(scroll.offset(), reading, "resize undid manual scrolling");

    // The first Enter reveals the offscreen selection. It must not activate it.
    press(cx, "enter", false);
    release(cx, "enter");
    cx.run_until_parked();
    cx.update(|window, cx| assert!(view.read(cx).menu_focus.is_focused(window)));
    let current = scroll.bounds_for_item(0).unwrap() + scroll.offset();
    assert!(ui::fully_visible(current, scroll.bounds()));
}

#[gpui::test]
fn fullscreen_switcher_keeps_the_desktop_under_the_pointer_when_an_earlier_one_closes(
    app: &mut gpui::TestAppContext,
) {
    let (others, _connections): (Vec<_>, Vec<_>) = (0..6)
        .map(|_| {
            let (view, _, session) = connected_desktop(app);
            (view, session)
        })
        .unzip();
    let (view, cx, _session) = connected_desktop(app);
    cx.simulate_resize(size(px(640.), px(176.)));
    set_fullscreen_list(&view, &others, cx);
    open_menu(&view, cx, Page::Sessions);
    press(cx, "end", false);
    release(cx, "end");
    cx.run_until_parked();
    let scroll = view.read_with(cx, |v, _| v.menu_scroll.clone());
    cx.simulate_event(gpui::ScrollEvent {
        position: scroll.bounds().center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(87.))),
        ..Default::default()
    });
    cx.run_until_parked();
    let target = scroll.bounds_for_item(3).unwrap() + scroll.offset();
    assert!(ui::fully_visible(target, scroll.bounds()));

    view.update_in(cx, |view, window, cx| {
        let mut rows = vec![view.desktop_session(cx.entity_id(), view.desktop_status(false, None))];
        rows.extend(others[1..].iter().map(|other| {
            let desktop = other.read(cx);
            desktop.desktop_session(other.entity_id(), desktop.desktop_status(true, None))
        }));
        view.set_desktop_sessions(rows, |_| Vec::new(), window, cx);
    });
    cx.run_until_parked();
    let mut events = cx.cx.events(&view);
    cx.simulate_click(target.center(), Modifiers::default());
    let switched = std::iter::from_fn(|| events.try_recv().ok()).find_map(|event| match event {
        PaneEvent::SwitchDesktop { to, .. } => Some(to),
        _ => None,
    });
    assert_eq!(switched, Some(others[2].entity_id()));
}

#[gpui::test]
fn releasing_a_press_never_switches_to_a_replacement_desktop(app: &mut gpui::TestAppContext) {
    let (other, _, _other_session) = connected_desktop(app);
    let (replacement, _, _replacement_session) = connected_desktop(app);
    let (view, cx, _session) = connected_desktop(app);
    let mut events = cx.cx.events(&view);
    set_fullscreen_desktops(&view, &other, cx);
    open_menu(&view, cx, Page::Sessions);
    let list = cx.debug_bounds("rdp-session-list").unwrap();
    let second = point(list.center().x, list.bottom() - px(20.));
    cx.simulate_mouse_down(second, MouseButton::Left, Modifiers::default());
    set_fullscreen_desktops(&view, &replacement, cx);
    cx.simulate_mouse_up(second, MouseButton::Left, Modifiers::default());
    let mut switched = || {
        std::iter::from_fn(|| events.try_recv().ok()).find_map(|event| match event {
            PaneEvent::SwitchDesktop { to, .. } => Some(to),
            _ => None,
        })
    };
    assert_eq!(switched(), None, "mouse down belonged to the old desktop");
    cx.simulate_keystrokes("end");
    press(cx, "enter", false);
    set_fullscreen_desktops(&view, &other, cx);
    release(cx, "enter");
    assert_eq!(switched(), None, "Enter belonged to the replaced desktop");
    cx.update(|window, cx| assert!(view.read(cx).menu_focus.is_focused(window)));
    cx.simulate_click(second, Modifiers::default());
    assert_eq!(switched(), Some(other.entity_id()));
}

#[gpui::test]
fn confirming_the_current_desktop_preserves_the_keyboard_destination(
    app: &mut gpui::TestAppContext,
) {
    let (other, _, _other_session) = connected_desktop(app);
    let (view, cx, _session) = connected_desktop(app);
    set_fullscreen_desktops(&view, &other, cx);
    let confirm = |cx: &mut VisualTestContext| {
        press(cx, "ctrl-alt-home", false);
        release(cx, "home");
        press(cx, "enter", false);
        release(cx, "enter");
        view.read_with(cx, |v, _| {
            assert!(v.menu_trigger() == Some(Page::Sessions) && v.menu_index == 0);
        });
        press(cx, "enter", false);
        release(cx, "enter");
        view.read_with(cx, |v, _| assert!(v.menu.is_none()));
    };
    take_control(&view, cx);
    confirm(cx);
    press(cx, "a", false);
    view.read_with(cx, |v, _| {
        assert_eq!(v.pressed_keys, BTreeSet::from([0x1e]))
    });
    release(cx, "a");

    view.update(&mut cx.cx, |v, cx| v.release_control(cx));
    confirm(cx);
    press(cx, "down", false);
    release(cx, "down");
    cx.update(|window, cx| {
        let v = view.read(cx);
        assert!(
            v.menu_trigger() == Some(Page::Sessions) && v.menu_focus.is_focused(window),
            "Down no longer opens the session list after confirming the current desktop"
        );
        assert!(!v.captures_keyboard() && v.pressed_keys.is_empty());
    });
}

#[gpui::test]
fn losing_the_last_switch_target_keeps_toolbar_navigation_out_of_the_desktop(
    app: &mut gpui::TestAppContext,
) {
    let (other, _, _other_session) = connected_desktop(app);
    let (view, cx, _session) = connected_desktop(app);
    set_fullscreen_desktops(&view, &other, cx);
    take_control(&view, cx);
    press(cx, "ctrl-alt-home", false);
    release(cx, "home");
    for _ in 0..2 {
        press(cx, "down", false);
        release(cx, "down");
    }
    view.read_with(cx, |v, _| {
        assert!(v.menu_trigger() == Some(Page::Sessions));
        assert_eq!(v.menu_index, 1);
    });
    // The other window closes while the user is about to confirm the switch.
    view.update_in(cx, |v, window, cx| {
        let current = v.desktop_session(cx.entity_id(), v.desktop_status(false, None));
        v.set_desktop_sessions(vec![current], |_| Vec::new(), window, cx);
    });
    cx.run_until_parked();
    press(cx, "enter", false);
    cx.update(|window, cx| {
        let v = view.read(cx);
        assert!(
            v.pressed_keys.is_empty(),
            "switcher Enter reached the remote desktop"
        );
        assert_eq!(
            v.toolbar_focus.focused(window),
            Some(fullscreen::ToolbarButton::Actions)
        );
    });
    release(cx, "enter");
    view.read_with(cx, |v, _| assert!(v.menu_trigger() == Some(Page::Actions)));
    for _ in 0..2 {
        press(cx, "escape", false);
        release(cx, "escape");
    }
    press(cx, "a", false);
    view.read_with(cx, |v, _| {
        assert_eq!(v.pressed_keys, BTreeSet::from([0x1e]))
    });
    release(cx, "a");
}

#[gpui::test]
fn fullscreen_switcher_keeps_enter_when_a_preceding_desktop_closes(app: &mut gpui::TestAppContext) {
    let (other, _, _other_session) = connected_desktop(app);
    let (target, _, _target_session) = connected_desktop(app);
    let (view, cx, _session) = connected_desktop(app);
    let mut events = cx.cx.events(&view);
    set_fullscreen_list(&view, &[other, target.clone()], cx);
    open_menu(&view, cx, Page::Sessions);
    press(cx, "end", false);
    release(cx, "end");
    press(cx, "enter", false);
    view.update_in(cx, |view, window, cx| {
        let desktop = target.read(cx);
        let rows = vec![
            view.desktop_session(cx.entity_id(), view.desktop_status(false, None)),
            desktop.desktop_session(target.entity_id(), desktop.desktop_status(true, None)),
        ];
        view.set_desktop_sessions(rows, |_| Vec::new(), window, cx);
    });
    cx.run_until_parked();
    release(cx, "enter");
    cx.run_until_parked();
    let switched = std::iter::from_fn(|| events.try_recv().ok()).find_map(|event| match event {
        PaneEvent::SwitchDesktop { to, .. } => Some(to),
        _ => None,
    });
    assert_eq!(switched, Some(target.entity_id()));
}

#[gpui::test]
fn fullscreen_switcher_keeps_enter_when_an_unrelated_desktop_reconnects(
    app: &mut gpui::TestAppContext,
) {
    let (target, _, _target_session) = connected_desktop(app);
    let (other, _, _other_session) = connected_desktop(app);
    let (replacement, _, _replacement_session) = connected_desktop(app);
    let (view, cx, _session) = connected_desktop(app);
    let mut events = cx.cx.events(&view);
    set_fullscreen_list(&view, &[target.clone(), other], cx);
    open_menu(&view, cx, Page::Sessions);
    press(cx, "down", false);
    release(cx, "down");
    press(cx, "enter", false);
    set_fullscreen_list(&view, &[target.clone(), replacement], cx);
    release(cx, "enter");
    cx.run_until_parked();
    let switched = std::iter::from_fn(|| events.try_recv().ok()).find_map(|event| match event {
        PaneEvent::SwitchDesktop { to, .. } => Some(to),
        _ => None,
    });
    assert_eq!(switched, Some(target.entity_id()));
}

#[gpui::test]
fn menu_refresh_preserves_escape_when_another_desktop_reconnects(app: &mut gpui::TestAppContext) {
    let (other, _, _other_session) = connected_desktop(app);
    let (replacement, _, _replacement_session) = connected_desktop(app);
    let (view, cx, _session) = connected_desktop(app);
    set_fullscreen_desktops(&view, &other, cx);
    take_control(&view, cx);
    open_menu(&view, cx, Page::Sessions);
    press(cx, "down", false);
    release(cx, "down");
    press(cx, "enter", false);
    set_fullscreen_desktops(&view, &replacement, cx);
    release(cx, "enter");
    cx.update(|window, cx| assert!(view.read(cx).menu_focus.is_focused(window)));
    press(cx, "escape", false);
    set_fullscreen_desktops(&view, &other, cx);
    release(cx, "escape");
    cx.update(|window, cx| {
        let v = view.read(cx);
        assert!(
            v.menu.is_none(),
            "reconnecting a background desktop swallowed Escape"
        );
        assert!(v.focus.is_focused(window) && v.remote_input_enabled());
    });
}

fn refresh_folders(view: &Entity<RdpView>, cx: &mut VisualTestContext, ids: &[u32]) {
    view.update_in(cx, |v, window, cx| {
        let folders = ids
            .iter()
            .map(|&id| {
                let folder = RdpSharedFolder {
                    name: format!("Drive{id}"),
                    path: std::env::current_dir().unwrap().join(format!("folder{id}")),
                    read_only: true,
                };
                (id, folder)
            })
            .collect();
        v.handle_event(
            RdpEvent::SharedFolders {
                enabled: true,
                folders,
            },
            window,
            cx,
        );
    });
}

#[gpui::test]
fn scrolling_shared_folders_interrupts_a_pending_unshare_but_not_escape(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    cx.simulate_resize(size(px(640.), px(228.)));
    refresh_folders(&view, cx, &[1, 2, 3, 4, 5, 6, 7, 8]);
    open_menu(&view, cx, Page::Actions);
    view.update_in(cx, |v, window, cx| {
        v.run_menu_action(Action::SharedFolders, window, cx)
    });
    cx.run_until_parked();
    for _ in 0..2 {
        press(cx, "down", false);
        release(cx, "down");
    }
    let scroll = view.read_with(cx, |v, _| {
        assert!(visible_action(v).1 == Action::UnshareFolder(1));
        v.menu_scroll.clone()
    });
    for (key, expected) in [("enter", Page::SharedFolders), ("escape", Page::Actions)] {
        press(cx, key, false);
        let before = scroll.offset();
        cx.simulate_event(gpui::ScrollEvent {
            position: scroll.bounds().center(),
            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-24.))),
            ..Default::default()
        });
        cx.run_until_parked();
        assert!(scroll.offset().y < before.y);
        assert!(view.read_with(cx, |v, _| visible_action(v).1 == Action::UnshareFolder(1)));
        release(cx, key);
        cx.run_until_parked();
        cx.update(|window, cx| {
            let v = view.read(cx);
            assert!(v.menu_focus.is_focused(window), "menu closed after {key}");
            assert!(v.menu_page == expected);
        });
    }
}

#[gpui::test]
fn shared_folder_refresh_keeps_the_reading_position_until_keyboard_navigation(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    cx.simulate_resize(size(px(640.), px(194.)));
    refresh_folders(&view, cx, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
    open_menu(&view, cx, Page::Actions);
    view.update_in(cx, |v, window, cx| {
        v.run_menu_action(Action::SharedFolders, window, cx)
    });
    cx.run_until_parked();
    for _ in 0..3 {
        press(cx, "down", false);
        release(cx, "down");
    }
    let scroll = view.read_with(cx, |v, _| {
        assert!(visible_action(v).1 == Action::UnshareFolder(2));
        v.menu_scroll.clone()
    });
    cx.simulate_event(gpui::ScrollEvent {
        position: scroll.bounds().center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-157.))),
        ..Default::default()
    });
    cx.run_until_parked();
    let row = |i| scroll.bounds_for_item(i).unwrap() + scroll.offset();
    let reading = row(7); // Drive6, with Drive2 selected above the viewport.
    assert!(ui::fully_visible(reading, scroll.bounds()));
    assert!(row(3).bottom() < scroll.bounds().top());
    refresh_folders(&view, cx, &[2, 3, 4, 5, 6, 7, 8, 9, 10]);
    cx.run_until_parked();
    assert_eq!(row(6), reading, "removing Drive1 displaced Drive6");

    // The first Enter reveals the hidden selection without unsharing it.
    press(cx, "enter", false);
    release(cx, "enter");
    cx.run_until_parked();
    cx.update(|window, cx| {
        let v = view.read(cx);
        assert!(v.menu_page == Page::SharedFolders && v.menu_focus.is_focused(window));
        assert!(visible_action(v).1 == Action::UnshareFolder(2));
    });
}

#[gpui::test]
fn shared_folder_menu_follows_the_selected_folder_until_it_disappears(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    refresh_folders(&view, cx, &[1, 2]);
    open_menu(&view, cx, Page::Actions);
    view.update_in(cx, |v, window, cx| {
        v.run_menu_action(Action::SharedFolders, window, cx)
    });
    cx.run_until_parked();
    press(cx, "end", false);
    release(cx, "end");
    for (ids, expected) in [
        (&[2, 3][..], Action::UnshareFolder(2)),
        (&[3][..], Action::Back),
    ] {
        press(cx, "enter", false);
        refresh_folders(&view, cx, ids);
        release(cx, "enter");
        cx.run_until_parked();
        cx.update(|window, cx| {
            let v = view.read(cx);
            assert!(v.menu_page == Page::SharedFolders && v.menu_focus.is_focused(window));
            assert!(visible_action(v).1 == expected, "shares {ids:?}");
        });
    }
}

#[gpui::test]
fn double_clicking_shared_folders_cannot_stop_sharing_a_drive(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    cx.update(|window, _| window.toggle_fullscreen());
    refresh_folders(&view, cx, &[1, 2, 3, 4]);
    cx.run_until_parked();
    open_menu(&view, cx, Page::Actions);
    let position = view.read_with(cx, |v, _| {
        let row = v
            .menu_rows()
            .position(|(_, a)| a == Action::SharedFolders)
            .unwrap();
        v.menu_scroll.bounds_for_item(row).unwrap().center() + v.menu_scroll.offset()
    });
    cx.simulate_click(position, Modifiers::default());
    cx.run_until_parked();
    view.read_with(cx, |v, _| {
        assert!(v.menu_page == Page::SharedFolders);
        assert!(v.menu_rows().enumerate().any(|(i, (_, action))| {
            matches!(action, Action::UnshareFolder(_))
                && (v.menu_scroll.bounds_for_item(i).unwrap() + v.menu_scroll.offset())
                    .contains(&position)
        }));
    });
    crate::app::second_click(cx, position);
    assert!(
        view.read_with(cx, |v, _| v.menu_page == Page::SharedFolders),
        "the second click stopped sharing a drive"
    );
    cx.simulate_click(position, Modifiers::default());
    assert!(view.read_with(cx, |v, _| v.menu.is_none()));
}

#[gpui::test]
fn mouse_release_never_removes_a_replacement_shared_folder(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    refresh_folders(&view, cx, &[1]);
    open_menu(&view, cx, Page::Actions);
    view.update_in(cx, |v, window, cx| {
        v.run_menu_action(Action::SharedFolders, window, cx)
    });
    cx.run_until_parked();
    let row = view.read_with(cx, |v, _| {
        v.menu_scroll.bounds_for_item(2).unwrap().center() + v.menu_scroll.offset()
    });
    cx.simulate_mouse_down(row, MouseButton::Left, Modifiers::default());
    refresh_folders(&view, cx, &[2]);
    cx.run_until_parked();
    cx.simulate_mouse_up(row, MouseButton::Left, Modifiers::default());
    cx.update(|window, cx| {
        let v = view.read(cx);
        assert!(
            v.menu_page == Page::SharedFolders,
            "a stale click unshared the new drive"
        );
        assert!(v.menu_focus.is_focused(window));
    });
    cx.simulate_click(row, Modifiers::default());
    cx.update(|_, cx| assert!(view.read(cx).menu.is_none()));
}

#[gpui::test]
fn menu_refresh_preserves_escape_when_shared_folders_change(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    let refresh = |cx: &mut VisualTestContext, id| refresh_folders(&view, cx, &[id]);
    refresh(cx, 1);
    open_menu(&view, cx, Page::Actions);
    view.update_in(cx, |v, window, cx| {
        v.run_menu_action(Action::SharedFolders, window, cx)
    });
    press(cx, "end", false);
    release(cx, "end");
    press(cx, "enter", false);
    refresh(cx, 2);
    release(cx, "enter");
    cx.update(|_, cx| assert!(view.read(cx).menu_page == Page::SharedFolders));
    press(cx, "escape", false);
    refresh(cx, 3);
    release(cx, "escape");
    cx.update(|window, cx| {
        let v = view.read(cx);
        assert!(
            v.menu_page == Page::Actions,
            "updating shared folders swallowed Escape"
        );
        assert!(v.menu_focus.is_focused(window));
    });
}

#[gpui::test]
fn pressing_a_session_row_supersedes_the_pending_keyboard_switch(app: &mut gpui::TestAppContext) {
    let (target, _, _target_session) = connected_desktop(app);
    let (other, _, _other_session) = connected_desktop(app);
    let (view, cx, _session) = connected_desktop(app);
    set_fullscreen_list(&view, &[target.clone(), other], cx);
    open_menu(&view, cx, Page::Sessions);
    let middle = cx.debug_bounds("rdp-session-list").unwrap().center();
    cx.simulate_mouse_move(middle, None, Modifiers::default());
    press(cx, "end", false);
    release(cx, "end");
    let mut events = cx.cx.events(&view);
    press(cx, "space", false);
    cx.simulate_mouse_down(middle, MouseButton::Left, Modifiers::default());
    release(cx, "space");
    cx.simulate_mouse_up(middle, MouseButton::Left, Modifiers::default());
    let switched = std::iter::from_fn(|| events.try_recv().ok()).find_map(|event| match event {
        PaneEvent::SwitchDesktop { to, .. } => Some(to),
        _ => None,
    });
    assert_eq!(switched, Some(target.entity_id()));
}

#[gpui::test]
fn typing_during_a_fullscreen_switch_requires_a_fresh_confirmation(app: &mut gpui::TestAppContext) {
    let (target, _, _target_session) = connected_desktop(app);
    let (view, cx, _session) = connected_desktop(app);
    set_fullscreen_desktops(&view, &target, cx);
    open_menu(&view, cx, Page::Sessions);
    press(cx, "down", false);
    release(cx, "down");
    let mut events = cx.cx.events(&view);
    press(cx, "space", false);
    press(cx, "a", false);
    release(cx, "space");
    release(cx, "a");
    cx.update(|window, cx| {
        let v = view.read(cx);
        assert!(v.menu_focus.is_focused(window) && v.pressed_keys.is_empty());
        assert_eq!(v.menu_index, 1);
    });
    press(cx, "space", false);
    release(cx, "space");
    assert!(std::iter::from_fn(|| events.try_recv().ok()).any(
        |event| matches!(event, PaneEvent::SwitchDesktop { to, .. } if to == target.entity_id())
    ));
}

#[gpui::test]
fn held_menu_activation_cannot_move_to_a_different_desktop(app: &mut gpui::TestAppContext) {
    let (other, _, _other_session) = connected_desktop(app);
    let (view, cx, _session) = connected_desktop(app);
    set_fullscreen_desktops(&view, &other, cx);
    open_menu(&view, cx, Page::Sessions);
    let list = cx.debug_bounds("rdp-session-list").unwrap();
    press(cx, "enter", false);
    cx.simulate_mouse_move(
        point(list.center().x, list.bottom() - px(20.)),
        None,
        Modifiers::default(),
    );
    cx.update(|_, cx| assert_eq!(view.read(cx).menu_index, 1));
    release(cx, "enter");
    cx.update(|window, cx| assert!(view.read(cx).menu_focus.is_focused(window)));
    press(cx, "enter", false);
    release(cx, "enter");
    cx.update(|_, cx| assert!(view.read(cx).menu.is_none()));
}

#[gpui::test]
fn a_held_menu_key_does_not_activate_an_item_on_a_new_page(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    open_menu(&view, cx, Page::Actions);
    press(cx, "enter", false);
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.run_menu_action(Action::ConnectionInfo, window, cx)
        });
    });
    release(cx, "enter");
    cx.update(|_, cx| assert!(view.read(cx).menu_page == Page::ConnectionInfo));
}

#[gpui::test]
fn clicking_the_performance_readout_opens_and_dismisses_its_own_information_page(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    cx.update(|window, cx| {
        window.toggle_fullscreen();
        view.update(cx, |view, cx| {
            view.toolbar_pinned = true;
            view.toolbar_metrics = true;
            cx.notify();
        });
    });
    let metrics = cx.debug_bounds("rdp-toolbar-metrics").unwrap().center();
    cx.simulate_click(metrics, Modifiers::default());
    cx.update(|_, cx| {
        let view = view.read(cx);
        assert!(view.menu.is_some() && view.menu_page == Page::ConnectionInfo);
    });
    cx.simulate_click(metrics, Modifiers::default());
    cx.update(|_, cx| assert!(view.read(cx).menu.is_none()));
    cx.simulate_click(metrics, Modifiers::default());
    press(cx, "escape", false);
    release(cx, "escape");
    cx.update(|window, cx| {
        let view = view.read(cx);
        assert!(view.menu.is_none());
        assert!(
            view.toolbar_focus
                .handle(fullscreen::ToolbarButton::Metrics)
                .is_focused(window)
        );
    });
    // A resize can remove the trigger while its details are open.
    press(cx, "enter", false);
    release(cx, "enter");
    cx.update(|_, cx| assert!(view.read(cx).menu_trigger() == Some(Page::ConnectionInfo)));
    cx.update(|_, cx| cx.set_global(PaintedMetrics::default()));
    cx.simulate_resize(size(px(900.), px(204.)));
    cx.run_until_parked();
    press(cx, "end", false);
    release(cx, "end");
    cx.run_until_parked();
    cx.update(|_, cx| assert!(!cx.global::<PaintedMetrics>().clipboard.is_empty()));
    cx.simulate_resize(size(px(360.), px(204.)));
    cx.run_until_parked();
    cx.update(|window, cx| {
        let view = view.read(cx);
        assert!(view.menu_page == Page::ConnectionInfo && view.menu_focus.is_focused(window));
        assert!(view.menu_trigger() == Some(Page::Actions));
        assert!(!cx.global::<PaintedMetrics>().clipboard.is_empty());
    });
    press(cx, "escape", false);
    release(cx, "escape");
    cx.update(|window, cx| {
        let view = view.read(cx);
        assert!(view.menu_page == Page::Actions && view.menu_focus.is_focused(window));
    });
    press(cx, "escape", false);
    release(cx, "escape");
    cx.simulate_resize(gpui::size(gpui::px(900.), gpui::px(600.)));
    cx.run_until_parked();
    open_menu(&view, cx, Page::ConnectionInfo);
    press(cx, "space", false);
    release(cx, "space");
    cx.update(|window, cx| {
        let view = view.read(cx);
        assert!(!view.view_state().toolbar_metrics);
        assert!(view.menu_page == Page::ConnectionInfo && view.menu_focus.is_focused(window));
        assert!(view.menu_trigger() == Some(Page::Actions));
    });
}

fn begin_toolbar_drag(
    view: &Entity<RdpView>,
    cx: &mut VisualTestContext,
) -> (Bounds<Pixels>, Point<Pixels>) {
    view.update(&mut cx.cx, |v, cx| v.set_fullscreen_bar_position(0.25, cx));
    cx.run_until_parked();
    let title = "rdp-session-title";
    let origin = cx.debug_bounds(title).unwrap();
    let moved = origin.center() + point(px(90.), px(0.));
    let modifiers = Modifiers::default();
    cx.simulate_mouse_down(origin.center(), MouseButton::Left, modifiers);
    cx.simulate_mouse_move(moved, MouseButton::Left, modifiers);
    cx.run_until_parked();
    assert_ne!(cx.debug_bounds(title).unwrap(), origin);
    (origin, moved)
}

#[gpui::test]
fn dragging_the_fullscreen_bar_keeps_wheel_input_local_until_mouse_up(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    set_fullscreen_list(&view, &[], cx);
    take_control(&view, cx);
    let desktop = view.read_with(cx, |view, _| view.bounds.unwrap().center());
    let wheel = gpui::ScrollEvent {
        position: desktop,
        delta: gpui::ScrollDelta::Lines(point(0., -3.)),
        ..Default::default()
    };
    for cancel in [false, true] {
        begin_toolbar_drag(&view, cx);
        cx.simulate_mouse_move(desktop, MouseButton::Left, Modifiers::default());
        if cancel {
            press(cx, "escape", false);
            release(cx, "escape");
        }
        // A wheel command reaching the remote input queue cancels a pending paste.
        let paste = view.read_with(cx, |view, _| {
            view.sender.as_ref().unwrap().watch_paste_input()
        });
        cx.simulate_event(wheel.clone());
        assert!(!paste.is_cancelled(), "drag scrolled the remote desktop");
        cx.simulate_mouse_up(desktop, MouseButton::Left, Modifiers::default());
        assert!(!paste.is_cancelled(), "release interrupted a paste");
        cx.simulate_event(wheel.clone());
        assert!(paste.is_cancelled(), "remote scrolling did not resume");
    }
}

#[gpui::test]
fn switching_windows_from_the_desktop_or_toolbar_restores_auto_hide(
    app: &mut gpui::TestAppContext,
) {
    for (focus_toolbar, open_actions) in [(false, false), (true, false), (true, true)] {
        let (view, cx, _session) = connected_desktop(app);
        let enter = cx.debug_bounds("rdp-enter-fullscreen").unwrap();
        cx.simulate_click(enter.center(), Modifiers::default());
        cx.run_until_parked();
        take_control(&view, cx);
        if focus_toolbar {
            press(cx, "ctrl-alt-home", false);
            release(cx, "home");
        }
        if open_actions {
            press(cx, "down", false);
            release(cx, "down");
        }
        cx.update(|window, cx| {
            let v = view.read(cx);
            assert_eq!(v.menu_focus.is_focused(window), open_actions);
            assert_eq!(
                v.toolbar_focus.focused(window).is_some(),
                focus_toolbar && !open_actions
            );
            assert_eq!(v.remote_input_enabled(), !focus_toolbar);
        });
        crate::app::switch_windows(cx);
        cx.background_executor
            .advance_clock(std::time::Duration::from_secs(2));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("rdp-session-title").is_none(),
            "the unpinned toolbar stayed over the desktop (toolbar={focus_toolbar}, menu={open_actions})"
        );
    }
}

#[gpui::test]
fn unpinned_bar_auto_hides_after_switching_windows_during_a_drag(app: &mut gpui::TestAppContext) {
    for controlled in [true, false] {
        let (view, cx, _session) = connected_desktop(app);
        if controlled {
            take_control(&view, cx);
        }
        let modifiers = Modifiers::default();
        let enter = cx.debug_bounds("rdp-enter-fullscreen").unwrap();
        cx.simulate_click(enter.center(), modifiers);
        cx.run_until_parked();
        let origin = cx.debug_bounds("rdp-session-title").unwrap();
        let desktop = view.read_with(cx, |v, _| v.bounds.unwrap().center());
        cx.simulate_mouse_move(origin.center(), None, modifiers);
        cx.simulate_mouse_down(origin.center(), MouseButton::Left, modifiers);
        cx.simulate_mouse_move(desktop, MouseButton::Left, modifiers);
        cx.run_until_parked();
        assert_ne!(cx.debug_bounds("rdp-session-title").unwrap(), origin);
        // Mouse-up goes to the other application.
        cx.deactivate_window();
        cx.run_until_parked();
        cx.update(|window, _| window.activate_window());
        cx.simulate_mouse_move(desktop, None, modifiers);
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("rdp-session-title"), Some(origin));
        cx.background_executor
            .advance_clock(std::time::Duration::from_secs(2));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("rdp-session-title").is_none(),
            "the interrupted drag disabled auto-hide (controlled={controlled})"
        );
    }
}

#[gpui::test]
fn interrupted_toolbar_drag_never_moves_the_bar_after_reactivation(app: &mut gpui::TestAppContext) {
    let (other, _, _other_session) = connected_desktop(app);
    let (view, cx, _session) = connected_desktop(app);
    set_fullscreen_desktops(&view, &other, cx);
    view.update(&mut cx.cx, |v, cx| v.release_control(cx));
    let (origin, moved) = begin_toolbar_drag(&view, cx);
    let modifiers = Modifiers::default();

    // Alt+Tab can move mouse-up to a different application.
    cx.deactivate_window();
    cx.run_until_parked();
    cx.update(|window, _| window.activate_window());
    cx.simulate_mouse_move(moved, None, modifiers);
    cx.run_until_parked();
    assert_eq!(
        cx.debug_bounds("rdp-session-title").unwrap(),
        origin,
        "lost mouse-up committed the drag"
    );
    view.read_with(cx, |v, _| {
        assert_eq!(v.window_state.rdp_toolbar_position.get(), Some(0.25));
        assert!(!v.captures_keyboard());
    });
    cx.simulate_click(origin.center(), modifiers);
    cx.run_until_parked();
    view.read_with(cx, |v, _| assert!(v.menu_trigger() == Some(Page::Sessions)));
}

#[gpui::test]
fn escape_cancels_a_local_toolbar_drag_without_reaching_the_desktop(
    app: &mut gpui::TestAppContext,
) {
    let (other, _, _other_session) = connected_desktop(app);
    let (view, cx, _session) = connected_desktop(app);
    set_fullscreen_desktops(&view, &other, cx);
    take_control(&view, cx);
    view.update(&mut cx.cx, |v, _| v.toolbar_pinned = false);
    let (origin, destination) = begin_toolbar_drag(&view, cx);
    let title = "rdp-session-title";
    let modifiers = Modifiers::default();
    press(cx, "escape", false);
    cx.run_until_parked();
    view.read_with(cx, |v, _| {
        assert!(
            v.pressed_keys.is_empty(),
            "Escape reached the remote desktop"
        );
    });
    assert_eq!(cx.debug_bounds(title).unwrap(), origin);
    let away = destination + point(px(0.), px(90.));
    cx.simulate_mouse_move(away, MouseButton::Left, modifiers);
    cx.simulate_mouse_up(away, MouseButton::Left, modifiers);
    press(cx, "escape", true);
    cx.run_until_parked();
    assert_eq!(cx.debug_bounds(title).unwrap(), origin);
    view.read_with(cx, |v, _| {
        assert!(v.menu.is_none() && v.remote_input_enabled());
        assert_eq!(v.window_state.rdp_toolbar_position.get(), Some(0.25));
        assert!(v.pressed_keys.is_empty());
        assert!(v.physical_buttons.is_empty() && v.pressed_buttons.is_empty());
    });
    release(cx, "escape");
    press(cx, "escape", false);
    view.read_with(cx, |v, _| assert!(v.pressed_keys.contains(&1)));
    release(cx, "escape");
    cx.background_executor
        .advance_clock(std::time::Duration::from_secs(2));
    cx.run_until_parked();
    assert!(cx.debug_bounds(title).is_none());
    press(cx, "ctrl-alt-home", false);
    release(cx, "home");
    cx.run_until_parked();
    assert_eq!(cx.debug_bounds(title).unwrap(), origin);
    open_menu(&view, cx, Page::Sessions);
}

#[gpui::test]
fn fullscreen_toolbar_held_keys_do_not_repeat_into_the_remote_desktop(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    cx.update(|window, cx| {
        window.toggle_fullscreen();
        view.update(cx, |_, cx| cx.notify());
    });
    take_control(&view, cx);
    for key in [
        "enter",
        "space",
        "tab",
        "left",
        "right",
        "home",
        "end",
        "backspace",
        "delete",
        "a",
    ] {
        press(cx, "ctrl-alt-home", false);
        release(cx, "home");
        press(cx, key, false);
        press(cx, "escape", false);
        release(cx, "escape");
        press(cx, key, true);
        // X11 can deliver a repeat without the held flag or an intervening release.
        press(cx, key, false);
        cx.update(|window, cx| {
            let v = view.read(cx);
            assert!(v.focus.is_focused(window) && v.remote_input_enabled());
            assert!(v.pressed_keys.is_empty(), "held {key} reached the desktop");
        });
        release(cx, key);
        press(cx, key, false);
        cx.update(|_, cx| assert!(!view.read(cx).pressed_keys.is_empty()));
        release(cx, key);
    }
}

#[gpui::test]
fn fullscreen_toolbar_release_cannot_activate_another_button(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    cx.update(|window, cx| {
        window.toggle_fullscreen();
        view.update(cx, |_, cx| cx.notify());
    });
    take_control(&view, cx);
    press(cx, "ctrl-alt-home", false);
    release(cx, "home");
    for key in ["enter", "space"] {
        press(cx, key, false);
        press(cx, "shift-tab", false);
        release(cx, "tab");
        release(cx, key);
        cx.update(|window, cx| {
            let v = view.read(cx);
            assert_eq!(
                v.toolbar_focus.focused(window),
                Some(fullscreen::ToolbarButton::Metrics)
            );
            assert!(v.menu.is_none(), "a held key opened a different button");
        });
        press(cx, key, false);
        release(cx, key);
        cx.update(|_, cx| assert!(view.read(cx).menu_trigger() == Some(Page::ConnectionInfo)));
        press(cx, "escape", false);
        release(cx, "escape");
        press(cx, "tab", false);
        release(cx, "tab");
    }
}

#[gpui::test]
fn fullscreen_toolbar_does_not_reopen_a_cancelled_menu_on_key_release(
    app: &mut gpui::TestAppContext,
) {
    let (other, _, _other_session) = connected_desktop(app);
    let (view, cx, _session) = connected_desktop(app);
    set_fullscreen_desktops(&view, &other, cx);
    take_control(&view, cx);
    press(cx, "ctrl-alt-home", false);
    release(cx, "home");
    press(cx, "enter", false);
    release(cx, "enter");
    cx.update(|_, cx| assert!(view.read(cx).menu_trigger() == Some(Page::Sessions)));
    press(cx, "down", false);
    release(cx, "down");
    press(cx, "enter", false);
    press(cx, "escape", false);
    release(cx, "escape");
    release(cx, "enter");
    cx.update(|window, cx| {
        let v = view.read(cx);
        assert!(
            v.menu.is_none(),
            "releasing Enter reopened the session switcher"
        );
        assert_eq!(
            v.toolbar_focus.focused(window),
            Some(fullscreen::ToolbarButton::Session)
        );
    });
    press(cx, "escape", false);
    release(cx, "escape");
    cx.update(|_, cx| assert!(view.read(cx).remote_input_enabled()));
}

#[gpui::test]
fn fullscreen_toolbar_arrow_keys_follow_the_visible_buttons(app: &mut gpui::TestAppContext) {
    use fullscreen::ToolbarButton;
    let (other, _, _other_session) = connected_desktop(app);
    let (view, cx, _session) = connected_desktop(app);
    set_fullscreen_desktops(&view, &other, cx);
    take_control(&view, cx);
    press(cx, "ctrl-alt-home", false);
    // Ctrl and Alt can be released while Home is still repeating.
    press(cx, "home", true);
    release(cx, "home");
    cx.update(|window, cx| {
        assert_eq!(
            view.read(cx).toolbar_focus.focused(window),
            Some(ToolbarButton::Session)
        );
    });
    let go = |cx: &mut VisualTestContext, key: &'static str, expected| {
        press(cx, key, false);
        release(cx, key);
        cx.update(|window, cx| {
            let v = view.read(cx);
            assert_eq!(v.toolbar_focus.focused(window), Some(expected), "{key}");
            assert!(v.menu.is_none() && v.pressed_keys.is_empty());
        });
    };
    for held in [false, true] {
        press(cx, "right", false);
        press(cx, "right", held);
        release(cx, "right");
        cx.update(|window, cx| {
            assert_eq!(
                view.read(cx).toolbar_focus.focused(window),
                Some(ToolbarButton::Actions)
            );
        });
        go(cx, "left", ToolbarButton::Metrics);
        go(cx, "left", ToolbarButton::Session);
    }
    go(cx, "end", ToolbarButton::Fullscreen);
    go(cx, "home", ToolbarButton::Pin);
    cx.simulate_resize(size(px(360.), px(400.)));
    cx.run_until_parked();
    go(cx, "right", ToolbarButton::Session);
    go(cx, "right", ToolbarButton::Actions);
}

#[gpui::test]
fn fullscreen_toolbar_vertical_arrows_open_the_focused_menu_and_return_to_its_button(
    app: &mut gpui::TestAppContext,
) {
    use fullscreen::ToolbarButton;
    let (other, _, _other_session) = connected_desktop(app);
    let (view, cx, _session) = connected_desktop(app);
    set_fullscreen_desktops(&view, &other, cx);
    take_control(&view, cx);
    press(cx, "ctrl-alt-home", false);
    release(cx, "home");
    let tap = |cx: &mut VisualTestContext, key| {
        press(cx, key, false);
        release(cx, key);
        cx.run_until_parked();
    };
    for (button, page) in [
        (ToolbarButton::Session, Page::Sessions),
        (ToolbarButton::Metrics, Page::ConnectionInfo),
        (ToolbarButton::Actions, Page::Actions),
    ] {
        press(cx, "down", true);
        release(cx, "down");
        cx.update(|window, cx| {
            let v = view.read(cx);
            assert!(v.menu.is_none(), "a held arrow opened the menu");
            assert_eq!(v.toolbar_focus.focused(window), Some(button));
        });
        for key in ["down", "up"] {
            tap(cx, key);
            cx.update(|window, cx| {
                let v = view.read(cx);
                assert!(
                    v.menu_trigger() == Some(page),
                    "{key} did not open {button:?}"
                );
                assert!(v.menu_focus.is_focused(window) && v.pressed_keys.is_empty());
                match button {
                    ToolbarButton::Session => assert_eq!(v.menu_index, usize::from(key == "up")),
                    ToolbarButton::Metrics => {
                        assert!(visible_action(v).1 == Action::ToolbarMetrics)
                    }
                    _ => {
                        let expected = if key == "up" {
                            Action::Disconnect
                        } else {
                            Action::Display
                        };
                        assert!(visible_action(v).1 == expected);
                    }
                }
            });
            tap(cx, "escape");
            cx.update(|window, cx| {
                let v = view.read(cx);
                assert_eq!(v.toolbar_focus.focused(window), Some(button));
                assert!(v.menu.is_none() && !v.captures_keyboard());
            });
        }
        tap(cx, "right");
    }
    tap(cx, "down");
    view.read_with(cx, |v, _| {
        assert!(v.menu.is_none() && v.state == State::Connected)
    });
    tap(cx, "escape");
    press(cx, "a", false);
    view.read_with(cx, |v, _| {
        assert_eq!(v.pressed_keys, BTreeSet::from([0x1e]))
    });
    release(cx, "a");
}

#[gpui::test]
fn dismissing_fullscreen_feedback_preserves_the_keyboard_destination(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    set_fullscreen_list(&view, &[], cx);
    take_control(&view, cx);
    for toolbar in [true, false] {
        view.update_in(cx, |v, _, cx| {
            v.notice = Some(i18n_key::RDP_DISPLAY_LAYOUT_DECLINED);
            cx.notify();
        });
        if toolbar {
            press(cx, "ctrl-alt-home", false);
            release(cx, "home");
            press(cx, "enter", false);
        }
        cx.run_until_parked();
        let close = cx.debug_bounds("rdp-dismiss").unwrap().center();
        cx.simulate_click(close, Modifiers::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-dismiss").is_none());
        if toolbar {
            release(cx, "enter");
            cx.update(|window, cx| {
                assert!(view.read(cx).menu.is_none(), "Enter opened the menu");
                assert_eq!(
                    view.read(cx).toolbar_focus.focused(window),
                    Some(fullscreen::ToolbarButton::Actions)
                );
            });
            press(cx, "escape", false);
            release(cx, "escape");
        }
        press(cx, "a", false);
        view.read_with(cx, |v, _| {
            assert!(
                v.pressed_keys.contains(&0x1e),
                "lost typing, toolbar={toolbar}"
            );
        });
        release(cx, "a");
    }
}

#[gpui::test]
fn entering_fullscreen_with_keyboard_focus_on_a_menu_keeps_actions_available(
    app: &mut gpui::TestAppContext,
) {
    for page in [Page::Actions, Page::Display] {
        let (view, cx, _session) = connected_desktop(app);
        cx.update(|window, cx| {
            window.focus_prev(cx); // Fullscreen
            window.focus_prev(cx); // Actions
            if page == Page::Display {
                window.focus_prev(cx);
            }
            window.toggle_fullscreen();
            view.update(cx, |_, cx| cx.notify());
        });
        cx.run_until_parked();
        press(cx, "down", false);
        release(cx, "down");
        cx.update(|window, cx| {
            let v = view.read(cx);
            assert!(v.fullscreen && v.menu_trigger() == Some(Page::Actions));
            assert!(v.menu_focus.is_focused(window) && v.pressed_keys.is_empty());
        });
        press(cx, "escape", false);
        release(cx, "escape");
        cx.update(|window, cx| {
            assert_eq!(
                view.read(cx).toolbar_focus.focused(window),
                Some(fullscreen::ToolbarButton::Actions)
            );
        });
    }
}

#[gpui::test]
fn fullscreen_changes_keep_keyboard_navigation_after_dismissing_a_menu(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    cx.update(|window, cx| {
        window.focus_prev(cx); // Fullscreen
        window.focus_prev(cx); // Actions
        window.focus_prev(cx); // Display
    });
    press(cx, "down", false);
    release(cx, "down");
    assert!(view.read_with(cx, |v, _| v.menu_trigger() == Some(Page::Display)));
    for fullscreen in [true, false] {
        cx.update(|window, cx| {
            window.toggle_fullscreen();
            view.update(cx, |_, cx| cx.notify());
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |v, _| v.fullscreen == fullscreen && v.menu.is_none()));
        press(cx, "down", false);
        release(cx, "down");
        cx.update(|window, cx| {
            let v = view.read(cx);
            assert!(v.menu_trigger() == Some(Page::Actions) && v.menu_focus.is_focused(window));
            assert!(!v.captures_keyboard() && v.pressed_keys.is_empty());
        });
    }
}

#[gpui::test]
fn keyboard_fullscreen_toggle_keeps_the_button_available_in_both_modes(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    cx.update(|window, cx| window.focus_prev(cx)); // Fullscreen in the pane header
    for fullscreen in [true, false, true, false] {
        press(cx, "enter", false);
        release(cx, "enter");
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert_eq!(window.is_fullscreen(), fullscreen);
            let v = view.read(cx);
            assert!(!v.captures_keyboard() && v.pressed_keys.is_empty());
        });
    }
}

#[gpui::test]
fn interrupted_desktop_toolbar_click_must_not_open_a_menu(app: &mut gpui::TestAppContext) {
    for fullscreen in [false, true] {
        let (view, cx, _session) = connected_desktop(app);
        if fullscreen {
            set_fullscreen_list(&view, &[], cx);
        }
        crate::app::interrupt_click(cx, "rdp-actions");
        view.read_with(cx, |v, _| {
            assert!(v.menu.is_none(), "fullscreen={fullscreen}")
        });
        open_menu(&view, cx, Page::Actions);
    }
}

#[gpui::test]
fn interrupted_desktop_toolbar_click_must_not_exit_fullscreen(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    set_fullscreen_list(&view, &[], cx);
    crate::app::interrupt_click(cx, "rdp-exit-fullscreen");
    cx.update(|window, _| assert!(window.is_fullscreen()));
    let exit = cx.debug_bounds("rdp-exit-fullscreen").unwrap().center();
    cx.simulate_click(exit, Modifiers::default());
    cx.update(|window, _| assert!(!window.is_fullscreen()));
}

#[gpui::test]
fn interrupted_toolbar_confirmation_cannot_exit_fullscreen(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    set_fullscreen_list(&view, &[], cx);
    take_control(&view, cx);
    press(cx, "ctrl-alt-home", false);
    release(cx, "home");
    press(cx, "end", false);
    release(cx, "end");
    for (first, second) in [("space", "enter"), ("enter", "space")] {
        press(cx, first, false);
        press(cx, second, false);
        release(cx, second);
        release(cx, first);
        cx.update(|window, _| {
            assert!(
                window.is_fullscreen(),
                "{first} + {second} exited fullscreen"
            )
        });
    }
    press(cx, "space", false);
    cx.run_until_parked();
    let pin = cx.debug_bounds("rdp-toolbar-pin").unwrap().center();
    cx.simulate_click(pin, Modifiers::default());
    release(cx, "space");
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert!(window.is_fullscreen(), "Space activated a second button");
        assert!(!view.read(cx).toolbar_pinned);
    });
    press(cx, "enter", false);
    cx.simulate_modifiers_change(Modifiers::shift());
    cx.simulate_modifiers_change(Modifiers::default());
    release(cx, "enter");
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert!(
            window.is_fullscreen(),
            "interrupted Enter exited fullscreen"
        );
        assert_eq!(
            view.read(cx).toolbar_focus.focused(window),
            Some(fullscreen::ToolbarButton::Fullscreen)
        );
    });
    press(cx, "enter", false);
    release(cx, "enter");
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert!(!window.is_fullscreen());
        assert!(view.read(cx).remote_input_enabled());
    });
}

#[gpui::test]
fn keyboard_fullscreen_exit_restores_typing_after_remote_control(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    set_fullscreen_list(&view, &[], cx);
    take_control(&view, cx);
    press(cx, "ctrl-alt-home", false);
    release(cx, "home");
    for key in ["end", "enter"] {
        press(cx, key, false);
        release(cx, key);
    }
    cx.run_until_parked();
    press(cx, "a", false);
    cx.update(|window, cx| {
        assert!(!window.is_fullscreen());
        assert!(view.read(cx).pressed_keys.contains(&0x1e));
    });
    release(cx, "a");
}

#[gpui::test]
fn fullscreen_restores_typing_after_using_local_controls(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    take_control(&view, cx);
    for (enter, button) in [
        (true, "rdp-enter-fullscreen"),
        (false, "rdp-exit-fullscreen"),
    ] {
        if enter {
            open_menu(&view, cx, Page::Actions);
        } else {
            press(cx, "ctrl-alt-home", false);
            release(cx, "home");
        }
        assert!(!view.read_with(cx, |v, _| v.captures_keyboard()));
        let position = cx.debug_bounds(button).unwrap().center();
        cx.simulate_click(position, Modifiers::default());
        cx.run_until_parked();
        press(cx, "a", false);
        cx.update(|window, cx| {
            assert_eq!(window.is_fullscreen(), enter);
            let view = view.read(cx);
            assert!(view.focus.is_focused(window));
            assert!(view.pressed_keys.contains(&0x1e), "A lost after {button}");
        });
        release(cx, "a");
    }
}

#[gpui::test]
fn fullscreen_respects_control_released_while_using_the_toolbar(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    cx.update(|window, cx| {
        window.toggle_fullscreen();
        view.update(cx, |_, cx| cx.notify());
    });
    take_control(&view, cx);
    press(cx, "ctrl-alt-home", false);
    release(cx, "home");
    view.update_in(cx, |view, _, cx| view.release_control(cx));
    let exit = cx.debug_bounds("rdp-exit-fullscreen").unwrap();
    cx.simulate_click(exit.center(), Modifiers::default());
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert!(!window.is_fullscreen());
        assert!(!view.read(cx).captures_keyboard());
    });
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
    open_menu(&view, cx, Page::Actions);
    press(cx, "enter", false);
    release(cx, "enter");
    cx.update(|window, cx| {
        let view = view.read(cx);
        assert!(view.menu_page == Page::Display && view.menu_focus.is_focused(window));
    });
    press(cx, "escape", false);
    release(cx, "escape");
    cx.update(|window, cx| {
        let view = view.read(cx);
        assert!(view.menu_page == Page::Actions && view.menu_focus.is_focused(window));
    });
    press(cx, "escape", false);
    release(cx, "escape");
    cx.update(|window, cx| {
        let view = view.read(cx);
        assert!(
            view.toolbar_focus
                .handle(fullscreen::ToolbarButton::Actions)
                .is_focused(window)
        );
        assert!(!view.captures_keyboard());
    });
    press(cx, "escape", false);
    release(cx, "escape");
    cx.update(|_, cx| assert!(view.read(cx).remote_input_enabled()));
}

#[gpui::test]
fn fullscreen_menu_remembers_bar_options_and_can_leave_input_local(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    cx.update(|window, cx| {
        window.toggle_fullscreen();
        view.update(cx, |_, cx| cx.notify());
    });
    let pin = cx.debug_bounds("rdp-toolbar-pin").unwrap().center();
    cx.simulate_click(pin, Modifiers::default());
    cx.update(|_, cx| {
        let view = view.read(cx);
        assert!(view.view_state().toolbar_pinned);
        assert!(view.view_state().toolbar_metrics);
        assert!(view.metrics_task.is_some());
    });
    open_menu(&view, cx, Page::Actions);
    let tap = |cx: &mut VisualTestContext, key: &'static str| {
        press(cx, key, false);
        release(cx, key);
    };
    for key in ["end", "up", "up", "enter"] {
        tap(cx, key);
    }
    cx.update(|_, cx| {
        let view = view.read(cx);
        assert!(view.menu_page == Page::ConnectionInfo);
        assert!(view.metrics_task.is_some());
    });
    tap(cx, "down");
    tap(cx, "space");
    cx.update(|_, cx| assert!(!view.read(cx).view_state().toolbar_metrics));
    for key in ["escape", "escape"] {
        tap(cx, key);
    }
    cx.update(|_, cx| {
        let view = view.read(cx);
        assert!(!view.view_state().toolbar_metrics);
        assert!(view.metrics_task.is_none());
    });
    take_control(&view, cx);
    open_menu(&view, cx, Page::Actions);
    run(&view, cx, Action::Release);
    cx.update(|_, cx| assert!(!view.read(cx).captures_keyboard()));
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn switching_desktops_keeps_held_menu_keys_local_until_release(app: &mut gpui::TestAppContext) {
    use rustterm::config::{Profile, RdpConfig};

    let (_dir, owner, ref mut cx) =
        crate::app::workspace::test_support::workspace(app, Default::default());
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let open = |name: &str, cx: &mut VisualTestContext| {
        let profile = Profile::rdp(
            name,
            RdpConfig {
                host: "127.0.0.1".into(),
                port: listener.local_addr().unwrap().port(),
                username: name.into(),
                ..Default::default()
            },
        );
        owner.update_in(cx, |ws, window, cx| {
            ws.open_test_desktop(&profile, None, window, cx)
        })
    };
    cx.update(|window, _| window.activate_window());
    let target = open("first", cx);
    cx.run_until_parked();
    let publish = target.update(cx, |view, _| view.simulate_desktop());
    publish(1, 32);
    open("second", cx);
    owner.update_in(cx, |_, window, cx| {
        window.toggle_fullscreen();
        cx.notify();
    });
    cx.run_until_parked();
    let title = cx.debug_bounds("rdp-session-title").unwrap().center();
    cx.simulate_click(title, Modifiers::none());
    assert!(cx.debug_bounds("rdp-session-list").is_some());
    press(cx, "up", false);
    press(cx, "enter", false);
    release(cx, "enter");
    cx.run_until_parked();

    take_control(&target, cx);
    cx.update(|window, cx| assert!(target.read(cx).focus.is_focused(window)));
    press(cx, "up", true);
    press(cx, "up", false);
    assert!(
        target.read_with(cx, |view, _| view.pressed_keys.is_empty()),
        "the held switcher arrow repeated on the destination desktop"
    );
    release(cx, "up");
    press(cx, "up", false);
    assert!(target.read_with(cx, |view, _| view.pressed_keys.contains(&0xe048)));
    release(cx, "up");
    assert!(target.read_with(cx, |view, _| view.pressed_keys.is_empty()));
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
            run(&view, cx, Action::Scale(Zoom::Fit));
        } else {
            press(cx, "escape", false);
            release(cx, "escape");
        }
        press(cx, "enter", true);
        press(cx, "enter", false);
        cx.update(|_, cx| {
            assert!(
                view.read(cx).pressed_keys.is_empty(),
                "a repeated local Enter reached the remote desktop"
            );
        });
        release(cx, "enter");
        press(cx, "enter", false);
        assert!(view.read_with(cx, |v, _| v.pressed_keys.contains(&0x1c)));
        release(cx, "enter");
    }
    take_control(&view, cx);
    open_menu(&view, cx, Page::Display);
    press(cx, "down", false);
    press(cx, "enter", false);
    release(cx, "enter");
    press(cx, "down", true);
    press(cx, "down", false);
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
fn releasing_a_menu_key_with_shift_does_not_swallow_the_next_digit(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    take_control(&view, cx);
    open_menu(&view, cx, Page::Actions);
    press(cx, "1->1", false);
    // XKB reports the current symbol if Shift goes down before the digit comes up.
    release(cx, "!");
    press(cx, "escape", false);
    release(cx, "escape");
    assert!(view.read_with(cx, |v, _| v.remote_input_enabled()));
    press(cx, "1->1", false);
    assert!(view.read_with(cx, |v, _| v.pressed_keys.contains(&0x02)));
    release(cx, "1");
}

#[gpui::test]
fn a_menu_key_released_in_another_window_does_not_swallow_the_next_press(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx, _session) = connected_desktop(app);
    open_menu(&view, cx, Page::Display);
    press(cx, "enter", false);
    cx.deactivate_window();
    cx.run_until_parked();
    // The other window receives Enter's release.
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    open_menu(&view, cx, Page::Display);
    press(cx, "enter", false);
    release(cx, "enter");
    assert!(view.read_with(cx, |v, _| v.menu.is_none()));
}

#[gpui::test]
fn closing_a_local_menu_respects_released_or_lost_control(app: &mut gpui::TestAppContext) {
    let (view, cx, _session) = connected_desktop(app);
    view.update(&mut cx.cx, |view, cx| view.release_control(cx));
    open_menu(&view, cx, Page::Display);
    run(&view, cx, Action::Scale(Zoom::Actual));
    cx.update(|_, cx| assert!(!view.read(cx).captures_keyboard()));

    take_control(&view, cx);
    open_menu(&view, cx, Page::Display);
    view.update(&mut cx.cx, |view, cx| view.release_control(cx));
    run(&view, cx, Action::Scale(Zoom::Fit));
    cx.update(|_, cx| assert!(!view.read(cx).captures_keyboard()));

    take_control(&view, cx);
    open_menu(&view, cx, Page::Actions);
    view.update(&mut cx.cx, |view, cx| view.set_visible(false, cx));
    view.update(&mut cx.cx, |view, cx| view.set_visible(true, cx));
    open_menu(&view, cx, Page::Display);
    run(&view, cx, Action::Scale(Zoom::Fit));
    cx.update(|_, cx| assert!(!view.read(cx).captures_keyboard()));

    take_control(&view, cx);
    open_menu(&view, cx, Page::Actions);
    cx.deactivate_window();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    open_menu(&view, cx, Page::Display);
    run(&view, cx, Action::Scale(Zoom::Fit));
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
