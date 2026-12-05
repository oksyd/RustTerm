//! Windows Shell virtual files. Querying formats or obtaining a stream only reads metadata.
use super::super::virtual_files::VirtualFiles;
use super::{ExportError, worker::Buffer};
use crate::app::rdp_view::file_clipboard::windows::preferred_effect_format;
use std::mem::ManuallyDrop;
use windows::{
    Win32::{
        Foundation::*,
        System::Com::{
            DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IDataObject, IDataObject_Impl,
            IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM, STGMEDIUM_0, TYMED, TYMED_HGLOBAL,
            TYMED_ISTREAM,
        },
        UI::Shell::SHCreateStdEnumFmtEtc,
    },
    core::{BOOL, HRESULT, Ref, Result, implement},
};
use windows_sys::Win32::{
    System::{DataExchange::RegisterClipboardFormatW, Ole::DROPEFFECT_COPY},
    UI::Shell::{CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW},
};

#[path = "stream.rs"]
mod stream;
#[cfg(test)]
#[path = "ole_tests.rs"]
mod tests;

#[implement(IDataObject)]
pub(super) struct FileDataObject {
    files: VirtualFiles,
    group: Vec<u8>,
    descriptor: u16,
    contents: u16,
    effect: u16,
}

impl FileDataObject {
    pub(super) fn new(files: VirtualFiles) -> std::result::Result<Self, ExportError> {
        let group = rustrdp::encode_clipboard_file_descriptors(&files.files)
            .map_err(|_| ExportError::Invalid)?;
        // SAFETY: these Shell format names are static, terminated wide strings.
        let descriptor = unsafe { RegisterClipboardFormatW(CFSTR_FILEDESCRIPTORW) } as u16;
        let contents = unsafe { RegisterClipboardFormatW(CFSTR_FILECONTENTS) } as u16;
        let effect = preferred_effect_format() as u16;
        if descriptor == 0 || contents == 0 || effect == 0 {
            return Err(ExportError::Failed);
        }
        Ok(Self {
            files,
            group,
            descriptor,
            contents,
            effect,
        })
    }

    fn formats(&self) -> Vec<FORMATETC> {
        let mut formats = vec![
            format(self.descriptor, TYMED_HGLOBAL, -1),
            format(self.effect, TYMED_HGLOBAL, -1),
        ];
        formats.extend(
            self.files
                .files
                .iter()
                .enumerate()
                .filter(|(_, file)| !file.directory)
                .map(|(index, _)| format(self.contents, TYMED_ISTREAM, index as i32)),
        );
        formats
    }

    fn validate(&self, requested: &FORMATETC) -> Result<()> {
        if requested.dwAspect != DVASPECT_CONTENT.0 {
            return Err(DV_E_DVASPECT.into());
        }
        let medium = if requested.cfFormat == self.contents {
            if usize::try_from(requested.lindex)
                .ok()
                .and_then(|i| self.files.files.get(i))
                .is_none_or(|file| file.directory)
            {
                return Err(DV_E_LINDEX.into());
            }
            TYMED_ISTREAM
        } else if requested.cfFormat == self.descriptor || requested.cfFormat == self.effect {
            if requested.lindex != -1 {
                return Err(DV_E_LINDEX.into());
            }
            TYMED_HGLOBAL
        } else {
            return Err(DV_E_FORMATETC.into());
        };
        if requested.tymed & medium.0 as u32 == 0 {
            return Err(DV_E_TYMED.into());
        }
        Ok(())
    }
}

fn format(id: u16, medium: TYMED, index: i32) -> FORMATETC {
    FORMATETC {
        cfFormat: id,
        dwAspect: DVASPECT_CONTENT.0,
        tymed: medium.0 as u32,
        lindex: index,
        ..Default::default()
    }
}

impl IDataObject_Impl for FileDataObject_Impl {
    fn GetData(&self, requested: *const FORMATETC) -> Result<STGMEDIUM> {
        // SAFETY: OLE supplies a FORMATETC input pointer valid for this call.
        let requested = unsafe { requested.as_ref() }.ok_or(E_POINTER)?;
        self.validate(requested)?;
        if requested.cfFormat == self.contents {
            let source = self
                .files
                .stream(requested.lindex as u32)
                .ok_or(DV_E_LINDEX)?;
            return Ok(STGMEDIUM {
                tymed: TYMED_ISTREAM.0 as u32,
                u: STGMEDIUM_0 {
                    pstm: ManuallyDrop::new(Some(stream::RemoteStream::from(source).into())),
                },
                ..Default::default()
            });
        }
        let effect = DROPEFFECT_COPY.to_le_bytes();
        let bytes = if requested.cfFormat == self.descriptor {
            &self.group[..]
        } else {
            &effect
        };
        let buffer = Buffer::new(bytes).map_err(|_| E_OUTOFMEMORY)?;
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 {
                hGlobal: HGLOBAL(buffer.into_raw()),
            },
            ..Default::default()
        })
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn QueryGetData(&self, requested: *const FORMATETC) -> HRESULT {
        // SAFETY: as for GetData, with no transfer of ownership.
        unsafe { requested.as_ref() }
            .ok_or_else(|| E_POINTER.into())
            .and_then(|f| self.validate(f))
            .into()
    }
    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        // SAFETY: the caller provides writable storage for the returned format.
        if !out.is_null() {
            unsafe {
                out.write(FORMATETC::default());
            }
        }
        E_NOTIMPL
    }
    fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn EnumFormatEtc(&self, direction: u32) -> Result<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        // SAFETY: SHCreateStdEnumFmtEtc copies the formats, all with null ptd.
        unsafe { SHCreateStdEnumFmtEtc(&self.formats()) }
    }
    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<'_, IAdviseSink>) -> Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn DUnadvise(&self, _: u32) -> Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}
