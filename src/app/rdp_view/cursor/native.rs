//! Compositor cursors do not wait for a desktop/UI frame on pointer motion.
//! GPUI owns the controls around the desktop. Inside the desktop RustTerm
//! installs a native shape or hides the pointer for software composition.
use gpui::{Bounds, Pixels, Window};
use rustrdp::graphics::PointerShape;
use std::sync::Arc;

#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
mod x11;
#[cfg(target_os = "linux")]
use wayland::Cursor as Backend;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows::Cursor as Backend;

pub(in crate::app::rdp_view) struct Image {
    width: u32,
    height: u32,
    pub(in crate::app::rdp_view) hotspot: (i32, i32),
    scale: i32,
    pixels: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Geometry {
    width: u32,
    height: u32,
    hotspot: (i32, i32),
    scale: i32,
}

impl Geometry {
    #[cfg(target_os = "linux")]
    fn for_output(
        size: (u16, u16),
        hotspot: (u16, u16),
        logical: [i32; 2],
        pixels: [i32; 2],
    ) -> Option<Self> {
        let x = logical[0] as f32 / pixels[0] as f32;
        let y = logical[1] as f32 / pixels[1] as f32;
        Self::new(size, hotspot, (x, y), x.min(y).recip())
    }

    fn new(
        size: (u16, u16),
        hotspot: (u16, u16),
        scale: (f32, f32),
        device_scale: f32,
    ) -> Option<Self> {
        Self::scaled(
            size,
            hotspot,
            scale,
            device_scale,
            cfg!(target_os = "linux"),
        )
    }

    fn scaled(
        size: (u16, u16),
        hotspot: (u16, u16),
        scale: (f32, f32),
        device_scale: f32,
        surface_coordinates: bool,
    ) -> Option<Self> {
        if size.0 == 0
            || size.1 == 0
            || ![scale.0, scale.1, device_scale]
                .iter()
                .all(|value| value.is_finite() && *value > 0.)
        {
            return None;
        }
        // Wayland uses integer buffer scaling and logical hotspots; Win32
        // uses physical pixels for both, including fractional monitor DPI.
        let (scale, buffer_scale) = if surface_coordinates {
            (scale, device_scale.ceil().clamp(1., 8.) as i32)
        } else {
            ((scale.0 * device_scale, scale.1 * device_scale), 1)
        };
        let width = (f32::from(size.0) * scale.0).round().max(1.) * buffer_scale as f32;
        let height = (f32::from(size.1) * scale.1).round().max(1.) * buffer_scale as f32;
        if !(1. ..=1024.).contains(&width) || !(1. ..=1024.).contains(&height) {
            return None;
        }
        Some(Self {
            width: width as u32,
            height: height as u32,
            hotspot: (
                ((f32::from(hotspot.0) * scale.0).round() as i32)
                    .min(width as i32 / buffer_scale - 1),
                ((f32::from(hotspot.1) * scale.1).round() as i32)
                    .min(height as i32 / buffer_scale - 1),
            ),
            scale: buffer_scale,
        })
    }
}

fn image(shape: &PointerShape, geometry: Geometry) -> Option<Image> {
    if shape.requires_background() {
        return None;
    }
    let (width, height) = shape.size();
    let mut pixels = vec![0; usize::from(width) * usize::from(height) * 4];
    shape.composite_overlay(&mut pixels).ok()?;
    Some(prepare_image(
        image::RgbaImage::from_raw(u32::from(width), u32::from(height), pixels)?,
        geometry,
    ))
}

#[cfg(target_os = "linux")]
impl Image {
    pub(in crate::app::rdp_view) fn for_output(
        shape: &PointerShape,
        logical: [i32; 2],
        pixels: [i32; 2],
        samples: Option<&super::CursorSamples>,
    ) -> Option<Self> {
        let geometry = Geometry::for_output(shape.size(), shape.hotspot(), logical, pixels)?;
        if !shape.requires_background() {
            return image(shape, geometry);
        }
        let samples = samples?;
        let (width, height) = shape.size();
        let pixels = shape.render_overlay(|x, y| samples.sample(x, y));
        let buffer = image::RgbaImage::from_raw(width.into(), height.into(), pixels)?;
        Some(prepare_image(buffer, geometry))
    }

    // Core Wayland has no default-cursor request. Keep a visible arrow on
    // compositors predating wp_cursor_shape_manager_v1.
    pub(in crate::app::rdp_view) fn fallback_arrow() -> Self {
        let rows: &[&[u8]] = &[
            b"#",
            b"##",
            b"#.#",
            b"#..#",
            b"#...#",
            b"#....#",
            b"#.....#",
            b"#......#",
            b"#.......#",
            b"#........#",
            b"#.........#",
            b"#.....#####",
            b"#..#..#",
            b"#.# #..#",
            b"##  #..#",
            b"#    ##",
        ];
        let mut pixels = vec![0; 12 * rows.len() * 4];
        for (y, row) in rows.iter().enumerate() {
            for (x, color) in row.iter().enumerate() {
                let offset = (y * 12 + x) * 4;
                let argb = match color {
                    b'#' => 0xff000000u32,
                    b'.' => 0xffffffff,
                    _ => continue,
                };
                pixels[offset..offset + 4].copy_from_slice(&argb.to_ne_bytes());
            }
        }
        Self {
            width: 12,
            height: rows.len() as u32,
            hotspot: (0, 0),
            scale: 1,
            pixels,
        }
    }
}

#[cfg(any(windows, test))]
fn monochrome_bitmap(size: (u16, u16), geometry: Geometry, masks: &[(bool, bool)]) -> Vec<u8> {
    let (width, height) = (geometry.width as usize, geometry.height as usize);
    let (source_width, source_height) = (usize::from(size.0), usize::from(size.1));
    // Win32 ICONINFO uses WORD-aligned rows, AND above XOR, both MSB first.
    let stride = width.div_ceil(16) * 2;
    let mut bitmap = vec![0; stride * height * 2];
    let (and_plane, xor_plane) = bitmap.split_at_mut(stride * height);
    for y in 0..height {
        let source_y = (2 * y + 1) * source_height / (2 * height);
        for x in 0..width {
            // Boolean cursor operations must stay discrete even at fractional DPI.
            let source_x = (2 * x + 1) * source_width / (2 * width);
            let (and, xor) = masks[source_y * source_width + source_x];
            let offset = y * stride + x / 8;
            and_plane[offset] |= u8::from(and) << (7 - x % 8);
            xor_plane[offset] |= u8::from(xor) << (7 - x % 8);
        }
    }
    bitmap
}

fn prepare(
    backend: &mut Backend,
    shape: &PointerShape,
    geometry: Geometry,
) -> anyhow::Result<bool> {
    #[cfg(windows)]
    if shape.requires_background()
        && let Some(masks) = shape.monochrome_masks()
    {
        let bitmap = monochrome_bitmap(shape.size(), geometry, &masks.collect::<Vec<_>>());
        return backend.prepare_monochrome(geometry, &bitmap);
    }
    match image(shape, geometry) {
        Some(image) => backend.prepare(&image),
        None => Ok(false),
    }
}

fn prepare_image(mut buffer: image::RgbaImage, geometry: Geometry) -> Image {
    // Resize in premultiplied space so transparent edges cannot bleed color.
    // Wayland consumes this directly; Win32 converts back when uploading.
    for image::Rgba(pixel) in buffer.pixels_mut() {
        for channel in 0..3 {
            pixel[channel] = ((u16::from(pixel[channel]) * u16::from(pixel[3]) + 127) / 255) as u8;
        }
        #[cfg(target_endian = "big")]
        pixel.reverse();
    }
    let pixels = if buffer.dimensions() == (geometry.width, geometry.height) {
        buffer.into_raw()
    } else {
        image::imageops::resize(
            &buffer,
            geometry.width,
            geometry.height,
            image::imageops::FilterType::Triangle,
        )
        .into_raw()
    };
    Image {
        width: geometry.width,
        height: geometry.height,
        hotspot: geometry.hotspot,
        scale: geometry.scale,
        pixels,
    }
}

#[derive(Default)]
pub(in crate::app::rdp_view) struct Cursor {
    backend: Option<Backend>,
    #[cfg(target_os = "linux")]
    x11: Option<x11::Cursor>,
    attempted: bool,
    prepared: Option<(Arc<PointerShape>, Geometry)>,
    active: bool,
}

impl Cursor {
    pub fn active(&self) -> bool {
        self.active
    }

    pub fn needs_sync(&self, owns_pointer: bool) -> bool {
        #[cfg(target_os = "linux")]
        if self.x11.is_some() {
            return true;
        }
        self.backend.is_some() || (!self.attempted && owns_pointer)
    }

    pub fn reset(&mut self) {
        self.active = false;
        self.prepared = None;
        if let Some(backend) = &mut self.backend {
            backend.suspend();
        }
        #[cfg(target_os = "linux")]
        if let Some(cursor) = &mut self.x11 {
            cursor.hide(false);
        }
    }

    pub fn apply(
        &mut self,
        shape: Option<&Arc<PointerShape>>,
        bounds: Option<Bounds<Pixels>>,
        scale: (f32, f32),
        window: &Window,
    ) -> bool {
        if !self.attempted {
            if bounds.is_none() {
                return false;
            }
            self.attempted = true;
            self.backend = Backend::new(window).ok();
            #[cfg(target_os = "linux")]
            if self.backend.is_none() {
                self.x11 = x11::Cursor::new(window);
            }
        }
        let hovered = window.is_window_hovered()
            && bounds.is_some_and(|bounds| bounds.contains(&window.mouse_position()));
        #[cfg(target_os = "linux")]
        if let Some(cursor) = &mut self.x11 {
            cursor.hide(hovered);
        }
        if let Some(backend) = &mut self.backend {
            let result = (|| {
                backend.poll()?;
                backend.set_bounds(bounds, window.scale_factor());
                let desired = shape.and_then(|shape| {
                    (!shape.requires_background()
                        || (cfg!(windows) && shape.monochrome_masks().is_some()))
                    .then(|| {
                        Geometry::new(shape.size(), shape.hotspot(), scale, window.scale_factor())
                    })
                    .flatten()
                    .map(|geometry| (shape, geometry))
                });
                if let Some((shape, geometry)) = desired {
                    if !self
                        .prepared
                        .as_ref()
                        .is_some_and(|(previous, previous_geometry)| {
                            Arc::ptr_eq(previous, shape) && *previous_geometry == geometry
                        })
                    {
                        if !prepare(backend, shape, geometry)? {
                            return Ok(false);
                        }
                        self.prepared = Some((shape.clone(), geometry));
                    }
                    backend.show(hovered)
                } else {
                    #[cfg(windows)]
                    if hovered {
                        self.prepared = None;
                    }
                    backend.hide(hovered)?;
                    Ok(false)
                }
            })();
            match result {
                Ok(active) => self.active = active,
                Err(_) => {
                    self.backend = None;
                    self.prepared = None;
                    self.active = false;
                }
            }
        }
        self.active
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn native_span_cursor_tracks_the_focused_outputs_fractional_scale() {
        let geometry = Geometry::for_output((25, 30), (5, 10), [2048, 1152], [2560, 1440]).unwrap();
        assert_eq!(
            (geometry.width, geometry.height, geometry.scale),
            (40, 48, 2)
        );
        assert_eq!(geometry.hotspot, (4, 8));
        assert!(Geometry::for_output((25, 30), (5, 10), [0, 0], [2560, 1440]).is_none());
    }

    #[test]
    fn cursor_ownership_starts_an_untried_backend_even_without_a_shape() {
        let mut cursor = Cursor::default();
        assert!(!cursor.needs_sync(false));
        assert!(cursor.needs_sync(true));
        cursor.attempted = true; // Initialization failed or the platform is unsupported.
        assert!(!cursor.needs_sync(true));
        assert!(!cursor.needs_sync(false));
    }

    #[test]
    fn monochrome_cursor_scales_bits_and_pads_each_mask_row() {
        let masks = [
            (false, false),
            (false, true),
            (true, true),
            (true, false),
            (true, true),
            (false, true),
        ];
        let geometry = Geometry::scaled((3, 2), (2, 1), (1., 1.), 2., false).unwrap();
        assert_eq!(geometry.hotspot, (4, 2));
        assert_eq!(
            monochrome_bitmap((3, 2), geometry, &masks),
            [
                0x0c, 0, 0x0c, 0, 0xf0, 0, 0xf0, 0, 0x3c, 0, 0x3c, 0, 0x3c, 0, 0x3c, 0,
            ]
        );
    }

    #[test]
    fn scaled_cursor_buffers_and_hotspots_use_wayland_coordinate_spaces() {
        for fit in [0.25, 0.5, 1., 1.75, 2.] {
            for dpi in [1., 1.25, 1.5, 2., 3.] {
                let geometry = Geometry::scaled((33, 27), (7, 9), (fit, fit), dpi, true).unwrap();
                assert_eq!(geometry.scale, dpi.ceil() as i32);
                assert_eq!(geometry.width % geometry.scale as u32, 0);
                assert_eq!(geometry.height % geometry.scale as u32, 0);
                assert_eq!(
                    geometry.hotspot,
                    ((7. * fit).round() as i32, (9. * fit).round() as i32)
                );
                assert!((geometry.width as f32 / geometry.scale as f32 - 33. * fit).abs() <= 0.5);
            }
        }
        for scale in [0., -1., f32::NAN, f32::INFINITY, 1000.] {
            assert!(Geometry::new((32, 32), (0, 0), (scale, scale), 1.).is_none());
        }
        let tiny = Geometry::new((3, 3), (2, 2), (0.25, 0.25), 1.).unwrap();
        assert_eq!(tiny.hotspot, (0, 0));
    }

    #[test]
    fn windows_cursor_dimensions_and_hotspot_use_physical_pixels() {
        for fit in [0.25, 0.5, 1., 1.75, 2.] {
            for dpi in [1., 1.25, 1.5, 2., 3.] {
                let geometry = Geometry::scaled((33, 27), (7, 9), (fit, fit), dpi, false).unwrap();
                assert_eq!(geometry.scale, 1);
                assert_eq!(geometry.width, (33. * fit * dpi).round() as u32);
                assert_eq!(geometry.height, (27. * fit * dpi).round() as u32);
                assert_eq!(
                    geometry.hotspot,
                    (
                        (7. * fit * dpi).round() as i32,
                        (9. * fit * dpi).round() as i32
                    )
                );
            }
        }
        let tiny = Geometry::scaled((3, 3), (2, 2), (0.25, 0.25), 1.25, false).unwrap();
        assert_eq!((tiny.width, tiny.height, tiny.hotspot), (1, 1, (0, 0)));
        for dpi in [0., -1., f32::NAN, f32::INFINITY, 1000.] {
            assert!(Geometry::scaled((32, 32), (0, 0), (1., 1.), dpi, false).is_none());
        }
    }

    #[test]
    fn alpha_is_premultiplied_before_interpolation_without_color_fringes() {
        let geometry = Geometry {
            width: 2,
            height: 1,
            hotspot: (0, 0),
            scale: 1,
        };
        let buffer =
            image::RgbaImage::from_raw(2, 1, vec![200, 100, 50, 128, 255, 255, 255, 0]).unwrap();
        let converted = prepare_image(buffer.clone(), geometry);
        #[cfg(target_endian = "little")]
        assert_eq!(converted.pixels, [100, 50, 25, 128, 0, 0, 0, 0]);
        let scaled = prepare_image(
            buffer,
            Geometry {
                width: 8,
                ..geometry
            },
        );
        assert_eq!(scaled.pixels.len(), 32);
        #[cfg(target_endian = "little")]
        for pixel in scaled.pixels.as_chunks::<4>().0 {
            assert!(pixel[0] <= pixel[3]);
            assert!(pixel[1] <= pixel[0]);
            assert!(pixel[2] <= pixel[1]);
            if pixel[3] == 0 {
                assert_eq!(*pixel, [0; 4]);
            }
        }
    }
}
