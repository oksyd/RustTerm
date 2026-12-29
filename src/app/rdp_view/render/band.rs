use super::*;
use rustrdp::graphics::Damage;

pub(super) struct RetainedBand {
    pub base: TilePaint,
    pub region: Bounds<u16>,
    pub source: Arc<RdpTile>,
    extra: Vec<Overlay>,
}

struct Overlay {
    region: Bounds<u16>,
    image: Option<Arc<RenderImage>>,
}

impl RetainedBand {
    pub fn new(base: TilePaint, source: Arc<RdpTile>, region: Bounds<u16>) -> Self {
        Self {
            base,
            region,
            source,
            extra: Vec::new(),
        }
    }

    pub fn add(&mut self, region: Bounds<u16>) {
        self.extra.push(Overlay {
            region,
            image: None,
        });
    }

    pub fn regions(&self) -> impl Iterator<Item = Bounds<u16>> + '_ {
        std::iter::once(self.region).chain(self.extra.iter().map(|overlay| overlay.region))
    }

    pub fn bounds(&self) -> Bounds<u16> {
        self.extra
            .iter()
            .fold(self.region, |bounds, overlay| bounds.union(&overlay.region))
    }

    pub fn saves_pixels(&self) -> bool {
        let padded = |width: u16, height: u16| (usize::from(width) + 2) * (usize::from(height) + 2);
        self.regions()
            .map(|r| padded(r.size.width, r.size.height))
            .sum::<usize>()
            < padded(self.source.width, self.source.height)
    }

    pub fn into_images(self) -> impl Iterator<Item = Arc<RenderImage>> {
        let base = match self.base {
            TilePaint::Image(image) => Some(image),
            TilePaint::Solid(_) => None,
        };
        base.into_iter()
            .chain(self.extra.into_iter().filter_map(|overlay| overlay.image))
    }

    // Subtract the remaining disjoint overlays from each base clip without
    // allocating a list of masks. Depth is bounded by the tile's region limit.
    pub fn for_each_uncovered(
        &self,
        clip: Bounds<Pixels>,
        bounds: &impl Fn(Bounds<u16>) -> Bounds<Pixels>,
        emit: &mut impl FnMut(Bounds<Pixels>) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        uncovered(&self.extra, clip, bounds, emit)
    }

    pub fn paint_extra(
        &mut self,
        bounds: impl Fn(Bounds<u16>) -> Bounds<Pixels>,
        visible: Bounds<Pixels>,
        window: &mut Window,
        prepared: &mut performance::PreparedTiles,
    ) -> anyhow::Result<usize> {
        let mut bytes = 0;
        for overlay in &mut self.extra {
            let core = bounds(overlay.region);
            if core.is_empty() || !core.intersects(&visible) {
                continue;
            }
            let image = if let Some(image) = &overlay.image {
                image.clone()
            } else {
                let started = Instant::now();
                let buffer = tile_region_buffer(&self.source, overlay.region)?;
                let len = buffer.as_raw().len();
                let image = Arc::new(RenderImage::new([image::Frame::new(buffer)]));
                bytes += len;
                prepared.record(len, started.elapsed());
                overlay.image = Some(image.clone());
                image
            };
            ui::desktop::paint_tile(window, core, overlay.region.size, image)?;
        }
        Ok(bytes)
    }
}

fn uncovered(
    overlays: &[Overlay],
    clip: Bounds<Pixels>,
    bounds: &impl Fn(Bounds<u16>) -> Bounds<Pixels>,
    emit: &mut impl FnMut(Bounds<Pixels>) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    if clip.is_empty() {
        return Ok(());
    }
    for (index, overlay) in overlays.iter().enumerate() {
        let intersection = clip.intersect(&bounds(overlay.region));
        if !intersection.is_empty() {
            for remainder in outside(clip, intersection) {
                uncovered(&overlays[index + 1..], remainder, bounds, emit)?;
            }
            return Ok(());
        }
    }
    emit(clip)
}

pub(super) enum Difference {
    Identical,
    Region(Bounds<u16>),
    Full,
}

#[cfg(test)]
thread_local! {
    static ROW_COMPARISON_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// Disjoint masks keep even translucent pixels on exactly one layer.
pub(super) fn outside(full: Bounds<Pixels>, core: Bounds<Pixels>) -> [Bounds<Pixels>; 4] {
    [
        Bounds::from_corners(full.origin, point(full.right(), core.top())),
        Bounds::from_corners(point(full.left(), core.bottom()), full.bottom_right()),
        Bounds::from_corners(
            point(full.left(), core.top()),
            point(core.left(), core.bottom()),
        ),
        Bounds::from_corners(
            point(core.right(), core.top()),
            point(full.right(), core.bottom()),
        ),
    ]
}

/// Compare only the candidate rectangle. Its spans are relative to the
/// rectangle, while the texture and pixel buffer retain their full strides.
pub(super) fn difference(tile: &RdpTile, base: &TilePaint, area: Damage) -> Difference {
    let stride = usize::from(tile.width) * 4;
    let start = usize::from(area.x - tile.x) * 4;
    let width = usize::from(area.width) * 4;
    let solid_row;
    let (bytes, base_stride) = match base {
        TilePaint::Image(image) => {
            let Some(bytes) = image.as_bytes(0) else {
                return Difference::Full;
            };
            let padded = stride + 8;
            (&bytes[padded + 4 + start..], padded)
        }
        TilePaint::Solid(color) => {
            // The same BGRA scanline backs every row, without a texture.
            let [r, g, b, a] = u32::from(*color).to_be_bytes();
            solid_row = [[b, g, r, a]; RDP_TILE_SIZE as usize];
            if area.width > RDP_TILE_SIZE {
                return Difference::Full;
            }
            (solid_row.as_flattened(), 0)
        }
    };
    let slices = |row: u16, x: Range<usize>| {
        #[cfg(test)]
        ROW_COMPARISON_BYTES.update(|n| n + x.len());
        let row = usize::from(area.y - tile.y + row);
        let base_offset = row * base_stride;
        let offset = row * stride + start;
        (
            &bytes[base_offset + x.start..base_offset + x.end],
            offset + x.start..offset + x.end,
        )
    };
    let equal = |row, x: Range<usize>| {
        let (old, new) = slices(row, x);
        tile.pixels.matches_row(new.start, old)
    };
    let Some(first) = (0..area.height).find(|&y| !equal(y, 0..width)) else {
        return Difference::Identical;
    };
    let last = (first + 1..area.height)
        .rfind(|&y| !equal(y, 0..width))
        .unwrap_or(first);
    let region = |left: u16, right: u16| {
        Difference::Region(Bounds::new(
            point(area.x + left, area.y + first),
            size(right - left, last - first + 1),
        ))
    };
    // A rounded edge or shadow can grow wider on later rows. Compare the
    // margins in bulk; only locate individual pixels when a margin changes.
    let differences = |row, x: Range<usize>| {
        let (old, span) = slices(row, x);
        let new = tile.pixels.row(span);
        let mut pixels = old.as_chunks::<4>().0.iter().zip(new.as_chunks::<4>().0);
        let left = pixels.position(|(a, b)| a != b)?;
        let right = pixels
            .rposition(|(a, b)| a != b)
            .map_or(left + 1, |i| left + i + 2);
        Some((left, right))
    };
    let Some((mut left, mut right)) = differences(first, 0..width) else {
        return Difference::Identical;
    };
    let mut remaining_rows = first + 1..=last;
    while right - left <= usize::from(tile.width / 2) {
        if left == 0 && right == usize::from(area.width) {
            return region(0, area.width);
        }
        let Some(y) = remaining_rows.next() else {
            return region(left as u16, right as u16);
        };
        let before = 0..left * 4;
        if !equal(y, before.clone()) {
            left = differences(y, before).map_or(left, |(x, _)| x);
        }
        let after = right * 4..width;
        if !equal(y, after.clone()) {
            right += differences(y, after).map_or(0, |(_, x)| x);
        }
    }
    // A merged rectangle can span half of both axes and still need only
    // a fraction of the texture. Use the actual area for the upload budget.
    let pixels = u32::from(area.width) * u32::from(last - first + 1);
    if pixels <= u32::from(tile.width) * u32::from(tile.height) / 2 {
        region(0, area.width)
    } else {
        Difference::Full
    }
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
            pixels: pixels.into(),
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
    fn restored_shared_pixels_reuse_the_uploaded_texture_without_rescanning() {
        let base = tile();
        let restored = Arc::new((*base).clone());
        let mut image = TileImage::new(&base, 1).unwrap();
        let bounds = Bounds::new(Point::default(), size(px(12.), px(20.)));
        let Some(TilePaint::Image(texture)) = image
            .prepare_visible(bounds, bounds, &mut Default::default())
            .unwrap()
        else {
            panic!("expected a textured tile");
        };
        image.uploaded = true;
        drop(base);
        let mut retired = Vec::new();
        let inside = changed(&restored, 4..6, 8..12);
        image.replace(&inside, 2, true, &mut retired).unwrap();
        assert!(image.band.is_some());
        ROW_COMPARISON_BYTES.set(0);
        image.replace(&restored, 3, true, &mut retired).unwrap();
        assert!(image.band.is_none());
        assert!(
            matches!(image.retained_base(), Some(TilePaint::Image(base)) if Arc::ptr_eq(base, &texture))
        );
        assert!(retired.is_empty());
        assert_eq!(ROW_COMPARISON_BYTES.get(), 0);
    }

    #[test]
    fn merged_strokes_covering_less_than_half_a_tile_keep_the_base_texture() {
        let base = tile();
        let edited = changed(&changed(&base, 0..4, 0..12), 5..8, 0..12);
        let area = Damage {
            x: base.x,
            y: base.y,
            width: 8,
            height: 12,
        };
        let mut image = TileImage::new(&edited, 2).unwrap();
        image.retain_changes(&edited, &texture(&base), [area].into_iter());
        let band = image.band.as_ref().expect("expected a local update");
        assert_eq!(band.region, Bounds::new(point(base.x, base.y), size(8, 12)));
    }

    #[test]
    fn widespread_changes_reject_bands_without_comparing_the_entire_texture() {
        let base = tile();
        let texture = texture(&base);
        let all = changed(&base, 0..12, 0..20);
        let full = TileBase::default().comparison_area(&base).unwrap();
        ROW_COMPARISON_BYTES.set(0);
        assert!(matches!(difference(&all, &texture, full), Difference::Full));
        assert_eq!(ROW_COMPARISON_BYTES.get(), 3 * 12 * 4);
        let mut diagonal = (*changed(&base, 5..6, 0..20)).clone();
        diagonal.pixels[(10 * 12 + 11) * 4] = 42;
        assert!(matches!(
            difference(&diagonal, &texture, full),
            Difference::Full
        ));
    }

    #[test]
    fn native_caret_over_a_solid_tile_only_uploads_the_padded_caret() {
        let side = usize::from(RDP_TILE_SIZE);
        let base = Arc::new(RdpTile {
            x: 100,
            y: 200,
            width: RDP_TILE_SIZE,
            height: RDP_TILE_SIZE,
            pixels: [17, 53, 149, 255].repeat(side * side).into(),
        });
        let bounds = Bounds::new(Point::default(), size(px(side as f32), px(side as f32)));
        let mut tile = TileImage::new(&base, 1).unwrap();
        let mut retired = Vec::new();
        let prepare = |tile: &mut TileImage| {
            tile.prepare_visible(bounds, bounds, &mut Default::default())
                .unwrap()
                .unwrap()
        };
        assert!(matches!(prepare(&mut tile), TilePaint::Solid(_)));
        let caret = changed(&base, 30..32, 80..100);
        tile.replace(&caret, 2, true, &mut retired).unwrap();
        let TilePaint::Image(patch) = prepare(&mut tile) else {
            panic!("missing caret");
        };
        assert_eq!(patch.as_bytes(0).unwrap().len(), 4 * 22 * 4);
        assert!(retired.is_empty());
        ROW_COMPARISON_BYTES.set(0);
        tile.replace(&base, 4, true, &mut retired).unwrap();
        assert_eq!(ROW_COMPARISON_BYTES.get(), 0);
        assert_eq!(retired.len(), 1);
        assert!(Arc::ptr_eq(&retired[0], &patch));
        assert!(matches!(prepare(&mut tile), TilePaint::Solid(color) if color == rgb(0x953511)));
        assert!(tile.into_images().next().is_none());
    }

    #[test]
    fn small_interior_change_only_uploads_its_padded_rectangle() {
        let side = usize::from(RDP_TILE_SIZE);
        let base = RdpTile {
            x: 100,
            y: 200,
            width: RDP_TILE_SIZE,
            height: RDP_TILE_SIZE,
            pixels: [2, 3, 5, 127].repeat(side * side).into(),
        };
        let texture = texture(&base);
        let caret = changed(&base, 30..32, 80..100);
        let candidate = Damage {
            x: 130,
            y: 280,
            width: 2,
            height: 20,
        };
        ROW_COMPARISON_BYTES.set(0);
        let Difference::Region(area) = difference(&caret, &texture, candidate) else {
            panic!("expected a partial update");
        };
        assert!(ROW_COMPARISON_BYTES.get() <= 2 * 20 * 4);
        let pixels = tile_region_buffer(&caret, area).unwrap();
        assert_eq!(pixels.as_raw().len(), 4 * 22 * 4);
        assert_eq!(area, Bounds::new(point(130, 280), size(2, 20)));
    }

    #[test]
    fn vertical_band_includes_staggered_edges_across_unchanged_rows() {
        let side = usize::from(RDP_TILE_SIZE);
        let base = RdpTile {
            x: 0,
            y: 0,
            width: RDP_TILE_SIZE,
            height: RDP_TILE_SIZE,
            pixels: [2, 3, 5, 127].repeat(side * side).into(),
        };
        let texture = texture(&base);
        let top = changed(&base, 205..206, 0..2);
        let mut shadow = (*changed(&top, 207..212, side - 3..side)).clone();
        shadow.pixels[(side / 2 * side + 200) * 4 + 3] = 31;
        let full = TileBase::default().comparison_area(&base).unwrap();
        let Difference::Region(area) = difference(&shadow, &texture, full) else {
            panic!("a twelve-column shadow should reuse the base texture");
        };
        assert_eq!(area, Bounds::new(point(200, 0), size(12, base.height)));
        let buffer = tile_region_buffer(&shadow, area).unwrap();
        assert_eq!(buffer.as_raw().len(), 14 * (side + 2) * 4);
    }

    fn texture(tile: &RdpTile) -> TilePaint {
        TilePaint::Image(Arc::new(RenderImage::new([image::Frame::new(
            tile_buffer(tile).unwrap(),
        )])))
    }

    // Rasterize interiors using the same mutually exclusive masks as paint.
    // Pixel centers must belong to exactly one layer, including translucent pixels.
    fn assert_pixels(tile: &TileImage, expected: &RdpTile, scale: f32) {
        let TileSprite::Ready(primary) = &tile.sprite else {
            panic!("expected a painted tile");
        };
        let dimensions = (32, 32);
        let desktop = Bounds::new(
            point(px(4. / scale), px(6. / scale)),
            size(px(32. / scale), px(32. / scale)),
        );
        let bounds = tile_bounds(tile.region, desktop, dimensions, scale);
        let region = tile.band.as_ref().map_or(tile.region, |band| band.region);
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
                let sample = |paint: &TilePaint, region: Bounds<u16>| {
                    let image = match paint {
                        TilePaint::Image(image) => image,
                        TilePaint::Solid(color) => {
                            let [b, g, r, a] = wanted else { return false };
                            return u32::from(*color) == u32::from_be_bytes([*r, *g, *b, *a]);
                        }
                    };
                    let x = usize::from(expected.x + x - region.left()) + 1;
                    let y = usize::from(expected.y + y - region.top()) + 1;
                    let offset = (y * (usize::from(region.size.width) + 2) + x) * 4;
                    &image.as_bytes(0).unwrap()[offset..offset + 4] == wanted
                };
                if let Some(band) = &tile.band {
                    let to_bounds = |region| tile_bounds(region, desktop, dimensions, scale);
                    for clip in outside(bounds, core) {
                        band.for_each_uncovered(clip, &to_bounds, &mut |clip| {
                            if clip.contains(&pos) {
                                assert!(actual.replace(sample(&band.base, tile.region)).is_none())
                            }
                            Ok(())
                        })
                        .unwrap();
                    }
                    for overlay in &band.extra {
                        if to_bounds(overlay.region).contains(&pos) {
                            let paint = TilePaint::Image(overlay.image.clone().unwrap());
                            assert!(actual.replace(sample(&paint, overlay.region)).is_none());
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
    fn native_diagonal_carets_upload_only_the_two_padded_regions(app: &mut gpui::TestAppContext) {
        let cx = app.add_empty_window();
        let side = RDP_TILE_SIZE;
        let size = size(px(f32::from(side)), px(f32::from(side)));
        cx.draw(Point::default(), size, |_, _| {
            canvas(
                |_, _, _| (),
                move |_, _, window, _| {
                    let bounds = Bounds::new(Point::default(), size);
                    let base = RdpTile {
                        x: 0,
                        y: 0,
                        width: side,
                        height: side,
                        pixels: [2, 3, 5, 255].repeat(usize::from(side).pow(2)).into(),
                    };
                    let first = Damage {
                        x: 0,
                        y: 0,
                        width: 2,
                        height: 20,
                    };
                    let last = Damage {
                        x: side - 2,
                        y: side - 20,
                        ..first
                    };
                    let edited = changed(
                        &changed(&base, 0..2, 0..20),
                        usize::from(last.x)..usize::from(side),
                        usize::from(last.y)..usize::from(side),
                    );
                    let mut image = TileImage::new(&edited, 2).unwrap();
                    image.retain_changes(&edited, &texture(&base), [first, last].into_iter());
                    let bytes = image
                        .paint(
                            bounds,
                            bounds,
                            (side, side),
                            1.,
                            window,
                            &mut Default::default(),
                        )
                        .unwrap();
                    assert_eq!(bytes, Some(2 * 4 * 22 * 4));
                },
            )
            .size_full()
        });
    }

    #[gpui::test]
    fn sparse_uploads_skip_the_gap_and_retire_on_zoom(app: &mut gpui::TestAppContext) {
        let cx = app.add_empty_window();
        cx.draw(Point::default(), size(px(32.), px(32.)), |_, _| {
            canvas(
                |_, _, _| (),
                |_, _, window, _| {
                    let desktop = Bounds::new(Point::default(), size(px(32.), px(32.)));
                    let base = tile();
                    let edited = changed(&changed(&base, 0..2, 0..3), 10..12, 17..20);
                    let mut image = TileImage::new(&edited, 2).unwrap();
                    let first = Damage {
                        x: 2,
                        y: 3,
                        width: 2,
                        height: 3,
                    };
                    let second = Damage {
                        x: 12,
                        y: 20,
                        ..first
                    };
                    image.retain_changes(&edited, &texture(&base), [first, second].into_iter());
                    let gap = Bounds::new(point(px(5.), px(8.)), size(px(6.), px(6.)));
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
                    assert_eq!(paint(&mut image, gap), Some(0));
                    assert!(!image.changed_in(desktop, gap, (32, 32), 1.));
                    assert_eq!(paint(&mut image, desktop), Some(2 * 4 * 5 * 4));
                    assert_eq!(paint(&mut image, desktop), Some(0));
                    for scale in [1., 1.25, 1.5, 2.] {
                        assert_pixels(&image, &edited, scale);
                    }
                    let mut retired = Vec::new();
                    image.restore_full_texture(&mut retired);
                    assert_eq!(retired.len(), 3);
                    assert_eq!(paint(&mut image, desktop), Some(14 * 22 * 4));
                    assert_pixels(&image, &edited, 1.);
                },
            )
            .size_full()
        });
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
                    let inside = changed(&base, 4..6, 8..12);
                    let fill = Arc::new(RdpTile {
                        pixels: [17, 53, 149, 255].repeat(12 * 20).into(),
                        ..(*base).clone()
                    });
                    let caret = changed(&fill, 4..6, 8..12);
                    let moved = changed(&fill, 5..7, 0..8);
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
                        (9, &inside, 4 * 6 * 4, 1),
                        (10, &fill, 0, 1),
                        (11, &caret, 4 * 6 * 4, 0),
                        (13, &moved, 4 * 10 * 4, 1),
                        (14, &fill, 0, 1),
                        (15, &caret, 4 * 6 * 4, 0),
                    ] {
                        retired.clear();
                        images
                            .update(revision, std::slice::from_ref(source), true, &mut retired)
                            .unwrap();
                        let current = &mut images.tiles[0];
                        assert_eq!(retired.len(), retired_count);
                        if matches!(revision, 2 | 11) {
                            assert_eq!(
                                Arc::strong_count(if revision == 2 { &base } else { &fill }),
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
                        if matches!(revision, 7 | 14) {
                            let restored =
                                Bounds::new(point(px(7.), px(3.)), size(px(1.), px(20.)));
                            assert!(current.changed_in(desktop, restored, (32, 32), 1.));
                        }
                        assert_eq!(paint(current, desktop), Some(bytes));
                        assert_eq!(paint(current, desktop), Some(0), "local repaint");
                        for scale in [1., 1.25, 1.5, 2.] {
                            assert_pixels(current, source, scale);
                        }
                        if matches!(revision, 9 | 15) {
                            retired.clear();
                            current.restore_full_texture(&mut retired);
                            assert_eq!(retired.len(), if revision == 9 { 2 } else { 1 });
                            assert!(current.band.is_none());
                            assert_eq!(paint(current, desktop), Some(full_bytes));
                            assert_pixels(current, source, 1.);
                        }
                    }
                },
            )
            .size_full()
        });
    }
}
