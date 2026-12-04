use super::storage;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Normal outer window rectangle relative to the monitor work area, in pixels
/// at the saved DPI. Maximized windows retain this rectangle for Restore Down.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowPlacement {
    pub display: String,
    pub dpi: u32,
    pub offset: [i32; 2],
    pub size: [i32; 2],
    pub maximized: bool,
}

impl WindowPlacement {
    pub fn load(state: &Path) -> Option<Self> {
        let source = storage::read_optional(&state.join("window.toml")).ok()??;
        let placement: Self = toml::from_str(&source).ok()?;
        (placement.dpi > 0
            && !placement.display.is_empty()
            && placement.size.iter().all(|n| *n > 0))
        .then_some(placement)
    }

    pub fn save(&self, state: &Path) -> super::Result<()> {
        storage::write_atomic(
            &state.join("window.toml"),
            toml::to_string(self)?.as_bytes(),
        )
    }

    pub fn fit(&self, same_display: bool, dpi: u32, work_size: [i32; 2]) -> Option<[i32; 4]> {
        if self.dpi == 0 || dpi == 0 || work_size.into_iter().any(|n| n <= 0) {
            return None;
        }
        let scale =
            |value: i32| (f64::from(value) * f64::from(dpi) / f64::from(self.dpi)).round() as i32;
        let fit_axis = |axis: usize| {
            let size = scale(self.size[axis]).clamp(1, work_size[axis]);
            let room = work_size[axis] - size;
            let offset = if same_display {
                scale(self.offset[axis]).clamp(0, room)
            } else {
                room / 2
            };
            (offset, size)
        };
        let (x, width) = fit_axis(0);
        let (y, height) = fit_axis(1);
        Some([x, y, width, height])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_on_the_same_display_restores_position_size_and_maximized_state_at_its_dpi() {
        let state = tempfile::tempdir().unwrap();
        let saved = WindowPlacement {
            display: "external".into(),
            dpi: 144,
            offset: [90, 45],
            size: [1500, 900],
            maximized: true,
        };
        let directory = state.path().join("state");
        saved.save(&directory).unwrap();
        let saved = WindowPlacement::load(&directory).unwrap();
        assert!(saved.maximized);
        assert_eq!(saved.fit(true, 96, [1920, 1040]), Some([60, 30, 1000, 600]));
        assert_eq!(saved.fit(true, 144, [1200, 970]), Some([0, 45, 1200, 900]));
        assert_eq!(
            saved.fit(false, 96, [1280, 720]),
            Some([140, 60, 1000, 600])
        );
    }

    #[test]
    fn absent_or_damaged_placement_leaves_standard_window_startup_available() {
        let state = tempfile::tempdir().unwrap();
        let directory = state.path().join("state");
        assert!(WindowPlacement::load(&directory).is_none());
        storage::write_atomic(&directory.join("window.toml"), b"dpi = 0").unwrap();
        assert!(WindowPlacement::load(&directory).is_none());
    }
}
