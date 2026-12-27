use super::Workspace;
use crate::app::Startup;
use gpui::{Entity, TestAppContext, VisualTestContext};
use rustterm::config::{AppConfig, AppPaths, ConfigLock, LocalConfig, Profile};

impl Workspace {
    // Every window renders the same workspace. Its most recent render can
    // belong to a different host from the one issuing the action.
    pub(super) fn in_test_window<R>(
        owner: &Entity<Self>,
        cx: &mut VisualTestContext,
        f: impl FnOnce(&mut Self, &mut gpui::Window, &mut gpui::Context<Self>) -> R,
    ) -> R {
        cx.update(|window, cx| owner.update(cx, |ws, cx| f(ws, window, cx)))
    }
}

#[cfg(target_os = "linux")]
pub(in crate::app) fn open_files(
    owner: &Entity<Workspace>,
    dir: &std::path::Path,
    cx: &mut VisualTestContext,
) -> (
    tokio::runtime::Runtime,
    Entity<crate::app::file_transfer::FileTransferView>,
) {
    let (server, config, [session]) = crate::app::test_ssh::with_output(dir, "Ready");
    cx.simulate_resize(gpui::size(gpui::px(1480.), gpui::px(780.)));
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        let slot = ws.reserve_pane(None, None);
        ws.add_session(Profile::ssh("Files", config), Ok(session), slot, window, cx);
    });
    let files = owner.update_in(cx, |ws, window, cx| {
        ws.open_session_tool(super::SessionTool::Files, window, cx);
        ws.active_files(window).unwrap().clone()
    });
    cx.run_until_parked();
    (server, files)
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
) -> (tempfile::TempDir, Entity<Workspace>, VisualTestContext) {
    let directory = tempfile::tempdir().unwrap();
    let paths = AppPaths::discover(Some(directory.path().join("config"))).unwrap();
    let lock = ConfigLock::acquire(&paths.config).unwrap();
    app.background_executor.allow_parking();
    let (workspace, cx) = crate::app::test_window(app, |window, cx| {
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

/// Identical destinations and bastions reached through two distinct VPNs.
pub(in crate::app) fn routed_desktops() -> AppConfig {
    use rustterm::config::{RdpConfig, SshConfig, Uuid, VpnGateway, VpnProfile, WireGuardGateway};
    let mut config = AppConfig::default();
    config.profiles.clear();
    for site in ["West", "East"] {
        let vpn = VpnProfile {
            id: Uuid::new_v4(),
            name: format!("{site} VPN"),
            gateway: VpnGateway::WireGuard(WireGuardGateway {
                endpoint: "relay.example.test:51820".into(),
                credential: None,
            }),
        };
        let mut hop = Profile::ssh(
            "Bastion",
            SshConfig {
                host: "jump.example.test".into(),
                username: "jump-user".into(),
                ..Default::default()
            },
        );
        hop.vpn_profile = Some(vpn.id);
        let desktop = Profile::rdp(
            "Desktop",
            RdpConfig {
                host: "desktop.example.test".into(),
                username: "user".into(),
                ssh_profile: Some(hop.id),
                ..Default::default()
            },
        );
        config.vpn_gateways.push(vpn);
        config.profiles.extend([hop, desktop]);
    }
    config.resolve_vpn_profiles().unwrap();
    config
}
