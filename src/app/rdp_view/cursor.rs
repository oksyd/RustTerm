//! Local cursor composition, independent of desktop decoding and publication.
use super::*;
use gpui::{ContentMask, DevicePixels, point, size};
use rustrdp::graphics::{Pointer, PointerState};
use rustterm::rdp::{RDP_TILE_SIZE, RdpTile};

#[cfg(any(target_os = "linux", windows))]
mod native;
#[cfg(any(target_os = "linux", windows))]
pub(super) use native::Cursor as HostCursor;
#[cfg(target_os = "linux")]
pub(super) use native::Image as NativeImage;

#[derive(Default)]
pub(super) struct PaintStats {
    pub uploads: u64,
    pub bytes: u64,
    pub errors: u64,
}

#[derive(Default)]
pub(super) struct CursorOverlay {
    state: Option<PointerState>,
    position: Option<(u16, u16)>,
    hitbox: Option<gpui::HitboxId>,
    frame: Option<Arc<RdpFrame>>,
    prepared: Option<OverlayBackground>,
    image: Option<Arc<RenderImage>>,
    uploaded: bool,
    local_position: bool,
    #[cfg(any(target_os = "linux", windows))]
    native: native::Cursor,
}

impl CursorOverlay {
    #[cfg(target_os = "linux")]
    pub(super) fn state(&self) -> Option<&PointerState> {
        self.state.as_ref()
    }

    /// Apply the server state and report whether the desktop needs a repaint.
    pub fn update(&mut self, state: Option<PointerState>) -> bool {
        if state.is_none()
            || state.as_ref().map(|s| s.position_revision)
                != self.state.as_ref().map(|s| s.position_revision)
        {
            self.position = state.as_ref().map(|s| s.position);
            self.local_position = false;
        }
        let image = state.as_ref().map(|s| &s.image);
        let shape_changed = image != self.state.as_ref().map(|s| &s.image);
        if shape_changed {
            self.prepared = None;
        }
        let repaint = shape_changed || !matches!(image, Some(Pointer::Hidden));
        self.state = state;
        repaint
    }

    pub fn needs_local_move(&self, position: (u16, u16)) -> bool {
        !self.local_position || self.position != Some(position)
    }

    pub fn move_to(&mut self, position: (u16, u16)) -> bool {
        let changed = self.position != Some(position);
        self.position = Some(position);
        self.local_position = true;
        changed
            && !self.native_active()
            && self
                .state
                .as_ref()
                .is_some_and(|s| matches!(s.image, Pointer::Custom(_)))
    }

    pub fn native_active(&self) -> bool {
        #[cfg(any(target_os = "linux", windows))]
        {
            self.native.active()
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            false
        }
    }

    pub fn needs_native_sync(&self) -> bool {
        #[cfg(any(target_os = "linux", windows))]
        {
            self.native.needs_sync(self.hitbox.is_some())
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            false
        }
    }

    pub fn suspend_native(&mut self) {
        #[cfg(any(target_os = "linux", windows))]
        self.native.reset();
    }

    pub(super) fn track_hitbox(&mut self, hitbox: Option<gpui::HitboxId>, window: &mut Window) {
        self.hitbox = hitbox;
        if let Some(hitbox) = hitbox {
            let hovered = self.covers_pointer(window);
            window.on_mouse_event(move |_: &gpui::MouseMoveEvent, phase, window, _| {
                if phase == gpui::DispatchPhase::Capture
                    && hitbox.should_handle_scroll(window) != hovered
                {
                    window.refresh();
                }
            });
        }
    }

    fn is_hovered(&self, window: &Window) -> bool {
        // Platforms can retain the last in-window coordinates after the pointer leaves.
        window.is_window_hovered() && self.covers_pointer(window)
    }

    fn covers_pointer(&self, window: &Window) -> bool {
        // The current frame's scroll hit test keeps occlusion by menus and the
        // toolbar, even when GPUI suppresses hover styles after a key press.
        self.hitbox
            .is_some_and(|hitbox| hitbox.should_handle_scroll(window))
    }

    /// Called after GPUI applies the hit-tested local cursor. Only shape/scale
    /// changes upload pixels; ordinary movement is handled by the compositor.
    pub fn sync_native(
        &mut self,
        desktop: Option<Bounds<Pixels>>,
        visible: Option<Bounds<Pixels>>,
        window: &Window,
    ) -> bool {
        let before = self.native_active();
        #[cfg(any(target_os = "linux", windows))]
        {
            let shape = local_shape(
                self.state.as_ref(),
                self.local_position && desktop.is_some(),
            );
            let scale = desktop
                .zip(self.frame.as_ref())
                .map(|(desktop, frame)| {
                    (
                        f32::from(desktop.size.width) / f32::from(frame.width.max(1)),
                        f32::from(desktop.size.height) / f32::from(frame.height.max(1)),
                    )
                })
                .unwrap_or((1., 1.));
            let visible = visible.filter(|_| self.is_hovered(window));
            self.native.apply(shape, visible, scale, window);
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        let _ = (desktop, visible, window);
        before != self.native_active()
    }

    pub fn hides_platform_cursor(&self) -> Option<bool> {
        self.state
            .as_ref()
            .map(|s| !matches!(s.image, Pointer::Default))
    }

    pub fn frame(&mut self, frame: Arc<RdpFrame>) {
        if let Some(OverlayBackground::Desktop(region)) = self.prepared
            && let Some(previous) = &self.frame
            && background_changed(region, previous, &frame)
        {
            self.prepared = None;
        }
        self.frame = Some(frame);
    }

    pub fn clear(&mut self, window: &Window) {
        self.hitbox = None;
        #[cfg(any(target_os = "linux", windows))]
        {
            self.native = native::Cursor::default();
        }
        super::render::retire_images(window, self.image.take().into_iter().collect());
        self.frame = None;
        self.prepared = None;
    }

    pub fn paint(
        &mut self,
        desktop: Bounds<Pixels>,
        visible: Bounds<Pixels>,
        window: &mut Window,
    ) -> PaintStats {
        if self.native_active() {
            return PaintStats::default();
        }
        let Some(PointerState {
            image: Pointer::Custom(shape),
            ..
        }) = &self.state
        else {
            super::render::retire_images(window, self.image.take().into_iter().collect());
            self.prepared = None;
            return PaintStats::default();
        };
        let (Some(frame), Some((x, y))) = (&self.frame, self.position) else {
            return PaintStats::default();
        };
        if !self.is_hovered(window) || frame.width == 0 || frame.height == 0 {
            return PaintStats::default();
        }
        let position = (x.min(frame.width - 1), y.min(frame.height - 1));
        let (width, height) = shape.size();
        let hotspot = shape.hotspot();
        let origin = (
            i32::from(position.0) - i32::from(hotspot.0),
            i32::from(position.1) - i32::from(hotspot.1),
        );
        let Some((padded, clipped)) = cursor_bounds(
            desktop,
            visible,
            (frame.width, frame.height),
            origin,
            (width, height),
            window.scale_factor(),
        ) else {
            return PaintStats::default();
        };
        let key = OverlayBackground::new(origin, shape.background_bounds());
        if !self.prepared.is_some_and(|old| old.reusable_at(key, frame)) {
            // The desktop and cursor are sampled independently at fit/HiDPI scales.
            // Repainting a captured background here would warp a moving rectangle
            // around the cursor. Leave unchanged pixels transparent; only XOR
            // pixels need colors from the desktop snapshot below the pointer.
            let pixels = shape.overlay_pixels(|x, y| {
                background(frame, origin.0 + i32::from(x), origin.1 + i32::from(y))
            });
            let buffer = cursor_buffer((width, height), pixels);
            let image = Arc::new(RenderImage::new([image::Frame::new(buffer)]));
            super::render::retire_images(window, self.image.replace(image).into_iter().collect());
            self.uploaded = false;
        }
        self.prepared = Some(key);
        let Some(image) = &self.image else {
            return PaintStats::default();
        };
        let painted = window.with_content_mask(Some(ContentMask { bounds: clipped }), |window| {
            window.paint_image(padded, padded, Default::default(), image.clone(), 0, false)
        });
        match painted {
            Ok(()) if !self.uploaded => {
                self.uploaded = true;
                PaintStats {
                    uploads: 1,
                    bytes: (u64::from(width) + 2) * (u64::from(height) + 2) * 4,
                    errors: 0,
                }
            }
            Ok(()) => PaintStats::default(),
            Err(_) => PaintStats {
                errors: 1,
                ..PaintStats::default()
            },
        }
    }
}

// Compose straight into the atlas image. Copy the gutter from the finished
// edges so even an XOR corner samples the underlying desktop only once.
fn cursor_buffer(
    (width, height): (u16, u16),
    mut pixels: impl Iterator<Item = [u8; 4]>,
) -> image::RgbaImage {
    let mut image = image::RgbaImage::new(u32::from(width) + 2, u32::from(height) + 2);
    let stride = usize::from(width) + 2;
    let output = image.as_chunks_mut::<4>().0;
    for row in output
        .chunks_exact_mut(stride)
        .skip(1)
        .take(usize::from(height))
    {
        for (destination, pixel) in row[1..stride - 1].iter_mut().zip(pixels.by_ref()) {
            *destination = pixel;
        }
        row[0] = row[1];
        row[stride - 1] = row[stride - 2];
    }
    output.copy_within(stride..2 * stride, 0);
    let bottom = output.len() - stride;
    output.copy_within(bottom - stride..bottom, bottom);
    image
}

#[cfg(any(target_os = "linux", windows))]
fn local_shape(
    state: Option<&PointerState>,
    local_position: bool,
) -> Option<&Arc<rustrdp::graphics::PointerShape>> {
    match &state?.image {
        Pointer::Custom(shape) if local_position => Some(shape),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverlayBackground {
    Independent,
    Desktop(Bounds<i32>),
}

#[cfg(target_os = "linux")]
pub(super) struct CursorSamples {
    frame: Arc<RdpFrame>,
    region: OverlayBackground,
    origin: (i32, i32),
}

#[cfg(target_os = "linux")]
impl CursorSamples {
    pub fn new(
        frame: &Arc<RdpFrame>,
        shape: &rustrdp::graphics::PointerShape,
        position: (u16, u16),
    ) -> Self {
        let (x, y) = shape.hotspot();
        let origin = (
            i32::from(position.0) - i32::from(x),
            i32::from(position.1) - i32::from(y),
        );
        Self {
            frame: frame.clone(),
            region: OverlayBackground::new(origin, shape.background_bounds()),
            origin,
        }
    }

    pub fn matches(&self, next: &Self) -> bool {
        if let OverlayBackground::Desktop(region) = self.region
            && !Arc::ptr_eq(&self.frame, &next.frame)
            && background_changed(region, &self.frame, &next.frame)
        {
            return false;
        }
        self.region.reusable_at(next.region, &next.frame)
    }

    fn sample(&self, x: u16, y: u16) -> [u8; 4] {
        background(
            &self.frame,
            self.origin.0 + i32::from(x),
            self.origin.1 + i32::from(y),
        )
    }
}

impl OverlayBackground {
    fn reusable_at(self, next: Self, frame: &RdpFrame) -> bool {
        if self == next {
            return true;
        }
        // The same AND/XOR mask over the same background gives the same
        // sprite. Only its placement changes, including when tiles differ.
        let (Self::Desktop(previous), Self::Desktop(next)) = (self, next) else {
            return false;
        };
        let old = visible_background(previous, frame);
        let new = visible_background(next, frame);
        // The sampler returns the same black outside every edge. If those pixels
        // occupy the same part of the mask, only compare the on-screen samples.
        if previous.size != next.size || old - previous.origin != new - next.origin {
            return false;
        }
        tile_spans(old.top(), new.top(), old.size.height).all(|(y, height)| {
            tile_spans(old.left(), new.left(), old.size.width).all(|(x, width)| {
                let rows = |origin: Point<i32>| {
                    background_rows(
                        frame,
                        Bounds::new(origin + point(x, y), size(width, height)),
                    )
                };
                rows(old.origin)
                    .zip(rows(new.origin))
                    .is_some_and(|(a, b)| a.eq(b))
            })
        })
    }

    fn new(origin: (i32, i32), samples: Option<(Range<u16>, Range<u16>)>) -> Self {
        if let Some((cols, rows)) = samples {
            Self::Desktop(Bounds::new(
                point(
                    origin.0 + i32::from(cols.start),
                    origin.1 + i32::from(rows.start),
                ),
                size(
                    i32::from(cols.end - cols.start),
                    i32::from(rows.end - rows.start),
                ),
            ))
        } else {
            Self::Independent
        }
    }
}

// Split at tile boundaries of either cursor position. Each pair can then be
// compared directly, even if the two positions cross tiles at different offsets.
fn tile_spans(a: i32, b: i32, length: i32) -> impl Iterator<Item = (i32, i32)> {
    let side = i32::from(RDP_TILE_SIZE);
    let mut offset = 0;
    std::iter::from_fn(move || {
        if offset >= length {
            return None;
        }
        let remaining = |origin: i32| side - (origin + offset).rem_euclid(side);
        let width = (length - offset).min(remaining(a)).min(remaining(b));
        let start = offset;
        offset += width;
        Some((start, width))
    })
}

fn visible_background(region: Bounds<i32>, frame: &RdpFrame) -> Bounds<i32> {
    region.intersect(&Bounds::new(
        point(0, 0),
        size(i32::from(frame.width), i32::from(frame.height)),
    ))
}

fn background_rows(
    frame: &RdpFrame,
    region: Bounds<i32>,
) -> Option<impl Iterator<Item = std::borrow::Cow<'_, [u8]>>> {
    let x = u16::try_from(region.left()).ok()?;
    let y = u16::try_from(region.top()).ok()?;
    if x >= frame.width || y >= frame.height {
        return None;
    }
    let tile = background_tile(frame, x / RDP_TILE_SIZE, y / RDP_TILE_SIZE)?;
    if region.right() > i32::from(tile.x + tile.width)
        || region.bottom() > i32::from(tile.y + tile.height)
    {
        return None;
    }
    let left = usize::from(x - tile.x) * 4;
    let right = left + region.size.width as usize * 4;
    let top = usize::from(y - tile.y);
    let stride = usize::from(tile.width) * 4;
    Some(
        (top..top + region.size.height as usize)
            .map(move |row| tile.pixels.row(row * stride + left..row * stride + right)),
    )
}

fn background_changed(region: Bounds<i32>, previous: &RdpFrame, next: &RdpFrame) -> bool {
    if (previous.width, previous.height) != (next.width, next.height) {
        return true;
    }
    let region = visible_background(region, next);
    if region.is_empty() {
        return false;
    }
    // Snapshots retain immutable tiles across skipped frames. Only tiles
    // underneath the cursor's clipped AND/XOR masks can change its image.
    let side = i32::from(RDP_TILE_SIZE);
    (region.top() / side..=(region.bottom() - 1) / side).any(|row| {
        (region.left() / side..=(region.right() - 1) / side).any(|col| {
            let tile = |frame| background_tile(frame, col as u16, row as u16);
            let Some((old, new)) = tile(previous).zip(tile(next)) else {
                return true;
            };
            if Arc::ptr_eq(old, new) {
                return false;
            }
            // Window updates can replace a whole tile while leaving the small
            // background sampled by this cursor untouched.
            let x = col * side;
            let y = row * side;
            let left = (region.left() - x).max(0) as usize * 4;
            let right = (region.right() - x).min(i32::from(new.width)) as usize * 4;
            let stride = usize::from(new.width) * 4;
            let top = (region.top() - y).max(0) as usize;
            let bottom = (region.bottom() - y).min(i32::from(new.height)) as usize;
            (top..bottom).any(|row| {
                let span = row * stride + left..row * stride + right;
                !old.pixels.matches_row(span.start, &new.pixels.row(span))
            })
        })
    })
}

fn cursor_bounds(
    desktop: Bounds<Pixels>,
    visible: Bounds<Pixels>,
    frame: (u16, u16),
    origin: (i32, i32),
    dimensions: (u16, u16),
    device_scale: f32,
) -> Option<(Bounds<Pixels>, Bounds<Pixels>)> {
    let shape = size(dimensions.0, dimensions.1);
    let physical = desktop.to_device_pixels(device_scale);
    let pixels = |n: u16| DevicePixels(i32::from(n));
    let (bounds, padded) = if physical.size == size(frame.0, frame.1).map(pixels) {
        // At 1:1 a remote hotspot advances by exactly one device pixel. Snap
        // the desktop origin once, then place the complete cursor in that grid.
        let bounds = Bounds::new(
            physical.origin + point(DevicePixels(origin.0), DevicePixels(origin.1)),
            shape.map(pixels),
        )
        .to_pixels(device_scale);
        (
            bounds,
            super::render::desktop_tile_image_bounds(bounds, shape, device_scale),
        )
    } else {
        let sx = desktop.size.width / f32::from(frame.0);
        let sy = desktop.size.height / f32::from(frame.1);
        let bounds = Bounds::new(
            point(
                desktop.left() + sx * origin.0 as f32,
                desktop.top() + sy * origin.1 as f32,
            ),
            size(sx * f32::from(dimensions.0), sy * f32::from(dimensions.1)),
        );
        (bounds, super::render::padded_tile_bounds(bounds, shape))
    };
    let clipped = bounds.intersect(&visible);
    (!clipped.is_empty()).then_some((padded, clipped))
}

fn background(frame: &RdpFrame, x: i32, y: i32) -> [u8; 4] {
    if x < 0 || y < 0 || x >= i32::from(frame.width) || y >= i32::from(frame.height) {
        return [0, 0, 0, 255];
    }
    let (x, y) = (x as u16, y as u16);
    let Some(tile) = background_tile(frame, x / RDP_TILE_SIZE, y / RDP_TILE_SIZE) else {
        return [0, 0, 0, 255];
    };
    let offset = usize::from(y - tile.y) * usize::from(tile.width) + usize::from(x - tile.x);
    tile.pixels
        .row(offset * 4..offset * 4 + 4)
        .as_chunks::<4>()
        .0[0]
}

fn background_tile(frame: &RdpFrame, col: u16, row: u16) -> Option<&Arc<RdpTile>> {
    let columns = usize::from(frame.width.div_ceil(RDP_TILE_SIZE));
    let tile = frame
        .tiles
        .get(usize::from(row) * columns + usize::from(col))?;
    let x = col * RDP_TILE_SIZE;
    let y = row * RDP_TILE_SIZE;
    let width = RDP_TILE_SIZE.min(frame.width - x);
    let height = RDP_TILE_SIZE.min(frame.height - y);
    ((tile.x, tile.y, tile.width, tile.height) == (x, y, width, height)
        && tile.pixels.len() == usize::from(width) * usize::from(height) * 4)
        .then_some(tile)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::px;

    #[cfg(any(windows, target_os = "linux"))]
    #[gpui::test]
    fn desktop_cursor_stays_hidden_after_window_exit_across_remote_updates(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, connection) = super::super::test_support::connected_desktop(app);
        let position = view.update(&mut cx.cx, |view, cx| {
            view.control = control::KeyboardControl::Limited(Message::new(
                i18n_key::RDP_THE_DESKTOP_DID_NOT_GRANT_EXCLUSIVE_KEYBOARD_CONTROL,
            ));
            view.hide_local_pointer = true;
            cx.notify();
            view.bounds.unwrap().center()
        });
        cx.simulate_mouse_move(position, None, Modifiers::default());
        // GPUI's synthetic window never reports native hover. Check the
        // in-window hit test independently from the window exit below.
        cx.update(|window, cx| assert!(view.read(cx).cursor.covers_pointer(window)));
        cx.simulate_keystrokes("a");
        cx.run_until_parked();
        cx.update(|window, cx| assert!(view.read(cx).cursor.covers_pointer(window)));
        cx.simulate_mouse_move(position, None, Modifiers::default());
        cx.simulate_event(gpui::MouseExitEvent {
            position,
            ..Default::default()
        });

        let state = PointerState {
            image: Pointer::Hidden,
            position: (29, 41),
            position_revision: 1,
        };
        view.update(&mut cx.cx, |view, _| {
            view.cursor.update(Some(state.clone()));
        });
        connection.paint_frame(&view, cx, 2, 23);
        cx.update(|window, cx| {
            let cursor = &view.read(cx).cursor;
            assert_eq!(window.mouse_position(), position);
            assert!(!window.is_window_hovered());
            assert!(cursor.hitbox.is_some_and(|id| id.is_hovered(window)));
            assert_eq!(cursor.frame.as_ref().unwrap().sequence, 2);
            assert!(cursor.state.as_ref() == Some(&state));
            assert_eq!(cursor.position, Some(state.position));
            assert!(!cursor.is_hovered(window));
        });
    }

    #[test]
    fn software_cursor_gutter_repeats_composited_pixels_without_resampling() {
        for (width, height) in [(1u16, 1u16), (1, 4), (3, 1), (3, 2)] {
            let source = (0..height)
                .flat_map(|y| (0..width).map(move |x| [x as u8, y as u8, 240, (x + y) as u8]));
            let mut sampled = 0;
            let image = cursor_buffer((width, height), source.inspect(|_| sampled += 1));
            assert_eq!(sampled, usize::from(width) * usize::from(height));
            assert_eq!(
                image.dimensions(),
                (u32::from(width) + 2, u32::from(height) + 2)
            );
            for (x, y, actual) in image.enumerate_pixels() {
                let x = (x.saturating_sub(1) as u16).min(width - 1) as u8;
                let y = (y.saturating_sub(1) as u16).min(height - 1) as u8;
                assert_eq!(actual.0, [x, y, 240, x + y]);
            }
        }
    }

    #[test]
    fn hidden_pointer_tracks_server_positions_without_repainting_the_desktop() {
        let mut cursor = CursorOverlay::default();
        let state = |image, x: u16| {
            Some(PointerState {
                image,
                position: (x, 5),
                position_revision: u64::from(x),
            })
        };
        assert!(cursor.update(state(Pointer::Hidden, 0)));
        for x in 1..=64 {
            cursor.move_to((x + 1, 7));
            assert!(!cursor.update(state(Pointer::Hidden, x)));
            assert_eq!(cursor.position, Some((x, 5)));
            assert!(cursor.needs_local_move((x, 5)));
        }
        assert!(cursor.update(state(Pointer::Default, 64)));
        assert_eq!(cursor.hides_platform_cursor(), Some(false));
        assert_eq!(cursor.position, Some((64, 5)));
        assert!(cursor.update(state(Pointer::Hidden, 64)));
        assert!(cursor.update(None));
        assert_eq!(cursor.position, None);
    }

    #[test]
    fn moving_a_system_pointer_requires_no_native_cursor_callback() {
        let mut cursor = CursorOverlay::default();
        for image in [None, Some(Pointer::Default), Some(Pointer::Hidden), None] {
            let hide_local = image.as_ref().map(|p| matches!(p, Pointer::Hidden));
            cursor.update(image.map(|image| PointerState {
                position: (1, 2),
                position_revision: 0,
                image,
            }));
            assert_eq!(cursor.hides_platform_cursor(), hide_local);
            for x in 1..=32 {
                assert!(!cursor.move_to((x, 4)));
                assert!(!cursor.needs_native_sync());
            }
        }
    }

    #[test]
    fn xor_overlay_reuses_its_image_across_unrelated_desktop_updates() {
        let side = rustterm::rdp::RDP_TILE_SIZE;
        let tile = |x, width, color| {
            Arc::new(rustterm::rdp::RdpTile {
                x,
                y: 0,
                width,
                height: 1,
                pixels: vec![color; usize::from(width) * 4].into(),
            })
        };
        let mut tiles = vec![tile(0, side, 1), tile(side, side, 2), tile(2 * side, 1, 3)];
        let frame = |sequence, tiles: &[Arc<rustterm::rdp::RdpTile>]| {
            Arc::new(RdpFrame {
                sequence,
                published_at: std::time::Instant::now(),
                width: tiles.iter().map(|tile| tile.width).sum(),
                height: 1,
                bits_per_pixel: 32,
                tiles: tiles.to_vec(),
                remote_windows: Vec::new(),
                acknowledgement: None,
                hide_local_pointer: true,
            })
        };
        // A two-pixel-wide cursor crosses the boundary. Its top row lies outside the desktop.
        // A padded pointer has its XOR mask at columns 3 and 4 and rows 2 and 3.
        // Keep desktop changes under its transparent margin out of the sprite.
        let key = OverlayBackground::new((i32::from(side) - 4, -3), Some((3..5, 2..4)));
        let mut cursor = CursorOverlay::default();
        cursor.frame(frame(1, &tiles));
        cursor.prepared = Some(key);
        tiles[2] = tile(2 * side, 1, 4);
        cursor.frame(frame(2, &tiles));
        assert_eq!(cursor.prepared, Some(key), "only the far edge changed");
        // The cursor touches each neighboring tile by just one pixel. A window
        // repaint inside either tile can leave both of those pixels unchanged.
        for (index, outside_byte) in [(0, 0), (0, usize::from(side - 2) * 4), (1, 4)] {
            let old = &tiles[index];
            let mut pixels = old.pixels.clone();
            pixels[outside_byte] ^= 255;
            tiles[index] = Arc::new(rustterm::rdp::RdpTile { pixels, ..**old });
        }
        cursor.frame(frame(3, &tiles));
        assert_eq!(
            cursor.prepared,
            Some(key),
            "visible cursor pixels still match"
        );
        tiles[1] = tile(side, side, 5);
        cursor.frame(frame(4, &tiles));
        assert_eq!(cursor.prepared, None, "cursor straddles the tile boundary");
        cursor.prepared = Some(key);
        cursor.frame(frame(5, &tiles[..2]));
        assert_eq!(cursor.prepared, None, "desktop geometry changed");
    }

    #[test]
    fn only_xor_overlays_depend_on_pointer_motion() {
        let alpha = OverlayBackground::new((4, 5), None);
        let xor = OverlayBackground::new((4, 5), Some((0..16, 0..16)));
        for position in [(10, 20), (40, 50)] {
            assert_eq!(OverlayBackground::new(position, None), alpha);
            assert_ne!(OverlayBackground::new(position, Some((0..16, 0..16))), xor);
        }
        let mut cursor = CursorOverlay::default();
        let mut state = PointerState {
            image: Pointer::Default,
            position: (4, 5),
            position_revision: 0,
        };
        cursor.update(Some(state.clone()));
        cursor.prepared = Some(alpha);
        cursor.move_to((40, 50));
        #[cfg(any(target_os = "linux", windows))]
        assert!(cursor.local_position);
        state.position = (10, 20);
        cursor.update(Some(state.clone()));
        assert_eq!(cursor.position, Some((40, 50)));
        #[cfg(any(target_os = "linux", windows))]
        assert!(cursor.local_position);
        assert_eq!(cursor.prepared, Some(alpha));
        state.position_revision += 1;
        cursor.update(Some(state.clone()));
        assert_eq!(cursor.position, Some((10, 20)));
        #[cfg(any(target_os = "linux", windows))]
        assert!(
            !cursor.local_position,
            "server warps temporarily use the positioned overlay"
        );
        assert_eq!(cursor.prepared, Some(alpha));
        state.image = Pointer::Hidden;
        cursor.update(Some(state));
        assert_eq!(cursor.prepared, None);
    }

    #[test]
    fn moving_xor_cursor_reuses_the_uploaded_image_over_matching_backgrounds() {
        let side = RDP_TILE_SIZE;
        let tile = |x, y, width, height| {
            Arc::new(RdpTile {
                x,
                y,
                width,
                height,
                pixels: [19, 33, 47, 255]
                    .repeat(usize::from(width) * usize::from(height))
                    .into(),
            })
        };
        let mut frame = RdpFrame {
            width: side + 3,
            height: side + 3,
            bits_per_pixel: 32,
            tiles: vec![
                tile(0, 0, side, side),
                tile(side, 0, 3, side),
                tile(0, side, side, 3),
                tile(side, side, 3, 3),
            ],
            remote_windows: vec![],
            sequence: 1,
            published_at: std::time::Instant::now(),
            acknowledgement: None,
            hide_local_pointer: true,
        };
        let cursor = |x, y| OverlayBackground::new((x, y), Some((0..2, 0..2)));
        let edge = i32::from(side);
        // Slide a partially clipped mask along each edge and across a tile boundary.
        for (x, y, dx, dy) in [
            (edge - 63, -1, 1, 0),
            (edge - 63, edge + 2, 1, 0),
            (-1, edge - 63, 0, 1),
            (edge + 2, edge - 63, 0, 1),
        ] {
            for step in 0..64 {
                let (x, y) = (x + step * dx, y + step * dy);
                assert!(
                    cursor(x, y).reusable_at(cursor(x + dx, y + dy), &frame),
                    "unchanged XOR pixels at ({x},{y})"
                );
            }
        }
        // Only the last pixel in the bottom-right tile differs.
        Arc::make_mut(&mut frame.tiles[3]).pixels[32] ^= 255;
        assert!(!cursor(edge, edge + 2).reusable_at(cursor(edge + 1, edge + 2), &frame));
        let initial = cursor(1, 1);
        let flat = cursor(edge, edge);
        let textured = cursor(edge + 1, edge + 1);
        assert!(
            initial.reusable_at(flat, &frame),
            "move across matching pixels"
        );
        assert!(
            !flat.reusable_at(textured, &frame),
            "inverse cursor must sample the new background"
        );
        assert!(
            !initial.reusable_at(cursor(-1, 0), &frame),
            "clipped cursor has a different background"
        );
        let spanning = cursor(edge - 1, edge - 1);
        assert!(
            initial.reusable_at(spanning, &frame),
            "cursor spans four tiles"
        );
        assert!(spanning.reusable_at(cursor(edge, edge - 1), &frame));
        Arc::make_mut(&mut frame.tiles[3]).pixels[0] ^= 255;
        assert!(
            !initial.reusable_at(spanning, &frame),
            "last segment differs"
        );
    }

    #[test]
    fn inconsistent_cursor_tiles_invalidate_the_overlay_and_use_the_missing_pixel_color() {
        let frame = |x, width, height, bytes| RdpFrame {
            width: 2,
            height: 2,
            bits_per_pixel: 32,
            tiles: vec![Arc::new(rustterm::rdp::RdpTile {
                x,
                y: 0,
                width,
                height,
                pixels: vec![37; bytes].into(),
            })],
            remote_windows: Vec::new(),
            sequence: 0,
            published_at: std::time::Instant::now(),
            acknowledgement: None,
            hide_local_pointer: true,
        };
        let valid = frame(0, 2, 2, 16);
        let region = Bounds::new(point(0, 0), size(1, 1));
        for bad in [
            frame(1, 2, 2, 16),
            frame(0, 1, 2, 8),
            frame(0, 2, 1, 8),
            frame(0, 2, 2, 1),
        ] {
            assert!(background_changed(region, &bad, &valid));
            assert!(background_changed(region, &valid, &bad));
            assert!(background_changed(region, &bad, &bad));
            assert_eq!(background(&bad, 0, 0), [0, 0, 0, 255]);
        }
        assert_eq!(background(&valid, 0, 0), [37; 4]);
    }

    #[test]
    fn cursor_hotspot_tracks_desktop_edges_during_zoom_and_pan() {
        for scale in [0.5, 1.0, 2.0] {
            let desktop = Bounds::new(
                point(px(-50.0), px(30.0)),
                size(px(1920.0 * scale), px(1080.0 * scale)),
            );
            let hotspot = (7, 9);
            for position in [(0, 0), (1919, 1079)] {
                let origin = (position.0 - hotspot.0, position.1 - hotspot.1);
                let (bounds, visible) =
                    cursor_bounds(desktop, desktop, (1920, 1080), origin, (32, 32), 1.).unwrap();
                let sprite_origin = if scale == 1. {
                    bounds.origin.map(|p| p.floor())
                } else {
                    bounds.origin
                };
                assert_eq!(
                    sprite_origin.x + px((hotspot.0 + 1) as f32 * scale),
                    desktop.left() + px(position.0 as f32 * scale)
                );
                assert_eq!(
                    sprite_origin.y + px((hotspot.1 + 1) as f32 * scale),
                    desktop.top() + px(position.1 as f32 * scale)
                );
                assert!(!visible.is_empty());
                assert!(visible.left() >= desktop.left() && visible.right() <= desktop.right());
                assert!(visible.top() >= desktop.top() && visible.bottom() <= desktop.bottom());
                let far_edge = Bounds::new(point(bounds.right(), bounds.top()), bounds.size);
                assert!(
                    cursor_bounds(desktop, far_edge, (1920, 1080), origin, (32, 32), 1.).is_none()
                );
            }
        }
    }

    #[test]
    fn one_to_one_cursor_keeps_texels_and_hotspot_aligned_while_moving_at_fractional_dpi() {
        let frame = (1024, 1024);
        let shape = (32, 20);
        for dpi in [1., 1.25, 1.5, 1.75] {
            let viewport = Bounds::new(
                point(px(0.), px(0.)),
                size(px(1024. / dpi), px(1024. / dpi)),
            );
            let desktop =
                super::super::render::desktop_bounds(viewport, frame, Zoom::Actual, (0., 0.), dpi);
            for (hx, hy) in [(0, 0), (7, 9), (31, 19)] {
                for pos in (0..40).chain(1014..1024) {
                    let (x, y) = (pos - hx, pos - hy);
                    let (image, clip) =
                        cursor_bounds(desktop, viewport, frame, (x, y), shape, dpi).unwrap();
                    // GPUI floors sprite origins and ceils sprite sizes before drawing.
                    let drawn = image
                        .scale(dpi)
                        .map_origin(|p| p.floor())
                        .map_size(|s| s.ceil());
                    let expected = Bounds::new(
                        point(px((x - 1) as f32), px((y - 1) as f32)),
                        size(px(34.), px(22.)),
                    );
                    assert_eq!(
                        drawn,
                        expected.scale(1.),
                        "DPI {dpi}, hotspot {hx},{hy}, position {pos}"
                    );
                    let mask = Bounds::from_corners(
                        point(px(x.max(0) as f32), px(y.max(0) as f32)),
                        point(px((x + 32).min(1024) as f32), px((y + 20).min(1024) as f32)),
                    );
                    assert_eq!(clip.scale(dpi).map(|v| v.round()), mask.scale(1.));
                }
            }
        }
    }

    #[test]
    fn switching_window_size_compares_motion_in_remote_desktop_pixels() {
        let map = |view_width, local| {
            let bounds = Bounds::new(Point::default(), size(px(view_width), px(view_width)));
            super::super::render::map_position(
                point(px(local), px(local)),
                bounds,
                bounds,
                (100, 100),
                false,
            )
            .unwrap()
        };
        let mut cursor = CursorOverlay::default();
        cursor.move_to(map(100., 25.));
        assert!(!cursor.needs_local_move(map(200., 50.)));
        assert!(cursor.needs_local_move(map(200., 25.)));
    }

    #[test]
    fn local_motion_resumes_after_server_position_updates_and_reconnect() {
        let mut cursor = CursorOverlay::default();
        assert!(cursor.needs_local_move((0, 0)));
        cursor.update(Some(PointerState {
            image: Pointer::Default,
            position: (4, 5),
            position_revision: 0,
        }));
        assert_eq!(cursor.position, Some((4, 5)));
        cursor.move_to((20, 30));
        // The sender may reject a move. Check the candidate before committing it.
        assert!(cursor.needs_local_move((3, 4)));
        assert!(!cursor.needs_local_move((20, 30)));
        cursor.update(Some(PointerState {
            image: Pointer::Hidden,
            position: (7, 8),
            position_revision: 0,
        }));
        assert_eq!(cursor.position, Some((20, 30)));
        assert_eq!(cursor.hides_platform_cursor(), Some(true));
        assert!(!cursor.needs_local_move((20, 30)), "shape change only");
        cursor.update(Some(PointerState {
            image: Pointer::Default,
            position: (9, 10),
            position_revision: 1,
        }));
        assert_eq!(cursor.position, Some((9, 10)));
        assert_eq!(cursor.hides_platform_cursor(), Some(false));
        assert!(cursor.needs_local_move((20, 30)), "first motion after warp");
        cursor.move_to((20, 30));
        cursor.update(Some(PointerState {
            image: Pointer::Default,
            position: (20, 30),
            position_revision: 2,
        }));
        assert!(cursor.needs_local_move((20, 30)), "same-pixel server warp");
        cursor.move_to((20, 30));
        cursor.update(None);
        assert_eq!(cursor.position, None);
        assert_eq!(cursor.hides_platform_cursor(), None);
        assert!(
            cursor.needs_local_move((20, 30)),
            "first move after reconnect"
        );
        cursor.move_to((20, 30));
        cursor.update(None);
        assert!(
            cursor.needs_local_move((20, 30)),
            "reconnect before first server cursor"
        );
    }

    #[test]
    fn cursor_background_reads_across_partial_desktop_tiles_and_clips_hotspots() {
        let side = rustterm::rdp::RDP_TILE_SIZE;
        let width = side + 2;
        let height = side + 1;
        let mut tiles = Vec::new();
        for (y, h) in [(0, side), (side, 1)] {
            for (x, w) in [(0, side), (side, 2)] {
                let mut pixels = Vec::new();
                for yy in y..y + h {
                    for xx in x..x + w {
                        pixels.extend([xx as u8, yy as u8, 123, 255]);
                    }
                }
                tiles.push(Arc::new(rustterm::rdp::RdpTile {
                    x,
                    y,
                    width: w,
                    height: h,
                    pixels: pixels.into(),
                }));
            }
        }
        let frame = RdpFrame {
            width,
            height,
            bits_per_pixel: 32,
            tiles,
            remote_windows: Vec::new(),
            sequence: 1,
            published_at: std::time::Instant::now(),
            acknowledgement: None,
            hide_local_pointer: true,
        };
        for (x, y) in [
            (0, 0),
            (side - 1, side - 1),
            (side, side),
            (width - 1, height - 1),
        ] {
            assert_eq!(
                background(&frame, i32::from(x), i32::from(y)),
                [x as u8, y as u8, 123, 255]
            );
        }
        for (x, y) in [
            (-1, 0),
            (0, -1),
            (i32::from(width), 0),
            (0, i32::from(height)),
        ] {
            assert_eq!(background(&frame, x, y), [0, 0, 0, 255]);
        }
    }
}
