use rustterm::config::Uuid;

/// A visible tab or group header in window-local logical pixels.
pub(super) struct Slot {
    pub first: usize,
    pub group: Option<Uuid>,
    pub left: f32,
    pub right: f32,
}

pub(super) fn insertion(
    slots: &[Slot],
    x: f32,
    pin_count: usize,
    pinned: bool,
    profile: Option<Uuid>,
) -> (Option<usize>, f32) {
    // The header moves the group. A member can only change its own position,
    // including when joining the same connection in another window.
    let hovered = if !pinned
        && profile.is_some()
        && let Some(header) = slots.iter().position(|slot| slot.group == profile)
    {
        let members = &slots[header + 1..];
        let count = members.iter().take_while(|s| s.group == profile).count();
        // A folded group only exposes its two outer edges.
        let start = header + usize::from(count > 0);
        start + slots[start..=header + count].partition_point(|s| x > s.left.midpoint(s.right))
    } else {
        slots
            .chunk_by(|a, b| a.group.is_some() && a.group == b.group)
            .take_while(|unit| x > unit[0].left.midpoint(unit[unit.len() - 1].right))
            .map(<[_]>::len)
            .sum()
    };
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
                group: None,
                left: 100.,
                right: 280.,
            },
            Slot {
                first: 9,
                group: None,
                left: 280.,
                right: 380.,
            },
            Slot {
                first: 15,
                group: None,
                left: 380.,
                right: 560.,
            },
        ];
        assert_eq!(insertion(&tabs, 110., 0, false, None), (Some(5), 100.));
        assert_eq!(insertion(&tabs, 250., 0, false, None), (Some(9), 280.));
        assert_eq!(insertion(&tabs, 370., 0, false, None), (Some(15), 380.));
        assert_eq!(insertion(&tabs, 750., 0, false, None), (None, 560.));
    }
}
