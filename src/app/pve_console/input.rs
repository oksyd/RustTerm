use gpui::{Keystroke, Modifiers};

/// Ignore modifiers released for a character until the user presses them again.
pub(super) fn changed_modifiers(
    previous: Modifiers,
    current: Modifiers,
    forwarded: Modifiers,
) -> Modifiers {
    let changed = previous ^ current;
    current & (forwarded | changed)
}

pub(super) fn press(key: &Keystroke) -> (Modifiers, Option<u32>) {
    if let Some(text) = crate::app::text_input::alt_gr_text(key) {
        // RFB carries the resolved character as a keysym. Sending the host's
        // Ctrl+Alt alongside it would invoke a shortcut in the guest.
        return (Modifiers::none(), character(text));
    }
    let mods = key.modifiers;
    let text = if mods.control || mods.platform {
        None
    } else {
        key.key_char.as_deref()
    };
    (mods, keysym(&key.key, text))
}

/// RFC 6143 uses X11 keysyms, including the Unicode keysym range.
fn keysym(key: &str, text: Option<&str>) -> Option<u32> {
    let special = match key {
        "backspace" => 0xff08,
        "tab" => 0xff09,
        "enter" | "return" => 0xff0d,
        "escape" => 0xff1b,
        "insert" => 0xff63,
        "delete" => 0xffff,
        "home" => 0xff50,
        "left" => 0xff51,
        "up" => 0xff52,
        "right" => 0xff53,
        "down" => 0xff54,
        "pageup" | "page-up" => 0xff55,
        "pagedown" | "page-down" => 0xff56,
        "end" => 0xff57,
        "space" => 0x20,
        "capslock" | "caps-lock" => 0xffe5,
        "numlock" | "num-lock" => 0xff7f,
        "scrolllock" | "scroll-lock" => 0xff14,
        "pause" => 0xff13,
        "printscreen" => 0xff61,
        _ => 0,
    };
    if special != 0 {
        return Some(special);
    }
    if let Some(n) = key
        .strip_prefix('f')
        .and_then(|rest| rest.parse::<u8>().ok())
        && (1..=35).contains(&n)
    {
        return Some(0xffbd + u32::from(n));
    }
    character(text.unwrap_or(key))
}

fn character(text: &str) -> Option<u32> {
    let mut chars = text.chars();
    let ch = chars.next()?;
    if chars.next().is_some() || ch.is_control() {
        return None;
    }
    let value = u32::from(ch);
    Some(if value <= 0xff {
        value
    } else {
        0x0100_0000 | value
    })
}

pub(super) fn fit((width, height): (f32, f32), desktop: (u16, u16)) -> (f32, f32, f32, f32) {
    let scale = (width / f32::from(desktop.0)).min(height / f32::from(desktop.1));
    let size = (scale * f32::from(desktop.0), scale * f32::from(desktop.1));
    (
        (width - size.0) * 0.5,
        (height - size.1) * 0.5,
        size.0,
        size.1,
    )
}

pub(super) fn position(
    area: (f32, f32, f32, f32),
    desktop: (u16, u16),
    point: (f32, f32),
    clamp: bool,
) -> Option<(u16, u16)> {
    let (left, top, width, height) = area;
    if width <= 0. || height <= 0. {
        return None;
    }
    let (x, y) = ((point.0 - left) / width, (point.1 - top) / height);
    if !clamp && (!(0. ..1.).contains(&x) || !(0. ..1.).contains(&y)) {
        return None;
    }
    Some((
        ((x * f32::from(desktop.0)) as u16).min(desktop.0.saturating_sub(1)),
        ((y * f32::from(desktop.1)) as u16).min(desktop.1.saturating_sub(1)),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn altgr_uses_the_layout_character_instead_of_the_ctrl_alt_shortcut() {
        let mut key = Keystroke::parse("ctrl-alt-q").unwrap();
        key.key_char = Some("@".into());
        assert_eq!(press(&key), (Modifiers::none(), Some(u32::from('@'))));
        key.key_char = Some("€".into());
        assert_eq!(press(&key), (Modifiers::none(), Some(0x0100_20ac)));
        key.key_char = None;
        assert_eq!(press(&key), (key.modifiers, Some(u32::from('q'))));
        key.key = "left".into();
        assert_eq!(press(&key), (key.modifiers, Some(0xff51)));
    }

    #[test]
    fn releasing_altgr_in_two_steps_keeps_ctrl_released() {
        let ctrl = Modifiers::control();
        let altgr = ctrl | Modifiers::alt();
        let none = Modifiers::none();
        assert_eq!(changed_modifiers(altgr, ctrl, none), none);
        assert_eq!(changed_modifiers(altgr, ctrl, altgr), ctrl);
        assert_eq!(changed_modifiers(none, ctrl, none), ctrl);
    }

    #[test]
    fn special_unicode_and_shortcut_keys_use_x11_keysyms() {
        let mut key = Keystroke::parse("ctrl-a").unwrap();
        key.key_char = Some("\u{1}".into());
        assert_eq!(press(&key), (Modifiers::control(), Some(97)));
        assert_eq!(keysym("delete", None), Some(0xffff));
        assert_eq!(keysym("f12", None), Some(0xffc9));
        assert_eq!(keysym("1", Some("!")), Some(33));
        assert_eq!(keysym("a", Some("你")), Some(0x01004f60));
        assert_eq!(keysym("unidentified", None), None);
    }

    #[test]
    fn pointer_maps_the_letterboxed_display_including_its_last_pixel() {
        let area = fit((800., 600.), (1920, 1080));
        assert_eq!(area, (0., 75., 800., 450.));
        assert_eq!(position(area, (1920, 1080), (1., 70.), false), None);
        assert_eq!(
            position(area, (1920, 1080), (400., 300.), false),
            Some((960, 540))
        );
        assert_eq!(
            position(area, (1920, 1080), (900., 599.), true),
            Some((1919, 1079))
        );
    }
}
