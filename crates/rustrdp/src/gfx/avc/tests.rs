use super::*;
use openh264::{
    encoder::{Encoder, EncoderConfig, Profile},
    formats::YUVBuffer,
};
use std::cell::Cell;

thread_local! {
    pub(super) static CHROMA_CONVERSIONS: Cell<usize> = const { Cell::new(0) };
    pub(super) static AUXILIARY_MACROBLOCKS: Cell<usize> = const { Cell::new(0) };
}

struct PlanarFixture {
    planes: [Vec<u8>; 3],
    views: [Cell<usize>; 3],
}

impl PlanarFixture {
    fn new() -> Self {
        let mut planes = [
            vec![0xee; 40 * 32],
            vec![0xee; 24 * 16],
            vec![0xee; 28 * 16],
        ];
        for y in 0..32 {
            for x in 0..32 {
                planes[0][y * 40 + x] = ((17 * y + 3 * x) % 251) as u8;
            }
        }
        for y in 0..16 {
            for x in 0..16 {
                planes[1][y * 24 + x] = ((64 + 11 * y + 2 * x) % 251) as u8;
                planes[2][y * 28 + x] = ((128 + 5 * y + x) % 251) as u8;
            }
        }
        Self {
            planes,
            views: Default::default(),
        }
    }

    fn plane(&self, index: usize) -> &[u8] {
        self.views[index].set(self.views[index].get() + 1);
        &self.planes[index]
    }
}

impl YUVSource for PlanarFixture {
    fn dimensions(&self) -> (usize, usize) {
        (32, 32)
    }
    fn strides(&self) -> (usize, usize, usize) {
        (40, 24, 28)
    }
    fn y(&self) -> &[u8] {
        self.plane(0)
    }
    fn u(&self) -> &[u8] {
        self.plane(1)
    }
    fn v(&self) -> &[u8] {
        self.plane(2)
    }
}

fn bounds() -> Rect {
    Rect {
        left: 0,
        top: 0,
        right: 32,
        bottom: 32,
    }
}

fn stream(encoded: &[u8], rect: Rect) -> Vec<u8> {
    masked_stream(encoded, &[rect])
}

fn masked_stream(encoded: &[u8], rects: &[Rect]) -> Vec<u8> {
    let mut bytes = (rects.len() as u32).to_le_bytes().to_vec();
    for rect in rects {
        for edge in [rect.left, rect.top, rect.right, rect.bottom] {
            bytes.extend(edge.to_le_bytes());
        }
    }
    for _ in rects {
        bytes.extend([0, 100]);
    }
    bytes.extend(encoded);
    bytes
}

fn parameter_sets(encoded: &[u8]) -> Vec<u8> {
    openh264::nal_units(encoded)
        .filter(|nal| {
            let start = nal.iter().position(|byte| *byte != 0).unwrap() + 1;
            matches!(nal[start] & 0x1f, 7 | 8)
        })
        .flatten()
        .copied()
        .collect()
}

#[test]
fn avc444_auxiliary_views_follow_their_distinct_plane_layouts() {
    // MS-RDPEGFX 3.3.8.3.2/.3: v1 interleaves eight-row bands; v2
    // partitions full-frame rows and alternates the two chroma planes.
    type ChromaSample = (usize, usize, u8, u8);
    let cases: [(u8, &[ChromaSample]); 2] = [
        (
            2,
            &[
                (0, 1, 0, 136),
                (17, 1, 51, 187),
                (3, 2, 77, 134),
                (18, 17, 75, 211),
                (31, 31, 233, 118),
            ],
        ),
        (
            3,
            &[
                (1, 0, 0, 48),
                (31, 31, 70, 118),
                (0, 1, 64, 80),
                (2, 1, 128, 136),
                (16, 17, 160, 176),
                (18, 17, 172, 180),
            ],
        ),
    ];
    for (operation, samples) in cases {
        let fixture = PlanarFixture::new();
        let mut planes = [vec![77; 32 * 32], vec![101; 32 * 32], vec![151; 32 * 32]];
        combine(&mut planes, 32, &fixture, bounds(), operation).unwrap();
        for &(x, y, u, v) in samples {
            assert_eq!(
                (planes[1][y * 32 + x], planes[2][y * 32 + x]),
                (u, v),
                "operation {operation}, pixel ({x}, {y})"
            );
        }
        assert!(planes[0].iter().all(|value| *value == 77));
        assert_eq!(fixture.views.each_ref().map(Cell::get), [1, 1, 1]);
        for y in (0..32).step_by(2) {
            for x in (0..32).step_by(2) {
                assert_eq!((planes[1][y * 32 + x], planes[2][y * 32 + x]), (101, 151));
            }
        }
    }
}

#[test]
fn luma_reconstruction_preserves_pixels_outside_regions_and_honors_strides() {
    let fixture = PlanarFixture::new();
    let mut planes = [vec![250; 32 * 32], vec![251; 32 * 32], vec![252; 32 * 32]];
    let region = Rect {
        left: 17,
        top: 17,
        right: 18,
        bottom: 18,
    };
    combine(&mut planes, 32, &fixture, region, 1).unwrap();
    assert_eq!((planes[0][0], planes[1][0], planes[2][0]), (250, 251, 252));
    assert_eq!(
        (
            planes[0][16 * 32 + 16],
            planes[1][16 * 32 + 16],
            planes[2][16 * 32 + 16]
        ),
        (250, 168, 176)
    );
    assert_eq!(
        (
            planes[0][31 * 32 + 31],
            planes[1][31 * 32 + 31],
            planes[2][31 * 32 + 31]
        ),
        (250, 251, 252)
    );
    assert_eq!(planes[0][17 * 32 + 17], fixture.planes[0][17 * 40 + 17]);
    assert_eq!(planes[0][16 * 32 + 15], 250);
    assert_eq!(planes[0][15 * 32 + 16], 250);
}

#[test]
fn neighboring_main_view_does_not_replace_luma_needed_by_later_auxiliary_view() {
    let first = PlanarFixture::new();
    let mut second = PlanarFixture::new();
    second.planes[0].fill(250);
    let mut planes = [vec![0; 32 * 32], vec![128; 32 * 32], vec![128; 32 * 32]];
    let first_region = Rect {
        left: 2,
        top: 2,
        right: 4,
        bottom: 4,
    };
    let second_region = Rect {
        left: 6,
        top: 2,
        right: 8,
        bottom: 4,
    };
    combine(&mut planes, 32, &first, first_region, 1).unwrap();
    let previous_luma = planes[0][2 * 32 + 2];
    combine(&mut planes, 32, &second, second_region, 1).unwrap();
    combine(&mut planes, 32, &second, first_region, 3).unwrap();
    assert_eq!(planes[0][2 * 32 + 2], previous_luma);
    assert_eq!(planes[0][2 * 32 + 6], 250);
}

#[test]
fn main_view_keeps_each_chroma_sample_once_across_macroblock_boundaries() {
    let frame = PlanarFixture::new();
    let stride = 36;
    let mut planes = [
        vec![254; stride * 32],
        vec![254; stride * 32],
        vec![254; stride * 32],
    ];
    let rect = Rect {
        left: 15,
        top: 15,
        right: 19,
        bottom: 19,
    };
    combine(&mut planes, stride, &frame, rect, 1).unwrap();
    for y in 0..32 {
        for x in 0..stride {
            let pixel = y * stride + x;
            let y_value = if (15..19).contains(&x) && (15..19).contains(&y) {
                frame.planes[0][y * 40 + x]
            } else {
                254
            };
            // Auxiliary pictures supply the other three positions in each 2x2 block.
            let (u, v) =
                if (14..20).contains(&x) && (14..20).contains(&y) && x % 2 == 0 && y % 2 == 0 {
                    (
                        frame.planes[1][(y / 2) * 24 + x / 2],
                        frame.planes[2][(y / 2) * 28 + x / 2],
                    )
                } else {
                    (254, 254)
                };
            assert_eq!(
                (planes[0][pixel], planes[1][pixel], planes[2][pixel]),
                (y_value, u, v)
            );
        }
    }
    assert_eq!(frame.views.map(Cell::into_inner), [1, 1, 1]);
}

#[test]
fn desktop_color_conversion_uses_full_range_bt709() {
    for (y, u, v, expected) in [
        (0, 128, 128, [0, 0, 0]),
        (255, 128, 128, [255, 255, 255]),
        (54, 99, 255, [0, 0, 254]),
        (182, 30, 12, [0, 255, 0]),
        (18, 255, 116, [254, 0, 0]),
        (96, 90, 200, [25, 69, 209]),
    ] {
        assert_eq!(to_bgr(y, chroma_offsets(u, v)), expected);
    }
}

#[test]
fn avc420_uses_each_planes_stride_and_keeps_pixels_outside_the_region() {
    let frame = PlanarFixture::new();
    let width = 19;
    let rect = Rect {
        left: 7,
        top: 8,
        right: 14,
        bottom: 15,
    };
    let mut pixels = vec![[73; 4]; width * 17];
    paint_420(&frame, rect, pixels.as_flattened_mut(), width);
    for (index, pixel) in pixels.iter().enumerate() {
        let (x, y) = (index % width, index / width);
        if (7..14).contains(&x) && (8..15).contains(&y) {
            let y_sample = frame.planes[0][y * 40 + x];
            let u = frame.planes[1][(y / 2) * 24 + x / 2];
            let v = frame.planes[2][(y / 2) * 28 + x / 2];
            assert_eq!(pixel[..3], to_bgr(y_sample, chroma_offsets(u, v)));
            assert_eq!(pixel[3], 73);
        } else {
            assert_eq!(pixel, &[73; 4]);
        }
    }
    assert_eq!(frame.views.map(Cell::into_inner), [1, 1, 1]);
}

#[test]
fn uniform_chroma_scanlines_in_desktop_updates_share_their_color_transform() {
    let mut frame = PlanarFixture::new();
    let rect = Rect {
        left: 3,
        top: 1,
        right: 29,
        bottom: 11,
    };
    // Padding and samples outside the mask differ. Only visible samples matter.
    for y in 0..6 {
        frame.planes[1][y * 24 + 1..y * 24 + 15].fill(if y % 2 == 0 { 128 } else { 90 });
        frame.planes[2][y * 28 + 1..y * 28 + 15].fill(if y % 2 == 0 { 128 } else { 200 });
    }
    // V-only variation on one line and U-only variation on another.
    frame.planes[2][2 * 28 + 7] = 170;
    frame.planes[1][3 * 24 + 8] = 100;
    let mut expected = vec![[73; 4]; 32 * 12];
    for y in 1..11 {
        for x in 3..29 {
            let offsets = chroma_offsets(
                frame.planes[1][y / 2 * 24 + x / 2],
                frame.planes[2][y / 2 * 28 + x / 2],
            );
            expected[y * 32 + x][..3]
                .copy_from_slice(&to_bgr(frame.planes[0][y * 40 + x], offsets));
        }
    }
    let mut actual = vec![[73; 4]; 32 * 12];
    CHROMA_CONVERSIONS.set(0);
    paint_420(&frame, rect, actual.as_flattened_mut(), 32);
    assert_eq!(actual, expected);
    assert_eq!(CHROMA_CONVERSIONS.get(), 4 + 2 * 14);
}

#[test]
fn auxiliary_chroma_reverses_only_components_beyond_the_cutoff() {
    let rect = Rect {
        left: 0,
        top: 0,
        right: 1,
        bottom: 1,
    };
    for (du, dv, expected_u, expected_v) in [
        (-31i16, 29i16, 97, 128),
        (-30, 31, 128, 159),
        (30, -31, 128, 97),
        (31, -30, 159, 128),
    ] {
        // One differing neighbor makes the inverse filter change the sample by d.
        let plane = |d| vec![128, (128i16 - d) as u8, 128, 128];
        let planes = [vec![128; 4], plane(du), plane(dv)];
        let mut pixels = [0xa5; 16];
        paint_reconstructed::<true>(&planes, 2, rect, &mut pixels, 2);
        assert_eq!(
            pixels[..3],
            to_bgr(128, chroma_offsets(expected_u, expected_v)),
            "U delta {du}, V delta {dv}"
        );
        assert_eq!(&pixels[3..], &[0xa5; 13]);
    }
}

#[test]
fn auxiliary_quantization_does_not_tint_a_neutral_main_sample() {
    let mut encoder = Encoder::new().unwrap();
    let mut encode = |value, flag: u32| {
        let picture = YUVBuffer::from_vec(vec![value; 32 * 32 * 3 / 2], 32, 32);
        let mut wire = (flag << 30).to_le_bytes().to_vec();
        wire.extend(stream(
            &encoder.encode(&picture).unwrap().to_vec(),
            bounds(),
        ));
        wire
    };
    let main = encode(128, 1);
    let auxiliary = encode(124, 2);
    for codec in [14, 15] {
        let mut decoder = Avc::new(32, 32, Limits::default()).unwrap();
        let mut pixels = vec![0xa5; 32 * 32 * 4];
        decoder.decode(codec, &main, &mut pixels, 32, 32).unwrap();
        let original = pixels[..4].to_vec();
        decoder
            .decode(codec, &auxiliary, &mut pixels, 32, 32)
            .unwrap();
        assert_eq!(&pixels[..4], original, "codec {codec}");
        assert_ne!(
            &pixels[4..8],
            original,
            "neighbor receives auxiliary chroma"
        );
    }
}

#[test]
fn avc444_auxiliary_update_uses_the_last_main_colors_of_its_own_region() {
    let mut encoder = Encoder::new().unwrap();
    let mut decoders = [14, 15].map(|codec| {
        (
            codec,
            Avc::new(32, 32, Limits::default()).unwrap(),
            vec![0x93; 32 * 32 * 4],
        )
    });
    // Two distinct regions in the same macroblock, followed by an auxiliary
    // update of the first one. Only the second region receives the new color.
    for (operation, rect, y, chroma) in [
        (1u32, [2u16, 2, 4, 4], 100, 128),
        (1, [6, 2, 8, 4], 200, 160),
        (2, [2, 2, 4, 4], 128, 128),
    ] {
        let mut yuv = vec![y; 32 * 32];
        yuv.extend(vec![chroma; 16 * 16 * 2]);
        let encoded = encoder
            .encode(&YUVBuffer::from_vec(yuv, 32, 32))
            .unwrap()
            .to_vec();
        let mut wire = (operation << 30).to_le_bytes().to_vec();
        wire.extend(1u32.to_le_bytes());
        for edge in rect {
            wire.extend(edge.to_le_bytes());
        }
        wire.extend([0, 100]);
        wire.extend(encoded);
        for (codec, decoder, pixels) in &mut decoders {
            decoder.decode(*codec, &wire, pixels, 32, 32).unwrap();
        }
    }
    for (codec, _, pixels) in &decoders {
        for y in 2..4 {
            for x in 2..4 {
                let offset = (y * 32 + x) * 4;
                let pixel = &pixels[offset..offset + 4];
                assert!(
                    pixel[..3].iter().all(|value| value.abs_diff(100) <= 4),
                    "codec {codec}, pixel ({x}, {y}): {pixel:?}"
                );
                assert_eq!(pixel[3], 0x93);
            }
        }
    }
}

#[test]
fn avc420_decodes_a_real_idr_masks_damage_and_rejects_oversized_sps() {
    let mut yuv = vec![96; 32 * 32];
    yuv.extend_from_slice(&[90; 16 * 16]);
    yuv.extend_from_slice(&[200; 16 * 16]);
    let mut encoder = Encoder::new().unwrap();
    let encoded = encoder
        .encode(&YUVBuffer::from_vec(yuv, 32, 32))
        .unwrap()
        .to_vec();
    let limits = Limits {
        max_width: 32,
        max_height: 32,
        max_bitmap_bytes: 32 * 32 * 4,
        ..Limits::default()
    };
    validate_parameter_sets(&encoded, limits).unwrap();
    assert!(matches!(
        validate_parameter_sets(
            &encoded,
            Limits {
                max_width: 16,
                ..limits
            }
        ),
        Err(Error::Limit("H.264 picture dimensions"))
    ));
    assert!(matches!(
        validate_parameter_sets(
            &encoded,
            Limits {
                max_height: 16,
                ..limits
            }
        ),
        Err(Error::Limit("H.264 picture dimensions"))
    ));
    assert!(matches!(
        validate_parameter_sets(
            &encoded,
            Limits {
                max_bitmap_bytes: 32 * 32 * 4 - 1,
                ..limits
            }
        ),
        Err(Error::Limit("H.264 picture allocation"))
    ));

    let region = Rect {
        left: 5,
        top: 3,
        right: 28,
        bottom: 27,
    };
    let mut payload = 1u32.to_le_bytes().to_vec();
    for edge in [region.left, region.top, region.right, region.bottom] {
        payload.extend_from_slice(&edge.to_le_bytes());
    }
    payload.extend_from_slice(&[0, 100]);
    payload.extend_from_slice(&encoded);
    let mut pixels = vec![0xa5; 32 * 32 * 4];
    let mut decoder = Avc::new(32, 32, limits).unwrap();
    CHROMA_CONVERSIONS.set(0);
    assert_eq!(
        decoder.decode(11, &payload, &mut pixels, 32, 32).unwrap(),
        [region]
    );
    for y in 0..32 {
        for x in 0..32 {
            let pixel = &pixels[(y * 32 + x) * 4..(y * 32 + x + 1) * 4];
            if (5..28).contains(&x) && (3..27).contains(&y) {
                for (&actual, expected) in pixel[..3].iter().zip([25, 69, 209]) {
                    assert!(
                        actual.abs_diff(expected) <= 3,
                        "pixel ({x}, {y}): {pixel:?}"
                    );
                }
            } else {
                assert_eq!(pixel, [0xa5; 4]);
            }
            assert_eq!(pixel[3], 0xa5);
        }
    }
    assert_eq!(CHROMA_CONVERSIONS.get(), 13);
}

#[test]
fn fragmented_main_view_masks_use_their_chroma_samples_and_preserve_the_gaps() {
    let samples = (0..32 * 32 * 3 / 2)
        .map(|i| ((i * 13 + i / 32 * 7) % 251) as u8)
        .collect();
    let encoded = Encoder::new()
        .unwrap()
        .encode(&YUVBuffer::from_vec(samples, 32, 32))
        .unwrap()
        .to_vec();
    let strips: Vec<Rect> = (0..9)
        .map(|i| Rect {
            left: 1 + 3 * i,
            right: 2 + 3 * i,
            top: 1,
            bottom: 31,
        })
        .collect();
    let fragmented = masked_stream(&encoded, &strips);
    let mut expected = vec![0xa5; 32 * 32 * 4];
    Avc::new(32, 32, Limits::default())
        .unwrap()
        .decode(11, &stream(&encoded, bounds()), &mut expected, 32, 32)
        .unwrap();
    let headers = stream(&parameter_sets(&encoded), bounds());
    for (codec, paired) in [
        (11, false),
        (14, false),
        (15, false),
        (14, true),
        (15, true),
    ] {
        let mut wire = match (codec, paired) {
            (11, _) => Vec::new(),
            (_, true) => (fragmented.len() as u32).to_le_bytes().to_vec(),
            (_, false) => (1u32 << 30).to_le_bytes().to_vec(),
        };
        wire.extend(&fragmented);
        if paired {
            wire.extend(&headers);
        }
        let mut pixels = vec![0xa5; 32 * 32 * 4];
        let mut decoder = Avc::new(32, 32, Limits::default()).unwrap();
        let updated = decoder.decode(codec, &wire, &mut pixels, 32, 32).unwrap();
        assert_eq!(updated, strips);
        for (i, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
            let (x, y) = (i % 32, i / 32);
            let inside = (1..31).contains(&y) && x <= 25 && x % 3 == 1;
            assert_eq!(
                pixel,
                if inside {
                    &expected[i * 4..i * 4 + 4]
                } else {
                    &[0xa5; 4]
                }
            );
        }
    }

    // Five full masks still exceed the four-picture processing budget.
    let mut decoder = Avc::new(32, 32, Limits::default()).unwrap();
    let mut pixels = vec![0; 32 * 32 * 4];
    let full = masked_stream(&encoded, &[bounds(); 5]);
    let mut chroma = (2u32 << 30).to_le_bytes().to_vec();
    chroma.extend(&full);
    let main = stream(&encoded, bounds());
    let mut paired = (main.len() as u32).to_le_bytes().to_vec();
    paired.extend(main);
    paired.extend(&full);
    for (codec, wire) in [(11, full), (14, chroma), (15, paired)] {
        assert_eq!(
            decoder.decode(codec, &wire, &mut pixels, 32, 32),
            Err(Error::Limit("H.264 region reconstruction"))
        );
    }
}

#[test]
fn fragmented_auxiliary_updates_reconstruct_shared_macroblocks_once_with_exact_masks() {
    let mut encoder = Encoder::new().unwrap();
    let mut encode = |seed| {
        let samples = (0..32 * 32 * 3 / 2)
            .map(|i| ((i * 7 + i / 32 * 19 + seed) % 251) as u8)
            .collect();
        encoder
            .encode(&YUVBuffer::from_vec(samples, 32, 32))
            .unwrap()
            .to_vec()
    };
    let main = stream(&encode(17), bounds());
    let main_only = [(1u32 << 30).to_le_bytes().as_slice(), &main].concat();
    let auxiliary = encode(81);
    let strips = [0, 1, 3, 4, 6, 8, 10, 12, 14].map(|x| Rect {
        left: x,
        right: x + 1,
        top: 1,
        bottom: 31,
    });
    let full = [
        (2u32 << 30).to_le_bytes().as_slice(),
        &stream(&auxiliary, bounds()),
    ]
    .concat();
    let localized = [17, 20, 29].map(|x| Rect {
        left: x,
        right: x + 1,
        top: 17,
        bottom: 31,
    });
    for codec in [14, 15] {
        let mut reference = Avc::new(32, 32, Limits::default()).unwrap();
        let mut before = vec![0xa5; 32 * 32 * 4];
        reference
            .decode(codec, &main_only, &mut before, 32, 32)
            .unwrap();
        let previous_planes = reference.planes.clone().unwrap();
        let mut after = before.clone();
        reference.decode(codec, &full, &mut after, 32, 32).unwrap();
        for (strips, blocks) in [(localized.as_slice(), 1), (strips.as_slice(), 2)] {
            let masked = masked_stream(&auxiliary, strips);
            for paired in [false, true] {
                let mut decoder = Avc::new(32, 32, Limits::default()).unwrap();
                let mut pixels = vec![0xa5; 32 * 32 * 4];
                let mut wire = if paired {
                    [(main.len() as u32).to_le_bytes().as_slice(), &main].concat()
                } else {
                    decoder
                        .decode(codec, &main_only, &mut pixels, 32, 32)
                        .unwrap();
                    (2u32 << 30).to_le_bytes().to_vec()
                };
                wire.extend(&masked);
                AUXILIARY_MACROBLOCKS.set(0);
                let damage = decoder.decode(codec, &wire, &mut pixels, 32, 32).unwrap();
                assert_eq!(&damage[usize::from(paired)..], strips);
                assert_eq!(AUXILIARY_MACROBLOCKS.get(), blocks);
                for (i, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
                    let (x, y) = (i % 32, i / 32);
                    let painted = strips.iter().any(|r| {
                        x == usize::from(r.left)
                            && (usize::from(r.top)..usize::from(r.bottom)).contains(&y)
                    });
                    let expected = if painted { &after } else { &before };
                    assert_eq!(pixel, &expected[i * 4..i * 4 + 4]);
                    let same_block = strips.iter().any(|r| {
                        x / 16 == usize::from(r.left) / 16
                            && (usize::from(r.top) / 16..usize::from(r.bottom).div_ceil(16))
                                .contains(&(y / 16))
                    });
                    let expected = if same_block {
                        reference.planes.as_ref().unwrap()
                    } else {
                        &previous_planes
                    };
                    for (actual, expected) in decoder.planes.as_ref().unwrap().iter().zip(expected)
                    {
                        assert_eq!(actual[i], expected[i]);
                    }
                }
            }
        }
    }
}

#[test]
fn only_decoded_pictures_damage_their_regions_and_the_audit_counts_empty_decodes() {
    let mut encoder = Encoder::new().unwrap();
    let encoded = encoder
        .encode(&YUVBuffer::from_vec(vec![128; 32 * 32 * 3 / 2], 32, 32))
        .unwrap()
        .to_vec();
    let headers = parameter_sets(&encoded);
    assert!(!headers.is_empty());
    let mut decoder = Avc::new(32, 32, Limits::default()).unwrap();
    let mut pixels = vec![0; 32 * 32 * 4];
    assert!(
        decoder
            .decode(11, &stream(&headers, bounds()), &mut pixels, 32, 32)
            .unwrap()
            .is_empty()
    );
    assert!(pixels.iter().all(|&byte| byte == 0));
    assert_eq!(
        decoder
            .decode(11, &stream(&encoded, bounds()), &mut pixels, 32, 32)
            .unwrap(),
        [bounds()]
    );
    assert!(pixels[0].abs_diff(128) <= 3);
    assert_eq!(pixels[3], 0);
    assert_eq!(decoder.take_audit(), (2, 1));
    assert_eq!(decoder.take_audit(), (0, 0));

    let left = Rect {
        right: 16,
        ..bounds()
    };
    let right = Rect {
        left: 16,
        ..bounds()
    };
    for codec in [14, 15] {
        for main_has_picture in [false, true] {
            let mut decoder = Avc::new(32, 32, Limits::default()).unwrap();
            pixels.fill(0x73);
            let (main, aux, updated) = if main_has_picture {
                (&encoded, &headers, left)
            } else {
                (&headers, &encoded, right)
            };
            let main = stream(main, left);
            let mut payload = (main.len() as u32).to_le_bytes().to_vec();
            payload.extend(main);
            payload.extend(stream(aux, right));
            assert_eq!(
                decoder
                    .decode(codec, &payload, &mut pixels, 32, 32)
                    .unwrap(),
                [updated]
            );
            for (i, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
                let x = (i % 32) as u16;
                if (updated.left..updated.right).contains(&x) {
                    // The chroma-only case has no prior main view and retains zero luma.
                    assert!(pixel[0].abs_diff(if main_has_picture { 128 } else { 0 }) <= 3);
                } else {
                    assert_eq!(pixel, &[0x73; 4]);
                }
                assert_eq!(pixel[3], 0x73);
            }
            assert_eq!(decoder.take_audit(), (2, 1));
        }
    }
}

#[test]
fn avc_incremental_frames_replace_the_old_window_position() {
    check_incremental_window_moves(Profile::Baseline);
}

#[test]
fn avc_main_profile_incremental_frames_replace_the_old_window_position() {
    check_incremental_window_moves(Profile::Main);
}

#[test]
fn avc_high_profile_incremental_frames_replace_the_old_window_position() {
    check_incremental_window_moves(Profile::High);
}

fn check_incremental_window_moves(profile: Profile) {
    let mut encoder = Encoder::with_api_config(
        OpenH264API::from_source(),
        EncoderConfig::new().profile(profile),
    )
    .unwrap();
    let mut decoders = [
        (
            11,
            Avc::new(64, 32, Limits::default()).unwrap(),
            vec![0; 64 * 32 * 4],
        ),
        (
            15,
            Avc::new(64, 32, Limits::default()).unwrap(),
            vec![0; 64 * 32 * 4],
        ),
    ];
    let mut mismatches = Vec::new();
    for (frame, left) in [0usize, 16, 32, 48].into_iter().enumerate() {
        let mut yuv = vec![24; 64 * 32];
        for y in 8..24 {
            yuv[y * 64 + left..y * 64 + left + 16].fill(224);
        }
        yuv.extend_from_slice(&[128; 32 * 16 * 2]);
        let encoded = encoder
            .encode(&YUVBuffer::from_vec(yuv, 64, 32))
            .unwrap()
            .to_vec();
        assert!(!encoded.is_empty());
        let region = if frame == 0 {
            Rect {
                left: 0,
                top: 0,
                right: 64,
                bottom: 32,
            }
        } else {
            Rect {
                left: (left - 16) as u16,
                top: 8,
                right: (left + 16) as u16,
                bottom: 24,
            }
        };
        let mut payload = 1u32.to_le_bytes().to_vec();
        for edge in [region.left, region.top, region.right, region.bottom] {
            payload.extend_from_slice(&edge.to_le_bytes());
        }
        payload.extend_from_slice(&[0, 100]);
        payload.extend_from_slice(&encoded);
        for (codec, decoder, pixels) in &mut decoders {
            let mut wire = Vec::new();
            if *codec == 15 {
                // AVC444v2 LC=1: the luma view is the only bitstream.
                wire.extend_from_slice(&0x4000_0000u32.to_le_bytes());
            }
            wire.extend_from_slice(&payload);
            decoder.decode(*codec, &wire, pixels, 64, 32).unwrap();
            // Inspect the entire movement trail, including regions excluded
            // from this update: a delayed picture leaves multiple old windows.
            for x in [8usize, 24, 40, 56] {
                let expected = if x == left + 8 { 224 } else { 24 };
                let actual = pixels[(16 * 64 + x) * 4];
                if actual.abs_diff(expected) > 8 {
                    mismatches.push((frame, *codec, x, actual, expected));
                }
            }
        }
    }
    assert!(
        mismatches.is_empty(),
        "{profile:?}: (frame, codec, x, actual, expected) {mismatches:?}"
    );
}

#[test]
fn avc444_main_and_auxiliary_pictures_stay_paired_for_all_profiles() {
    for profile in [Profile::Baseline, Profile::Main, Profile::High] {
        let mut encoder = Encoder::with_api_config(
            OpenH264API::from_source(),
            EncoderConfig::new().profile(profile),
        )
        .unwrap();
        let mut decoders = [15, 14].map(|codec| {
            (
                codec,
                Avc::new(64, 32, Limits::default()).unwrap(),
                vec![0; 64 * 32 * 4],
            )
        });
        let mut previous = 0;
        for (frame, left) in [0usize, 16, 32, 48, 32, 16, 0].into_iter().enumerate() {
            let rect = if frame == 0 {
                Rect {
                    left: 0,
                    top: 0,
                    right: 64,
                    bottom: 32,
                }
            } else {
                Rect {
                    left: left.min(previous) as u16,
                    top: 8,
                    right: (left.max(previous) + 16) as u16,
                    bottom: 24,
                }
            };
            let mut main = vec![24; 64 * 32];
            for y in 8..24 {
                main[y * 64 + left..y * 64 + left + 16].fill(224);
            }
            main.extend([128; 32 * 16 * 2]);
            let main = stream(
                &encoder
                    .encode(&YUVBuffer::from_vec(main, 64, 32))
                    .unwrap()
                    .to_vec(),
                rect,
            );
            // Both auxiliary layouts reconstruct neutral chroma from this
            // picture. Its luma is deliberately unlike the main view's image.
            let auxiliary = stream(
                &encoder
                    .encode(&YUVBuffer::from_vec(vec![128; 64 * 32 * 3 / 2], 64, 32))
                    .unwrap()
                    .to_vec(),
                rect,
            );
            for (codec, decoder, pixels) in &mut decoders {
                if frame % 2 == 0 {
                    let mut wire = (main.len() as u32).to_le_bytes().to_vec();
                    wire.extend(&main);
                    wire.extend(&auxiliary);
                    CHROMA_CONVERSIONS.set(0);
                    let updated = decoder.decode(*codec, &wire, pixels, 64, 32).unwrap();
                    assert_eq!(CHROMA_CONVERSIONS.get(), rect.width() * rect.height());
                    assert_eq!(updated, [rect]);
                } else {
                    // The same two views can also arrive in separate PDUs.
                    for (operation, bytes) in [(1u32, &main), (2, &auxiliary)] {
                        let mut wire = (operation << 30).to_le_bytes().to_vec();
                        wire.extend(bytes);
                        decoder.decode(*codec, &wire, pixels, 64, 32).unwrap();
                    }
                }
                for x in (0..64).step_by(16) {
                    let expected = if x == left { 224 } else { 24 };
                    let actual = pixels[(16 * 64 + x + 8) * 4];
                    assert!(
                        actual.abs_diff(expected) <= 8,
                        "{profile:?}, codec {codec}, frame {frame}, x={x}: {actual} != {expected}"
                    );
                }
            }
            previous = left;
        }
    }
}

#[test]
fn paired_views_match_separate_updates_at_mask_edges_and_with_header_only_chroma() {
    let mut encoder = Encoder::new().unwrap();
    let mut encode = |seed| {
        let samples = (0..32 * 32 * 3 / 2)
            .map(|i| ((i * 7 + i / 32 * 19 + seed) % 251) as u8)
            .collect();
        encoder
            .encode(&YUVBuffer::from_vec(samples, 32, 32))
            .unwrap()
            .to_vec()
    };
    let main = encode(17);
    let chroma = encode(81);
    let headers = parameter_sets(&main);
    let region = Rect {
        left: 1,
        top: 3,
        right: 19,
        bottom: 21,
    };
    let main = stream(&main, region);
    for codec in [14, 15] {
        for (aux_rect, bytes) in [
            (region, &chroma),
            (region, &headers),
            (bounds(), &chroma),
            (bounds(), &headers),
            (Rect { left: 15, ..region }, &chroma),
            (
                Rect {
                    left: 21,
                    right: 27,
                    ..region
                },
                &chroma,
            ),
        ] {
            let auxiliary = stream(bytes, aux_rect);
            let mut separate = Avc::new(32, 32, Limits::default()).unwrap();
            let mut expected = vec![0xa5; 32 * 32 * 4];
            for (operation, data) in [(1u32, &main), (2, &auxiliary)] {
                let mut wire = (operation << 30).to_le_bytes().to_vec();
                wire.extend(data);
                separate
                    .decode(codec, &wire, &mut expected, 32, 32)
                    .unwrap();
            }
            let mut paired = Avc::new(32, 32, Limits::default()).unwrap();
            let mut actual = vec![0xa5; 32 * 32 * 4];
            let mut wire = (main.len() as u32).to_le_bytes().to_vec();
            wire.extend(&main);
            wire.extend(auxiliary);
            CHROMA_CONVERSIONS.set(0);
            let damage = paired.decode(codec, &wire, &mut actual, 32, 32).unwrap();
            assert_eq!(actual, expected);
            assert_eq!(paired.planes, separate.planes);
            if aux_rect == bounds() {
                if bytes == &chroma {
                    assert_eq!(
                        CHROMA_CONVERSIONS.get(),
                        aux_rect.width() * aux_rect.height()
                    );
                    assert_eq!(damage, [aux_rect]);
                } else {
                    assert_eq!(damage, [region]);
                }
            }
        }
    }
}

#[test]
fn aligned_encoder_canvas_can_exceed_the_surface_macroblock_extent() {
    // Windows can align its canvas to 32 pixels rather than the surface's
    // nearest 16-pixel macroblock. Metadata masks still describe surface pixels.
    let mut yuv = vec![96; 64 * 32];
    yuv.extend_from_slice(&[90; 32 * 16]);
    yuv.extend_from_slice(&[200; 32 * 16]);
    let encoded = Encoder::new()
        .unwrap()
        .encode(&YUVBuffer::from_vec(yuv, 64, 32))
        .unwrap()
        .to_vec();
    let limits = Limits {
        max_width: 64,
        max_height: 32,
        max_bitmap_bytes: 64 * 32 * 4,
        ..Limits::default()
    };
    let rect = Rect {
        left: 1,
        top: 1,
        right: 17,
        bottom: 18,
    };
    let mut stream = 1u32.to_le_bytes().to_vec();
    for edge in [rect.left, rect.top, rect.right, rect.bottom] {
        stream.extend_from_slice(&edge.to_le_bytes());
    }
    stream.extend_from_slice(&[0, 100]);
    stream.extend_from_slice(&encoded);
    for codec in [11, 14, 15] {
        let mut decoder = Avc::new(18, 19, limits).unwrap();
        let mut pixels = vec![0xa5; 18 * 19 * 4];
        let mut payload = Vec::new();
        if codec != 11 {
            payload.extend_from_slice(&(0x4000_0000 | stream.len() as u32).to_le_bytes());
        }
        payload.extend_from_slice(&stream);
        CHROMA_CONVERSIONS.set(0);
        assert_eq!(
            decoder
                .decode(codec, &payload, &mut pixels, 18, 19)
                .unwrap(),
            [rect]
        );
        assert_eq!(CHROMA_CONVERSIONS.get(), 9, "codec {codec}");
        for y in 0..19 {
            for x in 0..18 {
                let pixel = &pixels[(y * 18 + x) * 4..(y * 18 + x + 1) * 4];
                if (1..17).contains(&x) && (1..18).contains(&y) {
                    for (&actual, expected) in pixel.iter().zip([25, 69, 209, 0xa5]) {
                        assert!(
                            actual.abs_diff(expected) <= 3,
                            "codec {codec}, ({x},{y}): {pixel:?}"
                        );
                    }
                } else {
                    assert_eq!(pixel, [0xa5; 4]);
                }
            }
        }
        if let Some(planes) = &decoder.planes {
            assert!(planes.iter().all(|plane| plane.len() == 32 * 32));
        }
    }
}

#[test]
fn auxiliary_canvas_width_is_independent_of_surface_reference_stride() {
    let fixture = PlanarFixture::new();
    let mut planes = [vec![77; 16 * 16], vec![101; 16 * 16], vec![151; 16 * 16]];
    let rect = Rect {
        left: 0,
        top: 0,
        right: 9,
        bottom: 11,
    };
    combine(&mut planes, 16, &fixture, rect, 3).unwrap();
    // Chroma halves are located using the encoded 32-pixel canvas, while
    // reference rows retain the destination surface's 16-pixel stride.
    assert_eq!((planes[1][1], planes[2][1]), (0, 48));
    assert_eq!((planes[1][16], planes[2][16]), (64, 80));
    assert!(planes.iter().all(|plane| plane.len() == 16 * 16));
}

#[test]
fn platform_reads_only_avc420_masks_and_decodes_whole_avc444_views() {
    struct MaskDecoder;
    impl Avc420Decoder for MaskDecoder {
        fn decode(&mut self, _: std::sync::Arc<[u8]>, picture: &mut Vec<u8>) -> Avc420Output {
            picture.resize(32 * 32 * 3 / 2, 128);
            picture[..32 * 32].fill(55);
            Avc420Output::Picture(32, 32)
        }
        fn decode_regions(
            &mut self,
            sample: std::sync::Arc<[u8]>,
            picture: &mut Vec<u8>,
            regions: Vec<crate::graphics::Damage>,
        ) -> Avc420Output {
            assert_eq!(
                regions,
                [crate::graphics::Damage {
                    x: 1,
                    y: 3,
                    width: 1,
                    height: 1
                }]
            );
            let status = self.decode(sample, picture);
            picture[3 * 32 + 1] = 177;
            status
        }
    }
    let mut decoder = Avc::with_platform(
        32,
        32,
        Limits::default(),
        Some(|_| Some(Box::new(MaskDecoder))),
    )
    .unwrap();
    let mut encoder = Encoder::new().unwrap();
    let encoded = encoder
        .encode(&YUVBuffer::from_vec(vec![128; 32 * 32 * 3 / 2], 32, 32))
        .unwrap()
        .to_vec();
    let packet = stream(
        &encoded,
        Rect {
            left: 1,
            top: 3,
            right: 2,
            bottom: 4,
        },
    );
    let mut pixels = vec![9; 32 * 32 * 4];
    let offset = (3 * 32 + 1) * 4;
    decoder.decode(11, &packet, &mut pixels, 32, 32).unwrap();
    assert_eq!(&pixels[offset..offset + 4], &[177, 177, 177, 9]);
    let mut main = (1u32 << 30).to_le_bytes().to_vec();
    main.extend(packet);
    decoder.decode(14, &main, &mut pixels, 32, 32).unwrap();
    assert_eq!(&pixels[offset..offset + 4], &[55, 55, 55, 9]);
    assert_eq!(pixels[offset - 4], 9);
}

#[test]
fn losing_a_platform_decoder_replays_reference_pictures_before_painting_the_next_damage() {
    struct LosesDevice(bool);
    impl crate::Avc420Decoder for LosesDevice {
        fn decode(&mut self, _: std::sync::Arc<[u8]>, picture: &mut Vec<u8>) -> Avc420Output {
            if std::mem::replace(&mut self.0, true) {
                return Avc420Output::Unavailable;
            }
            picture.resize(32 * 32 * 3 / 2, 128);
            Avc420Output::Picture(32, 32)
        }
    }
    let mut encoder = Encoder::new().unwrap();
    let mut platform = Avc::with_platform(
        32,
        32,
        Limits::default(),
        Some(|_| Some(Box::new(LosesDevice(false)))),
    )
    .unwrap();
    let mut reference = Avc::new(32, 32, Limits::default()).unwrap();
    let mut pixels = vec![0; 32 * 32 * 4];
    let mut expected = pixels.clone();
    let mut data = vec![128; 32 * 32 * 3 / 2];
    for frame in 0..3 {
        for x in 0..4 {
            data[frame * 4 + x] = 200;
        }
        let bits = encoder
            .encode(&YUVBuffer::from_vec(data.clone(), 32, 32))
            .unwrap()
            .to_vec();
        let packet = stream(&bits, bounds());
        reference
            .decode(11, &packet, &mut expected, 32, 32)
            .unwrap();
        platform.decode(11, &packet, &mut pixels, 32, 32).unwrap();
        if frame == 0 {
            assert_ne!(pixels, expected, "the platform supplied the first picture");
        } else {
            assert_eq!(pixels, expected);
        }
    }
}
