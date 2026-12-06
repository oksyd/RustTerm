use super::window_controls::native_handle;
use gpui::{App, Window};
use rustterm::config::WindowPlacement;
use rustterm::rdp::monitors::PhysicalLayout;
use std::{cell::Cell, path::Path, rc::Rc, sync::Arc};

mod native;

pub(super) fn restore(placement: WindowPlacement, window: &Window, cx: &App) {
    // SetWindowPlacement dispatches synchronous move/resize messages. Call it on
    // the UI thread after GPUI releases its window borrow.
    window
        .spawn(cx, async move |cx| {
            if let Ok(Some(handle)) = cx.update(|window, _| native_handle(window)) {
                native::restore(handle, &placement);
            }
        })
        .detach();
}

#[derive(Default)]
pub(super) struct Tracker {
    windowed: Option<native::Snapshot>,
    spanning: Option<Arc<PhysicalLayout>>,
    previous_screen: Rc<Cell<Option<[i32; 4]>>>,
    revision: Rc<Cell<u64>>,
    topology_changed: bool,
}

impl Tracker {
    pub(super) fn invalidate_displays(&mut self) -> bool {
        self.topology_changed = self.spanning.is_some();
        self.topology_changed
    }

    pub(super) fn sync_fullscreen(
        &mut self,
        layout: Option<&Arc<PhysicalLayout>>,
        window: &Window,
        cx: &App,
    ) {
        if !std::mem::take(&mut self.topology_changed) && self.spanning.as_ref() == layout {
            return;
        }
        self.spanning = layout.cloned();
        let generation = self.revision.get().wrapping_add(1);
        self.revision.set(generation);
        let current = self.revision.clone();
        let layout = self.spanning.clone();
        let previous = self.previous_screen.clone();
        window
            .spawn(cx, async move |cx| {
                if generation != current.get() {
                    return;
                }
                let Ok((Some(hwnd), fullscreen)) =
                    cx.update(|window, _| (native_handle(window), window.is_fullscreen()))
                else {
                    return;
                };
                if let Some(layout) = layout.filter(|layout| {
                    fullscreen && layout.matches_attached(&rustterm::rdp::monitors::attached())
                }) {
                    if previous.get().is_none() {
                        previous.set(native::screen_bounds(hwnd));
                    }
                    if native::fullscreen_region(hwnd, Some(&layout))
                        && native::fullscreen_bounds(hwnd, layout.bounds())
                    {
                        return;
                    }
                }
                native::fullscreen_region(hwnd, None);
                if let Some(original) = previous.take().filter(|_| fullscreen) {
                    // A dock or display can disappear while the session is active.
                    let target = rustterm::rdp::monitors::attached()
                        .into_iter()
                        .find(|d| d.bounds == original)
                        .map(|d| d.bounds)
                        .or_else(|| native::screen_bounds(hwnd));
                    if let Some(bounds) = target {
                        native::fullscreen_bounds(hwnd, bounds);
                    }
                }
            })
            .detach();
    }

    pub(super) fn observe(&mut self, window: &Window) {
        if !window.is_fullscreen()
            && let Some(snapshot) = native_handle(window).and_then(native::snapshot)
        {
            self.windowed = Some(snapshot);
        }
    }

    pub(super) fn save(&self, state: &Path) {
        if let Some(snapshot) = &self.windowed {
            let _ = snapshot.saved().save(state);
        }
    }
}
