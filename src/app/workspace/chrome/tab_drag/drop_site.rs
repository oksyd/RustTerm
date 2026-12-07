/// A visible tab or folded group in window-local logical pixels.
pub(super) struct Slot {
    pub first: usize,
    pub left: f32,
    pub right: f32,
}

pub(super) fn insertion(slots: &[Slot], x: f32) -> (Option<usize>, f32) {
    if let Some(slot) = slots.iter().find(|s| x < s.left.midpoint(s.right)) {
        (Some(slot.first), slot.left)
    } else {
        (None, slots.last().map_or(0., |s| s.right))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        assert_eq!(insertion(&tabs, 110.), (Some(5), 100.));
        assert_eq!(insertion(&tabs, 250.), (Some(9), 280.));
        assert_eq!(insertion(&tabs, 370.), (Some(15), 380.));
        assert_eq!(insertion(&tabs, 750.), (None, 560.));
    }
}
