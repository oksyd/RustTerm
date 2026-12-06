use super::*;
use std::net::{Ipv4Addr, TcpListener};
use std::time::Instant;

pub(super) fn file_offer(revision: u64, offer_id: u64) -> RdpEvent {
    let size = (7 << 30) + 123;
    RdpEvent::RemoteFilesAvailable {
        revision,
        offer_id,
        files: Arc::from([rustrdp::ClipboardFile {
            name: "image.iso".into(),
            size,
            directory: false,
        }]),
        total_bytes: size,
        reader: rustterm::rdp::RdpRemoteFileReader::unavailable(),
    }
}

pub(super) struct TestConnection {
    handle: rustterm::rdp::RdpHandle,
    pub(super) frames: watch::Sender<Option<Arc<RdpFrame>>>,
    _server: TcpListener,
    _directory: tempfile::TempDir,
}

impl TestConnection {
    pub(super) fn paint_frame(
        &self,
        view: &gpui::Entity<RdpView>,
        cx: &mut gpui::VisualTestContext,
        sequence: u64,
        shade: u8,
    ) {
        self.frames.send_replace(Some(desktop_frame(
            sequence,
            shade,
            cx.background_executor.now(),
        )));
        view.update(&mut cx.cx, |_, cx| cx.notify());
        cx.run_until_parked();
    }
}

fn desktop_frame(sequence: u64, shade: u8, published_at: Instant) -> Arc<RdpFrame> {
    // Keep it textured so native-scale painting exercises the atlas and texture reuse.
    let mut pixels = [shade, 0, 0, 255].repeat(128 * 96);
    pixels[1] = 99;
    Arc::new(RdpFrame {
        sequence,
        published_at,
        width: 128,
        height: 96,
        bits_per_pixel: 32,
        tiles: vec![Arc::new(rustterm::rdp::RdpTile {
            x: 0,
            y: 0,
            width: 128,
            height: 96,
            pixels,
        })],
        remote_windows: vec![],
        acknowledgement: None,
        hide_local_pointer: false,
    })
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
    published.send_replace(Some(desktop_frame(1, 255, app.background_executor.now())));
    let (view, cx) = app.add_window_view(|window, cx| {
        let launch = RdpLaunch {
            reconnect: None,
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
            frames: published,
            _server: server,
            _directory: directory,
        },
    )
}
