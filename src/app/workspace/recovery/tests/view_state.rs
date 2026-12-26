use super::*;
use gpui::{px, size};
use rustterm::config::{SavedWindow, WorkspaceState};

fn split() -> (AppConfig, WorkspaceState) {
    let profiles = ["Left", "Middle", "Right"].map(|name| Profile::local(name, Default::default()));
    let (config, mut state) = startup_layout(&profiles, 0);
    let tabs = &mut state.snapshot.windows[0].tabs;
    tabs.truncate(1);
    tabs[0].focused = 1;
    tabs[0].layout = SavedLayout::Split {
        vertical: false,
        ratio: 0.4,
        first: Box::new(SavedLayout::Pane { index: 0 }),
        second: Box::new(SavedLayout::Split {
            vertical: false,
            ratio: 0.5,
            first: Box::new(SavedLayout::Pane { index: 1 }),
            second: Box::new(SavedLayout::Pane { index: 2 }),
        }),
    };
    (config, state)
}

fn save(ws: &Workspace, cx: &gpui::App) -> WorkspaceState {
    let snapshot = ws.workspace_for_profiles(&ws.config.profiles, cx);
    snapshot.validate().unwrap();
    WorkspaceState {
        snapshot: toml::from_str(&toml::to_string(&snapshot).unwrap()).unwrap(),
        ..Default::default()
    }
}

#[gpui::test]
fn reopen_keeps_the_zoomed_pane_and_can_show_its_neighbours_again(app: &mut gpui::TestAppContext) {
    let (config, state) = split();
    let (_dir, owner, ref mut cx) = workspace_from(app, config, Some(state));
    cx.simulate_resize(size(px(1600.), px(900.)));
    cx.run_until_parked();
    Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        ws.cancel_workspace_recovery(window, cx);
        assert_eq!(ws.primary.visible_ids().count(), 3);
        ws.toggle_zoom(window, cx);
        assert_eq!(ws.primary.visible_ids().count(), 1);
        let ids = ws.primary.selected().unwrap().layout.leaves();
        ws.remove_hosted_panes(&ids, window, cx);
        ws.reopen_closed_tab(ws.last_closed_tab().unwrap().0, window, cx);
        assert_eq!(
            ws.pane_profiles.get(&ws.primary.focused()).unwrap().name,
            "Middle"
        );
        assert_eq!(ws.primary.visible_ids().count(), 1);
        ws.toggle_zoom(window, cx);
        assert_eq!(ws.primary.visible_ids().count(), 3);
    });
}

#[gpui::test]
fn restart_preserves_manual_zoom_but_not_the_narrow_window_fallback(
    app: &mut gpui::TestAppContext,
) {
    let (config, state) = split();
    let (_dir, owner, ref mut cx) = workspace_from(app, config.clone(), Some(state));
    cx.simulate_resize(size(px(440.), px(660.)));
    cx.run_until_parked();
    let compact = owner.read_with(cx, |ws, cx| {
        assert!(ws.primary.ui.compact);
        assert_eq!(ws.primary.visible_ids().count(), 1);
        save(ws, cx)
    });
    let (_dir, owner, ref mut cx) = workspace_from(app, config.clone(), Some(compact));
    cx.simulate_resize(size(px(1600.), px(900.)));
    cx.run_until_parked();
    let zoomed = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
        assert_eq!(ws.primary.visible_ids().count(), 3);
        ws.toggle_zoom(window, cx);
        save(ws, cx)
    });
    let (_dir, owner, ref mut cx) = workspace_from(app, config.clone(), Some(zoomed.clone()));
    cx.simulate_resize(size(px(1600.), px(900.)));
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert_eq!(
            ws.pane_profiles.get(&ws.primary.focused()).unwrap().name,
            "Middle"
        );
        assert_eq!(ws.primary.visible_ids().count(), 1);
    });
    let mut changed = config;
    changed.profiles.retain(|profile| profile.name != "Middle");
    let (_dir, owner, ref mut cx) = workspace_from(app, changed, Some(zoomed));
    cx.simulate_resize(size(px(1600.), px(900.)));
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| assert_eq!(ws.primary.visible_ids().count(), 2));
}

fn detached_in_front(app: &mut gpui::TestAppContext) -> (AppConfig, WorkspaceState) {
    // Leave the sessions awaiting credentials when the recovery clock advances.
    let profiles = ["Main", "Detached", "Other"].map(|name| Profile::ssh(name, Default::default()));
    let (config, mut state) = startup_layout(&profiles, 0);
    for tab in state.snapshot.windows[0].tabs.split_off(1) {
        state.snapshot.windows.push(SavedWindow {
            tabs: vec![tab],
            ..Default::default()
        });
    }
    let (_dir, owner, ref mut cx) = workspace_with_focus(app, config.clone(), Some(state), true);
    let detached = owner.read_with(cx, |ws, _| {
        ws.detached
            .values()
            .find(|host| host.selected().unwrap().title == "Detached")
            .unwrap()
            .state
            .handle
    });
    let mut other = gpui::VisualTestContext::from_window(detached, cx);
    other.update(|window, _| window.activate_window());
    other.run_until_parked();
    let saved = owner.read_with(cx, |ws, cx| {
        assert!(cx.active_window() == Some(detached));
        save(ws, cx)
    });
    (config, saved)
}

#[gpui::test]
fn restart_returns_to_the_foreground_detached_window_once(app: &mut gpui::TestAppContext) {
    let (config, saved) = detached_in_front(app);
    let (_dir, owner, ref mut cx) = workspace_with_focus(app, config, Some(saved), true);
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        let active = ws
            .host_by_id(cx.active_window().unwrap().window_id())
            .unwrap();
        assert_eq!(active.selected().unwrap().title, "Detached");
    });
    cx.update(|window, _| window.activate_window());
    cx.background_executor
        .advance_clock(Duration::from_millis(100));
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        assert!(cx.active_window() == Some(ws.primary.state.handle));
    });
}

#[gpui::test]
fn restart_respects_other_windows_and_a_missing_foreground_session(app: &mut gpui::TestAppContext) {
    let (mut config, saved) = detached_in_front(app);
    let previous = app.read(|cx| cx.active_window()).unwrap();
    let (_dir, _, ref mut cx) = workspace_from(app, config.clone(), Some(saved.clone()));
    cx.run_until_parked();
    cx.update(|_, cx| assert!(cx.active_window() == Some(previous)));
    config.profiles.retain(|profile| profile.name != "Detached");
    let (_dir, owner, ref mut cx) = workspace_with_focus(app, config, Some(saved), true);
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        assert_eq!(ws.detached.len(), 1);
        assert!(cx.active_window() == Some(ws.primary.state.handle));
    });
}
