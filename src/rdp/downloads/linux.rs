use super::{ClipboardFile, RdpError, Result, file_error};
use std::{
    fs::{self, File},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};
use tempfile::TempDir;

pub(super) struct Directory(File);

pub(super) fn files_path(directory: &Path) -> PathBuf {
    directory.to_owned()
}

pub(super) fn prepare_root(parent: &Path, files: &[ClipboardFile]) -> Result<(TempDir, Directory)> {
    let directory = tempfile::Builder::new()
        .prefix("download-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)
        .map_err(file_error)?;
    let space = rustix::fs::statvfs(directory.path()).map_err(|_| RdpError::FileDownload)?;
    let block = space.f_frsize.max(1);
    let available = u128::from(space.f_bavail) * u128::from(block);
    let required: u128 = files
        .iter()
        .map(|file| u128::from(file.size).div_ceil(u128::from(block)) * u128::from(block))
        .sum();
    if required > available {
        return Err(RdpError::FileSpace);
    }
    let root = File::open(directory.path()).map_err(file_error)?;
    Ok((directory, Directory(root)))
}

impl Directory {
    pub(super) fn create_dir(&self, parts: &[&str]) -> Result<()> {
        create_directory(&self.0, parts).map(drop)
    }

    pub(super) fn create_file(&self, parts: &[&str], leaf: &str) -> Result<File> {
        let parent = create_directory(&self.0, parts)?;
        let file: File = rustix::fs::openat(
            &parent,
            leaf,
            rustix::fs::OFlags::WRONLY
                | rustix::fs::OFlags::CLOEXEC
                | rustix::fs::OFlags::CREATE
                | rustix::fs::OFlags::EXCL
                | rustix::fs::OFlags::NOFOLLOW,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        )
        .map_err(|error| file_error(error.into()))?
        .into();
        Ok(file)
    }
}

fn create_directory(root: &File, parts: &[&str]) -> Result<File> {
    let mut parent = root.try_clone().map_err(file_error)?;
    for part in parts {
        match rustix::fs::mkdirat(&parent, *part, rustix::fs::Mode::RWXU) {
            Ok(()) | Err(rustix::io::Errno::EXIST) => {}
            Err(error) => return Err(file_error(error.into())),
        }
        parent = rustix::fs::openat(
            &parent,
            *part,
            rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::CLOEXEC
                | rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::NOFOLLOW,
            rustix::fs::Mode::empty(),
        )
        .map_err(|error| file_error(error.into()))?
        .into();
    }
    Ok(parent)
}
