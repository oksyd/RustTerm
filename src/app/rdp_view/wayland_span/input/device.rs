// Wayland keyboard key events carry Linux evdev values. RDP takes an AT
// Set 1 scan code and an E0/E1 prefix for extended keys.
pub(super) fn scancode(code: u32) -> Option<u16> {
    Some(match code {
        1..=83 | 86..=88 => code as u16,
        85 => 0x29,
        89 => 0x73,
        92 => 0x79,
        93 => 0x70,
        94 => 0x7b,
        96 => 0xe01c,
        97 => 0xe01d,
        98 => 0xe035,
        99 => 0xe037,
        100 => 0xe038,
        102 => 0xe047,
        103 => 0xe048,
        104 => 0xe049,
        105 => 0xe04b,
        106 => 0xe04d,
        107 => 0xe04f,
        108 => 0xe050,
        109 => 0xe051,
        110 => 0xe052,
        111 => 0xe053,
        113 => 0xe020,
        114 => 0xe02e,
        115 => 0xe030,
        117 => 0x59,
        121 => 0x7e,
        124 => 0x7d,
        125 => 0xe05b,
        126 => 0xe05c,
        127 | 139 => 0xe05d,
        158 => 0xe06a,
        159 => 0xe069,
        163 => 0xe019,
        164 => 0xe022,
        165 => 0xe010,
        166 => 0xe024,
        183..=193 => (code - 183 + 0x64) as u16,
        194 => 0x76,
        _ => return None,
    })
}

#[derive(Default)]
pub(super) struct Axis {
    pub(super) distance: f64,
    pub(super) units: Option<i32>,
    remainder: f64,
}

impl Axis {
    pub(super) fn take(&mut self, sign: f64) -> i16 {
        let distance = std::mem::take(&mut self.distance);
        let raw = self.units.take().map_or(distance * 3., f64::from);
        let delta = (raw * sign + self.remainder).clamp(f64::from(i16::MIN), f64::from(i16::MAX));
        self.remainder = delta.fract();
        delta as i16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_extended_keys_keep_their_own_make_and_break_codes() {
        for (code, expected) in [
            (29, 0x1d),
            (97, 0xe01d),
            (100, 0xe038),
            (96, 0xe01c),
            (103, 0xe048),
            (125, 0xe05b),
        ] {
            assert_eq!(scancode(code), Some(expected));
        }
        assert_eq!(scancode(0xffff), None);
    }

    #[test]
    fn a_wheel_frame_prefers_hardware_units_and_preserves_touchpad_fractions() {
        let mut axis = Axis::default();
        axis.distance += 10.;
        axis.units = Some(30);
        assert_eq!(axis.take(-1.), -30);
        axis.distance += 0.25;
        assert_eq!(axis.take(1.), 0);
        axis.distance += 0.25;
        assert_eq!(axis.take(1.), 1);
        assert_eq!(axis.take(1.), 0);
    }
}
