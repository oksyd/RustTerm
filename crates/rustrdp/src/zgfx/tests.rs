use super::*;

#[test]
fn lite_sender_skips_expansion_and_handles_multiple_matches_and_raw_runs() {
    let unique: Vec<_> = (0..=255).collect();
    assert!(encode_lite(&unique).is_none());
    let mut decoder = LiteDecoder::new();
    for distance in [1, 4, 31, 32, 159, 160, 671, 672, 768] {
        let mut seed = 0x858e_54a1u32;
        let prefix: Vec<u8> = (0..distance)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed >> 24) as u8
            })
            .collect();
        let mut data = prefix.repeat((1500 / distance).max(2));
        data.extend(b"!more!more!more!more!more!more!more!trailer");
        let encoded = encode_lite(&data).unwrap();
        assert!(encoded.len() < data.len());
        assert_eq!(decoder.decode(&encoded, data.len()).unwrap().as_ref(), data);
    }
}

#[test]
fn lite_history_and_expansion_are_limited_to_eight_kib() {
    let mut decoder = LiteDecoder::new();
    let mut packet = vec![0xe0, 6];
    packet.resize(8194, b'a');
    decoder.decode(&packet, 9000).unwrap();
    packet.push(b'b');
    assert!(decoder.decode(&packet, 9000).is_err());
    let distance = |d| {
        let mut message = compressed(&format!("101100 {:014b} 0", d - 5792));
        message[1] = 0x26;
        message
    };
    assert_eq!(decoder.decode(&distance(8192), 3).unwrap().as_ref(), b"aaa");
    assert!(decoder.decode(&distance(8193), 3).is_err());
}

thread_local! {
    pub(super) static OUTPUT_GROWTHS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn compressed(bits: &str) -> Vec<u8> {
    let bits: Vec<_> = bits
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    let mut bytes = vec![0xe0, 0x24];
    for chunk in bits.chunks(8) {
        let mut value = 0;
        for (index, bit) in chunk.iter().enumerate() {
            assert!(matches!(bit, b'0' | b'1'));
            value |= (bit - b'0') << (7 - index);
        }
        bytes.push(value);
    }
    bytes.push(((8 - bits.len() % 8) % 8) as u8);
    bytes
}

#[test]
fn short_graphics_messages_only_allocate_history_for_received_output() {
    let mut decoder = Decoder::new();
    let raw = [0xe0, 4, b'A', b'B', b'C'];
    assert_eq!(decoder.decode(&raw, 3).unwrap().as_ref(), b"ABC");
    let repeated = compressed("10001 00011 0");
    assert_eq!(decoder.decode(&repeated, 3).unwrap().as_ref(), b"ABC");
    assert!(
        decoder.history.capacity() < SEGMENT_BYTES,
        "two three-byte updates reserved {} bytes of history",
        decoder.history.capacity()
    );
}

#[test]
fn single_raw_segment_is_read_in_place_and_retained_for_later_matches() {
    let mut decoder = Decoder::new();
    let mut packet = vec![0xe0, 4];
    packet.resize(2 + SEGMENT_BYTES - 3, 0);
    packet.extend(b"ABC");
    let decoded = decoder.decode(&packet, SEGMENT_BYTES).unwrap();
    assert_eq!(decoded.as_ptr(), packet[2..].as_ptr());
    assert_eq!(&decoded[..], &packet[2..]);
    drop(decoded);
    packet[2..].fill(0);
    assert!(matches!(
        decoder.decode(&packet, SEGMENT_BYTES - 1),
        Err(Error::Limit(_))
    ));
    packet.push(0);
    assert!(matches!(
        decoder.decode(&packet, SEGMENT_BYTES + 1),
        Err(Error::Limit(_))
    ));
    drop(packet);
    let distance_three = compressed("10001 00011 0");
    assert_eq!(&decoder.decode(&distance_three, 3).unwrap()[..], b"ABC");
}

#[test]
fn microsoft_compression_examples_decode_without_external_codecs() {
    // Published wire fixtures from MS-RDPEGFX 4.2.1.1.1 through 4.2.1.1.4.
    let first = [0xe0, 0x24, 0xce, 0x9b, 0x19, 0x62, 0x18, 0];
    assert_eq!(
        Decoder::new().decode(&first, 8).unwrap().as_ref(),
        [1, 2, 255, 101, 101, 101, 101, 101]
    );
    let sentence = b"The quick brown fox jumps over the lazy dog";
    let mut raw = vec![0xe0, 4];
    raw.extend(sentence);
    assert_eq!(
        Decoder::new()
            .decode(&raw, sentence.len())
            .unwrap()
            .as_ref(),
        sentence
    );
    let overlapping = [0xe0, 0x24, 0x20, 0x90, 0x88, 0x71, 0x1f, 0xb2, 1];
    assert_eq!(
        Decoder::new().decode(&overlapping, 60).unwrap().as_ref(),
        b"ABC".repeat(20)
    );
    let multipart = [
        0xe1, 3, 0, 0x2b, 0, 0, 0, 0x11, 0, 0, 0, 4, 0x54, 0x68, 0x65, 0x20, 0x71, 0x75, 0x69,
        0x63, 0x6b, 0x20, 0x62, 0x72, 0x6f, 0x77, 0x6e, 0x20, 0x0e, 0, 0, 0, 4, 0x66, 0x6f, 0x78,
        0x20, 0x6a, 0x75, 0x6d, 0x70, 0x73, 0x20, 0x6f, 0x76, 0x65, 0x10, 0, 0, 0, 0x24, 0x39,
        0x08, 0x0e, 0x91, 0xf8, 0xd8, 0x61, 0x3d, 0x1e, 0x44, 0x06, 0x43, 0x79, 0x9c, 2,
    ];
    assert_eq!(
        Decoder::new()
            .decode(&multipart, sentence.len())
            .unwrap()
            .as_ref(),
        sentence
    );
}

#[test]
fn literal_updates_size_the_output_from_received_segment_data() {
    let mut decoder = Decoder::new();
    let mut packet = compressed(&"0 01000001 0 01000010 0 01000011".repeat(342));
    let expected = b"ABC".repeat(342);
    for _ in 0..2 {
        OUTPUT_GROWTHS.set(0);
        assert_eq!(
            decoder.decode(&packet, SEGMENT_BYTES).unwrap().as_ref(),
            expected
        );
        assert_eq!(OUTPUT_GROWTHS.get(), 1);
    }
    // A truncated literal after valid output must not extend committed history.
    packet.pop();
    packet.push(7);
    assert!(decoder.decode(&packet, SEGMENT_BYTES).is_err());
    assert_eq!(
        decoder
            .decode(&compressed("10001 00011 0"), 3)
            .unwrap()
            .as_ref(),
        b"ABC"
    );
}

#[test]
fn large_multipart_updates_grow_in_batches_and_retain_segment_boundaries() {
    const SEGMENTS: u16 = 16;
    let expected = usize::from(SEGMENTS) * SEGMENT_BYTES;
    let mut packet = vec![0xe1];
    packet.extend(SEGMENTS.to_le_bytes());
    packet.extend((expected as u32).to_le_bytes());
    for i in 0..SEGMENTS {
        packet.extend(((SEGMENT_BYTES + 1) as u32).to_le_bytes());
        packet.push(4);
        packet.resize(packet.len() + SEGMENT_BYTES, i as u8);
    }
    let mut decoder = Decoder::new();
    OUTPUT_GROWTHS.set(0);
    let output = decoder.decode(&packet, expected).unwrap();
    let growths = OUTPUT_GROWTHS.get();
    assert_eq!(output.len(), expected);
    for (i, segment) in output.as_chunks::<SEGMENT_BYTES>().0.iter().enumerate() {
        assert!(segment.iter().all(|&byte| byte == i as u8));
    }
    // Read the last byte of the penultimate segment and the first two of the last.
    let reference = compressed(&format!("1011100 {:018b} 0", SEGMENT_BYTES + 1 - 54944));
    assert_eq!(
        decoder.decode(&reference, 3).unwrap().as_ref(),
        [14, 15, 15]
    );
    assert!(
        growths <= 5,
        "{growths} buffer growths for {SEGMENTS} segments"
    );
}

#[test]
fn spare_multipart_capacity_does_not_raise_the_segment_expansion_limit() {
    let mut packet = vec![0xe1, 4, 0];
    let expected = 3 * SEGMENT_BYTES + 2;
    packet.extend((expected as u32).to_le_bytes());
    // A one-byte segment grows the buffer enough to hold the entire last segment.
    for length in [SEGMENT_BYTES, SEGMENT_BYTES, 1, SEGMENT_BYTES + 1] {
        packet.extend(((length + 1) as u32).to_le_bytes());
        packet.push(4);
        packet.resize(packet.len() + length, 7);
    }
    let mut decoder = Decoder::new();
    assert!(matches!(
        decoder.decode(&packet, expected),
        Err(Error::Limit(_))
    ));
    assert!(decoder.history.is_empty());
}

#[test]
fn raw_runs_resume_at_byte_boundaries_and_populate_later_history() {
    // The raw-run header in MS-RDPEGFX 4.2.1.1.5 declares 1,000 bytes.
    let mut raw = vec![0xe0, 0x24, 0x88, 0x01, 0xf4, 0];
    let expected: Vec<u8> = (0..1000).map(|index| (index % 251) as u8).collect();
    raw.extend(&expected);
    raw.push(0);
    let mut decoder = Decoder::new();
    assert_eq!(decoder.decode(&raw, 1000).unwrap().as_ref(), expected);
    let distance_three = compressed("10001 00011 0");
    assert_eq!(
        decoder.decode(&distance_three, 3).unwrap().as_ref(),
        &expected[997..]
    );

    let mut raw_then_literal = compressed("10001 00000 000000000000011 0000000");
    raw_then_literal.pop();
    raw_then_literal.extend(b"ABC");
    let literal = compressed("0 01000100");
    raw_then_literal.extend(&literal[2..]);
    assert_eq!(
        Decoder::new()
            .decode(&raw_then_literal, 4)
            .unwrap()
            .as_ref(),
        b"ABCD"
    );
}

#[test]
fn every_short_literal_prefix_and_reserved_trailer_bits_are_handled() {
    let codes = [
        "11000", "11001", "110100", "110101", "110110", "1101110", "1101111", "1110000", "1110001",
        "1110010", "1110011", "1110100", "1110101", "1110110", "1110111", "1111000", "1111001",
        "1111010", "1111011", "1111100", "1111101", "11111100", "11111101", "11111110", "11111111",
    ];
    let expected = [
        0, 1, 2, 3, 255, 4, 5, 6, 7, 8, 9, 10, 11, 58, 59, 60, 61, 62, 63, 64, 128, 12, 56, 57, 102,
    ];
    let mut packet = compressed(&codes.join(""));
    *packet.last_mut().unwrap() |= 0xf8;
    assert_eq!(
        Decoder::new()
            .decode(&packet, expected.len())
            .unwrap()
            .as_ref(),
        expected
    );
}

#[test]
fn overlapping_matches_can_cross_message_boundaries() {
    let mut decoder = Decoder::new();
    decoder.decode(&[0xe0, 4, b'A', b'B', b'C'], 3).unwrap();
    assert_eq!(
        decoder
            .decode(&compressed("10001 00011 110 100"), 12)
            .unwrap()
            .as_ref(),
        b"ABCABCABCABC"
    );
    assert_eq!(
        decoder
            .decode(&compressed("0 01000100 10001 00100 110 100"), 13)
            .unwrap()
            .as_ref(),
        b"DABCDABCDABCD"
    );
}

#[test]
fn history_wrap_and_the_largest_defined_distance_preserve_order() {
    let mut decoder = Decoder::new();
    decoder.decode(&[0xe0, 4, 77], 1).unwrap();
    // A multipart update replaces the entire earlier history and its own first two bytes.
    let mut history = vec![0; HISTORY_BYTES + 2];
    history[..7].copy_from_slice(&[98, 99, 1, 2, 3, 4, 5]);
    let mut packet = vec![0xe1];
    packet.extend((history.len().div_ceil(SEGMENT_BYTES) as u16).to_le_bytes());
    packet.extend((history.len() as u32).to_le_bytes());
    for segment in history.chunks(SEGMENT_BYTES) {
        packet.extend(((segment.len() + 1) as u32).to_le_bytes());
        packet.push(4);
        packet.extend_from_slice(segment);
    }
    assert_eq!(
        decoder.decode(&packet, history.len()).unwrap().as_ref(),
        history
    );
    decoder.decode(&[0xe0, 4, 90, 91], 2).unwrap();
    let farthest = compressed(&format!("10111101 {:021b} 0", HISTORY_BYTES - 2_414_240));
    assert_eq!(decoder.decode(&farthest, 3).unwrap().as_ref(), [3, 4, 5]);
    // Read the last byte before the wrap and the first two bytes after it.
    assert_eq!(
        decoder
            .decode(&compressed("10001 00110 0"), 3)
            .unwrap()
            .as_ref(),
        [0, 90, 91]
    );
    let outside = compressed(&format!(
        "10111101 {:021b} 0",
        HISTORY_BYTES - 2_414_240 + 1
    ));
    assert!(matches!(
        decoder.decode(&outside, 3),
        Err(Error::Invalid("ZGFX match distance"))
    ));
}

#[test]
fn malformed_messages_are_bounded_and_do_not_commit_partial_history() {
    let mut decoder = Decoder::new();
    decoder.decode(&[0xe0, 4, b'A'], 1).unwrap();
    let expansion = compressed("0 01000010 10001 00001 111111111111110 111111111111111");
    assert!(matches!(
        decoder.decode(&expansion, 16),
        Err(Error::Limit(_))
    ));
    assert_eq!(
        decoder
            .decode(&compressed("10001 00001 0"), 3)
            .unwrap()
            .as_ref(),
        b"AAA"
    );
    let malformed: &[&[u8]] = &[
        &[],
        &[0xe0],
        &[0xe0, 0x24],
        &[0xe0, 0x24, 7],
        &[0xe2, 4],
        &[0xe0, 0x25, 0],
        &[0xe1, 1, 0, 1, 0, 0, 0, 2, 0, 0, 0, 4],
        &[0xe1, 0, 0, 0, 0, 0, 0, 1],
    ];
    for packet in malformed {
        assert!(
            Decoder::new().decode(packet, 16).is_err(),
            "packet {packet:?}"
        );
    }
    for bits in ["10000000", "101111100", "10001 00001 0", "0 00000001"] {
        assert!(Decoder::new().decode(&compressed(bits), 16).is_err());
    }
    let mut huge = vec![0xe1, 1, 0];
    huge.extend(u32::MAX.to_le_bytes());
    let mut decoder = Decoder::new();
    assert!(matches!(decoder.decode(&huge, 1024), Err(Error::Limit(_))));
    assert!(decoder.history.is_empty());
}
