use super::{ReadError, check_cancel};
use std::{
    ffi::OsString,
    mem::offset_of,
    os::windows::ffi::OsStringExt,
    path::{Component, PathBuf, Prefix},
    sync::atomic::AtomicBool,
};
use windows_sys::Win32::{
    Globalization::{CP_ACP, MB_ERR_INVALID_CHARS, MultiByteToWideChar},
    System::Ole::{DROPEFFECT_COPY, DROPEFFECT_MOVE},
    UI::Shell::DROPFILES,
};

pub(super) fn check_copy_effect(bytes: &[u8]) -> Result<(), ReadError> {
    let effect = u32::from_le_bytes(*bytes.first_chunk().ok_or(ReadError::Invalid)?);
    if effect & DROPEFFECT_MOVE != 0 {
        return Err(ReadError::Cut);
    }
    if effect & DROPEFFECT_COPY == 0 {
        return Err(ReadError::Invalid);
    }
    Ok(())
}

pub(super) fn paths(bytes: &[u8], cancel: &AtomicBool) -> Result<Vec<PathBuf>, ReadError> {
    let header = bytes
        .get(..size_of::<DROPFILES>())
        .ok_or(ReadError::Invalid)?;
    let offset = u32::from_le_bytes(*header.first_chunk().ok_or(ReadError::Invalid)?) as usize;
    if offset < header.len() {
        return Err(ReadError::Invalid);
    }
    let names = bytes.get(offset..).ok_or(ReadError::Invalid)?;
    let wide = if header[offset_of!(DROPFILES, fWide)..]
        .iter()
        .any(|&b| b != 0)
    {
        names
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect()
    } else {
        ansi_list(names)?
    };
    let mut rest = wide.as_slice();
    let mut paths = Vec::new();
    loop {
        check_cancel(cancel)?;
        let end = rest
            .iter()
            .position(|unit| *unit == 0)
            .ok_or(ReadError::Invalid)?;
        if end == 0 {
            return if paths.is_empty() {
                Err(ReadError::Invalid)
            } else {
                Ok(paths)
            };
        }
        if paths.len() == super::super::MAX_FILES {
            return Err(ReadError::TooLarge);
        }
        let path = PathBuf::from(OsString::from_wide(&rest[..end]));
        if !matches!(path.components().next(), Some(Component::Prefix(p))
            if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        {
            return Err(ReadError::Nonlocal);
        }
        if !path.is_absolute() || path.file_name().is_none() {
            return Err(ReadError::Invalid);
        }
        paths.push(path);
        rest = &rest[end + 1..];
    }
}

fn ansi_list(bytes: &[u8]) -> Result<Vec<u16>, ReadError> {
    let end = bytes
        .windows(2)
        .position(|pair| pair == [0, 0])
        .ok_or(ReadError::Invalid)?
        + 2;
    let length = i32::try_from(end).map_err(|_| ReadError::TooLarge)?;
    let mut wide = vec![0; end];
    // SAFETY: input includes both list terminators. The output has length writable
    // UTF-16 units, enough for this conversion from the system ANSI code page.
    let count = unsafe {
        MultiByteToWideChar(
            CP_ACP,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            length,
            wide.as_mut_ptr(),
            length,
        )
    };
    if count == 0 {
        return Err(ReadError::Invalid);
    }
    wide.truncate(count as usize);
    Ok(wide)
}
