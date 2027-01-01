use super::*;

fn decode(stream: &[u8]) -> Result<Vec<u8>> {
    let mut pixels = Vec::new();
    Decoder::new().decode(stream, |_, _, tile, _| {
        pixels.extend_from_slice(tile);
        Ok(())
    })?;
    Ok(pixels)
}

#[test]
fn microsoft_remotefx_tile_matches_the_decoded_reference() {
    // MS-RDPRFX 4.2.2/4.2.4 sample vectors, also carried by FreeRDP's
    // Apache-2.0 TestFreeRDPCodecRemoteFX fixture. No implementation is reused.
    let encoded = include_bytes!("../fixtures/rfx.bin");
    let expected = include_bytes!("../fixtures/rfx.bgra");
    let mut decoder = Decoder::new();
    let mut count = 0;
    let mut check_tile = |x: u16, y: u16, pixels: &[u8], regions: &[Rect]| {
        assert_eq!((x, y), (0, 0));
        assert_eq!(
            regions,
            [Rect {
                left: 0,
                top: 0,
                right: 64,
                bottom: 64
            }]
        );
        assert_eq!(pixels.len(), expected.len());
        for (index, (actual, expected)) in pixels.iter().zip(expected).enumerate() {
            assert!(
                actual.abs_diff(*expected) <= 1,
                "component {index}: {actual} != {expected}"
            );
        }
        count += 1;
        Ok(())
    };
    decoder.decode(encoded, &mut check_tile).unwrap();
    let buffers = decoder.components.each_ref().map(|plane| plane.as_ptr());
    decoder.decode(encoded, &mut check_tile).unwrap();
    assert_eq!(count, 2);
    assert_eq!(
        decoder.components.each_ref().map(|plane| plane.as_ptr()),
        buffers
    );
}

#[test]
fn declared_block_lengths_keep_the_next_message_and_tile_payload_aligned() {
    let encoded = include_bytes!("../fixtures/rfx.bin");
    let mut messages = Reader::new(encoded);
    let mut extended = Vec::new();
    while !messages.is_empty() {
        let kind = messages.u16_le().unwrap();
        let length = messages.u32_le().unwrap();
        extended.extend_from_slice(&kind.to_le_bytes());
        extended.extend_from_slice(&(length + 3).to_le_bytes());
        extended.extend_from_slice(messages.take(length as usize - 6).unwrap());
        extended.extend_from_slice(&[0xc0, 0xcc, 0xff]);
    }

    let expected = decode(encoded).unwrap();
    assert_eq!(expected.len(), 64 * 64 * 4);
    assert_eq!(decode(&extended).unwrap(), expected);

    // A short SYNC block cannot borrow a missing version byte from its successor.
    let mut truncated = encoded.to_vec();
    truncated[2..6].copy_from_slice(&11u32.to_le_bytes());
    assert_eq!(decode(&truncated), Err(Error::Truncated));

    // The sample has one tileset at byte 84 and its single tile at byte 111.
    // Neither an undersized tilesDataSize nor an oversized YLen can use a
    // byte past its own payload, even with space left in the enclosing block.
    let mut short_tiles = encoded.to_vec();
    short_tiles[84 + 18..84 + 22].copy_from_slice(&2850u32.to_le_bytes());
    assert_eq!(decode(&short_tiles), Err(Error::Truncated));
    let mut long_y = encoded.to_vec();
    long_y[111 + 13..111 + 15].copy_from_slice(&u16::MAX.to_le_bytes());
    assert_eq!(decode(&long_y), Err(Error::Truncated));
}

#[test]
fn tileset_entropy_decodes_the_sample_when_the_context_names_the_other_algorithm() {
    let encoded = include_bytes!("../fixtures/rfx.bin");
    let expected = decode(encoded).unwrap();
    assert_eq!(expected.len(), 64 * 64 * 4);
    // Keep the published RLGR3 tileset and its payload intact. Only change
    // TS_RFX_CONTEXT::properties.et to the other supported value (RLGR1).
    let (headers, frame) = encoded.split_at(47);
    let mut headers = headers.to_vec();
    assert_eq!(&headers[23..25], &[0x28, 0xa8]);
    headers[24] = 0xa2;
    let mut decoder = Decoder::new();
    decoder
        .decode(&headers, |_, _, _, _| panic!("unexpected tile"))
        .unwrap();
    let mut count = 0;
    decoder
        .decode(frame, |_, _, pixels, _| {
            count += 1;
            assert_eq!(pixels, expected.as_slice());
            Ok(())
        })
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn ignored_transform_hints_do_not_override_the_remotefx_context() {
    let encoded = include_bytes!("../fixtures/rfx.bin");
    let expected = decode(encoded).unwrap();
    assert_eq!(expected.len(), 64 * 64 * 4);
    let mut sample = encoded.to_vec();
    // Keep the context's DWT, and the tileset's RLGR3 entropy method.
    sample[23..25].copy_from_slice(&0x0020u16.to_le_bytes());
    sample[96..98].copy_from_slice(&0x1001u16.to_le_bytes());
    sample[99] = 0;
    assert_eq!(decode(&sample).unwrap(), expected);
    sample[23] = 0;
    assert_eq!(
        decode(&sample),
        Err(Error::Unsupported("RemoteFX transform"))
    );
}

#[test]
fn data_before_headers_and_unsupported_tileset_codec_are_rejected() {
    let encoded = include_bytes!("../fixtures/rfx.bin");
    assert!(
        Decoder::new()
            .decode(&encoded[47..], |_, _, _, _| Ok(()))
            .is_err()
    );
    let mut invalid = encoded.to_vec();
    let position = invalid
        .windows(4)
        .position(|bytes| bytes == [0x51, 0x50, 1, 64])
        .unwrap();
    invalid[position + 1] = 0x48; // Undefined tileset entropy method 2.
    assert_eq!(
        Decoder::new().decode(&invalid, |_, _, _, _| Ok(())),
        Err(Error::Unsupported("RemoteFX entropy codec")),
    );
}
