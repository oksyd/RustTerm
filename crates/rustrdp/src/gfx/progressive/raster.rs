use super::{StoredTile, Surface};
use rayon_core::ThreadPool;
use std::cell::Cell;

const TILES_PER_JOB: usize = 8;

impl Surface {
    pub(super) fn raster_batch(&mut self, frame: u64) -> Option<Vec<&mut StoredTile>> {
        let count = self.masks.len();
        if count < TILES_PER_JOB * 2 {
            return None;
        }
        let (&first, _) = self.masks.first_key_value()?;
        let (&last, _) = self.masks.last_key_value()?;
        // The map orders by column, then row. Use direct lookups for sparse
        // masks rather than walking a large unrelated part of a cached desktop.
        let rows = usize::from(self.height.div_ceil(64));
        let span =
            usize::from(last.0 - first.0) * rows + usize::from(last.1) + 1 - usize::from(first.1);
        if self.tiles.len().min(span) > count * 16 {
            return None;
        }
        let mut batch = Vec::with_capacity(count.min(self.tiles.len()));
        let mut masks = self.masks.keys().peekable();
        for (position, tile) in self.tiles.range_mut(first..=last) {
            while masks.next_if(|&mask| mask < position).is_some() {}
            if masks.next_if_eq(&position).is_some() && tile.take_dirty(frame) {
                batch.push(tile);
            }
        }
        Some(batch)
    }
}

fn draw_chunk(tiles: &mut [&mut StoredTile], planes: &mut [Vec<i32>; 3], scratch: &mut Vec<i32>) {
    for tile in tiles {
        tile.render(planes, scratch);
    }
}

pub(super) fn draw(
    batch: &mut [&mut StoredTile],
    pool: &ThreadPool,
    planes: &mut [Vec<i32>; 3],
    scratch: &mut Vec<i32>,
) {
    let jobs = (batch.len() / TILES_PER_JOB).min(pool.current_num_threads().saturating_add(1));
    if jobs < 2 {
        draw_chunk(batch, planes, scratch);
        return;
    }
    let chunk = batch.len().div_ceil(jobs);
    let (local, remote) = batch.split_at_mut(chunk);
    pool.in_place_scope(|scope| {
        for tiles in remote.chunks_mut(chunk) {
            scope.spawn(move |_| {
                // Reuse inverse-transform buffers across bitmaps and sessions
                // on this worker. Each tile has a single owner until the join.
                thread_local! {
                    static BUFFERS: Cell<([Vec<i32>; 3], Vec<i32>)> = Cell::default();
                }
                BUFFERS.with(|cache| {
                    let (mut planes, mut scratch) = cache.take();
                    draw_chunk(tiles, &mut planes, &mut scratch);
                    cache.set((planes, scratch));
                });
            });
        }
        draw_chunk(local, planes, scratch);
    });
}
