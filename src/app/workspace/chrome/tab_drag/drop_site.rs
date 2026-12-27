/// A visible tab or folded group in window-local logical pixels.
pub(super) struct Slot {
    pub first: usize,
    pub left: f32,
    pub right: f32,
}

pub(super) fn insertion(
    slots: &[Slot],
    x: f32,
    pin_count: usize,
    pinned: bool,
) -> (Option<usize>, f32) {
    let hovered = slots.partition_point(|s| x >= s.left.midpoint(s.right));
    let index = crate::app::workspace::tab_windows::tab_insertion_index(hovered, pin_count, pinned);
    if let Some(slot) = slots.get(index) {
        (Some(slot.first), slot.left)
    } else {
        (None, slots.last().map_or(0., |s| s.right))
    }
}

use super::{Bounds, Edge, Pixels, Point, px};

/// Use the nearest edge, leaving the middle neutral even in a small pane.
pub(super) fn edge(area: Bounds<Pixels>, position: Point<Pixels>) -> Option<Edge> {
    if !area.contains(&position) {
        return None;
    }
    let horizontal = (area.size.width * 0.24).min(px(88.));
    let vertical = (area.size.height * 0.24).min(px(88.));
    [
        (position.x - area.left(), horizontal, Edge::Left),
        (area.right() - position.x, horizontal, Edge::Right),
        (position.y - area.top(), vertical, Edge::Top),
        (area.bottom() - position.y, vertical, Edge::Bottom),
    ]
    .into_iter()
    .filter(|(distance, limit, _)| distance <= limit)
    .min_by(|a, b| f32::from(a.0).total_cmp(&b.0.into()))
    .map(|(_, _, edge)| edge)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn split_targets_choose_the_nearest_edge_and_leave_the_center_and_outside_alone() {
        use gpui::{point, size};
        let area = Bounds::new(point(px(20.), px(30.)), size(px(900.), px(200.)));
        for (x, y, expected) in [
            (26., 56., Some(Edge::Left)),
            (905., 34., Some(Edge::Top)),
            (910., 120., Some(Edge::Right)),
            (465., 228., Some(Edge::Bottom)),
            (465., 130., None),
            (109., 120., None),
            (465., 80., None),
            (19., 30., None),
        ] {
            assert_eq!(edge(area, point(px(x), px(y))), expected);
        }
    }

    #[test]
    fn insertion_uses_each_visible_tabs_midpoint_and_shows_the_matching_edge() {
        let tabs = [
            Slot {
                first: 5,
                left: 100.,
                right: 280.,
            },
            Slot {
                first: 9,
                left: 280.,
                right: 380.,
            },
            Slot {
                first: 15,
                left: 380.,
                right: 560.,
            },
        ];
        assert_eq!(insertion(&tabs, 110., 0, false), (Some(5), 100.));
        assert_eq!(insertion(&tabs, 250., 0, false), (Some(9), 280.));
        assert_eq!(insertion(&tabs, 370., 0, false), (Some(15), 380.));
        assert_eq!(insertion(&tabs, 750., 0, false), (None, 560.));
    }
}
