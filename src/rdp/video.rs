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

use rustrdp::graphics::Damage;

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

    /// # Safety
    /// The mapping must remain readable and immutable through this call, with
    /// all visible samples initialized. Padding need not be initialized.
    #[cfg(any(windows, target_os = "linux"))]
    unsafe fn read_mapping(
        self,
        data: *const u8,
        len: usize,
        regions: Option<&[Damage]>,
        pixels: &mut Vec<u8>,
    ) -> Option<rustrdp::Avc420Output> {
        if data.is_null() || self.bytes != len || len > isize::MAX as usize {
            return None;
        }
        // The validated aperture and masks bound each span to one visible row.
        self.planar(
            |span| unsafe { std::slice::from_raw_parts(data.add(span.start), span.len()) },
            regions,
            pixels,
        )
    }

    #[cfg(any(windows, test))]
    fn with_pitch(self, pitch: i32, bytes: u32) -> Option<Self> {
        let pitch = u16::try_from(pitch).ok()?;
        if usize::from(pitch) < self.stride {
            return None;
        }
        let height = u16::try_from(self.luma / self.stride).ok()?;
        let mapped = Self::new((pitch, height), self.aperture)?;
        (mapped.bytes() == bytes as usize).then_some(mapped)
    }

    // Read directly from mapped NV12. Keep I420 offsets stable across pictures.
    // A chroma sample covers a 2x2 block even at an odd mask edge.
    fn planar<'a>(
        self,
        read: impl Fn(std::ops::Range<usize>) -> &'a [u8],
        regions: Option<&[Damage]>,
        pixels: &mut Vec<u8>,
    ) -> Option<rustrdp::Avc420Output> {
        let (width, height) = self.visible();
        let full = Damage {
            x: 0,
            y: 0,
            width,
            height,
        };
        let regions = regions.unwrap_or(std::slice::from_ref(&full));
        let [x, y, w, h] = self.aperture.map(usize::from);
        pixels.resize(w * h + w * h / 2, 0);
        let (luma, uv) = pixels.split_at_mut(w * h);
        let (u, v) = uv.split_at_mut(w * h / 4);
        for rect in regions {
            let left = usize::from(rect.x);
            let top = usize::from(rect.y);
            let right = left + usize::from(rect.width);
            let bottom = top + usize::from(rect.height);
            if right > w || bottom > h || left >= right || top >= bottom {
                return None;
            }
            for row in top..bottom {
                let src = (y + row) * self.stride + x;
                luma[row * w + left..row * w + right]
                    .copy_from_slice(read(src + left..src + right));
            }
            let cols = left / 2..right.div_ceil(2);
            for row in top / 2..bottom.div_ceil(2) {
                let src = self.luma + (y / 2 + row) * self.stride + x;
                let pairs = read(src + 2 * cols.start..src + 2 * cols.end)
                    .as_chunks::<2>()
                    .0;
                let start = row * (w / 2) + cols.start;
                let dst = start..start + cols.len();
                for ((u, v), &[cb, cr]) in u[dst.clone()].iter_mut().zip(&mut v[dst]).zip(pairs) {
                    *u = cb;
                    *v = cr;
                }
            }
        }
        Some(rustrdp::Avc420Output::Picture(width, height))
    }
}

#[cfg(any(windows, test))]
struct DxgiOutput {
    frame: FrameLayout,
    contiguous_only: bool,
}

#[cfg(any(windows, test))]
impl DxgiOutput {
    fn new(frame: FrameLayout) -> Self {
        Self {
            frame,
            contiguous_only: false,
        }
    }

    fn mapping(&mut self) -> Option<&mut Self> {
        (!self.contiguous_only).then_some(self)
    }

    fn validate_mapping(
        &mut self,
        pitch: i32,
        bytes: u32,
        starts_at_base: bool,
    ) -> Option<FrameLayout> {
        // A successful lock with hidden padding would otherwise force a
        // second GPU readback on every frame. Never cache a successful pitch.
        let layout = self
            .frame
            .with_pitch(pitch, bytes)
            .filter(|_| starts_at_base);
        self.contiguous_only = layout.is_none();
        layout
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mapped_nv12_converts_the_visible_aperture_without_staging() {
        let mut output = Vec::new();
        for aperture in [
            [0, 0, 130, 16],
            [0, 0, 128, 14],
            [2, 4, 70, 6],
            [0, 0, 2, 2],
        ] {
            let layout = FrameLayout::new((130, 16), aperture).unwrap();
            let pixels: Vec<_> = (0..layout.bytes()).map(|n| (n % 251) as u8).collect();
            let [x, y, w, h] = aperture.map(usize::from);
            let mut expected = Vec::new();
            for row in y..y + h {
                let start = row * layout.stride + x;
                expected.extend_from_slice(&pixels[start..start + w]);
            }
            for channel in 0..2 {
                for row in y / 2..(y + h) / 2 {
                    let start = layout.luma + row * layout.stride + x;
                    expected.extend(pixels[start + channel..start + w].iter().step_by(2));
                }
            }
            layout
                .planar(|span| &pixels[span], None, &mut output)
                .unwrap();
            assert_eq!(output, expected);
        }
    }

    #[test]
    fn dxgi_rechecks_each_lock_but_skips_hidden_padding_until_the_format_changes() {
        let frame = FrameLayout::new((8, 6), [0, 0, 8, 6]).unwrap();
        let mut output = DxgiOutput::new(frame);
        let mut locks = 0;
        let mut lock = |output: &mut DxgiOutput, sizes: Option<(i32, u32)>| {
            let eligible = output.mapping()?;
            locks += 1;
            let (pitch, bytes) = sizes?;
            eligible.validate_mapping(pitch, bytes, true)
        };

        // A failed lock says nothing about the next sample's layout.
        assert!(lock(&mut output, None).is_none());
        assert_eq!(lock(&mut output, Some((12, 108))).unwrap().bytes(), 108);
        // Extra storage can hide padding between the planes. Use the checked
        // contiguous copy for this and all further samples of this format.
        assert!(lock(&mut output, Some((12, 144))).is_none());
        assert!(lock(&mut output, Some((12, 144))).is_none());
        output = DxgiOutput::new(frame);
        assert_eq!(lock(&mut output, Some((8, 72))).unwrap().bytes(), 72);
        assert_eq!(locks, 4);
    }

    #[test]
    fn pitched_nv12_reads_only_visible_samples_inside_the_masks() {
        let layout = FrameLayout::new((8, 6), [2, 2, 4, 2]).unwrap();
        let src: Vec<u8> = (0..108).collect(); // 12-byte pitch, including four bytes of padding.
        assert!(layout.with_pitch(-12, 108).is_none());
        assert!(layout.with_pitch(12, 107).is_none());
        assert!(layout.with_pitch(6, 54).is_none());
        let layout = layout.with_pitch(12, 108).unwrap();
        let mut pixels = vec![250; 12];
        let masks = [
            Damage {
                x: 1,
                y: 1,
                width: 1,
                height: 1,
            },
            Damage {
                x: 3,
                y: 0,
                width: 1,
                height: 1,
            },
        ];
        let reads = std::cell::Cell::new(0);
        layout
            .planar(
                |span| {
                    reads.update(|count| count + span.len());
                    &src[span]
                },
                Some(&masks),
                &mut pixels,
            )
            .unwrap();
        assert_eq!(
            pixels,
            [250, 250, 250, 29, 250, 39, 250, 250, 86, 88, 87, 89]
        );
        assert_eq!(reads.get(), 6);
    }

    #[test]
    fn dxgi_padding_and_display_aperture_do_not_move_the_chroma_or_visible_rows() {
        let layout = FrameLayout::new((8, 6), [2, 2, 4, 2]).unwrap();
        let data: Vec<u8> = (0..48).chain(100..124).collect();
        assert_eq!(layout.bytes(), data.len());
        assert_eq!(layout.visible(), (4, 2));
        let mut output = Vec::new();
        layout
            .planar(|span| &data[span], None, &mut output)
            .unwrap();
        assert_eq!(output, [18, 19, 20, 21, 26, 27, 28, 29, 110, 112, 111, 113]);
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
