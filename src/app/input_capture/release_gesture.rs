use gpui::Modifiers;

#[derive(Clone, Copy, Default)]
enum State {
    #[default]
    Idle,
    First,
    Armed,
    Releasing,
    Blocked,
}

/// Recognizes a standalone, sequential Ctrl+Alt chord when both keys are released.
#[derive(Default)]
pub(crate) struct ReleaseGesture {
    state: State,
}

impl ReleaseGesture {
    /// A simultaneous Ctrl+Alt press is ambiguous with AltGr and never arms the gesture.
    /// The caller must release any input already forwarded to the server on `true`.
    pub(crate) fn modifiers_changed(&mut self, previous: Modifiers, current: Modifiers) -> bool {
        if !current.modified() {
            let released = match self.state {
                State::Armed => previous.control && previous.alt,
                State::Releasing => previous.control ^ previous.alt,
                _ => false,
            } && !other_modifiers(previous);
            self.state = State::Idle;
            return released;
        }
        if other_modifiers(previous) || other_modifiers(current) {
            self.state = State::Blocked;
            return false;
        }
        if previous == current {
            return false;
        }
        self.state = match self.state {
            State::Idle if !previous.modified() && (current.control ^ current.alt) => State::First,
            State::First if (previous.control ^ previous.alt) && current.control && current.alt => {
                State::Armed
            }
            State::Armed if previous.control && previous.alt && (current.control ^ current.alt) => {
                State::Releasing
            }
            _ => State::Blocked,
        };
        false
    }

    /// Interrupt on other key presses or pointer activity, including while idle.
    /// Reapply this before modifier changes while any other key/button remains held.
    pub(crate) fn interrupt(&mut self) {
        self.state = State::Blocked;
    }

    /// Clear after capture ends, or after all physical keys/buttons have been released.
    /// Do not reset an interrupted gesture while Ctrl or Alt is still held.
    pub(crate) fn reset(&mut self) {
        self.state = State::Idle;
    }
}

fn other_modifiers(modifiers: Modifiers) -> bool {
    modifiers.shift || modifiers.platform || modifiers.function
}

#[cfg(test)]
mod tests {
    use super::*;

    fn modifiers(control: bool, alt: bool) -> Modifiers {
        Modifiers {
            control,
            alt,
            ..Default::default()
        }
    }

    fn step(gesture: &mut ReleaseGesture, previous: &mut Modifiers, current: Modifiers) -> bool {
        let release = gesture.modifiers_changed(*previous, current);
        *previous = current;
        release
    }

    #[test]
    fn bare_chord_releases_after_both_keys_in_either_order() {
        for first in [modifiers(true, false), modifiers(false, true)] {
            for remaining in [modifiers(true, false), modifiers(false, true)] {
                let mut gesture = ReleaseGesture::default();
                let mut previous = Modifiers::default();
                assert!(!step(&mut gesture, &mut previous, first));
                assert!(!step(&mut gesture, &mut previous, modifiers(true, true)));
                assert!(!step(&mut gesture, &mut previous, remaining));
                assert!(step(&mut gesture, &mut previous, Modifiers::default()));
                assert!(!step(&mut gesture, &mut previous, Modifiers::default()));
            }
        }
    }

    #[test]
    fn coalesced_release_is_allowed_but_coalesced_press_is_not() {
        let mut gesture = ReleaseGesture::default();
        let mut previous = Modifiers::default();
        assert!(!step(&mut gesture, &mut previous, modifiers(true, true)));
        assert!(!step(&mut gesture, &mut previous, modifiers(false, true)));
        assert!(!step(&mut gesture, &mut previous, Modifiers::default()));

        assert!(!step(&mut gesture, &mut previous, modifiers(true, false)));
        assert!(!step(&mut gesture, &mut previous, modifiers(true, true)));
        assert!(step(&mut gesture, &mut previous, Modifiers::default()));
    }

    #[test]
    fn other_input_cancels_every_phase_until_all_modifiers_are_released() {
        let sequence = [
            modifiers(true, false),
            modifiers(true, true),
            modifiers(false, true),
            Modifiers::default(),
        ];
        for interrupted_phase in 0..=3 {
            let mut gesture = ReleaseGesture::default();
            let mut previous = Modifiers::default();
            for (phase, current) in sequence.into_iter().enumerate() {
                if phase == interrupted_phase {
                    gesture.interrupt();
                }
                assert!(!step(&mut gesture, &mut previous, current));
            }
            assert!(!step(&mut gesture, &mut previous, modifiers(false, true)));
            assert!(!step(&mut gesture, &mut previous, modifiers(true, true)));
            assert!(step(&mut gesture, &mut previous, Modifiers::default()));
        }
    }

    #[test]
    fn shift_super_or_function_prevents_a_standalone_chord() {
        for extra in [
            Modifiers {
                shift: true,
                ..Default::default()
            },
            Modifiers {
                platform: true,
                ..Default::default()
            },
            Modifiers {
                function: true,
                ..Default::default()
            },
        ] {
            let mut gesture = ReleaseGesture::default();
            let mut previous = Modifiers::default();
            assert!(!step(&mut gesture, &mut previous, modifiers(true, false)));
            assert!(!step(&mut gesture, &mut previous, modifiers(true, true)));
            assert!(!step(
                &mut gesture,
                &mut previous,
                Modifiers {
                    control: true,
                    alt: true,
                    ..extra
                }
            ));
            assert!(!step(&mut gesture, &mut previous, modifiers(true, true)));
            assert!(!step(&mut gesture, &mut previous, Modifiers::default()));
        }
    }

    #[test]
    fn repressing_a_released_modifier_does_not_restart_the_gesture() {
        let mut gesture = ReleaseGesture::default();
        let mut previous = Modifiers::default();
        for current in [
            modifiers(true, false),
            modifiers(true, true),
            modifiers(false, true),
            modifiers(true, true),
            Modifiers::default(),
        ] {
            assert!(!step(&mut gesture, &mut previous, current));
        }
    }

    #[test]
    fn repeated_modifier_notifications_do_not_cancel_a_bare_chord() {
        let mut gesture = ReleaseGesture::default();
        let mut previous = Modifiers::default();
        for current in [
            modifiers(true, false),
            modifiers(true, false),
            modifiers(true, true),
            modifiers(true, true),
            modifiers(true, false),
            modifiers(true, false),
        ] {
            assert!(!step(&mut gesture, &mut previous, current));
        }
        assert!(step(&mut gesture, &mut previous, Modifiers::default()));
    }

    #[test]
    fn reset_does_not_turn_an_already_held_chord_into_a_gesture() {
        let mut gesture = ReleaseGesture::default();
        let mut previous = Modifiers::default();
        assert!(!step(&mut gesture, &mut previous, modifiers(true, false)));
        assert!(!step(&mut gesture, &mut previous, modifiers(true, true)));
        gesture.reset();
        assert!(!step(&mut gesture, &mut previous, modifiers(true, false)));
        assert!(!step(&mut gesture, &mut previous, Modifiers::default()));

        gesture.interrupt();
        // The caller has observed all non-modifier keys and pointer buttons released.
        gesture.reset();
        assert!(!step(&mut gesture, &mut previous, modifiers(false, true)));
        assert!(!step(&mut gesture, &mut previous, modifiers(true, true)));
        assert!(step(&mut gesture, &mut previous, Modifiers::default()));
    }
}
