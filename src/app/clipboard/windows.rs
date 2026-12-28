//! Read individual Win32 formats without materializing other clipboard entries.
use super::LocalPaste;
use std::{mem::DropGuard, ptr};
use windows_sys::Win32::{
    Foundation::HWND,
    System::{
        DataExchange::{
            CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
        },
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
        Ole::{CF_HDROP, CF_UNICODETEXT},
    },
    UI::Shell::DragQueryFileW,
};

pub(in crate::app) enum DataError {
    Unavailable,
    Invalid,
    TooLarge,
}

pub(in crate::app) struct ClipboardLock(std::marker::PhantomData<*mut ()>);

impl Drop for ClipboardLock {
    fn drop(&mut self) {
        // SAFETY: a lock is constructed only after opening on this thread.
        unsafe {
            CloseClipboard();
        }
    }
}

impl ClipboardLock {
    pub(in crate::app) fn try_open(window: HWND) -> Option<Self> {
        // SAFETY: callers use their live window or NULL for read-only access.
        if unsafe { OpenClipboard(window) } == 0 {
            return None;
        }
        Some(Self(std::marker::PhantomData))
    }

    fn text(&self) -> Option<String> {
        let text = self
            .with_data(u32::from(CF_UNICODETEXT), |bytes| {
                decode_unicode_text(bytes, usize::MAX)
            })
            .ok()?;
        // Match GPUI's line endings in local editors and terminal pastes.
        Some(text.replace("\r\n", "\n"))
    }

    fn single_file(&self) -> Option<String> {
        // SAFETY: the clipboard owns this HDROP while open. Query the count
        // before allocating, then reserve room for the UTF-16 terminator.
        unsafe {
            let files = GetClipboardData(u32::from(CF_HDROP));
            if files.is_null() || DragQueryFileW(files, u32::MAX, ptr::null_mut(), 0) != 1 {
                return None;
            }
            let len = DragQueryFileW(files, 0, ptr::null_mut(), 0);
            let capacity = len.checked_add(1)?;
            let mut path = vec![0; capacity as usize];
            if len == 0 || DragQueryFileW(files, 0, path.as_mut_ptr(), capacity) != len {
                return None;
            }
            String::from_utf16(&path[..len as usize]).ok()
        }
    }

    pub(in crate::app) fn with_data<T>(
        &self,
        format: u32,
        read: impl FnOnce(&[u8]) -> Result<T, DataError>,
    ) -> Result<T, DataError> {
        // SAFETY: the clipboard is open on this thread. Its data is borrowed from
        // Windows and copied while locked; it is never freed or used after closing.
        unsafe {
            let handle = GetClipboardData(format);
            if handle.is_null() {
                return Err(DataError::Unavailable);
            }
            let size = GlobalSize(handle);
            if size > isize::MAX as usize {
                return Err(DataError::TooLarge);
            }
            if size == 0 {
                return Err(DataError::Invalid);
            }
            let data = GlobalLock(handle);
            if data.is_null() {
                return Err(DataError::Unavailable);
            }
            let _unlock = DropGuard::new(handle, |handle| {
                GlobalUnlock(handle);
            });
            read(std::slice::from_raw_parts(data.cast::<u8>(), size))
        }
    }
}

pub(in crate::app) fn decode_unicode_text(bytes: &[u8], limit: usize) -> Result<String, DataError> {
    let units = bytes.as_chunks::<2>().0;
    let end = units
        .iter()
        .position(|unit| *unit == [0, 0])
        .ok_or(if units.len() > limit {
            DataError::TooLarge
        } else {
            DataError::Invalid
        })?;
    let mut text = String::new();
    for ch in char::decode_utf16(units[..end].iter().copied().map(u16::from_le_bytes)) {
        let ch = ch.map_err(|_| DataError::Invalid)?;
        if text.len() + ch.len_utf8() > limit {
            return Err(DataError::TooLarge);
        }
        text.push(ch);
    }
    Ok(text)
}

pub(in crate::app) fn read_text() -> Option<String> {
    ClipboardLock::try_open(ptr::null_mut())?.text()
}

pub(in crate::app) fn read_local_paste() -> Option<LocalPaste> {
    let clipboard = ClipboardLock::try_open(ptr::null_mut())?;
    // SAFETY: checking for a file offer does not request any clipboard data.
    if unsafe { IsClipboardFormatAvailable(u32::from(CF_HDROP)) } != 0 {
        return Some(LocalPaste::file(clipboard.single_file()));
    }
    clipboard.text().map(LocalPaste::Text)
}
