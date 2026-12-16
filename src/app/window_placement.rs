#[cfg(windows)]
use super::window_controls::native_handle;
use gpui::{App, Bounds, Pixels, Window, WindowBounds, WindowOptions, point, px, size};
use rustterm::config::WindowPlacement;
#[cfg(windows)]
use rustterm::rdp::monitors::PhysicalLayout;
#[cfg(windows)]
use std::{cell::Cell, rc::Rc, sync::Arc};

#[cfg(windows)]
mod native;

// GPUI already reports logical pixels on Linux. Win32 uses physical work-area
// coordinates and the monitor DPI to account for the taskbar and window frame.
const LOGICAL_DPI: u32 = 96;

pub(super) fn capture(
    window: &Window,
    previous: Option<&WindowPlacement>,
    cx: &App,
) -> Option<WindowPlacement> {
    if window.is_fullscreen() {
        return None;
    }
    #[cfg(windows)]
    if let Some(handle) = native_handle(window) {
        return native::snapshot(handle).map(|snapshot| snapshot.saved());
    }
    let maximized = window.is_maximized();
    if !maximized
        && matches!(window.window_decorations(), gpui::Decorations::Client { tiling } if tiling.is_tiled())
    {
        return None;
    }
    let display = window.display(cx)?;
    let display_id = display.uuid().ok()?.to_string();
    if maximized && let Some(previous) = previous {
        return Some(WindowPlacement {
            display: display_id,
            maximized,
            ..previous.clone()
        });
    }
    let bounds = window.window_bounds().get_bounds();
    let offset = bounds.origin - display.bounds().origin;
    let round = |value: Pixels| f32::from(value).round() as i32;
    let size = [round(bounds.size.width), round(bounds.size.height)];
    size.iter().all(|&n| n > 0).then(|| WindowPlacement {
        display: display_id,
        dpi: LOGICAL_DPI,
        offset: [round(offset.x), round(offset.y)],
        size,
        maximized,
    })
}

pub(super) fn options(
    fallback: Bounds<Pixels>,
    placement: Option<&WindowPlacement>,
    cx: &App,
) -> WindowOptions {
    let mut options = super::workspace_window_options(fallback);
    let Some(placement) = placement else {
        return options;
    };
    let preferred = cx.displays().into_iter().find(|display| {
        display
            .uuid()
            .is_ok_and(|id| id.to_string() == placement.display)
    });
    let same_display = preferred.is_some();
    let Some(display) = preferred.or_else(|| cx.primary_display()) else {
        return options;
    };
    let screen = display.bounds();
    let area = [
        f32::from(screen.size.width) as i32,
        f32::from(screen.size.height) as i32,
    ];
    let Some([x, y, width, height]) = placement.fit(same_display, LOGICAL_DPI, area) else {
        return options;
    };
    let bounds = Bounds::new(
        screen.origin + point(px(x as f32), px(y as f32)),
        size(px(width as f32), px(height as f32)),
    );
    options.display_id = Some(display.id());
    options.window_bounds = Some(if placement.maximized && !cfg!(windows) {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    });
    options
}

#[cfg(windows)]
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

#[cfg(windows)]
#[derive(Default)]
pub(super) struct Tracker {
    spanning: Option<Arc<PhysicalLayout>>,
    previous_screen: Rc<Cell<Option<[i32; 4]>>>,
    revision: Rc<Cell<u64>>,
    topology_changed: bool,
}

#[cfg(windows)]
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn placement_follows_the_display_and_falls_back_when_it_disappears(
        app: &mut gpui::TestAppContext,
    ) {
        app.update(|cx| {
            let screen = cx.primary_display().unwrap();
            let fallback = Bounds::new(point(px(30.), px(40.)), size(px(800.), px(550.)));
            let mut saved = WindowPlacement {
                display: screen.uuid().unwrap().to_string(),
                dpi: 144,
                size: [1500, 900],
                offset: [120, 180],
                maximized: false,
            };
            let fit = |placement: &WindowPlacement| {
                options(fallback, Some(placement), cx)
                    .window_bounds
                    .unwrap()
                    .get_bounds()
            };
            assert_eq!(
                fit(&saved),
                Bounds::new(point(px(80.), px(120.)), size(px(1000.), px(600.)))
            );
            saved.offset = [10_000, -1000];
            assert_eq!(fit(&saved).origin, point(px(920.), px(0.)));
            saved.display = "unplugged".into();
            assert_eq!(fit(&saved).origin, point(px(460.), px(240.)));
            saved.size = [6000, 3300];
            assert_eq!(fit(&saved), screen.bounds());
            saved.size = [0, -50];
            assert_eq!(fit(&saved), fallback);
        });
    }
}
