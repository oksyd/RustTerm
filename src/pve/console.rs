//! Embedded QEMU console reached through the authenticated PVE WebSocket.
mod frame;
mod websocket;

use super::{PveClient, Vm};
pub use frame::{Frame, Tile};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::DuplexStream,
    sync::{mpsc, watch},
    time::{Instant, sleep_until, timeout},
};
use tokio_util::sync::CancellationToken;
use vnc::{PixelFormat, VncClient, VncConnector, VncEncoding, VncEvent, X11Event};

#[derive(Clone)]
pub enum Display {
    Connecting,
    Frame(Arc<Frame>),
    Closed,
    Failed(String),
}

pub enum Input {
    Key(u32, bool),
    Pointer(u16, u16, u8),
    Visible(bool),
}

pub struct Console {
    input: mpsc::Sender<Input>,
    stop: CancellationToken,
}

impl Console {
    pub fn open(client: Arc<PveClient>, vm: Vm) -> (Self, watch::Receiver<Display>) {
        let (input, commands) = mpsc::channel(256);
        let (display, frames) = watch::channel(Display::Connecting);
        let stop = CancellationToken::new();
        match super::runtime() {
            Ok(runtime) => {
                let cancel = stop.clone();
                runtime.spawn(async move {
                    let result = run(&client, &vm, commands, &display, &cancel).await;
                    display.send_replace(match result {
                        Ok(()) => Display::Closed,
                        Err(message) => Display::Failed(message),
                    });
                });
            }
            Err(error) => {
                display.send_replace(Display::Failed(error.to_string()));
            }
        }
        (Self { input, stop }, frames)
    }

    pub fn motion(&self, x: u16, y: u16, buttons: u8) {
        // Reserve queue capacity for button/key transitions during pointer bursts.
        if self.input.capacity() > 16 {
            let _ = self.input.try_send(Input::Pointer(x, y, buttons));
        }
    }

    pub fn send(&self, input: Input) -> bool {
        if self.input.try_send(input).is_err() {
            // Closing the RFB connection releases guest input, even when the
            // peer stopped reading and a key-up cannot be queued.
            self.close();
            return false;
        }
        true
    }

    pub fn close(&self) {
        self.stop.cancel();
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        self.close();
    }
}

fn message(id: &str) -> String {
    crate::i18n::tr(id).to_owned()
}

async fn run(
    client: &PveClient,
    vm: &Vm,
    commands: mpsc::Receiver<Input>,
    display: &watch::Sender<Display>,
    stop: &CancellationToken,
) -> Result<(), String> {
    let opening = async {
        let transport = client
            .open_console_transport(vm)
            .await
            .map_err(|error| error.to_string())?;
        let socket = timeout(
            Duration::from_secs(15),
            websocket::upgrade(transport.stream, &transport.url, transport.headers),
        )
        .await
        .map_err(|_| message("pve-console-timeout"))?
        .map_err(|_| message("pve-console-handshake-failed"))?;
        Ok::<_, String>((socket, transport.password))
    };
    let (socket, password) = tokio::select! {
        _ = stop.cancelled() => return Ok(()),
        result = opening => result?,
    };
    let (stream, relay) = tokio::io::duplex(128 * 1024);
    let relay = websocket::bridge(socket, relay);
    tokio::pin!(relay);
    let result = tokio::select! {
        _ = stop.cancelled() => Ok(()),
        result = &mut relay => return result.map_err(|_| message("pve-console-stream-failed")),
        result = rfb(stream, password, commands, display) => result,
    };
    // Dropping the RFB client closes the duplex stream. Let the relay send its
    // WebSocket Close before tearing down TLS, even when the tab is closed.
    let _ = timeout(Duration::from_secs(1), relay).await;
    result
}

async fn rfb(
    stream: DuplexStream,
    password: crate::config::Secret,
    commands: mpsc::Receiver<Input>,
    display: &watch::Sender<Display>,
) -> Result<(), String> {
    let connector = VncConnector::new(stream)
        .set_auth_method(async move { Ok(password.expose().to_owned()) })
        .add_encoding(VncEncoding::Zrle)
        .add_encoding(VncEncoding::Raw)
        .add_encoding(VncEncoding::DesktopSizePseudo)
        .allow_shared(true)
        .set_pixel_format(PixelFormat::bgra())
        .build()
        .map_err(|_| message("pve-console-handshake-failed"))?;
    let client = timeout(Duration::from_secs(20), connector.try_start())
        .await
        .map_err(|_| message("pve-console-timeout"))?
        .and_then(|connection| connection.finish())
        .map_err(|_| message("pve-console-rfb-failed"))?;
    let result = drive(&client, commands, display).await;
    let _ = client.close().await;
    result
}

async fn drive(
    client: &VncClient,
    mut commands: mpsc::Receiver<Input>,
    display: &watch::Sender<Display>,
) -> Result<(), String> {
    let mut frame: Option<Arc<Frame>> = None;
    let mut visible = true;
    let mut dirty = false;
    let mut deadline = Instant::now();
    loop {
        tokio::select! {
            event = client.recv_event() => {
                match event.map_err(|_| message("pve-console-stream-failed"))? {
                    VncEvent::SetResolution(screen) => {
                        frame = Some(Arc::new(Frame::new(screen.width, screen.height).map_err(message)?));
                    }
                    VncEvent::RawImage(rect, pixels) => {
                        let current = frame.as_mut().ok_or_else(|| message("pve-console-invalid-display"))?;
                        Arc::make_mut(current).update(rect.x, rect.y, rect.width, rect.height, &pixels).map_err(message)?;
                    }
                    VncEvent::Error(_) => return Err(message("pve-console-stream-failed")),
                    _ => continue,
                }
                if !dirty { deadline = Instant::now() + Duration::from_millis(16); }
                dirty = true;
            }
            _ = sleep_until(deadline), if dirty && visible => {
                if let Some(frame) = &frame {
                    display.send_replace(Display::Frame(frame.clone()));
                }
                dirty = false;
                client.input(X11Event::Refresh).await.map_err(|_| message("pve-console-stream-failed"))?;
            }
            command = commands.recv() => {
                let event = match command {
                    None => return Ok(()),
                    Some(Input::Key(keysym, pressed)) => X11Event::KeyEvent((keysym, pressed).into()),
                    Some(Input::Pointer(x,y,buttons)) => X11Event::PointerEvent((x, y, buttons).into()),
                    Some(Input::Visible(active)) => {
                        visible = active;
                        if !visible { continue; }
                        X11Event::FullRefresh
                    }
                };
                client.input(event).await.map_err(|_| message("pve-console-stream-failed"))?;
            }
        }
    }
}

#[cfg(test)]
mod tests;
