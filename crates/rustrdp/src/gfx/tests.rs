use super::*;

thread_local! {
    pub(super) static SNAPSHOT_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static COPY_SPANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static FILL_SPANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn message(pdus: impl IntoIterator<Item = Vec<u8>>) -> Vec<u8> {
    let mut bytes = vec![0xe0, 4];
    for pdu in pdus {
        bytes.extend(pdu);
    }
    bytes
}

fn reset(width: u32, height: u32) -> Vec<u8> {
    let mut body = Vec::new();
    for value in [width, height, 0] {
        body.extend(value.to_le_bytes());
    }
    body.resize(332, 0);
    pdu(14, &body)
}

fn setup() -> (Gfx, Graphics) {
    setup_desktop(2, 2)
}

fn setup_desktop(width: u16, height: u16) -> (Gfx, Graphics) {
    setup_surface(width, height, 0x20)
}

fn setup_surface(width: u16, height: u16, pixel_format: u8) -> (Gfx, Graphics) {
    let limits = Limits::default();
    let mut gfx = Gfx::new(limits, true, BitmapCacheSize::Small);
    let mut output = Graphics::new(width, height, limits).unwrap();
    let mut caps = Vec::new();
    for value in [CAPABILITIES[0].0, 4, CAPABILITIES[0].1] {
        caps.extend(value.to_le_bytes());
    }
    let mut create = vec![1, 0];
    create.extend(width.to_le_bytes());
    create.extend(height.to_le_bytes());
    create.push(pixel_format);
    let map = pdu(15, &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    gfx.receive(
        &message([
            pdu(19, &caps),
            reset(u32::from(width), u32::from(height)),
            pdu(9, &create),
            map,
        ]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    (gfx, output)
}

#[test]
fn planar_updates_only_the_target_colors_and_preserves_the_alpha_bitmap() {
    let (mut gfx, mut output) = setup_surface(4, 4, 0x21);
    let update = |codec: u16, data: &[u8]| {
        let mut body = 1u16.to_le_bytes().to_vec();
        body.extend(codec.to_le_bytes());
        body.push(0x21);
        body.extend([1u16, 1, 3, 3].into_iter().flat_map(u16::to_le_bytes));
        body.extend((data.len() as u32).to_le_bytes());
        body.extend(data);
        pdu(1, &body)
    };
    let alpha = update(12, &[0x4c, 0x41, 0, 0, 11, 22, 33, 44]);
    let planar = [
        0, 91, 92, 93, 94, // alpha in the color bitmap
        1, 2, 3, 4, // red
        5, 6, 7, 8, // green
        9, 10, 11, 12, // blue
    ];
    gfx.receive(
        &message([alpha, update(10, &planar)]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    let mut expected = vec![[0, 0, 0, 255]; 16];
    for (i, offset) in [5, 6, 9, 10].into_iter().enumerate() {
        let n = i as u8 + 1;
        expected[offset] = [n + 8, n + 4, n, n * 11];
    }
    assert_eq!(gfx.surfaces[&1].pixels, expected.as_flattened());
    for pixel in &mut expected {
        pixel[3] = 255;
    }
    assert_eq!(output.pixels(), expected.as_flattened());

    let before = gfx.surfaces[&1].pixels.clone();
    let mut truncated = planar;
    truncated[5] = 100;
    assert!(
        gfx.receive(
            &message([update(10, &truncated[..16])]),
            &mut output,
            |_, _| Ok(())
        )
        .is_err()
    );
    assert_eq!(gfx.surfaces[&1].pixels, before);
}

#[test]
fn wire_color_bitmaps_keep_separately_received_alpha_for_raw_clear_and_remotefx() {
    let (mut gfx, mut output) = setup_surface(64, 64, 0x21);
    let update = |codec: u16, bytes: &[u8]| {
        let mut body = 1u16.to_le_bytes().to_vec();
        body.extend(codec.to_le_bytes());
        body.push(0x21);
        body.extend([0u16, 0, 64, 64].into_iter().flat_map(u16::to_le_bytes));
        body.extend((bytes.len() as u32).to_le_bytes());
        body.extend(bytes);
        pdu(1, &body)
    };
    let alpha = [0x4c, 0x41, 1, 0, 12, 255, 0, 8, 89, 255, 0, 8];
    let raw = [91, 55, 23, 182].repeat(4096);
    let clear = [
        0, 0, 6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 31, 92, 19, 255, 0, 16,
    ];
    let clear_colors = [31, 92, 19, 255].repeat(4096);
    let rfx = include_bytes!("fixtures/rfx.bin");
    let reference = include_bytes!("fixtures/rfx.bgra");
    output.take_damage();
    let before = output.composed_pixels;
    let frame = |id: u32| message([start(id), update(12, &alpha), pdu(12, &id.to_le_bytes())]);
    gfx.receive(&frame(1), &mut output, |_, _| Ok(())).unwrap();
    assert_eq!(gfx.decoded_frames, 1);
    assert_eq!(output.composed_pixels - before, 0);
    assert!(output.damage_regions().is_empty());

    // A classic bitmap update overwrites one pixel of the mapped surface.
    let mut bitmap: Vec<_> = [1u16, 1, 4, 0, 4, 0, 1, 1, 32, 0, 4]
        .into_iter()
        .flat_map(u16::to_le_bytes)
        .collect();
    bitmap.extend([77, 88, 99, 255]);
    output.bitmap_update(&bitmap).unwrap();
    assert_eq!(&output.pixels()[16..20], &[77, 88, 99, 255]);
    gfx.receive(&frame(2), &mut output, |_, _| Ok(())).unwrap();
    assert_eq!(&output.pixels()[16..20], &[0, 0, 0, 255]);
    assert_eq!(output.composed_pixels - before, 1);
    for (codec, data, colors) in [
        (0, raw.as_slice(), raw.as_slice()),
        (8, clear.as_slice(), clear_colors.as_slice()),
        (3, rfx.as_slice(), reference.as_slice()),
    ] {
        gfx.receive(&message([update(codec, data)]), &mut output, |_, _| Ok(()))
            .unwrap();
        for (i, (pixel, color)) in gfx.surfaces[&1]
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .zip(colors.as_chunks::<4>().0)
            .enumerate()
        {
            for channel in 0..3 {
                assert!(pixel[channel].abs_diff(color[channel]) <= u8::from(codec == 3));
            }
            assert_eq!(pixel[3], if i < 2048 { 12 } else { 89 }, "codec {codec}");
        }
        let mut repeat = data.to_vec();
        if codec == 8 {
            repeat[1] = 1; // Next ClearCodec sequence, same colors.
        }
        let before = output.composed_pixels;
        gfx.receive(&message([update(codec, &repeat)]), &mut output, |_, _| {
            Ok(())
        })
        .unwrap();
        assert_eq!(output.composed_pixels - before, 0, "repeated codec {codec}");
        if codec == 0 {
            let offset = (11 * 64 + 27) * 4;
            repeat[offset] ^= 255;
            gfx.receive(&message([update(codec, &repeat)]), &mut output, |_, _| {
                Ok(())
            })
            .unwrap();
            assert_eq!(output.composed_pixels - before, 64);
            assert_eq!(output.pixels()[offset], repeat[offset]);
            assert_eq!(gfx.surfaces[&1].pixels[offset + 3], 12);
        }
    }
}

fn implicit_remotefx_sample(width: u16, height: u16) -> (Vec<u8>, Vec<u8>) {
    let (headers, frame) = include_bytes!("fixtures/rfx.bin").split_at(47);
    let mut headers = headers.to_vec();
    // TS_RFX_CHANNELS is the final header in the published sample.
    headers[43..45].copy_from_slice(&width.to_le_bytes());
    headers[45..47].copy_from_slice(&height.to_le_bytes());
    let mut frame = frame.to_vec();
    // TS_RFX_FRAME_BEGIN (14 bytes) precedes the region with one explicit rectangle.
    let region = &mut frame[14..];
    assert_eq!(region[9..11], 1u16.to_le_bytes());
    region[2..6].copy_from_slice(&15u32.to_le_bytes());
    region[9..11].copy_from_slice(&0u16.to_le_bytes());
    frame.drain(14 + 11..14 + 19);
    (headers, frame)
}

#[test]
fn a_remotefx_region_without_rectangles_uses_the_current_channel_dimensions() {
    let mut decoder = rfx::Decoder::new();
    for (width, height) in [(13, 7), (48, 37)] {
        let (headers, frame) = implicit_remotefx_sample(width, height);
        decoder
            .decode(&headers, |_, _, _, _| panic!("header emitted a tile"))
            .unwrap();
        let mut regions = Vec::new();
        decoder
            .decode(&frame, |_, _, _, update| {
                regions.extend_from_slice(update);
                Ok(())
            })
            .unwrap();
        assert_eq!(
            regions,
            [Rect {
                left: 0,
                top: 0,
                right: width,
                bottom: height
            }]
        );
    }
}

#[test]
fn implicit_remotefx_region_paints_only_the_offset_bitmap() {
    let (mut gfx, mut output) = setup_desktop(20, 16);
    let (headers, frame) = implicit_remotefx_sample(13, 7);
    let encoded = [headers, frame].concat();
    let mut body = vec![1, 0, 3, 0, 0x20];
    body.extend([2u16, 3, 15, 10].into_iter().flat_map(u16::to_le_bytes));
    body.extend((encoded.len() as u32).to_le_bytes());
    body.extend(encoded);
    output.take_damage();
    gfx.receive(&message([pdu(1, &body)]), &mut output, |_, _| Ok(()))
        .unwrap();
    assert_eq!(
        output.take_damage(),
        Some(Damage {
            x: 2,
            y: 3,
            width: 13,
            height: 7
        })
    );
    let expected = include_bytes!("fixtures/rfx.bgra").as_chunks::<4>().0;
    for (index, actual) in output.pixels().as_chunks::<4>().0.iter().enumerate() {
        let (x, y) = (index % 20, index / 20);
        if (2..15).contains(&x) && (3..10).contains(&y) {
            let reference = expected[(y - 3) * 64 + x - 2];
            assert!(
                actual
                    .iter()
                    .zip(reference)
                    .all(|(a, b)| a.abs_diff(b) <= 1)
            );
        } else {
            assert_eq!(*actual, [0, 0, 0, 255]);
        }
    }
}

#[test]
fn repeated_progressive_tiles_only_repaint_changed_rows_and_covered_pixels() {
    let (mut gfx, mut output) = setup_desktop(64, 64);
    let data = include_bytes!("fixtures/progressive-standard.bin");
    let mut body = vec![1, 0, 9, 0, 10, 0, 0, 0, 0x20];
    body.extend((data.len() as u32).to_le_bytes());
    body.extend(data);
    let frame = |id: u32| message([start(id), pdu(2, &body), pdu(12, &id.to_le_bytes())]);
    gfx.receive(&frame(1), &mut output, |_, _| Ok(())).unwrap();
    let expected = output.pixels().to_vec();
    assert!(expected.as_chunks::<4>().0.iter().any(|p| p[0] != 0));

    let before = output.composed_pixels;
    gfx.receive(&frame(2), &mut output, |_, _| Ok(())).unwrap();
    assert_eq!(output.composed_pixels - before, 0, "identical bitmap");

    gfx.receive(
        &message([fill_rects(1, [17; 4], &[[0, 13, 64, 14]])]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    assert_ne!(output.pixels(), expected);
    let before = output.composed_pixels;
    gfx.receive(&frame(3), &mut output, |_, _| Ok(())).unwrap();
    assert_eq!(output.pixels(), expected);
    assert_eq!(output.composed_pixels - before, 64, "one changed row");

    gfx.receive(
        &message([
            pdu(9, &[2, 0, 1, 0, 1, 0, 0x20]),
            fill_rects(2, [29; 4], &[[0, 0, 1, 1]]),
            pdu(15, &[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
        ]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    assert_ne!(output.pixels()[..4], expected[..4]);
    let before = output.composed_pixels;
    gfx.receive(&frame(4), &mut output, |_, _| Ok(())).unwrap();
    assert_eq!(output.pixels(), expected);
    assert_eq!(output.composed_pixels - before, 1, "covered mapping");
}

#[test]
fn progressive_shared_tile_refinement_with_a_new_context_reaches_the_desktop() {
    let (mut gfx, mut output) = setup();
    gfx.receive(
        &message([
            reset(64, 64),
            pdu(10, &[1, 0]),
            pdu(9, &[1, 0, 64, 0, 64, 0, 0x20]),
            pdu(15, &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
        ]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    let mut streams = Reader::new(include_bytes!("fixtures/progressive-upgrades.bin"));
    let expected = include_bytes!("fixtures/progressive-upgrades.bgra");
    for (frame, pixels) in expected.as_chunks::<{ 64 * 64 * 4 }>().0.iter().enumerate() {
        let context = if frame == 0 { 10u32 } else { 20u32 };
        let length = streams.u32_le().unwrap();
        let mut body = vec![1, 0, 9, 0];
        body.extend(context.to_le_bytes());
        body.push(0x20);
        body.extend(length.to_le_bytes());
        body.extend(streams.take(length as usize).unwrap());
        let frame_id = frame as u32 + 1;
        let mut completed = false;
        gfx.receive(
            &message([
                start(frame_id),
                pdu(2, &body),
                pdu(12, &frame_id.to_le_bytes()),
            ]),
            &mut output,
            |event, graphics| {
                if let FrameEvent::End { id, .. } = event {
                    assert_eq!(id, frame_id);
                    completed = true;
                    for (actual, expected) in graphics.pixels().iter().zip(pixels) {
                        assert!(actual.abs_diff(*expected) <= 1);
                    }
                }
                Ok(())
            },
        )
        .unwrap();
        assert!(completed);
        if frame == 1 {
            // The new bitmap now owns the shared tile's refinement state.
            gfx.receive(
                &message([pdu(3, &[1, 0, 10, 0, 0, 0])]),
                &mut output,
                |_, _| Ok(()),
            )
            .unwrap();
        }
    }
    streams.finish().unwrap();
}

#[test]
fn clarity_keeps_the_pipeline_but_disables_avc_in_every_version() {
    let limits = Limits::default();
    let gfx = Gfx::new(limits, false, BitmapCacheSize::Small);
    let bytes = gfx.capabilities();
    let mut reader = Reader::new(&bytes[8..]);
    let count = reader.u16_le().unwrap();
    assert_eq!(usize::from(count), CAPABILITIES.len());
    for _ in 0..count {
        let version = reader.u32_le().unwrap();
        assert_eq!(reader.u32_le().unwrap(), 4);
        let flags = reader.u32_le().unwrap();
        if version >= 0x000a_0002 {
            assert_ne!(flags & 0x20, 0);
            assert_eq!(flags & 0x40, 0);
        } else {
            assert_eq!(flags & 0x10, 0);
        }
        let mut confirm = Vec::new();
        for value in [version, 4, flags] {
            confirm.extend(value.to_le_bytes());
        }
        let mut graphics = Graphics::new(2, 2, limits).unwrap();
        let mut session = Gfx::new(limits, false, BitmapCacheSize::Small);
        session
            .receive(&message([pdu(19, &confirm)]), &mut graphics, |_, _| Ok(()))
            .unwrap();
        if version >= 0x000a_0002 {
            confirm[8..12].copy_from_slice(&(flags & !0x20).to_le_bytes());
            let mut session = Gfx::new(limits, false, BitmapCacheSize::Small);
            assert!(
                session
                    .receive(&message([pdu(19, &confirm)]), &mut graphics, |_, _| Ok(()))
                    .is_err()
            );
        }
    }
    reader.finish().unwrap();
    let config = crate::ClientConfig {
        graphics_pipeline: true,
        allow_lossy_bitmaps: false,
        frame_acknowledgements: std::num::NonZeroU32::new(3),
        ..crate::ClientConfig::default()
    };
    assert!(config.validate().is_ok());
    assert!(
        crate::ClientConfig {
            frame_acknowledgements: None,
            ..config
        }
        .validate()
        .is_err()
    );
}

#[test]
fn bandwidth_friendly_avc_offer_leaves_chroma_mode_to_the_server() {
    let limits = Limits::default();
    let offer = Gfx::new(limits, true, BitmapCacheSize::Standard).capabilities();
    let mut caps = Reader::new(&offer[8..]);
    for _ in 0..caps.u16_le().unwrap() {
        let version = caps.u32_le().unwrap();
        assert_eq!(caps.u32_le().unwrap(), 4);
        let flags = caps.u32_le().unwrap();
        assert_eq!(flags & 0x40, 0, "AVC444 preference in version {version:#x}");
        if version == 0x0008_0105 {
            assert_eq!(flags, 0x12, "RDP 8.1 AVC420 with SMALL_CACHE");
        }
        let confirm = [version, 4, flags]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>();
        let mut gfx = Gfx::new(limits, true, BitmapCacheSize::Standard);
        let mut output = Graphics::new(2, 2, limits).unwrap();
        gfx.receive(&message([pdu(19, &confirm)]), &mut output, |_, _| Ok(()))
            .unwrap();
        assert_eq!(gfx.avc_codec_negotiated(11), version >= 0x0008_0105);
        assert_eq!(gfx.avc_codec_negotiated(14), version >= 0x000a_0002);
        assert_eq!(gfx.avc_codec_negotiated(15), version >= 0x000a_0200);
    }
    caps.finish().unwrap();
}

#[test]
fn every_offered_version_decodes_the_baseline_desktop() {
    for allow_avc in [false, true] {
        let offered: Vec<_> = Gfx::new(Limits::default(), allow_avc, BitmapCacheSize::Small)
            .offered_capabilities()
            .collect();
        for (version, flags) in offered {
            let mut gfx = Gfx::new(Limits::default(), allow_avc, BitmapCacheSize::Small);
            let mut output = Graphics::new(2, 2, Limits::default()).unwrap();
            let confirm: Vec<_> = [version, 4, flags]
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect();
            let commands = message([
                pdu(19, &confirm),
                reset(2, 2),
                pdu(9, &[1, 0, 2, 0, 2, 0, 0x20]),
                pdu(15, &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
                start(1),
                fill([11, 22, 33, 0]),
                pdu(12, &1u32.to_le_bytes()),
            ]);
            let mut completed = 0;
            gfx.receive(&commands, &mut output, |event, graphics| {
                if matches!(
                    event,
                    FrameEvent::End {
                        id: 1,
                        total: 1,
                        ..
                    }
                ) {
                    completed += 1;
                    assert_eq!(graphics.pixels(), [11, 22, 33, 255].repeat(4));
                }
                Ok(())
            })
            .unwrap();
            assert_eq!(completed, 1);
        }
    }
}

#[test]
fn replacing_a_cache_slot_reuses_its_storage_and_restores_the_new_bitmap() {
    let (mut gfx, mut output) = setup_surface(4, 3, 0x21);
    let store = |rect: [u16; 4]| {
        let mut body = 1u16.to_le_bytes().to_vec();
        body.extend(7u64.to_le_bytes());
        body.extend(1u16.to_le_bytes());
        body.extend(rect.into_iter().flat_map(u16::to_le_bytes));
        pdu(6, &body)
    };
    let blank = [0, 0, 0, 255];
    let upper = [8, 9, 10, 11];
    let lower = [12, 13, 14, 15];
    gfx.receive(
        &message([
            start(1),
            fill_rects(1, upper, &[[0, 0, 4, 1]]),
            store([0, 0, 4, 1]),
        ]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    let allocation = gfx.cache[&1].pixels.as_ptr();
    assert_eq!(gfx.cache[&1].pixels, upper.repeat(4));
    let restore = [1u16, 1, 2, 0, 0, 2, 1]
        .into_iter()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    gfx.receive(
        &message([
            fill_rects(1, upper, &[[2, 1, 4, 2]]),
            fill_rects(1, lower, &[[2, 2, 4, 3]]),
            store([2, 1, 4, 3]),
            fill_rects(1, blank, &[[0, 0, 4, 3]]),
            pdu(7, &restore),
            pdu(12, &1u32.to_le_bytes()),
        ]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    let mut expected = [
        upper, upper, blank, blank, lower, lower, upper, upper, blank, blank, lower, lower,
    ];
    assert_eq!(gfx.surfaces[&1].pixels, expected.as_flattened());
    for pixel in &mut expected {
        pixel[3] = 255;
    }
    assert_eq!(output.pixels(), expected.as_flattened());
    assert_eq!(gfx.cache_bytes, 16);
    assert_eq!(gfx.cache[&1].pixels.as_ptr(), allocation);
    gfx.receive(&message([store([0, 0, 1, 1])]), &mut output, |_, _| Ok(()))
        .unwrap();
    assert_eq!(gfx.cache_bytes, 4);
    assert_ne!(gfx.cache[&1].pixels.as_ptr(), allocation);
}

#[test]
fn repeated_bitmap_blits_restore_only_changed_rows_and_covered_desktop_pixels() {
    let encode = |values: &[u16]| {
        values
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>()
    };
    let color = [25, 50, 75, 255];
    let mut store = vec![2, 0];
    store.extend(0u64.to_le_bytes());
    store.extend(encode(&[1, 1, 1, 5, 5]));
    for blit in [
        pdu(7, &encode(&[1, 1, 1, 2, 1])),
        pdu(5, &encode(&[2, 1, 1, 1, 5, 5, 1, 2, 1])),
    ] {
        let (mut gfx, mut output) = setup_desktop(8, 6);
        gfx.receive(
            &message([
                start(1),
                pdu(9, &[2, 0, 7, 0, 6, 0, 0x21]),
                fill_rects(2, color, &[[1, 1, 5, 5]]),
                pdu(6, &store),
                blit.clone(),
                pdu(12, &1u32.to_le_bytes()),
            ]),
            &mut output,
            |_, _| Ok(()),
        )
        .unwrap();
        let expected = output.pixels().to_vec();
        assert_eq!(expected.as_chunks::<32>().0[1][8..24], color.repeat(4));
        let frame = |id: u32| message([start(id), blit.clone(), pdu(12, &id.to_le_bytes())]);
        let before = output.composed_pixels;
        gfx.receive(&frame(2), &mut output, |_, _| Ok(())).unwrap();
        assert_eq!(output.composed_pixels - before, 0, "repeated blit");

        gfx.receive(
            &message([fill_rects(1, [17; 4], &[[2, 3, 6, 4]])]),
            &mut output,
            |_, _| Ok(()),
        )
        .unwrap();
        let before = output.composed_pixels;
        gfx.receive(&frame(3), &mut output, |_, _| Ok(())).unwrap();
        assert_eq!(output.pixels(), expected);
        assert_eq!(output.composed_pixels - before, 4, "one changed scanline");

        // A separate surface covers desktop pixels outside the blit. END_FRAME
        // still restores that part of surface 1 even when all blit bytes match.
        gfx.receive(
            &message([
                pdu(9, &[3, 0, 1, 0, 1, 0, 0x21]),
                fill_rects(3, [90; 4], &[[0, 0, 1, 1]]),
                pdu(15, &[3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            ]),
            &mut output,
            |_, _| Ok(()),
        )
        .unwrap();
        assert_ne!(output.pixels()[..4], expected[..4]);
        let before = output.composed_pixels;
        gfx.receive(&frame(4), &mut output, |_, _| Ok(())).unwrap();
        assert_eq!(output.pixels(), expected);
        assert_eq!(output.composed_pixels - before, 1, "covered mapping");
    }
}

#[test]
fn graphics_cache_copies_pixels_through_the_last_negotiated_slot() {
    for (standard, version, server_small, last_slot) in [
        (true, 0x000a_0701, false, 25_600u16),
        (true, 0x000a_0701, true, 4_096),
        (true, 0x000a_0301, false, 4_096),
        (false, 0x000a_0701, true, 4_096),
    ] {
        let limits = Limits::default();
        let cache_size = if standard {
            BitmapCacheSize::Standard
        } else {
            BitmapCacheSize::Small
        };
        let mut gfx = Gfx::new(limits, true, cache_size);
        let mut output = Graphics::new(2, 2, limits).unwrap();
        let capabilities = gfx.capabilities();
        let mut reader = Reader::new(&capabilities[8..]);
        let count = reader.u16_le().unwrap();
        let mut confirmed = None;
        for _ in 0..count {
            let v = reader.u32_le().unwrap();
            assert_eq!(reader.u32_le().unwrap(), 4);
            let flags = reader.u32_le().unwrap();
            if v == version {
                assert_eq!(flags & 2 != 0, !standard && v != 0x000a_0301);
                confirmed = Some([v, 4, flags | if server_small { 2 } else { 0 }]);
            }
        }
        let caps: Vec<_> = confirmed
            .unwrap()
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        let cache = |slot: u16| {
            let mut body = vec![1, 0];
            body.extend(0u64.to_le_bytes());
            body.extend([slot, 0, 0, 2, 2].into_iter().flat_map(u16::to_le_bytes));
            pdu(6, &body)
        };
        let restore: Vec<_> = [last_slot, 1, 1, 0, 0]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect();
        let color = [11, 22, 33, 255];
        gfx.receive(
            &message([
                pdu(19, &caps),
                reset(2, 2),
                pdu(9, &[1, 0, 2, 0, 2, 0, 0x20]),
                pdu(15, &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
                fill(color),
                cache(last_slot),
                fill([0; 4]),
                pdu(7, &restore),
            ]),
            &mut output,
            |_, _| Ok(()),
        )
        .unwrap();
        assert_eq!(output.pixels(), color.repeat(4));
        assert_eq!(gfx.cache_bytes, 16);
        assert_eq!(
            gfx.receive(&message([cache(last_slot + 1)]), &mut output, |_, _| Ok(())),
            Err(Error::Invalid("graphics cache slot"))
        );
    }
}

#[test]
fn codec_selection_respects_the_confirmed_version_and_avc_flags() {
    // The server can select 8.0 or 8.1 without AVC even when the client offered
    // H.264 for newer versions. The decoder must follow that selected set.
    for (version, flags, forbidden) in [
        (0x0008_0004u32, 2u32, &[11u16, 14, 15][..]),
        (0x0008_0105, 2, &[11, 14, 15][..]),
        (0x0008_0105, 0x12, &[14, 15][..]),
        (0x000a_0002, 2, &[15][..]),
        (0x000a_0301, 0x20, &[11, 14, 15][..]),
        (0x000a_0502, 0x22, &[11, 14, 15][..]),
        (0x000a_0600, 0x22, &[11, 14, 15][..]),
        (0x000a_0701, 0xa2, &[11, 14, 15][..]),
    ] {
        for &codec in forbidden {
            let mut gfx = Gfx::new(Limits::default(), true, BitmapCacheSize::Small);
            let mut output = Graphics::new(2, 2, Limits::default()).unwrap();
            let confirm: Vec<_> = [version, 4, flags]
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect();
            gfx.receive(
                &message([pdu(19, &confirm), reset(2, 2)]),
                &mut output,
                |_, _| Ok(()),
            )
            .unwrap();
            let mut bitmap = vec![1, 0];
            bitmap.extend(codec.to_le_bytes());
            bitmap.extend([0x20, 0, 0, 0, 0, 2, 0, 2, 0, 0, 0, 0, 0]);
            assert_eq!(
                gfx.receive(&message([pdu(1, &bitmap)]), &mut output, |_, _| Ok(())),
                Err(Error::Invalid("unnegotiated graphics AVC codec"))
            );
        }
    }
}

fn scaled_map(x: u32, y: u32, width: u32, height: u32) -> Vec<u8> {
    let mut body = vec![1, 0, 0, 0];
    body.extend([x, y, width, height].into_iter().flat_map(u32::to_le_bytes));
    pdu(0x17, &body)
}

#[test]
fn scaled_mapping_requires_negotiation_and_valid_dimensions() {
    for (version, flags, supported) in [
        (0x000a_0400u32, 2, false),
        (0x000a_0502, 2, true),
        (0x000a_0600, 2, true),
        (0x000a_0701, 2, true),
        (0x000a_0701, 0x82, false),
    ] {
        let mut gfx = Gfx::new(Limits::default(), true, BitmapCacheSize::Small);
        let mut output = Graphics::new(2, 2, Limits::default()).unwrap();
        let confirm: Vec<_> = [version, 4, flags]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        gfx.receive(
            &message([
                pdu(19, &confirm),
                reset(2, 2),
                pdu(9, &[1, 0, 2, 0, 2, 0, 0x20]),
            ]),
            &mut output,
            |_, _| Ok(()),
        )
        .unwrap();
        let mut map = |w, h| {
            gfx.receive(&message([scaled_map(0, 0, w, h)]), &mut output, |_, _| {
                Ok(())
            })
        };
        assert_eq!(map(1, 1).is_ok(), supported);
        assert!(map(0, 2).is_err());
        assert!(map(2, u32::MAX).is_err());
    }
}

#[test]
fn scaled_surface_filters_at_pixel_centres_and_remaps_with_the_same_clip() {
    let (mut gfx, mut output) = setup();
    let red = [0, 0, 240, 255];
    let black = [0, 0, 0, 255];
    gfx.receive(
        &message([fill_rects(1, red, &[[0, 0, 1, 2]]), scaled_map(0, 0, 4, 2)]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(output.pixels(), [red, [0, 0, 180, 255]].concat().repeat(2));
    gfx.receive(&message([scaled_map(0, 0, 6, 2)]), &mut output, |_, _| {
        Ok(())
    })
    .unwrap();
    assert_eq!(output.pixels(), red.repeat(4));
    gfx.receive(
        &message([pdu(15, &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(output.pixels(), [red, black].concat().repeat(2));
    gfx.receive(&message([scaled_map(1, 1, 1, 1)]), &mut output, |_, _| {
        Ok(())
    })
    .unwrap();
    assert_eq!(
        output.pixels(),
        [red, black, red, [0, 0, 120, 255]].concat()
    );
}

#[test]
fn scaled_mapping_projects_partial_damage_without_repainting_the_desktop() {
    let (mut gfx, mut output) = setup_desktop(32, 32);
    gfx.receive(&message([scaled_map(1, 2, 64, 64)]), &mut output, |_, _| {
        Ok(())
    })
    .unwrap();
    let before = output.composed_pixels;
    gfx.receive(
        &message([fill_rects(1, [240, 0, 0, 255], &[[4, 4, 5, 5]])]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(output.composed_pixels - before, 16);
    let pixel = |x: usize, y: usize| output.pixels()[4 * (y * 32 + x)];
    assert_eq!(
        [
            pixel(7, 9),
            pixel(8, 9),
            pixel(9, 10),
            pixel(11, 12),
            pixel(12, 12)
        ],
        [0, 15, 135, 15, 0]
    );
}

#[test]
fn unknown_capability_sets_are_ignored_without_advancing_negotiation() {
    let mut gfx = Gfx::new(Limits::default(), true, BitmapCacheSize::Small);
    let mut output = Graphics::new(2, 2, Limits::default()).unwrap();
    let unknown: Vec<_> = [0x1234_5678u32, 8, 0, 0]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    gfx.receive(&message([pdu(19, &unknown)]), &mut output, |_, _| Ok(()))
        .unwrap();
    assert_eq!(gfx.version, None);
    let confirm: Vec<_> = [0x0008_0004u32, 4, 2]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    gfx.receive(
        &message([pdu(19, &confirm), reset(2, 2)]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(gfx.version, Some(0x0008_0004));
    gfx.receive(&message([pdu(19, &unknown)]), &mut output, |_, _| Ok(()))
        .unwrap();
    assert_eq!(gfx.version, Some(0x0008_0004));

    // Unknown formats still have to obey their enclosing PDU lengths.
    let mut fresh = Gfx::new(Limits::default(), true, BitmapCacheSize::Small);
    assert_eq!(
        fresh.receive(&message([pdu(19, &unknown[..12])]), &mut output, |_, _| Ok(
            ()
        )),
        Err(Error::Truncated)
    );
}

fn start(id: u32) -> Vec<u8> {
    let mut bytes = vec![0; 4];
    bytes.extend(id.to_le_bytes());
    pdu(11, &bytes)
}

fn fill(color: [u8; 4]) -> Vec<u8> {
    fill_rects(1, color, &[[0, 0, 2, 2]])
}

fn fill_rects(surface: u16, color: [u8; 4], rects: &[[u16; 4]]) -> Vec<u8> {
    let mut bytes = surface.to_le_bytes().to_vec();
    bytes.extend(color);
    bytes.extend((rects.len() as u16).to_le_bytes());
    bytes.extend(rects.iter().flatten().flat_map(|value| value.to_le_bytes()));
    pdu(4, &bytes)
}

#[test]
fn solid_fill_writes_full_bands_and_partial_rows_with_the_wire_color() {
    let (mut gfx, mut output) = setup_surface(9, 7, 0x21);
    let color = [23, 67, 91, 37];
    let blank = [0, 0, 0, 255];
    FILL_SPANS.set(0);
    gfx.receive(
        &message([
            start(1),
            fill_rects(
                1,
                color,
                &[
                    [0, 1, 9, 3],
                    [1, 4, 3, 6],
                    [8, 6, 9, 7],
                    [9, 0, 9, 7],
                    [0, 7, 9, 7],
                ],
            ),
        ]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    assert!(
        output
            .pixels()
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| *p == blank)
    );
    gfx.receive(
        &message([pdu(12, &1u32.to_le_bytes())]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    for (i, (stored, visible)) in gfx.surfaces[&1]
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(output.pixels().as_chunks::<4>().0)
        .enumerate()
    {
        let (x, y) = (i % 9, i / 9);
        let filled =
            (1..3).contains(&y) || ((1..3).contains(&x) && (4..6).contains(&y)) || (x, y) == (8, 6);
        assert_eq!(*stored, if filled { color } else { blank });
        assert_eq!(*visible, if filled { [23, 67, 91, 255] } else { blank });
    }
    assert_eq!(FILL_SPANS.get(), 4);
}

#[test]
fn repeated_solid_fill_repaints_only_the_rows_that_lost_the_color() {
    let (mut gfx, mut output) = setup_surface(64, 64, 0x21);
    let color = [21, 42, 63, 84];
    let area = [[4, 0, 60, 64]];
    let mut paint = |output: &mut Graphics, id, pixel, rects: &[[u16; 4]]| {
        gfx.receive(
            &message([
                start(id),
                fill_rects(1, pixel, rects),
                pdu(12, &id.to_le_bytes()),
            ]),
            output,
            |_, _| Ok(()),
        )
        .unwrap();
    };
    paint(&mut output, 1, color, &area);
    paint(&mut output, 2, [90, 80, 70, 60], &[[4, 31, 60, 32]]);
    let before = output.composed_pixels;
    paint(&mut output, 3, color, &area);
    for row in output.pixels().as_chunks::<4>().0.as_chunks::<64>().0 {
        assert!(
            row[..4]
                .iter()
                .chain(&row[60..])
                .all(|p| *p == [0, 0, 0, 255])
        );
        assert!(row[4..60].iter().all(|p| *p == [21, 42, 63, 255]));
    }
    assert_eq!(output.composed_pixels - before, 56);
    let before = output.composed_pixels;
    paint(&mut output, 4, color, &area);
    assert_eq!(output.composed_pixels, before);
    // An alpha-only fill still changes the offscreen surface used by later blits.
    paint(&mut output, 5, [21, 42, 63, 99], &area);
    for row in gfx.surfaces[&1]
        .pixels
        .as_chunks::<4>()
        .0
        .as_chunks::<64>()
        .0
    {
        assert!(row[4..60].iter().all(|p| p[3] == 99));
    }
}

#[test]
fn sparse_frame_composes_only_the_two_updated_corners() {
    let (mut gfx, mut output) = setup_desktop(320, 200);
    let before = output.composed_pixels;
    let color = [10, 20, 30, 255];
    gfx.receive(
        &message([
            start(1),
            fill_rects(1, color, &[[0, 0, 1, 1], [319, 199, 320, 200]]),
        ]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    let blank = [0, 0, 0, 255];
    assert_eq!(&output.pixels()[..4], &blank);
    gfx.receive(
        &message([pdu(12, &1u32.to_le_bytes())]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    for (i, pixel) in output.pixels().as_chunks::<4>().0.iter().enumerate() {
        assert_eq!(
            pixel,
            if i == 0 || i == 320 * 200 - 1 {
                &color
            } else {
                &blank
            }
        );
    }
    assert_eq!(output.composed_pixels - before, 2);
}

#[test]
fn repeated_output_mapping_copies_only_unsynchronized_pixels() {
    let (mut gfx, mut output) = setup_desktop(64, 32);
    let map = pdu(15, &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    output.take_damage();
    let initial = output.composed_pixels;
    gfx.receive(&message([map.clone()]), &mut output, |_, _| Ok(()))
        .unwrap();
    assert_eq!(output.composed_pixels - initial, 0);
    assert!(output.damage_regions().is_empty());

    let color = [11, 22, 33, 255];
    gfx.receive(
        &message([
            start(1),
            fill_rects(1, color, &[[63, 31, 64, 32]]),
            map.clone(),
            pdu(12, &1u32.to_le_bytes()),
        ]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(output.composed_pixels - initial, 1);
    assert!(output.pixels().ends_with(&color));

    // A second surface covers the corner. Mapping the first one again must
    // restore its contents even without any new drawing orders on it.
    gfx.receive(
        &message([
            pdu(9, &[2, 0, 1, 0, 1, 0, 0x20]),
            pdu(15, &[2, 0, 0, 0, 63, 0, 0, 0, 31, 0, 0, 0]),
        ]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    assert!(output.pixels().ends_with(&[0, 0, 0, 255]));
    let before_restore = output.composed_pixels;
    gfx.receive(&message([map]), &mut output, |_, _| Ok(()))
        .unwrap();
    assert!(output.pixels().ends_with(&color));
    assert_eq!(output.composed_pixels - before_restore, 1);
}

#[test]
fn mapping_back_onscreen_shows_changes_made_while_offscreen() {
    let (mut gfx, mut output) = setup();
    let map_at = |x: u32| {
        let mut body = vec![1, 0, 0, 0];
        body.extend(x.to_le_bytes());
        body.extend(0u32.to_le_bytes());
        message([pdu(15, &body)])
    };
    let color = [9, 18, 27, 255];
    gfx.receive(&map_at(2), &mut output, |_, _| Ok(())).unwrap();
    gfx.receive(&message([fill(color)]), &mut output, |_, _| Ok(()))
        .unwrap();
    assert_eq!(output.pixels(), [0, 0, 0, 255].repeat(4));
    gfx.receive(&map_at(0), &mut output, |_, _| Ok(())).unwrap();
    assert_eq!(output.pixels(), color.repeat(4));
}

#[test]
fn a_distant_fill_keeps_an_already_fragmented_frame_sparse() {
    let (mut gfx, mut output) = setup_desktop(320, 200);
    let before = output.composed_pixels;
    let color = [31, 57, 89, 255];
    let mut rects: Vec<_> = (0..32).map(|i| [0, 2 * i, 1, 2 * i + 1]).collect();
    rects.push([319, 199, 320, 200]);
    gfx.receive(
        &message([
            start(1),
            fill_rects(1, color, &rects),
            pdu(12, &1u32.to_le_bytes()),
        ]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    for (index, pixel) in output.pixels().as_chunks::<4>().0.iter().enumerate() {
        let (x, y) = (index % 320, index / 320);
        let painted = (x == 0 && y < 64 && y.is_multiple_of(2)) || (x, y) == (319, 199);
        assert_eq!(*pixel, if painted { color } else { [0, 0, 0, 255] });
    }
    // With 32 slots, joining two neighbors in the left column adds one pixel.
    let copied = output.composed_pixels - before;
    assert!(copied <= 34, "copied {copied} pixels for 33 changed pixels");
}

#[test]
fn fragmented_updates_keep_both_columns_without_filling_the_gap() {
    let (mut gfx, mut output) = setup_desktop(320, 200);
    let rects: Vec<_> = (0..64)
        .map(|i| {
            let x = if i % 2 == 0 { 0 } else { 319 };
            let y = (i / 2) * 3;
            [x, y, x + 1, y + 1]
        })
        .collect();
    let color = [11, 22, 33, 255];
    gfx.receive(
        &message([start(2), fill_rects(1, color, &rects)]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    let regions = gfx.surfaces[&1].damage.regions();
    assert!(regions.len() <= DamageRegions::MAX_RECTS);
    assert!(regions.iter().all(|rect| rect.width == 1));
    gfx.receive(
        &message([pdu(12, &2u32.to_le_bytes())]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    for (i, pixel) in output.pixels().as_chunks::<4>().0.iter().enumerate() {
        let filled = matches!(i % 320, 0 | 319) && (i / 320).is_multiple_of(3) && i / 320 <= 93;
        assert_eq!(pixel, if filled { &color } else { &[0, 0, 0, 255] });
    }
}

#[test]
fn overlapping_fills_revisit_earlier_damage_after_regions_grow() {
    let (mut gfx, mut output) = setup_desktop(96, 128);
    let before = output.composed_pixels;
    let left = [90, 0, 0, 255];
    let bottom = [0, 80, 0, 255];
    let right = [0, 0, 70, 255];
    gfx.receive(
        &message([
            start(1),
            fill_rects(1, left, &[[0, 0, 32, 96], [80, 0, 81, 1]]),
            fill_rects(1, bottom, &[[0, 64, 64, 128]]),
            fill_rects(1, right, &[[32, 0, 64, 128]]),
            pdu(12, &1u32.to_le_bytes()),
        ]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    for (i, pixel) in output.pixels().as_chunks::<4>().0.iter().enumerate() {
        let expected = match (i % 96, i / 96) {
            (0..32, 0..64) | (80, 0) => left,
            (0..32, _) => bottom,
            (32..64, _) => right,
            _ => [0, 0, 0, 255],
        };
        assert_eq!(pixel, &expected);
    }
    assert_eq!(output.composed_pixels - before, 64 * 128 + 1);
}

#[test]
fn updating_an_overlapped_surface_restores_its_complete_mapped_image() {
    let (mut gfx, mut output) = setup_desktop(4, 1);
    let first = [10, 20, 30, 255];
    let second = [40, 50, 60, 255];
    let packet = message([
        start(1),
        fill_rects(1, first, &[[0, 0, 4, 1]]),
        pdu(12, &1u32.to_le_bytes()),
        pdu(9, &[2, 0, 2, 0, 1, 0, 0x20]),
        pdu(15, &[2, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]),
        start(2),
        fill_rects(2, second, &[[0, 0, 2, 1]]),
        pdu(12, &2u32.to_le_bytes()),
    ]);
    gfx.receive(&packet, &mut output, |_, _| Ok(())).unwrap();
    assert_eq!(output.pixels(), [first, second, second, first].concat());
    let edit = [70, 80, 90, 255];
    let before = output.composed_pixels;
    gfx.receive(
        &message([
            start(3),
            fill_rects(1, edit, &[[0, 0, 1, 1]]),
            pdu(12, &3u32.to_le_bytes()),
        ]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(output.pixels(), [edit, first, first, first].concat());
    assert_eq!(output.composed_pixels - before, 3);

    // A repeated display layout at the same resolution must not bring the
    // older pixels from surface 2 back to the front.
    output.take_damage();
    let before_reset = output.composed_pixels;
    let mut layouts = Vec::new();
    gfx.receive(&message([reset(4, 1)]), &mut output, |event, _| {
        if let FrameEvent::Reset { width, height } = event {
            layouts.push((width, height));
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(layouts, [(4, 1)]);
    assert_eq!(output.pixels(), [edit, first, first, first].concat());
    assert_eq!(output.composed_pixels, before_reset);
    assert!(output.damage_regions().is_empty());

    // Surface 2 starts at desktop x=1. Restoring it again needs both of
    // its local pixels, including the one at local x=0.
    gfx.receive(
        &message([pdu(15, &[2, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0])]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(output.pixels(), [edit, second, second, first].concat());

    // Even filling an already-matching pixel updates surface 1's mapping at END.
    let before = output.composed_pixels;
    gfx.receive(
        &message([
            start(4),
            fill_rects(1, edit, &[[0, 0, 1, 1]]),
            pdu(12, &4u32.to_le_bytes()),
        ]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(output.pixels(), [edit, first, first, first].concat());
    assert_eq!(output.composed_pixels - before, 2);
}

#[test]
fn bitmap_updates_repaint_only_the_pixels_overwritten_on_the_mapped_surface() {
    let (mut gfx, mut output) = setup_desktop(12, 1);
    let background = [11, 22, 33, 255];
    let edit = [40, 50, 60, 255];
    gfx.receive(
        &message([fill_rects(1, background, &[[0, 0, 12, 1]])]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    let classic_pixel = [77, 88, 99, 255];
    for x in [1u16, 10] {
        let mut bitmap: Vec<_> = [1, 1, x, 0, x, 0, 1, 1, 32, 0, 4]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect();
        bitmap.extend(classic_pixel);
        output.bitmap_update(&bitmap).unwrap();
        assert_eq!(
            output.pixels().as_chunks::<4>().0[usize::from(x)],
            classic_pixel
        );
    }
    let before = output.composed_pixels;
    gfx.receive(
        &message([fill_rects(1, edit, &[[5, 0, 6, 1]])]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    let mut expected = [background; 12];
    expected[5] = edit;
    assert_eq!(output.pixels(), expected.as_flattened());
    assert_eq!(output.composed_pixels - before, 3);
}

#[test]
fn frame_timing_tracks_only_completed_frames_and_their_bitmap_commands() {
    let (mut gfx, mut output) = setup_desktop(64, 64);
    let epoch = Instant::now();
    let send = |gfx: &mut Gfx, output: &mut Graphics, pdus: Vec<Vec<u8>>, times: &[u64]| {
        let mut times = times.iter();
        gfx.receive_with_clock(
            &message(pdus),
            output,
            |_, _| Ok(()),
            || epoch + Duration::from_millis(*times.next().unwrap()),
        )
        .unwrap();
    };
    let end = |id: u32| pdu(12, &id.to_le_bytes());
    let raw = pdu(
        1,
        &[
            1, 0, 0, 0, 0x20, 0, 0, 0, 0, 1, 0, 1, 0, 4, 0, 0, 0, 1, 2, 3, 255,
        ],
    );
    let data = include_bytes!("fixtures/progressive-standard.bin");
    let mut body = vec![1, 0, 9, 0, 10, 0, 0, 0, 0x20];
    body.extend((data.len() as u32).to_le_bytes());
    body.extend(data);

    send(
        &mut gfx,
        &mut output,
        vec![raw.clone(), start(1), raw.clone()],
        &[0, 2, 4],
    );
    assert_eq!(gfx.take_frame_timing(), None);
    send(
        &mut gfx,
        &mut output,
        vec![pdu(2, &body), end(1), start(2), raw],
        &[10, 11, 13, 15, 20, 30, 31, 35],
    );
    let ms = Duration::from_millis;
    assert_eq!(
        gfx.take_frame_timing(),
        Some(GraphicsFrameTiming {
            frames: 1,
            span: ms(20),
            max_span: ms(20),
            wire_to_surface: ms(7),
            max_wire_to_surface: ms(7),
            codec_time: [ms(5), ms(0), ms(2), ms(0)],
            raster_time: ms(2),
            raster_tiles: 1,
            raster_batches: [0, 1, 0, 0],
        })
    );
    send(
        &mut gfx,
        &mut output,
        vec![end(2), start(3), end(3), start(4)],
        &[50, 60, 61, 70],
    );
    assert_eq!(
        gfx.take_frame_timing(),
        Some(GraphicsFrameTiming {
            frames: 2,
            span: ms(21),
            max_span: ms(20),
            wire_to_surface: ms(4),
            max_wire_to_surface: ms(4),
            codec_time: [ms(0), ms(0), ms(4), ms(0)],
            ..GraphicsFrameTiming::default()
        })
    );
    gfx.deactivate();
    output.cancel_frame();
    assert_eq!(gfx.take_frame_timing(), None);
    send(&mut gfx, &mut output, vec![start(4), end(4)], &[100, 107]);
    assert_eq!(gfx.take_frame_timing().unwrap().span, ms(7));
}

fn map_window(
    surface: u16,
    window: u64,
    mapped: (u32, u32),
    target: Option<(u32, u32)>,
) -> Vec<u8> {
    let mut body = surface.to_le_bytes().to_vec();
    body.extend(window.to_le_bytes());
    body.extend(mapped.0.to_le_bytes());
    body.extend(mapped.1.to_le_bytes());
    if let Some((w, h)) = target {
        body.extend(w.to_le_bytes());
        body.extend(h.to_le_bytes());
    }
    pdu(if target.is_some() { 0x18 } else { 0x15 }, &body)
}
#[test]
fn enhanced_remote_app_maps_only_completed_regions_and_rejects_id_aliases() {
    let (mut gfx, mut desktop) = setup();
    let pixels = desktop.pixels().to_vec();
    let mut apply = |g: &mut Gfx, commands: Vec<Vec<u8>>| {
        g.receive(&message(commands), &mut desktop, |_, _| Ok(()))
    };
    assert!(apply(&mut gfx, vec![map_window(1, 42, (2, 2), None)]).is_err());
    gfx.remote_app = true;
    for invalid in [
        map_window(4, 42, (1, 1), None),
        map_window(1, 1 << 32 | 42, (1, 1), None),
        map_window(1, 42, (3, 2), None),
        map_window(1, 42, (0, 1), None),
        map_window(1, 42, (1, 1), Some((0, 1))),
    ] {
        assert!(apply(&mut gfx, vec![invalid]).is_err());
    }
    apply(
        &mut gfx,
        vec![
            start(7),
            map_window(1, 42, (1, 2), None),
            fill([1, 2, 3, 0]),
        ],
    )
    .unwrap();
    assert!(gfx.window_image(42).is_none());
    assert!(apply(&mut gfx, vec![pdu(12, &7u32.to_le_bytes())]).unwrap());
    let first = gfx.window_image(42).unwrap().clone();
    assert_eq!(first.size(), (1, 2));
    assert_eq!(first.pixels(), [1, 2, 3, 255].repeat(2));
    apply(
        &mut gfx,
        vec![
            start(8),
            map_window(1, 42, (2, 2), Some((4, 4))),
            fill([11, 22, 33, 0]),
        ],
    )
    .unwrap();
    assert_eq!(gfx.window_image(42).unwrap(), &first);
    apply(&mut gfx, vec![pdu(12, &8u32.to_le_bytes())]).unwrap();
    let second = gfx.window_image(42).unwrap();
    assert_eq!(second.size(), (4, 4));
    assert_eq!(second.pixels(), [11, 22, 33, 255].repeat(16));
    assert_eq!(first.pixels(), [1, 2, 3, 255].repeat(2));
    apply(&mut gfx, vec![pdu(10, &1u16.to_le_bytes())]).unwrap();
    assert!(gfx.window_image(42).is_none());
    assert_eq!(desktop.pixels(), pixels);
}

#[test]
fn frame_callbacks_observe_each_complete_frame_in_a_coalesced_message() {
    let (mut gfx, mut output) = setup();
    let mut frames = Vec::new();
    let packet = message([
        start(7),
        fill([1, 2, 3, 0]),
        pdu(0x1234, &[0xaa, 0xbb]),
        pdu(12, &7u32.to_le_bytes()),
        start(8),
        fill([4, 5, 6, 0]),
        pdu(12, &8u32.to_le_bytes()),
        start(9),
        fill([7, 8, 9, 0]),
    ]);
    gfx.receive(&packet, &mut output, |event, graphics| {
        if let FrameEvent::End { id, total, .. } = event {
            frames.push((id, total, graphics.pixels().to_vec()));
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(frames.len(), 2);
    assert_eq!(
        (&frames[0].0, &frames[0].1, &frames[0].2[..4]),
        (&7, &1, &[1, 2, 3, 255][..])
    );
    assert_eq!(
        (&frames[1].0, &frames[1].1, &frames[1].2[..4]),
        (&8, &2, &[4, 5, 6, 255][..])
    );
    assert!(output.frame_in_progress());
    assert_eq!(&output.pixels()[..4], &[4, 5, 6, 255]);
}

#[test]
fn unknown_commands_leave_negotiation_and_framing_checks_intact() {
    let limits = Limits::default();
    let mut gfx = Gfx::new(limits, true, BitmapCacheSize::Small);
    let mut output = Graphics::new(2, 2, limits).unwrap();
    let unknown = pdu(0x1234, &[0xaa, 0xbb]);
    assert!(
        !gfx.receive(&message([unknown.clone()]), &mut output, |_, _| Ok(()))
            .unwrap()
    );
    // Neither the early frame nor the early reset may change the desktop.
    assert!(
        !gfx.receive(
            &message([start(7), reset(3, 3)]),
            &mut output,
            |_, _| panic!("unexpected frame before negotiation")
        )
        .unwrap()
    );
    assert_eq!((output.width(), output.height()), (2, 2));

    let (mut gfx, mut output) = setup();
    let mut truncated = unknown;
    truncated.pop();
    assert_eq!(
        gfx.receive(&message([truncated]), &mut output, |_, _| Ok(())),
        Err(Error::Truncated)
    );
    assert_eq!(
        gfx.receive(&message([pdu(0x17, &[0; 20])]), &mut output, |_, _| Ok(())),
        Err(Error::Invalid("graphics surface ID"))
    );
    assert_eq!(
        gfx.receive(&message([pdu(0x18, &[0; 26])]), &mut output, |_, _| Ok(())),
        Err(Error::Invalid("unnegotiated RemoteApp mapping"))
    );
}

#[test]
fn unexpected_commands_do_not_discard_the_rest_of_a_graphics_message() {
    let limits = Limits::default();
    let mut gfx = Gfx::new(limits, true, BitmapCacheSize::Small);
    let mut output = Graphics::new(2, 2, limits).unwrap();
    let confirm = |v: u32| {
        pdu(
            19,
            &[v, 4, 2]
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>(),
        )
    };
    let color = [51, 73, 97, 255];
    let flagged = |mut pdu: Vec<u8>| {
        pdu[2..4].copy_from_slice(&0x8000u16.to_le_bytes());
        pdu
    };
    gfx.receive(
        &message([
            flagged(reset(4, 4)), // before confirmation
            confirm(VERSION_107),
            flagged(start(5)), // drawing must wait for RESET_GRAPHICS
            reset(2, 2),
            pdu(9, &[1, 0, 2, 0, 2, 0, 0x20]),
            pdu(15, &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            flagged(confirm(VERSION_81)), // duplicate confirmation cannot renegotiate the channel
            flagged(gfx.capabilities()),  // client-to-server only
            flagged(pdu(0x1234, &[0xaa])),
            Gfx::acknowledge(5, 1, 0),
            fill(color),
        ]),
        &mut output,
        |event, _| {
            assert!(matches!(
                event,
                FrameEvent::Reset {
                    width: 2,
                    height: 2
                }
            ));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(gfx.version, Some(VERSION_107));
    assert_eq!(output.pixels(), color.repeat(4));
    assert_eq!(
        gfx.receive(&message([flagged(start(6))]), &mut output, |_, _| Ok(())),
        Err(Error::Invalid("graphics PDU header"))
    );
}

#[test]
fn reset_preserves_surface_and_cache_lifetimes() {
    let (mut gfx, mut output) = setup();
    let mut cache = vec![1, 0];
    cache.extend([0; 8]);
    cache.extend([1, 0, 0, 0, 0, 0, 2, 0, 2, 0]);
    let restore = pdu(7, &[1, 0, 1, 0, 1, 0, 0, 0, 0, 0]);
    gfx.receive(
        &message([
            fill([3, 4, 5, 255]),
            pdu(6, &cache),
            reset(3, 3),
            fill([0; 4]),
            restore,
        ]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!((output.width(), output.height()), (3, 3));
    assert_eq!(&output.pixels()[..4], &[3, 4, 5, 255]);
    assert_eq!(gfx.cache.len(), 1);
    assert_eq!(gfx.surfaces.len(), 1);

    // Share reactivation can replace the desktop before the next GFX reset.
    output.resize(3, 3).unwrap();
    assert_eq!(&output.pixels()[..4], &[0, 0, 0, 255]);
    gfx.receive(&message([reset(3, 3)]), &mut output, |_, _| Ok(()))
        .unwrap();
    assert_eq!(&output.pixels()[..4], &[3, 4, 5, 255]);
}

#[test]
fn uncompressed_bitmap_is_top_down_and_records_actual_codec() {
    let (mut gfx, mut output) = setup();
    let mut bitmap = vec![1, 0, 0, 0, 0x20, 0, 0, 0, 0, 2, 0, 2, 0];
    bitmap.extend(16u32.to_le_bytes());
    bitmap.extend([1, 2, 3, 0, 4, 5, 6, 0, 7, 8, 9, 0, 10, 11, 12, 0]);
    gfx.receive(&message([pdu(1, &bitmap)]), &mut output, |_, _| Ok(()))
        .unwrap();
    assert_eq!(
        output.pixels(),
        &[1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255]
    );
    assert_eq!(gfx.codec(), Some(crate::GraphicsCodec::Raw));
}

#[test]
fn moving_pixels_with_surface_copy_and_repaint_marks_both_areas() {
    let (mut gfx, mut output) = setup();
    let mut bitmap = vec![1, 0, 0, 0, 0x20, 0, 0, 0, 0, 2, 0, 2, 0];
    bitmap.extend(16u32.to_le_bytes());
    bitmap.extend([1, 0, 0, 255, 2, 0, 0, 255, 3, 0, 0, 255, 4, 0, 0, 255]);
    gfx.receive(&message([pdu(1, &bitmap)]), &mut output, |_, _| Ok(()))
        .unwrap();
    output.take_damage();

    // Move the left column one pixel right, then repaint its old position.
    let copy = pdu(5, &[1, 0, 1, 0, 0, 0, 0, 0, 1, 0, 2, 0, 1, 0, 1, 0, 0, 0]);
    let repaint = pdu(4, &[1, 0, 9, 0, 0, 255, 1, 0, 0, 0, 0, 0, 1, 0, 2, 0]);
    gfx.receive(&message([copy, repaint]), &mut output, |_, _| Ok(()))
        .unwrap();
    assert_eq!(
        output.pixels(),
        &[9, 0, 0, 255, 1, 0, 0, 255, 9, 0, 0, 255, 3, 0, 0, 255]
    );
    assert_eq!(
        output.take_damage(),
        Some(crate::graphics::Damage {
            x: 0,
            y: 0,
            width: 2,
            height: 2
        })
    );
}

#[test]
fn copying_a_surface_onto_itself_restores_only_overwritten_output() {
    let (mut gfx, mut output) = setup_desktop(64, 32);
    let color = [11, 22, 33, 255];
    let copy: Vec<_> = [1u16, 1, 0, 0, 64, 32, 1, 0, 0]
        .into_iter()
        .flat_map(u16::to_le_bytes)
        .collect();
    let frame = |id: u32| message([start(id), pdu(5, &copy), pdu(12, &id.to_le_bytes())]);
    gfx.receive(
        &message([fill_rects(1, color, &[[0, 0, 64, 32]])]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    output.take_damage();
    let before = output.composed_pixels;
    COPY_SPANS.set(0);
    gfx.receive(&frame(1), &mut output, |_, _| Ok(())).unwrap();
    assert_eq!(output.composed_pixels - before, 0);
    assert_eq!(COPY_SPANS.get(), 0);
    assert!(output.take_damage().is_none());

    // Another mapped surface covers the last pixel of the first surface.
    gfx.receive(
        &message([
            pdu(9, &[2, 0, 1, 0, 1, 0, 0x20]),
            pdu(15, &[2, 0, 0, 0, 63, 0, 0, 0, 31, 0, 0, 0]),
        ]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    assert!(output.pixels().ends_with(&[0, 0, 0, 255]));
    let before = output.composed_pixels;
    gfx.receive(&frame(2), &mut output, |_, _| Ok(())).unwrap();
    assert!(output.pixels().ends_with(&color));
    assert_eq!(output.composed_pixels - before, 1);
    assert_eq!(COPY_SPANS.get(), 0);
}

#[test]
fn overlapping_surface_copies_preserve_pixels_in_each_direction() {
    let (mut gfx, mut output) = setup_desktop(4, 4);
    let mut bitmap = vec![1, 0, 0, 0, 0x20, 0, 0, 0, 0, 4, 0, 4, 0];
    bitmap.extend(64u32.to_le_bytes());
    let original: Vec<_> = (0..16).flat_map(|n| [n, 0, 0, 255]).collect();
    bitmap.extend(&original);
    for (left, top, destinations) in [
        (0u16, 0u16, &[(1u16, 0u16)][..]),
        (1, 0, &[(0, 0)]),
        (0, 0, &[(0, 1)]),
        (0, 1, &[(0, 0)]),
        (0, 0, &[(1, 1)]),
        (1, 1, &[(0, 0)]),
        (0, 0, &[(1, 0), (1, 1)]),
    ] {
        gfx.receive(&message([pdu(1, &bitmap)]), &mut output, |_, _| Ok(()))
            .unwrap();
        output.take_damage();
        let mut body: Vec<_> = [
            1,
            1,
            left,
            top,
            left + 3,
            top + 3,
            destinations.len() as u16,
        ]
        .into_iter()
        .flat_map(u16::to_le_bytes)
        .collect();
        let mut expected = original.clone();
        for &(x, y) in destinations {
            body.extend(x.to_le_bytes());
            body.extend(y.to_le_bytes());
            for row in 0..3 {
                let src = usize::from((top + row) * 4 + left) * 4;
                let dst = usize::from((y + row) * 4 + x) * 4;
                expected[dst..dst + 12].copy_from_slice(&original[src..src + 12]);
            }
        }
        assert!(
            gfx.receive(&message([pdu(5, &body)]), &mut output, |_, _| Ok(()))
                .unwrap()
        );
        assert_eq!(output.pixels(), expected);
        if let [point] = destinations {
            assert_eq!(
                output.take_damage(),
                Some(crate::graphics::Damage {
                    x: point.0,
                    y: point.1,
                    width: 3,
                    height: 3,
                })
            );
        }
    }
}

#[test]
fn full_width_bitmap_transfers_copy_one_span_only_when_both_strides_match() {
    let (mut gfx, _) = setup_surface(3, 4, 0x21);
    let surface = gfx.surfaces.get_mut(&1).unwrap();
    for (left, right, stride, expected_spans) in [(0, 3, 3, 1), (0, 3, 4, 2), (1, 3, 2, 2)] {
        let rect = Rect {
            left,
            top: 1,
            right,
            bottom: 3,
        };
        let source: Vec<u8> = (0..(2 * stride * 4) as u8).collect();
        surface.pixels.fill(255);
        let spans = std::cell::Cell::new(0);
        surface.put_with(rect, &source, stride, |target, source| {
            spans.update(|count| count + 1);
            target.copy_from_slice(source);
        });
        for (index, pixel) in surface.pixels.as_chunks::<4>().0.iter().enumerate() {
            let (x, y) = (index % 3, index / 3);
            if (1..3).contains(&y) && (usize::from(left)..usize::from(right)).contains(&x) {
                let start = ((y - 1) * stride + x - usize::from(left)) * 4;
                assert_eq!(pixel, &source[start..start + 4]);
            } else {
                assert_eq!(pixel, &[255; 4]);
            }
        }
        assert_eq!(spans.get(), expected_spans);
    }
}

#[test]
fn full_width_scroll_moves_one_span_and_preserves_the_overlapping_source() {
    const WIDTH: u16 = 4;
    const HEIGHT: u16 = 128;
    let (mut gfx, mut output) = setup_desktop(WIDTH, HEIGHT);
    let original: Vec<_> = (0..HEIGHT)
        .flat_map(|y| (0..WIDTH).flat_map(move |x| [x as u8, y as u8, 0, 255]))
        .collect();
    let mut bitmap = vec![1, 0, 0, 0, 0x20];
    bitmap.extend([0, 0, WIDTH, HEIGHT].into_iter().flat_map(u16::to_le_bytes));
    bitmap.extend((original.len() as u32).to_le_bytes());
    bitmap.extend(&original);
    for (top, dest_y) in [(0, 1), (1, 0)] {
        gfx.receive(&message([pdu(1, &bitmap)]), &mut output, |_, _| Ok(()))
            .unwrap();
        output.take_damage();
        let body: Vec<_> = [1, 1, 0, top, WIDTH, top + HEIGHT - 1, 1, 0, dest_y]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect();
        COPY_SPANS.set(0);
        let presented = output.composed_spans;
        gfx.receive(&message([pdu(5, &body)]), &mut output, |_, _| Ok(()))
            .unwrap();
        let stride = usize::from(WIDTH) * 4;
        let source = usize::from(top) * stride;
        let dest = usize::from(dest_y) * stride;
        let len = usize::from(HEIGHT - 1) * stride;
        let mut expected = original.clone();
        expected[dest..dest + len].copy_from_slice(&original[source..source + len]);
        assert_eq!(output.pixels(), expected);
        assert_eq!(
            output.take_damage(),
            Some(Damage {
                x: 0,
                y: dest_y,
                width: WIDTH,
                height: HEIGHT - 1,
            })
        );
        assert_eq!(COPY_SPANS.get(), 1);
        assert_eq!(output.composed_spans - presented, 1);
    }
}

#[test]
fn scrolling_past_a_flat_background_recomposes_only_the_moved_stripe() {
    const WIDTH: u16 = 64;
    const HEIGHT: u16 = 128;
    for (top, dest_y) in [(0u16, 1u16), (1, 0)] {
        let (mut gfx, mut output) = setup_desktop(WIDTH, HEIGHT);
        let stripe = [31, 47, 79, 255];
        gfx.receive(
            &message([fill_rects(1, stripe, &[[0, 63, WIDTH, 64]])]),
            &mut output,
            |_, _| Ok(()),
        )
        .unwrap();
        output.take_damage();
        let before = output.composed_pixels;
        let command: Vec<_> = [1, 1, 0, top, WIDTH, top + HEIGHT - 1, 1, 0, dest_y]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect();
        gfx.receive(
            &message([start(1), pdu(5, &command), pdu(12, &1u32.to_le_bytes())]),
            &mut output,
            |_, _| Ok(()),
        )
        .unwrap();
        let moved_y = 63 + dest_y - top;
        for (y, row) in output
            .pixels()
            .chunks_exact(usize::from(WIDTH) * 4)
            .enumerate()
        {
            let color = if y == usize::from(moved_y) {
                stripe
            } else {
                [0, 0, 0, 255]
            };
            assert!(row.as_chunks::<4>().0.iter().all(|pixel| *pixel == color));
        }
        assert_eq!(output.composed_pixels - before, usize::from(WIDTH) * 2);
    }
}

#[test]
fn overlapping_destinations_leave_the_source_available_when_changed_rows_are_disjoint() {
    // Copy the upper-left black 2x2 block down one row, then across to x=4.
    let command: Vec<_> = [1u16, 1, 0, 0, 2, 2, 2, 0, 1, 4, 0]
        .into_iter()
        .flat_map(u16::to_le_bytes)
        .collect();
    let areas = [[4, 0, 6, 2], [0, 2, 2, 3]];
    for (areas, changed) in [(&areas[..1], 4), (&areas[..], 6)] {
        let (mut gfx, mut output) = setup_desktop(6, 3);
        gfx.receive(
            &message([fill_rects(1, [35, 41, 87, 255], areas)]),
            &mut output,
            |_, _| Ok(()),
        )
        .unwrap();
        SNAPSHOT_BYTES.set(0);
        let before = output.composed_pixels;
        gfx.receive(
            &message([start(1), pdu(5, &command), pdu(12, &1u32.to_le_bytes())]),
            &mut output,
            |_, _| Ok(()),
        )
        .unwrap();
        assert_eq!(output.pixels(), [0, 0, 0, 255].repeat(18));
        assert_eq!(SNAPSHOT_BYTES.get(), 0);
        assert_eq!(output.composed_pixels - before, changed);
    }
}

#[test]
fn mapped_bands_preserve_indexed_neighbors_and_skip_clipped_source_columns() {
    for (source_width, origin_x, expected_spans) in [(4u16, 0u16, 1), (5, 0, 3), (3, 1, 3)] {
        let (mut gfx, mut output) = setup_desktop(4, 4);
        let mut indexed: Vec<u8> = [1u16, 1, 0, 0, 3, 3, 4, 4, 8, 0, 16]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect();
        indexed.extend([0; 16]);
        output.bitmap_update(&indexed).unwrap();

        let mut create = vec![2, 0];
        create.extend(source_width.to_le_bytes());
        create.extend([4, 0, 0x21]);
        let mut map = vec![2, 0, 0, 0];
        map.extend(u32::from(origin_x).to_le_bytes());
        map.extend(1u32.to_le_bytes());
        let mut frame = vec![start(1), pdu(9, &create), pdu(15, &map)];
        for y in 0..4 {
            frame.push(fill_rects(
                2,
                [10, 20, y as u8, 77],
                &[[0, y, source_width, y + 1]],
            ));
        }
        frame.push(pdu(12, &1u32.to_le_bytes()));
        let before = output.composed_spans;
        gfx.receive(&message(frame), &mut output, |_, _| Ok(()))
            .unwrap();

        output
            .palette_update(&[2, 0, 0, 0, 1, 0, 0, 0, 1, 2, 3])
            .unwrap();
        for (i, &pixel) in output.pixels().as_chunks::<4>().0.iter().enumerate() {
            let (x, y) = (i % 4, i / 4);
            let expected = if y > 0 && x >= usize::from(origin_x) {
                [10, 20, y as u8 - 1, 255]
            } else {
                [3, 2, 1, 255]
            };
            assert_eq!(pixel, expected, "source width {source_width} at ({x}, {y})");
        }
        assert_eq!(output.composed_spans - before, expected_spans);
    }
}

#[test]
fn same_surface_copies_snapshot_only_before_a_source_overwrite_needed_by_later_points() {
    let (mut gfx, mut output) = setup_desktop(6, 2);
    let original: Vec<_> = (0..12).flat_map(|n| [n, 0, 0, 255]).collect();
    let mut bitmap = vec![1, 0, 0, 0, 0x20, 0, 0, 0, 0, 6, 0, 2, 0];
    bitmap.extend(48u32.to_le_bytes());
    bitmap.extend(&original);
    for (columns, snapshot_bytes) in [
        ([0u16, 2, 4], 0), // Identical and disjoint rectangles.
        ([4, 2, 1], 0),    // The final point may overwrite its own source.
        ([4, 1, 2], 16),   // The final point still needs the original source.
        ([0, 1, 0], 16),   // Restore the original source after an overlapping write.
    ] {
        let mut command: Vec<_> = [1u16, 1, 0, 0, 2, 2, 3]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect();
        let mut expected = original.clone();
        for x in columns {
            command.extend(x.to_le_bytes());
            command.extend(0u16.to_le_bytes());
            for row in 0..2 {
                let source = row * 24;
                let destination = source + usize::from(x) * 4;
                expected[destination..destination + 8]
                    .copy_from_slice(&original[source..source + 8]);
            }
        }
        SNAPSHOT_BYTES.set(0);
        gfx.receive(
            &message([pdu(1, &bitmap), pdu(5, &command)]),
            &mut output,
            |_, _| Ok(()),
        )
        .unwrap();
        assert_eq!(output.pixels(), expected);
        assert_eq!(
            SNAPSHOT_BYTES.get(),
            snapshot_bytes,
            "destinations {columns:?}"
        );
    }
}

#[test]
fn cross_surface_copies_read_the_source_rows_directly_for_every_destination() {
    let (mut gfx, mut output) = setup_desktop(6, 4);
    let copy = |source, destination, rect: [u16; 4], points: &[[u16; 2]]| {
        let body: Vec<u8> = [source, destination]
            .into_iter()
            .chain(rect)
            .chain([points.len() as u16])
            .chain(points.iter().flatten().copied())
            .flat_map(u16::to_le_bytes)
            .collect();
        pdu(5, &body)
    };
    let pixels: Vec<u8> = (0..24).flat_map(|n| [n, 0, 0, 255]).collect();
    let mut raw = vec![1, 0, 0, 0, 0x20, 0, 0, 0, 0, 6, 0, 4, 0];
    raw.extend((pixels.len() as u32).to_le_bytes());
    raw.extend(&pixels);
    SNAPSHOT_BYTES.set(0);
    gfx.receive(
        &message([
            pdu(9, &[2, 0, 1, 0, 1, 0, 0x20]),
            pdu(9, &[3, 0, 5, 0, 3, 0, 0x20]),
            pdu(1, &raw),
            copy(1, 3, [1, 1, 3, 3], &[[0, 0], [3, 1]]),
            copy(3, 1, [3, 1, 5, 3], &[[4, 2]]),
            copy(1, 3, [5, 4, 6, 4], &[[2, 3]]),
        ]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    let blue = |bytes: &[u8]| {
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| p[0])
            .collect::<Vec<_>>()
    };
    assert_eq!(
        blue(&gfx.surfaces[&3].pixels),
        [7, 8, 0, 0, 0, 13, 14, 0, 7, 8, 0, 0, 0, 13, 14]
    );
    let mut expected: Vec<_> = (0..24).collect();
    expected[16..18].copy_from_slice(&[7, 8]);
    expected[22..24].copy_from_slice(&[13, 14]);
    assert_eq!(blue(output.pixels()), expected);
    assert_eq!(SNAPSHOT_BYTES.get(), 0);
    for (source, destination) in [(1, 4), (4, 1), (0, 3), (3, 0)] {
        let packet = message([copy(source, destination, [0, 0, 1, 1], &[[0, 0]])]);
        assert_eq!(
            gfx.receive(&packet, &mut output, |_, _| Ok(())),
            Err(Error::Invalid("graphics surface ID"))
        );
    }
}

#[test]
fn invalid_surface_bounds_and_expansion_are_rejected() {
    let (mut gfx, mut output) = setup();
    let original = output.pixels().to_vec();
    let bad = pdu(4, &[1, 0, 1, 2, 3, 255, 1, 0, 0, 0, 0, 0, 3, 0, 2, 0]);
    assert!(
        gfx.receive(&message([bad]), &mut output, |_, _| Ok(()))
            .is_err()
    );
    assert_eq!(output.pixels(), original);
    let mut oversized = vec![0xe1, 1, 0];
    oversized.extend(u32::MAX.to_le_bytes());
    assert!(matches!(
        gfx.receive(&oversized, &mut output, |_, _| Ok(())),
        Err(Error::Limit(_))
    ));
}

#[test]
fn qoe_uses_decode_start_clock_and_separates_composition_from_decode() {
    let (mut gfx, mut output) = setup();
    gfx.report_qoe = true;
    let origin = Instant::now();
    let mut times = [1, 8, 11, 66_000, 131_001, 196_002].into_iter();
    let mut now = || origin + Duration::from_millis(times.next().unwrap());
    for (id, timestamp, decode, compose) in [(3u32, 0u32, 7u16, 3u16), (7, 65_999, 0, 0)] {
        gfx.receive_with_clock(
            &message([start(id), pdu(12, &id.to_le_bytes())]),
            &mut output,
            |_, _| Ok(()),
            &mut now,
        )
        .unwrap();
        let mut body = id.to_le_bytes().to_vec();
        body.extend(timestamp.to_le_bytes());
        body.extend(decode.to_le_bytes());
        body.extend(compose.to_le_bytes());
        assert_eq!(gfx.qoe(id, gfx.decoded_frames), Some(pdu(0x16, &body)));
    }
    assert!(gfx.qoe(3, 1).is_none());
}

#[test]
fn graphics_acknowledgement_has_received_id_and_decoded_count() {
    let bytes = Gfx::acknowledge(17, 23, 0);
    assert_eq!(
        bytes,
        &[
            13, 0, 0, 0, 20, 0, 0, 0, 0, 0, 0, 0, 17, 0, 0, 0, 23, 0, 0, 0
        ]
    );
}

#[test]
fn clearcodec_glyph_cache_and_sequence_cross_surfaces_and_output_resizes() {
    let (mut gfx, mut output) = setup();
    let bitmap = |id: u16, data: &[u8]| {
        let mut bytes = id.to_le_bytes().to_vec();
        bytes.extend([8, 0, 0x20, 0, 0, 0, 0, 2, 0, 2, 0]);
        bytes.extend((data.len() as u32).to_le_bytes());
        bytes.extend(data);
        pdu(1, &bytes)
    };
    let first = [1, 0, 17, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 4, 5, 4];
    gfx.receive(
        &message([
            bitmap(1, &first),
            pdu(9, &[2, 0, 2, 0, 2, 0, 0x20]),
            reset(3, 3),
            bitmap(2, &[3, 1, 17, 0]),
            pdu(15, &[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
        ]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(&output.pixels()[..4], &[3, 4, 5, 255]);
    assert_eq!(gfx.surfaces[&1].pixels, gfx.surfaces[&2].pixels);
    assert_eq!(gfx.codec(), Some(crate::GraphicsCodec::Clear));
}

#[test]
fn persistent_cache_import_reuses_only_the_slots_selected_by_a_new_session() {
    let (mut first, mut desktop) = setup();
    let key = 0x0123_4567_89ab_cdefu64;
    let mut save = vec![1, 0];
    save.extend(key.to_le_bytes());
    save.extend([1, 0, 0, 0, 0, 0, 2, 0, 2, 0]);
    let pixel = [9, 17, 33, 255];
    first
        .receive(
            &message([fill(pixel), pdu(6, &save)]),
            &mut desktop,
            |_, _| Ok(()),
        )
        .unwrap();
    let (mut next, mut output) = setup();
    let mut offer = vec![1, 0];
    offer.extend(key.to_le_bytes());
    offer.extend(16u32.to_le_bytes());
    assert_eq!(
        next.offer_cache(first.take_bitmaps()),
        Some(pdu(16, &offer))
    );
    assert!(next.cache.is_empty());
    next.receive(
        &message([
            pdu(17, &[1, 0, 7, 0]),
            pdu(7, &[7, 0, 1, 0, 1, 0, 0, 0, 0, 0]),
        ]),
        &mut output,
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(output.pixels(), pixel.repeat(4));
    // The offer was already consumed. A duplicate reply cannot remap it.
    next.receive(&message([pdu(17, &[1, 0, 8, 0])]), &mut output, |_, _| {
        Ok(())
    })
    .unwrap();
    assert!(next.cache.contains_key(&7));
    assert!(!next.cache.contains_key(&8));
}

#[test]
fn persistent_cache_skips_invalid_images_and_rejects_duplicate_slots_atomically() {
    let (mut gfx, mut output) = setup();
    let image = |key, n| CachedBitmap {
        origin: crate::BitmapOrigin::Graphics,
        key,
        width: 1,
        height: 1,
        pixels: vec![54; n],
    };
    let offer = gfx
        .offer_cache(vec![image(1, 3), image(2, 4), image(2, 4), image(3, 4)])
        .unwrap();
    assert_eq!(offer.len(), 8 + 2 + 2 * 12);
    assert!(
        gfx.receive(
            &message([pdu(17, &[2, 0, 1, 0, 1, 0])]),
            &mut output,
            |_, _| Ok(())
        )
        .is_err()
    );
    assert!(gfx.cache.is_empty());
}
