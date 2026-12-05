//! Native clipboard publication with one application-wide message window.
use super::super::{
    MAX_CONTENT_BYTES, MAX_LIST_BYTES, ReadError, content,
    windows::{clipboard_sequence, open_clipboard, png_format, preferred_effect_format},
};
use super::ExportError;
use std::{
    mem::offset_of,
    os::windows::ffi::OsStrExt,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
};
mod ole;
mod worker;
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::{
    System::Ole::{CF_DIBV5, CF_HDROP, CF_UNICODETEXT, DROPEFFECT_COPY},
    UI::Shell::DROPFILES,
};

pub(crate) struct Content(Vec<(u32, Vec<u8>)>);

pub(super) enum Publication {
    Content(Content, Option<CancellationToken>),
    Files(super::virtual_files::VirtualFiles),
}

impl Content {
    pub(super) fn files(paths: &[PathBuf]) -> Result<Self, ExportError> {
        let mut drop_files = vec![0; size_of::<DROPFILES>()];
        drop_files[..4].copy_from_slice(&(size_of::<DROPFILES>() as u32).to_le_bytes());
        drop_files[offset_of!(DROPFILES, fWide)] = 1;
        for path in paths {
            for unit in path.as_os_str().encode_wide() {
                if unit == 0 {
                    return Err(ExportError::Invalid);
                }
                // Reserve room for this unit, the path terminator and the list terminator.
                if drop_files.len() > MAX_LIST_BYTES - 6 {
                    return Err(ExportError::TooLarge);
                }
                drop_files.extend_from_slice(&unit.to_le_bytes());
            }
            drop_files.extend_from_slice(&[0, 0]);
        }
        drop_files.extend_from_slice(&[0, 0]);
        let effect = preferred_effect_format();
        if effect == 0 {
            return Err(ExportError::Failed);
        }
        // Publish the file list last so a failed publication cannot expose staging paths.
        Ok(Self(vec![
            (effect, DROPEFFECT_COPY.to_le_bytes().to_vec()),
            (u32::from(CF_HDROP), drop_files),
        ]))
    }

    pub(super) fn prepare(content: &rustrdp::ClipboardContent) -> Result<Self, ExportError> {
        if content.len() > MAX_CONTENT_BYTES {
            return Err(ExportError::TooLarge);
        }
        let mut formats = Self::image_formats(content)?;
        if let Some(text) = &content.text {
            if text.contains('\0') {
                return Err(ExportError::Invalid);
            }
            formats.push((
                u32::from(CF_UNICODETEXT),
                text.encode_utf16()
                    .chain(std::iter::once(0))
                    .flat_map(u16::to_le_bytes)
                    .collect(),
            ));
        }
        if formats.iter().map(|(_, data)| data.len()).sum::<usize>() > MAX_CONTENT_BYTES {
            return Err(ExportError::TooLarge);
        }
        if formats.is_empty() {
            return Err(ExportError::Unavailable);
        }
        Ok(Self(formats))
    }

    fn image_formats(
        content: &rustrdp::ClipboardContent,
    ) -> Result<Vec<(u32, Vec<u8>)>, ExportError> {
        let image = if let Some(png) = &content.png {
            content::from_png(png.clone())
        } else if let Some(dib) = &content.dib {
            content::from_dib(dib.clone())
        } else {
            return Ok(Vec::new());
        }
        .map_err(|error| match error {
            super::super::ReadError::TooLarge => ExportError::TooLarge,
            _ => ExportError::Invalid,
        })?;
        let png = png_format();
        if png == 0 {
            return Err(ExportError::Failed);
        }
        Ok(vec![
            (png, image.png.ok_or(ExportError::Invalid)?),
            (u32::from(CF_DIBV5), image.dib.ok_or(ExportError::Invalid)?),
        ])
    }
}

pub(super) struct Owner {
    sequence: u32,
    publisher: &'static worker::Publisher,
    cancelled: CancellationToken,
    started: AtomicBool,
    published: AtomicBool,
}

impl Owner {
    pub(super) fn begin(sequence: u32) -> Result<Self, ExportError> {
        if !worker::matches_snapshot(sequence) {
            return Err(ExportError::Changed);
        }
        Ok(Self {
            sequence,
            publisher: worker::Publisher::get()?,
            cancelled: CancellationToken::new(),
            started: AtomicBool::new(false),
            published: AtomicBool::new(false),
        })
    }

    pub(super) fn is_current(&self) -> bool {
        let current = if self.published.load(Ordering::Acquire) {
            self.publisher.owns_clipboard()
        } else {
            worker::matches_snapshot(self.sequence)
        };
        if !current {
            self.cancel();
        }
        current && !self.cancelled.is_cancelled()
    }

    pub(super) fn cancellation(&self) -> CancellationToken {
        self.cancelled.clone()
    }

    pub(super) fn cancel(&self) {
        if !self.cancelled.is_cancelled() {
            self.cancelled.cancel();
            self.publisher.revoke();
        }
    }

    pub(super) fn publish(&self, content: Publication) -> Result<(), ExportError> {
        if !self.is_current() {
            return Err(ExportError::Changed);
        }
        if self.started.swap(true, Ordering::AcqRel) {
            return Err(ExportError::Failed);
        }
        match self
            .publisher
            .publish(self.sequence, content, self.cancelled.clone())
        {
            Ok(()) => {
                self.published.store(true, Ordering::Release);
                Ok(())
            }
            Err(error) => {
                self.cancel();
                Err(error)
            }
        }
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.cancel(); // Fully rendered data stays available independently of this pane.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_selection_without_an_image_offers_unicode_text() {
        let selection = rustrdp::ClipboardContent {
            text: Some("中".into()),
            html: Some("<b>中</b>".into()),
            ..Default::default()
        };
        let formats = Content::prepare(&selection).unwrap();
        assert!(
            formats
                .0
                .contains(&(u32::from(CF_UNICODETEXT), vec![0x2d, 0x4e, 0, 0]))
        );
    }
}
