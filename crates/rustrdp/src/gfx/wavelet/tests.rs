use super::*;

thread_local! {
    pub(super) static SOURCE_BYTE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[test]
fn fixed_width_fields_read_each_packed_byte_once() {
    let bytes = [0xd4, 0x63, 0xac, 0x79, 0x9b];
    for start in 0..8 {
        for width in 0..=31 {
            let mut reader = Bits::new(&bytes);
            SOURCE_BYTE_READS.set(0);
            reader.read(start).unwrap();
            let expected = (start..start + width).fold(0u32, |value, bit| {
                (value << 1) | u32::from((bytes[(bit / 8) as usize] >> (7 - bit % 8)) & 1)
            });
            assert_eq!(
                reader.read(width),
                Ok(expected),
                "offset {start}, width {width}"
            );
            assert_eq!(reader.remaining(), 40 - (start + width) as usize);
            while reader.remaining() > 0 {
                reader.read(reader.remaining().min(31) as u32).unwrap();
            }
            assert_eq!(
                SOURCE_BYTE_READS.get(),
                bytes.len(),
                "offset {start}, width {width}"
            );
        }
    }
    let mut reader = Bits::new(&bytes[..1]);
    reader.read(6).unwrap();
    assert_eq!(reader.read(3), Err(Error::Truncated));
    assert_eq!(reader.read(2), Ok(0));
    assert_eq!(reader.read(0), Ok(0));
}

#[test]
fn long_rice_quotients_are_decoded_from_the_packed_tile_bytes() {
    // Initial run of zero zeros, positive sign, 255 one bits and a zero
    // terminator, followed by a zero remainder at the initial Rice parameter.
    let mut data = [0xff; 33];
    data[0] = 0x9f;
    data[32] = 0xc0;
    for pair_mode in [false, true] {
        let mut coefficients = [0];
        SOURCE_BYTE_READS.set(0);
        rlgr(&data, pair_mode, &mut coefficients).unwrap();
        assert_eq!(coefficients, [511]);
        assert!(
            SOURCE_BYTE_READS.get() <= data.len() + 4,
            "{} byte reads for a {}-byte coefficient",
            SOURCE_BYTE_READS.get(),
            data.len()
        );
    }
    data[32] = 0xff;
    assert_eq!(rlgr(&data, false, &mut [0]), Err(Error::Truncated));
    let mut excessive = vec![0xff; 8193];
    excessive[0] = 0x9f;
    assert_eq!(
        rlgr(&excessive, false, &mut [0]),
        Err(Error::Invalid("RemoteFX Rice code"))
    );
}

#[test]
fn successive_rice_and_fixed_fields_share_the_same_source_bytes() {
    // Each byte contains a two-bit field, a zero Rice quotient, a four-bit
    // field and another zero quotient, in the order used by the bit reader.
    let encoded = [0b1101_0010; 37];
    let mut bits = Bits::new(&encoded);
    SOURCE_BYTE_READS.set(0);
    for _ in encoded {
        assert_eq!(bits.read(2), Ok(3));
        assert_eq!(bits.rice_quotient(), Ok(0));
        assert_eq!(bits.read(4), Ok(9));
        assert_eq!(bits.rice_quotient(), Ok(0));
    }
    assert_eq!(bits.remaining(), 0);
    assert_eq!(bits.rice_quotient(), Err(Error::Truncated));
    assert_eq!(SOURCE_BYTE_READS.get(), encoded.len());
}

#[test]
fn truncated_fields_leave_every_remaining_tail_bit_available() {
    let bytes = [0xbe, 0x03, 0x7c, 0x69, 0xd4, 0x81, 0x5f, 0xee];
    for end in 4..=8 {
        for start in end * 8 - 30..end * 8 {
            let mut bits = Bits::new(&bytes[..end]);
            let mut skip = start;
            while skip > 0 {
                let field = skip.min(13);
                bits.read(field as u32).unwrap();
                skip -= field;
            }
            let left = end * 8 - start;
            assert_eq!(bits.read(left as u32 + 1), Err(Error::Truncated));
            let expected = (start..end * 8).fold(0u32, |v, i| {
                (v << 1) | u32::from((bytes[i / 8] >> (7 - i % 8)) & 1)
            });
            assert_eq!(bits.read(left as u32), Ok(expected));
            assert_eq!(bits.remaining(), 0);
        }
    }
}

#[test]
fn a_plane_encoded_as_one_zero_run_leaves_the_reusable_workspace_untouched() {
    for pairs in [false, true] {
        // Both a long implicit run and a run ending in a remainder cover the plane.
        for (wire, length) in [(&[0u8; 4][..], 4096), (&[0xc0][..], 1)] {
            let mut scratch = vec![17; length];
            assert!(rlgr_plane(wire, pairs, &mut scratch).unwrap().is_none());
            assert!(scratch.iter().all(|&n| n == 17));
        }
        let mut scratch = [17; 4096];
        let plane = rlgr_plane(&[0x80, 0, 0, 0, 0], pairs, &mut scratch)
            .unwrap()
            .unwrap();
        assert_eq!(plane[0], 1);
        assert!(plane[1..].iter().all(|&n| n == 0));
        assert_eq!(rlgr_plane(&[0], pairs, &mut scratch), Err(Error::Truncated));
    }
}

#[test]
fn both_entropy_modes_overwrite_implicit_zero_runs_in_reused_coefficients() {
    let mut coefficients = vec![12345; 4096];
    for pairs in [false, true] {
        for (first, expected) in [(0x80, 1), (0xa0, -1), (0, 0)] {
            coefficients.fill(12345);
            rlgr(&[first, 0, 0, 0, 0], pairs, &mut coefficients).unwrap();
            assert_eq!(coefficients[0], expected);
            assert!(coefficients[1..].iter().all(|&value| value == 0));
        }
    }
}

#[test]
fn microsoft_first_progressive_pass_rlgr_vector() {
    // MS-RDPEGFX 4.1.2.1.1, original encoded bytes before LL reconstruction.
    let bytes = [0xa8, 0x62, 0x6d, 0xff, 0xf7, 0];
    let mut coefficients = [9876; 14];
    SOURCE_BYTE_READS.set(0);
    rlgr(&bytes, false, &mut coefficients).unwrap();
    assert_eq!(coefficients, [-2, 0, 0, 0, 0, 0, 0, 0, 0, 1, 3, 1, -7, 6]);
    assert_eq!(SOURCE_BYTE_READS.get(), bytes.len());
}

#[test]
fn inverse_lifting_handles_symmetric_and_extrapolated_edges() {
    let mut symmetric = [0; 4];
    synthesize(&[10, 20], &[2, 4], false, &mut symmetric);
    assert_eq!(symmetric, [8, 16, 17, 25]);
    let mut odd = [0; 5];
    synthesize(&[10, 20, 30], &[2, 4], true, &mut odd);
    assert_eq!(odd, [8, 16, 17, 29, 26]);
    let mut extrapolated = [0; 6];
    synthesize(&[10, 20, 30, 40], &[2, 4], true, &mut extrapolated);
    assert_eq!(extrapolated, [8, 16, 17, 30, 28, 34]);
}

#[test]
fn row_wise_vertical_lifting_matches_column_reference_at_every_codec_stage() {
    let mut seed = 0x76e8_19a4u32;
    for (low, high, reduced) in [
        (8, 8, false),
        (16, 16, false),
        (32, 32, false),
        (9, 8, true),
        (17, 16, true),
        (33, 31, true),
    ] {
        let size = low + high;
        for full_range in [false, true] {
            for _ in 0..16 {
                let input: Vec<i32> = (0..size * size)
                    .map(|_| {
                        seed ^= seed << 13;
                        seed ^= seed >> 17;
                        seed ^= seed << 5;
                        if full_range {
                            seed as i32
                        } else {
                            (seed as i32) >> 16
                        }
                    })
                    .collect();
                let mut expected = vec![0; size * size];
                for x in 0..size {
                    let low_line: Vec<_> = (0..low).map(|y| input[y * size + x]).collect();
                    let high_line: Vec<_> =
                        (0..high).map(|y| input[(y + low) * size + x]).collect();
                    let mut line = vec![0; size];
                    synthesize(&low_line, &high_line, reduced, &mut line);
                    for (y, value) in line.into_iter().enumerate() {
                        expected[y * size + x] = value;
                    }
                }
                let mut actual = vec![0; size * size];
                synthesize_vertical(&input, low, high, reduced, &mut actual);
                assert_eq!(
                    actual, expected,
                    "stage {low}/{high}, full_range={full_range}"
                );
            }
        }
    }
}

#[test]
fn flat_components_reconstruct_exactly_without_lifting_scratch() {
    for reduced in [false, true] {
        let (ll, _) = bands(reduced)[9];
        for level in [0, -4095, 4095, i32::MIN, i32::MAX] {
            let mut coefficients = vec![0; 4096];
            coefficients[ll..].fill(level);
            let mut scratch = Vec::new();
            assert_eq!(
                inverse(&mut coefficients, reduced, &mut scratch),
                Some(level)
            );
            assert!(coefficients.iter().all(|&pixel| pixel == level));
            assert_eq!(scratch.capacity(), 0);
        }
        // Even one detail coefficient or a nonuniform LL3 invalidates the shortcut.
        for index in [ll - 1, 4095] {
            let mut coefficients = vec![0; 4096];
            coefficients[index] = 64;
            assert_eq!(inverse(&mut coefficients, reduced, &mut Vec::new()), None);
            assert!(coefficients.windows(2).any(|pair| pair[0] != pair[1]));
        }
    }
}

#[test]
fn inverse_constant_tiles_and_full_range_color() {
    for reduced in [false, true] {
        let mut coefficients = vec![0; 4096];
        let (start, count) = bands(reduced)[9];
        coefficients[start..start + count].fill(-4096);
        let mut pixels = Vec::new();
        render_tile(
            &mut [coefficients, vec![0; 4096], vec![0; 4096]],
            reduced,
            &mut Vec::new(),
            &mut pixels,
        );
        assert!(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| *pixel == [0, 0, 0, 255])
        );
    }
}

#[test]
fn quantization_uses_wire_band_order_and_bounded_coefficients() {
    let mut coefficients = vec![1; 4096];
    dequantize(&mut coefficients, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10], false).unwrap();
    for (band, (start, count)) in bands(false).into_iter().enumerate() {
        assert!(
            coefficients[start..start + count]
                .iter()
                .all(|value| *value == 1 << QUANT_ORDER[band])
        );
    }
    assert!(scale(i32::MAX, 1).is_err());
    assert!(rlgr(&[], false, &mut coefficients).is_err());
}
