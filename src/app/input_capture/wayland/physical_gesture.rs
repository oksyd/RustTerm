use super::super::release_gesture::ReleaseGesture;
use gpui::Modifiers;
use std::collections::BTreeSet;

/// Tracks evdev keys independently of layout changes, text composition and repeats.
#[derive(Default)]
pub(super) struct PhysicalReleaseGesture {
    keys: BTreeSet<u32>,
    gesture: ReleaseGesture,
}

impl PhysicalReleaseGesture {
    pub(super) fn has_held_keys(&self) -> bool {
        !self.keys.is_empty()
    }

    /// Recognize either Control key with left Alt. Right Alt is always excluded.
    pub(super) fn key_changed(&mut self, code: u32, pressed: bool) -> bool {
        let previous = self.modifiers();
        let changed = if pressed {
            self.keys.insert(code)
        } else {
            self.keys.remove(&code)
        };
        if !changed {
            return false;
        }

        if !chord_key(code) {
            self.gesture.interrupt();
            if self.keys.is_empty() {
                self.gesture.reset();
                return false;
            }
        }
        if self.keys.iter().any(|code| !chord_key(*code)) {
            self.gesture.interrupt();
            return false;
        }
        let current = self.modifiers();
        self.gesture.modifiers_changed(previous, current)
    }

    /// Cancel a chord without making an idle pointer event block the next chord.
    pub(super) fn interrupt(&mut self) {
        if self.keys.is_empty() {
            self.gesture.reset();
        } else {
            self.gesture.interrupt();
        }
    }

    /// Forget all input when its native keyboard loses focus or is released.
    pub(super) fn reset(&mut self) {
        self.keys.clear();
        self.gesture.reset();
    }

    /// Adopt the keys held on keyboard enter without recognizing their release.
    pub(super) fn prime(&mut self, keys: &[u32]) {
        self.reset();
        self.keys.extend(keys);
        self.interrupt();
    }

    fn modifiers(&self) -> Modifiers {
        Modifiers {
            control: self.keys.contains(&29) || self.keys.contains(&97),
            alt: self.keys.contains(&56),
            ..Default::default()
        }
    }
}

fn chord_key(code: u32) -> bool {
    matches!(code, 29 | 97 | 56)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn physical_chord(gesture: &mut PhysicalReleaseGesture) {
        assert!(!gesture.key_changed(29, true));
        assert!(!gesture.key_changed(56, true));
        assert!(!gesture.key_changed(29, false));
        assert!(gesture.key_changed(56, false));
    }

    #[test]
    fn physical_chord_accepts_either_control_and_both_orders() {
        for control in [29, 97] {
            for press in [[control, 56], [56, control]] {
                for release in [[control, 56], [56, control]] {
                    let mut gesture = PhysicalReleaseGesture::default();
                    for code in press {
                        assert!(!gesture.key_changed(code, true));
                    }
                    assert!(!gesture.key_changed(release[0], false));
                    assert!(gesture.key_changed(release[1], false));
                }
            }
        }
    }

    #[test]
    fn physical_other_keys_block_until_released_without_poisoning_next_chord() {
        // A normal key, Shift, Super and AltGr all exclude a standalone chord.
        for other in [30, 42, 125, 100] {
            let mut gesture = PhysicalReleaseGesture::default();
            assert!(!gesture.key_changed(other, true));
            for (code, pressed) in [(29, true), (56, true), (29, false), (56, false)] {
                assert!(!gesture.key_changed(code, pressed));
            }
            // Releasing Ctrl+Alt while another key is held must not rearm it.
            for (code, pressed) in [(56, true), (29, true), (56, false), (29, false)] {
                assert!(!gesture.key_changed(code, pressed));
            }
            assert!(!gesture.key_changed(other, false));
            physical_chord(&mut gesture);

            assert!(!gesture.key_changed(29, true));
            assert!(!gesture.key_changed(56, true));
            assert!(!gesture.key_changed(other, true));
            assert!(!gesture.key_changed(other, false));
            assert!(!gesture.key_changed(29, false));
            assert!(!gesture.key_changed(56, false));
            physical_chord(&mut gesture);
        }
    }

    #[test]
    fn physical_symbol_identity_does_not_depend_on_shift_state() {
        let mut gesture = PhysicalReleaseGesture::default();
        // Shift+1 becomes plain 1 before release; both events still use code 2.
        for (code, pressed) in [(42, true), (2, true), (42, false), (2, false)] {
            assert!(!gesture.key_changed(code, pressed));
        }
        physical_chord(&mut gesture);
    }

    #[test]
    fn physical_repeats_and_unmatched_releases_are_ignored() {
        let mut gesture = PhysicalReleaseGesture::default();
        assert!(!gesture.key_changed(29, true));
        assert!(!gesture.key_changed(29, true));
        assert!(!gesture.key_changed(56, true));
        assert!(!gesture.key_changed(56, true));
        assert!(!gesture.key_changed(30, false));
        assert!(!gesture.key_changed(29, false));
        assert!(!gesture.key_changed(29, false));
        assert!(gesture.key_changed(56, false));
        assert!(!gesture.key_changed(56, false));
    }

    #[test]
    fn physical_enter_keys_cannot_complete_a_release_gesture() {
        for keys in [&[29, 56][..], &[29][..], &[100, 30][..], &[42, 2][..]] {
            let mut gesture = PhysicalReleaseGesture::default();
            gesture.prime(keys);
            for &code in keys {
                assert!(!gesture.key_changed(code, false));
            }
            physical_chord(&mut gesture);
        }

        let mut gesture = PhysicalReleaseGesture::default();
        gesture.prime(&[29]);
        assert!(!gesture.key_changed(56, true));
        assert!(!gesture.key_changed(29, false));
        assert!(!gesture.key_changed(56, false));
        physical_chord(&mut gesture);
    }

    #[test]
    fn physical_pointer_activity_cancels_only_the_current_chord() {
        let mut gesture = PhysicalReleaseGesture::default();
        gesture.interrupt();
        physical_chord(&mut gesture);

        assert!(!gesture.key_changed(29, true));
        assert!(!gesture.key_changed(56, true));
        gesture.interrupt();
        assert!(!gesture.key_changed(29, false));
        assert!(!gesture.key_changed(56, false));
        physical_chord(&mut gesture);
    }

    #[test]
    fn physical_reset_discards_previous_keyboard_state() {
        let mut gesture = PhysicalReleaseGesture::default();
        gesture.prime(&[29, 56, 30]);
        gesture.reset();
        assert!(!gesture.key_changed(30, false));
        physical_chord(&mut gesture);
    }
}
