//! Windows and X11 report minimize/restore events; rendering only reads an atomic.
//! Wayland deliberately stays visible here and relies on compositor frame callbacks.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::watch;

#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
#[path = "window_placement/x11.rs"]
mod fullscreen;

struct State {
    visible: AtomicBool,
    stopped: Arc<AtomicBool>,
    changes: watch::Sender<bool>,
    #[cfg(target_os = "linux")]
    fullscreen_observer_failed: AtomicBool,
    #[cfg(target_os = "linux")]
    fullscreen_failure: watch::Sender<Option<Arc<rustterm::rdp::monitors::PhysicalLayout>>>,
    #[cfg(target_os = "linux")]
    fullscreen_layout: watch::Sender<Option<Arc<rustterm::rdp::monitors::PhysicalLayout>>>,
    displays_changed: watch::Sender<()>,
}

impl State {
    fn new() -> Self {
        Self {
            visible: AtomicBool::new(true),
            stopped: Arc::new(AtomicBool::new(false)),
            changes: watch::channel(true).0,
            #[cfg(target_os = "linux")]
            fullscreen_observer_failed: AtomicBool::new(false),
            #[cfg(target_os = "linux")]
            fullscreen_failure: watch::channel(None).0,
            #[cfg(target_os = "linux")]
            fullscreen_layout: watch::channel(None).0,
            displays_changed: watch::channel(()).0,
        }
    }

    #[cfg(any(target_os = "linux", windows, test))]
    fn set_visible(&self, visible: bool) {
        if self.visible.swap(visible, Ordering::AcqRel) != visible {
            self.changes.send_replace(visible);
        }
    }
}

struct Monitor {
    state: Arc<State>,
}

impl Drop for Monitor {
    fn drop(&mut self) {
        // The observer owns State, not Monitor. The last public clone stops observation.
        // There is no join or X11 round trip on the UI thread.
        self.state.stopped.store(true, Ordering::Release);
    }
}

#[derive(Clone)]
pub struct WindowVisibility {
    monitor: Arc<Monitor>,
}

impl WindowVisibility {
    pub fn new(_window: &gpui::Window) -> Self {
        Self::observe(_window, None)
    }

    pub fn detached(window: &mut gpui::Window) -> Self {
        #[cfg(target_os = "linux")]
        if gpui::guess_compositor() == "X11" {
            // GPUI has no public XID. Give this window an identifiable instance
            // before the worker binds to it and restores the shared application class.
            let instance = format!(
                "io.rustterm.RustTerm.tab-{}",
                window.window_handle().window_id().as_u64()
            );
            window.set_app_id(&instance);
            return Self::observe(window, Some(instance));
        }
        Self::new(window)
    }

    fn observe(_window: &gpui::Window, _x11_instance: Option<String>) -> Self {
        let state = Arc::new(State::new());
        // GPUI's synthetic test windows have no native handle. Native tests
        // exercise the same observer on real top-level HWNDs.
        #[cfg(all(windows, not(test)))]
        if let Some(hwnd) = super::window_controls::native_handle(_window) {
            windows::observe(hwnd, &state);
        }
        #[cfg(target_os = "linux")]
        if gpui::guess_compositor() == "X11" {
            let worker_state = state.clone();
            // Failure is conservative: a working window must never become permanently
            // frozen because its optional visibility observer could not connect.
            let spawned = std::thread::Builder::new()
                .name("rustterm-x11-visibility".into())
                .spawn(move || {
                    if x11::observe(&worker_state, _x11_instance.as_deref()).is_err() {
                        worker_state.set_visible(true);
                        worker_state
                            .fullscreen_observer_failed
                            .store(true, Ordering::Release);
                        let layout = worker_state.fullscreen_layout.borrow().clone();
                        if layout.is_some() {
                            worker_state.fullscreen_failure.send_replace(layout);
                        }
                    }
                });
            if spawned.is_err() {
                state
                    .fullscreen_observer_failed
                    .store(true, Ordering::Release);
            }
        }
        Self {
            monitor: Arc::new(Monitor { state }),
        }
    }

    /// False when the platform reports that this window is minimized or hidden.
    /// Unsupported backends and observation failures default to visible.
    pub fn is_visible(&self) -> bool {
        self.monitor.state.visible.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(in crate::app) fn simulate_visibility(&self, visible: bool) {
        self.monitor.state.set_visible(visible);
    }

    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.monitor.state.changes.subscribe()
    }

    #[cfg(target_os = "linux")]
    pub fn set_fullscreen_layout(
        &self,
        layout: Option<&Arc<rustterm::rdp::monitors::PhysicalLayout>>,
    ) {
        let state = &self.monitor.state;
        let changed = state.fullscreen_layout.send_if_modified(|current| {
            if current.as_ref() == layout {
                return false;
            }
            *current = layout.cloned();
            true
        });
        if changed && layout.is_some() && state.fullscreen_observer_failed.load(Ordering::Acquire) {
            state.fullscreen_failure.send_replace(layout.cloned());
        }
    }

    #[cfg(target_os = "linux")]
    pub fn subscribe_fullscreen_failure(
        &self,
    ) -> watch::Receiver<Option<Arc<rustterm::rdp::monitors::PhysicalLayout>>> {
        self.monitor.state.fullscreen_failure.subscribe()
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(in crate::app) fn has_fullscreen_layout(&self) -> bool {
        self.monitor.state.fullscreen_layout.borrow().is_some()
    }

    pub fn subscribe_displays(&self) -> watch::Receiver<()> {
        self.monitor.state.displays_changed.subscribe()
    }
}

#[cfg(target_os = "linux")]
mod x11 {
    use super::{Ordering, State};
    use crate::app::x11_connection::{
        self, CANCEL_INTERVAL, CancellableStream, IO_TIMEOUT, check_stopped,
    };
    use anyhow::{Context as _, Result, bail};
    use std::{
        collections::HashSet,
        sync::Arc,
        time::{Duration, Instant},
    };
    use x11rb::{
        connection::Connection,
        protocol::{
            Event,
            xproto::{AtomEnum, ChangeWindowAttributesAux, ConnectionExt, EventMask, MapState},
        },
        rust_connection::RustConnection,
    };
    const MAX_CLIENTS: u32 = 1024;
    const APP_CLASS: &str = "io.rustterm.RustTerm";

    fn matches_class(value: &[u8], instance: &str) -> bool {
        // GPUI 0.2.2 writes instance\0class without the optional trailing NUL.
        let pair = value.strip_suffix(b"\0").unwrap_or(value);
        let Some(at) = pair.iter().position(|byte| *byte == 0) else {
            return false;
        };
        let class = &pair[at + 1..];
        &pair[..at] == instance.as_bytes()
            && (class == instance.as_bytes() || class == APP_CLASS.as_bytes())
    }

    fn find_window(
        connection: &RustConnection<CancellableStream>,
        clients_atom: u32,
        pid_atom: u32,
        state: &State,
        instance: &str,
    ) -> Result<Option<u32>> {
        let mut clients = HashSet::new();
        for screen in &connection.setup().roots {
            check_stopped(&state.stopped)?;
            let property = connection
                .get_property(
                    false,
                    screen.root,
                    clients_atom,
                    AtomEnum::WINDOW,
                    0,
                    MAX_CLIENTS,
                )?
                .reply()?;
            if property.type_ == u32::from(AtomEnum::NONE) {
                continue;
            }
            if property.bytes_after != 0
                || property.format != 32
                || property.type_ != u32::from(AtomEnum::WINDOW)
            {
                bail!("invalid X11 client list");
            }
            clients.extend(property.value32().context("invalid X11 client list")?);
            if clients.len() > MAX_CLIENTS as usize {
                bail!("X11 client list exceeds discovery limit");
            }
        }
        let mut found = None;
        for window in clients {
            check_stopped(&state.stopped)?;
            let pid = connection
                .get_property(false, window, pid_atom, AtomEnum::CARDINAL, 0, 2)?
                .reply()?;
            // GPUI writes std::process::id(), including inside a PID namespace.
            if pid.bytes_after != 0
                || pid.type_ != u32::from(AtomEnum::CARDINAL)
                || pid.format != 32
                || !pid.value32().is_some_and(|mut values| {
                    values.next() == Some(std::process::id()) && values.next().is_none()
                })
            {
                continue;
            }
            let class = connection
                .get_property(false, window, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 64)?
                .reply()?;
            if class.bytes_after == 0
                && class.type_ == u32::from(AtomEnum::STRING)
                && class.format == 8
                && matches_class(&class.value, instance)
                && found.replace(window).is_some()
            {
                bail!("multiple RustTerm windows share this process identity");
            }
        }
        Ok(found)
    }

    fn refresh(
        connection: &RustConnection<CancellableStream>,
        window: u32,
        state_atom: u32,
        hidden_atom: u32,
        state: &State,
    ) -> Result<()> {
        let attributes = connection.get_window_attributes(window)?;
        let properties =
            connection.get_property(false, window, state_atom, AtomEnum::ATOM, 0, 256)?;
        let attributes = attributes.reply()?;
        let properties = properties.reply()?;
        if properties.bytes_after != 0 || !matches!(properties.format, 0 | 32) {
            bail!("invalid X11 state property");
        }
        if ![u32::from(AtomEnum::NONE), u32::from(AtomEnum::ATOM)].contains(&properties.type_) {
            bail!("invalid X11 state property type");
        }
        if ![MapState::VIEWABLE, MapState::UNMAPPED, MapState::UNVIEWABLE]
            .contains(&attributes.map_state)
        {
            bail!("unknown X11 map state");
        }
        let hidden = properties
            .value32()
            .is_some_and(|mut atoms| atoms.any(|atom| atom == hidden_atom));
        state.set_visible(attributes.map_state == MapState::VIEWABLE && !hidden);
        Ok(())
    }

    pub(super) fn observe(state: &Arc<State>, instance: Option<&str>) -> Result<()> {
        let connection = x11_connection::connect(&state.stopped)?;
        let clients_atom = connection
            .intern_atom(false, b"_NET_CLIENT_LIST")?
            .reply()?
            .atom;
        let pid_atom = connection.intern_atom(false, b"_NET_WM_PID")?.reply()?.atom;
        // X11Window::window_handle is unimplemented in GPUI 0.2.2. Discover only
        // this application's unique window on the worker, without native handles
        // or synchronous X11 requests on the UI thread.
        for screen in &connection.setup().roots {
            use x11rb::protocol::randr::{ConnectionExt as _, NotifyMask};
            // Monitor selection can now change without ever entering fullscreen.
            if let Ok(request) = connection.randr_select_input(
                screen.root,
                NotifyMask::SCREEN_CHANGE | NotifyMask::OUTPUT_CHANGE | NotifyMask::CRTC_CHANGE,
            ) {
                let _ = request.check();
            }
            connection
                .change_window_attributes(
                    screen.root,
                    &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
                )?
                .check()?;
        }
        let deadline = Instant::now() + IO_TIMEOUT;
        let window = loop {
            if let Some(window) = find_window(
                &connection,
                clients_atom,
                pid_atom,
                state,
                instance.unwrap_or(APP_CLASS),
            )? {
                break window;
            }
            if Instant::now() >= deadline {
                bail!("RustTerm window is not available for visibility observation");
            }
            // The window manager may register the new client after Workspace::new.
            check_stopped(&state.stopped)?;
            std::thread::sleep(CANCEL_INTERVAL);
        };
        if let Some(instance) = instance {
            use x11rb::{protocol::xproto::PropMode, wrapper::ConnectionExt as _};
            connection
                .change_property8(
                    PropMode::REPLACE,
                    window,
                    AtomEnum::WM_CLASS,
                    AtomEnum::STRING,
                    format!("{instance}\0{APP_CLASS}\0").as_bytes(),
                )?
                .check()?;
        }
        // Subscribe before the initial read so a transition between them cannot be lost.
        connection
            .change_window_attributes(
                window,
                &ChangeWindowAttributesAux::new()
                    .event_mask(EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY),
            )?
            .check()?;
        let state_atom = connection
            .intern_atom(false, b"_NET_WM_STATE")?
            .reply()?
            .atom;
        let hidden_atom = connection
            .intern_atom(false, b"_NET_WM_STATE_HIDDEN")?
            .reply()?
            .atom;
        refresh(&connection, window, state_atom, hidden_atom, state)?;
        let mut layouts = state.fullscreen_layout.subscribe();
        layouts.mark_changed();
        let mut placement = None;
        let mut verify_placement = None;
        while !state.stopped.load(Ordering::Acquire) {
            let mut changed = false;
            let mut identity_changed = false;
            let mut topology_changed = false;
            // Bound a burst so continuous property traffic cannot starve cancellation.
            for _ in 0..256 {
                let Some(event) = connection.poll_for_event()? else {
                    break;
                };
                match event {
                    Event::RandrNotify(_) | Event::RandrScreenChangeNotify(_) => {
                        topology_changed = true;
                    }
                    Event::PropertyNotify(event)
                        if event.window == window && event.atom == state_atom =>
                    {
                        changed = true
                    }
                    Event::PropertyNotify(event)
                        if (event.atom == clients_atom
                            && connection
                                .setup()
                                .roots
                                .iter()
                                .any(|screen| screen.root == event.window))
                            || (event.window == window
                                && (event.atom == pid_atom
                                    || event.atom == u32::from(AtomEnum::WM_CLASS))) =>
                    {
                        identity_changed = true;
                    }
                    Event::MapNotify(event) if event.window == window => changed = true,
                    Event::UnmapNotify(event) if event.window == window => changed = true,
                    Event::ReparentNotify(event) if event.window == window => changed = true,
                    Event::DestroyNotify(event) if event.window == window => {
                        state.set_visible(false);
                        return Ok(());
                    }
                    _ => {}
                }
            }
            if identity_changed
                && find_window(
                    &connection,
                    clients_atom,
                    pid_atom,
                    state,
                    instance.unwrap_or(APP_CLASS),
                )? != Some(window)
            {
                bail!("RustTerm visibility window identity changed");
            }
            if changed {
                refresh(&connection, window, state_atom, hidden_atom, state)?;
            }
            if topology_changed {
                state.displays_changed.send_replace(());
            }
            if topology_changed || layouts.has_changed()? {
                let requested = layouts.borrow_and_update().clone();
                if placement.is_none() && requested.is_some() {
                    placement = super::fullscreen::Placement::new(&connection, window).ok();
                }
                let mut failed = requested.is_some() && placement.is_none();
                if let Some(placement) = &mut placement {
                    let layout = requested.as_deref().filter(|layout| {
                        layout.matches_attached(&rustterm::rdp::monitors::attached())
                    });
                    failed = requested.is_some() && layout.is_none();
                    if placement.apply(&connection, layout).is_err() {
                        failed = true;
                        // Don't leave a stale shape over the user's workspace.
                        let _ = placement.apply(&connection, None);
                    }
                }
                verify_placement = requested
                    .as_ref()
                    .filter(|_| !failed)
                    .map(|layout| (Instant::now() + IO_TIMEOUT, layout.clone()));
                if failed {
                    state.fullscreen_failure.send_replace(requested);
                }
            }
            // A window manager may advertise an EWMH request and still decline it.
            // Verify once after its asynchronous fullscreen transition settles.
            if verify_placement
                .as_ref()
                .is_some_and(|(deadline, _)| Instant::now() >= *deadline)
                && let Some((_, layout)) = verify_placement.take()
                && let Some(placement) = &mut placement
                && !placement.matches(&connection, &layout).unwrap_or(false)
            {
                let _ = placement.apply(&connection, None);
                state.fullscreen_failure.send_replace(Some(layout));
            }
            // poll_for_event drains X11's userspace event queue before waiting on its fd.
            // A short upper bound also lets the final monitor Drop stop an idle observer.
            let _ = connection
                .stream()
                .wait_readable(Duration::from_millis(250))?;
        }
        Ok(())
    }
    #[cfg(test)]
    mod tests {
        use super::{APP_CLASS, matches_class};

        #[test]
        fn primary_and_detached_windows_match_only_their_own_x11_instance() {
            let second = "io.rustterm.RustTerm.tab-7";
            let third = "io.rustterm.RustTerm.tab-8";
            for (instance, class) in [
                (APP_CLASS, APP_CLASS),
                (second, second),
                (second, APP_CLASS),
            ] {
                let property = format!("{instance}\0{class}");
                assert!(matches_class(property.as_bytes(), instance));
                assert!(matches_class(format!("{property}\0").as_bytes(), instance));
                assert_eq!(
                    matches_class(property.as_bytes(), APP_CLASS),
                    instance == APP_CLASS
                );
                assert!(!matches_class(property.as_bytes(), third));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn last_monitor_clone_requests_stop_without_a_display() {
        let state = Arc::new(State::new());
        let first = WindowVisibility {
            monitor: Arc::new(Monitor {
                state: state.clone(),
            }),
        };
        let second = first.clone();
        drop(first);
        assert!(!state.stopped.load(Ordering::Acquire));
        assert!(second.is_visible());
        state.set_visible(false);
        assert!(!second.is_visible());
        drop(second);
        assert!(state.stopped.load(Ordering::Acquire));
    }

    #[test]
    fn visibility_changes_wake_consumers_without_repeating_the_current_state() {
        let state = State::new();
        let mut updates = state.changes.subscribe();
        state.set_visible(false);
        assert!(updates.has_changed().unwrap());
        assert!(!*updates.borrow_and_update());
        state.set_visible(false);
        assert!(!updates.has_changed().unwrap());
        state.set_visible(true);
        assert!(updates.has_changed().unwrap());
        assert!(*updates.borrow_and_update());
        assert!(state.visible.load(Ordering::Acquire));
        state.set_visible(false);
        state.set_visible(true);
        assert!(updates.has_changed().unwrap());
        assert!(*updates.borrow_and_update());
    }
}
