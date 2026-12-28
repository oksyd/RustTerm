//! Native file and image selections. Only snapshot data while holding the system clipboard.
use super::{MAX_CONTENT_BYTES, ReadError, SelectionData, content};
use crate::app::clipboard::windows::{self, ClipboardLock, DataError};
use std::{
    ptr,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::HWND,
    System::{
        DataExchange::{
            GetClipboardSequenceNumber, IsClipboardFormatAvailable, RegisterClipboardFormatW,
        },
        Ole::{CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT},
    },
    UI::Shell::CFSTR_PREFERREDDROPEFFECT,
};

mod files;

enum NativeImage {
    Png(Vec<u8>),
    Dib(Vec<u8>),
}

pub(super) fn png_format() -> u32 {
    static PNG: OnceLock<u32> = OnceLock::new();
    // SAFETY: the format name is a static, terminated UTF-16 string.
    *PNG.get_or_init(|| unsafe { RegisterClipboardFormatW(windows_sys::w!("PNG")) })
}

fn available(format: u32) -> bool {
    // SAFETY: querying a format does not require opening the clipboard.
    format != 0 && unsafe { IsClipboardFormatAvailable(format) != 0 }
}

pub(super) fn preferred_effect_format() -> u32 {
    static FORMAT: OnceLock<u32> = OnceLock::new();
    // SAFETY: the Shell format name is a static, terminated UTF-16 string.
    *FORMAT.get_or_init(|| unsafe { RegisterClipboardFormatW(CFSTR_PREFERREDDROPEFFECT) })
}

fn image_formats() -> [u32; 3] {
    [png_format(), u32::from(CF_DIBV5), u32::from(CF_DIB)]
}

pub(super) fn native_text_available(files: bool) -> bool {
    available(u32::from(CF_UNICODETEXT)) && !(files && available(u32::from(CF_HDROP)))
}

pub(super) fn native_available(files: bool) -> bool {
    available(u32::from(CF_UNICODETEXT))
        || (files && available(u32::from(CF_HDROP)))
        || image_formats().into_iter().any(available)
}

pub(super) fn read(
    cancel: Arc<AtomicBool>,
    files: bool,
    sequence: u32,
) -> Result<(Option<SelectionData>, u32), ReadError> {
    check_cancel(&cancel)?;
    if clipboard_sequence() != sequence {
        return Err(ReadError::Changed);
    }
    if !native_available(files) {
        return Ok((None, sequence));
    }
    let (selection, sequence) = snapshot(&cancel, files, sequence)?;
    check_cancel(&cancel)?;
    if clipboard_sequence() != sequence {
        return Err(ReadError::Changed);
    }
    Ok((Some(selection), sequence))
}

pub(super) fn clipboard_sequence() -> u32 {
    // SAFETY: this process is attached to the interactive window station.
    unsafe { GetClipboardSequenceNumber() }
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), ReadError> {
    if cancel.load(Ordering::Relaxed) {
        Err(ReadError::Cancelled)
    } else {
        Ok(())
    }
}

fn snapshot(
    cancel: &AtomicBool,
    files: bool,
    sequence: u32,
) -> Result<(SelectionData, u32), ReadError> {
    let clipboard = open_clipboard(ptr::null_mut(), || cancel.load(Ordering::Relaxed))?;
    if sequence != clipboard_sequence() {
        return Err(ReadError::Changed);
    }
    if files && available(u32::from(CF_HDROP)) {
        let effect = preferred_effect_format();
        if effect == 0 {
            return Err(ReadError::Failed);
        }
        if available(effect) {
            files::check_copy_effect(&copy_data(&clipboard, effect, 64)?)?;
        }
        let bytes = copy_data(&clipboard, u32::from(CF_HDROP), super::MAX_LIST_BYTES)?;
        let sequence = clipboard_sequence();
        drop(clipboard);
        return Ok((
            SelectionData::Files(files::paths(&bytes, cancel)?.into()),
            sequence,
        ));
    }
    let unicode = u32::from(CF_UNICODETEXT);
    let text = available(unicode)
        .then(|| {
            clipboard
                .with_data(unicode, |bytes| {
                    Ok(bytes[..bytes.len().min(MAX_UNICODE_BYTES)].to_vec())
                })
                .map_err(ReadError::from)
        })
        .transpose();
    let image = read_image_data(&clipboard);
    // Delayed rendering can advance the sequence while the clipboard is open.
    let sequence = clipboard_sequence();
    drop(clipboard);

    let text = text.and_then(|bytes| bytes.as_deref().map(decode_unicode_text).transpose());
    let image = image.and_then(|image| {
        image
            .map(|image| match image {
                NativeImage::Png(bytes) => content::from_png(bytes),
                NativeImage::Dib(bytes) => content::from_dib(bytes),
            })
            .transpose()
    });
    // Keep each usable representation so the remote application can choose one.
    let content = match (image, text) {
        (Ok(Some(mut content)), text) => {
            content.text = text.ok().flatten();
            content
        }
        (_, Ok(Some(text))) => rustrdp::ClipboardContent {
            text: Some(text),
            ..Default::default()
        },
        (Err(error), _) | (_, Err(error)) => return Err(error),
        (Ok(None), Ok(None)) => return Err(ReadError::Failed),
    };
    Ok((SelectionData::Content(content), sequence))
}

fn read_image_data(clipboard: &ClipboardLock) -> Result<Option<NativeImage>, ReadError> {
    for format in image_formats()
        .into_iter()
        .filter(|format| available(*format))
    {
        match copy_data(clipboard, format, MAX_CONTENT_BYTES) {
            Ok(bytes) if format == png_format() => return Ok(Some(NativeImage::Png(bytes))),
            Ok(bytes) => return Ok(Some(NativeImage::Dib(bytes))),
            Err(ReadError::Failed) => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

const MAX_UNICODE_BYTES: usize = (rustterm::rdp::MAX_CLIPBOARD_BYTES + 1) * 2;

impl From<DataError> for ReadError {
    fn from(error: DataError) -> Self {
        match error {
            DataError::Unavailable => Self::Failed,
            DataError::Invalid => Self::Invalid,
            DataError::TooLarge => Self::TooLarge,
        }
    }
}

fn decode_unicode_text(bytes: &[u8]) -> Result<String, ReadError> {
    windows::decode_unicode_text(bytes, rustterm::rdp::MAX_CLIPBOARD_BYTES).map_err(|error| {
        match error {
            DataError::TooLarge => ReadError::TextTooLarge,
            other => other.into(),
        }
    })
}

pub(super) fn open_clipboard(
    window: HWND,
    cancelled: impl Fn() -> bool,
) -> Result<ClipboardLock, ReadError> {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if cancelled() {
            return Err(ReadError::Cancelled);
        }
        if let Some(lock) = ClipboardLock::try_open(window) {
            return Ok(lock);
        }
        if Instant::now() >= deadline {
            return Err(ReadError::TimedOut);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn copy_data(clipboard: &ClipboardLock, format: u32, limit: usize) -> Result<Vec<u8>, ReadError> {
    clipboard
        .with_data(format, |bytes| {
            if bytes.len() > limit {
                return Err(DataError::TooLarge);
            }
            Ok(bytes.to_vec())
        })
        .map_err(Into::into)
}

#[cfg(test)]
#[path = "windows/tests.rs"]
mod tests;
