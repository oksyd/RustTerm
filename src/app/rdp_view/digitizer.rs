//! Native digitizer frames are routed to the pane where each contact began.
use rustrdp::{TouchAttributes, TouchPhase};
use std::{collections::BTreeMap, time::Instant};

#[cfg(target_os = "linux")]
mod linux;
mod pen;
#[cfg(target_os = "linux")]
pub(super) use linux::TouchHook;
pub(super) use pen::NativePen;
#[cfg(windows)]
mod native;
#[cfg(windows)]
pub(super) use native::TouchHook;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct NativeTouch {
    pub id: u32,
    pub x: i32,
    pub y: i32,
    pub phase: TouchPhase,
    pub attributes: TouchAttributes,
}

#[cfg(any(windows, test))]
fn attributes(
    point: (i32, i32),
    area: Option<[i32; 4]>,
    orientation: Option<u32>,
    pressure: Option<u32>,
) -> TouchAttributes {
    // POINTER_TOUCH_INFO measures clockwise from right; MS-RDPEI
    // 2.2.3.3.1.1 measures counter-clockwise from up.
    let mut orientation = orientation
        .filter(|&a| a < 360)
        .map(|degrees| ((630 - degrees) % 360) as u16);
    let offset = |edge: i32, origin: i32| i64::from(edge) - i64::from(origin);
    let rect = area
        .filter(|[l, t, r, b]| l < r && t < b)
        .and_then(|[l, t, r, b]| {
            let [l, t, r, b] = [
                offset(l, point.0),
                offset(t, point.1),
                offset(r, point.0),
                offset(b, point.1),
            ];
            // Win32 supplies a screen-aligned bounding box. RDPEI rotates the
            // encoded rectangle around the contact point to produce that geometry.
            // At an oblique angle the bounds do not determine the original shape.
            let (rect, angle) = match orientation {
                Some(90) => ([-b, l, -t, r], orientation),
                Some(180) => ([-r, -b, -l, -t], orientation),
                Some(270) => ([t, -r, b, -l], orientation),
                Some(0) => ([l, t, r, b], orientation),
                _ => ([l, t, r, b], None),
            };
            let [l, t, r, b] = rect.map(i16::try_from);
            let rect = [l.ok()?, t.ok()?, r.ok()?, b.ok()?];
            orientation = angle;
            Some(rect)
        });
    TouchAttributes {
        rect,
        orientation,
        pressure: pressure.filter(|&p| p <= 1024).map(|p| p as u16),
    }
}

#[derive(Default)]
struct Contacts {
    held: BTreeMap<u32, NativeTouch>,
    frame: Option<u32>,
    claimed: Vec<u32>,
}

impl Contacts {
    fn frame(
        &mut self,
        id: u32,
        time: Instant,
        points: &[NativeTouch],
        hit: &dyn Fn(i32, i32) -> bool,
        send: &dyn Fn(Instant, &[NativeTouch]) -> bool,
    ) {
        if self.frame == Some(id) {
            return;
        }
        self.frame = Some(id);
        self.claimed.clear();
        let mut changes = Vec::new();
        for &point in points {
            if point.phase == TouchPhase::Down {
                // A lost capture can omit the last local UP. A fresh DOWN
                // with a recycled id starts a separate targeting decision.
                if self
                    .held
                    .get(&point.id)
                    .is_some_and(|previous| previous.phase == TouchPhase::Cancel)
                {
                    self.held.remove(&point.id);
                }
                if hit(point.x, point.y) {
                    changes.push(point);
                }
            } else if let Some(previous) = self.held.get(&point.id) {
                self.claimed.push(point.id);
                if previous.phase != TouchPhase::Cancel {
                    changes.push(point);
                }
            }
        }
        if !changes.is_empty() {
            if send(time, &changes) {
                for point in changes {
                    if point.phase == TouchPhase::Down {
                        self.claimed.push(point.id);
                    }
                    if matches!(point.phase, TouchPhase::Down | TouchPhase::Update) {
                        self.held.insert(point.id, point);
                    }
                }
            } else if !self.claimed.is_empty() {
                // A prompt can acquire input between DOWN and UP. Release all
                // remote contacts before forgetting their local lifetimes.
                self.cancel(time, send);
            }
        }
        for point in points {
            if matches!(point.phase, TouchPhase::Up | TouchPhase::Cancel) {
                self.held.remove(&point.id);
            }
        }
    }

    fn cancel(&mut self, time: Instant, send: &dyn Fn(Instant, &[NativeTouch]) -> bool) {
        let mut canceled = Vec::new();
        for contact in self.held.values_mut() {
            if contact.phase != TouchPhase::Cancel {
                contact.phase = TouchPhase::Cancel;
                canceled.push(*contact);
            }
        }
        if !canceled.is_empty() {
            send(time, &canceled);
        }
    }

    #[cfg(any(windows, test))]
    fn lose_capture(
        &mut self,
        id: u32,
        time: Instant,
        send: &dyn Fn(Instant, &[NativeTouch]) -> bool,
    ) -> bool {
        let Some(mut contact) = self.held.remove(&id) else {
            return self.claimed.contains(&id);
        };
        if contact.phase != TouchPhase::Cancel {
            contact.phase = TouchPhase::Cancel;
            send(time, &[contact]);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use TouchPhase::*;
    use std::cell::RefCell;

    fn touch(id: u32, x: i32, phase: TouchPhase) -> NativeTouch {
        NativeTouch {
            id,
            x,
            y: 25,
            phase,
            attributes: TouchAttributes::default(),
        }
    }

    #[test]
    fn digitizer_attributes_follow_the_wire_axes_and_use_only_valid_reported_values() {
        for (clockwise_from_right, wire_rotation, wire_rect) in [
            (0, Some(270), [-6, -7, 2, 10]),
            (90, Some(180), [-7, -2, 10, 6]),
            (180, Some(90), [-2, -10, 6, 7]),
            (270, Some(0), [-10, -6, 7, 2]),
            (359, None, [-10, -6, 7, 2]),
        ] {
            let actual = attributes(
                (-150, 20),
                Some([-160, 14, -143, 22]),
                Some(clockwise_from_right),
                Some(1024),
            );
            assert_eq!(actual.rect, Some(wire_rect));
            assert_eq!(actual.orientation, wire_rotation);
            assert_eq!(actual.pressure, Some(1024));
        }
        for area in [None, Some([1, 1, 1, 5]), Some([i32::MIN, 1, i32::MAX, 5])] {
            assert_eq!(
                attributes((10, 20), area, Some(360), Some(1025)),
                TouchAttributes::default()
            );
        }
        assert_eq!(attributes((0, 0), None, None, Some(0)).pressure, Some(0));
        assert_eq!(
            attributes((0, 0), None, Some(359), None).orientation,
            Some(271)
        );
    }

    #[test]
    fn mixed_touch_frames_route_each_contact_from_its_down_and_deliver_each_frame_once() {
        let mut contacts = Contacts::default();
        let received = RefCell::new(Vec::new());
        let send = |_, points: &[NativeTouch]| {
            received.borrow_mut().push(points.to_vec());
            true
        };
        let hit = |x, _| x < 50;
        let time = Instant::now();
        let down = [touch(7, 10, Down), touch(8, 70, Down), touch(9, 20, Down)];
        contacts.frame(100, time, &down, &hit, &send);
        contacts.frame(100, time, &down, &hit, &send);
        assert_eq!(contacts.claimed, [7, 9]);
        let moved = [touch(7, 60, Update), touch(8, 20, Update), touch(9, 40, Up)];
        contacts.frame(107, time, &moved, &hit, &send);
        assert_eq!(contacts.claimed, [7, 9]);
        assert_eq!(
            *received.borrow(),
            [vec![down[0], down[2]], vec![moved[0], moved[2]]]
        );
        contacts.frame(108, time, &[touch(9, 60, Down)], &hit, &send);
        assert!(contacts.claimed.is_empty());
    }

    #[test]
    fn losing_the_view_cancels_owned_touches_once_and_consumes_their_remaining_messages() {
        let mut contacts = Contacts::default();
        let received = RefCell::new(Vec::new());
        let send = |_, points: &[NativeTouch]| {
            received.borrow_mut().push(points.to_vec());
            true
        };
        let time = Instant::now();
        contacts.frame(1, time, &[touch(25, 5, Down)], &|_, _| true, &send);
        contacts.cancel(time, &send);
        contacts.cancel(time, &send);
        for (frame, phase) in [(2, Update), (3, Up)] {
            contacts.frame(frame, time, &[touch(25, 6, phase)], &|_, _| false, &send);
            assert_eq!(contacts.claimed, [25]);
        }
        assert_eq!(
            *received.borrow(),
            [vec![touch(25, 5, Down)], vec![touch(25, 5, Cancel)]]
        );
        assert!(contacts.held.is_empty());
    }

    #[test]
    fn losing_one_pointer_capture_keeps_the_other_contact_alive() {
        let mut contacts = Contacts::default();
        let received = RefCell::new(Vec::new());
        let send = |_, points: &[NativeTouch]| {
            received.borrow_mut().push(points.to_vec());
            true
        };
        let now = Instant::now();
        contacts.frame(
            1,
            now,
            &[touch(4, 5, Down), touch(7, 10, Down)],
            &|_, _| true,
            &send,
        );
        assert!(contacts.lose_capture(4, now, &send));
        assert!(!contacts.lose_capture(9, now, &send));
        contacts.frame(2, now, &[touch(7, 12, Update)], &|_, _| false, &send);
        assert_eq!(
            received.borrow()[1..],
            [vec![touch(4, 5, Cancel)], vec![touch(7, 12, Update)]]
        );
    }

    #[test]
    fn a_declined_down_allows_the_complete_native_mouse_fallback() {
        let mut contacts = Contacts::default();
        let time = Instant::now();
        contacts.frame(1, time, &[touch(4, 5, Down)], &|_, _| true, &|_, _| false);
        assert!(contacts.claimed.is_empty());
        for (id, phase) in [(2, Update), (3, Up)] {
            contacts.frame(
                id,
                time,
                &[touch(4, 2, phase)],
                &|_, _| true,
                &|_, _| panic!(),
            );
            assert!(contacts.claimed.is_empty());
        }
    }

    #[test]
    fn a_declined_end_cancels_the_remote_gesture_and_keeps_its_end_local() {
        let mut contacts = Contacts::default();
        let now = Instant::now();
        contacts.frame(
            1,
            now,
            &[touch(4, 5, Down), touch(7, 10, Down)],
            &|_, _| true,
            &|_, _| true,
        );
        let delivered = RefCell::new(Vec::new());
        let send = |_, points: &[NativeTouch]| {
            if points.iter().all(|p| p.phase == Cancel) {
                delivered.borrow_mut().extend_from_slice(points);
                true
            } else {
                false
            }
        };
        contacts.frame(2, now, &[touch(4, 6, Up)], &|_, _| false, &send);
        assert_eq!(contacts.claimed, [4]);
        assert_eq!(
            *delivered.borrow(),
            [touch(4, 5, Cancel), touch(7, 10, Cancel)]
        );
        for (frame, phase) in [(3, Update), (4, Up)] {
            contacts.frame(
                frame,
                now,
                &[touch(7, 15, phase)],
                &|_, _| false,
                &|_, _| panic!(),
            );
            assert_eq!(contacts.claimed, [7]);
        }
        assert!(contacts.held.is_empty());
    }

    #[test]
    fn a_recycled_canceled_id_does_not_swallow_an_unrelated_local_drag() {
        let mut contacts = Contacts::default();
        let now = Instant::now();
        contacts.frame(1, now, &[touch(8, 10, Down)], &|_, _| true, &|_, _| true);
        contacts.cancel(now, &|_, _| true);
        for (frame, phase) in [(2, Down), (3, Update), (4, Up)] {
            contacts.frame(
                frame,
                now,
                &[touch(8, 10, phase)],
                &|_, _| false,
                &|_, _| panic!(),
            );
            assert!(contacts.claimed.is_empty());
        }
    }
}
