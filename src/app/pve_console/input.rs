/// RFC 6143 uses X11 keysyms, including the Unicode keysym range.
pub(super) fn keysym(key: &str, text: Option<&str>, shortcut: bool) -> Option<u32> {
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
    let text = if shortcut { key } else { text.unwrap_or(key) };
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
    fn special_unicode_and_shortcut_keys_use_x11_keysyms() {
        assert_eq!(keysym("delete", None, false), Some(0xffff));
        assert_eq!(keysym("f12", None, false), Some(0xffc9));
        assert_eq!(keysym("a", Some("\u{1}"), true), Some(97));
        assert_eq!(keysym("1", Some("!"), false), Some(33));
        assert_eq!(keysym("a", Some("你"), false), Some(0x01004f60));
        assert_eq!(keysym("unidentified", None, false), None);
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
