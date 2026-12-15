use rustrdp::{PenAttributes, PenPhase};
use std::time::Instant;

#[derive(Clone, Copy)]
pub(in crate::app::rdp_view) struct NativePen {
    pub id: u32,
    pub slot: u8,
    pub x: i32,
    pub y: i32,
    pub phase: PenPhase,
    pub captured_at: Instant,
    pub attributes: PenAttributes,
}

type Deliver<'a> = dyn Fn(NativePen, bool) -> bool + 'a;

#[derive(Default)]
pub(super) struct PenRoute([Stroke; 4]);

impl PenRoute {
    pub(super) fn owns(&self, id: u32) -> bool {
        self.0.iter().any(|s| s.owns(id))
    }
    pub(super) fn held(&self) -> bool {
        self.0.iter().any(Stroke::held)
    }
    pub(super) fn duplicate(&self, id: u32, frame: u32) -> Option<bool> {
        self.0.iter().find_map(|s| s.duplicate(id, frame))
    }
    pub(super) fn sample(&mut self, frame: u32, mut p: NativePen, send: &Deliver<'_>) -> bool {
        if let Some(handled) = self.duplicate(p.id, frame) {
            return handled;
        }
        let slot = self
            .0
            .iter()
            .position(|s| s.owns(p.id))
            .or_else(|| self.0.iter().position(|s| !s.held()));
        let Some(slot) = slot else {
            return false;
        };
        p.slot = slot as u8;
        self.0[slot].sample(frame, p, send)
    }
    pub(super) fn cancel(&mut self, send: &Deliver<'_>) {
        for stroke in &mut self.0 {
            stroke.cancel(send);
        }
    }
    pub(super) fn leave(&mut self, id: u32, lost: bool, send: &Deliver<'_>) -> bool {
        self.0.iter_mut().any(|s| s.leave(id, lost, send))
    }
}

#[derive(Default)]
struct Stroke {
    active: Option<NativePen>,
    // Consume a canceled stroke through its lift to avoid a compatibility mouse click.
    suppressed: Option<u32>,
    last: Option<(u32, u32, bool)>,
}

impl Stroke {
    fn owns(&self, id: u32) -> bool {
        self.active.is_some_and(|p| p.id == id) || self.suppressed == Some(id)
    }

    pub(super) fn held(&self) -> bool {
        self.suppressed.is_some() || self.active.is_some()
    }

    pub(super) fn duplicate(&self, id: u32, frame: u32) -> Option<bool> {
        self.last
            .filter(|&(i, f, _)| (i, f) == (id, frame))
            .map(|(_, _, claimed)| claimed)
    }

    pub(super) fn sample(&mut self, frame: u32, p: NativePen, send: &Deliver<'_>) -> bool {
        if let Some(handled) = self.duplicate(p.id, frame) {
            return handled;
        }
        let handled = self.route(p, send);
        self.last = Some((p.id, frame, handled));
        handled
    }

    fn route(&mut self, p: NativePen, send: &Deliver<'_>) -> bool {
        use PenPhase::*;
        if self.suppressed == Some(p.id) {
            if p.phase == Down {
                self.suppressed = None; // recycled pointer ID
            } else {
                if matches!(p.phase, Up | UpInRange | Leave | Cancel | Hover) {
                    self.suppressed = None;
                }
                return true;
            }
        }
        let engaged = self
            .active
            .is_some_and(|previous| matches!(previous.phase, Down | Update));
        if self.active.is_none() && !matches!(p.phase, Down | Hover) {
            return false;
        }
        // Hover and a fresh stroke are hit-tested at their current position.
        // Only a stroke that started here can continue outside the desktop.
        if send(p, engaged || matches!(p.phase, Leave | Cancel)) {
            self.active = match p.phase {
                Up | Leave | Cancel => None,
                _ => Some(p),
            };
            true
        } else {
            self.cancel(send);
            if matches!(p.phase, Up | UpInRange | Leave | Cancel) {
                self.suppressed = None;
            }
            engaged
        }
    }

    pub(super) fn cancel(&mut self, send: &Deliver<'_>) {
        if let Some(last) = self.active.take() {
            if matches!(last.phase, PenPhase::Down | PenPhase::Update) {
                self.suppressed = Some(last.id);
            }
            send(
                NativePen {
                    phase: PenPhase::Cancel,
                    captured_at: Instant::now(),
                    ..last
                },
                true,
            );
        }
    }

    pub(super) fn leave(&mut self, id: u32, lost_capture: bool, send: &Deliver<'_>) -> bool {
        if let Some(p) = self.active.filter(|p| p.id == id) {
            let phase = if lost_capture || matches!(p.phase, PenPhase::Down | PenPhase::Update) {
                PenPhase::Cancel
            } else {
                PenPhase::Leave
            };
            send(
                NativePen {
                    phase,
                    captured_at: Instant::now(),
                    ..p
                },
                true,
            );
            self.active = None;
            return true;
        }
        if self.suppressed == Some(id) {
            self.suppressed = None;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PenPhase::*;
    #[test]
    fn simultaneous_strokes_keep_their_slots_when_another_pen_leaves() {
        let mut route = PenRoute::default();
        let sample = |id, phase| NativePen {
            id,
            slot: 0,
            x: 1,
            y: 2,
            phase,
            captured_at: Instant::now(),
            attributes: Default::default(),
        };
        let seen = std::cell::RefCell::new(Vec::new());
        let send = |p: NativePen, _| {
            seen.borrow_mut().push((p.id, p.slot, p.phase));
            true
        };
        assert!(route.sample(1, sample(19, Down), &send));
        assert!(route.sample(1, sample(61, Down), &send));
        assert!(route.sample(2, sample(19, Up), &send));
        assert!(route.sample(3, sample(61, Update), &send));
        assert!(route.sample(3, sample(34, Hover), &send));
        route.cancel(&send);
        assert_eq!(
            &*seen.borrow(),
            &[
                (19, 0, Down),
                (61, 1, Down),
                (19, 0, Up),
                (61, 1, Update),
                (34, 0, Hover),
                (34, 0, Cancel),
                (61, 1, Cancel)
            ]
        );
    }
    #[test]
    fn hover_leaves_chrome_local_and_a_canceled_stroke_has_no_mouse_tail() {
        let mut route = PenRoute::default();
        let point = |x, phase| NativePen {
            id: 80,
            slot: 0,
            x,
            y: 12,
            phase,
            captured_at: Instant::now(),
            attributes: Default::default(),
        };
        let seen = std::cell::RefCell::new(Vec::new());
        let send = |p: NativePen, captured: bool| {
            if !captured && p.x < 20 {
                return false;
            }
            seen.borrow_mut()
                .push((p.phase, p.x, p.y, p.attributes, p.captured_at));
            true
        };
        assert!(route.sample(1, point(30, Hover), &send));
        assert!(!route.sample(2, point(10, Hover), &send));
        assert!(!route.sample(3, point(10, Down), &send));
        assert!(!route.sample(4, point(25, Update), &send));
        assert!(route.sample(5, point(30, Down), &send));
        assert!(route.sample(6, point(10, Update), &send));
        assert!(route.sample(6, point(10, Update), &send));
        route.cancel(&send);
        assert!(route.held() && route.owns(80));
        assert!(route.sample(7, point(15, UpInRange), &send));
        assert!(!route.held());
        assert!(route.sample(8, point(27, Hover), &send));
        assert!(route.leave(80, false, &send));
        assert_eq!(
            seen.borrow().iter().map(|p| p.0).collect::<Vec<_>>(),
            [Hover, Cancel, Down, Update, Cancel, Hover, Leave]
        );
    }
}
