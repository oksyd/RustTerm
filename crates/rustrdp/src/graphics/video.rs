use super::{BTreeMap, Damage, Error, Graphics, Result};
use crate::channels::video::{Frame, Geometry, Update};

/// Keep the authoritative desktop intact while video is visible. Changing
/// geometry, occlusion or stopping a presentation restores the latest desktop.
#[derive(Default)]
pub(super) struct Layers {
    pub pixels: Option<Vec<u8>>,
    geometry: BTreeMap<u64, Geometry>,
    frames: BTreeMap<u8, Frame>,
    pub origin: (u16, u16),
}

impl Layers {
    fn update(&mut self, update: Update) -> Result<bool> {
        Ok(match update {
            Update::Reset => {
                self.geometry.clear();
                self.frames.clear();
                self.pixels.is_some()
            }
            Update::Frame(id, frame) => {
                let visible = self.geometry.contains_key(&frame.mapping);
                self.frames.insert(id, frame);
                visible
            }
            Update::Stop(id) => self
                .frames
                .remove(&id)
                .is_some_and(|f| self.geometry.contains_key(&f.mapping)),
            Update::Geometry(id, geometry) => {
                if let Some(geometry) = geometry {
                    if self.geometry.len() >= 64 && !self.geometry.contains_key(&id) {
                        return Err(Error::Limit("video geometry count"));
                    }
                    self.geometry.insert(id, geometry);
                } else {
                    self.geometry.remove(&id);
                }
                self.frames.values().any(|frame| frame.mapping == id)
            }
        })
    }

    fn areas(&self, width: u16, height: u16) -> Vec<Damage> {
        self.frames
            .values()
            .filter_map(|frame| {
                let g = self.geometry.get(&frame.mapping)?;
                let x = g.x + i64::from(self.origin.0);
                let y = g.y + i64::from(self.origin.1);
                let right = (x + g.width).min(i64::from(width));
                let bottom = (y + g.height).min(i64::from(height));
                let (x, y) = (x.max(0), y.max(0));
                (right > x && bottom > y).then_some(Damage {
                    x: x as u16,
                    y: y as u16,
                    width: (right - x) as u16,
                    height: (bottom - y) as u16,
                })
            })
            .collect()
    }

    pub fn compose(&mut self, desktop: &[u8], width: u16, damage: &[Damage]) {
        let Some(target) = &mut self.pixels else {
            return;
        };
        for area in damage {
            let left = usize::from(area.x);
            let right = left + usize::from(area.width);
            for y in area.y..area.y + area.height {
                let offset = usize::from(y) * usize::from(width);
                let span = (offset + left) * 4..(offset + right) * 4;
                target[span.clone()].copy_from_slice(&desktop[span]);
            }
            for frame in self.frames.values() {
                if let Some(g) = self.geometry.get(&frame.mapping) {
                    paint(target, width, *area, self.origin, g, frame);
                }
            }
        }
    }
}

fn paint(
    target: &mut [u8],
    stride: u16,
    area: Damage,
    origin: (u16, u16),
    g: &Geometry,
    frame: &Frame,
) {
    let x = g.x + i64::from(origin.0);
    let y = g.y + i64::from(origin.1);
    let left = (i64::from(area.x) - x).max(0);
    let top = (i64::from(area.y) - y).max(0);
    let right = (i64::from(area.x + area.width) - x).min(g.width);
    let bottom = (i64::from(area.y + area.height) - y).min(g.height);
    if left >= right || top >= bottom {
        return;
    }
    let full = [[left, top, right, bottom]];
    let clips = if g.clips.is_empty() {
        &full[..]
    } else {
        &g.clips
    };
    for &[l, t, r, b] in clips {
        let (start, end) = (l.max(left), r.min(right));
        if start >= end {
            continue;
        }
        for row in t.max(top)..b.min(bottom) {
            let dst = ((y + row) * i64::from(stride) + x + start) as usize * 4;
            let src = (row * i64::from(frame.height) / g.height) * i64::from(frame.width);
            let out = &mut target[dst..dst + (end - start) as usize * 4];
            if g.width == i64::from(frame.width) {
                let offset = (src + start) as usize * 4;
                out.copy_from_slice(&frame.pixels[offset..offset + out.len()]);
            } else {
                for (column, pixel) in (start..end).zip(out.as_chunks_mut::<4>().0) {
                    let pos = (src + column * i64::from(frame.width) / g.width) as usize * 4;
                    pixel.copy_from_slice(&frame.pixels[pos..pos + 4]);
                }
            }
        }
    }
}

impl Graphics {
    pub(crate) fn video_update(&mut self, update: Update) -> Result<bool> {
        let old = self.video.areas(self.width, self.height);
        if !self.video.update(update)? {
            return Ok(false);
        }
        let current = self.video.areas(self.width, self.height);
        self.restore_pointer();
        if current.is_empty() {
            self.video.pixels = None;
        } else if self.video.pixels.is_none() {
            self.video.pixels = Some(self.pixels.clone());
        }
        for area in old.into_iter().chain(current) {
            self.damage.add(area);
        }
        self.draw_layers();
        Ok(!self.damage.regions().is_empty())
    }

    pub(crate) fn video_origin(&mut self, origin: (u16, u16)) {
        self.video.origin = origin;
    }
}
