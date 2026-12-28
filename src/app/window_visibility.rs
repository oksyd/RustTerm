//! Native Windows and X11 observers and GPUI's Wayland suspension events
//! publish one visibility signal per window. Rendering only reads an atomic.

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
        let state = Arc::new(State::new());
        // GPUI's synthetic test windows have no native handle. Native tests
        // exercise the same observer on real top-level HWNDs.
        #[cfg(all(windows, not(test)))]
        if let Some(hwnd) = super::window_controls::native_handle(_window) {
            windows::observe(hwnd, &state);
        }
        #[cfg(target_os = "linux")]
        if let Some(window) = super::window_controls::x11_handle(_window) {
            let worker_state = state.clone();
            // Failure is conservative: a working window must never become permanently
            // frozen because its optional visibility observer could not connect.
            let spawned = std::thread::Builder::new()
                .name("rustterm-x11-visibility".into())
                .spawn(move || {
                    if x11::observe(&worker_state, window).is_err() {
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
        } else {
            state.set_visible(_window.is_visible());
            let state = Arc::downgrade(&state);
            _window
                .observe_window_visibility(move |visibility, _, _| {
                    if let Some(state) = state.upgrade() {
                        state.set_visible(visibility.is_visible());
                    }
                })
                .detach();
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

    /// Add GPUI's topology events to the native layout watch. GPUI does not
    /// report all connector, orientation or DPI changes on every backend.
    pub fn observe_topology(&self, cx: &gpui::App) -> gpui::Subscription {
        let changes = self.monitor.state.displays_changed.clone();
        cx.observe_displays(move |event, _| {
            if let gpui::DisplayEvent::Changed { changes, .. } = event
                && !changes.contains(gpui::DisplayChanges::BOUNDS)
            {
                return;
            }
            changes.send_replace(());
        })
    }
}

#[cfg(target_os = "linux")]
mod x11 {
    use super::{Ordering, State};
    use crate::app::x11_connection::{self, CancellableStream, IO_TIMEOUT};
    use anyhow::{Result, bail};
    use std::{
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

    pub(super) fn observe(state: &Arc<State>, window: u32) -> Result<()> {
        let connection = x11_connection::connect(&state.stopped)?;
        for screen in &connection.setup().roots {
            use x11rb::protocol::randr::{ConnectionExt as _, NotifyMask};
            // Monitor selection can now change without ever entering fullscreen.
            if let Ok(request) = connection.randr_select_input(
                screen.root,
                NotifyMask::SCREEN_CHANGE | NotifyMask::OUTPUT_CHANGE | NotifyMask::CRTC_CHANGE,
            ) {
                let _ = request.check();
            }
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn wayland_visibility_follows_window_suspension_and_restore(app: &mut gpui::TestAppContext) {
        use gpui::WindowVisibility::{Hidden, Visible};

        let cx = app.add_empty_window();
        cx.simulate_visibility_change(Hidden);
        let visibility = cx.update(|window, _| WindowVisibility::new(window));
        let mut changes = visibility.subscribe();
        assert!(!visibility.is_visible());
        assert!(!*changes.borrow_and_update());

        for state in [Visible, Hidden, Visible] {
            cx.simulate_visibility_change(state);
            assert!(changes.has_changed().unwrap());
            assert_eq!(*changes.borrow_and_update(), state.is_visible());
            assert_eq!(visibility.is_visible(), state.is_visible());
        }
    }

    #[gpui::test]
    fn rdp_topology_watch_wakes_on_hotplug_but_not_refresh_rate_changes(
        app: &mut gpui::TestAppContext,
    ) {
        let cx = app.add_empty_window();
        let (visibility, mut changes, subscription) = cx.update(|window, cx| {
            let visibility = WindowVisibility::new(window);
            let changes = visibility.subscribe_displays();
            let subscription = visibility.observe_topology(cx);
            (visibility, changes, subscription)
        });
        let external = gpui::DisplayId::new(2);
        cx.simulate_display_added(external, gpui::refresh_interval_from_hz(60.));
        assert!(changes.has_changed().unwrap());
        changes.borrow_and_update();
        cx.simulate_display_refresh_interval_change(external, gpui::refresh_interval_from_hz(144.));
        assert!(!changes.has_changed().unwrap());
        cx.simulate_display_removed(external);
        assert!(changes.has_changed().unwrap());
        changes.borrow_and_update();
        drop(subscription);
        cx.simulate_display_added(external, None);
        assert!(!changes.has_changed().unwrap());
        drop(visibility);
    }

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
