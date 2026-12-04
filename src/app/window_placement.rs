use super::window_controls::native_handle;
use gpui::{App, Window};
use rustterm::config::WindowPlacement;
use std::path::Path;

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
pub(super) struct Tracker(Option<native::Snapshot>);

impl Tracker {
    pub(super) fn observe(&mut self, window: &Window) {
        if !window.is_fullscreen()
            && let Some(snapshot) = native_handle(window).and_then(native::snapshot)
        {
            self.0 = Some(snapshot);
        }
    }

    pub(super) fn save(&self, state: &Path) {
        if let Some(snapshot) = &self.0 {
            let _ = snapshot.saved().save(state);
        }
    }
}
