use crate::{Limits, graphics::Graphics};

#[test]
fn primary_order_state_bounds_and_overlapping_screen_copy_span_updates() {
    let mut display = Graphics::new(5, 1, Limits::default()).unwrap();
    // Slow-path OpaqueRect, then two fast-path delta orders reusing retained fields.
    let mut opaque = vec![0, 0, 1, 0, 0, 0, 9, 10, 0x7c, 1, 0, 1, 0, 99, 34, 56];
    assert!(display.orders(&opaque, true, 32).unwrap());
    let pixels = [56, 34, 99, 255];
    assert_eq!(display.pixels()[..4], pixels);
    assert!(
        display
            .orders(&[2, 0, 0x11, 0x11, 1, 100, 0x11, 0x11, 1, 101], false, 32)
            .unwrap()
    );
    // Copy right, clip to [1,3], and reuse bounds on the second copy.
    let scroll = [
        2, 0, 0x0d, 2, 0x1d, 0x0f, 1, 0, 0, 0, 3, 0, 0, 0, 1, 0, 4, 0, 1, 0, 0xcc, 0x65,
    ];
    assert!(display.orders(&scroll, false, 32).unwrap());
    let reds: Vec<u8> = display
        .pixels()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| p[2])
        .collect();
    assert_eq!(reds, [99, 99, 99, 100, 0]);
    opaque.pop();
    let before = display.pixels().to_vec();
    assert!(display.orders(&opaque, true, 32).is_err());
    assert_eq!(display.pixels(), before);
}

#[test]
fn memblt_uses_cached_bottom_up_bitmap_and_inverted_source_y() {
    let mut display = Graphics::new(2, 1, Limits::default()).unwrap();
    let mut orders = vec![2, 0, 3, 18, 0, 0, 0, 0, 0, 0, 2, 2, 32, 16, 0, 0, 0];
    orders.extend([12, 23, 34, 0, 45, 56, 67, 0, 89, 98, 78, 0, 67, 56, 45, 0]);
    orders.extend([
        9, 13, 0xff, 1, 0, 0, 0, 0, 0, 0, 2, 0, 1, 0, 0xcc, 0, 0, 0, 0, 0, 0,
    ]);
    display.orders(&orders, false, 32).unwrap();
    assert_eq!(display.pixels(), [12, 23, 34, 255, 45, 56, 67, 255]);
    display.orders(&[1, 0, 0x51, 0x80, 1], false, 32).unwrap();
    assert_eq!(display.pixels(), [89, 98, 78, 255, 67, 56, 45, 255]);
}

#[test]
fn solid_patblt_dst_invert_and_pattern_brush_render_opaque_pixels() {
    let mut display = Graphics::new(2, 1, Limits::default()).unwrap();
    let solid = [1, 0, 9, 1, 0x5c, 0, 2, 0, 1, 0, 0xf0, 0x12, 0x34, 0x56];
    display.orders(&solid, false, 24).unwrap();
    assert_eq!(display.pixels(), [0x56, 0x34, 0x12, 255].repeat(2));
    display
        .orders(&[1, 0, 9, 0, 0x1c, 2, 0, 1, 0, 0x55], false, 24)
        .unwrap();
    assert_eq!(display.pixels(), [0xa9, 0xcb, 0xed, 255].repeat(2));
    display
        .orders(
            &[1, 0, 9, 1, 0, 0x0e, 3, 0, 0, 0, 0, 0, 0, 0, 0x40],
            false,
            24,
        )
        .unwrap();
    assert_eq!(display.pixels(), [0x56, 0x34, 0x12, 255, 0, 0, 0, 255]);
}

#[test]
fn revision_two_persists_keyed_tiles_then_memblt_reads_the_new_contiguous_slot() {
    let limits = Limits::default();
    let mut original = Graphics::new(2, 2, limits).unwrap();
    let mut cache = vec![1, 0, 3, 20, 0, 0xb2, 1, 4];
    cache.extend(123u64.to_le_bytes());
    cache.extend([2, 16, 27]);
    cache.extend([21, 31, 41, 0].repeat(4));
    assert!(!original.orders(&cache, false, 32).unwrap());
    let images = original.take_classic_bitmaps();
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].key, 123);
    let mut next = Graphics::new(2, 2, limits).unwrap();
    let mut entries = images;
    next.restore_classic_bitmaps(&mut entries);
    assert!(entries.is_empty());
    next.orders(
        &[
            1, 0, 9, 13, 0xff, 1, 2, 0, 0, 0, 0, 0, 2, 0, 2, 0, 0xcc, 0, 0, 0, 0, 0, 0,
        ],
        false,
        32,
    )
    .unwrap();
    assert_eq!(next.pixels(), [21, 31, 41, 255].repeat(4));
}

#[test]
fn revision_two_waiting_list_ignores_wire_index_and_discards_persistent_key() {
    // CBR2_DO_NOT_CACHE selects the last slot even if the sender left index 27.
    let mut update = vec![2, 0, 3, 20, 0, 0xb2, 9, 4];
    update.extend(123u64.to_le_bytes());
    update.extend([2, 16, 27]);
    update.extend([21, 31, 41, 0].repeat(4));
    update.extend([
        9, 13, 0xff, 1, 2, 0, 0, 0, 0, 0, 2, 0, 2, 0, 0xcc, 0, 0, 0, 0, 0xff, 0x7f,
    ]);
    let mut display = Graphics::new(2, 2, Limits::default()).unwrap();
    assert!(display.orders(&update, false, 32).unwrap());
    assert_eq!(display.pixels(), [21, 31, 41, 255].repeat(4));
    assert!(display.take_classic_bitmaps().is_empty());
}

#[test]
fn revision_two_compressed_mem3blt_combines_source_and_brush_and_rejects_every_truncation() {
    let mut update = vec![2, 0, 3, 8, 0, 0xa2, 5, 5];
    update.extend(0x7faa_0055_ee33_cc22u64.to_le_bytes());
    // A four-pixel 16bpp red color run, slot 256 in cache 2.
    update.extend([2, 3, 0x81, 0, 0x64, 0, 0xf8]);
    // Mem3Blt with MERGECOPY (P AND S), solid RGB #4655ff brush.
    update.extend([
        9, 14, 0x39, 0x82, 0, 2, 0, 2, 0, 2, 0, 0xc0, 0x46, 0x55, 0xff, 0, 1,
    ]);
    for n in 0..update.len() {
        let mut display = Graphics::new(2, 2, Limits::default()).unwrap();
        assert!(display.orders(&update[..n], false, 16).is_err());
        assert_eq!(display.pixels(), [0, 0, 0, 255].repeat(4));
    }
    let mut display = Graphics::new(2, 2, Limits::default()).unwrap();
    display.orders(&update, false, 16).unwrap();
    assert_eq!(display.pixels(), [0, 0, 0x46, 255].repeat(4));
    let saved = display.take_classic_bitmaps();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].key, 0x7faa_0055_ee33_cc22u64);
    assert_eq!(saved[0].pixels, [0, 0, 255, 255].repeat(4));
}

#[test]
fn offscreen_target_persists_and_releases_on_delete_list() {
    let mut display = Graphics::new(4, 2, Limits::default()).unwrap();
    // CreateOffscreenBitmap id=2, SwitchSurface to 2, OpaqueRect.
    let update = [
        3, 0, 6, 2, 0, 3, 0, 2, 0, 2, 2, 0, 9, 10, 0x7c, 3, 0, 2, 0, 9, 12, 15,
    ];
    assert!(!display.orders(&update, false, 32).unwrap());
    assert_eq!(display.pixels(), [0, 0, 0, 255].repeat(8));
    let show = [
        2, 0, 2, 0xff, 0xff, 9, 13, 0x3b, 1, 0xff, 0, 1, 0, 3, 0, 2, 0, 0xcc, 2, 0,
    ];
    assert!(display.orders(&show, false, 32).unwrap());
    let row = [
        [0, 0, 0, 255],
        [15, 12, 9, 255],
        [15, 12, 9, 255],
        [15, 12, 9, 255],
    ];
    assert_eq!(display.pixels(), row.as_flattened().repeat(2));
    assert!(
        !display
            .orders(&[1, 0, 6, 3, 0x80, 1, 0, 1, 0, 1, 0, 2, 0], false, 32)
            .unwrap()
    );
    assert!(display.orders(&show, false, 32).is_err());
}

fn red(display: &Graphics) -> Vec<u8> {
    display
        .pixels()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| p[2])
        .collect()
}

#[test]
fn cache_glyph_v2_fast_index_and_fragment_reuse() {
    let mut display = Graphics::new(8, 2, Limits::default()).unwrap();
    // Cache 0, index 7. Two rows, bearing y=-1. The Unicode hint follows padding.
    let cache = [
        1, 0, 3, 4, 0, 0x30, 1, 3, 7, 0, 0x41, 2, 2, 0x80, 0xc0, 0, 0, 65, 0,
    ];
    assert!(!display.orders(&cache, false, 32).unwrap());
    let draw = [
        1, 0, 9, 19, 0xcf, 0x6a, 0, 2, 3, 10, 0, 0, 1, 0, 0, 7, 0, 1, 0, 15, 0, 0, 0x80, 1, 0, 5,
        7, 7, 0xff, 5, 2,
    ];
    display.orders(&draw, false, 32).unwrap();
    assert_eq!(
        red(&display),
        [10, 1, 10, 1, 1, 1, 1, 1, 10, 10, 10, 10, 1, 1, 1, 1]
    );
    // Reuse fragment at x=4 with no background fill.
    display
        .orders(&[1, 0, 1, 0, 0x5a, 0, 0, 0, 0, 4, 0, 2, 0xfe, 5], false, 32)
        .unwrap();
    assert_eq!(
        red(&display),
        [10, 1, 10, 1, 10, 1, 10, 1, 10, 10, 10, 10, 10, 10, 10, 10]
    );
}

fn cache_one_glyph_v1(flags: u16, unicode: &[u8]) -> Vec<u8> {
    let mut cache = vec![
        1, 0, 3, 9, 0, 0, 0, 3, 0, 1, 3, 0, 1, 0, 0, 0, 1, 0, 1, 0, 128, 0, 0, 0,
    ];
    cache[3] += unicode.len() as u8;
    cache[5..7].copy_from_slice(&flags.to_le_bytes());
    cache.extend(unicode);
    cache
}

#[test]
fn glyph_index_uses_cached_v1_origins_and_char_deltas() {
    let draw = [
        1, 0, 9, 27, 0x1b, 1, 32, 0, 3, 1, 99, 0, 0, 6, 0, 6, 3, 0, 3, 128, 3, 0,
    ];
    let mut display = Graphics::new(7, 1, Limits::default()).unwrap();
    display
        .orders(&cache_one_glyph_v1(0, &[]), false, 24)
        .unwrap();
    display.orders(&draw, false, 24).unwrap();
    assert_eq!(red(&display), [0, 99, 0, 0, 99, 0, 0]);

    for flags in [0x0100, 0x0010] {
        let mut display = Graphics::new(7, 1, Limits::default()).unwrap();
        let mut orders = cache_one_glyph_v1(flags, &[b'L', 0]);
        orders[0] = 2;
        orders.extend(&draw[2..]);
        display.orders(&orders, false, 24).unwrap();
        assert_eq!(red(&display), [0, 99, 0, 0, 99, 0, 0]);
    }
}

#[test]
fn glyph_unicode_count_is_scoped_to_its_cache_order_and_revision() {
    // One revision 2 glyph. Its count occupies the high byte of extraFlags.
    let mut display = Graphics::new(8, 2, Limits::default()).unwrap();
    let cache = [
        1, 0, 3, 2, 0, 0x20, 1, 3, 7, 0, 0x41, 2, 2, 0x80, 0xc0, 0, 0,
    ];
    assert!(!display.orders(&cache, false, 24).unwrap());
    for flags in [0x0010, 0x0100] {
        for bytes in [0, 1, 3] {
            let order = cache_one_glyph_v1(flags, &[b'L', 0, 0][..bytes]);
            assert!(display.orders(&order, false, 24).is_err());
        }
    }
}

#[test]
fn inline_fast_glyph_is_retained_and_truncation_never_reaches_desktop() {
    let draw = [
        1, 0, 9, 24, 0xc7, 0x40, 0, 2, 3, 23, 0, 0, 4, 0, 0, 0, 11, 0, 0, 0, 2, 1, 0x40, 0, 0, 0,
        0, 0,
    ];
    for n in 0..draw.len() {
        let mut display = Graphics::new(5, 1, Limits::default()).unwrap();
        assert!(display.orders(&draw[..n], false, 32).is_err());
        assert_eq!(red(&display), [0; 5]);
    }
    let mut display = Graphics::new(5, 1, Limits::default()).unwrap();
    display.orders(&draw, false, 32).unwrap();
    display
        .orders(&[1, 0, 1, 0, 0x50, 2, 0, 1, 0], false, 32)
        .unwrap();
    assert_eq!(red(&display), [0, 23, 0, 23, 0]);
}

#[test]
fn multi_orders_decode_signed_relative_positions_absolute_sizes_and_cached_lists() {
    let mut display = Graphics::new(9, 2, Limits::default()).unwrap();
    // 3 bounds: (1,0,4,1), (6,0,2,1), (1,1,2,1). Width is absolute, X signed.
    let rects = [0x45, 0x30, 1, 4, 1, 5, 2, 0x7b, 1];
    let mut fill = vec![1, 0, 9, 18, 0x9c, 1, 9, 0, 2, 0, 42, 3, 9, 0];
    fill.extend(rects);
    display.orders(&fill, false, 32).unwrap();
    assert_eq!(
        red(&display),
        [0, 42, 42, 42, 42, 0, 42, 42, 0, 0, 42, 42, 0, 0, 0, 0, 0, 0]
    );
    display.orders(&[1, 0, 0x41, 16, 9], false, 32).unwrap();
    let mut invert = vec![1, 0, 9, 15, 0x7c, 9, 0, 2, 0, 0x55, 3, 9, 0];
    invert.extend(rects);
    display.orders(&invert, false, 32).unwrap();
    assert_eq!(
        red(&display),
        [
            0, 246, 246, 246, 246, 0, 246, 246, 0, 0, 246, 246, 0, 0, 0, 0, 0, 0
        ]
    );
    let pat = [
        1, 0, 9, 16, 0x5c, 0x30, 9, 0, 2, 0, 0xf0, 5, 9, 13, 1, 5, 0, 0, 3, 1, 2, 1,
    ];
    display.orders(&pat, false, 32).unwrap();
    let scr = [
        1, 0, 9, 17, 0xdc, 1, 9, 0, 1, 0, 0xcc, 1, 0, 1, 5, 0, 0x40, 3, 0x80, 2, 1,
    ];
    display.orders(&scr, false, 32).unwrap();
    assert_eq!(
        red(&display),
        [
            0, 246, 246, 5, 5, 0, 246, 246, 0, 0, 246, 246, 5, 5, 0, 0, 0, 0
        ]
    );
}

#[test]
fn line_to_and_polyline_exclude_endpoint_and_preserve_rop2() {
    let mut display = Graphics::new(5, 3, Limits::default()).unwrap();
    display
        .orders(
            &[1, 0, 9, 9, 0x49, 3, 1, 0, 4, 0, 13, 1, 99, 0, 0],
            false,
            32,
        )
        .unwrap();
    assert_eq!(
        red(&display),
        [99, 99, 99, 99, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
    );
    let line = [1, 0, 9, 22, 0x74, 7, 99, 0, 0, 3, 4, 0x64, 3, 2, 0x7e];
    display.orders(&line, false, 32).unwrap();
    assert_eq!(
        red(&display),
        [0, 0, 0, 0, 0, 0, 0, 0, 99, 0, 0, 0, 99, 99, 0]
    );
}

#[test]
fn ellipse_and_polygon_use_inclusive_bounds_and_even_odd_or_winding_fill() {
    let mut display = Graphics::new(5, 5, Limits::default()).unwrap();
    let ellipse = [1, 0, 9, 25, 0x7c, 4, 0, 4, 0, 13, 1, 51, 0, 0];
    display.orders(&ellipse, false, 32).unwrap();
    let p = red(&display);
    for i in [0, 4, 20, 24] {
        assert_eq!(p[i], 0);
    }
    for i in [2, 10, 12, 14, 22] {
        assert_eq!(p[i], 51);
    }
    // Traverse the same square twice. ALTERNATE cancels, WINDING fills.
    let square = [
        1, 0, 9, 20, 0x7c, 13, 1, 77, 0, 0, 7, 9, 0x66, 0x64, 4, 4, 0x7c, 0x7c, 4, 4, 0x7c,
    ];
    display.orders(&square, false, 32).unwrap();
    assert_eq!(red(&display), p);
    display.orders(&[1, 0, 1, 8, 2], false, 32).unwrap();
    assert_eq!(red(&display)[12], 77);
    let cb = [
        1, 0, 9, 21, 0xac, 0x18, 13, 1, 87, 0, 0, 0, 3, 4, 0x64, 4, 4, 0x7c,
    ];
    display.orders(&cb, false, 32).unwrap();
    assert_eq!(red(&display)[12], 87);
    display
        .orders(
            &[1, 0, 9, 26, 0xfc, 0, 4, 0, 4, 0, 13, 0, 0, 0, 0, 66, 0, 0],
            false,
            32,
        )
        .unwrap();
    assert_eq!(red(&display)[12], 87);
    assert_eq!(red(&display)[2], 66);
}

#[test]
fn save_bitmap_restores_pixels_in_wire_order_and_respects_granularity() {
    let mut display = Graphics::new(2, 2, Limits::default()).unwrap();
    let bytes = [
        3, 0, 9, 10, 0x1c, 2, 0, 1, 0, 77, 9, 11, 0x09, 0x74, 0x45, 0, 0, 1, 0, 9, 10, 0x10, 90,
    ];
    display.orders(&bytes, false, 32).unwrap();
    assert_eq!(red(&display), [90, 90, 0, 0]);
    display
        .orders(&[1, 0, 9, 11, 0x34, 1, 0, 1, 0, 1], false, 32)
        .unwrap();
    assert_eq!(red(&display), [90, 90, 77, 77]);
    assert!(!display.orders(&[1, 0, 1, 0x20, 0], false, 32).unwrap());
    assert!(
        display
            .orders(&[1, 0, 1, 1, 0xff, 0xff, 0xff, 0xff], false, 32)
            .is_err()
    );
}

#[test]
fn deferred_desktop_blits_snapshot_offscreen_repaints_in_the_same_update() {
    let mut display = Graphics::new(2, 1, Limits::default()).unwrap();
    let bytes = [
        9, 0, 6, 0, 0, 1, 0, 1, 0, 2, 0, 0, 9, 10, 0x1c, 1, 0, 1, 0, 77, 2, 0xff, 0xff, 9, 13,
        0x39, 0, 0xff, 0, 1, 0, 1, 0, 0xcc, 2, 0, 0, 9, 10, 0x10, 33, 2, 0xff, 0xff, 9, 13, 2, 0,
        1, 0,
    ];
    assert!(display.orders(&bytes, false, 32).unwrap());
    assert_eq!(red(&display), [77, 33]);
    assert!(
        display
            .orders(&[1, 0, 6, 0, 0, 0xff, 0xff, 0xff, 0xff], false, 32)
            .is_err()
    );
}

#[test]
fn cached_mono_and_rgb565_pattern_brush_have_separate_namespaces() {
    let mut display = Graphics::new(4, 2, Limits::default()).unwrap();
    let mut update = vec![
        4, 0, 3, 7, 0, 0, 0, 7, 0, 1, 8, 8, 0x81, 8, 0, 0, 0, 0, 0, 0, 0, 0x80, 3, 23, 0, 0, 0, 7,
        0, 4, 8, 8, 0, 24,
    ];
    update.extend([0; 12]);
    update.extend([0x1b, 0, 0, 0]);
    update.extend([0, 0xf8, 0xe0, 7, 31, 0, 255, 255]); // R, G, B, W
    update.extend([9, 1, 0x7c, 6, 4, 0, 1, 0, 0xf0, 44, 0, 0, 11, 0, 0, 0x81, 0]);
    update.extend([1, 2, 2, 1, 0, 0x84]);
    display.orders(&update, false, 16).unwrap();
    assert_eq!(red(&display), [44, 11, 11, 11, 255, 0, 0, 255]);
    assert_eq!(
        &display.pixels()[16..],
        &[
            0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255, 255, 255, 255, 255
        ]
    );
}

#[test]
fn first_primary_order_after_connect_or_reset_defaults_to_patblt() {
    let mut desktop = Graphics::new(1, 1, Limits::default()).unwrap();
    let update = [1, 0, 1, 0x5c, 0, 1, 0, 1, 0, 0xf0, 99, 0, 0];
    desktop.orders(&update, false, 32).unwrap();
    assert_eq!(red(&desktop), [99]);
    desktop
        .orders(&[1, 0, 9, 10, 0x1c, 1, 0, 1, 0, 8], false, 32)
        .unwrap();
    desktop.resize(2, 1).unwrap();
    desktop.orders(&update, false, 32).unwrap();
    assert_eq!(red(&desktop), [99, 0]);
}

#[test]
fn offscreen_limit_tracks_advertised_whole_kib_and_replacement() {
    let limits = Limits {
        max_bitmap_bytes: 2047,
        ..Limits::default()
    };
    let mut desktop = Graphics::new(2, 2, limits).unwrap();
    let fill = [1, 0, 6, 1, 0, 16, 0, 16, 0];
    assert!(!desktop.orders(&fill, false, 32).unwrap());
    assert!(!desktop.orders(&fill, false, 32).unwrap());
    assert!(
        desktop
            .orders(&[1, 0, 6, 2, 0, 1, 0, 1, 0], false, 32)
            .is_err()
    );
    let mut desktop = Graphics::new(2, 2, limits).unwrap();
    assert!(desktop.orders(&fill, false, 16).is_err());
}

#[test]
fn malformed_cache_data_and_vector_coordinates_do_not_modify_the_desktop() {
    for bad in [
        &[9, 22, 0x75, 0xff, 0x7f, 13, 99, 0, 0, 1, 2, 0x40, 1][..],
        &[
            3, 4, 0, 0x30, 1, 3, 7, 0, 0x41, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0,
        ],
        &[3, 7, 0, 0, 0, 7, 64, 1, 8, 8, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0],
        &[9, 24, 0, 0x40, 1, 1],
        &[9, 19, 0, 0x40, 3, 0xfe, 0, 0],
        &[6, 0, 0, 255, 255, 255, 255],
        &[9, 11, 1, 255, 255, 255, 255],
    ] {
        let mut desktop = Graphics::new(2, 2, Limits::default()).unwrap();
        let mut update = vec![2, 0, 9, 10, 0x1c, 2, 0, 2, 0, 99];
        update.extend(bad);
        assert!(desktop.orders(&update, false, 16).is_err());
        assert_eq!(red(&desktop), [0; 4]);
    }
}

fn grid_create(flags: u8) -> [u8; 24] {
    [
        0x12, 32, 5, 0, 4, 0, 3, 0, flags, 0, 0, 0, 1, 0, 1, 0, 1, 0, 1, 0, 0, 0, 2, 0,
    ]
}

fn grid_stream() -> Vec<u8> {
    let mut stream = vec![0x0a, 5, 32, 1, 0, 4, 0, 3, 0, 48, 0, 0, 0, 48, 0];
    for blue in [9, 10, 11, 12, 5, 6, 7, 8, 1, 2, 3, 4] {
        stream.extend([blue, 0, 0, 255]);
    }
    stream
}

#[test]
fn nine_grid_preserves_corners_and_clips_the_stretched_center_after_scaling() {
    let mut display = Graphics::new(5, 5, Limits::default()).unwrap();
    let mut first = grid_stream();
    first[1] = 4;
    first[13] = 8;
    let mut rest = first.split_off(23);
    assert!(
        !display
            .orders(&[&[1, 0][..], &first].concat(), false, 32)
            .unwrap()
    );
    let mut update = vec![3, 0, 0x0e, 1, 1, 0, 40, 0];
    update.append(&mut rest);
    update.extend(grid_create(1));
    // The destination starts one column outside the desktop. Cropping must
    // retain the original 6x5 transformation, including the right border.
    update.extend([
        0x0d, 7, 0x1c, 0x0f, 255, 255, 0, 0, 4, 0, 4, 0, 4, 0, 3, 0, 5, 0,
    ]);
    assert!(display.orders(&update, false, 32).unwrap());
    let blues: Vec<_> = display
        .pixels()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| p[0])
        .collect();
    assert_eq!(
        blues,
        [
            2, 2, 3, 3, 4, 6, 6, 7, 7, 8, 6, 6, 7, 7, 8, 6, 6, 7, 7, 8, 10, 10, 11, 11, 12
        ]
    );
}

#[test]
fn multi_nine_grid_tiles_and_mirrors_a_shared_grid_across_disjoint_clips() {
    let mut display = Graphics::new(7, 3, Limits::default()).unwrap();
    let mut update = vec![3, 0];
    update.extend(grid_create(2 | 16 | 8));
    update.extend(grid_stream());
    // Clips [0,3) and [4,7); key color B=2 leaves those pixels untouched.
    update.extend([
        0x0d, 8, 0x7c, 0x0f, 0, 0, 0, 0, 6, 0, 2, 0, 4, 0, 3, 0, 5, 0, 2, 4, 0, 0xc7, 3, 3, 4,
    ]);
    assert!(display.orders(&update, false, 16).unwrap());
    let blues: Vec<_> = display
        .pixels()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| p[0])
        .collect();
    assert_eq!(
        blues,
        [
            4, 3, 0, 0, 0, 3, 1, 8, 7, 6, 0, 6, 7, 5, 12, 11, 10, 0, 10, 11, 9
        ]
    );
}

#[test]
fn nine_grid_alpha_uses_planar_bitmap_pixels_and_true_size_without_filling_the_rest() {
    let mut display = Graphics::new(3, 1, Limits::default()).unwrap();
    let mut update = vec![4, 0, 9, 10, 0x7c, 3, 0, 1, 0, 100, 100, 100];
    update.extend([
        0x0a, 7, 32, 1, 0, 2, 0, 1, 0, 9, 0, 0, 0, 9, 0, 0, 128, 255, 65, 1, 20, 2, 10, 3,
    ]);
    update.extend([0x12, 32, 5, 0, 2, 0, 1, 0, 36, 0, 0, 0]);
    update.extend([0; 12]);
    update.extend([
        0x0d, 7, 0x1c, 0x0f, 0, 0, 0, 0, 2, 0, 0, 0, 2, 0, 1, 0, 5, 0,
    ]);
    assert!(display.orders(&update, false, 32).unwrap());
    assert_eq!(
        display.pixels(),
        [60, 70, 115, 255, 3, 2, 1, 255, 100, 100, 100, 255]
    );
}

#[test]
fn nine_grid_rejects_partial_interleaved_oversized_and_inconsistent_streams() {
    let mut update = vec![2, 0];
    update.extend(grid_stream());
    update.extend(grid_create(1));
    for end in 2..update.len() {
        let mut display = Graphics::new(1, 1, Limits::default()).unwrap();
        assert!(display.orders(&update[..end], false, 32).is_err());
    }
    for (index, value) in [
        (3, 4),
        (7, 255),
        (9, 255),
        (11, 1),
        (15, 49),
        (65, 9),
        (70, 7),
        (77, 5),
    ] {
        let mut malformed = update.clone();
        malformed[index] = value;
        let mut display = Graphics::new(1, 1, Limits::default()).unwrap();
        assert!(
            display.orders(&malformed, false, 32).is_err(),
            "index {index}"
        );
    }
}

#[test]
fn hatched_patblt_respects_the_origin_and_hollow_brush_leaves_pixels_alone() {
    for (hatch, expected) in [(0, 8), (1, 8), (2, 8), (3, 8), (4, 15), (5, 16)] {
        let mut display = Graphics::new(8, 8, Limits::default()).unwrap();
        let update = [
            1, 0, 9, 1, 0xfc, 7, 8, 0, 8, 0, 0xf0, 0, 0, 2, 0, 0, 7, 1, 1, 2, hatch,
        ];
        assert!(display.orders(&update, false, 32).unwrap());
        let pixels = display.pixels().as_chunks::<4>().0;
        assert_eq!(pixels.iter().filter(|p| p[0] == 7).count(), expected);
        let foreground = |x: usize, y: usize| pixels[8 * y + x][0] == 7;
        match hatch {
            0 => assert!(foreground(0, 1) && !foreground(1, 0)),
            1 => assert!(foreground(1, 0) && !foreground(0, 1)),
            2 => assert!(foreground(1, 1) && foreground(2, 2)),
            3 => assert!(foreground(1, 0) && foreground(2, 7)),
            4 => assert!(foreground(1, 0) && foreground(0, 1)),
            _ => assert!(foreground(1, 1) && foreground(1, 0)),
        }
        let before = pixels.to_vec();
        display.orders(&[1, 0, 1, 0, 2, 1], false, 32).unwrap();
        assert_eq!(display.pixels().as_chunks::<4>().0, before);
    }
}

#[test]
fn revision_three_waiting_list_and_memblt_draw_in_the_right_orientation() {
    let mut msg = vec![2, 0, 3, 55, 0, 0x30, 0x0c, 8, 0xff, 0x7f];
    msg.extend(234u64.to_le_bytes());
    msg.extend([32, 0, 0, 0, 5, 0, 2, 0, 40, 0, 0, 0]);
    msg.extend([7, 11, 19, 0].repeat(5));
    msg.extend([1, 2, 3, 0].repeat(5));
    msg.extend([
        9, 13, 0xff, 1, 0, 0, 0, 0, 0, 0, 5, 0, 1, 0, 0xcc, 0, 0, 0, 0, 0xff, 0x7f,
    ]);
    let mut g = Graphics::new(5, 1, Limits::default()).unwrap();
    assert!(g.orders(&msg, false, 32).unwrap());
    assert_eq!(g.pixels(), [7, 11, 19, 255].repeat(5));
    assert!(g.take_classic_bitmaps().is_empty());
    // CBR3_DO_NOT_CACHE also ignores a noncanonical cacheIndex.
    msg[8] = 0;
    msg[30] = 42;
    assert!(g.orders(&msg, false, 32).unwrap());
    assert_eq!(&g.pixels()[..4], &[42, 11, 19, 255]);
    msg[6] &= !8;
    assert!(g.orders(&msg, false, 32).is_err());
}
#[test]
fn revision_three_persists_tightly_packed_rows_and_skips_the_extended_header() {
    let mut msg = vec![1, 0, 3, 45, 0, 0x2a, 0, 8, 3, 0];
    msg.extend(123u64.to_le_bytes());
    msg.extend([24, 1, 0, 0, 1, 0, 2, 0, 6, 0, 0, 0]);
    msg.extend([0; 24]);
    msg.extend([6, 7, 8, 10, 20, 30]);
    let mut g = Graphics::new(5, 1, Limits::default()).unwrap();
    for n in 0..msg.len() {
        assert!(g.orders(&msg[..n], false, 24).is_err());
    }
    g.orders(&msg, false, 24).unwrap();
    let saved = g.take_classic_bitmaps();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].key, 123);
    assert_eq!(saved[0].pixels, [10, 20, 30, 255, 6, 7, 8, 255]);
}

#[test]
fn revision_three_nscodec_requires_negotiation_and_retains_the_original_rows() {
    let data = include_bytes!("../fixtures/nscodec.bin");
    let mut msg = vec![1, 0, 3];
    msg.extend((15 + data.len() as u16).to_le_bytes());
    msg.extend([0x32, 0, 8, 0, 0]);
    msg.extend(7u64.to_le_bytes());
    msg.extend([32, 0, 0, 1, 15, 0, 10, 0]);
    msg.extend((data.len() as u32).to_le_bytes());
    msg.extend(data);
    let mut g = Graphics::new(15, 10, Limits::default()).unwrap();
    assert!(g.orders(&msg, false, 32).is_err());
    g.orders_with_codecs(&msg, false, 32, true).unwrap();
    let saved = g.take_classic_bitmaps();
    let expected: Vec<_> = include_bytes!("../fixtures/nscodec.bgra")
        .chunks_exact(60)
        .rev()
        .flatten()
        .copied()
        .collect();
    assert_eq!(saved[0].pixels, expected);
}

// MS-RDPEGDI 2.2.2.2.1.1.1.8 and 2.2.2.2.1.2.4. Indexed drawing
// orders refer to palette entries, even after an overlapping screen copy.
#[test]
fn indexed_gdi_orders_preserve_indices_for_palette_changes_and_rops() {
    let mut display = Graphics::new(4, 1, Limits::default()).unwrap();
    let palette = [
        2, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 77, 88, 99, 21, 34, 55, 56, 76, 96,
    ];
    display.palette_update(&palette).unwrap();
    let opaque = [1, 0, 9, 10, 0x7c, 2, 0, 1, 0, 1, 231, 47];
    assert!(display.orders(&opaque, false, 8).unwrap());
    let a = [99, 88, 77, 255];
    assert_eq!(display.pixels()[..8], [a, a].concat());
    // PATINVERT: index 1 XOR 3 is index 2, not the XOR of their RGB values.
    let pat = [1, 0, 9, 1, 0x5d, 0, 1, 0, 1, 0, 1, 0, 0x5a, 3, 15, 23];
    assert!(display.orders(&pat, false, 8).unwrap());
    let b = [55, 34, 21, 255];
    assert_eq!(display.pixels()[..8], [a, b].concat());
    let copy = [1, 0, 9, 2, 0x1d, 1, 0, 3, 0, 1, 0, 0xcc];
    display.orders(&copy, false, 8).unwrap();
    let mut second = palette;
    second[11..14].copy_from_slice(&[42, 53, 64]);
    assert!(display.palette_update(&second).unwrap());
    let c = [64, 53, 42, 255];
    assert_eq!(display.pixels(), [c, c, b, [0, 0, 0, 255]].concat());
}

#[test]
fn indexed_memblt_uses_the_selected_cached_palette_in_order() {
    let mut display = Graphics::new(2, 1, Limits::default()).unwrap();
    display
        .palette_update(&[2, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 42, 53, 64, 21, 34, 55])
        .unwrap();
    let table = |color| {
        let mut data = vec![3, 0xfc, 3, 0, 0, 1, 5, 0, 1];
        let mut entries = [[0u8; 4]; 256];
        entries[7] = color;
        data.extend(entries.concat());
        data
    };
    let mut orders = vec![
        5, 0, 3, 6, 0, 0, 0, 0, 0, 0, 4, 1, 8, 4, 0, 0, 0, 7, 7, 7, 7,
    ];
    let mem = |x| {
        [
            9, 13, 0xff, 1, 0, 5, x, 0, 0, 0, 1, 0, 1, 0, 0xcc, 0, 0, 0, 0, 0, 0,
        ]
    };
    orders.extend(table([64, 53, 42, 8]));
    orders.extend(mem(0));
    orders.extend(table([55, 34, 21, 0]));
    orders.extend(mem(1));
    assert!(display.orders(&orders, false, 8).unwrap());
    assert_eq!(display.pixels(), [64, 53, 42, 255, 55, 34, 21, 255]);
    let before = display.pixels().to_vec();
    for (index, count) in [(6, 256u16), (0, 255)] {
        let mut bad = vec![1, 0];
        bad.extend(table([0; 4]));
        bad[8] = index;
        bad[9..11].copy_from_slice(&count.to_le_bytes());
        assert!(display.orders(&bad, false, 8).is_err());
        assert_eq!(display.pixels(), before);
    }
}

#[test]
fn rgb555_cache_accepts_server_pixel_depth_and_two_byte_container_only_in_15_bit_sessions() {
    for bpp in [15, 16] {
        let mut display = Graphics::new(2, 1, Limits::default()).unwrap();
        // The revision 1 cache in xrdp 0.10 supplies 15 rather than the
        // 16-bit storage width in TS_CACHE_BITMAP_UNCOMPRESSED.
        let mut orders = vec![
            2, 0, 3, 6, 0, 0, 0, 0, 0, 0, 2, 1, bpp, 4, 0, 0, 0, 0, 0x7c, 0xe0, 3,
        ];
        orders.extend([
            9, 13, 0xff, 1, 0, 0, 0, 0, 0, 0, 2, 0, 1, 0, 0xcc, 0, 0, 0, 0, 0, 0,
        ]);
        display.orders(&orders, false, 15).unwrap();
        assert_eq!(display.pixels(), [0, 0, 255, 255, 0, 255, 0, 255]);
        if bpp == 15 {
            assert!(
                Graphics::new(2, 1, Limits::default())
                    .unwrap()
                    .orders(&orders, false, 16)
                    .is_err()
            );
        }
    }
}
