/// A rectangle containing framebuffer changes since the previous damage read.
///
/// Coordinates are top-left based and clipped to the current desktop. A damage
/// rectangle always has nonzero dimensions and may include unchanged pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Damage {
    /// Left edge in desktop pixels.
    pub x: u16,
    /// Top edge in desktop pixels.
    pub y: u16,
    /// Width in desktop pixels.
    pub width: u16,
    /// Height in desktop pixels.
    pub height: u16,
}

impl Damage {
    fn area(self) -> usize {
        usize::from(self.width) * usize::from(self.height)
    }

    fn union(self, other: Self) -> Self {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Self {
            x,
            y,
            width: (self.x + self.width).max(other.x + other.width) - x,
            height: (self.y + self.height).max(other.y + other.height) - y,
        }
    }
}

#[derive(Default)]
pub(crate) struct DamageRegions(Vec<Damage>);

impl DamageRegions {
    // Bounds local bookkeeping for frames with many small drawing orders.
    pub(crate) const MAX_RECTS: usize = 32;

    pub(super) fn desktop(width: u16, height: u16) -> Self {
        Self(vec![Damage {
            x: 0,
            y: 0,
            width,
            height,
        }])
    }

    pub(crate) fn regions(&self) -> &[Damage] {
        &self.0
    }

    pub(super) fn bounds(&self) -> Option<Damage> {
        self.0.iter().copied().reduce(Damage::union)
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }

    pub(crate) fn add(&mut self, mut rect: Damage) {
        if rect.area() == 0 {
            return;
        }
        self.0.retain(|&previous| {
            // Merge when the bounding box covers no more pixels than two copies.
            let bounds = previous.union(rect);
            if bounds.area() - previous.area() <= rect.area() {
                rect = bounds;
                false
            } else {
                true
            }
        });
        if self.0.len() == Self::MAX_RECTS
            && let Some(nearest) = self
                .0
                .iter_mut()
                .min_by_key(|previous| previous.union(rect).area() - previous.area())
        {
            *nearest = nearest.union(rect);
        } else {
            self.0.push(rect);
        }
    }
}
