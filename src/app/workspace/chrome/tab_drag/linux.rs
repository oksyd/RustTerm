use super::preview::PreviewImage;
use super::*;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::time::{Duration, Instant};

mod wayland;
mod x11;

#[derive(Default)]
pub(super) enum Platform {
    #[default]
    Other,
    X11(Option<Box<x11::Pointer>>),
    Wayland(Option<Box<wayland::Pointer>>),
}

impl Platform {
    pub(super) fn register(&mut self, compositor: &str, window: &Window) -> usize {
        match compositor {
            "Wayland" => {
                if matches!(self, Self::Other) {
                    *self = Self::Wayland(None);
                }
                match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
                    Ok(RawWindowHandle::Wayland(h)) => h.surface.as_ptr() as usize,
                    _ => 0,
                }
            }
            "X11" => {
                if matches!(self, Self::Other) {
                    *self = Self::X11(None);
                }
                0
            }
            _ => 0,
        }
    }
    pub(super) fn begin(&mut self, window: &Window) {
        match self {
            Self::Wayland(pointer) => {
                if pointer.is_none() {
                    *pointer = wayland::Pointer::new(window).map(Box::new);
                }
                if let Some(pointer) = pointer {
                    pointer.begin(window);
                }
            }
            Self::X11(pointer) if pointer.is_none() => *pointer = x11::Pointer::new().map(Box::new),
            _ => {}
        }
    }
    pub(super) fn show_preview(&mut self, image: &PreviewImage, scale: f32) -> bool {
        match self {
            Self::Wayland(Some(pointer)) => pointer.show_preview(image, scale),
            Self::X11(Some(pointer)) => pointer.begin_preview(image, scale),
            _ => false,
        }
    }
    pub(super) fn motion(&mut self) -> bool {
        match self {
            Self::Wayland(Some(pointer)) => pointer.preview(),
            Self::X11(Some(pointer)) => pointer.preview_visible(),
            _ => false,
        }
    }
    pub(super) fn after_paint(&mut self) {
        if let Self::Wayland(Some(pointer)) = self {
            pointer.after_paint();
        }
    }
    pub(super) fn hide_preview(&mut self) {
        match self {
            Self::Wayland(Some(pointer)) => pointer.hide_preview(),
            Self::X11(Some(pointer)) => pointer.end_preview(),
            _ => {}
        }
    }
    pub(super) fn end(&mut self) {
        self.hide_preview();
        if let Self::Wayland(Some(p)) = self {
            p.enable(false);
        }
    }

    pub(super) fn target(
        &mut self,
        strips: &HashMap<WindowId, Strip>,
    ) -> Option<Option<(WindowId, Point<Pixels>)>> {
        match self {
            Self::X11(Some(pointer)) => Some(pointer.target(strips)),
            _ => None,
        }
    }
}

/// GPUI remains the sole Wayland display reader. Poll the private queue while
/// setting up the cursor so a stationary drag gets its preview, too.
pub(super) fn await_preview(serial: u64, cx: &mut App) {
    if !matches!(
        cx.default_global::<Targets>().platform,
        Platform::Wayland(Some(_))
    ) {
        return;
    }
    let timer = cx.background_executor().clone();
    cx.spawn(async move |cx| {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            timer.timer(Duration::from_millis(12)).await;
            let done = cx.update(|cx| {
                let targets = cx.default_global::<Targets>();
                let Some(active) = targets.active.as_mut().filter(|drag| drag.serial == serial)
                else {
                    return true;
                };
                if active.native_preview_visible {
                    return true;
                }
                let ready = targets.platform.motion();
                if ready {
                    active.native_preview_visible = true;
                    cx.refresh_windows();
                }
                ready || Instant::now() >= deadline
            });
            if done.unwrap_or(true) {
                break;
            }
        }
    })
    .detach();
}

pub(super) fn needs_focus_resolution(_window: &Window, cx: &App) -> bool {
    cx.try_global::<Targets>().is_some_and(|s| {
        matches!(s.platform, Platform::Wayland(Some(_)))
            && s.strips
                .values()
                .filter(|s| s.live.strong_count() > 0)
                .count()
                > 1
    })
}

pub(super) fn finish_after_release(
    active: Active,
    _position: Point<Pixels>,
    fallback: Option<Marker>,
    near: bool,
    cx: &mut App,
) {
    let targets = cx.default_global::<Targets>();
    let Platform::Wayland(Some(pointer)) = &mut targets.platform else {
        finish(active, fallback, near, cx);
        return;
    };
    let Some(fence) = pointer.after_release() else {
        finish(active, fallback, near, cx);
        return;
    };
    // Wayland's implicit grab sends release to the origin. The compositor
    // subsequently enters the surface underneath, in its own logical coordinates.
    // Resolve that transition before moving the tab, without blocking the UI.
    let timer = cx.background_executor().clone();
    cx.spawn(async move |cx| {
        let deadline = Instant::now() + Duration::from_millis(350);
        let mut active = Some(active);
        loop {
            timer.timer(Duration::from_millis(8)).await;
            let done = cx
                .update(|cx| {
                    let targets = cx.default_global::<Targets>();
                    if active
                        .as_ref()
                        .is_none_or(|drag| drag.serial != targets.serial)
                    {
                        return true;
                    }
                    let Platform::Wayland(Some(pointer)) = &mut targets.platform else {
                        return true;
                    };
                    let focus = pointer.focus_after(fence);
                    if focus.is_none() && Instant::now() < deadline {
                        return false;
                    }
                    if let Some(active) = active.take() {
                        match focus {
                            Some(Some((surface, local))) => {
                                let target = targets
                                    .strips
                                    .values()
                                    .find(|s| s.native == surface && s.live.strong_count() != 0)
                                    .map(|s| s.handle.window_id());
                                let marker = target.and_then(|id| targets.hit(id, local));
                                let near = near && target == Some(active.source.window_id());
                                finish(active, marker, near, cx);
                            }
                            Some(None) => finish(active, None, false, cx),
                            None => finish(active, fallback, near, cx),
                        }
                    }
                    true
                })
                .unwrap_or(true);
            if done {
                break;
            }
        }
    })
    .detach();
}
