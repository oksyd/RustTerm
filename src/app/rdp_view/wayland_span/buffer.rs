use super::{Rect, State};
use anyhow::{Context as _, Result, ensure};
use memmap2::MmapMut;
use rustix::fs::{MemfdFlags, memfd_create};
use rustterm::rdp::{RdpFrame, RdpTile};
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
    tiles: Vec<Weak<RdpTile>>,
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
        self.tiles.resize_with(frame.tiles.len(), Weak::new);
        for (cached, tile) in self.tiles.iter_mut().zip(&frame.tiles) {
            if !std::ptr::eq(cached.as_ptr(), Arc::as_ptr(tile)) {
                copy_overlap(rect, tile, &mut self.pixels)?;
                *cached = Arc::downgrade(tile);
            }
        }
        Ok(())
    }
}
fn changed_regions(
    output: Rect,
    cached: &mut Vec<Weak<RdpTile>>,
    submitted: &[u8],
    next: &[Arc<RdpTile>],
) -> Result<Vec<Rect>> {
    let mut damage = Vec::new();
    cached.resize_with(next.len(), Weak::new);
    for (old, tile) in cached.iter_mut().zip(next) {
        if std::ptr::eq(old.as_ptr(), Arc::as_ptr(tile)) {
            continue;
        }
        // A replaced tile can straddle two outputs, or return to its original
        // pixels after a skipped frame. Inspect only the part this screen owns.
        if let Some(crop) = Crop::new(output, tile, submitted.len())?
            && crop
                .rows()
                .any(|(src, dst)| tile.pixels[src] != submitted[dst])
        {
            damage.push(crop.local);
        } else {
            *old = Arc::downgrade(tile);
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
    fn new([l, t, r, b]: Rect, tile: &RdpTile, dest_len: usize) -> Result<Option<Self>> {
        let (tx, ty, w, h) = (
            i32::from(tile.x),
            i32::from(tile.y),
            i32::from(tile.width),
            i32::from(tile.height),
        );
        let (left, right, top, bottom) = (l.max(tx), r.min(tx + w), t.max(ty), b.min(ty + h));
        if left >= right || top >= bottom {
            return Ok(None);
        }
        let target_stride = (r - l) as usize * 4;
        let source_stride = w as usize * 4;
        ensure!(
            dest_len == target_stride * (b - t) as usize
                && tile.pixels.len() == source_stride * h as usize,
            "invalid RDP tile storage"
        );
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
}

fn copy_overlap(output: Rect, tile: &RdpTile, dest: &mut [u8]) -> Result<()> {
    if let Some(crop) = Crop::new(output, tile, dest.len())? {
        for (src, dst) in crop.rows() {
            dest[dst].copy_from_slice(&tile.pixels[src]);
        }
    }
    Ok(())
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
                pixels: [a, b, c].into_iter().flat_map(|value| [value; 4]).collect(),
            })
        };
        let old = tile(1, 7, 7);
        let mut cached = vec![Arc::downgrade(&old)];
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
            cached[0].as_ptr(),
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
            cached[0].as_ptr(),
            Arc::as_ptr(&across_the_seam)
        ));
    }

    #[test]
    fn shared_tile_is_cropped_to_each_screen_with_the_source_stride() {
        let tile = RdpTile {
            x: 1,
            y: 1,
            width: 3,
            height: 2,
            pixels: (1..=6).flat_map(|n| [n; 4]).collect(),
        };
        let mut left = [0u8; 24];
        let mut right = [0u8; 24];
        copy_overlap([0, 0, 2, 3], &tile, &mut left).unwrap();
        copy_overlap([2, 0, 4, 3], &tile, &mut right).unwrap();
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
