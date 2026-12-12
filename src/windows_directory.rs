//! File operations relative to pinned directory handles keep downloads in the selected
//! directory even on filesystems that allow an ancestor to move during a transfer.
use crate::i18n::{messages as key, tr};
use anyhow::{Context as _, Result, bail, ensure};
use std::{
    ffi::OsStr,
    fs::{File, OpenOptions},
    io,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Component, Path, Prefix},
    ptr,
};
use windows_sys::{
    Wdk::{
        Foundation::OBJECT_ATTRIBUTES,
        Storage::FileSystem::{
            FILE_CREATE, FILE_DELETE_ON_CLOSE, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE,
            FILE_OPEN, FILE_OPEN_IF, FILE_OPEN_REPARSE_POINT, FILE_RENAME_INFORMATION,
            FILE_SYNCHRONOUS_IO_NONALERT, FileRenameInformation, NtCreateFile,
            NtSetInformationFile,
        },
    },
    Win32::{
        Foundation::{
            HANDLE, LocalFree, OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, UNICODE_STRING,
        },
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
            },
            SECURITY_DESCRIPTOR,
        },
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_NORMAL,
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
            FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_DISK, GetFileInformationByHandle,
            GetFileType, GetVolumeInformationByHandleW, SYNCHRONIZE,
        },
        System::{IO::IO_STATUS_BLOCK, SystemServices::FILE_PERSISTENT_ACLS},
    },
};

pub(crate) struct Directory(File);
const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

fn nt_result(status: i32) -> io::Result<()> {
    if status >= 0 {
        return Ok(());
    }
    // SAFETY: the function maps a status value and takes no pointers.
    Err(io::Error::from_raw_os_error(
        unsafe { RtlNtStatusToDosError(status) } as i32,
    ))
}

struct Open {
    access: u32,
    kind: u32,
    share: u32,
    disposition: u32,
}
impl Open {
    fn existing(access: u32, kind: u32) -> Self {
        Self {
            access,
            kind,
            share: SHARE_ALL,
            disposition: FILE_OPEN,
        }
    }
    fn create(access: u32, kind: u32) -> Self {
        Self {
            access,
            kind,
            share: FILE_SHARE_READ,
            disposition: FILE_CREATE,
        }
    }

    fn at(
        &self,
        parent: &File,
        name: &OsStr,
        descriptor: *const SECURITY_DESCRIPTOR,
    ) -> io::Result<File> {
        let mut wide: Vec<_> = name.encode_wide().collect();
        let length = u16::try_from(wide.len() * 2)
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let component = UNICODE_STRING {
            Length: length,
            MaximumLength: length,
            Buffer: wide.as_mut_ptr(),
        };
        let attrs = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: parent.as_raw_handle(),
            ObjectName: &component,
            Attributes: OBJ_CASE_INSENSITIVE,
            SecurityDescriptor: descriptor,
            SecurityQualityOfService: ptr::null(),
        };
        let mut handle = ptr::null_mut();
        // SAFETY: component, attrs, descriptor and the parent handle are live throughout the
        // synchronous call; NtCreateFile opens the final reparse point itself.
        nt_result(unsafe {
            NtCreateFile(
                &mut handle,
                self.access | SYNCHRONIZE,
                &attrs,
                &mut IO_STATUS_BLOCK::default(),
                ptr::null(),
                FILE_ATTRIBUTE_NORMAL,
                self.share,
                self.disposition,
                self.kind | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
                ptr::null(),
                0,
            )
        })?;
        // SAFETY: NtCreateFile returned a new owned handle.
        Ok(unsafe { File::from_raw_handle(handle) })
    }
}

impl Directory {
    pub(crate) fn into_file(self) -> File {
        self.0
    }

    /// Open exactly one remote filename relative to a pinned directory.
    pub(crate) fn open_relative(
        parent: &File,
        name: &str,
        access: u32,
        kind: u32,
        share: u32,
        disposition: u32,
    ) -> io::Result<File> {
        if !crate::windows_filename::valid_component(name) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let open = Open {
            access,
            kind,
            share,
            disposition,
        };
        let file = open.at(parent, OsStr::new(name), ptr::null())?;
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(file)
    }

    pub(crate) fn open(path: &Path) -> Result<Self> {
        ensure!(
            path.is_absolute(),
            "{}",
            tr(key::CONNECTIONS_FILE_SELECTIONS_MUST_USE_ABSOLUTE_PATHS)
        );
        let mut parts = path.components();
        let Some(Component::Prefix(prefix)) = parts.next() else {
            bail!(tr(key::CONNECTIONS_FILE_SELECTIONS_MUST_USE_ABSOLUTE_PATHS));
        };
        ensure!(
            matches!(
                prefix.kind(),
                Prefix::Disk(_)
                    | Prefix::VerbatimDisk(_)
                    | Prefix::UNC(..)
                    | Prefix::VerbatimUNC(..)
            ),
            "{}",
            tr(key::CONNECTIONS_FILE_SELECTIONS_MUST_USE_ABSOLUTE_PATHS)
        );
        let mut root = prefix.as_os_str().to_owned();
        root.push(std::path::MAIN_SEPARATOR_STR);
        let mut dir = Self(
            OpenOptions::new()
                .access_mode(FILE_READ_ATTRIBUTES)
                .share_mode(SHARE_ALL)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(root)?,
        );
        for part in parts {
            match part {
                Component::RootDir | Component::CurDir => continue,
                Component::Normal(name) => {
                    let handle = Open::existing(FILE_READ_ATTRIBUTES, FILE_DIRECTORY_FILE).at(
                        &dir.0,
                        name,
                        ptr::null(),
                    )?;
                    ensure!(handle.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,"{}",tr(key::CONNECTIONS_CANNOT_SAFELY_OPEN_THE_DIRECTORY_WITHOUT_FOLLOWING_SYMBOLIC_LINKS));
                    dir = Self(handle);
                }
                _ => bail!(tr(
                    key::CONNECTIONS_FILE_PATHS_CANNOT_CONTAIN_PARENT_DIRECTORY_COMPONENTS
                )),
            }
        }
        Ok(dir)
    }

    /// Open a selected file or directory without following path redirections. Child
    /// lookups use the same operation relative to the enumerated directory handle.
    pub(crate) fn open_selected_entry(path: &Path) -> Result<File> {
        let parent = Self::open(path.parent().context("Missing parent directory")?)?;
        Ok(Self::open_read_entry(
            &parent.0,
            path.file_name().context("Missing filename")?,
        )?)
    }

    pub(crate) fn open_read_entry(parent: &File, name: &OsStr) -> io::Result<File> {
        let mut open = Open::existing(FILE_GENERIC_READ, 0);
        open.share = FILE_SHARE_READ | FILE_SHARE_DELETE;
        let entry = open.at(parent, name, ptr::null())?;
        // SAFETY: the owned handle is valid through the call. Only disk files
        // and directories can be offered to a remote clipboard.
        if unsafe { GetFileType(entry.as_raw_handle()) } != FILE_TYPE_DISK
            || entry.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(entry)
    }

    pub(crate) fn create_private_dir(&self, name: &OsStr) -> Result<Self> {
        let mut flags = 0;
        // SAFETY: the directory handle is live and only the flags output is requested.
        if unsafe {
            GetVolumeInformationByHandleW(
                self.0.as_raw_handle(),
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut flags,
                ptr::null_mut(),
                0,
            )
        } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        ensure!(
            flags & FILE_PERSISTENT_ACLS != 0,
            "{}",
            tr(key::CONNECTIONS_ZMODEM_PRIVATE_DIRECTORY_REQUIRED)
        );
        // The protected DACL grants the owner and SYSTEM access, inherited by files.
        let mut descriptor = ptr::null_mut();
        // SAFETY: constant SDDL is terminated; the API allocates descriptor on success.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                windows_sys::core::w!("D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)"),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        let result = Open::create(FILE_GENERIC_READ, FILE_DIRECTORY_FILE).at(
            &self.0,
            name,
            descriptor.cast(),
        );
        // SAFETY: ConvertStringSecurityDescriptorToSecurityDescriptorW allocated this pointer.
        unsafe {
            LocalFree(descriptor);
        }
        Ok(Self(result?))
    }

    /// Open or create each validated component relative to a verified directory.
    /// FILE_OPEN_REPARSE_POINT returns a junction itself so it can be rejected.
    pub(crate) fn create_subdirs(&self, parts: &[&str]) -> io::Result<Self> {
        let mut dir = Self(self.0.try_clone()?);
        let mut open = Open::create(FILE_GENERIC_READ, FILE_DIRECTORY_FILE);
        open.disposition = FILE_OPEN_IF;
        for part in parts {
            dir = dir.child_dir(OsStr::new(part), &open)?;
        }
        Ok(dir)
    }

    pub(crate) fn open_child_dir(&self, name: &OsStr) -> io::Result<Self> {
        let mut open = Open::existing(FILE_GENERIC_READ, FILE_DIRECTORY_FILE);
        open.share = FILE_SHARE_READ | FILE_SHARE_WRITE;
        self.child_dir(name, &open)
    }

    fn child_dir(&self, name: &OsStr, open: &Open) -> io::Result<Self> {
        let child = open.at(&self.0, name, ptr::null())?;
        if child.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Self(child))
    }

    pub(crate) fn exists(&self, name: &OsStr) -> Result<bool> {
        match Open::existing(FILE_READ_ATTRIBUTES, 0).at(&self.0, name, ptr::null()) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub(crate) fn create_file(&self, name: &OsStr) -> Result<File> {
        Ok(
            Open::create(FILE_GENERIC_WRITE, FILE_NON_DIRECTORY_FILE).at(
                &self.0,
                name,
                ptr::null(),
            )?,
        )
    }

    pub(crate) fn open_source(&self, name: &OsStr) -> Result<File> {
        let mut open = Open::existing(FILE_GENERIC_READ, FILE_NON_DIRECTORY_FILE);
        // Keep the selected bytes stable while allowing other readers.
        open.share = FILE_SHARE_READ;
        let file = open.at(&self.0, name, ptr::null())?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: file is open and info points to the required structure.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        ensure!(
            file.metadata()?.is_file()
                && info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0
                && info.nNumberOfLinks == 1,
            "{}",
            tr(key::CONNECTIONS_ZMODEM_ACCEPTS_ONLY_REGULAR_FILES_NOT_SYMBOLIC_LINKS_OR_HARD)
        );
        Ok(file)
    }

    pub(crate) fn publish(&self, name: &OsStr, dest: &Self) -> Result<()> {
        let file =
            Open::existing(DELETE, FILE_NON_DIRECTORY_FILE).at(&self.0, name, ptr::null())?;
        Self::rename_handle(&file, name, &dest.0, false)?;
        Ok(())
    }

    /// Rename an open file to a single, validated name relative to a pinned parent.
    pub(crate) fn rename_handle(
        file: &File,
        name: &OsStr,
        dest: &File,
        replace: bool,
    ) -> io::Result<()> {
        #[repr(C)]
        struct Rename {
            flags: u32,
            root: HANDLE,
            bytes: u32,
            name: [u16; 255],
        }
        const {
            assert!(
                std::mem::offset_of!(Rename, name)
                    == std::mem::offset_of!(FILE_RENAME_INFORMATION, FileName)
            );
        }
        let mut rename = Rename {
            flags: u32::from(replace),
            root: dest.as_raw_handle(),
            bytes: 0,
            name: [0; 255],
        };
        let wide: Vec<_> = name.encode_wide().collect();
        rename
            .name
            .get_mut(..wide.len())
            .ok_or(io::ErrorKind::InvalidInput)?
            .copy_from_slice(&wide);
        rename.bytes = wide.len() as u32 * 2;
        // SAFETY: rename has the FILE_RENAME_INFORMATION layout and includes space for the
        // complete name; both handles remain live.
        nt_result(unsafe {
            NtSetInformationFile(
                file.as_raw_handle(),
                &mut IO_STATUS_BLOCK::default(),
                (&raw const rename).cast(),
                size_of::<Rename>() as u32,
                FileRenameInformation,
            )
        })?;
        Ok(())
    }

    pub(crate) fn remove_file(&self, name: &OsStr) -> Result<()> {
        drop(
            Open::existing(DELETE, FILE_NON_DIRECTORY_FILE | FILE_DELETE_ON_CLOSE).at(
                &self.0,
                name,
                ptr::null(),
            )?,
        );
        Ok(())
    }
    pub(crate) fn remove_dir(&self, name: &OsStr) -> Result<()> {
        drop(
            Open::existing(DELETE, FILE_DIRECTORY_FILE | FILE_DELETE_ON_CLOSE).at(
                &self.0,
                name,
                ptr::null(),
            )?,
        );
        Ok(())
    }
    pub(crate) fn sync(&self) -> Result<()> {
        Ok(())
    }
}
