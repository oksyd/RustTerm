use super::*;
use std::{io, os::windows::fs::FileExt};

pub(super) use crate::windows_directory::Directory;

pub(super) fn name_bytes(name: &OsStr) -> Result<Vec<u8>> {
    let name = name
        .to_str()
        .context(tr(key::CONNECTIONS_UNSAFE_OR_UNSUPPORTED_ZMODEM_FILENAME))?;
    local_name(name.as_bytes())?;
    Ok(name.as_bytes().to_vec())
}
pub(super) fn local_name(bytes: &[u8]) -> Result<OsString> {
    let valid_error = tr(key::CONNECTIONS_UNSAFE_OR_UNSUPPORTED_ZMODEM_FILENAME);
    let name = std::str::from_utf8(bytes).context(valid_error)?;
    ensure!(
        !name.ends_with([' ', '.']) && !name.contains(['<', '>', ':', '"', '|', '?', '*']),
        "{valid_error}"
    );
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let port = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    ensure!(
        !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
        ) && !port
            .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit()
                || matches!(n, "¹" | "²" | "³")),
        "{valid_error}"
    );
    Ok(name.into())
}
pub(super) fn same_name(a: &[u8], b: &[u8]) -> bool {
    String::from_utf8_lossy(a).to_lowercase() == String::from_utf8_lossy(b).to_lowercase()
}
pub(super) fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    file.seek_read(buf, offset)
}
