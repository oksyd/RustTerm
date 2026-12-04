use super::{ClipboardFile, File, Path, PathBuf, RdpError, Result, TempDir, file_error};
use crate::windows_directory::Directory as PinnedDirectory;
use std::{ffi::OsStr, io, os::windows::ffi::OsStrExt, ptr};
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

const FILES: &str = "files";

pub(super) struct Directory(PinnedDirectory);

pub(super) fn files_path(envelope: &Path) -> PathBuf {
    envelope.join(FILES)
}

pub(super) fn prepare_root(parent: &Path, files: &[ClipboardFile]) -> Result<(TempDir, Directory)> {
    let cache = PinnedDirectory::open(parent.parent().ok_or(RdpError::FileDownload)?)
        .map_err(staging_error)?
        .open_child_dir(parent.file_name().ok_or(RdpError::FileDownload)?)
        .map_err(file_error)?;
    // Pin the cache before TempDir creates its envelope by pathname.
    let directory = tempfile::Builder::new()
        .prefix("download-")
        .tempdir_in(parent)
        .map_err(file_error)?;
    let envelope = cache
        .open_child_dir(directory.path().file_name().ok_or(RdpError::FileDownload)?)
        .map_err(file_error)?;
    // TempDir owns cleanup. Create the payload directory with a protected,
    // inheritable DACL before creating any remote filenames or content.
    let root = envelope
        .create_private_dir(OsStr::new(FILES))
        .map_err(staging_error)?;

    // GetDiskFreeSpaceExW requires a trailing backslash for UNC directories.
    let wide: Vec<u16> = directory
        .path()
        .as_os_str()
        .encode_wide()
        .chain([u16::from(b'\\'), 0])
        .collect();
    let mut available = 0;
    // SAFETY: the directory path is terminated and the free-space output is writable.
    if unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut available,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(file_error(io::Error::last_os_error()));
    }
    if files.iter().map(|file| u128::from(file.size)).sum::<u128>() > u128::from(available) {
        return Err(RdpError::FileSpace);
    }
    Ok((directory, Directory(root)))
}

fn staging_error(error: anyhow::Error) -> RdpError {
    error
        .downcast::<io::Error>()
        .map_or(RdpError::FileDownload, file_error)
}

impl Directory {
    pub(super) fn create_dir(&self, parts: &[&str]) -> Result<()> {
        self.0.create_subdirs(parts).map(drop).map_err(file_error)
    }

    pub(super) fn create_file(&self, parts: &[&str], leaf: &str) -> Result<File> {
        self.0
            .create_subdirs(parts)
            .map_err(file_error)?
            .create_file(OsStr::new(leaf))
            .map_err(staging_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insufficient_disk_space_leaves_no_staging_directory() {
        let cache = tempfile::tempdir().unwrap();
        let file = ClipboardFile {
            name: "large.bin".into(),
            size: i64::MAX as u64,
            directory: false,
        };
        assert!(matches!(
            prepare_root(cache.path(), &[file]),
            Err(RdpError::FileSpace)
        ));
        assert_eq!(std::fs::read_dir(cache.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_junction_in_a_staged_tree_cannot_redirect_file_creation() {
        let cache = tempfile::tempdir().unwrap();
        let (directory, root) = prepare_root(cache.path(), &[]).unwrap();
        let outside = directory.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("marker"), b"outside").unwrap();
        let junction = std::process::Command::new("cmd.exe")
            .current_dir(files_path(directory.path()))
            .args(["/D", "/C", "mklink", "/J", "redirected", r"..\outside"])
            .output()
            .unwrap();
        assert!(junction.status.success(), "{junction:?}");
        assert_eq!(
            std::fs::read(files_path(directory.path()).join("redirected/marker")).unwrap(),
            b"outside"
        );
        assert!(root.create_file(&["redirected"], "data.bin").is_err());
        assert!(!outside.join("data.bin").exists());
        drop(root);
        directory.close().unwrap();
    }
}
