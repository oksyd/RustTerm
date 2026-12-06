#[cfg(windows)]
mod media_foundation;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) use windows::create;

#[derive(Clone, Copy)]
struct FrameLayout {
    stride: usize,
    luma: usize,
    bytes: usize,
    aperture: [u16; 4],
}

impl FrameLayout {
    fn new((width, height): (u16, u16), aperture: [u16; 4]) -> Option<Self> {
        let [x, y, w, h] = aperture;
        if w == 0
            || h == 0
            || [width, height, x, y, w, h]
                .iter()
                .any(|n| !n.is_multiple_of(2))
            || x.checked_add(w)? > width
            || y.checked_add(h)? > height
        {
            return None;
        }
        let stride = usize::from(width);
        let luma = stride.checked_mul(usize::from(height))?;
        Some(Self {
            stride,
            luma,
            bytes: luma.checked_add(luma / 2)?,
            aperture,
        })
    }

    fn bytes(self) -> usize {
        self.bytes
    }

    fn visible(self) -> (u16, u16) {
        (self.aperture[2], self.aperture[3])
    }

    // IMF2DBuffer delivers a contiguous NV12 image in coded dimensions.
    // Remove the coded margins and split only chroma. Preserve luma in place.
    fn planar(self, pixels: &mut Vec<u8>, scratch: &mut Vec<u8>) {
        let [x, y, w, h] = self.aperture.map(usize::from);
        let visible_luma = w * h;
        scratch.clear();
        for row in y / 2..(y + h) / 2 {
            let start = self.luma + row * self.stride + x;
            scratch.extend_from_slice(&pixels[start..start + w]);
        }
        if y != 0 || x != 0 || w != self.stride {
            for row in 0..h {
                let start = (y + row) * self.stride + x;
                pixels.copy_within(start..start + w, row * w);
            }
        }
        pixels.truncate(visible_luma + visible_luma / 2);
        let (u, v) = pixels[visible_luma..].split_at_mut(visible_luma / 4);
        for ((u, v), &[cb, cr]) in u.iter_mut().zip(v).zip(scratch.as_chunks::<2>().0) {
            *u = cb;
            *v = cr;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dxgi_padding_and_display_aperture_do_not_move_the_chroma_or_visible_rows() {
        let layout = FrameLayout::new((8, 6), [2, 2, 4, 2]).unwrap();
        let mut data: Vec<u8> = (0..48).chain(100..124).collect();
        assert_eq!(layout.bytes(), data.len());
        assert_eq!(layout.visible(), (4, 2));
        layout.planar(&mut data, &mut Vec::new());
        assert_eq!(data, [18, 19, 20, 21, 26, 27, 28, 29, 110, 112, 111, 113]);
        assert!(FrameLayout::new((8, 6), [2, 2, 8, 2]).is_none());
        assert!(FrameLayout::new((8, 6), [1, 0, 4, 2]).is_none());
    }
}
