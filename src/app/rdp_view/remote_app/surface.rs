//! Tile per-window GFX images or retain visible portions of a shared RAIL desktop.
use rustrdp::remote_app::{Rect, RemoteWindow};
use rustterm::rdp::{RdpFrame, RdpTile};
use std::sync::{Arc, Weak};

const TILE: u16 = 510;

#[derive(Default)]
pub(super) struct Surface {
    pub tiles: Vec<Arc<RdpTile>>,
    pub size: (u16, u16),
    last_frame: u64,
    last_window: Option<RemoteWindow>,
    last_sources: Vec<Weak<RdpTile>>,
}

/// With local decorations, render only the remote client area. Popup windows
/// retain their entire surface, including their server-drawn menu borders.
pub(super) fn content(window: &RemoteWindow) -> Rect {
    let mut rect = window.bounds();
    if decorated(window) && window.client_size.0 > 0 && window.client_size.1 > 0 {
        rect.left = window.client_offset.0;
        rect.top = window.client_offset.1;
        rect.right = rect.left.saturating_add(window.client_size.0 as i32);
        rect.bottom = rect.top.saturating_add(window.client_size.1 as i32);
    }
    rect
}

pub(super) fn decorated(window: &RemoteWindow) -> bool {
    window.style & 0x00c0_0000 == 0x00c0_0000
        && window.client_size.0 > 0
        && window.client_size.1 > 0
}

pub(super) fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let r = Rect {
        left: a.left.max(b.left),
        top: a.top.max(b.top),
        right: a.right.min(b.right),
        bottom: a.bottom.min(b.bottom),
    };
    (r.left < r.right && r.top < r.bottom).then_some(r)
}

enum TileUpdate<'a> {
    Unchanged(&'a mut Arc<RdpTile>),
    Changed(&'a mut [u8]),
}

impl TileUpdate<'_> {
    fn copy_row(self, offset: usize, row: &[u8]) -> Self {
        let span = offset..offset + row.len();
        let previous: &[u8] = match &self {
            Self::Unchanged(tile) => &tile.pixels,
            Self::Changed(pixels) => pixels,
        };
        if &previous[span.clone()] == row {
            return self;
        }
        let pixels = match self {
            // Detach the painter's Weak reference once per changed tile.
            // With a single owner the pixel allocation stays in place.
            Self::Unchanged(tile) => &mut Arc::make_mut(tile).pixels[..],
            Self::Changed(pixels) => pixels,
        };
        pixels[span].copy_from_slice(row);
        Self::Changed(pixels)
    }
}

impl Surface {
    /// Returns whether the dimensions or visible pixels of this window changed.
    pub fn update(&mut self, window: &RemoteWindow, frame: &RdpFrame) -> bool {
        let unchanged_geometry = self.last_window.as_ref() == Some(window);
        if unchanged_geometry && (window.image.is_some() || self.last_frame == frame.sequence) {
            return false;
        }
        self.last_frame = frame.sequence;
        if !unchanged_geometry {
            self.last_window = Some(window.clone());
        }
        let region = content(window);
        let size = (
            (region.right - region.left).max(0) as u16,
            (region.bottom - region.top).max(0) as u16,
        );
        let mut changed = self.size != size;
        if changed {
            self.size = size;
            self.tiles.clear();
            for y in (0..size.1).step_by(usize::from(TILE)) {
                for x in (0..size.0).step_by(usize::from(TILE)) {
                    let width = TILE.min(size.0 - x);
                    let height = TILE.min(size.1 - y);
                    self.tiles.push(Arc::new(RdpTile {
                        x,
                        y,
                        width,
                        height,
                        pixels: vec![0; usize::from(width) * usize::from(height) * 4].into(),
                    }));
                }
            }
        }
        if let Some(image) = &window.image {
            self.last_sources.clear();
            let x = i64::from(region.left) - i64::from(window.offset.0);
            let y = i64::from(region.top) - i64::from(window.offset.1);
            for tile in &mut self.tiles {
                changed |= copy_image(tile, image, x, y);
            }
            return changed;
        }
        let visible: Vec<_> = match &window.visibility {
            Some(rects) => rects
                .iter()
                .filter_map(|r| {
                    intersect(
                        region,
                        Rect {
                            left: r.left.saturating_add(window.offset.0),
                            top: r.top.saturating_add(window.offset.1),
                            right: r.right.saturating_add(window.offset.0),
                            bottom: r.bottom.saturating_add(window.offset.1),
                        },
                    )
                })
                .collect(),
            None => Vec::new(), // Never copy another application's pixels before visibility arrives.
        };
        for destination in &mut self.tiles {
            let bounds = Rect {
                left: region.left + i32::from(destination.x),
                top: region.top + i32::from(destination.y),
                right: region.left + i32::from(destination.x) + i32::from(destination.width),
                bottom: region.top + i32::from(destination.y) + i32::from(destination.height),
            };
            let stride = usize::from(destination.width) * 4;
            let mut update = TileUpdate::Unchanged(destination);
            for (source_index, source) in frame.tiles.iter().enumerate() {
                if unchanged_geometry
                    && self.last_sources.get(source_index).is_some_and(|previous| {
                        std::ptr::eq(previous.as_ptr(), Arc::as_ptr(source))
                    })
                {
                    continue;
                }
                let source_bounds = Rect {
                    left: i32::from(source.x),
                    top: i32::from(source.y),
                    right: i32::from(source.x) + i32::from(source.width),
                    bottom: i32::from(source.y) + i32::from(source.height),
                };
                let Some(shared) = intersect(bounds, source_bounds) else {
                    continue;
                };
                for visible in &visible {
                    let Some(copy) = intersect(shared, *visible) else {
                        continue;
                    };
                    let bytes = (copy.right - copy.left) as usize * 4;
                    for y in copy.top..copy.bottom {
                        let src = ((y - source_bounds.top) as usize * usize::from(source.width)
                            + (copy.left - source_bounds.left) as usize)
                            * 4;
                        let dst = (y - bounds.top) as usize * stride
                            + (copy.left - bounds.left) as usize * 4;
                        update = update.copy_row(dst, &source.pixels.row(src..src + bytes));
                    }
                }
            }
            changed |= matches!(update, TileUpdate::Changed(_));
        }
        self.last_sources = frame.tiles.iter().map(Arc::downgrade).collect();
        changed
    }
}

// RAIL geometry and GFX resizes travel over different channels. Never copy
// out of bounds or retain a previous surface beyond the new image's edges.
fn copy_image(
    tile: &mut Arc<RdpTile>,
    image: &rustrdp::remote_app::WindowImage,
    x: i64,
    y: i64,
) -> bool {
    let (width, height) = image.size();
    let left = x + i64::from(tile.x);
    let top = y + i64::from(tile.y);
    let start = (-left).clamp(0, i64::from(tile.width)) as usize * 4;
    let end = (i64::from(width) - left).clamp(0, i64::from(tile.width)) as usize * 4;
    let stride = usize::from(tile.width) * 4;
    let rows = tile.height;
    const CLEAR: [u8; TILE as usize * 4] = [0; TILE as usize * 4];
    let mut update = TileUpdate::Unchanged(tile);
    for row in 0..rows {
        let dst = usize::from(row) * stride;
        let source_y = top + i64::from(row);
        if start == end || !(0..i64::from(height)).contains(&source_y) {
            update = update.copy_row(dst, &CLEAR[..stride]);
            continue;
        }
        let src = (source_y as usize * usize::from(width) + left.max(0) as usize) * 4;
        update = update
            .copy_row(dst, &CLEAR[..start])
            .copy_row(dst + start, &image.pixels()[src..src + (end - start)])
            .copy_row(dst + end, &CLEAR[..stride - end]);
    }
    matches!(update, TileUpdate::Changed(_))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window() -> RemoteWindow {
        RemoteWindow {
            id: 42,
            offset: (1, 1),
            visible_offset: (1, 1),
            size: (2, 2),
            show_state: 5,
            visibility: Some(vec![Rect {
                left: 0,
                top: 0,
                right: 2,
                bottom: 2,
            }]),
            ..Default::default()
        }
    }

    fn frame(sequence: u64, pixel: u8) -> RdpFrame {
        RdpFrame {
            sequence,
            published_at: std::time::Instant::now(),
            acknowledgement: None,
            width: 4,
            height: 4,
            bits_per_pixel: 32,
            tiles: vec![Arc::new(RdpTile {
                x: 0,
                y: 0,
                width: 4,
                height: 4,
                pixels: vec![pixel; 64].into(),
            })],
            hide_local_pointer: false,
            remote_windows: vec![],
        }
    }

    #[test]
    fn enhanced_remote_app_uses_its_own_pixels_even_when_obscured() {
        let mut remote = window();
        remote.visibility = Some(Vec::new());
        remote.style = 0x00c0_0000;
        remote.client_offset = (2, 1);
        remote.client_size = (1, 2);
        remote.image =
            Some(rustrdp::remote_app::WindowImage::new(2, 2, (0..16).collect()).unwrap());
        let mut surface = Surface::default();
        assert!(surface.update(&remote, &frame(1, 88)));
        assert_eq!(surface.tiles[0].pixels[..], [4, 5, 6, 7, 12, 13, 14, 15]);
        assert!(!surface.update(&remote, &frame(2, 99)));
        remote.image = None;
        remote.visibility = window().visibility;
        assert!(surface.update(&remote, &frame(3, 66)));
        assert_eq!(surface.tiles[0].pixels[..], [66; 8]);
    }

    #[test]
    fn only_changes_to_this_windows_pixels_or_size_require_a_repaint() {
        let mut surface = Surface::default();
        let mut remote = window();
        let first = frame(1, 5);
        assert!(surface.update(&remote, &first));
        assert!(!surface.update(&remote, &first));

        // The top-left desktop pixel is outside this window, but shares its source tile.
        let mut next = frame(2, 5);
        Arc::get_mut(&mut next.tiles[0]).unwrap().pixels[0] = 9;
        assert!(!surface.update(&remote, &next));
        remote.title = "new caption".into();
        assert!(!surface.update(&remote, &next));

        let mut changed = frame(3, 5);
        Arc::get_mut(&mut changed.tiles[0]).unwrap().pixels[(4 + 1) * 4] = 8;
        assert!(surface.update(&remote, &changed));
        assert_eq!(surface.tiles[0].pixels[0], 8);
        remote.size = (1, 2);
        assert!(surface.update(&remote, &changed));
        assert_eq!(surface.size, (1, 2));
    }

    #[test]
    fn updating_one_visible_pixel_reuses_private_storage_and_preserves_shared_snapshots() {
        let mut surface = Surface::default();
        let remote = window();
        assert!(surface.update(&remote, &frame(1, 7)));
        let gpu_source = Arc::downgrade(&surface.tiles[0]);
        let allocation = surface.tiles[0].pixels.as_ptr();
        assert!(!surface.update(&remote, &frame(2, 7)));
        assert!(Arc::ptr_eq(
            &gpu_source.upgrade().unwrap(),
            &surface.tiles[0]
        ));
        let mut next = frame(3, 7);
        let first_window_pixel = (usize::from(next.width) + 1) * 4;
        Arc::get_mut(&mut next.tiles[0]).unwrap().pixels[first_window_pixel] = 9;
        assert!(surface.update(&remote, &next));
        assert!(gpu_source.upgrade().is_none());
        let mut expected = [7; 16];
        expected[0] = 9;
        assert_eq!(surface.tiles[0].pixels[..], expected);
        assert_eq!(surface.tiles[0].pixels.as_ptr(), allocation);

        let retained = surface.tiles[0].clone();
        assert!(surface.update(&remote, &frame(4, 8)));
        assert_eq!(retained.pixels[0], 9);
        assert_eq!(surface.tiles[0].pixels[..], [8; 16]);
    }

    #[test]
    fn occluding_windows_cannot_overwrite_cached_application_pixels() {
        let mut surface = Surface::default();
        let mut remote = window();
        surface.update(&remote, &frame(1, 7));
        assert_eq!(surface.tiles[0].pixels[..], vec![7; 16]);
        remote.visibility = Some(vec![Rect {
            left: 0,
            top: 0,
            right: 1,
            bottom: 2,
        }]);
        surface.update(&remote, &frame(2, 9));
        assert_eq!(
            surface.tiles[0].pixels[..],
            vec![9, 9, 9, 9, 7, 7, 7, 7, 9, 9, 9, 9, 7, 7, 7, 7]
        );
        remote.visibility = Some(vec![]);
        let retained = surface.tiles[0].clone();
        surface.update(&remote, &frame(3, 2));
        assert!(Arc::ptr_eq(&retained, &surface.tiles[0]));
    }

    #[test]
    fn client_origin_is_absolute_and_unchanged_tiles_are_shared() {
        let mut remote = window();
        remote.size = (4, 4);
        remote.style = 0x00c0_0000;
        remote.client_offset = (2, 2);
        remote.client_size = (2, 2);
        assert_eq!(
            content(&remote),
            Rect {
                left: 2,
                top: 2,
                right: 4,
                bottom: 4
            }
        );
        let mut surface = Surface::default();
        surface.update(&remote, &frame(1, 1));
        let retained = surface.tiles[0].clone();
        surface.update(&remote, &frame(2, 1));
        assert!(Arc::ptr_eq(&retained, &surface.tiles[0]));
    }

    #[test]
    fn missing_visibility_and_offscreen_pixels_stay_blank() {
        let mut remote = window();
        remote.offset = (-1, -1);
        remote.visible_offset = remote.offset;
        remote.visibility = None;
        let mut surface = Surface::default();
        surface.update(&remote, &frame(1, 9));
        assert!(surface.tiles[0].pixels.iter().all(|p| *p == 0));
        remote.visibility = Some(vec![Rect {
            left: 0,
            top: 0,
            right: 2,
            bottom: 2,
        }]);
        surface.update(&remote, &frame(2, 9));
        assert_eq!(
            surface.tiles[0].pixels[..],
            vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 9, 9, 9, 9]
        );
    }
}
