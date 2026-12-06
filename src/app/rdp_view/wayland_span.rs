//! Each fullscreen xdg_toplevel targets one physical output. The main GPUI
//! window can present its own monitor; the others consume the same RDP frame.
mod buffer;
mod cursor;
mod input;
mod protocol;
#[cfg(test)]
mod tests;

use anyhow::{Context as _, Result, bail, ensure};
use buffer::Slot;
pub(super) use input::SpanEvent;
use rustterm::rdp::{RdpFrame, monitors::PhysicalLayout};
use std::{
    collections::BTreeMap,
    io::{self, ErrorKind},
    os::fd::{AsFd, OwnedFd},
    sync::Arc,
    time::{Duration, Instant},
};
use wayland_backend::client::WaylandError;
use wayland_client::{
    Connection, EventQueue, QueueHandle,
    protocol::{
        wl_compositor::WlCompositor, wl_output::WlOutput, wl_shm::WlShm, wl_surface::WlSurface,
    },
};
use wayland_protocols::{
    wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
    xdg::{
        shell::client::{
            xdg_surface::XdgSurface, xdg_toplevel::XdgToplevel, xdg_wm_base::XdgWmBase,
        },
        xdg_output::zv1::client::zxdg_output_manager_v1::ZxdgOutputManagerV1,
    },
};

type Rect = [i32; 4];
const SETUP_TIMEOUT: Duration = Duration::from_secs(5);

struct Output {
    handle: WlOutput,
    connector: String,
    logical: Option<[i32; 2]>,
    origin: Option<[i32; 2]>,
    pixels: [i32; 2],
    rotated: bool,
}
struct Screen {
    surface: WlSurface,
    _shell: XdgSurface,
    _window: XdgToplevel,
    viewport: WpViewport,
    output: u32,
    rect: Rect,
    logical: [i32; 2],
    pending: Option<[i32; 2]>,
    fullscreen: bool,
    configured: bool,
    entered: bool,
    submitted: Option<rustrdp::FrameToken>,
    painted: Option<rustrdp::FrameToken>,
    ready: bool,
    sequence: Option<u64>,
    last_slot: Option<usize>,
    buffers: Vec<Slot>,
}

impl Screen {
    fn present(
        &mut self,
        index: usize,
        frame: &RdpFrame,
        shm: &WlShm,
        qh: &QueueHandle<State>,
    ) -> Result<()> {
        if !self.ready || !self.configured || self.sequence == Some(frame.sequence) {
            return Ok(());
        }
        let [l, t, r, b] = self.rect;
        let damage = match self.last_slot {
            Some(previous) => self.buffers[previous].damage(self.rect, frame)?,
            None => vec![[0, 0, r - l, b - t]],
        };
        if damage.is_empty() {
            // The previous wl_surface.frame callback has already confirmed
            // these pixels. A later RDP receipt needs no compositor repaint.
            self.sequence = Some(frame.sequence);
            if let Some(receipt) = &frame.acknowledgement {
                self.painted = Some(receipt.clone());
            }
            return Ok(());
        }
        let slot_index = match self.buffers.iter().position(|b| !b.busy) {
            Some(index) => index,
            None if self.buffers.len() < 2 => {
                let slot = self.buffers.len();
                self.buffers
                    .push(Slot::new(shm, self.rect, (index, slot), qh)?);
                slot
            }
            None => return Ok(()),
        };
        let slot = &mut self.buffers[slot_index];
        slot.populate(self.rect, frame)?;
        self.surface.attach(Some(&slot.buffer), 0, 0);
        for [left, top, right, bottom] in damage {
            self.surface
                .damage_buffer(left, top, right - left, bottom - top);
        }
        self.surface.frame(qh, Callback::Repaint(index));
        self.surface.commit();
        slot.busy = true;
        self.ready = false;
        self.sequence = Some(frame.sequence);
        self.last_slot = Some(slot_index);
        self.submitted = frame.acknowledgement.clone();
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Callback {
    Registry,
    Outputs,
    Repaint(usize),
}

#[derive(Default)]
struct State {
    input: input::Input,
    cursor: cursor::Cursor,
    events: Vec<SpanEvent>,
    outputs: BTreeMap<u32, Output>,
    selected: BTreeMap<String, Rect>,
    requested: Vec<(String, Rect)>,
    screens: Vec<Screen>,
    compositor: Option<WlCompositor>,
    wm: Option<XdgWmBase>,
    shm: Option<WlShm>,
    viewporter: Option<WpViewporter>,
    descriptions: Option<ZxdgOutputManagerV1>,
    error: Option<anyhow::Error>,
}
impl State {
    fn create_screens(&mut self, qh: &QueueHandle<Self>) -> Result<()> {
        let compositor = self
            .compositor
            .as_ref()
            .context("Wayland compositor does not provide buffer damage")?;
        let shell = self
            .wm
            .as_ref()
            .context("Wayland compositor does not provide xdg-shell")?;
        ensure!(
            self.shm.is_some(),
            "Wayland compositor does not provide wl_shm"
        );
        let viewporter = self
            .viewporter
            .as_ref()
            .context("Wayland compositor does not provide wp_viewporter")?;
        for (index, (name, rect)) in self.requested.iter().enumerate() {
            let (&output_id, output) = self
                .outputs
                .iter()
                .find(|(_, o)| o.connector == *name)
                .with_context(|| format!("Wayland output {name} is no longer available"))?;
            let logical = output
                .logical
                .unwrap_or([rect[2] - rect[0], rect[3] - rect[1]]);
            let surface = compositor.create_surface(qh, ());
            let viewport = viewporter.get_viewport(&surface, qh, ());
            let xs = shell.get_xdg_surface(&surface, qh, index);
            let window = xs.get_toplevel(qh, index);
            window.set_title("RustTerm — Remote Desktop".into());
            window.set_app_id("rustterm".into());
            window.set_fullscreen(Some(&output.handle));
            surface.commit();
            self.screens.push(Screen {
                surface,
                _shell: xs,
                _window: window,
                viewport,
                output: output_id,
                rect: *rect,
                logical,
                pending: None,
                fullscreen: false,
                configured: false,
                entered: false,
                submitted: None,
                painted: None,
                ready: true,
                sequence: None,
                last_slot: None,
                buffers: Vec::new(),
            });
        }
        Ok(())
    }
    fn is_our_surface(&self, surface: &WlSurface) -> bool {
        self.screens.iter().any(|s| s.surface == *surface)
    }
    fn selected_geometry(&self) -> impl Iterator<Item = (Rect, Rect)> + '_ {
        self.outputs.values().filter_map(|output| {
            let [x, y] = output.origin?;
            let [width, height] = output.logical?;
            Some((
                [x, y, width, height],
                *self.selected.get(&output.connector)?,
            ))
        })
    }
    fn remote_position(&self, surface: &WlSurface, x: f64, y: f64) -> Option<(u16, u16)> {
        let screen = self
            .screens
            .iter()
            .find(|s| s.surface == *surface && s.configured)?;
        let [left, top] = self.outputs.get(&screen.output)?.origin.unwrap_or_default();
        let [width, height] = screen.logical;
        let pos = [f64::from(left) + x, f64::from(top) + y];
        let source = [left, top, width, height];
        map_external_grab(source, [x, y], self.selected_geometry())
            .or_else(|| map_position(pos, [(source, screen.rect)]))
    }
    fn mode_changed(&mut self, id: u32) {
        let Some(output) = self.outputs.get(&id) else {
            return;
        };
        let mut pixels = output.pixels;
        if output.rotated {
            pixels.swap(0, 1)
        }
        if pixels.iter().all(|&n| n > 0)
            && self
                .screens
                .iter()
                .any(|s| s.output == id && pixels != [s.rect[2] - s.rect[0], s.rect[3] - s.rect[1]])
        {
            self.error = Some(anyhow::anyhow!("Selected display changed resolution"))
        }
    }
}

// An implicit grab keeps reporting positions relative to the originating
// surface, including after crossing into an output with another pixel scale.
fn map_external_grab(
    [ox, oy, width, height]: Rect,
    [x, y]: [f64; 2],
    outputs: impl IntoIterator<Item = (Rect, Rect)>,
) -> Option<(u16, u16)> {
    if (0. ..f64::from(width)).contains(&x) && (0. ..f64::from(height)).contains(&y) {
        return None;
    }
    map_position([f64::from(ox) + x, f64::from(oy) + y], outputs)
}

// Logical rectangles use x/y/width/height; framebuffer rectangles use exclusive edges.
fn map_position(
    position: [f64; 2],
    outputs: impl IntoIterator<Item = (Rect, Rect)>,
) -> Option<(u16, u16)> {
    let [x, y] = position;
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    outputs
        .into_iter()
        .filter_map(|([ox, oy, width, height], [l, t, r, b])| {
            if width <= 0 || height <= 0 || r <= l || b <= t {
                return None;
            }
            let dx = x - f64::from(ox);
            let dy = y - f64::from(oy);
            let fx = f64::from(width);
            let fy = f64::from(height);
            // Input outside the selected region is clamped to its nearest real screen.
            let sx = dx.clamp(0., fx - f64::EPSILON * fx);
            let sy = dy.clamp(0., fy - f64::EPSILON * fy);
            let distance = (dx - sx).powi(2) + (dy - sy).powi(2);
            let px = l + (sx / fx * f64::from(r - l)).floor() as i32;
            let py = t + (sy / fy * f64::from(b - t)).floor() as i32;
            Some((distance, (px.min(r - 1) as u16, py.min(b - 1) as u16)))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, p)| p)
}

pub(super) struct Span {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
    size: (u16, u16),
    latest: Option<Arc<RdpFrame>>,
    started: Instant,
    write_blocked: bool,
    acknowledged: Option<rustrdp::FrameToken>,
    presented: Option<rustrdp::FrameToken>,
}
impl Span {
    pub(super) fn main_drag_position(&self, remote: Rect, local: [f64; 2]) -> Option<(u16, u16)> {
        let (logical, _) = self
            .state
            .selected_geometry()
            .find(|(_, rect)| *rect == remote)?;
        map_external_grab(logical, local, self.state.selected_geometry())
    }

    pub(super) fn open(
        layout: &PhysicalLayout,
        _window: &gpui::Window,
        skip: Option<&str>,
        clipboard: bool,
    ) -> Result<Self> {
        ensure!(
            std::env::var_os("WAYLAND_SOCKET").is_none(),
            "A dedicated Wayland display connection is unavailable"
        );
        Self::connect(Connection::connect_to_env()?, layout, skip, clipboard)
    }
    fn connect(
        connection: Connection,
        layout: &PhysicalLayout,
        skip: Option<&str>,
        clipboard: bool,
    ) -> Result<Self> {
        let [l, t, r, b] = layout.bounds();
        let mut state = State::default();
        state.input.clipboard = clipboard;
        state.selected = layout
            .display_ids()
            .iter()
            .cloned()
            .zip(layout.client_rects())
            .collect();
        state.requested = layout
            .display_ids()
            .iter()
            .zip(layout.client_rects())
            .filter(|(name, _)| Some(name.as_str()) != skip)
            .map(|(name, rect)| (name.clone(), rect))
            .collect();
        ensure!(
            !state.requested.is_empty(),
            "No additional fullscreen displays"
        );
        let queue = connection.new_event_queue();
        let handle = queue.handle();
        connection.display().get_registry(&handle, ());
        connection.display().sync(&handle, Callback::Registry);
        let mut span = Self {
            connection,
            queue,
            state,
            size: ((r - l).try_into()?, (b - t).try_into()?),
            latest: None,
            started: Instant::now(),
            write_blocked: false,
            acknowledged: None,
            presented: None,
        };
        span.flush()?;
        Ok(span)
    }
    fn flush(&mut self) -> Result<()> {
        self.write_blocked = match self.connection.flush() {
            Ok(()) => false,
            Err(WaylandError::Io(e)) if e.kind() == ErrorKind::WouldBlock => true,
            Err(e) => return Err(e.into()),
        };
        Ok(())
    }
    pub(super) fn poll_fd(&self) -> io::Result<OwnedFd> {
        self.connection.as_fd().try_clone_to_owned()
    }
    pub(super) fn wake_after(&self) -> Option<Duration> {
        let needs_setup =
            self.state.screens.is_empty() || self.state.screens.iter().any(|s| !s.configured);
        [
            needs_setup.then(|| SETUP_TIMEOUT.saturating_sub(self.started.elapsed())),
            self.write_blocked.then_some(Duration::from_millis(10)),
            self.state.input.repeat_after(),
        ]
        .into_iter()
        .flatten()
        .min()
    }
    pub(super) fn take_presented(&mut self) -> Option<rustrdp::FrameToken> {
        self.presented.take()
    }
    pub(super) fn update(&mut self, frame: Option<&Arc<RdpFrame>>) -> Result<Vec<SpanEvent>> {
        self.queue.dispatch_pending(&mut self.state)?;
        // Check readiness before calling into libwayland; an idle compositor
        // must never stall the GUI. This private connection has one reader.
        let mut fds = [rustix::event::PollFd::new(
            &self.connection,
            rustix::event::PollFlags::IN,
        )];
        if rustix::event::poll(&mut fds, Some(&rustix::event::Timespec::default()))? > 0
            && let Some(reader) = self.connection.prepare_read()
        {
            match reader.read() {
                Ok(_) => (),
                Err(WaylandError::Io(error)) if error.kind() == ErrorKind::WouldBlock => (),
                Err(error) => return Err(error.into()),
            }
        }
        self.queue.dispatch_pending(&mut self.state)?;
        if let Some(e) = self.state.error.take() {
            return Err(e);
        }
        let configured =
            !self.state.screens.is_empty() && self.state.screens.iter().all(|s| s.configured);
        if !configured && self.started.elapsed() >= SETUP_TIMEOUT {
            bail!("Wayland fullscreen configuration timed out")
        }
        if configured && !self.state.input.is_available() {
            bail!("Wayland compositor did not provide a usable input seat")
        }
        self.state.input.repeat(&mut self.state.events);
        if let Some(frame) = frame {
            ensure!(
                (frame.width, frame.height) == self.size,
                "The remote desktop does not match the selected monitor layout"
            );
            self.latest = Some(frame.clone());
        }
        if let (Some(frame), Some(shm)) = (&self.latest, &self.state.shm) {
            let handle = self.queue.handle();
            for (index, screen) in self.state.screens.iter_mut().enumerate() {
                screen.present(index, frame, shm, &handle)?
            }
        }
        // wl_surface.frame callbacks confirm a compositor repaint. Monitors can
        // refresh at different rates; legacy RDP receipts follow the slowest.
        if let Some(first) = self.state.screens.first().and_then(|s| s.painted.as_ref())
            && self.state.screens.iter().all(|s| s.entered)
            && let Some(oldest) = self.state.screens.iter().try_fold(first, |oldest, s| {
                let token = s.painted.as_ref()?;
                Some(if token.partial_cmp(oldest)?.is_lt() {
                    token
                } else {
                    oldest
                })
            })
            && self.acknowledged.as_ref().is_none_or(|previous| {
                oldest
                    .partial_cmp(previous)
                    .is_none_or(|order| order.is_gt())
            })
        {
            self.acknowledged = Some(oldest.clone());
            self.presented = Some(oldest.clone());
        }
        self.refresh_cursor_background();
        self.flush()?;
        Ok(std::mem::take(&mut self.state.events))
    }
}
