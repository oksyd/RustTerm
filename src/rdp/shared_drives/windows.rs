//! MS-RDPEFS file operations relative to a pinned Windows directory. A remote
//! path never reaches a Windows API as an absolute or multi-component name.
use super::*;
#[path = "windows_notify.rs"]
mod notify;
use crate::{windows_directory::Directory, windows_filename::valid_component};
pub(super) use notify::Watch;
use std::{
    ffi::OsStr,
    io::{self, Seek, SeekFrom, Write},
    os::windows::{
        fs::FileExt,
        io::{AsRawHandle, FromRawHandle},
    },
    path::Path,
    ptr,
};
use windows_sys::{
    Wdk::{
        Foundation::OBJECT_ATTRIBUTES,
        Storage::FileSystem::{
            FILE_DIRECTORY_FILE, FILE_DIRECTORY_INFORMATION, FILE_NON_DIRECTORY_FILE, FILE_OPEN,
            FILE_OPEN_IF, FILE_OPEN_REPARSE_POINT, FILE_OVERWRITE, FILE_OVERWRITE_IF,
            FILE_SUPERSEDE, FILE_SYNCHRONOUS_IO_NONALERT, FileDirectoryInformation,
            FileFsFullSizeInformation, NtOpenFile, NtQueryDirectoryFile,
            NtQueryVolumeInformationFile,
        },
        System::SystemServices::FILE_FS_FULL_SIZE_INFORMATION,
    },
    Win32::{
        Foundation::{
            ERROR_ALREADY_EXISTS, ERROR_DIR_NOT_EMPTY, ERROR_DIRECTORY, ERROR_DISK_FULL,
            ERROR_FILE_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_HANDLE_DISK_FULL, ERROR_INVALID_HANDLE,
            ERROR_PATH_NOT_FOUND, ERROR_SHARING_VIOLATION, GENERIC_ALL, GENERIC_READ,
            GENERIC_WRITE, STATUS_NO_MORE_FILES, UNICODE_STRING,
        },
        Storage::FileSystem::{
            DELETE, FILE_APPEND_DATA, FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN,
            FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_READONLY,
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM, FILE_ATTRIBUTE_TEMPORARY,
            FILE_BASIC_INFO, FILE_DISPOSITION_INFO, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES,
            FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            FILE_STANDARD_INFO, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FileBasicInfo,
            FileDispositionInfo, FileStandardInfo, GetFileInformationByHandleEx, SYNCHRONIZE,
            SetFileInformationByHandle,
        },
        System::IO::IO_STATUS_BLOCK,
    },
};

pub(super) const VOLUME_FLAGS: u32 = 2; // FILE_CASE_PRESERVED_NAMES
const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

pub(super) fn read_at(file: &File, data: &mut [u8], offset: u64) -> io::Result<usize> {
    file.seek_read(data, offset)
}

pub(super) fn write_at(mut file: &File, data: &[u8], offset: u64) -> io::Result<()> {
    // One drive worker owns each file position throughout this write.
    file.seek(SeekFrom::Start(offset))?;
    file.write_all(data)
}

pub(super) fn open_root(path: &Path) -> io::Result<File> {
    Directory::open(path)
        .map(Directory::into_file)
        .map_err(io::Error::other)
}

fn parent<'a>(root: &File, path: &'a str) -> IoResult<(File, &'a str)> {
    let mut dir = root.try_clone().map_err(status)?;
    let mut parts = path.rsplitn(2, '/');
    let name = parts
        .next()
        .filter(|name| valid_component(name))
        .ok_or(DENIED)?;
    if let Some(prefix) = parts.next() {
        for child in prefix.split('/') {
            dir = Directory::open_relative(
                &dir,
                child,
                FILE_READ_ATTRIBUTES,
                FILE_DIRECTORY_FILE,
                SHARE_ALL,
                FILE_OPEN,
            )
            .map_err(status)?;
        }
    }
    Ok((dir, name))
}

// An empty name relative to the pinned NT handle opens the directory itself.
// A duplicate handle would share the enumeration cursor and the I/O mode.
fn reopen_directory(dir: &File, access: u32, share: u32, mode: u32) -> IoResult<File> {
    let mut nul = 0u16;
    let name = UNICODE_STRING {
        Length: 0,
        MaximumLength: 2,
        Buffer: &raw mut nul,
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: dir.as_raw_handle(),
        ObjectName: &name,
        ..Default::default()
    };
    let mut handle = ptr::null_mut();
    // SAFETY: the directory, name and output buffers are live through NtOpenFile.
    let result = unsafe {
        NtOpenFile(
            &mut handle,
            access,
            &attributes,
            &mut IO_STATUS_BLOCK::default(),
            share,
            FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | mode,
        )
    };
    if result < 0 {
        return Err(result as u32);
    }
    // SAFETY: a successful NtOpenFile transfers ownership of a fresh handle.
    Ok(unsafe { File::from_raw_handle(handle) })
}

fn reopen_root(root: &File, params: &OpenEntry<'_>) -> IoResult<File> {
    if !matches!(params.disposition, FILE_OPEN | FILE_OPEN_IF)
        || params.options & FILE_NON_DIRECTORY_FILE != 0
    {
        return Err(DENIED);
    }
    reopen_directory(
        root,
        SYNCHRONIZE | FILE_READ_ATTRIBUTES | (rights(params.desired) & FILE_LIST_DIRECTORY),
        params.sharing,
        FILE_SYNCHRONOUS_IO_NONALERT,
    )
}

fn rights(desired: u32) -> u32 {
    // Never pass through WRITE_OWNER, WRITE_DAC, or other administrative access.
    let mut rights = FILE_READ_ATTRIBUTES
        | (desired
            & (FILE_READ_DATA
                | FILE_WRITE_DATA
                | FILE_APPEND_DATA
                | FILE_WRITE_ATTRIBUTES
                | DELETE));
    if desired & (GENERIC_READ | GENERIC_ALL) != 0 {
        rights |= FILE_READ_DATA;
    }
    if desired & (GENERIC_WRITE | GENERIC_ALL) != 0 {
        rights |= FILE_WRITE_DATA | FILE_WRITE_ATTRIBUTES;
    }
    if desired & GENERIC_ALL != 0 {
        rights |= DELETE;
    }
    rights
}

impl Worker {
    pub(super) fn open_entry(
        &self,
        root: &Root,
        _request: &DriveRequest,
        params: &OpenEntry<'_>,
    ) -> IoResult<File> {
        if params.path == "." {
            return reopen_root(&root.file, params);
        }
        let (dir, name) = parent(&root.file, params.path)?;
        let kind = params.options & (FILE_DIRECTORY_FILE | FILE_NON_DIRECTORY_FILE);
        // An overwrite by name can truncate a link target before its identity is
        // checked. Open or create first, then truncate only the verified handle.
        let disposition = match params.disposition {
            FILE_OVERWRITE => FILE_OPEN,
            FILE_OVERWRITE_IF | FILE_SUPERSEDE => FILE_OPEN_IF,
            other => other,
        };
        let file = Directory::open_relative(
            &dir,
            name,
            rights(params.desired),
            kind,
            params.sharing,
            disposition,
        )
        .map_err(status)?;
        let info = standard(&file)?;
        if !info.Directory && info.NumberOfLinks != 1 {
            return Err(DENIED);
        }
        if matches!(
            params.disposition,
            FILE_OVERWRITE | FILE_OVERWRITE_IF | FILE_SUPERSEDE
        ) {
            if info.Directory || params.access & 2 == 0 {
                return Err(DENIED);
            }
            file.set_len(0).map_err(status)?;
        }
        Ok(file)
    }
}

pub(super) fn rename(root: &Root, handle: &Handle, path: &str, replace: bool) -> IoResult<()> {
    let (dir, name) = parent(&root.file, path)?;
    Directory::rename_handle(&handle.file, OsStr::new(name), &dir, replace).map_err(status)
}

pub(super) fn remove(_root: &Root, handle: &Handle) -> IoResult<()> {
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: a live file and a FILE_DISPOSITION_INFO of the specified size.
    check(unsafe {
        SetFileInformationByHandle(
            handle.file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const info).cast(),
            size_of_val(&info) as u32,
        )
    })
}

pub(super) fn set_basic(file: &File, times: [u64; 4], attrs: u32) -> IoResult<()> {
    let [created, accessed, modified, changed] =
        times.map(|time| if time == u64::MAX { 0 } else { time as i64 });
    let info = FILE_BASIC_INFO {
        CreationTime: created,
        LastAccessTime: accessed,
        LastWriteTime: modified,
        ChangeTime: changed,
        FileAttributes: attrs
            & (FILE_ATTRIBUTE_ARCHIVE
                | FILE_ATTRIBUTE_HIDDEN
                | FILE_ATTRIBUTE_NORMAL
                | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED
                | FILE_ATTRIBUTE_READONLY
                | FILE_ATTRIBUTE_SYSTEM
                | FILE_ATTRIBUTE_TEMPORARY),
    };
    // SAFETY: the handle and complete FILE_BASIC_INFO are live for the call.
    check(unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileBasicInfo,
            (&raw const info).cast(),
            size_of_val(&info) as u32,
        )
    })
}

pub(super) fn file_id(file: &File) -> IoResult<(u64, [u8; 16])> {
    use windows_sys::Win32::Storage::FileSystem::{FILE_ID_INFO, FileIdInfo};
    let mut info = FILE_ID_INFO::default();
    // SAFETY: info is the fixed-sized output for FileIdInfo on this live handle.
    check(unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
        )
    })?;
    Ok((info.VolumeSerialNumber, info.FileId.Identifier))
}

fn standard(file: &File) -> IoResult<FILE_STANDARD_INFO> {
    let mut info = FILE_STANDARD_INFO::default();
    // SAFETY: info is a writable FILE_STANDARD_INFO for the open handle.
    check(unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileStandardInfo,
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
        )
    })?;
    Ok(info)
}

pub(super) fn metadata(file: &File) -> IoResult<FileInfo> {
    let mut meta = FILE_BASIC_INFO::default();
    // SAFETY: meta is a writable FILE_BASIC_INFO for the open handle.
    check(unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            (&raw mut meta).cast(),
            size_of_val(&meta) as u32,
        )
    })?;
    let standard = standard(file)?;
    Ok(FileInfo {
        attributes: meta.FileAttributes,
        times: [
            meta.CreationTime as u64,
            meta.LastAccessTime as u64,
            meta.LastWriteTime as u64,
            meta.ChangeTime as u64,
        ],
        size: standard.EndOfFile as u64,
        allocated: standard.AllocationSize as u64,
        links: standard.NumberOfLinks,
    })
}

pub(super) fn volume(root: &File) -> IoResult<Volume> {
    let mut info = FILE_FS_FULL_SIZE_INFORMATION::default();
    // SAFETY: the synchronous handle and appropriately sized output are live.
    let result = unsafe {
        NtQueryVolumeInformationFile(
            root.as_raw_handle(),
            &mut IO_STATUS_BLOCK::default(),
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
            FileFsFullSizeInformation,
        )
    };
    if result != 0 {
        return Err(result as u32);
    }
    Ok(Volume {
        total: info.TotalAllocationUnits as u64,
        available: info.CallerAvailableAllocationUnits as u64,
        free: info.ActualAvailableAllocationUnits as u64,
        sectors: info.SectorsPerAllocationUnit,
        bytes: info.BytesPerSector,
    })
}

#[derive(Default)]
#[repr(C)]
struct DirectoryEntry {
    next: u32,
    index: u32,
    times: [u64; 4],
    size: u64,
    allocated: u64,
    attributes: u32,
    bytes: u32,
    name: [[u16; 32]; 8],
}
const NAME_OFFSET: usize = std::mem::offset_of!(DirectoryEntry, name);
const _: () = assert!(NAME_OFFSET == std::mem::offset_of!(FILE_DIRECTORY_INFORMATION, FileName));

pub(super) struct Enumeration {
    first: bool,
}
impl Enumeration {
    pub(super) fn new(file: &File) -> IoResult<Self> {
        if !file.metadata().map_err(status)?.is_dir() {
            return Err(0xc0000103);
        }
        Ok(Self { first: true })
    }

    pub(super) fn next(
        &mut self,
        file: &File,
        pattern: &str,
    ) -> IoResult<Option<(String, FileInfo)>> {
        loop {
            let mut entry = DirectoryEntry::default();
            let mut io = IO_STATUS_BLOCK::default();
            // SAFETY: request one record from the synchronous directory handle.
            // The aligned buffer includes a full NTFS filename plus its header.
            let code = unsafe {
                NtQueryDirectoryFile(
                    file.as_raw_handle(),
                    ptr::null_mut(),
                    None,
                    ptr::null(),
                    &mut io,
                    (&raw mut entry).cast(),
                    size_of_val(&entry) as u32,
                    FileDirectoryInformation,
                    true,
                    ptr::null(),
                    self.first,
                )
            };
            self.first = false;
            if code == STATUS_NO_MORE_FILES {
                return Ok(None);
            }
            if code != 0 {
                return Err(code as u32);
            }
            let bytes = entry.bytes as usize;
            if !bytes.is_multiple_of(2)
                || bytes > size_of_val(&entry.name)
                || io.Information < NAME_OFFSET + bytes
            {
                return Err(INVALID);
            }
            let Ok(name) = String::from_utf16(&entry.name.as_flattened()[..bytes / 2]) else {
                continue;
            };
            if entry.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
                || !valid_component(&name)
                || !matches_name(pattern, &name)
            {
                continue;
            }
            return Ok(Some((
                name,
                FileInfo {
                    times: entry.times,
                    size: entry.size,
                    allocated: entry.allocated,
                    attributes: entry.attributes,
                    links: 1,
                },
            )));
        }
    }
}

fn check(ok: i32) -> IoResult<()> {
    if ok == 0 {
        Err(status(io::Error::last_os_error()))
    } else {
        Ok(())
    }
}
pub(super) fn status(error: io::Error) -> u32 {
    match error.raw_os_error().map(|code| code as u32) {
        Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) => NOT_FOUND,
        Some(ERROR_FILE_EXISTS | ERROR_ALREADY_EXISTS) => 0xc0000035,
        Some(ERROR_SHARING_VIOLATION) => 0xc0000043,
        Some(windows_sys::Win32::Foundation::ERROR_LOCK_VIOLATION) => locks::CONFLICT,
        Some(ERROR_DIR_NOT_EMPTY) => 0xc0000101,
        Some(ERROR_DISK_FULL | ERROR_HANDLE_DISK_FULL) => 0xc000007f,
        Some(ERROR_DIRECTORY) => 0xc0000103,
        Some(ERROR_INVALID_HANDLE) => 0xc0000008,
        _ => DENIED,
    }
}

#[test]
fn attributes_only_root_open_does_not_grant_directory_listing() {
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_ACCESS_INFORMATION, FileAccessInformation, NtQueryInformationFile,
    };
    let directory = tempfile::tempdir().unwrap();
    let root = open_root(directory.path()).unwrap();
    let params = OpenEntry {
        path: ".",
        access: 1,
        desired: FILE_READ_ATTRIBUTES,
        options: FILE_DIRECTORY_FILE,
        disposition: FILE_OPEN,
        sharing: SHARE_ALL,
    };
    let file = reopen_root(&root, &params).unwrap();
    let mut info = FILE_ACCESS_INFORMATION::default();
    // SAFETY: the live directory and output buffer match FileAccessInformation.
    let status = unsafe {
        NtQueryInformationFile(
            file.as_raw_handle(),
            &mut IO_STATUS_BLOCK::default(),
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
            FileAccessInformation,
        )
    };
    assert_eq!(status, 0);
    assert_eq!(
        info.AccessFlags & (FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES),
        FILE_READ_ATTRIBUTES
    );
}

pub(super) fn lock(file: &File, range: DriveRange, exclusive: Option<bool>) -> IoResult<()> {
    use windows_sys::Win32::{
        Storage::FileSystem::{
            LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx, UnlockFileEx,
        },
        System::IO::{OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0},
    };
    if range.length == 0 {
        return Ok(());
    }
    let mut offset = OVERLAPPED {
        Anonymous: OVERLAPPED_0 {
            Anonymous: OVERLAPPED_0_0 {
                Offset: range.offset as u32,
                OffsetHigh: (range.offset >> 32) as u32,
            },
        },
        ..Default::default()
    };
    let handle = file.as_raw_handle();
    let low = range.length as u32;
    let high = (range.length >> 32) as u32;
    // SAFETY: the pinned handle was opened for synchronous I/O. The stack
    // OVERLAPPED and file remain alive for the whole nonblocking operation.
    let ok = unsafe {
        match exclusive {
            Some(write) => LockFileEx(
                handle,
                LOCKFILE_FAIL_IMMEDIATELY | if write { LOCKFILE_EXCLUSIVE_LOCK } else { 0 },
                0,
                low,
                high,
                &mut offset,
            ),
            None => UnlockFileEx(handle, 0, low, high, &mut offset),
        }
    };
    if ok != 0 {
        return Ok(());
    }
    Err(match status(io::Error::last_os_error()) {
        locks::CONFLICT => locks::BUSY,
        error => error,
    })
}
