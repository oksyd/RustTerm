use super::Workspace;
use crate::app::Startup;
use gpui::{Entity, TestAppContext, VisualTestContext};
use rustterm::config::{AppConfig, AppPaths, ConfigLock, LocalConfig, Profile};

pub(super) fn workspace(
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
