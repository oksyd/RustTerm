use super::*;

#[cfg(target_os = "linux")]
mod panel {
    use super::*;
    use crate::app::{resource_view::ResourceView, ui};
    use gpui::{AppContext, Entity, MouseButton, VisualTestContext, px, size};
    use rustterm::session::{MemoryUsage, NetworkUsage};

    fn snapshot(interfaces: &[&str]) -> ResourceSnapshot {
        ResourceSnapshot {
            sampled_at: Instant::now(),
            cpu_percent: Some(20.),
            cpu_count: 4,
            load_average: [0.; 3],
            uptime: Duration::from_secs(90),
            memory: MemoryUsage {
                total_bytes: 4096,
                available_bytes: 1024,
                used_bytes: 3072,
                swap_total_bytes: 0,
                swap_available_bytes: 0,
                swap_used_bytes: 0,
            },
            networks: interfaces
                .iter()
                .map(|name| NetworkUsage {
                    name: (*name).into(),
                    rx_bytes_per_sec: Some(if *name == "eth0" { 120. } else { 30. }),
                    tx_bytes_per_sec: Some(10.),
                })
                .collect(),
            disks: vec![],
            disks_sampled_at: None,
        }
    }

    fn with_panel(
        app: &mut gpui::TestAppContext,
        check: impl FnOnce(Entity<ResourceMonitor>, &mut VisualTestContext),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let paths = rustterm::config::AppPaths::discover(Some(dir.path().into())).unwrap();
        let (_server, _, [session]) = crate::app::test_ssh::with_output(dir.path(), "Ready");
        let mut model = None;
        let (view, mut cx) = crate::app::test_window(app, |window, cx| {
            window.activate_window();
            let monitor = cx.new(|cx| {
                let mut monitor = ResourceMonitor::new(
                    session.resources().unwrap(),
                    WindowState::new(window, &paths),
                    cx,
                );
                // Deliver each sample at the exact point in the gesture being tested.
                monitor.task = None;
                monitor.accept(snapshot(&["eth0", "eth1", "eth2"]), cx);
                monitor
            });
            let interest = monitor.read(cx).subscribe();
            interest.set(true, true);
            model = Some((monitor.clone(), interest));
            ResourceView::new(monitor, cx)
        });
        let (monitor, _interest) = model.unwrap();
        view.update_in(&mut cx, |view, window, cx| {
            view.focus_handle().focus(window, cx)
        });
        cx.run_until_parked();
        check(monitor, &mut cx);
    }

    #[gpui::test]
    fn interface_refresh_cannot_retarget_a_click(app: &mut gpui::TestAppContext) {
        with_panel(app, |monitor, cx| {
            cx.simulate_resize(size(px(420.), px(800.)));
            cx.run_until_parked();
            let target = cx.debug_bounds("resource-interface-eth1").unwrap().center();
            cx.simulate_mouse_down(target, MouseButton::Left, Default::default());
            monitor.update(cx, |m, cx| m.accept(snapshot(&["eth0", "eth2"]), cx));
            cx.run_until_parked();
            assert!(
                cx.debug_bounds("resource-interface-eth2")
                    .unwrap()
                    .contains(&target)
            );
            cx.simulate_mouse_up(target, MouseButton::Left, Default::default());
            let selected = |cx: &mut VisualTestContext| {
                monitor.read_with(cx, |m, _| m.summary().unwrap().network.clone())
            };
            assert_eq!(selected(cx).as_deref(), Some("eth0"));
            cx.simulate_click(target, Default::default());
            assert_eq!(selected(cx).as_deref(), Some("eth2"));
        });
    }

    #[gpui::test]
    fn metrics_can_be_read_by_keyboard_without_changing_the_network(
        app: &mut gpui::TestAppContext,
    ) {
        with_panel(app, |monitor, cx| {
            cx.simulate_resize(size(px(330.), px(210.)));
            cx.run_until_parked();
            let top = |cx: &mut VisualTestContext| {
                cx.debug_bounds("resource-interface-eth0").unwrap().top()
            };
            let start = top(cx);
            cx.simulate_keystrokes("ctrl-pagedown");
            assert_eq!(top(cx), start);
            cx.simulate_keystrokes("pagedown");
            let page = top(cx);
            assert!(page < start, "Page Down did not scroll the panel");
            cx.simulate_keystrokes("end");
            assert!(top(cx) < page);
            cx.simulate_keystrokes("home");
            assert_eq!(top(cx), start);
            cx.simulate_keystrokes("pagedown pageup");
            assert_eq!(top(cx), start);
            monitor.read_with(cx, |m, _| {
                assert_eq!(m.summary().unwrap().network.as_deref(), Some("eth0"))
            });
        });
    }

    #[gpui::test]
    fn tab_reveals_the_focused_network_in_a_short_panel(app: &mut gpui::TestAppContext) {
        with_panel(app, |monitor, cx| {
            cx.simulate_resize(size(px(330.), px(210.)));
            cx.run_until_parked();
            let visible = |cx: &mut VisualTestContext| {
                ui::fully_visible(
                    cx.debug_bounds("resource-interface-eth0").unwrap(),
                    cx.debug_bounds("resource-metrics").unwrap(),
                )
            };
            assert!(!visible(cx));
            cx.update(|window, cx| window.focus_next(cx));
            cx.run_until_parked();
            assert!(
                visible(cx),
                "Tab left the focused interface below the viewport"
            );
            cx.simulate_keystrokes("home");
            monitor.update(cx, |m, cx| m.accept(snapshot(&["eth0", "eth1"]), cx));
            cx.run_until_parked();
            assert!(!visible(cx), "a new sample undid manual scrolling");
            cx.update(|window, cx| window.focus_next(cx));
            cx.run_until_parked();
            assert!(ui::fully_visible(
                cx.debug_bounds("resource-interface-eth1").unwrap(),
                cx.debug_bounds("resource-metrics").unwrap(),
            ));
        });
    }
}

#[test]
fn restoring_a_hidden_window_wakes_its_resource_sampler_without_a_timer() {
    use futures_util::FutureExt;
    let interests = Interests::default();
    let (visible, mut updates) = tokio::sync::watch::channel(false);
    assert!(interests.changed(&mut updates).now_or_never().is_none());
    visible.send_replace(true);
    assert!(interests.changed(&mut updates).now_or_never().is_some());
    assert!(interests.changed(&mut updates).now_or_never().is_none());
    visible.send_replace(false);
    assert!(interests.changed(&mut updates).now_or_never().is_some());
}

#[test]
fn shared_interests_pause_only_after_the_last_consumer_stops() {
    let interests = Interests::default();
    let status = interests.subscribe();
    let panel = interests.subscribe();
    assert_eq!(interests.demand(), 0);
    status.set(true, false);
    assert_eq!(interests.demand(), 1);
    panel.set(true, true);
    assert_eq!(interests.demand(), 2);
    status.set(false, false);
    assert_eq!(interests.demand(), 2);
    drop(panel);
    assert_eq!(interests.demand(), 0);
    status.set(true, false);
    assert_eq!(interests.demand(), 1);
    drop(status);
    assert_eq!(interests.demand(), 0);
}
#[test]
fn freshness_never_labels_missing_or_expired_samples_live() {
    let now = Instant::now();
    assert_eq!(
        freshness(ResourceState::Live, None, now),
        ResourceState::Stale
    );
    assert_eq!(
        freshness(ResourceState::Live, Some(now), now + STALE_AFTER),
        ResourceState::Stale
    );
    assert_eq!(
        freshness(
            ResourceState::Live,
            Some(now),
            now + STALE_AFTER - Duration::from_nanos(1)
        ),
        ResourceState::Live
    );
    for state in [
        ResourceState::Paused,
        ResourceState::Failed,
        ResourceState::Disconnected,
        ResourceState::Loading,
    ] {
        assert_eq!(freshness(state, Some(now), now + STALE_AFTER), state);
    }
}
#[test]
fn unknown_memory_limit_does_not_display_a_false_percentage() {
    let mut summary = ResourceSummary {
        memory_used: Some(1),
        ..Default::default()
    };
    assert_eq!(summary.memory_percent(), None);
    summary.memory_total = Some(0);
    assert_eq!(summary.memory_percent(), None);
    summary.memory_total = Some(4);
    assert_eq!(summary.memory_percent(), Some(25.));
}
