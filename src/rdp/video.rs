#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(super) use linux::create;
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

    // Both backends deliver a contiguous NV12 image in coded dimensions.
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

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    #[ignore = "requires Windows DXVA or a Linux GStreamer VA-API/NVDEC H.264 decoder"]
    fn hardware_decodes_an_idr_and_its_dependent_picture() {
        use rustrdp::{Avc420Output, Limits};
        // OpenH264 Baseline Annex B, 128x128. The second picture changes
        // only the upper left square and references the first one.
        let idr: &[u8] = &[
            0, 0, 1, 0x67, 0x42, 0xd0, 0x0b, 0x8c, 0x68, 0x20, 0x44, 0x80, 0x78, 0x44, 0x23, 0x50,
            0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80, 0, 0, 0, 1, 0x65, 0xb8, 0x00, 0x04, 0x09, 0xff,
            0xff, 0xf8, 0x22, 0x8a, 0x00, 0x04, 0xfc, 0x70, 0x00, 0x10, 0x2b, 0x8e, 0x00, 0x02,
            0x07, 0xd2, 0x72, 0x72, 0x72, 0x72, 0x72, 0x72, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d,
            0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7,
            0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75,
            0xd7, 0x5d, 0x75, 0x25, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x80,
        ];
        let predicted: &[u8] = &[
            0, 0, 1, 0x61, 0xe0, 0x00, 0x7e, 0x40, 0x9f, 0x37, 0xff, 0xfc, 0x11, 0x45, 0x00, 0x01,
            0x02, 0x6f, 0x1c, 0x00, 0x04, 0x0a, 0xe3, 0x80, 0x00, 0x81, 0xf6, 0x27, 0x9c, 0xf7,
            0x9f, 0x83, 0x78,
        ];
        let mut decoder = create(Limits::default()).unwrap();
        let mut pixels = Vec::new();
        for (bits, corner) in [(idr, 108u8), (predicted, 200u8)] {
            assert!(matches!(
                decoder.decode(bits.into(), &mut pixels),
                Avc420Output::Picture(128, 128)
            ));
            assert_eq!(pixels.len(), 128 * 128 * 3 / 2);
            assert!(pixels[0].abs_diff(corner) <= 3);
            assert!(pixels[64 * 128 + 64].abs_diff(108) <= 3);
            assert!(pixels[128 * 128].abs_diff(90) <= 3);
            assert!(pixels[128 * 128 + 64 * 64].abs_diff(176) <= 3);
        }
    }
}
