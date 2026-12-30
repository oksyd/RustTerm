//! Layout stores identities, never transports. Reordering cannot reconnect a PTY.
pub struct WorkspaceLayout {
    pub sidebar_fits: bool,
    pub sidebar_visible: bool,
    pub sidebar_inline: bool,
    pub sidebar_width: f32,
    pub files_docked: bool,
    pub files_width: f32,
}
impl WorkspaceLayout {
    pub fn new(
        width: f32,
        settings: &rustterm::config::WindowPanels,
        sidebar_overlay: bool,
        content_minimum: f32,
        utility_open: bool,
    ) -> Self {
        let width = width.max(0.);
        let sidebar_width = settings
            .sidebar_width
            .max(DockPanel::Connections.width_limits().0)
            .min((width - 80.).max(0.));
        let sidebar_fits = Self::dock_space(width, content_minimum) >= sidebar_width;
        let sidebar_inline = sidebar_fits && settings.sidebar_visible && !utility_open;
        let sidebar_visible =
            !utility_open && (sidebar_inline || (!sidebar_fits && sidebar_overlay));
        let available = width
            - if sidebar_inline {
                sidebar_width + Self::DIVIDER_WIDTH
            } else {
                0.
            };
        let tools_space = Self::dock_space(available, content_minimum);
        let tools_min = DockPanel::Tools.width_limits().0;
        let files_docked = tools_space >= tools_min;
        Self {
            sidebar_fits,
            sidebar_visible,
            sidebar_inline,
            sidebar_width,
            files_docked,
            files_width: settings.files_width.min(tools_space.max(tools_min)),
        }
    }

    pub(super) const DIVIDER_WIDTH: f32 = 5.;

    pub(super) fn dock_space(width: f32, content_minimum: f32) -> f32 {
        width - content_minimum.max(360.) - Self::DIVIDER_WIDTH
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DockPanel {
    Connections,
    Tools,
}

impl DockPanel {
    fn width_limits(self) -> (f32, f32) {
        match self {
            Self::Connections => (240., 400.),
            Self::Tools => (360., 800.),
        }
    }

    pub(super) fn resized_width(self, start_width: f32, delta_x: f32, available: f32) -> f32 {
        let (min, max) = self.width_limits();
        (start_width - delta_x).clamp(min, available.clamp(min, max))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    Horizontal,
    Vertical,
}

#[derive(Clone, Debug)]
pub enum PaneNode {
    Leaf(usize),
    Split {
        id: usize,
        axis: Axis,
        ratio: f32,
        first: Box<PaneNode>,
        second: Box<PaneNode>,
    },
}
impl PaneNode {
    pub(super) const MAX_PANES: usize = 16;
    /// Adapt a render copy to the current extent. User-chosen ratios are kept in
    /// the original tree and restored as soon as enough space becomes available.
    pub fn fit(&mut self, size: (f32, f32), leaf: &impl Fn(usize) -> (f32, f32)) {
        if let Self::Split {
            axis,
            ratio,
            first,
            second,
            ..
        } = self
        {
            let a = first.minimum_size(leaf);
            let b = second.minimum_size(leaf);
            let (extent, minimum_a, minimum_b) = match axis {
                Axis::Horizontal => (size.0, a.0, b.0),
                Axis::Vertical => (size.1, a.1, b.1),
            };
            if extent >= minimum_a + minimum_b + WorkspaceLayout::DIVIDER_WIDTH {
                *ratio = (*ratio * extent).clamp(
                    minimum_a,
                    (extent - minimum_b - WorkspaceLayout::DIVIDER_WIDTH).max(minimum_a),
                ) / extent;
            }
            let first_extent = extent * *ratio;
            let second_extent = (extent - first_extent - WorkspaceLayout::DIVIDER_WIDTH).max(0.);
            let (first_size, second_size) = match axis {
                Axis::Horizontal => ((first_extent, size.1), (second_extent, size.1)),
                Axis::Vertical => ((size.0, first_extent), (size.0, second_extent)),
            };
            first.fit(first_size, leaf);
            second.fit(second_size, leaf);
        }
    }
    pub fn pane_size(&self, target: usize, size: (f32, f32)) -> Option<(f32, f32)> {
        match self {
            Self::Leaf(id) => (*id == target).then_some(size),
            Self::Split {
                axis,
                ratio,
                first,
                second,
                ..
            } => {
                let (a, b) = match axis {
                    Axis::Horizontal => (
                        (size.0 * ratio, size.1),
                        (
                            (size.0 * (1. - ratio) - WorkspaceLayout::DIVIDER_WIDTH).max(0.),
                            size.1,
                        ),
                    ),
                    Axis::Vertical => (
                        (size.0, size.1 * ratio),
                        (
                            size.0,
                            (size.1 * (1. - ratio) - WorkspaceLayout::DIVIDER_WIDTH).max(0.),
                        ),
                    ),
                };
                first
                    .pane_size(target, a)
                    .or_else(|| second.pane_size(target, b))
            }
        }
    }
    /// Visit panes in display order. A single-pane tab needs no heap allocation.
    pub fn pane_ids(&self) -> impl Iterator<Item = usize> + '_ {
        let mut next = Some(self);
        let mut pending = Vec::new();
        std::iter::from_fn(move || {
            loop {
                match next.take()? {
                    Self::Leaf(id) => {
                        next = pending.pop();
                        return Some(*id);
                    }
                    Self::Split { first, second, .. } => {
                        pending.push(second.as_ref());
                        next = Some(first.as_ref());
                    }
                }
            }
        })
    }

    pub fn leaves(&self) -> Vec<usize> {
        self.pane_ids().collect()
    }

    pub fn contains(&self, pane: usize) -> bool {
        self.pane_ids().any(|id| id == pane)
    }

    pub fn is_split(&self) -> bool {
        matches!(self, Self::Split { .. })
    }

    pub fn split(
        &mut self,
        target: usize,
        new_pane: usize,
        split_id: usize,
        axis: Axis,
        ratio: f32,
    ) -> bool {
        self.split_with(target, Self::Leaf(new_pane), split_id, axis, ratio, false)
    }

    pub(super) fn split_with(
        &mut self,
        target: usize,
        incoming: Self,
        split_id: usize,
        axis: Axis,
        ratio: f32,
        before: bool,
    ) -> bool {
        if !ratio.is_finite() || ratio <= 0. || ratio >= 1. {
            return false;
        }
        let Some(leaf) = self.leaf_mut(target) else {
            return false;
        };
        let original = Self::Leaf(target);
        let (first, second) = if before {
            (incoming, original)
        } else {
            (original, incoming)
        };
        *leaf = Self::Split {
            id: split_id,
            axis,
            ratio,
            first: Box::new(first),
            second: Box::new(second),
        };
        true
    }

    fn leaf_mut(&mut self, target: usize) -> Option<&mut Self> {
        match self {
            Self::Leaf(id) if *id == target => Some(self),
            Self::Split { first, second, .. } => {
                first.leaf_mut(target).or_else(|| second.leaf_mut(target))
            }
            _ => None,
        }
    }

    pub fn remove(self, target: usize, focused: &mut usize) -> Option<Self> {
        match self {
            Self::Leaf(id) => (id != target).then_some(Self::Leaf(id)),
            Self::Split {
                id,
                axis,
                ratio,
                first,
                second,
            } => match (
                first.remove(target, focused),
                second.remove(target, focused),
            ) {
                (Some(first), Some(second)) => Some(Self::Split {
                    id,
                    axis,
                    ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                // The sibling grows into the gap. Focus its leaf on the
                // adjoining edge, even when the sibling is itself a split.
                (Some(node), None) => {
                    if *focused == target {
                        *focused = node.pane_ids().last()?;
                    }
                    Some(node)
                }
                (None, Some(node)) => {
                    if *focused == target {
                        *focused = node.pane_ids().next()?;
                    }
                    Some(node)
                }
                (None, None) => None,
            },
        }
    }
    pub fn minimum_size(&self, leaf: &impl Fn(usize) -> (f32, f32)) -> (f32, f32) {
        match self {
            Self::Leaf(id) => leaf(*id),
            Self::Split {
                axis,
                first,
                second,
                ..
            } => {
                let a = first.minimum_size(leaf);
                let b = second.minimum_size(leaf);
                match axis {
                    Axis::Horizontal => (a.0 + b.0 + WorkspaceLayout::DIVIDER_WIDTH, a.1.max(b.1)),
                    Axis::Vertical => (a.0.max(b.0), a.1 + b.1 + WorkspaceLayout::DIVIDER_WIDTH),
                }
            }
        }
    }
    pub fn set_ratio(
        &mut self,
        target: usize,
        value: f32,
        extent: f32,
        leaf: &impl Fn(usize) -> (f32, f32),
    ) -> bool {
        let Self::Split {
            id,
            axis,
            ratio,
            first,
            second,
            ..
        } = self
        else {
            return false;
        };
        if *id != target {
            return first.set_ratio(target, value, extent, leaf)
                || second.set_ratio(target, value, extent, leaf);
        }
        let a = first.minimum_size(leaf);
        let b = second.minimum_size(leaf);
        let (a, b) = match axis {
            Axis::Horizontal => (a.0, b.0),
            Axis::Vertical => (a.1, b.1),
        };
        if !extent.is_finite()
            || extent < a + b + WorkspaceLayout::DIVIDER_WIDTH
            || !value.is_finite()
        {
            return false;
        }
        let next = (value * extent).clamp(a, (extent - b - WorkspaceLayout::DIVIDER_WIDTH).max(a))
            / extent;
        std::mem::replace(ratio, next) != next
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dragging_the_right_panel_divider_keeps_the_grab_point_and_room_for_the_session() {
        for (panel, width, min, max) in [
            (DockPanel::Connections, 300., 240., 400.),
            (DockPanel::Tools, 480., 360., 800.),
        ] {
            assert_eq!(panel.resized_width(width, 0., max), width);
            assert_eq!(panel.resized_width(width, -25., max), width + 25.);
            assert_eq!(panel.resized_width(width, 25., max), width - 25.);
            assert_eq!(panel.resized_width(width, -500., width + 8.), width + 8.);
            assert_eq!(panel.resized_width(width, -500., 1600.), max);
            assert_eq!(panel.resized_width(width, 500., max), min);
        }
    }
    #[test]
    fn library_and_tools_share_one_right_panel() {
        let panels = rustterm::config::Settings::default().panel_defaults();
        let terminal_only = WorkspaceLayout::new(900., &panels, false, 460., false);
        assert!(terminal_only.sidebar_inline);
        let with_tools = WorkspaceLayout::new(900., &panels, false, 460., true);
        assert!(!with_tools.sidebar_inline);
        assert!(with_tools.files_docked);
        let narrow = WorkspaceLayout::new(800., &panels, false, 460., true);
        assert!(!narrow.sidebar_inline && !narrow.files_docked);
        let wide = WorkspaceLayout::new(1200., &panels, false, 460., true);
        assert!(!wide.sidebar_inline && wide.files_docked);
    }
    #[test]
    fn narrow_windows_use_overlays_without_changing_panel_preferences() {
        let panels = rustterm::config::Settings::default().panel_defaults();
        let narrow = WorkspaceLayout::new(480., &panels, false, 360., true);
        assert!(!narrow.sidebar_visible);
        assert!(!narrow.files_docked);
        let expanded = WorkspaceLayout::new(480., &panels, true, 360., false);
        assert!(expanded.sidebar_visible);
        assert!(!expanded.sidebar_inline);
        let wide = WorkspaceLayout::new(1100., &panels, false, 360., true);
        assert!(!wide.sidebar_inline && wide.files_docked);
        assert_eq!(wide.sidebar_width, panels.sidebar_width);
        assert!(1100. - wide.files_width - 5. >= 360.);
    }
    #[test]
    fn dock_clamps_to_available_space_and_restores_saved_width() {
        let panels = rustterm::config::Settings {
            files_width: 800.,
            sidebar_visible: false,
            ..Default::default()
        }
        .panel_defaults();
        assert!(!WorkspaceLayout::new(724., &panels, false, 360., true).files_docked);
        assert_eq!(
            WorkspaceLayout::new(725., &panels, false, 360., true).files_width,
            360.
        );
        assert_eq!(
            WorkspaceLayout::new(1600., &panels, false, 360., true).files_width,
            800.
        );
    }
    #[test]
    fn sidebar_yields_to_the_actual_workspace_minimum() {
        let panels = rustterm::config::Settings {
            sidebar_width: 400.,
            ..Default::default()
        }
        .panel_defaults();
        let layout = WorkspaceLayout::new(760., &panels, false, 460., true);
        assert!(!layout.sidebar_inline);
        let mixed = WorkspaceLayout::new(1100., &panels, false, 805., true);
        assert!(!mixed.sidebar_inline);
        assert!(!mixed.files_docked);
        let wide = WorkspaceLayout::new(1600., &panels, false, 805., true);
        assert!(!wide.sidebar_inline && wide.files_docked);
    }
    #[test]
    fn render_fit_preserves_mixed_minimums_and_saved_ratios() {
        let minimum = |id| if id == 1 { (240., 160.) } else { (460., 260.) };
        let mut saved = PaneNode::Leaf(1);
        saved.split(1, 2, 3, Axis::Horizontal, 0.7);
        let mut rendered = saved.clone();
        rendered.fit((800., 500.), &minimum);
        assert!((rendered.pane_size(2, (800., 500.)).unwrap().0 - 460.).abs() < 0.01);
        assert_eq!(saved.pane_size(1, (800., 500.)).unwrap().0, 560.);
    }
    #[test]
    fn removing_nested_pane_collapses_only_its_parent() {
        let mut n = PaneNode::Leaf(1);
        assert!(n.split(1, 2, 10, Axis::Horizontal, 0.5));
        assert!(n.split(2, 3, 11, Axis::Vertical, 0.5));
        let mut focused = 2;
        let n = n.remove(2, &mut focused).unwrap();
        assert_eq!(n.leaves(), vec![1, 3]);
        assert_eq!(focused, 3);
        assert_eq!(n.remove(1, &mut focused).unwrap().leaves(), vec![3]);
        assert_eq!(focused, 3);
    }
    #[test]
    fn split_focus_moves_to_the_touching_edge_of_a_nested_sibling() {
        let mut tree = PaneNode::Leaf(1);
        assert!(tree.split(1, 3, 10, Axis::Horizontal, 0.5));
        assert!(tree.split(1, 2, 11, Axis::Horizontal, 0.5));
        for (initial, expected) in [(3, 2), (1, 1)] {
            let mut focused = initial;
            let remaining = tree.clone().remove(3, &mut focused).unwrap();
            assert_eq!(remaining.leaves(), [1, 2]);
            assert_eq!(focused, expected);
        }
    }
    #[test]
    fn split_missing_pane_does_not_orphan_a_leaf() {
        let mut n = PaneNode::Leaf(1);
        assert!(!n.split(9, 2, 10, Axis::Horizontal, 0.5));
        assert_eq!(n.leaves(), vec![1]);
    }
    #[test]
    fn zoom_split_validation_uses_the_original_nested_pane_dimensions() {
        let mut layout = PaneNode::Leaf(1);
        layout.split(1, 2, 10, Axis::Horizontal, 0.5);
        layout.split(2, 3, 11, Axis::Vertical, 0.5);
        assert_eq!(layout.pane_size(1, (1000., 600.)), Some((500., 600.)));
        assert_eq!(layout.pane_size(3, (1000., 600.)), Some((495., 295.)));
        assert_eq!(layout.pane_size(9, (1000., 600.)), None);
    }
    #[test]
    fn resize_preserves_nested_minimum_sizes() {
        let mut n = PaneNode::Leaf(1);
        n.split(1, 2, 10, Axis::Horizontal, 0.5);
        n.split(2, 3, 11, Axis::Horizontal, 0.5);
        assert_eq!(n.minimum_size(&|_| (200., 100.)), (610., 100.));
        assert!(n.set_ratio(10, 0.99, 1000., &|_| (200., 100.)));
        assert!(!n.set_ratio(10, 1., 1000., &|_| (200., 100.)));
        let PaneNode::Split { ratio, .. } = n else {
            unreachable!()
        };
        assert!((ratio - 0.59).abs() < 0.0001);
    }
    #[test]
    fn mixed_pane_sizes_clamp_each_side_independently() {
        let minimum = |id| if id == 1 { (200., 100.) } else { (460., 300.) };
        let mut layout = PaneNode::Leaf(1);
        assert!(layout.split(1, 2, 10, Axis::Horizontal, 0.3));
        assert_eq!(layout.minimum_size(&minimum), (665., 300.));
        assert_eq!(layout.pane_size(1, (1000., 600.)), Some((300., 600.)));
        layout.set_ratio(10, 0.99, 1000., &minimum);
        let redis = layout.pane_size(2, (1000., 600.)).unwrap();
        assert!((redis.0 - 460.).abs() < 0.001);
        layout.set_ratio(10, 0.01, 1000., &minimum);
        assert_eq!(layout.pane_size(1, (1000., 600.)), Some((200., 600.)));
        let unchanged = layout.pane_size(1, (1000., 600.));
        layout.set_ratio(10, 0.8, 664., &minimum);
        assert_eq!(layout.pane_size(1, (1000., 600.)), unchanged);
        assert!(!layout.split(2, 3, 11, Axis::Vertical, f32::NAN));
        assert_eq!(layout.leaves(), vec![1, 2]);
    }
}
