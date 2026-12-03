use super::*;

pub(super) struct RetainedBand {
    pub base: Arc<RenderImage>,
    pub change: Band,
    pub source: Arc<RdpTile>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Band {
    Rows(Range<u16>),
    Columns(Range<u16>),
}

pub(super) enum Difference {
    Identical,
    Band(Band),
    Full,
}

#[cfg(test)]
thread_local! {
    static ROW_COMPARISON_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Band {
    pub fn region(&self, tile: Bounds<u16>) -> Bounds<u16> {
        match self {
            Self::Rows(rows) => Bounds::new(
                point(tile.left(), tile.top() + rows.start),
                size(tile.size.width, rows.len() as u16),
            ),
            Self::Columns(columns) => Bounds::new(
                point(tile.left() + columns.start, tile.top()),
                size(columns.len() as u16, tile.size.height),
            ),
        }
    }

    pub fn outside(&self, full: Bounds<Pixels>, band: Bounds<Pixels>) -> [Bounds<Pixels>; 2] {
        match self {
            Self::Rows(_) => [
                Bounds::from_corners(full.origin, point(full.right(), band.top())),
                Bounds::from_corners(point(full.left(), band.bottom()), full.bottom_right()),
            ],
            Self::Columns(_) => [
                Bounds::from_corners(full.origin, point(band.left(), full.bottom())),
                Bounds::from_corners(point(band.right(), full.top()), full.bottom_right()),
            ],
        }
    }
}

/// Compare with the base texture, including when the previous draw had its own
/// band or the frame receiver skipped updates. Whole-row byte comparisons avoid
/// per-pixel work. Broad changes near both edges reject a row band immediately.
pub(super) fn difference(tile: &RdpTile, base: &RenderImage) -> Difference {
    let Some(bytes) = base.as_bytes(0) else {
        return Difference::Full;
    };
    let stride = usize::from(tile.width) * 4;
    let padded = stride + 8;
    let slices = |row: u16, x: Range<usize>| {
        let row = usize::from(row);
        let base_offset = (row + 1) * padded + 4;
        let offset = row * stride;
        (
            &bytes[base_offset + x.start..base_offset + x.end],
            &tile.pixels[offset + x.start..offset + x.end],
        )
    };
    let equal = |row, x: Range<usize>| {
        #[cfg(test)]
        ROW_COMPARISON_BYTES.update(|n| n + x.len());
        let (old, new) = slices(row, x);
        old == new
    };
    let Some(first) = (0..tile.height).find(|&y| !equal(y, 0..stride)) else {
        return Difference::Identical;
    };
    let last = (first + 1..tile.height)
        .rfind(|&y| !equal(y, 0..stride))
        .unwrap_or(first);
    if last - first < tile.height / 2 {
        return Difference::Band(Band::Rows(first..last + 1));
    }
    // A rounded edge or shadow can grow wider on later rows. Compare the
    // margins in bulk; only locate individual pixels when a margin changes.
    let differences = |row, x: Range<usize>| {
        let (old, new) = slices(row, x);
        old.as_chunks::<4>()
            .0
            .iter()
            .zip(new.as_chunks::<4>().0)
            .map(|(a, b)| a != b)
    };
    let mut pixels = differences(first, 0..stride);
    let Some(mut left) = pixels.position(|changed| changed) else {
        return Difference::Identical;
    };
    let mut right = pixels
        .rposition(|changed| changed)
        .map_or(left + 1, |i| left + i + 2);
    let mut remaining_rows = first + 1..=last;
    while right - left <= usize::from(tile.width / 2) {
        let Some(y) = remaining_rows.next() else {
            return Difference::Band(Band::Columns(left as u16..right as u16));
        };
        let before = 0..left * 4;
        if !equal(y, before.clone()) {
            left = differences(y, before)
                .position(|changed| changed)
                .unwrap_or(left);
        }
        let after = right * 4..stride;
        if !equal(y, after.clone()) {
            right += differences(y, after)
                .rposition(|changed| changed)
                .map_or(0, |i| i + 1);
        }
    }
    Difference::Full
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile() -> Arc<RdpTile> {
        let mut pixels = [2, 3, 5, 127].repeat(12 * 20);
        pixels[0] = 101;
        Arc::new(RdpTile {
            x: 2,
            y: 3,
            width: 12,
            height: 20,
            pixels,
        })
    }

    fn changed(base: &RdpTile, xs: Range<usize>, ys: Range<usize>) -> Arc<RdpTile> {
        let mut tile = base.clone();
        for y in ys {
            for x in xs.clone() {
                let start = (y * usize::from(tile.width) + x) * 4;
                tile.pixels[start..start + 4].copy_from_slice(&[55, 77, 99, 64]);
            }
        }
        Arc::new(tile)
    }

    #[test]
    fn widespread_changes_reject_bands_without_comparing_the_entire_texture() {
        let base = tile();
        let texture = RenderImage::new([image::Frame::new(tile_buffer(&base).unwrap())]);
        let all = changed(&base, 0..12, 0..20);
        ROW_COMPARISON_BYTES.set(0);
        assert!(matches!(difference(&all, &texture), Difference::Full));
        assert_eq!(ROW_COMPARISON_BYTES.get(), 2 * 12 * 4);
        let mut diagonal = (*changed(&base, 5..6, 0..20)).clone();
        diagonal.pixels[(10 * 12 + 11) * 4] = 42;
        assert!(matches!(difference(&diagonal, &texture), Difference::Full));
    }

    #[test]
    fn vertical_band_includes_staggered_edges_across_unchanged_rows() {
        let side = usize::from(RDP_TILE_SIZE);
        let base = RdpTile {
            x: 0,
            y: 0,
            width: RDP_TILE_SIZE,
            height: RDP_TILE_SIZE,
            pixels: [2, 3, 5, 127].repeat(side * side),
        };
        let texture = RenderImage::new([image::Frame::new(tile_buffer(&base).unwrap())]);
        let top = changed(&base, 205..206, 0..2);
        let mut shadow = (*changed(&top, 207..212, side - 3..side)).clone();
        shadow.pixels[(side / 2 * side + 200) * 4 + 3] = 31;
        let Difference::Band(band) = difference(&shadow, &texture) else {
            panic!("a twelve-column shadow should reuse the base texture");
        };
        assert_eq!(band, Band::Columns(200..212));
        let bounds = Bounds::new(point(0, 0), size(base.width, base.height));
        let buffer = tile_region_buffer(&shadow, band.region(bounds)).unwrap();
        assert_eq!(buffer.as_raw().len(), 14 * (side + 2) * 4);
    }

    // Rasterize interiors using the same mutually exclusive masks as paint.
    // Pixel centers must belong to exactly one layer, including translucent pixels.
    fn assert_pixels(tile: &TileImage, expected: &RdpTile, scale: f32) {
        let TileSprite::Ready(TilePaint::Image(primary)) = &tile.sprite else {
            panic!("expected a painted texture");
        };
        let dimensions = (32, 32);
        let desktop = Bounds::new(
            point(px(4. / scale), px(6. / scale)),
            size(px(32. / scale), px(32. / scale)),
        );
        let bounds = tile_bounds(tile.region, desktop, dimensions, scale);
        let region = tile
            .band
            .as_ref()
            .map_or(tile.region, |band| band.change.region(tile.region));
        let core = tile_bounds(region, desktop, dimensions, scale);
        for y in 0..expected.height {
            for x in 0..expected.width {
                let pos = bounds.origin
                    + point(
                        px((f32::from(x) + 0.5) / scale),
                        px((f32::from(y) + 0.5) / scale),
                    );
                let mut actual = None;
                let offset = (usize::from(y) * usize::from(expected.width) + usize::from(x)) * 4;
                let wanted = &expected.pixels[offset..offset + 4];
                let sample = |image: &RenderImage, region: Bounds<u16>| {
                    let x = usize::from(expected.x + x - region.left()) + 1;
                    let y = usize::from(expected.y + y - region.top()) + 1;
                    let offset = (y * (usize::from(region.size.width) + 2) + x) * 4;
                    &image.as_bytes(0).unwrap()[offset..offset + 4] == wanted
                };
                if let Some(band) = &tile.band {
                    for clip in band.change.outside(bounds, core) {
                        if clip.contains(&pos) {
                            assert!(actual.replace(sample(&band.base, tile.region)).is_none())
                        }
                    }
                }
                if core.contains(&pos) {
                    assert!(actual.replace(sample(primary, region)).is_none())
                }
                assert_eq!(actual, Some(true), "pixel {x},{y} at scale {scale}");
            }
        }
    }

    #[gpui::test]
    fn atlas_reuses_the_base_across_skips_restores_and_zoom(app: &mut gpui::TestAppContext) {
        let cx = app.add_empty_window();
        cx.draw(Point::default(), size(px(32.), px(32.)), |_, _| {
            canvas(
                |_, _, _| (),
                |_, _, window, _| {
                    let desktop = Bounds::new(Point::default(), size(px(32.), px(32.)));
                    let mut images = DesktopImages::default();
                    let mut retired = Vec::new();
                    let base = tile();
                    let rows = changed(&base, 0..12, 5..7);
                    let columns = changed(&base, 5..7, 0..20);
                    let mut shadow = (*changed(&columns, 7..9, 8..14)).clone();
                    shadow.pixels[(17 * 12 + 3) * 4 + 3] = 31;
                    let shadow = Arc::new(shadow);
                    let edge = changed(&base, 11..12, 0..20);
                    let mut paint = |tile: &mut TileImage, visible| {
                        tile.paint(
                            desktop,
                            visible,
                            (32, 32),
                            1.,
                            window,
                            &mut Default::default(),
                        )
                        .unwrap()
                    };
                    let full_bytes = (12 + 2) * (20 + 2) * 4;
                    for (revision, source, bytes, retired_count) in [
                        (1, &base, full_bytes, 0),
                        (2, &rows, 14 * 4 * 4, 0),
                        (5, &columns, 4 * 22 * 4, 1),
                        (6, &shadow, 8 * 22 * 4, 1),
                        (7, &base, 0, 1),
                        (8, &edge, 3 * 22 * 4, 0),
                    ] {
                        retired.clear();
                        images
                            .update(revision, std::slice::from_ref(source), true, &mut retired)
                            .unwrap();
                        let current = &mut images.tiles[0];
                        assert_eq!(retired.len(), retired_count);
                        if revision == 2 {
                            assert_eq!(
                                Arc::strong_count(&base),
                                1,
                                "raw base pixels remain reusable"
                            );
                            let above = Bounds::new(point(px(2.), px(3.)), size(px(12.), px(2.)));
                            assert_eq!(
                                paint(current, above),
                                Some(0),
                                "offscreen band stays unuploaded"
                            );
                            assert!(!current.changed_in(desktop, above, (32, 32), 1.));
                        }
                        if revision == 7 {
                            let restored =
                                Bounds::new(point(px(7.), px(3.)), size(px(1.), px(20.)));
                            assert!(current.changed_in(desktop, restored, (32, 32), 1.));
                        }
                        assert_eq!(paint(current, desktop), Some(bytes));
                        assert_eq!(paint(current, desktop), Some(0), "local repaint");
                        for scale in [1., 1.25, 1.5, 2.] {
                            assert_pixels(current, source, scale);
                        }
                    }
                    retired.clear();
                    images.tiles[0].restore_full_texture(&mut retired);
                    assert_eq!(retired.len(), 2);
                    assert!(images.tiles[0].band.is_none());
                    assert_eq!(paint(&mut images.tiles[0], desktop), Some(full_bytes));
                    assert_pixels(&images.tiles[0], &edge, 1.);
                },
            )
            .size_full()
        });
    }
}
