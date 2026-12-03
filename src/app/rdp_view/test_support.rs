use super::*;
use std::net::{Ipv4Addr, TcpListener};

pub(super) struct TestConnection {
    handle: rustterm::rdp::RdpHandle,
    _server: TcpListener,
    _directory: tempfile::TempDir,
}

impl Drop for TestConnection {
    fn drop(&mut self) {
        self.handle.close();
    }
}

pub(super) fn connected_desktop(
    app: &mut gpui::TestAppContext,
) -> (
    gpui::Entity<RdpView>,
    &mut gpui::VisualTestContext,
    TestConnection,
) {
    // Keep the worker in its handshake so the real input mailbox stays open.
    let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let config = RdpConfig {
        host: Ipv4Addr::LOCALHOST.to_string(),
        port: server.local_addr().unwrap().port(),
        username: "test".into(),
        ..Default::default()
    };
    let handle =
        RdpClient::connect_with_cache_directory(config.clone(), Secret::new(String::new()), None)
            .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let paths = rustterm::config::AppPaths::discover(Some(directory.path().into())).unwrap();
    let (published, frames) = watch::channel(None);
    published.send_replace(Some(Arc::new(RdpFrame {
        sequence: 1,
        published_at: std::time::Instant::now(),
        width: 128,
        height: 96,
        bits_per_pixel: 32,
        tiles: vec![Arc::new(rustterm::rdp::RdpTile {
            x: 0,
            y: 0,
            width: 128,
            height: 96,
            pixels: vec![255; 128 * 96 * 4],
        })],
        remote_windows: vec![],
        acknowledgement: None,
        hide_local_pointer: false,
    })));
    let (view, cx) = app.add_window_view(|window, cx| {
        let launch = RdpLaunch {
            config,
            secret: Secret::new(String::new()),
            ssh: None,
            view: None,
        };
        let mut view = RdpView::new(
            0,
            "Test desktop".into(),
            launch,
            true,
            WindowState::new(window, &paths),
            window,
            cx,
        );
        view.state = State::Connected;
        view.sender = Some(handle.sender());
        view.frames = Some(frames);
        view.visible = true;
        view.focus.focus(window);
        view
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    (
        view,
        cx,
        TestConnection {
            handle,
            _server: server,
            _directory: directory,
        },
    )
}
