use super::*;
use rustterm::config::{AppPaths, LocalConfig};

#[gpui::test]
fn detached_tools_move_the_tab_only_when_confirmed(app: &mut gpui::TestAppContext) {
    use crate::app::pane::PaneEvent;
    let (_directory, owner, cx) = workspace(app, 1);
    let (id, terminal, host) = owner.update_in(cx, |ws, window, cx| {
        let tab = ws.tabs[0].id;
        let id = ws.tabs[0].focused;
        let Pane::Terminal(terminal) = &ws.panes[&id] else {
            panic!("expected a local terminal");
        };
        let terminal = terminal.clone();
        ws.move_dragged_tab(tab, None, None, window, cx);
        (id, terminal, ws.pane_window(id).unwrap())
    });
    cx.update(|_, cx| {
        terminal.update(cx, |_, cx| {
            cx.emit(PaneEvent::RevealRemotePath {
                index: id,
                run: Uuid::new_v4(),
                path: "/".into(),
            })
        });
    });
    cx.run_until_parked();
    assert!(!cx.cx.has_pending_prompt());
    assert!(cx.read(|cx| owner.read(cx).pane_window(id) == Some(host)));
    for answer in [i18n_key::COMMON_CANCEL, i18n_key::WORKSPACE_TOOL_MOVE_OPEN] {
        cx.update(|_, cx| {
            terminal.update(cx, |_, cx| cx.emit(PaneEvent::Tool(SessionTool::Commands)))
        });
        cx.run_until_parked();
        assert!(cx.read(|cx| owner.read(cx).pane_window(id) == Some(host)));
        assert!(cx.cx.has_pending_prompt());
        cx.cx.simulate_prompt_answer(tr(answer));
        cx.run_until_parked();
    }
    cx.read(|cx| {
        let ws = owner.read(cx);
        assert!(ws.pane_window(id) == Some(ws.main_window));
        assert_eq!(ws.dock_tool, Some(SessionTool::Commands));
    });
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn rendering_a_detached_terminal_releases_its_previous_monitor_layout(
    app: &mut gpui::TestAppContext,
) {
    use rustterm::rdp::monitors::{Display, PhysicalLayout};
    let (_dir, owner, cx) = workspace(app, 1);
    let (handle, visibility) = owner.update_in(cx, |ws, window, cx| {
        ws.move_dragged_tab(ws.tabs[0].id, None, None, window, cx);
        let host = ws.detached.values().next().unwrap();
        (host.handle, host.state.visibility.clone())
    });
    let layout = PhysicalLayout::resolve(
        &[Display {
            id: "test-secondary".into(),
            name: "Secondary".into(),
            bounds: [1920, 0, 3840, 1080],
            primary: false,
            scale: 100,
            orientation: 0,
        }],
        &[],
    )
    .unwrap();
    visibility.set_fullscreen_layout(Some(&std::sync::Arc::new(layout)));
    assert!(visibility.has_fullscreen_layout());
    handle.update(cx, |_, window, _| window.refresh()).unwrap();
    cx.run_until_parked();
    assert!(
        !visibility.has_fullscreen_layout(),
        "detached terminal retained the RDP monitor bounds"
    );
}

fn workspace(
    app: &mut gpui::TestAppContext,
    panes: usize,
) -> (
    tempfile::TempDir,
    Entity<Workspace>,
    &mut gpui::VisualTestContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let paths = AppPaths::discover(Some(directory.path().join("config"))).unwrap();
    let lock = ConfigLock::acquire(&paths.config).unwrap();
    let (workspace, cx) = app.add_window_view(|window, cx| {
        Workspace::new(
            AppConfig::default(),
            paths,
            lock,
            Startup {
                profile: Profile::local("Local", LocalConfig::default()),
                panes,
                restore: false,
                rdp_file: None,
                exit_update: Default::default(),
            },
            window,
            cx,
        )
    });
    (directory, workspace, cx)
}

#[gpui::test]
fn moving_a_split_tab_between_windows_preserves_its_live_panes(app: &mut gpui::TestAppContext) {
    let (_directory, workspace, cx) = workspace(app, 4);
    workspace.update_in(cx, |ws, window, cx| {
        let initial = &ws.tabs[0];
        let tab = initial.id;
        let leaves = initial.layout.leaves();
        assert_eq!(leaves.len(), 4);
        let sessions: Vec<_> = leaves
            .iter()
            .map(|id| match &ws.panes[id] {
                Pane::Terminal(view) => view.clone(),
                _ => panic!("expected a terminal"),
            })
            .collect();
        let main = window.window_handle().window_id();
        ws.move_dragged_tab(tab, None, None, window, cx);
        assert!(ws.tabs.is_empty());
        let secondary = ws.tab_host_for_pane(leaves[0]).unwrap();
        assert_ne!(secondary, main);
        assert_eq!(ws.detached[&secondary].tabs[0].layout.leaves(), leaves);
        ws.move_dragged_tab(tab, Some(main), None, window, cx);
        assert!(ws.detached.is_empty());
        assert_eq!(ws.tabs[0].layout.leaves(), leaves);
        for (id, previous) in leaves.iter().zip(&sessions) {
            assert!(matches!(&ws.panes[id], Pane::Terminal(current) if current == previous));
        }
    });
}

#[gpui::test]
fn detached_windows_can_merge_before_an_existing_tab_and_focus_independently(
    app: &mut gpui::TestAppContext,
) {
    let (_directory, workspace, cx) = workspace(app, 1);
    workspace.update_in(cx, |ws, window, cx| {
        let main = window.window_handle().window_id();
        let a = ws.tabs[0].id;
        for name in ["B", "C"] {
            ws.open_profile(
                Profile::local(name, LocalConfig::default()),
                None,
                window,
                cx,
            );
        }
        let b = ws.tabs[1].id;
        let c = ws.tabs[2].id;
        ws.move_dragged_tab(a, None, None, window, cx);
        ws.move_dragged_tab(b, None, None, window, cx);
        let left = ws.host_of_tab(a).unwrap().window_id();
        let right = ws.host_of_tab(b).unwrap().window_id();
        assert_eq!(ws.detached.len(), 2);
        ws.move_dragged_tab(a, Some(right), Some(b), window, cx);
        assert!(!ws.detached.contains_key(&left));
        let host = &ws.detached[&right];
        assert_eq!(
            host.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>(),
            [a, b]
        );
        assert!(ws.tab_is_active(a));
        assert!(ws.tab_is_active(c));
        ws.move_dragged_tab(b, Some(main), Some(c), window, cx);
        assert_eq!(ws.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>(), [b, c]);
        assert!(ws.tab_is_active(a));
        assert!(ws.tab_is_active(b));
    });
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn overflow_selects_only_tabs_in_its_own_window(app: &mut gpui::TestAppContext) {
    let (_dir, owner, main) = super::super::test_support::workspace(app, Default::default());
    let (other, first_pane, main_pane) = owner.update_in(main, |ws, window, cx| {
        let main_pane = ws.focused;
        let mut detached = None;
        let mut first = None;
        for i in 0..5 {
            ws.open_profile(
                Profile::local(
                    format!("server {i}"),
                    LocalConfig {
                        shell: "/bin/true".into(),
                        ..Default::default()
                    },
                ),
                None,
                window,
                cx,
            );
            let tab = ws.tabs[ws.active].id;
            first.get_or_insert(ws.focused);
            ws.move_dragged_tab(tab, detached, None, window, cx);
            detached = Some(ws.host_of_tab(tab).unwrap().window_id());
        }
        (
            ws.detached[&detached.unwrap()].handle.into(),
            first.unwrap(),
            main_pane,
        )
    });
    let mut other = gpui::VisualTestContext::from_window(other, main);
    other.update(|window, _| window.activate_window());
    other.simulate_resize(size(px(500.), px(460.)));
    other.run_until_parked();
    let active = other.debug_bounds("active-workspace-tab").unwrap();
    let more = other
        .debug_bounds("all-workspace-tabs")
        .expect("list hidden sessions");
    assert!(active.right() <= more.left() && more.right() <= px(500.));
    other.simulate_click(more.center(), Default::default());
    other.run_until_parked();
    let menu = other.debug_bounds("workspace-popup").unwrap();
    assert!((menu.right() - more.right()).abs() <= px(1.));
    assert!(main.debug_bounds("workspace-popup").is_none());
    other.simulate_keystrokes("home enter");
    other.run_until_parked();
    other.update(|window, cx| {
        let ws = owner.read(cx);
        assert_eq!(ws.focused, main_pane);
        assert_eq!(
            ws.detached_active_pane(window.window_handle().window_id()),
            Some(first_pane)
        );
        assert!(ws.menu.is_none());
        assert!(ws.panes[&first_pane].focus_handle(cx).is_focused(window));
    });
}
