//! A packed desktop tile plus a bounded set of replacement rectangles. An update
//! always reads from the completed framebuffer, never from a chain of deltas.
use std::{
    borrow::Cow,
    ops::{Deref, DerefMut, Range},
    sync::{Arc, OnceLock, Weak},
};

use super::{Damage, RdpTile, enclosing, region_rows};

#[derive(Clone, Debug, Default)]
pub struct TilePixels {
    base: Arc<Vec<u8>>,
    patch: Option<Arc<Patch>>,
}

#[derive(Debug)]
struct Patch {
    stride: usize,
    regions: Regions,
    bytes: Vec<u8>,
    contiguous: OnceLock<Vec<u8>>,
}

// Keep the common single edit allocation-free and cap work per scanline.
// Rectangles are disjoint, in left-to-right order, so several replacements
// on one row can be streamed directly to a texture.
#[derive(Debug, Clone, Copy)]
pub(super) struct Regions {
    rects: [Damage; 4],
    count: usize,
}

fn pixel_count(rect: Damage) -> usize {
    usize::from(rect.width) * usize::from(rect.height)
}

// A patch has both a packed snapshot and a texture with a one-pixel border.
// Join nearby edits when the saved borders pay for copying the gap.
fn transfer_pixels(rect: Damage) -> usize {
    pixel_count(rect) + (usize::from(rect.width) + 2) * (usize::from(rect.height) + 2)
}

impl Regions {
    pub(super) fn new(rect: Damage) -> Self {
        Self {
            rects: [rect; 4],
            count: 1,
        }
    }

    pub(super) fn as_slice(&self) -> &[Damage] {
        &self.rects[..self.count]
    }

    pub(super) fn add(&mut self, mut rect: Damage) {
        while let Some(i) = self.as_slice().iter().position(|&prior| {
            let union = enclosing(prior, rect);
            let overlaps =
                union.width < prior.width + rect.width && union.height < prior.height + rect.height;
            overlaps || transfer_pixels(union) <= transfer_pixels(prior) + transfer_pixels(rect)
        }) {
            rect = enclosing(self.rects[i], rect);
            self.count -= 1;
            self.rects[i] = self.rects[self.count];
        }
        if self.count == self.rects.len() {
            *self = Self::new(self.rects.into_iter().fold(rect, enclosing));
        } else {
            self.rects[self.count] = rect;
            self.count += 1;
            self.rects[..self.count].sort_unstable_by_key(|r| (r.x, r.y));
        }
    }

    fn contains(&self, other: &Self) -> bool {
        other
            .as_slice()
            .iter()
            .all(|&a| self.as_slice().iter().any(|&b| enclosing(a, b) == b))
    }
}

impl Patch {
    fn parts(&self) -> impl Iterator<Item = (Damage, &[u8])> {
        let mut remaining = self.bytes.as_slice();
        self.regions.as_slice().iter().map(move |&rect| {
            let (bytes, tail) = remaining.split_at(pixel_count(rect) * 4);
            remaining = tail;
            (rect, bytes)
        })
    }

    fn rows(&self) -> impl Iterator<Item = (usize, &[u8])> {
        self.parts().flat_map(move |(rect, bytes)| {
            let width = usize::from(rect.width) * 4;
            let start = usize::from(rect.y) * self.stride + usize::from(rect.x) * 4;
            bytes
                .chunks_exact(width)
                .enumerate()
                .map(move |(i, row)| (start + i * self.stride, row))
        })
    }

    fn matches(&self, other: &TilePixels) -> bool {
        self.rows()
            .all(|(start, row)| other.matches_row(start, row))
    }
}

/// Which pixels a retained texture was built from, without keeping them alive.
#[derive(Default)]
pub struct TileBase {
    pixels: Weak<Vec<u8>>,
    patch: Option<Regions>,
}

impl TileBase {
    /// Outside both patches the pixels share immutable storage. A different
    /// allocation, including after a resize, needs a full comparison.
    pub fn comparison_areas(&self, tile: &RdpTile) -> impl Iterator<Item = Damage> + use<> {
        let mut regions = self.patch;
        if !std::ptr::eq(self.pixels.as_ptr(), Arc::as_ptr(&tile.pixels.base)) {
            regions = Some(Regions::new(Damage {
                x: 0,
                y: 0,
                ..tile.bounds()
            }));
        } else if let Some(current) = &tile.pixels.patch {
            if let Some(areas) = &mut regions {
                for &area in current.regions.as_slice() {
                    areas.add(area);
                }
            } else {
                regions = Some(current.regions);
            }
        }
        let (x, y) = (tile.x, tile.y);
        regions
            .into_iter()
            .flat_map(move |r| r.rects.into_iter().take(r.count))
            .map(move |rect| Damage {
                x: x + rect.x,
                y: y + rect.y,
                ..rect
            })
    }

    pub fn comparison_area(&self, tile: &RdpTile) -> Option<Damage> {
        self.comparison_areas(tile).reduce(enclosing)
    }
}

impl TilePixels {
    pub fn texture_base(&self) -> TileBase {
        TileBase {
            pixels: Arc::downgrade(&self.base),
            patch: self.patch.as_ref().map(|patch| patch.regions),
        }
    }

    pub fn len(&self) -> usize {
        self.base.len()
    }

    pub fn is_empty(&self) -> bool {
        self.base.is_empty()
    }

    /// Packed data, if already available without copying the tile.
    pub fn packed(&self) -> Option<&[u8]> {
        match &self.patch {
            None => Some(&self.base),
            Some(patch) => patch.contiguous.get().map(Vec::as_slice),
        }
    }

    fn overlaps(&self, span: Range<usize>) -> impl Iterator<Item = (usize, &[u8])> {
        self.patch.iter().flat_map(move |patch| {
            let y = span.start / patch.stride;
            patch.parts().filter_map(move |(rect, bytes)| {
                let row = y.checked_sub(usize::from(rect.y))?;
                if row >= usize::from(rect.height) {
                    return None;
                }
                let width = usize::from(rect.width) * 4;
                let x = y * patch.stride + usize::from(rect.x) * 4;
                let left = span.start.max(x);
                let right = span.end.min(x + width);
                if left >= right {
                    return None;
                }
                let src = row * width + (left - x);
                Some((left - span.start, &bytes[src..src + (right - left)]))
            })
        })
    }

    /// Read bytes within one scanline. Only spans crossing replacement
    /// boundaries require a join.
    pub fn row(&self, span: Range<usize>) -> Cow<'_, [u8]> {
        let mut parts = self.overlaps(span.clone()).peekable();
        match parts.peek() {
            None => return Cow::Borrowed(&self.base[span]),
            Some((_, patch)) if patch.len() == span.len() => return Cow::Borrowed(patch),
            _ => {}
        }
        #[cfg(test)]
        super::COPIED_BYTES.update(|n| n + span.len());
        let mut bytes = self.base[span].to_vec();
        for (at, patch) in parts {
            bytes[at..at + patch.len()].copy_from_slice(patch);
        }
        Cow::Owned(bytes)
    }

    /// Stream one scanline directly into a destination without joining the
    /// base and replacement pixels into a temporary row.
    pub fn for_each_row_part(&self, span: Range<usize>, mut emit: impl FnMut(&[u8])) {
        let base = &self.base[span.clone()];
        let mut end = 0;
        for (at, patch) in self.overlaps(span) {
            if end < at {
                emit(&base[end..at]);
            }
            emit(patch);
            end = at + patch.len();
        }
        if end < base.len() {
            emit(&base[end..]);
        }
    }

    /// Compare a scanline without reconstructing even a partially covered row.
    pub fn matches_row(&self, offset: usize, expected: &[u8]) -> bool {
        #[cfg(test)]
        super::COMPARED_BYTES.update(|n| n + expected.len());
        let span = offset..offset + expected.len();
        if self.patch.is_none() {
            return &self.base[span] == expected;
        }
        let mut cursor = 0;
        let mut matches = true;
        self.for_each_row_part(span, |part| {
            let end = cursor + part.len();
            matches = matches && part == &expected[cursor..end];
            cursor = end;
        });
        matches
    }

    pub(super) fn writable(&mut self) -> Option<&mut [u8]> {
        if self.patch.is_none() {
            Arc::get_mut(&mut self.base).map(Vec::as_mut_slice)
        } else {
            None
        }
    }

    pub(super) fn updated(
        &self,
        tile: Damage,
        mut regions: Regions,
        desktop_width: u16,
        pixels: &[u8],
    ) -> Option<Self> {
        for rect in &mut regions.rects[..regions.count] {
            rect.x -= tile.x;
            rect.y -= tile.y;
        }
        if let Some(previous) = &self.patch {
            for &rect in previous.regions.as_slice() {
                regions.add(rect);
            }
        }
        // Recapture from the latest framebuffer, with no links to earlier patches.
        let bytes = regions
            .as_slice()
            .iter()
            .copied()
            .map(pixel_count)
            .sum::<usize>()
            * 4;
        if bytes + std::mem::size_of::<Patch>() > self.len() / 2 {
            return None;
        }
        let mut data = Vec::with_capacity(bytes);
        for &rect in regions.as_slice() {
            let region = Damage {
                x: tile.x + rect.x,
                y: tile.y + rect.y,
                ..rect
            };
            for row in region_rows(pixels, desktop_width, region) {
                data.extend_from_slice(row);
            }
        }
        #[cfg(test)]
        super::COPIED_BYTES.update(|n| n + data.len());
        Some(Self {
            base: self.base.clone(),
            patch: Some(Arc::new(Patch {
                stride: usize::from(tile.width) * 4,
                regions,
                bytes: data,
                contiguous: OnceLock::new(),
            })),
        })
    }
}

impl From<Vec<u8>> for TilePixels {
    fn from(bytes: Vec<u8>) -> Self {
        Self {
            base: Arc::new(bytes),
            patch: None,
        }
    }
}

// Contiguous consumers can still request a complete immutable BGRA image.
impl Deref for TilePixels {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        let Some(patch) = &self.patch else {
            return &self.base;
        };
        patch.contiguous.get_or_init(|| {
            let mut bytes = (*self.base).clone();
            for (start, row) in patch.rows() {
                bytes[start..start + row.len()].copy_from_slice(row);
            }
            bytes
        })
    }
}

impl DerefMut for TilePixels {
    fn deref_mut(&mut self) -> &mut [u8] {
        if self.patch.is_some() {
            *self = self.to_vec().into();
        }
        Arc::make_mut(&mut self.base).as_mut_slice()
    }
}

// The renderer compares skipped publications. Equality must not force a
// second full-size allocation for either snapshot.
impl PartialEq for TilePixels {
    fn eq(&self, other: &Self) -> bool {
        if self.len() != other.len() {
            return false;
        }
        let shared = Arc::ptr_eq(&self.base, &other.base);
        match (&self.patch, &other.patch) {
            (None, None) => self.base == other.base,
            (Some(a), Some(b)) if a.stride != b.stride => **self == **other,
            (Some(a), Some(b)) if shared => {
                if a.regions.as_slice() == b.regions.as_slice() {
                    return a.bytes == b.bytes;
                }
                // Successive patches grow to include all earlier changes.
                // Diverging snapshots must also check the pixels left behind.
                if a.regions.contains(&b.regions) {
                    a.matches(other)
                } else {
                    (b.regions.contains(&a.regions) || a.matches(other)) && b.matches(self)
                }
            }
            (Some(patch), None) if shared => patch.matches(other),
            (None, Some(_)) => other == self,
            (Some(patch), _) => (0..self.len())
                .step_by(patch.stride)
                .all(|offset| self.matches_row(offset, &other.row(offset..offset + patch.stride))),
        }
    }
}
