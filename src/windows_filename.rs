/// Rules for a single Windows filename, independent of the host running RustTerm.
pub(crate) fn valid_component(name: &str) -> bool {
    if name.is_empty()
        || name.ends_with([' ', '.'])
        || name
            .chars()
            .any(|ch| ch < ' ' || r#"<>:"/\|?*"#.contains(ch))
    {
        return false;
    }
    // Check the device stem before the first extension, including in names like NUL.tar.gz.
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ');
    !is_device_name(stem)
}

pub(crate) fn is_device_name(name: &str) -> bool {
    let stem = name.to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let port = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    matches!(
        port,
        Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_filenames_reject_devices_even_with_extensions() {
        for name in [
            "NUL.txt",
            "nUl.tar.gz",
            "NUL .txt",
            "con",
            "PrN.csv",
            "AUX",
            "CONIN$",
            "conout$.bin",
            "com1",
            "LPT9.log",
            "COM¹.log",
            "lpt²",
            "COM³.tar.gz",
            "file:stream",
            "name.",
            "file ",
            "a*b",
            "a\tb",
            r"dir\file",
            "dir/file",
        ] {
            assert!(!valid_component(name), "{name:?}");
        }
        for name in [
            ".profile",
            ".NUL",
            "NULx.txt",
            "readme.NUL",
            "COM10.txt",
            "报告 1.txt",
        ] {
            assert!(valid_component(name), "{name:?}");
        }
    }
}
