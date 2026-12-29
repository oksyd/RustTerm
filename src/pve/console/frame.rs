use std::sync::Arc;

// Leave one texel at each edge for the renderer's sampling gutter.
const EDGE: u16 = 254;

#[derive(Clone)]
pub struct Tile {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    pub bgra: Arc<Vec<u8>>,
}

/// A complete snapshot. Skipping a publication never loses earlier damage.
#[derive(Clone)]
pub struct Frame {
    pub width: u16,
    pub height: u16,
    pub tiles: Vec<Tile>,
}

impl Frame {
    pub(super) fn new(width: u16, height: u16) -> Result<Self, &'static str> {
        let pixels = usize::from(width) * usize::from(height);
        if !(1..=8_294_400).contains(&pixels) || width.max(height) > 8192 {
            return Err("pve-console-invalid-display");
        }
        let mut tiles = Vec::new();
        for y in (0..height).step_by(usize::from(EDGE)) {
            for x in (0..width).step_by(usize::from(EDGE)) {
                let width = EDGE.min(width - x);
                let height = EDGE.min(height - y);
                let bgra = [0, 0, 0, 255].repeat(usize::from(width) * usize::from(height));
                tiles.push(Tile {
                    x,
                    y,
                    width,
                    height,
                    bgra: Arc::new(bgra),
                });
            }
        }
        Ok(Self {
            width,
            height,
            tiles,
        })
    }

    pub(super) fn update(
        &mut self,
        x: u16,
        y: u16,
        width: u16,
        height: u16,
        source: &[u8],
    ) -> Result<(), &'static str> {
        let row_bytes = usize::from(width) * 4;
        if x > self.width
            || width > self.width - x
            || y > self.height
            || height > self.height - y
            || row_bytes == 0
            || height == 0
            || row_bytes * usize::from(height) != source.len()
        {
            return Err("pve-console-invalid-display");
        }
        let columns = self.width.div_ceil(EDGE);
        let right = x + width;
        let bottom = y + height;
        for row in y / EDGE..bottom.div_ceil(EDGE) {
            for column in x / EDGE..right.div_ceil(EDGE) {
                let tile = &mut self.tiles[usize::from(row * columns + column)];
                let left = tile.x.max(x);
                let top = tile.y.max(y);
                let end = (tile.x + tile.width).min(right);
                let last = (tile.y + tile.height).min(bottom);
                let offset = usize::from(top - y) * row_bytes + usize::from(left - x) * 4;
                tile.write(
                    left - tile.x,
                    top - tile.y,
                    end - left,
                    last - top,
                    &source[offset..],
                    row_bytes,
                );
            }
        }
        Ok(())
    }
}

impl Tile {
    fn write(&mut self, x: u16, y: u16, width: u16, height: u16, source: &[u8], stride: usize) {
        let bytes = usize::from(width) * 4;
        let rows = source
            .chunks(stride)
            .take(usize::from(height))
            .map(|row| &row[..bytes]);
        let pitch = usize::from(self.width) * 4;
        let offset = usize::from(y) * pitch + usize::from(x) * 4;
        // A full refresh can repeat a published tile. Ignore the unused X
        // channel, just as we do when converting incoming rows to opaque BGRA.
        let shared = Arc::strong_count(&self.bgra) > 1;
        if shared
            && self.bgra[offset..]
                .chunks(pitch)
                .zip(rows.clone())
                .all(|(dest, src)| {
                    dest[..bytes]
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .zip(src.as_chunks::<4>().0)
                        .all(|(a, b)| a[..3] == b[..3])
                })
        {
            return;
        }
        // A complete replacement need not copy the published pixels first.
        if width == self.width && height == self.height && shared {
            let mut pixels = Vec::with_capacity(self.bgra.len());
            for row in rows {
                pixels.extend_from_slice(row);
            }
            make_opaque(&mut pixels);
            self.bgra = Arc::new(pixels);
        } else {
            let pixels = Arc::make_mut(&mut self.bgra);
            for (dest, row) in pixels[offset..].chunks_mut(pitch).zip(rows) {
                dest[..bytes].copy_from_slice(row);
                make_opaque(&mut dest[..bytes]);
            }
        }
    }
}

fn make_opaque(bytes: &mut [u8]) {
    for pixel in bytes.as_chunks_mut::<4>().0 {
        pixel[3] = 255;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_damage_shares_unchanged_storage_with_the_published_frame() {
        let published = Frame::new(1024, 768).unwrap();
        let mut next = published.clone();
        next.update(40, 10, 1, 1, &[1, 2, 3, 0]).unwrap();
        let copied: usize = next
            .tiles
            .iter()
            .zip(&published.tiles)
            .filter(|(a, b)| !Arc::ptr_eq(&a.bgra, &b.bgra))
            .map(|(tile, _)| tile.bgra.len())
            .sum();
        assert!(
            copied <= 256 * 256 * 4,
            "copied {copied} bytes for one pixel"
        );
        let start = (10 * usize::from(EDGE) + 40) * 4;
        assert_eq!(&published.tiles[0].bgra[start..start + 4], &[0, 0, 0, 255]);
        assert_eq!(&next.tiles[0].bgra[start..start + 4], &[1, 2, 3, 255]);
    }

    #[test]
    fn repeated_xrgb_damage_does_not_invalidate_published_textures() {
        let mut frame = Frame::new(EDGE + 1, 3).unwrap();
        let mut pixels = [1, 2, 3, 0].repeat(usize::from(EDGE + 1) * 3);
        frame.update(0, 0, EDGE + 1, 3, &pixels).unwrap();
        let published = frame.clone();
        pixels[3] = 42;
        frame.update(0, 0, EDGE + 1, 3, &pixels).unwrap();
        frame.update(EDGE - 1, 2, 2, 1, &pixels[..8]).unwrap();
        assert!(
            published
                .tiles
                .iter()
                .zip(&frame.tiles)
                .all(|(a, b)| Arc::ptr_eq(&a.bgra, &b.bgra))
        );
        pixels[usize::from(EDGE) * 4] = 99;
        frame.update(0, 0, EDGE + 1, 3, &pixels).unwrap();
        assert!(Arc::ptr_eq(&frame.tiles[0].bgra, &published.tiles[0].bgra));
        assert_eq!(&frame.tiles[1].bgra[..4], &[99, 2, 3, 255]);
        assert_eq!(&published.tiles[1].bgra[..4], &[1, 2, 3, 255]);
    }

    #[test]
    fn damage_crossing_four_tiles_uses_source_stride_and_preserves_skipped_updates() {
        let mut frame = Frame::new(EDGE + 2, EDGE + 1).unwrap();
        frame.update(0, 0, 1, 1, &[12; 4]).unwrap();
        let previous = frame.clone();
        let pixels: Vec<_> = (1..=6).flat_map(|n| [n, 0, 1, 0]).collect();
        frame.update(EDGE - 1, EDGE - 1, 3, 2, &pixels).unwrap();
        let [a, b, c, d] = frame.tiles.as_slice() else {
            panic!("unexpected tile layout")
        };
        assert_eq!(&a.bgra[..4], &[12, 12, 12, 255]);
        assert_eq!(&a.bgra[a.bgra.len() - 4..], &[1, 0, 1, 255]);
        assert_eq!(&b.bgra[b.bgra.len() - 8..], &[2, 0, 1, 255, 3, 0, 1, 255]);
        assert_eq!(&c.bgra[c.bgra.len() - 4..], &[4, 0, 1, 255]);
        assert_eq!(d.bgra.as_slice(), &[5, 0, 1, 255, 6, 0, 1, 255]);
        assert_eq!(
            previous.tiles[3].bgra.as_slice(),
            &[0, 0, 0, 255, 0, 0, 0, 255]
        );
    }

    #[test]
    fn damage_preserves_other_rows_and_makes_xrgb_opaque() {
        let mut frame = Frame::new(3, 2).unwrap();
        frame.update(1, 0, 1, 2, &[1, 2, 3, 0, 4, 5, 6, 0]).unwrap();
        assert_eq!(&frame.tiles[0].bgra[4..8], &[1, 2, 3, 255]);
        assert_eq!(&frame.tiles[0].bgra[16..20], &[4, 5, 6, 255]);
        assert_eq!(&frame.tiles[0].bgra[8..12], &[0, 0, 0, 255]);
    }

    #[test]
    fn invalid_dimensions_and_damage_are_rejected_before_writing() {
        assert!(Frame::new(0, 4).is_err());
        assert!(Frame::new(8192, 8192).is_err());
        let mut frame = Frame::new(2, 2).unwrap();
        let before = frame.tiles[0].bgra.clone();
        assert!(frame.update(1, 1, 2, 1, &[0; 8]).is_err());
        assert!(frame.update(0, 0, 2, 2, &[0; 4]).is_err());
        assert_eq!(frame.tiles[0].bgra, before);
    }
}
