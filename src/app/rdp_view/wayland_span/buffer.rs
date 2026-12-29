use super::{Rect, State};
use anyhow::{Context as _, Result, ensure};
use memmap2::MmapMut;
use rustix::fs::{MemfdFlags, memfd_create};
use rustrdp::graphics::Damage;
use rustterm::rdp::{RdpFrame, RdpTile, TileBase};
use std::{
    fs::File,
    os::fd::AsFd,
    sync::{Arc, Weak},
};
use wayland_client::{
    QueueHandle,
    protocol::{
        wl_buffer::WlBuffer,
        wl_shm::{self, WlShm},
    },
};

pub(super) struct Slot {
    pub buffer: WlBuffer,
    pub busy: bool,
    pixels: MmapMut,
    tiles: Vec<CachedTile>,
}

// Each wl_buffer has its own pixel history. Damage is relative to the last
// submitted buffer, while writes are relative to the slot being reused.
#[derive(Default)]
struct CachedTile {
    source: Weak<RdpTile>,
    base: TileBase,
}

impl From<&Arc<RdpTile>> for CachedTile {
    fn from(tile: &Arc<RdpTile>) -> Self {
        Self {
            source: Arc::downgrade(tile),
            base: tile.pixels.texture_base(),
        }
    }
}

fn changed_tiles<'a>(
    cached: &'a mut Vec<CachedTile>,
    next: &'a [Arc<RdpTile>],
) -> impl Iterator<Item = (&'a mut CachedTile, &'a Arc<RdpTile>)> {
    cached.resize_with(next.len(), CachedTile::default);
    cached
        .iter_mut()
        .zip(next)
        .filter(|(old, tile)| !std::ptr::eq(old.source.as_ptr(), Arc::as_ptr(tile)))
}

impl Slot {
    #[cfg(test)]
    pub(super) fn first_pixel(&self) -> &[u8] {
        &self.pixels[..4]
    }
    pub fn new(
        shm: &WlShm,
        rect: Rect,
        key: (usize, usize),
        qh: &QueueHandle<State>,
    ) -> Result<Self> {
        let [l, t, r, b] = rect;
        let (w, h) = (r - l, b - t);
        let stride = w.checked_mul(4).context("invalid display stride")?;
        let bytes = stride
            .checked_mul(h)
            .filter(|&n| n > 0)
            .context("invalid display buffer size")?;
        let file = File::from(memfd_create(c"rustterm-rdp-output", MemfdFlags::CLOEXEC)?);
        file.set_len(bytes as u64)?;
        // SAFETY: This anonymous file has a fixed length. Only this client writes to it,
        // and only while the compositor has released its wl_buffer.
        let pixels = unsafe { MmapMut::map_mut(&file)? };
        let pool = shm.create_pool(file.as_fd(), bytes, qh, ());
        let buffer = pool.create_buffer(0, w, h, stride, wl_shm::Format::Xrgb8888, qh, key);
        pool.destroy();
        Ok(Self {
            buffer,
            busy: false,
            pixels,
            tiles: Vec::new(),
        })
    }
    pub fn damage(&mut self, output: Rect, frame: &RdpFrame) -> Result<Vec<Rect>> {
        changed_regions(output, &mut self.tiles, &self.pixels, &frame.tiles)
    }
    pub fn populate(&mut self, rect: Rect, frame: &RdpFrame) -> Result<()> {
        for (old, tile) in changed_tiles(&mut self.tiles, &frame.tiles) {
            if let Some(area) = old.base.comparison_area(tile)
                && let Some(crop) = Crop::new(rect, tile, area, self.pixels.len())?
            {
                crop.copy(tile, &mut self.pixels);
            }
            *old = tile.into();
        }
        Ok(())
    }
}

fn changed_regions(
    output: Rect,
    cached: &mut Vec<CachedTile>,
    submitted: &[u8],
    next: &[Arc<RdpTile>],
) -> Result<Vec<Rect>> {
    let mut damage = Vec::new();
    for (old, tile) in changed_tiles(cached, next) {
        // A replaced tile can straddle two outputs, or return to its original
        // pixels after a skipped frame. Inspect only the part this screen owns.
        if let Some(area) = old.base.comparison_area(tile)
            && let Some(crop) = Crop::new(output, tile, area, submitted.len())?
            && crop
                .rows()
                .any(|(src, dst)| !tile.pixels.matches_row(src.start, &submitted[dst]))
        {
            damage.push(crop.local);
        } else {
            *old = tile.into();
        }
    }
    Ok(damage)
}

struct Crop {
    local: Rect,
    source: usize,
    source_stride: usize,
    target_stride: usize,
}

impl Crop {
    fn new(
        [l, t, r, b]: Rect,
        tile: &RdpTile,
        area: Damage,
        dest_len: usize,
    ) -> Result<Option<Self>> {
        let (x, y) = (i32::from(area.x), i32::from(area.y));
        let (left, right) = (l.max(x), r.min(x + i32::from(area.width)));
        let (top, bottom) = (t.max(y), b.min(y + i32::from(area.height)));
        if left >= right || top >= bottom {
            return Ok(None);
        }
        let target_stride = (r - l) as usize * 4;
        let source_stride = usize::from(tile.width) * 4;
        ensure!(
            dest_len == target_stride * (b - t) as usize
                && tile.pixels.len() == source_stride * usize::from(tile.height),
            "invalid RDP tile storage"
        );
        let (tx, ty) = (i32::from(tile.x), i32::from(tile.y));
        Ok(Some(Self {
            local: [left - l, top - t, right - l, bottom - t],
            source: (top - ty) as usize * source_stride + (left - tx) as usize * 4,
            source_stride,
            target_stride,
        }))
    }

    fn rows(&self) -> impl Iterator<Item = (std::ops::Range<usize>, std::ops::Range<usize>)> {
        let [l, t, r, b] = self.local;
        let bytes = (r - l) as usize * 4;
        (t..b).map(move |row| {
            let src = self.source + (row - t) as usize * self.source_stride;
            let dst = row as usize * self.target_stride + l as usize * 4;
            (src..src + bytes, dst..dst + bytes)
        })
    }

    fn copy(&self, tile: &RdpTile, dest: &mut [u8]) {
        for (src, dst) in self.rows() {
            let mut offset = dst.start;
            tile.pixels.for_each_row_part(src, |part| {
                let end = offset + part.len();
                dest[offset..end].copy_from_slice(part);
                offset = end;
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damage_uses_only_changed_pixels_from_the_submitted_outputs_crop() {
        let output = [2, 1, 5, 2];
        let submitted = [7; 12];
        let tile = |a, b, c| {
            Arc::new(RdpTile {
                x: 1,
                y: 1,
                width: 3,
                height: 1,
                pixels: [a, b, c]
                    .into_iter()
                    .flat_map(|value| [value; 4])
                    .collect::<Vec<_>>()
                    .into(),
            })
        };
        let old = tile(1, 7, 7);
        let mut cached = vec![CachedTile::from(&old)];
        let across_the_seam = tile(2, 7, 7);
        assert!(
            changed_regions(
                output,
                &mut cached,
                &submitted,
                std::slice::from_ref(&across_the_seam)
            )
            .unwrap()
            .is_empty()
        );
        assert!(std::ptr::eq(
            cached[0].source.as_ptr(),
            Arc::as_ptr(&across_the_seam)
        ));
        let visible_change = tile(2, 7, 8);
        assert_eq!(
            changed_regions(output, &mut cached, &submitted, &[visible_change]).unwrap(),
            [[0, 0, 2, 1]]
        );
        // The displayed slot still holds the previous pixels until a new
        // buffer is actually submitted; a failed/deferred submission can retry.
        assert!(std::ptr::eq(
            cached[0].source.as_ptr(),
            Arc::as_ptr(&across_the_seam)
        ));
    }

    #[test]
    fn sparse_update_crossing_the_seam_only_copies_the_visible_patch() {
        let tile = RdpTile {
            x: 5,
            y: 6,
            width: 8,
            height: 6,
            pixels: (0..48).flat_map(|n| [n; 4]).collect::<Vec<_>>().into(),
        };
        let patch = Damage {
            x: 7,
            y: 8,
            width: 4,
            height: 2,
        };
        let mut right = [0u8; 4 * 6 * 4];
        let crop = Crop::new([9, 6, 13, 12], &tile, patch, right.len())
            .unwrap()
            .unwrap();
        assert_eq!(crop.local, [0, 2, 2, 4]);
        crop.copy(&tile, &mut right);
        let mut expected = [0u8; 4 * 6 * 4];
        expected[32..40].copy_from_slice(&tile.pixels[80..88]);
        expected[48..56].copy_from_slice(&tile.pixels[112..120]);
        assert_eq!(right, expected);
    }

    #[test]
    fn shared_tile_is_cropped_to_each_screen_with_the_source_stride() {
        let tile = RdpTile {
            x: 1,
            y: 1,
            width: 3,
            height: 2,
            pixels: (1..=6).flat_map(|n| [n; 4]).collect::<Vec<_>>().into(),
        };
        let mut left = [0u8; 24];
        let mut right = [0u8; 24];
        let full = TileBase::default().comparison_area(&tile).unwrap();
        for (output, dest) in [([0, 0, 2, 3], &mut left), ([2, 0, 4, 3], &mut right)] {
            Crop::new(output, &tile, full, dest.len())
                .unwrap()
                .unwrap()
                .copy(&tile, dest);
        }
        assert_eq!(
            left.as_chunks::<4>()
                .0
                .iter()
                .map(|p| p[0])
                .collect::<Vec<_>>(),
            [0, 0, 0, 1, 0, 4]
        );
        assert_eq!(
            right
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| p[0])
                .collect::<Vec<_>>(),
            [0, 0, 2, 3, 5, 6]
        );
    }
}
