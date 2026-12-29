use super::{BTreeMap, Damage, DamageRegions, Error, Graphics, Result};
use crate::channels::video::{Frame, Geometry, Update};

/// Keep the authoritative desktop intact while video is visible. Changing
/// geometry, occlusion or stopping a presentation restores the latest desktop.
#[derive(Default)]
pub(super) struct Layers {
    pub pixels: Option<Vec<u8>>,
    geometry: BTreeMap<u64, Geometry>,
    frames: BTreeMap<u8, Frame>,
    pub origin: (u16, u16),
    #[cfg(test)]
    background_bytes: usize,
}

impl Layers {
    fn update(&mut self, update: Update, width: u16, height: u16) -> Result<DamageRegions> {
        let mut changed = DamageRegions::default();
        let mut mark = |mapping| {
            if let Some(area) = self.area(mapping, width, height) {
                changed.add(area);
            }
        };
        match update {
            Update::Reset => {
                for frame in self.frames.values() {
                    mark(frame.mapping);
                }
                self.geometry.clear();
                self.frames.clear();
            }
            Update::Frame(id, frame) => {
                if let Some(previous) = self.frames.get(&id)
                    && previous.mapping != frame.mapping
                {
                    mark(previous.mapping);
                }
                mark(frame.mapping);
                self.frames.insert(id, frame);
            }
            Update::Stop(id) => {
                if let Some(previous) = self.frames.get(&id) {
                    mark(previous.mapping);
                    self.frames.remove(&id);
                }
            }
            Update::Geometry(id, geometry) => {
                let active = self.frames.values().any(|frame| frame.mapping == id);
                if active {
                    mark(id);
                }
                if let Some(geometry) = geometry {
                    if self.geometry.len() >= 64 && !self.geometry.contains_key(&id) {
                        return Err(Error::Limit("video geometry count"));
                    }
                    self.geometry.insert(id, geometry);
                    if active && let Some(area) = self.area(id, width, height) {
                        changed.add(area);
                    }
                } else {
                    self.geometry.remove(&id);
                }
            }
        }
        Ok(changed)
    }

    fn area(&self, mapping: u64, width: u16, height: u16) -> Option<Damage> {
        let g = self.geometry.get(&mapping)?;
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
    }

    pub fn compose(&mut self, desktop: &[u8], width: u16, damage: &[Damage]) {
        let Some(target) = &mut self.pixels else {
            return;
        };
        for area in damage {
            // Video replaces all four bytes. A clip covering the whole area
            // hides the desktop and any presentations behind it.
            let first = self.frames.iter().rev().find_map(|(&id, frame)| {
                let g = self.geometry.get(&frame.mapping)?;
                covers(g, self.origin, *area).then_some(id)
            });
            if first.is_none() {
                let left = usize::from(area.x);
                let right = left + usize::from(area.width);
                for y in area.y..area.y + area.height {
                    let offset = usize::from(y) * usize::from(width);
                    let span = (offset + left) * 4..(offset + right) * 4;
                    #[cfg(test)]
                    {
                        self.background_bytes += span.len();
                    }
                    target[span.clone()].copy_from_slice(&desktop[span]);
                }
            }
            for (_, frame) in self.frames.range(first.unwrap_or(0)..) {
                if let Some(g) = self.geometry.get(&frame.mapping) {
                    paint(target, width, *area, self.origin, g, frame);
                }
            }
        }
    }
}

fn covers(g: &Geometry, origin: (u16, u16), area: Damage) -> bool {
    let left = i64::from(area.x) - g.x - i64::from(origin.0);
    let top = i64::from(area.y) - g.y - i64::from(origin.1);
    let right = left + i64::from(area.width);
    let bottom = top + i64::from(area.height);
    left >= 0
        && top >= 0
        && right <= g.width
        && bottom <= g.height
        && (g.clips.is_empty()
            || g.clips
                .iter()
                .any(|&[l, t, r, b]| l <= left && t <= top && r >= right && b >= bottom))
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
        let changed = self.video.update(update, self.width, self.height)?;
        if changed.regions().is_empty() {
            return Ok(false);
        }
        self.restore_pointer();
        if !self.video.frames.values().any(|frame| {
            self.video
                .area(frame.mapping, self.width, self.height)
                .is_some()
        }) {
            self.video.pixels = None;
        } else if self.video.pixels.is_none() {
            self.video.pixels = Some(self.pixels.clone());
        }
        self.video
            .compose(&self.pixels, self.width, changed.regions());
        for &area in changed.regions() {
            self.damage.add(area);
        }
        self.draw_pointer();
        Ok(true)
    }

    pub(crate) fn video_origin(&mut self, origin: (u16, u16)) {
        self.video.origin = origin;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(id: u8, color: u8) -> Update {
        Update::Frame(
            id,
            Frame {
                mapping: id.into(),
                width: 2,
                height: 1,
                pixels: vec![color; 8],
            },
        )
    }

    fn geometry(id: u64, x: i64, clips: Vec<[i64; 4]>) -> Update {
        Update::Geometry(
            id,
            Some(Geometry {
                x,
                y: 0,
                width: 2,
                height: 1,
                clips,
            }),
        )
    }

    #[test]
    fn updating_one_presentation_leaves_distant_video_and_covered_background_alone() {
        let mut desktop = Graphics::new(8, 1, crate::Limits::default()).unwrap();
        for update in [
            geometry(1, 0, vec![]),
            video(1, 5),
            geometry(2, 6, vec![]),
            video(2, 7),
        ] {
            desktop.video_update(update).unwrap();
        }
        desktop.clear_damage();
        desktop.video.background_bytes = 0;
        desktop.video_update(video(1, 9)).unwrap();
        assert_eq!(
            desktop.damage_regions(),
            &[Damage {
                x: 0,
                y: 0,
                width: 2,
                height: 1
            }]
        );
        assert_eq!(desktop.video.background_bytes, 0);
        assert_eq!(&desktop.pixels()[..8], &[9; 8]);
        assert_eq!(&desktop.pixels()[24..], &[7; 8]);
    }

    #[test]
    fn moving_and_stopping_clipped_video_reveals_the_latest_underlay() {
        let mut desktop = Graphics::new(4, 1, crate::Limits::default()).unwrap();
        desktop.video_origin((1, 0));
        for update in [
            video(1, 5),
            video(2, 7),
            geometry(1, -1, vec![]),
            geometry(2, -1, vec![[1, 0, 2, 1]]),
        ] {
            desktop.video_update(update).unwrap();
        }
        desktop.pixels.fill(3);
        desktop.draw_layers();
        assert_eq!(&desktop.pixels()[..4], &[5; 4]);
        assert_eq!(&desktop.pixels()[4..8], &[7; 4]);
        assert_eq!(&desktop.pixels()[8..], &[3; 8]);
        desktop.clear_damage();
        desktop
            .video_update(geometry(2, 1, vec![[0, 0, 1, 1]]))
            .unwrap();
        assert_eq!(&desktop.pixels()[..8], &[5; 8]);
        assert_eq!(&desktop.pixels()[8..], &[7, 7, 7, 7, 3, 3, 3, 3]);
        desktop.video_update(Update::Stop(2)).unwrap();
        assert_eq!(&desktop.pixels()[8..], &[3; 8]);
        desktop.video_update(Update::Reset).unwrap();
        assert_eq!(desktop.pixels(), &[3; 16]);
    }
}
