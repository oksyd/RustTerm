use super::Workspace;
use crate::app::Startup;
use gpui::{Entity, TestAppContext, VisualTestContext};
use rustterm::config::{AppConfig, AppPaths, ConfigLock, LocalConfig, Profile};

#[cfg(target_os = "linux")]
pub(in crate::app) fn open_files(
    owner: &Entity<Workspace>,
    dir: &std::path::Path,
    cx: &mut VisualTestContext,
) -> (tokio::runtime::Runtime, Entity<super::FileTransferView>) {
    let server = open_ssh(owner, dir, cx);
    let files = owner.update_in(cx, |ws, window, cx| {
        ws.open_session_tool(super::SessionTool::Files, window, cx);
        ws.active_files(window).unwrap().clone()
    });
    cx.run_until_parked();
    (server, files)
}

#[cfg(target_os = "linux")]
pub(in crate::app) fn open_docker(
    owner: &Entity<Workspace>,
    dir: &std::path::Path,
    cx: &mut VisualTestContext,
) -> (
    tokio::runtime::Runtime,
    Entity<crate::app::docker_view::DockerView>,
) {
    let server = open_ssh(owner, dir, cx);
    let docker = owner.update_in(cx, |ws, window, cx| {
        ws.open_session_tool(super::SessionTool::Docker, window, cx);
        ws.active_docker(window).unwrap()
    });
    cx.run_until_parked();
    (server, docker)
}

#[cfg(target_os = "linux")]
fn open_ssh(
    owner: &Entity<Workspace>,
    dir: &std::path::Path,
    cx: &mut VisualTestContext,
) -> tokio::runtime::Runtime {
    let (server, config, [session]) = crate::app::test_ssh::with_output(dir, "Ready");
    cx.simulate_resize(gpui::size(gpui::px(1480.), gpui::px(780.)));
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        let slot = ws.reserve_pane(None, None);
        ws.add_session(Profile::ssh("Files", config), Ok(session), slot, window, cx);
    });
    server
}

// GPUI dispatches keystrokes and modifier changes separately.
pub(super) fn press_ctrl_tab(cx: &mut VisualTestContext) {
    cx.simulate_modifiers_change(gpui::Modifiers {
        control: true,
        ..Default::default()
    });
    cx.simulate_keystrokes("ctrl-tab");
    cx.simulate_modifiers_change(Default::default());
    cx.run_until_parked();
}

pub(in crate::app) fn workspace(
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
                workspace: Default::default(),
                profile: Profile::local(
                    "Local",
                    LocalConfig {
                        #[cfg(unix)]
                        shell: "/bin/true".into(),
                        ..Default::default()
                    },
                ),
                panes: 1,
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
