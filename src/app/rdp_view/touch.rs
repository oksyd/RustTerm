use super::{Zoom, digitizer::NativeTouch};
use gpui::{Bounds, Pixels, point, px};
use rustrdp::{TouchAttributes, TouchContact, TouchPhase};

#[derive(Clone, Copy, PartialEq)]
struct Surface {
    viewport: Bounds<Pixels>,
    image_size: (u16, u16),
    zoom: Zoom,
    pan: (f32, f32),
    scale: f32,
    toolbar: Option<Bounds<Pixels>>,
}

impl Surface {
    fn attributes(self, mut attributes: TouchAttributes) -> TouchAttributes {
        attributes.rect = attributes.rect.and_then(|[left, top, right, bottom]| {
            let displayed = super::render::desktop_device_bounds(
                self.viewport,
                self.image_size,
                self.zoom,
                self.pan,
                self.scale,
            )
            .size;
            if displayed.width.0 <= 0 || displayed.height.0 <= 0 {
                return None;
            }
            let sx = f64::from(self.image_size.0) / f64::from(displayed.width.0);
            let sy = f64::from(self.image_size.1) / f64::from(displayed.height.0);
            // RDPEI rotates these exclusive bounds after scaling. A quarter
            // turn exchanges the physical axes of the unrotated rectangle.
            let (sx, sy) = if matches!(attributes.orientation, Some(90 | 270)) {
                (sy, sx)
            } else {
                (sx, sy)
            };
            let bounds = [
                (f64::from(left) * sx).floor(),
                (f64::from(top) * sy).floor(),
                (f64::from(right) * sx).ceil(),
                (f64::from(bottom) * sy).ceil(),
            ];
            bounds
                .iter()
                .all(|x| (-16383.0..=16383.0).contains(x))
                .then(|| bounds.map(|x| x as i16))
        });
        attributes
    }

    fn position(self, x: i32, y: i32, captured: bool) -> Option<(u16, u16)> {
        let position = point(px(x as f32 / self.scale), px(y as f32 / self.scale));
        if !captured
            && self
                .toolbar
                .is_some_and(|bounds| bounds.contains(&position))
        {
            return None;
        }
        super::render::map_desktop_position(
            position,
            self.viewport,
            self.image_size,
            self.zoom,
            self.pan,
            self.scale,
            captured,
        )
    }
}

// A Windows pointer ID is wider than an RDPEI contact ID. Reserve the slot
// through the entire UP frame even if a new finger lands in the same frame.
#[derive(Default)]
struct ContactIds(Vec<Option<u32>>);

impl ContactIds {
    fn map(&mut self, surface: Surface, input: &[NativeTouch], capacity: u8) -> Vec<TouchContact> {
        self.0.resize(usize::from(capacity), None);
        let mut mapped = Vec::with_capacity(input.len());
        for point in input {
            let down = point.phase == TouchPhase::Down;
            let Some((x, y)) = surface.position(point.x, point.y, !down) else {
                continue;
            };
            let slot = if down {
                self.0.iter().position(Option::is_none)
            } else {
                self.0.iter().position(|slot| *slot == Some(point.id))
            };
            if let Some(index) = slot {
                self.0[index] = Some(point.id);
                mapped.push(TouchContact {
                    id: index as u8,
                    x,
                    y,
                    phase: point.phase,
                    attributes: surface.attributes(point.attributes),
                });
            }
        }
        for contact in &mapped {
            if matches!(contact.phase, TouchPhase::Up | TouchPhase::Cancel) {
                self.0[usize::from(contact.id)] = None;
            }
        }
        mapped
    }
}

#[cfg(any(windows, target_os = "linux"))]
mod desktop;
#[cfg(any(windows, target_os = "linux"))]
pub(super) use desktop::DesktopTouch;

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;

    fn surface() -> Surface {
        Surface {
            viewport: Bounds::new(point(px(10.), px(20.)), size(px(200.), px(100.))),
            image_size: (100, 100),
            zoom: Zoom::Fit,
            pan: (0., 0.),
            scale: 1.5,
            toolbar: Some(Bounds::new(point(px(90.), px(20.)), size(px(30.), px(10.)))),
        }
    }

    #[test]
    fn first_touch_excludes_letterbox_and_fullscreen_controls_and_captured_motion_reaches_edges() {
        let surface = surface();
        assert_eq!(surface.position(30, 75, false), None);
        assert_eq!(surface.position(150, 31, false), None);
        assert_eq!(surface.position(165, 105, false), Some((50, 50)));
        assert_eq!(surface.position(-4, 999, true), Some((0, 99)));
    }

    #[test]
    fn contact_area_scales_from_device_pixels_and_preserves_reported_pressure_and_orientation() {
        let mut ids = ContactIds::default();
        let attributes = TouchAttributes {
            rect: Some([-6, -3, 9, 6]),
            orientation: Some(90),
            pressure: Some(720),
        };
        let point = NativeTouch {
            id: 400,
            x: 165,
            y: 105,
            phase: TouchPhase::Down,
            attributes,
        };
        let frame = ids.map(surface(), &[point], 1);
        assert_eq!(
            frame[0].attributes,
            TouchAttributes {
                rect: Some([-4, -2, 6, 4]),
                ..attributes
            }
        );
    }

    #[test]
    fn quarter_turn_contact_extents_follow_the_rotated_pixel_axes() {
        let surface = Surface {
            viewport: Bounds::new(point(px(0.), px(0.)), size(px(103.), px(52.))),
            image_size: (200, 100),
            scale: 1.,
            ..surface()
        };
        let attributes = TouchAttributes {
            rect: Some([-16, -16, 16, 16]),
            orientation: Some(90),
            pressure: None,
        };
        assert_eq!(
            surface.attributes(attributes).rect,
            Some([-31, -32, 31, 32])
        );
    }

    #[test]
    fn two_fingers_keep_distinct_ids_through_a_lift_and_reused_windows_pointer_id() {
        let at = |id, phase| NativeTouch {
            id,
            phase,
            x: 165,
            y: 105,
            attributes: TouchAttributes::default(),
        };
        let mut ids = ContactIds::default();
        let mut map = |input: &[_]| {
            ids.map(surface(), input, 2)
                .into_iter()
                .map(|p| (p.id, p.phase))
                .collect::<Vec<_>>()
        };
        use TouchPhase::*;
        assert_eq!(map(&[at(1, Down), at(257, Down)]), [(0, Down), (1, Down)]);
        assert_eq!(map(&[at(257, Update), at(1, Up)]), [(1, Update), (0, Up)]);
        assert_eq!(map(&[at(257, Cancel)]), [(1, Cancel)]);
        assert_eq!(map(&[at(257, Update)]), []);
        assert_eq!(map(&[at(257, Down)]), [(0, Down)]);
    }
}
