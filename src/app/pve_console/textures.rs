use crate::app::ui::desktop::{padded_bgra, paint_tile, retire_images, tile_bounds};
use gpui::{Bounds, Pixels, RenderImage, Window, point, size};
use rustterm::pve::console::Tile;
use std::sync::{Arc, Weak};

#[derive(Default)]
pub(super) struct Textures(Vec<Texture>);

struct Texture {
    source: Weak<Vec<u8>>,
    region: Bounds<u16>,
    image: Arc<RenderImage>,
}

impl Texture {
    fn new(tile: &Tile) -> Option<Self> {
        let region = Bounds::new(point(tile.x, tile.y), size(tile.width, tile.height));
        let stride = usize::from(tile.width) * 4;
        let buffer = padded_bgra(region.size, |y, pixels| {
            let start = usize::from(y) * stride;
            pixels.extend_from_slice(&tile.bgra[start..start + stride]);
        })?;
        Some(Self {
            source: Arc::downgrade(&tile.bgra),
            region,
            image: Arc::new(RenderImage::new([image::Frame::new(buffer)])),
        })
    }
}

impl Textures {
    pub(super) fn clear(&mut self, window: &Window) {
        self.update(&[], window);
    }

    pub(super) fn update(&mut self, tiles: &[Tile], window: &Window) {
        retire_images(window, self.replace(tiles));
    }

    fn replace(&mut self, tiles: &[Tile]) -> Vec<Arc<RenderImage>> {
        let mut retired = Vec::new();
        for (index, tile) in tiles.iter().enumerate() {
            if let Some(old) = self.0.get(index)
                && std::ptr::eq(old.source.as_ptr(), Arc::as_ptr(&tile.bgra))
            {
                continue;
            }
            let Some(texture) = Texture::new(tile) else {
                retired.extend(self.0.drain(index..).map(|t| t.image));
                return retired;
            };
            if let Some(old) = self.0.get_mut(index) {
                retired.push(std::mem::replace(old, texture).image);
            } else {
                self.0.push(texture);
            }
        }
        retired.extend(self.0.drain(tiles.len()..).map(|t| t.image));
        retired
    }

    pub(super) fn paint(&self, area: Bounds<Pixels>, dimensions: (u16, u16), window: &mut Window) {
        let scale = window.scale_factor();
        for texture in &self.0 {
            let core = tile_bounds(texture.region, area, dimensions, scale);
            if core.is_empty() {
                continue;
            }
            let _ = paint_tile(window, core, texture.region.size, texture.image.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_replaced_or_removed_textures_retire_across_skipped_frames() {
        let mut textures = Textures::default();
        let mut tiles = [0, 1].map(|x| Tile {
            x,
            y: 0,
            width: 1,
            height: 1,
            bgra: Arc::new(vec![1, 2, 3, 255]),
        });
        assert!(textures.replace(&tiles).is_empty());
        let original = textures.0[0].image.clone();
        let unchanged = textures.0[1].image.clone();
        assert!(textures.replace(&tiles).is_empty());
        Arc::make_mut(&mut tiles[0].bgra)[0] = 4;
        Arc::make_mut(&mut tiles[0].bgra)[1] = 5;
        let retired = textures.replace(&tiles);
        assert_eq!(retired.len(), 1);
        assert!(Arc::ptr_eq(&retired[0], &original));
        assert!(Arc::ptr_eq(&textures.0[1].image, &unchanged));
        assert_eq!(
            textures.0[0].image.as_bytes(0).unwrap(),
            [4, 5, 3, 255].repeat(9)
        );
        assert!(Arc::ptr_eq(&textures.replace(&tiles[..1])[0], &unchanged));
        assert_eq!(textures.replace(&[]).len(), 1);
        assert!(textures.replace(&[]).is_empty());
    }
}
