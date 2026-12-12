//! MS-RDPEGDI 3.1.1.1.5 and 3.2.5.1.3.1. Draws targeting the desktop hold
//! immutable snapshots until the complete orders update has passed validation.
use super::{Arc, BTreeMap, Error, Image, Limits, Reader, Result};
const ENTRIES: u16 = 100;
const SCREEN: u16 = u16::MAX;

fn kilobytes(limits: Limits, depth: u16) -> u16 {
    let pixels = limits.max_bitmap_bytes.min(10 * 1024 * 1024) / 4;
    (pixels * usize::from(depth.div_ceil(8)) / 1024) as u16
}

pub(crate) fn offscreen_capability(depth: u16, limits: Limits) -> [u8; 8] {
    let kb = kilobytes(limits, depth);
    let mut caps = [0u8; 8];
    if kb > 0 {
        caps[0] = 1;
        caps[4..6].copy_from_slice(&kb.to_le_bytes());
        caps[6..8].copy_from_slice(&ENTRIES.to_le_bytes());
    }
    caps
}

#[derive(Default)]
pub(super) struct Surfaces {
    selected: Option<u16>,
    entries: BTreeMap<u16, Arc<Image>>,
}

impl Surfaces {
    pub(super) fn get(&self, id: u16) -> Result<&Arc<Image>> {
        self.entries
            .get(&id)
            .ok_or(Error::Invalid("offscreen bitmap ID"))
    }
    pub(super) fn dimensions(&self, width: u16, height: u16) -> Result<(u16, u16)> {
        let Some(id) = self.selected else {
            return Ok((width, height));
        };
        let image = self.get(id)?;
        Ok((image.width as u16, image.height as u16))
    }
    pub(super) fn target(&mut self, remaining: &mut usize) -> Result<Option<&mut Image>> {
        let Some(id) = self.selected else {
            return Ok(None);
        };
        let image = self
            .entries
            .get_mut(&id)
            .ok_or(Error::Invalid("offscreen bitmap ID"))?;
        if Arc::strong_count(image) > 1 {
            *remaining = remaining
                .checked_sub(image.pixels.len())
                .ok_or(Error::Limit("offscreen snapshots"))?;
        }
        Ok(Some(Arc::make_mut(image)))
    }
    pub(super) fn alternate(
        &mut self,
        r: &mut Reader<'_>,
        kind: u8,
        limits: Limits,
        depth: u16,
        remaining: &mut usize,
    ) -> Result<()> {
        match kind {
            0 => {
                let id = r.u16_le()?;
                self.selected = if id == SCREEN {
                    None
                } else {
                    self.get(id)?;
                    Some(id)
                };
                Ok(())
            }
            1 => {
                let capacity =
                    usize::from(kilobytes(limits, depth)) * 1024 / usize::from(depth.div_ceil(8));
                self.create(r, capacity, remaining)
            }
            _ => Err(Error::Unsupported("alternate secondary drawing order")),
        }
    }
    fn create(&mut self, r: &mut Reader<'_>, capacity: usize, remaining: &mut usize) -> Result<()> {
        let flags = r.u16_le()?;
        let id = flags & 0x7fff;
        let width = usize::from(r.u16_le()?);
        let height = usize::from(r.u16_le()?);
        if id >= ENTRIES || width == 0 || height == 0 {
            return Err(Error::Invalid("offscreen bitmap"));
        }
        if flags & 0x8000 != 0 {
            let n = r.u16_le()?;
            if n > ENTRIES {
                return Err(Error::Limit("offscreen deletion list"));
            }
            for _ in 0..n {
                let remove = r.u16_le()?;
                if remove >= ENTRIES {
                    return Err(Error::Invalid("offscreen delete ID"));
                }
                self.entries.remove(&remove);
            }
        }
        let used = self
            .entries
            .iter()
            .filter(|(slot, _)| **slot != id)
            .map(|(_, image)| image.pixels.len())
            .sum::<usize>();
        let count = width * height;
        if count > capacity.saturating_sub(used) {
            return Err(Error::Limit("offscreen bitmap cache"));
        }
        *remaining = remaining
            .checked_sub(count)
            .ok_or(Error::Limit("offscreen allocations"))?;
        self.entries.insert(
            id,
            Arc::new(Image {
                key: None,
                width,
                height,
                pixels: vec![[0, 0, 0, 255]; count],
            }),
        );
        Ok(())
    }
}
