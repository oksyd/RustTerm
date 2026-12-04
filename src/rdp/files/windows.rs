use super::{RdpError, Result};
use crate::windows_directory::Directory;
use std::{
    ffi::OsStr,
    fs::{File, Metadata},
    io,
    os::windows::{
        fs::{FileExt, MetadataExt},
        io::AsRawHandle,
    },
    path::Path,
    ptr,
};
use windows_sys::{
    Wdk::Storage::FileSystem::{
        FILE_NAMES_INFORMATION, FileNamesInformation, NtQueryDirectoryFile,
    },
    Win32::{Foundation::STATUS_NO_MORE_FILES, System::IO::IO_STATUS_BLOCK},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp {
    pub(super) size: u64,
    modified: u64,
}

impl Stamp {
    pub(super) fn from_metadata(metadata: &Metadata) -> Self {
        Self {
            size: metadata.len(),
            modified: metadata.last_write_time(),
        }
    }
}

pub(super) fn open(path: &Path) -> Result<File> {
    Directory::open_selected_entry(path).map_err(|_| RdpError::FileSelection)
}

pub(super) fn open_child(parent: &File, name: &str) -> Result<File> {
    Directory::open_read_entry(parent, OsStr::new(name)).map_err(|_| RdpError::FileSelection)
}

pub(super) fn read_at(file: &File, bytes: &mut [u8], offset: u64) -> io::Result<usize> {
    file.seek_read(bytes, offset)
}

pub(super) fn visit_names(parent: &File, mut visit: impl FnMut(&str) -> Result<()>) -> Result<()> {
    // FILE_NAMES_INFORMATION ends in a variable-length UTF-16 name. Query the
    // open directory itself, so a rename cannot redirect enumeration elsewhere.
    #[repr(C)]
    struct NameInfo {
        next: u32,
        index: u32,
        bytes: u32,
        name: [u16; 260],
    }
    const NAME_OFFSET: usize = std::mem::offset_of!(NameInfo, name);
    const {
        assert!(NAME_OFFSET == std::mem::offset_of!(FILE_NAMES_INFORMATION, FileName));
    }
    let mut info = NameInfo {
        next: 0,
        index: 0,
        bytes: 0,
        name: [0; 260],
    };
    let mut first = true;
    loop {
        let mut result = IO_STATUS_BLOCK::default();
        // SAFETY: the handle was opened for synchronous I/O. Both writable
        // buffers live through the call, which returns at most one record.
        let status = unsafe {
            NtQueryDirectoryFile(
                parent.as_raw_handle(),
                ptr::null_mut(),
                None,
                ptr::null(),
                &mut result,
                (&raw mut info).cast(),
                size_of::<NameInfo>() as u32,
                FileNamesInformation,
                true,
                ptr::null(),
                first,
            )
        };
        if status == STATUS_NO_MORE_FILES {
            return Ok(());
        }
        let bytes = info.bytes as usize;
        if status != 0
            || !bytes.is_multiple_of(2)
            || bytes > size_of_val(&info.name)
            || result.Information < NAME_OFFSET + bytes
        {
            return Err(RdpError::FileUnavailable);
        }
        let name =
            String::from_utf16(&info.name[..bytes / 2]).map_err(|_| RdpError::FileSelection)?;
        visit(&name)?;
        first = false;
    }
}
